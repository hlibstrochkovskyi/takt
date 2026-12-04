use crate::common::{
    car_generalized_cost_min, mnl_walk_probability, routing_period, walk_generalized_cost_min,
    SimConfig, SimMetrics, TravelMode, BIN_SECONDS, NUM_ROUTING_PERIODS, NUM_TIME_BINS,
};
use crate::error::SimError;
use crate::meso::road_queues::{
    run_spatial_fifo_queues, QueueRunResult, RoutedCarBatch, SampledTrajectory,
};
use crate::routing::{walk_edge_time_s, CarAltRouter, SearchScratch, WalkRouter};
use core_types::{CityWorld, EdgeId, StageTiming};
use demand_gen::{DemandModel, SplitMix64};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;

thread_local! {
    static THREAD_SCRATCH: RefCell<SearchScratch> = RefCell::new(SearchScratch::new(0));
}

#[inline]
fn with_thread_scratch<R, F: FnOnce(&mut SearchScratch) -> R>(num_nodes: usize, f: F) -> R {
    THREAD_SCRATCH.with(|cell| {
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

/// Immutable result of a completed 24-hour mesoscopic simulation run.
#[derive(Debug)]
pub struct SimOutput {
    pub config: SimConfig,
    pub metrics: SimMetrics,
    /// Per-edge, per-15-min-bin congestion ratio in `0..=1000` (`0` = free flow, `1000` = gridlock).
    /// Flat layout: `edge_id * NUM_TIME_BINS + bin`.
    pub edge_congestion_x1000: Vec<u16>,
    /// Visually sampled trajectories (cars + pedestrians) ready for GPU `TripsLayer` export.
    pub sampled_trajectories: Vec<SampledTrajectory>,
    pub timings: Vec<StageTiming>,
}

#[derive(Debug, Clone)]
struct TripPlan {
    mode: TravelMode,
    reachable: bool,
    walk_time_s: f32,
    car_edges: Vec<EdgeId>,
    walk_edges: Vec<EdgeId>,
}

/// Runs the full multi-period equilibrium mesoscopic traffic simulation on an immutable
/// `CityWorld` + `DemandModel`.
pub fn run_meso_simulation(
    world: &CityWorld,
    demand: &DemandModel,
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
    let mut timings = Vec::new();

    // 1. Precompute free-flow edge travel times & ALT landmarks ONCE
    let t_setup = Instant::now();
    emit(0, 0.04, "Precomputing free-flow times and ALT landmarks".into());
    let free_flow_s: Vec<f32> = (0..num_edges)
        .map(|e| graph.free_flow_time_s(EdgeId::new(e as u32)).max(0.5))
        .collect();

    let car_router = CarAltRouter::build(graph, &free_flow_s);
    let walk_router = WalkRouter::new(config.walk_speed_mps, config.max_walk_dist_m);
    timings.push(StageTiming {
        stage: "router_alt_setup".into(),
        duration_ms: t_setup.elapsed().as_secs_f64() * 1000.0,
    });

    // 6-period time-dependent edge weights (initialized to free-flow)
    let mut period_tt: Vec<Vec<f32>> = vec![free_flow_s.clone(); NUM_ROUTING_PERIODS];

    // Precompute walk routes ONCE (pedestrian walk times don't depend on car traffic!)
    let t_walk = Instant::now();
    emit(0, 0.12, "Computing walk catchments".into());
    let walk_options: Vec<Option<(f32, Vec<EdgeId>)>> = (0..num_trips)
        .into_par_iter()
        .map(|ti| {
            let on = demand.trips.origin_node[ti];
            let dn = demand.trips.dest_node[ti];
            let straight = graph.node_xy[on.as_usize()].distance_to(graph.node_xy[dn.as_usize()]);
            if straight > config.max_walk_dist_m {
                return None;
            }
            with_thread_scratch(num_nodes, |scratch| walk_router.route(graph, on, dn, scratch))
        })
        .collect();
    timings.push(StageTiming {
        stage: "walk_routing".into(),
        duration_ms: t_walk.elapsed().as_secs_f64() * 1000.0,
    });

    if is_cancelled() {
        return Err(SimError::Cancelled);
    }

    // Current plan per trip (updated incrementally via decaying replanning fraction)
    let mut plans: Vec<TripPlan> = vec![
        TripPlan {
            mode: TravelMode::Car,
            reachable: false,
            walk_time_s: f32::INFINITY,
            car_edges: Vec::new(),
            walk_edges: Vec::new(),
        };
        num_trips
    ];

    let mut total_routing_ms = 0.0f64;
    let mut total_queues_ms = 0.0f64;
    let mut iteration_deltas = Vec::with_capacity(config.equilibrium_iters as usize);
    let mut final_queue_res: Option<QueueRunResult> = None;

    // Deterministically choose which trips are sampled for GPU visualization
    let visual_stride = if config.max_visual_trips == 0 || num_trips <= config.max_visual_trips {
        1usize
    } else {
        num_trips / config.max_visual_trips
    };

    for iter in 0..config.equilibrium_iters {
        if is_cancelled() {
            return Err(SimError::Cancelled);
        }
        let is_last = iter + 1 == config.equilibrium_iters;
        let replan_prob = if iter == 0 {
            1.0f32
        } else {
            (1.0 / ((iter + 1) as f32)).max(0.12)
        };

        let base_frac = 0.15 + 0.80 * (iter as f32 / config.equilibrium_iters as f32);
        emit(
            iter + 1,
            base_frac,
            format!(
                "Equilibrium iter {}/{}: multi-period ALT routing",
                iter + 1,
                config.equilibrium_iters
            ),
        );

        // 2. Tour-level Car/Walk mode consistency: evaluate tour mode per agent using the agent's
        // first/primary trip so no agent walks to work and teleports a car for the return leg!
        let t_r = Instant::now();
        let period_tt_ref = &period_tt;

        // Precompute primary trip index for every unique agent_id (trips are already grouped by agent)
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

        // Decide tour-level mode preference per agent for the replanning cohort
        let tour_prefers_walk: Vec<Option<bool>> = (0..=max_agent_id)
            .into_par_iter()
            .map(|aid| {
                let primary_ti = primary_trip_of_agent[aid];
                if primary_ti == u32::MAX {
                    return None;
                }
                let mut rng = SplitMix64::derived(
                    config.seed,
                    aid as u64,
                    0x51A0_0000u64 ^ (iter as u64),
                );
                if iter > 0 && rng.next_f32() > replan_prob {
                    return None;
                }
                let ti = primary_ti as usize;
                let on = demand.trips.origin_node[ti];
                let dn = demand.trips.dest_node[ti];
                let period = routing_period(demand.trips.departure_s[ti]);
                let car_opt = with_thread_scratch(num_nodes, |scratch| {
                    car_router.route(graph, &period_tt_ref[period], on, dn, scratch)
                });
                let walk_opt = walk_options[ti].as_ref();
                match (car_opt, walk_opt) {
                    (Some((car_s, _)), Some((walk_s, _))) => {
                        let c_car = car_generalized_cost_min(car_s, config);
                        let c_walk = walk_generalized_cost_min(*walk_s, config);
                        let p_walk = mnl_walk_probability(c_car, c_walk, config.mnl_theta_per_min);
                        let mut mode_rng = SplitMix64::derived(
                            config.seed,
                            aid as u64,
                            0xABCD_0000u64 ^ (iter as u64),
                        );
                        Some(mode_rng.next_f32() < p_walk)
                    }
                    (Some(_), None) => Some(false),
                    (None, Some(_)) => Some(true),
                    (None, None) => Some(false),
                }
            })
            .collect();

        let updated: Vec<Option<TripPlan>> = (0..num_trips)
            .into_par_iter()
            .map(|ti| {
                let aid = demand.trips.agent_id[ti].as_usize();
                let prefers_walk = tour_prefers_walk[aid]?;

                let on = demand.trips.origin_node[ti];
                let dn = demand.trips.dest_node[ti];
                let dep = demand.trips.departure_s[ti];
                let period = routing_period(dep);

                if prefers_walk {
                    if let Some((walk_s, walk_edges)) = walk_options[ti].as_ref() {
                        return Some(TripPlan {
                            mode: TravelMode::Walk,
                            reachable: true,
                            walk_time_s: *walk_s,
                            car_edges: Vec::new(),
                            walk_edges: walk_edges.clone(),
                        });
                    }
                }

                if let Some((_, car_edges)) = with_thread_scratch(num_nodes, |scratch| {
                    car_router.route(graph, &period_tt_ref[period], on, dn, scratch)
                }) {
                    return Some(TripPlan {
                        mode: TravelMode::Car,
                        reachable: true,
                        walk_time_s: f32::INFINITY,
                        car_edges,
                        walk_edges: Vec::new(),
                    });
                }
                if let Some((walk_s, walk_edges)) = walk_options[ti].as_ref() {
                    return Some(TripPlan {
                        mode: TravelMode::Walk,
                        reachable: true,
                        walk_time_s: *walk_s,
                        car_edges: Vec::new(),
                        walk_edges: walk_edges.clone(),
                    });
                }
                Some(TripPlan {
                    mode: TravelMode::Car,
                    reachable: false,
                    walk_time_s: f32::INFINITY,
                    car_edges: Vec::new(),
                    walk_edges: Vec::new(),
                })
            })
            .collect();

        for (ti, maybe_plan) in updated.into_iter().enumerate() {
            if let Some(p) = maybe_plan {
                plans[ti] = p;
            }
        }
        total_routing_ms += t_r.elapsed().as_secs_f64() * 1000.0;

        if is_cancelled() {
            return Err(SimError::Cancelled);
        }

        // 3. Pack active CAR trips into flat RoutedCarBatch (O(N) visual sampling counter)
        let t_q = Instant::now();
        let mut car_trip_indices = Vec::new();
        let mut car_dep_s = Vec::new();
        let mut path_offsets = Vec::new();
        let mut path_edges = Vec::new();
        let mut record_visual = Vec::new();
        let mut recorded_visual_count = 0usize;

        for (ti, plan) in plans.iter().enumerate() {
            if !plan.reachable || plan.mode != TravelMode::Car {
                continue;
            }
            car_trip_indices.push(ti as u32);
            car_dep_s.push(demand.trips.departure_s[ti]);
            let p_off = u32::try_from(path_edges.len())
                .map_err(|_| SimError::Invariant("packed path_edges exceeds u32 capacity".into()))?;
            path_offsets.push(p_off);
            path_edges.extend_from_slice(&plan.car_edges);
            let rec = is_last
                && (ti % visual_stride == 0)
                && recorded_visual_count < config.max_visual_trips;
            if rec {
                recorded_visual_count += 1;
            }
            record_visual.push(rec);
        }
        let final_off = u32::try_from(path_edges.len())
            .map_err(|_| SimError::Invariant("packed path_edges exceeds u32 capacity".into()))?;
        path_offsets.push(final_off);

        let batch = RoutedCarBatch {
            trip_indices: car_trip_indices,
            departure_s: car_dep_s,
            path_offsets,
            path_edges,
            record_visual,
        };

        emit(
            iter + 1,
            base_frac + 0.40 / (config.equilibrium_iters as f32),
            format!(
                "Equilibrium iter {}/{}: stepping 24h FIFO queues ({} car trips)",
                iter + 1,
                config.equilibrium_iters,
                batch.trip_indices.len()
            ),
        );

        let q_res = run_spatial_fifo_queues(
            graph,
            &free_flow_s,
            &batch,
            demand.trips.agent_scale,
            config.stuck_time_s,
            is_last,
        )?;
        total_queues_ms += t_q.elapsed().as_secs_f64() * 1000.0;

        // 4. MSA travel-time update per (period, edge)
        let alpha = 1.0 / ((iter + 1) as f32);
        let mut period_sum = vec![vec![0.0f32; num_edges]; NUM_ROUTING_PERIODS];
        let mut period_cnt = vec![vec![0u32; num_edges]; NUM_ROUTING_PERIODS];

        for e in 0..num_edges {
            let base = e * NUM_TIME_BINS;
            for bin in 0..NUM_TIME_BINS {
                let cnt = q_res.edge_bin_count[base + bin];
                if cnt > 0 {
                    let p = routing_period((bin as u32) * BIN_SECONDS);
                    period_sum[p][e] += q_res.edge_bin_tt_sum[base + bin];
                    period_cnt[p][e] += cnt;
                }
            }
        }

        let mut delta_num = 0.0f64;
        let mut delta_den = 0.0f64;
        for p in 0..NUM_ROUTING_PERIODS {
            for e in 0..num_edges {
                let ff = free_flow_s[e];
                let measured = if period_cnt[p][e] > 0 {
                    (period_sum[p][e] / (period_cnt[p][e] as f32)).clamp(ff, ff * 12.0)
                } else {
                    ff
                };
                let prev = period_tt[p][e];
                let next = ((1.0 - alpha) * prev + alpha * measured).max(ff);
                period_tt[p][e] = next;
                delta_num += (next - prev).abs() as f64;
                delta_den += prev as f64;
            }
        }
        let rel_delta = if delta_den > 0.0 {
            (delta_num / delta_den) as f32
        } else {
            0.0
        };
        iteration_deltas.push(rel_delta);

        if is_last {
            final_queue_res = Some(q_res);
        }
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

    // 5. Compute per-edge 15-min congestion ratio (0..=1000)
    let mut edge_congestion_x1000 = vec![0u16; num_edges * NUM_TIME_BINS];
    for e in 0..num_edges {
        let ff = free_flow_s[e].max(0.5);
        let base = e * NUM_TIME_BINS;
        for bin in 0..NUM_TIME_BINS {
            let cnt = q_res.edge_bin_count[base + bin];
            if cnt > 0 {
                let avg_tt = q_res.edge_bin_tt_sum[base + bin] / (cnt as f32);
                // ratio = 1 - (v / v_free) = 1 - (ff / avg_tt) in [0, 1]
                let slow_frac = (1.0 - (ff / avg_tt.max(ff))).clamp(0.0, 1.0);
                edge_congestion_x1000[base + bin] = (slow_frac * 1000.0).round() as u16;
            }
        }
    }

    // 6. Combine car + sampled pedestrian visual trajectories
    let mut sampled_trajectories = q_res.sampled_trajectories;
    let remaining_budget = config
        .max_visual_trips
        .saturating_sub(sampled_trajectories.len());
    if remaining_budget > 0 {
        let mut added_walk = 0usize;
        for (ti, plan) in plans.iter().enumerate() {
            if added_walk >= remaining_budget {
                break;
            }
            if !plan.reachable || plan.mode != TravelMode::Walk || plan.walk_edges.is_empty() {
                continue;
            }
            if ti % visual_stride != 0 {
                continue;
            }
            let mut cur_t = demand.trips.departure_s[ti] as f32;
            let mut edges = Vec::with_capacity(plan.walk_edges.len());
            for &e in &plan.walk_edges {
                let dt = walk_edge_time_s(graph, e.as_usize(), config.walk_speed_mps).max(1.0);
                edges.push((e, cur_t, cur_t + dt));
                cur_t += dt;
            }
            sampled_trajectories.push(SampledTrajectory {
                trip_index: ti as u32,
                mode: TravelMode::Walk as u8,
                edges,
            });
            added_walk += 1;
        }
    }

    // 7. Compute comprehensive KPI metrics
    let scale = demand.trips.agent_scale.max(1) as u32;
    let mut car_trips = 0u32;
    let mut walk_trips = 0u32;
    let mut unreachable_trips = 0u32;
    let mut all_times_s: Vec<f32> = Vec::with_capacity(num_trips);
    let mut car_time_sum_s = 0.0f64;
    let mut car_ff_sum_s = 0.0f64;
    let mut car_dist_sum_m = 0.0f64;
    let mut hourly_departures = vec![0u32; 24];
    let mut hourly_dist_m = vec![0.0f64; 24];
    let mut hourly_time_s = vec![0.0f64; 24];

    // Map car arrival times back to trip indices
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
                    let mut dist_m = 0.0f64;
                    let mut ff_s = 0.0f64;
                    for &e in &plan.car_edges {
                        let ei = e.as_usize();
                        dist_m += graph.edge_length_m[ei] as f64;
                        ff_s += free_flow_s[ei] as f64;
                    }
                    all_times_s.push(realized_s);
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
            TravelMode::Transit => {}
        }
    }

    all_times_s.sort_unstable_by(|a, b| a.total_cmp(b));
    let percentile = |p: f32| -> f32 {
        if all_times_s.is_empty() {
            return 0.0;
        }
        let idx = ((all_times_s.len() - 1) as f32 * p).round() as usize;
        all_times_s[idx.min(all_times_s.len() - 1)] / 60.0
    };
    let avg_travel_time_min = if all_times_s.is_empty() {
        0.0
    } else {
        (all_times_s.iter().map(|&x| x as f64).sum::<f64>() / (all_times_s.len() as f64) / 60.0)
            as f32
    };

    let reachable_total = (car_trips + walk_trips).max(1) as f32;
    let avg_car_time_min = if q_res.completed_count > 0 {
        (car_time_sum_s / (q_res.completed_count as f64) / 60.0) as f32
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
        transit_trips: 0,
        completed_car_trips: q_res.completed_count.saturating_mul(scale),
        active_at_midnight: q_res.active_at_midnight.saturating_mul(scale),
        unreachable_trips: unreachable_trips.saturating_mul(scale),
        gridlock_releases: q_res.gridlock_releases.saturating_mul(scale),
        car_share_pct: (car_trips as f32 / reachable_total) * 100.0,
        walk_share_pct: (walk_trips as f32 / reachable_total) * 100.0,
        transit_share_pct: 0.0,
        avg_travel_time_min,
        p50_travel_time_min: percentile(0.50),
        p90_travel_time_min: percentile(0.90),
        avg_car_time_min,
        avg_car_speed_kmh,
        total_vkt_km: (q_res.total_vkt_m * (scale as f64)) / 1000.0,
        congestion_index,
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
        "24-hour equilibrium simulation complete".into(),
    );

    Ok(SimOutput {
        config: config.clone(),
        metrics,
        edge_congestion_x1000,
        sampled_trajectories,
        timings,
    })
}
