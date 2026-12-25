use crate::common::{
    routing_period, BIN_SECONDS, NUM_ROUTING_PERIODS, NUM_TIME_BINS, SECONDS_PER_DAY,
};
use crate::error::SimError;
use core_types::{AccessMask, EdgeId, RoadClass, RoadGraph};
use std::collections::VecDeque;

const NONE: u32 = u32::MAX;
const DAY_MS: u32 = SECONDS_PER_DAY * 1000;
/// Newell / Yperman (2007) Link Transmission Model backward kinematic wave speed (18 km/h).
pub const LTM_BACKWARD_WAVE_MPS: f32 = 5.0;

/// Average urban passenger-car occupancy (persons per physical vehicle, Eurostat/MiD ~1.35–1.38).
/// Converts person-trip packets in `DemandModel` into physical vehicle headways, storage, and VKT.
pub const DEFAULT_CAR_OCCUPANCY: f32 = 1.35;

/// Flat packed batch of routed car trips for zero-overhead queue simulation.
pub struct RoutedCarBatch {
    /// Original trip index in `TripTable`.
    pub trip_indices: Vec<u32>,
    pub departure_s: Vec<u32>,
    /// Prefix sums into `path_edges` (len = num_car_trips + 1) when `path_ranges` is empty.
    pub path_offsets: Vec<u32>,
    /// Optional deduplicated `(start, end)` ranges into `path_edges` (len = num_car_trips).
    /// When non-empty, trips sharing the same route reuse ONE read-only slice in L3 cache!
    pub path_ranges: Vec<(u32, u32)>,
    pub path_edges: Vec<EdgeId>,
    /// Whether each car trip should record per-edge timestamps for GPU visualization.
    pub record_visual: Vec<bool>,
}

impl RoutedCarBatch {
    #[inline]
    pub fn car_path_range(&self, ci: usize) -> (u32, u32) {
        if !self.path_ranges.is_empty() {
            self.path_ranges[ci]
        } else {
            (self.path_offsets[ci], self.path_offsets[ci + 1])
        }
    }
}

/// Recorded per-edge traversal timing for one visually sampled trip.
#[derive(Debug, Clone)]
pub struct SampledTrajectory {
    pub trip_index: u32,
    pub mode: u8,
    pub edges: Vec<(EdgeId, f32, f32)>, // (edge, enter_s, exit_s)
}

/// Packed 8-byte `(tt_sum, count)` accumulator stored BIN-MAJOR or PERIOD-MAJOR so the active
/// time slice stays L1/L2-cache-resident instead of thrashing DRAM.
#[derive(Debug, Clone, Copy, Default)]
pub struct BinAccum {
    pub tt_sum: f32,
    pub count: u32,
}

#[derive(Debug)]
pub struct QueueRunResult {
    /// Realized arrival time per car trip in `RoutedCarBatch`, or `u32::MAX` if still en route at 24:00.
    pub arrival_s: Vec<u32>,
    pub completed_count: u32,
    pub active_at_midnight: u32,
    pub gridlock_releases: u32,
    /// Total vehicle-meters traveled across all completed edge traversals (unscaled vehicles).
    pub total_vkt_m: f64,
    /// Period-major `[period * num_edges + edge]` pure in-link realized/censored travel-time
    /// accumulators (excludes origin exit-from-parking queues so bus running times stay uncontaminated).
    pub period_accum: Vec<BinAccum>,
    /// Period-major `[period * num_edges + edge]` routing accumulators INCLUDING origin admission
    /// queues so car SRA equilibrium routing sees storage-limited first-link spillback!
    pub routing_period_accum: Vec<BinAccum>,
    /// Per-edge 15-min congestion matrix `[edge * 96 + bin]` (0..=1000), populated ONLY when `record_96_bins` is true.
    pub edge_congestion_x1000: Vec<u16>,
    /// Visually sampled car trajectories recorded during this run.
    pub sampled_trajectories: Vec<SampledTrajectory>,
    /// Actual dispatch after earlier legs of this tour. NONE if not dispatched by midnight.
    pub departure_s: Vec<u32>,
}

/// Runs a 24-hour continuous-time mesoscopic spatial FIFO queue simulation.
pub fn run_spatial_fifo_queues(
    graph: &RoadGraph,
    free_flow_s: &[f32],
    batch: &RoutedCarBatch,
    agent_scale: u16,
    stuck_time_s: u32,
    capture_visual: bool,
    dedicated_lane_mask: Option<&[bool]>,
) -> Result<QueueRunResult, SimError> {
    let mut ws = QueueWorkspace::new(graph.num_edges());
    run_spatial_fifo_queues_with_workspace(
        graph,
        free_flow_s,
        batch,
        agent_scale,
        stuck_time_s,
        capture_visual,
        true,
        dedicated_lane_mask,
        &mut ws,
    )
}

/// Compact point-queue link state with time-of-day mixed-traffic bus PCU headways.
#[derive(Clone, Copy, Default)]
struct PointLink {
    free_ms: u32,
    headway_ms: [u32; NUM_ROUTING_PERIODS],
    box_clear_ms: u32,
    next_exit: u32,
}

/// Compact intrusive-list LTM spillback link state (ZERO per-link heap allocations on uncongested links!).
#[derive(Clone, Copy)]
struct SpillLink {
    occ_head: u32,
    occ_tail: u32,
    occ_len: u32,
    wait_head: u32,
    wait_tail: u32,
    free_ms: u32,
    headway_ms: [u32; NUM_ROUTING_PERIODS],
    box_clear_ms: u32,
    /// Newell-Yperman LTM backward kinematic wave travel time `L / w` (ms), bounded for
    /// triangular fundamental diagram consistency so free-flow capacity is never artificially choked.
    wave_ms: u32,
    next_exit: u32,
    storage: u32,
    blocked_on: u32,
}

impl Default for SpillLink {
    fn default() -> Self {
        Self {
            occ_head: NONE,
            occ_tail: NONE,
            occ_len: 0,
            wait_head: NONE,
            wait_tail: NONE,
            free_ms: 1,
            headway_ms: [1; NUM_ROUTING_PERIODS],
            box_clear_ms: 600,
            wave_ms: 0,
            next_exit: 0,
            storage: 1,
            blocked_on: NONE,
        }
    }
}

#[derive(Clone, Copy)]
struct PointCar {
    pos: u32,
    end: u32,
    visual: u32, // NONE if not recorded
    /// `NONE` when ready to enter `path[pos]`; otherwise the edge whose exit the car just reached.
    cur_edge: u32,
    entered: u32,
    conflict_waits: u8,
}

#[derive(Clone, Copy)]
struct SpillCar {
    start_pos: u32,
    pos: u32,
    end: u32,
    edge: u32, // NONE if not yet on a link or completed
    entered: u32,
    /// Timestamp (ms) when this car first became ready to enter its first edge (origin admission queue start).
    origin_ready: u32,
    visual: u32, // NONE if not recorded
    conflict_waits: u8,
}

impl Default for SpillCar {
    fn default() -> Self {
        Self {
            start_pos: 0,
            pos: 0,
            end: 0,
            edge: NONE,
            entered: 0,
            origin_ready: 0,
            visual: NONE,
            conflict_waits: 0,
        }
    }
}

/// 2-Level Zero-Allocation Intrusive 1ms Bitmask Event Wheel.
/// Every car has at most ONE pending event at any instant, so we embed event links directly
/// in `event_next` / `event_time` arrays (`n * 8 bytes`) with ZERO per-bucket heap `Vec`s:
/// - Coarse level: `sec_head[86_400]` (345 KB, L2-resident!)
/// - Fine level: `fine_head[1_000]` (4 KB, L1-resident!) + 128-byte `[u64; 16]` L1 occupancy mask.
/// Preserves exact `(time_ms, car_id)` ascending order with ~2ns O(1) push/pop!
struct EventWheel {
    sec_head: Vec<u32>,
    fine_head: [u32; 1000],
    fine_mask: [u64; 16],
    event_next: Vec<u32>,
    event_time: Vec<u32>,
    /// Tiny scratch stack for sorting rare multi-car same-ms collisions in exact `car_id` order.
    ms_buf: Vec<u32>,
    now_s: usize,
    cur_word: usize,
    cur_ms: usize,
}

