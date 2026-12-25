//! Frequencies that balance the cost of vehicles and of waiting.

use crate::design::{Candidate, DesignSpace, Genome, MAX_PEAK_HEADWAY_S, OFF_PEAK_HEADWAY};
use econ_model::{annual_service_cost_m, ANNUAL_EQUIVALENT_DAYS};
use sim_engine::raptor::WAIT_COST_PER_HEADWAY;

/// Share of the passengers who travel in the six peak hours.
const PEAK_PASSENGERS: f64 = 0.45;
/// Load in the busiest hour that leaves room for uneven arrivals.
const TARGET_LOAD: f32 = 0.85;
const STEP_S: u32 = 30;

/// The same lines with the headways that minimise the cost of operation and waiting together
/// (Mohring 1972) and leave enough room in the vehicles, for the ridership of `candidate`.
pub(crate) fn tune_headways(candidate: &Candidate, space: &DesignSpace) -> Genome {
    let mut genome = candidate.genome.clone();
    for (spec, i) in genome.iter_mut().zip(space.first_new_line()..) {
        let (Some(riders), Some(costs)) = (
            candidate.metrics.line_ridership.get(i),
            candidate.economics.lines.get(i),
        ) else {
            continue;
        };
        let service_usd = annual_service_cost_m(costs, candidate.economics.discount_rate) * 1e6;
        spec.peak_headway_s = best_headway_s(
            candidate.network.lines[i].service.peak_headway_s,
            spec.mode.spec().min_headway_s,
            service_usd,
            riders.daily_boardings as f64 * ANNUAL_EQUIVALENT_DAYS * space.usd_per_min(),
            riders.peak_load_factor,
        );
    }
    genome
}

/// `service_usd` is the annual cost at the current headway, inversely proportional to it.
/// `usd_per_min` is what one more perceived minute costs all passengers of a year.
fn best_headway_s(
    current_s: u32,
    shortest_s: u32,
    service_usd: f64,
    usd_per_min: f64,
    peak_load: f32,
) -> u32 {
    let current = current_s as f64;
    let mean_headway = PEAK_PASSENGERS + (1.0 - PEAK_PASSENGERS) * OFF_PEAK_HEADWAY as f64;
    // Cost of waiting per second of peak headway.
    let waiting_usd = usd_per_min / 60.0 * WAIT_COST_PER_HEADWAY as f64 * mean_headway;
    let best = if waiting_usd > 0.0 {
        (service_usd * current / waiting_usd).sqrt()
    } else {
        MAX_PEAK_HEADWAY_S as f64
    };
    // Ridership reacts to the headway, so larger steps would overshoot.
    let best = best.clamp(0.5 * current, 2.0 * current);
    let longest = capacity_headway_s(current_s, peak_load);
    let nearest = (best / STEP_S as f64).round() as u32 * STEP_S;
    nearest.min(longest).max(shortest_s)
}

/// Longest headway at which the busiest hour still fits, if ridership stays the same.
pub(crate) fn capacity_headway_s(current_s: u32, peak_load: f32) -> u32 {
    let longest = current_s as f32 * TARGET_LOAD / peak_load.max(1e-3);
    (longest as u32).min(MAX_PEAK_HEADWAY_S) / STEP_S * STEP_S
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_best_headway_equalises_both_costs() {
        let mean_headway = PEAK_PASSENGERS + (1.0 - PEAK_PASSENGERS) * OFF_PEAK_HEADWAY as f64;
        let per_s = 5_000.0;
        let usd_per_min = per_s * 60.0 / (WAIT_COST_PER_HEADWAY as f64 * mean_headway);
        // At the optimum of a/h + b·h both terms are equal.
        assert_eq!(
            best_headway_s(600, 120, per_s * 600.0, usd_per_min, 0.1),
            600
        );
        // Four times the passengers halve the headway.
        assert_eq!(
            best_headway_s(600, 120, per_s * 600.0, 4.0 * usd_per_min, 0.1),
            300
        );
        assert_eq!(best_headway_s(600, 120, per_s * 600.0, 0.0, 0.0), 1200);
    }

    #[test]
    fn full_vehicles_are_never_thinned_out() {
        for load in [0.395, 0.6, 0.8, 1.3] {
            let headway = best_headway_s(300, 120, 1e9, 1.0, load);
            assert!(
                headway as f32 / 300.0 * load <= TARGET_LOAD,
                "{load}: {headway}"
            );
        }
    }
}
