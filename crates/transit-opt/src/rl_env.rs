use crate::config::{OptError, OptimizerConfig};
use crate::corridors::{discover_candidate_corridors, precompute_depot_sites, CandidateCorridor};
use crate::pareto::EvaluatedCandidate;
use crate::solver::{
    corridor_supports_mode, eval_network, extract_retained_base, materialize_network_mapped,
    UnlockedLineSpec,
};
use core_types::{AccessMask, CityWorld, MetersXY, NodeId};
use demand_gen::DemandModel;
use econ_model::EconomicsSummary;
use serde::{Deserialize, Serialize};
use sim_engine::{FastEvalContext, FastEvalMetrics, SimConfig};
use std::sync::Arc;
use transit_model::{
    route_surface_edges, snap_to_road_node, ServiceProfile, TransitMode, TransitNetwork,
    ValidationReport,
};

/// Top-K corridors exposed to the RL observation and action spaces.
pub const RL_TOP_CORRIDORS: usize = 6;
/// Fixed observation vector dimension: 12 global state features + 6 corridors * 6 features = 48.
pub const RL_OBS_DIM: usize = 12 + RL_TOP_CORRIDORS * 6;
/// Fixed discrete action space dimension:
///   0        : Finalize / Stop episode
///   1..=24   : Set/Add corridor `c in 0..6` with mode `m in [Bus, Brt, Tram, Metro]`
///   25       : Tighten headway on most crowded unlocked line (below mode max frequency)
///   26       : Relax headway on least loaded unlocked line (below 1200s ceiling)
///   27       : Toggle dedicated lane on highest-load unlocked Tram line
///   28       : Prune lowest-ROI (or highest-CAPEX over-budget) unlocked line
pub const RL_ACTION_DIM: usize = 1 + RL_TOP_CORRIDORS * 4 + 4;

const MAX_NEW_LINES_NORM: f32 = 12.0;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RlResetResponse {
    pub obs: Vec<f32>,
    pub action_mask: Vec<bool>,
    pub obs_dim: usize,
    pub action_dim: usize,
    pub baseline_score: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RlStepResponse {
    pub obs: Vec<f32>,
    pub action_mask: Vec<bool>,
    pub reward: f64,
    pub terminated: bool,
    pub truncated: bool,
    pub score: f64,
    pub is_feasible: bool,
    pub within_budget: bool,
    pub step_index: u32,
    pub metrics: FastEvalMetrics,
    pub economics: EconomicsSummary,
    pub validation: ValidationReport,
}

enum WorldRef<'a> {
    Borrowed(&'a CityWorld),
    Owned(Arc<CityWorld>),
}

impl<'a> WorldRef<'a> {
    #[inline]
    fn as_world(&self) -> &CityWorld {
        match self {
            WorldRef::Borrowed(w) => w,
            WorldRef::Owned(w) => w.as_ref(),
        }
    }
}

/// Deterministic, Gymnasium-compatible MDP environment wrapping our Fast BPR + Batched RAPTOR
/// evaluator, `econ-model`, and `Lock & Optimize` invariants.
pub struct TransitDesignEnv<'a> {
    world: WorldRef<'a>,
    retained_base: TransitNetwork,
    corridors: Vec<CandidateCorridor>,
    /// Precomputed feasibility `[Bus, Brt, Tram, Metro]` for each corridor (terrain + bidirectional road routing).
    corridor_mode_routable: Vec<[bool; 4]>,
    depot_sites: Vec<(f32, MetersXY)>,
    fast_ctx: Arc<FastEvalContext>,
    config: OptimizerConfig,
    max_steps: u32,
    /// Discount factor used for potential-based reward telescoping (default 1.0 = exact undiscounted episodic return).
    gamma: f64,

    // Cached baseline evaluation so `reset()` is O(1) without redundant RAPTOR runs!
    base_eval: EvaluatedCandidate,

    // Mutable episode state
    step_idx: u32,
    done: bool,
    terminated: bool,
    truncated: bool,
    genome: Vec<UnlockedLineSpec>,
    spec_line_indices: Vec<Option<usize>>,
    cur_eval: EvaluatedCandidate,
    prev_score: f64,
}

