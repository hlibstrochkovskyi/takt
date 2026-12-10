use crate::common::{
    car_generalized_cost_min, mnl_choose_3mode, routing_period, transit_generalized_cost_min,
    walk_generalized_cost_min, LineRidershipSummary, SimConfig, SimMetrics, TravelMode,
    NUM_ROUTING_PERIODS, NUM_TIME_BINS,
};
use crate::error::SimError;
use crate::meso::road_queues::{
    run_spatial_fifo_queues_with_workspace, QueueRunResult, QueueWorkspace, RoutedCarBatch,
    SampledTrajectory,
};
use crate::raptor::{RaptorNetwork, TransitJourney, TransitLeg};
use crate::routing::{CarCch, CchMetric, CchScratch, SearchScratch, WalkRouter};
use core_types::{CityWorld, EdgeId, MetersXY, NodeId, StageTiming};
use demand_gen::{DemandModel, SplitMix64};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;
use transit_model::TransitNetwork;

thread_local! {
    static THREAD_SCRATCH: RefCell<SearchScratch> = RefCell::new(SearchScratch::new(0));
    static THREAD_CCH_SCRATCH: RefCell<CchScratch> = RefCell::new(CchScratch::new(0));
}

#[inline]
fn with_thread_scratch<R, F: FnOnce(&mut SearchScratch) -> R>(num_nodes: usize, f: F) -> R {
    THREAD_SCRATCH.with(|cell| {
        let mut scratch = cell.borrow_mut();
        scratch.ensure_size(num_nodes);
        f(&mut scratch)
    })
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

/// Runs a 24-hour car+walk equilibrium simulation (no public transit overlay).
pub fn run_meso_simulation(
    world: &CityWorld,
    demand: &DemandModel,
    config: &SimConfig,
    cancel: Option<&AtomicBool>,
    progress: Option<SimProgressSink>,
) -> Result<SimOutput, SimError> {
    run_meso_simulation_with_transit(world, demand, None, config, cancel, progress)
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

    // 1. Precompute free-flow edge travel times, Car CCH hierarchy, and Walk CSR graph in parallel ONCE!
    let t_setup = Instant::now();
    emit(0, 0.04, "Precomputing free-flow times and CCH hierarchy".into());
    let free_flow_s: Vec<f32> = (0..num_edges)
        .map(|e| graph.free_flow_time_s(EdgeId::new(e as u32)).max(0.5))
        .collect();

    let ((car_cch, free_flow_metric), walk_router) = rayon::join(
        || {
            let cch = CarCch::build(graph);
            let m = cch.customize(&free_flow_s);
            (cch, m)
        },
        || WalkRouter::build(graph, config.walk_speed_mps, config.max_walk_dist_m),
    );
    timings.push(StageTiming {
        stage: "router_alt_setup".into(),
        duration_ms: t_setup.elapsed().as_secs_f64() * 1000.0,
    });

    let mut period_tt: Vec<Vec<f32>> = vec![free_flow_s.clone(); NUM_ROUTING_PERIODS];

    let visual_stride = if config.max_visual_trips == 0 || num_trips <= config.max_visual_trips {
        1usize
    } else {
        (num_trips / config.max_visual_trips).max(1)
    };

    // Precompute exact walk times AND sampled visual walk paths in ONE flat-sorted Batched One-to-Many pass!
    let t_walk = Instant::now();
    emit(0, 0.10, "Computing walk catchments".into());
    let (walk_times, mut sampled_walk_paths): (
        Vec<Option<f32>>,
        Vec<Option<Vec<(EdgeId, f32)>>>,
    ) = {
        let mut walk_entries: Vec<(u32, u32, u32, bool)> = Vec::with_capacity(num_trips / 2);
        for ti in 0..num_trips {
            let on = demand.trips.origin_node[ti];
            let dn = demand.trips.dest_node[ti];
            let straight = graph.node_xy[on.as_usize()].distance_to(graph.node_xy[dn.as_usize()]);
            if straight <= config.max_walk_dist_m {
                let want_vis = config.max_visual_trips > 0 && ti % visual_stride == 0;
                walk_entries.push((on.0, ti as u32, dn.0, want_vis));
            }
        }
        walk_entries.par_sort_unstable_by_key(|e| (e.0, e.1));

        let mut spans: Vec<(usize, usize)> = Vec::new();
        let mut i = 0usize;
        while i < walk_entries.len() {
            let orig = walk_entries[i].0;
            let mut j = i + 1;
            while j < walk_entries.len() && walk_entries[j].0 == orig {
                j += 1;
            }
            spans.push((i, j));
            i = j;
        }

        let results: Vec<Vec<(usize, Option<f32>, Option<Vec<(EdgeId, f32)>>)>> = spans
            .par_iter()
            .map(|&(s0, s1)| {
                let slice = &walk_entries[s0..s1];
                let orig = NodeId::new(slice[0].0);
                if slice.len() == 1 {
                    let (_, ti_u32, dn_raw, want_vis) = slice[0];
                    let dn = NodeId::new(dn_raw);
                    let (t_opt, p_opt) = with_thread_scratch(num_nodes, |scratch| {
                        match walk_router.route(graph, orig, dn, scratch) {
                            Some((t, edges)) => {
                                let p = if want_vis && !edges.is_empty() {
                                    Some(
                                        edges
                                            .into_iter()
                                            .map(|e| {
                                                let dt = crate::routing::walk_edge_time_s(
                                                    graph,
                                                    e.as_usize(),
                                                    config.walk_speed_mps,
                                                )
                                                .max(1.0);
                                                (e, dt)
                                            })
                                            .collect(),
                                    )
                                } else {
                                    None
                                };
                                (Some(t), p)
                            }
                            None => (None, None),
                        }
                    });
                    return vec![(ti_u32 as usize, t_opt, p_opt)];
                }
                let targets: Vec<NodeId> = slice.iter().map(|e| NodeId::new(e.2)).collect();
                let want_path: Vec<bool> = slice.iter().map(|e| e.3).collect();
                let mut times = Vec::with_capacity(targets.len());
                let mut paths = Vec::with_capacity(targets.len());
                with_thread_scratch(num_nodes, |scratch| {
                    walk_router.batch_origin_times_and_sampled_paths(
                        graph,
                        orig,
                        &targets,
                        &want_path,
                        scratch,
                        &mut times,
                        &mut paths,
                    );
                });
                slice
                    .iter()
                    .zip(times.into_iter().zip(paths.into_iter()))
                    .map(|(&(_, ti_u32, _, _), (t_opt, p_opt))| (ti_u32 as usize, t_opt, p_opt))
                    .collect()
            })
            .collect();
        let mut out_t = vec![None; num_trips];
        let mut out_p = vec![None; num_trips];
        for chunk in results {
            for (ti, t_opt, p_opt) in chunk {
                out_t[ti] = t_opt;
                if p_opt.is_some() {
                    out_p[ti] = p_opt;
                }
            }
        }
        (out_t, out_p)
    };
    timings.push(StageTiming {
        stage: "walk_routing".into(),
        duration_ms: t_walk.elapsed().as_secs_f64() * 1000.0,
    });

    if is_cancelled() {
        return Err(SimError::Cancelled);
    }

    // Precompute primary trip per agent_id for tour-level mode consistency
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
    let mut route_dedup: HashMap<(usize, usize), (u32, u32)> = HashMap::with_capacity(16384);
    // Self-Regulated Averaging (Liu, He & He 2009) equilibrium step accumulator
    let mut sra_beta = 1.0f32;
    let mut prev_rel_delta = f32::INFINITY;
    let scale = demand.trips.agent_scale.max(1) as u32;

    for iter in 0..config.equilibrium_iters {
        if is_cancelled() {
            return Err(SimError::Cancelled);
        }
        let is_last = iter + 1 == config.equilibrium_iters;
        let replan_prob = if iter == 0 {
            1.0f32
        } else {
            (1.0 / ((iter + 1) as f32)).max(0.14)
        };
        let base_frac = 0.14 + 0.80 * (iter as f32 / config.equilibrium_iters as f32);

        // Pre-draw deterministic per-agent replanning flags BEFORE RAPTOR so later MSA iterations
        // skip evaluating non-replanning trips and untouched buckets (3–5x faster RAPTOR!).
        let agent_replan: Vec<bool> = (0..=max_agent_id)
            .map(|aid| {
                if primary_trip_of_agent[aid] == u32::MAX {
                    return false;
                }
                if iter == 0 {
                    return true;
                }
                let mut rng = SplitMix64::derived(
                    config.seed,
                    aid as u64,
                    0x51A0_0000u64 ^ (iter as u64),
                );
                rng.next_f32() <= replan_prob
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
        let congested_metrics: Option<Vec<CchMetric>> = if iter == 0 {
            None
        } else {
            Some(
                (0..NUM_ROUTING_PERIODS)
                    .into_par_iter()
                    .map(|p| car_cch.customize(&period_tt_ref[p]))
                    .collect(),
            )
        };
        let metric_for_period = |p: usize| -> &CchMetric {
            match congested_metrics.as_ref() {
                Some(ms) => &ms[p],
                None => &free_flow_metric,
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

        // Choose tour mode per replanning agent (zero path unpacking for Walk/Transit agents!)
        let tour_mode: Vec<Option<TravelMode>> = (0..=max_agent_id)
            .into_par_iter()
            .map(|aid| {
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
                let car_cost = primary_keys
                    .binary_search(&key)
                    .ok()
                    .and_then(|idx| primary_dists[idx])
                    .map(|car_s| car_generalized_cost_min(car_s, config));

                let walk_cost = walk_times[ti].map(|ws| walk_generalized_cost_min(ws, config));

                let transit_cost = transit_opts_ref
                    .get(ti)
                    .and_then(|o| o.as_ref())
                    .map(|j| transit_generalized_cost_min(j.total_generalized_s, config));

                let mut mode_rng = SplitMix64::derived(
                    config.seed,
                    aid as u64,
                    0xABCD_0000u64 ^ (iter as u64),
                );
                mnl_choose_3mode(
                    car_cost,
                    walk_cost,
                    transit_cost,
                    config.mnl_theta_per_min,
                    mode_rng.next_f32(),
                )
            })
            .collect();

        // Phase B: Deduplicate & unpack car routes ONLY for trips belonging to Car tours!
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

        let car_routes: Vec<Option<Arc<[EdgeId]>>> = car_keys
            .par_iter()
            .map(|&(p, on_raw, dn_raw)| {
                let pi = p as usize;
                with_cch_scratch(num_nodes, |scratch| {
                    car_cch
                        .query_path(
                            metric_for_period(pi),
                            &period_tt_ref[pi],
                            core_types::NodeId::new(on_raw),
                            core_types::NodeId::new(dn_raw),
                            scratch,
                        )
                        .map(|(_, edges)| Arc::<[EdgeId]>::from(edges))
                })
            })
            .collect();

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
                    };
                    return;
                }
                if let Some(ws) = walk_times[ti] {
                    *plan = TripPlan {
                        mode: TravelMode::Walk,
                        reachable: true,
                        walk_time_s: ws,
                        transit_clock_s: f32::INFINITY,
                        transit_transfers: 0,
                        transit_legs: Vec::new(),
                        car_edges: Arc::clone(&empty_edges),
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
                };
                return;
            }

            // Preserve tour-level mode consistency: a Walk tour NEVER spawns a car mid-tour!
            if chosen == TravelMode::Walk {
                if let Some(ws) = walk_times[ti] {
                    *plan = TripPlan {
                        mode: TravelMode::Walk,
                        reachable: true,
                        walk_time_s: ws,
                        transit_clock_s: f32::INFINITY,
                        transit_transfers: 0,
                        transit_legs: Vec::new(),
                        car_edges: Arc::clone(&empty_edges),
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
                };
                return;
            }

            // Car tour: look up zero-copy precomputed route from `car_routes`
            let key = (period, on.0, dn.0);
            let car_edges_opt = car_keys
                .binary_search(&key)
                .ok()
                .and_then(|idx| car_routes[idx].as_ref().map(Arc::clone));

            if let Some(car_edges) = car_edges_opt {
                *plan = TripPlan {
                    mode: TravelMode::Car,
                    reachable: true,
                    walk_time_s: f32::INFINITY,
                    transit_clock_s: f32::INFINITY,
                    transit_transfers: 0,
                    transit_legs: Vec::new(),
                    car_edges,
                };
                return;
            }

            if let Some(ws) = walk_times[ti] {
                *plan = TripPlan {
                    mode: TravelMode::Walk,
                    reachable: true,
                    walk_time_s: ws,
                    transit_clock_s: f32::INFINITY,
                    transit_transfers: 0,
                    transit_legs: Vec::new(),
                    car_edges: Arc::clone(&empty_edges),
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
                let p = routing_period(demand.trips.departure_s[ti]);
                for leg in &plan.transit_legs {
                    let ri = leg.route_idx as usize;
                    if ri >= num_routes {
                        continue;
                    }
                    if let Some(&line_idx) = line_id_to_idx.get(&rn.routes[ri].line_id.0) {
                        line_boardings[line_idx] = line_boardings[line_idx].saturating_add(scale);
                    }
                    let b = leg.board_pos as usize;
                    let a = (leg.alight_pos as usize).min(seg_pax[ri][p].len());
                    if b < board_pax[ri][p].len() {
                        board_pax[ri][p][b] = board_pax[ri][p][b].saturating_add(scale);
                    }
                    for s in b..a {
                        seg_pax[ri][p][s] = seg_pax[ri][p][s].saturating_add(scale);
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
                "Iter {}/{}: stepping 24h FIFO queues ({} car trips)",
                iter + 1,
                config.equilibrium_iters,
                car_batch.trip_indices.len()
            ),
        );

        let q_res = run_spatial_fifo_queues_with_workspace(
            graph,
            &free_flow_s,
            &car_batch,
            demand.trips.agent_scale,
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

    if total_raptor_ms > 0.0 {
        timings.push(StageTiming {
            stage: "sim_raptor_transit".into(),
            duration_ms: total_raptor_ms,
        });
    }
    timings.push(StageTiming {
        stage: "sim_alt_routing".into(),
        duration_ms: total_routing_ms,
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

    // 6. Visual trajectories: cars + pre-extracted sampled pedestrians (zero extra Dijkstra!) + transit!
    let mut sampled_trajectories = q_res.sampled_trajectories;
    let remaining_budget = config
        .max_visual_trips
        .saturating_sub(sampled_trajectories.len());
    if remaining_budget > 0 {
        let mut added = 0usize;
        for (ti, plan) in plans.iter().enumerate() {
            if added >= remaining_budget {
                break;
            }
            if plan.reachable && plan.mode == TravelMode::Walk {
                if let Some(wpath) = sampled_walk_paths[ti].take() {
                    let mut cur_t = demand.trips.departure_s[ti] as f32;
                    let mut edges = Vec::with_capacity(wpath.len());
                    for (e, dt) in wpath {
                        edges.push((e, cur_t, cur_t + dt));
                        cur_t += dt;
                    }
                    sampled_trajectories.push(SampledTrajectory {
                        trip_index: ti as u32,
                        mode: TravelMode::Walk as u8,
                        edges,
                    });
                    added += 1;
                }
            }
        }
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

    let mut route_len_cache: HashMap<(usize, usize), (f64, f64)> = HashMap::with_capacity(8192);
    let mut car_slot = 0usize;
    for (ti, plan) in plans.iter().enumerate() {
        let dep_s = demand.trips.departure_s[ti];
        let h = ((dep_s / 3600) as usize).min(23);
        hourly_departures[h] = hourly_departures[h].saturating_add(scale);

        if !plan.reachable {
            unreachable_trips += 1;
            continue;
        }
        match plan.mode {
            TravelMode::Car => {
                car_trips += 1;
                let arr = q_res.arrival_s[car_slot];
                car_slot += 1;
                if arr != u32::MAX && arr >= dep_s {
                    let realized_s = (arr - dep_s).max(1) as f32;
                    let key = (plan.car_edges.as_ptr() as usize, plan.car_edges.len());
                    let (dist_m, ff_s) = *route_len_cache.entry(key).or_insert_with(|| {
                        let mut d = 0.0f64;
                        let mut f = 0.0f64;
                        for &e in plan.car_edges.iter() {
                            let ei = e.as_usize();
                            d += graph.edge_length_m[ei] as f64;
                            f += free_flow_s[ei] as f64;
                        }
                        (d, f)
                    });
                    // Apples-to-apples door-to-door trip time (driving + parking/access overhead),
                    // while `car_time_sum_s` and `hourly_time_s` track pure on-road driving speed.
                    all_times_s.push(realized_s + config.car_parking_overhead_s);
                    car_time_sum_s += realized_s as f64;
                    car_ff_sum_s += ff_s;
                    car_dist_sum_m += dist_m;
                    hourly_dist_m[h] += dist_m;
                    hourly_time_s[h] += realized_s as f64;
                }
            }
            TravelMode::Walk => {
                walk_trips += 1;
                all_times_s.push(plan.walk_time_s);
            }
            TravelMode::Transit => {
                transit_trips += 1;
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
