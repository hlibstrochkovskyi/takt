use crate::common::{
    routing_period, BIN_SECONDS, NUM_ROUTING_PERIODS, NUM_TIME_BINS, SECONDS_PER_DAY,
};
use crate::error::SimError;
use core_types::{EdgeId, RoadGraph};
use std::cmp::Reverse;
use std::collections::{BinaryHeap, VecDeque};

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

// The calendar buckets are an index only. Events within a second (including events
// added during that second) execute in timestamp order. No region boundary or tick
// changes a vehicle's exit time. Each edge has at most one scheduled discharge.
type Event = Reverse<(u32, u32)>;

#[derive(Default)]
struct Link {
    occupants: VecDeque<u32>,
    // Demand at origins and blocked upstream heads compete for space in arrival order.
    waiting: VecDeque<u32>,
    free_ms: u32,
    headway_ms: u32,
    next_exit: u32,
    storage: usize,
    blocked_on: Option<usize>,
}

#[derive(Default)]
struct Car {
    start_pos: u32,
    pos: u32,
    end: u32,
    edge: Option<usize>,
    entered: u32,
    /// Timestamp (ms) when this car first became ready to enter its first edge (origin admission queue start).
    origin_ready: u32,
    visual: Option<usize>,
}

pub struct QueueWorkspace {
    pub(super) point_queues: bool,
    pub(super) car_occupancy: f32,
    links: Vec<Link>,
    calendar: Vec<Vec<Event>>,
    current: BinaryHeap<Event>,
    now_s: usize,
    // Optional car-tour constraints, aligned with the packed batch.
    pub(super) successors: Vec<Option<(usize, u32)>>,
}

impl QueueWorkspace {
    pub fn new(num_edges: usize) -> Self {
        Self {
            point_queues: false,
            car_occupancy: 1.0,
            links: (0..num_edges).map(|_| Link::default()).collect(),
            calendar: vec![Vec::new(); SECONDS_PER_DAY as usize],
            current: BinaryHeap::new(),
            now_s: 0,
            successors: Vec::new(),
        }
    }

    fn schedule(&mut self, time: u32, car: u32) {
        if time >= DAY_MS {
            return;
        }
        let bucket = (time / 1000) as usize;
        let ev = Reverse((time, car));
        if bucket == self.now_s {
            self.current.push(ev);
        } else {
            debug_assert!(bucket > self.now_s);
            self.calendar[bucket].push(ev);
        }
    }

    fn pop(&mut self) -> Option<(u32, u32)> {
        loop {
            if let Some(Reverse(event)) = self.current.pop() {
                return Some(event);
            }
            self.now_s += 1;
            let events = self.calendar.get_mut(self.now_s)?;
            if !events.is_empty() {
                self.current.extend(events.drain(..));
            }
        }
    }

    fn schedule_head(&mut self, e: usize, cars: &[Car]) {
        let link = &self.links[e];
        if let Some(&id) = link.occupants.front() {
            let ready = cars[id as usize].entered.saturating_add(link.free_ms);
            self.schedule(ready.max(link.next_exit), id);
        }
    }
}

