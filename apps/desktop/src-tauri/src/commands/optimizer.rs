//! The search for new lines and the choice among its proposals.

use super::economics::EconParamsRequest;
use super::simulation::{demand_config, demand_or_new, CordonRequest, MAX_SIM_ITERATIONS};
use super::snapshot::{build_transit_snapshot, TransitNetworkSnapshotDto};
use super::{in_background, text};
use crate::state::{read, write, AppState, Proposals, ReferenceDay, Revisions};
use core_types::CityWorld;
use demand_gen::{DemandConfig, DemandModel};
use econ_model::EconomicsSummary;
use serde::{Deserialize, Serialize};
use sim_engine::{run_meso_simulation, FastEvalMetrics, SimConfig, SimOutput, SimProgress};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use tauri::{AppHandle, Emitter, Manager, State};
use transit_model::{TransitMode, TransitNetwork, ValidationReport};
use transit_opt::{
    optimize_transit_network, simulate_alternatives, MlpPolicy, ObjectiveWeights, OptProgressSink,
    OptimizationResult, OptimizerConfig, OptimizerProgress, ParetoAlternative, Problem,
    SimulatedOutcome,
};

/// Shares of the progress bar for simulating the day without transit and for the search, if the
/// proposals are simulated afterwards.
const REFERENCE_SHARE: f32 = 0.15;
const SEARCH_SHARE: f32 = 0.45;

#[derive(Debug, Clone, Deserialize)]
pub struct RunOptimizerRequest {
    pub population: u32,
    pub external_commuter_share: f32,
    pub point_queues: bool,
    pub equilibrium_iters: u32,
    pub econ: EconParamsRequest,
    pub weights: ObjectiveWeights,
    pub allowed_modes: Vec<TransitMode>,
    pub max_new_lines: usize,
    pub max_iterations: u32,
    pub pareto_count: usize,
    pub seed: u64,
    pub use_rl_policy: bool,
    /// Simulate a full day with every proposal.
    pub verify: bool,
    #[serde(flatten)]
    pub cordon: CordonRequest,
}

impl RunOptimizerRequest {
    pub(super) fn sim_config(&self, world: &CityWorld) -> SimConfig {
        let mut config = SimConfig {
            equilibrium_iters: self.equilibrium_iters.clamp(1, MAX_SIM_ITERATIONS),
            point_queues: self.point_queues,
            max_visual_trips: 0,
            seed: self.seed,
            transit_fare_usd: self.econ.fare_usd(),
            ..Default::default()
        };
        self.cordon.apply(world, &mut config);
        config
    }

