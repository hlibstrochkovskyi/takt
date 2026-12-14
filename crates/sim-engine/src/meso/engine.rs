use crate::common::{
    car_cordon_toll_min, car_generalized_cost_with_parking_min, mnl_choose_3mode, routing_period,
    transit_generalized_cost_min, walk_generalized_cost_min, LineRidershipSummary,
    ParkingDensityGrid, SimConfig, SimMetrics, TravelMode, NUM_ROUTING_PERIODS, NUM_TIME_BINS,
};
use crate::error::SimError;
use crate::meso::road_queues::{
    run_spatial_fifo_queues_with_workspace, QueueRunResult, QueueWorkspace, RoutedCarBatch,
    SampledTrajectory,
};
use crate::raptor::{RaptorNetwork, TransitJourney, TransitLeg};
use crate::routing::{walk_edge_time_s, CarCch, CchMetric, CchScratch};
use core_types::{AccessMask, CityWorld, EdgeId, MetersXY, NodeId, StageTiming};
use demand_gen::{DemandModel, SplitMix64};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::hash::{BuildHasherDefault, Hasher};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use transit_model::TransitNetwork;

#[derive(Default)]
struct FastIntHasher(u64);
impl Hasher for FastIntHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = self.0.rotate_left(5) ^ (b as u64);
            self.0 = self.0.wrapping_mul(0x517c_c1b7_2722_0a95);
        }
    }
    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.0 = (self.0 ^ (i as u64)).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.0 = (self.0 ^ (i as u64)).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
}
type FastMap<K, V> = HashMap<K, V, BuildHasherDefault<FastIntHasher>>;

thread_local! {
    static THREAD_CCH_SCRATCH: RefCell<CchScratch> = RefCell::new(CchScratch::new(0));
}

