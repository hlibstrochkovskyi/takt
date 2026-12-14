use crate::error::TransitError;
use crate::metro_profile::{
    segment_intersection_2d, solve_metro_vertical_profile_with_crossings, MetroVerticalProfile,
};
use crate::modes::{
    kinematic_segment_time_s, station_vertical_access_s, TransitMode, ESCALATOR_VERTICAL_SPEED_MPS,
};
use core_types::{AccessMask, CityWorld, DepotId, EdgeId, LineId, MetersXY, NodeId, StopId};
use rstar::{PointDistance, RTree, RTreeObject, AABB};
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BinaryHeap};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum LockState {
    ExistingLocked = 0,
    ExistingEditable = 1,
    ManualLocked = 2,
    Proposed = 3,
}

impl LockState {
    pub const fn is_locked(self) -> bool {
        matches!(self, Self::ExistingLocked | Self::ManualLocked)
    }
}

/// 3-period daily service headway profile so CAPEX reflects peak fleet while OPEX integrates 24h.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ServiceProfile {
    /// Peak headway in seconds (AM 06:30–09:30 + PM 16:00–19:00 = 6h/day).
    pub peak_headway_s: u32,
    /// Off-peak daytime headway in seconds (05:30–06:30, 09:30–16:00, 19:00–23:00 = 11.5h/day).
    pub offpeak_headway_s: u32,
    /// Optional night service headway in seconds (23:00–05:30 = 6.5h/day); `None` = closed at night.
    pub night_headway_s: Option<u32>,
}

impl ServiceProfile {
    pub fn default_for(mode: TransitMode) -> Self {
        match mode {
            TransitMode::Metro => Self {
                peak_headway_s: 180,
                offpeak_headway_s: 360,
                night_headway_s: None,
            },
            TransitMode::Tram => Self {
                peak_headway_s: 300,
                offpeak_headway_s: 480,
                night_headway_s: Some(1200),
            },
            TransitMode::Brt => Self {
                peak_headway_s: 240,
                offpeak_headway_s: 420,
                night_headway_s: Some(1200),
            },
            TransitMode::Bus => Self {
                peak_headway_s: 420,
                offpeak_headway_s: 720,
                night_headway_s: Some(1800),
            },
        }
    }

    /// Headway in seconds active at integer second-of-day `sec`. Returns `None` if closed.
    #[inline]
    pub fn headway_at_s(&self, sec: u32) -> Option<u32> {
        let h_tenths = ((sec % 86_400) * 10) / 3600;
        let is_peak = (65..95).contains(&h_tenths) || (160..190).contains(&h_tenths);
        let is_day = (55..230).contains(&h_tenths);
        if is_peak {
            Some(self.peak_headway_s.max(30))
        } else if is_day {
            Some(self.offpeak_headway_s.max(30))
        } else {
            self.night_headway_s.map(|h| h.max(60))
        }
    }

