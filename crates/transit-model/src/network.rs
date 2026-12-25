use crate::error::TransitError;
use crate::metro_profile::{
    segment_intersection_2d, solve_metro_vertical_profile, MetroVerticalProfile,
};
use crate::modes::{
    kinematic_segment_time_s, station_vertical_access_s, TransitMode, ESCALATOR_VERTICAL_SPEED_MPS,
};
use core_types::junction::uniform_signal_delay_s;
use core_types::{AccessMask, CityWorld, DepotId, EdgeId, LineId, MetersXY, NodeId, StopId};
use rstar::{PointDistance, RTree, RTreeObject, AABB};
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BinaryHeap};

/// Green time a vehicle with signal priority gains, as a share of the cycle. Roughly halves the
/// red-phase wait, the upper end of what cities measure.
const TSP_GREEN_EXTENSION: f32 = 0.15;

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

    /// Built already, so it needs no investment.
    pub const fn is_existing(self) -> bool {
        matches!(self, Self::ExistingLocked | Self::ExistingEditable)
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

    /// Integrate the active timetable over a half-open interval within the service day.
    pub fn departures_between(&self, start: u32, end: u32) -> f32 {
        let bounds = [0, 19800, 23400, 34200, 57600, 68400, 82800, 86400];
        bounds
            .windows(2)
            .filter_map(|w| {
                let duration = end.min(w[1]).saturating_sub(start.max(w[0]));
                self.headway_at_s(w[0])
                    .map(|hw| duration as f32 / hw as f32)
            })
            .sum()
    }

    pub fn daily_departures_per_dir(&self) -> f32 {
        self.departures_between(0, 86400)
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
    /// True if this depot was auto-synthesized by the optimizer (eligible for orphan cleanup
    /// on subsequent optimization runs if unreferenced by any retained line).
    #[serde(default)]
    pub is_optimizer_generated: bool,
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
    /// Peak cycle before recovery and spares, computed with the scenario road times.
    #[serde(default)]
    pub planning_cycle_s: Option<f32>,
    /// One directional service pattern. Each run stores [arrival, departure]
    /// in seconds from midnight at each stop. Empty for frequency-based lines.
    #[serde(default)]
    pub timetable: Vec<Vec<[u32; 2]>>,
}

impl TransitLine {
    /// Cumulative stop times shared by routing, depot sizing and economics.
    /// Road delay is incremental to the vehicle's own running time. A queue
    /// on one segment cannot slow down a passenger riding another segment.
    pub fn direction_times_s(
        &self,
        world: &CityWorld,
        stops: &[Station],
        reverse: bool,
        road_time: impl Fn(usize) -> f32,
    ) -> Vec<f32> {
        let (ids, edges) = if reverse {
            (&self.reverse_stops, &self.reverse_edges)
        } else {
            (&self.forward_stops, &self.forward_edges)
        };
        let spec = self.mode.spec();
        let mut times = vec![0.; ids.len()];
        if !reverse && !self.timetable.is_empty() && ids.len() >= 2 {
            let mut valid_runs = 0u32;
            for run in &self.timetable {
                if run.len() != ids.len() {
                    continue;
                }
                valid_runs += 1;
                for (i, t) in run.iter().enumerate().skip(1) {
                    times[i] += t[0].saturating_sub(run[0][1]) as f32;
                }
            }
            if valid_runs > 0 {
                let inv = 1.0 / (valid_runs as f32);
                for t in times.iter_mut().skip(1) {
                    *t *= inv;
                }
                return times;
            }
        }
        if ids.len() < 2 {
            return times;
        }
        let g = &world.graph;
        let mut next = 1;
        let mut running = 0.;
        if self.mode != TransitMode::Metro {
            for &edge in edges {
                let e = edge.as_usize();
                if e >= g.num_edges() {
                    continue;
                }
                let speed = g.edge_max_speed_mps[e].min(spec.cruise_speed_mps).max(0.5);
                let signal_s = match g.signal_delay_s(edge) {
                    wait if wait > 0. && self.tsp_enabled => {
                        uniform_signal_delay_s(g.edge_green_ratio[e] + TSP_GREEN_EXTENSION)
                    }
                    wait => wait,
                };
                let delay = if self.dedicated_lane && g.edge_lanes[e] >= 2 {
                    0.
                } else if self.dedicated_lane
                    && matches!(self.mode, TransitMode::Tram | TransitMode::Brt)
                {
                    // Dedicated tram/BRT reservation along 1-lane-mapped divided avenues or
                    // signalized junctions suffers bounded intersection friction (<= 1 cycle)
                    // rather than sitting indefinitely in residential car spillback queues.
                    ((road_time(e) - g.free_flow_time_s(edge)).max(0.) * 0.20).min(35.0)
                } else {
                    (road_time(e) - g.free_flow_time_s(edge)).max(0.)
                };
                running += g.edge_length_m[e] / speed + signal_s + delay;
                if next < ids.len()
                    && stops
                        .get(ids[next].as_usize())
                        .is_some_and(|s| s.snapped_node == g.edge_targets[e])
                {
                    times[next] = running + next as f32 * spec.dwell_time_s;
                    next += 1;
                }
            }
        }
        if next == ids.len() {
            times[next - 1] = running + (next - 1) as f32 * spec.dwell_time_s;
            return times;
        }
        // Unsnapped shapes retain the full routed time, apportioned by
        // stop spacing. Metro and lines without shapes use kinematics.
        let mut weight = 0.;
        for (i, pair) in ids.windows(2).enumerate() {
            if let (Some(a), Some(b)) =
                (stops.get(pair[0].as_usize()), stops.get(pair[1].as_usize()))
            {
                let d = a.xy.distance_to(b.xy);
                weight += if running > 0. {
                    d.max(0.01)
                } else {
                    kinematic_segment_time_s(d, &spec, None)
                };
            }
            times[i + 1] = weight;
        }
        let scale = if running > 0. && weight > 0. {
            running / weight
        } else {
            1.
        };
        for (i, t) in times.iter_mut().enumerate() {
            *t = *t * scale + i as f32 * spec.dwell_time_s;
        }
        times
    }

    pub fn free_flow_one_way_time_s(&self, world: &CityWorld, stops: &[Station]) -> f32 {
        self.direction_times_s(world, stops, false, |_| 0.)
            .last()
            .copied()
            .unwrap_or(0.)
    }

    fn cycle_s(&self, world: &CityWorld, stops: &[Station], tt: &[f32]) -> f32 {
        let duration = |reverse| {
            self.direction_times_s(world, stops, reverse, |e| tt.get(e).copied().unwrap_or(0.))
                .last()
                .copied()
                .unwrap_or(0.)
        };
        duration(false) + if self.is_loop { 0. } else { duration(true) }
    }

    pub fn round_trip_free_flow_time_s(&self, world: &CityWorld, stops: &[Station]) -> f32 {
        self.cycle_s(world, stops, &[])
    }

    pub fn peak_cycle_s(
        &self,
        world: &CityWorld,
        stops: &[Station],
        period_tt: &[Vec<f32>],
    ) -> f32 {
        [1, 3]
            .into_iter()
            .filter_map(|p| period_tt.get(p))
            .map(|tt| self.cycle_s(world, stops, tt))
            .reduce(f32::max)
            .unwrap_or_else(|| self.round_trip_free_flow_time_s(world, stops))
    }

    pub fn planning_round_trip_s(&self, world: &CityWorld, stops: &[Station]) -> f32 {
        self.planning_cycle_s
            .unwrap_or_else(|| self.round_trip_free_flow_time_s(world, stops))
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
        if self.is_loop || self.reverse_stops.is_empty() {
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
        if !self.timetable.is_empty() {
            // Minimum simultaneous scheduled runs, without assuming interlining
            // or inventing a return trip for a directional GTFS pattern.
            let mut events = Vec::new();
            for run in &self.timetable {
                if let (Some(first), Some(last)) = (run.first(), run.last()) {
                    events.push((first[1], 1i32));
                    events.push((last[0].max(first[1] + 1), -1));
                }
            }
            events.sort_unstable();
            let (mut active, mut peak) = (0, 0);
            for (_, delta) in events {
                active += delta;
                peak = peak.max(active);
            }
            return (
                peak as u32,
                (peak as f32 * (1. + spec.spare_fleet_ratio)).ceil() as u32,
            );
        }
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
    snap_with_scc_mask_opts(world, xy, required_access, in_scc, false)
}

fn snap_with_scc_mask_opts(
    world: &CityWorld,
    xy: MetersXY,
    required_access: AccessMask,
    in_scc: Option<&[bool]>,
    prefer_arterial: bool,
) -> NodeId {
    let g = &world.graph;
    let n = g.num_nodes();
    if n == 0 {
        return NodeId::new(0);
    }

    let mut best_scc_art_bidir = NodeId::new(0);
    let mut best_scc_art_bidir_d2 = f32::INFINITY;
    let mut best_scc_bidir = NodeId::new(0);
    let mut best_scc_bidir_d2 = f32::INFINITY;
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
        let mut has_urban_public = false;
        let mut has_urban_bidir = false;
        let mut has_arterial_bidir = false;
        let mut distinct_urban_nbrs = 0u32;
        let mut first_nbr = NodeId::INVALID;
        for e in g.outgoing_edge_range(NodeId::new(u as u32)) {
            if g.edge_access[e].intersects(required_access) {
                has_acc = true;
                let rc = g.edge_road_class[e];
                // Public urban streets where transit stops & pedestrians can legally board
                // (strictly excluding limited-access Motorways and Trunks!)
                let is_arterial = matches!(
                    rc,
                    core_types::RoadClass::Primary
                        | core_types::RoadClass::Secondary
                        | core_types::RoadClass::Tertiary
                );
                let is_urban = is_arterial
                    || matches!(
                        rc,
                        core_types::RoadClass::Residential | core_types::RoadClass::LivingStreet
                    );
                if is_urban {
                    has_urban_public = true;
                    let tgt = g.edge_targets[e];
                    if first_nbr == NodeId::INVALID {
                        first_nbr = tgt;
                        distinct_urban_nbrs = 1;
                    } else if tgt != first_nbr {
                        distinct_urban_nbrs = distinct_urban_nbrs.saturating_add(1);
                    }
                    if g.edge_twins[e].is_valid() {
                        has_urban_bidir = true;
                        if is_arterial {
                            has_arterial_bidir = true;
                        }
                    }
                }
            }
        }
        // Reject degree-1 dead-end cul-de-sacs from preferred bidirectional snapping so transit
        // lines NEVER enter a dead-end stub and force a 180° U-turn at an anchor!
        let is_through = distinct_urban_nbrs >= 2;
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
                    if has_urban_public && d2 < best_scc_pub_d2 {
                        best_scc_pub_d2 = d2;
                        best_scc_pub = NodeId::new(u as u32);
                    }
                    if has_urban_bidir && is_through && d2 < best_scc_bidir_d2 {
                        best_scc_bidir_d2 = d2;
                        best_scc_bidir = NodeId::new(u as u32);
                    }
                    if has_arterial_bidir && is_through && d2 < best_scc_art_bidir_d2 {
                        best_scc_art_bidir_d2 = d2;
                        best_scc_art_bidir = NodeId::new(u as u32);
                    }
                }
            }
        }
    }

    if in_scc.is_some() {
        if prefer_arterial {
            // Corridor anchor mode (optimizer only): prefer bidirectional through-arterials
            // (Primary/Secondary/Tertiary, deg >= 2) within 240m, then any bidirectional through
            // urban street within 200m, so auto-generated corridors run smoothly on boulevards.
            if best_scc_art_bidir_d2 <= 240.0 * 240.0 {
                return best_scc_art_bidir;
            }
            if best_scc_bidir_d2 <= 200.0 * 200.0 {
                return best_scc_bidir;
            }
        }
        // Manual & GTFS stop snapping: stay faithfully on the nearest public-street SCC node
        // so hand-drawn stops and imported GTFS platforms are never dragged 200m+ away!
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
    route_surface_edges_with_preference(world, mode, stop_nodes, None)
}

