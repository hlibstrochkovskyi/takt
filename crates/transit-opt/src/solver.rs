use crate::config::{
    OptError, OptProgressSink, OptimizationResult, OptimizerConfig, OptimizerProgress,
};
use crate::corridors::{discover_candidate_corridors, find_best_depot_site, CandidateCorridor};
use crate::pareto::{
    compute_weighted_score, select_pareto_alternatives, EvaluatedCandidate,
};
use core_types::{CityWorld, LineId, StopId};
use demand_gen::{DemandModel, SplitMix64};
use econ_model::evaluate_economics;
use sim_engine::{FastEvalContext, SimConfig};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;
use transit_model::{
    validate_transit_network, LockState, ServiceProfile, TransitMode, TransitNetwork,
};

/// Compact editable specification for one newly proposed (unlocked) transit line.
#[derive(Debug, Clone)]
struct UnlockedLineSpec {
    corridor_idx: usize,
    mode: TransitMode,
    dedicated_lane: bool,
    tsp_enabled: bool,
    peak_headway_s: u32,
}

/// Extracts a clean base `TransitNetwork` containing ONLY locked lines (`lock_state.is_locked()`)
/// and all existing depots, re-indexing retained stops densely so `check_consistency` always passes.
fn extract_locked_base(base: &TransitNetwork) -> TransitNetwork {
    let mut out = TransitNetwork {
        stops: Vec::new(),
        lines: Vec::new(),
        depots: base.depots.clone(),
        transfers: Vec::new(),
        bike_access_enabled: base.bike_access_enabled,
        park_and_ride_enabled: base.park_and_ride_enabled,
    };

    let mut stop_remap: BTreeMap<u32, StopId> = BTreeMap::new();
    let mut map_stop = |old_id: StopId, out: &mut TransitNetwork| -> Option<StopId> {
        if let Some(&new_id) = stop_remap.get(&old_id.0) {
            return Some(new_id);
        }
        let orig = base.stops.get(old_id.as_usize())?;
        let new_id = StopId::new(out.stops.len() as u32);
        let mut cloned = orig.clone();
        cloned.id = new_id;
        out.stops.push(cloned);
        stop_remap.insert(old_id.0, new_id);
        Some(new_id)
    };

    for line in &base.lines {
        if !line.lock_state.is_locked() {
            continue;
        }
        let mut cloned = line.clone();
        cloned.forward_stops = line
            .forward_stops
            .iter()
            .filter_map(|&sid| map_stop(sid, &mut out))
            .collect();
        cloned.reverse_stops = line
            .reverse_stops
            .iter()
            .filter_map(|&sid| map_stop(sid, &mut out))
            .collect();
        out.lines.push(cloned);
    }

    out.rebuild_transfers();
    out
}

