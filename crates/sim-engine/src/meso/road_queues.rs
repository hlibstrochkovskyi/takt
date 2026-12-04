use crate::common::{BIN_SECONDS, NUM_TIME_BINS, SECONDS_PER_DAY};
use crate::error::SimError;
use core_types::{EdgeId, RoadGraph};
use std::collections::VecDeque;

/// Flat packed batch of routed car trips for zero-overhead queue simulation.
pub struct RoutedCarBatch {
    /// Original trip index in `TripTable`.
    pub trip_indices: Vec<u32>,
    pub departure_s: Vec<u32>,
    /// Prefix sums into `path_edges` (len = num_car_trips + 1).
    pub path_offsets: Vec<u32>,
    pub path_edges: Vec<EdgeId>,
    /// Whether each car trip should record per-edge timestamps for GPU visualization.
    pub record_visual: Vec<bool>,
}

/// Recorded per-edge traversal timing for one visually sampled trip.
#[derive(Debug, Clone)]
pub struct SampledTrajectory {
    pub trip_index: u32,
    pub mode: u8,
    pub edges: Vec<(EdgeId, f32, f32)>, // (edge, enter_s, exit_s)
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
    /// Flat `[edge * NUM_TIME_BINS + bin]` sum of realized/censored traversal times (seconds).
    pub edge_bin_tt_sum: Vec<f32>,
    /// Flat `[edge * NUM_TIME_BINS + bin]` count of vehicle observations.
    pub edge_bin_count: Vec<u32>,
    /// Visually sampled car trajectories recorded during this run.
    pub sampled_trajectories: Vec<SampledTrajectory>,
}

#[derive(Debug, Clone, Copy)]
struct QueuedVehicle {
    car_idx: u32,
    path_pos: u32,
    enter_t: u32,
    earliest_exit_t: u32,
    blocked_since_t: u32,
}

