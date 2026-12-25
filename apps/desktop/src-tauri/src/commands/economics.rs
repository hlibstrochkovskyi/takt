//! Costs and benefits of the active network.

use crate::state::{read, AppState, PinnedScenario, SimSnapshot};
use demand_gen::DemandModel;
use econ_model::{evaluate_economics, BudgetMode, EconConfig, EconomicsSummary};
use serde::Deserialize;
use tauri::State;

#[derive(Debug, Clone, Deserialize)]
pub struct EconParamsRequest {
    pub realistic_budget: bool,
    pub max_capex_m: f64,
    pub max_annual_opex_m: f64,
    pub horizon_years: u32,
    pub discount_rate: f64,
    pub fare_per_boarding_usd: f64,
    pub include_farebox_revenue: bool,
}

impl EconParamsRequest {
    pub fn config(&self) -> EconConfig {
        EconConfig {
            budget_mode: match self.realistic_budget {
                true => BudgetMode::RealisticBudget {
                    max_capex_m: self.max_capex_m.max(0.0),
                    max_annual_opex_m: self.max_annual_opex_m.max(0.0),
                },
                false => BudgetMode::InfiniteSandbox,
            },
            horizon_years: self.horizon_years.clamp(10, 40),
            discount_rate: self.discount_rate.clamp(0.0, 0.20),
            fare_per_boarding_usd: self.fare_per_boarding_usd.max(0.0),
            include_farebox_revenue: self.include_farebox_revenue,
            regional_cost_mult: 1.0,
        }
    }

    /// What travellers pay in the simulation.
    pub fn fare_usd(&self) -> f32 {
        match self.include_farebox_revenue {
            true => self.fare_per_boarding_usd.max(0.0) as f32,
            false => 0.0,
        }
    }
}

/// True if both simulations use the same trips.
pub fn same_trips(a: &DemandModel, b: &DemandModel) -> bool {
    let (a, b) = (&a.trips, &b.trips);
    a.agent_scale == b.agent_scale
        && a.agent_id == b.agent_id
        && a.origin_node == b.origin_node
        && a.dest_node == b.dest_node
        && a.departure_s == b.departure_s
}

/// True if both simulations use the same rules for the traffic and equally many iterations.
pub fn same_model(pinned: &PinnedScenario, run: &SimSnapshot) -> bool {
    let (a, b) = (&pinned.sim_config, &run.sim.config);
    a.point_queues == b.point_queues && a.equilibrium_iters == b.equilibrium_iters
}

/// Costs of the active network, with the passengers and the avoided car traffic of the latest
/// simulation if it is up to date.
#[tauri::command]
pub fn evaluate_transit_economics(
    req: EconParamsRequest,
    state: State<'_, AppState>,
) -> Result<EconomicsSummary, String> {
    let world = state.world()?;
    let config = req.config();
    let Some(run) = state.current_sim() else {
        return Ok(evaluate_economics(
            &world,
            &state.network(),
            &config,
            0,
            0.0,
        ));
    };
    let pinned = read(&state.pinned);
    let comparable = pinned
        .as_ref()
        .filter(|p| same_model(p, &run) && same_trips(&p.demand, &run.demand));
    let vkt_saved = comparable.map_or(0.0, |p| {
        p.metrics.total_vkt_km - run.sim.metrics.total_vkt_km
    });
    let journeys = run.sim.metrics.fare_journeys();
    Ok(evaluate_economics(
        &run.world,
        &run.transit,
        &config,
        journeys,
        vkt_saved,
    ))
}
