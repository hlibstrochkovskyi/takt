use crate::common::{
    routing_period, BIN_SECONDS, NUM_ROUTING_PERIODS, NUM_TIME_BINS, SECONDS_PER_DAY,
};
use crate::error::SimError;
use core_types::{EdgeId, RoadGraph};

const NONE: u32 = u32::MAX;
const DAY_MS: u32 = SECONDS_PER_DAY * 1000;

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

/// Compact 12-byte point-queue link state (fits 123k links into ~1.4 MB L2/L3 cache!).
#[derive(Clone, Copy, Default)]
struct PointLink {
    free_ms: u32,
    headway_ms: u32,
    next_exit: u32,
}

/// Compact 40-byte intrusive-list spillback link state (ZERO per-link heap allocations!).
#[derive(Clone, Copy)]
struct SpillLink {
    occ_head: u32,
    occ_tail: u32,
    occ_len: u32,
    wait_head: u32,
    wait_tail: u32,
    free_ms: u32,
    headway_ms: u32,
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
            headway_ms: 1,
            next_exit: 0,
            storage: 1,
            blocked_on: NONE,
        }
    }
}

#[derive(Clone, Copy, Default)]
struct PointCar {
    pos: u32,
    end: u32,
    visual: u32, // NONE if not recorded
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
            wheel: EventWheel::new(),
            cur_bin_acc: vec![BinAccum::default(); num_edges],
            successors: Vec::new(),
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
fn observe_bin_or_period(acc: &mut [BinAccum], m: usize, e: usize, enter: u32, exit: u32, bins: bool) {
    let slot = if bins {
        (enter / 1000 / BIN_SECONDS) as usize
    } else {
        routing_period(enter / 1000)
    };
    let a = &mut acc[slot * m + e];
    a.count += 1;
    a.tt_sum += (exit - enter) as f32 * 0.001;
}

/// Flushes the L2-cache-hot `cur_bin_acc` for `bin` into `edge_congestion_x1000` & `period_accum`,
/// zeroing `cur_bin_acc` in one sequential pass!
fn flush_active_bin(
    bin: usize,
    m: usize,
    free_flow_s: &[f32],
    cur_bin_acc: &mut [BinAccum],
    period_accum: &mut [BinAccum],
    edge_congestion_x1000: &mut [u16],
) {
    let p = routing_period(bin as u32 * BIN_SECONDS);
    let p_base = p * m;
    for e in 0..m {
        let a = cur_bin_acc[e];
        if a.count == 0 {
            continue;
        }
        cur_bin_acc[e] = BinAccum::default();
        let pa = &mut period_accum[p_base + e];
        pa.count += a.count;
        pa.tt_sum += a.tt_sum;
        let avg = a.tt_sum / a.count as f32;
        let ff = free_flow_s[e].max(0.001);
        edge_congestion_x1000[e * NUM_TIME_BINS + bin] =
            (1000. * (1. - ff / avg.max(ff))).round() as u16;
    }
}

/// Ultra-fast, mathematically exact Point-Queue kernel (storage = ∞, discharge capacity exact):
/// - Zero `VecDeque`s, zero `SpillLink` overhead (`PointLink` = 12 bytes/edge, L2/L3 resident!).
/// - Computes `exit = max(now + free_ms, next_exit)` immediately upon link entry -> `enter_bin == cur_bin`
///   100% of the time, eliminating the 94.5 MB random-access bin matrix completely!
/// - Zero duplicate `routing_period_accum` writes (identically equals `period_accum` in Point Queue mode).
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
        let vps = graph.edge_outflow_capacity_vps(EdgeId::new(e as u32)) * lanes / raw as f32;
        l.free_ms = (free_flow_s[e].max(0.001) * 1000.).round() as u32;
        l.headway_ms = (veh_scale * 1000. / vps.max(0.0001)).round().max(1.) as u32;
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
        cars.push(PointCar { pos, end, visual });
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
                flush_active_bin(
                    active_bin,
                    m,
                    free_flow_s,
                    &mut ws.cur_bin_acc,
                    &mut period_accum,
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
        let link = &mut ws.point_links[e];
        let ready = now.saturating_add(link.free_ms);
        let exit = ready.max(link.next_exit);
        link.next_exit = exit.saturating_add(link.headway_ms);

        let obs_exit = exit.min(DAY_MS);
        let dt_s = (obs_exit - now) as f32 * 0.001;
        if record_96_bins {
            let a = &mut ws.cur_bin_acc[e];
            a.count += 1;
            a.tt_sum += dt_s;
        } else {
            let p = routing_period(now / 1000);
            let a = &mut period_accum[p * m + e];
            a.count += 1;
            a.tt_sum += dt_s;
        }

        if exit >= DAY_MS {
            // Still en route on link `e` at midnight
            active_on_links += 1;
            continue;
        }

        total_vkt_m += edge_len[e] as f64;
        if car.visual != NONE {
            sampled_trajectories[car.visual as usize].edges.push((
                EdgeId::new(e as u32),
                now as f32 * 0.001,
                exit as f32 * 0.001,
            ));
        }

        if car.pos < car.end {
            ws.wheel.schedule(exit, id);
        } else {
            arrival_s[i] = ((exit + 500) / 1000).min(SECONDS_PER_DAY - 1);
            completed_count += 1;
            if let Some(&(next, delay)) = ws.successors.get(i).and_then(Option::as_ref) {
                let start =
                    batch.departure_s[next].max(exit.div_ceil(1000).saturating_add(delay));
                ws.wheel.schedule(start.saturating_mul(1000), next as u32);
            }
        }
    }