    /// Total daily directional departures in one direction across all 3 service periods.
    pub fn daily_departures_per_dir(&self) -> f32 {
        let peak_deps = (6.0 * 3600.0) / (self.peak_headway_s.max(30) as f32);
        let offpeak_deps = (11.5 * 3600.0) / (self.offpeak_headway_s.max(30) as f32);
        let night_deps = match self.night_headway_s {
            Some(nh) => (6.5 * 3600.0) / (nh.max(60) as f32),
            None => 0.0,
        };
        peak_deps + offpeak_deps + night_deps
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Station {
    pub id: StopId,
    pub name: String,
    pub xy: MetersXY,
    pub surface_elev_m: f32,
    pub platform_elev_m: f32,
    pub snapped_node: NodeId,
    pub mode: TransitMode,
    pub vertical_access_s: f32,
    pub is_park_and_ride: bool,
}

impl Station {
    #[inline]
    pub fn depth_m(&self) -> f32 {
        (self.surface_elev_m - self.platform_elev_m).max(0.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct TransferLink {
    pub from_stop: StopId,
    pub to_stop: StopId,
    pub walk_time_s: f32,
    pub is_metro_interchange: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Depot {
    pub id: DepotId,
    pub name: String,
    pub mode: TransitMode,
    pub xy: MetersXY,
    pub capacity_vehicles: u32,
    /// Relative land-acquisition cost multiplier (`1.0` = industrial/suburb, `3.5` = dense CBD).
    pub land_cost_mult: f32,
    /// True if this depot already existed prior to new investment ($0 initial construction CAPEX).
    #[serde(default)]
    pub is_existing: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransitLine {
    pub id: LineId,
    pub name: String,
    pub color: [u8; 3],
    pub mode: TransitMode,
    pub lock_state: LockState,
    /// True if BRT/Tram claims a dedicated lane (immune to car traffic, reduces car lanes by 1).
    pub dedicated_lane: bool,
    /// True if Tram/BRT has Transit Signal Priority at signalized intersections.
    pub tsp_enabled: bool,
    pub is_loop: bool,
    pub forward_stops: Vec<StopId>,
    pub reverse_stops: Vec<StopId>,
    /// Directed road edges traversed in forward direction (surface Bus/BRT/Tram).
    pub forward_edges: Vec<EdgeId>,
    /// Directed road edges traversed in reverse direction (surface Bus/BRT/Tram).
    pub reverse_edges: Vec<EdgeId>,
    /// Precomputed 3D underground vertical alignment for Metro lines.
    pub metro_profile: Option<MetroVerticalProfile>,
    pub service: ServiceProfile,
    pub depot_id: Option<DepotId>,
    pub has_turnback_sidings: bool,
}

impl TransitLine {
    /// Estimates travel time in seconds along a directed surface edge list (including dwells).
    fn surface_edges_time_s(&self, world: &CityWorld, edges: &[EdgeId], num_stops: usize) -> f32 {
        let spec = self.mode.spec();
        let mut total = 0.0f32;
        let num_e = world.graph.num_edges();
        for &e in edges {
            let ei = e.as_usize();
            if ei >= num_e {
                continue;
            }
            let road_v = world.graph.edge_max_speed_mps[ei].min(spec.cruise_speed_mps);
            let green = if self.tsp_enabled {
                (world.graph.edge_green_ratio[ei] + 0.35).min(1.0)
            } else {
                world.graph.edge_green_ratio[ei]
            };
            let signal_delay = if green < 0.99 {
                (1.0 - green) * 14.0
            } else {
                0.0
            };
            total += world.graph.edge_length_m[ei] / road_v.max(2.0) + signal_delay;
        }
        total + (num_stops.saturating_sub(1) as f32) * spec.dwell_time_s
    }

    /// Estimates one-way run time in seconds under free-flow conditions (including dwells).
    pub fn free_flow_one_way_time_s(&self, world: &CityWorld, stops: &[Station]) -> f32 {
        let spec = self.mode.spec();
        if self.mode == TransitMode::Metro {
            let mut total = 0.0f32;
            for w in self.forward_stops.windows(2) {
                let (Some(sa), Some(sb)) =
                    (stops.get(w[0].as_usize()), stops.get(w[1].as_usize()))
                else {
                    continue;
                };
                total += kinematic_segment_time_s(sa.xy.distance_to(sb.xy), &spec, None)
                    + spec.dwell_time_s;
            }
            total
        } else if !self.forward_edges.is_empty() {
            self.surface_edges_time_s(world, &self.forward_edges, self.forward_stops.len())
        } else {
            // Fallback straight-line kinematic estimate
            let mut total = 0.0f32;
            for w in self.forward_stops.windows(2) {
                let (Some(sa), Some(sb)) =
                    (stops.get(w[0].as_usize()), stops.get(w[1].as_usize()))
                else {
                    continue;
                };
                let dist = sa.xy.distance_to(sb.xy) * 1.25;
                total += kinematic_segment_time_s(dist, &spec, None) + spec.dwell_time_s;
            }
            total
        }
    }

    /// True directional round-trip free-flow running time (seconds) accounting for actual
    /// `forward_edges + reverse_edges` rather than blindly doubling the forward direction!
    pub fn round_trip_free_flow_time_s(&self, world: &CityWorld, stops: &[Station]) -> f32 {
        let fwd_s = self.free_flow_one_way_time_s(world, stops);
        if self.is_loop {
            return fwd_s;
        }
        if self.mode != TransitMode::Metro && !self.reverse_edges.is_empty() {
            let rev_s =
                self.surface_edges_time_s(world, &self.reverse_edges, self.reverse_stops.len());
            fwd_s + rev_s
        } else {
            2.0 * fwd_s
        }
    }

    /// One-way physical route length in meters.
    pub fn one_way_length_m(&self, world: &CityWorld, stops: &[Station]) -> f32 {
        if let Some(ref prof) = self.metro_profile {
            return prof.total_length_m;
        }
        if !self.forward_edges.is_empty() {
            return self
                .forward_edges
                .iter()
                .filter_map(|e| world.graph.edge_length_m.get(e.as_usize()))
                .sum();
        }
        self.forward_stops
            .windows(2)
            .filter_map(|w| {
                let sa = stops.get(w[0].as_usize())?;
                let sb = stops.get(w[1].as_usize())?;
                Some(sa.xy.distance_to(sb.xy))
            })
            .sum()
    }

    /// True directional round-trip operating length in meters (`forward + reverse` for surface modes).
    pub fn round_trip_length_m(&self, world: &CityWorld, stops: &[Station]) -> f32 {
        let fwd = self.one_way_length_m(world, stops);
        if self.is_loop {
            return fwd;
        }
        if self.mode != TransitMode::Metro && !self.reverse_edges.is_empty() {
            let rev: f32 = self
                .reverse_edges
                .iter()
                .filter_map(|e| world.graph.edge_length_m.get(e.as_usize()))
                .sum();
            fwd + rev
        } else {
            2.0 * fwd
        }
    }

    /// Computes `(peak_active_vehicles, total_fleet_including_spares)` from a round-trip cycle time
    /// accounting for 12% terminal layover recovery and maintenance spare ratio!
    pub fn fleet_requirement_from_round_trip(&self, round_trip_time_s: f32) -> (u32, u32) {
        let spec = self.mode.spec();
        let cycle_s = round_trip_time_s * (1.0 + spec.recovery_ratio);
        let peak_h = self.service.peak_headway_s.max(spec.min_headway_s) as f32;
        let peak_veh = (cycle_s / peak_h).ceil().max(1.0) as u32;
        let total_fleet = ((peak_veh as f32) * (1.0 + spec.spare_fleet_ratio)).ceil() as u32;
        (peak_veh, total_fleet)
    }

    /// Computes `(peak_active_vehicles, total_fleet_including_spares)` accounting for
    /// 12% terminal layover recovery and maintenance spare ratio!
    pub fn fleet_requirement(&self, one_way_time_s: f32) -> (u32, u32) {
        let rt = if self.is_loop {
            one_way_time_s
        } else {
            2.0 * one_way_time_s
        };
        self.fleet_requirement_from_round_trip(rt)
    }
}

/// Complete multi-modal public transit network overlay for a `CityWorld` scenario.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TransitNetwork {
    pub stops: Vec<Station>,
    pub lines: Vec<TransitLine>,
    pub depots: Vec<Depot>,
    pub transfers: Vec<TransferLink>,
    /// Enables optional bike/micromobility first/last-mile access (13.7 km/h up to 2.2 km).
    pub bike_access_enabled: bool,
    /// Enables Park-and-Ride catchment around suburban terminus stations.
    pub park_and_ride_enabled: bool,
}

struct WalkNodeItem {
    node: NodeId,
    xy: [f32; 2],
}

impl RTreeObject for WalkNodeItem {
    type Envelope = AABB<[f32; 2]>;
    fn envelope(&self) -> Self::Envelope {
        AABB::from_point(self.xy)
    }
}

impl PointDistance for WalkNodeItem {
    fn distance_2(&self, point: &[f32; 2]) -> f32 {
        let dx = self.xy[0] - point[0];
        let dy = self.xy[1] - point[1];
        dx * dx + dy * dy
    }
}

/// Computes a boolean mask of nodes belonging to the main strongly connected component (SCC)
/// of `required_access` edges via two fast BFS passes from the highest-degree public street node.
/// Prevents surface transit stops from snapping into disconnected one-way loops or cul-de-sacs!
fn main_scc_mask(world: &CityWorld, required_access: AccessMask) -> Vec<bool> {
    let g = &world.graph;
    let n = g.num_nodes();
    if n == 0 {
        return Vec::new();
    }

    // Build reverse adjacency for matching edges + pick highest-degree public arterial seed
    let mut rev_adj: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut out_deg = vec![0u32; n];
    let mut pub_deg = vec![0u32; n];
    for e in 0..g.num_edges() {
        if g.edge_access[e].intersects(required_access) {
            let s = g.edge_sources[e].as_usize();
            let t = g.edge_targets[e].as_usize();
            out_deg[s] += 1;
            if (g.edge_road_class[e] as u8) <= (core_types::RoadClass::Residential as u8) {
                pub_deg[s] += 1;
            }
            rev_adj[t].push(s);
        }
    }

    // Pick seed with best bidirectional connectivity near city center (highest `pub_deg + in_deg`)
    let mut best_seed = None;
    let mut best_score = 0u32;
    for u in 0..n {
        let in_d = rev_adj[u].len() as u32;
        if out_deg[u] > 0 && in_d > 0 {
            let sc = pub_deg[u] * 4 + out_deg[u] + in_d;
            if sc > best_score {
                best_score = sc;
                best_seed = Some(u);
            }
        }
    }
    let Some(seed) = best_seed else {
        return vec![false; n];
    };

    // Forward BFS from seed
    let mut fwd = vec![false; n];
    let mut q = std::collections::VecDeque::with_capacity(n / 4 + 16);
    fwd[seed] = true;
    q.push_back(seed);
    while let Some(u) = q.pop_front() {
        for e in g.outgoing_edge_range(NodeId::new(u as u32)) {
            if g.edge_access[e].intersects(required_access) {
                let v = g.edge_targets[e].as_usize();
                if !fwd[v] {
                    fwd[v] = true;
                    q.push_back(v);
                }
            }
        }
    }

    // Backward BFS from seed
    let mut bwd = vec![false; n];
    bwd[seed] = true;
    q.push_back(seed);
    while let Some(v) = q.pop_front() {
        for &u in &rev_adj[v] {
            if !bwd[u] {
                bwd[u] = true;
                q.push_back(u);
            }
        }
    }

    (0..n).map(|u| fwd[u] && bwd[u]).collect()
}

fn snap_with_scc_mask(
    world: &CityWorld,
    xy: MetersXY,
    required_access: AccessMask,
    in_scc: Option<&[bool]>,
) -> NodeId {
    let g = &world.graph;
    let n = g.num_nodes();
    if n == 0 {
        return NodeId::new(0);
    }

    let mut best_scc_pub = NodeId::new(0);
    let mut best_scc_pub_d2 = f32::INFINITY;
    let mut best_scc = NodeId::new(0);
    let mut best_scc_d2 = f32::INFINITY;
    let mut best_match = NodeId::new(0);
    let mut best_match_d2 = f32::INFINITY;
    let mut best_any = NodeId::new(0);
    let mut best_any_d2 = f32::INFINITY;

    for u in 0..n {
        let d2 = g.node_xy[u].distance_sq(xy);
        if d2 < best_any_d2 {
            best_any_d2 = d2;
            best_any = NodeId::new(u as u32);
        }
        let mut has_acc = false;
        let mut has_public = false;
        for e in g.outgoing_edge_range(NodeId::new(u as u32)) {
            if g.edge_access[e].intersects(required_access) {
                has_acc = true;
                if (g.edge_road_class[e] as u8) <= (core_types::RoadClass::Residential as u8) {
                    has_public = true;
                }
            }
        }
        if has_acc {
            if d2 < best_match_d2 {
                best_match_d2 = d2;
                best_match = NodeId::new(u as u32);
            }
            if let Some(scc) = in_scc {
                if scc[u] {
                    if d2 < best_scc_d2 {
                        best_scc_d2 = d2;
                        best_scc = NodeId::new(u as u32);
                    }
                    if has_public && d2 < best_scc_pub_d2 {
                        best_scc_pub_d2 = d2;
                        best_scc_pub = NodeId::new(u as u32);
                    }
                }
            }
        }
    }

    if in_scc.is_some() {
        if best_scc_pub_d2.is_finite() {
            return best_scc_pub;
        }
        if best_scc_d2.is_finite() {
            return best_scc;
        }
    }
    if best_match_d2.is_finite() {
        best_match
    } else {
        best_any
    }
}

/// Snaps a local ENU point to the nearest road graph node matching `required_access`.
/// For surface transit modes (Bus/BRT/Tram), prefers nodes inside the main bidirectional
/// strongly connected component (SCC) of public streets so every stop pair is mutually reachable!
pub fn snap_to_road_node(world: &CityWorld, xy: MetersXY, required_access: AccessMask) -> NodeId {
    let prefer_scc = !required_access.contains(AccessMask::WALK);
    let scc_buf = if prefer_scc {
        Some(main_scc_mask(world, required_access))
    } else {
        None
    };
    snap_with_scc_mask(world, xy, required_access, scc_buf.as_deref())
}

/// Estimates land-acquisition cost multiplier for a depot based on nearby building density.
pub fn estimate_depot_land_multiplier(world: &CityWorld, xy: MetersXY) -> f32 {
    let mut nearby_gfa = 0.0f32;
    let r2 = 250.0 * 250.0;
    for b in &world.buildings {
        if xy.distance_sq(b.centroid) <= r2 {
            nearby_gfa += b.footprint_area_m2 * b.levels.max(1.0);
        }
    }
    // Low-density / industrial edge ~1.0x; dense multi-story CBD up to 4.5x
    (1.0 + (nearby_gfa / 80_000.0)).clamp(1.0, 4.5)
}

/// Shortest street-edge path between consecutive surface stops (for Bus, BRT, Tram) obeying
/// mode access & soft grade penalties.
/// Returns `None` if ANY consecutive pair of distinct stops is unreachable on the road graph.
pub fn route_surface_edges(
    world: &CityWorld,
    mode: TransitMode,
    stop_nodes: &[NodeId],
) -> Option<Vec<EdgeId>> {
    if stop_nodes.len() < 2 {
        return Some(Vec::new());
    }
    let g = &world.graph;
    let n = g.num_nodes();
    let spec = mode.spec();
    let req_mask = match mode {
        TransitMode::Bus | TransitMode::Brt => AccessMask::BUS | AccessMask::CAR,
        TransitMode::Tram => AccessMask::TRAM | AccessMask::BUS | AccessMask::CAR,
        TransitMode::Metro => return Some(Vec::new()),
    };

    #[derive(Clone, Copy)]
    struct Item {
        cost: f32,
        node: usize,
    }
    impl PartialEq for Item {
        fn eq(&self, other: &Self) -> bool {
            self.cost.to_bits() == other.cost.to_bits() && self.node == other.node
        }
    }
    impl Eq for Item {}
    impl Ord for Item {
        fn cmp(&self, other: &Self) -> Ordering {
            other
                .cost
                .total_cmp(&self.cost)
                .then_with(|| other.node.cmp(&self.node))
        }
    }
    impl PartialOrd for Item {
        fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
            Some(self.cmp(other))
        }
    }

    let mut full_edges = Vec::new();
    // Generation-stamped goal-directed A* (admissible Euclidean lower bound since grade_pen>=1, width_pen>=1)
    // Eliminates O(N) `dist.fill(INFINITY)` resets per stop pair and prunes away-from-goal nodes (5-15x faster!).
    let mut dist = vec![f32::INFINITY; n];
    let mut seen_gen = vec![0u32; n];
    let mut parent_e = vec![EdgeId::INVALID; n];
    let mut heap = BinaryHeap::with_capacity(256);
    let mut gen = 0u32;

    for w in stop_nodes.windows(2) {
        if !w[0].is_valid() || !w[1].is_valid() {
            return None;
        }
        let s = w[0].as_usize();
        let t = w[1].as_usize();
        if s >= n || t >= n {
            return None;
        }
        if s == t {
            continue;
        }
        let t_xy = g.node_xy[t];

        // Two-pass A*:
        // Pass 1 strictly skips edges exceeding `spec.max_grade_pct` so a short illegal steep
        // shortcut can NEVER beat a legal-grade detour.
        // Pass 2 (fallback ONLY if disconnected in the legal-grade subgraph) allows over-grade
        // edges with a heavy 50x penalty so manual placement on steep hills still validates cleanly.
        let mut found = false;
        for strict_grade in [true, false] {
            gen = gen.wrapping_add(1);
            if gen == 0 {
                seen_gen.fill(0);
                gen = 1;
            }
            heap.clear();
            seen_gen[s] = gen;
            dist[s] = 0.0;
            heap.push(Item {
                cost: g.node_xy[s].distance_to(t_xy),
                node: s,
            });

            while let Some(Item { cost: f_u, node: u }) = heap.pop() {
                if u == t {
                    found = true;
                    break;
                }
                let du = dist[u];
                let h_u = g.node_xy[u].distance_to(t_xy);
                if f_u > du + h_u + 1e-3 {
                    continue;
                }
                for e in g.outgoing_edge_range(NodeId::new(u as u32)) {
                    if !g.edge_access[e].intersects(req_mask) {
                        continue;
                    }
                    let over_grade = g.edge_max_grade_pct[e] > spec.max_grade_pct;
                    if strict_grade && over_grade {
                        continue;
                    }
                    let v = g.edge_targets[e].as_usize();
                    let grade_pen = if over_grade { 50.0 } else { 1.0 };
                    let width_pen = if g.edge_width_m[e] < spec.min_road_width_m {
                        if matches!(mode, TransitMode::Tram | TransitMode::Brt) {
                            3.2
                        } else {
                            2.0
                        }
                    } else {
                        1.0
                    };
                    let class_pen = match g.edge_road_class[e] {
                        // Surface transit cannot place pedestrian stops on limited-access Motorways/Trunks
                        core_types::RoadClass::Motorway | core_types::RoadClass::Trunk => 6.0,
                        core_types::RoadClass::Primary
                        | core_types::RoadClass::Secondary
                        | core_types::RoadClass::Tertiary => 1.0,
                        core_types::RoadClass::Residential
                        | core_types::RoadClass::LivingStreet
                        | core_types::RoadClass::Service
                        | core_types::RoadClass::Track => {
                            if matches!(mode, TransitMode::Tram | TransitMode::Brt) {
                                1.8
                            } else {
                                1.35
                            }
                        }
                        _ => 2.5,
                    };
                    let step = g.edge_length_m[e] * grade_pen * width_pen * class_pen;
                    let cand = du + step;
                    let cur_v = if seen_gen[v] == gen {
                        dist[v]
                    } else {
                        f32::INFINITY
                    };
                    if cand < cur_v {
                        seen_gen[v] = gen;
                        dist[v] = cand;
                        parent_e[v] = EdgeId::new(e as u32);
                        let h_v = g.node_xy[v].distance_to(t_xy);
                        heap.push(Item {
                            cost: cand + h_v,
                            node: v,
                        });
                    }
                }
            }
            if found {
                break;
            }
        }

        if !found {
            return None;
        }

        let mut seg = Vec::new();
        let mut cur = t;
        while cur != s {
            let e = parent_e[cur];
            if !e.is_valid() {
                return None;
            }
            seg.push(e);
            cur = g.edge_sources[e.as_usize()].as_usize();
        }
        seg.reverse();
        full_edges.extend(seg);
    }

    Some(full_edges)
}

/// Precomputes the main strongly connected component mask for surface transit (`BUS | CAR | TRAM`)
/// ONCE per optimization run, eliminating O(E) SCC rebuilds inside every candidate line!
pub fn compute_surface_scc_mask(world: &CityWorld) -> Vec<bool> {
    main_scc_mask(world, AccessMask::BUS | AccessMask::CAR | AccessMask::TRAM)
}

/// Pre-routed, engineering-checked line template with auto-infilled intersection stops along
/// the actual street alignment. Inserted into candidate `TransitNetwork`s in ~15 µs (zero A*!).
#[derive(Debug, Clone)]
pub struct PrecomputedLineTemplate {
    pub mode: TransitMode,
    pub stop_xy: Vec<MetersXY>,
    pub stop_nodes: Vec<NodeId>,
    pub forward_edges: Vec<EdgeId>,
    pub reverse_edges: Vec<EdgeId>,
    pub length_m: f32,
    pub max_grade_pct: f32,
    pub min_curve_radius_m: f32,
    /// True if alignment obeys hard grade & curve engineering envelopes with no fatal errors.
    pub geometry_clean: bool,
    pub warning_count: u32,
}

/// Routes a clean corridor smoothly between 2–4 anchor points (e.g. `Start -> Hub -> End`),
/// then automatically places well-spaced stops along the actual routed street polyline at
/// peak-catchment intersections (guaranteeing every anchor/hub gets an exact stop!).
pub fn precompute_auto_spaced_line(
    world: &CityWorld,
    mode: TransitMode,
    anchors: &[MetersXY],
    scc_mask: Option<&[bool]>,
    node_catchment: Option<&[f32]>,
) -> Option<PrecomputedLineTemplate> {
    if anchors.len() < 2 {
        return None;
    }
    let spec = mode.spec();
    let target_spacing_m = match mode {
        TransitMode::Bus => 360.0f32,
        TransitMode::Tram => 430.0f32,
        TransitMode::Brt => 520.0f32,
        TransitMode::Metro => 850.0f32,
    };

    if mode == TransitMode::Metro {
        // Build smooth Metro stations along anchor polyline at ~850m spacing, preserving every anchor
        let mut stop_xy = Vec::new();
        for (seg_idx, w) in anchors.windows(2).enumerate() {
            let d = w[0].distance_to(w[1]);
            if d < 120.0 {
                continue;
            }
            if seg_idx == 0 || stop_xy.is_empty() {
                stop_xy.push(w[0]);
            }
            let n_segs = ((d / target_spacing_m).round() as usize).clamp(1, 10);
            for k in 1..=n_segs {
                let t = (k as f32) / (n_segs as f32);
                let pt = MetersXY::new(
                    w[0].x + t * (w[1].x - w[0].x),
                    w[0].y + t * (w[1].y - w[0].y),
                );
                if stop_xy
                    .last()
                    .map(|p| p.distance_to(pt) >= 350.0)
                    .unwrap_or(true)
                {
                    stop_xy.push(pt);
                }
            }
        }
        if stop_xy.len() < 2 {
            return None;
        }
        let length_m: f32 = stop_xy.windows(2).map(|w| w[0].distance_to(w[1])).sum();
        let snap_mask = AccessMask::WALK | AccessMask::CAR;
        let stop_nodes: Vec<NodeId> = stop_xy
            .iter()
            .map(|&xy| snap_with_scc_mask(world, xy, snap_mask, None))
            .collect();
        // Check Metro horizontal curve radius (must be >= 250m)
        let mut min_r = f32::INFINITY;
        for w in stop_xy.windows(3) {
            let v1x = w[1].x - w[0].x;
            let v1y = w[1].y - w[0].y;
            let v2x = w[2].x - w[1].x;
            let v2y = w[2].y - w[1].y;
            let l1 = (v1x * v1x + v1y * v1y).sqrt();
            let l2 = (v2x * v2x + v2y * v2y).sqrt();
            if l1 > 1.0 && l2 > 1.0 {
                let cos_t = ((v1x * v2x + v1y * v2y) / (l1 * l2)).clamp(-1.0, 1.0);
                if cos_t < 0.9999 {
                    let chord = 0.5 * l1.min(l2);
                    let r = chord * ((1.0 + cos_t).max(0.0) / (1.0 - cos_t).max(1e-6)).sqrt();
                    min_r = min_r.min(r);
                }
            }
        }
        let geometry_clean = min_r >= spec.min_curve_radius_m - 1.0;
        return Some(PrecomputedLineTemplate {
            mode,
            stop_xy,
            stop_nodes,
            forward_edges: Vec::new(),
            reverse_edges: Vec::new(),
            length_m,
            max_grade_pct: 3.5,
            min_curve_radius_m: min_r,
            geometry_clean,
            warning_count: if geometry_clean { 0 } else { 1 },
        });
    }

    // Surface mode (Bus / BRT / Tram): route smoothly along arterial boulevards between anchors!
    let snap_mask = AccessMask::BUS | AccessMask::CAR | AccessMask::TRAM;
    let local_scc;
    let scc_ref = match scc_mask {
        Some(m) => Some(m),
        None => {
            local_scc = main_scc_mask(world, snap_mask);
            Some(local_scc.as_slice())
        }
    };

    let mut anchor_nodes: Vec<NodeId> = Vec::with_capacity(anchors.len());
    for &xy in anchors {
        let nd = snap_with_scc_mask(world, xy, snap_mask, scc_ref);
        if nd.is_valid() && anchor_nodes.last().copied() != Some(nd) {
            anchor_nodes.push(nd);
        }
    }
    if anchor_nodes.len() < 2 {
        return None;
    }

    let forward_edges = route_surface_edges(world, mode, &anchor_nodes)?;
    if forward_edges.is_empty() {
        return None;
    }

    // Walk the actual routed forward street chain and build `(node, cumulative_dist_m, is_anchor)`
    let g = &world.graph;
    let mut chain: Vec<(NodeId, f32, bool)> = Vec::with_capacity(forward_edges.len() + 1);
    let mut anchor_cursor = 1usize;
    let start_n = g.edge_sources[forward_edges[0].as_usize()];
    chain.push((start_n, 0.0, true));
    let mut cum_d = 0.0f32;
    let mut max_grade = 0.0f32;
    let mut narrow_count = 0u32;

    for &e in &forward_edges {
        let ei = e.as_usize();
        cum_d += g.edge_length_m[ei];
        max_grade = max_grade.max(g.edge_max_grade_pct[ei]);
        if g.edge_width_m[ei] < spec.min_road_width_m {
            narrow_count += 1;
        }
        let tgt = g.edge_targets[ei];
        let is_anc = if anchor_cursor < anchor_nodes.len() && tgt == anchor_nodes[anchor_cursor] {
            anchor_cursor += 1;
            true
        } else {
            false
        };
        chain.push((tgt, cum_d, is_anc));
    }
    if let Some(last) = chain.last_mut() {
        last.2 = true;
    }

    // Auto-infill stops along `chain` between consecutive anchors at `target_spacing_m`,
    // choosing the highest-catchment intersection node within each window!
    let mut stop_nodes: Vec<NodeId> = Vec::new();
    let mut stop_xy: Vec<MetersXY> = Vec::new();
    let anchor_positions: Vec<usize> = chain
        .iter()
        .enumerate()
        .filter_map(|(i, &(_, _, is_a))| is_a.then_some(i))
        .collect();

    let node_score = |nid: NodeId| -> f32 {
        let u = nid.as_usize();
        let catch = node_catchment
            .and_then(|c| c.get(u).copied())
            .unwrap_or(0.0);
        // Strongly prefer bidirectional intersections so reverse-direction routing avoids one-way detours!
        let mut car_outs = 0u32;
        let mut has_bidir = false;
        for e in g.outgoing_edge_range(nid) {
            if g.edge_access[e].intersects(snap_mask) {
                car_outs += 1;
                let v = g.edge_targets[e];
                if !has_bidir {
                    for e2 in g.outgoing_edge_range(v) {
                        if g.edge_targets[e2] == nid && g.edge_access[e2].intersects(snap_mask) {
                            has_bidir = true;
                            break;
                        }
                    }
                }
            }
        }
        catch + (car_outs as f32) * 30.0 + if has_bidir { 600.0 } else { 0.0 }
    };

    for seg in anchor_positions.windows(2) {
        let i0 = seg[0];
        let i1 = seg[1];
        let d0 = chain[i0].1;
        let d1 = chain[i1].1;
        if stop_nodes.is_empty() {
            let n0 = chain[i0].0;
            stop_nodes.push(n0);
            stop_xy.push(g.node_xy[n0.as_usize()]);
        }
        let seg_len = d1 - d0;
        let n_bins = ((seg_len / target_spacing_m).round() as usize).max(1);
        if n_bins >= 2 {
            let bin_step = seg_len / (n_bins as f32);
            let win_half = (bin_step * 0.28).min(110.0);
            for k in 1..n_bins {
                let target_d = d0 + (k as f32) * bin_step;
                let mut best_idx = None;
                let mut best_sc = f32::NEG_INFINITY;
                for ci in (i0 + 1)..i1 {
                    let cd = chain[ci].1;
                    if (cd - target_d).abs() <= win_half {
                        let sc = node_score(chain[ci].0) - (cd - target_d).abs() * 0.15;
                        if sc > best_sc {
                            best_sc = sc;
                            best_idx = Some(ci);
                        }
                    }
                }
                if let Some(bi) = best_idx {
                    let nd = chain[bi].0;
                    let xy = g.node_xy[nd.as_usize()];
                    if stop_xy
                        .last()
                        .map(|p| p.distance_to(xy) >= spec.min_station_spacing_m * 0.72)
                        .unwrap_or(true)
                        && xy.distance_to(g.node_xy[chain[i1].0.as_usize()])
                            >= spec.min_station_spacing_m * 0.65
                    {
                        stop_nodes.push(nd);
                        stop_xy.push(xy);
                    }
                }
            }
        }
        let n_end = chain[i1].0;
        let xy_end = g.node_xy[n_end.as_usize()];
        if stop_nodes.last().copied() != Some(n_end) {
            stop_nodes.push(n_end);
            stop_xy.push(xy_end);
        }
    }

    if stop_nodes.len() < 2 {
        return None;
    }

    // Route reverse edges directly through `rev_stop_nodes` so BOTH directions visit every stop cleanly!
    let mut rev_stop_nodes = stop_nodes.clone();
    rev_stop_nodes.reverse();
    let reverse_edges = route_surface_edges(world, mode, &rev_stop_nodes)?;
    if reverse_edges.is_empty() {
        return None;
    }
    let mut reverse_length_m = 0.0f32;
    for &e in &reverse_edges {
        let ei = e.as_usize();
        reverse_length_m += g.edge_length_m[ei];
        max_grade = max_grade.max(g.edge_max_grade_pct[ei]);
    }
    // Reject extreme one-way loop detours (e.g., 1.8km forward vs 34km reverse on one-way perimeters!)
    if reverse_length_m > cum_d * 1.45 {
        return None;
    }

    // Check surface chord curvature on the actual forward street polyline (Warning only, matches validator.rs!)
    let poly: Vec<MetersXY> = chain.iter().map(|&(nd, _, _)| g.node_xy[nd.as_usize()]).collect();
    let (min_r, _) = crate::validator::min_surface_chord_radius_m(&poly, 30.0);
    let grade_ok = max_grade <= spec.max_grade_pct + 0.05;
    let curve_ok = min_r >= spec.min_curve_radius_m;
    let mut warnings = 0u32;
    if !curve_ok {
        warnings += 1;
    }
    if narrow_count > (forward_edges.len() as u32 / 3).max(2) {
        warnings += 1;
    }

    Some(PrecomputedLineTemplate {
        mode,
        stop_xy,
        stop_nodes,
        forward_edges,
        reverse_edges,
        length_m: cum_d,
        max_grade_pct: max_grade,
        min_curve_radius_m: min_r,
        geometry_clean: grade_ok,
        warning_count: warnings,
    })
}

impl TransitNetwork {
    /// Adds a new line from clicked/specified waypoints, automatically snapping stops,
    /// computing 3D Metro vertical alignment (with >=7m crossing separation!) or street edges,
    /// Checks structural index consistency of stops, lines, edges, and transfers against `world`.
    pub fn check_consistency(&self, world: &CityWorld) -> Result<(), TransitError> {
        let num_nodes = world.graph.num_nodes();
        let num_edges = world.graph.num_edges();
        let num_stops = self.stops.len();

        for (idx, st) in self.stops.iter().enumerate() {
            if st.id.as_usize() != idx {
                return Err(TransitError::InvalidNetwork(format!(
                    "stop index mismatch at {}: id={}",
                    idx, st.id.0
                )));
            }
            if !st.xy.x.is_finite() || !st.xy.y.is_finite() {
                return Err(TransitError::InvalidNetwork(format!(
                    "stop '{}' has non-finite coordinates",
                    st.name
                )));
            }
            if st.snapped_node.as_usize() >= num_nodes && num_nodes > 0 {
                return Err(TransitError::InvalidNetwork(format!(
                    "stop '{}' snapped_node {} out of bounds (nodes={})",
                    st.name, st.snapped_node.0, num_nodes
                )));
            }
        }

        for line in &self.lines {
            if line.forward_stops.len() > u16::MAX as usize
                || line.reverse_stops.len() > u16::MAX as usize
            {
                return Err(TransitError::InvalidNetwork(format!(
                    "line '{}' exceeds u16 stop limit",
                    line.name
                )));
            }
            for &sid in line.forward_stops.iter().chain(line.reverse_stops.iter()) {
                if sid.as_usize() >= num_stops {
                    return Err(TransitError::InvalidNetwork(format!(
                        "line '{}' references invalid stop {}",
                        line.name, sid.0
                    )));
                }
            }
            for &eid in line.forward_edges.iter().chain(line.reverse_edges.iter()) {
                if eid.as_usize() >= num_edges {
                    return Err(TransitError::InvalidNetwork(format!(
                        "line '{}' references invalid edge {}",
                        line.name, eid.0
                    )));
                }
            }
        }

        for tr in &self.transfers {
            if tr.from_stop.as_usize() >= num_stops || tr.to_stop.as_usize() >= num_stops {
                return Err(TransitError::InvalidNetwork(
                    "transfer link references out-of-bounds stop".into(),
                ));
            }
            if !tr.walk_time_s.is_finite() || tr.walk_time_s < 0.0 {
                return Err(TransitError::InvalidNetwork(
                    "transfer link has negative or non-finite walk_time_s".into(),
                ));
            }
        }

        Ok(())
    }

    /// Shared Metro vertical-profile solver enforcing >= 8.5m vertical separation against ALL
    /// existing Metro stations, mid-span 2D crossings, AND close parallel/collinear approaches (<= 18m)!
    /// Used identically by BOTH manual `add_line_from_waypoints_opts` and cached `add_precomputed_line`.
    fn solve_metro_profile_against_existing(
        &self,
        world: &CityWorld,
        waypoints: &[MetersXY],
    ) -> (MetroVerticalProfile, Vec<f32>) {
        let mut station_depths = vec![0.0f32; waypoints.len()];
        let mut min_depths = vec![9.0f32; waypoints.len()];
        for (wi, &wxy) in waypoints.iter().enumerate() {
            for existing_stop in &self.stops {
                if existing_stop.mode == TransitMode::Metro
                    && existing_stop.xy.distance_to(wxy) < 130.0
                {
                    min_depths[wi] = min_depths[wi].max(existing_stop.depth_m() + 8.5);
                }
            }
        }

        let mut crossing_ceilings: Vec<(f32, f32)> = Vec::new();
        let mut cum_d = 0.0f32;
        for seg in 0..(waypoints.len().saturating_sub(1)) {
            let a0 = waypoints[seg];
            let a1 = waypoints[seg + 1];
            let seg_len = a0.distance_to(a1).max(1.0);
            let dx = a1.x - a0.x;
            let dy = a1.y - a0.y;
            let len2 = (dx * dx + dy * dy).max(1.0);
            for existing in &self.lines {
                if existing.mode != TransitMode::Metro {
                    continue;
                }
                let Some(ref ex_prof) = existing.metro_profile else {
                    continue;
                };
                for w in ex_prof.samples.windows(2) {
                    let b0 = MetersXY::new(w[0].x, w[0].y);
                    let b1 = MetersXY::new(w[1].x, w[1].y);
                    if let Some((ta, tb, _)) = segment_intersection_2d(a0, a1, b0, b1) {
                        let cross_dist = cum_d + ta * seg_len;
                        let ex_z = w[0].tunnel_z_m + tb * (w[1].tunnel_z_m - w[0].tunnel_z_m);
                        crossing_ceilings.push((cross_dist, ex_z - 8.5));
                    } else {
                        // Guard against tight twin-bore/collinear/parallel approaches (< 18m)
                        for &(pt, ex_z) in &[(b0, w[0].tunnel_z_m), (b1, w[1].tunnel_z_m)] {
                            let t_proj =
                                (((pt.x - a0.x) * dx + (pt.y - a0.y) * dy) / len2).clamp(0.0, 1.0);
                            let px = a0.x + t_proj * dx;
                            let py = a0.y + t_proj * dy;
                            let d2 = (pt.x - px) * (pt.x - px) + (pt.y - py) * (pt.y - py);
                            if d2 <= 18.0 * 18.0 {
                                crossing_ceilings.push((cum_d + t_proj * seg_len, ex_z - 8.5));
                            }
                        }
                    }
                }
            }
            cum_d += seg_len;
        }

        let prof = solve_metro_vertical_profile_with_crossings(
            world,
            waypoints,
            Some(&min_depths),
            &crossing_ceilings,
        );
        for sp in &prof.stations {
            if sp.station_idx < station_depths.len() {
                station_depths[sp.station_idx] = sp.depth_m;
            }
        }
        (prof, station_depths)
    }

    fn park_and_ride_eligible(mode: TransitMode, xy: MetersXY, center: MetersXY) -> bool {
        matches!(
            mode,
            TransitMode::Metro | TransitMode::Tram | TransitMode::Brt
        ) && xy.distance_to(center) >= 1500.0
    }

    /// Recompute terminal access when the user changes Park & Ride.
    pub fn sync_park_and_ride_stops(&mut self, center: MetersXY) {
        for stop in &mut self.stops {
            stop.is_park_and_ride = false;
        }
        if self.park_and_ride_enabled {
            for line in &self.lines {
                for id in [line.forward_stops.first(), line.forward_stops.last()]
                    .into_iter()
                    .flatten()
                {
                    if let Some(stop) = self.stops.get_mut(id.as_usize()) {
                        stop.is_park_and_ride |=
                            Self::park_and_ride_eligible(line.mode, stop.xy, center);
                    }
                }
            }
        }
    }

    /// Adds a transit line from waypoints, optionally deferring `rebuild_transfers` for batch import.
    #[allow(clippy::too_many_arguments)]
    pub fn add_line_from_waypoints_opts(
        &mut self,
        world: &CityWorld,
        name: String,
        mode: TransitMode,
        waypoints: &[MetersXY],
        dedicated_lane: bool,
        tsp_enabled: bool,
        lock_state: LockState,
        color: Option<[u8; 3]>,
        rebuild_transfers_now: bool,
    ) -> Option<LineId> {
        if waypoints.len() < 2 {
            return None;
        }

        let next_raw_id = self
            .lines
            .iter()
            .map(|l| l.id.0.saturating_add(1))
            .max()
            .unwrap_or(0);
        let line_id = LineId::new(next_raw_id);

        let (metro_profile, station_depths) = if mode == TransitMode::Metro {
            let (prof, depths) = self.solve_metro_profile_against_existing(world, waypoints);
            (Some(prof), depths)
        } else {
            (None, vec![0.0f32; waypoints.len()])
        };

        let snap_mask = if mode == TransitMode::Metro {
            AccessMask::WALK | AccessMask::CAR
        } else {
            AccessMask::BUS | AccessMask::CAR | AccessMask::TRAM
        };

        let scc_buf = if !snap_mask.contains(AccessMask::WALK) {
            Some(main_scc_mask(world, snap_mask))
        } else {
            None
        };
        let stop_nodes: Vec<NodeId> = waypoints
            .iter()
            .map(|&xy| snap_with_scc_mask(world, xy, snap_mask, scc_buf.as_deref()))
            .collect();
        let mut rev_nodes = stop_nodes.clone();
        rev_nodes.reverse();

        // Validate surface street connectivity in BOTH directions BEFORE mutating `self.stops`!
        let (forward_edges, reverse_edges) = if mode.spec().uses_road_network {
            let fwd = route_surface_edges(world, mode, &stop_nodes)?;
            let rev = route_surface_edges(world, mode, &rev_nodes)?;
            (fwd, rev)
        } else {
            (Vec::new(), Vec::new())
        };

        let mut forward_stops = Vec::with_capacity(waypoints.len());
        for (idx, &xy) in waypoints.iter().enumerate() {
            let stop_id = StopId::new(self.stops.len() as u32);
            let surface_elev_m = world.dem.sample(xy);
            let depth = station_depths[idx];
            let platform_elev_m = surface_elev_m - depth;
            let snapped_node = stop_nodes[idx];
            let vertical_access_s = station_vertical_access_s(mode, depth);

            self.stops.push(Station {
                id: stop_id,
                name: format!("{name} #{}", idx + 1),
                xy,
                surface_elev_m,
                platform_elev_m,
                snapped_node,
                mode,
                vertical_access_s,
                is_park_and_ride: self.park_and_ride_enabled
                    && (idx == 0 || idx + 1 == waypoints.len())
                    && Self::park_and_ride_eligible(mode, xy, MetersXY::new(0.0, 0.0)),
            });
            forward_stops.push(stop_id);
        }

        let mut reverse_stops = forward_stops.clone();
        reverse_stops.reverse();

        // Auto-link to an existing depot of the same mode if present
        let depot_id = self.depots.iter().find(|d| d.mode == mode).map(|d| d.id);

        self.lines.push(TransitLine {
            id: line_id,
            name,
            color: color.unwrap_or_else(|| mode.default_color()),
            mode,
            lock_state,
            dedicated_lane: mode == TransitMode::Brt || dedicated_lane,
            tsp_enabled: matches!(mode, TransitMode::Tram | TransitMode::Brt) && tsp_enabled,
            is_loop: false,
            forward_stops,
            reverse_stops,
            forward_edges,
            reverse_edges,
            metro_profile,
            service: ServiceProfile::default_for(mode),
            depot_id,
            has_turnback_sidings: true,
        });

        if rebuild_transfers_now {
            self.rebuild_transfers();
        }
        Some(line_id)
    }

    /// Ultra-fast (~15 µs) insertion of a pre-routed `PrecomputedLineTemplate` into `self`
    /// with ZERO A* or SCC overhead! Solves Metro vertical profile crossing separation when needed,
    /// and optionally marks peripheral termini as Park-and-Ride hubs.
    #[allow(clippy::too_many_arguments)]
    pub fn add_precomputed_line(
        &mut self,
        world: &CityWorld,
        name: String,
        tpl: &PrecomputedLineTemplate,
        dedicated_lane: bool,
        tsp_enabled: bool,
        lock_state: LockState,
        color: Option<[u8; 3]>,
        core_hub_xy: Option<MetersXY>,
    ) -> Option<LineId> {
        let num_nodes = world.graph.num_nodes();
        let num_edges = world.graph.num_edges();
        if tpl.stop_xy.len() < 2
            || tpl.stop_xy.len() != tpl.stop_nodes.len()
            || tpl
                .stop_xy
                .iter()
                .any(|p| !p.x.is_finite() || !p.y.is_finite())
            || (num_nodes > 0 && tpl.stop_nodes.iter().any(|n| n.as_usize() >= num_nodes))
            || tpl
                .forward_edges
                .iter()
                .chain(tpl.reverse_edges.iter())
                .any(|e| e.as_usize() >= num_edges)
        {
            return None;
        }
        let mode = tpl.mode;
        let next_raw_id = self
            .lines
            .iter()
            .map(|l| l.id.0.saturating_add(1))
            .max()
            .unwrap_or(0);
        let line_id = LineId::new(next_raw_id);

        let (metro_profile, station_depths) = if mode == TransitMode::Metro {
            let (prof, depths) = self.solve_metro_profile_against_existing(world, &tpl.stop_xy);
            (Some(prof), depths)
        } else {
            (None, vec![0.0f32; tpl.stop_xy.len()])
        };

        let last_idx = tpl.stop_xy.len() - 1;
        let ref_xy = core_hub_xy.unwrap_or_else(|| MetersXY::new(0.0, 0.0));
        let mut forward_stops = Vec::with_capacity(tpl.stop_xy.len());
        for (idx, &xy) in tpl.stop_xy.iter().enumerate() {
            let stop_id = StopId::new(self.stops.len() as u32);
            let surface_elev_m = world.dem.sample(xy);
            let depth = station_depths[idx];
            let platform_elev_m = surface_elev_m - depth;
            let snapped_node = tpl.stop_nodes[idx];
            let vertical_access_s = station_vertical_access_s(mode, depth);
            let is_terminus = idx == 0 || idx == last_idx;
            let is_park_and_ride = self.park_and_ride_enabled
                && is_terminus
                && Self::park_and_ride_eligible(mode, xy, ref_xy);

            self.stops.push(Station {
                id: stop_id,
                name: format!("{name} #{}", idx + 1),
                xy,
                surface_elev_m,
                platform_elev_m,
                snapped_node,
                mode,
                vertical_access_s,
                is_park_and_ride,
            });
            forward_stops.push(stop_id);
        }
        let mut reverse_stops = forward_stops.clone();
        reverse_stops.reverse();

        self.lines.push(TransitLine {
            id: line_id,
            name,
            color: color.unwrap_or_else(|| mode.default_color()),
            mode,
            lock_state,
            dedicated_lane: mode == TransitMode::Brt || dedicated_lane,
            tsp_enabled: matches!(mode, TransitMode::Tram | TransitMode::Brt) && tsp_enabled,
            is_loop: false,
            forward_stops,
            reverse_stops,
            forward_edges: tpl.forward_edges.clone(),
            reverse_edges: tpl.reverse_edges.clone(),
            metro_profile,
            service: ServiceProfile::default_for(mode),
            depot_id: None,
            has_turnback_sidings: true,
        });
        Some(line_id)
    }

    /// and rebuilding inter-stop transfer links.
    #[allow(clippy::too_many_arguments)]
    pub fn add_line_from_waypoints(
        &mut self,
        world: &CityWorld,
        name: String,
        mode: TransitMode,
        waypoints: &[MetersXY],
        dedicated_lane: bool,
        tsp_enabled: bool,
        lock_state: LockState,
        color: Option<[u8; 3]>,
    ) -> Option<LineId> {
        self.add_line_from_waypoints_opts(
            world,
            name,
            mode,
            waypoints,
            dedicated_lane,
            tsp_enabled,
            lock_state,
            color,
            true,
        )
    }

    /// Adds a depot without auto-modifying any existing/locked lines (used by the optimizer).
    pub fn add_depot_raw(
        &mut self,
        world: &CityWorld,
        name: String,
        mode: TransitMode,
        xy: MetersXY,
        capacity_vehicles: u32,
        is_existing: bool,
    ) -> DepotId {
        let next_raw = self
            .depots
            .iter()
            .map(|d| d.id.0.saturating_add(1))
            .max()
            .unwrap_or(0);
        let id = DepotId::new(next_raw);
        let land_cost_mult = estimate_depot_land_multiplier(world, xy);
        self.depots.push(Depot {
            id,
            name,
            mode,
            xy,
            capacity_vehicles: if is_existing {
                capacity_vehicles
            } else {
                capacity_vehicles.max(5)
            },
            land_cost_mult,
            is_existing,
        });
        id
    }

    pub fn add_depot(
        &mut self,
        world: &CityWorld,
        name: String,
        mode: TransitMode,
        xy: MetersXY,
        capacity_vehicles: u32,
    ) -> DepotId {
        let id = self.add_depot_raw(world, name, mode, xy, capacity_vehicles, false);
        // Auto-assign unassigned unlocked lines of matching mode to this depot
        for line in &mut self.lines {
            if line.mode == mode && line.depot_id.is_none() && !line.lock_state.is_locked() {
                line.depot_id = Some(id);
            }
        }
        id
    }

    /// Rebuilds all pedestrian transfer links between stops within 280m walking distance.
    pub fn rebuild_transfers(&mut self) {
        self.transfers.clear();
        let n = self.stops.len();
        if n < 2 {
            return;
        }
        let max_walk_m = 280.0f32;
        let walk_mps = 1.25f32;

        let items: Vec<WalkNodeItem> = self
            .stops
            .iter()
            .map(|s| WalkNodeItem {
                node: NodeId::new(s.id.0),
                xy: [s.xy.x, s.xy.y],
            })
            .collect();
        let tree = RTree::bulk_load(items);

        let mut seen: BTreeMap<(u32, u32), TransferLink> = BTreeMap::new();
        for s in &self.stops {
            let env = AABB::from_corners(
                [s.xy.x - max_walk_m, s.xy.y - max_walk_m],
                [s.xy.x + max_walk_m, s.xy.y + max_walk_m],
            );
            for other_item in tree.locate_in_envelope_intersecting(&env) {
                let other_id = StopId::new(other_item.node.0);
                if other_id == s.id {
                    continue;
                }
                let o = &self.stops[other_id.as_usize()];
                let d = s.xy.distance_to(o.xy);
                if d > max_walk_m {
                    continue;
                }
                let is_metro_ic = s.mode == TransitMode::Metro && o.mode == TransitMode::Metro;
                let vert_diff = (s.platform_elev_m - o.platform_elev_m).abs();
                let walk_s = if is_metro_ic {
                    // Underground interchange corridor (horizontal + escalator level change)
                    45.0 + (d * 1.15) / walk_mps + vert_diff / ESCALATOR_VERTICAL_SPEED_MPS
                } else {
                    // Surface transfer (includes vertical egress/ingress of deep metro stations)
                    25.0 + (d * 1.25) / walk_mps
                        + s.depth_m() / ESCALATOR_VERTICAL_SPEED_MPS
                        + o.depth_m() / ESCALATOR_VERTICAL_SPEED_MPS
                };
                seen.insert(
                    (s.id.0, other_id.0),
                    TransferLink {
                        from_stop: s.id,
                        to_stop: other_id,
                        walk_time_s: walk_s,
                        is_metro_interchange: is_metro_ic,
                    },
                );
            }
        }
        self.transfers = seen.into_values().collect();
    }
}
