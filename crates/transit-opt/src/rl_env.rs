use crate::config::{OptError, OptimizerConfig};
use crate::corridors::{
    discover_candidate_corridors, precompute_depot_sites, CandidateCorridor,
};
use crate::pareto::EvaluatedCandidate;
use crate::solver::{
    corridor_supports_mode, eval_network, extract_retained_base, materialize_network,
    UnlockedLineSpec,
};
use core_types::{CityWorld, MetersXY};
use demand_gen::DemandModel;
use econ_model::EconomicsSummary;
use serde::{Deserialize, Serialize};
use sim_engine::{FastEvalContext, FastEvalMetrics, SimConfig};
use std::sync::Arc;
use transit_model::{ServiceProfile, TransitMode, TransitNetwork, ValidationReport};

/// Top-K corridors exposed to the RL observation and action spaces.
pub const RL_TOP_CORRIDORS: usize = 6;
/// Fixed observation vector dimension: 12 global state features + 6 corridors * 6 features = 48.
pub const RL_OBS_DIM: usize = 12 + RL_TOP_CORRIDORS * 6;
/// Fixed discrete action space dimension:
///   0        : Finalize / Stop episode
///   1..=24   : Set/Add corridor `c in 0..6` with mode `m in [Bus, Brt, Tram, Metro]`
///   25       : Tighten headway on most crowded unlocked line
///   26       : Relax headway on least loaded unlocked line
///   27       : Toggle dedicated lane on best unlocked Tram line
///   28       : Prune lowest-ROI (or highest-CAPEX over-budget) unlocked line
pub const RL_ACTION_DIM: usize = 1 + RL_TOP_CORRIDORS * 4 + 4;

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

/// Deterministic, Gymnasium-compatible MDP environment wrapping our Fast BPR + Batched RAPTOR
/// evaluator, `econ-model`, and `Lock & Optimize` invariants.
pub struct TransitDesignEnv {
    world: CityWorld,
    retained_base: TransitNetwork,
    base_line_count: usize,
    corridors: Vec<CandidateCorridor>,
    depot_sites: Vec<(f32, MetersXY)>,
    fast_ctx: Arc<FastEvalContext>,
    config: OptimizerConfig,
    max_steps: u32,

    // Mutable episode state
    step_idx: u32,
    genome: Vec<UnlockedLineSpec>,
    cur_eval: EvaluatedCandidate,
    prev_score: f64,
}

impl TransitDesignEnv {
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

