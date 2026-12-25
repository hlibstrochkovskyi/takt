use super::*;
use crate::design::{retained_network, Candidate, LineSpec};
use crate::pareto::select_alternatives;
use crate::score::Gains;
use core_types::synthetic::build_grid_city;
use core_types::{CityWorld, LineId, MetersXY};
use demand_gen::{generate_demand, DemandConfig, DemandModel};
use econ_model::{BudgetMode, EconConfig, EconomicsSummary};
use sim_engine::{run_meso_simulation, FastEvalMetrics, SimConfig};
use std::sync::atomic::{AtomicUsize, Ordering};
use transit_model::{LockState, TransitMode, TransitNetwork, ValidationReport};

fn city(population: u32) -> (CityWorld, DemandModel) {
    let city = build_grid_city(8, 500.0);
    let config = DemandConfig {
        population,
        seed: 77,
        ..Default::default()
    };
    let demand = generate_demand(&city, &config).unwrap();
    (city, demand)
}

fn quick_search() -> OptimizerConfig {
    OptimizerConfig {
        max_new_lines: 4,
        max_iterations: 8,
        seed: 99,
        ..Default::default()
    }
}

fn optimize(
    (world, demand): &(CityWorld, DemandModel),
    network: &TransitNetwork,
    config: &OptimizerConfig,
    policy: Option<&MlpPolicy>,
) -> Result<OptimizationResult, OptError> {
    let problem = Problem {
        world,
        demand,
        network,
        sim_config: &SimConfig::default(),
        road_times: None,
    };
    optimize_transit_network(&problem, config, policy, None, None)
}

fn add_line(
    net: &mut TransitNetwork,
    city: &CityWorld,
    name: &str,
    mode: TransitMode,
    ends: [(f32, f32); 2],
    lock: LockState,
) -> LineId {
    let points = ends.map(|(x, y)| MetersXY::new(x, y));
    net.add_line_from_waypoints(city, name.into(), mode, &points, false, false, lock, None)
        .unwrap()
}

#[test]
fn proposals_can_be_built_and_are_sorted_by_cost() {
    let result = optimize(
        &city(12_000),
        &TransitNetwork::default(),
        &quick_search(),
        None,
    )
    .unwrap();
    assert!(result.feasible_candidates > 0);
    assert!(result.feasible_candidates <= result.evaluated_candidates);
    assert!((1..=4).contains(&result.alternatives.len()));
    for alternative in &result.alternatives {
        assert!(
            alternative.is_feasible,
            "{:?}",
            alternative.validation.issues
        );
        assert!(alternative.network.lines.len() <= 4);
    }
    let costs = result
        .alternatives
        .iter()
        .map(|a| a.economics.npv_net_cost_m);
    assert!(costs.is_sorted());
}

#[test]
fn the_same_seed_gives_the_same_networks() {
    let city = city(8_000);
    let search = || optimize(&city, &TransitNetwork::default(), &quick_search(), None).unwrap();
    let scores = |r: OptimizationResult| r.alternatives.iter().map(|a| a.score).collect::<Vec<_>>();
    assert_eq!(scores(search()), scores(search()));
}

#[test]
fn locked_and_existing_lines_stay_with_their_depots() {
    let place = city(10_000);
    let mut network = TransitNetwork::default();
    let yard_xy = MetersXY::new(-1500.0, 1500.0);
    let yard = network.add_depot_raw(
        &place.0,
        "Yard".into(),
        TransitMode::Metro,
        yard_xy,
        20,
        true,
    );
    let metro = add_line(
        &mut network,
        &place.0,
        "M",
        TransitMode::Metro,
        [(-1500.0, 0.0), (1500.0, 0.0)],
        LockState::ExistingLocked,
    );
    network.lines[0].depot_id = Some(yard);
    let ends = [(0.0, -1500.0), (0.0, 1500.0)];
    let bus = add_line(
        &mut network,
        &place.0,
        "B",
        TransitMode::Bus,
        ends,
        LockState::ExistingEditable,
    );
    let drawn = add_line(
        &mut network,
        &place.0,
        "Mine",
        TransitMode::Bus,
        [(-1500.0, 1000.0), (1500.0, 1000.0)],
        LockState::ManualLocked,
    );

    let result = optimize(&place, &network, &quick_search(), None).unwrap();
    assert!(!result.alternatives.is_empty());
    for alternative in &result.alternatives {
        let lines = &alternative.network.lines;
        assert!([metro, bus, drawn]
            .iter()
            .all(|id| lines.iter().any(|l| l.id == *id)));
        assert_eq!(
            lines.iter().find(|l| l.id == metro).unwrap().depot_id,
            Some(yard)
        );
    }

    let mut unaffordable = quick_search();
    unaffordable.econ = EconConfig {
        budget_mode: BudgetMode::RealisticBudget {
            max_capex_m: 1.0,
            max_annual_opex_m: 0.01,
        },
        include_farebox_revenue: false,
        ..Default::default()
    };
    let error = optimize(&place, &network, &unaffordable, None).unwrap_err();
    assert!(
        matches!(error, OptError::NoFeasibleSolution(_)),
        "{error:?}"
    );
}