fn check_corridor_mode_routable(
    world: &CityWorld,
    corr: &CandidateCorridor,
    mode: TransitMode,
) -> bool {
    if !corridor_supports_mode(corr, mode) {
        return false;
    }
    let waypoints = corr.build_waypoints_for_mode(mode);
    if waypoints.len() < 2 {
        return false;
    }
    if !mode.spec().uses_road_network {
        return true;
    }
    let snap_mask = AccessMask::BUS | AccessMask::CAR | AccessMask::TRAM;
    let stop_nodes: Vec<NodeId> = waypoints
        .iter()
        .map(|&xy| snap_to_road_node(world, xy, snap_mask))
        .collect();
    let mut rev_nodes = stop_nodes.clone();
    rev_nodes.reverse();
    route_surface_edges(world, mode, &stop_nodes).is_some()
        && route_surface_edges(world, mode, &rev_nodes).is_some()
}

impl TransitDesignEnv<'static> {
    pub fn new(
        world: CityWorld,
        demand: &DemandModel,
        base_network: &TransitNetwork,
        sim_config: SimConfig,
        measured_period_tt: Option<&[Vec<f32>]>,
        config: OptimizerConfig,
        max_steps: u32,
    ) -> Result<Self, OptError> {
        if config.allowed_modes.is_empty() {
            return Err(OptError::InvalidConfig(
                "at least one allowed mode is required".into(),
            ));
        }
        base_network
            .check_consistency(&world)
            .map_err(|e| OptError::InvalidConfig(format!("inconsistent base network: {e}")))?;

        let fare = if config.econ.include_farebox_revenue {
            config.econ.fare_per_boarding_usd
        } else {
            0.0
        };
        let fast_ctx = Arc::new(
            FastEvalContext::build_with_options(
                &world,
                demand,
                sim_config,
                measured_period_tt,
                fare,
                None,
            )
            .ok_or(OptError::Cancelled)?,
        );

        let corridors: Vec<CandidateCorridor> =
            discover_candidate_corridors(&world, demand, RL_TOP_CORRIDORS.max(8))
                .into_iter()
                .filter(|c| c.role == crate::corridors::CorridorRole::Trunk)
                .collect();
        if corridors.is_empty() {
            return Err(OptError::NoCorridors);
        }
        let depot_sites = precompute_depot_sites(&world, demand);
        let retained_base = extract_retained_base(base_network);
        Self::from_world_ref(
            WorldRef::Owned(Arc::new(world)),
            retained_base,
            corridors,
            depot_sites,
            fast_ctx,
            config,
            max_steps,
        )
    }
}

impl<'a> TransitDesignEnv<'a> {
    /// Zero-copy constructor borrowing `world` and reusing an already-built `Arc<FastEvalContext>`,
    /// corridors, and depot sites inside Hybrid RL + ALNS optimization.
    pub(crate) fn from_precomputed_borrowed(
        world: &'a CityWorld,
        retained_base: TransitNetwork,
        corridors: Vec<CandidateCorridor>,
        depot_sites: Vec<(f32, MetersXY)>,
        fast_ctx: Arc<FastEvalContext>,
        config: OptimizerConfig,
        max_steps: u32,
    ) -> Result<Self, OptError> {
        Self::from_world_ref(
            WorldRef::Borrowed(world),
            retained_base,
            corridors,
            depot_sites,
            fast_ctx,
            config,
            max_steps,
        )
    }