fn route_surface_edges_with_preference(
    world: &CityWorld,
    mode: TransitMode,
    stop_nodes: &[NodeId],
    preferred_edges: Option<&std::collections::HashSet<EdgeId>>,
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
        /// Directed incoming-edge state (`0..m`), or `m` for the segment start state at `s`.
        state: usize,
    }
    impl PartialEq for Item {
        fn eq(&self, other: &Self) -> bool {
            self.cost.to_bits() == other.cost.to_bits() && self.state == other.state
        }
    }
    impl Eq for Item {}
    impl Ord for Item {
        fn cmp(&self, other: &Self) -> Ordering {
            other
                .cost
                .total_cmp(&self.cost)
                .then_with(|| other.state.cmp(&self.state))
        }
    }
    impl PartialOrd for Item {
        fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
            Some(self.cmp(other))
        }
    }

    let m = g.num_edges();
    let start_state = m;
    let mut full_edges = Vec::new();
    let mut prev_seg_edge: Option<EdgeId> = None;
    // Generation-stamped edge-state A* (`0..m` = arrived via directed edge `e`, `m` = start at `s`).
    // Admissible and optimal for turn-dependent costs & U-turn bans because each incoming edge
    // carries its own independent label and can never be pruned by a worse-turning approach!
    let mut dist = vec![f32::INFINITY; m + 1];
    let mut seen_gen = vec![0u32; m + 1];
    let mut parent_state = vec![u32::MAX; m + 1];
    let mut heap = BinaryHeap::with_capacity(256);
    let mut gen = 0u32;

    let edge_dir = |e: usize| -> Option<(f32, f32)> {
        let a = g.node_xy[g.edge_sources[e].as_usize()];
        let b = g.node_xy[g.edge_targets[e].as_usize()];
        let dx = b.x - a.x;
        let dy = b.y - a.y;
        let len = (dx * dx + dy * dy).sqrt();
        (len > 1e-3).then_some((dx / len, dy / len))
    };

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

        // Two-pass edge-state A*:
        // Pass 1 strictly skips edges exceeding `spec.max_grade_pct` and immediate 180° U-turns
        // so a short illegal steep/hairpin shortcut can NEVER beat a clean arterial route.
        // Pass 2 (fallback ONLY if disconnected in the strict subgraph) allows them with heavy penalties
        // so manual placement on steep hills or dead-end spurs still validates cleanly.
        let mut found_state: Option<usize> = None;
        for strict_pass in [true, false] {
            gen = gen.wrapping_add(1);
            if gen == 0 {
                seen_gen.fill(0);
                gen = 1;
            }
            heap.clear();
            seen_gen[start_state] = gen;
            dist[start_state] = 0.0;
            parent_state[start_state] = u32::MAX;
            heap.push(Item {
                cost: g.node_xy[s].distance_to(t_xy),
                state: start_state,
            });

            while let Some(Item {
                cost: f_u,
                state: st,
            }) = heap.pop()
            {
                let u = if st == start_state {
                    s
                } else {
                    g.edge_targets[st].as_usize()
                };
                if u == t {
                    found_state = Some(st);
                    break;
                }
                let du = dist[st];
                let h_u = g.node_xy[u].distance_to(t_xy);
                if f_u > du + h_u + 1e-3 {
                    continue;
                }
                let incoming_e = if st == start_state {
                    prev_seg_edge
                } else {
                    Some(EdgeId::new(st as u32))
                };
                let in_dir = incoming_e.and_then(|pe| edge_dir(pe.as_usize()));

                for e in g.outgoing_edge_range(NodeId::new(u as u32)) {
                    if !g.edge_access[e].intersects(req_mask) {
                        continue;
                    }
                    let over_grade = g.edge_max_grade_pct[e] > spec.max_grade_pct;
                    if strict_pass && over_grade {
                        continue;
                    }
                    let is_uturn = incoming_e.is_some_and(|pe| {
                        let pe_idx = pe.as_usize();
                        g.edge_twins[e] == pe || g.edge_sources[pe_idx] == g.edge_targets[e]
                    });
                    if strict_pass && is_uturn {
                        continue;
                    }
                    let turn_pen_m = if is_uturn {
                        450.0
                    } else if let (Some((ux, uy)), Some((vx, vy))) = (in_dir, edge_dir(e)) {
                        let dot = (ux * vx + uy * vy).clamp(-1.0, 1.0);
                        // On strict pass for Tram/BRT, forbid extreme acute hairpins (>120°, dot < -0.50)
                        // so edge-state A* routes smoothly around arterial corners instead of tight switchbacks!
                        if strict_pass
                            && matches!(mode, TransitMode::Tram | TransitMode::Brt)
                            && dot < -0.50
                        {
                            continue;
                        }
                        if dot < -0.25 {
                            // Acute switchback (> 104° deflection): strongly avoid for surface rail/BRT
                            match mode {
                                TransitMode::Tram => 280.0,
                                TransitMode::Brt => 180.0,
                                _ => 60.0,
                            }
                        } else if dot < 0.25 {
                            // ~90° intersection turn: gentle preference for continuing straight on arterials
                            match mode {
                                TransitMode::Tram => 45.0,
                                TransitMode::Brt => 25.0,
                                _ => 10.0,
                            }
                        } else {
                            0.0
                        }
                    } else {
                        0.0
                    };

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
                    let off_corridor_pen = match preferred_edges {
                        Some(pref) if !pref.contains(&EdgeId::new(e as u32)) => 1.25,
                        _ => 1.0,
                    };
                    let step =
                        g.edge_length_m[e] * grade_pen * width_pen * class_pen * off_corridor_pen
                            + turn_pen_m;
                    let cand = du + step;
                    let cur_e = if seen_gen[e] == gen {
                        dist[e]
                    } else {
                        f32::INFINITY
                    };
                    if cand < cur_e {
                        seen_gen[e] = gen;
                        dist[e] = cand;
                        parent_state[e] = st as u32;
                        let h_v = g.node_xy[v].distance_to(t_xy);
                        heap.push(Item {
                            cost: cand + h_v,
                            state: e,
                        });
                    }
                }
            }
            if found_state.is_some() {
                break;
            }
        }

        let Some(mut cur_st) = found_state else {
            return None;
        };

        let mut seg = Vec::new();
        while cur_st != start_state {
            if cur_st >= m {
                return None;
            }
            seg.push(EdgeId::new(cur_st as u32));
            let prev = parent_state[cur_st];
            if prev == u32::MAX {
                return None;
            }
            cur_st = prev as usize;
        }
        seg.reverse();
        if let Some(&last_e) = seg.last() {
            prev_seg_edge = Some(last_e);
        }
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
    /// Ordered stop nodes along `reverse_edges`: reuses exact `stop_nodes` on 2-way streets,
    /// and pairs opposite-carriageway platform nodes on divided boulevards / one-way couplets.
    pub reverse_stop_nodes: Vec<NodeId>,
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
        let mut is_anchor = Vec::new();
        for (seg_idx, w) in anchors.windows(2).enumerate() {
            let d = w[0].distance_to(w[1]);
            if d < 120.0 {
                continue;
            }
            if seg_idx == 0 || stop_xy.is_empty() {
                stop_xy.push(w[0]);
                is_anchor.push(true);
            }
            let n_segs = ((d / target_spacing_m).round() as usize).clamp(1, 10);
            for k in 1..=n_segs {
                let t = (k as f32) / (n_segs as f32);
                let pt = MetersXY::new(
                    w[0].x + t * (w[1].x - w[0].x),
                    w[0].y + t * (w[1].y - w[0].y),
                );
                let is_end_anchor = k == n_segs;
                if is_end_anchor
                    || stop_xy
                        .last()
                        .map(|p| p.distance_to(pt) >= 350.0)
                        .unwrap_or(true)
                {
                    if is_end_anchor
                        && !is_anchor.last().copied().unwrap_or(false)
                        && stop_xy
                            .last()
                            .map(|p| p.distance_to(pt) < 180.0)
                            .unwrap_or(false)
                    {
                        // Replace nearby infill (never another anchor!) so hub transfers stay pinned!
                        *stop_xy.last_mut().unwrap() = pt;
                        *is_anchor.last_mut().unwrap() = true;
                    } else {
                        stop_xy.push(pt);
                        is_anchor.push(is_end_anchor);
                    }
                }
            }
        }
        if stop_xy.len() < 2 {
            return None;
        }
        // Smooth sharp interior non-anchor corners on 3+ anchor Metro spines (Chaikin relaxation
        // only at non-anchor vertices whose raw deflection would violate R >= 250m) so curved
        // demand axes remain tunnelable WITHOUT drifting interchange stations off hubs!
        if stop_xy.len() >= 3 {
            for _ in 0..2 {
                let mut adjusted = stop_xy.clone();
                let mut changed = false;
                for i in 1..(stop_xy.len() - 1) {
                    if is_anchor[i] {
                        continue;
                    }
                    let v1x = stop_xy[i].x - stop_xy[i - 1].x;
                    let v1y = stop_xy[i].y - stop_xy[i - 1].y;
                    let v2x = stop_xy[i + 1].x - stop_xy[i].x;
                    let v2y = stop_xy[i + 1].y - stop_xy[i].y;
                    let l1 = (v1x * v1x + v1y * v1y).sqrt();
                    let l2 = (v2x * v2x + v2y * v2y).sqrt();
                    if l1 > 1.0 && l2 > 1.0 {
                        let cos_t = ((v1x * v2x + v1y * v2y) / (l1 * l2)).clamp(-1.0, 1.0);
                        if cos_t < 0.9999 {
                            let chord = 0.5 * l1.min(l2);
                            let r =
                                chord * ((1.0 + cos_t).max(0.0) / (1.0 - cos_t).max(1e-6)).sqrt();
                            if r < spec.min_curve_radius_m {
                                adjusted[i] = MetersXY::new(
                                    0.25 * stop_xy[i - 1].x
                                        + 0.50 * stop_xy[i].x
                                        + 0.25 * stop_xy[i + 1].x,
                                    0.25 * stop_xy[i - 1].y
                                        + 0.50 * stop_xy[i].y
                                        + 0.25 * stop_xy[i + 1].y,
                                );
                                changed = true;
                            }
                        }
                    }
                }
                stop_xy = adjusted;
                if !changed {
                    break;
                }
            }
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
        let reverse_stop_nodes: Vec<NodeId> = stop_nodes.iter().rev().copied().collect();
        return Some(PrecomputedLineTemplate {
            mode,
            stop_xy,
            stop_nodes,
            reverse_stop_nodes,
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
        let nd = snap_with_scc_mask_opts(world, xy, snap_mask, scc_ref, true);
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

    let node_score = |ci: usize| -> f32 {
        let nid = chain[ci].0;
        let u = nid.as_usize();
        let catch = node_catchment
            .and_then(|c| c.get(u).copied())
            .unwrap_or(0.0);
        // Strongly prefer stops lying directly on bidirectional forward-corridor edges!
        let on_bidir_corridor = ci > 0
            && ci < forward_edges.len()
            && g.edge_twins[forward_edges[ci - 1].as_usize()].is_valid()
            && g.edge_twins[forward_edges[ci].as_usize()].is_valid();
        let mut car_outs = 0u32;
        for e in g.outgoing_edge_range(nid) {
            if g.edge_access[e].intersects(snap_mask) {
                car_outs += 1;
            }
        }
        catch + (car_outs as f32) * 30.0 + if on_bidir_corridor { 2500.0 } else { 0.0 }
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
                        let sc = node_score(ci) - (cd - target_d).abs() * 0.15;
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

    // Construct the return path cleanly along the exact same arterial corridor:
    // 1. If every forward edge has a valid opposite twin with mode access (pure 2-way arterial),
    //    mirror the twin chain directly in O(L) with 0m lateral offset and identical smooth geometry.
    // 2. Otherwise (divided boulevards, downtown one-way couplets, roundabouts), route continuously
    //    between reversed anchors (skipping 1-way intermediate hub carriageways) with a 1.25x
    //    off-corridor penalty on non-twin edges so A* stays glued to 2-way sections while gliding
    //    smoothly onto the paired inbound carriageway without intermediate stop-locking U-turns!
    let mode_req_mask = match mode {
        TransitMode::Bus | TransitMode::Brt => AccessMask::BUS | AccessMask::CAR,
        TransitMode::Tram => AccessMask::TRAM | AccessMask::BUS | AccessMask::CAR,
        TransitMode::Metro => snap_mask,
    };
    let all_twins_valid = forward_edges.iter().all(|&e| {
        let tw = g.edge_twins[e.as_usize()];
        tw.is_valid() && g.edge_access[tw.as_usize()].intersects(mode_req_mask)
    });
    let reverse_edges = if all_twins_valid {
        forward_edges
            .iter()
            .rev()
            .map(|&e| g.edge_twins[e.as_usize()])
            .collect::<Vec<_>>()
    } else {
        let preferred_twins: std::collections::HashSet<EdgeId> = forward_edges
            .iter()
            .filter_map(|&e| {
                let tw = g.edge_twins[e.as_usize()];
                (tw.is_valid() && g.edge_access[tw.as_usize()].intersects(mode_req_mask))
                    .then_some(tw)
            })
            .collect();
        let mut rev_anchors: Vec<NodeId> = Vec::with_capacity(anchor_positions.len());
        for (k, &ci) in anchor_positions.iter().enumerate().rev() {
            let nid = chain[ci].0;
            let is_endpoint = k == 0 || k + 1 == anchor_positions.len();
            let on_bidir_corridor = ci > 0
                && ci < forward_edges.len()
                && g.edge_twins[forward_edges[ci - 1].as_usize()].is_valid()
                && g.edge_twins[forward_edges[ci].as_usize()].is_valid();
            if is_endpoint || on_bidir_corridor {
                if rev_anchors.last().copied() != Some(nid) {
                    rev_anchors.push(nid);
                }
            }
        }
        if rev_anchors.len() < 2 {
            return None;
        }
        route_surface_edges_with_preference(world, mode, &rev_anchors, Some(&preferred_twins))?
    };
    if reverse_edges.is_empty() {
        return None;
    }
    let mut reverse_length_m = 0.0f32;
    for &e in &reverse_edges {
        let ei = e.as_usize();
        reverse_length_m += g.edge_length_m[ei];
        max_grade = max_grade.max(g.edge_max_grade_pct[ei]);
    }
    // Reject extreme one-way loop detours in either direction while permitting real civic rings & divided boulevards
    if reverse_length_m > cum_d * 1.65 || cum_d > reverse_length_m * 1.65 {
        return None;
    }
    // Project outbound stops monotonically onto the actual `reverse_edges` node chain FIRST,
    // then verify BOTH reverse-edge proximity AND actual paired inbound platform distances
    // (supports divided boulevards and 250–340m civic rings while rejecting 400m+ one-way detours
    // or stops whose monotonic platform pairing drifts far away!).
    let mut rev_chain: Vec<NodeId> = Vec::with_capacity(reverse_edges.len() + 1);
    rev_chain.push(g.edge_sources[reverse_edges[0].as_usize()]);
    for &e in &reverse_edges {
        rev_chain.push(g.edge_targets[e.as_usize()]);
    }
    let mut reverse_stop_nodes: Vec<NodeId> = Vec::with_capacity(stop_nodes.len());
    let mut rev_cursor = 0usize;
    let rev_last = rev_chain.len() - 1;
    let mut sum_pair_offset_m = 0.0f32;
    let mut max_pair_offset_m = 0.0f32;
    for i in (0..stop_nodes.len()).rev() {
        let chosen_pos = if i + 1 == stop_nodes.len() {
            0
        } else if i == 0 {
            rev_last
        } else {
            let fwd_nid = stop_nodes[i];
            let sxy = stop_xy[i];
            if let Some(rel) = rev_chain[rev_cursor..=rev_last]
                .iter()
                .position(|&n| n == fwd_nid)
            {
                rev_cursor + rel
            } else {
                let mut best_pos = rev_cursor;
                let mut best_d2 = f32::INFINITY;
                for (pos, &rn) in rev_chain.iter().enumerate().skip(rev_cursor) {
                    let d2 = g.node_xy[rn.as_usize()].distance_sq(sxy);
                    if d2 < best_d2 {
                        best_d2 = d2;
                        best_pos = pos;
                    }
                }
                best_pos
            }
        };
        rev_cursor = chosen_pos;
        let rn = rev_chain[chosen_pos];
        let pair_d = g.node_xy[rn.as_usize()].distance_to(stop_xy[i]);
        max_pair_offset_m = max_pair_offset_m.max(pair_d);
        sum_pair_offset_m += pair_d;
        if reverse_stop_nodes.last().copied() != Some(rn) {
            reverse_stop_nodes.push(rn);
        }
    }
    if reverse_stop_nodes.len() < 2 {
        return None;
    }
    let mean_pair_offset_m = sum_pair_offset_m / (stop_xy.len().max(1) as f32);
    if max_pair_offset_m > 380.0 || mean_pair_offset_m > 190.0 {
        return None;
    }

    // Check surface chord curvature on BOTH directions using actual street geometry (matches validator.rs!)
    let mut min_r = f32::INFINITY;
    for edges in [&forward_edges, &reverse_edges] {
        let mut poly: Vec<MetersXY> = Vec::new();
        for &eid in edges {
            let ei = eid.as_usize();
            if ei >= g.num_edges() {
                continue;
            }
            let p0 = world.geometry.point_offsets[ei] as usize;
            let p1 = world.geometry.point_offsets[ei + 1] as usize;
            for (k, &pt) in world.geometry.points_xy[p0..p1].iter().enumerate() {
                if k == 0 && !poly.is_empty() {
                    continue;
                }
                poly.push(pt);
            }
        }
        let (r, _) = crate::validator::min_surface_chord_radius_m(&poly, 30.0);
        min_r = min_r.min(r);
    }
    let grade_ok = max_grade <= spec.max_grade_pct + 0.05;
    let hard_min_r = crate::validator::surface_hard_curve_error_radius_m(mode);
    let hard_curve_ok = min_r >= hard_min_r;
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
        reverse_stop_nodes,
        forward_edges,
        reverse_edges,
        length_m: cum_d,
        max_grade_pct: max_grade,
        min_curve_radius_m: min_r,
        geometry_clean: grade_ok && hard_curve_ok,
        warning_count: warnings,
    })
}

/// What `TransitNetwork::add_line` needs to know.
pub(crate) struct NewLine<'a> {
    pub name: String,
    pub mode: TransitMode,
    pub waypoints: &'a [MetersXY],
    pub dedicated_lane: bool,
    pub tsp_enabled: bool,
    pub lock_state: LockState,
    pub color: Option<[u8; 3]>,
    pub both_directions: bool,
    /// For a metro: on the surface instead of in a tunnel.
    pub at_grade: bool,
}

