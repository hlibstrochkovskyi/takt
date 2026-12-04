use crate::common::{
    car_generalized_cost_min, routing_period, walk_generalized_cost_min, LineRidershipSummary,
    SimConfig, NUM_ROUTING_PERIODS,
};
use crate::raptor::{RaptorNetwork, TransitJourney};
use crate::routing::{CarAltRouter, SearchScratch};
use core_types::{AccessMask, CityWorld, EdgeId, MetersXY, NodeId};
use demand_gen::DemandModel;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::collections::BTreeMap;
use transit_model::TransitNetwork;

thread_local! {
    static FAST_SCRATCH: RefCell<SearchScratch> = RefCell::new(SearchScratch::new(0));
}

fn with_fast_scratch<R>(num_nodes: usize, f: impl FnOnce(&mut SearchScratch) -> R) -> R {
    FAST_SCRATCH.with(|cell| {
        let mut s = cell.borrow_mut();
        s.ensure_size(num_nodes);
        f(&mut s)
    })
}

const FAST_PERIOD_REP_SECS: [u32; NUM_ROUTING_PERIODS] = [
    3 * 3600,
    8 * 3600,
    12 * 3600 + 1800,
    17 * 3600 + 1800,
    20 * 3600,
    22 * 3600 + 1800,
];

const FAST_PERIOD_DURATION_H: [f32; NUM_ROUTING_PERIODS] = [6.0, 4.0, 5.0, 4.0, 3.0, 2.0];

/// Empirical period road congestion multipliers used to approximate baseline peak road times
/// before running full 1-second FIFO meso verification.
const PERIOD_ROAD_CONG_MULT: [f32; NUM_ROUTING_PERIODS] = [1.0, 1.38, 1.12, 1.44, 1.10, 1.02];

#[derive(Debug, Clone)]
struct OdEntry {
    dest_xy: MetersXY,
    represented_trips: f32,
    car_freeflow_s: Option<f32>,
    car_dist_m: f32,
    walk_time_s: Option<f32>,
}

#[derive(Debug, Clone)]
struct ZonePeriodBucket {
    origin_xy: MetersXY,
    period: usize,
    entries: Vec<OdEntry>,
}

/// Fast-evaluator KPI summary returned in milliseconds for every candidate transit network.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FastEvalMetrics {
    pub total_trips: f32,
    pub transit_riders: u32,
    pub daily_boardings: u32,
    pub car_share_pct: f32,
    pub walk_share_pct: f32,
    pub transit_share_pct: f32,
    pub avg_travel_time_min: f32,
    pub p90_travel_time_min: f32,
    pub avg_transit_transfers: f32,
    pub peak_crowding_ratio: f32,
    pub denied_boardings: u32,
    pub car_vkt_km: f64,
    pub car_vkt_saved_km: f64,
    pub eval_ms: f64,
    pub line_ridership: Vec<LineRidershipSummary>,
}

/// Reusable precomputed zone-to-zone OD & baseline road travel-time context for rapid
/// (~10–50ms) multi-modal candidate evaluation inside `transit-opt`.
pub struct FastEvalContext {
    pub sim_config: SimConfig,
    pub baseline_period_tt: Vec<Vec<f32>>,
    pub baseline_car_vkt_km: f64,
    pub baseline_avg_time_min: f32,
    pub total_trips: f32,
    buckets: Vec<ZonePeriodBucket>,
}

fn snap_zone_car_node(world: &CityWorld, xy: MetersXY) -> NodeId {
    let g = &world.graph;
    let n = g.num_nodes();
    let mut best = NodeId::new(0);
    let mut best_d2 = f32::INFINITY;
    for u in 0..n {
        let has_car = g
            .outgoing_edge_range(NodeId::new(u as u32))
            .any(|e| g.edge_access[e].contains(AccessMask::CAR));
        if !has_car {
            continue;
        }
        let d2 = g.node_xy[u].distance_sq(xy);
        if d2 < best_d2 {
            best_d2 = d2;
            best = NodeId::new(u as u32);
        }
    }
    best
}

