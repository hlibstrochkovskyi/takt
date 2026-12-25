use super::optimizer::{Job, JobResult, RunOptimizerRequest};
use super::simulation::{demand_config, RunSimRequest};
use crate::binary::encode_roads_binary;
use core_types::synthetic::build_grid_city;
use core_types::MetersXY;
use demand_gen::{generate_demand, DemandBrush};
use serde_json::json;
use sim_engine::{
    encode_edge_loads_binary, encode_trajectories_binary, run_meso_simulation_with_transit,
    SimConfig,
};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use transit_model::{LockState, TransitMode, TransitNetwork};
use transit_opt::{OptimizerConfig, OptimizerProgress};

fn u32_at(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

/// The same fields as in `src/ipc/client.ts`.
#[test]
fn requests_of_the_window_are_understood() {
    let world = build_grid_city(4, 300.0);
    let cordon = json!({
        "cordon_enabled": true, "cordon_lon": null, "cordon_lat": null,
        "cordon_radius_m": 900, "cordon_toll_usd": 8,
    });
    let mut simulation = json!({
        "population": 20_000, "external_commuter_share": 0.14, "equilibrium_iters": 5,
        "point_queues": true, "seed": 42, "max_visual_trips": 24_000, "transit_fare_usd": 1.75,
    });
    let mut search = json!({
        "population": 20_000, "external_commuter_share": 0.14, "equilibrium_iters": 5,
        "point_queues": true, "seed": 42, "verify": true, "use_rl_policy": false,
        "econ": {
            "realistic_budget": true, "max_capex_m": 900, "max_annual_opex_m": 60,
            "horizon_years": 25, "discount_rate": 0.04, "fare_per_boarding_usd": 1.75,
            "include_farebox_revenue": true,
        },
        "weights": {
            "travel_time": 0.3, "transit_share": 0.25, "npv_cost": 0.2, "equity_p90": 0.15,
            "co2_reduction": 0.1,
        },
        "allowed_modes": ["Bus", "Brt", "Tram", "Metro"], "max_new_lines": 6,
        "max_iterations": 48, "pareto_count": 4,
    });
    for request in [&mut simulation, &mut search] {
        request
            .as_object_mut()
            .unwrap()
            .extend(cordon.as_object().unwrap().clone());
    }
    let simulation: RunSimRequest = serde_json::from_value(simulation).unwrap();
    let search: RunOptimizerRequest = serde_json::from_value(search).unwrap();

    // The optimizer can only use the simulated day if both requests mean the same settings.
    let simulated = simulation.sim_config(&world);
    let searched = search.sim_config(&world);
    assert_eq!(simulated.cordon_center, Some(MetersXY::new(0.0, 0.0)));
    assert_eq!(
        (simulated.cordon_radius_m, simulated.cordon_toll_usd),
        (900.0, 8.0)
    );
    assert_eq!(
        SimConfig {
            max_visual_trips: 0,
            ..simulated
        },
        searched
    );
}

#[test]
fn housing_on_the_map_adds_residents() {
    let housing = DemandBrush {
        center: MetersXY::new(0.0, 0.0),
        radius_m: 400.0,
        residents_multiplier: 1.0,
        jobs_multiplier: 1.0,
        added_residents: 4_000.0,
        added_jobs: 0.0,
    };
    assert_eq!(
        demand_config(20_000, 0.14, 42, vec![housing]).population,
        24_000
    );
}

#[test]
fn the_map_gets_streets_loads_and_vehicles() {
    let world = build_grid_city(8, 300.0);
    let demand = generate_demand(&world, &demand_config(8_000, 0.14, 42, Vec::new())).unwrap();
    let mut network = TransitNetwork::default();
    let ends = [world.graph.node_xy[0], world.graph.node_xy[7]];
    let (mode, lock) = (TransitMode::Tram, LockState::Proposed);
    network
        .add_line_from_waypoints(&world, "T1".into(), mode, &ends, true, true, lock, None)
        .unwrap();
    let config = SimConfig {
        equilibrium_iters: 2,
        max_visual_trips: 500,
        ..Default::default()
    };
    let sim =
        run_meso_simulation_with_transit(&world, &demand, Some(&network), &config, None, None)
            .unwrap();

    let roads = encode_roads_binary(&world);
    let loads = encode_edge_loads_binary(&world, &sim);
    assert_eq!((&roads[..4], &loads[..4]), (&b"URDS"[..], &b"URTL"[..]));
    assert_eq!(
        u32_at(&roads, 8),
        u32_at(&loads, 8),
        "both must list the same streets"
    );

    let trips = encode_trajectories_binary(&world, &sim);
    assert_eq!((&trips[..4], u32_at(&trips, 4)), (&b"URTR"[..], 2));
    let count = u32_at(&trips, 8) as usize;
    let modes = &trips[u32_at(&trips, 28) as usize..][..count];
    assert!(modes.contains(&2), "no transit vehicles");
    let car = modes.iter().position(|&mode| mode == 0).expect("no cars");
    let trip = u32_at(&trips, u32_at(&trips, 32) as usize + 4 * car) as usize;
    assert_eq!(sim.xray.trip_mode[trip], 0);
}

#[test]
fn proposals_are_simulated_and_the_day_without_transit_only_once() {
    let world = Arc::new(build_grid_city(8, 500.0));
    let events = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&events);
    let job = |known: Option<&JobResult>| {
        let seen = Arc::clone(&seen);
        Job {
            world: Arc::clone(&world),
            network: TransitNetwork::default(),
            demand_config: demand_config(12_000, 0.14, 77, Vec::new()),
            known_demand: known.map(|known| Arc::clone(&known.demand)),
            sim_config: SimConfig {
                equilibrium_iters: 2,
                max_visual_trips: 0,
                ..Default::default()
            },
            reference: known.and_then(|known| known.reference.clone()),
            search: OptimizerConfig {
                max_new_lines: 2,
                max_iterations: 8,
                pareto_count: 2,
                ..Default::default()
            },
            policy: None,
            verify: true,
            cancel: Arc::new(AtomicBool::new(false)),
            progress: Arc::new(move |event: OptimizerProgress| seen.lock().unwrap().push(event)),
        }
    };

    let first = job(None).run().unwrap();
    assert!(!first.found.alternatives.is_empty());
    assert!(first
        .found
        .alternatives
        .iter()
        .all(|a| a.simulated.is_some()));
    let shown = std::mem::take(&mut *events.lock().unwrap());
    assert!(shown
        .iter()
        .any(|event| event.message.contains("without transit")));
    assert!(shown
        .iter()
        .any(|event| event.preview_lines.as_ref().is_some_and(|l| !l.is_empty())));
    assert!(shown
        .iter()
        .all(|event| (0.0..=1.0).contains(&event.fraction)));
    assert_eq!(shown.last().unwrap().fraction, 1.0);

    let second = job(Some(&first)).run().unwrap();
    let shown = std::mem::take(&mut *events.lock().unwrap());
    assert!(!shown
        .iter()
        .any(|event| event.message.contains("without transit")));
    let shares = |result: &JobResult| -> Vec<f32> {
        let simulated = result
            .found
            .alternatives
            .iter()
            .map(|a| a.simulated.as_ref().unwrap());
        simulated
            .map(|simulated| simulated.transit_share_pct)
            .collect()
    };
    assert_eq!(shares(&first), shares(&second));
}

#[test]
fn a_cancelled_search_stops() {
    let job = Job {
        world: Arc::new(build_grid_city(6, 400.0)),
        network: TransitNetwork::default(),
        demand_config: demand_config(8_000, 0.14, 1, Vec::new()),
        known_demand: None,
        sim_config: SimConfig::default(),
        reference: None,
        search: OptimizerConfig::default(),
        policy: None,
        verify: true,
        cancel: Arc::new(AtomicBool::new(true)),
        progress: Arc::new(|_| {}),
    };
    let error = job.run().err().expect("the run should be cancelled");
    assert!(error.contains("cancelled"), "{error}");
}