#[test]
fn proposals_stay_within_the_budget() {
    let mut config = quick_search();
    config.econ.budget_mode = BudgetMode::RealisticBudget {
        max_capex_m: 120.0,
        max_annual_opex_m: 30.0,
    };
    let result = optimize(&city(12_000), &TransitNetwork::default(), &config, None).unwrap();
    assert!(result
        .alternatives
        .iter()
        .any(|a| !a.network.lines.is_empty()));
    for alternative in &result.alternatives {
        assert!(alternative.within_budget && alternative.economics.capex_total_m <= 120.01);
    }
}

#[test]
fn full_simulations_confirm_the_search() {
    let (world, demand) = city(12_000);
    let sim_config = SimConfig {
        equilibrium_iters: 3,
        ..Default::default()
    };
    let network = TransitNetwork::default();
    let problem = Problem {
        world: &world,
        demand: &demand,
        network: &network,
        sim_config: &sim_config,
        road_times: None,
    };
    let config = quick_search();
    let mut result = optimize_transit_network(&problem, &config, None, None, None).unwrap();
    let simulations = result.alternatives.len() + 1;
    let finished = AtomicUsize::new(0);
    let done = |_, total| {
        assert_eq!(total, simulations);
        finished.fetch_add(1, Ordering::Relaxed);
    };
    simulate_alternatives(&problem, &config.econ, &mut result, None, None, done).unwrap();
    assert_eq!(finished.into_inner(), simulations);

    let without_transit = run_meso_simulation(&world, &demand, &sim_config, None, None).unwrap();
    let mut again = result.clone();
    let done = |_, total| assert_eq!(total, simulations - 1);
    simulate_alternatives(
        &problem,
        &config.econ,
        &mut again,
        Some(&without_transit),
        None,
        done,
    )
    .unwrap();
    let vkt_changes = |result: &OptimizationResult| -> Vec<f64> {
        let simulated = result
            .alternatives
            .iter()
            .map(|a| a.simulated.as_ref().unwrap());
        simulated.map(|s| s.car_vkt_change_km).collect()
    };
    assert_eq!(vkt_changes(&again), vkt_changes(&result));

    for alternative in &result.alternatives {
        let simulated = alternative.simulated.as_ref().unwrap();
        let estimate = alternative.fast_metrics.transit_share_pct;
        let error = (simulated.transit_share_pct - estimate).abs();
        assert!(
            error < 1.5,
            "{} {estimate} {}",
            alternative.label,
            simulated.transit_share_pct
        );
    }
}

#[test]
fn an_episode_rewards_the_final_network_and_nothing_else() {
    let (world, demand) = city(10_000);
    let config = OptimizerConfig {
        allowed_modes: vec![TransitMode::Bus, TransitMode::Brt, TransitMode::Tram],
        ..quick_search()
    };
    let network = TransitNetwork::default();
    let sim = SimConfig::default();
    let mut env = TransitDesignEnv::new(world, &demand, &network, &sim, None, &config, 8).unwrap();
    let start = env.reset();
    assert_eq!(
        (start.obs.len(), start.action_mask.len()),
        (RL_OBS_DIM, RL_ACTION_DIM)
    );
    // A metro is not allowed here.
    assert!((0..RL_TOP_CORRIDORS).all(|c| !start.action_mask[1 + c * 4 + 3]));

    const BUS: usize = 1;
    const REMOVE: usize = RL_ACTION_DIM - 1;
    const FINISH: usize = 0;
    let built = env.step(BUS);
    assert!(built.metrics.transit_share_pct > 0.0 && !built.terminated);
    assert_eq!(env.current_network().lines.len(), 1);
    let removed = env.step(REMOVE);
    assert!((built.reward + removed.reward).abs() < 1e-6);
    let end = env.step(FINISH);
    assert!(end.terminated && end.reward.abs() < 1e-9);
    assert!(end.action_mask.iter().all(|possible| !possible));

    let ignored = env.step(BUS);
    assert_eq!(ignored.step_index, end.step_index);
    assert!(env.current_network().lines.is_empty());
}