/// Exact 3-mode MNL probabilities `(p_car, p_walk, p_transit)` from generalized costs in minutes.
fn mnl_probs_3mode(
    car_min: Option<f32>,
    walk_min: Option<f32>,
    transit_min: Option<f32>,
    theta: f32,
) -> (f32, f32, f32) {
    let mut best = f32::INFINITY;
    for c in [car_min, walk_min, transit_min].into_iter().flatten() {
        if c.is_finite() && c < best {
            best = c;
        }
    }
    if !best.is_finite() {
        return (0.0, 0.0, 0.0);
    }
    let w_car = car_min
        .filter(|c| c.is_finite())
        .map(|c| (-theta * (c - best)).exp())
        .unwrap_or(0.0);
    let w_walk = walk_min
        .filter(|c| c.is_finite())
        .map(|c| (-theta * (c - best)).exp())
        .unwrap_or(0.0);
    let w_tr = transit_min
        .filter(|c| c.is_finite())
        .map(|c| (-theta * (c - best)).exp())
        .unwrap_or(0.0);
    let sum = w_car + w_walk + w_tr;
    if sum <= 1e-12 {
        (0.0, 0.0, 0.0)
    } else {
        (w_car / sum, w_walk / sum, w_tr / sum)
    }
}

impl FastEvalContext {
    /// Builds the fast BPR + Batched RAPTOR evaluation context ONCE for a `(CityWorld, DemandModel)`.
    /// Optionally reuses `measured_period_tt` from a prior full Meso baseline simulation for extra fidelity!
    pub fn build(
        world: &CityWorld,
        demand: &DemandModel,
        sim_config: SimConfig,
        measured_period_tt: Option<&[Vec<f32>]>,
    ) -> Self {
        let g = &world.graph;
        let num_nodes = g.num_nodes();
        let num_edges = g.num_edges();
        let free_flow_s: Vec<f32> = (0..num_edges)
            .map(|e| g.free_flow_time_s(EdgeId::new(e as u32)).max(0.5))
            .collect();

        let baseline_period_tt: Vec<Vec<f32>> = if let Some(pts) = measured_period_tt {
            if pts.len() == NUM_ROUTING_PERIODS {
                pts.to_vec()
            } else {
                (0..NUM_ROUTING_PERIODS)
                    .map(|p| {
                        let m = PERIOD_ROAD_CONG_MULT[p];
                        free_flow_s.iter().map(|&t| t * m).collect()
                    })
                    .collect()
            }
        } else {
            (0..NUM_ROUTING_PERIODS)
                .map(|p| {
                    let m = PERIOD_ROAD_CONG_MULT[p];
                    free_flow_s.iter().map(|&t| t * m).collect()
                })
                .collect()
        };

        let max_z = demand
            .patterns
            .zones
            .iter()
            .map(|z| z.zone_idx as usize)
            .max()
            .unwrap_or(0);
        let mut zone_centers = vec![MetersXY::default(); max_z + 1];
        for z in &demand.patterns.zones {
            zone_centers[z.zone_idx as usize] = z.center_xy;
        }
        let zone_car_nodes: Vec<NodeId> = zone_centers
            .par_iter()
            .map(|&xy| snap_zone_car_node(world, xy))
            .collect();

        // Aggregate individual trips into `(oz, dz, period)` OD pairs
        let scale = demand.trips.agent_scale.max(1) as f32;
        let mut od_counts: BTreeMap<(u16, u16, usize), f32> = BTreeMap::new();
        let mut unique_oz_dz: BTreeMap<(u16, u16), ()> = BTreeMap::new();
        let mut total_trips = 0.0f32;
        for ti in 0..demand.trips.len() {
            let oz = demand.trips.origin_zone[ti];
            let dz = demand.trips.dest_zone[ti];
            let p = routing_period(demand.trips.departure_s[ti]);
            *od_counts.entry((oz, dz, p)).or_insert(0.0) += scale;
            unique_oz_dz.insert((oz, dz), ());
            total_trips += scale;
        }

        // Precompute baseline car free-flow time & distance for every unique `(oz, dz)` pair in parallel
        let car_router = CarAltRouter::build(g, &free_flow_s);
        let pairs: Vec<(u16, u16)> = unique_oz_dz.into_keys().collect();
        let routed_pairs: Vec<((u16, u16), Option<(f32, f32)>)> = pairs
            .par_iter()
            .map(|&(oz, dz)| {
                let on = zone_car_nodes[oz as usize];
                let dn = zone_car_nodes[dz as usize];
                if on == dn {
                    return ((oz, dz), Some((45.0, 250.0)));
                }
                let res = with_fast_scratch(num_nodes, |scratch| {
                    car_router.route(g, &free_flow_s, on, dn, scratch)
                })
                .map(|(ff_s, edges)| {
                    let dist: f32 = edges.iter().map(|e| g.edge_length_m[e.as_usize()]).sum();
                    (ff_s.max(30.0), dist.max(100.0))
                });
                ((oz, dz), res)
            })
            .collect();
        let mut pair_car: BTreeMap<(u16, u16), Option<(f32, f32)>> = BTreeMap::new();
        for (k, v) in routed_pairs {
            pair_car.insert(k, v);
        }

        // Group entries into `(oz, period)` buckets for Batched One-to-All RAPTOR
        let mut grouped: BTreeMap<(u16, usize), Vec<OdEntry>> = BTreeMap::new();
        for ((oz, dz, p), reps) in od_counts {
            let o_xy = zone_centers[oz as usize];
            let d_xy = zone_centers[dz as usize];
            let straight = o_xy.distance_to(d_xy);
            let walk_time_s = if straight <= sim_config.max_walk_dist_m {
                Some((straight * 1.20) / sim_config.walk_speed_mps.max(0.5) + 30.0)
            } else {
                None
            };
            let (car_ff, car_dist) = match pair_car.get(&(oz, dz)).copied().flatten() {
                Some((t, d)) => (Some(t), d),
                None => (None, straight * 1.25),
            };
            grouped.entry((oz, p)).or_default().push(OdEntry {
                dest_xy: d_xy,
                represented_trips: reps,
                car_freeflow_s: car_ff,
                car_dist_m: car_dist,
                walk_time_s,
            });
        }

        let buckets: Vec<ZonePeriodBucket> = grouped
            .into_iter()
            .map(|((oz, p), entries)| ZonePeriodBucket {
                origin_xy: zone_centers[oz as usize],
                period: p,
                entries,
            })
            .collect();

        // Compute no-transit baseline VKT & average travel time once
        let mut ctx = Self {
            sim_config,
            baseline_period_tt,
            baseline_car_vkt_km: 0.0,
            baseline_avg_time_min: 0.0,
            total_trips,
            buckets,
        };
        let empty = TransitNetwork::default();
        let base = ctx.evaluate(world, &empty);
        ctx.baseline_car_vkt_km = base.car_vkt_km;
        ctx.baseline_avg_time_min = base.avg_travel_time_min;
        ctx
    }

