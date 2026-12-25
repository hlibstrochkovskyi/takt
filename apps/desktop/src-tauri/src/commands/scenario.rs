//! Comparison of the latest simulation with a pinned one.

use super::economics::{same_model, same_trips, EconParamsRequest};
use super::in_background;
use crate::state::{read, write, AppState, PinnedScenario, SimSnapshot};
use econ_model::{evaluate_economics, EconConfig};
use std::sync::Arc;
use tauri::State;
use transit_opt::ScenarioDiff;

#[tauri::command]
pub fn pin_scenario_baseline(
    name: String,
    req: EconParamsRequest,
    state: State<'_, AppState>,
) -> Result<String, String> {
    if state.latest_sim().is_none() {
        return Err("Run a 24h simulation before pinning it".into());
    }
    let run = state
        .current_sim()
        .ok_or("Re-run the simulation before pinning this network")?;
    let journeys = run.sim.metrics.fare_journeys();
    let name = match name.trim() {
        "" => "Baseline A",
        name => name,
    };
    *write(&state.pinned) = Some(PinnedScenario {
        name: name.into(),
        demand: Arc::clone(&run.demand),
        sim_config: run.sim.config.clone(),
        completed_times: run.sim.xray.completed_times(),
        metrics: run.sim.metrics.clone(),
        economics: evaluate_economics(&run.world, &run.transit, &req.config(), journeys, 0.0),
    });
    Ok(name.into())
}

#[tauri::command]
pub fn clear_scenario_baseline(state: State<'_, AppState>) {
    *write(&state.pinned) = None;
}

/// `None` until something is pinned and the simulation is up to date.
#[tauri::command]
pub async fn get_scenario_diff(
    req: EconParamsRequest,
    state: State<'_, AppState>,
) -> Result<Option<ScenarioDiff>, String> {
    let pinned = read(&state.pinned).clone();
    let Some((pinned, run)) = pinned.zip(state.current_sim()) else {
        return Ok(None);
    };
    in_background(move || Some(compare(&pinned, &run, &req.config()))).await
}

fn compare(pinned: &PinnedScenario, run: &SimSnapshot, econ: &EconConfig) -> ScenarioDiff {
    let demand_changed = !same_trips(&pinned.demand, &run.demand);
    let model_changed = !same_model(pinned, run);
    let comparable = !demand_changed && !model_changed;
    let (before, after) = (&pinned.metrics, &run.sim.metrics);
    let vkt_change = after.total_vkt_km - before.total_vkt_km;
    let (matched_trips, avg_change, p90_change) = match comparable {
        true => run
            .sim
            .xray
            .paired_times(&pinned.completed_times, run.demand.trips.agent_scale),
        false => (0, None, None),
    };
    let vkt_saved = if comparable { -vkt_change } else { 0.0 };
    let economics = evaluate_economics(
        &run.world,
        &run.transit,
        econ,
        after.fare_journeys(),
        vkt_saved,
    );
    ScenarioDiff {
        baseline_name: pinned.name.clone(),
        candidate_name: candidate_name(pinned, run, demand_changed),
        matched_trips,
        model_changed,
        delta_avg_travel_time_min: avg_change,
        delta_p90_travel_time_min: p90_change,
        delta_transit_share_pct: after.transit_share_pct - before.transit_share_pct,
        delta_car_share_pct: after.car_share_pct - before.car_share_pct,
        delta_car_vkt_km: vkt_change,
        delta_congestion_pct: (after.congestion_index - before.congestion_index) * 100.0,
        delta_capex_m: economics.capex_total_m - pinned.economics.capex_total_m,
        delta_annual_opex_m: economics.net_annual_subsidy_m - pinned.economics.net_annual_subsidy_m,
        delta_npv_net_m: economics.npv_net_cost_m - pinned.economics.npv_net_cost_m,
        delta_annual_co2_saved_tons: economics.annual_co2_saved_tons
            - pinned.economics.annual_co2_saved_tons,
        demand_changed,
    }
}

fn candidate_name(pinned: &PinnedScenario, run: &SimSnapshot, demand_changed: bool) -> String {
    let lines = run.transit.lines.len();
    let (before, after) = (
        pinned.demand.config.population,
        run.demand.config.population,
    );
    if before != after {
        format!(
            "Current ({lines} lines · pop {}k→{}k)",
            before / 1000,
            after / 1000
        )
    } else if demand_changed {
        format!("Current ({lines} lines · demand changed)")
    } else {
        format!("Current ({lines} lines)")
    }
}