impl TransitNetwork {
    /// Reprice service using the simulated peaks without expanding authored depots.
    /// Returns required vehicles including spares and the number lacking assigned space.
    pub fn update_peak_fleet(&mut self, world: &CityWorld, tt: &[Vec<f32>]) -> (u32, u32) {
        let mut available: BTreeMap<_, _> = self
            .depots
            .iter()
            .map(|d| ((d.id.0, d.mode as u8), d.capacity_vehicles))
            .collect();
        let mut total = 0u32;
        let mut missing = 0u32;
        for line in &mut self.lines {
            let time = line.peak_cycle_s(world, &self.stops, tt);
            line.planning_cycle_s = Some(time);
            let (_, need) = line.fleet_requirement_from_round_trip(time);
            total = total.saturating_add(need);
            if let Some(cap) = line
                .depot_id
                .and_then(|id| available.get_mut(&(id.0, line.mode as u8)))
            {
                missing = missing.saturating_add(need.saturating_sub(*cap));
                *cap = cap.saturating_sub(need);
            } else if !matches!(
                line.lock_state,
                LockState::ExistingEditable | LockState::ExistingLocked
            ) {
                missing = missing.saturating_add(need);
            }
        }
        (total, missing)
    }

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
            if !line.timetable.is_empty()
                && (!line.reverse_stops.is_empty()
                    || line.timetable.iter().any(|run| {
                        run.len() != line.forward_stops.len()
                            || run.len() < 2
                            || run.iter().any(|t| t[0] > t[1] || t[1] >= 172800)
                            || run.windows(2).any(|w| w[0][1] > w[1][0])
                    }))
            {
                return Err(TransitError::InvalidNetwork(format!(
                    "invalid stop times for '{}'",
                    line.name
                )));
            }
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

