pub mod config;
pub mod corridors;
pub mod pareto;
pub mod solver;

pub use config::{
    ObjectiveWeights, OptError, OptProgressSink, OptimizationResult, OptimizerConfig,
    OptimizerProgress, ParetoAlternative, ScenarioDiff,
};
pub use corridors::{discover_candidate_corridors, find_best_depot_site, CandidateCorridor};
pub use solver::optimize_transit_network;

#[cfg(test)]
mod tests {
    use super::*;
    use core_types::synthetic::build_grid_city;
    use core_types::MetersXY;
    use demand_gen::{generate_demand, DemandConfig};
    use econ_model::{BudgetMode, EconConfig};
    use sim_engine::SimConfig;
    use transit_model::{LockState, TransitMode, TransitNetwork};

    #[test]
    fn lock_and_optimize_preserves_locked_lines_and_produces_feasible_pareto_front() {
        let city = build_grid_city(8, 500.0);
        let demand = generate_demand(
            &city,
            &DemandConfig {
                population: 12_000,
                seed: 77,
                ..Default::default()
            },
        )
        .unwrap();

        // User draws and LOCKS a custom Metro line M-User!
        let mut base = TransitNetwork::default();
        base.add_depot(
            &city,
            "User Metro Yard".into(),
            TransitMode::Metro,
            MetersXY::new(-1500.0, 1500.0),
            20,
        );
        let locked_id = base
            .add_line_from_waypoints(
                &city,
                "M-User".into(),
                TransitMode::Metro,
                &[
                    MetersXY::new(-1500.0, 0.0),
                    MetersXY::new(0.0, 0.0),
                    MetersXY::new(1500.0, 0.0),
                ],
                false,
                false,
                LockState::ManualLocked,
                None,
            )
            .unwrap();

        let opt_cfg = OptimizerConfig {
            econ: EconConfig::default(), // InfiniteSandbox
            weights: ObjectiveWeights::default(),
            allowed_modes: vec![TransitMode::Bus, TransitMode::Brt, TransitMode::Tram],
            max_new_lines: 4,
            max_iterations: 16,
            pareto_count: 4,
            seed: 99,
        };

        let res = optimize_transit_network(
            &city,
            &demand,
            &base,
            SimConfig::default(),
            None,
            &opt_cfg,
            None,
            None,
        )
        .unwrap();

        assert!(!res.alternatives.is_empty());
        assert!(res.evaluated_candidates >= 15);
        for alt in &res.alternatives {
            // Locked user line MUST be preserved untouched in every single Pareto alternative!
            assert!(
                alt.network
                    .lines
                    .iter()
                    .any(|l| l.id == locked_id && l.name == "M-User" && l.lock_state.is_locked()),
                "alternative '{}' dropped locked line!",
                alt.label
            );
            assert!(
                alt.is_feasible,
                "alternative '{}' has engineering errors: {:?}",
                alt.label,
                alt.validation.issues
            );
        }
        // Alternatives are ordered by increasing Net NPV cost
        for w in res.alternatives.windows(2) {
            assert!(w[0].economics.npv_net_cost_m <= w[1].economics.npv_net_cost_m + 1e-3);
        }
    }

    #[test]
    fn realistic_budget_mode_enforces_capex_and_opex_ceilings() {
        let city = build_grid_city(8, 500.0);
        let demand = generate_demand(
            &city,
            &DemandConfig {
                population: 12_000,
                seed: 88,
                ..Default::default()
            },
        )
        .unwrap();

        let base = TransitNetwork::default();
        let opt_cfg = OptimizerConfig {
            econ: EconConfig {
                budget_mode: BudgetMode::RealisticBudget {
                    max_capex_m: 120.0, // Too small for Metro, fits Bus + BRT cleanly!
                    max_annual_opex_m: 30.0,
                },
                horizon_years: 25,
                discount_rate: 0.04,
                fare_per_boarding_usd: 1.75,
                include_farebox_revenue: true,
                regional_cost_mult: 1.0,
            },
            weights: ObjectiveWeights::default(),
            allowed_modes: vec![
                TransitMode::Bus,
                TransitMode::Brt,
                TransitMode::Tram,
                TransitMode::Metro,
            ],
            max_new_lines: 4,
            max_iterations: 18,
            pareto_count: 3,
            seed: 101,
        };

        let res = optimize_transit_network(
            &city,
            &demand,
            &base,
            SimConfig::default(),
            None,
            &opt_cfg,
            None,
            None,
        )
        .unwrap();

        assert!(!res.alternatives.is_empty());
        assert!(res.feasible_candidates > 0);
        for alt in &res.alternatives {
            assert!(
                alt.within_budget,
                "expected within-budget alternative, got CAPEX=${:.1}M OPEX=${:.1}M",
                alt.economics.capex_total_m,
                alt.economics.net_annual_subsidy_m
            );
            assert!(alt.economics.capex_total_m <= 120.01);
        }
    }
}