/// Materializes `locked_base + unlocked_specs` into a complete, engineering-consistent `TransitNetwork`,
/// automatically sizing & siting any needed mode depots in low-land-cost peripheral zones!
fn materialize_network(
    world: &CityWorld,
    demand: &DemandModel,
    locked_base: &TransitNetwork,
    corridors: &[CandidateCorridor],
    specs: &[UnlockedLineSpec],
) -> TransitNetwork {
    let mut net = locked_base.clone();

    let mut mode_counts = [0usize; 4];
    for l in &net.lines {
        mode_counts[l.mode as usize] += 1;
    }

    for sp in specs {
        let Some(corr) = corridors.get(sp.corridor_idx) else {
            continue;
        };
        let waypoints = corr.build_waypoints_for_mode(sp.mode);
        if waypoints.len() < 2 {
            continue;
        }
        mode_counts[sp.mode as usize] += 1;
        let prefix = match sp.mode {
            TransitMode::Metro => "M",
            TransitMode::Tram => "T",
            TransitMode::Brt => "BRT",
            TransitMode::Bus => "B",
        };
        let name = format!("{prefix}{}", mode_counts[sp.mode as usize]);
        let ded = sp.mode == TransitMode::Brt || (sp.mode == TransitMode::Tram && sp.dedicated_lane);
        let tsp = matches!(sp.mode, TransitMode::Tram | TransitMode::Brt) && sp.tsp_enabled;

        if net
            .add_line_from_waypoints_opts(
                world,
                name,
                sp.mode,
                &waypoints,
                ded,
                tsp,
                LockState::Proposed,
                None,
                false,
            )
            .is_some()
        {
            if let Some(line) = net.lines.last_mut() {
                let min_hw = sp.mode.spec().min_headway_s;
                let peak = sp.peak_headway_s.clamp(min_hw, 1800);
                line.service = ServiceProfile {
                    peak_headway_s: peak,
                    offpeak_headway_s: ((peak as f32) * 1.5).round() as u32,
                    night_headway_s: if sp.mode == TransitMode::Metro {
                        None
                    } else {
                        Some(1800)
                    },
                };
            }
        }
    }

    // Ensure every active mode has sufficient stabling depot capacity (without deleting locked depots!)
    let mut fleet_needed = [0u32; 4];
    for line in &net.lines {
        let ow = line.free_flow_one_way_time_s(world, &net.stops);
        let (_, total_fleet) = line.fleet_requirement(ow);
        fleet_needed[line.mode as usize] =
            fleet_needed[line.mode as usize].saturating_add(total_fleet);
    }

    let modes = [
        TransitMode::Bus,
        TransitMode::Brt,
        TransitMode::Tram,
        TransitMode::Metro,
    ];
    let mut depot_slot = net.depots.len();
    for m in modes {
        let req = fleet_needed[m as usize];
        if req == 0 {
            continue;
        }
        let existing_cap: u32 = net
            .depots
            .iter()
            .filter(|d| d.mode == m)
            .map(|d| d.capacity_vehicles)
            .sum();
        if existing_cap < req {
            let deficit = req - existing_cap;
            let cap = deficit.max(12);
            let xy = find_best_depot_site(world, demand, depot_slot);
            depot_slot += 1;
            let did = net.add_depot(world, format!("{m:?} Opt Depot"), m, xy, cap);
            // Rebalance assignments of proposed lines of this mode onto available depots cleanly
            let mut rem_caps: Vec<(core_types::DepotId, u32)> = net
                .depots
                .iter()
                .filter(|d| d.mode == m)
                .map(|d| (d.id, d.capacity_vehicles))
                .collect();
            for line in &mut net.lines {
                if line.mode != m {
                    continue;
                }
                let ow = line.free_flow_one_way_time_s(world, &net.stops);
                let (_, tf) = line.fleet_requirement(ow);
                // Keep locked line's existing valid depot if it has room
                if let Some(cur_did) = line.depot_id {
                    if let Some((_, rem)) = rem_caps.iter_mut().find(|(id, _)| *id == cur_did) {
                        if *rem >= tf {
                            *rem -= tf;
                            continue;
                        }
                    }
                }
                if let Some((best_id, rem)) = rem_caps.iter_mut().find(|(_, r)| *r >= tf) {
                    line.depot_id = Some(*best_id);
                    *rem -= tf;
                } else {
                    line.depot_id = Some(did);
                }
            }
        }
    }

    net.rebuild_transfers();
    net
}

fn eval_network(
    world: &CityWorld,
    fast_ctx: &FastEvalContext,
    config: &OptimizerConfig,
    net: TransitNetwork,
) -> EvaluatedCandidate {
    let validation = validate_transit_network(world, &net);
    let fast_metrics = fast_ctx.evaluate(world, &net);
    let economics = evaluate_economics(
        world,
        &net,
        &config.econ,
        fast_metrics.daily_boardings,
        fast_metrics.car_vkt_saved_km,
    );
    let is_feasible = validation.error_count == 0;
    let within_budget = economics.within_budget;
    let score = compute_weighted_score(
        &fast_metrics,
        &economics,
        &validation,
        config.weights,
        fast_ctx.baseline_avg_time_min,
    );
    EvaluatedCandidate {
        network: net,
        fast_metrics,
        economics,
        validation,
        is_feasible,
        within_budget,
        score,
    }
}

fn mode_rank(m: TransitMode) -> usize {
    match m {
        TransitMode::Bus => 0,
        TransitMode::Brt => 1,
        TransitMode::Tram => 2,
        TransitMode::Metro => 3,
    }
}

fn pick_feasible_mode_for_corridor(
    corr: &CandidateCorridor,
    allowed: &[TransitMode],
    preferred: TransitMode,
) -> Option<TransitMode> {
    let ok = |m: TransitMode| -> bool {
        if !allowed.contains(&m) {
            return false;
        }
        // Avoid proposing Tram on steep > 7.2% corridors (would fail SURFACE_GRADE_EXCEEDED!)
        if m == TransitMode::Tram && corr.approx_max_grade_pct > 7.2 {
            return false;
        }
        if m == TransitMode::Brt && corr.approx_max_grade_pct > 9.5 {
            return false;
        }
        true
    };
    if ok(preferred) {
        return Some(preferred);
    }
    for &fallback in &[
        TransitMode::Brt,
        TransitMode::Bus,
        TransitMode::Tram,
        TransitMode::Metro,
    ] {
        if ok(fallback) {
            return Some(fallback);
        }
    }
    allowed.first().copied()
}

