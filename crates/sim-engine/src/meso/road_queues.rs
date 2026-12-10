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

/// Cache-compact queued vehicle storing absolute `path_idx` & `path_end` directly so the
/// hot 1-second tick loop never dereferences `batch.path_offsets`!
#[derive(Debug, Clone, Copy)]
struct QueuedVehicle {
    car_idx: u32,
    path_idx: u32,
    path_end: u32,
    enter_t: u32,
    earliest_exit_t: u32,
    blocked_since_t: u32,
}

/// 1024-slot L1-cache-resident ring timing wheel for exact event-driven edge scheduling.
const WHEEL_SIZE: usize = 1024;
const WHEEL_MASK: usize = WHEEL_SIZE - 1;

#[inline]
fn schedule_edge(
    e: usize,
    raw_wake_t: u32,
    now: u32,
    scheduled_t: &mut [u32],
    wheel: &mut [Vec<u32>],
) {
    let wake_t = raw_wake_t.max(now + 1).min(now + (WHEEL_SIZE as u32 - 1));
    if wake_t < SECONDS_PER_DAY && wake_t < scheduled_t[e] {
        scheduled_t[e] = wake_t;
        wheel[(wake_t as usize) & WHEEL_MASK].push(e as u32);
    }
}

/// Runs a 24-hour (`0..86400` 1-second integer ticks) event-driven spatial FIFO queue
/// simulation using a 1024-slot L1-resident ring timing wheel:
/// - **Zero idle-edge polling**: edges sleep until their exact next free-flow exit, discharge
///   budget completion, downstream space release (`blocked_on`), or stuck-release deadline!
/// - **Per-first-edge event-woken deferred origin queues** (zero polling of full links!)
/// - **Flat `q_len` mirror**: downstream storage-capacity checks never dereference `VecDeque`!
/// - **Exact once-per-second fractional discharge credit** (never double-credits reactivation)
/// - **Dedicated BRT/Tram lane car-capacity reduction**, bounded anti-gridlock recovery,
///   and midnight censored congestion accounting.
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

    // Precompute edge storage capacity, outflow rate (sim-veh/s), free-flow ticks, and stuck timeout
    let mut storage_cap = vec![1u32; num_edges];
    let mut flow_cap_vps = vec![0.0f32; num_edges];
    let mut ff_ticks = vec![1u32; num_edges];
    let mut eff_stuck_s = vec![stuck_time_s; num_edges];

    for e in 0..num_edges {
        let raw_lanes = graph.edge_lanes[e].max(1);
        let has_dedicated = dedicated_lane_mask
            .and_then(|m| m.get(e))
            .copied()
            .unwrap_or(false);
        let eff_lanes = if has_dedicated && raw_lanes >= 2 {
            raw_lanes - 1
        } else {
            raw_lanes
        };
        let lane_ratio = (eff_lanes as f32) / (raw_lanes as f32);

        let cap_veh = ((graph.edge_length_m[e] * (eff_lanes as f32)) / (7.5 * scale)).ceil();
        storage_cap[e] = (cap_veh as u32).max(1);

        let vps = ((graph.edge_outflow_capacity_vps(EdgeId::new(e as u32)) * lane_ratio) / scale)
            .max(1e-4);
        flow_cap_vps[e] = vps;
        ff_ticks[e] = (free_flow_s[e].round() as u32).max(1);
        eff_stuck_s[e] = stuck_time_s.max(((2.0 / vps).ceil() as u32).min(180));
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
    let mut q_len = vec![0u32; num_edges];
    let mut flow_budget = vec![1.0f32; num_edges];
    // Last tick `t` on which edge `e` received its 1-second `+cap` discharge credit (`u32::MAX` = idle since t=0)
    let mut last_credited_t = vec![u32::MAX; num_edges];

    // 1024-slot ring timing wheel + exact next-scheduled tick per edge (`u32::MAX` = unscheduled)
    let mut wheel: Vec<Vec<u32>> = vec![Vec::new(); WHEEL_SIZE];
    let mut scheduled_t = vec![u32::MAX; num_edges];
    let mut due_edges: Vec<u32> = Vec::with_capacity(1024);

    // Per-edge list of upstream edges currently stalled waiting for space on `next_e`
    let mut blocked_on: Vec<Vec<u32>> = vec![Vec::new(); num_edges];
    let mut blocked_target = vec![u32::MAX; num_edges];

    // Per-first-edge off-network origin holding queues: woken ONLY when `queues[e]` pops a car!
    let mut deferred_by_edge: Vec<VecDeque<u32>> = vec![VecDeque::new(); num_edges];
    let mut deferred_total = 0u32;
    let mut wake_deferred: Vec<usize> = Vec::with_capacity(1024);
    let mut in_wake_deferred = vec![false; num_edges];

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

    let path_offsets = &batch.path_offsets;
    let path_edges = &batch.path_edges;
    let edge_len_m = &graph.edge_length_m;

    for t in 0..SECONDS_PER_DAY {
        // 1. Drain ONLY deferred origin queues whose first edge freed space on the previous tick!
        if !wake_deferred.is_empty() {
            if wake_deferred.len() > 1 {
                wake_deferred.sort_unstable();
            }
            for &e in &wake_deferred {
                in_wake_deferred[e] = false;
                let cap_s = storage_cap[e];
                let q = &mut queues[e];
                let def_q = &mut deferred_by_edge[e];
                let ff = ff_ticks[e];
                let was_empty = q_len[e] == 0;
                let mut admitted = false;
                while q_len[e] < cap_s {
                    let Some(ci) = def_q.pop_front() else {
                        break;
                    };
                    deferred_total -= 1;
                    let p0 = path_offsets[ci as usize];
                    let p1 = path_offsets[ci as usize + 1];
                    q.push_back(QueuedVehicle {
                        car_idx: ci,
                        path_idx: p0,
                        path_end: p1,
                        enter_t: t,
                        earliest_exit_t: t + ff,
                        blocked_since_t: u32::MAX,
                    });
                    q_len[e] += 1;
                    admitted = true;
                }
                if was_empty && admitted {
                    schedule_edge(e, t + ff, t, &mut scheduled_t, &mut wheel);
                }
            }
            wake_deferred.clear();
        }

        // 2. Inject new departures scheduled for second `t`
        let d0 = dep_counts[t as usize] as usize;
        let d1 = dep_counts[t as usize + 1] as usize;
        for &ci in &dep_order[d0..d1] {
            let p0 = path_offsets[ci as usize];
            let p1 = path_offsets[ci as usize + 1];
            if p0 == p1 {
                arrival_s[ci as usize] = t;
                completed_count += 1;
                continue;
            }
            let first_e = path_edges[p0 as usize].as_usize();
            if deferred_by_edge[first_e].is_empty() && q_len[first_e] < storage_cap[first_e] {
                let was_empty = q_len[first_e] == 0;
                let exit_t = t + ff_ticks[first_e];
                queues[first_e].push_back(QueuedVehicle {
                    car_idx: ci,
                    path_idx: p0,
                    path_end: p1,
                    enter_t: t,
                    earliest_exit_t: exit_t,
                    blocked_since_t: u32::MAX,
                });
                q_len[first_e] += 1;
                if was_empty {
                    schedule_edge(first_e, exit_t, t, &mut scheduled_t, &mut wheel);
                }
            } else {
                deferred_by_edge[first_e].push_back(ci);
                deferred_total += 1;
            }
        }

        // 3. Pop ONLY edges whose scheduled wake-up tick is `t` from the ring timing wheel!
        let slot = (t as usize) & WHEEL_MASK;
        if wheel[slot].is_empty() {
            continue;
        }
        due_edges.clear();
        for e_raw in wheel[slot].drain(..) {
            let e = e_raw as usize;
            if scheduled_t[e] == t {
                scheduled_t[e] = u32::MAX;
                if q_len[e] > 0 {
                    due_edges.push(e_raw);
                }
            }
        }
        if due_edges.is_empty() {
            continue;
        }
        if due_edges.len() > 1 {
            due_edges.sort_unstable();
        }

        // Deterministic dual-slice rotation over ONLY the edges due at second `t`
        let due_len = due_edges.len();
        let rot = (t as usize) % due_len;

        for half in 0..2 {
            let slice = if half == 0 {
                &due_edges[rot..]
            } else {
                &due_edges[..rot]
            };

            for &e_raw in slice {
                let e = e_raw as usize;
                if q_len[e] == 0 {
                    continue;
                }

                // Catch up idle discharge budget strictly prior to tick `t` (never double-credits `t`!)
                let cap = flow_cap_vps[e];
                let prev = last_credited_t[e];
                if prev == u32::MAX {
                    flow_budget[e] = 1.0;
                } else {
                    let idle = t.saturating_sub(prev).saturating_sub(1);
                    if idle > 0 {
                        flow_budget[e] = (flow_budget[e] + (idle as f32) * cap).min(1.0);
                    }
                }
                last_credited_t[e] = t;

                let front_peek = *queues[e].front().unwrap();
                if t < front_peek.earliest_exit_t {
                    flow_budget[e] = (flow_budget[e] + cap).min(1.0);
                    schedule_edge(e, front_peek.earliest_exit_t, t, &mut scheduled_t, &mut wheel);
                    continue;
                }

                flow_budget[e] = (flow_budget[e] + cap).min(1.0 + cap);
                let mut stuck_released_this_tick = false;
                let mut popped_any = false;
                let mut blocked_next: Option<(usize, u32)> = None;

                while flow_budget[e] >= 1.0 {
                    let Some(&front) = queues[e].front() else {
                        break;
                    };
                    if t < front.earliest_exit_t {
                        flow_budget[e] = flow_budget[e].min(1.0);
                        break;
                    }

                    let ci = front.car_idx as usize;
                    let next_idx = front.path_idx + 1;

                    if next_idx >= front.path_end {
                        let veh = queues[e].pop_front().unwrap();
                        q_len[e] -= 1;
                        popped_any = true;
                        flow_budget[e] -= 1.0;

                        let bin = ((veh.enter_t / BIN_SECONDS) as usize).min(NUM_TIME_BINS - 1);
                        let tt = t.saturating_sub(veh.enter_t).max(1) as f32;
                        let flat = e * NUM_TIME_BINS + bin;
                        edge_bin_tt_sum[flat] += tt;
                        edge_bin_count[flat] += 1;
                        total_vkt_m += edge_len_m[e] as f64;

                        if capture_visual {
                            let vslot = visual_slot[ci];
                            if vslot != u32::MAX {
                                sampled_trajectories[vslot as usize].edges.push((
                                    EdgeId::new(e as u32),
                                    veh.enter_t as f32,
                                    t as f32,
                                ));
                            }
                        }

                        arrival_s[ci] = t;
                        completed_count += 1;
                    } else {
                        let next_e = path_edges[next_idx as usize].as_usize();
                        let has_space = q_len[next_e] < storage_cap[next_e];
                        let mut blocked_since_val = front.blocked_since_t;
                        let is_stuck = if has_space {
                            false
                        } else {
                            if blocked_since_val == u32::MAX {
                                blocked_since_val = t;
                                if let Some(f_mut) = queues[e].front_mut() {
                                    f_mut.blocked_since_t = t;
                                }
                            }
                            !stuck_released_this_tick
                                && t.saturating_sub(blocked_since_val) >= eff_stuck_s[next_e]
                        };

                        if has_space || is_stuck {
                            let veh = queues[e].pop_front().unwrap();
                            q_len[e] -= 1;
                            popped_any = true;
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
                            total_vkt_m += edge_len_m[e] as f64;

                            if capture_visual {
                                let vslot = visual_slot[ci];
                                if vslot != u32::MAX {
                                    sampled_trajectories[vslot as usize].edges.push((
                                        EdgeId::new(e as u32),
                                        veh.enter_t as f32,
                                        t as f32,
                                    ));
                                }
                            }

                            let next_was_empty = q_len[next_e] == 0;
                            let next_exit_t = t + ff_ticks[next_e];
                            queues[next_e].push_back(QueuedVehicle {
                                car_idx: veh.car_idx,
                                path_idx: next_idx,
                                path_end: veh.path_end,
                                enter_t: t,
                                earliest_exit_t: next_exit_t,
                                blocked_since_t: u32::MAX,
                            });
                            q_len[next_e] += 1;
                            if next_was_empty {
                                schedule_edge(
                                    next_e,
                                    next_exit_t,
                                    t,
                                    &mut scheduled_t,
                                    &mut wheel,
                                );
                            }
                        } else {
                            flow_budget[e] = flow_budget[e].min(1.0);
                            blocked_next = Some((next_e, blocked_since_val));
                            break;
                        }
                    }
                }

                // If `e` popped any vehicle, wake both deferred origins AND upstream blocked links!
                if popped_any {
                    blocked_target[e] = u32::MAX;
                    if q_len[e] < storage_cap[e] {
                        if !deferred_by_edge[e].is_empty() && !in_wake_deferred[e] {
                            in_wake_deferred[e] = true;
                            wake_deferred.push(e);
                        }
                        if !blocked_on[e].is_empty() {
                            for u_raw in blocked_on[e].drain(..) {
                                let u = u_raw as usize;
                                if blocked_target[u] == e as u32 {
                                    blocked_target[u] = u32::MAX;
                                    if q_len[u] > 0 {
                                        schedule_edge(u, t + 1, t, &mut scheduled_t, &mut wheel);
                                    }
                                }
                            }
                        }
                    }
                }

                // Schedule edge `e`'s exact next wakeup tick (zero idle-tick polling!)
                if q_len[e] > 0 {
                    let front = *queues[e].front().unwrap();
                    if t < front.earliest_exit_t {
                        schedule_edge(e, front.earliest_exit_t, t, &mut scheduled_t, &mut wheel);
                    } else if flow_budget[e] < 1.0 {
                        let needed = (1.0 - flow_budget[e]).max(0.0);
                        let dt = ((needed / cap).floor() as u32).max(1);
                        schedule_edge(e, t + dt, t, &mut scheduled_t, &mut wheel);
                    } else if let Some((next_e, blocked_since)) = blocked_next {
                        if blocked_target[e] != next_e as u32 {
                            blocked_target[e] = next_e as u32;
                            blocked_on[next_e].push(e as u32);
                        }
                        let stuck_wake = blocked_since.saturating_add(eff_stuck_s[next_e]);
                        schedule_edge(e, stuck_wake.max(t + 1), t, &mut scheduled_t, &mut wheel);
                    } else {
                        schedule_edge(e, t + 1, t, &mut scheduled_t, &mut wheel);
                    }
                } else {
                    blocked_target[e] = u32::MAX;
                }
            }
        }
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

    let active_at_midnight = in_queues + deferred_total;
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
