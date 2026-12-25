//! Design of transit networks: corridors from the travel demand, a search over combinations of
//! lines, and a full simulation of the best ones.

pub mod config;
pub mod corridors;
mod design;
mod finalists;
mod headways;
mod moves;
mod pareto;
pub mod policy;
pub mod rl_env;
mod score;
mod seeds;
mod solver;
#[cfg(test)]
mod tests;
mod verify;

pub use config::{
    ObjectiveWeights, OptError, OptProgressSink, OptimizationResult, OptimizerConfig,
    OptimizerProgress, ParetoAlternative, PreviewLine, ScenarioDiff, SimulatedOutcome,
};
pub use corridors::{
    demand_depot_sites, discover_corridors, pick_depot_site_near, road_depot_sites,
    CandidateCorridor, CorridorRole, CorridorRoutes, DepotSite,
};
pub use policy::{
    parse_json_mlp, parse_onnx_mlp, Activation, DenseLayer, MlpPolicy, PolicySummary,
};
pub use rl_env::{
    RlResetResponse, RlStepResponse, TransitDesignEnv, RL_ACTION_DIM, RL_OBS_DIM, RL_TOP_CORRIDORS,
};
pub use solver::{optimize_transit_network, Problem};
pub use verify::simulate_alternatives;