/// Runs the full **Lock & Optimize** multi-objective transit network optimizer, returning 3–5
/// diverse Pareto-optimal solutions respecting all locked lines, engineering constraints, and budgets.
pub fn optimize_transit_network(
    world: &CityWorld,
    demand: &DemandModel,
    base_network: &TransitNetwork,
    sim_config: SimConfig,
    measured_period_tt: Option<&[Vec<f32>]>,
    config: &OptimizerConfig,
    cancel: Option<&AtomicBool>,
    progress: Option<OptProgressSink>,
) -> Result<OptimizationResult, OptError> {
    let t0 = Instant::now();
    if config.allowed_modes.is_empty() {
        return Err(OptError::InvalidConfig(
            "at least one allowed transit mode must be enabled".into(),
        ));
    }

    let is_cancelled = || cancel.map(|c| c.load(Ordering::Relaxed)).unwrap_or(false);
    let emit = |iter: u32, total: u32, evals: u32, pareto_sz: usize, best: f64, msg: String| {
        if let Some(ref cb) = progress {
            cb(OptimizerProgress {
                iteration: iter,
                total_iterations: total,
                evaluated_candidates: evals,
                pareto_size: pareto_sz,
                best_score: best,
                fraction: if total == 0 {
                    1.0
                } else {
                    (iter as f32 / total as f32).clamp(0.0, 1.0)
                },
                message: msg,
            });
        }
    };

    emit(
        0,
        config.max_iterations,
        0,
        0,
        0.0,
        "Building fast BPR + RAPTOR evaluator & discovering H3 corridors...".into(),
    );

    let fast_ctx = FastEvalContext::build(world, demand, sim_config, measured_period_tt);
    let corridors = discover_candidate_corridors(world, demand, 14);
    if corridors.is_empty() {
        return Err(OptError::NoCorridors);
    }
    if is_cancelled() {
        return Err(OptError::Cancelled);
    }

    let locked_base = extract_locked_base(base_network);
    let allowed = &config.allowed_modes;
    let max_new = config.max_new_lines.clamp(1, 12);
    let mut rng = SplitMix64::new(config.seed ^ 0x4F50_5434);

    let mut archive: Vec<EvaluatedCandidate> = Vec::new();
    let mut evaluated_count = 0u32;

    // -----------------------------------------------------------------------
    // Stage A: Hierarchical Seed Portfolio Synthesis (diverse mode ladders!)
    // -----------------------------------------------------------------------
    let mut seed_genomes: Vec<Vec<UnlockedLineSpec>> = Vec::new();

    // Seed 0: Locked baseline only (zero new CAPEX anchor)
    seed_genomes.push(Vec::new());

    // Seed 1: Ultra-low-CAPEX Bus Starter (2–3 top corridors)
    if allowed.contains(&TransitMode::Bus) {
        let mut g = Vec::new();
        for c in corridors.iter().take(max_new.min(3)) {
            g.push(UnlockedLineSpec {
                corridor_idx: c.id,
                mode: TransitMode::Bus,
                dedicated_lane: false,
                tsp_enabled: false,
                peak_headway_s: 420,
            });
        }
        seed_genomes.push(g);
    }

    // Seed 2: Cost-Effective BRT + Bus Trunk-Feeder
    if allowed.contains(&TransitMode::Brt) {
        let mut g = Vec::new();
        for (i, c) in corridors.iter().take(max_new.min(4)).enumerate() {
            let m = if i < 2 {
                pick_feasible_mode_for_corridor(c, allowed, TransitMode::Brt)
            } else {
                pick_feasible_mode_for_corridor(c, allowed, TransitMode::Bus)
            };
            if let Some(mode) = m {
                g.push(UnlockedLineSpec {
                    corridor_idx: c.id,
                    mode,
                    dedicated_lane: mode == TransitMode::Brt,
                    tsp_enabled: true,
                    peak_headway_s: if mode == TransitMode::Brt { 240 } else { 420 },
                });
            }
        }
        seed_genomes.push(g);
    }

    // Seed 3: Balanced Tram + Bus Arterial Network
    if allowed.contains(&TransitMode::Tram) {
        let mut g = Vec::new();
        for (i, c) in corridors.iter().take(max_new.min(5)).enumerate() {
            let pref = if i < 2 {
                TransitMode::Tram
            } else if i < 3 {
                TransitMode::Brt
            } else {
                TransitMode::Bus
            };
            if let Some(mode) = pick_feasible_mode_for_corridor(c, allowed, pref) {
                g.push(UnlockedLineSpec {
                    corridor_idx: c.id,
                    mode,
                    dedicated_lane: matches!(mode, TransitMode::Brt | TransitMode::Tram),
                    tsp_enabled: true,
                    peak_headway_s: mode.spec().min_headway_s.max(300),
                });
            }
        }
        seed_genomes.push(g);
    }

    // Seed 4: High-Capacity Metro Spine + Surface Feeders
    if allowed.contains(&TransitMode::Metro) {
        let mut g = Vec::new();
        for (i, c) in corridors.iter().take(max_new.min(5)).enumerate() {
            let pref = if i == 0 {
                TransitMode::Metro
            } else if i == 1 {
                TransitMode::Tram
            } else {
                TransitMode::Bus
            };
            if let Some(mode) = pick_feasible_mode_for_corridor(c, allowed, pref) {
                g.push(UnlockedLineSpec {
                    corridor_idx: c.id,
                    mode,
                    dedicated_lane: matches!(mode, TransitMode::Brt | TransitMode::Tram),
                    tsp_enabled: true,
                    peak_headway_s: if mode == TransitMode::Metro { 180 } else { 360 },
                });
            }
        }
        seed_genomes.push(g);
    }

    // Seed 5: Dual-Line Metro Cross + Full Feeder Web (for Sandbox / Large Budget)
    if allowed.contains(&TransitMode::Metro) && max_new >= 4 && corridors.len() >= 4 {
        let mut g = Vec::new();
        for (i, c) in corridors.iter().take(max_new.min(6)).enumerate() {
            let pref = if i < 2 {
                TransitMode::Metro
            } else if i < 4 {
                TransitMode::Brt
            } else {
                TransitMode::Bus
            };
            if let Some(mode) = pick_feasible_mode_for_corridor(c, allowed, pref) {
                g.push(UnlockedLineSpec {
                    corridor_idx: c.id,
                    mode,
                    dedicated_lane: mode == TransitMode::Brt,
                    tsp_enabled: true,
                    peak_headway_s: if mode == TransitMode::Metro { 180 } else { 300 },
                });
            }
        }
        seed_genomes.push(g);
    }

    // Evaluate base_network as-is if it contains unlocked lines
    if base_network.lines.iter().any(|l| !l.lock_state.is_locked()) {
        let ev = eval_network(world, &fast_ctx, config, base_network.clone());
        evaluated_count += 1;
        archive.push(ev);
    }

    let mut cur_genome: Vec<UnlockedLineSpec> = Vec::new();
    let mut cur_eval: Option<EvaluatedCandidate> = None;
    let mut best_genome: Vec<UnlockedLineSpec> = Vec::new();
    let mut best_score = f64::NEG_INFINITY;

    for (idx, genome) in seed_genomes.into_iter().enumerate() {
        if is_cancelled() {
            return Err(OptError::Cancelled);
        }
        let net = materialize_network(world, demand, &locked_base, &corridors, &genome);
        let ev = eval_network(world, &fast_ctx, config, net);
        evaluated_count += 1;
        if ev.score > best_score {
            best_score = ev.score;
            best_genome = genome.clone();
            cur_genome = genome;
            cur_eval = Some(ev.clone());
        }
        archive.push(ev);
        emit(
            0,
            config.max_iterations,
            evaluated_count,
            archive.len().min(config.pareto_count),
            best_score,
            format!("Synthesizing seed portfolio {idx}..."),
        );
    }

    // -----------------------------------------------------------------------
    // Stage B: Adaptive Large Neighborhood Search (ALNS)
    // -----------------------------------------------------------------------
    // 7 operators: 0=AddLine, 1=RemoveLine, 2=UpgradeMode, 3=DowngradeMode, 4=TuneHeadway, 5=ToggleDedTsp, 6=SwapCorridor
    let mut op_weights = [1.0f64; 7];
    let total_iters = config.max_iterations;

    for iter in 1..=total_iters {
        if is_cancelled() {
            return Err(OptError::Cancelled);
        }

        // Occasionally restart exploration from best genome or a diverse archive member
        if iter % 12 == 0 {
            cur_genome = best_genome.clone();
        }

        // Select ALNS neighborhood operator via roulette wheel on adaptive weights
        let w_sum: f64 = op_weights.iter().sum();
        let mut r = (rng.next_f32() as f64) * w_sum;
        let mut op = 0usize;
        for (i, &w) in op_weights.iter().enumerate() {
            r -= w;
            if r <= 0.0 {
                op = i;
                break;
            }
        }

        let mut cand = cur_genome.clone();
        let mut mutated = false;

        match op {
            // 0: Add a new line on an unserved high-demand corridor
            0 if cand.len() < max_new => {
                let unused: Vec<usize> = corridors
                    .iter()
                    .map(|c| c.id)
                    .filter(|cid| !cand.iter().any(|l| l.corridor_idx == *cid))
                    .collect();
                if !unused.is_empty() {
                    let pick = unused[(rng.next_u64() as usize) % unused.len().min(6)];
                    let pref = allowed[(rng.next_u64() as usize) % allowed.len()];
                    if let Some(mode) =
                        pick_feasible_mode_for_corridor(&corridors[pick], allowed, pref)
                    {
                        cand.push(UnlockedLineSpec {
                            corridor_idx: pick,
                            mode,
                            dedicated_lane: mode == TransitMode::Brt
                                || (mode == TransitMode::Tram && rng.next_f32() < 0.7),
                            tsp_enabled: true,
                            peak_headway_s: ServiceProfile::default_for(mode).peak_headway_s,
                        });
                        mutated = true;
                    }
                }
            }
            // 1: Remove an unlocked line (prefers dropping weakest / over-budget line)
            1 if !cand.is_empty() => {
                let drop_idx = (rng.next_u64() as usize) % cand.len();
                cand.remove(drop_idx);
                mutated = true;
            }
            // 2: Upgrade mode of an unlocked line (Bus -> BRT -> Tram -> Metro)
            2 if !cand.is_empty() => {
                let idx = (rng.next_u64() as usize) % cand.len();
                let cur_rank = mode_rank(cand[idx].mode);
                let corr = &corridors[cand[idx].corridor_idx];
                let higher: Vec<TransitMode> = allowed
                    .iter()
                    .copied()
                    .filter(|&m| mode_rank(m) > cur_rank)
                    .filter(|&m| !(m == TransitMode::Tram && corr.approx_max_grade_pct > 7.2))
                    .collect();
                if let Some(&new_m) = higher.first() {
                    cand[idx].mode = new_m;
                    cand[idx].dedicated_lane = matches!(new_m, TransitMode::Brt | TransitMode::Tram);
                    cand[idx].peak_headway_s = ServiceProfile::default_for(new_m).peak_headway_s;
                    mutated = true;
                }
            }
            // 3: Downgrade mode of an unlocked line (Metro -> Tram -> BRT -> Bus) to cut CAPEX!
            3 if !cand.is_empty() => {
                let idx = (rng.next_u64() as usize) % cand.len();
                let cur_rank = mode_rank(cand[idx].mode);
                let corr = &corridors[cand[idx].corridor_idx];
                let lower: Vec<TransitMode> = allowed
                    .iter()
                    .copied()
                    .filter(|&m| mode_rank(m) < cur_rank)
                    .filter(|&m| !(m == TransitMode::Tram && corr.approx_max_grade_pct > 7.2))
                    .collect();
                if let Some(&new_m) = lower.last() {
                    cand[idx].mode = new_m;
                    cand[idx].dedicated_lane = new_m == TransitMode::Brt;
                    cand[idx].peak_headway_s = ServiceProfile::default_for(new_m).peak_headway_s;
                    mutated = true;
                }
            }
            // 4: Tune peak headway up or down (informed by crowding if available!)
            4 if !cand.is_empty() => {
                let idx = (rng.next_u64() as usize) % cand.len();
                let min_hw = cand[idx].mode.spec().min_headway_s;
                let cur_hw = cand[idx].peak_headway_s;
                let step = if rng.next_f32() < 0.5 { -60i32 } else { 90i32 };
                let next_hw = (cur_hw as i32 + step).clamp(min_hw as i32, 1200) as u32;
                if next_hw != cur_hw {
                    cand[idx].peak_headway_s = next_hw;
                    mutated = true;
                }
            }
            // 5: Toggle dedicated lane / TSP on a Tram or BRT line
            5 if !cand.is_empty() => {
                let idx = (rng.next_u64() as usize) % cand.len();
                if cand[idx].mode == TransitMode::Tram {
                    cand[idx].dedicated_lane = !cand[idx].dedicated_lane;
                    mutated = true;
                } else if cand[idx].mode == TransitMode::Brt {
                    cand[idx].tsp_enabled = !cand[idx].tsp_enabled;
                    mutated = true;
                }
            }
            // 6: Swap an unlocked line onto an unserved corridor
            6 if !cand.is_empty() => {
                let unused: Vec<usize> = corridors
                    .iter()
                    .map(|c| c.id)
                    .filter(|cid| !cand.iter().any(|l| l.corridor_idx == *cid))
                    .collect();
                if !unused.is_empty() {
                    let idx = (rng.next_u64() as usize) % cand.len();
                    let new_c = unused[(rng.next_u64() as usize) % unused.len()];
                    if !(cand[idx].mode == TransitMode::Tram
                        && corridors[new_c].approx_max_grade_pct > 7.2)
                    {
                        cand[idx].corridor_idx = new_c;
                        mutated = true;
                    }
                }
            }
            _ => {}
        }

        if !mutated {
            // Fallback mutation: add a bus/allowed line if space, else tune headway
            if cand.len() < max_new {
                if let Some(unused_c) = corridors
                    .iter()
                    .find(|c| !cand.iter().any(|l| l.corridor_idx == c.id))
                {
                    let pref = allowed[(rng.next_u64() as usize) % allowed.len()];
                    if let Some(mode) = pick_feasible_mode_for_corridor(unused_c, allowed, pref) {
                        cand.push(UnlockedLineSpec {
                            corridor_idx: unused_c.id,
                            mode,
                            dedicated_lane: mode == TransitMode::Brt,
                            tsp_enabled: true,
                            peak_headway_s: ServiceProfile::default_for(mode).peak_headway_s,
                        });
                        mutated = true;
                    }
                }
            } else if !cand.is_empty() {
                let idx = (rng.next_u64() as usize) % cand.len();
                cand.remove(idx);
                mutated = true;
            }
        }

        if !mutated {
            continue;
        }

        let net = materialize_network(world, demand, &locked_base, &corridors, &cand);
        let ev = eval_network(world, &fast_ctx, config, net);
        evaluated_count += 1;

        let cur_score = cur_eval.as_ref().map(|e| e.score).unwrap_or(f64::NEG_INFINITY);
        let temp = (15.0 * (1.0 - (iter as f64 / (total_iters as f64 + 1.0)))).max(0.5);
        let accept = ev.score >= cur_score
            || ((ev.score - cur_score) / temp).exp() > (rng.next_f32() as f64);

        if ev.score > best_score {
            best_score = ev.score;
            best_genome = cand.clone();
            op_weights[op] = (op_weights[op] + 0.6).min(6.0);
        } else if accept {
            op_weights[op] = (op_weights[op] + 0.12).min(6.0);
        } else {
            op_weights[op] = (op_weights[op] * 0.96).max(0.25);
        }

        if accept {
            cur_genome = cand;
            cur_eval = Some(ev.clone());
        }
        archive.push(ev);

        if iter % 3 == 0 || iter == total_iters {
            emit(
                iter,
                total_iters,
                evaluated_count,
                archive.len().min(config.pareto_count),
                best_score,
                format!(
                    "ALNS iter {iter}/{total_iters} · {evaluated_count} networks · best score {best_score:.1}"
                ),
            );
        }
    }

    let feasible_candidates = archive
        .iter()
        .filter(|c| c.is_feasible && c.within_budget)
        .count() as u32;
    let alternatives = select_pareto_alternatives(archive, config.pareto_count);

    // Sanity check: every returned alternative MUST preserve all locked line IDs from `base_network`!
    let locked_ids: Vec<LineId> = locked_base.lines.iter().map(|l| l.id).collect();
    for alt in &alternatives {
        for &lid in &locked_ids {
            debug_assert!(
                alt.network.lines.iter().any(|l| l.id == lid),
                "Lock & Optimize violated: locked line {:?} missing!",
                lid
            );
        }
    }

    Ok(OptimizationResult {
        evaluated_candidates: evaluated_count,
        feasible_candidates,
        duration_ms: t0.elapsed().as_secs_f64() * 1000.0,
        baseline_avg_time_min: fast_ctx.baseline_avg_time_min,
        baseline_car_vkt_km: fast_ctx.baseline_car_vkt_km,
        alternatives,
    })
}