    fn from_world_ref(
        world: WorldRef<'a>,
        retained_base: TransitNetwork,
        corridors: Vec<CandidateCorridor>,
        depot_sites: Vec<(f32, MetersXY)>,
        fast_ctx: Arc<FastEvalContext>,
        config: OptimizerConfig,
        max_steps: u32,
    ) -> Result<Self, OptError> {
        let w = world.as_world();
        let modes = [
            TransitMode::Bus,
            TransitMode::Brt,
            TransitMode::Tram,
            TransitMode::Metro,
        ];
        let corridor_mode_routable: Vec<[bool; 4]> = corridors
            .iter()
            .take(RL_TOP_CORRIDORS)
            .map(|c| {
                [
                    check_corridor_mode_routable(w, c, modes[0]),
                    check_corridor_mode_routable(w, c, modes[1]),
                    check_corridor_mode_routable(w, c, modes[2]),
                    check_corridor_mode_routable(w, c, modes[3]),
                ]
            })
            .collect();

        let (init_net, _) =
            materialize_network_mapped(w, &fast_ctx, &retained_base, &corridors, &depot_sites, &[]);
        let base_eval = eval_network(w, &fast_ctx, &config, init_net);
        let init_score = base_eval.score;

        Ok(Self {
            world,
            retained_base,
            corridors,
            corridor_mode_routable,
            depot_sites,
            fast_ctx,
            config,
            max_steps: max_steps.clamp(1, 32),
            gamma: 1.0,
            cur_eval: base_eval.clone(),
            base_eval,
            step_idx: 0,
            done: false,
            terminated: false,
            truncated: false,
            genome: Vec::new(),
            spec_line_indices: Vec::new(),
            prev_score: init_score,
        })
    }

    pub fn max_steps(&self) -> u32 {
        self.max_steps
    }

    pub fn set_gamma(&mut self, gamma: f64) {
        if gamma.is_finite() && gamma > 0.0 && gamma <= 1.0 {
            self.gamma = gamma;
        }
    }

    /// Resets the environment to the cached locked/retained baseline network in O(1).
    pub fn reset(&mut self) -> RlResetResponse {
        self.step_idx = 0;
        self.done = false;
        self.terminated = false;
        self.truncated = false;
        self.genome.clear();
        self.spec_line_indices.clear();
        self.cur_eval = self.base_eval.clone();
        self.prev_score = self.base_eval.score;
        RlResetResponse {
            obs: self.encode_observation(),
            action_mask: self.action_mask(),
            obs_dim: RL_OBS_DIM,
            action_dim: RL_ACTION_DIM,
            baseline_score: self.prev_score,
        }
    }

    fn line_load_factor(&self, gi: usize, default: f32) -> f32 {
        self.spec_line_indices
            .get(gi)
            .copied()
            .flatten()
            .and_then(|li| self.cur_eval.fast_metrics.line_ridership.get(li))
            .map(|r| r.peak_load_factor)
            .unwrap_or(default)
    }

    fn line_boardings(&self, gi: usize) -> f64 {
        self.spec_line_indices
            .get(gi)
            .copied()
            .flatten()
            .and_then(|li| self.cur_eval.fast_metrics.line_ridership.get(li))
            .map(|r| r.daily_boardings as f64)
            .unwrap_or(0.0)
    }

    fn line_capex_m(&self, gi: usize) -> f64 {
        self.spec_line_indices
            .get(gi)
            .copied()
            .flatten()
            .and_then(|li| self.cur_eval.economics.lines.get(li))
            .map(|l| l.total_capex_m)
            .unwrap_or(0.0)
    }

    fn line_annualized_cost_m(&self, gi: usize) -> f64 {
        self.spec_line_indices
            .get(gi)
            .copied()
            .flatten()
            .and_then(|li| self.cur_eval.economics.lines.get(li))
            .map(|l| l.annual_opex_m + 0.05 * l.total_capex_m)
            .unwrap_or(1.0)
            .max(0.1)
    }

    // Shared deterministic action target selectors (identical between `action_mask` and `step`!)

    fn select_tighten_target(&self) -> Option<usize> {
        self.genome
            .iter()
            .enumerate()
            .filter(|(_, l)| l.peak_headway_s > l.mode.spec().min_headway_s)
            .max_by(|&(a, la_spec), &(b, lb_spec)| {
                let la = self.line_load_factor(a, 0.0);
                let lb = self.line_load_factor(b, 0.0);
                la.total_cmp(&lb)
                    .then_with(|| lb_spec.corridor_idx.cmp(&la_spec.corridor_idx))
            })
            .map(|(idx, _)| idx)
    }

    fn select_relax_target(&self) -> Option<usize> {
        self.genome
            .iter()
            .enumerate()
            .filter(|(_, l)| l.peak_headway_s < 1200)
            .min_by(|&(a, la_spec), &(b, lb_spec)| {
                let la = self.line_load_factor(a, 1.0);
                let lb = self.line_load_factor(b, 1.0);
                la.total_cmp(&lb)
                    .then_with(|| la_spec.corridor_idx.cmp(&lb_spec.corridor_idx))
            })
            .map(|(idx, _)| idx)
    }

