//! Junction topology shared by signal timing, the queue kernel and the fast evaluator:
//! which approaches cross each other, which junctions are signal-controlled, and how the
//! green time is split between the two crossing directions.

use crate::graph::{AccessMask, EdgeFlags, NodeFlags, RoadClass, RoadGraph};
use crate::ids::EdgeId;

/// Representative urban signal cycle length.
pub const SIGNAL_CYCLE_S: f32 = 70.0;
/// Share of the cycle left after amber and all-red clearance of a two-phase plan.
pub const SIGNAL_EFFECTIVE_GREEN: f32 = 0.88;
const MIN_GREEN: f32 = 0.15;
const MAX_GREEN: f32 = SIGNAL_EFFECTIVE_GREEN - MIN_GREEN;
/// Links shorter than this between two signalized nodes belong to one physical junction.
const INTERNAL_LINK_MAX_M: f32 = 40.0;
/// Distance over which a mapped stop-line signal is attributed to the junction behind it.
const STOP_LINE_REACH_M: f32 = 45.0;
/// Below this share of tagged major crossings the OSM signal mapping is treated as missing.
const MIN_TAGGED_MAJOR_SHARE: f32 = 0.08;

/// Mean wait for randomly arriving vehicles at low volume (first term of Webster's formula).
#[inline]
pub fn uniform_signal_delay_s(green: f32) -> f32 {
    let red = (1.0 - green.clamp(0.0, 1.0)).max(0.0);
    0.5 * SIGNAL_CYCLE_S * red * red
}

/// Crossing directions of every junction. Each incoming car edge belongs to axis 0 (aligned with
/// the main approach) or axis 1 (crossing it by more than 45 degrees).
#[derive(Debug, Clone, Default)]
pub struct JunctionTopology {
    pub edge_axis: Vec<u8>,
    /// True if car approaches of both axes meet at the node.
    pub node_is_crossing: Vec<bool>,
    /// Incoming car edges per node (CSR), used to split green time.
    incoming_offsets: Vec<u32>,
    incoming_edges: Vec<u32>,
}

impl JunctionTopology {
    pub fn build(graph: &RoadGraph) -> Self {
        let n = graph.num_nodes();
        let m = graph.num_edges();
        let is_car = |e: usize| graph.edge_access[e].contains(AccessMask::CAR);
        let mut incoming_offsets = vec![0u32; n + 1];
        for e in (0..m).filter(|&e| is_car(e)) {
            incoming_offsets[graph.edge_targets[e].as_usize() + 1] += 1;
        }
        for v in 0..n {
            incoming_offsets[v + 1] += incoming_offsets[v];
        }
        let mut cursor = incoming_offsets.clone();
        let mut incoming_edges = vec![0u32; incoming_offsets[n] as usize];
        for e in (0..m).filter(|&e| is_car(e)) {
            let c = &mut cursor[graph.edge_targets[e].as_usize()];
            incoming_edges[*c as usize] = e as u32;
            *c += 1;
        }

        let mut topo = Self {
            edge_axis: vec![0; m],
            node_is_crossing: vec![false; n],
            incoming_offsets,
            incoming_edges,
        };
        for v in 0..n {
            let approaches: Vec<(usize, f32, f32)> = topo
                .incoming(v)
                .filter_map(|e| {
                    let a = graph.node_xy[graph.edge_sources[e].as_usize()];
                    let b = graph.node_xy[v];
                    let (dx, dy) = (b.x - a.x, b.y - a.y);
                    let len = (dx * dx + dy * dy).sqrt();
                    (len > 1e-2).then_some((e, dx / len, dy / len))
                })
                .collect();
            let size = |e: usize| {
                graph.edge_road_class[e].lane_capacity_vph() * graph.edge_lanes[e] as f32
            };
            let Some(&(_, ux, uy)) = approaches
                .iter()
                .max_by(|a, b| size(a.0).total_cmp(&size(b.0)).then(b.0.cmp(&a.0)))
            else {
                continue;
            };
            for &(e, x, y) in &approaches {
                if (x * ux + y * uy).abs() < std::f32::consts::FRAC_1_SQRT_2 {
                    topo.edge_axis[e] = 1;
                    topo.node_is_crossing[v] = true;
                }
            }
        }
        topo
    }

    #[inline]
    pub fn incoming(&self, node: usize) -> impl Iterator<Item = usize> + '_ {
        let range = self.incoming_offsets[node] as usize..self.incoming_offsets[node + 1] as usize;
        self.incoming_edges[range].iter().map(|&e| e as usize)
    }

    /// Two-phase green split proportional to the critical load of each axis (Webster).
    /// `load(edge)` is any non-negative measure of demand relative to saturation flow.
    /// Returns `None` when neither axis carries load.
    pub fn green_split(&self, node: usize, load: impl Fn(usize) -> f32) -> Option<[f32; 2]> {
        let mut critical = [0.0f32; 2];
        for e in self.incoming(node) {
            let axis = &mut critical[self.edge_axis[e] as usize];
            *axis = axis.max(load(e));
        }
        let total = critical[0] + critical[1];
        if total <= 0.0 {
            return None;
        }
        let main = (SIGNAL_EFFECTIVE_GREEN * critical[0] / total).clamp(MIN_GREEN, MAX_GREEN);
        Some([main, SIGNAL_EFFECTIVE_GREEN - main])
    }
}