        let corridors = discover_candidate_corridors(&world, demand, RL_TOP_CORRIDORS.max(8));
        if corridors.is_empty() {
            return Err(OptError::NoCorridors);
        }
        let depot_sites = precompute_depot_sites(&world, demand);
        let retained_base = extract_retained_base(base_network);
        Self::from_precomputed(
            world,
            retained_base,
            corridors,
            depot_sites,
            fast_ctx,
            config,
            max_steps,
        )
    }

    /// Zero-overhead constructor reusing an already-built `FastEvalContext`, corridors, and depot sites
    /// (used inside Hybrid RL + ALNS optimization so `FastEvalContext` is never built twice!).
    pub(crate) fn from_precomputed(
        world: CityWorld,
        retained_base: TransitNetwork,
        corridors: Vec<CandidateCorridor>,
        depot_sites: Vec<(f32, MetersXY)>,
        fast_ctx: Arc<FastEvalContext>,
        config: OptimizerConfig,
        max_steps: u32,
    ) -> Result<Self, OptError> {
        let base_line_count = retained_base.lines.len();
        let init_net = materialize_network(&world, &retained_base, &corridors, &depot_sites, &[]);
        let init_eval = eval_network(&world, &fast_ctx, &config, init_net);
        let init_score = init_eval.score;

        Ok(Self {
            world,
            retained_base,
            base_line_count,
            corridors,
            depot_sites,
            fast_ctx,
            config,
            max_steps: max_steps.clamp(2, 32),
            step_idx: 0,
            genome: Vec::new(),
            cur_eval: init_eval,
            prev_score: init_score,
        })
    }

    /// Resets the environment to the locked/retained baseline network.
    pub fn reset(&mut self) -> RlResetResponse {
        self.step_idx = 0;
        self.genome.clear();
        let net = materialize_network(
            &self.world,
            &self.retained_base,
            &self.corridors,
            &self.depot_sites,
            &[],
        );
        self.cur_eval = eval_network(&self.world, &self.fast_ctx, &self.config, net);
        self.prev_score = self.cur_eval.score;
        RlResetResponse {
            obs: self.encode_observation(),
            action_mask: self.action_mask(),
            obs_dim: RL_OBS_DIM,
            action_dim: RL_ACTION_DIM,
            baseline_score: self.prev_score,
        }
    }

    /// Returns the valid-action boolean mask (`len == RL_ACTION_DIM`) enforcing allowed modes,
    /// terrain feasibility, max new lines, and locked-line integrity.
    pub fn action_mask(&self) -> Vec<bool> {
        let mut mask = vec![false; RL_ACTION_DIM];
        mask[0] = true; // Finalize / Stop is always valid

        let modes = [
            TransitMode::Bus,
            TransitMode::Brt,
            TransitMode::Tram,
            TransitMode::Metro,
        ];
        let max_new = self.config.max_new_lines.min(12);
        let top_c = self.corridors.len().min(RL_TOP_CORRIDORS);

        for c in 0..top_c {
            let corr = &self.corridors[c];
            let existing = self.genome.iter().find(|l| l.corridor_idx == c);
            let can_add_new = self.genome.len() < max_new;
            for (mi, &m) in modes.iter().enumerate() {
                let a = 1 + c * 4 + mi;
                if !self.config.allowed_modes.contains(&m) {
                    continue;
                }
                if !corridor_supports_mode(corr, m) {
                    continue;
                }
                match existing {
                    Some(line) if line.mode == m => {
                        // Already this exact mode on this corridor: mask as no-op
                        mask[a] = false;
                    }
                    Some(_) => {
                        // Mode change (upgrade/downgrade) on existing unlocked corridor is allowed!
                        mask[a] = true;
                    }
                    None => {
                        mask[a] = can_add_new;
                    }
                }
            }
        }

        if !self.genome.is_empty() {
            mask[25] = true; // Tighten headway
            mask[26] = true; // Relax headway
            mask[27] = self.genome.iter().any(|l| l.mode == TransitMode::Tram);
            mask[28] = true; // Prune weakest
        }

        mask
    }

    /// Encodes the normalized 48-dim observation vector for neural policies.
    pub fn encode_observation(&self) -> Vec<f32> {
        let mut obs = vec![0.0f32; RL_OBS_DIM];
        let base_t = self.fast_ctx.baseline_avg_time_min.max(5.0);
        let m = &self.cur_eval.fast_metrics;
        let e = &self.cur_eval.economics;
        let max_new = self.config.max_new_lines.max(1) as f32;

        obs[0] = (base_t / 60.0).clamp(0.0, 2.0);
        obs[1] = (m.avg_travel_time_min / base_t).clamp(0.0, 2.0);
        obs[2] = (m.p90_travel_time_min / (base_t * 2.0)).clamp(0.0, 2.0);
        obs[3] = (m.transit_share_pct / 100.0).clamp(0.0, 1.0);
        obs[4] = (m.car_share_pct / 100.0).clamp(0.0, 1.0);
        obs[5] = (e.capex_utilization_pct as f32 / 100.0).clamp(0.0, 2.0);
        obs[6] = (e.opex_utilization_pct as f32 / 100.0).clamp(0.0, 2.0);
        obs[7] = m.peak_crowding_ratio.clamp(0.0, 2.5) / 2.5;
        obs[8] = ((e.annual_co2_saved_tons as f32) / 50_000.0).clamp(-1.0, 2.0);
        obs[9] = (self.genome.len() as f32 / max_new).clamp(0.0, 1.0);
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
                    TransitMode::Tram => 0.75,
                    TransitMode::Metro => 1.00,
                };
                obs[off + 4] = (line.peak_headway_s as f32 / 1200.0).clamp(0.0, 1.5);
                let load = m
                    .line_ridership
                    .get(self.base_line_count + gi)
                    .map(|r| r.peak_load_factor)
                    .unwrap_or(0.0);
                obs[off + 5] = (load / 1.5).clamp(0.0, 2.0);
            }
        }
        obs
    }

    /// Executes one discrete action `0..RL_ACTION_DIM`, re-evaluates via Fast BPR+RAPTOR + Econ,
    /// and returns shaped incremental reward `delta_score`.
    pub fn step(&mut self, action: usize) -> RlStepResponse {
        self.step_idx += 1;
        let mask = self.action_mask();
        let valid = action < RL_ACTION_DIM && mask[action];
        let mut terminated = false;

        if !valid {
            // Invalid action penalty without corrupting state
            let truncated = self.step_idx >= self.max_steps;
            return RlStepResponse {
                obs: self.encode_observation(),
                action_mask: mask,
                reward: -5.0,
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
        } else if action == 25 && !self.genome.is_empty() {
            // Tighten headway on highest-load unlocked line
            let target = (0..self.genome.len())
                .max_by(|&a, &b| {
                    let la = self
                        .cur_eval
                        .fast_metrics
                        .line_ridership
                        .get(self.base_line_count + a)
                        .map(|r| r.peak_load_factor)
                        .unwrap_or(0.0);
                    let lb = self
                        .cur_eval
                        .fast_metrics
                        .line_ridership
                        .get(self.base_line_count + b)
                        .map(|r| r.peak_load_factor)
                        .unwrap_or(0.0);
                    la.total_cmp(&lb)
                })
                .unwrap_or(0);
            let min_hw = self.genome[target].mode.spec().min_headway_s;
            self.genome[target].peak_headway_s = self.genome[target]
                .peak_headway_s
                .saturating_sub(60)
                .max(min_hw);
        } else if action == 26 && !self.genome.is_empty() {
            // Relax headway on lowest-load unlocked line
            let target = (0..self.genome.len())
                .min_by(|&a, &b| {
                    let la = self
                        .cur_eval
                        .fast_metrics
                        .line_ridership
                        .get(self.base_line_count + a)
                        .map(|r| r.peak_load_factor)
                        .unwrap_or(1.0);
                    let lb = self
                        .cur_eval
                        .fast_metrics
                        .line_ridership
                        .get(self.base_line_count + b)
                        .map(|r| r.peak_load_factor)
                        .unwrap_or(1.0);
                    la.total_cmp(&lb)
                })
                .unwrap_or(0);
            self.genome[target].peak_headway_s = (self.genome[target].peak_headway_s + 60).min(1200);
        } else if action == 27 {
            if let Some(tram) = self.genome.iter_mut().find(|l| l.mode == TransitMode::Tram) {
                tram.dedicated_lane = !tram.dedicated_lane;
            }
        } else if action == 28 && !self.genome.is_empty() {
            let drop_idx = if !self.cur_eval.within_budget {
                (0..self.genome.len())
                    .max_by(|&a, &b| {
                        let ca = self
                            .cur_eval
                            .economics
                            .lines
                            .get(self.base_line_count + a)
                            .map(|l| l.total_capex_m)
                            .unwrap_or(0.0);
                        let cb = self
                            .cur_eval
                            .economics
                            .lines
                            .get(self.base_line_count + b)
                            .map(|l| l.total_capex_m)
                            .unwrap_or(0.0);
                        ca.total_cmp(&cb)
                    })
                    .unwrap_or(0)
            } else {
                (0..self.genome.len())
                    .min_by(|&a, &b| {
                        let roi = |k: usize| -> f64 {
                            let riders = self
                                .cur_eval
                                .fast_metrics
                                .line_ridership
                                .get(self.base_line_count + k)
                                .map(|r| r.daily_boardings as f64)
                                .unwrap_or(0.0);
                            let cost = self
                                .cur_eval
                                .economics
                                .lines
                                .get(self.base_line_count + k)
                                .map(|l| l.annual_opex_m + 0.05 * l.total_capex_m)
                                .unwrap_or(1.0)
                                .max(0.1);
                            riders / cost
                        };
                        roi(a).total_cmp(&roi(b))
                    })
                    .unwrap_or(0)
            };
            self.genome.remove(drop_idx);
        }

        if !terminated {
            let net = materialize_network(
                &self.world,
                &self.retained_base,
                &self.corridors,
                &self.depot_sites,
                &self.genome,
            );
            self.cur_eval = eval_network(&self.world, &self.fast_ctx, &self.config, net);
        }

        let new_score = self.cur_eval.score;
        let reward = if terminated {
            if self.cur_eval.is_feasible && self.cur_eval.within_budget {
                0.5
            } else {
                -2.0
            }
        } else {
            (new_score - self.prev_score).clamp(-50.0, 50.0)
        };
        self.prev_score = new_score;
        let truncated = !terminated && self.step_idx >= self.max_steps;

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
