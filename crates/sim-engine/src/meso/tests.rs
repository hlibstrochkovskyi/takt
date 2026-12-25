use super::*;
use crate::common::{SimConfig, SECONDS_PER_DAY};
use crate::{
    compute_isochrone, encode_edge_loads_binary, encode_trajectories_binary, IsochroneMode,
    LOADS_BIN_MAGIC, TRIPS_BIN_MAGIC, TRIPS_BIN_VERSION,
};
use core_types::synthetic::build_grid_city;
use core_types::{AgentId, CityWorld, EdgeFlags, EdgeId, MetersXY, NodeId};
use demand_gen::{generate_demand, DemandConfig, DemandModel, TripKind, TripTable};
use std::collections::BTreeMap;
use transit_model::{LockState, TransitMode, TransitNetwork};

fn demand(city: &CityWorld, population: u32, agent_scale: u16) -> DemandModel {
    let config = DemandConfig {
        population,
        agent_scale,
        external_commuter_share: 0.14,
        seed: 42,
        ..Default::default()
    };
    generate_demand(city, &config).unwrap()
}

fn config(iterations: u32) -> SimConfig {
    SimConfig {
        equilibrium_iters: iterations,
        max_visual_trips: 300,
        ..Default::default()
    }
}

fn run(city: &CityWorld, demand: &DemandModel, config: &SimConfig) -> SimOutput {
    run_meso_simulation(city, demand, config, None, None).unwrap()
}

fn assert_every_trip_is_accounted_for(out: &SimOutput, demand: &DemandModel) {
    let m = &out.metrics;
    let completed = out.xray.completed.iter().filter(|&&done| done).count() as u32;
    assert_eq!(
        completed * demand.trips.agent_scale as u32
            + m.active_at_midnight
            + m.deferred_trips
            + m.unreachable_trips,
        m.total_trips
    );
}

#[test]
fn a_run_is_reproducible_and_accounts_for_every_trip() {
    // More than 1,024 edges, which is where the queue simulation starts to use several threads.
    let city = build_grid_city(20, 120.0);
    assert!(city.graph.num_edges() >= 1024);
    let demand = demand(&city, 12_000, 2);
    let a = run(&city, &demand, &config(2));
    let b = run(&city, &demand, &config(2));

    assert!(a.metrics.car_trips >= 2000);
    assert_every_trip_is_accounted_for(&a, &demand);
    assert_eq!(a.xray.trip_mode, b.xray.trip_mode);
    assert_eq!(a.xray.departure_s, b.xray.departure_s);
    assert_eq!(a.xray.trip_duration_s, b.xray.trip_duration_s);
    assert_eq!(a.edge_congestion_x1000, b.edge_congestion_x1000);
    assert_eq!(a.period_road_tt, b.period_road_tt);
}

#[test]
fn everybody_gets_home_on_an_uncongested_network() {
    let city = build_grid_city(12, 200.0);
    let demand = demand(&city, 15_000, 1);
    for point_queues in [true, false] {
        let config = SimConfig {
            point_queues,
            ..config(3)
        };
        let m = run(&city, &demand, &config).metrics;
        assert_eq!(m.gridlock_releases, 0);
        let late = m.active_at_midnight + m.deferred_trips;
        assert!(
            (late as f32) < 0.002 * m.total_trips as f32,
            "{late} of {} trips unfinished at midnight, point queues: {point_queues}",
            m.total_trips
        );
    }
}

#[test]
fn legs_of_a_traveller_never_overlap() {
    let city = build_grid_city(7, 250.0);
    let demand = demand(&city, 12_000, 1);
    let mut by_agent: BTreeMap<u32, Vec<usize>> = BTreeMap::new();
    for (trip, agent) in demand.trips.agent_id.iter().enumerate() {
        by_agent.entry(agent.0).or_default().push(trip);
    }
    for trips in by_agent.values_mut() {
        trips.sort_by_key(|&t| (demand.trips.departure_s[t], t));
    }

    for point_queues in [true, false] {
        let config = SimConfig {
            point_queues,
            ..config(4)
        };
        let out = run(&city, &demand, &config);
        assert_every_trip_is_accounted_for(&out, &demand);
        let reachable = |t: &&usize| out.xray.trip_mode[**t] != 255;
        for trips in by_agent.values() {
            // Second of the day at which the traveller is free again, `None` if never.
            let mut free_at = Some(0.0);
            for &t in trips.iter().filter(reachable) {
                let departure = out.xray.departure_s[t];
                let Some(free) = free_at else {
                    assert!(
                        departure >= SECONDS_PER_DAY,
                        "trip {t} follows an unfinished leg"
                    );
                    continue;
                };
                assert!(
                    departure >= SECONDS_PER_DAY || departure as f32 + 1.5 >= free,
                    "trip {t} starts at {departure}, the previous one ends at {free}"
                );
                free_at =
                    out.xray.completed[t].then(|| departure as f32 + out.xray.trip_duration_s[t]);
            }
        }
    }
}