/// Saturation flow of one lane at the stop line of a signal. It depends on lane geometry, not
/// on the road class (HCM base value 1,900 reduced for turning and heavy vehicles).
const STOP_LINE_LANE_VPH: f32 = 1750.0;

/// Discharge of a link with a continuous green phase.
#[inline]
pub fn saturation_vph(graph: &RoadGraph, e: usize) -> f32 {
    let lane = if is_signal_controlled(graph, EdgeId::new(e as u32)) {
        STOP_LINE_LANE_VPH
    } else {
        graph.edge_road_class[e].lane_capacity_vph()
    };
    lane * graph.edge_lanes[e] as f32
}

/// Vehicles per hour a link can discharge. At a signal the smaller of the capacity along the
/// link and of the stop line during `green` counts.
#[inline]
pub fn link_capacity_vph(graph: &RoadGraph, e: usize, green: f32) -> f32 {
    let along = graph.edge_road_class[e].lane_capacity_vph() * graph.edge_lanes[e] as f32;
    along.min(saturation_vph(graph, e) * green)
}

fn class_load(class: RoadClass) -> f32 {
    match class {
        RoadClass::Motorway | RoadClass::Trunk => 3.0,
        RoadClass::Primary => 2.5,
        RoadClass::Secondary => 2.0,
        RoadClass::Tertiary => 1.4,
        _ => 1.0,
    }
}

/// Decides which junctions are signal-controlled and assigns the initial green split from road
/// class. The simulation later replaces the split with one proportional to simulated flow.
///
/// OSM maps signals either on the junction node or on the stop line of each approach, so a tagged
/// node without crossing traffic is attributed to the next crossing within `STOP_LINE_REACH_M`.
pub fn assign_signal_timing(graph: &mut RoadGraph) {
    let topo = JunctionTopology::build(graph);
    let n = graph.num_nodes();
    let m = graph.num_edges();

    let mut signalized = vec![false; n];
    for v in 0..n {
        if !graph.node_flags[v].contains(NodeFlags::SIGNALIZED) {
            continue;
        }
        if topo.node_is_crossing[v] {
            signalized[v] = true;
            continue;
        }
        // Follow the approach through the stop line to the junction it protects.
        let mut frontier = vec![(v, 0.0f32)];
        for _ in 0..3 {
            let mut next = Vec::new();
            for &(u, dist) in &frontier {
                for e in graph.outgoing_edge_range(crate::ids::NodeId::new(u as u32)) {
                    let d = dist + graph.edge_length_m[e];
                    if d > STOP_LINE_REACH_M || !graph.edge_access[e].contains(AccessMask::CAR) {
                        continue;
                    }
                    let w = graph.edge_targets[e].as_usize();
                    if topo.node_is_crossing[w] {
                        let major = topo
                            .incoming(w)
                            .any(|a| graph.edge_road_class[a] <= RoadClass::Tertiary);
                        signalized[w] |= major;
                    } else {
                        next.push((w, d));
                    }
                }
            }
            frontier = next;
        }
    }

    // Regions without signal mapping: assume control where two major roads cross.
    let is_major_crossing = |v: usize| {
        let mut axis_major = [false; 2];
        for e in topo.incoming(v) {
            axis_major[topo.edge_axis[e] as usize] |= graph.edge_road_class[e].is_major();
        }
        topo.node_is_crossing[v] && axis_major == [true, true]
    };
    let major: Vec<usize> = (0..n).filter(|&v| is_major_crossing(v)).collect();
    let tagged = major.iter().filter(|&&v| signalized[v]).count();
    if (tagged as f32) < MIN_TAGGED_MAJOR_SHARE * major.len() as f32 {
        for v in major {
            signalized[v] = true;
        }
    }

    graph.edge_green_ratio = vec![1.0; m];
    for flags in &mut graph.edge_flags {
        flags.remove(EdgeFlags::SIGNALIZED_END | EdgeFlags::JUNCTION_INTERNAL);
    }
    for v in (0..n).filter(|&v| signalized[v]) {
        let Some(split) = topo.green_split(v, |e| class_load(graph.edge_road_class[e])) else {
            continue;
        };
        for e in topo.incoming(v) {
            graph.edge_green_ratio[e] = split[topo.edge_axis[e] as usize];
            graph.edge_flags[e].insert(EdgeFlags::SIGNALIZED_END);
            if signalized[graph.edge_sources[e].as_usize()]
                && graph.edge_length_m[e] < INTERNAL_LINK_MAX_M
            {
                graph.edge_flags[e].insert(EdgeFlags::JUNCTION_INTERNAL);
            }
        }
    }
}

/// True if the green split of this edge can respond to flow.
#[inline]
pub fn is_signal_controlled(graph: &RoadGraph, edge: EdgeId) -> bool {
    graph.edge_flags[edge.as_usize()].contains(EdgeFlags::SIGNALIZED_END)
}
