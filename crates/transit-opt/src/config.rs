use econ_model::{EconConfig, EconomicsSummary};
use serde::{Deserialize, Serialize};
use sim_engine::FastEvalMetrics;
use std::sync::Arc;
use thiserror::Error;
use transit_model::{TransitMode, TransitNetwork, ValidationReport};

#[derive(Debug, Error)]
pub enum OptError {
    #[error("optimization cancelled")]
    Cancelled,
    #[error("invalid optimizer configuration: {0}")]
    InvalidConfig(String),
    #[error("no candidate demand corridors found in active city")]
    NoCorridors,
    #[error("no feasible within-budget solution found: {0}")]
    NoFeasibleSolution(String),
    #[error("lock integrity violation: {0}")]
    LockIntegrityViolation(String),
}

/// Customizable user objective weights (`>= 0.0`, normalized internally).
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct ObjectiveWeights {
    /// Minimize citywide average travel time.
    pub travel_time: f64,
    /// Maximize public transit mode share (%).
    pub transit_share: f64,
    /// Minimize total 20–30 year Net NPV cost (CAPEX + net OPEX).
    pub npv_cost: f64,
    /// Minimize P90 travel time (spatial equity for outer neighborhoods).
    pub equity_p90: f64,
    /// Maximize annual CO2 savings vs car baseline.
    pub co2_reduction: f64,
}

impl Default for ObjectiveWeights {
    fn default() -> Self {
        Self {
            travel_time: 0.30,
            transit_share: 0.25,
            npv_cost: 0.20,
            equity_p90: 0.15,
            co2_reduction: 0.10,
        }
    }
}

impl ObjectiveWeights {
    pub fn normalized(self) -> Self {
        let a = self.travel_time.max(0.0);
        let b = self.transit_share.max(0.0);
        let c = self.npv_cost.max(0.0);
        let d = self.equity_p90.max(0.0);
        let e = self.co2_reduction.max(0.0);
        let sum = a + b + c + d + e;
        if sum <= 1e-9 {
            return Self::default();
        }
        Self {
            travel_time: a / sum,
            transit_share: b / sum,
            npv_cost: c / sum,
            equity_p90: d / sum,
            co2_reduction: e / sum,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OptimizerConfig {
    pub econ: EconConfig,
    pub weights: ObjectiveWeights,
    /// Modes the optimizer is allowed to propose for NEW unlocked lines.
    pub allowed_modes: Vec<TransitMode>,
    /// Maximum number of NEW unlocked lines to add on top of locked lines.
    pub max_new_lines: usize,
    /// Number of ALNS search iterations after hierarchical seed synthesis.
    pub max_iterations: u32,
    /// Target number of diverse Pareto alternatives to return (typically 3–5).
    pub pareto_count: usize,
    pub seed: u64,
}

impl Default for OptimizerConfig {
    fn default() -> Self {
        Self {
            econ: EconConfig::default(),
            weights: ObjectiveWeights::default(),
            allowed_modes: vec![
                TransitMode::Bus,
                TransitMode::Brt,
                TransitMode::Tram,
                TransitMode::Metro,
            ],
            max_new_lines: 6,
            max_iterations: 48,
            pareto_count: 4,
            seed: 2026,
        }
    }
}

/// Lightweight read-only line geometry streamed during optimization for Live Evolution preview.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreviewLine {
    pub name: String,
    pub mode: TransitMode,
    pub color: [u8; 3],
    pub path_xy: Vec<[f32; 2]>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OptimizerProgress {
    pub iteration: u32,
    pub total_iterations: u32,
    pub evaluated_candidates: u32,
    pub pareto_size: usize,
    pub best_score: f64,
    pub fraction: f32,
    pub message: String,
    /// Optional throttled snapshot of the current best network for Live Evolution map rendering.
    #[serde(default)]
    pub preview_lines: Option<Vec<PreviewLine>>,
}

pub type OptProgressSink = Arc<dyn Fn(OptimizerProgress) + Send + Sync>;

/// One Pareto-optimal transit network alternative presented to the user.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ParetoAlternative {
    pub id: u32,
    pub label: String,
    pub summary: String,
    pub score: f64,
    pub is_feasible: bool,
    pub within_budget: bool,
    pub network: TransitNetwork,
    pub fast_metrics: FastEvalMetrics,
    pub economics: EconomicsSummary,
    pub validation: ValidationReport,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OptimizationResult {
    pub evaluated_candidates: u32,
    pub feasible_candidates: u32,
    pub duration_ms: f64,
    pub baseline_avg_time_min: f32,
    pub baseline_car_vkt_km: f64,
    pub alternatives: Vec<ParetoAlternative>,
}

/// Quantitative A/B comparison between Scenario B (candidate) and Scenario A (pinned baseline).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScenarioDiff {
    pub baseline_name: String,
    pub candidate_name: String,
    pub matched_trips: u32,
    pub model_changed: bool,
    pub delta_avg_travel_time_min: Option<f32>,
    pub delta_p90_travel_time_min: Option<f32>,
    pub delta_transit_share_pct: f32,
    pub delta_car_share_pct: f32,
    pub delta_car_vkt_km: f64,
    pub delta_congestion_pct: f32,
    pub delta_capex_m: f64,
    pub delta_annual_opex_m: f64,
    pub delta_npv_net_m: f64,
    pub delta_annual_co2_saved_tons: f64,
    /// True if population or demand brushes changed between Scenario A and Scenario B.
    #[serde(default)]
    pub demand_changed: bool,
}
