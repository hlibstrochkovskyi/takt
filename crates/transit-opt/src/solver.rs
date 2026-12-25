use crate::config::{
    OptError, OptProgressSink, OptimizationResult, OptimizerConfig, OptimizerProgress, PreviewLine,
};
use crate::corridors::{
    corridor_role_allows_mode, discover_candidate_corridors_with_flows, pick_depot_site_near,
    precompute_depot_sites, synthesize_dynamic_corridors_from_unmet_od, CandidateCorridor,
    CorridorRole, CorridorRouteCache,
};
use crate::pareto::{compute_weighted_score, select_pareto_alternatives, EvaluatedCandidate};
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
    let retained_lines: Vec<_> = base
        .lines
        .iter()
        .filter(|l| l.lock_state.is_locked() || l.lock_state == LockState::ExistingEditable)
        .cloned()
        .collect();
    // Preserve all existing/authored depots AND any depot referenced by a retained line,
    // while pruning unreferenced optimizer-generated depots from prior optimization runs.
    let retained_depots: Vec<_> = base
        .depots
        .iter()
        .filter(|d| {
            d.is_existing
                || !d.is_optimizer_generated
                || retained_lines.iter().any(|l| l.depot_id == Some(d.id))
        })
        .cloned()
        .collect();
    let mut out = TransitNetwork {
        stops: base.stops.clone(),
        lines: retained_lines,
        depots: retained_depots,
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
            let rt = line.planning_round_trip_s(world, &net.stops);
            let (_, tf) = line.fleet_requirement_from_round_trip(rt);
            if let Some(r) = rem_cap.get_mut(&did.0) {
                *r = r.saturating_sub(tf);
            }
        }
    }

    let mut overflow_by_mode: [Vec<(usize, u32)>; 4] = Default::default();
    for idx in base_line_count..net.lines.len() {
        let mode = net.lines[idx].mode;
        let rt = net.lines[idx].planning_round_trip_s(world, &net.stops);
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
        if let Some(d) = net.depots.last_mut() {
            d.is_optimizer_generated = true;
        }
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
    fast_ctx: &FastEvalContext,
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
        let ded =
            sp.mode == TransitMode::Brt || (sp.mode == TransitMode::Tram && sp.dedicated_lane);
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

    let candidate_tt = fast_ctx.period_tt_for_network(world, &net);
    for line in &mut net.lines {
        line.planning_cycle_s = Some(line.peak_cycle_s(world, &net.stops, &candidate_tt));
    }
    finalize_depots_and_transfers(
        world,
        &mut net,
        base_line_count,
        authored_transfers,
        depot_sites,
    );
    (net, spec_line_map)
}

/// Legacy/RL-env materialization without pre-routed cache (preserved for `rl_env.rs` compatibility).
pub(crate) fn materialize_network_mapped(
    world: &CityWorld,
    fast_ctx: &FastEvalContext,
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
        let ded =
            sp.mode == TransitMode::Brt || (sp.mode == TransitMode::Tram && sp.dedicated_lane);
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

    let candidate_tt = fast_ctx.period_tt_for_network(world, &net);
    for line in &mut net.lines {
        line.planning_cycle_s = Some(line.peak_cycle_s(world, &net.stops, &candidate_tt));
    }
    finalize_depots_and_transfers(
        world,
        &mut net,
        base_line_count,
        authored_transfers,
        depot_sites,
    );
    (net, spec_line_map)
}

