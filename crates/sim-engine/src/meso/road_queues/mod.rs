//! Event-driven mesoscopic road queues for a 24-hour day.
//!
//! Every link is a FIFO queue with a free-flow time and a discharge headway per routing period.
//! Two storage models share this module:
//! - `point`: unlimited queue storage, a full link never blocks its upstream neighbour;
//! - `spillback`: finite storage with backward kinematic waves, full links block upstream.

mod event_wheel;
mod point;
mod spillback;
#[cfg(test)]
mod tests;

use crate::common::{
    routing_period, BIN_SECONDS, NUM_ROUTING_PERIODS, NUM_TIME_BINS, SECONDS_PER_DAY,
};
use crate::error::SimError;
use core_types::junction::{is_signal_controlled, saturation_vph, JunctionTopology};
use core_types::{EdgeId, RoadClass, RoadGraph};
use event_wheel::EventWheel;
use spillback::SpillbackState;

const NONE: u32 = u32::MAX;
const DAY_MS: u32 = SECONDS_PER_DAY * 1000;

/// Average urban car occupancy (persons per vehicle). Converts person trips into vehicles.
pub const DEFAULT_CAR_OCCUPANCY: f32 = 1.35;

/// Time a vehicle occupies the conflict area of an uncontrolled crossing. One lane per direction
/// therefore serves about 1,800 conflicting vehicles per hour in total.
const CONFLICT_CLEARANCE_MS: f32 = 2_000.0;

/// Flat packed batch of routed car trips.
pub struct RoutedCarBatch {
    /// Original trip index in `TripTable`.
    pub trip_indices: Vec<u32>,
    pub departure_s: Vec<u32>,
    /// Prefix sums into `path_edges` (len = num_car_trips + 1) when `path_ranges` is empty.
    pub path_offsets: Vec<u32>,
    /// Optional `(start, end)` ranges into `path_edges`, so trips on one route share its edges.
    pub path_ranges: Vec<(u32, u32)>,
    pub path_edges: Vec<EdgeId>,
    /// Whether each car trip should record per-edge timestamps for visualization.
    pub record_visual: Vec<bool>,
}

impl RoutedCarBatch {
    #[inline]
    pub fn car_path_range(&self, ci: usize) -> (u32, u32) {
        if self.path_ranges.is_empty() {
            (self.path_offsets[ci], self.path_offsets[ci + 1])
        } else {
            self.path_ranges[ci]
        }
    }

    #[inline]
    pub fn car_path(&self, ci: usize) -> &[EdgeId] {
        let (start, end) = self.car_path_range(ci);
        &self.path_edges[start as usize..end as usize]
    }

    fn validate(&self, num_edges: usize) -> Result<(), SimError> {
        let n = self.trip_indices.len();
        let ranges_ok = if self.path_ranges.is_empty() {
            n == 0 || self.path_offsets.len() == n + 1
        } else {
            self.path_ranges.len() == n
        };
        if !ranges_ok
            || self.departure_s.len() != n
            || self.path_edges.iter().any(|e| e.as_usize() >= num_edges)
        {
            return Err(SimError::InvalidConfig(
                "inconsistent car batch or graph".into(),
            ));
        }
        for ci in 0..n {
            let (start, end) = self.car_path_range(ci);
            if start > end || end as usize > self.path_edges.len() {
                return Err(SimError::InvalidConfig("invalid car route range".into()));
            }
        }
        Ok(())
    }
}

/// Recorded per-edge traversal timing for one visually sampled trip.
#[derive(Debug, Clone)]
pub struct SampledTrajectory {
    pub trip_index: u32,
    pub mode: u8,
    /// `(edge, enter_s, exit_s)`
    pub edges: Vec<(EdgeId, f32, f32)>,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct BinAccum {
    pub tt_sum: f32,
    pub count: u32,
}

impl BinAccum {
    #[inline]
    fn add(&mut self, seconds: f32) {
        self.count += 1;
        self.tt_sum += seconds;
    }