    fn select_toggle_ded_target(&self) -> Option<usize> {
        self.genome
            .iter()
            .enumerate()
            .filter(|(_, l)| l.mode == TransitMode::Tram)
            .max_by(|&(a, la_spec), &(b, lb_spec)| {
                let la = self.line_load_factor(a, 0.0);
                let lb = self.line_load_factor(b, 0.0);
                la.total_cmp(&lb)
                    .then_with(|| lb_spec.corridor_idx.cmp(&la_spec.corridor_idx))
            })
            .map(|(idx, _)| idx)
    }

    fn select_prune_target(&self) -> Option<usize> {
        if self.genome.is_empty() {
            return None;
        }
        if !self.cur_eval.within_budget {
            (0..self.genome.len()).max_by(|&a, &b| {
                self.line_capex_m(a)
                    .total_cmp(&self.line_capex_m(b))
                    .then_with(|| {
                        self.genome[b]
                            .corridor_idx
                            .cmp(&self.genome[a].corridor_idx)
                    })
            })
        } else {
            (0..self.genome.len()).min_by(|&a, &b| {
                let roi_a = self.line_boardings(a) / self.line_annualized_cost_m(a);
                let roi_b = self.line_boardings(b) / self.line_annualized_cost_m(b);
                roi_a.total_cmp(&roi_b).then_with(|| {
                    self.genome[a]
                        .corridor_idx
                        .cmp(&self.genome[b].corridor_idx)
                })
            })
        }
    }

    /// Returns the valid-action boolean mask (`len == RL_ACTION_DIM`) enforcing allowed modes,
    /// bidirectional road reachability, terrain feasibility, headway limits, max new lines,
    /// and locked-line integrity.
    pub fn action_mask(&self) -> Vec<bool> {
        let mut mask = vec![false; RL_ACTION_DIM];
        if self.done {
            return mask;
        }

        let modes = [
            TransitMode::Bus,
            TransitMode::Brt,
            TransitMode::Tram,
            TransitMode::Metro,
        ];
        let max_new = self.config.max_new_lines.min(12);
        let top_c = self.corridor_mode_routable.len().min(RL_TOP_CORRIDORS);

        for c in 0..top_c {
            let existing = self.genome.iter().find(|l| l.corridor_idx == c);
            let can_add_new = self.genome.len() < max_new;
            for (mi, &m) in modes.iter().enumerate() {
                let a = 1 + c * 4 + mi;
                if !self.config.allowed_modes.contains(&m) {
                    continue;
                }
                if !self.corridor_mode_routable[c][mi] {
                    continue;
                }
                match existing {
                    Some(line) if line.mode == m => {
                        // Already this exact mode on this corridor: mask as no-op
                        mask[a] = false;
                    }
                    Some(_) => {
                        mask[a] = true;
                    }
                    None => {
                        mask[a] = can_add_new;
                    }
                }
            }
        }

        mask[25] = self.select_tighten_target().is_some();
        mask[26] = self.select_relax_target().is_some();
        mask[27] = self.select_toggle_ded_target().is_some();
        mask[28] = self.select_prune_target().is_some();

        // Allow Finalize/Stop when current state is valid & within budget,
        // or as fallback if no edit/repair action is available.
        let any_edit = mask[1..].iter().any(|&ok| ok);
        mask[0] = (self.cur_eval.is_feasible && self.cur_eval.within_budget) || !any_edit;

        mask
    }

