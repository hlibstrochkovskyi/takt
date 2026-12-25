use crate::common::{
    agent_vot_class, bike_generalized_cost_min, car_cordon_toll_min,
    car_generalized_cost_with_parking_vot_min, nested_logit_choose_4mode, routing_period,
    transit_generalized_cost_vot_min, walk_generalized_cost_min, LineRidershipSummary,
    ParkingDensityGrid, SimConfig, SimMetrics, TravelMode, NUM_ROUTING_PERIODS, NUM_TIME_BINS,
    SECONDS_PER_DAY, VOT_CLASS_MULTS,
};
use crate::error::SimError;
use crate::meso::road_queues::{
    run_spatial_fifo_queues_with_workspace, QueueRunResult, QueueWorkspace, RoutedCarBatch,
    SampledTrajectory,
};
use crate::raptor::{RaptorNetwork, RaptorObjective, TransitJourney, TransitLeg};
use crate::routing::{bike_edge_time_s, walk_edge_time_s, CarCch, CchMetric, CchScratch};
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
    pub departure_s: Vec<u32>,
    pub completed: Vec<bool>,
}

#[inline]
fn percentile_idx(len: usize, pct: f32) -> usize {
    if len == 0 {
        0
    } else {
        (((len - 1) as f32 * pct).round() as usize).min(len - 1)
    }
}

impl SimXRayIndex {
    pub fn completed_times(&self) -> Arc<[Option<f32>]> {
        self.completed
            .iter()
            .zip(&self.trip_duration_s)
            .map(|(&done, &time)| done.then_some(time))
            .collect()
    }

    /// The caller must match the demand and model first. Returns represented
    /// trips completed in both scenarios and the mean and P90 changes in minutes.
    pub fn paired_times(
        &self,
        base: &[Option<f32>],
        scale: u16,
    ) -> (u32, Option<f32>, Option<f32>) {
        if base.len() != self.completed.len() || base.len() != self.trip_duration_s.len() {
            return (0, None, None);
        }
        let mut a = Vec::new();
        let mut b = Vec::new();
        let mut delta = 0.0f64;
        for (i, &time) in base.iter().enumerate() {
            if let Some(t) = time.filter(|_| self.completed[i]) {
                a.push(t);
                b.push(self.trip_duration_s[i]);
                delta += (self.trip_duration_s[i] - t) as f64;
            }
        }
        if a.is_empty() {
            return (0, None, None);
        }
        let n = a.len();
        let idx90 = percentile_idx(n, 0.90);
        let p90 = |v: &mut Vec<f32>| *v.select_nth_unstable_by(idx90, f32::total_cmp).1;
        (
            (n as u32).saturating_mul(scale as u32),
            Some((delta / n as f64 / 60.) as f32),
            Some((p90(&mut b) - p90(&mut a)) / 60.),
        )
    }
}

/// Immutable result of a completed 24-hour multi-modal mesoscopic simulation run.
#[derive(Debug)]
pub struct SimOutput {
    pub config: SimConfig,
    pub metrics: SimMetrics,
    /// Final 6-period road travel times (`[period][edge]`), reused by instant isochrones.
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
    bike_time_s: f32,
    transit_clock_s: f32,
    transit_transfers: u8,
    transit_legs: Vec<TransitLeg>,
    /// Shared immutable car route slice so trips sharing `(period, origin, dest)` share zero-copy storage!
    car_edges: Arc<[EdgeId]>,
    /// Precomputed route length (m) and free-flow time (s) so `sim_metrics_export` does ZERO edge loops!
    car_dist_m: f32,
    car_ff_s: f32,
}

// Do not pool a 05:45 departure with the closed night service or
// a 09:55 departure with the AM peak. Scheduled patterns use exact times.
fn frequency_bucket(sec: u32) -> u32 {
    const BOUNDS: [u32; 12] = [
        0, 19800, 21600, 23400, 34200, 36000, 54000, 57600, 68400, 79200, 82800, 86400,
    ];
    let end = BOUNDS.partition_point(|&b| b <= sec);
    if end == BOUNDS.len() {
        return sec;
    }
    (BOUNDS[end - 1] + BOUNDS[end]) / 2
}

const PERIOD_DURATION_H: [f32; NUM_ROUTING_PERIODS] = [6.0, 4.0, 5.0, 4.0, 3.0, 2.0];

/// Reusable per-city contraction hierarchy & active-mode distance cache across repeated simulations
/// (e.g. Baseline -> Edit Transit -> Verify 24h in Desktop UI). 100% immutable road geometry!
pub struct SimRouterCache {
    pub num_edges: usize,
    pub walk_speed_mps: f32,
    pub max_walk_dist_m: f32,
    pub bike_speed_mps: f32,
    pub max_bike_dist_m: f32,
    free_flow_s: Vec<f32>,
    walk_edge_s: Vec<f32>,
    bike_edge_s: Vec<f32>,
    car_cch: CarCch,
    free_flow_metric: CchMetric,
    walk_cch: CarCch,
    walk_metric: CchMetric,
    bike_metric: CchMetric,
    walk_pair_cache: Mutex<FastMap<(u32, u32), Option<f32>>>,
    bike_pair_cache: Mutex<FastMap<(u32, u32), Option<f32>>>,
}

impl SimRouterCache {
    pub fn build(world: &CityWorld, walk_speed_mps: f32, max_walk_dist_m: f32) -> Self {
        let def = SimConfig::default();
        Self::build_with_bike(
            world,
            walk_speed_mps,
            max_walk_dist_m,
            def.bike_speed_mps,
            def.max_bike_dist_m,
        )
    }

    pub fn build_for_config(world: &CityWorld, config: &SimConfig) -> Self {
        Self::build_with_bike(
            world,
            config.walk_speed_mps,
            config.max_walk_dist_m,
            config.bike_speed_mps,
            config.max_bike_dist_m,
        )
    }

    pub fn build_with_bike(
        world: &CityWorld,
        walk_speed_mps: f32,
        max_walk_dist_m: f32,
        bike_speed_mps: f32,
        max_bike_dist_m: f32,
    ) -> Self {
        let graph = &world.graph;
        let num_edges = graph.num_edges();
        let walk_speed = walk_speed_mps.max(0.5);
        let bike_speed = bike_speed_mps.max(1.5);
        let free_flow_s: Vec<f32> = (0..num_edges)
            .map(|e| graph.free_flow_time_s(EdgeId::new(e as u32)).max(0.5))
            .collect();
        let walk_edge_s: Vec<f32> = (0..num_edges)
            .map(|e| walk_edge_time_s(graph, e, walk_speed))
            .collect();
        let bike_edge_s: Vec<f32> = (0..num_edges)
            .map(|e| bike_edge_time_s(graph, e, bike_speed))
            .collect();
        let ((car_cch, free_flow_metric), (walk_cch, walk_metric, bike_metric)) = rayon::join(
            || {
                let cch = CarCch::build(graph);
                let m = cch.customize(&free_flow_s);
                (cch, m)
            },
            || {
                let cch = CarCch::build_for_access(graph, AccessMask::WALK);
                let (wm, bm) = rayon::join(
                    || cch.customize(&walk_edge_s),
                    || cch.customize(&bike_edge_s),
                );
                (cch, wm, bm)
            },
        );
        Self {
            num_edges,
            walk_speed_mps: walk_speed,
            max_walk_dist_m,
            bike_speed_mps: bike_speed,
            max_bike_dist_m,
            free_flow_s,
            walk_edge_s,
            bike_edge_s,
            car_cch,
            free_flow_metric,
            walk_cch,
            walk_metric,
            bike_metric,
            walk_pair_cache: Mutex::new(FastMap::with_capacity_and_hasher(
                16384,
                Default::default(),
            )),
            bike_pair_cache: Mutex::new(FastMap::with_capacity_and_hasher(
                16384,
                Default::default(),
            )),
        }
    }