    fn search_config(&self) -> OptimizerConfig {
        OptimizerConfig {
            econ: self.econ.config(),
            weights: self.weights,
            allowed_modes: self.allowed_modes.clone(),
            max_new_lines: self.max_new_lines.clamp(1, 60),
            max_iterations: self.max_iterations.clamp(8, 200),
            pareto_count: self.pareto_count.clamp(2, 6),
            seed: self.seed,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ParetoAlternativeDto {
    pub id: u32,
    pub label: String,
    pub summary: String,
    pub score: f64,
    pub is_feasible: bool,
    pub within_budget: bool,
    pub line_count: usize,
    pub depot_count: usize,
    pub mode_counts: [usize; 4],
    pub fast_metrics: FastEvalMetrics,
    pub economics: EconomicsSummary,
    pub validation: ValidationReport,
    pub simulated: Option<SimulatedOutcome>,
}

impl From<&ParetoAlternative> for ParetoAlternativeDto {
    fn from(alternative: &ParetoAlternative) -> Self {
        let mut mode_counts = [0; 4];
        for line in &alternative.network.lines {
            mode_counts[line.mode as usize] += 1;
        }
        Self {
            id: alternative.id,
            label: alternative.label.clone(),
            summary: alternative.summary.clone(),
            score: alternative.score,
            is_feasible: alternative.is_feasible,
            within_budget: alternative.within_budget,
            line_count: alternative.network.lines.len(),
            depot_count: alternative.network.depots.len(),
            mode_counts,
            fast_metrics: alternative.fast_metrics.clone(),
            economics: alternative.economics.clone(),
            validation: alternative.validation.clone(),
            simulated: alternative.simulated.clone(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct OptimizationPayloadDto {
    /// The search started from the road times of a simulated day without transit.
    pub used_simulated_roads: bool,
    pub run_id: u64,
    pub policy_name: Option<String>,
    pub evaluated_candidates: u32,
    pub feasible_candidates: u32,
    pub duration_ms: f64,
    pub baseline_avg_time_min: f32,
    pub baseline_car_vkt_km: f64,
    pub alternatives: Vec<ParetoAlternativeDto>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ApplyParetoPayloadDto {
    pub snapshot: TransitNetworkSnapshotDto,
    pub economics: EconomicsSummary,
}

/// Everything a run needs, so that it can work without the state of the app.
pub struct Job {
    pub world: Arc<CityWorld>,
    pub network: TransitNetwork,
    pub demand_config: DemandConfig,
    pub known_demand: Option<Arc<DemandModel>>,
    pub sim_config: SimConfig,
    /// Simulated day without transit with the same demand and settings.
    pub reference: Option<Arc<SimOutput>>,
    pub search: OptimizerConfig,
    pub policy: Option<Arc<MlpPolicy>>,
    pub verify: bool,
    pub cancel: Arc<AtomicBool>,
    pub progress: OptProgressSink,
}

#[derive(Debug)]
pub struct JobResult {
    pub demand: Arc<DemandModel>,
    pub reference: Option<Arc<SimOutput>>,
    pub found: OptimizationResult,
}

impl Job {
    pub fn run(mut self) -> Result<JobResult, String> {
        let known = self.known_demand.take();
        let demand = demand_or_new(&self.world, &self.demand_config, known)?;
        let mut done = 0.0;
        if self.verify && self.reference.is_none() {
            self.reference = Some(Arc::new(self.simulate_reference(&demand)?));
            done = REFERENCE_SHARE;
        }
        let problem = Problem {
            world: &self.world,
            demand: &demand,
            network: &self.network,
            sim_config: &self.sim_config,
            road_times: self.reference.as_ref().map(|day| &day.period_road_tt[..]),
        };
        let share = if self.verify { SEARCH_SHARE } else { 1.0 };
        let show = Arc::clone(&self.progress);
        let progress: OptProgressSink = Arc::new(move |progress: OptimizerProgress| {
            show(OptimizerProgress {
                fraction: done + share * progress.fraction,
                ..progress
            })
        });
        let policy = self.policy.as_deref();
        let mut found = optimize_transit_network(
            &problem,
            &self.search,
            policy,
            Some(&self.cancel),
            Some(progress),
        )
        .map_err(text)?;
        if self.verify {
            self.simulate_proposals(&problem, &mut found, done + share)?;
        }
        Ok(JobResult {
            reference: self.reference,
            demand,
            found,
        })
    }

    fn simulate_reference(&self, demand: &DemandModel) -> Result<SimOutput, String> {
        let show = Arc::clone(&self.progress);
        let progress = Arc::new(move |progress: SimProgress| {
            show(OptimizerProgress {
                fraction: REFERENCE_SHARE * progress.fraction,
                message: "Simulating the day without transit".into(),
                ..Default::default()
            })
        });
        let cancel = Some(&*self.cancel);
        run_meso_simulation(
            &self.world,
            demand,
            &self.sim_config,
            cancel,
            Some(progress),
        )
        .map_err(text)
    }

    fn simulate_proposals(
        &self,
        problem: &Problem,
        found: &mut OptimizationResult,
        done_before: f32,
    ) -> Result<(), String> {
        let evaluated_candidates = found.evaluated_candidates;
        let show = |finished: usize, all: usize| {
            let share = finished as f32 / all.max(1) as f32;
            (self.progress)(OptimizerProgress {
                evaluated_candidates,
                fraction: done_before + (1.0 - done_before) * share,
                message: format!("Simulating a full day with each proposal · {finished}/{all}"),
                ..Default::default()
            });
        };
        show(0, found.alternatives.len());
        let (econ, reference) = (&self.search.econ, self.reference.as_deref());
        simulate_alternatives(problem, econ, found, reference, Some(&self.cancel), show)
            .map_err(text)
    }
}

#[tauri::command]
pub fn cancel_optimizer(state: State<'_, AppState>) {
    state.opt_cancel.cancel();
}

#[tauri::command]
pub async fn run_optimizer_cmd(
    req: RunOptimizerRequest,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<OptimizationPayloadDto, String> {
    let revisions = state.revisions();
    let run_id = state.start_opt_run();
    let world = state.world()?;
    let network = state.network();
    let brushes = state.brushes();
    let demand_config = demand_config(
        req.population,
        req.external_commuter_share,
        req.seed,
        brushes,
    );
    let sim_config = req.sim_config(&world);
    let policy = read(&state.policy).clone().filter(|_| req.use_rl_policy);
    let policy_name = policy.as_ref().map(|policy| policy.name.clone());
    let progress = Arc::new(move |progress: OptimizerProgress| {
        let state = app.state::<AppState>();
        if state.latest_opt_run() == run_id && state.revisions().demand == revisions.demand {
            let _ = app.emit("opt:progress", progress);
        }
    });
    let job = Job {
        known_demand: state.known_demand(&demand_config),
        reference: state.known_reference(&demand_config, &sim_config),
        search: req.search_config(),
        verify: req.verify,
        cancel: state.opt_cancel.start(),
        network: network.clone(),
        world,
        demand_config,
        sim_config,
        policy,
        progress,
    };
    let JobResult {
        demand,
        reference,
        found,
    } = in_background(move || job.run()).await??;

    if state.revisions() != revisions || state.latest_opt_run() != run_id {
        return Err(
            "The city, demand or transit network changed during the optimization, so its \
                    result was discarded."
                .into(),
        );
    }
    let payload = OptimizationPayloadDto {
        used_simulated_roads: reference.is_some(),
        run_id,
        policy_name,
        evaluated_candidates: found.evaluated_candidates,
        feasible_candidates: found.feasible_candidates,
        duration_ms: found.duration_ms,
        baseline_avg_time_min: found.baseline_avg_time_min,
        baseline_car_vkt_km: found.baseline_car_vkt_km,
        alternatives: found
            .alternatives
            .iter()
            .map(ParetoAlternativeDto::from)
            .collect(),
    };
    if let Some(sim) = reference {
        *write(&state.reference_day) = Some(ReferenceDay {
            city: revisions.city,
            demand,
            sim,
        });
    }
    *write(&state.proposals) = Proposals {
        run_id,
        revisions,
        applied_as: None,
        previous_network: network,
        alternatives: found.alternatives,
    };
    Ok(payload)
}

/// Fails if the proposals no longer fit the city or the network on the map.
fn check_up_to_date(proposals: &Proposals, state: &AppState) -> Result<Revisions, String> {
    let now = state.revisions();
    if proposals.alternatives.is_empty() || proposals.revisions.city != now.city {
        return Err("There are no proposals for this city.".into());
    }
    if proposals.run_id != state.latest_opt_run() {
        return Err("A newer optimization was started.".into());
    }
    if proposals.revisions.network != now.network && proposals.applied_as != Some(now.network) {
        return Err("The network was edited after the optimization.".into());
    }
    Ok(now)
}

/// Shows `network` and remembers it as the one the optimizer put on the map.
async fn publish(
    state: &AppState,
    revisions: Revisions,
    run_id: u64,
    network: TransitNetwork,
) -> Result<TransitNetworkSnapshotDto, String> {
    let world = state.world()?;
    let (network, snapshot) = in_background(move || {
        let snapshot = build_transit_snapshot(&world, &network);
        (network, snapshot)
    })
    .await?;
    let mut proposals = write(&state.proposals);
    if state.revisions() != revisions || state.latest_opt_run() != run_id {
        return Err("The city, demand or network changed in the meantime.".into());
    }
    proposals.applied_as = Some(state.replace_network(revisions, network)?);
    Ok(snapshot)
}

#[tauri::command]
pub async fn apply_pareto_solution(
    solution_id: u32,
    state: State<'_, AppState>,
) -> Result<ApplyParetoPayloadDto, String> {
    let proposals = read(&state.proposals).clone();
    let revisions = check_up_to_date(&proposals, &state)?;
    if proposals.revisions.demand != revisions.demand {
        return Err("The demand changed after the optimization. Please run it again.".into());
    }
    let mut alternatives = proposals.alternatives.into_iter();
    let chosen = alternatives
        .find(|alternative| alternative.id == solution_id)
        .ok_or_else(|| format!("There is no proposal {solution_id}"))?;
    let snapshot = publish(&state, revisions, proposals.run_id, chosen.network).await?;
    Ok(ApplyParetoPayloadDto {
        snapshot,
        economics: chosen
            .simulated
            .map_or(chosen.economics, |simulated| simulated.economics),
    })
}

#[tauri::command]
pub async fn restore_pre_optimizer_network(
    state: State<'_, AppState>,
) -> Result<TransitNetworkSnapshotDto, String> {
    let proposals = read(&state.proposals).clone();
    let revisions = check_up_to_date(&proposals, &state)?;
    publish(
        &state,
        revisions,
        proposals.run_id,
        proposals.previous_network,
    )
    .await
}