    #[inline]
    pub fn mean(&self) -> Option<f32> {
        (self.count > 0).then(|| self.tt_sum / self.count as f32)
    }
}

#[derive(Debug)]
pub struct QueueRunResult {
    /// Realized arrival time per car trip, or `u32::MAX` if still en route at 24:00.
    pub arrival_s: Vec<u32>,
    /// Actual departure after earlier legs of the same tour, or `u32::MAX` if never dispatched.
    pub departure_s: Vec<u32>,
    pub completed_count: u32,
    pub active_at_midnight: u32,
    pub gridlock_releases: u32,
    /// Vehicle-meters over all completed edge traversals (unscaled vehicles).
    pub total_vkt_m: f64,
    /// `[period * num_edges + edge]` in-link travel times, excluding waits to enter the network.
    pub period_accum: Vec<BinAccum>,
    /// Same layout, including the wait to enter the first link. Used for car route choice.
    pub routing_period_accum: Vec<BinAccum>,
    /// `[edge * 96 + bin]` delay share (0..=1000) by 15-minute entry bin, if requested.
    pub edge_congestion_x1000: Vec<u16>,
    pub sampled_trajectories: Vec<SampledTrajectory>,
}

/// Discharge headway and conflict clearance of one link, derived once per run.
#[derive(Clone, Copy)]
struct LinkTiming {
    free_ms: u32,
    headway_ms: [u32; NUM_ROUTING_PERIODS],
    min_headway_ms: u32,
    clearance_ms: u32,
    /// Lanes open to cars after subtracting a dedicated transit lane.
    lanes: f32,
}

/// First-come first-served use of uncontrolled crossings.
///
/// A vehicle reaching the stop line reserves the earliest moment its axis may cross. Vehicles of
/// the same axis cross together, a change of axis waits for the conflict area to clear. Each
/// vehicle reserves once, so no approach can starve. Signalized junctions are excluded because
/// their green split already limits capacity.
#[derive(Default)]
struct UncontrolledCrossings {
    active: Vec<bool>,
    last_axis: Vec<u8>,
    last_pass: Vec<u32>,
    free_at: Vec<u32>,
}

impl UncontrolledCrossings {
    fn build(graph: &RoadGraph, topo: &JunctionTopology) -> Self {
        let active = (0..graph.num_nodes())
            .map(|v| {
                topo.node_is_crossing[v]
                    && !topo.incoming(v).any(|e| {
                        is_signal_controlled(graph, EdgeId::new(e as u32))
                            || matches!(
                                graph.edge_road_class[e],
                                RoadClass::Motorway | RoadClass::Trunk
                            )
                    })
            })
            .collect();
        Self {
            active,
            ..Self::default()
        }
    }

    fn reset(&mut self) {
        let n = self.active.len();
        self.last_axis.clear();
        self.last_axis.resize(n, u8::MAX);
        self.last_pass.clear();
        self.last_pass.resize(n, 0);
        self.free_at.clear();
        self.free_at.resize(n, 0);
    }