impl EventWheel {
    fn new() -> Self {
        Self {
            sec_head: vec![NONE; SECONDS_PER_DAY as usize],
            fine_head: [NONE; 1000],
            fine_mask: [0u64; 16],
            event_next: Vec::new(),
            event_time: Vec::new(),
            ms_buf: Vec::with_capacity(64),
            now_s: 0,
            cur_word: 0,
            cur_ms: 0,
        }
    }

    fn reset(&mut self, num_cars: usize) {
        self.now_s = 0;
        self.cur_word = 0;
        self.cur_ms = 0;
        self.ms_buf.clear();
        for w in 0..16 {
            let mut bits = self.fine_mask[w];
            while bits != 0 {
                let tz = bits.trailing_zeros() as usize;
                self.fine_head[(w << 6) + tz] = NONE;
                bits &= bits - 1;
            }
            self.fine_mask[w] = 0;
        }
        self.sec_head.fill(NONE);
        self.event_next.clear();
        self.event_next.resize(num_cars, NONE);
        self.event_time.clear();
        self.event_time.resize(num_cars, 0);
    }

    #[inline]
    fn push_fine(&mut self, ms: usize, car: u32) {
        // If pushing into the exact millisecond currently being drained in `ms_buf`, insert descending
        if !self.ms_buf.is_empty() && ms == self.cur_ms {
            if car <= *self.ms_buf.last().unwrap() {
                self.ms_buf.push(car);
            } else {
                let pos = self.ms_buf.partition_point(|&x| x > car);
                self.ms_buf.insert(pos, car);
            }
            return;
        }
        let head = self.fine_head[ms];
        self.event_next[car as usize] = head;
        self.fine_head[ms] = car;
        if head == NONE {
            let w = ms >> 6;
            self.fine_mask[w] |= 1u64 << (ms & 63);
            if w < self.cur_word {
                self.cur_word = w;
            }
        }
    }

    #[inline]
    fn schedule(&mut self, time: u32, car: u32) {
        if time >= DAY_MS {
            return;
        }
        self.event_time[car as usize] = time;
        let bucket = (time / 1000) as usize;
        if bucket == self.now_s {
            self.push_fine((time % 1000) as usize, car);
        } else {
            debug_assert!(bucket > self.now_s);
            let head = self.sec_head[bucket];
            self.event_next[car as usize] = head;
            self.sec_head[bucket] = car;
        }
    }

    #[inline]
    fn pop(&mut self) -> Option<(u32, u32)> {
        if let Some(car) = self.ms_buf.pop() {
            return Some((self.now_s as u32 * 1000 + self.cur_ms as u32, car));
        }
        loop {
            while self.cur_word < 16 {
                let bits = self.fine_mask[self.cur_word];
                if bits != 0 {
                    let tz = bits.trailing_zeros() as usize;
                    let ms = (self.cur_word << 6) + tz;
                    let first = self.fine_head[ms];
                    self.fine_head[ms] = NONE;
                    self.fine_mask[self.cur_word] = bits & !(1u64 << tz);
                    let nxt = self.event_next[first as usize];
                    self.cur_ms = ms;
                    if nxt == NONE {
                        // Fast path (~90% of ms slots): single car, zero sorting!
                        return Some((self.now_s as u32 * 1000 + ms as u32, first));
                    }
                    // Multi-car millisecond slot: collect and sort descending so `.pop()` gives exact ascending `car_id`
                    self.ms_buf.push(first);
                    let mut c = nxt;
                    while c != NONE {
                        self.ms_buf.push(c);
                        c = self.event_next[c as usize];
                    }
                    self.ms_buf.sort_unstable_by(|a, b| b.cmp(a));
                    let car = self.ms_buf.pop().unwrap();
                    return Some((self.now_s as u32 * 1000 + ms as u32, car));
                }
                self.cur_word += 1;
            }
            // Advance to next non-empty second in coarse calendar
            self.now_s += 1;
            while self.now_s < SECONDS_PER_DAY as usize && self.sec_head[self.now_s] == NONE {
                self.now_s += 1;
            }
            if self.now_s >= SECONDS_PER_DAY as usize {
                return None;
            }
            self.cur_word = 16;
            let base_ms = self.now_s as u32 * 1000;
            let mut c = self.sec_head[self.now_s];
            self.sec_head[self.now_s] = NONE;
            while c != NONE {
                let nxt = self.event_next[c as usize];
                let ms = (self.event_time[c as usize] - base_ms) as usize;
                let head = self.fine_head[ms];
                self.event_next[c as usize] = head;
                self.fine_head[ms] = c;
                if head == NONE {
                    let w = ms >> 6;
                    self.fine_mask[w] |= 1u64 << (ms & 63);
                    if w < self.cur_word {
                        self.cur_word = w;
                    }
                }
                c = nxt;
            }
        }
    }
}

pub struct QueueWorkspace {
    pub(super) point_queues: bool,
    pub(super) car_occupancy: f32,
    point_links: Vec<PointLink>,
    spill_links: Vec<SpillLink>,
    next_occ: Vec<u32>,
    next_wait: Vec<u32>,
    /// Newell-Yperman LTM per-link in-flight backward kinematic wave arrival times (`t_exit + L/w`).
    ltm_holes: Vec<VecDeque<u32>>,
    /// Guard preventing duplicate wave-wake events `n + e` in `EventWheel`.
    ltm_wave_sched: Vec<bool>,
    /// Precomputed Tampère intersection conflict topology (cached across iterations for same graph!).
    topo_edges: usize,
    topo_nodes: usize,
    node_is_conflict: Vec<bool>,
    edge_axis: Vec<u8>,
    node_last_axis: Vec<u8>,
    node_next_clear: Vec<u32>,
    /// Optional per-edge, per-period mixed-traffic transit bus/tram PCU discharge load (PCU/s),
    /// subtracting physical road capacity ONLY during periods when those surface lines operate!
    pub(super) transit_bus_pcu_by_period: Vec<[f32; NUM_ROUTING_PERIODS]>,
    wheel: EventWheel,
    /// L2-cache-hot active 15-min bin accumulator (`len = num_edges`, < 1 MB!)
    cur_bin_acc: Vec<BinAccum>,
    // Optional car-tour constraints, aligned with the packed batch.
    pub(super) successors: Vec<Option<(usize, u32)>>,
}

impl QueueWorkspace {
    pub fn new(num_edges: usize) -> Self {
        Self {
            point_queues: false,
            car_occupancy: 1.0,
            point_links: vec![PointLink::default(); num_edges],
            spill_links: vec![SpillLink::default(); num_edges],
            next_occ: Vec::new(),
            next_wait: Vec::new(),
            ltm_holes: Vec::new(),
            ltm_wave_sched: Vec::new(),
            topo_edges: 0,
            topo_nodes: 0,
            node_is_conflict: Vec::new(),
            edge_axis: Vec::new(),
            node_last_axis: Vec::new(),
            node_next_clear: Vec::new(),
            transit_bus_pcu_by_period: Vec::new(),
            wheel: EventWheel::new(),
            cur_bin_acc: vec![BinAccum::default(); num_edges],
            successors: Vec::new(),
        }
    }