#[allow(dead_code)]
pub(crate) fn materialize_network(
    world: &CityWorld,
    fast_ctx: &FastEvalContext,
    retained_base: &TransitNetwork,
    corridors: &[CandidateCorridor],
    depot_sites: &[(f32, MetersXY)],
    specs: &[UnlockedLineSpec],
) -> TransitNetwork {
    materialize_network_mapped(
        world,
        fast_ctx,
        retained_base,
        corridors,
        depot_sites,
        specs,
    )
    .0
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
    let ghost_pen = crate::pareto::ghost_rail_penalty(world, &net, &fast_metrics);
    let score = compute_weighted_score(
        &fast_metrics,
        &economics,
        &validation,
        config.weights,
        if surrogate_only {
            fast_ctx.surrogate_baseline().avg_travel_time_min
        } else {
            fast_ctx.baseline().avg_travel_time_min
        },
    ) - overlap_penalty
        - ghost_pen;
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
            if specs[i].mode == TransitMode::Metro && specs[j].mode == TransitMode::Metro {
                // Parallel heavy-rail tunnels are hugely wasteful; penalize strictly above 32% excess overlap.
                if ov > 0.32 {
                    pen += ((ov - 0.32) as f64) * 58.0;
                }
            } else if specs[i].mode == specs[j].mode {
                // Same-tier surface lines sharing >48% of street length are redundant
                if ov > 0.48 {
                    pen += ((ov - 0.48) as f64) * 14.0;
                }
            } else if ov > 0.65 {
                // Cross-tier convergence (e.g. local bus feeder sharing an approach avenue with express Tram/BRT)
                // is healthy up to 65%; only penalize extreme corridor duplication.
                pen += ((ov - 0.65) as f64) * 7.0;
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
                (l.planning_round_trip_s(world, &eval.network.stops) / 60.0).clamp(10.0, 180.0)
            })
            .unwrap_or(45.0);

        let raw_hw = if lr.peak_load_factor > 0.88 {
            ((cur_hw as f32) * (0.82 / lr.peak_load_factor)).floor() as u32
        } else if lr.daily_boardings < 350 && lr.peak_load_factor < 0.35 {
            900
        } else {
            // Exact Mohring (1972) / Jara-Diaz & Gschwender (2003) Square-Root Law using FULL
            // economic vehicle-hour cost (hourly OPEX + 25y amortized rolling stock & depot share)
            // and smooth low-load relaxation so lightly loaded lines (<22% peak load) avoid running
            // empty 4-minute headways while busy trunks stay frequent!
            let c_veh_usd_hr: f32 = match sp.mode {
                TransitMode::Bus => 175.0,
                TransitMode::Brt => 245.0,
                TransitMode::Tram => 390.0,
                TransitMode::Metro => 1_150.0,
            };
            let t_cycle_hr = (rt_min / 60.0).clamp(0.15, 3.0);
            let q_peak_pax_hr = ((lr.daily_boardings as f32) * 0.085).max(12.0);
            let budget_mult = if over_budget { 1.25 } else { 1.0 };
            let low_load_mult = if lr.peak_load_factor < 0.25 {
                (0.25 / lr.peak_load_factor.max(0.05))
                    .sqrt()
                    .clamp(1.0, 1.55)
            } else {
                1.0
            };
            let h_star_s = 3600.0
                * ((2.0 * c_veh_usd_hr * t_cycle_hr) / (45.0 * q_peak_pax_hr)).sqrt()
                * budget_mult
                * low_load_mult;
            (h_star_s.clamp(min_hw as f32, 900.0)).round() as u32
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

    // Project baseline OD demand onto urban arterial edges (< 2ms!) to discover real polycentric hubs & spines!
    let edge_flows = fast_ctx.car_desire_flows();
    let max_new = config.max_new_lines.min(60);
    let num_corridors = (max_new * 3).clamp(64, 128);
    let (mut corridors, hubs) =
        discover_candidate_corridors_with_flows(world, demand, Some(&edge_flows), num_corridors);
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
    let mut route_cache =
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
    let mut ring_ids: Vec<usize> = corridors
        .iter()
        .filter(|c| c.role == CorridorRole::Ring)
        .map(|c| c.id)
        .collect();
    let mut feeder_ids: Vec<usize> = corridors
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
        let too_close = g.iter().any(|l| {
            route_cache.surface_edge_overlap_ratio(l.corridor_idx, l.mode, cid, mode) > max_ov
        });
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
            for &fid in feeder_ids
                .iter()
                .take(max_new.saturating_sub(g.len()).min(3))
            {
                if route_cache.supports(fid, TransitMode::Bus) {
                    add_non_overlapping(&mut g, fid, TransitMode::Bus, false, false, 480, 0.50);
                }
            }
            if !g.is_empty() {
                seed_genomes.push(g);
            }

            // Seed 1b: Full-Coverage Bus Network (up to max_new lines across Trunks + Rings + Feeders)
            if max_new >= 8 {
                let mut g_full = Vec::new();
                let bus_trunk_cap = (max_new / 2).clamp(6, 22);
                for &c in trunk_corridors.iter().take(bus_trunk_cap) {
                    if g_full.len() >= max_new {
                        break;
                    }
                    if route_cache.supports(c.id, TransitMode::Bus) {
                        add_non_overlapping(
                            &mut g_full,
                            c.id,
                            TransitMode::Bus,
                            false,
                            false,
                            420,
                            0.62,
                        );
                    }
                }
                for &cid in ring_ids.iter().chain(feeder_ids.iter()) {
                    if g_full.len() >= max_new {
                        break;
                    }
                    if route_cache.supports(cid, TransitMode::Bus) {
                        add_non_overlapping(
                            &mut g_full,
                            cid,
                            TransitMode::Bus,
                            false,
                            false,
                            450,
                            0.60,
                        );
                    }
                }
                if g_full.len() > 5 {
                    seed_genomes.push(g_full);
                }
            }
        }

        // Seed 2: European Pulse-Hub Tram Core + Rings + Bus Feeders (Darmstadt / Zurich / Frankfurt VGF archetype!)
        if allowed.contains(&TransitMode::Tram) {
            let mut g = Vec::new();
            let tram_cap = (max_new / 3).clamp(4, 14).min(max_new);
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
                        0.55,
                    );
                }
            }
            let ring_cap = (max_new / 5).clamp(2, 8);
            for &rid in ring_ids.iter().take(ring_cap) {
                if g.len() >= max_new {
                    break;
                }
                let pref = if allowed.contains(&TransitMode::Bus) {
                    TransitMode::Bus
                } else {
                    TransitMode::Tram
                };
                if let Some(m) = pick_cached_mode(rid, &route_cache, &allowed, pref) {
                    add_non_overlapping(&mut g, rid, m, m == TransitMode::Brt, true, 420, 0.58);
                }
            }
            if allowed.contains(&TransitMode::Bus) {
                for &fid in &feeder_ids {
                    if g.len() >= max_new {
                        break;
                    }
                    if route_cache.supports(fid, TransitMode::Bus) {
                        add_non_overlapping(&mut g, fid, TransitMode::Bus, false, false, 480, 0.58);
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
            let brt_cap = (max_new / 3).clamp(3, 10).min(max_new);
            for &c in &trunk_corridors {
                if g.len() >= brt_cap {
                    break;
                }
                if let Some(m) = pick_cached_mode(c.id, &route_cache, &allowed, TransitMode::Brt) {
                    add_non_overlapping(&mut g, c.id, m, m == TransitMode::Brt, true, 240, 0.55);
                }
            }
            if allowed.contains(&TransitMode::Bus) {
                for &cid in ring_ids.iter().chain(feeder_ids.iter()) {
                    if g.len() >= max_new {
                        break;
                    }
                    if route_cache.supports(cid, TransitMode::Bus) {
                        add_non_overlapping(&mut g, cid, TransitMode::Bus, false, false, 420, 0.58);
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
            let trunk_cap = (max_new / 2).clamp(6, 20).min(max_new);
            let rapid_cap = (trunk_cap / 2).clamp(4, 10);
            for (i, &c) in trunk_corridors.iter().enumerate() {
                if g.len() >= trunk_cap {
                    break;
                }
                let pref = if i < rapid_cap {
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
                        0.55,
                    );
                }
            }
            let ring_cap = (max_new / 4).clamp(3, 10);
            for &rid in ring_ids.iter().take(ring_cap) {
                if g.len() >= max_new {
                    break;
                }
                if let Some(m) = pick_cached_mode(rid, &route_cache, &allowed, TransitMode::Bus) {
                    add_non_overlapping(&mut g, rid, m, m == TransitMode::Brt, true, 420, 0.58);
                }
            }
            if allowed.contains(&TransitMode::Bus) {
                for &fid in &feeder_ids {
                    if g.len() >= max_new {
                        break;
                    }
                    if route_cache.supports(fid, TransitMode::Bus) {
                        add_non_overlapping(&mut g, fid, TransitMode::Bus, false, false, 480, 0.58);
                    }
                }
            }
            if !g.is_empty() {
                seed_genomes.push(g);
            }
        }

        // Seed 5: Metropolitan Multi-Line Metro Backbone (2..5 crossing spines!) + Tram/BRT + Bus Web up to max_new!
        if allowed.contains(&TransitMode::Metro) {
            let metro_target = (max_new / 6).clamp(2, 5).min(max_new);
            let rapid_target = (max_new / 3).clamp(3, 12);
            for metro_cap in [metro_target.min(2), metro_target] {
                if metro_cap == 0 {
                    continue;
                }
                let mut g = Vec::new();
                let mut metro_added = 0usize;
                let mut rapid_added = 0usize;
                // Prioritize the longest clean multi-hub corridors for underground Metro spines!
                let mut metro_ranked: Vec<&CandidateCorridor> = trunk_corridors.clone();
                metro_ranked.sort_by(|a, b| {
                    let la = route_cache
                        .get(a.id, TransitMode::Metro)
                        .map(|t| t.length_m * (1.0 + 0.25 * a.hub_points.len() as f32))
                        .unwrap_or(0.0);
                    let lb = route_cache
                        .get(b.id, TransitMode::Metro)
                        .map(|t| t.length_m * (1.0 + 0.25 * b.hub_points.len() as f32))
                        .unwrap_or(0.0);
                    lb.total_cmp(&la)
                });
                for &c in &metro_ranked {
                    if metro_added >= metro_cap || g.len() >= max_new {
                        break;
                    }
                    if route_cache.supports(c.id, TransitMode::Metro) {
                        let prev = g.len();
                        add_non_overlapping(
                            &mut g,
                            c.id,
                            TransitMode::Metro,
                            false,
                            false,
                            300,
                            0.34,
                        );
                        if g.len() > prev {
                            metro_added += 1;
                        }
                    }
                }
                for &c in &trunk_corridors {
                    if g.len() >= max_new {
                        break;
                    }
                    let pref = if rapid_added < rapid_target && allowed.contains(&TransitMode::Tram)
                    {
                        TransitMode::Tram
                    } else if rapid_added < rapid_target && allowed.contains(&TransitMode::Brt) {
                        TransitMode::Brt
                    } else if allowed.contains(&TransitMode::Bus) {
                        TransitMode::Bus
                    } else {
                        allowed[0]
                    };
                    if let Some(m) = pick_cached_mode(c.id, &route_cache, &allowed, pref) {
                        let prev = g.len();
                        add_non_overlapping(
                            &mut g,
                            c.id,
                            m,
                            matches!(m, TransitMode::Tram | TransitMode::Brt),
                            true,
                            if m == TransitMode::Bus { 420 } else { 300 },
                            0.58,
                        );
                        if g.len() > prev && matches!(m, TransitMode::Tram | TransitMode::Brt) {
                            rapid_added += 1;
                        }
                    }
                }
                let ring_cap = (max_new / 4).clamp(3, 12);
                for &rid in ring_ids.iter().take(ring_cap) {
                    if g.len() >= max_new {
                        break;
                    }
                    let pref = if allowed.contains(&TransitMode::Bus) {
                        TransitMode::Bus
                    } else {
                        allowed[0]
                    };
                    if let Some(m) = pick_cached_mode(rid, &route_cache, &allowed, pref) {
                        add_non_overlapping(&mut g, rid, m, m == TransitMode::Brt, true, 420, 0.58);
                    }
                }
                if allowed.contains(&TransitMode::Bus) {
                    for &fid in &feeder_ids {
                        if g.len() >= max_new {
                            break;
                        }
                        if route_cache.supports(fid, TransitMode::Bus) {
                            add_non_overlapping(
                                &mut g,
                                fid,
                                TransitMode::Bus,
                                false,
                                false,
                                450,
                                0.60,
                            );
                        }
                    }
                }
                if !g.is_empty() {
                    seed_genomes.push(g);
                }
                if metro_cap == metro_target {
                    break;
                }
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
        let mut base_eval_net = base_network.clone();
        let base_tt = fast_ctx.period_tt_for_network(world, &base_eval_net);
        for line in &mut base_eval_net.lines {
            line.planning_cycle_s = Some(line.peak_cycle_s(world, &base_eval_net.stops, &base_tt));
        }
        let ev = eval_network(world, &fast_ctx, config, base_eval_net);
        evaluated_count += 1;
        exact_archive.push(ev);
    }

    // MOEA/D-style 4-track Pareto-decomposed incumbents:
    //   Track 0 = Balanced (user ObjectiveWeights)
    //   Track 1 = High-Ridership & Full-City Coverage (all modes, CO2 & Mohring disciplined)
    //   Track 2 = Mid-Tier Rapid Transit (high PT/time with moderate-CAPEX discipline for Tram/BRT+Bus webs)
    //   Track 3 = Low-Cost / High-ROI (lean budget-efficient networks)
    const NUM_TRACKS: usize = 4;
    let mut track_cur: [Option<SearchState>; NUM_TRACKS] = [None, None, None, None];
    let mut track_best: [Option<SearchState>; NUM_TRACKS] = [None, None, None, None];
    let track_score = |track: usize,
                       genome: &[UnlockedLineSpec],
                       ev: &EvaluatedCandidate,
                       rc: &CorridorRouteCache|
     -> f64 {
        let base = fast_ctx.surrogate_baseline().avg_travel_time_min.max(5.0) as f64;
        let feas_pen = if ev.validation.error_count > 0 {
            500.0 + (ev.validation.error_count as f64) * 150.0
        } else {
            0.0
        } + if !ev.within_budget {
            400.0
                + ((ev.economics.capex_utilization_pct - 100.0).max(0.0)
                    + (ev.economics.opex_utilization_pct - 100.0).max(0.0))
                    * 2.5
        } else {
            0.0
        };
        let time_gain = ((base - ev.fast_metrics.avg_travel_time_min as f64) / base) * 100.0;
        let welfare_gain = ((ev.fast_metrics.welfare_gain_min as f64) / base) * 100.0;
        let mob_gain = 0.55 * time_gain + 0.45 * welfare_gain;
        let p90_gain =
            ((base * 1.8 - ev.fast_metrics.p90_travel_time_min as f64) / (base * 1.8)) * 100.0;
        let pt = ev.fast_metrics.transit_share_pct as f64;
        let crowd_pen = if ev.fast_metrics.peak_crowding_ratio > 1.05 {
            ((ev.fast_metrics.peak_crowding_ratio - 1.05) as f64).min(2.5) * 12.0
        } else {
            0.0
        };
        let co2_deficit_pen = if ev.economics.annual_co2_saved_tons < 0.0 {
            (-ev.economics.annual_co2_saved_tons / 1000.0).min(25.0) * 1.6
        } else {
            0.0
        };
        match track {
            0 => ev.score - co2_deficit_pen * 0.5,
            1 => {
                // High-ridership & welfare track (disciplined cost, anti-duplication,
                // physical mode-utilization, CO2, and geometry cleanliness!)
                let gentle_cost = (ev.economics.npv_net_cost_m.max(0.0) / 220.0).ln_1p() * 2.2
                    + ev.economics.npv_net_cost_m.max(0.0) * 0.0025;
                let ov_pen = compute_genome_overlap_penalty(genome, rc);
                let ghost_pen =
                    crate::pareto::ghost_rail_penalty(world, &ev.network, &ev.fast_metrics);
                pt * 2.4 + mob_gain * 1.15 + p90_gain * 0.55
                    - gentle_cost
                    - crowd_pen
                    - ov_pen
                    - ghost_pen
                    - co2_deficit_pen
                    - (ev.validation.warning_count as f64) * 0.55
                    - feas_pen
            }
            2 => {
                // Mid-tier rapid transit track: rewards high PT share & welfare/time gains across
                // multi-line Tram/BRT + Bus webs while steering clear of multi-billion mega-rail.
                let cap = ev.economics.capex_total_m.max(0.0);
                let mid_cost = (cap / 180.0).ln_1p() * 4.5 + (cap - 1100.0).max(0.0) * 0.012;
                let ov_pen = compute_genome_overlap_penalty(genome, rc);
                let ghost_pen =
                    crate::pareto::ghost_rail_penalty(world, &ev.network, &ev.fast_metrics);
                pt * 2.1 + mob_gain * 1.05 + p90_gain * 0.55
                    - mid_cost
                    - crowd_pen
                    - ov_pen
                    - ghost_pen
                    - co2_deficit_pen
                    - (ev.validation.warning_count as f64) * 0.85
                    - feas_pen
            }
            _ => {
                // Low-cost / high-ROI track
                let cost_term = if ev.economics.npv_net_cost_m >= 0.0 {
                    ev.economics.npv_net_cost_m * 0.05
                        + (ev.economics.npv_net_cost_m / 25.0).ln_1p() * 8.0
                } else {
                    ev.economics.npv_net_cost_m * 0.03
                };
                ev.score - cost_term * 0.45
            }
        }
    };

    // Parallel Stage-A seed portfolio evaluation (using fast surrogate + exact for baseline)
    emit(
        0,
        config.max_iterations,
        evaluated_count,
        0,
        0.0,
        format!(
            "Evaluating {} pulse-hub seed portfolios...",
            seed_genomes.len()
        ),
        None,
    );
    let seed_results: Vec<
        Option<(
            Vec<UnlockedLineSpec>,
            Vec<Option<usize>>,
            EvaluatedCandidate,
        )>,
    > = seed_genomes
        .into_par_iter()
        .map(|genome| {
            if cancel.map(|c| c.load(Ordering::Relaxed)).unwrap_or(false) {
                return None;
            }
            let (net, spec_lines) = materialize_network_cached(
                world,
                &fast_ctx,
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
        let st = SearchState {
            genome: genome.clone(),
            spec_lines,
            eval: ev.clone(),
        };
        for tr in 0..NUM_TRACKS {
            let better = track_best[tr]
                .as_ref()
                .map(|b| {
                    track_score(tr, &genome, &ev, &route_cache)
                        > track_score(tr, &b.genome, &b.eval, &route_cache)
                })
                .unwrap_or(true);
            if better {
                track_best[tr] = Some(st.clone());
                track_cur[tr] = Some(st.clone());
            }
        }
        surrogate_pool.push((genome, ev));
        let best_sc = track_best[0].as_ref().map(|b| b.eval.score).unwrap_or(0.0);
        emit(
            0,
            config.max_iterations,
            evaluated_count,
            surrogate_pool.len().min(config.pareto_count),
            best_sc,
            format!("Synthesized seed portfolio {idx}..."),
            track_best[0].as_ref().map(|b| &b.eval.network),
        );
    }
    if dropped_rl_seeds > 0 {
        let best_sc = track_best[0].as_ref().map(|b| b.eval.score).unwrap_or(0.0);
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

    // Compute initial unmet car demand per H3 zone for each track!
    let mut track_unmet: [Vec<f32>; NUM_TRACKS] = std::array::from_fn(|tr| {
        track_best[tr]
            .as_ref()
            .map(|st| fast_ctx.evaluate_with_unmet(world, &st.eval.network).1)
            .unwrap_or_default()
    });

    // -----------------------------------------------------------------------
    // Stage B: Multi-Incumbent Batch-Parallel Demand-Guided TNDP ALNS (9 Smart Operators!)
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
    let total_iters = if max_new == 0 {
        0
    } else {
        config.max_iterations
    };
    let batch_size: usize = 4;
    let cg_iter = if total_iters >= 5 && max_new >= 2 {
        (total_iters * 2 / 5).max(3)
    } else {
        0
    };

    for iter in 1..=total_iters {
        if is_cancelled() {
            return Err(OptError::Cancelled);
        }

        // Mid-ALNS Graph-Level TNDP Column Generation + Empty-Tail Trimming Pricing Pass:
        // Synthesizes fresh corridors directly from residual unmet car OD pairs and trims dead
        // `< 8%` outer tails on leading incumbents, expanding the search space beyond static seeds!
        if iter == cg_iter {
            let mut merged_unmet: BTreeMap<(u16, u16), f32> = BTreeMap::new();
            for tr in [0usize, 1usize] {
                if let Some(ref st) = track_best[tr] {
                    let (unmet_m, _) = fast_ctx.evaluate_with_unmet(world, &st.eval.network);
                    for &(oz, dz, flow) in &unmet_m.top_unmet_od {
                        let key = if oz <= dz { (oz, dz) } else { (dz, oz) };
                        let entry = merged_unmet.entry(key).or_insert(0.0);
                        if flow > *entry {
                            *entry = flow;
                        }
                    }
                }
            }
            let mut unmet_od_vec: Vec<(u16, u16, f32)> = merged_unmet
                .into_iter()
                .map(|((oz, dz), f)| (oz, dz, f))
                .collect();
            unmet_od_vec.sort_by(|a, b| b.2.total_cmp(&a.2));

            let dyn_corrs = synthesize_dynamic_corridors_from_unmet_od(
                &corridors,
                demand,
                &hubs,
                &unmet_od_vec,
                route_cache.city_span_m,
                12,
            );
            let new_cids = if !dyn_corrs.is_empty() {
                let ids = route_cache.append_dynamic_corridors(world, demand, &dyn_corrs, &allowed);
                for (c, &cid) in dyn_corrs.iter().zip(ids.iter()) {
                    if c.role == CorridorRole::Ring {
                        ring_ids.push(cid);
                    } else if c.role == CorridorRole::Feeder {
                        feeder_ids.push(cid);
                    }
                }
                corridors.extend(dyn_corrs);
                ids
            } else {
                Vec::new()
            };

            let mut cg_proposals: Vec<Vec<UnlockedLineSpec>> = Vec::new();
            for tr in [0usize, 1usize] {
                let Some(st) = track_best[tr].clone() else {
                    continue;
                };
                // 1) Empty-Tail Trimming proposal for this track's champion (guarding corridor uniqueness)
                let mut trimmed_genome = st.genome.clone();
                let mut used_cids: BTreeSet<usize> =
                    trimmed_genome.iter().map(|l| l.corridor_idx).collect();
                let mut any_trimmed = false;
                for (si, sp) in trimmed_genome.iter_mut().enumerate() {
                    if let Some(li) = st.spec_lines.get(si).copied().flatten() {
                        if let Some(seg_pax) = st.eval.fast_metrics.line_seg_peak_pax.get(li) {
                            if let Some(new_cid) = route_cache.trim_corridor_from_segment_loads(
                                world,
                                demand,
                                &mut corridors,
                                sp.corridor_idx,
                                sp.mode,
                                seg_pax,
                                &allowed,
                            ) {
                                if !used_cids.contains(&new_cid) {
                                    used_cids.remove(&sp.corridor_idx);
                                    used_cids.insert(new_cid);
                                    sp.corridor_idx = new_cid;
                                    any_trimmed = true;
                                }
                            }
                        }
                    }
                }
                if any_trimmed {
                    let k = genome_key(&trimmed_genome);
                    if !seen_keys.contains(&k) {
                        cg_proposals.push(trimmed_genome);
                    }
                }

                // 2) Column-Generation unmet-OD injection proposal
                if st.genome.len() < max_new && !new_cids.is_empty() {
                    let best_cg = new_cids
                        .iter()
                        .copied()
                        .filter(|&cid| !st.genome.iter().any(|l| l.corridor_idx == cid))
                        .filter_map(|cid| {
                            let pref = match corridors[cid].role {
                                CorridorRole::Trunk => {
                                    if allowed.contains(&TransitMode::Tram) {
                                        TransitMode::Tram
                                    } else if allowed.contains(&TransitMode::Brt) {
                                        TransitMode::Brt
                                    } else {
                                        allowed[0]
                                    }
                                }
                                CorridorRole::Ring | CorridorRole::Feeder => {
                                    if allowed.contains(&TransitMode::Bus) {
                                        TransitMode::Bus
                                    } else {
                                        allowed[0]
                                    }
                                }
                            };
                            let m = pick_cached_mode(cid, &route_cache, &allowed, pref)?;
                            let max_ov = st
                                .genome
                                .iter()
                                .map(|l| {
                                    route_cache.surface_edge_overlap_ratio(
                                        l.corridor_idx,
                                        l.mode,
                                        cid,
                                        m,
                                    )
                                })
                                .fold(0.0f32, f32::max);
                            if max_ov > 0.58 {
                                return None;
                            }
                            let sc = corridors[cid].daily_demand_score * (1.0 - max_ov * 0.8);
                            Some((cid, m, sc))
                        })
                        .max_by(|a, b| a.2.total_cmp(&b.2));

                    if let Some((cid, m, _)) = best_cg {
                        let mut g = st.genome.clone();
                        g.push(UnlockedLineSpec {
                            corridor_idx: cid,
                            mode: m,
                            dedicated_lane: matches!(m, TransitMode::Brt | TransitMode::Tram),
                            tsp_enabled: matches!(m, TransitMode::Brt | TransitMode::Tram),
                            peak_headway_s: if m == TransitMode::Bus { 420 } else { 300 },
                        });
                        let k = genome_key(&g);
                        if !seen_keys.contains(&k) {
                            cg_proposals.push(g);
                        }
                    }
                }
            }

            if !cg_proposals.is_empty() {
                let cg_results: Vec<_> = cg_proposals
                    .into_par_iter()
                    .map(|cand| {
                        let (net, spec_lines) = materialize_network_cached(
                            world,
                            &fast_ctx,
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
                        Some((cand, spec_lines, ev))
                    })
                    .collect();

                for item in cg_results.into_iter().flatten() {
                    let (cand, spec_lines, ev) = item;
                    let key = genome_key(&cand);
                    if !seen_keys.insert(key) {
                        continue;
                    }
                    evaluated_count += 1;
                    let st = SearchState {
                        genome: cand.clone(),
                        spec_lines,
                        eval: ev.clone(),
                    };
                    for tr in 0..NUM_TRACKS {
                        let sc = track_score(tr, &cand, &ev, &route_cache);
                        let prev = track_best[tr]
                            .as_ref()
                            .map(|b| track_score(tr, &b.genome, &b.eval, &route_cache))
                            .unwrap_or(f64::NEG_INFINITY);
                        if sc > prev {
                            track_best[tr] = Some(st.clone());
                            track_cur[tr] = Some(st.clone());
                        }
                    }
                    surrogate_pool.push((cand, ev));
                }
            }
        }

        let track = ((iter - 1) as usize) % NUM_TRACKS;

        // Synchronized per-track SA restart onto THAT track's champion so Track 1 (high-coverage)
        // and Track 2 (mid-tier rapid) never get yanked back to Track 0's smaller low-cost network!
        if iter > NUM_TRACKS as u32 && ((iter - 1) / NUM_TRACKS as u32) % 5 == 0 {
            if let Some(ref best) = track_best[track] {
                track_cur[track] = Some(best.clone());
            }
        }
        // Refresh unmet-demand map periodically on the active track's incumbent
        if ((iter - 1) / NUM_TRACKS as u32) % 3 == 0 {
            if let Some(ref cur) = track_cur[track] {
                track_unmet[track] = fast_ctx.evaluate_with_unmet(world, &cur.eval.network).1;
            }
        }
        let Some(cur) = track_cur[track].as_ref() else {
            continue;
        };
        let cur_genome = &cur.genome;
        let cur_spec_lines = &cur.spec_lines;
        let cur_eval = &cur.eval;
        let unmet_zones = &track_unmet[track];

        // Generate a diverse batch of `batch_size` candidate mutations from the current incumbent
        let mut batch_proposals: Vec<(usize, Vec<UnlockedLineSpec>)> =
            Vec::with_capacity(batch_size);
        let mut batch_keys: Vec<GenomeKey> = Vec::with_capacity(batch_size);

        let score_unused_corridor = |cid: usize,
                                     mode: TransitMode,
                                     existing: &[UnlockedLineSpec]|
         -> f32 {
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
            } else if crate::pareto::ghost_rail_penalty(
                world,
                &cur_eval.network,
                &cur_eval.fast_metrics,
            ) > 1.0
            {
                // Actively downgrade or prune under-utilized ghost heavy rail on ALL tracks!
                eff_weights[3] *= 2.6;
                eff_weights[1] *= 1.8;
                eff_weights[2] *= 0.4;
            } else if matches!(track, 1 | 2) && cur_genome.len() < max_new {
                // High-ridership & Mid-tier rapid tracks favor expanding coverage up to `max_new`
                eff_weights[0] *= 1.7;
                eff_weights[2] *= if track == 1 { 1.4 } else { 1.2 };
                eff_weights[4] *= 1.5;
                eff_weights[7] *= 1.8;
                eff_weights[8] *= 1.9;
                eff_weights[1] *= 0.45;
                eff_weights[3] *= 0.55;
            } else if track == 3 {
                // Low-cost / high-ROI track favors pruning & mode right-sizing
                eff_weights[1] *= 1.5;
                eff_weights[3] *= 1.5;
                eff_weights[4] *= 1.4;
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
                // 2: Capacity-Driven Mode Upgrade (targets busiest/most loaded line, avoiding parallel Metro duplication!)
                2 if !cand.is_empty() => {
                    let mut upgradable: Vec<(f32, usize, TransitMode)> = (0..cand.len())
                        .filter_map(|idx| {
                            let cur_rank = mode_rank(cand[idx].mode);
                            let cid = cand[idx].corridor_idx;
                            let &new_m = allowed.iter().find(|&&m| {
                                mode_rank(m) > cur_rank && route_cache.supports(cid, m)
                            })?;
                            if new_m == TransitMode::Metro {
                                let dup_metro = cand.iter().enumerate().any(|(j, other)| {
                                    j != idx
                                        && other.mode == TransitMode::Metro
                                        && route_cache.surface_edge_overlap_ratio(
                                            other.corridor_idx,
                                            TransitMode::Metro,
                                            cid,
                                            TransitMode::Metro,
                                        ) > 0.38
                                });
                                if dup_metro {
                                    return None;
                                }
                            }
                            let load_sc = cur_spec_lines
                                .get(idx)
                                .copied()
                                .flatten()
                                .and_then(|li| cur_eval.fast_metrics.line_ridership.get(li))
                                .map(|r| {
                                    r.peak_load_factor * 1000.0 + (r.daily_boardings as f32) * 0.1
                                })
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
                        cand[idx].peak_headway_s = if new_m == TransitMode::Metro {
                            360
                        } else {
                            ServiceProfile::default_for(new_m).peak_headway_s
                        };
                        executed_op = Some(2);
                    }
                }
                // 3: Under-Utilized Mode Downgrade (targets lowest ridership relative to mode capital tier!)
                3 if !cand.is_empty() => {
                    let mut downgradable: Vec<(f32, usize, TransitMode)> = (0..cand.len())
                        .filter_map(|idx| {
                            let cur_rank = mode_rank(cand[idx].mode);
                            let cid = cand[idx].corridor_idx;
                            let &new_m = allowed.iter().rev().find(|&&m| {
                                mode_rank(m) < cur_rank && route_cache.supports(cid, m)
                            })?;
                            let riders = cur_spec_lines
                                .get(idx)
                                .copied()
                                .flatten()
                                .and_then(|li| cur_eval.fast_metrics.line_ridership.get(li))
                                .map(|r| r.daily_boardings as f32)
                                .unwrap_or(0.0);
                            let target_riders = match cand[idx].mode {
                                TransitMode::Metro => 8_000.0f32,
                                TransitMode::Tram => 2_500.0f32,
                                TransitMode::Brt => 2_200.0f32,
                                TransitMode::Bus => 500.0f32,
                            };
                            Some((riders / target_riders, idx, new_m))
                        })
                        .collect();
                    downgradable.sort_by(|a, b| a.0.total_cmp(&b.0));
                    if !downgradable.is_empty() {
                        let (_, idx, new_m) =
                            downgradable[rng_index(&mut rng, downgradable.len().min(3))];
                        cand[idx].mode = new_m;
                        cand[idx].dedicated_lane = new_m == TransitMode::Brt;
                        cand[idx].peak_headway_s =
                            ServiceProfile::default_for(new_m).peak_headway_s;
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
                                dedicated_lane: matches!(
                                    mode,
                                    TransitMode::Tram | TransitMode::Brt
                                ),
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
            Option<(
                usize,
                Vec<UnlockedLineSpec>,
                Vec<Option<usize>>,
                EvaluatedCandidate,
            )>,
        > = batch_proposals
            .into_par_iter()
            .map(|(actual_op, cand)| {
                if cancel.map(|c| c.load(Ordering::Relaxed)).unwrap_or(false) {
                    return None;
                }
                let (net, spec_lines) = materialize_network_cached(
                    world,
                    &fast_ctx,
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
        // Evaluate every proposal in the batch against the FROZEN active-track parent score,
        // and cross-update ALL 3 track champions whenever a proposal improves any track!
        let batch_parent_score = track_cur[track]
            .as_ref()
            .map(|c| track_score(track, &c.genome, &c.eval, &route_cache))
            .unwrap_or(f64::NEG_INFINITY);
        let mut best_accepted: Option<(f64, SearchState)> = None;

        for item in batch_results {
            let Some((actual_op, cand, spec_lines, ev)) = item else {
                continue;
            };
            let key = genome_key(&cand);
            if !seen_keys.insert(key) {
                continue;
            }
            evaluated_count += 1;

            let cand_track_sc = track_score(track, &cand, &ev, &route_cache);
            let st = SearchState {
                genome: cand.clone(),
                spec_lines: spec_lines.clone(),
                eval: ev.clone(),
            };

            let mut improved_any_track = false;
            for tr in 0..NUM_TRACKS {
                let sc = track_score(tr, &cand, &ev, &route_cache);
                let prev_best = track_best[tr]
                    .as_ref()
                    .map(|b| track_score(tr, &b.genome, &b.eval, &route_cache))
                    .unwrap_or(f64::NEG_INFINITY);
                if sc > prev_best {
                    track_best[tr] = Some(st.clone());
                    improved_any_track = true;
                    if tr == 0 {
                        any_improved_best = true;
                    }
                }
            }

            let accept = cand_track_sc >= batch_parent_score
                || ((cand_track_sc - batch_parent_score) / temp).exp() > (rng.next_f32() as f64);

            // Only advance the active track's current state when accepted on the ACTIVE track
            // (cross-track improvements still update their own `track_best[tr]` and reward `op_weights`).
            if accept {
                if best_accepted
                    .as_ref()
                    .map(|(bs, _)| cand_track_sc > *bs)
                    .unwrap_or(true)
                {
                    best_accepted = Some((cand_track_sc, st));
                }
            }
            if improved_any_track {
                op_weights[actual_op] = (op_weights[actual_op] + 0.65).min(6.0);
            } else if accept {
                op_weights[actual_op] = (op_weights[actual_op] + 0.14).min(6.0);
            } else {
                op_weights[actual_op] = (op_weights[actual_op] * 0.96).max(0.25);
            }
            surrogate_pool.push((cand, ev));
        }
        if let Some((_, next_st)) = best_accepted {
            track_cur[track] = Some(next_st);
        }

        if any_improved_best || iter % 3 == 0 || iter == total_iters {
            let bs = track_best[0].as_ref().map(|b| b.eval.score).unwrap_or(0.0);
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
                track_best[0].as_ref().map(|b| &b.eval.network),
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
        track_best[0].as_ref().map(|b| b.eval.score).unwrap_or(0.0),
        "Verifying top Pareto elites with exact 6-period full-day RAPTOR...".into(),
        track_best[0].as_ref().map(|b| &b.eval.network),
    );

    let elite_indices = select_verification_indices(&surrogate_pool, &config.econ);
    let verified_results: Vec<(Vec<EvaluatedCandidate>, u32)> = elite_indices
        .into_par_iter()
        .map(|idx| {
            if cancel.map(|c| c.load(Ordering::Relaxed)).unwrap_or(false) {
                return (Vec::new(), 0);
            }
            let (ref genome, ref surr_ev) = surrogate_pool[idx];
            let ov_pen = compute_genome_overlap_penalty(genome, &route_cache);
            let raw_ev = eval_network_mode(
                world,
                &fast_ctx,
                config,
                surr_ev.network.clone(),
                false,
                ov_pen,
            );
            let mut out = Vec::with_capacity(2);
            let mut extra_evals = 0u32;
            // Stage-C Analytical Polish: on each feasible shortlisted genome, prune dead proposed
            // bus stubs, downgrade ghost heavy rail, and apply exact Mohring square-root headways.
            // Keep BOTH `raw_ev` and any feasible `pol_ev` so exact 5-objective Pareto dominance
            // and user weights always decide (never silently discarding a superior verified finalist!).
            if !genome.is_empty() && raw_ev.is_feasible {
                let (mat_net, spec_lines) = materialize_network_cached(
                    world,
                    &fast_ctx,
                    &retained_base,
                    &route_cache,
                    &depot_sites,
                    genome,
                );
                if mat_net.lines.len() == raw_ev.network.lines.len() {
                    let mut pol_genome = genome.clone();
                    let mut changed = apply_mohring_headways(
                        world,
                        &mut pol_genome,
                        &spec_lines,
                        &raw_ev,
                        !raw_ev.within_budget,
                    );
                    if raw_ev.fast_metrics.total_trips >= 40_000.0 && pol_genome.len() > 1 {
                        let urban_ramp = ((raw_ev.fast_metrics.total_trips - 40_000.0) / 210_000.0)
                            .clamp(0.0, 1.0);
                        let min_bus =
                            (raw_ev.fast_metrics.total_trips * 0.0010).clamp(220.0, 750.0) as u32;
                        let min_metro = (raw_ev.fast_metrics.total_trips * 0.028)
                            .clamp(2_000.0, 18_000.0)
                            as u32;
                        let min_metro_per_km = 2_000.0 * urban_ramp;
                        let mut kept = Vec::with_capacity(pol_genome.len());
                        for (i, sp) in pol_genome.iter().enumerate() {
                            let li_opt = spec_lines.get(i).copied().flatten();
                            let lr_opt =
                                li_opt.and_then(|li| raw_ev.fast_metrics.line_ridership.get(li));
                            let boardings = lr_opt.map(|r| r.daily_boardings).unwrap_or(0);
                            let peak_load = lr_opt.map(|r| r.peak_load_factor).unwrap_or(0.0);
                            let line_len_km = li_opt
                                .and_then(|li| raw_ev.network.lines.get(li))
                                .map(|l| {
                                    (l.one_way_length_m(world, &raw_ev.network.stops) * 0.001)
                                        .max(1.0) as f64
                                })
                                .unwrap_or(0.0);
                            if sp.mode == TransitMode::Bus && boardings < min_bus {
                                changed = true;
                                continue;
                            }
                            // Right-size chronically overloaded Bus lines ONLY when projected post-Mohring
                            // load at the updated headway still exceeds 1.15 near minimum headway!
                            let orig_hw = genome
                                .get(i)
                                .map(|g0| g0.peak_headway_s.max(sp.mode.spec().min_headway_s))
                                .unwrap_or(sp.peak_headway_s)
                                .max(1);
                            let proj_load = peak_load * (sp.peak_headway_s as f32 / orig_hw as f32);
                            if sp.mode == TransitMode::Bus
                                && raw_ev.within_budget
                                && proj_load > 1.15
                                && sp.peak_headway_s <= TransitMode::Bus.spec().min_headway_s + 30
                            {
                                let up_mode = [TransitMode::Brt, TransitMode::Tram]
                                    .into_iter()
                                    .find(|&m| {
                                        config.allowed_modes.contains(&m)
                                            && route_cache.supports(sp.corridor_idx, m)
                                    });
                                if let Some(m) = up_mode {
                                    let mut upgraded = sp.clone();
                                    upgraded.mode = m;
                                    upgraded.dedicated_lane = true;
                                    upgraded.tsp_enabled = true;
                                    upgraded.peak_headway_s =
                                        upgraded.peak_headway_s.max(m.spec().min_headway_s);
                                    kept.push(upgraded);
                                    changed = true;
                                    continue;
                                }
                            }
                            // Downgrade underutilized heavy-rail lines (below physical ridership /
                            // pax-per-km threshold) to Tram/BRT ONLY when a replacement surface mode
                            // can physically carry the line's peak load within its headway limit!
                            let metro_floor =
                                (min_metro as f64).max(min_metro_per_km * line_len_km) as u32;
                            if sp.mode == TransitMode::Metro && boardings < metro_floor {
                                let metro_cap = TransitMode::Metro.spec().vehicle_capacity as f32;
                                let cur_hw = sp
                                    .peak_headway_s
                                    .max(TransitMode::Metro.spec().min_headway_s)
                                    as f32;
                                let viable_alt = [TransitMode::Tram, TransitMode::Brt]
                                    .into_iter()
                                    .filter(|&m| {
                                        config.allowed_modes.contains(&m)
                                            && route_cache.supports(sp.corridor_idx, m)
                                    })
                                    .find_map(|m| {
                                        let spec = m.spec();
                                        let repl_cap = (spec.vehicle_capacity as f32).max(1.0);
                                        let load_at_cur_hw = peak_load * (metro_cap / repl_cap);
                                        let min_hw = spec.min_headway_s;
                                        let target_hw = if load_at_cur_hw > 0.85 {
                                            (((cur_hw * (0.85 / load_at_cur_hw)).floor() as u32)
                                                / 30
                                                * 30)
                                                .max(min_hw)
                                        } else {
                                            (cur_hw as u32).max(min_hw)
                                        };
                                        let load_at_target =
                                            load_at_cur_hw * (target_hw as f32 / cur_hw.max(1.0));
                                        if load_at_target <= 1.15 {
                                            Some((m, target_hw))
                                        } else {
                                            None
                                        }
                                    });
                                if let Some((m, target_hw)) = viable_alt {
                                    let mut downgraded = sp.clone();
                                    downgraded.mode = m;
                                    downgraded.dedicated_lane = true;
                                    downgraded.tsp_enabled = true;
                                    downgraded.peak_headway_s = target_hw;
                                    kept.push(downgraded);
                                    changed = true;
                                    continue;
                                }
                            }
                            kept.push(sp.clone());
                        }
                        if !kept.is_empty() {
                            pol_genome = kept;
                        }
                    }
                    if changed {
                        let (pol_net, pol_map) = materialize_network_cached(
                            world,
                            &fast_ctx,
                            &retained_base,
                            &route_cache,
                            &depot_sites,
                            &pol_genome,
                        );
                        if !pol_map.iter().any(|x| x.is_none()) {
                            let pol_ov = compute_genome_overlap_penalty(&pol_genome, &route_cache);
                            let pol_ev =
                                eval_network_mode(world, &fast_ctx, config, pol_net, false, pol_ov);
                            extra_evals += 1;
                            if pol_ev.is_feasible && pol_ev.within_budget {
                                out.push(pol_ev);
                            }
                        }
                    }
                }
            }
            out.push(raw_ev);
            (out, extra_evals)
        })
        .collect();

    if is_cancelled() {
        return Err(OptError::Cancelled);
    }

    for (cands, extra_evals) in verified_results {
        evaluated_count += extra_evals;
        exact_archive.extend(cands);
    }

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
        baseline_avg_time_min: fast_ctx.baseline().avg_travel_time_min,
        baseline_car_vkt_km: fast_ctx.baseline().car_vkt_km,
        alternatives,
    })
}

/// Keep the baseline, candidates close to the operating budget, and a diverse
/// set of finalists for full-day verification. Each genome occurs only once.
pub(crate) fn select_verification_indices(
    pool: &[(Vec<UnlockedLineSpec>, EvaluatedCandidate)],
    econ: &econ_model::EconConfig,
) -> Vec<usize> {
    const LIMIT: usize = 32;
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
    for (objective, quota) in [3, 3, 3, 2, 2].into_iter().enumerate() {
        ranking.clone_from(&eligible);
        ranking.sort_by(|&a, &b| {
            pool[a].1.pareto_objectives()[objective]
                .total_cmp(&pool[b].1.pareto_objectives()[objective])
        });
        take_unique(&mut selected, &ranking, quota);
    }
    // Reserve remaining slots across log-CAPEX tiers so mid-budget Tram/BRT/1-Metro networks
    // always reach exact verification alongside lean Bus and full-scale Metro portfolios.
    if !eligible.is_empty() && selected.len() < LIMIT {
        let log_cap = |idx: usize| (1.0 + pool[idx].1.economics.capex_total_m.max(0.0) / 50.0).ln();
        let min_lc = eligible
            .iter()
            .map(|&i| log_cap(i))
            .fold(f64::INFINITY, f64::min);
        let max_lc = eligible
            .iter()
            .map(|&i| log_cap(i))
            .fold(f64::NEG_INFINITY, f64::max);
        let span = max_lc - min_lc;
        if span > 1e-6 {
            let mut tier_picks = Vec::new();
            for b in 0..4 {
                let lo = min_lc + span * (b as f64) / 4.0;
                let hi = min_lc + span * ((b + 1) as f64) / 4.0 + 1e-9;
                if let Some(&best_in_bin) = eligible
                    .iter()
                    .filter(|&&i| {
                        let lc = log_cap(i);
                        lc >= lo && lc <= hi && !selected.contains(&i)
                    })
                    .max_by(|&&a, &&b| pool[a].1.score.total_cmp(&pool[b].1.score))
                {
                    tier_picks.push(best_in_bin);
                }
            }
            take_unique(&mut selected, &tier_picks, 4);
        }
        ranking.clone_from(&eligible);
        ranking.sort_by(|&a, &b| pool[b].1.score.total_cmp(&pool[a].1.score));
        take_unique(&mut selected, &ranking, LIMIT);
    }
    take_unique(&mut selected, &borderline, LIMIT);
    selected
}