#[test]
fn a_cordon_toll_reduces_car_use_and_results_export() {
    let city = build_grid_city(8, 250.0);
    let demand = demand(&city, 8_000, 1);
    let free = run(&city, &demand, &config(3));
    let tolled = SimConfig {
        cordon_center: Some(MetersXY::new(0.0, 0.0)),
        cordon_radius_m: 650.0,
        cordon_toll_usd: 18.0,
        ..config(3)
    };
    let tolled = run(&city, &demand, &tolled);
    assert!(tolled.metrics.car_share_pct < free.metrics.car_share_pct - 3.0);

    let loads = encode_edge_loads_binary(&city, &tolled);
    assert_eq!(loads[0..4], LOADS_BIN_MAGIC);
    assert_eq!(loads.len() % 4, 0);

    assert!(!tolled.sampled_trajectories.is_empty());
    let trips = encode_trajectories_binary(&city, &tolled);
    let word = |at: usize| u32::from_le_bytes(trips[at..at + 4].try_into().unwrap());
    assert_eq!(trips[0..4], TRIPS_BIN_MAGIC);
    assert_eq!(trips.len() % 4, 0);
    assert_eq!(word(4), TRIPS_BIN_VERSION);
    let (count, ids_offset) = (word(8) as usize, word(32) as usize);
    assert!(ids_offset + count * 4 <= trips.len());
}

#[test]
fn transit_attracts_drivers_and_extends_the_reach() {
    let city = build_grid_city(8, 500.0);
    let demand = demand(&city, 10_000, 1);
    let mut net = TransitNetwork::default();
    let mut line = |mode, points: &[(f32, f32)], own_lane| {
        let points: Vec<_> = points.iter().map(|p| MetersXY::new(p.0, p.1)).collect();
        net.add_line_from_waypoints(
            &city,
            format!("{mode:?}"),
            mode,
            &points,
            own_lane,
            own_lane,
            LockState::Proposed,
            None,
        )
        .unwrap();
    };
    let along = [-1500.0, -750.0, 0.0, 750.0, 1500.0];
    line(TransitMode::Metro, &along.map(|x| (x, 0.0)), false);
    line(TransitMode::Tram, &along.map(|y| (0.0, y)), true);

    let before = run(&city, &demand, &config(3));
    let after =
        run_meso_simulation_with_transit(&city, &demand, Some(&net), &config(3), None, None)
            .unwrap();
    assert!(after.metrics.transit_share_pct > 2.0, "{:?}", after.metrics);
    assert!(after.metrics.car_share_pct < before.metrics.car_share_pct);
    assert!(!after.transit_trajectories.is_empty());

    let origin = MetersXY::new(0.0, 0.0);
    let reach = |mode| {
        let road_tt = Some(after.period_road_tt.as_slice());
        compute_isochrone(&city, Some(&net), road_tt, origin, 8 * 3600, mode)
    };
    assert!(reach(IsochroneMode::Transit).pct_buildings_30m > 50.0);
    // Even the closest cell takes the time to walk to the car and to park.
    let nearest = reach(IsochroneMode::Car)
        .hexes
        .iter()
        .map(|h| h.travel_time_min)
        .fold(f32::INFINITY, f32::min);
    assert!(nearest >= 3.9, "{nearest}");
}

#[test]
fn waiting_to_enter_the_network_is_not_part_of_the_link_time() {
    const CARS: usize = 60;
    let mut city = build_grid_city(3, 60.0);
    let g = &mut city.graph;
    g.edge_lanes.fill(1);
    g.edge_max_speed_mps.fill(6.0);
    g.edge_green_ratio.fill(1.0);
    for flags in &mut g.edge_flags {
        flags.remove(EdgeFlags::SIGNALIZED_END);
    }
    let (from, to) = (NodeId::new(0), NodeId::new(1));
    let link = g
        .outgoing_edge_range(from)
        .find(|&e| g.edge_targets[e] == to)
        .unwrap();
    let edge = EdgeId::new(link as u32);
    let free_flow_s = g.free_flow_time_s(edge);
    let headway_s = 1.0 / g.edge_outflow_capacity_vps(edge);

    let demand = DemandModel {
        config: DemandConfig {
            population: CARS as u32,
            agent_scale: 1,
            ..Default::default()
        },
        trips: TripTable {
            agent_id: (0..CARS as u32).map(AgentId::new).collect(),
            origin_node: vec![from; CARS],
            dest_node: vec![to; CARS],
            origin_zone: vec![0; CARS],
            dest_zone: vec![0; CARS],
            departure_s: vec![8 * 3600; CARS],
            kind: vec![TripKind::HomeToWork; CARS],
            agent_scale: 1,
        },
        patterns: Default::default(),
        timings: Vec::new(),
    };
    for iterations in [1, 3] {
        let config = SimConfig {
            max_walk_dist_m: 0.0,
            max_bike_dist_m: 0.0,
            enable_peak_spreading: false,
            ..config(iterations)
        };
        let out = run(&city, &demand, &config);
        assert_eq!(out.metrics.car_trips, CARS as u32);
        let last = out.xray.trip_duration_s.iter().copied().fold(0.0, f32::max);
        assert!(last > free_flow_s + 0.8 * CARS as f32 * headway_s, "{last}");
        // A car on the link waits for at most the cars that fit in front of it.
        let storage = (60.0f32 / 7.5).ceil();
        let measured = out.period_road_tt[1][link];
        assert!(
            measured <= free_flow_s + storage * headway_s + 1.0,
            "{measured} s after {iterations} iterations"
        );
    }
}