    if record_96_bins {
        flush_active_bin(
            active_bin,
            m,
            free_flow_s,
            &mut ws.cur_bin_acc,
            &mut period_accum,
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

    // Spatial Spillback kernel with zero-allocation intrusive linked-lists & O(1) EventWheel!
    ws.wheel.reset(n);
    ws.spill_links.resize(m, SpillLink::default());
    for (e, l) in ws.spill_links.iter_mut().enumerate() {
        *l = SpillLink::default();
        let raw = graph.edge_lanes[e].max(1);
        let exclusive = raw > 1
            && dedicated_lane_mask
                .and_then(|mask| mask.get(e))
                .copied()
                .unwrap_or(false);
        let lanes = (raw - u8::from(exclusive)) as f32;
        let vps = graph.edge_outflow_capacity_vps(EdgeId::new(e as u32)) * lanes / raw as f32;
        l.free_ms = (free_flow_s[e].max(0.001) * 1000.).round() as u32;
        l.headway_ms = (veh_scale * 1000. / vps.max(0.0001)).round().max(1.) as u32;
        l.storage = ((graph.edge_length_m[e] * lanes / (7.5 * veh_scale)).ceil() as u32).max(1);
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

    while let Some((now, id)) = ws.wheel.pop() {
        cycle.clear();
        let i = id as usize;
        if departure_s[i] == NONE {
            departure_s[i] = now / 1000;
            cars[i].origin_ready = now;
        }
        let car = &cars[i];
        let target = (car.pos < car.end).then(|| batch.path_edges[car.pos as usize].as_usize());
        if let Some(e) = target {
            if ws.spill_links[e].occ_len >= ws.spill_links[e].storage {
                if car.edge != NONE {
                    let src = car.edge as usize;
                    let mut at = e;
                    while ws.spill_links[at].blocked_on != NONE {
                        let next = ws.spill_links[at].blocked_on as usize;
                        cycle.push((at, next));
                        at = next;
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
                        ws.spill_links[src].blocked_on = e as u32;
                        // Push `id` onto back of `e`'s intrusive waiting list
                        ws.next_wait[i] = NONE;
                        let link_e = &mut ws.spill_links[e];
                        if link_e.wait_tail == NONE {
                            link_e.wait_head = id;
                            link_e.wait_tail = id;
                        } else {
                            ws.next_wait[link_e.wait_tail as usize] = id;
                            link_e.wait_tail = id;
                        }
                        continue;
                    }
                } else {
                    // Origin waiting car pushed onto back of `e`'s intrusive waiting list
                    ws.next_wait[i] = NONE;
                    let link_e = &mut ws.spill_links[e];
                    if link_e.wait_tail == NONE {
                        link_e.wait_head = id;
                        link_e.wait_tail = id;
                    } else {
                        ws.next_wait[link_e.wait_tail as usize] = id;
                        link_e.wait_tail = id;
                    }
                    continue;
                }
            }
        }

        let mut moving = id;
        loop {
            let idx = moving as usize;
            let source = cars[idx].edge;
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
                link.next_exit = now.saturating_add(link.headway_ms);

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
                if cycle.is_empty() && link.occ_len < link.storage {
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
                }
            }
            if car.pos < car.end {
                let e = batch.path_edges[car.pos as usize].as_usize();
                car.pos += 1;
                car.edge = e as u32;
                car.entered = now;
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
}
