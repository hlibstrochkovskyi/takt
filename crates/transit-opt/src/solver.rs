use crate::config::{
    OptError, OptProgressSink, OptimizationResult, OptimizerConfig, OptimizerProgress, PreviewLine,
};
use crate::corridors::{
    corridor_role_allows_mode, discover_candidate_corridors_with_flows, pick_depot_site_near,
    precompute_depot_sites, CandidateCorridor, CorridorRole, CorridorRouteCache,
};
use crate::pareto::{
    compute_weighted_score, select_pareto_alternatives, EvaluatedCandidate,
};
use core_types::{CityWorld, DepotId, LineId, MetersXY, StopId};
use demand_gen::{DemandModel, SplitMix64};
use econ_model::evaluate_economics;
use rayon::prelude::*;
use sim_engine::{FastEvalContext, SimConfig};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;
use transit_model::{
    validate_transit_network, LockState, ServiceProfile, TransferLink, TransitMode, TransitNetwork,
};

/// Compact editable specification for one newly proposed (unlocked) transit line.
#[derive(Debug, Clone)]
pub(crate) struct UnlockedLineSpec {
    pub(crate) corridor_idx: usize,
    pub(crate) mode: TransitMode,
    pub(crate) dedicated_lane: bool,
    pub(crate) tsp_enabled: bool,
    pub(crate) peak_headway_s: u32,
}

#[derive(Debug, Clone, PartialEq)]
struct LockedLineSnapshot {
    id: LineId,
    mode: TransitMode,
    forward_stops: Vec<StopId>,
    reverse_stops: Vec<StopId>,
    service: ServiceProfile,
    depot_id: Option<DepotId>,
}

#[inline]
fn rng_index(rng: &mut SplitMix64, len: usize) -> usize {
    if len <= 1 {
        0
    } else {
        (rng.next_u64() % (len as u64)) as usize
    }
}

/// Retains ALL locked lines (`ExistingLocked`, `ManualLocked`) AND ALL `ExistingEditable` lines,
/// preserving exact `StopId`s, authored `transfers`, and baseline `depots` without renumbering!
pub(crate) fn extract_retained_base(base: &TransitNetwork) -> TransitNetwork {
    let mut out = TransitNetwork {
        stops: base.stops.clone(),
        lines: base
            .lines
            .iter()
            .filter(|l| l.lock_state.is_locked() || l.lock_state == LockState::ExistingEditable)
            .cloned()
            .collect(),
        depots: base.depots.clone(),
        transfers: base.transfers.clone(),
        bike_access_enabled: base.bike_access_enabled,
        park_and_ride_enabled: base.park_and_ride_enabled,
    };
    let has_existing_lines = out.lines.iter().any(|l| {
        matches!(
            l.lock_state,
            LockState::ExistingLocked | LockState::ExistingEditable
        )
    });
    if has_existing_lines {
        for d in &mut out.depots {
            if out.lines.iter().any(|l| {
                l.depot_id == Some(d.id)
                    && matches!(
                        l.lock_state,
                        LockState::ExistingLocked | LockState::ExistingEditable
                    )
            }) {
                d.is_existing = true;
            }
        }
    }
    out
}

/// Bin-packs newly proposed lines (`idx >= base_line_count`) into existing/new depots
/// and rebuilds transfers while preserving all authored baseline transfers verbatim!
fn finalize_depots_and_transfers(
    world: &CityWorld,
    net: &mut TransitNetwork,
    base_line_count: usize,
    authored_transfers: Vec<TransferLink>,
    depot_sites: &[(f32, MetersXY)],
) {
    let mut rem_cap: BTreeMap<u16, u32> = net
        .depots
        .iter()
        .map(|d| (d.id.0, d.capacity_vehicles))
        .collect();
    for line in &net.lines[..base_line_count] {
        if let Some(did) = line.depot_id {
            let rt = line.round_trip_free_flow_time_s(world, &net.stops);
            let (_, tf) = line.fleet_requirement_from_round_trip(rt);
            if let Some(r) = rem_cap.get_mut(&did.0) {
                *r = r.saturating_sub(tf);
            }
        }
    }

    let mut overflow_by_mode: [Vec<(usize, u32)>; 4] = Default::default();
    for idx in base_line_count..net.lines.len() {
        let mode = net.lines[idx].mode;
        let rt = net.lines[idx].round_trip_free_flow_time_s(world, &net.stops);
        let (_, tf) = net.lines[idx].fleet_requirement_from_round_trip(rt);

        let fitting = net
            .depots
            .iter()
            .find(|d| d.mode == mode && rem_cap.get(&d.id.0).copied().unwrap_or(0) >= tf);
        if let Some(d) = fitting {
            let did = d.id;
            net.lines[idx].depot_id = Some(did);
            if let Some(r) = rem_cap.get_mut(&did.0) {
                *r = r.saturating_sub(tf);
            }
        } else {
            overflow_by_mode[mode as usize].push((idx, tf));
        }
    }

    for (m_idx, items) in overflow_by_mode.iter().enumerate() {
        if items.is_empty() {
            continue;
        }
        let mode = match m_idx {
            0 => TransitMode::Bus,
            1 => TransitMode::Brt,
            2 => TransitMode::Tram,
            _ => TransitMode::Metro,
        };
        let total_needed: u32 = items.iter().map(|(_, tf)| *tf).sum();
        let cap = ((total_needed as f32) * 1.15).ceil().max(10.0) as u32;
        let anchor_xy = items
            .first()
            .and_then(|(li, _)| net.lines[*li].forward_stops.first())
            .and_then(|sid| net.stops.get(sid.as_usize()))
            .map(|s| s.xy)
            .unwrap_or_else(|| MetersXY::new(0.0, 0.0));
        let site = pick_depot_site_near(depot_sites, anchor_xy, m_idx);
        let did = net.add_depot_raw(world, format!("{mode:?} Opt Depot"), mode, site, cap, false);
        for &(li, _) in items {
            net.lines[li].depot_id = Some(did);
        }
    }

    net.rebuild_transfers();
    if !authored_transfers.is_empty() {
        let mut merged: BTreeMap<(u32, u32), TransferLink> = net
            .transfers
            .drain(..)
            .map(|t| ((t.from_stop.0, t.to_stop.0), t))
            .collect();
        for at in authored_transfers {
            merged.insert((at.from_stop.0, at.to_stop.0), at);
        }
        net.transfers = merged.into_values().collect();
    }
}