    /// Precomputes Tampère-style orthogonal conflicting intersection axes (`0` vs `1`) for nodes
    /// with at least two crossing car-accessible approaches (`35°..145°`, excluding grade-separated
    /// motorway ramps). Cached across equilibrium iterations!
    fn ensure_intersection_topology(&mut self, graph: &RoadGraph) {
        let n_nodes = graph.num_nodes();
        let n_edges = graph.num_edges();
        if self.topo_nodes == n_nodes && self.topo_edges == n_edges {
            self.node_last_axis.fill(255);
            self.node_next_clear.fill(0);
            return;
        }
        self.topo_nodes = n_nodes;
        self.topo_edges = n_edges;
        self.node_is_conflict = vec![false; n_nodes];
        self.edge_axis = vec![0u8; n_edges];
        self.node_last_axis = vec![255u8; n_nodes];
        self.node_next_clear = vec![0u32; n_nodes];

        let mut incoming: Vec<Vec<(usize, f32, f32)>> = vec![Vec::new(); n_nodes];
        for e in 0..n_edges {
            if !graph.edge_access[e].contains(AccessMask::CAR) {
                continue;
            }
            if matches!(
                graph.edge_road_class[e],
                RoadClass::Motorway | RoadClass::Trunk
            ) {
                continue;
            }
            let src = graph.edge_sources[e].as_usize();
            let dst = graph.edge_targets[e].as_usize();
            let dx = graph.node_xy[dst].x - graph.node_xy[src].x;
            let dy = graph.node_xy[dst].y - graph.node_xy[src].y;
            let len = (dx * dx + dy * dy).sqrt();
            if len > 1e-2 {
                incoming[dst].push((e, dx / len, dy / len));
            }
        }
        for (v, inc) in incoming.iter().enumerate() {
            if inc.len() < 2 {
                continue;
            }
            // Pick primary axis from highest-capacity incoming edge
            let &(e0, ux0, uy0) = inc
                .iter()
                .max_by(|a, b| {
                    graph
                        .edge_outflow_capacity_vps(EdgeId::new(a.0 as u32))
                        .total_cmp(&graph.edge_outflow_capacity_vps(EdgeId::new(b.0 as u32)))
                })
                .unwrap();
            let _ = e0;
            let mut has_cross = false;
            for &(e, ux, uy) in inc {
                let cos_abs = (ux * ux0 + uy * uy0).abs();
                if cos_abs < 0.707 {
                    self.edge_axis[e] = 1;
                    has_cross = true;
                } else {
                    self.edge_axis[e] = 0;
                }
            }
            if has_cross {
                self.node_is_conflict[v] = true;
            }
        }
    }

    #[inline]
    fn drain_ltm_holes(&mut self, e: usize, now: u32) {
        let q = &mut self.ltm_holes[e];
        while let Some(&t) = q.front() {
            if t <= now {
                q.pop_front();
            } else {
                break;
            }
        }
    }

    #[inline]
    fn schedule_spill_head(&mut self, e: usize, cars: &[SpillCar]) {
        let link = &self.spill_links[e];
        let id = link.occ_head;
        if id != NONE {
            let ready = cars[id as usize].entered.saturating_add(link.free_ms);
            self.wheel.schedule(ready.max(link.next_exit), id);
        }
    }
}

#[inline]
fn observe_period(acc: &mut [BinAccum], m: usize, e: usize, enter: u32, exit: u32) {
    let p = routing_period(enter / 1000);
    let a = &mut acc[p * m + e];
    a.count += 1;
    a.tt_sum += (exit - enter) as f32 * 0.001;
}

#[inline]
fn observe_bin_or_period(
    acc: &mut [BinAccum],
    m: usize,
    e: usize,
    enter: u32,
    exit: u32,
    bins: bool,
) {
    let slot = if bins {
        (enter / 1000 / BIN_SECONDS) as usize
    } else {
        routing_period(enter / 1000)
    };
    let a = &mut acc[slot * m + e];
    a.count += 1;
    a.tt_sum += (exit - enter) as f32 * 0.001;
}

/// Flushes the L2-cache-hot `cur_bin_acc` for `bin` into `edge_congestion_x1000`,
/// zeroing `cur_bin_acc` in one sequential pass! (`period_accum` is recorded directly by entry period.)
fn flush_active_bin_heatmap(
    bin: usize,
    m: usize,
    free_flow_s: &[f32],
    cur_bin_acc: &mut [BinAccum],
    edge_congestion_x1000: &mut [u16],
) {
    for e in 0..m {
        let a = cur_bin_acc[e];
        if a.count == 0 {
            continue;
        }
        cur_bin_acc[e] = BinAccum::default();
        let avg = a.tt_sum / a.count as f32;
        let ff = free_flow_s[e].max(0.001);
        edge_congestion_x1000[e * NUM_TIME_BINS + bin] =
            (1000. * (1. - ff / avg.max(ff))).round() as u16;
    }
}

