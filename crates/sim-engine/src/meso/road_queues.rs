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
    /// Flat `[edge * NUM_TIME_BINS + bin]` sum of realized traversal times (seconds).
    pub edge_bin_tt_sum: Vec<f32>,
    /// Flat `[edge * NUM_TIME_BINS + bin]` count of vehicle exits (unscaled simulated vehicles).
    pub edge_bin_count: Vec<u32>,
    /// Visually sampled car trajectories recorded during this run.
    pub sampled_trajectories: Vec<SampledTrajectory>,
}

#[derive(Debug, Clone, Copy)]
struct QueuedVehicle {
    car_idx: u32,
    path_pos: u16,
    enter_t: u32,
    earliest_exit_t: u32,
    blocked_since_t: u32,
}

/// Runs a 24-hour (`0..86400` 1-second integer ticks) sparse active-edge spatial FIFO queue
/// simulation with physical upstream spillback and anti-gridlock `stuck_time_s` timeout.
pub fn run_spatial_fifo_queues(
    graph: &RoadGraph,
    free_flow_s: &[f32],
    batch: &RoutedCarBatch,
    agent_scale: u16,
    stuck_time_s: u32,
    capture_visual: bool,
) -> Result<QueueRunResult, SimError> {
    let num_edges = graph.num_edges();
    let num_cars = batch.trip_indices.len();
    let scale = (agent_scale.max(1)) as f32;

    // Precompute edge storage capacity (vehicles) and outflow capacity (vehicles / second)
    let mut storage_cap = vec![1u32; num_edges];
    let mut flow_cap_vps = vec![0.0f32; num_edges];
    let mut ff_ticks = vec![1u32; num_edges];

    for e in 0..num_edges {
        let lanes = (graph.edge_lanes[e].max(1)) as f32;
        let cap_veh = ((graph.edge_length_m[e] * lanes) / (7.5 * scale)).ceil();
        storage_cap[e] = (cap_veh as u32).max(1);

        let vps = graph.edge_outflow_capacity_vps(EdgeId::new(e as u32)) / scale;
        flow_cap_vps[e] = vps.max(0.05); // prevent zero-capacity permanent freeze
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
    let mut flow_budget = vec![0.0f32; num_edges];
    let mut in_active = vec![false; num_edges];
    let mut active_edges: Vec<usize> = Vec::with_capacity(4096);
    let mut next_active: Vec<usize> = Vec::with_capacity(4096);

    // Waiting buffer for vehicles whose very first edge is temporarily at storage capacity
    let mut deferred_entry: VecDeque<(u32, u32)> = VecDeque::new(); // (car_idx, first_wait_t)

    let mut arrival_s = vec![u32::MAX; num_cars];
    let mut completed_count = 0u32;
    let mut gridlock_releases = 0u32;

    let mut edge_bin_tt_sum = vec![0.0f32; num_edges * NUM_TIME_BINS];
    let mut edge_bin_count = vec![0u32; num_edges * NUM_TIME_BINS];

    // Map car_idx -> slot in sampled_trajectories when capture_visual is enabled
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
        // 1. Try injecting deferred origin departures first (FIFO)
        let mut remaining_deferred = deferred_entry.len();
        while remaining_deferred > 0 {
            remaining_deferred -= 1;
            let (ci, wait_since) = deferred_entry.pop_front().unwrap();
            let p0 = batch.path_offsets[ci as usize] as usize;
            let p1 = batch.path_offsets[ci as usize + 1] as usize;
            if p0 == p1 {
                arrival_s[ci as usize] = t;
                completed_count += 1;
                continue;
            }
            let first_e = batch.path_edges[p0].as_usize();
            if (queues[first_e].len() as u32) < storage_cap[first_e]
                || t.saturating_sub(wait_since) >= stuck_time_s
            {
                queues[first_e].push_back(QueuedVehicle {
                    car_idx: ci,
                    path_pos: 0,
                    enter_t: t,
                    earliest_exit_t: t + ff_ticks[first_e],
                    blocked_since_t: u32::MAX,
                });
                if !in_active[first_e] {
                    in_active[first_e] = true;
                    active_edges.push(first_e);
                }
            } else {
                deferred_entry.push_back((ci, wait_since));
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
                if !in_active[first_e] {
                    in_active[first_e] = true;
                    active_edges.push(first_e);
                }
            } else {
                deferred_entry.push_back((ci, t));
            }
        }

        if active_edges.is_empty() {
            continue;
        }

        // 3. Step ONLY active edges (sparse stepping -> near-zero cost during off-peak/night)
        // Sort active_edges by edge ID for 100% deterministic contention resolution at merges!
        active_edges.sort_unstable();
        next_active.clear();

        let mut newly_activated: Vec<usize> = Vec::new();

        for &e in &active_edges {
            if queues[e].is_empty() {
                in_active[e] = false;
                flow_budget[e] = 0.0;
                continue;
            }

            let cap = flow_cap_vps[e];
            flow_budget[e] = (flow_budget[e] + cap).min(cap.max(1.0));

            while flow_budget[e] >= 1.0 {
                let Some(&front) = queues[e].front() else {
                    break;
                };
                if t < front.earliest_exit_t {
                    break;
                }

                let ci = front.car_idx as usize;
                let p0 = batch.path_offsets[ci] as usize;
                let p1 = batch.path_offsets[ci + 1] as usize;
                let next_pos = (front.path_pos as usize) + 1;

                if p0 + next_pos >= p1 {
                    // Vehicle completes its trip at second `t`
                    let veh = queues[e].pop_front().unwrap();
                    flow_budget[e] -= 1.0;

                    let bin = ((veh.enter_t / BIN_SECONDS) as usize).min(NUM_TIME_BINS - 1);
                    let tt = t.saturating_sub(veh.enter_t).max(1) as f32;
                    let flat = e * NUM_TIME_BINS + bin;
                    edge_bin_tt_sum[flat] += tt;
                    edge_bin_count[flat] += 1;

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
                    let is_stuck = if has_space {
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
                        t.saturating_sub(blocked_since) >= stuck_time_s
                    };

                    if has_space || is_stuck {
                        let veh = queues[e].pop_front().unwrap();
                        flow_budget[e] -= 1.0;
                        if is_stuck {
                            gridlock_releases += 1;
                        }

                        let bin = ((veh.enter_t / BIN_SECONDS) as usize).min(NUM_TIME_BINS - 1);
                        let tt = t.saturating_sub(veh.enter_t).max(1) as f32;
                        let flat = e * NUM_TIME_BINS + bin;
                        edge_bin_tt_sum[flat] += tt;
                        edge_bin_count[flat] += 1;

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
                            path_pos: next_pos as u16,
                            enter_t: t,
                            earliest_exit_t: t + ff_ticks[next_e],
                            blocked_since_t: u32::MAX,
                        });
                        if !in_active[next_e] {
                            in_active[next_e] = true;
                            newly_activated.push(next_e);
                        }
                    } else {
                        // Head-of-line FIFO blocking: physical queue spillback!
                        break;
                    }
                }
            }

            if !queues[e].is_empty() {
                next_active.push(e);
            } else {
                in_active[e] = false;
                flow_budget[e] = 0.0;
            }
        }

        next_active.extend_from_slice(&newly_activated);
        std::mem::swap(&mut active_edges, &mut next_active);
    }

    // Count vehicles still en route at midnight (24:00) and verify strict mass conservation!
    let in_queues: u32 = queues.iter().map(|q| q.len() as u32).sum();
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
        edge_bin_tt_sum,
        edge_bin_count,
        sampled_trajectories,
    })
}
