use super::routes::station_overlap;
use super::*;
use core_types::synthetic::build_grid_city;
use demand_gen::{generate_demand, DemandConfig, DemandModel};
use sim_engine::{FastEvalContext, SampleSize, SimConfig};
use transit_model::TransitNetwork;

fn demand(city: &CityWorld) -> DemandModel {
    let config = DemandConfig {
        population: 8_000,
        agent_scale: 4,
        seed: 11,
        ..Default::default()
    };
    generate_demand(city, &config).unwrap()
}

fn points(xy: &[(f32, f32)]) -> Vec<MetersXY> {
    xy.iter().map(|&(x, y)| MetersXY::new(x, y)).collect()
}

#[test]
fn corridors_are_long_enough_and_start_with_the_trunks() {
    let city = build_grid_city(10, 450.0);
    let demand = demand(&city);
    let (corridors, hubs) = discover_corridors(&city, &demand, None, 24);
    assert!(!hubs.is_empty() && corridors.len() > 6);
    let first_other = corridors
        .iter()
        .position(|c| c.role != CorridorRole::Trunk)
        .unwrap();
    assert!(corridors[first_other..]
        .iter()
        .all(|c| c.role != CorridorRole::Trunk));
    for (i, c) in corridors.iter().enumerate() {
        assert!(c.length_m >= 350.0, "{}", c.label);
        let twin = corridors[..i]
            .iter()
            .any(|other| other.connects(c.start(), c.end(), 200.0));
        assert!(!twin, "{}", c.label);
    }
}

#[test]
fn a_street_used_in_both_directions_is_a_duplicate() {
    let city = build_grid_city(10, 350.0);
    let corridor = |x: f32| {
        let ends = points(&[(-x, 0.0), (x, 0.0)]);
        CandidateCorridor::new(&city, CorridorRole::Trunk, "C".into(), ends)
    };
    let corridors = [corridor(1200.0), corridor(-1200.0)];
    let bus = TransitMode::Bus;
    let routes = CorridorRoutes::build(&city, &demand(&city), &corridors, &[bus]);
    assert!(routes.overlap((0, bus), (1, bus)) > 0.9);
}

#[test]
fn metros_may_cross_but_not_run_side_by_side() {
    let line = |x: f32| -> Vec<MetersXY> {
        (-2..=2)
            .map(|k| MetersXY::new(x, k as f32 * 900.0))
            .collect()
    };
    let across = points(&[(-1800.0, 0.0), (-900.0, 0.0), (0.0, 0.0), (900.0, 0.0)]);
    assert_eq!(station_overlap(&line(0.0), &across), 0.0);
    assert!(station_overlap(&line(0.0), &line(250.0)) > 0.9);

    // Two stations near one of the other line are still a single interchange, in both orders.
    let a = points(&[(-500.0, 0.0), (500.0, 0.0), (1500.0, 0.0)]);
    let b = points(&[(0.0, 0.0), (0.0, 1000.0), (0.0, 2000.0)]);
    assert_eq!(station_overlap(&a, &b), 0.0);
    assert_eq!(station_overlap(&b, &a), 0.0);
}

#[test]
fn remaining_car_trips_suggest_new_corridors() {
    let city = build_grid_city(10, 450.0);
    let demand = demand(&city);
    let (corridors, hubs) = discover_corridors(&city, &demand, None, 12);
    let evaluator = FastEvalContext::build(&city, &demand, SimConfig::default(), None);
    let nothing = TransitNetwork::default();
    let pairs = evaluator
        .evaluate_in_detail(&city, &nothing, SampleSize::Full)
        .unmet_pairs;
    assert!(!pairs.is_empty());
    let found = corridors_for_unmet_trips(&city, &demand, &corridors, &hubs, &pairs, 6);
    for (i, c) in found.iter().enumerate() {
        let mut others = corridors.iter().chain(&found[..i]);
        assert!(!others.any(|other| other.connects(c.start(), c.end(), 750.0)));
    }
}

#[test]
fn empty_ends_of_a_line_are_cut_off() {
    let city = build_grid_city(10, 450.0);
    let ends = points(&[(-1900.0, 0.0), (1900.0, 0.0)]);
    let corridor = CandidateCorridor::new(&city, CorridorRole::Trunk, "C".into(), ends);
    let bus = TransitMode::Bus;
    let corridors = [corridor.clone()];
    let routes = CorridorRoutes::build(&city, &demand(&city), &corridors, &[bus]);
    let stops = routes.get(0, bus).unwrap().stop_xy.len();
    let mut riders = vec![100.0; stops - 1];
    assert!(routes
        .busy_part(&city, &corridor, 0, bus, &riders)
        .is_none());
    riders[0] = 2.0;
    riders[stops - 2] = 1.0;
    let short = routes.busy_part(&city, &corridor, 0, bus, &riders).unwrap();
    assert!(short.length_m < corridor.length_m - 500.0);
}