    /// Earliest crossing time (ms) for a vehicle that reached the stop line at `now`.
    #[inline]
    fn reserve(&mut self, node: usize, axis: u8, now: u32, clearance_ms: u32) -> u32 {
        if !self.active[node] {
            return now;
        }
        let slot = if self.last_axis[node] == axis || self.last_axis[node] == u8::MAX {
            now.max(self.last_pass[node])
        } else {
            now.max(self.free_at[node])
        };
        self.last_axis[node] = axis;
        self.last_pass[node] = slot;
        self.free_at[node] = self.free_at[node].max(slot.saturating_add(clearance_ms));
        slot
    }
}

/// Reusable buffers and per-run network settings.
pub struct QueueWorkspace {
    pub(super) point_queues: bool,
    pub(super) car_occupancy: f32,
    /// Road space taken by mixed-traffic buses and trams (PCU/s) per edge and period.
    pub(super) transit_bus_pcu_by_period: Vec<[f32; NUM_ROUTING_PERIODS]>,
    /// Flow-responsive green split per edge and period. Empty means the graph's static split.
    pub(super) period_green: Vec<[f32; NUM_ROUTING_PERIODS]>,
    /// `(next trip in the batch, minimum stay in seconds)` for chained car tours.
    pub(super) successors: Vec<Option<(usize, u32)>>,
    topology_key: (usize, usize),
    topology: JunctionTopology,
    crossings: UncontrolledCrossings,
    wheel: EventWheel,
    bins: Vec<BinAccum>,
    spill: SpillbackState,
}

impl QueueWorkspace {
    pub fn new(graph: &RoadGraph) -> Self {
        let topology = JunctionTopology::build(graph);
        let crossings = UncontrolledCrossings::build(graph, &topology);
        Self {
            point_queues: false,
            car_occupancy: 1.0,
            transit_bus_pcu_by_period: Vec::new(),
            period_green: Vec::new(),
            successors: Vec::new(),
            topology_key: (graph.num_nodes(), graph.num_edges()),
            topology,
            crossings,
            wheel: EventWheel::new(),
            bins: Vec::new(),
            spill: SpillbackState::default(),
        }
    }

    pub(super) fn topology(&self) -> &JunctionTopology {
        &self.topology
    }

    fn link_timing(
        &self,
        graph: &RoadGraph,
        free_flow_s: &[f32],
        dedicated_lane_mask: Option<&[bool]>,
        veh_scale: f32,
        e: usize,
    ) -> LinkTiming {
        let raw_lanes = graph.edge_lanes[e].max(1);
        let dedicated = raw_lanes > 1 && dedicated_lane_mask.is_some_and(|mask| mask[e]);
        let lanes = (raw_lanes - u8::from(dedicated)) as f32;
        let saturation_vps = saturation_vph(graph, e) * lanes / raw_lanes as f32 / 3600.0;
        let headway_ms: [u32; NUM_ROUTING_PERIODS] = std::array::from_fn(|p| {
            let green = self
                .period_green
                .get(e)
                .map_or(graph.edge_green_ratio[e], |g| g[p]);
            let capacity = saturation_vps * green;
            let transit = self
                .transit_bus_pcu_by_period
                .get(e)
                .map_or(0.0, |pcu| pcu[p]);
            let vps = (capacity - transit).max(capacity * 0.25).max(1e-4);
            (veh_scale * 1000.0 / vps).round().max(1.0) as u32
        });
        LinkTiming {
            free_ms: (free_flow_s[e].max(0.001) * 1000.0).round() as u32,
            headway_ms,
            min_headway_ms: headway_ms.into_iter().min().unwrap_or(1),
            clearance_ms: (CONFLICT_CLEARANCE_MS * veh_scale / lanes).round() as u32,
            lanes,
        }
    }
}

/// Collects link travel times and turns them into the per-period and per-bin outputs.
struct Observer<'a> {
    num_edges: usize,
    period: Vec<BinAccum>,
    /// Entry waits are only possible with finite storage.
    routing: Option<Vec<BinAccum>>,
    bins: Option<&'a mut Vec<BinAccum>>,
    total_vkt_m: f64,
}

impl<'a> Observer<'a> {
    fn new(num_edges: usize, entry_waits: bool, bins: Option<&'a mut Vec<BinAccum>>) -> Self {
        let bins = bins.map(|b| {
            b.clear();
            b.resize(num_edges * NUM_TIME_BINS, BinAccum::default());
            b
        });
        let empty = || vec![BinAccum::default(); num_edges * NUM_ROUTING_PERIODS];
        Self {
            num_edges,
            period: empty(),
            routing: entry_waits.then(empty),
            bins,
            total_vkt_m: 0.0,
        }
    }

