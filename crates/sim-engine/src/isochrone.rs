use crate::common::routing_period;
use crate::raptor::{RaptorNetwork, RaptorObjective};
use crate::routing::walk_edge_time_s;
use core_types::{AccessMask, CityWorld, EdgeId, LonLat, MetersXY, NodeId, RoadGraph};
use h3o::{CellIndex, LatLng, Resolution};
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap};
use transit_model::TransitNetwork;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[repr(u8)]
pub enum IsochroneMode {
    Car = 0,
    Transit = 1,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IsochroneHex {
    pub h3_index: String,
    pub ring_xy: Vec<MetersXY>,
    /// Fastest reachable time in minutes (`<= 45.0`).
    pub travel_time_min: f32,
    /// Band bucket: `0` = <=15m, `1` = 15..30m, `2` = 30..45m.
    pub band: u8,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IsochroneResult {
    pub origin_xy: MetersXY,
    pub mode: IsochroneMode,
    pub dep_s: u32,
    pub compute_ms: f64,
    pub hexes: Vec<IsochroneHex>,
    pub pct_buildings_15m: f32,
    pub pct_buildings_30m: f32,
    pub pct_buildings_45m: f32,
}

#[derive(Clone, Copy)]
struct DijkItem {
    time_s: f32,
    node: usize,
}
impl PartialEq for DijkItem {
    fn eq(&self, other: &Self) -> bool {
        self.time_s.to_bits() == other.time_s.to_bits() && self.node == other.node
    }
}
impl Eq for DijkItem {}
impl Ord for DijkItem {
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .time_s
            .total_cmp(&self.time_s)
            .then_with(|| other.node.cmp(&self.node))
    }
}
impl PartialOrd for DijkItem {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Walk to the car, parking search and walk to the door.
const CAR_ACCESS_PARKING_OVERHEAD_S: f32 = 240.0;
const MAX_TIME_S: f32 = 45.0 * 60.0;
const WALK_MPS: f32 = 1.25;
/// Longer edges are sampled in steps of this length, so that every cell they cross is found.
const SAMPLE_STEP_M: f32 = 120.0;

/// Computes 15 / 30 / 45-minute accessibility from `origin_xy` by car on the simulated road
/// times, or by public transport and walking.
pub fn compute_isochrone(
    world: &CityWorld,
    transit_net: Option<&TransitNetwork>,
    period_road_tt: Option<&[Vec<f32>]>,
    origin_xy: MetersXY,
    dep_s: u32,
    mode: IsochroneMode,
) -> IsochroneResult {
    let started = std::time::Instant::now();
    let graph = &world.graph;
    let access = match mode {
        IsochroneMode::Car => AccessMask::CAR,
        IsochroneMode::Transit => AccessMask::WALK,
    };
    let measured = period_road_tt.and_then(|tt| tt.get(routing_period(dep_s)));
    let edge_s = |e: usize| match mode {
        IsochroneMode::Car => measured
            .and_then(|tt| tt.get(e))
            .copied()
            .unwrap_or_else(|| graph.free_flow_time_s(EdgeId::new(e as u32)).max(0.5)),
        IsochroneMode::Transit => walk_edge_time_s(graph, e, WALK_MPS),
    };

    let cells = match nearest_node(graph, access, origin_xy) {
        None => BTreeMap::new(),
        Some((start, distance_m)) => {
            let connector_s = distance_m / WALK_MPS;
            let sources = match mode {
                IsochroneMode::Car => vec![(start, connector_s + CAR_ACCESS_PARKING_OVERHEAD_S)],
                IsochroneMode::Transit => {
                    let mut sources = vec![(start, connector_s)];
                    if let Some(net) = transit_net.filter(|net| !net.lines.is_empty()) {
                        let road_tt = period_road_tt.unwrap_or_default();
                        sources.extend(station_exits(world, net, road_tt, origin_xy, dep_s));
                    }
                    sources
                }
            };
            let node_s = reachable_nodes(graph, access, &edge_s, sources);
            reachable_cells(world, access, &edge_s, &node_s)
        }
    };

    let [within_15, within_30, within_45] = building_shares(world, &cells);
    IsochroneResult {
        origin_xy,
        mode,
        dep_s,
        compute_ms: started.elapsed().as_secs_f64() * 1000.0,
        hexes: cells
            .into_iter()
            .map(|(cell, seconds)| hexagon(world, cell, seconds))
            .collect(),
        pct_buildings_15m: within_15,
        pct_buildings_30m: within_30,
        pct_buildings_45m: within_45,
    }
}

/// Closest node with an outgoing edge for the mode, and its distance.
fn nearest_node(graph: &RoadGraph, access: AccessMask, xy: MetersXY) -> Option<(usize, f32)> {
    (0..graph.num_nodes())
        .filter(|&u| {
            graph
                .outgoing_edge_range(NodeId::new(u as u32))
                .any(|e| graph.edge_access[e].contains(access))
        })
        .map(|u| (u, graph.node_xy[u].distance_to(xy)))
        .min_by(|a, b| a.1.total_cmp(&b.1))
}

/// Street nodes at which public transport passengers emerge, with their arrival time.
fn station_exits(
    world: &CityWorld,
    net: &TransitNetwork,
    period_road_tt: &[Vec<f32>],
    origin_xy: MetersXY,
    dep_s: u32,
) -> Vec<(usize, f32)> {
    let raptor = RaptorNetwork::build(world, net, period_road_tt);
    let arrivals = raptor.query_from(origin_xy, dep_s, RaptorObjective::Clock);
    net.stops
        .iter()
        .enumerate()
        .filter_map(|(i, stop)| {
            let node = stop.snapped_node.as_usize();
            let walk_s = stop.xy.distance_to(*world.graph.node_xy.get(node)?) / WALK_MPS;
            let arrival = arrivals.arrival_clock_s(i) + raptor.stop_vertical_egress_s[i];
            Some((node, arrival + walk_s))
        })
        .collect()
}

/// Dijkstra from several sources up to the time limit. Unreached nodes stay at infinity.
fn reachable_nodes(
    graph: &RoadGraph,
    access: AccessMask,
    edge_s: &impl Fn(usize) -> f32,
    sources: Vec<(usize, f32)>,
) -> Vec<f32> {
    let mut node_s = vec![f32::INFINITY; graph.num_nodes()];
    let mut heap = BinaryHeap::new();
    let mut improve = |heap: &mut BinaryHeap<DijkItem>, node: usize, time_s: f32| {
        if time_s <= MAX_TIME_S && time_s < node_s[node] {
            node_s[node] = time_s;
            heap.push(DijkItem { time_s, node });
        }
    };
    for (node, time_s) in sources {
        improve(&mut heap, node, time_s);
    }
    while let Some(DijkItem { time_s, node }) = heap.pop() {
        for e in graph.outgoing_edge_range(NodeId::new(node as u32)) {
            if graph.edge_access[e].contains(access) {
                let target = graph.edge_targets[e].as_usize();
                improve(&mut heap, target, time_s + edge_s(e));
            }
        }
    }
    node_s
}

/// Fastest time per H3 cell, sampled along the reachable edges. Gaps between streets are filled
/// from neighbouring cells, but only where the city has streets or buildings.
fn reachable_cells(
    world: &CityWorld,
    access: AccessMask,
    edge_s: &impl Fn(usize) -> f32,
    node_s: &[f32],
) -> BTreeMap<CellIndex, f32> {
    let graph = &world.graph;
    let resolution = if world.meta.area_km2 <= 50.0 {
        Resolution::Nine
    } else {
        Resolution::Eight
    };
    let cell_at = |xy| cell_of(world, xy, resolution);
    let mut cells: BTreeMap<CellIndex, f32> = BTreeMap::new();
    let mut record = |cell: Option<CellIndex>, seconds: f32| {
        if let Some(cell) = cell.filter(|_| seconds <= MAX_TIME_S) {
            let best = cells.entry(cell).or_insert(seconds);
            *best = best.min(seconds);
        }
    };
    for (u, &start_s) in node_s.iter().enumerate().filter(|(_, t)| t.is_finite()) {
        let from = graph.node_xy[u];
        record(cell_at(from), start_s);
        for e in graph.outgoing_edge_range(NodeId::new(u as u32)) {
            let length_m = graph.edge_length_m[e];
            if length_m <= SAMPLE_STEP_M || !graph.edge_access[e].contains(access) {
                continue;
            }
            let to = graph.node_xy[graph.edge_targets[e].as_usize()];
            let steps = ((length_m / SAMPLE_STEP_M).ceil() as usize).min(16);
            for step in 1..steps {
                let share = step as f32 / steps as f32;
                let xy = MetersXY::new(
                    from.x + (to.x - from.x) * share,
                    from.y + (to.y - from.y) * share,
                );
                record(cell_at(xy), start_s + edge_s(e) * share);
            }
        }
    }

    let land: BTreeSet<CellIndex> = graph
        .node_xy
        .iter()
        .copied()
        .chain(world.buildings.iter().map(|b| b.centroid))
        .filter_map(cell_at)
        .collect();
    let center = |cell: CellIndex| {
        let c = LatLng::from(cell);
        world.meta.proj.to_local(LonLat::new(c.lng(), c.lat()))
    };
    for (cell, seconds) in cells.clone() {
        for neighbour in cell.grid_disk::<Vec<_>>(1) {
            if neighbour == cell || !land.contains(&neighbour) {
                continue;
            }
            let walk_s = center(cell).distance_to(center(neighbour)) / WALK_MPS;
            if seconds + walk_s <= MAX_TIME_S {
                let best = cells.entry(neighbour).or_insert(f32::INFINITY);
                *best = best.min(seconds + walk_s);
            }
        }
    }
    cells
}

fn cell_of(world: &CityWorld, xy: MetersXY, resolution: Resolution) -> Option<CellIndex> {
    let ll = world.meta.proj.to_lon_lat(xy);
    Some(LatLng::new(ll.lat, ll.lon).ok()?.to_cell(resolution))
}

/// Percentage of buildings within 15, 30 and 45 minutes.
fn building_shares(world: &CityWorld, cells: &BTreeMap<CellIndex, f32>) -> [f32; 3] {
    let Some(resolution) = cells.keys().next().map(|cell| cell.resolution()) else {
        return [0.0; 3];
    };
    let times: Vec<f32> = world
        .buildings
        .iter()
        .filter_map(|b| cells.get(&cell_of(world, b.centroid, resolution)?).copied())
        .collect();
    let total = world.buildings.len().max(1) as f32;
    [15.0, 30.0, 45.0].map(|minutes| {
        let within = times.iter().filter(|&&t| t <= minutes * 60.0).count();
        within as f32 / total * 100.0
    })
}

fn hexagon(world: &CityWorld, cell: CellIndex, seconds: f32) -> IsochroneHex {
    let minutes = seconds / 60.0;
    let mut ring_xy: Vec<MetersXY> = cell
        .boundary()
        .iter()
        .map(|v| world.meta.proj.to_local(LonLat::new(v.lng(), v.lat())))
        .collect();
    ring_xy.extend(ring_xy.first().copied());
    IsochroneHex {
        h3_index: cell.to_string(),
        ring_xy,
        travel_time_min: minutes,
        band: match minutes {
            m if m <= 15.0 => 0,
            m if m <= 30.0 => 1,
            _ => 2,
        },
    }
}