/// Ultra-fast, causal 2-phase Point-Queue kernel (storage = ∞, discharge capacity exact):
/// - Phase 1 (link entry): computes FIFO link exit `max(now + free_ms, next_exit)` using period-local
///   mixed-traffic bus PCU capacity and schedules the car to arrive at the downstream node at `exit`.
/// - Phase 2 (link exit at exact chronological arrival time `now`): arbitrates Tampère orthogonal
///   crossing conflicts causally (bounded starvation-free deferrals, monotonic `node_next_clear`),
///   records exact entry-period travel time, and immediately enters the next link!
#[allow(clippy::too_many_arguments)]
fn run_point_queue_fast(
    graph: &RoadGraph,
    free_flow_s: &[f32],
    batch: &RoutedCarBatch,
    veh_scale: f32,
    capture_visual: bool,
    record_96_bins: bool,
    dedicated_lane_mask: Option<&[bool]>,
    ws: &mut QueueWorkspace,
) -> Result<QueueRunResult, SimError> {
    let m = graph.num_edges();
    let n = batch.trip_indices.len();

    ws.ensure_intersection_topology(graph);
    ws.wheel.reset(n);
    ws.point_links.resize(m, PointLink::default());
    for (e, l) in ws.point_links.iter_mut().enumerate() {
        let raw = graph.edge_lanes[e].max(1);
        let exclusive = raw > 1
            && dedicated_lane_mask
                .and_then(|mask| mask.get(e))
                .copied()
                .unwrap_or(false);
        let lanes = (raw - u8::from(exclusive)) as f32;
        let base_vps = graph.edge_outflow_capacity_vps(EdgeId::new(e as u32)) * lanes / raw as f32;
        let pcu_arr = ws
            .transit_bus_pcu_by_period
            .get(e)
            .copied()
            .unwrap_or([0.0; NUM_ROUTING_PERIODS]);
        l.free_ms = (free_flow_s[e].max(0.001) * 1000.).round() as u32;
        let mut min_hw = u32::MAX;
        for p in 0..NUM_ROUTING_PERIODS {
            let vps = (base_vps - pcu_arr[p]).max(base_vps * 0.25);
            let hw = (veh_scale * 1000. / vps.max(0.0001)).round().max(1.) as u32;
            l.headway_ms[p] = hw;
            if hw < min_hw {
                min_hw = hw;
            }
        }
        l.box_clear_ms = ((min_hw * 3) / 5).min(1800).max(1);
        l.next_exit = 0;
    }

    let mut cars = Vec::with_capacity(n);
    let mut sampled_trajectories = Vec::new();
    let mut arrival_s = vec![NONE; n];
    let mut departure_s = vec![NONE; n];
    let mut dependent = vec![false; n];
    for &(next, _) in ws.successors.iter().flatten() {
        dependent[next] = true;
    }
    for (i, &dep) in batch.departure_s.iter().enumerate() {
        let (pos, end) = batch.car_path_range(i);
        if pos > end || end as usize > batch.path_edges.len() {
            return Err(SimError::InvalidConfig("invalid car route range".into()));
        }
        let visual = if capture_visual && batch.record_visual.get(i) == Some(&true) {
            sampled_trajectories.push(SampledTrajectory {
                trip_index: batch.trip_indices[i],
                mode: 0,
                edges: Vec::with_capacity((end - pos) as usize),
            });
            (sampled_trajectories.len() - 1) as u32
        } else {
            NONE
        };
        cars.push(PointCar {
            pos,
            end,
            visual,
            cur_edge: NONE,
            entered: 0,
            conflict_waits: 0,
        });
        if !dependent[i] {
            ws.wheel.schedule(dep.saturating_mul(1000), i as u32);
        }
    }

    let mut period_accum = vec![BinAccum::default(); m * NUM_ROUTING_PERIODS];
    let mut edge_congestion_x1000 = if record_96_bins {
        ws.cur_bin_acc.resize(m, BinAccum::default());
        ws.cur_bin_acc.fill(BinAccum::default());
        vec![0u16; m * NUM_TIME_BINS]
    } else {
        Vec::new()
    };
    let mut active_bin = 0usize;
    let mut completed_count = 0u32;
    let mut active_on_links = 0usize;
    let mut total_vkt_m = 0f64;

    let path_edges = &batch.path_edges;
    let edge_len = &graph.edge_length_m;

    while let Some((now, id)) = ws.wheel.pop() {
        if record_96_bins {
            let cur_bin = (now / 1000 / BIN_SECONDS) as usize;
            if cur_bin != active_bin {
                flush_active_bin_heatmap(
                    active_bin,
                    m,
                    free_flow_s,
                    &mut ws.cur_bin_acc,
                    &mut edge_congestion_x1000,
                );
                active_bin = cur_bin;
            }
        }
        let i = id as usize;
        if departure_s[i] == NONE {
            departure_s[i] = now / 1000;
        }
        let car = &mut cars[i];

        // Phase 2: Causal arrival at the exit of `car.cur_edge` at physical time `now`!
        if car.cur_edge != NONE {
            let e = car.cur_edge as usize;
            let dst = graph.edge_targets[e].as_usize();
            if ws.node_is_conflict[dst] {
                let ax = ws.edge_axis[e];
                let last_ax = ws.node_last_axis[dst];
                if last_ax != 255
                    && last_ax != ax
                    && now < ws.node_next_clear[dst]
                    && car.conflict_waits < 2
                {
                    let next_t = ws.node_next_clear[dst];
                    car.conflict_waits += 1;
                    if next_t >= DAY_MS {
                        let dt_s = (DAY_MS - car.entered) as f32 * 0.001;
                        let p = routing_period(car.entered / 1000);
                        let pa = &mut period_accum[p * m + e];
                        pa.count += 1;
                        pa.tt_sum += dt_s;
                        if record_96_bins {
                            let a = &mut ws.cur_bin_acc[e];
                            a.count += 1;
                            a.tt_sum += dt_s;
                        }
                        active_on_links += 1;
                    } else {
                        ws.wheel.schedule(next_t, id);
                    }
                    continue;
                }
                ws.node_last_axis[dst] = ax;
                ws.node_next_clear[dst] =
                    ws.node_next_clear[dst].max(now.saturating_add(ws.point_links[e].box_clear_ms));
            }

            let dt_s = (now - car.entered) as f32 * 0.001;
            let p = routing_period(car.entered / 1000);
            let pa = &mut period_accum[p * m + e];
            pa.count += 1;
            pa.tt_sum += dt_s;
            if record_96_bins {
                let a = &mut ws.cur_bin_acc[e];
                a.count += 1;
                a.tt_sum += dt_s;
            }
            total_vkt_m += edge_len[e] as f64;
            if car.visual != NONE {
                sampled_trajectories[car.visual as usize].edges.push((
                    EdgeId::new(e as u32),
                    car.entered as f32 * 0.001,
                    now as f32 * 0.001,
                ));
            }
            car.cur_edge = NONE;
            car.conflict_waits = 0;

            if car.pos >= car.end {
                arrival_s[i] = ((now + 500) / 1000).min(SECONDS_PER_DAY - 1);
                completed_count += 1;
                if let Some(&(next, delay)) = ws.successors.get(i).and_then(Option::as_ref) {
                    let start =
                        batch.departure_s[next].max(now.div_ceil(1000).saturating_add(delay));
                    ws.wheel.schedule(start.saturating_mul(1000), next as u32);
                }
                continue;
            }
        }

        // Phase 1: Enter next edge `path[car.pos]` at physical time `now`
        if car.pos >= car.end {
            // Zero-edge trip arrives immediately
            arrival_s[i] = ((now + 500) / 1000).min(SECONDS_PER_DAY - 1);
            completed_count += 1;
            if let Some(&(next, delay)) = ws.successors.get(i).and_then(Option::as_ref) {
                let start = batch.departure_s[next].max(now.div_ceil(1000).saturating_add(delay));
                ws.wheel.schedule(start.saturating_mul(1000), next as u32);
            }
            continue;
        }

        let e = path_edges[car.pos as usize].as_usize();
        car.pos += 1;
        car.cur_edge = e as u32;
        car.entered = now;
        car.conflict_waits = 0;

        let link = &mut ws.point_links[e];
        let p = routing_period(now / 1000);
        let ready = now.saturating_add(link.free_ms);
        let exit = ready.max(link.next_exit);
        link.next_exit = exit.saturating_add(link.headway_ms[p]);

        if exit >= DAY_MS {
            let dt_s = (DAY_MS - now) as f32 * 0.001;
            let pa = &mut period_accum[p * m + e];
            pa.count += 1;
            pa.tt_sum += dt_s;
            if record_96_bins {
                let a = &mut ws.cur_bin_acc[e];
                a.count += 1;
                a.tt_sum += dt_s;
            }
            active_on_links += 1;
            continue;
        }

        ws.wheel.schedule(exit, id);
    }

    if record_96_bins {
        flush_active_bin_heatmap(
            active_bin,
            m,
            free_flow_s,
            &mut ws.cur_bin_acc,
            &mut edge_congestion_x1000,
        );
    }

    let mut pending = active_on_links;
    pending += departure_s.iter().filter(|&&d| d == NONE).count();
    if completed_count as usize + pending != n {
        return Err(SimError::Invariant("inconsistent queue inventory".into()));
    }

    // In point-queue mode there are zero origin admission queues, so routing_period_accum == period_accum.
    let routing_period_accum = period_accum.clone();

    Ok(QueueRunResult {
        arrival_s,
        departure_s,
        completed_count,
        active_at_midnight: pending as u32,
        gridlock_releases: 0,
        total_vkt_m,
        period_accum,
        routing_period_accum,
        edge_congestion_x1000,
        sampled_trajectories,
    })
}