    /// Records one traversal of `e`. `ready_ms` precedes `enter_ms` by the wait to enter.
    #[inline]
    fn traversal(&mut self, e: usize, ready_ms: u32, enter_ms: u32, exit_ms: u32) {
        let seconds = (exit_ms - enter_ms) as f32 * 0.001;
        let period = routing_period(enter_ms / 1000);
        self.period[period * self.num_edges + e].add(seconds);
        if let Some(bins) = &mut self.bins {
            let bin = (enter_ms / 1000 / BIN_SECONDS) as usize;
            bins[bin * self.num_edges + e].add(seconds);
        }
        self.entry_wait(e, ready_ms, exit_ms);
    }

    #[inline]
    fn entry_wait(&mut self, e: usize, ready_ms: u32, until_ms: u32) {
        if let Some(routing) = &mut self.routing {
            let period = routing_period(ready_ms / 1000);
            routing[period * self.num_edges + e].add((until_ms - ready_ms) as f32 * 0.001);
        }
    }

    /// Delay share per edge and 15-minute bin, `1000 * (1 - free_flow / mean)`.
    fn congestion_matrix(&self, free_flow_s: &[f32]) -> Vec<u16> {
        let Some(bins) = &self.bins else {
            return Vec::new();
        };
        let mut out = vec![0u16; self.num_edges * NUM_TIME_BINS];
        for (i, mean) in bins
            .iter()
            .enumerate()
            .filter_map(|(i, a)| Some((i, a.mean()?)))
        {
            let (bin, e) = (i / self.num_edges, i % self.num_edges);
            let ff = free_flow_s[e].max(0.001);
            out[e * NUM_TIME_BINS + bin] = (1000.0 * (1.0 - ff / mean.max(ff))).round() as u16;
        }
        out
    }
}

/// Trip-level bookkeeping shared by both storage models.
struct TripLog {
    arrival_s: Vec<u32>,
    departure_s: Vec<u32>,
    completed: u32,
    trajectories: Vec<SampledTrajectory>,
    /// Index into `trajectories` per car, `NONE` if not recorded.
    visual_slot: Vec<u32>,
}

impl TripLog {
    fn new(batch: &RoutedCarBatch, capture_visual: bool) -> Self {
        let n = batch.trip_indices.len();
        let mut trajectories = Vec::new();
        let visual_slot = (0..n)
            .map(|i| {
                if !capture_visual || batch.record_visual.get(i) != Some(&true) {
                    return NONE;
                }
                trajectories.push(SampledTrajectory {
                    trip_index: batch.trip_indices[i],
                    mode: 0,
                    edges: Vec::with_capacity(batch.car_path(i).len()),
                });
                (trajectories.len() - 1) as u32
            })
            .collect();
        Self {
            arrival_s: vec![NONE; n],
            departure_s: vec![NONE; n],
            completed: 0,
            trajectories,
            visual_slot,
        }
    }

    #[inline]
    fn edge_done(&mut self, car: usize, e: usize, enter_ms: u32, exit_ms: u32) {
        let slot = self.visual_slot[car];
        if slot != NONE {
            self.trajectories[slot as usize].edges.push((
                EdgeId::new(e as u32),
                enter_ms as f32 * 0.001,
                exit_ms as f32 * 0.001,
            ));
        }
    }

    /// Marks the trip as finished and dispatches the next car leg of the same tour.
    fn arrive(
        &mut self,
        car: usize,
        now: u32,
        batch: &RoutedCarBatch,
        successors: &[Option<(usize, u32)>],
        wheel: &mut EventWheel,
    ) {
        self.arrival_s[car] = ((now + 500) / 1000).min(SECONDS_PER_DAY - 1);
        self.completed += 1;
        if let Some(&Some((next, stay_s))) = successors.get(car) {
            let earliest = now.div_ceil(1000).saturating_add(stay_s);
            let start = batch.departure_s[next].max(earliest);
            wheel.schedule(start.saturating_mul(1000), next as u32);
        }
    }
}