#[test]
fn a_policy_can_propose_networks_to_the_search() {
    let layer = DenseLayer {
        in_dim: RL_OBS_DIM,
        out_dim: RL_ACTION_DIM,
        weights: vec![0.01; RL_OBS_DIM * RL_ACTION_DIM],
        bias: (0..RL_ACTION_DIM)
            .map(|a| if a == 1 || a == 5 { 1.5 } else { 0.0 })
            .collect(),
        activation: Activation::Linear,
    };
    let policy = MlpPolicy {
        name: "test".into(),
        format: "json".into(),
        layers: vec![layer],
    };
    let city = city(8_000);
    let network = TransitNetwork::default();
    let alone = optimize(&city, &network, &quick_search(), None).unwrap();
    let guided = optimize(&city, &network, &quick_search(), Some(&policy)).unwrap();
    assert!(guided.evaluated_candidates > alone.evaluated_candidates);
    assert!(!guided.alternatives.is_empty());
}

#[test]
fn only_unused_depots_of_earlier_proposals_are_dropped() {
    let city = build_grid_city(6, 350.0);
    let mut net = TransitNetwork::default();
    let xy = city.graph.node_xy[0];
    let mut depot = |name: &str, existing: bool, proposed: bool| {
        let id = net.add_depot_raw(&city, name.into(), TransitMode::Bus, xy, 20, existing);
        net.depots.last_mut().unwrap().is_optimizer_generated = proposed;
        id
    };
    let unused = depot("Bus depot 1", false, true);
    let used = depot("Bus depot 2", false, true);
    let drawn = depot("Bus depot 3", false, false);
    let existing = depot("Bus depot 4", true, true);
    let ends = [city.graph.node_xy[0], city.graph.node_xy[4]].map(|p| (p.x, p.y));
    add_line(
        &mut net,
        &city,
        "B",
        TransitMode::Bus,
        ends,
        LockState::ManualLocked,
    );
    net.lines[0].depot_id = Some(used);

    let kept: Vec<_> = retained_network(&net).depots.iter().map(|d| d.id).collect();
    assert!(!kept.contains(&unused));
    assert_eq!(kept, [used, drawn, existing]);
}

/// A network with one line that costs `npv_m` and saves travellers `benefit_usd` a day.
fn candidate(npv_m: f64, benefit_usd: f64, transit_share: f32) -> Candidate {
    let economics = EconomicsSummary {
        horizon_years: 25,
        discount_rate: 0.04,
        npv_net_cost_m: npv_m,
        capex_total_m: 0.8 * npv_m.max(1.0),
        within_budget: true,
        ..Default::default()
    };
    let metrics = FastEvalMetrics {
        total_trips: 450_000.0,
        transit_share_pct: transit_share,
        daily_welfare_gain_usd: benefit_usd,
        p90_logsum_cost_min: 60.0,
        ..Default::default()
    };
    let baseline = FastEvalMetrics {
        total_trips: 450_000.0,
        avg_travel_time_min: 18.0,
        p90_logsum_cost_min: 60.0,
        car_vkt_km: 800_000.0,
        ..Default::default()
    };
    let city = build_grid_city(4, 500.0);
    let mut network = TransitNetwork::default();
    let ends = [(-500.0, 0.0), (500.0, 0.0)];
    add_line(
        &mut network,
        &city,
        "B1",
        TransitMode::Bus,
        ends,
        LockState::Proposed,
    );
    Candidate {
        genome: vec![LineSpec::new(0, TransitMode::Bus)],
        network,
        gains: Gains::of(&metrics, &economics, &baseline, 0.5),
        metrics,
        economics,
        validation: ValidationReport::default(),
        unmet_by_zone: Vec::new(),
        unmet_pairs: Vec::new(),
    }
}

#[test]
fn an_expensive_network_that_hardly_helps_more_is_left_out() {
    let weights = ObjectiveWeights::default();
    let cheap = candidate(300.0, 232_000.0, 15.0);
    let better = candidate(500.0, 297_000.0, 18.0);
    let bloated = candidate(4_000.0, 300_000.0, 18.2);
    let chosen = select_alternatives(vec![bloated, better, cheap], &weights, 4);
    let costs: Vec<f64> = chosen.iter().map(|a| a.economics.npv_net_cost_m).collect();
    assert_eq!(costs, [300.0, 500.0]);
}

#[test]
fn a_tiny_network_does_not_hide_the_larger_steps_after_it() {
    let weights = ObjectiveWeights::default();
    let ladder = vec![
        candidate(10.0, 12_000.0, 1.0),
        candidate(300.0, 120_000.0, 9.0),
        candidate(700.0, 290_000.0, 18.0),
    ];
    let chosen = select_alternatives(ladder, &weights, 4);
    assert_eq!(chosen.len(), 3);
    assert!(
        chosen[2].label.starts_with("Search pick"),
        "{}",
        chosen[2].label
    );
}

#[test]
fn a_network_that_another_one_beats_in_every_respect_is_left_out() {
    let weights = ObjectiveWeights::default();
    let good = candidate(300.0, 200_000.0, 12.0);
    let worse = candidate(320.0, 150_000.0, 11.0);
    let chosen = select_alternatives(vec![good, worse], &weights, 4);
    assert_eq!(chosen.len(), 1);
}