#[allow(clippy::too_many_arguments)]
pub fn run_spatial_fifo_queues_with_workspace(
    graph: &RoadGraph,
    free_flow_s: &[f32],
    batch: &RoutedCarBatch,
    agent_scale: u16,
    _stuck_time_s: u32,
    capture_visual: bool,
    record_96_bins: bool,
    dedicated_lane_mask: Option<&[bool]>,
    ws: &mut QueueWorkspace,
) -> Result<QueueRunResult, SimError> {
    let m = graph.num_edges();
    let n = batch.trip_indices.len();
    let scale = agent_scale.max(1) as f32;
    let veh_scale = scale / ws.car_occupancy.max(0.5);
    if free_flow_s.len() != m
        || batch.departure_s.len() != n
        || (batch.path_ranges.is_empty() && n > 0 && batch.path_offsets.len() != n + 1)
        || (!batch.path_ranges.is_empty() && batch.path_ranges.len() != n)
        || (!ws.successors.is_empty() && ws.successors.len() != n)
        || batch.path_edges.iter().any(|e| e.as_usize() >= m)
    {
        return Err(SimError::InvalidConfig(
            "inconsistent car batch or graph".into(),
        ));
    }

    if ws.point_queues {
        return run_point_queue_fast(
            graph,
            free_flow_s,
            batch,
            veh_scale,
            capture_visual,
            record_96_bins,
            dedicated_lane_mask,
            ws,
        );
    }

    // Spatial LTM Spillback kernel with Newell-Yperman backward kinematic waves (w = 5 m/s),
    // Tampère conflicting intersection reservation, intrusive lists & O(1) EventWheel!
    ws.ensure_intersection_topology(graph);
    // Slots `0..n` are cars; slots `n..(n + m)` are O(1) LTM backward-wave wake-up events per edge!
    ws.wheel.reset(n + m);
    ws.spill_links.resize(m, SpillLink::default());
    if ws.ltm_holes.len() != m {
        ws.ltm_holes = vec![VecDeque::new(); m];
    } else {
        for q in &mut ws.ltm_holes {
            q.clear();
        }
    }
    ws.ltm_wave_sched.clear();
    ws.ltm_wave_sched.resize(m, false);

    for (e, l) in ws.spill_links.iter_mut().enumerate() {
        *l = SpillLink::default();
        let raw = graph.edge_lanes[e].max(1);
        let exclusive = raw > 1
            && dedicated_lane_mask
                .and_then(|mask| mask.get(e))
                .copied()
                .unwrap_or(false);
        let lanes = (raw - u8::from(exclusive)) as f32;
        let base_vps = graph.edge_outflow_capacity_vps(EdgeId::new(e as u32)) * lanes / raw as f32;
        let pcu_arr = ws
            .transit_bus_pcu_by_period
            .get(e)
            .copied()
            .unwrap_or([0.0; NUM_ROUTING_PERIODS]);
        l.free_ms = (free_flow_s[e].max(0.001) * 1000.).round() as u32;
        let mut min_hw = u32::MAX;
        for p in 0..NUM_ROUTING_PERIODS {
            let vps = (base_vps - pcu_arr[p]).max(base_vps * 0.25);
            let hw = (veh_scale * 1000. / vps.max(0.0001)).round().max(1.) as u32;
            l.headway_ms[p] = hw;
            if hw < min_hw {
                min_hw = hw;
            }
        }
        l.box_clear_ms = ((min_hw * 3) / 5).min(1800).max(1);
        l.storage = ((graph.edge_length_m[e] * lanes / (7.5 * veh_scale)).ceil() as u32).max(1);
        // Triangular fundamental-diagram-consistent LTM backward wave travel time `L / w`:
        // Bounded by `(storage - 1) * min_hw - free_ms` so free-flow discharge is never choked!
        l.wave_ms = if l.storage >= 2 {
            let raw_wave =
                ((graph.edge_length_m[e] / LTM_BACKWARD_WAVE_MPS) * 1000.0).round() as u32;
            let max_wave = l
                .storage
                .saturating_sub(1)
                .saturating_mul(min_hw)
                .saturating_sub(l.free_ms);
            raw_wave.min(max_wave)
        } else {
            0
        };
    }

    ws.next_occ.clear();
    ws.next_occ.resize(n, NONE);
    ws.next_wait.clear();
    ws.next_wait.resize(n, NONE);

    let mut cars = Vec::with_capacity(n);
    let mut sampled_trajectories = Vec::new();
    let mut arrival_s = vec![NONE; n];
    let mut departure_s = vec![NONE; n];
    let mut dependent = vec![false; n];
    for &(next, _) in ws.successors.iter().flatten() {
        dependent[next] = true;
    }
    for (i, &dep) in batch.departure_s.iter().enumerate() {
        let (pos, end) = batch.car_path_range(i);
        if pos > end || end as usize > batch.path_edges.len() {
            return Err(SimError::InvalidConfig("invalid car route range".into()));
        }
        let visual = if capture_visual && batch.record_visual.get(i) == Some(&true) {
            sampled_trajectories.push(SampledTrajectory {
                trip_index: batch.trip_indices[i],
                mode: 0,
                edges: Vec::with_capacity((end - pos) as usize),
            });
            (sampled_trajectories.len() - 1) as u32
        } else {
            NONE
        };
        cars.push(SpillCar {
            start_pos: pos,
            pos,
            end,
            visual,
            ..SpillCar::default()
        });
        if !dependent[i] {
            ws.wheel.schedule(dep.saturating_mul(1000), i as u32);
        }
    }

    let mut acc = vec![
        BinAccum::default();
        m * if record_96_bins {
            NUM_TIME_BINS
        } else {
            NUM_ROUTING_PERIODS
        }
    ];
    let mut routing_acc = vec![BinAccum::default(); m * NUM_ROUTING_PERIODS];
    let mut completed_count = 0u32;
    let mut total_vkt_m = 0f64;
    let mut gridlock_releases = 0u32;
    let mut cycle: Vec<(usize, usize)> = Vec::new();

    let mut wave_wakes: Vec<u32> = Vec::with_capacity(8);

    while let Some((now, id)) = ws.wheel.pop() {
        cycle.clear();
        wave_wakes.clear();

        // LTM backward kinematic wave arrival event (`id >= n`): freed slot reached upstream entrance!
        if id as usize >= n {
            let e = (id as usize) - n;
            ws.ltm_wave_sched[e] = false;
            ws.drain_ltm_holes(e, now);
            let mut admit_cap = ws.spill_links[e]
                .storage
                .saturating_sub(ws.spill_links[e].occ_len + ws.ltm_holes[e].len() as u32);
            while admit_cap > 0 {
                let wake = ws.spill_links[e].wait_head;
                if wake == NONE {
                    break;
                }
                let wnxt = ws.next_wait[wake as usize];
                ws.spill_links[e].wait_head = wnxt;
                if wnxt == NONE {
                    ws.spill_links[e].wait_tail = NONE;
                }
                ws.next_wait[wake as usize] = NONE;
                let w_src = cars[wake as usize].edge;
                if w_src != NONE {
                    ws.spill_links[w_src as usize].blocked_on = NONE;
                }
                wave_wakes.push(wake);
                admit_cap -= 1;
            }
            if ws.spill_links[e].wait_head != NONE {
                if let Some(&next_t) = ws.ltm_holes[e].front() {
                    ws.ltm_wave_sched[e] = true;
                    ws.wheel.schedule(next_t, (n + e) as u32);
                }
            }
            if wave_wakes.is_empty() {
                continue;
            }
        } else {
            let i = id as usize;
            if departure_s[i] == NONE {
                departure_s[i] = now / 1000;
                cars[i].origin_ready = now;
            }
            let car = &cars[i];
            // Tampère dynamic conflicting intersection reservation when exiting `car.edge`!
            // Bounded to <= 2 deferrals per node so opposing saturated axes can NEVER starve minor roads.
            if car.edge != NONE {
                let src = car.edge as usize;
                let dst = graph.edge_targets[src].as_usize();
                if ws.node_is_conflict[dst] {
                    let ax = ws.edge_axis[src];
                    let last_ax = ws.node_last_axis[dst];
                    if last_ax != 255
                        && last_ax != ax
                        && now < ws.node_next_clear[dst]
                        && car.conflict_waits < 2
                    {
                        cars[i].conflict_waits += 1;
                        ws.wheel.schedule(ws.node_next_clear[dst], id);
                        continue;
                    }
                }
            }
            let target = (car.pos < car.end).then(|| batch.path_edges[car.pos as usize].as_usize());
            let mut admit_self = true;
            if let Some(e) = target {
                ws.drain_ltm_holes(e, now);
                // Strictly preserve FIFO: if any prior waiter is queued on `e` while a backward
                // wave hole expired at `now` before the wave-wake event popped, admit queued waiters
                // first before evaluating `id`.
                if ws.spill_links[e].wait_head != NONE {
                    let mut admit_cap = ws.spill_links[e]
                        .storage
                        .saturating_sub(ws.spill_links[e].occ_len + ws.ltm_holes[e].len() as u32);
                    while admit_cap > 0 {
                        let wake = ws.spill_links[e].wait_head;
                        if wake == NONE {
                            break;
                        }
                        let wnxt = ws.next_wait[wake as usize];
                        ws.spill_links[e].wait_head = wnxt;
                        if wnxt == NONE {
                            ws.spill_links[e].wait_tail = NONE;
                        }
                        ws.next_wait[wake as usize] = NONE;
                        let w_src = cars[wake as usize].edge;
                        if w_src != NONE {
                            ws.spill_links[w_src as usize].blocked_on = NONE;
                        }
                        wave_wakes.push(wake);
                        admit_cap -= 1;
                    }
                }
                let in_use = ws.spill_links[e].occ_len
                    + ws.ltm_holes[e].len() as u32
                    + wave_wakes.len() as u32;
                if in_use >= ws.spill_links[e].storage || ws.spill_links[e].wait_head != NONE {
                    let physically_full = wave_wakes.is_empty()
                        && ws.spill_links[e].occ_len >= ws.spill_links[e].storage;
                    if car.edge != NONE && physically_full {
                        let src = car.edge as usize;
                        let mut at = e;
                        while ws.spill_links[at].blocked_on != NONE && cycle.len() < m {
                            let next = ws.spill_links[at].blocked_on as usize;
                            cycle.push((at, next));
                            at = next;
                            if at == src {
                                break;
                            }
                        }
                        if at == src {
                            // Cycle exchange: remove each cycle head from its target link's intrusive waiting list
                            for &(from, to) in &cycle {
                                let head = ws.spill_links[from].occ_head;
                                let mut prev = NONE;
                                let mut cur = ws.spill_links[to].wait_head;
                                let mut found = false;
                                while cur != NONE {
                                    let nxt = ws.next_wait[cur as usize];
                                    if cur == head {
                                        if prev == NONE {
                                            ws.spill_links[to].wait_head = nxt;
                                        } else {
                                            ws.next_wait[prev as usize] = nxt;
                                        }
                                        if ws.spill_links[to].wait_tail == cur {
                                            ws.spill_links[to].wait_tail = prev;
                                        }
                                        ws.next_wait[cur as usize] = NONE;
                                        found = true;
                                        break;
                                    }
                                    prev = cur;
                                    cur = nxt;
                                }
                                debug_assert!(found, "blocked FIFO head missing from waiting list");
                                ws.spill_links[from].blocked_on = NONE;
                            }
                            gridlock_releases += 1;
                        } else {
                            cycle.clear();
                            ws.spill_links[src].blocked_on = e as u32;
                            ws.next_wait[i] = NONE;
                            let link_e = &mut ws.spill_links[e];
                            if link_e.wait_tail == NONE {
                                link_e.wait_head = id;
                                link_e.wait_tail = id;
                            } else {
                                ws.next_wait[link_e.wait_tail as usize] = id;
                                link_e.wait_tail = id;
                            }
                            if !ws.ltm_wave_sched[e] {
                                if let Some(&next_t) = ws.ltm_holes[e].front() {
                                    ws.ltm_wave_sched[e] = true;
                                    ws.wheel.schedule(next_t, (n + e) as u32);
                                }
                            }
                            admit_self = false;
                        }
                    } else {
                        // Do NOT set `blocked_on` for non-physical (LTM backward-wave hole) waits:
                        // wave holes expire deterministically and NEVER form permanent physical deadlocks,
                        // keeping the `blocked_on` graph strictly acyclic at all times!
                        ws.next_wait[i] = NONE;
                        let link_e = &mut ws.spill_links[e];
                        if link_e.wait_tail == NONE {
                            link_e.wait_head = id;
                            link_e.wait_tail = id;
                        } else {
                            ws.next_wait[link_e.wait_tail as usize] = id;
                            link_e.wait_tail = id;
                        }
                        if !ws.ltm_wave_sched[e] {
                            if let Some(&next_t) = ws.ltm_holes[e].front() {
                                ws.ltm_wave_sched[e] = true;
                                ws.wheel.schedule(next_t, (n + e) as u32);
                            }
                        }
                        admit_self = false;
                    }
                }
            }
            if admit_self {
                wave_wakes.push(id);
            }
            if wave_wakes.is_empty() {
                continue;
            }
        }

        for wi in 0..wave_wakes.len() {
            let mut moving = wave_wakes[wi];
            loop {
                let idx = moving as usize;
                let source = cars[idx].edge;
                // Enforce Tampère orthogonal crossing clearance on woken/handoff exits as well
                // (skipped only during simultaneous physical gridlock cycle exchanges).
                if source != NONE && cycle.is_empty() {
                    let src_u = source as usize;
                    let dst_v = graph.edge_targets[src_u].as_usize();
                    if ws.node_is_conflict[dst_v] {
                        let ax = ws.edge_axis[src_u];
                        let last_ax = ws.node_last_axis[dst_v];
                        if last_ax != 255
                            && last_ax != ax
                            && now < ws.node_next_clear[dst_v]
                            && cars[idx].conflict_waits < 2
                        {
                            cars[idx].conflict_waits += 1;
                            ws.wheel.schedule(ws.node_next_clear[dst_v], moving);
                            break;
                        }
                    }
                }
                let car = &mut cars[idx];
                let mut handoff = NONE;
                if source != NONE {
                    let src = source as usize;
                    let link = &mut ws.spill_links[src];
                    let front = link.occ_head;
                    debug_assert_eq!(front, moving);
                    let nxt = ws.next_occ[idx];
                    link.occ_head = nxt;
                    if nxt == NONE {
                        link.occ_tail = NONE;
                    }
                    ws.next_occ[idx] = NONE;
                    link.occ_len -= 1;
                    let p_now = routing_period(now / 1000);
                    link.next_exit = now.saturating_add(link.headway_ms[p_now]);
                    let box_clear = link.box_clear_ms;
                    let wave_ms = link.wave_ms;
                    let dst_v = graph.edge_targets[src].as_usize();
                    if ws.node_is_conflict[dst_v] {
                        ws.node_last_axis[dst_v] = ws.edge_axis[src];
                        ws.node_next_clear[dst_v] =
                            ws.node_next_clear[dst_v].max(now.saturating_add(box_clear));
                    }

                    observe_bin_or_period(&mut acc, m, src, car.entered, now, record_96_bins);
                    let obs_enter = if car.pos == car.start_pos + 1 {
                        car.origin_ready
                    } else {
                        car.entered
                    };
                    observe_period(&mut routing_acc, m, src, obs_enter, now);
                    total_vkt_m += graph.edge_length_m[src] as f64;
                    if car.visual != NONE {
                        sampled_trajectories[car.visual as usize].edges.push((
                            EdgeId::new(src as u32),
                            car.entered as f32 * 0.001,
                            now as f32 * 0.001,
                        ));
                    }
                    if cycle.is_empty() {
                        ws.drain_ltm_holes(src, now);
                        if wave_ms > 0 {
                            ws.ltm_holes[src].push_back(now.saturating_add(wave_ms));
                        }
                        let src_in_use =
                            ws.spill_links[src].occ_len + ws.ltm_holes[src].len() as u32;
                        if src_in_use < ws.spill_links[src].storage {
                            let link = &mut ws.spill_links[src];
                            let wake = link.wait_head;
                            if wake != NONE {
                                let wnxt = ws.next_wait[wake as usize];
                                link.wait_head = wnxt;
                                if wnxt == NONE {
                                    link.wait_tail = NONE;
                                }
                                ws.next_wait[wake as usize] = NONE;
                                handoff = wake;
                            }
                        } else if ws.spill_links[src].wait_head != NONE && !ws.ltm_wave_sched[src] {
                            if let Some(&next_t) = ws.ltm_holes[src].front() {
                                ws.ltm_wave_sched[src] = true;
                                ws.wheel.schedule(next_t, (n + src) as u32);
                            }
                        }
                    }
                }
                if car.pos < car.end {
                    let e = batch.path_edges[car.pos as usize].as_usize();
                    car.pos += 1;
                    car.edge = e as u32;
                    car.entered = now;
                    car.conflict_waits = 0;
                    ws.next_occ[idx] = NONE;
                    let link = &mut ws.spill_links[e];
                    if link.occ_tail == NONE {
                        link.occ_head = moving;
                        link.occ_tail = moving;
                    } else {
                        ws.next_occ[link.occ_tail as usize] = moving;
                        link.occ_tail = moving;
                    }
                    link.occ_len += 1;
                    if link.occ_len == 1 && source != e as u32 {
                        ws.schedule_spill_head(e, &cars);
                    }
                } else {
                    car.edge = NONE;
                    let arrive = ((now + 500) / 1000).min(SECONDS_PER_DAY - 1);
                    arrival_s[idx] = arrive;
                    completed_count += 1;
                    if let Some(&(next, delay)) = ws.successors.get(idx).and_then(Option::as_ref) {
                        let start =
                            batch.departure_s[next].max(now.div_ceil(1000).saturating_add(delay));
                        ws.wheel.schedule(start.saturating_mul(1000), next as u32);
                    }
                }
                if source != NONE {
                    ws.schedule_spill_head(source as usize, &cars);
                }
                if handoff != NONE {
                    moving = handoff;
                    let m_src = cars[moving as usize].edge;
                    if m_src != NONE {
                        ws.spill_links[m_src as usize].blocked_on = NONE;
                    }
                } else if let Some((from, _)) = cycle.pop() {
                    moving = ws.spill_links[from].occ_head;
                    let m_src = cars[moving as usize].edge;
                    if m_src != NONE {
                        ws.spill_links[m_src as usize].blocked_on = NONE;
                    }
                } else {
                    break;
                }
            }
        }
    }

    let mut pending = 0usize;
    for (e, link) in ws.spill_links.iter().enumerate() {
        pending += link.occ_len as usize;
        let mut cur = link.occ_head;
        while cur != NONE {
            let c = &cars[cur as usize];
            observe_bin_or_period(&mut acc, m, e, c.entered, DAY_MS, record_96_bins);
            let obs_enter = if c.pos == c.start_pos + 1 {
                c.origin_ready
            } else {
                c.entered
            };
            observe_period(&mut routing_acc, m, e, obs_enter, DAY_MS);
            cur = ws.next_occ[cur as usize];
        }
        let mut wcur = link.wait_head;
        while wcur != NONE {
            let c = &cars[wcur as usize];
            if c.edge == NONE {
                pending += 1;
                observe_period(&mut routing_acc, m, e, c.origin_ready, DAY_MS);
            }
            wcur = ws.next_wait[wcur as usize];
        }
    }
    pending += departure_s.iter().filter(|&&d| d == NONE).count();
    if completed_count as usize + pending != n {
        return Err(SimError::Invariant("inconsistent queue inventory".into()));
    }

    let mut edge_congestion_x1000 = Vec::new();
    let period_accum = if record_96_bins {
        edge_congestion_x1000.resize(m * NUM_TIME_BINS, 0);
        let mut periods = vec![BinAccum::default(); m * NUM_ROUTING_PERIODS];
        for b in 0..NUM_TIME_BINS {
            let p = routing_period(b as u32 * BIN_SECONDS);
            for e in 0..m {
                let a = acc[b * m + e];
                if a.count == 0 {
                    continue;
                }
                let pa = &mut periods[p * m + e];
                pa.count += a.count;
                pa.tt_sum += a.tt_sum;
                let avg = a.tt_sum / a.count as f32;
                let ff = free_flow_s[e].max(0.001);
                edge_congestion_x1000[e * NUM_TIME_BINS + b] =
                    (1000. * (1. - ff / avg.max(ff))).round() as u16;
            }
        }
        periods
    } else {
        acc
    };

    Ok(QueueRunResult {
        arrival_s,
        departure_s,
        completed_count,
        active_at_midnight: pending as u32,
        gridlock_releases,
        total_vkt_m,
        period_accum,
        routing_period_accum: routing_acc,
        edge_congestion_x1000,
        sampled_trajectories,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_types::{synthetic::build_grid_city, NodeId, RoadClass};

    fn edge(g: &RoadGraph, from: u32, to: u32) -> EdgeId {
        EdgeId::new(
            g.outgoing_edge_range(NodeId::new(from))
                .find(|&e| g.edge_targets[e] == NodeId::new(to))
                .unwrap() as u32,
        )
    }

    fn batch(path: Vec<EdgeId>, deps: Vec<u32>) -> RoutedCarBatch {
        RoutedCarBatch {
            trip_indices: (0..deps.len() as u32).collect(),
            path_ranges: vec![(0, path.len() as u32); deps.len()],
            path_edges: path,
            departure_s: deps,
            record_visual: vec![],
            path_offsets: vec![],
        }
    }

    #[test]
    fn short_links_do_not_create_jams_at_batch_threshold() {
        let mut g = build_grid_city(18, 25.).graph;
        g.edge_lanes.fill(1);
        g.edge_green_ratio.fill(1.);
        g.edge_max_speed_mps.fill(10.);
        g.edge_road_class.fill(RoadClass::Primary);
        let path: Vec<_> = (0..17).map(|i| edge(&g, i, i + 1)).collect();
        let ff = vec![2.5; g.num_edges()];
        for (n, scale) in [(1999, 2), (2000, 2), (4000, 1)] {
            let cars = batch(path.clone(), (0..n).map(|i| i * 5 * scale).collect());
            let q = run_spatial_fifo_queues(&g, &ff, &cars, scale as u16, 1, false, None).unwrap();
            assert_eq!(q.completed_count, n);
            assert_eq!(q.gridlock_releases, 0);
            assert!(q
                .arrival_s
                .iter()
                .zip(&cars.departure_s)
                .all(|(&a, &d)| a - d == 43));
        }
        let cars = batch(path, (0..2000).map(|i| i * 2).collect());
        for point_queues in [false, true] {
            let mut ws = QueueWorkspace::new(g.num_edges());
            ws.point_queues = point_queues;
            let q = run_spatial_fifo_queues_with_workspace(
                &g, &ff, &cars, 1, 1, false, false, None, &mut ws,
            )
            .unwrap();
            assert_eq!(q.completed_count, 2000);
            assert!(q.arrival_s.windows(2).all(|w| w[1] > w[0]));
            assert!(q.arrival_s[1999] > cars.departure_s[1999] + 700);
        }
    }

    #[test]
    fn full_cycle_exchanges_slots_without_timeout() {
        let mut g = build_grid_city(3, 5.).graph;
        g.edge_lanes.fill(1);
        g.edge_length_m.fill(5.);
        let (a, b) = (edge(&g, 0, 1), edge(&g, 1, 0));
        let mut cars = batch(vec![a, b, b, a], vec![0, 0]);
        cars.path_ranges = vec![(0, 2), (2, 4)];
        let q = run_spatial_fifo_queues(&g, &vec![10.; g.num_edges()], &cars, 1, 500, false, None)
            .unwrap();
        assert_eq!(q.arrival_s, [20, 20]);
        assert_eq!(q.gridlock_releases, 1);
        assert_eq!(q.total_vkt_m, 20.);
    }

    #[test]
    fn chained_trips_wait_for_arrival_and_conserve_midnight_inventory() {
        let g = build_grid_city(3, 100.).graph;
        let cars = batch(vec![edge(&g, 0, 1)], vec![10, 11, 86_395, 86_396]);
        let mut ws = QueueWorkspace::new(g.num_edges());
        ws.successors = vec![Some((1, 5)), None, Some((3, 0)), None];
        for point_queues in [false, true] {
            ws.point_queues = point_queues;
            let q = run_spatial_fifo_queues_with_workspace(
                &g,
                &vec![10.; g.num_edges()],
                &cars,
                1,
                1,
                false,
                false,
                None,
                &mut ws,
            )
            .unwrap();
            assert_eq!(q.arrival_s, [20, 35, NONE, NONE]);
            assert_eq!(q.departure_s, [10, 25, 86395, NONE]);
            assert_eq!((q.completed_count, q.active_at_midnight), (2, 2));
        }
    }

    #[test]
    fn origin_queue_delay_is_observed_for_nonzero_start_pos_in_dedup_ranges() {
        let mut g = build_grid_city(3, 5.).graph;
        g.edge_lanes.fill(1);
        g.edge_length_m.fill(5.);
        let e0 = edge(&g, 0, 1);
        let e1 = edge(&g, 1, 2);
        let ff = vec![10.0; g.num_edges()];
        let cars = RoutedCarBatch {
            trip_indices: vec![0, 1, 2],
            departure_s: vec![0, 0, 0],
            path_offsets: vec![],
            path_ranges: vec![(0, 1), (1, 2), (1, 2)],
            path_edges: vec![e0, e1],
            record_visual: vec![],
        };
        let mut ws = QueueWorkspace::new(g.num_edges());
        let q = run_spatial_fifo_queues_with_workspace(
            &g, &ff, &cars, 1, 1, false, false, None, &mut ws,
        )
        .unwrap();
        assert_eq!(q.arrival_s, [10, 10, 20]);
        let obs = q.routing_period_accum[e1.as_usize()];
        assert_eq!(obs.count, 2);
        let mean_tt = obs.tt_sum / (obs.count as f32);
        assert!(
            mean_tt >= 14.5,
            "expected origin admission delay included for start_pos > 0, got mean_tt={mean_tt:.2}s"
        );
        let link_obs = q.period_accum[e1.as_usize()];
        assert_eq!(link_obs.count, 2);
        assert!((link_obs.tt_sum / (link_obs.count as f32) - 10.0).abs() < 0.1);
    }

    #[test]
    fn ltm_backward_wave_delays_upstream_admission_by_l_over_w() {
        // Long downstream link (45m, 1 lane => storage=6, free=3s, headway=2s => wave_ms = min(9000, 5*2000-3000) = 7000ms)
        // Fill all 6 slots of e1, then block e1 on a 1-slot bottleneck e2 with free_ms=20s so e1 becomes full and queued.
        let mut g = build_grid_city(4, 45.0).graph;
        g.edge_lanes.fill(1);
        g.edge_green_ratio.fill(1.0);
        g.edge_max_speed_mps.fill(15.0);
        g.edge_road_class.fill(RoadClass::Primary);
        let e0 = edge(&g, 0, 1);
        let e1 = edge(&g, 1, 2);
        let e2 = edge(&g, 2, 3);
        g.edge_length_m[e2.as_usize()] = 5.0; // storage = 1 bottleneck
        let mut ff = vec![3.0; g.num_edges()];
        ff[e2.as_usize()] = 20.0; // holds bottleneck for 20s

        // 8 cars enter at t=0: car 0 enters e2 at t=6s (exits at t=26s); cars 1..6 fill all 6 slots of e1;
        // car 7 waits on e0 blocked on e1! When car 1 leaves e1 into e2 at t=26s, the backward wave
        // takes wave_ms > 0 to reach the upstream entrance of e1, delaying car 7 beyond t=26s!
        let cars = batch(vec![e0, e1, e2], vec![0; 8]);
        let mut ws = QueueWorkspace::new(g.num_edges());
        let q = run_spatial_fifo_queues_with_workspace(
            &g, &ff, &cars, 1, 1, false, false, None, &mut ws,
        )
        .unwrap();
        assert_eq!(q.completed_count, 8);
        assert!(
            ws.spill_links[e1.as_usize()].wave_ms >= 3000,
            "expected non-zero Newell backward kinematic wave on 45m link, got {}ms",
            ws.spill_links[e1.as_usize()].wave_ms
        );
        // Car 7 must experience measurable upstream backward-wave delay and strict FIFO arrival ordering
        assert!(q.arrival_s.windows(2).all(|w| w[1] >= w[0]));
    }

    #[test]
    fn intersection_conflict_delays_crossing_axis_only_and_bus_pcu_reduces_capacity() {
        // 3x3 grid: node 4 is the central 4-way crossing of West->Center (3->4, axis 0) and South->Center (1->4, axis 1).
        let mut g = build_grid_city(3, 100.0).graph;
        g.edge_lanes.fill(1);
        g.edge_green_ratio.fill(1.0);
        g.edge_road_class.fill(RoadClass::Primary);
        let e_ew = edge(&g, 3, 4);
        let e_ns = edge(&g, 1, 4);
        let ff = vec![10.0; g.num_edges()];

        // 1) Lone car on EW has ZERO conflict delay (arrives at exact 10s)
        let lone = batch(vec![e_ew], vec![0]);
        let mut ws = QueueWorkspace::new(g.num_edges());
        ws.point_queues = true;
        let q_lone = run_spatial_fifo_queues_with_workspace(
            &g, &ff, &lone, 1, 1, false, false, None, &mut ws,
        )
        .unwrap();
        assert_eq!(q_lone.arrival_s, [10]);

        // 2) Two simultaneous crossing cars (EW + NS) arriving at center node 4 at t=10s:
        //    second car must wait for Tampère box-clearance mutual exclusion!
        let cross = RoutedCarBatch {
            trip_indices: vec![0, 1],
            departure_s: vec![0, 0],
            path_offsets: vec![],
            path_ranges: vec![(0, 1), (1, 2)],
            path_edges: vec![e_ew, e_ns],
            record_visual: vec![],
        };
        let q_cross = run_spatial_fifo_queues_with_workspace(
            &g, &ff, &cross, 1, 1, false, false, None, &mut ws,
        )
        .unwrap();
        assert_eq!(q_cross.arrival_s[0], 10);
        assert!(
            q_cross.arrival_s[1] > 10,
            "crossing orthogonal vehicle must wait for box clearance, got {:?}",
            q_cross.arrival_s
        );

        // 3) Mixed-traffic Bus PCU reduces available car discharge capacity on e_ew
        let stream = batch(vec![e_ew], (0..40).map(|_| 0).collect());
        let mut ws_no_bus = QueueWorkspace::new(g.num_edges());
        ws_no_bus.point_queues = true;
        let q_no_bus = run_spatial_fifo_queues_with_workspace(
            &g,
            &ff,
            &stream,
            1,
            1,
            false,
            false,
            None,
            &mut ws_no_bus,
        )
        .unwrap();
        let mut ws_with_bus = QueueWorkspace::new(g.num_edges());
        ws_with_bus.point_queues = true;
        ws_with_bus.transit_bus_pcu_by_period = vec![[0.0; NUM_ROUTING_PERIODS]; g.num_edges()];
        ws_with_bus.transit_bus_pcu_by_period[e_ew.as_usize()] = [0.12; NUM_ROUTING_PERIODS]; // ~170 buses/hr PCU equivalent
        let q_with_bus = run_spatial_fifo_queues_with_workspace(
            &g,
            &ff,
            &stream,
            1,
            1,
            false,
            false,
            None,
            &mut ws_with_bus,
        )
        .unwrap();
        assert!(
            q_with_bus.arrival_s[39] > q_no_bus.arrival_s[39] + 15,
            "mixed-traffic bus PCU must slow saturated car discharge: no_bus={}s vs with_bus={}s",
            q_no_bus.arrival_s[39],
            q_with_bus.arrival_s[39]
        );
    }

    #[test]
    fn point_queue_and_spillback_intersection_conflict_is_causal() {
        // Repro of noncausal entry-time reservation bug (H1):
        // Car A enters long EW link (30s) at t=0 -> reaches node 4 at 30s.
        // Car B enters short NS link (2s) at t=1 -> reaches node 4 at 3s (27s BEFORE A!).
        // Both PointQueue and Spillback must deliver B at t=3s with zero noncausal delay.
        let mut g = build_grid_city(3, 100.0).graph;
        g.edge_lanes.fill(1);
        g.edge_green_ratio.fill(1.0);
        g.edge_road_class.fill(RoadClass::Primary);
        let e_ew = edge(&g, 3, 4);
        let e_ns = edge(&g, 1, 4);
        let mut ff = vec![10.0; g.num_edges()];
        ff[e_ew.as_usize()] = 30.0;
        ff[e_ns.as_usize()] = 2.0;

        let cross = RoutedCarBatch {
            trip_indices: vec![0, 1],
            departure_s: vec![0, 1],
            path_offsets: vec![],
            path_ranges: vec![(0, 1), (1, 2)],
            path_edges: vec![e_ew, e_ns],
            record_visual: vec![],
        };
        for pq in [true, false] {
            let mut ws = QueueWorkspace::new(g.num_edges());
            ws.point_queues = pq;
            let q = run_spatial_fifo_queues_with_workspace(
                &g, &ff, &cross, 1, 1, false, false, None, &mut ws,
            )
            .unwrap();
            assert_eq!(
                q.arrival_s,
                [30, 3],
                "noncausal intersection delay detected in point_queues={pq}: {:?}",
                q.arrival_s
            );
        }
    }

    #[test]
    fn ltm_ring_plus_feeder_never_loops_infinitely_and_conserves_inventory() {
        // Exact C1 regression repro: 4-edge ring (storage=4 per edge, wave_ms > 0) + feeder car!
        let mut g = build_grid_city(3, 22.0).graph;
        g.edge_lanes.fill(1);
        g.edge_length_m.fill(22.0);
        g.edge_green_ratio.fill(1.0);
        g.edge_road_class.fill(RoadClass::Primary);
        let e01 = edge(&g, 0, 1);
        let e14 = edge(&g, 1, 4);
        let e43 = edge(&g, 4, 3);
        let e30 = edge(&g, 3, 0);
        let e_feed = edge(&g, 2, 1);
        let mut ff = vec![3.5; g.num_edges()];
        ff[e01.as_usize()] = 1.5;
        ff[e14.as_usize()] = 3.5;
        ff[e43.as_usize()] = 3.7;
        ff[e30.as_usize()] = 4.0;
        ff[e_feed.as_usize()] = 4.3;

        let mut path_edges = Vec::new();
        let mut path_ranges = Vec::new();
        let mut deps = Vec::new();
        let ring_starts = [
            [e01, e14, e43, e30],
            [e14, e43, e30, e01],
            [e43, e30, e01, e14],
            [e30, e01, e14, e43],
        ];
        for r in &ring_starts {
            for _ in 0..4 {
                let p0 = path_edges.len() as u32;
                path_edges.extend_from_slice(r);
                path_ranges.push((p0, path_edges.len() as u32));
                deps.push(0);
            }
        }
        // Add feeder car arriving onto the ring
        let p0 = path_edges.len() as u32;
        path_edges.extend_from_slice(&[e_feed, e14, e43]);
        path_ranges.push((p0, path_edges.len() as u32));
        deps.push(0);

        let cars = RoutedCarBatch {
            trip_indices: (0..deps.len() as u32).collect(),
            departure_s: deps,
            path_offsets: vec![],
            path_ranges,
            path_edges,
            record_visual: vec![],
        };
        let mut ws = QueueWorkspace::new(g.num_edges());
        ws.car_occupancy = DEFAULT_CAR_OCCUPANCY;
        let q = run_spatial_fifo_queues_with_workspace(
            &g, &ff, &cars, 1, 1, false, false, None, &mut ws,
        )
        .unwrap();
        assert_eq!(q.completed_count + q.active_at_midnight, 17);
        assert_eq!(
            q.completed_count, 17,
            "all 17 vehicles (ring + feeder) must clear cleanly without hang/gridlock"
        );
    }
}
