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
    #[error("no corridor for a line was found in this city")]
    NoCorridors,
    #[error("no network keeps the rules and the budget: {0}")]
    NoFeasibleSolution(String),
    #[error("simulation failed: {0}")]
    Simulation(String),
}

/// Importance of the goals, scaled to a sum of one. All goals are measured in percent of the
/// city without transit.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct ObjectiveWeights {
    /// Time, comfort and money that travellers save.
    pub travel_time: f64,
    /// Share of trips by transit.
    pub transit_share: f64,
    /// Low net cost of investment and operation.
    pub npv_cost: f64,
    /// Savings of the worst-off tenth.
    pub equity_p90: f64,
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
    /// Modes of the new lines.
    pub allowed_modes: Vec<TransitMode>,
    /// Largest number of lines to add to the retained ones.
    pub max_new_lines: usize,
    /// Iterations of the search. Each evaluates up to four networks.
    pub max_iterations: u32,
    /// Number of alternatives to return, fewer if they would hardly differ.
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

/// Line of the best network so far, for a preview during the search.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreviewLine {
    pub name: String,
    pub mode: TransitMode,
    pub color: [u8; 3],
    pub path_xy: Vec<[f32; 2]>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OptimizerProgress {
    pub iteration: u32,
    pub total_iterations: u32,
    pub evaluated_candidates: u32,
    pub pareto_size: usize,
    pub best_score: f64,
    pub fraction: f32,
    pub message: String,
    /// The best network so far.
    #[serde(default)]
    pub preview_lines: Option<Vec<PreviewLine>>,
}

pub type OptProgressSink = Arc<dyn Fn(OptimizerProgress) + Send + Sync>;

/// One of the proposed networks. No other one beats it in every respect.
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
    /// Result of the full simulation, if it was requested.
    #[serde(default)]
    pub simulated: Option<SimulatedOutcome>,
}

/// Outcome of a full simulation compared with one without transit.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SimulatedOutcome {
    pub transit_share_pct: f32,
    pub car_share_pct: f32,
    /// Change for trips that were completed in both simulations.
    pub avg_time_change_min: f32,
    pub p90_time_change_min: f32,
    pub car_vkt_change_km: f64,
    pub avg_car_speed_kmh: f32,
    pub peak_crowding_ratio: f32,
    pub denied_boardings: u32,
    /// Distance of the simulation from a user equilibrium.
    pub relative_gap: f32,
    pub economics: EconomicsSummary,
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

/// Comparison of a scenario with the pinned one.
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
    /// True if the population or its distribution differs between the scenarios.
    #[serde(default)]
    pub demand_changed: bool,
}