        let prof =
            solve_metro_vertical_profile(world, waypoints, Some(&min_depths), &crossing_ceilings);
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
        let line = NewLine {
            name,
            mode,
            waypoints,
            dedicated_lane,
            tsp_enabled,
            lock_state,
            color,
            both_directions: true,
            at_grade: false,
        };
        let id = self.add_line(world, line)?;
        if rebuild_transfers_now {
            self.rebuild_transfers();
        }
        Some(id)
    }

    /// Adds a line through the given points. Returns `None` if no streets connect them.
    pub(crate) fn add_line(&mut self, world: &CityWorld, line: NewLine) -> Option<LineId> {
        let NewLine {
            name,
            mode,
            waypoints,
            dedicated_lane,
            tsp_enabled,
            lock_state,
            color,
            both_directions,
            at_grade,
        } = line;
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

        let (metro_profile, station_depths) = if mode == TransitMode::Metro && !at_grade {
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
            let has_distinct = stop_nodes.windows(2).any(|w| w[0] != w[1]);
            if !has_distinct {
                return None;
            }
            let fwd = route_surface_edges(world, mode, &stop_nodes)?;
            if fwd.is_empty() {
                return None;
            }
            let rev = if both_directions {
                let r = route_surface_edges(world, mode, &rev_nodes)?;
                if r.is_empty() {
                    return None;
                }
                r
            } else {
                Vec::new()
            };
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

        let mut reverse_stops = if both_directions {
            forward_stops.clone()
        } else {
            Vec::new()
        };
        reverse_stops.reverse();

        // Auto-link to an existing depot of the same mode if present
        let depot_id = self.depots.iter().find(|d| d.mode == mode).map(|d| d.id);
        let assigned_color = color.unwrap_or_else(|| self.next_color_for_mode(mode));

        self.lines.push(TransitLine {
            id: line_id,
            name,
            color: assigned_color,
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
            planning_cycle_s: None,
            timetable: Vec::new(),
        });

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
        if tpl.mode.spec().uses_road_network && (num_nodes == 0 || num_edges == 0) {
            return None;
        }
        if tpl.stop_xy.len() < 2
            || tpl.stop_xy.len() != tpl.stop_nodes.len()
            || tpl
                .stop_xy
                .iter()
                .any(|p| !p.x.is_finite() || !p.y.is_finite())
            || (num_nodes > 0 && tpl.stop_nodes.iter().any(|n| n.as_usize() >= num_nodes))
            || (!tpl.reverse_stop_nodes.is_empty()
                && (tpl.reverse_stop_nodes.len() < 2
                    || (num_nodes > 0
                        && tpl
                            .reverse_stop_nodes
                            .iter()
                            .any(|n| n.as_usize() >= num_nodes))))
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
        let reverse_stops: Vec<StopId> =
            if tpl.reverse_stop_nodes.is_empty() || mode == TransitMode::Metro {
                forward_stops.iter().rev().copied().collect()
            } else {
                let mut rev_ids = Vec::with_capacity(tpl.reverse_stop_nodes.len());
                for (r_idx, &rev_nid) in tpl.reverse_stop_nodes.iter().enumerate() {
                    if let Some(pos) = tpl.stop_nodes.iter().position(|&fnid| fnid == rev_nid) {
                        rev_ids.push(forward_stops[pos]);
                    } else {
                        let stop_id = StopId::new(self.stops.len() as u32);
                        let xy = world.graph.node_xy[rev_nid.as_usize()];
                        let surface_elev_m = world.dem.sample(xy);
                        self.stops.push(Station {
                            id: stop_id,
                            name: format!("{name} #R{}", r_idx + 1),
                            xy,
                            surface_elev_m,
                            platform_elev_m: surface_elev_m,
                            snapped_node: rev_nid,
                            mode,
                            vertical_access_s: station_vertical_access_s(mode, 0.0),
                            is_park_and_ride: false,
                        });
                        rev_ids.push(stop_id);
                    }
                }
                rev_ids
            };

        let assigned_color = color.unwrap_or_else(|| self.next_color_for_mode(mode));
        self.lines.push(TransitLine {
            id: line_id,
            name,
            color: assigned_color,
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
            planning_cycle_s: None,
            timetable: Vec::new(),
        });
        Some(line_id)
    }

    /// Picks the least-used shade from `mode.color_palette()` among existing lines of the same
    /// mode so sibling routes on the map and sidebar remain visually distinct without colliding
    /// after deletions or edits.
    pub fn next_color_for_mode(&self, mode: TransitMode) -> [u8; 3] {
        let palette = mode.color_palette();
        let mut counts = [0usize; 8];
        for l in &self.lines {
            if l.mode == mode {
                if let Some(pos) = palette.iter().position(|&c| c == l.color) {
                    counts[pos] += 1;
                }
            }
        }
        let best_idx = counts
            .iter()
            .enumerate()
            .min_by_key(|&(idx, &cnt)| (cnt, idx))
            .map(|(idx, _)| idx)
            .unwrap_or(0);
        palette[best_idx]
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
            is_optimizer_generated: false,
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

#[test]
fn fleet_uses_peak_directional_delay_and_keeps_authored_depots_fixed() {
    let city = core_types::synthetic::build_grid_city(6, 400.);
    let mut net = TransitNetwork::default();
    let points = [0, 2, 5].map(|i| city.graph.node_xy[i]);
    let depot = net.add_depot_raw(&city, "D".into(), TransitMode::Bus, points[0], 1, true);
    net.add_line_from_waypoints(
        &city,
        "B".into(),
        TransitMode::Bus,
        &points,
        false,
        false,
        LockState::Proposed,
        None,
    )
    .unwrap();
    net.lines[0].depot_id = Some(depot);
    let line = &net.lines[0];
    let free = line.round_trip_free_flow_time_s(&city, &net.stops);
    let mut tt = vec![vec![0.; city.graph.num_edges()]; 6];
    let last = *line.reverse_edges.last().unwrap();
    tt[3][last.as_usize()] = city.graph.free_flow_time_s(last) + 1200.;
    let peak = line.peak_cycle_s(&city, &net.stops, &tt);
    assert!((peak - free - 1200.).abs() < 0.01);
    let expected = line.fleet_requirement_from_round_trip(peak).1;
    assert!(expected > line.fleet_requirement_from_round_trip(free).1);
    assert_eq!(net.update_peak_fleet(&city, &tt), (expected, expected - 1));
    assert_eq!(net.depots[0].capacity_vehicles, 1);
    assert_eq!(net.lines[0].planning_round_trip_s(&city, &net.stops), peak);
}

#[test]
fn service_capacity_splits_at_actual_peak_and_service_boundaries() {
    let service = ServiceProfile {
        peak_headway_s: 300,
        offpeak_headway_s: 600,
        night_headway_s: None,
    };
    assert_eq!(service.departures_between(0, 21600), 3.);
    assert_eq!(service.departures_between(21600, 36000), 42.);
    assert_eq!(service.departures_between(79200, 86400), 6.);
    assert_eq!(service.daily_departures_per_dir(), 141.);
}