    #[inline]
    pub fn matches(&self, world: &CityWorld, config: &SimConfig) -> bool {
        self.num_edges == world.graph.num_edges()
            && (self.walk_speed_mps - config.walk_speed_mps.max(0.5)).abs() < 1e-4
            && (self.max_walk_dist_m - config.max_walk_dist_m).abs() < 1e-2
            && (self.bike_speed_mps - config.bike_speed_mps.max(1.5)).abs() < 1e-4
            && (self.max_bike_dist_m - config.max_bike_dist_m).abs() < 1e-2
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
    emit(
        0,
        0.04,
        "Precomputing free-flow times and contraction hierarchies".into(),
    );
    let walk_speed = config.walk_speed_mps.max(0.5);
    let bike_speed = config.bike_speed_mps.max(1.5);
    let max_walk_time_s = (config.max_walk_dist_m / walk_speed) * 1.4;
    let max_bike_time_s = (config.max_bike_dist_m / bike_speed) * 1.45;
    let car_unavail_pen_min = config.car_unavailable_penalty_s.max(0.0) / 60.0;
    let owned_cache: Option<SimRouterCache> = match router_cache {
        Some(c) if c.matches(world, config) => None,
        _ => Some(SimRouterCache::build_for_config(world, config)),
    };
    let rc: &SimRouterCache = owned_cache
        .as_ref()
        .unwrap_or_else(|| router_cache.unwrap());
    let free_flow_s: &[f32] = &rc.free_flow_s;
    let walk_edge_s: &[f32] = &rc.walk_edge_s;
    let bike_edge_s: &[f32] = &rc.bike_edge_s;
    let car_cch: &CarCch = &rc.car_cch;
    let free_flow_metric: &CchMetric = &rc.free_flow_metric;
    let walk_cch: &CarCch = &rc.walk_cch;
    let walk_metric: &CchMetric = &rc.walk_metric;
    let bike_metric: &CchMetric = &rc.bike_metric;
    timings.push(StageTiming {
        stage: "router_alt_setup".into(),
        duration_ms: t_setup.elapsed().as_secs_f64() * 1000.0,
    });

    let mut period_tt: Vec<Vec<f32>> = vec![free_flow_s.to_vec(); NUM_ROUTING_PERIODS];
    // Independent pure in-link SRA travel-time table (excludes car exit-from-parking origin queues
    // and clamps midnight-censored outliers) for RAPTOR, bus fleet sizing, and exported road times!
    let mut link_period_tt: Vec<Vec<f32>> = vec![free_flow_s.to_vec(); NUM_ROUTING_PERIODS];

    let visual_stride = if config.max_visual_trips == 0 || num_trips <= config.max_visual_trips {
        1usize
    } else {
        (num_trips / config.max_visual_trips).max(1)
    };

    // Precompute primary trip per agent_id FIRST!
    // Exact MNL Active-Mode Lower-Bound Pruning lazily evaluates walk/bike distances ONLY for
    // agents whose MNL draw can actually pick Walk or Bike (100% mathematically bit-exact!).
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
    // Cached exact primary walk/bike times per agent + cross-iteration/cross-run `(origin, dest)` caches!
    let mut primary_walk_cache: Vec<f32> = vec![f32::NAN; max_agent_id + 1];
    let mut primary_bike_cache: Vec<f32> = vec![f32::NAN; max_agent_id + 1];
    let mut walk_pair_cache: FastMap<(u32, u32), Option<f32>> = if owned_cache.is_none() {
        rc.walk_pair_cache
            .lock()
            .map(|g| g.clone())
            .unwrap_or_else(|_| FastMap::with_capacity_and_hasher(16384, Default::default()))
    } else {
        FastMap::with_capacity_and_hasher(16384, Default::default())
    };
    let mut bike_pair_cache: FastMap<(u32, u32), Option<f32>> = if owned_cache.is_none() {
        rc.bike_pair_cache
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

    // Hold demand, packet weights and the replanning stream fixed across iteration budgets.
    let parking_grid = ParkingDensityGrid::build(world);

    // Deterministic per-agent car & bicycle availability (shared identically with FastEval!):
    // - External highway commuters always have a car and do not bike from highway gateways.
    // - Residents' private-car availability scales smoothly with home-neighborhood built density
    //   (88% in low-density suburbs -> 54% in dense European city cores); non-owners still retain
    //   taxi/ride-hail car fallback at higher monetary+wait friction so zero trips become unreachable.
    // - ~42% of urban residents consider cycling on trips up to `max_bike_dist_m`.
    let mut agent_has_car = vec![true; max_agent_id + 1];
    let mut agent_has_bike = vec![false; max_agent_id + 1];
    for aid in 0..=max_agent_id {
        let ti0 = primary_trip_of_agent[aid];
        if ti0 == u32::MAX {
            continue;
        }
        let kind0 = demand.trips.kind[ti0 as usize];
        if kind0 == demand_gen::TripKind::ExternalInbound
            || kind0 == demand_gen::TripKind::ExternalOutbound
        {
            agent_has_car[aid] = true;
            agent_has_bike[aid] = false;
        } else {
            let home_xy = graph.node_xy[demand.trips.origin_node[ti0 as usize].as_usize()];
            let p_car = parking_grid.car_availability(home_xy);
            let u_car = SplitMix64::derived(config.seed, aid as u64, 0xCA40_0001).next_f32();
            let u_bike = SplitMix64::derived(config.seed, aid as u64, 0xB1CE_0001).next_f32();
            agent_has_car[aid] = u_car < p_car;
            agent_has_bike[aid] = u_bike < 0.42;
        }
    }

    // Keep distinct access points within an H3 cell. Only journeys sharing the same physical origin,
    // service period, and eligible transit access modes (walk / Bike+Ride / P&R) share a query.
    let scheduled =
        transit.is_some_and(|net| net.lines.iter().any(|line| !line.timetable.is_empty()));
    let net_bike_access = transit.is_some_and(|net| net.bike_access_enabled);
    let net_pnr_access = transit.is_some_and(|net| net.park_and_ride_enabled);
    let mut origin_groups = BTreeMap::<(NodeId, u32, u8), Vec<usize>>::new();
    if has_transit {
        for ti in 0..num_trips {
            let aid = demand.trips.agent_id[ti].as_usize();
            let acc_mask = ((net_bike_access && agent_has_bike[aid]) as u8)
                | (((net_pnr_access && agent_has_car[aid]) as u8) << 1);
            origin_groups
                .entry((
                    demand.trips.origin_node[ti],
                    if scheduled {
                        demand.trips.departure_s[ti]
                    } else {
                        frequency_bucket(demand.trips.departure_s[ti])
                    },
                    acc_mask,
                ))
                .or_default()
                .push(ti);
        }
    }
    let origin_groups: Vec<_> = origin_groups.into_iter().collect();
    let mut departure_s = demand.trips.departure_s.clone();
    let mut ordered: Vec<_> = (0..num_trips).collect();
    ordered.sort_unstable_by_key(|&i| (demand.trips.agent_id[i], demand.trips.departure_s[i], i));

    let empty_edges: Arc<[EdgeId]> = Arc::from([]);
    let mut plans: Vec<TripPlan> = vec![
        TripPlan {
            mode: TravelMode::Car,
            reachable: false,
            walk_time_s: f32::INFINITY,
            bike_time_s: f32::INFINITY,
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
    let mut saved_run_crowd_mult: Option<Vec<Vec<Vec<f32>>>> = None;
    let mut saved_run_denied_wait: Option<Vec<Vec<Vec<f32>>>> = None;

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
    queue_ws.point_queues = config.point_queues;
    queue_ws.car_occupancy = super::road_queues::DEFAULT_CAR_OCCUPANCY;
    // Physical time-of-day mixed-traffic transit bus/tram road occupancy (HCM PCU: Bus=2.5, mixed Tram=3.5):
    // Consumes road outflow capacity ONLY during routing periods when each line operates, and ONLY on
    // edges where the line shares general-traffic lanes (`!dedicated_lane || raw_lanes <= 1`).
    if let Some(tnet) = transit {
        const PERIOD_BOUNDS: [(u32, u32); NUM_ROUTING_PERIODS] = [
            (0, 21_600),
            (21_600, 36_000),
            (36_000, 54_000),
            (54_000, 68_400),
            (68_400, 79_200),
            (79_200, 86_400),
        ];
        let mut bus_pcu = vec![[0.0f32; NUM_ROUTING_PERIODS]; num_edges];
        let mut any_pcu = false;
        for line in &tnet.lines {
            if line.mode == transit_model::TransitMode::Metro {
                continue;
            }
            let pcu = if line.mode == transit_model::TransitMode::Tram {
                3.5f32
            } else {
                2.5f32
            };
            let mut add_by_p = [0.0f32; NUM_ROUTING_PERIODS];
            if !line.timetable.is_empty() {
                for run in &line.timetable {
                    if let Some(first) = run.first() {
                        if first[1] < SECONDS_PER_DAY {
                            let p = routing_period(first[1]);
                            let dur_s = (PERIOD_BOUNDS[p].1 - PERIOD_BOUNDS[p].0) as f32;
                            add_by_p[p] += pcu / dur_s;
                        }
                    }
                }
            } else {
                for (p, &(s0, s1)) in PERIOD_BOUNDS.iter().enumerate() {
                    let deps = line.service.departures_between(s0, s1);
                    if deps > 0.0 {
                        add_by_p[p] = pcu * deps / ((s1 - s0) as f32);
                    }
                }
            }
            for &eid in line.forward_edges.iter().chain(line.reverse_edges.iter()) {
                let ei = eid.as_usize();
                if ei >= num_edges {
                    continue;
                }
                // Skip PCU on multi-lane edges where a dedicated lane already removed 1 full car lane.
                if line.dedicated_lane && graph.edge_lanes[ei] > 1 {
                    continue;
                }
                for p in 0..NUM_ROUTING_PERIODS {
                    if add_by_p[p] > 0.0 {
                        bus_pcu[ei][p] += add_by_p[p];
                        any_pcu = true;
                    }
                }
            }
        }
        if any_pcu {
            queue_ws.transit_bus_pcu_by_period = bus_pcu;
        }
    }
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
    // Self-Regulated Averaging (Liu, He & He 2009) equilibrium step accumulator.
    let mut sra_beta = 1.0f32;
    let mut prev_rel_delta = f32::INFINITY;
    let scale = demand.trips.agent_scale.max(1) as u32;
    // Vickrey (1969) / Small (1982) departure-time peak-spreading state:
    // Flexible peak-shoulder commuters may shift their primary departure by +/-30 min to avoid
    // heavy road congestion when schedule-delay cost (beta_early=0.45, beta_late=1.05) is lower.
    let mut agent_dep_offset_s: Vec<i32> = vec![0; max_agent_id + 1];
    let mut agent_sched_pen_min: Vec<f32> = vec![0.0; max_agent_id + 1];
    let mut agent_prev_car_delay_s: Vec<f32> = vec![0.0; max_agent_id + 1];
    let agent_is_flexible: Vec<bool> = (0..=max_agent_id)
        .map(|aid| {
            let ti0 = primary_trip_of_agent[aid];
            if ti0 == u32::MAX {
                return false;
            }
            let kind0 = demand.trips.kind[ti0 as usize];
            if kind0 == demand_gen::TripKind::ExternalInbound
                || kind0 == demand_gen::TripKind::ExternalOutbound
            {
                return false;
            }
            SplitMix64::derived(config.seed, aid as u64, 0xF1EC_0001).next_f32() < 0.55
        })
        .collect();

    for iter in 0..config.equilibrium_iters {
        if is_cancelled() {
            return Err(SimError::Cancelled);
        }
        let is_last = iter + 1 == config.equilibrium_iters;
        let iter_scale = scale;
        let replan_prob = if iter == 0 {
            1.0f32
        } else {
            (1.0 / ((iter + 1) as f32)).max(0.14)
        };
        let base_frac = 0.14 + 0.80 * (iter as f32 / config.equilibrium_iters as f32);

        let agent_replan: Vec<bool> = (0..=max_agent_id)
            .map(|aid| {
                let mut rng =
                    SplitMix64::derived(config.seed, aid as u64, 0x51A0_0000u64 ^ iter as u64);
                primary_trip_of_agent[aid] != u32::MAX && rng.next_f32() <= replan_prob
            })
            .collect();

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
                let mut rnet = RaptorNetwork::build(world, tnet, &link_period_tt);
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
                if let (Some(ref rcm), Some(ref rdw)) =
                    (&saved_run_crowd_mult, &saved_run_denied_wait)
                {
                    for (ri, r) in rnet.routes.iter_mut().enumerate() {
                        if let Some(saved_m) = rcm.get(ri) {
                            if saved_m.len() == r.run_crowd_mult.len() {
                                r.run_crowd_mult = saved_m.clone();
                            }
                        }
                        if let Some(saved_d) = rdw.get(ri) {
                            if saved_d.len() == r.run_denied_wait.len() {
                                r.run_denied_wait = saved_d.clone();
                            }
                        }
                    }
                }
                let eval_chunks: Vec<Vec<(usize, Option<TransitJourney>)>> = origin_groups
                    .par_iter()
                    .filter_map(|&((z, departure, acc_mask), ref trip_ids)| {
                        let any_replan = trip_ids
                            .iter()
                            .any(|&ti| agent_replan[demand.trips.agent_id[ti].as_usize()]);
                        if !any_replan {
                            return None;
                        }
                        let res = rnet.query_one_to_all_with_access(
                            graph.node_xy[z.as_usize()],
                            departure,
                            RaptorObjective::Generalized,
                            (acc_mask & 1) != 0,
                            (acc_mask & 2) != 0,
                        );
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

        // Vickrey (1969) / Small (1982) Peak Spreading (Departure-Time Choice):
        // On iter >= 1, flexible peak-hour commuters whose previous car trip incurred >5 min
        // congestion delay evaluate +/-30 min shifts across peak shoulders (`beta_early=0.45`,
        // `beta_late=1.05`). Only updates when shifting strictly lowers generalized schedule cost!
        if config.enable_peak_spreading && iter >= 1 {
            let shift_updates: Vec<(usize, i32, f32)> = (0..=max_agent_id)
                .into_par_iter()
                .filter_map(|aid| {
                    if !agent_replan[aid]
                        || !agent_is_flexible[aid]
                        || agent_prev_car_delay_s[aid] <= 300.0
                    {
                        return None;
                    }
                    let ti = primary_trip_of_agent[aid] as usize;
                    let t_star = demand.trips.departure_s[ti];
                    let p_star = routing_period(t_star);
                    if p_star != 1 && p_star != 3 {
                        return None;
                    }
                    let on = demand.trips.origin_node[ti];
                    let dn = demand.trips.dest_node[ti];
                    let mut best_off = 0i32;
                    let mut best_pen_s = 0.0f32;
                    let mut best_cost = f32::INFINITY;
                    let mut cached_p_tt = [f32::NAN; NUM_ROUTING_PERIODS];
                    for off in [-1800i32, 0i32, 1800i32] {
                        let t_cand =
                            (t_star as i32 + off).clamp(0, (SECONDS_PER_DAY - 60) as i32) as u32;
                        let p_c = routing_period(t_cand);
                        // Stay out of the empty 00:00-06:00 night period and only evaluate cross-shoulder shifts.
                        if off != 0 && (p_c == p_star || p_c == 0) {
                            continue;
                        }
                        if cached_p_tt[p_c].is_nan() {
                            cached_p_tt[p_c] = with_cch_scratch(num_nodes, |scratch| {
                                car_cch
                                    .query_dist(metric_for_period(p_c), on, dn, scratch)
                                    .unwrap_or(f32::INFINITY)
                            });
                        }
                        let tt = cached_p_tt[p_c];
                        if !tt.is_finite() {
                            continue;
                        }
                        let sched_pen = if off < 0 {
                            0.45 * (-off as f32)
                        } else {
                            1.05 * (off as f32)
                        };
                        let total = tt + sched_pen;
                        if total < best_cost {
                            best_cost = total;
                            best_off = off;
                            best_pen_s = sched_pen;
                        }
                    }
                    (best_off != agent_dep_offset_s[aid]
                        || (best_pen_s / 60.0 - agent_sched_pen_min[aid]).abs() > 1e-4)
                        .then_some((aid, best_off, best_pen_s / 60.0))
                })
                .collect();
            for (aid, off, pen_min) in shift_updates {
                agent_dep_offset_s[aid] = off;
                agent_sched_pen_min[aid] = pen_min;
            }
        }

        let eff_dep_s = |ti: usize| -> u32 {
            let aid = demand.trips.agent_id[ti].as_usize();
            let base = demand.trips.departure_s[ti];
            if ti == primary_trip_of_agent[aid] as usize && agent_dep_offset_s[aid] != 0 {
                (base as i32 + agent_dep_offset_s[aid]).clamp(0, (SECONDS_PER_DAY - 60) as i32)
                    as u32
            } else {
                base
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
                routing_period(eff_dep_s(ti)) as u8
            };
            primary_keys.push((
                p,
                demand.trips.origin_node[ti].0,
                demand.trips.dest_node[ti].0,
            ));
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

        // Exact MNL Active-Mode (Walk + Bike) Lower-Bound Pruning (100% mathematically bit-exact!):
        // Using strict physical lower bounds `straight / walk_speed` and `straight / bike_speed`,
        // if `mnl_choose_4mode` STILL picks Car or Transit even with teleport-straight flat paths,
        // then by monotonicity of logit weights the agent is 100% guaranteed to pick Car/Transit!
        let mut tour_mode: Vec<Option<TravelMode>> = vec![None; max_agent_id + 1];
        let mut need_walk_aids: Vec<usize> = Vec::new();
        let inv_walk_speed_lb = 0.995 / walk_speed;
        let inv_bike_speed_lb = 0.995 / bike_speed;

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
                    routing_period(eff_dep_s(ti)) as u8
                };
                let key = (
                    p,
                    demand.trips.origin_node[ti].0,
                    demand.trips.dest_node[ti].0,
                );
                let o_xy = world.graph.node_xy[demand.trips.origin_node[ti].as_usize()];
                let d_xy = world.graph.node_xy[demand.trips.dest_node[ti].as_usize()];
                let vot_mult = VOT_CLASS_MULTS[agent_vot_class(config.seed, aid)];
                let cordon_min = car_cordon_toll_min(o_xy, d_xy, config) / vot_mult;
                let park_s = parking_grid.overhead_s(d_xy, config.car_parking_overhead_s);
                let extra_car_min = if agent_has_car[aid] {
                    0.0
                } else {
                    car_unavail_pen_min
                };
                let car_cost = primary_keys
                    .binary_search(&key)
                    .ok()
                    .and_then(|idx| primary_dists[idx])
                    .map(|car_s| {
                        car_generalized_cost_with_parking_vot_min(car_s, park_s, vot_mult, config)
                            + cordon_min
                            + extra_car_min
                            + agent_sched_pen_min[aid]
                    });
                let transit_cost = transit_opts_ref.get(ti).and_then(|o| o.as_ref()).map(|j| {
                    transit_generalized_cost_vot_min(j.total_generalized_s, vot_mult, config)
                });
                let mut mode_rng =
                    SplitMix64::derived(config.seed, aid as u64, 0xABCD_0000u64 ^ (iter as u64));
                let u = mode_rng.next_f32();

                let on = demand.trips.origin_node[ti];
                let dn = demand.trips.dest_node[ti];
                let straight =
                    graph.node_xy[on.as_usize()].distance_to(graph.node_xy[dn.as_usize()]);
                let can_walk = straight <= config.max_walk_dist_m;
                let can_bike = agent_has_bike[aid] && straight <= config.max_bike_dist_m;

                let cached_w = primary_walk_cache[aid];
                let cached_b = primary_bike_cache[aid];
                let walk_resolved = !can_walk || !cached_w.is_nan();
                let bike_resolved = !can_bike || !cached_b.is_nan();
                if walk_resolved && bike_resolved {
                    let walk_cost =
                        if can_walk && cached_w.is_finite() && cached_w <= max_walk_time_s {
                            Some(walk_generalized_cost_min(cached_w, config))
                        } else {
                            None
                        };
                    let bike_cost =
                        if can_bike && cached_b.is_finite() && cached_b <= max_bike_time_s {
                            Some(bike_generalized_cost_min(cached_b, config))
                        } else {
                            None
                        };
                    let chosen = nested_logit_choose_4mode(
                        car_cost,
                        walk_cost,
                        transit_cost,
                        bike_cost,
                        config.mnl_theta_per_min,
                        config.active_nest_mu,
                        u,
                    );
                    return Some((aid, chosen, false));
                }

                let walk_lb_cost = if can_walk {
                    if !cached_w.is_nan() {
                        (cached_w.is_finite() && cached_w <= max_walk_time_s)
                            .then(|| walk_generalized_cost_min(cached_w, config))
                    } else {
                        Some(walk_generalized_cost_min(
                            straight * inv_walk_speed_lb,
                            config,
                        ))
                    }
                } else {
                    None
                };
                let bike_lb_cost = if can_bike {
                    if !cached_b.is_nan() {
                        (cached_b.is_finite() && cached_b <= max_bike_time_s)
                            .then(|| bike_generalized_cost_min(cached_b, config))
                    } else {
                        Some(bike_generalized_cost_min(
                            straight * inv_bike_speed_lb,
                            config,
                        ))
                    }
                } else {
                    None
                };
                let optimistic = nested_logit_choose_4mode(
                    car_cost,
                    walk_lb_cost,
                    transit_cost,
                    bike_lb_cost,
                    config.mnl_theta_per_min,
                    config.active_nest_mu,
                    u,
                );
                match optimistic {
                    Some(TravelMode::Car) | Some(TravelMode::Transit) => {
                        Some((aid, optimistic, false))
                    }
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
            let mut b_pairs: Vec<(u32, u32)> = Vec::with_capacity(need_walk_aids.len());
            for &aid in &need_walk_aids {
                let ti = primary_trip_of_agent[aid] as usize;
                let on = demand.trips.origin_node[ti];
                let dn = demand.trips.dest_node[ti];
                let key = (on.0, dn.0);
                let straight =
                    graph.node_xy[on.as_usize()].distance_to(graph.node_xy[dn.as_usize()]);
                if straight <= config.max_walk_dist_m
                    && primary_walk_cache[aid].is_nan()
                    && !walk_pair_cache.contains_key(&key)
                {
                    w_pairs.push(key);
                }
                if agent_has_bike[aid]
                    && straight <= config.max_bike_dist_m
                    && primary_bike_cache[aid].is_nan()
                    && !bike_pair_cache.contains_key(&key)
                {
                    b_pairs.push(key);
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
            if !b_pairs.is_empty() {
                b_pairs.par_sort_unstable();
                b_pairs.dedup();
                let b_times = batch_query_walk_cch_pairs(
                    walk_cch,
                    bike_metric,
                    &b_pairs,
                    max_bike_time_s,
                    num_nodes,
                );
                for (key, bt) in b_pairs.into_iter().zip(b_times.into_iter()) {
                    bike_pair_cache.insert(key, bt);
                }
            }

            for &aid in &need_walk_aids {
                let ti = primary_trip_of_agent[aid] as usize;
                let key = (demand.trips.origin_node[ti].0, demand.trips.dest_node[ti].0);
                let o_xy = world.graph.node_xy[demand.trips.origin_node[ti].as_usize()];
                let d_xy = world.graph.node_xy[demand.trips.dest_node[ti].as_usize()];
                let straight = o_xy.distance_to(d_xy);

                let wt = if straight <= config.max_walk_dist_m {
                    let v = walk_pair_cache.get(&key).copied().flatten();
                    primary_walk_cache[aid] = v.unwrap_or(f32::INFINITY);
                    v
                } else {
                    None
                };
                let bt = if agent_has_bike[aid] && straight <= config.max_bike_dist_m {
                    let v = bike_pair_cache.get(&key).copied().flatten();
                    primary_bike_cache[aid] = v.unwrap_or(f32::INFINITY);
                    v
                } else {
                    None
                };

                let p = if iter == 0 {
                    0u8
                } else {
                    routing_period(eff_dep_s(ti)) as u8
                };
                let ckey = (p, key.0, key.1);
                let vot_mult = VOT_CLASS_MULTS[agent_vot_class(config.seed, aid)];
                let cordon_min = car_cordon_toll_min(o_xy, d_xy, config) / vot_mult;
                let park_s = parking_grid.overhead_s(d_xy, config.car_parking_overhead_s);
                let extra_car_min = if agent_has_car[aid] {
                    0.0
                } else {
                    car_unavail_pen_min
                };
                let car_cost = primary_keys
                    .binary_search(&ckey)
                    .ok()
                    .and_then(|idx| primary_dists[idx])
                    .map(|car_s| {
                        car_generalized_cost_with_parking_vot_min(car_s, park_s, vot_mult, config)
                            + cordon_min
                            + extra_car_min
                            + agent_sched_pen_min[aid]
                    });
                let walk_cost = wt
                    .filter(|&ws| ws <= max_walk_time_s)
                    .map(|ws| walk_generalized_cost_min(ws, config));
                let bike_cost = bt
                    .filter(|&bs| bs <= max_bike_time_s)
                    .map(|bs| bike_generalized_cost_min(bs, config));
                let transit_cost = transit_opts_ref.get(ti).and_then(|o| o.as_ref()).map(|j| {
                    transit_generalized_cost_vot_min(j.total_generalized_s, vot_mult, config)
                });
                let mut mode_rng =
                    SplitMix64::derived(config.seed, aid as u64, 0xABCD_0000u64 ^ (iter as u64));
                tour_mode[aid] = nested_logit_choose_4mode(
                    car_cost,
                    walk_cost,
                    transit_cost,
                    bike_cost,
                    config.mnl_theta_per_min,
                    config.active_nest_mu,
                    mode_rng.next_f32(),
                );
            }
            total_walk_ms += t_w.elapsed().as_secs_f64() * 1000.0;
        }

        // Check active-mode (walk/bike) alternatives for secondary legs.
        let t_w2 = Instant::now();
        let mut sec_walk_pairs: Vec<(u32, u32)> = Vec::new();
        let mut sec_bike_pairs: Vec<(u32, u32)> = Vec::new();
        for ti in 0..num_trips {
            let aid = demand.trips.agent_id[ti].as_usize();
            let tm = tour_mode[aid];
            if !matches!(
                tm,
                Some(TravelMode::Walk | TravelMode::Bike | TravelMode::Transit)
            ) || (tm != Some(TravelMode::Bike)
                && matches!(transit_opts_ref.get(ti), Some(Some(_))))
            {
                continue;
            }
            if ti == primary_trip_of_agent[aid] as usize {
                continue;
            }
            let on = demand.trips.origin_node[ti];
            let dn = demand.trips.dest_node[ti];
            let key = (on.0, dn.0);
            let straight = graph.node_xy[on.as_usize()].distance_to(graph.node_xy[dn.as_usize()]);
            if straight <= config.max_walk_dist_m && !walk_pair_cache.contains_key(&key) {
                sec_walk_pairs.push(key);
            }
            if tm == Some(TravelMode::Bike)
                && straight <= config.max_bike_dist_m
                && !bike_pair_cache.contains_key(&key)
            {
                sec_bike_pairs.push(key);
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
        if !sec_bike_pairs.is_empty() {
            sec_bike_pairs.par_sort_unstable();
            sec_bike_pairs.dedup();
            let sec_times = batch_query_walk_cch_pairs(
                walk_cch,
                bike_metric,
                &sec_bike_pairs,
                max_bike_time_s,
                num_nodes,
            );
            for (key, bt) in sec_bike_pairs.into_iter().zip(sec_times.into_iter()) {
                bike_pair_cache.insert(key, bt);
            }
        }
        total_walk_ms += t_w2.elapsed().as_secs_f64() * 1000.0;

        // A primary mode choice is infeasible if a later leg has no valid non-car path
        // (respecting physical bicycle location continuity!). Switch at home only if the entire tour is driveable.
        let mut reconsider = vec![false; max_agent_id + 1];
        let mut sim_bike_loc: Vec<Option<NodeId>> = vec![None; max_agent_id + 1];
        for &ti in &ordered {
            let a = demand.trips.agent_id[ti].as_usize();
            let tm = tour_mode[a];
            if !matches!(
                tm,
                Some(TravelMode::Walk | TravelMode::Bike | TravelMode::Transit)
            ) {
                continue;
            }
            let on = demand.trips.origin_node[ti];
            let dn = demand.trips.dest_node[ti];
            let key = (on.0, dn.0);
            let straight = graph.node_xy[on.as_usize()].distance_to(graph.node_xy[dn.as_usize()]);
            let walk_ok = straight <= config.max_walk_dist_m
                && walk_pair_cache
                    .get(&key)
                    .copied()
                    .flatten()
                    .is_some_and(|ws| ws <= max_walk_time_s);
            let has_tr = matches!(transit_opts_ref.get(ti), Some(Some(_)));

            if tm == Some(TravelMode::Bike) {
                let b_loc = sim_bike_loc[a].get_or_insert(on);
                let bike_here = *b_loc == on;
                let bike_ok = bike_here
                    && straight <= config.max_bike_dist_m
                    && bike_pair_cache
                        .get(&key)
                        .copied()
                        .flatten()
                        .is_some_and(|bs| bs <= max_bike_time_s);
                if bike_ok {
                    *b_loc = dn;
                } else if ti != primary_trip_of_agent[a] as usize && !walk_ok && !has_tr {
                    reconsider[a] = true;
                }
                continue;
            }

            if ti == primary_trip_of_agent[a] as usize || has_tr {
                continue;
            }
            if !walk_ok {
                reconsider[a] = true;
            }
        }
        for &ti in &ordered {
            let a = demand.trips.agent_id[ti].as_usize();
            if reconsider[a] {
                reconsider[a] = with_cch_scratch(num_nodes, |scratch| {
                    car_cch
                        .query_dist(
                            free_flow_metric,
                            demand.trips.origin_node[ti],
                            demand.trips.dest_node[ti],
                            scratch,
                        )
                        .is_some()
                });
            }
        }
        for (a, change) in reconsider.into_iter().enumerate() {
            if change {
                tour_mode[a] = Some(TravelMode::Car);
            }
        }

        // Phase B: Deduplicate & unpack car routes ONLY for trips belonging to Car tours,
        // batched by `(period, origin)` so ONE forward elimination-tree climb serves all destinations!
        //
        // On iter 0 of multi-iteration equilibrium runs, use classic 4-wave Incremental BPR
        // Assignment (`aid % 4 == 0..3`) so the city immediately starts from a balanced multi-corridor
        // Wardrop split instead of an all-or-nothing single-arterial free-flow jam!
        let use_bpr_waves = iter == 0 && config.equilibrium_iters >= 2 && num_trips >= 500;
        let mut wave_car_keys: [Vec<(u8, u32, u32)>; 4] = Default::default();
        let mut wave_car_routes: [Vec<Option<(Arc<[EdgeId]>, f32, f32)>>; 4] = Default::default();
        let mut car_keys: Vec<(u8, u32, u32)> = Vec::new();
        let mut car_routes: Vec<Option<(Arc<[EdgeId]>, f32, f32)>> = Vec::new();

        let route_key_slice = |keys: &[(u8, u32, u32)],
                               period_metrics: Option<&[Option<CchMetric>]>|
         -> Vec<Option<(Arc<[EdgeId]>, f32, f32)>> {
            let mut spans: Vec<(usize, usize)> = Vec::new();
            let mut i = 0usize;
            while i < keys.len() {
                let (p0, o0, _) = keys[i];
                let mut j = i + 1;
                while j < keys.len() && keys[j].0 == p0 && keys[j].1 == o0 {
                    j += 1;
                }
                spans.push((i, j));
                i = j;
            }
            let chunks: Vec<Vec<Option<(Arc<[EdgeId]>, f32, f32)>>> = spans
                .par_iter()
                .map(|&(s0, s1)| {
                    let pi = keys[s0].0 as usize;
                    let origin = NodeId::new(keys[s0].1);
                    let m = period_metrics
                        .and_then(|ms| ms[pi].as_ref())
                        .unwrap_or(free_flow_metric);
                    let mut raw_out = vec![None; s1 - s0];
                    with_cch_scratch(num_nodes, |scratch| {
                        car_cch.query_path_batch_key_slice(
                            m,
                            origin,
                            &keys[s0..s1],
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
            let mut routes = Vec::with_capacity(keys.len());
            for chunk in chunks {
                routes.extend(chunk);
            }
            routes
        };

        if use_bpr_waves {
            const PERIOD_HOURS: [f32; NUM_ROUTING_PERIODS] = [6.0, 4.0, 5.0, 4.0, 3.0, 2.0];
            let veh_w = (iter_scale as f32) / super::road_queues::DEFAULT_CAR_OCCUPANCY;
            let cap_vph: Vec<f32> = (0..num_edges)
                .map(|e| {
                    let raw = graph.edge_lanes[e].max(1);
                    let exclusive = raw > 1
                        && dedicated_lane_mask
                            .as_deref()
                            .and_then(|m| m.get(e))
                            .copied()
                            .unwrap_or(false);
                    let lanes = (raw - u8::from(exclusive)) as f32;
                    graph.edge_outflow_capacity_vps(EdgeId::new(e as u32))
                        * 3600.0
                        * (lanes / raw as f32)
                })
                .collect();
            let mut bpr_vol = vec![0.0f32; NUM_ROUTING_PERIODS * num_edges];
            let mut bpr_tt: Vec<Vec<f32>> = vec![free_flow_s.to_vec(); NUM_ROUTING_PERIODS];
            let mut bpr_metrics: Vec<Option<CchMetric>> =
                (0..NUM_ROUTING_PERIODS).map(|_| None).collect();

            let mut wave_trips: [Vec<usize>; 4] = Default::default();
            for ti in 0..num_trips {
                let aid = demand.trips.agent_id[ti].as_usize();
                if tour_mode[aid] != Some(TravelMode::Car) {
                    continue;
                }
                wave_trips[aid & 3].push(ti);
            }

            for w in 0..4usize {
                let mut keys: Vec<(u8, u32, u32)> = Vec::with_capacity(wave_trips[w].len());
                for &ti in &wave_trips[w] {
                    let p = routing_period(demand.trips.departure_s[ti]) as u8;
                    keys.push((
                        p,
                        demand.trips.origin_node[ti].0,
                        demand.trips.dest_node[ti].0,
                    ));
                }
                keys.par_sort_unstable();
                keys.dedup();

                let routes = route_key_slice(&keys, Some(&bpr_metrics));

                if w < 3 {
                    // Accumulate deterministic vehicle volumes onto traversed edges and update BPR times
                    for &ti in &wave_trips[w] {
                        let p = routing_period(demand.trips.departure_s[ti]);
                        let key = (
                            p as u8,
                            demand.trips.origin_node[ti].0,
                            demand.trips.dest_node[ti].0,
                        );
                        if let Ok(idx) = keys.binary_search(&key) {
                            if let Some((ref edges, _, _)) = routes[idx] {
                                let p_off = p * num_edges;
                                for &e in edges.iter() {
                                    bpr_vol[p_off + e.as_usize()] += veh_w;
                                }
                            }
                        }
                    }
                    bpr_tt.par_iter_mut().enumerate().for_each(|(p, tt)| {
                        let p_off = p * num_edges;
                        let inv_h = 1.0 / PERIOD_HOURS[p];
                        for e in 0..num_edges {
                            let vol_vph = bpr_vol[p_off + e] * inv_h;
                            tt[e] = crate::common::bpr_travel_time_s(
                                free_flow_s[e],
                                vol_vph,
                                cap_vph[e],
                            );
                        }
                    });
                    bpr_metrics = (0..NUM_ROUTING_PERIODS)
                        .into_par_iter()
                        .map(|p| {
                            let differs = bpr_tt[p]
                                .iter()
                                .zip(free_flow_s.iter())
                                .any(|(&t, &ff)| (t - ff) > ff * 0.005);
                            if differs {
                                Some(car_cch.customize(&bpr_tt[p]))
                            } else {
                                None
                            }
                        })
                        .collect();
                }

                wave_car_keys[w] = keys;
                wave_car_routes[w] = routes;
            }
        } else {
            for ti in 0..num_trips {
                let aid = demand.trips.agent_id[ti].as_usize();
                if tour_mode[aid] != Some(TravelMode::Car) {
                    continue;
                }
                let p = if iter == 0 {
                    0u8
                } else {
                    routing_period(eff_dep_s(ti)) as u8
                };
                car_keys.push((
                    p,
                    demand.trips.origin_node[ti].0,
                    demand.trips.dest_node[ti].0,
                ));
            }
            car_keys.par_sort_unstable();
            car_keys.dedup();
            car_routes = route_key_slice(&car_keys, congested_metrics.as_deref());
        }

        // Update replanning trips IN-PLACE in parallel (eliminates 9 MB `Vec<Option<TripPlan>>` per iter!)
        plans.par_iter_mut().enumerate().for_each(|(ti, plan)| {
            let aid = demand.trips.agent_id[ti].as_usize();
            let Some(chosen) = tour_mode[aid] else {
                if agent_replan[aid] {
                    plan.reachable = false;
                }
                return;
            };

            let on = demand.trips.origin_node[ti];
            let dn = demand.trips.dest_node[ti];
            let period = if iter == 0 {
                0u8
            } else {
                routing_period(eff_dep_s(ti)) as u8
            };
            let resolve_walk = || -> Option<f32> {
                let straight =
                    graph.node_xy[on.as_usize()].distance_to(graph.node_xy[dn.as_usize()]);
                if straight > config.max_walk_dist_m {
                    return None;
                }
                if ti == primary_trip_of_agent[aid] as usize {
                    let cw = primary_walk_cache[aid];
                    if !cw.is_nan() {
                        return (cw.is_finite() && cw <= max_walk_time_s).then_some(cw);
                    }
                }
                let key = (on.0, dn.0);
                if let Some(&cached) = walk_pair_cache.get(&key) {
                    return cached.filter(|&w| w <= max_walk_time_s);
                }
                with_cch_scratch(num_nodes, |scratch| {
                    walk_cch.query_dist_bounded(walk_metric, on, dn, max_walk_time_s, scratch)
                })
            };
            let resolve_bike = || -> Option<f32> {
                let straight =
                    graph.node_xy[on.as_usize()].distance_to(graph.node_xy[dn.as_usize()]);
                if straight > config.max_bike_dist_m {
                    return None;
                }
                if ti == primary_trip_of_agent[aid] as usize {
                    let cb = primary_bike_cache[aid];
                    if !cb.is_nan() {
                        return (cb.is_finite() && cb <= max_bike_time_s)
                            .then_some(cb + config.bike_overhead_s);
                    }
                }
                let key = (on.0, dn.0);
                if let Some(&cached) = bike_pair_cache.get(&key) {
                    return cached
                        .filter(|&b| b <= max_bike_time_s)
                        .map(|b| b + config.bike_overhead_s);
                }
                with_cch_scratch(num_nodes, |scratch| {
                    walk_cch.query_dist_bounded(bike_metric, on, dn, max_bike_time_s, scratch)
                })
                .map(|b| b + config.bike_overhead_s)
            };

            // Preserve tour-level mode consistency: a Transit commuter NEVER spawns a car mid-tour.
            if chosen == TravelMode::Transit {
                if let Some(Some(journey)) = transit_opts_ref.get(ti) {
                    let (legs, clk_s) = journey.realize_legs_and_clock(config.seed, ti);
                    *plan = TripPlan {
                        mode: TravelMode::Transit,
                        reachable: true,
                        walk_time_s: f32::INFINITY,
                        bike_time_s: f32::INFINITY,
                        transit_clock_s: clk_s,
                        transit_transfers: journey.num_transfers,
                        transit_legs: legs,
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
                        bike_time_s: f32::INFINITY,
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
                    bike_time_s: f32::INFINITY,
                    transit_clock_s: f32::INFINITY,
                    transit_transfers: 0,
                    transit_legs: Vec::new(),
                    car_edges: Arc::clone(&empty_edges),
                    car_dist_m: 0.0,
                    car_ff_s: 0.0,
                };
                return;
            }

            // Preserve tour-level mode consistency: a Bike tour keeps its bicycle across legs!
            if chosen == TravelMode::Bike {
                if let Some(bs) = resolve_bike() {
                    *plan = TripPlan {
                        mode: TravelMode::Bike,
                        reachable: true,
                        walk_time_s: f32::INFINITY,
                        bike_time_s: bs,
                        transit_clock_s: f32::INFINITY,
                        transit_transfers: 0,
                        transit_legs: Vec::new(),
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
                        bike_time_s: f32::INFINITY,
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
                    let (legs, clk_s) = journey.realize_legs_and_clock(config.seed, ti);
                    *plan = TripPlan {
                        mode: TravelMode::Transit,
                        reachable: true,
                        walk_time_s: f32::INFINITY,
                        bike_time_s: f32::INFINITY,
                        transit_clock_s: clk_s,
                        transit_transfers: journey.num_transfers,
                        transit_legs: legs,
                        car_edges: Arc::clone(&empty_edges),
                        car_dist_m: 0.0,
                        car_ff_s: 0.0,
                    };
                    return;
                }
                *plan = TripPlan {
                    mode: TravelMode::Bike,
                    reachable: false,
                    walk_time_s: f32::INFINITY,
                    bike_time_s: f32::INFINITY,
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
                        bike_time_s: f32::INFINITY,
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
                    let (legs, clk_s) = journey.realize_legs_and_clock(config.seed, ti);
                    *plan = TripPlan {
                        mode: TravelMode::Transit,
                        reachable: true,
                        walk_time_s: f32::INFINITY,
                        bike_time_s: f32::INFINITY,
                        transit_clock_s: clk_s,
                        transit_transfers: journey.num_transfers,
                        transit_legs: legs,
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
                    bike_time_s: f32::INFINITY,
                    transit_clock_s: f32::INFINITY,
                    transit_transfers: 0,
                    transit_legs: Vec::new(),
                    car_edges: Arc::clone(&empty_edges),
                    car_dist_m: 0.0,
                    car_ff_s: 0.0,
                };
                return;
            }

            // Car tour: look up zero-copy precomputed route from `wave_car_routes` or `car_routes`
            let car_route_opt = if use_bpr_waves {
                let w = aid & 3;
                let wp = routing_period(eff_dep_s(ti)) as u8;
                let key = (wp, on.0, dn.0);
                wave_car_keys[w]
                    .binary_search(&key)
                    .ok()
                    .and_then(|idx| wave_car_routes[w][idx].as_ref())
                    .map(|(edges, d, f)| (Arc::clone(edges), *d, *f))
            } else {
                let key = (period, on.0, dn.0);
                car_keys
                    .binary_search(&key)
                    .ok()
                    .and_then(|idx| car_routes[idx].as_ref())
                    .map(|(edges, d, f)| (Arc::clone(edges), *d, *f))
            };

            if let Some((car_edges, car_dist_m, car_ff_s)) = car_route_opt {
                *plan = TripPlan {
                    mode: TravelMode::Car,
                    reachable: true,
                    walk_time_s: f32::INFINITY,
                    bike_time_s: f32::INFINITY,
                    transit_clock_s: f32::INFINITY,
                    transit_transfers: 0,
                    transit_legs: Vec::new(),
                    car_edges,
                    car_dist_m,
                    car_ff_s,
                };
                return;
            }

            *plan = TripPlan {
                mode: TravelMode::Car,
                reachable: false,
                walk_time_s: f32::INFINITY,
                bike_time_s: f32::INFINITY,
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

        // A missing leg cannot teleport the traveller to the next origin, and a cyclist
        // cannot ride a bicycle that was parked at a different location on an earlier leg.
        departure_s.clone_from(&demand.trips.departure_s);
        if config.enable_peak_spreading {
            for (aid, &off) in agent_dep_offset_s.iter().enumerate() {
                if off != 0 {
                    let ti = primary_trip_of_agent[aid] as usize;
                    if ti < num_trips && plans[ti].mode == TravelMode::Car {
                        departure_s[ti] = (departure_s[ti] as i32 + off)
                            .clamp(0, (SECONDS_PER_DAY - 60) as i32)
                            as u32;
                    }
                }
            }
        }
        let mut locations = vec![None; max_agent_id + 1];
        let mut bike_locations = vec![None; max_agent_id + 1];
        let mut ready = vec![0u32; max_agent_id + 1];
        for &ti in &ordered {
            let a = demand.trips.agent_id[ti].as_usize();
            let origin = demand.trips.origin_node[ti];
            let dest = demand.trips.dest_node[ti];
            let location = locations[a].get_or_insert(origin);
            let b_loc = bike_locations[a].get_or_insert(origin);
            let plan = &mut plans[ti];
            if !plan.reachable || *location != origin {
                plan.reachable = false;
                continue;
            }
            if plan.mode == TravelMode::Bike && *b_loc != origin {
                // Bicycle was left at an earlier stop — fall back to Walk or Transit!
                let straight =
                    graph.node_xy[origin.as_usize()].distance_to(graph.node_xy[dest.as_usize()]);
                let walk_opt = if straight <= config.max_walk_dist_m {
                    let key = (origin.0, dest.0);
                    if let Some(&cached) = walk_pair_cache.get(&key) {
                        cached.filter(|&w| w <= max_walk_time_s)
                    } else {
                        with_cch_scratch(num_nodes, |scratch| {
                            walk_cch.query_dist_bounded(
                                walk_metric,
                                origin,
                                dest,
                                max_walk_time_s,
                                scratch,
                            )
                        })
                    }
                } else {
                    None
                };
                if let Some(ws) = walk_opt {
                    plan.mode = TravelMode::Walk;
                    plan.walk_time_s = ws;
                    plan.bike_time_s = f32::INFINITY;
                } else if let Some(Some(j)) = transit_opts_ref.get(ti) {
                    let (legs, clk_s) = j.realize_legs_and_clock(config.seed, ti);
                    plan.mode = TravelMode::Transit;
                    plan.bike_time_s = f32::INFINITY;
                    plan.transit_clock_s = clk_s;
                    plan.transit_transfers = j.num_transfers;
                    plan.transit_legs = legs;
                } else {
                    plan.reachable = false;
                    continue;
                }
            }
            departure_s[ti] = departure_s[ti].max(ready[a]);
            if plan.mode == TravelMode::Transit
                && departure_s[ti] != demand.trips.departure_s[ti]
                && departure_s[ti] < SECONDS_PER_DAY
            {
                let rn = raptor_net_opt.as_ref().unwrap();
                let result = rn.query_one_to_all_with_access(
                    graph.node_xy[origin.as_usize()],
                    departure_s[ti],
                    RaptorObjective::Generalized,
                    agent_has_bike[a],
                    agent_has_car[a],
                );
                let Some(j) = rn.evaluate_destination(&result, graph.node_xy[dest.as_usize()])
                else {
                    plan.reachable = false;
                    continue;
                };
                let (legs, clk_s) = j.realize_legs_and_clock(config.seed, ti);
                plan.transit_clock_s = clk_s;
                plan.transit_transfers = j.num_transfers;
                plan.transit_legs = legs;
            }
            *location = dest;
            if plan.mode == TravelMode::Bike {
                *b_loc = dest;
            }
            let duration = match plan.mode {
                TravelMode::Walk => plan.walk_time_s,
                TravelMode::Bike => plan.bike_time_s,
                TravelMode::Transit => plan.transit_clock_s,
                TravelMode::Car => 0.0, // actual completion schedules its successor below
            };
            ready[a] = departure_s[ti].saturating_add(duration.ceil() as u32);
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

            let mut run_seg_pax: Vec<Vec<Vec<u32>>> = rn
                .routes
                .iter()
                .map(|r| {
                    if r.timetable.is_empty() {
                        Vec::new()
                    } else {
                        vec![vec![0u32; r.stops.len().saturating_sub(1)]; r.timetable.len()]
                    }
                })
                .collect();
            let mut run_board_pax: Vec<Vec<Vec<u32>>> = rn
                .routes
                .iter()
                .map(|r| {
                    if r.timetable.is_empty() {
                        Vec::new()
                    } else {
                        vec![vec![0u32; r.stops.len()]; r.timetable.len()]
                    }
                })
                .collect();

            for (ti, plan) in plans.iter().enumerate() {
                if !plan.reachable || plan.mode != TravelMode::Transit {
                    continue;
                }
                if departure_s[ti] >= SECONDS_PER_DAY {
                    continue;
                }
                for leg in &plan.transit_legs {
                    let p = leg.service_period;
                    let ri = leg.route_idx as usize;
                    if ri >= num_routes {
                        continue;
                    }
                    if let Some(&line_idx) = line_id_to_idx.get(&rn.routes[ri].line_id.0) {
                        line_boardings[line_idx] =
                            line_boardings[line_idx].saturating_add(iter_scale);
                    }
                    let b = leg.board_pos as usize;
                    if let Some(run_id) = leg.run_idx {
                        let run = run_id as usize;
                        if run < run_seg_pax[ri].len() {
                            let a = (leg.alight_pos as usize).min(run_seg_pax[ri][run].len());
                            if b < run_board_pax[ri][run].len() {
                                run_board_pax[ri][run][b] =
                                    run_board_pax[ri][run][b].saturating_add(iter_scale);
                            }
                            for s in b..a {
                                run_seg_pax[ri][run][s] =
                                    run_seg_pax[ri][run][s].saturating_add(iter_scale);
                            }
                        }
                    } else {
                        let a = (leg.alight_pos as usize).min(seg_pax[ri][p].len());
                        if b < board_pax[ri][p].len() {
                            board_pax[ri][p][b] = board_pax[ri][p][b].saturating_add(iter_scale);
                        }
                        for s in b..a {
                            seg_pax[ri][p][s] = seg_pax[ri][p][s].saturating_add(iter_scale);
                        }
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
            let mut next_run_crowd_mult: Vec<Vec<Vec<f32>>> =
                rn.routes.iter().map(|r| r.run_crowd_mult.clone()).collect();
            let mut next_run_denied_wait: Vec<Vec<Vec<f32>>> = rn
                .routes
                .iter()
                .map(|r| r.run_denied_wait.clone())
                .collect();
            let mut total_denied = 0u32;
            let mut global_peak_load = 0.0f32;
            let mut line_peak_load = vec![0.0f32; tnet.lines.len()];
            let mut line_denied = vec![0u32; tnet.lines.len()];

            for (ri, r) in rn.routes.iter().enumerate() {
                let line_idx_opt = line_id_to_idx.get(&r.line_id.0).copied();
                if !r.timetable.is_empty() {
                    // Scheduled GTFS routes: enforce exact per-run single-vehicle capacity so an
                    // overloaded 07:00 departure can NEVER borrow unused seats from a 09:00 departure!
                    let veh_cap = (r.vehicle_capacity as f32).max(1.0);
                    for (run, segs) in run_seg_pax[ri].iter().enumerate() {
                        for (s, &pax) in segs.iter().enumerate() {
                            let load = (pax as f32) / veh_cap;
                            if load > global_peak_load {
                                global_peak_load = load;
                            }
                            if let Some(li) = line_idx_opt {
                                if load > line_peak_load[li] {
                                    line_peak_load[li] = load;
                                }
                            }
                            let raw_mult = if load <= 0.75 {
                                1.0
                            } else {
                                1.0 + 0.45 * (load - 0.75).min(2.0)
                            };
                            let prev_m = next_run_crowd_mult[ri][run][s];
                            next_run_crowd_mult[ri][run][s] =
                                (1.0 - alpha_crowd) * prev_m + alpha_crowd * raw_mult;

                            let excess_on_seg = ((pax as f32) - veh_cap).max(0.0).round() as u32;
                            let denied_at_stop = excess_on_seg.min(run_board_pax[ri][run][s]);
                            total_denied = total_denied.saturating_add(denied_at_stop);
                            if let Some(li) = line_idx_opt {
                                line_denied[li] = line_denied[li].saturating_add(denied_at_stop);
                            }

                            let next_gap_s = if run + 1 < r.timetable.len() {
                                r.timetable[run + 1][s][1]
                                    .saturating_sub(r.timetable[run][s][1])
                                    .clamp(120, 3600) as f32
                            } else {
                                (r.service.peak_headway_s.clamp(180, 1800)) as f32
                            };
                            let raw_denied_wait = if load > 1.0 {
                                (load - 1.0).min(2.5) * 0.5 * next_gap_s
                            } else {
                                0.0
                            };
                            let prev_dw = next_run_denied_wait[ri][run][s];
                            next_run_denied_wait[ri][run][s] =
                                (1.0 - alpha_crowd) * prev_dw + alpha_crowd * raw_denied_wait;
                        }
                    }
                    continue;
                }
                for p in 0..NUM_ROUTING_PERIODS {
                    let departures = r.departures_in_period(p);
                    if departures <= 0. {
                        continue;
                    }
                    let hw = PERIOD_DURATION_H[p] * 3600. / departures;
                    let period_cap = r.vehicle_capacity as f32 * departures;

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
                            (load - 1.0).min(2.5) * 0.5 * hw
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
            saved_run_crowd_mult = Some(next_run_crowd_mult);
            saved_run_denied_wait = Some(next_run_denied_wait);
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
            car_batch.trip_indices.push(ti as u32);
            car_batch.departure_s.push(departure_s[ti]);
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
                "Iter {}/{}: stepping 24h FIFO queues ({} car trips)",
                iter + 1,
                config.equilibrium_iters,
                car_batch.trip_indices.len()
            ),
        );

        queue_ws.successors.clear();
        queue_ws
            .successors
            .resize(car_batch.trip_indices.len(), None);
        let mut last_car: Vec<Option<(usize, u32)>> = vec![None; max_agent_id + 1];
        let mut car_index = vec![usize::MAX; num_trips];
        for (i, &ti) in car_batch.trip_indices.iter().enumerate() {
            car_index[ti as usize] = i;
        }
        for &ti in &ordered {
            let a = demand.trips.agent_id[ti].as_usize();
            if !plans[ti].reachable {
                continue;
            }
            if plans[ti].mode == TravelMode::Car {
                let i = car_index[ti];
                if let Some((prev, delay)) = last_car[a] {
                    queue_ws.successors[prev] = Some((i, delay));
                }
                let dest = graph.node_xy[demand.trips.dest_node[ti].as_usize()];
                last_car[a] = Some((
                    i,
                    parking_grid
                        .overhead_s(dest, config.car_parking_overhead_s)
                        .ceil() as u32,
                ));
            }
        }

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

        if config.enable_peak_spreading && !is_last {
            agent_prev_car_delay_s.fill(0.0);
            // Clear peak-spreading offsets ONLY when an agent actually replanned into a non-car mode
            // (preserving committed departure shifts for non-replanning car agents!).
            for (aid, &tm) in tour_mode.iter().enumerate() {
                if agent_replan[aid] && tm != Some(TravelMode::Car) {
                    agent_dep_offset_s[aid] = 0;
                    agent_sched_pen_min[aid] = 0.0;
                }
            }
            for (ci, &ti_u32) in car_batch.trip_indices.iter().enumerate() {
                let ti = ti_u32 as usize;
                let aid = demand.trips.agent_id[ti].as_usize();
                if ti == primary_trip_of_agent[aid] as usize {
                    let arr = q_res.arrival_s[ci];
                    let dep = q_res.departure_s[ci];
                    if arr != u32::MAX && dep != u32::MAX && arr >= dep {
                        agent_prev_car_delay_s[aid] =
                            ((arr - dep) as f32 - plans[ti].car_ff_s).max(0.0);
                    }
                }
            }
        }

        // 4. Parallel Self-Regulated Averaging (SRA) travel-time update on TWO consistent tables:
        //    - `period_tt` tracks `routing_period_accum` (includes spillback origin queues) for car routing & rel_delta
        //    - `link_period_tt` tracks pure in-link `period_accum` (capped at 12*ff) for RAPTOR & exported road times!
        let alpha = (1.0 / sra_beta).clamp(0.12, 1.0);
        let (delta_num, delta_den): (f64, f64) = period_tt
            .par_iter_mut()
            .zip(link_period_tt.par_iter_mut())
            .enumerate()
            .map(|(p, (p_tt, l_tt))| {
                let p_off = p * num_edges;
                let mut d_num = 0.0f64;
                let mut d_den = 0.0f64;
                for e in 0..num_edges {
                    let ff = free_flow_s[e];
                    let r_acc = q_res.routing_period_accum[p_off + e];
                    let r_measured = if r_acc.count > 0 {
                        (r_acc.tt_sum / r_acc.count as f32).max(ff)
                    } else {
                        ff
                    };
                    let prev = p_tt[e];
                    let next = ((1.0 - alpha) * prev + alpha * r_measured).max(ff);
                    p_tt[e] = next;
                    if r_acc.count > 0 {
                        d_num += (next - prev).abs() as f64;
                        d_den += prev as f64;
                    }

                    let l_acc = q_res.period_accum[p_off + e];
                    let l_measured = if l_acc.count > 0 {
                        (l_acc.tt_sum / l_acc.count as f32).clamp(ff, ff * 12.0)
                    } else {
                        ff
                    };
                    l_tt[e] = ((1.0 - alpha) * l_tt[e] + alpha * l_measured).clamp(ff, ff * 12.0);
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
            for (i, &ti) in car_batch.trip_indices.iter().enumerate() {
                departure_s[ti as usize] = q_res.departure_s[i];
            }
            final_queue_res = Some(q_res);
            final_raptor = raptor_net_opt;
        }
    }

    // Merge newly solved walk/bike pairs back into shared `SimRouterCache` (for warm Desktop re-sims)
    if owned_cache.is_none() {
        if let Ok(mut guard) = rc.walk_pair_cache.lock() {
            for (k, v) in walk_pair_cache {
                guard.entry(k).or_insert(v);
            }
        }
        if let Ok(mut guard) = rc.bike_pair_cache.lock() {
            for (k, v) in bike_pair_cache {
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

    // 6. Visual trajectories: cars + parallel sampled pedestrians & cyclists + transit!
    let mut sampled_trajectories = q_res.sampled_trajectories;
    let remaining_budget = config
        .max_visual_trips
        .saturating_sub(sampled_trajectories.len());
    if remaining_budget > 0 && config.max_visual_trips > 0 {
        let mut active_vis_indices: Vec<(usize, TravelMode)> =
            Vec::with_capacity(remaining_budget.min(8192));
        for (ti, plan) in plans.iter().enumerate() {
            if active_vis_indices.len() >= remaining_budget {
                break;
            }
            if ti % visual_stride == 0
                && plan.reachable
                && matches!(plan.mode, TravelMode::Walk | TravelMode::Bike)
                && departure_s[ti] < SECONDS_PER_DAY
            {
                active_vis_indices.push((ti, plan.mode));
            }
        }
        let active_trajs: Vec<SampledTrajectory> = active_vis_indices
            .par_iter()
            .filter_map(|&(ti, mode)| {
                let on = demand.trips.origin_node[ti];
                let dn = demand.trips.dest_node[ti];
                let (metric, edge_s) = if mode == TravelMode::Bike {
                    (bike_metric, bike_edge_s)
                } else {
                    (walk_metric, walk_edge_s)
                };
                let (_, w_edges) = with_cch_scratch(num_nodes, |scratch| {
                    walk_cch.query_path(metric, edge_s, on, dn, scratch)
                })?;
                if w_edges.is_empty() {
                    return None;
                }
                let mut cur_t = departure_s[ti] as f32;
                let mut edges = Vec::with_capacity(w_edges.len());
                for e in w_edges {
                    let dt = edge_s[e.as_usize()].max(0.5);
                    edges.push((e, cur_t, cur_t + dt));
                    cur_t += dt;
                }
                Some(SampledTrajectory {
                    trip_index: ti as u32,
                    mode: mode as u8,
                    edges,
                })
            })
            .collect();
        sampled_trajectories.extend(active_trajs);
    }

    let transit_trajectories = build_scheduled_transit_trajectories(world, final_raptor.as_ref());

    // 7. Compute comprehensive multi-modal KPIs
    let mut car_trips = 0u32;
    let mut walk_trips = 0u32;
    let mut bike_trips = 0u32;
    let mut transit_trips = 0u32;
    let mut unreachable_trips = 0u32;
    let mut all_times_s: Vec<f32> = Vec::with_capacity(num_trips);
    let mut car_time_sum_s = 0.0f64;
    let mut car_ff_sum_s = 0.0f64;
    let mut car_dist_sum_m = 0.0f64;
    let mut completed_transit = 0u32;
    let mut transit_time_sum_s = 0.0f64;
    let mut transit_transfers_sum = 0u64;
    let mut hourly_departures = vec![0u32; 24];
    let mut hourly_dist_m = vec![0.0f64; 24];
    let mut hourly_time_s = vec![0.0f64; 24];

    let mut trip_mode = vec![255u8; num_trips];
    let mut trip_duration_s = vec![0.0f32; num_trips];

    let mut completed = vec![false; num_trips];
    let mut deferred = 0u32;
    let mut deferred_transit = 0u32;
    let mut active = 0u32;
    let mut car_slot = 0usize;
    for (ti, plan) in plans.iter().enumerate() {
        if !plan.reachable {
            unreachable_trips += 1;
            continue;
        }
        let dep_s = departure_s[ti];
        let h = ((dep_s / 3600) as usize).min(23);
        if dep_s < 86400 {
            hourly_departures[h] = hourly_departures[h].saturating_add(scale);
        } else {
            deferred += 1;
        }
        completed[ti] = true;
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
                    if dep_s as f64 + door_s as f64 >= SECONDS_PER_DAY as f64 {
                        active += 1;
                        completed[ti] = false;
                        trip_duration_s[ti] = SECONDS_PER_DAY.saturating_sub(dep_s) as f32;
                    } else {
                        trip_duration_s[ti] = door_s;
                        all_times_s.push(door_s);
                    }
                    car_time_sum_s += realized_s as f64;
                    car_ff_sum_s += ff_s;
                    car_dist_sum_m += dist_m;
                    hourly_dist_m[h] += dist_m;
                    hourly_time_s[h] += realized_s as f64;
                } else {
                    completed[ti] = false;
                    if dep_s < SECONDS_PER_DAY {
                        active += 1;
                    }
                    // Right-censored. The arrival time is unknown.
                    trip_duration_s[ti] = 86_400u32.saturating_sub(dep_s) as f32;
                }
            }
            TravelMode::Walk => {
                walk_trips += 1;
                if dep_s as f64 + plan.walk_time_s as f64 >= SECONDS_PER_DAY as f64 {
                    completed[ti] = false;
                    if dep_s < SECONDS_PER_DAY {
                        active += 1;
                    }
                    trip_duration_s[ti] = SECONDS_PER_DAY.saturating_sub(dep_s) as f32;
                    continue;
                }
                trip_duration_s[ti] = plan.walk_time_s;
                all_times_s.push(plan.walk_time_s);
            }
            TravelMode::Bike => {
                bike_trips += 1;
                if dep_s as f64 + plan.bike_time_s as f64 >= SECONDS_PER_DAY as f64 {
                    completed[ti] = false;
                    if dep_s < SECONDS_PER_DAY {
                        active += 1;
                    }
                    trip_duration_s[ti] = SECONDS_PER_DAY.saturating_sub(dep_s) as f32;
                    continue;
                }
                trip_duration_s[ti] = plan.bike_time_s;
                all_times_s.push(plan.bike_time_s);
            }
            TravelMode::Transit => {
                transit_trips += 1;
                if dep_s >= SECONDS_PER_DAY {
                    deferred_transit += 1;
                }
                if dep_s as f64 + plan.transit_clock_s as f64 >= SECONDS_PER_DAY as f64 {
                    completed[ti] = false;
                    if dep_s < SECONDS_PER_DAY {
                        active += 1;
                    }
                    trip_duration_s[ti] = SECONDS_PER_DAY.saturating_sub(dep_s) as f32;
                    continue;
                }
                trip_duration_s[ti] = plan.transit_clock_s;
                all_times_s.push(plan.transit_clock_s);
                completed_transit += 1;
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
        let idx90 = percentile_idx(len, 0.90);
        let (_, p90_val, _) = all_times_s.select_nth_unstable_by(idx90, |a, b| a.total_cmp(b));
        let p90 = *p90_val / 60.0;
        let idx50 = percentile_idx(len, 0.50).min(idx90);
        let (_, p50_val, _) =
            all_times_s[..=idx90].select_nth_unstable_by(idx50, |a, b| a.total_cmp(b));
        let p50 = *p50_val / 60.0;
        (p50, p90)
    };

    let reachable_total = (car_trips + walk_trips + bike_trips + transit_trips).max(1) as f32;
    let avg_car_time_min = if q_res.completed_count > 0 {
        (car_time_sum_s / (q_res.completed_count as f64) / 60.0) as f32
    } else {
        0.0
    };
    let avg_transit_time_min = if completed_transit > 0 {
        (transit_time_sum_s / (completed_transit as f64) / 60.0) as f32
    } else {
        0.0
    };
    let avg_transit_transfers = if completed_transit > 0 {
        (transit_transfers_sum as f32) / (completed_transit as f32)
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
        bike_trips: bike_trips.saturating_mul(scale),
        transit_trips: transit_trips.saturating_mul(scale),
        point_queues: config.point_queues,
        completed_car_trips: completed
            .iter()
            .zip(&trip_mode)
            .filter(|(done, mode)| **done && **mode == TravelMode::Car as u8)
            .count() as u32
            * scale,
        active_at_midnight: active.saturating_mul(scale),
        deferred_trips: deferred.saturating_mul(scale),
        deferred_transit_trips: deferred_transit.saturating_mul(scale),
        unreachable_trips: unreachable_trips.saturating_mul(scale),
        gridlock_releases: q_res.gridlock_releases,
        car_share_pct: (car_trips as f32 / reachable_total) * 100.0,
        walk_share_pct: (walk_trips as f32 / reachable_total) * 100.0,
        bike_share_pct: (bike_trips as f32 / reachable_total) * 100.0,
        transit_share_pct: (transit_trips as f32 / reachable_total) * 100.0,
        avg_travel_time_min,
        p50_travel_time_min,
        p90_travel_time_min,
        avg_car_time_min,
        avg_transit_time_min,
        avg_car_speed_kmh,
        total_vkt_km: (q_res.total_vkt_m * (scale as f64)
            / (super::road_queues::DEFAULT_CAR_OCCUPANCY as f64))
            / 1000.0,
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
        period_road_tt: link_period_tt,
        edge_congestion_x1000,
        sampled_trajectories,
        transit_trajectories,
        xray: SimXRayIndex {
            car_trip_indices: car_batch.trip_indices,
            car_path_ranges: car_batch.path_ranges,
            car_path_edges: car_batch.path_edges,
            trip_mode,
            trip_duration_s,
            completed,
            departure_s,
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
        let mut departures: Vec<_> = route.timetable.iter().map(|run| run[0][1]).collect();
        let mut t = 0u32;
        while route.timetable.is_empty() && t < 86_400 {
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
            let run_s = if let Some(run) = route.timetable.get(idx) {
                run.last().unwrap()[0].saturating_sub(dep_t) as f32
            } else {
                route.cum_time_by_period[p]
                    .last()
                    .copied()
                    .unwrap_or(600.)
                    .max(30.)
            };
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