    /// Encodes the stationary normalized 48-dim observation vector for neural policies.
    pub fn encode_observation(&self) -> Vec<f32> {
        let mut obs = vec![0.0f32; RL_OBS_DIM];
        let base_t = self.fast_ctx.baseline().avg_travel_time_min.max(5.0);
        let m = &self.cur_eval.fast_metrics;
        let e = &self.cur_eval.economics;

        obs[0] = (base_t / 60.0).clamp(0.0, 2.0);
        obs[1] = (m.avg_travel_time_min / base_t).clamp(0.0, 2.0);
        obs[2] = (m.p90_travel_time_min / (base_t * 2.0)).clamp(0.0, 2.0);
        obs[3] = (m.transit_share_pct / 100.0).clamp(0.0, 1.0);
        obs[4] = (m.car_share_pct / 100.0).clamp(0.0, 1.0);
        obs[5] = (e.capex_utilization_pct as f32 / 100.0).clamp(0.0, 2.0);
        obs[6] = (e.opex_utilization_pct as f32 / 100.0).clamp(0.0, 2.0);
        obs[7] = m.peak_crowding_ratio.clamp(0.0, 2.5) / 2.5;
        obs[8] = ((e.annual_co2_saved_tons as f32) / 50_000.0).clamp(-1.0, 2.0);
        // Fixed constant denominator so observation scale is invariant across train & deploy
        obs[9] = (self.genome.len() as f32 / MAX_NEW_LINES_NORM).clamp(0.0, 1.0);
        obs[10] = (self.step_idx as f32 / self.max_steps.max(1) as f32).clamp(0.0, 1.0);
        obs[11] = if self.cur_eval.is_feasible && self.cur_eval.within_budget {
            1.0
        } else {
            -1.0
        };

        let max_dem = self
            .corridors
            .first()
            .map(|c| c.daily_demand_score)
            .unwrap_or(1.0)
            .max(1.0);

        for c in 0..self.corridors.len().min(RL_TOP_CORRIDORS) {
            let off = 12 + c * 6;
            let corr = &self.corridors[c];
            obs[off] = (corr.daily_demand_score / max_dem).clamp(0.0, 1.0);
            obs[off + 1] = (corr.length_m / 10_000.0).clamp(0.0, 2.0);
            obs[off + 2] = (corr.approx_max_grade_pct / 10.0).clamp(0.0, 2.0);
            if let Some((gi, line)) = self
                .genome
                .iter()
                .enumerate()
                .find(|(_, l)| l.corridor_idx == c)
            {
                obs[off + 3] = match line.mode {
                    TransitMode::Bus => 0.25,
                    TransitMode::Brt => 0.50,
                    TransitMode::Tram if !line.dedicated_lane => 0.65,
                    TransitMode::Tram => 0.80,
                    TransitMode::Metro => 1.00,
                };
                obs[off + 4] = (line.peak_headway_s as f32 / 1200.0).clamp(0.0, 1.5);
                let load = self.line_load_factor(gi, 0.0);
                obs[off + 5] = (load / 1.5).clamp(0.0, 2.0);
            }
        }
        obs
    }

    #[inline]
    fn potential(&self, score: f64) -> f64 {
        (score - self.base_eval.score) / 100.0
    }

