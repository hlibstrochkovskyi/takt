use crate::config::{
    OptError, OptProgressSink, OptimizationResult, OptimizerConfig, OptimizerProgress, PreviewLine,
};
use crate::corridors::{
    discover_candidate_corridors, pick_depot_site_near, precompute_depot_sites, CandidateCorridor,
    CorridorRole,
};
use crate::pareto::{
    compute_weighted_score, select_pareto_alternatives, EvaluatedCandidate,
};
use core_types::{CityWorld, DepotId, LineId, MetersXY, StopId};
use demand_gen::{DemandModel, SplitMix64};
use econ_model::evaluate_economics;
use rayon::prelude::*;
use sim_engine::{FastEvalContext, SimConfig};
use std::collections::BTreeMap;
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
    // Ensure pre-existing baseline depots are never double-charged as brand-new CAPEX if they belong to existing lines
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

/// Materializes `retained_base + unlocked_specs` into a complete, engineering-consistent `TransitNetwork`
/// along with an exact `spec_idx -> Option<line_idx>` mapping into `net.lines`:
/// - NEVER mutates locked lines (stops, edges, service, or `depot_id`)!
/// - Preserves ALL authored transfer links from `retained_base`!
/// - Bin-packs ONLY newly proposed lines across individual depots' residual capacities and sizes
///   new depots strictly for remaining proposed fleet using precomputed dry peripheral sites!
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
                // Clear naive auto-assignment so bin-packer assigns cleanly below
                line.depot_id = None;
            }
            spec_line_map.push(Some(line_idx));
        } else {
            mode_counts[sp.mode as usize] -= 1;
            spec_line_map.push(None);
        }
    }

    // Bin-pack ONLY newly proposed lines (`idx >= base_line_count`) against individual depot residual capacities!
    // Step 1: Reserve capacity already consumed by retained/locked lines without touching their `depot_id`.
    let mut rem_cap: BTreeMap<u16, u32> = net
        .depots
        .iter()
        .map(|d| (d.id.0, d.capacity_vehicles))
        .collect();
    for line in &net.lines[..base_line_count] {
        if let Some(did) = line.depot_id {
            let ow = line.free_flow_one_way_time_s(world, &net.stops);
            let (_, tf) = line.fleet_requirement(ow);
            if let Some(r) = rem_cap.get_mut(&did.0) {
                *r = r.saturating_sub(tf);
            }
        }
    }

    // Step 2: Assign each newly proposed line to an existing matching-mode depot with enough residual capacity;
    // collect any proposed lines that still need a new depot.
    let mut overflow_by_mode: [Vec<(usize, u32)>; 4] = Default::default();
    for idx in base_line_count..net.lines.len() {
        let mode = net.lines[idx].mode;
        let ow = net.lines[idx].free_flow_one_way_time_s(world, &net.stops);
        let (_, tf) = net.lines[idx].fleet_requirement(ow);

        let fitting = net.depots.iter().find(|d| {
            d.mode == mode && rem_cap.get(&d.id.0).copied().unwrap_or(0) >= tf
        });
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

    // Step 3: For each mode with unassigned proposed fleet, build ONE right-sized depot near those lines
    // using `add_depot_raw` (NEVER mutates any locked line!).
    let modes = [
        TransitMode::Bus,
        TransitMode::Brt,
        TransitMode::Tram,
        TransitMode::Metro,
    ];
    let mut depot_slot = net.depots.len();
    for m in modes {
        let overflow = &overflow_by_mode[m as usize];
        if overflow.is_empty() {
            continue;
        }
        let needed_cap: u32 = overflow.iter().map(|&(_, tf)| tf).sum();
        let anchor = overflow
            .first()
            .and_then(|&(li, _)| net.lines[li].forward_stops.first().copied())
            .and_then(|sid| net.stops.get(sid.as_usize()))
            .map(|s| s.xy)
            .unwrap_or_default();
        let xy = pick_depot_site_near(depot_sites, anchor, depot_slot);
        depot_slot += 1;
        let did = net.add_depot_raw(world, format!("{m:?} Opt Depot"), m, xy, needed_cap.max(10), false);
        for &(li, _) in overflow {
            net.lines[li].depot_id = Some(did);
        }
    }

    // Rebuild automatic transfers AND restore all authored transfers from `retained_base` verbatim!
    net.rebuild_transfers();
    if !authored_transfers.is_empty() {
        let mut merged: BTreeMap<(u32, u32), TransferLink> = net
            .transfers
            .into_iter()
            .map(|t| ((t.from_stop.0, t.to_stop.0), t))
            .collect();
        for at in authored_transfers {
            merged.insert((at.from_stop.0, at.to_stop.0), at);
        }
        net.transfers = merged.into_values().collect();
    }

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
    let validation = validate_transit_network(world, &net);
    let fast_metrics = fast_ctx.evaluate(world, &net);
    // Charge farebox on SERVED linked riders (not double-counted transfers or denied boardings!)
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

pub(crate) fn corridor_supports_mode(corr: &CandidateCorridor, mode: TransitMode) -> bool {
    match mode {
        TransitMode::Tram => corr.approx_max_grade_pct <= 7.2,
        TransitMode::Brt => corr.approx_max_grade_pct <= 9.5,
        TransitMode::Bus | TransitMode::Metro => true,
    }
}

fn pick_feasible_mode_for_corridor(
    corr: &CandidateCorridor,
    allowed_sorted: &[TransitMode],
    preferred: TransitMode,
) -> Option<TransitMode> {
    if allowed_sorted.contains(&preferred) && corridor_supports_mode(corr, preferred) {
        return Some(preferred);
    }
    for &fallback in &[
        TransitMode::Brt,
        TransitMode::Bus,
        TransitMode::Tram,
        TransitMode::Metro,
    ] {
        if allowed_sorted.contains(&fallback) && corridor_supports_mode(corr, fallback) {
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

/// Hybrid RL + ALNS Multi-Objective Optimizer: when `policy` is provided (`.onnx` or `.json`),
/// runs masked neural policy rollouts to generate high-quality seed portfolios before ALNS
/// refinement and 5-objective NSGA-II Pareto extraction!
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

    // Deduplicate & sort allowed modes by physical hierarchy (Bus < BRT < Tram < Metro)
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
        "Building fast BPR + RAPTOR evaluator & discovering H3 corridors...".into(),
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

    let corridors = discover_candidate_corridors(world, demand, 18);
    if corridors.is_empty() {
        return Err(OptError::NoCorridors);
    }
    let depot_sites = precompute_depot_sites(world, demand);
    if is_cancelled() {
        return Err(OptError::Cancelled);
    }

    // Snapshot locked lines for strict release-build lock verification at the end!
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
    let max_new = config.max_new_lines.min(12);
    let mut rng = SplitMix64::new(config.seed ^ 0x4F50_5434);

    let mut archive: Vec<EvaluatedCandidate> = Vec::new();
    let mut evaluated_count = 0u32;

    // -----------------------------------------------------------------------
    // Stage A: Hierarchical Seed Portfolio Synthesis (respecting max_new == 0!)
    // -----------------------------------------------------------------------
    let mut seed_genomes: Vec<Vec<UnlockedLineSpec>> = Vec::new();
    seed_genomes.push(Vec::new()); // Seed 0: retained baseline only (zero new CAPEX)

    let trunk_corridors: Vec<&CandidateCorridor> = corridors
        .iter()
        .filter(|c| c.role == CorridorRole::Trunk)
        .collect();

    if max_new > 0 {
        // Seed 1: Ultra-low-CAPEX Bus Starter
        if allowed.contains(&TransitMode::Bus) {
            let mut g = Vec::new();
            for &c in trunk_corridors.iter().take(max_new.min(3)) {
                g.push(UnlockedLineSpec {
                    corridor_idx: c.id,
                    mode: TransitMode::Bus,
                    dedicated_lane: false,
                    tsp_enabled: false,
                    peak_headway_s: 420,
                });
            }
            if !g.is_empty() {
                seed_genomes.push(g);
            }
        }

        // Seed 2: Cost-Effective BRT + Bus Trunk-Feeder
        if allowed.contains(&TransitMode::Brt) {
            let mut g = Vec::new();
            for (i, &c) in trunk_corridors.iter().take(max_new.min(4)).enumerate() {
                let pref = if i < 2 { TransitMode::Brt } else { TransitMode::Bus };
                if let Some(mode) = pick_feasible_mode_for_corridor(c, &allowed, pref) {
                    g.push(UnlockedLineSpec {
                        corridor_idx: c.id,
                        mode,
                        dedicated_lane: mode == TransitMode::Brt,
                        tsp_enabled: true,
                        peak_headway_s: if mode == TransitMode::Brt { 240 } else { 420 },
                    });
                }
            }
            if !g.is_empty() {
                seed_genomes.push(g);
            }
        }

        // Seed 3: Balanced Tram + Bus Arterial Network
        if allowed.contains(&TransitMode::Tram) {
            let mut g = Vec::new();
            for (i, &c) in trunk_corridors.iter().take(max_new.min(5)).enumerate() {
                let pref = if i < 2 {
                    TransitMode::Tram
                } else if i < 3 {
                    TransitMode::Brt
                } else {
                    TransitMode::Bus
                };
                if let Some(mode) = pick_feasible_mode_for_corridor(c, &allowed, pref) {
                    g.push(UnlockedLineSpec {
                        corridor_idx: c.id,
                        mode,
                        dedicated_lane: matches!(mode, TransitMode::Brt | TransitMode::Tram),
                        tsp_enabled: true,
                        peak_headway_s: mode.spec().min_headway_s.max(300),
                    });
                }
            }
            if !g.is_empty() {
                seed_genomes.push(g);
            }
        }

        // Seed 4: High-Capacity Metro Spine + Surface Feeders
        if allowed.contains(&TransitMode::Metro) {
            let mut g = Vec::new();
            for (i, &c) in trunk_corridors.iter().take(max_new.min(5)).enumerate() {
                let pref = if i == 0 {
                    TransitMode::Metro
                } else if i == 1 {
                    TransitMode::Tram
                } else {
                    TransitMode::Bus
                };
                if let Some(mode) = pick_feasible_mode_for_corridor(c, &allowed, pref) {
                    g.push(UnlockedLineSpec {
                        corridor_idx: c.id,
                        mode,
                        dedicated_lane: matches!(mode, TransitMode::Brt | TransitMode::Tram),
                        tsp_enabled: true,
                        peak_headway_s: if mode == TransitMode::Metro { 180 } else { 360 },
                    });
                }
            }
            if !g.is_empty() {
                seed_genomes.push(g);
            }
        }

        // Seed 5: Dual-Line Metro Cross + Full Feeder Web
        if allowed.contains(&TransitMode::Metro) && max_new >= 4 && trunk_corridors.len() >= 4 {
            let mut g = Vec::new();
            for (i, &c) in trunk_corridors.iter().take(max_new.min(6)).enumerate() {
                let pref = if i < 2 {
                    TransitMode::Metro
                } else if i < 4 {
                    TransitMode::Brt
                } else {
                    TransitMode::Bus
                };
                if let Some(mode) = pick_feasible_mode_for_corridor(c, &allowed, pref) {
                    g.push(UnlockedLineSpec {
                        corridor_idx: c.id,
                        mode,
                        dedicated_lane: mode == TransitMode::Brt,
                        tsp_enabled: true,
                        peak_headway_s: if mode == TransitMode::Metro { 180 } else { 300 },
                    });
                }
            }
            if !g.is_empty() {
                seed_genomes.push(g);
            }
        }

        // Seed 6: Hierarchical Trunk + Hub-Snapped Feeders + Orbital Ring (deduplicated by role)
        let feeder_ring_ids: Vec<usize> = corridors
            .iter()
            .filter(|c| matches!(c.role, CorridorRole::Feeder | CorridorRole::Ring))
            .map(|c| c.id)
            .collect();
        let surface_allowed: Vec<TransitMode> = allowed
            .iter()
            .copied()
            .filter(|&m| m != TransitMode::Metro)
            .collect();
        if !feeder_ring_ids.is_empty() && !surface_allowed.is_empty() && max_new >= 3 {
            let mut g = Vec::new();
            let trunk_pref = if allowed.contains(&TransitMode::Metro) {
                TransitMode::Metro
            } else if allowed.contains(&TransitMode::Brt) {
                TransitMode::Brt
            } else if allowed.contains(&TransitMode::Tram) {
                TransitMode::Tram
            } else {
                TransitMode::Bus
            };
            let feeder_pref = if surface_allowed.contains(&TransitMode::Bus) {
                TransitMode::Bus
            } else if surface_allowed.contains(&TransitMode::Tram) {
                TransitMode::Tram
            } else {
                surface_allowed[0]
            };
            for &c in trunk_corridors.iter().take(max_new.min(2)) {
                if let Some(mode) = pick_feasible_mode_for_corridor(c, &allowed, trunk_pref) {
                    g.push(UnlockedLineSpec {
                        corridor_idx: c.id,
                        mode,
                        dedicated_lane: matches!(mode, TransitMode::Brt | TransitMode::Tram),
                        tsp_enabled: true,
                        peak_headway_s: ServiceProfile::default_for(mode).peak_headway_s,
                    });
                }
            }
            for &cid in feeder_ring_ids.iter() {
                if g.len() >= max_new || g.len() >= 6 {
                    break;
                }
                if g.iter().any(|l| l.corridor_idx == cid) {
                    continue;
                }
                if let Some(mode) =
                    pick_feasible_mode_for_corridor(&corridors[cid], &surface_allowed, feeder_pref)
                {
                    g.push(UnlockedLineSpec {
                        corridor_idx: cid,
                        mode,
                        dedicated_lane: mode == TransitMode::Brt,
                        tsp_enabled: true,
                        peak_headway_s: ServiceProfile::default_for(mode).peak_headway_s,
                    });
                }
            }
            if !g.is_empty() {
                seed_genomes.push(g);
            }
        }
    }

    // Stage A+: Hybrid RL Policy Rollouts (if an ONNX/JSON neural policy is attached!)
    // Pass trunk-only view so RL action space 0..6 stays 100% invariant to feeder/ring synthesis!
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

    // Evaluate base_network as-is if it contained previously proposed unlocked lines
    if base_network
        .lines
        .iter()
        .any(|l| l.lock_state == LockState::Proposed)
    {
        let ev = eval_network(world, &fast_ctx, config, base_network.clone());
        evaluated_count += 1;
        archive.push(ev);
    }

    #[derive(Clone)]
    struct SearchState {
        genome: Vec<UnlockedLineSpec>,
        spec_lines: Vec<Option<usize>>,
        eval: EvaluatedCandidate,
    }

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

    // Exact ordered-genome cache so revisited ALNS / RL states return in ~0.001ms!
    let mut eval_cache: BTreeMap<GenomeKey, (Vec<Option<usize>>, EvaluatedCandidate)> =
        BTreeMap::new();

    // Keep `(genome, spec_lines, eval)` strictly paired so SA restarts never compare against a stale incumbent
    // and line ridership/CAPEX lookups always resolve to the exact materialized line index!
    let mut cur_state: Option<SearchState> = None;
    let mut best_state: Option<SearchState> = None;

    // Parallel Stage-A seed portfolio evaluation (deterministic ordered fold!)
    emit(
        0,
        config.max_iterations,
        evaluated_count,
        0,
        0.0,
        format!("Evaluating {} seed portfolios in parallel...", seed_genomes.len()),
        None,
    );
    let seed_results: Vec<Option<(Vec<UnlockedLineSpec>, Vec<Option<usize>>, EvaluatedCandidate)>> =
        seed_genomes
            .into_par_iter()
            .map(|genome| {
                if cancel.map(|c| c.load(Ordering::Relaxed)).unwrap_or(false) {
                    return None;
                }
                let (net, spec_lines) = materialize_network_mapped(
                    world,
                    &retained_base,
                    &corridors,
                    &depot_sites,
                    &genome,
                );
                // Drop any seed whose requested line failed to materialize on disconnected roads
                if spec_lines.iter().any(|x| x.is_none()) {
                    return None;
                }
                let ev = eval_network(world, &fast_ctx, config, net);
                Some((genome, spec_lines, ev))
            })
            .collect();

    if is_cancelled() {
        return Err(OptError::Cancelled);
    }

    for (idx, item) in seed_results.into_iter().enumerate() {
        let Some((genome, spec_lines, ev)) = item else {
            continue;
        };
        evaluated_count += 1;
        eval_cache.insert(genome_key(&genome), (spec_lines.clone(), ev.clone()));
        let is_best = best_state
            .as_ref()
            .map(|b| ev.score > b.eval.score)
            .unwrap_or(true);
        if is_best {
            let st = SearchState {
                genome,
                spec_lines,
                eval: ev.clone(),
            };
            best_state = Some(st.clone());
            cur_state = Some(st);
        }
        archive.push(ev);
        let best_sc = best_state.as_ref().map(|b| b.eval.score).unwrap_or(0.0);
        emit(
            0,
            config.max_iterations,
            evaluated_count,
            archive.len().min(config.pareto_count),
            best_sc,
            format!("Synthesized seed portfolio {idx}..."),
            best_state.as_ref().map(|b| &b.eval.network),
        );
    }

    // -----------------------------------------------------------------------
    // Stage B: Data-Driven Adaptive Large Neighborhood Search (ALNS)
    // -----------------------------------------------------------------------
    // 8 operators: 0=AddLine, 1=RemoveWeakest, 2=UpgradeMode, 3=DowngradeMode,
    //              4=TuneHeadway, 5=ToggleDedTsp, 6=SwapCorridor, 7=AttachFeederToHub
    let mut op_weights = [1.0f64; 8];
    let total_iters = if max_new == 0 { 0 } else { config.max_iterations };

    for iter in 1..=total_iters {
        if is_cancelled() {
            return Err(OptError::Cancelled);
        }

        // Properly synchronized SA restart: reset BOTH genome AND evaluation together!
        if iter % 12 == 0 {
            if let Some(ref best) = best_state {
                cur_state = Some(best.clone());
            }
        }
        let Some(cur) = cur_state.as_ref() else {
            break;
        };
        let cur_genome = &cur.genome;
        let cur_spec_lines = &cur.spec_lines;
        let cur_eval = &cur.eval;

        // If current incumbent is over budget, strongly bias toward Downgrade (3) / Remove (1) / Relax Headway (4)!
        let mut eff_weights = op_weights;
        if !cur_eval.within_budget && !cur_genome.is_empty() {
            eff_weights[0] *= 0.2;
            eff_weights[2] *= 0.2;
            eff_weights[1] *= 2.5;
            eff_weights[3] *= 2.8;
            eff_weights[4] *= 1.8;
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
            // 0: Add a new line on an unserved high-demand corridor
            0 if cand.len() < max_new => {
                let unused: Vec<usize> = corridors
                    .iter()
                    .map(|c| c.id)
                    .filter(|cid| !cand.iter().any(|l| l.corridor_idx == *cid))
                    .collect();
                if !unused.is_empty() {
                    let pick = unused[rng_index(&mut rng, unused.len().min(6))];
                    let pref = allowed[rng_index(&mut rng, allowed.len())];
                    if let Some(mode) =
                        pick_feasible_mode_for_corridor(&corridors[pick], &allowed, pref)
                    {
                        cand.push(UnlockedLineSpec {
                            corridor_idx: pick,
                            mode,
                            dedicated_lane: mode == TransitMode::Brt
                                || (mode == TransitMode::Tram && rng.next_f32() < 0.7),
                            tsp_enabled: true,
                            peak_headway_s: ServiceProfile::default_for(mode).peak_headway_s,
                        });
                        executed_op = Some(0);
                    }
                }
            }
            // 1: Remove the lowest-ROI unlocked line (or highest-CAPEX unlocked line if over budget!)
            1 if !cand.is_empty() => {
                let drop_idx = if !cur_eval.within_budget {
                    (0..cand.len())
                        .max_by(|&a, &b| {
                            let ca = cur_spec_lines
                                .get(a)
                                .copied()
                                .flatten()
                                .and_then(|li| cur_eval.economics.lines.get(li))
                                .map(|l| l.total_capex_m)
                                .unwrap_or(0.0);
                            let cb = cur_spec_lines
                                .get(b)
                                .copied()
                                .flatten()
                                .and_then(|li| cur_eval.economics.lines.get(li))
                                .map(|l| l.total_capex_m)
                                .unwrap_or(0.0);
                            ca.total_cmp(&cb)
                        })
                        .unwrap_or(0)
                } else {
                    (0..cand.len())
                        .min_by(|&a, &b| {
                            let roi = |k: usize| -> f64 {
                                let Some(li) = cur_spec_lines.get(k).copied().flatten() else {
                                    return -1.0; // Prefer dropping unbuildable phantom specs first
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
            // 2: Upgrade mode of an unlocked line (strict next rank in sorted `allowed`!)
            2 if !cand.is_empty() => {
                let idx = rng_index(&mut rng, cand.len());
                let cur_rank = mode_rank(cand[idx].mode);
                let corr = &corridors[cand[idx].corridor_idx];
                if let Some(&new_m) = allowed
                    .iter()
                    .find(|&&m| mode_rank(m) > cur_rank && corridor_supports_mode(corr, m))
                {
                    cand[idx].mode = new_m;
                    cand[idx].dedicated_lane = matches!(new_m, TransitMode::Brt | TransitMode::Tram);
                    cand[idx].peak_headway_s = ServiceProfile::default_for(new_m).peak_headway_s;
                    executed_op = Some(2);
                }
            }
            // 3: Downgrade mode of an unlocked line (strict next lower rank in sorted `allowed`!)
            3 if !cand.is_empty() => {
                let idx = rng_index(&mut rng, cand.len());
                let cur_rank = mode_rank(cand[idx].mode);
                let corr = &corridors[cand[idx].corridor_idx];
                if let Some(&new_m) = allowed
                    .iter()
                    .rev()
                    .find(|&&m| mode_rank(m) < cur_rank && corridor_supports_mode(corr, m))
                {
                    cand[idx].mode = new_m;
                    cand[idx].dedicated_lane = new_m == TransitMode::Brt;
                    cand[idx].peak_headway_s = ServiceProfile::default_for(new_m).peak_headway_s;
                    executed_op = Some(3);
                }
            }
            // 4: Crowding-informed headway tuning (tighten overloaded lines, relax under-loaded lines!)
            4 if !cand.is_empty() => {
                let idx = rng_index(&mut rng, cand.len());
                let min_hw = cand[idx].mode.spec().min_headway_s;
                let cur_hw = cand[idx].peak_headway_s;
                let load = cur_spec_lines
                    .get(idx)
                    .copied()
                    .flatten()
                    .and_then(|li| cur_eval.fast_metrics.line_ridership.get(li))
                    .map(|r| r.peak_load_factor)
                    .unwrap_or(0.5);
                let step = if load > 0.85 {
                    -60i32
                } else if load < 0.35 || !cur_eval.within_budget {
                    60i32
                } else if rng.next_f32() < 0.5 {
                    -60i32
                } else {
                    60i32
                };
                let next_hw = (cur_hw as i32 + step).clamp(min_hw as i32, 1200) as u32;
                if next_hw != cur_hw {
                    cand[idx].peak_headway_s = next_hw;
                    executed_op = Some(4);
                }
            }
            // 5: Toggle dedicated lane / TSP on a Tram or BRT line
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
            // 6: Swap an unlocked line onto an unserved feasible corridor
            6 if !cand.is_empty() => {
                let unused: Vec<usize> = corridors
                    .iter()
                    .map(|c| c.id)
                    .filter(|cid| !cand.iter().any(|l| l.corridor_idx == *cid))
                    .collect();
                if !unused.is_empty() {
                    let idx = rng_index(&mut rng, cand.len());
                    let new_c = unused[rng_index(&mut rng, unused.len())];
                    if corridor_supports_mode(&corridors[new_c], cand[idx].mode) {
                        cand[idx].corridor_idx = new_c;
                        executed_op = Some(6);
                    }
                }
            }
            // 7: Attach a surface Bus/Tram/BRT Feeder or Orbital Ring connected to an active hub stop
            7 if cand.len() < max_new => {
                let surface_allowed: Vec<TransitMode> = allowed
                    .iter()
                    .copied()
                    .filter(|&m| m != TransitMode::Metro)
                    .collect();
                if !surface_allowed.is_empty() {
                    let active_stops = &cur_eval.network.stops;
                    let connects_hub = |c: &CandidateCorridor| -> bool {
                        if active_stops.is_empty() {
                            return false;
                        }
                        active_stops.iter().any(|s| {
                            s.xy.distance_to(c.end_xy) <= 450.0
                                || s.xy.distance_to(c.start_xy) <= 450.0
                        })
                    };
                    let mut unused_feeders: Vec<usize> = corridors
                        .iter()
                        .filter(|c| matches!(c.role, CorridorRole::Feeder | CorridorRole::Ring))
                        .filter(|c| !cand.iter().any(|l| l.corridor_idx == c.id))
                        .filter(|c| connects_hub(c))
                        .map(|c| c.id)
                        .collect();
                    if unused_feeders.is_empty() && active_stops.is_empty() {
                        unused_feeders = corridors
                            .iter()
                            .filter(|c| matches!(c.role, CorridorRole::Feeder | CorridorRole::Ring))
                            .filter(|c| !cand.iter().any(|l| l.corridor_idx == c.id))
                            .map(|c| c.id)
                            .collect();
                    }
                    if !unused_feeders.is_empty() {
                        let pick = unused_feeders[rng_index(&mut rng, unused_feeders.len())];
                        let pref = if surface_allowed.contains(&TransitMode::Bus)
                            && (rng.next_f32() < 0.65 || !surface_allowed.contains(&TransitMode::Tram))
                        {
                            TransitMode::Bus
                        } else if surface_allowed.contains(&TransitMode::Tram) {
                            TransitMode::Tram
                        } else {
                            surface_allowed[0]
                        };
                        if let Some(mode) = pick_feasible_mode_for_corridor(
                            &corridors[pick],
                            &surface_allowed,
                            pref,
                        ) {
                            cand.push(UnlockedLineSpec {
                                corridor_idx: pick,
                                mode,
                                dedicated_lane: mode == TransitMode::Brt,
                                tsp_enabled: true,
                                peak_headway_s: ServiceProfile::default_for(mode).peak_headway_s,
                            });
                            executed_op = Some(7);
                        }
                    }
                }
            }
            _ => {}
        }

        // Fallback if chosen operator was not applicable; credit the ACTUAL fallback operator!
        if executed_op.is_none() {
            if cand.len() < max_new {
                if let Some(unused_c) = corridors
                    .iter()
                    .find(|c| !cand.iter().any(|l| l.corridor_idx == c.id))
                {
                    let pref = allowed[rng_index(&mut rng, allowed.len())];
                    if let Some(mode) = pick_feasible_mode_for_corridor(unused_c, &allowed, pref) {
                        cand.push(UnlockedLineSpec {
                            corridor_idx: unused_c.id,
                            mode,
                            dedicated_lane: mode == TransitMode::Brt,
                            tsp_enabled: true,
                            peak_headway_s: ServiceProfile::default_for(mode).peak_headway_s,
                        });
                        executed_op = Some(0);
                    }
                }
            } else if !cand.is_empty() {
                let idx = rng_index(&mut rng, cand.len());
                cand.remove(idx);
                executed_op = Some(1);
            }
        }

        let Some(actual_op) = executed_op else {
            continue;
        };

        let key = genome_key(&cand);
        let (spec_lines, ev, is_new_eval) = if let Some((cached_lines, cached_ev)) =
            eval_cache.get(&key)
        {
            (cached_lines.clone(), cached_ev.clone(), false)
        } else {
            let (net, spec_lines) =
                materialize_network_mapped(world, &retained_base, &corridors, &depot_sites, &cand);
            // Never accept or credit an ALNS mutation whose requested line failed to build!
            if spec_lines.iter().any(|x| x.is_none()) {
                op_weights[actual_op] = (op_weights[actual_op] * 0.96).max(0.25);
                continue;
            }
            let ev = eval_network(world, &fast_ctx, config, net);
            evaluated_count += 1;
            eval_cache.insert(key, (spec_lines.clone(), ev.clone()));
            (spec_lines, ev, true)
        };

        let cur_score = cur_eval.score;
        let temp = (15.0 * (1.0 - (iter as f64 / (total_iters as f64 + 1.0)))).max(0.5);
        let accept = ev.score >= cur_score
            || ((ev.score - cur_score) / temp).exp() > (rng.next_f32() as f64);

        let best_score = best_state
            .as_ref()
            .map(|b| b.eval.score)
            .unwrap_or(f64::NEG_INFINITY);
        let improved_best = ev.score > best_score;
        if improved_best {
            best_state = Some(SearchState {
                genome: cand.clone(),
                spec_lines: spec_lines.clone(),
                eval: ev.clone(),
            });
            op_weights[actual_op] = (op_weights[actual_op] + 0.6).min(6.0);
        } else if accept {
            op_weights[actual_op] = (op_weights[actual_op] + 0.12).min(6.0);
        } else {
            op_weights[actual_op] = (op_weights[actual_op] * 0.96).max(0.25);
        }

        if accept {
            cur_state = Some(SearchState {
                genome: cand,
                spec_lines,
                eval: ev.clone(),
            });
        }
        if is_new_eval {
            archive.push(ev);
        }

        if improved_best || iter % 3 == 0 || iter == total_iters {
            let bs = best_state.as_ref().map(|b| b.eval.score).unwrap_or(0.0);
            let feas_so_far = archive
                .iter()
                .filter(|c| c.is_feasible && c.within_budget)
                .count();
            emit(
                iter,
                total_iters,
                evaluated_count,
                feas_so_far.min(config.pareto_count),
                bs,
                format!(
                    "ALNS iter {iter}/{total_iters} · {evaluated_count} tested ({feas_so_far} feasible) · best {bs:.1}"
                ),
                best_state.as_ref().map(|b| &b.eval.network),
            );
        }
    }

    if is_cancelled() {
        return Err(OptError::Cancelled);
    }

    let feasible_candidates = archive
        .iter()
        .filter(|c| c.is_feasible && c.within_budget)
        .count() as u32;

    if feasible_candidates == 0 {
        let min_capex = archive
            .iter()
            .map(|c| c.economics.capex_total_m)
            .fold(f64::INFINITY, f64::min);
        let min_opex = archive
            .iter()
            .map(|c| c.economics.net_annual_subsidy_m.max(0.0))
            .fold(f64::INFINITY, f64::min);
        let min_errs = archive
            .iter()
            .map(|c| c.validation.error_count)
            .min()
            .unwrap_or(0);
        return Err(OptError::NoFeasibleSolution(format!(
            "0/{evaluated_count} candidates satisfied both engineering rules and budget caps (lowest CAPEX=${min_capex:.1}M, lowest net OPEX=${min_opex:.1}M/yr, min engineering errors={min_errs})"
        )));
    }

    let alternatives = select_pareto_alternatives(archive, config.pareto_count);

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