fn observe(acc: &mut [BinAccum], m: usize, e: usize, enter: u32, exit: u32, bins: bool) {
    let period = if bins {
        (enter / 1000 / BIN_SECONDS) as usize
    } else {
        routing_period(enter / 1000)
    };
    let a = &mut acc[period * m + e];
    a.count += 1;
    a.tt_sum += (exit - enter) as f32 * 0.001;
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
    ws.now_s = 0;
    ws.current.clear();
    for bucket in &mut ws.calendar {
        bucket.clear()
    }
    ws.links.resize_with(m, Link::default);
    for (e, l) in ws.links.iter_mut().enumerate() {
        l.occupants.clear();
        l.waiting.clear();
        l.blocked_on = None;
        l.next_exit = 0;
        let raw = graph.edge_lanes[e].max(1);
        let exclusive = raw > 1
            && dedicated_lane_mask
                .and_then(|m| m.get(e))
                .copied()
                .unwrap_or(false);
        let lanes = (raw - u8::from(exclusive)) as f32;
        let vps = graph.edge_outflow_capacity_vps(EdgeId::new(e as u32)) * lanes / raw as f32;
        l.free_ms = (free_flow_s[e].max(0.001) * 1000.).round() as u32;
        l.headway_ms = (veh_scale * 1000. / vps.max(0.0001)).round().max(1.) as u32;
        l.storage = if ws.point_queues {
            usize::MAX
        } else {
            ((graph.edge_length_m[e] * lanes / (7.5 * veh_scale)).ceil() as usize).max(1)
        };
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
            Some(sampled_trajectories.len() - 1)
        } else {
            None
        };
        cars.push(Car {
            start_pos: pos,
            pos,
            end,
            visual,
            ..Car::default()
        });
        if !dependent[i] {
            ws.schedule(dep.saturating_mul(1000), i as u32);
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
    let mut gridlock_releases = 0;
    let mut cycle = Vec::new();
    while let Some((now, id)) = ws.pop() {
        cycle.clear();
        let i = id as usize;
        if departure_s[i] == NONE {
            departure_s[i] = now / 1000;
            cars[i].origin_ready = now;
        }
        let car = &cars[i];
        let target = (car.pos < car.end).then(|| batch.path_edges[car.pos as usize].as_usize());
        if let Some(e) = target {
            if ws.links[e].occupants.len() >= ws.links[e].storage {
                if let Some(src) = car.edge {
                    // A chain of full links may close a cycle. Every head in the cycle
                    // is discharge-ready. Exchange their slots simultaneously, without
                    // forcing cars into full links merely because a timeout elapsed.
                    let mut at = e;

                    while let Some(next) = ws.links[at].blocked_on {
                        cycle.push((at, next));
                        at = next;
                    }
                    if at == src {
                        for &(from, to) in &cycle {
                            let head = ws.links[from].occupants[0];
                            let waiting = &mut ws.links[to].waiting;
                            let idx = waiting
                                .iter()
                                .position(|&x| x == head)
                                .expect("blocked FIFO head");
                            waiting.remove(idx);
                            ws.links[from].blocked_on = None;
                        }
                        gridlock_releases += 1;
                    } else {
                        ws.links[src].blocked_on = Some(e);
                        ws.links[e].waiting.push_back(id);
                        continue;
                    }
                } else {
                    ws.links[e].waiting.push_back(id);
                    continue;
                }
            }
        }
        // The normal case is one move. For a cycle, remove every head before
        // admitting a waiting origin or unrelated upstream traffic.
        let mut moving = id;
        loop {
            let idx = moving as usize;
            let source = cars[idx].edge;
            let car = &mut cars[idx];
            let mut handoff = None;
            if let Some(src) = car.edge {
                let link = &mut ws.links[src];
                let front = link.occupants.pop_front();
                debug_assert_eq!(front, Some(moving));
                link.next_exit = now.saturating_add(link.headway_ms);
                // Record pure in-link traversal time (`car.entered..now`) in `acc` for bus running
                // times & congestion export, while recording origin-inclusive wait in `routing_acc`
                // so car SRA equilibrium sees spillback origin admission queues without charging buses!
                observe(&mut acc, m, src, car.entered, now, record_96_bins);
                let obs_enter = if car.pos == car.start_pos + 1 {
                    car.origin_ready
                } else {
                    car.entered
                };
                observe(&mut routing_acc, m, src, obs_enter, now, false);
                total_vkt_m += graph.edge_length_m[src] as f64;
                if let Some(v) = car.visual {
                    sampled_trajectories[v].edges.push((
                        EdgeId::new(src as u32),
                        car.entered as f32 / 1000.,
                        now as f32 / 1000.,
                    ));
                }
                if cycle.is_empty() && link.occupants.len() < link.storage {
                    if let Some(wake) = link.waiting.pop_front() {
                        // Reserve the newly vacated slot by handing it directly to the
                        // waiting vehicle, before another equal-time event can enter.
                        handoff = Some(wake);
                    }
                }
            }
            if car.pos < car.end {
                let e = batch.path_edges[car.pos as usize].as_usize();
                car.pos += 1;
                car.edge = Some(e);
                car.entered = now;
                let link = &mut ws.links[e];
                link.occupants.push_back(moving);
                if link.occupants.len() == 1 && source != Some(e) {
                    ws.schedule_head(e, &cars);
                }
            } else {
                car.edge = None;
                let arrive = ((now + 500) / 1000).min(SECONDS_PER_DAY - 1);
                arrival_s[idx] = arrive;
                completed_count += 1;
                if let Some(&(next, delay)) = ws.successors.get(idx).and_then(Option::as_ref) {
                    let start =
                        batch.departure_s[next].max(now.div_ceil(1000).saturating_add(delay));
                    ws.schedule(start.saturating_mul(1000), next as u32);
                }
            }
            if let Some(src) = source {
                ws.schedule_head(src, &cars);
            }
            if let Some(next) =
                handoff.or_else(|| cycle.pop().map(|(from, _)| ws.links[from].occupants[0]))
            {
                moving = next;
                if let Some(src) = cars[moving as usize].edge {
                    ws.links[src].blocked_on = None;
                }
            } else {
                break;
            }
        }
    }
    let mut pending = 0;
    for (e, link) in ws.links.iter().enumerate() {
        pending += link.occupants.len();
        for &id in &link.occupants {
            let c = &cars[id as usize];
            observe(&mut acc, m, e, c.entered, DAY_MS, record_96_bins);
            let obs_enter = if c.pos == c.start_pos + 1 {
                c.origin_ready
            } else {
                c.entered
            };
            observe(&mut routing_acc, m, e, obs_enter, DAY_MS, false);
        }
        for &id in &link.waiting {
            let c = &cars[id as usize];
            if c.edge.is_none() {
                pending += 1;
                // Midnight-censored origin queue contributes its delay to car routing observations
                // without polluting pure in-link bus travel times!
                observe(&mut routing_acc, m, e, c.origin_ready, DAY_MS, false);
            }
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

    #[test]
    fn origin_queue_delay_is_observed_for_nonzero_start_pos_in_dedup_ranges() {
        let mut g = build_grid_city(3, 5.).graph;
        g.edge_lanes.fill(1);
        g.edge_length_m.fill(5.);
        let e0 = edge(&g, 0, 1);
        let e1 = edge(&g, 1, 2);
        let ff = vec![10.0; g.num_edges()];
        // Trip 0 uses path_edges[0..1] = [e0]; Trips 1 & 2 share deduplicated slice [1..2] = [e1]
        // (start_pos = 1 > 0!). Edge e1 has storage = 1, so Trip 2 waits 10s at origin before entering!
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
        // Mean routing time on e1 must be (10s + 20s) / 2 = 15s (origin wait observed for start_pos > 0),
        // while pure in-link `period_accum` stays uncontaminated at 10s so buses aren't charged parking exits!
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