    /// Executes one discrete action `0..RL_ACTION_DIM`, re-evaluates via Fast BPR+RAPTOR + Econ,
    /// and returns exact telescoping potential-difference reward (impossible to farm via loops!).
    pub fn step(&mut self, action: usize) -> RlStepResponse {
        if self.done {
            return RlStepResponse {
                obs: self.encode_observation(),
                action_mask: vec![false; RL_ACTION_DIM],
                reward: 0.0,
                terminated: self.terminated,
                truncated: self.truncated,
                score: self.cur_eval.score,
                is_feasible: self.cur_eval.is_feasible,
                within_budget: self.cur_eval.within_budget,
                step_index: self.step_idx,
                metrics: self.cur_eval.fast_metrics.clone(),
                economics: self.cur_eval.economics.clone(),
                validation: self.cur_eval.validation.clone(),
            };
        }

        let mask = self.action_mask();
        let valid = action < RL_ACTION_DIM && mask[action];
        self.step_idx += 1;

        if !valid {
            // Invalid action penalty without mutating design state
            let truncated = self.step_idx >= self.max_steps;
            if truncated {
                self.done = true;
                self.truncated = true;
            }
            return RlStepResponse {
                obs: self.encode_observation(),
                action_mask: self.action_mask(),
                reward: -0.5,
                terminated: false,
                truncated,
                score: self.cur_eval.score,
                is_feasible: self.cur_eval.is_feasible,
                within_budget: self.cur_eval.within_budget,
                step_index: self.step_idx,
                metrics: self.cur_eval.fast_metrics.clone(),
                economics: self.cur_eval.economics.clone(),
                validation: self.cur_eval.validation.clone(),
            };
        }

        let mut terminated = false;
        let prev_genome = self.genome.clone();

        if action == 0 {
            terminated = true;
        } else if (1..=RL_TOP_CORRIDORS * 4).contains(&action) {
            let rel = action - 1;
            let c_idx = rel / 4;
            let mode = match rel % 4 {
                0 => TransitMode::Bus,
                1 => TransitMode::Brt,
                2 => TransitMode::Tram,
                _ => TransitMode::Metro,
            };
            if let Some(existing) = self.genome.iter_mut().find(|l| l.corridor_idx == c_idx) {
                existing.mode = mode;
                existing.dedicated_lane = matches!(mode, TransitMode::Brt | TransitMode::Tram);
                existing.tsp_enabled = matches!(mode, TransitMode::Brt | TransitMode::Tram);
                existing.peak_headway_s = ServiceProfile::default_for(mode).peak_headway_s;
            } else {
                self.genome.push(UnlockedLineSpec {
                    corridor_idx: c_idx,
                    mode,
                    dedicated_lane: matches!(mode, TransitMode::Brt | TransitMode::Tram),
                    tsp_enabled: matches!(mode, TransitMode::Brt | TransitMode::Tram),
                    peak_headway_s: ServiceProfile::default_for(mode).peak_headway_s,
                });
            }
        } else if action == 25 {
            if let Some(target) = self.select_tighten_target() {
                let min_hw = self.genome[target].mode.spec().min_headway_s;
                self.genome[target].peak_headway_s = self.genome[target]
                    .peak_headway_s
                    .saturating_sub(60)
                    .max(min_hw);
            }
        } else if action == 26 {
            if let Some(target) = self.select_relax_target() {
                self.genome[target].peak_headway_s =
                    (self.genome[target].peak_headway_s + 60).min(1200);
            }
        } else if action == 27 {
            if let Some(target) = self.select_toggle_ded_target() {
                self.genome[target].dedicated_lane = !self.genome[target].dedicated_lane;
            }
        } else if action == 28 {
            if let Some(drop_idx) = self.select_prune_target() {
                self.genome.remove(drop_idx);
            }
        }

        if !terminated {
            let w = self.world.as_world();
            let (net, spec_map) = materialize_network_mapped(
                w,
                &self.fast_ctx,
                &self.retained_base,
                &self.corridors,
                &self.depot_sites,
                &self.genome,
            );
            // Never retain phantom unbuildable specs if materialization failed
            if spec_map.iter().any(|m| m.is_none()) {
                self.genome = prev_genome;
            } else {
                self.spec_line_indices = spec_map;
                self.cur_eval = eval_network(w, &self.fast_ctx, &self.config, net);
            }
        }

        let new_score = self.cur_eval.score;
        // Exact discount-consistent potential difference: sum_{t=0}^{T-1} gamma^t r_t = gamma^T phi(s_T).
        // Any cycle A -> B -> A yields 0.0 net return (or strictly negative if suboptimal), eliminating reward farming!
        let reward = self.gamma * self.potential(new_score) - self.potential(self.prev_score);
        self.prev_score = new_score;
        let truncated = !terminated && self.step_idx >= self.max_steps;
        if terminated || truncated {
            self.done = true;
            self.terminated = terminated;
            self.truncated = truncated;
        }

        RlStepResponse {
            obs: self.encode_observation(),
            action_mask: self.action_mask(),
            reward,
            terminated,
            truncated,
            score: new_score,
            is_feasible: self.cur_eval.is_feasible,
            within_budget: self.cur_eval.within_budget,
            step_index: self.step_idx,
            metrics: self.cur_eval.fast_metrics.clone(),
            economics: self.cur_eval.economics.clone(),
            validation: self.cur_eval.validation.clone(),
        }
    }

    pub fn current_network(&self) -> &TransitNetwork {
        &self.cur_eval.network
    }

    pub(crate) fn current_genome(&self) -> Vec<UnlockedLineSpec> {
        self.genome.clone()
    }
}