/// Schedules every trip that does not wait for an earlier leg of its tour.
fn schedule_departures(
    wheel: &mut EventWheel,
    batch: &RoutedCarBatch,
    successors: &[Option<(usize, u32)>],
) {
    let mut dependent = vec![false; batch.departure_s.len()];
    for &(next, _) in successors.iter().flatten() {
        dependent[next] = true;
    }
    for (i, &dep) in batch.departure_s.iter().enumerate() {
        if !dependent[i] {
            wheel.schedule(dep.saturating_mul(1000), i as u32);
        }
    }
}

/// Assembles the public result after checking that no vehicle was lost.
fn finish(
    log: TripLog,
    observer: Observer<'_>,
    free_flow_s: &[f32],
    in_network: usize,
    gridlock_releases: u32,
) -> Result<QueueRunResult, SimError> {
    let undispatched = log.departure_s.iter().filter(|&&d| d == NONE).count();
    let pending = in_network + undispatched;
    if log.completed as usize + pending != log.arrival_s.len() {
        return Err(SimError::Invariant("inconsistent queue inventory".into()));
    }
    let edge_congestion_x1000 = observer.congestion_matrix(free_flow_s);
    let routing_period_accum = observer.routing.unwrap_or_else(|| observer.period.clone());
    Ok(QueueRunResult {
        arrival_s: log.arrival_s,
        departure_s: log.departure_s,
        completed_count: log.completed,
        active_at_midnight: pending as u32,
        gridlock_releases,
        total_vkt_m: observer.total_vkt_m,
        period_accum: observer.period,
        routing_period_accum,
        edge_congestion_x1000,
        sampled_trajectories: log.trajectories,
    })
}

/// Runs a 24-hour simulation with finite storage and default settings.
pub fn run_spatial_fifo_queues(
    graph: &RoadGraph,
    free_flow_s: &[f32],
    batch: &RoutedCarBatch,
    agent_scale: u16,
    capture_visual: bool,
    dedicated_lane_mask: Option<&[bool]>,
) -> Result<QueueRunResult, SimError> {
    let mut ws = QueueWorkspace::new(graph);
    run_spatial_fifo_queues_with_workspace(
        graph,
        free_flow_s,
        batch,
        agent_scale,
        capture_visual,
        true,
        dedicated_lane_mask,
        &mut ws,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn run_spatial_fifo_queues_with_workspace(
    graph: &RoadGraph,
    free_flow_s: &[f32],
    batch: &RoutedCarBatch,
    agent_scale: u16,
    capture_visual: bool,
    record_96_bins: bool,
    dedicated_lane_mask: Option<&[bool]>,
    ws: &mut QueueWorkspace,
) -> Result<QueueRunResult, SimError> {
    let m = graph.num_edges();
    batch.validate(m)?;
    if free_flow_s.len() != m
        || dedicated_lane_mask.is_some_and(|mask| mask.len() != m)
        || (!ws.successors.is_empty() && ws.successors.len() != batch.trip_indices.len())
    {
        return Err(SimError::InvalidConfig(
            "inconsistent car batch or graph".into(),
        ));
    }
    let key = (graph.num_nodes(), m);
    if ws.topology_key != key {
        ws.topology = JunctionTopology::build(graph);
        ws.crossings = UncontrolledCrossings::build(graph, &ws.topology);
        ws.topology_key = key;
    }
    ws.crossings.reset();

    let veh_scale = agent_scale.max(1) as f32 / ws.car_occupancy.max(0.5);
    let timing: Vec<LinkTiming> = (0..m)
        .map(|e| ws.link_timing(graph, free_flow_s, dedicated_lane_mask, veh_scale, e))
        .collect();
    let log = TripLog::new(batch, capture_visual);
    let run = if ws.point_queues {
        point::run
    } else {
        spillback::run
    };
    run(
        graph,
        free_flow_s,
        batch,
        veh_scale,
        &timing,
        log,
        record_96_bins,
        ws,
    )
}