#[inline]
fn with_cch_scratch<R, F: FnOnce(&mut CchScratch) -> R>(num_nodes: usize, f: F) -> R {
    THREAD_CCH_SCRATCH.with(|cell| {
        let mut scratch = cell.borrow_mut();
        scratch.ensure_size(num_nodes);
        f(&mut scratch)
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SimProgress {
    pub iteration: u32,
    pub total_iterations: u32,
    pub fraction: f32,
    pub message: String,
}

pub type SimProgressSink = Arc<dyn Fn(SimProgress) + Send + Sync>;

/// Direct coordinate polyline trajectory (used for animated Metro trains & transit vehicles).
#[derive(Debug, Clone)]
pub struct DirectTrajectory {
    pub mode: u8,
    pub points_xy: Vec<MetersXY>,
    pub timestamps_s: Vec<f32>,
}

/// Compact zero-copy X-Ray index kept inside `SimOutput` for instant (<5ms) Select-Link Analysis
/// and Agent Daily Tour inspection without shipping megabytes of routes to JavaScript.
#[derive(Debug, Clone, Default)]
pub struct SimXRayIndex {
    /// Final-iteration car trip indices (into `demand.trips`).
    pub car_trip_indices: Vec<u32>,
    /// Deduplicated `(start, end)` slices into `car_path_edges`, aligned with `car_trip_indices`.
    pub car_path_ranges: Vec<(u32, u32)>,
    pub car_path_edges: Vec<EdgeId>,
    /// Chosen mode (`0=Car, 1=Walk, 2=Transit, 255=Unreachable`) for every trip `0..num_trips`.
    pub trip_mode: Vec<u8>,
    /// Simulated door-to-door travel time in seconds for every trip `0..num_trips`.
    pub trip_duration_s: Vec<f32>,
}

/// Immutable result of a completed 24-hour multi-modal mesoscopic simulation run.
#[derive(Debug)]
pub struct SimOutput {
    pub config: SimConfig,
    pub metrics: SimMetrics,
    /// Converged 6-period road travel times (`[period][edge]`), reused by instant isochrones.
    pub period_road_tt: Vec<Vec<f32>>,
    /// Per-edge, per-15-min-bin congestion ratio in `0..=1000`.
    pub edge_congestion_x1000: Vec<u16>,
    /// Visually sampled car & pedestrian trajectories.
    pub sampled_trajectories: Vec<SampledTrajectory>,
    /// Animated transit vehicle runs (Metro trains, Trams, Buses) across 24h.
    pub transit_trajectories: Vec<DirectTrajectory>,
    /// Compact X-Ray index for Select-Link Analysis & Agent Inspector.
    pub xray: SimXRayIndex,
    pub timings: Vec<StageTiming>,
}

#[derive(Debug, Clone)]
struct TripPlan {
    mode: TravelMode,
    reachable: bool,
    walk_time_s: f32,
    transit_clock_s: f32,
    transit_transfers: u8,
    transit_legs: Vec<TransitLeg>,
    /// Shared immutable car route slice so trips sharing `(period, origin, dest)` share zero-copy storage!
    car_edges: Arc<[EdgeId]>,
    /// Precomputed route length (m) and free-flow time (s) so `sim_metrics_export` does ZERO edge loops!
    car_dist_m: f32,
    car_ff_s: f32,
}

const PERIOD_REP_SECS: [u32; NUM_ROUTING_PERIODS] = [
    3 * 3600,         // 0: Night (00:00–06:00)
    8 * 3600,         // 1: AM Peak (06:00–10:00)
    12 * 3600 + 1800, // 2: Midday (10:00–15:00)
    17 * 3600 + 1800, // 3: PM Peak (15:00–19:00)
    20 * 3600,        // 4: Evening (19:00–22:00)
    22 * 3600 + 1800, // 5: Late Evening (22:00–24:00, preserves pre-23:00 metro service)
];

const PERIOD_DURATION_H: [f32; NUM_ROUTING_PERIODS] = [6.0, 4.0, 5.0, 4.0, 3.0, 2.0];

/// Reusable per-city contraction hierarchy & walk-distance cache across repeated simulations
/// (e.g. Baseline -> Edit Transit -> Verify 24h in Desktop UI). 100% immutable road geometry!
pub struct SimRouterCache {
    pub num_edges: usize,
    pub walk_speed_mps: f32,
    pub max_walk_dist_m: f32,
    free_flow_s: Vec<f32>,
    walk_edge_s: Vec<f32>,
    car_cch: CarCch,
    free_flow_metric: CchMetric,
    walk_cch: CarCch,
    walk_metric: CchMetric,
    walk_pair_cache: Mutex<FastMap<(u32, u32), Option<f32>>>,
}

impl SimRouterCache {
    pub fn build(world: &CityWorld, walk_speed_mps: f32, max_walk_dist_m: f32) -> Self {
        let graph = &world.graph;
        let num_edges = graph.num_edges();
        let walk_speed = walk_speed_mps.max(0.5);
        let free_flow_s: Vec<f32> = (0..num_edges)
            .map(|e| graph.free_flow_time_s(EdgeId::new(e as u32)).max(0.5))
            .collect();
        let walk_edge_s: Vec<f32> = (0..num_edges)
            .map(|e| walk_edge_time_s(graph, e, walk_speed))
            .collect();
        let ((car_cch, free_flow_metric), (walk_cch, walk_metric)) = rayon::join(
            || {
                let cch = CarCch::build(graph);
                let m = cch.customize(&free_flow_s);
                (cch, m)
            },
            || {
                let cch = CarCch::build_for_access(graph, AccessMask::WALK);
                let m = cch.customize(&walk_edge_s);
                (cch, m)
            },
        );
        Self {
            num_edges,
            walk_speed_mps: walk_speed,
            max_walk_dist_m,
            free_flow_s,
            walk_edge_s,
            car_cch,
            free_flow_metric,
            walk_cch,
            walk_metric,
            walk_pair_cache: Mutex::new(FastMap::with_capacity_and_hasher(16384, Default::default())),
        }
    }

    #[inline]
    pub fn matches(&self, world: &CityWorld, config: &SimConfig) -> bool {
        self.num_edges == world.graph.num_edges()
            && (self.walk_speed_mps - config.walk_speed_mps.max(0.5)).abs() < 1e-4
            && (self.max_walk_dist_m - config.max_walk_dist_m).abs() < 1e-2
    }
}

/// Runs a 24-hour car+walk equilibrium simulation (no public transit overlay).
pub fn run_meso_simulation(
    world: &CityWorld,
    demand: &DemandModel,
    config: &SimConfig,
    cancel: Option<&AtomicBool>,
    progress: Option<SimProgressSink>,
) -> Result<SimOutput, SimError> {
    run_meso_simulation_with_transit_and_cache(world, demand, None, config, None, cancel, progress)
}

/// Runs the full multi-modal (Car + Walk + Bus/BRT/Tram/Metro via Batched RAPTOR) equilibrium
/// simulation with physical FIFO spillback queues, dedicated lane car-capacity reduction,
/// crowding & denied-boarding feedback, and animated transit vehicle export.
pub fn run_meso_simulation_with_transit(
    world: &CityWorld,
    demand: &DemandModel,
    transit: Option<&TransitNetwork>,
    config: &SimConfig,
    cancel: Option<&AtomicBool>,
    progress: Option<SimProgressSink>,
) -> Result<SimOutput, SimError> {
    run_meso_simulation_with_transit_and_cache(
        world, demand, transit, config, None, cancel, progress,
    )
}

/// Same as `run_meso_simulation_with_transit`, optionally reusing a prebuilt `SimRouterCache`
/// for the same city to skip CCH construction & already-solved walk pairs across transit edits.
pub fn run_meso_simulation_with_transit_and_cache(
    world: &CityWorld,
    demand: &DemandModel,
    transit: Option<&TransitNetwork>,
    config: &SimConfig,
    router_cache: Option<&SimRouterCache>,
    cancel: Option<&AtomicBool>,
    progress: Option<SimProgressSink>,
) -> Result<SimOutput, SimError> {
    if demand.trips.is_empty() {
        return Err(SimError::EmptyDemand);
    }
    if config.equilibrium_iters == 0 {
        return Err(SimError::InvalidConfig(
            "equilibrium_iters must be >= 1".into(),
        ));
    }

    let is_cancelled = || cancel.map(|c| c.load(Ordering::Relaxed)).unwrap_or(false);
    let emit = |iter: u32, frac: f32, msg: String| {
        if let Some(ref cb) = progress {
            cb(SimProgress {
                iteration: iter,
                total_iterations: config.equilibrium_iters,
                fraction: frac,
                message: msg,
            });
        }
    };

    let graph = &world.graph;
    let num_nodes = graph.num_nodes();
    let num_edges = graph.num_edges();
    let num_trips = demand.trips.len();
    let has_transit = transit.map(|t| !t.lines.is_empty()).unwrap_or(false);
    if let Some(tnet) = transit {
        tnet.check_consistency(world)
            .map_err(|e| SimError::InvalidConfig(format!("invalid transit network: {e}")))?;
    }
    let mut timings = Vec::new();

    // Mark multi-lane road edges claimed by dedicated BRT / Tram lanes (reduces car lanes by 1).
    // Single-lane streets are left as mixed traffic (matching RAPTOR's lane check).
    let dedicated_lane_mask: Option<Vec<bool>> = transit.map(|net| {
        let mut mask = vec![false; num_edges];
        for line in &net.lines {
            if line.dedicated_lane {
                for &e in line.forward_edges.iter().chain(line.reverse_edges.iter()) {
                    let ei = e.as_usize();
                    if ei < num_edges && graph.edge_lanes[ei] >= 2 {
                        mask[ei] = true;
                    }
                }
            }
        }
        mask
    });

    // 1. Precompute or reuse cached Car CCH & Walk CCH hierarchies (0 ms on warm Desktop re-sims!)
    let t_setup = Instant::now();
    emit(0, 0.04, "Precomputing free-flow times and contraction hierarchies".into());
    let walk_speed = config.walk_speed_mps.max(0.5);
    let max_walk_time_s = (config.max_walk_dist_m / walk_speed) * 1.4;
    let owned_cache: Option<SimRouterCache> = match router_cache {
        Some(c) if c.matches(world, config) => None,
        _ => Some(SimRouterCache::build(world, walk_speed, config.max_walk_dist_m)),
    };
    let rc: &SimRouterCache = owned_cache
        .as_ref()
        .unwrap_or_else(|| router_cache.unwrap());
    let free_flow_s: &[f32] = &rc.free_flow_s;
    let walk_edge_s: &[f32] = &rc.walk_edge_s;
    let car_cch: &CarCch = &rc.car_cch;
    let free_flow_metric: &CchMetric = &rc.free_flow_metric;
    let walk_cch: &CarCch = &rc.walk_cch;
    let walk_metric: &CchMetric = &rc.walk_metric;
    timings.push(StageTiming {
        stage: "router_alt_setup".into(),
        duration_ms: t_setup.elapsed().as_secs_f64() * 1000.0,
    });

    let mut period_tt: Vec<Vec<f32>> = vec![free_flow_s.to_vec(); NUM_ROUTING_PERIODS];

    let visual_stride = if config.max_visual_trips == 0 || num_trips <= config.max_visual_trips {
        1usize
    } else {
        (num_trips / config.max_visual_trips).max(1)
    };

    // Precompute primary trip per agent_id FIRST!
    // Exact MNL Walk-Bound Pruning lazily evaluates walk distances ONLY for agents whose MNL draw
    // can actually pick Walk (skipping ~80% of walk queries with 100% mathematical bit-exactness!).
    let max_agent_id = demand
        .trips
        .agent_id
        .iter()
        .map(|a| a.as_usize())
        .max()
        .unwrap_or(0);
    let mut primary_trip_of_agent = vec![u32::MAX; max_agent_id + 1];
    for (ti, &aid) in demand.trips.agent_id.iter().enumerate() {
        let slot = &mut primary_trip_of_agent[aid.as_usize()];
        if *slot == u32::MAX {
            *slot = ti as u32;
        }
    }
    // Cached exact primary walk time per agent + cross-iteration/cross-run `(origin, dest)` walk cache!
    let mut primary_walk_cache: Vec<f32> = vec![f32::NAN; max_agent_id + 1];
    let mut walk_pair_cache: FastMap<(u32, u32), Option<f32>> = if owned_cache.is_none() {
        rc.walk_pair_cache
            .lock()
            .map(|g| g.clone())
            .unwrap_or_else(|_| FastMap::with_capacity_and_hasher(16384, Default::default()))
    } else {
        FastMap::with_capacity_and_hasher(16384, Default::default())
    };
    let mut total_walk_ms = 0.0f64;

    if is_cancelled() {
        return Err(SimError::Cancelled);
    }

    // Group trips by `(origin_zone, period)` ONCE so Batched One-to-All RAPTOR evaluates every
    // trip inside the parallel worker and drops `RaptorResult` immediately (O(trips) RAM instead of O(zones * stops))!
    let mut zone_period_buckets: Vec<((u16, usize), Vec<usize>)> = Vec::new();
    let mut zone_centers: Vec<MetersXY> = Vec::new();
    if has_transit {
        let max_z = demand
            .patterns
            .zones
            .iter()
            .map(|z| z.zone_idx as usize)
            .max()
            .unwrap_or(0);
        zone_centers = vec![MetersXY::default(); max_z + 1];
        for z in &demand.patterns.zones {
            zone_centers[z.zone_idx as usize] = z.center_xy;
        }
        let mut bucket_map: BTreeMap<(u16, usize), Vec<usize>> = BTreeMap::new();
        for ti in 0..num_trips {
            bucket_map
                .entry((
                    demand.trips.origin_zone[ti],
                    routing_period(demand.trips.departure_s[ti]),
                ))
                .or_default()
                .push(ti);
        }
        zone_period_buckets = bucket_map.into_iter().collect();
    }

    let empty_edges: Arc<[EdgeId]> = Arc::from([]);
    let mut plans: Vec<TripPlan> = vec![
        TripPlan {
            mode: TravelMode::Car,
            reachable: false,
            walk_time_s: f32::INFINITY,
            transit_clock_s: f32::INFINITY,
            transit_transfers: 0,
            transit_legs: Vec::new(),
            car_edges: Arc::clone(&empty_edges),
            car_dist_m: 0.0,
            car_ff_s: 0.0,
        };
        num_trips
    ];

    // Persistent split crowding state across iterations:
    // (1) multiplicative in-vehicle crowding discomfort per segment,
    // (2) per-stop denied-boarding wait (seconds) charged ONCE at boarding!
    let mut saved_crowd_mult: Option<Vec<[Vec<f32>; NUM_ROUTING_PERIODS]>> = None;
    let mut saved_denied_wait: Option<Vec<[Vec<f32>; NUM_ROUTING_PERIODS]>> = None;

    let mut total_raptor_ms = 0.0f64;
    let mut total_routing_ms = 0.0f64;
    let mut total_queues_ms = 0.0f64;
    let mut iteration_deltas = Vec::with_capacity(config.equilibrium_iters as usize);
    let mut final_queue_res: Option<QueueRunResult> = None;
    let mut final_raptor: Option<RaptorNetwork> = None;
    let mut final_denied_boardings = 0u32;
    let mut final_peak_crowding = 0.0f32;
    let mut final_line_ridership: Vec<LineRidershipSummary> = Vec::new();
    let mut queue_ws = QueueWorkspace::new(num_edges);
    // Reusable deduplicated car-batch buffers across equilibrium iterations (L3-cache-resident!)
    let mut car_batch = RoutedCarBatch {
        trip_indices: Vec::with_capacity(num_trips / 2),
        departure_s: Vec::with_capacity(num_trips / 2),
        path_offsets: Vec::new(),
        path_ranges: Vec::with_capacity(num_trips / 2),
        path_edges: Vec::with_capacity(num_trips * 8),
        record_visual: Vec::with_capacity(num_trips / 2),
    };
    let mut route_dedup: FastMap<(usize, usize), (u32, u32)> =
        FastMap::with_capacity_and_hasher(16384, Default::default());
    // Self-Regulated Averaging (Liu, He & He 2009) equilibrium step accumulator
    let mut sra_beta = 1.0f32;
    let mut prev_rel_delta = f32::INFINITY;
    let scale = demand.trips.agent_scale.max(1) as u32;

    // Rotating Stratified Multi-Grid Equilibrium (RSMGE):
    // For large real-world cities (`>= 20k` trips, `>= 4` iters, `agent_scale <= 2`),
    // warm-up iterations rotate through `K` stratified cohorts (`aid % K == iter % K`) at exact
    // proportional super-agent scaling (`scale * K <= 4`), naturally diversifying routes across
    // parallel corridors while cutting warm-up RAPTOR, CCH, and FIFO queue work by `K`x!
    // The final iteration (`is_last`) ALWAYS runs 100% of all simulated trips at exact `demand.trips.agent_scale`!
    let use_multigrid = config.equilibrium_iters >= 4
        && num_trips >= 20_000
        && demand.trips.agent_scale <= 2;
    let mg_cohorts: usize = if !use_multigrid {
        1
    } else if demand.trips.agent_scale == 2 {
        2
    } else if config.equilibrium_iters >= 5 {
        4
    } else {
        3
    };
    let mut agent_planned = vec![false; max_agent_id + 1];
    let parking_grid = ParkingDensityGrid::build(world);

    for iter in 0..config.equilibrium_iters {
        if is_cancelled() {
            return Err(SimError::Cancelled);
        }
        let is_last = iter + 1 == config.equilibrium_iters;
        let is_coarse = use_multigrid && !is_last;
        let active_cohort = (iter as usize) % mg_cohorts;
        let iter_scale: u32 = if is_coarse {
            scale * (mg_cohorts as u32)
        } else {
            scale
        };
        let replan_prob = if iter == 0 {
            1.0f32
        } else {
            (1.0 / ((iter + 1) as f32)).max(0.14)
        };
        let base_frac = 0.14 + 0.80 * (iter as f32 / config.equilibrium_iters as f32);

        // Pre-draw deterministic per-agent replanning flags BEFORE RAPTOR so non-replanning trips
        // and inactive coarse cohorts skip RAPTOR & CCH completely!
        let agent_replan: Vec<bool> = (0..=max_agent_id)
            .map(|aid| {
                if primary_trip_of_agent[aid] == u32::MAX {
                    return false;
                }
                if is_coarse {
                    if aid % mg_cohorts != active_cohort {
                        return false;
                    }
                    // First pass of each cohort + second pass of cohort 0 (replacing free-flow iter 0)
                    // replan 100% of their cohort so all cohorts carry equilibrium-congested plans!
                    if !agent_planned[aid] || iter as usize == mg_cohorts {
                        return true;
                    }
                    let mut rng = SplitMix64::derived(
                        config.seed,
                        aid as u64,
                        0x51A0_0000u64 ^ (iter as u64),
                    );
                    return rng.next_f32() <= replan_prob;
                }
                if !agent_planned[aid] {
                    return true;
                }
                // When `eq_iters == mg_cohorts + 1` (e.g. 5 iters with 4 cohorts), cohort 0 was only
                // planned on free-flow at iter 0, so shed its free-flow bias on the final iteration.
                let eff_prob = if use_multigrid
                    && config.equilibrium_iters == (mg_cohorts as u32) + 1
                    && aid % mg_cohorts == 0
                {
                    0.85f32
                } else {
                    replan_prob
                };
                let mut rng = SplitMix64::derived(
                    config.seed,
                    aid as u64,
                    0x51A0_0000u64 ^ (iter as u64),
                );
                rng.next_f32() <= eff_prob
            })
            .collect();
        for aid in 0..=max_agent_id {
            if agent_replan[aid] {
                agent_planned[aid] = true;
            }
        }

        // 2a. Streamed Batched One-to-All RAPTOR: evaluate ONLY replanning trips in each
        // `(origin_zone, period)` bucket directly inside `par_iter` and drop `RaptorResult` immediately!
        let mut raptor_net_opt: Option<RaptorNetwork> = None;
        let mut trip_transit_options: Vec<Option<TransitJourney>> = Vec::new();
        if let Some(tnet) = transit {
            if !tnet.lines.is_empty() {
                let t_rap = Instant::now();
                emit(
                    iter + 1,
                    base_frac,
                    format!(
                        "Iter {}/{}: Batched RAPTOR across {} transit lines",
                        iter + 1,
                        config.equilibrium_iters,
                        tnet.lines.len()
                    ),
                );
                let mut rnet = RaptorNetwork::build(world, tnet, &period_tt);
                if let (Some(ref cm), Some(ref dw)) = (&saved_crowd_mult, &saved_denied_wait) {
                    for (ri, r) in rnet.routes.iter_mut().enumerate() {
                        if let Some(saved_m) = cm.get(ri) {
                            r.seg_crowd_mult_by_period = saved_m.clone();
                        }
                        if let Some(saved_d) = dw.get(ri) {
                            r.stop_denied_wait_by_period = saved_d.clone();
                        }
                    }
                }
                let eval_chunks: Vec<Vec<(usize, Option<TransitJourney>)>> = zone_period_buckets
                    .par_iter()
                    .filter_map(|&((z, p), ref trip_ids)| {
                        let any_replan = trip_ids
                            .iter()
                            .any(|&ti| agent_replan[demand.trips.agent_id[ti].as_usize()]);
                        if !any_replan {
                            return None;
                        }
                        let res =
                            rnet.query_one_to_all(zone_centers[z as usize], PERIOD_REP_SECS[p]);
                        let mut out = Vec::with_capacity(trip_ids.len());
                        for &ti in trip_ids {
                            if !agent_replan[demand.trips.agent_id[ti].as_usize()] {
                                continue;
                            }
                            let dxy = graph.node_xy[demand.trips.dest_node[ti].as_usize()];
                            let j = rnet.evaluate_destination(&res, dxy);
                            out.push((ti, j));
                        }
                        Some(out)
                    })
                    .collect();

                trip_transit_options = vec![None; num_trips];
                for chunk in eval_chunks {
                    for (ti, j) in chunk {
                        trip_transit_options[ti] = j;
                    }
                }
                raptor_net_opt = Some(rnet);
                total_raptor_ms += t_rap.elapsed().as_secs_f64() * 1000.0;
            }
        }

        // 2b. Customizable Contraction Hierarchy (CCH) Routing + Tour-level 3-mode MNL choice!
        // - Iter 0 reuses `free_flow_metric` and merges all periods into p=0.
        // - Iter > 0 customizes all 6 congested period metrics in parallel (~2-3 ms wall-clock!).
        // - Phase A runs heap-free distance-only `query_dist` (~0.5 us/query) for MNL mode choice.
        // - Phase B unpacks `Arc<[EdgeId]>` ONLY for trips whose tour actually chose `TravelMode::Car`!
        let t_r = Instant::now();
        let period_tt_ref = &period_tt;
        let transit_opts_ref = &trip_transit_options;
        let congested_metrics: Option<Vec<Option<CchMetric>>> = if iter == 0 {
            None
        } else {
            Some(
                (0..NUM_ROUTING_PERIODS)
                    .into_par_iter()
                    .map(|p| {
                        // Skip customizing uncongested periods (e.g. Night / Late Evening) and reuse `free_flow_metric`!
                        let differs = period_tt_ref[p]
                            .iter()
                            .zip(free_flow_s.iter())
                            .any(|(&t, &ff)| (t - ff) > ff * 0.005);
                        if differs {
                            Some(car_cch.customize(&period_tt_ref[p]))
                        } else {
                            None
                        }
                    })
                    .collect(),
            )
        };
        let metric_for_period = |p: usize| -> &CchMetric {
            match congested_metrics.as_ref().and_then(|ms| ms[p].as_ref()) {
                Some(m) => m,
                None => free_flow_metric,
            }
        };

        // Phase A: Deduplicated distance-only car travel times for replanning agents' primary trips
        let mut primary_keys: Vec<(u8, u32, u32)> = Vec::new();
        for aid in 0..=max_agent_id {
            if !agent_replan[aid] {
                continue;
            }
            let ti = primary_trip_of_agent[aid] as usize;
            let p = if iter == 0 {
                0u8
            } else {
                routing_period(demand.trips.departure_s[ti]) as u8
            };
            primary_keys.push((p, demand.trips.origin_node[ti].0, demand.trips.dest_node[ti].0));
        }
        primary_keys.par_sort_unstable();
        primary_keys.dedup();

        // Group sorted `primary_keys` by `(period, origin)` so ONE forward tree climb serves all destinations!
        let mut pri_spans: Vec<(usize, usize)> = Vec::new();
        let mut ps_i = 0usize;
        while ps_i < primary_keys.len() {
            let (p0, o0, _) = primary_keys[ps_i];
            let mut pe_i = ps_i + 1;
            while pe_i < primary_keys.len()
                && primary_keys[pe_i].0 == p0
                && primary_keys[pe_i].1 == o0
            {
                pe_i += 1;
            }
            pri_spans.push((ps_i, pe_i));
            ps_i = pe_i;
        }
        let pri_chunks: Vec<Vec<Option<f32>>> = pri_spans
            .par_iter()
            .map(|&(s0, s1)| {
                let pi = primary_keys[s0].0 as usize;
                let origin = NodeId::new(primary_keys[s0].1);
                let mut out = vec![None; s1 - s0];
                with_cch_scratch(num_nodes, |scratch| {
                    car_cch.query_dist_batch_key_slice(
                        metric_for_period(pi),
                        origin,
                        &primary_keys[s0..s1],
                        scratch,
                        &mut out,
                    );
                });
                out
            })
            .collect();
        let mut primary_dists: Vec<Option<f32>> = Vec::with_capacity(primary_keys.len());
        for chunk in pri_chunks {
            primary_dists.extend_from_slice(&chunk);
        }

        // Exact MNL Walk-Bound Pruning (100% mathematically bit-exact!):
        // Using the strict physical lower bound `straight / walk_speed`, if `mnl_choose_3mode`
        // STILL picks Car or Transit even with a teleport-straight flat sidewalk, then by
        // monotonicity of logit weights the agent is 100% guaranteed to pick Car/Transit for ANY
        // true walk time >= lower bound! Only the ~15–20% of agents where Walk could win compute
        // exact walk times (and cache them in `primary_walk_cache` across all future iterations!).
        let mut tour_mode: Vec<Option<TravelMode>> = vec![None; max_agent_id + 1];
        let mut need_walk_aids: Vec<usize> = Vec::new();
        let inv_walk_speed_lb = 0.995 / walk_speed;

        let prelim: Vec<(usize, Option<TravelMode>, bool)> = (0..=max_agent_id)
            .into_par_iter()
            .filter_map(|aid| {
                if !agent_replan[aid] {
                    return None;
                }
                let ti = primary_trip_of_agent[aid] as usize;
                let p = if iter == 0 {
                    0u8
                } else {
                    routing_period(demand.trips.departure_s[ti]) as u8
                };
                let key = (p, demand.trips.origin_node[ti].0, demand.trips.dest_node[ti].0);
                let o_xy = world.graph.node_xy[demand.trips.origin_node[ti].as_usize()];
                let d_xy = world.graph.node_xy[demand.trips.dest_node[ti].as_usize()];
                let cordon_min = car_cordon_toll_min(o_xy, d_xy, config);
                let park_s = parking_grid.overhead_s(d_xy, config.car_parking_overhead_s);
                let car_cost = primary_keys
                    .binary_search(&key)
                    .ok()
                    .and_then(|idx| primary_dists[idx])
                    .map(|car_s| {
                        car_generalized_cost_with_parking_min(car_s, park_s, config) + cordon_min
                    });
                let transit_cost = transit_opts_ref
                    .get(ti)
                    .and_then(|o| o.as_ref())
                    .map(|j| transit_generalized_cost_min(j.total_generalized_s, config));
                let mut mode_rng = SplitMix64::derived(
                    config.seed,
                    aid as u64,
                    0xABCD_0000u64 ^ (iter as u64),
                );
                let u = mode_rng.next_f32();

                let cached_w = primary_walk_cache[aid];
                if !cached_w.is_nan() {
                    let walk_cost = if cached_w.is_finite() {
                        Some(walk_generalized_cost_min(cached_w, config))
                    } else {
                        None
                    };
                    let chosen = mnl_choose_3mode(
                        car_cost,
                        walk_cost,
                        transit_cost,
                        config.mnl_theta_per_min,
                        u,
                    );
                    return Some((aid, chosen, false));
                }

                let on = demand.trips.origin_node[ti];
                let dn = demand.trips.dest_node[ti];
                let straight =
                    graph.node_xy[on.as_usize()].distance_to(graph.node_xy[dn.as_usize()]);
                if straight > config.max_walk_dist_m {
                    let chosen = mnl_choose_3mode(
                        car_cost,
                        None,
                        transit_cost,
                        config.mnl_theta_per_min,
                        u,
                    );
                    return Some((aid, chosen, false));
                }

                // Exact lower-bound test: if Car or Transit wins even against optimistic straight-line walk,
                // it is 100% mathematically guaranteed to win against the true network walk time!
                let walk_lb_cost =
                    Some(walk_generalized_cost_min(straight * inv_walk_speed_lb, config));
                let optimistic = mnl_choose_3mode(
                    car_cost,
                    walk_lb_cost,
                    transit_cost,
                    config.mnl_theta_per_min,
                    u,
                );
                match optimistic {
                    Some(TravelMode::Car) | Some(TravelMode::Transit) => Some((aid, optimistic, false)),
                    _ => Some((aid, None, true)),
                }
            })
            .collect();

        for (aid, mode_opt, needs_walk) in prelim {
            if needs_walk {
                need_walk_aids.push(aid);
            } else {
                tour_mode[aid] = mode_opt;
            }
        }

        if !need_walk_aids.is_empty() {
            let t_w = Instant::now();
            let mut w_pairs: Vec<(u32, u32)> = Vec::with_capacity(need_walk_aids.len());
            for &aid in &need_walk_aids {
                let ti = primary_trip_of_agent[aid] as usize;
                let key = (
                    demand.trips.origin_node[ti].0,
                    demand.trips.dest_node[ti].0,
                );
                if !walk_pair_cache.contains_key(&key) {
                    w_pairs.push(key);
                }
            }
            if !w_pairs.is_empty() {
                w_pairs.par_sort_unstable();
                w_pairs.dedup();
                let w_times = batch_query_walk_cch_pairs(
                    walk_cch,
                    walk_metric,
                    &w_pairs,
                    max_walk_time_s,
                    num_nodes,
                );
                for (key, wt) in w_pairs.into_iter().zip(w_times.into_iter()) {
                    walk_pair_cache.insert(key, wt);
                }
            }

            for &aid in &need_walk_aids {
                let ti = primary_trip_of_agent[aid] as usize;
                let key = (
                    demand.trips.origin_node[ti].0,
                    demand.trips.dest_node[ti].0,
                );
                let wt = walk_pair_cache.get(&key).copied().flatten();
                primary_walk_cache[aid] = wt.unwrap_or(f32::INFINITY);

                let p = if iter == 0 {
                    0u8
                } else {
                    routing_period(demand.trips.departure_s[ti]) as u8
                };
                let ckey = (p, key.0, key.1);
                let o_xy = world.graph.node_xy[demand.trips.origin_node[ti].as_usize()];
                let d_xy = world.graph.node_xy[demand.trips.dest_node[ti].as_usize()];
                let cordon_min = car_cordon_toll_min(o_xy, d_xy, config);
                let park_s = parking_grid.overhead_s(d_xy, config.car_parking_overhead_s);
                let car_cost = primary_keys
                    .binary_search(&ckey)
                    .ok()
                    .and_then(|idx| primary_dists[idx])
                    .map(|car_s| {
                        car_generalized_cost_with_parking_min(car_s, park_s, config) + cordon_min
                    });
                let walk_cost = wt.map(|ws| walk_generalized_cost_min(ws, config));
                let transit_cost = transit_opts_ref
                    .get(ti)
                    .and_then(|o| o.as_ref())
                    .map(|j| transit_generalized_cost_min(j.total_generalized_s, config));
                let mut mode_rng = SplitMix64::derived(
                    config.seed,
                    aid as u64,
                    0xABCD_0000u64 ^ (iter as u64),
                );
                tour_mode[aid] = mnl_choose_3mode(
                    car_cost,
                    walk_cost,
                    transit_cost,
                    config.mnl_theta_per_min,
                    mode_rng.next_f32(),
                );
            }
            total_walk_ms += t_w.elapsed().as_secs_f64() * 1000.0;
        }

        // Batch-resolve uncached secondary walk legs ONLY for Walk tours (deduplicated & cached!)
        let t_w2 = Instant::now();
        let mut sec_walk_pairs: Vec<(u32, u32)> = Vec::new();
        for ti in 0..num_trips {
            let aid = demand.trips.agent_id[ti].as_usize();
            if tour_mode[aid] != Some(TravelMode::Walk) {
                continue;
            }
            if ti == primary_trip_of_agent[aid] as usize {
                continue;
            }
            let on = demand.trips.origin_node[ti];
            let dn = demand.trips.dest_node[ti];
            let key = (on.0, dn.0);
            if !walk_pair_cache.contains_key(&key)
                && graph.node_xy[on.as_usize()].distance_to(graph.node_xy[dn.as_usize()])
                    <= config.max_walk_dist_m
            {
                sec_walk_pairs.push(key);
            }
        }
        if !sec_walk_pairs.is_empty() {
            sec_walk_pairs.par_sort_unstable();
            sec_walk_pairs.dedup();
            let sec_times = batch_query_walk_cch_pairs(
                walk_cch,
                walk_metric,
                &sec_walk_pairs,
                max_walk_time_s,
                num_nodes,
            );
            for (key, wt) in sec_walk_pairs.into_iter().zip(sec_times.into_iter()) {
                walk_pair_cache.insert(key, wt);
            }
        }
        total_walk_ms += t_w2.elapsed().as_secs_f64() * 1000.0;

        // Phase B: Deduplicate & unpack car routes ONLY for trips belonging to Car tours,
        // batched by `(period, origin)` so ONE forward elimination-tree climb serves all destinations!
        let mut car_keys: Vec<(u8, u32, u32)> = Vec::new();
        for ti in 0..num_trips {
            let aid = demand.trips.agent_id[ti].as_usize();
            if tour_mode[aid] != Some(TravelMode::Car) {
                continue;
            }
            let p = if iter == 0 {
                0u8
            } else {
                routing_period(demand.trips.departure_s[ti]) as u8
            };
            car_keys.push((p, demand.trips.origin_node[ti].0, demand.trips.dest_node[ti].0));
        }
        car_keys.par_sort_unstable();
        car_keys.dedup();

        let mut car_spans: Vec<(usize, usize)> = Vec::new();
        let mut cs_i = 0usize;
        while cs_i < car_keys.len() {
            let (p0, o0, _) = car_keys[cs_i];
            let mut ce_i = cs_i + 1;
            while ce_i < car_keys.len()
                && car_keys[ce_i].0 == p0
                && car_keys[ce_i].1 == o0
            {
                ce_i += 1;
            }
            car_spans.push((cs_i, ce_i));
            cs_i = ce_i;
        }
        let car_route_chunks: Vec<Vec<Option<(Arc<[EdgeId]>, f32, f32)>>> = car_spans
            .par_iter()
            .map(|&(s0, s1)| {
                let pi = car_keys[s0].0 as usize;
                let origin = NodeId::new(car_keys[s0].1);
                let mut raw_out = vec![None; s1 - s0];
                with_cch_scratch(num_nodes, |scratch| {
                    car_cch.query_path_batch_key_slice(
                        metric_for_period(pi),
                        origin,
                        &car_keys[s0..s1],
                        scratch,
                        &mut raw_out,
                    );
                });
                raw_out
                    .into_iter()
                    .map(|opt| {
                        opt.map(|edges| {
                            let mut d = 0.0f32;
                            let mut f = 0.0f32;
                            for &e in edges.iter() {
                                let ei = e.as_usize();
                                d += graph.edge_length_m[ei];
                                f += free_flow_s[ei];
                            }
                            (edges, d, f)
                        })
                    })
                    .collect()
            })
            .collect();
        let mut car_routes: Vec<Option<(Arc<[EdgeId]>, f32, f32)>> =
            Vec::with_capacity(car_keys.len());
        for chunk in car_route_chunks {
            car_routes.extend(chunk);
        }

        // Update replanning trips IN-PLACE in parallel (eliminates 9 MB `Vec<Option<TripPlan>>` per iter!)
        plans.par_iter_mut().enumerate().for_each(|(ti, plan)| {
            let aid = demand.trips.agent_id[ti].as_usize();
            let Some(chosen) = tour_mode[aid] else {
                return;
            };

            let on = demand.trips.origin_node[ti];
            let dn = demand.trips.dest_node[ti];
            let period = if iter == 0 {
                0u8
            } else {
                routing_period(demand.trips.departure_s[ti]) as u8
            };
            let resolve_walk = || -> Option<f32> {
                if ti == primary_trip_of_agent[aid] as usize {
                    let cw = primary_walk_cache[aid];
                    if !cw.is_nan() {
                        return cw.is_finite().then_some(cw);
                    }
                }
                let key = (on.0, dn.0);
                if let Some(&cached) = walk_pair_cache.get(&key) {
                    return cached;
                }
                let straight =
                    graph.node_xy[on.as_usize()].distance_to(graph.node_xy[dn.as_usize()]);
                if straight > config.max_walk_dist_m {
                    return None;
                }
                with_cch_scratch(num_nodes, |scratch| {
                    walk_cch.query_dist_bounded(walk_metric, on, dn, max_walk_time_s, scratch)
                })
            };

            // Preserve tour-level mode consistency: a Transit commuter NEVER spawns a car mid-tour.
            if chosen == TravelMode::Transit {
                if let Some(Some(journey)) = transit_opts_ref.get(ti) {
                    *plan = TripPlan {
                        mode: TravelMode::Transit,
                        reachable: true,
                        walk_time_s: f32::INFINITY,
                        transit_clock_s: journey.total_clock_s,
                        transit_transfers: journey.num_transfers,
                        transit_legs: journey.legs.clone(),
                        car_edges: Arc::clone(&empty_edges),
                        car_dist_m: 0.0,
                        car_ff_s: 0.0,
                    };
                    return;
                }
                if let Some(ws) = resolve_walk() {
                    *plan = TripPlan {
                        mode: TravelMode::Walk,
                        reachable: true,
                        walk_time_s: ws,
                        transit_clock_s: f32::INFINITY,
                        transit_transfers: 0,
                        transit_legs: Vec::new(),
                        car_edges: Arc::clone(&empty_edges),
                        car_dist_m: 0.0,
                        car_ff_s: 0.0,
                    };
                    return;
                }
                *plan = TripPlan {
                    mode: TravelMode::Transit,
                    reachable: false,
                    walk_time_s: f32::INFINITY,
                    transit_clock_s: f32::INFINITY,
                    transit_transfers: 0,
                    transit_legs: Vec::new(),
                    car_edges: Arc::clone(&empty_edges),
                    car_dist_m: 0.0,
                    car_ff_s: 0.0,
                };
                return;
            }

            // Preserve tour-level mode consistency: a Walk tour NEVER spawns a car mid-tour!
            if chosen == TravelMode::Walk {
                if let Some(ws) = resolve_walk() {
                    *plan = TripPlan {
                        mode: TravelMode::Walk,
                        reachable: true,
                        walk_time_s: ws,
                        transit_clock_s: f32::INFINITY,
                        transit_transfers: 0,
                        transit_legs: Vec::new(),
                        car_edges: Arc::clone(&empty_edges),
                        car_dist_m: 0.0,
                        car_ff_s: 0.0,
                    };
                    return;
                }
                if let Some(Some(journey)) = transit_opts_ref.get(ti) {
                    *plan = TripPlan {
                        mode: TravelMode::Transit,
                        reachable: true,
                        walk_time_s: f32::INFINITY,
                        transit_clock_s: journey.total_clock_s,
                        transit_transfers: journey.num_transfers,
                        transit_legs: journey.legs.clone(),
                        car_edges: Arc::clone(&empty_edges),
                        car_dist_m: 0.0,
                        car_ff_s: 0.0,
                    };
                    return;
                }
                *plan = TripPlan {
                    mode: TravelMode::Walk,
                    reachable: false,
                    walk_time_s: f32::INFINITY,
                    transit_clock_s: f32::INFINITY,
                    transit_transfers: 0,
                    transit_legs: Vec::new(),
                    car_edges: Arc::clone(&empty_edges),
                    car_dist_m: 0.0,
                    car_ff_s: 0.0,
                };
                return;
            }

            // Car tour: look up zero-copy precomputed route from `car_routes`
            let key = (period, on.0, dn.0);
            let car_route_opt = car_keys
                .binary_search(&key)
                .ok()
                .and_then(|idx| car_routes[idx].as_ref())
                .map(|(edges, d, f)| (Arc::clone(edges), *d, *f));

            if let Some((car_edges, car_dist_m, car_ff_s)) = car_route_opt {
                *plan = TripPlan {
                    mode: TravelMode::Car,
                    reachable: true,
                    walk_time_s: f32::INFINITY,
                    transit_clock_s: f32::INFINITY,
                    transit_transfers: 0,
                    transit_legs: Vec::new(),
                    car_edges,
                    car_dist_m,
                    car_ff_s,
                };
                return;
            }

            if let Some(ws) = resolve_walk() {
                *plan = TripPlan {
                    mode: TravelMode::Walk,
                    reachable: true,
                    walk_time_s: ws,
                    transit_clock_s: f32::INFINITY,
                    transit_transfers: 0,
                    transit_legs: Vec::new(),
                    car_edges: Arc::clone(&empty_edges),
                    car_dist_m: 0.0,
                    car_ff_s: 0.0,
                };
                return;
            }

            *plan = TripPlan {
                mode: TravelMode::Car,
                reachable: false,
                walk_time_s: f32::INFINITY,
                transit_clock_s: f32::INFINITY,
                transit_transfers: 0,
                transit_legs: Vec::new(),
                car_edges: Arc::clone(&empty_edges),
                car_dist_m: 0.0,
                car_ff_s: 0.0,
            };
        });
        total_routing_ms += t_r.elapsed().as_secs_f64() * 1000.0;

        if is_cancelled() {
            return Err(SimError::Cancelled);
        }

        // 2c. Split Transit Capacity, In-Vehicle Crowding Discomfort & Per-Stop Denied Boarding Evaluation
        if let (Some(rn), Some(tnet)) = (raptor_net_opt.as_ref(), transit) {
            let num_routes = rn.routes.len();
            let line_id_to_idx: BTreeMap<u16, usize> = tnet
                .lines
                .iter()
                .enumerate()
                .map(|(idx, l)| (l.id.0, idx))
                .collect();

            let mut seg_pax: Vec<[Vec<u32>; NUM_ROUTING_PERIODS]> = rn
                .routes
                .iter()
                .map(|r| {
                    let ns = r.stops.len().saturating_sub(1);
                    std::array::from_fn(|_| vec![0u32; ns])
                })
                .collect();
            let mut board_pax: Vec<[Vec<u32>; NUM_ROUTING_PERIODS]> = rn
                .routes
                .iter()
                .map(|r| std::array::from_fn(|_| vec![0u32; r.stops.len()]))
                .collect();
            let mut line_boardings = vec![0u32; tnet.lines.len()];

            for (ti, plan) in plans.iter().enumerate() {
                if !plan.reachable || plan.mode != TravelMode::Transit {
                    continue;
                }
                if is_coarse && (demand.trips.agent_id[ti].as_usize() % mg_cohorts) != active_cohort
                {
                    continue;
                }
                let p = routing_period(demand.trips.departure_s[ti]);
                for leg in &plan.transit_legs {
                    let ri = leg.route_idx as usize;
                    if ri >= num_routes {
                        continue;
                    }
                    if let Some(&line_idx) = line_id_to_idx.get(&rn.routes[ri].line_id.0) {
                        line_boardings[line_idx] =
                            line_boardings[line_idx].saturating_add(iter_scale);
                    }
                    let b = leg.board_pos as usize;
                    let a = (leg.alight_pos as usize).min(seg_pax[ri][p].len());
                    if b < board_pax[ri][p].len() {
                        board_pax[ri][p][b] = board_pax[ri][p][b].saturating_add(iter_scale);
                    }
                    for s in b..a {
                        seg_pax[ri][p][s] = seg_pax[ri][p][s].saturating_add(iter_scale);
                    }
                }
            }

            let alpha_crowd = 1.0 / ((iter + 1) as f32);
            let mut next_crowd_mult: Vec<[Vec<f32>; NUM_ROUTING_PERIODS]> = rn
                .routes
                .iter()
                .map(|r| r.seg_crowd_mult_by_period.clone())
                .collect();
            let mut next_denied_wait: Vec<[Vec<f32>; NUM_ROUTING_PERIODS]> = rn
                .routes
                .iter()
                .map(|r| r.stop_denied_wait_by_period.clone())
                .collect();
            let mut total_denied = 0u32;
            let mut global_peak_load = 0.0f32;
            let mut line_peak_load = vec![0.0f32; tnet.lines.len()];
            let mut line_denied = vec![0u32; tnet.lines.len()];

            for (ri, r) in rn.routes.iter().enumerate() {
                let line_idx_opt = line_id_to_idx.get(&r.line_id.0).copied();
                for p in 0..NUM_ROUTING_PERIODS {
                    let Some(hw) = r.service.headway_at_s(PERIOD_REP_SECS[p]) else {
                        continue;
                    };
                    let veh_per_period = (PERIOD_DURATION_H[p] * 3600.0) / (hw as f32);
                    let period_cap = (r.vehicle_capacity as f32) * veh_per_period.max(1.0);

                    for (s, &pax) in seg_pax[ri][p].iter().enumerate() {
                        let load = (pax as f32) / period_cap;
                        if load > global_peak_load {
                            global_peak_load = load;
                        }
                        if let Some(li) = line_idx_opt {
                            if load > line_peak_load[li] {
                                line_peak_load[li] = load;
                            }
                        }

                        // 1) In-vehicle crowding discomfort multiplier (affects generalized cost only)
                        let raw_mult = if load <= 0.75 {
                            1.0
                        } else {
                            1.0 + 0.45 * (load - 0.75).min(2.0)
                        };
                        let prev_m = next_crowd_mult[ri][p][s];
                        next_crowd_mult[ri][p][s] =
                            (1.0 - alpha_crowd) * prev_m + alpha_crowd * raw_mult;

                        // 2) Denied boarding occurs ONCE at boarding stop `s`, bounded by actual boardings at `s`!
                        let excess_on_seg = ((pax as f32) - period_cap).max(0.0).round() as u32;
                        let denied_at_stop = excess_on_seg.min(board_pax[ri][p][s]);
                        total_denied = total_denied.saturating_add(denied_at_stop);
                        if let Some(li) = line_idx_opt {
                            line_denied[li] = line_denied[li].saturating_add(denied_at_stop);
                        }

                        let raw_denied_wait = if load > 1.0 {
                            (load - 1.0).min(2.5) * 0.5 * (hw as f32)
                        } else {
                            0.0
                        };
                        let prev_dw = next_denied_wait[ri][p][s];
                        next_denied_wait[ri][p][s] =
                            (1.0 - alpha_crowd) * prev_dw + alpha_crowd * raw_denied_wait;
                    }
                }
            }

            saved_crowd_mult = Some(next_crowd_mult);
            saved_denied_wait = Some(next_denied_wait);
            if is_last {
                final_denied_boardings = total_denied;
                final_peak_crowding = global_peak_load;
                final_line_ridership = tnet
                    .lines
                    .iter()
                    .enumerate()
                    .map(|(i, l)| LineRidershipSummary {
                        line_id: l.id,
                        name: l.name.clone(),
                        mode: format!("{:?}", l.mode),
                        daily_boardings: line_boardings[i],
                        peak_load_factor: line_peak_load[i],
                        denied_boardings: line_denied[i],
                    })
                    .collect();
            }
        }

        // 3. Pack active CAR trips with route deduplication into reusable L3-resident buffers & step 24h FIFO queues!
        let t_q = Instant::now();
        car_batch.trip_indices.clear();
        car_batch.departure_s.clear();
        car_batch.path_ranges.clear();
        car_batch.path_edges.clear();
        car_batch.record_visual.clear();
        route_dedup.clear();
        let mut recorded_visual_count = 0usize;

        for (ti, plan) in plans.iter().enumerate() {
            if !plan.reachable || plan.mode != TravelMode::Car {
                continue;
            }
            if is_coarse && (demand.trips.agent_id[ti].as_usize() % mg_cohorts) != active_cohort {
                continue;
            }
            car_batch.trip_indices.push(ti as u32);
            car_batch.departure_s.push(demand.trips.departure_s[ti]);
            let range = if plan.car_edges.is_empty() {
                (0u32, 0u32)
            } else {
                let key = (plan.car_edges.as_ptr() as usize, plan.car_edges.len());
                if let Some(&existing) = route_dedup.get(&key) {
                    existing
                } else {
                    let p0 = u32::try_from(car_batch.path_edges.len()).map_err(|_| {
                        SimError::Invariant("packed path_edges exceeds u32 capacity".into())
                    })?;
                    car_batch.path_edges.extend_from_slice(&plan.car_edges);
                    let p1 = u32::try_from(car_batch.path_edges.len()).map_err(|_| {
                        SimError::Invariant("packed path_edges exceeds u32 capacity".into())
                    })?;
                    route_dedup.insert(key, (p0, p1));
                    (p0, p1)
                }
            };
            car_batch.path_ranges.push(range);
            let rec = is_last
                && (ti % visual_stride == 0)
                && recorded_visual_count < config.max_visual_trips;
            if rec {
                recorded_visual_count += 1;
            }
            car_batch.record_visual.push(rec);
        }

        emit(
            iter + 1,
            base_frac + 0.40 / (config.equilibrium_iters as f32),
            format!(
                "Iter {}/{}: stepping 24h FIFO queues ({} car trips{})",
                iter + 1,
                config.equilibrium_iters,
                car_batch.trip_indices.len(),
                if is_coarse {
                    format!(", {}x coarse", mg_cohorts)
                } else {
                    String::new()
                }
            ),
        );

        let q_res = run_spatial_fifo_queues_with_workspace(
            graph,
            free_flow_s,
            &car_batch,
            iter_scale as u16,
            config.stuck_time_s,
            is_last,
            is_last,
            dedicated_lane_mask.as_deref(),
            &mut queue_ws,
        )?;
        total_queues_ms += t_q.elapsed().as_secs_f64() * 1000.0;

        // 4. Parallel Self-Regulated Averaging (SRA) travel-time update directly from period-major accumulators!
        let alpha = (1.0 / sra_beta).clamp(0.12, 1.0);
        let (delta_num, delta_den): (f64, f64) = period_tt
            .par_iter_mut()
            .enumerate()
            .map(|(p, p_tt)| {
                let p_off = p * num_edges;
                let mut d_num = 0.0f64;
                let mut d_den = 0.0f64;
                for e in 0..num_edges {
                    let ff = free_flow_s[e];
                    let acc = q_res.period_accum[p_off + e];
                    let measured = if acc.count > 0 {
                        (acc.tt_sum / (acc.count as f32)).clamp(ff, ff * 12.0)
                    } else {
                        ff
                    };
                    let prev = p_tt[e];
                    let next = ((1.0 - alpha) * prev + alpha * measured).max(ff);
                    p_tt[e] = next;
                    if acc.count > 0 {
                        d_num += (next - prev).abs() as f64;
                        d_den += prev as f64;
                    }
                }
                (d_num, d_den)
            })
            .reduce(|| (0.0, 0.0), |a, b| (a.0 + b.0, a.1 + b.1));
        let rel_delta = if delta_den > 0.0 {
            (delta_num / delta_den) as f32
        } else {
            0.0
        };
        if rel_delta < prev_rel_delta {
            sra_beta += 0.45;
        } else {
            sra_beta += 1.65;
        }
        prev_rel_delta = rel_delta;
        iteration_deltas.push(rel_delta);

        if is_last {
            final_queue_res = Some(q_res);
            final_raptor = raptor_net_opt;
        }
    }

        // Merge newly solved walk pairs back into shared `SimRouterCache` (for warm Desktop re-sims)
    if owned_cache.is_none() {
        if let Ok(mut guard) = rc.walk_pair_cache.lock() {
            for (k, v) in walk_pair_cache {
                guard.entry(k).or_insert(v);
            }
        }
    }

    if total_walk_ms > 0.0 {
        timings.push(StageTiming {
            stage: "walk_routing".into(),
            duration_ms: total_walk_ms,
        });
    }
    if total_raptor_ms > 0.0 {
        timings.push(StageTiming {
            stage: "sim_raptor_transit".into(),
            duration_ms: total_raptor_ms,
        });
    }
    timings.push(StageTiming {
        stage: "sim_alt_routing".into(),
        duration_ms: (total_routing_ms - total_walk_ms).max(0.0),
    });
    timings.push(StageTiming {
        stage: "sim_fifo_queues".into(),
        duration_ms: total_queues_ms,
    });

    let t_metrics = Instant::now();
    let q_res = final_queue_res.expect("at least 1 equilibrium iteration ran");

    // 5. Per-edge 15-min congestion matrix (precomputed directly in parallel inside `run_spatial_fifo_queues`!)
    let edge_congestion_x1000 = if q_res.edge_congestion_x1000.len() == num_edges * NUM_TIME_BINS {
        q_res.edge_congestion_x1000
    } else {
        vec![0u16; num_edges * NUM_TIME_BINS]
    };

    // 6. Visual trajectories: cars + parallel lazy Bidirectional ALT sampled pedestrians + transit!
    let mut sampled_trajectories = q_res.sampled_trajectories;
    let remaining_budget = config
        .max_visual_trips
        .saturating_sub(sampled_trajectories.len());
    if remaining_budget > 0 && config.max_visual_trips > 0 {
        let mut walk_vis_indices: Vec<usize> = Vec::with_capacity(remaining_budget.min(4096));
        for (ti, plan) in plans.iter().enumerate() {
            if walk_vis_indices.len() >= remaining_budget {
                break;
            }
            if ti % visual_stride == 0 && plan.reachable && plan.mode == TravelMode::Walk {
                walk_vis_indices.push(ti);
            }
        }
        let walk_trajs: Vec<SampledTrajectory> = walk_vis_indices
            .par_iter()
            .filter_map(|&ti| {
                let on = demand.trips.origin_node[ti];
                let dn = demand.trips.dest_node[ti];
                let (_, w_edges) = with_cch_scratch(num_nodes, |scratch| {
                    walk_cch.query_path(walk_metric, walk_edge_s, on, dn, scratch)
                })?;
                if w_edges.is_empty() {
                    return None;
                }
                let mut cur_t = demand.trips.departure_s[ti] as f32;
                let mut edges = Vec::with_capacity(w_edges.len());
                for e in w_edges {
                    let dt = walk_edge_s[e.as_usize()].max(1.0);
                    edges.push((e, cur_t, cur_t + dt));
                    cur_t += dt;
                }
                Some(SampledTrajectory {
                    trip_index: ti as u32,
                    mode: TravelMode::Walk as u8,
                    edges,
                })
            })
            .collect();
        sampled_trajectories.extend(walk_trajs);
    }

    let transit_trajectories = build_scheduled_transit_trajectories(world, final_raptor.as_ref());

    // 7. Compute comprehensive multi-modal KPIs
    let mut car_trips = 0u32;
    let mut walk_trips = 0u32;
    let mut transit_trips = 0u32;
    let mut unreachable_trips = 0u32;
    let mut all_times_s: Vec<f32> = Vec::with_capacity(num_trips);
    let mut car_time_sum_s = 0.0f64;
    let mut car_ff_sum_s = 0.0f64;
    let mut car_dist_sum_m = 0.0f64;
    let mut transit_time_sum_s = 0.0f64;
    let mut transit_transfers_sum = 0u64;
    let mut hourly_departures = vec![0u32; 24];
    let mut hourly_dist_m = vec![0.0f64; 24];
    let mut hourly_time_s = vec![0.0f64; 24];

    let mut trip_mode = vec![255u8; num_trips];
    let mut trip_duration_s = vec![0.0f32; num_trips];

    let mut car_slot = 0usize;
    for (ti, plan) in plans.iter().enumerate() {
        let dep_s = demand.trips.departure_s[ti];
        let h = ((dep_s / 3600) as usize).min(23);
        hourly_departures[h] = hourly_departures[h].saturating_add(scale);

        if !plan.reachable {
            unreachable_trips += 1;
            continue;
        }
        trip_mode[ti] = plan.mode as u8;
        match plan.mode {
            TravelMode::Car => {
                car_trips += 1;
                let arr = q_res.arrival_s[car_slot];
                car_slot += 1;
                if arr != u32::MAX && arr >= dep_s {
                    let realized_s = (arr - dep_s).max(1) as f32;
                    let dist_m = plan.car_dist_m as f64;
                    let ff_s = plan.car_ff_s as f64;
                    let d_xy = world.graph.node_xy[demand.trips.dest_node[ti].as_usize()];
                    let park_s = parking_grid.overhead_s(d_xy, config.car_parking_overhead_s);
                    // Apples-to-apples door-to-door trip time (driving + density-scaled parking/access),
                    // while `car_time_sum_s` and `hourly_time_s` track pure on-road driving speed.
                    let door_s = realized_s + park_s;
                    trip_duration_s[ti] = door_s;
                    all_times_s.push(door_s);
                    car_time_sum_s += realized_s as f64;
                    car_ff_sum_s += ff_s;
                    car_dist_sum_m += dist_m;
                    hourly_dist_m[h] += dist_m;
                    hourly_time_s[h] += realized_s as f64;
                } else {
                    let d_xy = world.graph.node_xy[demand.trips.dest_node[ti].as_usize()];
                    let park_s = parking_grid.overhead_s(d_xy, config.car_parking_overhead_s);
                    trip_duration_s[ti] = plan.car_ff_s + park_s;
                }
            }
            TravelMode::Walk => {
                walk_trips += 1;
                trip_duration_s[ti] = plan.walk_time_s;
                all_times_s.push(plan.walk_time_s);
            }
            TravelMode::Transit => {
                transit_trips += 1;
                trip_duration_s[ti] = plan.transit_clock_s;
                all_times_s.push(plan.transit_clock_s);
                transit_time_sum_s += plan.transit_clock_s as f64;
                transit_transfers_sum += plan.transit_transfers as u64;
            }
        }
    }

    let avg_travel_time_min = if all_times_s.is_empty() {
        0.0
    } else {
        (all_times_s.iter().map(|&x| x as f64).sum::<f64>() / (all_times_s.len() as f64) / 60.0)
            as f32
    };
    // O(N) quickselect for P50 and P90 instead of O(N log N) full sort
    let (p50_travel_time_min, p90_travel_time_min) = if all_times_s.is_empty() {
        (0.0f32, 0.0f32)
    } else {
        let len = all_times_s.len();
        let idx90 = (((len - 1) as f32 * 0.90).round() as usize).min(len - 1);
        let (_, p90_val, _) = all_times_s.select_nth_unstable_by(idx90, |a, b| a.total_cmp(b));
        let p90 = *p90_val / 60.0;
        let idx50 = (((len - 1) as f32 * 0.50).round() as usize).min(idx90);
        let (_, p50_val, _) =
            all_times_s[..=idx90].select_nth_unstable_by(idx50, |a, b| a.total_cmp(b));
        let p50 = *p50_val / 60.0;
        (p50, p90)
    };

    let reachable_total = (car_trips + walk_trips + transit_trips).max(1) as f32;
    let avg_car_time_min = if q_res.completed_count > 0 {
        (car_time_sum_s / (q_res.completed_count as f64) / 60.0) as f32
    } else {
        0.0
    };
    let avg_transit_time_min = if transit_trips > 0 {
        (transit_time_sum_s / (transit_trips as f64) / 60.0) as f32
    } else {
        0.0
    };
    let avg_transit_transfers = if transit_trips > 0 {
        (transit_transfers_sum as f32) / (transit_trips as f32)
    } else {
        0.0
    };
    let avg_car_speed_kmh = if car_time_sum_s > 0.0 {
        ((car_dist_sum_m / car_time_sum_s) * 3.6) as f32
    } else {
        0.0
    };
    let congestion_index = if car_ff_sum_s > 0.0 {
        ((car_time_sum_s / car_ff_sum_s) - 1.0).max(0.0) as f32
    } else {
        0.0
    };

    let hourly_avg_speed_kmh: Vec<f32> = (0..24)
        .map(|h| {
            if hourly_time_s[h] > 0.0 {
                ((hourly_dist_m[h] / hourly_time_s[h]) * 3.6) as f32
            } else {
                0.0
            }
        })
        .collect();

    let metrics = SimMetrics {
        total_trips: (num_trips as u32).saturating_mul(scale),
        car_trips: car_trips.saturating_mul(scale),
        walk_trips: walk_trips.saturating_mul(scale),
        transit_trips: transit_trips.saturating_mul(scale),
        completed_car_trips: q_res.completed_count.saturating_mul(scale),
        active_at_midnight: q_res.active_at_midnight.saturating_mul(scale),
        unreachable_trips: unreachable_trips.saturating_mul(scale),
        gridlock_releases: q_res.gridlock_releases.saturating_mul(scale),
        car_share_pct: (car_trips as f32 / reachable_total) * 100.0,
        walk_share_pct: (walk_trips as f32 / reachable_total) * 100.0,
        transit_share_pct: (transit_trips as f32 / reachable_total) * 100.0,
        avg_travel_time_min,
        p50_travel_time_min,
        p90_travel_time_min,
        avg_car_time_min,
        avg_transit_time_min,
        avg_car_speed_kmh,
        total_vkt_km: (q_res.total_vkt_m * (scale as f64)) / 1000.0,
        congestion_index,
        avg_transit_transfers,
        denied_boardings: final_denied_boardings,
        peak_crowding_ratio: final_peak_crowding,
        line_ridership: final_line_ridership,
        hourly_departures,
        hourly_avg_speed_kmh,
        iteration_deltas,
    };

    timings.push(StageTiming {
        stage: "sim_metrics_export".into(),
        duration_ms: t_metrics.elapsed().as_secs_f64() * 1000.0,
    });

    emit(
        config.equilibrium_iters,
        1.0,
        "24-hour multi-modal equilibrium complete".into(),
    );

    Ok(SimOutput {
        config: config.clone(),
        metrics,
        period_road_tt: period_tt,
        edge_congestion_x1000,
        sampled_trajectories,
        transit_trajectories,
        xray: SimXRayIndex {
            car_trip_indices: car_batch.trip_indices,
            car_path_ranges: car_batch.path_ranges,
            car_path_edges: car_batch.path_edges,
            trip_mode,
            trip_duration_s,
        },
        timings,
    })
}

/// Generates a bounded set of scheduled transit vehicle runs (Metro trains, Trams, Buses) over 24 hours
/// (including night service when scheduled) so real vehicles animate alongside cars in `deck.gl` `TripsLayer`
/// without unbounded GPU memory growth on large GTFS feeds.
fn build_scheduled_transit_trajectories(
    world: &CityWorld,
    raptor: Option<&RaptorNetwork>,
) -> Vec<DirectTrajectory> {
    const MAX_VISUAL_TRANSIT_RUNS: usize = 2_400;
    let Some(rn) = raptor else {
        return Vec::new();
    };
    if rn.routes.is_empty() {
        return Vec::new();
    }
    let per_route_cap = (MAX_VISUAL_TRANSIT_RUNS / rn.routes.len().max(1)).clamp(4, 160);
    let mut out = Vec::new();
    for route in &rn.routes {
        if route.stops.len() < 2 || out.len() >= MAX_VISUAL_TRANSIT_RUNS {
            continue;
        }
        // Build polyline points along road edges (surface) or station coords (Metro)
        let poly: Vec<MetersXY> = if !route.road_edges.is_empty() {
            let mut pts = Vec::new();
            for &eid in &route.road_edges {
                let ep = world.geometry.edge_points(eid);
                if pts.is_empty() {
                    pts.extend_from_slice(ep);
                } else if ep.len() >= 2 {
                    pts.extend_from_slice(&ep[1..]);
                }
            }
            pts
        } else {
            route
                .stops
                .iter()
                .map(|s| rn.stop_xy[s.as_usize()])
                .collect()
        };
        if poly.len() < 2 {
            continue;
        }

        let mut cum_len = Vec::with_capacity(poly.len());
        cum_len.push(0.0f32);
        let mut total_len = 0.0f32;
        for w in poly.windows(2) {
            total_len += w[0].distance_to(w[1]);
            cum_len.push(total_len);
        }
        if total_len < 1.0 {
            continue;
        }

        // Collect all scheduled departures over the full 24h day (including night service if active)
        let mut departures = Vec::new();
        let mut t = 0u32;
        while t < 86_400 {
            if let Some(hw) = route.service.headway_at_s(t) {
                departures.push(t);
                t = t.saturating_add(hw.max(60));
            } else {
                t = t.saturating_add(900);
            }
        }
        let stride = (departures.len() / per_route_cap).max(1);
        for (idx, &dep_t) in departures.iter().enumerate() {
            if idx % stride != 0 || out.len() >= MAX_VISUAL_TRANSIT_RUNS {
                continue;
            }
            let p = routing_period(dep_t);
            let run_s = route.cum_time_by_period[p]
                .last()
                .copied()
                .unwrap_or(600.0)
                .max(30.0);
            let ts: Vec<f32> = cum_len
                .iter()
                .map(|&d| (dep_t as f32) + (d / total_len) * run_s)
                .collect();
            out.push(DirectTrajectory {
                mode: TravelMode::Transit as u8,
                points_xy: poly.clone(),
                timestamps_s: ts,
            });
        }
    }
    out
}

/// Resolves sorted, deduplicated walkable `(origin, dest)` pairs in parallel using heap-free
/// Minimum-Degree Walk CCH batched by origin with exact `max_walk_time_s` pruning!
fn batch_query_walk_cch_pairs(
    walk_cch: &CarCch,
    walk_metric: &CchMetric,
    pairs: &[(u32, u32)],
    max_walk_time_s: f32,
    num_nodes: usize,
) -> Vec<Option<f32>> {
    let mut spans: Vec<(usize, usize)> = Vec::new();
    let mut i = 0usize;
    while i < pairs.len() {
        let orig = pairs[i].0;
        let mut j = i + 1;
        while j < pairs.len() && pairs[j].0 == orig {
            j += 1;
        }
        spans.push((i, j));
        i = j;
    }

    let chunks: Vec<Vec<Option<f32>>> = spans
        .par_iter()
        .map(|&(s0, s1)| {
            let slice = &pairs[s0..s1];
            let orig = NodeId::new(slice[0].0);
            let mut out = vec![None; slice.len()];
            with_cch_scratch(num_nodes, |scratch| {
                walk_cch.query_dist_batch_pair_slice(
                    walk_metric,
                    orig,
                    slice,
                    max_walk_time_s,
                    scratch,
                    &mut out,
                );
            });
            out
        })
        .collect();

    let mut out = Vec::with_capacity(pairs.len());
    for chunk in chunks {
        out.extend_from_slice(&chunk);
    }
    out
}
