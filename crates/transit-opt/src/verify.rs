//! Full simulation of the proposed networks.

use crate::config::{OptError, OptimizationResult, ParetoAlternative, SimulatedOutcome};
use crate::solver::Problem;
use econ_model::{evaluate_economics, EconConfig};
use rayon::prelude::*;
use sim_engine::{
    run_meso_simulation_with_transit_and_cache, SimConfig, SimError, SimOutput, SimRouterCache,
};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use transit_model::TransitNetwork;

/// Simulates a day with each alternative and compares it with the day without transit, so that
/// the estimates of the search can be checked. `without_transit` must come from the same demand
/// and settings as `problem`; it is simulated here if missing. `done` is called after every
/// simulation with the number of finished and of all simulations.
pub fn simulate_alternatives(
    problem: &Problem,
    econ: &EconConfig,
    result: &mut OptimizationResult,
    without_transit: Option<&SimOutput>,
    cancel: Option<&AtomicBool>,
    done: impl Fn(usize, usize) + Sync,
) -> Result<(), OptError> {
    let config = SimConfig {
        max_visual_trips: 0,
        transit_fare_usd: match econ.include_farebox_revenue {
            true => econ.fare_per_boarding_usd as f32,
            false => 0.0,
        },
        ..problem.sim_config.clone()
    };
    let cache = SimRouterCache::build_for_config(problem.world, &config);
    let total = result.alternatives.len() + usize::from(without_transit.is_none());
    let finished = AtomicUsize::new(0);
    let simulate = |network: Option<&TransitNetwork>| {
        let output = run_meso_simulation_with_transit_and_cache(
            problem.world,
            problem.demand,
            network.filter(|n| !n.lines.is_empty()),
            &config,
            Some(&cache),
            cancel,
            None,
        );
        done(finished.fetch_add(1, Ordering::Relaxed) + 1, total);
        output.map_err(|error| match error {
            SimError::Cancelled => OptError::Cancelled,
            other => OptError::Simulation(other.to_string()),
        })
    };
    let simulated_here;
    let without_transit = match without_transit {
        Some(output) => output,
        None => {
            simulated_here = simulate(None)?;
            &simulated_here
        }
    };
    let times = without_transit.xray.completed_times();
    result
        .alternatives
        .par_iter_mut()
        .try_for_each(|alternative| {
            let output = simulate(Some(&alternative.network))?;
            let reference = (without_transit, &times[..]);
            alternative.simulated = Some(compare(problem, econ, alternative, &output, reference));
            Ok(())
        })
}

fn compare(
    problem: &Problem,
    econ: &EconConfig,
    alternative: &ParetoAlternative,
    output: &SimOutput,
    (without_transit, times): (&SimOutput, &[Option<f32>]),
) -> SimulatedOutcome {
    let metrics = &output.metrics;
    let vkt_change_km = metrics.total_vkt_km - without_transit.metrics.total_vkt_km;
    let scale = problem.demand.trips.agent_scale;
    let (_, avg_change, p90_change) = output.xray.paired_times(times, scale);
    SimulatedOutcome {
        transit_share_pct: metrics.transit_share_pct,
        car_share_pct: metrics.car_share_pct,
        avg_time_change_min: avg_change.unwrap_or(0.0),
        p90_time_change_min: p90_change.unwrap_or(0.0),
        car_vkt_change_km: vkt_change_km,
        avg_car_speed_kmh: metrics.avg_car_speed_kmh,
        peak_crowding_ratio: metrics.peak_crowding_ratio,
        denied_boardings: metrics.denied_boardings,
        relative_gap: metrics.relative_gap,
        economics: evaluate_economics(
            problem.world,
            &alternative.network,
            econ,
            metrics.fare_journeys(),
            -vkt_change_km,
        ),
    }
}