/// Runs a 24-hour (`0..86400` 1-second integer ticks) sparse active-edge spatial FIFO queue
/// simulation with physical upstream spillback, exact fractional discharge budgeting,
/// dedicated BRT/Tram lane car-capacity reduction, bounded anti-gridlock recovery,
/// and midnight censored congestion accounting.
pub fn run_spatial_fifo_queues(
    graph: &RoadGraph,
    free_flow_s: &[f32],
    batch: &RoutedCarBatch,
    agent_scale: u16,
    stuck_time_s: u32,
    capture_visual: bool,
    dedicated_lane_mask: Option<&[bool]>,
) -> Result<QueueRunResult, SimError> {
    let num_edges = graph.num_edges();
    let num_cars = batch.trip_indices.len();
    let scale = (agent_scale.max(1)) as f32;

    // Precompute edge storage capacity (vehicles) and exact outflow rate (sim-vehicles / second)
    let mut storage_cap = vec![1u32; num_edges];
    let mut flow_cap_vps = vec![0.0f32; num_edges];
    let mut ff_ticks = vec![1u32; num_edges];

    for e in 0..num_edges {
        let raw_lanes = graph.edge_lanes[e].max(1);
        let has_dedicated = dedicated_lane_mask.and_then(|m| m.get(e)).copied().unwrap_or(false);
        // Dedicated BRT or Tram lane physically claims 1 car lane from multi-lane streets
        let eff_lanes = if has_dedicated && raw_lanes >= 2 {
            raw_lanes - 1
        } else {
            raw_lanes
        };
        let lane_ratio = (eff_lanes as f32) / (raw_lanes as f32);

        let cap_veh = ((graph.edge_length_m[e] * (eff_lanes as f32)) / (7.5 * scale)).ceil();
        storage_cap[e] = (cap_veh as u32).max(1);

        let vps = (graph.edge_outflow_capacity_vps(EdgeId::new(e as u32)) * lane_ratio) / scale;
        flow_cap_vps[e] = vps.max(1e-4);
        ff_ticks[e] = (free_flow_s[e].round() as u32).max(1);
    }

    // Bucket car departures by exact second `0..86400` (counting sort = O(N))
    let mut dep_counts = vec![0u32; SECONDS_PER_DAY as usize + 1];
    for &dep in &batch.departure_s {
        let t = dep.min(SECONDS_PER_DAY - 1) as usize;
        dep_counts[t + 1] += 1;
    }
    for t in 1..dep_counts.len() {
        dep_counts[t] += dep_counts[t - 1];
    }
    let mut dep_write = dep_counts[..SECONDS_PER_DAY as usize].to_vec();
    let mut dep_order = vec![0u32; num_cars];
    for (ci, &dep) in batch.departure_s.iter().enumerate() {
        let t = dep.min(SECONDS_PER_DAY - 1) as usize;
        let pos = dep_write[t] as usize;
        dep_write[t] += 1;
        dep_order[pos] = ci as u32;
    }

    let mut queues: Vec<VecDeque<QueuedVehicle>> = vec![VecDeque::new(); num_edges];
    let mut flow_budget = vec![1.0f32; num_edges];
    let mut last_active_t = vec![0u32; num_edges];
    let mut in_active = vec![false; num_edges];
    let mut active_edges: Vec<usize> = Vec::with_capacity(4096);
    let mut next_active: Vec<usize> = Vec::with_capacity(4096);
    let mut newly_activated: Vec<usize> = Vec::with_capacity(1024);

    // Helper: reactivate an idle edge lazily crediting elapsed time so lone cars NEVER wait
    // a fake headway on empty streets, while closely-spaced platoons strictly obey 1/cap!
    let activate_edge = |e: usize,
                         t: u32,
                         in_active: &mut [bool],
                         flow_budget: &mut [f32],
                         last_active_t: &[u32],
                         flow_cap_vps: &[f32],
                         target_list: &mut Vec<usize>| {
        if !in_active[e] {
            let elapsed = t.saturating_sub(last_active_t[e]) as f32;
            flow_budget[e] = (flow_budget[e] + elapsed * flow_cap_vps[e]).min(1.0);
            in_active[e] = true;
            target_list.push(e);
        }
    };

    // Off-network origin holding queue: vehicles wait outside the road network until
    // their first edge has physical storage capacity (never bypasses spillback!).
    let mut deferred_entry: VecDeque<u32> = VecDeque::new();

    let mut arrival_s = vec![u32::MAX; num_cars];
    let mut completed_count = 0u32;
    let mut gridlock_releases = 0u32;
    let mut total_vkt_m = 0.0f64;

    let mut edge_bin_tt_sum = vec![0.0f32; num_edges * NUM_TIME_BINS];
    let mut edge_bin_count = vec![0u32; num_edges * NUM_TIME_BINS];

    let mut visual_slot = vec![u32::MAX; if capture_visual { num_cars } else { 0 }];
    let mut sampled_trajectories: Vec<SampledTrajectory> = Vec::new();
    if capture_visual {
        for (ci, &rec) in batch.record_visual.iter().enumerate() {
            if rec {
                let slot = sampled_trajectories.len() as u32;
                visual_slot[ci] = slot;
                let p0 = batch.path_offsets[ci] as usize;
                let p1 = batch.path_offsets[ci + 1] as usize;
                sampled_trajectories.push(SampledTrajectory {
                    trip_index: batch.trip_indices[ci],
                    mode: 0,
                    edges: Vec::with_capacity(p1 - p0),
                });
            }
        }
    }

    for t in 0..SECONDS_PER_DAY {
        // 1. Admit deferred origin vehicles strictly when their first link has free storage
        let mut remaining_deferred = deferred_entry.len();
        while remaining_deferred > 0 {
            remaining_deferred -= 1;
            let ci = deferred_entry.pop_front().unwrap();
            let p0 = batch.path_offsets[ci as usize] as usize;
            let p1 = batch.path_offsets[ci as usize + 1] as usize;
            if p0 == p1 {
                arrival_s[ci as usize] = t;
                completed_count += 1;
                continue;
            }
            let first_e = batch.path_edges[p0].as_usize();
            if (queues[first_e].len() as u32) < storage_cap[first_e] {
                queues[first_e].push_back(QueuedVehicle {
                    car_idx: ci,
                    path_pos: 0,
                    enter_t: t,
                    earliest_exit_t: t + ff_ticks[first_e],
                    blocked_since_t: u32::MAX,
                });
                activate_edge(
                    first_e,
                    t,
                    &mut in_active,
                    &mut flow_budget,
                    &last_active_t,
                    &flow_cap_vps,
                    &mut active_edges,
                );
            } else {
                deferred_entry.push_back(ci);
            }
        }

        // 2. Inject new departures scheduled for second `t`
        let d0 = dep_counts[t as usize] as usize;
        let d1 = dep_counts[t as usize + 1] as usize;
        for &ci in &dep_order[d0..d1] {
            let p0 = batch.path_offsets[ci as usize] as usize;
            let p1 = batch.path_offsets[ci as usize + 1] as usize;
            if p0 == p1 {
                arrival_s[ci as usize] = t;
                completed_count += 1;
                continue;
            }
            let first_e = batch.path_edges[p0].as_usize();
            if (queues[first_e].len() as u32) < storage_cap[first_e] {
                queues[first_e].push_back(QueuedVehicle {
                    car_idx: ci,
                    path_pos: 0,
                    enter_t: t,
                    earliest_exit_t: t + ff_ticks[first_e],
                    blocked_since_t: u32::MAX,
                });
                activate_edge(
                    first_e,
                    t,
                    &mut in_active,
                    &mut flow_budget,
                    &last_active_t,
                    &flow_cap_vps,
                    &mut active_edges,
                );
            } else {
                deferred_entry.push_back(ci);
            }
        }

        if active_edges.is_empty() {
            continue;
        }

        // 3. Step ONLY active edges with deterministic per-tick rotation so lower-ID approaches
        // never permanently starve higher-ID approaches at merges!
        active_edges.sort_unstable();
        let active_len = active_edges.len();
        let rot = (t as usize) % active_len;
        next_active.clear();
        newly_activated.clear();

        for step_idx in 0..active_len {
            let e = active_edges[(rot + step_idx) % active_len];
            if queues[e].is_empty() {
                in_active[e] = false;
                last_active_t[e] = t;
                continue;
            }

            // Retain exact fractional credit across ticks; cap idle banking cleanly at 1.0 + cap
            let cap = flow_cap_vps[e];
            flow_budget[e] = (flow_budget[e] + cap).min(1.0 + cap);
            let mut stuck_released_this_tick = false;

            while flow_budget[e] >= 1.0 {
                let Some(&front) = queues[e].front() else {
                    break;
                };
                if t < front.earliest_exit_t {
                    flow_budget[e] = flow_budget[e].min(1.0);
                    break;
                }

                let ci = front.car_idx as usize;
                let p0 = batch.path_offsets[ci] as usize;
                let p1 = batch.path_offsets[ci + 1] as usize;
                let next_pos = (front.path_pos as usize) + 1;

                if p0 + next_pos >= p1 {
                    let veh = queues[e].pop_front().unwrap();
                    flow_budget[e] -= 1.0;

                    let bin = ((veh.enter_t / BIN_SECONDS) as usize).min(NUM_TIME_BINS - 1);
                    let tt = t.saturating_sub(veh.enter_t).max(1) as f32;
                    let flat = e * NUM_TIME_BINS + bin;
                    edge_bin_tt_sum[flat] += tt;
                    edge_bin_count[flat] += 1;
                    total_vkt_m += graph.edge_length_m[e] as f64;

                    if capture_visual {
                        let slot = visual_slot[ci];
                        if slot != u32::MAX {
                            sampled_trajectories[slot as usize].edges.push((
                                EdgeId::new(e as u32),
                                veh.enter_t as f32,
                                t as f32,
                            ));
                        }
                    }

                    arrival_s[ci] = t;
                    completed_count += 1;
                } else {
                    let next_e = batch.path_edges[p0 + next_pos].as_usize();
                    let has_space = (queues[next_e].len() as u32) < storage_cap[next_e];
                    // Scale effective stuck timeout cleanly with downstream headway at high agent_scale
                    let eff_stuck_s = stuck_time_s
                        .max(((2.0 / flow_cap_vps[next_e]).ceil() as u32).min(180));
                    let is_stuck = if has_space || stuck_released_this_tick {
                        false
                    } else {
                        let blocked_since = if front.blocked_since_t == u32::MAX {
                            if let Some(f_mut) = queues[e].front_mut() {
                                f_mut.blocked_since_t = t;
                            }
                            t
                        } else {
                            front.blocked_since_t
                        };
                        t.saturating_sub(blocked_since) >= eff_stuck_s
                    };

                    if has_space || is_stuck {
                        let veh = queues[e].pop_front().unwrap();
                        flow_budget[e] -= 1.0;
                        if is_stuck {
                            gridlock_releases += 1;
                            stuck_released_this_tick = true;
                        }

                        let bin = ((veh.enter_t / BIN_SECONDS) as usize).min(NUM_TIME_BINS - 1);
                        let tt = t.saturating_sub(veh.enter_t).max(1) as f32;
                        let flat = e * NUM_TIME_BINS + bin;
                        edge_bin_tt_sum[flat] += tt;
                        edge_bin_count[flat] += 1;
                        total_vkt_m += graph.edge_length_m[e] as f64;

                        if capture_visual {
                            let slot = visual_slot[ci];
                            if slot != u32::MAX {
                                sampled_trajectories[slot as usize].edges.push((
                                    EdgeId::new(e as u32),
                                    veh.enter_t as f32,
                                    t as f32,
                                ));
                            }
                        }

                        queues[next_e].push_back(QueuedVehicle {
                            car_idx: veh.car_idx,
                            path_pos: next_pos as u32,
                            enter_t: t,
                            earliest_exit_t: t + ff_ticks[next_e],
                            blocked_since_t: u32::MAX,
                        });
                        activate_edge(
                            next_e,
                            t,
                            &mut in_active,
                            &mut flow_budget,
                            &last_active_t,
                            &flow_cap_vps,
                            &mut newly_activated,
                        );
                    } else {
                        flow_budget[e] = flow_budget[e].min(1.0);
                        break;
                    }
                }
            }

            if !queues[e].is_empty() {
                next_active.push(e);
            } else {
                in_active[e] = false;
                last_active_t[e] = t;
            }
        }

        next_active.extend_from_slice(&newly_activated);
        std::mem::swap(&mut active_edges, &mut next_active);
    }

    // Record midnight-censored observations for vehicles still stuck in queues at 24:00 so
    // completely jammed links with zero exits still report true congestion to MSA and URTL!
    let mut in_queues = 0u32;
    for (e, q) in queues.iter().enumerate() {
        for veh in q {
            in_queues += 1;
            let bin = ((veh.enter_t / BIN_SECONDS) as usize).min(NUM_TIME_BINS - 1);
            let censored_tt = SECONDS_PER_DAY
                .saturating_sub(veh.enter_t)
                .max(ff_ticks[e]) as f32;
            let flat = e * NUM_TIME_BINS + bin;
            edge_bin_tt_sum[flat] += censored_tt;
            edge_bin_count[flat] += 1;
        }
    }

    let active_at_midnight = in_queues + (deferred_entry.len() as u32);
    if completed_count + active_at_midnight != num_cars as u32 {
        return Err(SimError::Invariant(format!(
            "mass conservation failed: completed ({completed_count}) + en_route ({active_at_midnight}) != total ({num_cars})"
        )));
    }

    Ok(QueueRunResult {
        arrival_s,
        completed_count,
        active_at_midnight,
        gridlock_releases,
        total_vkt_m,
        edge_bin_tt_sum,
        edge_bin_count,
        sampled_trajectories,
    })
}