/// Ultra-fast (~50 µs total) materialization using the pre-routed `CorridorRouteCache` (ZERO A* or SCC!).
pub(crate) fn materialize_network_cached(
    world: &CityWorld,
    retained_base: &TransitNetwork,
    route_cache: &CorridorRouteCache,
    depot_sites: &[(f32, MetersXY)],
    specs: &[UnlockedLineSpec],
) -> (TransitNetwork, Vec<Option<usize>>) {
    let mut net = retained_base.clone();
    let base_line_count = net.lines.len();
    let authored_transfers: Vec<TransferLink> = retained_base.transfers.clone();
    let mut spec_line_map = Vec::with_capacity(specs.len());

    let mut mode_counts = [0usize; 4];
    for l in &net.lines {
        mode_counts[l.mode as usize] += 1;
    }

    for sp in specs {
        let Some(tpl) = route_cache.get(sp.corridor_idx, sp.mode) else {
            spec_line_map.push(None);
            continue;
        };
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
            .add_precomputed_line(
                world,
                name,
                tpl,
                ded,
                tsp,
                LockState::Proposed,
                None,
                None, // Use the same city origin as manual lines and access toggles.
            )
            .is_some()
        {
            let line_idx = net.lines.len() - 1;
            if let Some(line) = net.lines.get_mut(line_idx) {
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
            spec_line_map.push(Some(line_idx));
        } else {
            mode_counts[sp.mode as usize] -= 1;
            spec_line_map.push(None);
        }
    }

    finalize_depots_and_transfers(world, &mut net, base_line_count, authored_transfers, depot_sites);
    (net, spec_line_map)
}

/// Legacy/RL-env materialization without pre-routed cache (preserved for `rl_env.rs` compatibility).
pub(crate) fn materialize_network_mapped(
    world: &CityWorld,
    retained_base: &TransitNetwork,
    corridors: &[CandidateCorridor],
    depot_sites: &[(f32, MetersXY)],
    specs: &[UnlockedLineSpec],
) -> (TransitNetwork, Vec<Option<usize>>) {
    let mut net = retained_base.clone();
    let base_line_count = net.lines.len();
    let authored_transfers: Vec<TransferLink> = retained_base.transfers.clone();
    let mut spec_line_map = Vec::with_capacity(specs.len());

    let mut mode_counts = [0usize; 4];
    for l in &net.lines {
        mode_counts[l.mode as usize] += 1;
    }

    for sp in specs {
        let Some(corr) = corridors.get(sp.corridor_idx) else {
            spec_line_map.push(None);
            continue;
        };
        let waypoints = corr.build_waypoints_for_mode(sp.mode);
        if waypoints.len() < 2 {
            spec_line_map.push(None);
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
            let line_idx = net.lines.len() - 1;
            if let Some(line) = net.lines.get_mut(line_idx) {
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
                line.depot_id = None;
            }
            spec_line_map.push(Some(line_idx));
        } else {
            mode_counts[sp.mode as usize] -= 1;
            spec_line_map.push(None);
        }
    }

    finalize_depots_and_transfers(world, &mut net, base_line_count, authored_transfers, depot_sites);
    (net, spec_line_map)
}

#[allow(dead_code)]
pub(crate) fn materialize_network(
    world: &CityWorld,
    retained_base: &TransitNetwork,
    corridors: &[CandidateCorridor],
    depot_sites: &[(f32, MetersXY)],
    specs: &[UnlockedLineSpec],
) -> TransitNetwork {
    materialize_network_mapped(world, retained_base, corridors, depot_sites, specs).0
}

pub(crate) fn eval_network(
    world: &CityWorld,
    fast_ctx: &FastEvalContext,
    config: &OptimizerConfig,
    net: TransitNetwork,
) -> EvaluatedCandidate {
    eval_network_mode(world, fast_ctx, config, net, false, 0.0)
}

fn eval_network_mode(
    world: &CityWorld,
    fast_ctx: &FastEvalContext,
    config: &OptimizerConfig,
    net: TransitNetwork,
    surrogate_only: bool,
    overlap_penalty: f64,
) -> EvaluatedCandidate {
    let validation = validate_transit_network(world, &net);
    let fast_metrics = if surrogate_only {
        fast_ctx.evaluate_surrogate(world, &net)
    } else {
        fast_ctx.evaluate(world, &net)
    };
    let economics = evaluate_economics(
        world,
        &net,
        &config.econ,
        fast_metrics.served_transit_riders,
        fast_metrics.car_vkt_saved_km,
    );
    let is_feasible = validation.error_count == 0;
    let within_budget = economics.within_budget;
    let score = compute_weighted_score(
        &fast_metrics,
        &economics,
        &validation,
        config.weights,
        if surrogate_only {
            fast_ctx.surrogate_baseline_avg_time_min
        } else {
            fast_ctx.baseline_avg_time_min
        },
    ) - overlap_penalty;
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

fn compute_genome_overlap_penalty(
    specs: &[UnlockedLineSpec],
    route_cache: &CorridorRouteCache,
) -> f64 {
    let mut pen = 0.0f64;
    for i in 0..specs.len() {
        for j in (i + 1)..specs.len() {
            let ov = route_cache.surface_edge_overlap_ratio(
                specs[i].corridor_idx,
                specs[i].mode,
                specs[j].corridor_idx,
                specs[j].mode,
            );
            // Allow healthy trunk convergence (< 42% shared core edges), penalize duplicate parallel lines!
            if ov > 0.42 {
                pen += ((ov - 0.42) as f64) * 18.0;
            }
        }
    }
    pen
}

/// Bound the projected load at unchanged demand, subject to the mode's minimum headway.
fn capacity_headway_s(current: u32, minimum: u32, load: f32) -> u32 {
    let bound = if load > 0.0 {
        (current as f32 * (0.85 / load)).floor() as u32
    } else {
        900
    };
    (bound.min(900) / 30 * 30).max(minimum)
}

/// Tune unlocked lines using Mohring's square-root rule and round to 30-second intervals.
pub(crate) fn apply_mohring_headways(
    world: &CityWorld,
    specs: &mut [UnlockedLineSpec],
    spec_lines: &[Option<usize>],
    eval: &EvaluatedCandidate,
    over_budget: bool,
) -> bool {
    let mut changed = false;
    for (i, sp) in specs.iter_mut().enumerate() {
        let Some(li) = spec_lines.get(i).copied().flatten() else {
            continue;
        };
        let Some(lr) = eval.fast_metrics.line_ridership.get(li) else {
            continue;
        };
        let min_hw = sp.mode.spec().min_headway_s;
        let cur_hw = sp.peak_headway_s.max(min_hw);

        let max_cap_hw = capacity_headway_s(cur_hw, min_hw, lr.peak_load_factor);
        let rt_min = eval
            .network
            .lines
            .get(li)
            .map(|l| {
                (l.round_trip_free_flow_time_s(world, &eval.network.stops) / 60.0)
                    .clamp(10.0, 180.0)
            })
            .unwrap_or(45.0);

        let raw_hw = if lr.peak_load_factor > 0.88 {
            ((cur_hw as f32) * (0.82 / lr.peak_load_factor)).floor() as u32
        } else if lr.daily_boardings < 350 && lr.peak_load_factor < 0.35 {
            900
        } else {
            // Mohring square-root scaling incorporating actual line round-trip cycle time
            // (`cost_per_departure ∝ round_trip_time * mode_cost_factor`)!
            let mode_cost_factor: f32 = match sp.mode {
                TransitMode::Bus => 0.85,
                TransitMode::Brt => 1.0,
                TransitMode::Tram => 1.15,
                TransitMode::Metro => 1.35,
            };
            let cycle_factor = (rt_min / 45.0).sqrt().clamp(0.60, 1.85);
            let budget_mult = if over_budget { 1.25 } else { 1.0 };
            let raw = 540.0 * mode_cost_factor * cycle_factor * budget_mult
                / ((lr.daily_boardings as f32) / 2500.0)
                    .sqrt()
                    .clamp(0.45, 3.0);
            raw.round() as u32
        };

        // Round the target to the nearest 30 s, but always round the capacity limit down.
        let quantized = (((raw_hw + 15) / 30) * 30).min(max_cap_hw).max(min_hw);
        if quantized != cur_hw {
            sp.peak_headway_s = quantized;
            changed = true;
        }
    }
    changed
}

fn mode_rank(m: TransitMode) -> usize {
    match m {
        TransitMode::Bus => 0,
        TransitMode::Brt => 1,
        TransitMode::Tram => 2,
        TransitMode::Metro => 3,
    }
}

pub(crate) fn corridor_supports_mode(corr: &CandidateCorridor, mode: TransitMode) -> bool {
    if !corridor_role_allows_mode(corr.role, mode) {
        return false;
    }
    match mode {
        TransitMode::Tram => corr.approx_max_grade_pct <= 7.2,
        TransitMode::Brt => corr.approx_max_grade_pct <= 9.5,
        TransitMode::Bus | TransitMode::Metro => true,
    }
}

fn pick_cached_mode(
    corridor_idx: usize,
    route_cache: &CorridorRouteCache,
    allowed_sorted: &[TransitMode],
    preferred: TransitMode,
) -> Option<TransitMode> {
    if allowed_sorted.contains(&preferred) && route_cache.supports(corridor_idx, preferred) {
        return Some(preferred);
    }
    for &fallback in &[
        TransitMode::Tram,
        TransitMode::Brt,
        TransitMode::Bus,
        TransitMode::Metro,
    ] {
        if allowed_sorted.contains(&fallback) && route_cache.supports(corridor_idx, fallback) {
            return Some(fallback);
        }
    }
    None
}

/// Runs the full **Lock & Optimize** multi-objective transit network optimizer, returning diverse
/// engineering-feasible, within-budget Pareto-optimal solutions while strictly preserving locked
/// lines, existing editable service, and authored transfer links.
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
    optimize_transit_network_with_policy(
        world,
        demand,
        base_network,
        sim_config,
        measured_period_tt,
        config,
        None,
        cancel,
        progress,
    )
}

/// Next-Gen Hybrid RL + Batch-Parallel TNDP ALNS Optimizer:
/// 1. Discovers urban arterial gravity hubs & 48 clean hub-anchored corridors (0..6 RL-stable)
/// 2. Pre-routes & validates ALL `(corridor, mode)` geometries ONCE in parallel (zero A* in ALNS!)
/// 3. Synthesizes rich European Tram/Bus/BRT/Metro pulse-hub seed portfolios (+ optional ONNX RL seeds)
/// 4. Runs Batch-Parallel Rayon ALNS with Demand-Guided Add, Mohring Headways, Capacity-Driven Modes,
///    and Edge-Overlap Control on a fast 3-period surrogate
/// 5. Re-verifies Top-24 diverse elite networks on the exact full-day 6-period `FastEval` before
///    NSGA-II 5-objective Pareto extraction!
#[allow(clippy::too_many_arguments)]
pub fn optimize_transit_network_with_policy(
    world: &CityWorld,
    demand: &DemandModel,
    base_network: &TransitNetwork,
    sim_config: SimConfig,
    measured_period_tt: Option<&[Vec<f32>]>,
    config: &OptimizerConfig,
    policy: Option<&crate::policy::MlpPolicy>,
    cancel: Option<&AtomicBool>,
    progress: Option<OptProgressSink>,
) -> Result<OptimizationResult, OptError> {
    let t0 = Instant::now();
    let is_cancelled = || cancel.map(|c| c.load(Ordering::Relaxed)).unwrap_or(false);
    if is_cancelled() {
        return Err(OptError::Cancelled);
    }
    if config.allowed_modes.is_empty() {
        return Err(OptError::InvalidConfig(
            "at least one allowed transit mode must be enabled".into(),
        ));
    }
    if let Some(pol) = policy {
        pol.validate()?;
    }
    base_network
        .check_consistency(world)
        .map_err(|e| OptError::InvalidConfig(format!("inconsistent base network: {e}")))?;

    let mut allowed: Vec<TransitMode> = config.allowed_modes.clone();
    allowed.sort_by_key(|&m| mode_rank(m));
    allowed.dedup();

    let extract_preview = |net: &TransitNetwork| -> Vec<PreviewLine> {
        net.lines
            .iter()
            .filter_map(|l| {
                let path_xy: Vec<[f32; 2]> = l
                    .forward_stops
                    .iter()
                    .filter_map(|sid| net.stops.get(sid.as_usize()).map(|s| [s.xy.x, s.xy.y]))
                    .collect();
                if path_xy.len() < 2 {
                    return None;
                }
                Some(PreviewLine {
                    name: l.name.clone(),
                    mode: l.mode,
                    color: l.color,
                    path_xy,
                })
            })
            .collect()
    };

    let mut last_preview_emit = Instant::now() - std::time::Duration::from_secs(1);
    let mut emit = |iter: u32,
                    total: u32,
                    evals: u32,
                    pareto_sz: usize,
                    best: f64,
                    msg: String,
                    preview_net: Option<&TransitNetwork>| {
        if let Some(ref cb) = progress {
            let preview_lines = preview_net.and_then(|net| {
                if last_preview_emit.elapsed() >= std::time::Duration::from_millis(220)
                    || iter == total
                {
                    last_preview_emit = Instant::now();
                    Some(extract_preview(net))
                } else {
                    None
                }
            });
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
                preview_lines,
            });
        }
    };

    emit(
        0,
        config.max_iterations,
        0,
        0,
        0.0,
        "Building fast BPR + RAPTOR evaluator & loading arterial flows...".into(),
        None,
    );

    let fare_for_mode_choice = if config.econ.include_farebox_revenue {
        config.econ.fare_per_boarding_usd
    } else {
        0.0
    };
    let fast_ctx = Arc::new(
        FastEvalContext::build_with_options(
            world,
            demand,
            sim_config,
            measured_period_tt,
            fare_for_mode_choice,
            cancel,
        )
        .ok_or(OptError::Cancelled)?,
    );

    // Project baseline OD demand onto urban arterial edges (< 2ms!) to discover real hubs & diameters!
    let edge_flows = fast_ctx.baseline_car_edge_flows(world.graph.num_edges());
    let (corridors, hubs) =
        discover_candidate_corridors_with_flows(world, demand, Some(&edge_flows), 48);
    if corridors.is_empty() {
        return Err(OptError::NoCorridors);
    }
    if is_cancelled() {
        return Err(OptError::Cancelled);
    }

    emit(
        0,
        config.max_iterations,
        0,
        0,
        0.0,
        format!(
            "Pre-routing {} hub-anchored corridors across {} hubs...",
            corridors.len(),
            hubs.len()
        ),
        None,
    );
    let route_cache =
        CorridorRouteCache::build(world, demand, &corridors, &allowed, hubs.first().copied());
    let depot_sites = precompute_depot_sites(world, demand);
    if is_cancelled() {
        return Err(OptError::Cancelled);
    }

    let locked_snapshots: Vec<LockedLineSnapshot> = base_network
        .lines
        .iter()
        .filter(|l| l.lock_state.is_locked())
        .map(|l| LockedLineSnapshot {
            id: l.id,
            mode: l.mode,
            forward_stops: l.forward_stops.clone(),
            reverse_stops: l.reverse_stops.clone(),
            service: l.service,
            depot_id: l.depot_id,
        })
        .collect();

    let retained_base = extract_retained_base(base_network);
    let max_new = config.max_new_lines.min(24);
    let mut rng = SplitMix64::new(config.seed ^ 0x4F50_5434);

    let mut evaluated_count = 0u32;

    // -----------------------------------------------------------------------
    // Stage A: Hierarchical European Pulse-Hub Seed Portfolio Synthesis
    // -----------------------------------------------------------------------
    let mut seed_genomes: Vec<Vec<UnlockedLineSpec>> = Vec::new();
    seed_genomes.push(Vec::new()); // Seed 0: retained baseline only (zero new CAPEX)

    let trunk_corridors: Vec<&CandidateCorridor> = corridors
        .iter()
        .filter(|c| c.role == CorridorRole::Trunk)
        .collect();
    let ring_ids: Vec<usize> = corridors
        .iter()
        .filter(|c| c.role == CorridorRole::Ring)
        .map(|c| c.id)
        .collect();
    let feeder_ids: Vec<usize> = corridors
        .iter()
        .filter(|c| c.role == CorridorRole::Feeder)
        .map(|c| c.id)
        .collect();

    let add_non_overlapping = |g: &mut Vec<UnlockedLineSpec>,
                               cid: usize,
                               mode: TransitMode,
                               ded: bool,
                               tsp: bool,
                               hw: u32,
                               max_ov: f32| {
        if g.iter().any(|l| l.corridor_idx == cid) {
            return;
        }
        let too_close = g
            .iter()
            .any(|l| route_cache.surface_edge_overlap_ratio(l.corridor_idx, l.mode, cid, mode) > max_ov);
        if !too_close {
            g.push(UnlockedLineSpec {
                corridor_idx: cid,
                mode,
                dedicated_lane: ded,
                tsp_enabled: tsp,
                peak_headway_s: hw,
            });
        }
    };

    if max_new > 0 {
        // Seed 1: Lean Bus Starter (low CAPEX, high ROI)
        if allowed.contains(&TransitMode::Bus) {
            let mut g = Vec::new();
            for &c in trunk_corridors.iter().take(max_new.min(4)) {
                if route_cache.supports(c.id, TransitMode::Bus) {
                    add_non_overlapping(&mut g, c.id, TransitMode::Bus, false, false, 420, 0.55);
                }
            }
            for &fid in feeder_ids.iter().take(max_new.saturating_sub(g.len()).min(3)) {
                if route_cache.supports(fid, TransitMode::Bus) {
                    add_non_overlapping(&mut g, fid, TransitMode::Bus, false, false, 480, 0.50);
                }
            }
            if !g.is_empty() {
                seed_genomes.push(g);
            }
        }

        // Seed 2: European Pulse-Hub Tram Core + Bus Feeders (Darmstadt / Zurich archetype!)
        if allowed.contains(&TransitMode::Tram) {
            let mut g = Vec::new();
            let tram_cap = max_new.min(6);
            for &c in &trunk_corridors {
                if g.len() >= tram_cap {
                    break;
                }
                if let Some(m) = pick_cached_mode(c.id, &route_cache, &allowed, TransitMode::Tram) {
                    add_non_overlapping(
                        &mut g,
                        c.id,
                        m,
                        matches!(m, TransitMode::Tram | TransitMode::Brt),
                        true,
                        if m == TransitMode::Tram { 300 } else { 360 },
                        0.50,
                    );
                }
            }
            for &rid in &ring_ids {
                if g.len() >= max_new || g.len() >= tram_cap + 2 {
                    break;
                }
                let pref = if allowed.contains(&TransitMode::Bus) {
                    TransitMode::Bus
                } else {
                    TransitMode::Tram
                };
                if let Some(m) = pick_cached_mode(rid, &route_cache, &allowed, pref) {
                    add_non_overlapping(&mut g, rid, m, m == TransitMode::Brt, true, 420, 0.50);
                }
            }
            if allowed.contains(&TransitMode::Bus) {
                for &fid in &feeder_ids {
                    if g.len() >= max_new {
                        break;
                    }
                    if route_cache.supports(fid, TransitMode::Bus) {
                        add_non_overlapping(&mut g, fid, TransitMode::Bus, false, false, 480, 0.45);
                    }
                }
            }
            if !g.is_empty() {
                seed_genomes.push(g);
            }
        }

        // Seed 3: Cost-Effective BRT + Bus Trunk-Feeder Network
        if allowed.contains(&TransitMode::Brt) {
            let mut g = Vec::new();
            let brt_cap = max_new.min(4);
            for &c in &trunk_corridors {
                if g.len() >= brt_cap {
                    break;
                }
                if let Some(m) = pick_cached_mode(c.id, &route_cache, &allowed, TransitMode::Brt) {
                    add_non_overlapping(&mut g, c.id, m, m == TransitMode::Brt, true, 240, 0.50);
                }
            }
            if allowed.contains(&TransitMode::Bus) {
                for &cid in ring_ids.iter().chain(feeder_ids.iter()) {
                    if g.len() >= max_new || g.len() >= brt_cap + 6 {
                        break;
                    }
                    if route_cache.supports(cid, TransitMode::Bus) {
                        add_non_overlapping(&mut g, cid, TransitMode::Bus, false, false, 420, 0.45);
                    }
                }
            }
            if !g.is_empty() {
                seed_genomes.push(g);
            }
        }

        // Seed 4: Full-Coverage Multimodal Web (Tram/BRT Trunks + Rings + Dense Bus Feeders up to max_new!)
        if max_new >= 6 {
            let mut g = Vec::new();
            let trunk_pref = if allowed.contains(&TransitMode::Tram) {
                TransitMode::Tram
            } else if allowed.contains(&TransitMode::Brt) {
                TransitMode::Brt
            } else {
                allowed[0]
            };
            for (i, &c) in trunk_corridors.iter().enumerate() {
                if g.len() >= max_new.min(8) {
                    break;
                }
                let pref = if i < 5 {
                    trunk_pref
                } else if allowed.contains(&TransitMode::Bus) {
                    TransitMode::Bus
                } else {
                    trunk_pref
                };
                if let Some(m) = pick_cached_mode(c.id, &route_cache, &allowed, pref) {
                    add_non_overlapping(
                        &mut g,
                        c.id,
                        m,
                        matches!(m, TransitMode::Tram | TransitMode::Brt),
                        true,
                        if m == TransitMode::Bus { 420 } else { 300 },
                        0.48,
                    );
                }
            }
            for &rid in ring_ids.iter().take(3) {
                if g.len() >= max_new {
                    break;
                }
                if let Some(m) = pick_cached_mode(rid, &route_cache, &allowed, TransitMode::Bus) {
                    add_non_overlapping(&mut g, rid, m, m == TransitMode::Brt, true, 420, 0.48);
                }
            }
            if allowed.contains(&TransitMode::Bus) {
                for &fid in &feeder_ids {
                    if g.len() >= max_new {
                        break;
                    }
                    if route_cache.supports(fid, TransitMode::Bus) {
                        add_non_overlapping(&mut g, fid, TransitMode::Bus, false, false, 480, 0.45);
                    }
                }
            }
            if !g.is_empty() {
                seed_genomes.push(g);
            }
        }

        // Seed 5: High-Capacity Metro Spine + Tram/Bus Surface Web
        if allowed.contains(&TransitMode::Metro) {
            let mut g = Vec::new();
            let mut metro_added = 0usize;
            for &c in &trunk_corridors {
                if g.len() >= max_new {
                    break;
                }
                let pref = if metro_added < 2 && route_cache.supports(c.id, TransitMode::Metro) {
                    metro_added += 1;
                    TransitMode::Metro
                } else if allowed.contains(&TransitMode::Tram) {
                    TransitMode::Tram
                } else if allowed.contains(&TransitMode::Bus) {
                    TransitMode::Bus
                } else {
                    allowed[0]
                };
                if let Some(m) = pick_cached_mode(c.id, &route_cache, &allowed, pref) {
                    add_non_overlapping(
                        &mut g,
                        c.id,
                        m,
                        matches!(m, TransitMode::Tram | TransitMode::Brt),
                        true,
                        if m == TransitMode::Metro { 180 } else { 360 },
                        0.50,
                    );
                }
                if g.len() >= max_new.min(8) {
                    break;
                }
            }
            if allowed.contains(&TransitMode::Bus) {
                for &fid in &feeder_ids {
                    if g.len() >= max_new {
                        break;
                    }
                    if route_cache.supports(fid, TransitMode::Bus) {
                        add_non_overlapping(&mut g, fid, TransitMode::Bus, false, false, 480, 0.45);
                    }
                }
            }
            if !g.is_empty() {
                seed_genomes.push(g);
            }
        }
    }

    // Stage A+: Hybrid RL Policy Rollouts (trunk-only 0..6 view stays 100% invariant!)
    let rl_seed_start_idx = seed_genomes.len();
    if let Some(pol) = policy {
        if max_new > 0 && !trunk_corridors.is_empty() {
            if is_cancelled() {
                return Err(OptError::Cancelled);
            }
            emit(
                0,
                config.max_iterations,
                evaluated_count,
                0,
                0.0,
                format!("Running neural policy rollouts ({})...", pol.name),
                None,
            );
            let rl_trunks: Vec<CandidateCorridor> =
                trunk_corridors.iter().map(|&c| c.clone()).collect();
            let mut rl_env = crate::rl_env::TransitDesignEnv::from_precomputed_borrowed(
                world,
                retained_base.clone(),
                rl_trunks,
                depot_sites.clone(),
                Arc::clone(&fast_ctx),
                config.clone(),
                (max_new as u32 + 4).min(12),
            )?;
            let neural_seeds = pol.generate_seed_genomes(&mut rl_env, 4, config.seed, cancel)?;
            seed_genomes.extend(neural_seeds);
        }
    }

    // Preserve line ordering in GenomeKey because Metro vertical grade separation and greedy depot
    // bin-packing depend on line materialization order!
    type GenomeKey = Vec<(usize, u8, bool, bool, u32)>;
    let genome_key = |g: &[UnlockedLineSpec]| -> GenomeKey {
        g.iter()
            .map(|l| {
                (
                    l.corridor_idx,
                    l.mode as u8,
                    l.dedicated_lane,
                    l.tsp_enabled,
                    l.peak_headway_s,
                )
            })
            .collect()
    };

    #[derive(Clone)]
    struct SearchState {
        genome: Vec<UnlockedLineSpec>,
        spec_lines: Vec<Option<usize>>,
        eval: EvaluatedCandidate,
    }

    // Pool of exact-verified candidates AND surrogate-evaluated archive candidates
    let mut exact_archive: Vec<EvaluatedCandidate> = Vec::new();
    let mut surrogate_pool: Vec<(Vec<UnlockedLineSpec>, EvaluatedCandidate)> = Vec::new();
    let mut seen_keys: BTreeSet<GenomeKey> = BTreeSet::new();

    if base_network
        .lines
        .iter()
        .any(|l| l.lock_state == LockState::Proposed)
    {
        let ev = eval_network(world, &fast_ctx, config, base_network.clone());
        evaluated_count += 1;
        exact_archive.push(ev);
    }

    let mut cur_state: Option<SearchState> = None;
    let mut best_state: Option<SearchState> = None;

    // Parallel Stage-A seed portfolio evaluation (using fast surrogate + exact for baseline)
    emit(
        0,
        config.max_iterations,
        evaluated_count,
        0,
        0.0,
        format!("Evaluating {} pulse-hub seed portfolios...", seed_genomes.len()),
        None,
    );
    let seed_results: Vec<Option<(Vec<UnlockedLineSpec>, Vec<Option<usize>>, EvaluatedCandidate)>> =
        seed_genomes
            .into_par_iter()
            .map(|genome| {
                if cancel.map(|c| c.load(Ordering::Relaxed)).unwrap_or(false) {
                    return None;
                }
                let (net, spec_lines) = materialize_network_cached(
                    world,
                    &retained_base,
                    &route_cache,
                    &depot_sites,
                    &genome,
                );
                if spec_lines.iter().any(|x| x.is_none()) {
                    return None;
                }
                let ov_pen = compute_genome_overlap_penalty(&genome, &route_cache);
                let ev = eval_network_mode(world, &fast_ctx, config, net, true, ov_pen);
                Some((genome, spec_lines, ev))
            })
            .collect();

    if is_cancelled() {
        return Err(OptError::Cancelled);
    }

    let mut dropped_rl_seeds = 0usize;
    for (idx, item) in seed_results.into_iter().enumerate() {
        let Some((genome, spec_lines, ev)) = item else {
            if idx >= rl_seed_start_idx {
                dropped_rl_seeds += 1;
            }
            continue;
        };
        let key = genome_key(&genome);
        if !seen_keys.insert(key) {
            continue;
        }
        evaluated_count += 1;
        let is_best = best_state
            .as_ref()
            .map(|b| ev.score > b.eval.score)
            .unwrap_or(true);
        if is_best {
            let st = SearchState {
                genome: genome.clone(),
                spec_lines,
                eval: ev.clone(),
            };
            best_state = Some(st.clone());
            cur_state = Some(st);
        }
        surrogate_pool.push((genome, ev));
        let best_sc = best_state.as_ref().map(|b| b.eval.score).unwrap_or(0.0);
        emit(
            0,
            config.max_iterations,
            evaluated_count,
            surrogate_pool.len().min(config.pareto_count),
            best_sc,
            format!("Synthesized seed portfolio {idx}..."),
            best_state.as_ref().map(|b| &b.eval.network),
        );
    }
    if dropped_rl_seeds > 0 {
        let best_sc = best_state.as_ref().map(|b| b.eval.score).unwrap_or(0.0);
        emit(
            0,
            config.max_iterations,
            evaluated_count,
            surrogate_pool.len().min(config.pareto_count),
            best_sc,
            format!(
                "Note: {dropped_rl_seeds} neural policy seed(s) skipped (outside corridor route cache)."
            ),
            None,
        );
    }

    // Compute initial unmet car demand per H3 zone for Demand-Guided Add!
    let mut unmet_zones: Vec<f32> = best_state
        .as_ref()
        .map(|st| fast_ctx.evaluate_with_unmet(world, &st.eval.network).1)
        .unwrap_or_default();

    // -----------------------------------------------------------------------
    // Stage B: Batch-Parallel Demand-Guided TNDP ALNS (9 Smart Operators!)
    //   0 = Demand-Guided Add Line (targets highest unmet car corridor!)
    //   1 = Remove Weakest ROI / Highest-CAPEX Line
    //   2 = Capacity-Driven Mode Upgrade (targets most crowded/busy line!)
    //   3 = Under-Utilized Mode Downgrade (targets lowest ridership/cost line!)
    //   4 = Mohring Square-Root Analytical Headway Re-Optimizer (ALL lines at once!)
    //   5 = Toggle Dedicated Lane / TSP
    //   6 = Demand-Guided Corridor Swap
    //   7 = Attach Bus Feeder / Orbital Ring to Active Hub
    //   8 = Dual-Line Expansion Burst (adds 2 complementary low-overlap lines!)
    // -----------------------------------------------------------------------
    let mut op_weights = [1.4, 1.0, 1.1, 1.0, 1.3, 0.7, 0.9, 1.2, 1.1];
    let total_iters = if max_new == 0 { 0 } else { config.max_iterations };
    let batch_size: usize = 4;

    for iter in 1..=total_iters {
        if is_cancelled() {
            return Err(OptError::Cancelled);
        }

        // Synchronized SA restart onto best incumbent FIRST so unmet-demand refresh reflects the active state!
        if iter % 12 == 0 {
            if let Some(ref best) = best_state {
                cur_state = Some(best.clone());
            }
        }
        // Refresh unmet-demand map every 6 iterations on the incumbent so Demand-Guided Add stays razor-sharp!
        if iter % 6 == 0 {
            if let Some(ref cur) = cur_state {
                unmet_zones = fast_ctx.evaluate_with_unmet(world, &cur.eval.network).1;
            }
        }
        let Some(cur) = cur_state.as_ref() else {
            break;
        };
        let cur_genome = &cur.genome;
        let cur_spec_lines = &cur.spec_lines;
        let cur_eval = &cur.eval;

        // Generate a diverse batch of `batch_size` candidate mutations from the current incumbent
        let mut batch_proposals: Vec<(usize, Vec<UnlockedLineSpec>)> = Vec::with_capacity(batch_size);
        let mut batch_keys: Vec<GenomeKey> = Vec::with_capacity(batch_size);

        let score_unused_corridor = |cid: usize, mode: TransitMode, existing: &[UnlockedLineSpec]| -> f32 {
            let demand_sc = if !unmet_zones.is_empty() {
                route_cache.unmet_demand_score(cid, &unmet_zones)
            } else {
                corridors[cid].daily_demand_score
            };
            let max_ov = existing
                .iter()
                .map(|l| route_cache.surface_edge_overlap_ratio(l.corridor_idx, l.mode, cid, mode))
                .fold(0.0f32, f32::max);
            // Strongly prefer low-overlap corridors covering high unmet car demand!
            demand_sc * (1.0 - max_ov * 0.85).max(0.05)
        };

        for _attempt in 0..(batch_size * 2) {
            if batch_proposals.len() >= batch_size {
                break;
            }
            let mut eff_weights = op_weights;
            if !cur_eval.within_budget && !cur_genome.is_empty() {
                eff_weights[0] *= 0.15;
                eff_weights[2] *= 0.15;
                eff_weights[7] *= 0.2;
                eff_weights[8] *= 0.1;
                eff_weights[1] *= 2.8;
                eff_weights[3] *= 3.0;
                eff_weights[4] *= 2.0;
            }
            let w_sum: f64 = eff_weights.iter().sum();
            let mut r = (rng.next_f32() as f64) * w_sum;
            let mut op = 0usize;
            for (i, &w) in eff_weights.iter().enumerate() {
                r -= w;
                if r <= 0.0 {
                    op = i;
                    break;
                }
            }

            let mut cand = cur_genome.clone();
            let mut executed_op: Option<usize> = None;

            match op {
                // 0: Demand-Guided Add on highest unmet-car low-overlap corridor!
                0 if cand.len() < max_new => {
                    let pref = allowed[rng_index(&mut rng, allowed.len())];
                    let mut scored: Vec<(f32, usize, TransitMode)> = corridors
                        .iter()
                        .filter(|c| !cand.iter().any(|l| l.corridor_idx == c.id))
                        .filter_map(|c| {
                            let m = pick_cached_mode(c.id, &route_cache, &allowed, pref)?;
                            let sc = score_unused_corridor(c.id, m, &cand);
                            Some((sc, c.id, m))
                        })
                        .collect();
                    scored.sort_by(|a, b| b.0.total_cmp(&a.0));
                    if !scored.is_empty() {
                        let (_, pick, mode) = scored[rng_index(&mut rng, scored.len().min(4))];
                        cand.push(UnlockedLineSpec {
                            corridor_idx: pick,
                            mode,
                            dedicated_lane: mode == TransitMode::Brt
                                || (mode == TransitMode::Tram && rng.next_f32() < 0.8),
                            tsp_enabled: true,
                            peak_headway_s: ServiceProfile::default_for(mode).peak_headway_s,
                        });
                        executed_op = Some(0);
                    }
                }
                // 1: Remove lowest-ROI (or highest-CAPEX when over budget) unlocked line
                1 if !cand.is_empty() => {
                    let drop_idx = if !cur_eval.within_budget {
                        (0..cand.len())
                            .max_by(|&a, &b| {
                                let cap_of = |k: usize| {
                                    cur_spec_lines
                                        .get(k)
                                        .copied()
                                        .flatten()
                                        .and_then(|li| cur_eval.economics.lines.get(li))
                                        .map(|l| l.total_capex_m)
                                        .unwrap_or(0.0)
                                };
                                cap_of(a).total_cmp(&cap_of(b))
                            })
                            .unwrap_or(0)
                    } else {
                        (0..cand.len())
                            .min_by(|&a, &b| {
                                let roi = |k: usize| -> f64 {
                                    let Some(li) = cur_spec_lines.get(k).copied().flatten() else {
                                        return -1.0;
                                    };
                                    let riders = cur_eval
                                        .fast_metrics
                                        .line_ridership
                                        .get(li)
                                        .map(|r| r.daily_boardings as f64)
                                        .unwrap_or(0.0);
                                    let cost = cur_eval
                                        .economics
                                        .lines
                                        .get(li)
                                        .map(|l| l.annual_opex_m + 0.05 * l.total_capex_m)
                                        .unwrap_or(1.0)
                                        .max(0.1);
                                    riders / cost
                                };
                                roi(a).total_cmp(&roi(b))
                            })
                            .unwrap_or(0)
                    };
                    cand.remove(drop_idx);
                    executed_op = Some(1);
                }
                // 2: Capacity-Driven Mode Upgrade (targets busiest/most loaded line!)
                2 if !cand.is_empty() => {
                    let mut upgradable: Vec<(f32, usize, TransitMode)> = (0..cand.len())
                        .filter_map(|idx| {
                            let cur_rank = mode_rank(cand[idx].mode);
                            let cid = cand[idx].corridor_idx;
                            let &new_m = allowed
                                .iter()
                                .find(|&&m| mode_rank(m) > cur_rank && route_cache.supports(cid, m))?;
                            let load_sc = cur_spec_lines
                                .get(idx)
                                .copied()
                                .flatten()
                                .and_then(|li| cur_eval.fast_metrics.line_ridership.get(li))
                                .map(|r| r.peak_load_factor * 1000.0 + (r.daily_boardings as f32) * 0.1)
                                .unwrap_or(1.0);
                            Some((load_sc, idx, new_m))
                        })
                        .collect();
                    upgradable.sort_by(|a, b| b.0.total_cmp(&a.0));
                    if !upgradable.is_empty() {
                        let (_, idx, new_m) =
                            upgradable[rng_index(&mut rng, upgradable.len().min(3))];
                        cand[idx].mode = new_m;
                        cand[idx].dedicated_lane =
                            matches!(new_m, TransitMode::Brt | TransitMode::Tram);
                        cand[idx].peak_headway_s = ServiceProfile::default_for(new_m).peak_headway_s;
                        executed_op = Some(2);
                    }
                }
                // 3: Under-Utilized Mode Downgrade (targets least-loaded expensive line!)
                3 if !cand.is_empty() => {
                    let mut downgradable: Vec<(f32, usize, TransitMode)> = (0..cand.len())
                        .filter_map(|idx| {
                            let cur_rank = mode_rank(cand[idx].mode);
                            let cid = cand[idx].corridor_idx;
                            let &new_m = allowed
                                .iter()
                                .rev()
                                .find(|&&m| mode_rank(m) < cur_rank && route_cache.supports(cid, m))?;
                            let riders = cur_spec_lines
                                .get(idx)
                                .copied()
                                .flatten()
                                .and_then(|li| cur_eval.fast_metrics.line_ridership.get(li))
                                .map(|r| r.daily_boardings as f32)
                                .unwrap_or(0.0);
                            Some((riders, idx, new_m))
                        })
                        .collect();
                    downgradable.sort_by(|a, b| a.0.total_cmp(&b.0));
                    if !downgradable.is_empty() {
                        let (_, idx, new_m) =
                            downgradable[rng_index(&mut rng, downgradable.len().min(3))];
                        cand[idx].mode = new_m;
                        cand[idx].dedicated_lane = new_m == TransitMode::Brt;
                        cand[idx].peak_headway_s = ServiceProfile::default_for(new_m).peak_headway_s;
                        executed_op = Some(3);
                    }
                }
                // 4: Mohring Square-Root Analytical Headway Re-Optimization across ALL lines!
                4 if !cand.is_empty() => {
                    if apply_mohring_headways(
                        world,
                        &mut cand,
                        cur_spec_lines,
                        cur_eval,
                        !cur_eval.within_budget,
                    ) {
                        executed_op = Some(4);
                    } else {
                        // Fine-tune one random line ±60s if already at Mohring optimum
                        let idx = rng_index(&mut rng, cand.len());
                        let min_hw = cand[idx].mode.spec().min_headway_s;
                        let step = if rng.next_f32() < 0.5 { -60i32 } else { 60i32 };
                        let current = cand[idx].peak_headway_s;
                        let ceiling = cur_spec_lines[idx]
                            .and_then(|li| cur_eval.fast_metrics.line_ridership.get(li))
                            .map(|lr| capacity_headway_s(current, min_hw, lr.peak_load_factor))
                            .unwrap_or(900);
                        let next_hw =
                            (current as i32 + step).clamp(min_hw as i32, ceiling as i32) as u32;
                        if next_hw != cand[idx].peak_headway_s {
                            cand[idx].peak_headway_s = next_hw;
                            executed_op = Some(4);
                        }
                    }
                }
                // 5: Toggle dedicated lane / TSP on Tram or BRT
                5 if !cand.is_empty() => {
                    let idx = rng_index(&mut rng, cand.len());
                    if cand[idx].mode == TransitMode::Tram {
                        cand[idx].dedicated_lane = !cand[idx].dedicated_lane;
                        executed_op = Some(5);
                    } else if cand[idx].mode == TransitMode::Brt {
                        cand[idx].tsp_enabled = !cand[idx].tsp_enabled;
                        executed_op = Some(5);
                    }
                }
                // 6: Demand-Guided Corridor Swap
                6 if !cand.is_empty() => {
                    let idx = rng_index(&mut rng, cand.len());
                    let mode = cand[idx].mode;
                    let mut scored: Vec<(f32, usize)> = corridors
                        .iter()
                        .filter(|c| !cand.iter().any(|l| l.corridor_idx == c.id))
                        .filter(|c| route_cache.supports(c.id, mode))
                        .map(|c| (score_unused_corridor(c.id, mode, &cand), c.id))
                        .collect();
                    scored.sort_by(|a, b| b.0.total_cmp(&a.0));
                    if !scored.is_empty() {
                        let (_, new_c) = scored[rng_index(&mut rng, scored.len().min(4))];
                        cand[idx].corridor_idx = new_c;
                        executed_op = Some(6);
                    }
                }
                // 7: Attach Bus Feeder or Orbital Ring connected to an active hub/trunk
                7 if cand.len() < max_new => {
                    let pref = if allowed.contains(&TransitMode::Bus) {
                        TransitMode::Bus
                    } else {
                        allowed[0]
                    };
                    let mut scored: Vec<(f32, usize, TransitMode)> = corridors
                        .iter()
                        .filter(|c| matches!(c.role, CorridorRole::Feeder | CorridorRole::Ring))
                        .filter(|c| !cand.iter().any(|l| l.corridor_idx == c.id))
                        .filter_map(|c| {
                            let m = pick_cached_mode(c.id, &route_cache, &allowed, pref)?;
                            let sc = score_unused_corridor(c.id, m, &cand);
                            Some((sc, c.id, m))
                        })
                        .collect();
                    scored.sort_by(|a, b| b.0.total_cmp(&a.0));
                    if !scored.is_empty() {
                        let (_, pick, mode) = scored[rng_index(&mut rng, scored.len().min(4))];
                        cand.push(UnlockedLineSpec {
                            corridor_idx: pick,
                            mode,
                            dedicated_lane: mode == TransitMode::Brt,
                            tsp_enabled: true,
                            peak_headway_s: if mode == TransitMode::Bus { 450 } else { 360 },
                        });
                        executed_op = Some(7);
                    }
                }
                // 8: Dual-Line Expansion Burst (adds 2 complementary low-overlap corridors in one step!)
                8 if cand.len() + 2 <= max_new => {
                    let mut added = 0usize;
                    for step_k in 0..2 {
                        let pref = if step_k == 0 && allowed.contains(&TransitMode::Tram) {
                            TransitMode::Tram
                        } else if allowed.contains(&TransitMode::Bus) {
                            TransitMode::Bus
                        } else {
                            allowed[rng_index(&mut rng, allowed.len())]
                        };
                        let mut scored: Vec<(f32, usize, TransitMode)> = corridors
                            .iter()
                            .filter(|c| !cand.iter().any(|l| l.corridor_idx == c.id))
                            .filter_map(|c| {
                                let m = pick_cached_mode(c.id, &route_cache, &allowed, pref)?;
                                let sc = score_unused_corridor(c.id, m, &cand);
                                Some((sc, c.id, m))
                            })
                            .collect();
                        scored.sort_by(|a, b| b.0.total_cmp(&a.0));
                        if let Some(&(_, pick, mode)) = scored.first() {
                            cand.push(UnlockedLineSpec {
                                corridor_idx: pick,
                                mode,
                                dedicated_lane: matches!(mode, TransitMode::Tram | TransitMode::Brt),
                                tsp_enabled: true,
                                peak_headway_s: ServiceProfile::default_for(mode).peak_headway_s,
                            });
                            added += 1;
                        }
                    }
                    if added > 0 {
                        executed_op = Some(8);
                    }
                }
                _ => {}
            }

            let Some(actual_op) = executed_op else {
                continue;
            };
            let key = genome_key(&cand);
            if seen_keys.contains(&key) || batch_keys.contains(&key) {
                continue;
            }
            batch_keys.push(key);
            batch_proposals.push((actual_op, cand));
        }

        if batch_proposals.is_empty() {
            continue;
        }

        // Evaluate the entire mutation batch IN PARALLEL across CPU cores using cached templates + 3-period surrogate!
        let batch_results: Vec<
            Option<(usize, Vec<UnlockedLineSpec>, Vec<Option<usize>>, EvaluatedCandidate)>,
        > = batch_proposals
            .into_par_iter()
            .map(|(actual_op, cand)| {
                if cancel.map(|c| c.load(Ordering::Relaxed)).unwrap_or(false) {
                    return None;
                }
                let (net, spec_lines) = materialize_network_cached(
                    world,
                    &retained_base,
                    &route_cache,
                    &depot_sites,
                    &cand,
                );
                if spec_lines.iter().any(|x| x.is_none()) {
                    return None;
                }
                let ov_pen = compute_genome_overlap_penalty(&cand, &route_cache);
                let ev = eval_network_mode(world, &fast_ctx, config, net, true, ov_pen);
                Some((actual_op, cand, spec_lines, ev))
            })
            .collect();

        let temp = (14.0 * (1.0 - (iter as f64 / (total_iters as f64 + 1.0)))).max(0.5);
        let mut any_improved_best = false;
        // Evaluate every proposal in the batch against the FROZEN parent `batch_parent_score`,
        // then advance `cur_state` to the single highest-scoring accepted proposal from this batch!
        let batch_parent_score = cur_state
            .as_ref()
            .map(|c| c.eval.score)
            .unwrap_or(f64::NEG_INFINITY);
        let mut best_accepted: Option<SearchState> = None;

        for item in batch_results {
            let Some((actual_op, cand, spec_lines, ev)) = item else {
                continue;
            };
            let key = genome_key(&cand);
            if !seen_keys.insert(key) {
                continue;
            }
            evaluated_count += 1;

            let best_score = best_state
                .as_ref()
                .map(|b| b.eval.score)
                .unwrap_or(f64::NEG_INFINITY);

            let accept = ev.score >= batch_parent_score
                || ((ev.score - batch_parent_score) / temp).exp() > (rng.next_f32() as f64);

            if ev.score > best_score {
                let st = SearchState {
                    genome: cand.clone(),
                    spec_lines: spec_lines.clone(),
                    eval: ev.clone(),
                };
                best_state = Some(st.clone());
                best_accepted = Some(st);
                op_weights[actual_op] = (op_weights[actual_op] + 0.65).min(6.0);
                any_improved_best = true;
            } else if accept {
                let take = best_accepted
                    .as_ref()
                    .map(|ba| ev.score > ba.eval.score)
                    .unwrap_or(true);
                if take {
                    best_accepted = Some(SearchState {
                        genome: cand.clone(),
                        spec_lines,
                        eval: ev.clone(),
                    });
                }
                op_weights[actual_op] = (op_weights[actual_op] + 0.14).min(6.0);
            } else {
                op_weights[actual_op] = (op_weights[actual_op] * 0.96).max(0.25);
            }
            surrogate_pool.push((cand, ev));
        }
        if let Some(next_st) = best_accepted {
            cur_state = Some(next_st);
        }

        if any_improved_best || iter % 3 == 0 || iter == total_iters {
            let bs = best_state.as_ref().map(|b| b.eval.score).unwrap_or(0.0);
            let feas_so_far = surrogate_pool
                .iter()
                .filter(|(_, c)| c.is_feasible && c.within_budget)
                .count();
            emit(
                iter,
                total_iters,
                evaluated_count,
                feas_so_far.min(config.pareto_count),
                bs,
                format!(
                    "ALNS {iter}/{total_iters} · {evaluated_count} tested ({feas_so_far} provisionally feasible) · best {bs:.1}"
                ),
                best_state.as_ref().map(|b| &b.eval.network),
            );
        }
    }

    if is_cancelled() {
        return Err(OptError::Cancelled);
    }

    // -----------------------------------------------------------------------
    // Stage C: Exact Full-Day (6-Period) Verification of Top Diverse Elites!
    // Guarantees ZERO surrogate error in the final Pareto front & economics!
    // -----------------------------------------------------------------------
    emit(
        total_iters,
        total_iters,
        evaluated_count,
        config.pareto_count,
        best_state.as_ref().map(|b| b.eval.score).unwrap_or(0.0),
        "Verifying top Pareto elites with exact 6-period full-day RAPTOR...".into(),
        best_state.as_ref().map(|b| &b.eval.network),
    );

    let elite_indices = select_verification_indices(&surrogate_pool, &config.econ);
    let verified_elites: Vec<EvaluatedCandidate> = elite_indices
        .into_par_iter()
        .filter_map(|idx| {
            if cancel.map(|c| c.load(Ordering::Relaxed)).unwrap_or(false) {
                return None;
            }
            let (ref genome, ref surr_ev) = surrogate_pool[idx];
            let ov_pen = compute_genome_overlap_penalty(genome, &route_cache);
            Some(eval_network_mode(
                world,
                &fast_ctx,
                config,
                surr_ev.network.clone(),
                false,
                ov_pen,
            ))
        })
        .collect();

    if is_cancelled() {
        return Err(OptError::Cancelled);
    }

    exact_archive.extend(verified_elites);

    // Report ONLY honestly exact-verified feasible candidates (never mixing surrogate counts!).
    let feasible_candidates = exact_archive
        .iter()
        .filter(|c| c.is_feasible && c.within_budget)
        .count() as u32;

    if feasible_candidates == 0 {
        let min_capex = exact_archive
            .iter()
            .map(|c| c.economics.capex_total_m)
            .fold(f64::INFINITY, f64::min);
        let min_opex = exact_archive
            .iter()
            .map(|c| c.economics.net_annual_subsidy_m.max(0.0))
            .fold(f64::INFINITY, f64::min);
        let min_errs = exact_archive
            .iter()
            .map(|c| c.validation.error_count)
            .min()
            .unwrap_or(0);
        return Err(OptError::NoFeasibleSolution(format!(
            "0/{evaluated_count} candidates satisfied both engineering rules and budget caps (lowest CAPEX=${min_capex:.1}M, lowest net OPEX=${min_opex:.1}M/yr, min engineering errors={min_errs})"
        )));
    }

    let alternatives = select_pareto_alternatives(exact_archive, config.pareto_count);

    // RELEASE-BUILD Lock Integrity Verification: every locked line must match verbatim!
    for alt in &alternatives {
        for snap in &locked_snapshots {
            let found = alt.network.lines.iter().find(|l| l.id == snap.id);
            let Some(line) = found else {
                return Err(OptError::LockIntegrityViolation(format!(
                    "locked line {:?} missing from alternative '{}'",
                    snap.id, alt.label
                )));
            };
            if line.mode != snap.mode
                || line.forward_stops != snap.forward_stops
                || line.reverse_stops != snap.reverse_stops
                || line.service != snap.service
                || line.depot_id != snap.depot_id
            {
                return Err(OptError::LockIntegrityViolation(format!(
                    "locked line '{}' ({:?}) was mutated in alternative '{}'",
                    line.name, snap.id, alt.label
                )));
            }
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

/// Keep the baseline, candidates close to the operating budget, and a diverse
/// set of finalists for full-day verification. Each genome occurs only once.
pub(crate) fn select_verification_indices(
    pool: &[(Vec<UnlockedLineSpec>, EvaluatedCandidate)],
    econ: &econ_model::EconConfig,
) -> Vec<usize> {
    const LIMIT: usize = 24;
    let mut selected = Vec::with_capacity(LIMIT);
    if let Some(i) = pool.iter().position(|(genome, _)| genome.is_empty()) {
        selected.push(i);
    }

    let mut eligible = Vec::new();
    let mut borderline = Vec::new();
    for (i, (_, candidate)) in pool.iter().enumerate() {
        if !candidate.is_feasible {
            continue;
        }
        if candidate.within_budget {
            eligible.push(i);
        } else if let econ_model::BudgetMode::RealisticBudget {
            max_capex_m,
            max_annual_opex_m,
        } = econ.budget_mode
        {
            // Only fare revenue can move a fixed network across a budget limit.
            if econ.include_farebox_revenue
                && econ.fare_per_boarding_usd > 0.0
                && max_annual_opex_m.is_finite()
                && candidate.economics.capex_total_m <= max_capex_m.max(0.0) + 1e-6
            {
                borderline.push(i);
            }
        }
    }
    let take_unique = |out: &mut Vec<usize>, order: &[usize], count: usize| {
        let target = (out.len() + count).min(LIMIT);
        for &idx in order {
            if out.len() == target {
                break;
            }
            if !out.contains(&idx) {
                out.push(idx);
            }
        }
    };
    borderline.sort_by(|&a, &b| {
        pool[a]
            .1
            .economics
            .net_annual_subsidy_m
            .total_cmp(&pool[b].1.economics.net_annual_subsidy_m)
    });
    take_unique(&mut selected, &borderline, 2);

    let mut ranking = eligible.clone();
    ranking.sort_by(|&a, &b| pool[b].1.score.total_cmp(&pool[a].1.score));
    let score_quota = 7 - selected.len();
    take_unique(&mut selected, &ranking, score_quota);
    // NPV, mean travel time, transit share, P90, CO2 savings.
    for (objective, quota) in [4, 3, 4, 3, 3].into_iter().enumerate() {
        ranking.clone_from(&eligible);
        ranking.sort_by(|&a, &b| {
            pool[a].1.pareto_objectives()[objective]
                .total_cmp(&pool[b].1.pareto_objectives()[objective])
        });
        take_unique(&mut selected, &ranking, quota);
    }
    take_unique(&mut selected, &borderline, LIMIT);
    selected
}