    /// Evaluates any candidate `TransitNetwork` in ~5–40 ms using 2-pass Batched One-to-All RAPTOR,
    /// split crowding discomfort / denied boarding feedback, 3-mode MNL, and BPR road speed response.
    pub fn evaluate(&self, world: &CityWorld, transit: &TransitNetwork) -> FastEvalMetrics {
        let t0 = std::time::Instant::now();
        let has_transit = !transit.lines.is_empty();
        let mut rnet_opt = if has_transit {
            Some(RaptorNetwork::build(
                world,
                transit,
                &self.baseline_period_tt,
            ))
        } else {
            None
        };

        let line_id_to_idx: BTreeMap<u16, usize> = transit
            .lines
            .iter()
            .enumerate()
            .map(|(i, l)| (l.id.0, i))
            .collect();

        let passes = if has_transit { 2usize } else { 1usize };
        let mut car_cong_relief_mult = 1.0f32;
        let mut final_metrics = FastEvalMetrics::default();

        for pass in 0..passes {
            let rnet_ref = rnet_opt.as_ref();

            // Parallel evaluation across all `(origin_zone, period)` buckets; drops `RaptorResult` immediately!
            let bucket_outputs: Vec<_> = self
                .buckets
                .par_iter()
                .map(|b| {
                    let rap_res = rnet_ref
                        .map(|rn| rn.query_one_to_all(b.origin_xy, FAST_PERIOD_REP_SECS[b.period]));
                    let period_mult = PERIOD_ROAD_CONG_MULT[b.period];
                    // BPR congestion relief as transit takes cars off the road
                    let eff_road_mult =
                        1.0 + (period_mult - 1.0) * car_cong_relief_mult.powi(2);

                    let mut b_car = 0.0f64;
                    let mut b_walk = 0.0f64;
                    let mut b_tr = 0.0f64;
                    let mut b_vkt_m = 0.0f64;
                    let mut b_time_sum_s = 0.0f64;
                    let mut b_xfers_sum = 0.0f64;
                    let mut time_samples: Vec<(f32, f32)> = Vec::new();
                    let mut leg_flows: Vec<(u32, u16, u16, f32)> = Vec::new();

                    for e in &b.entries {
                        let car_s = e.car_freeflow_s.map(|ff| ff * eff_road_mult);
                        let car_gen = car_s.map(|s| car_generalized_cost_min(s, &self.sim_config));
                        let walk_gen = e
                            .walk_time_s
                            .map(|ws| walk_generalized_cost_min(ws, &self.sim_config));

                        let journey_opt: Option<TransitJourney> = match (rnet_ref, rap_res.as_ref())
                        {
                            (Some(rn), Some(res)) => rn.evaluate_destination(res, e.dest_xy),
                            _ => None,
                        };
                        let tr_gen = journey_opt.as_ref().map(|j| j.total_generalized_s / 60.0);

                        let (pc, pw, pt) = mnl_probs_3mode(
                            car_gen,
                            walk_gen,
                            tr_gen,
                            self.sim_config.mnl_theta_per_min,
                        );
                        let reps = e.represented_trips;
                        let n_car = reps * pc;
                        let n_walk = reps * pw;
                        let n_tr = reps * pt;

                        b_car += n_car as f64;
                        b_walk += n_walk as f64;
                        b_tr += n_tr as f64;
                        b_vkt_m += (n_car as f64) * (e.car_dist_m as f64);

                        if let Some(cs) = car_s {
                            if n_car > 0.01 {
                                b_time_sum_s += (n_car as f64) * (cs as f64);
                                time_samples.push((cs, n_car));
                            }
                        }
                        if let Some(ws) = e.walk_time_s {
                            if n_walk > 0.01 {
                                b_time_sum_s += (n_walk as f64) * (ws as f64);
                                time_samples.push((ws, n_walk));
                            }
                        }
                        if let Some(ref j) = journey_opt {
                            if n_tr > 0.01 {
                                b_time_sum_s += (n_tr as f64) * (j.total_clock_s as f64);
                                b_xfers_sum += (n_tr as f64) * (j.num_transfers as f64);
                                time_samples.push((j.total_clock_s, n_tr));
                                for leg in &j.legs {
                                    leg_flows.push((leg.route_idx, leg.board_pos, leg.alight_pos, n_tr));
                                }
                            }
                        }
                    }

                    (
                        b.period,
                        b_car,
                        b_walk,
                        b_tr,
                        b_vkt_m,
                        b_time_sum_s,
                        b_xfers_sum,
                        time_samples,
                        leg_flows,
                    )
                })
                .collect();

            let mut tot_car = 0.0f64;
            let mut tot_walk = 0.0f64;
            let mut tot_tr = 0.0f64;
            let mut tot_vkt_m = 0.0f64;
            let mut tot_time_s = 0.0f64;
            let mut tot_xfers = 0.0f64;
            let mut all_samples: Vec<(f32, f32)> = Vec::new();

            let num_routes = rnet_opt.as_ref().map(|r| r.routes.len()).unwrap_or(0);
            let mut seg_pax: Vec<[Vec<f32>; NUM_ROUTING_PERIODS]> = rnet_opt
                .as_ref()
                .map(|rn| {
                    rn.routes
                        .iter()
                        .map(|r| {
                            let ns = r.stops.len().saturating_sub(1);
                            std::array::from_fn(|_| vec![0.0f32; ns])
                        })
                        .collect()
                })
                .unwrap_or_default();
            let mut board_pax: Vec<[Vec<f32>; NUM_ROUTING_PERIODS]> = rnet_opt
                .as_ref()
                .map(|rn| {
                    rn.routes
                        .iter()
                        .map(|r| std::array::from_fn(|_| vec![0.0f32; r.stops.len()]))
                        .collect()
                })
                .unwrap_or_default();
            let mut line_boardings = vec![0.0f64; transit.lines.len()];
            let mut daily_boardings_sum = 0.0f64;

            for (p, bc, bw, bt, bvkt, bts, bxf, samples, legs) in bucket_outputs {
                tot_car += bc;
                tot_walk += bw;
                tot_tr += bt;
                tot_vkt_m += bvkt;
                tot_time_s += bts;
                tot_xfers += bxf;
                if pass + 1 == passes {
                    all_samples.extend(samples);
                }
                if let Some(ref rn) = rnet_opt {
                    for (ri_u32, bpos, apos, flow) in legs {
                        let ri = ri_u32 as usize;
                        if ri >= num_routes {
                            continue;
                        }
                        daily_boardings_sum += flow as f64;
                        if let Some(&li) = line_id_to_idx.get(&rn.routes[ri].line_id.0) {
                            line_boardings[li] += flow as f64;
                        }
                        let b = bpos as usize;
                        let a = (apos as usize).min(seg_pax[ri][p].len());
                        if b < board_pax[ri][p].len() {
                            board_pax[ri][p][b] += flow;
                        }
                        for s in b..a {
                            seg_pax[ri][p][s] += flow;
                        }
                    }
                }
            }

            let car_vkt_km = tot_vkt_m / 1000.0;
            if self.baseline_car_vkt_km > 1.0 {
                car_cong_relief_mult =
                    ((car_vkt_km / self.baseline_car_vkt_km) as f32).clamp(0.45, 1.15);
            }

            // Update split crowding discomfort & per-stop denied boarding wait for pass 2
            let mut peak_crowding = 0.0f32;
            let mut total_denied = 0u32;
            let mut line_peak = vec![0.0f32; transit.lines.len()];
            let mut line_denied = vec![0u32; transit.lines.len()];

            if let Some(ref mut rn) = rnet_opt {
                for (ri, r) in rn.routes.iter_mut().enumerate() {
                    let li_opt = line_id_to_idx.get(&r.line_id.0).copied();
                    for p in 0..NUM_ROUTING_PERIODS {
                        let Some(hw) = r.service.headway_at_s(FAST_PERIOD_REP_SECS[p]) else {
                            continue;
                        };
                        let veh_per_p = (FAST_PERIOD_DURATION_H[p] * 3600.0) / (hw as f32);
                        let cap = (r.vehicle_capacity as f32) * veh_per_p.max(1.0);
                        for (s, &pax) in seg_pax[ri][p].iter().enumerate() {
                            let load = pax / cap;
                            if load > peak_crowding {
                                peak_crowding = load;
                            }
                            if let Some(li) = li_opt {
                                if load > line_peak[li] {
                                    line_peak[li] = load;
                                }
                            }
                            let excess = (pax - cap).max(0.0);
                            let denied_s = excess.min(board_pax[ri][p][s]).round() as u32;
                            total_denied = total_denied.saturating_add(denied_s);
                            if let Some(li) = li_opt {
                                line_denied[li] = line_denied[li].saturating_add(denied_s);
                            }

                            let mult = if load <= 0.75 {
                                1.0
                            } else {
                                1.0 + 0.45 * (load - 0.75).min(2.0)
                            };
                            let dw = if load > 1.0 {
                                (load - 1.0).min(2.5) * 0.5 * (hw as f32)
                            } else {
                                0.0
                            };
                            r.seg_crowd_mult_by_period[p][s] =
                                0.5 * r.seg_crowd_mult_by_period[p][s] + 0.5 * mult;
                            r.stop_denied_wait_by_period[p][s] =
                                0.5 * r.stop_denied_wait_by_period[p][s] + 0.5 * dw;
                        }
                    }
                }
            }

            if pass + 1 == passes {
                let reachable = (tot_car + tot_walk + tot_tr).max(1.0);
                // Weighted P90 travel time
                all_samples.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
                let target_w = (reachable as f32) * 0.90;
                let mut acc_w = 0.0f32;
                let mut p90_s = 0.0f32;
                for (ts, w) in &all_samples {
                    acc_w += *w;
                    if acc_w >= target_w {
                        p90_s = *ts;
                        break;
                    }
                }
                if p90_s == 0.0 {
                    p90_s = all_samples.last().map(|x| x.0).unwrap_or(0.0);
                }

                let line_ridership: Vec<LineRidershipSummary> = transit
                    .lines
                    .iter()
                    .enumerate()
                    .map(|(i, l)| LineRidershipSummary {
                        line_id: l.id,
                        name: l.name.clone(),
                        mode: format!("{:?}", l.mode),
                        daily_boardings: line_boardings[i].round() as u32,
                        peak_load_factor: line_peak[i],
                        denied_boardings: line_denied[i],
                    })
                    .collect();

                let vkt_saved = (self.baseline_car_vkt_km - car_vkt_km).max(0.0);
                final_metrics = FastEvalMetrics {
                    total_trips: self.total_trips,
                    transit_riders: tot_tr.round() as u32,
                    daily_boardings: daily_boardings_sum.round() as u32,
                    car_share_pct: ((tot_car / reachable) * 100.0) as f32,
                    walk_share_pct: ((tot_walk / reachable) * 100.0) as f32,
                    transit_share_pct: ((tot_tr / reachable) * 100.0) as f32,
                    avg_travel_time_min: ((tot_time_s / reachable) / 60.0) as f32,
                    p90_travel_time_min: p90_s / 60.0,
                    avg_transit_transfers: if tot_tr > 1.0 {
                        (tot_xfers / tot_tr) as f32
                    } else {
                        0.0
                    },
                    peak_crowding_ratio: peak_crowding,
                    denied_boardings: total_denied,
                    car_vkt_km,
                    car_vkt_saved_km: vkt_saved,
                    eval_ms: t0.elapsed().as_secs_f64() * 1000.0,
                    line_ridership,
                };
            }
        }

        final_metrics
    }
}
