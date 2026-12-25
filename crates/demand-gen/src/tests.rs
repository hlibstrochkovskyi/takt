use super::*;
use core_types::synthetic::build_grid_city;
use core_types::{AccessMask, BuildingUse, CityWorld, NodeId};

fn config(population: u32) -> DemandConfig {
    DemandConfig {
        population,
        agent_scale: 1,
        ..Default::default()
    }
}

fn demand(city: &CityWorld, config: &DemandConfig) -> DemandModel {
    generate_demand(city, config).unwrap()
}

#[test]
fn the_same_seed_gives_the_same_trips() {
    let city = build_grid_city(8, 250.0);
    let (a, b) = (
        demand(&city, &config(12_000)),
        demand(&city, &config(12_000)),
    );
    assert_eq!(a.trips.origin_node, b.trips.origin_node);
    assert_eq!(a.trips.dest_node, b.trips.dest_node);
    assert_eq!(a.trips.departure_s, b.trips.departure_s);
    let lines = &a.patterns.top_desire_lines;
    assert!(!lines.is_empty());
    assert!(lines
        .windows(2)
        .all(|w| w[0].daily_trips >= w[1].daily_trips));
}

#[test]
fn residents_make_about_three_trips_and_every_day_ends_at_home() {
    let city = build_grid_city(8, 250.0);
    let config = DemandConfig {
        external_commuter_share: 0.0,
        ..config(20_000)
    };
    let model = demand(&city, &config);
    let trips = &model.trips;
    let per_person = trips.len() as f64 / 20_000.0;
    assert!((2.6..3.3).contains(&per_person), "{per_person}");
    let residents: u32 = model.patterns.zones.iter().map(|z| z.residents).sum();
    assert_eq!(residents, 20_000);

    let same_agent = |i: usize, j: usize| trips.agent_id.get(i) == trips.agent_id.get(j);
    let mut home = trips.origin_node[0];
    for i in 0..trips.len() {
        assert!(trips.departure_s[i] < 23 * 3600);
        if same_agent(i, i + 1) {
            assert_eq!(trips.dest_node[i], trips.origin_node[i + 1]);
            assert!(trips.departure_s[i] < trips.departure_s[i + 1]);
        } else {
            assert_eq!(trips.dest_node[i], home);
            home = trips.origin_node.get(i + 1).copied().unwrap_or(home);
        }
    }
}

#[test]
fn departures_have_peaks_but_no_pulses() {
    let model = demand(&build_grid_city(8, 250.0), &config(60_000));
    let mut per_minute = vec![0u32; 24 * 60];
    for &s in &model.trips.departure_s {
        per_minute[s as usize / 60] += 1;
    }
    let hour = |h: usize| per_minute[h * 60..(h + 1) * 60].iter().sum::<u32>();
    assert!(hour(7) > 2 * hour(10) && hour(17) > hour(14));
    for m in 30..per_minute.len() - 30 {
        let around = per_minute[m - 30..m + 30].iter().sum::<u32>() as f32 / 60.0;
        assert!((per_minute[m] as f32) < 2.0 * around + 30.0, "minute {m}");
    }
}

#[test]
fn population_follows_the_residential_floor_area() {
    let mut city = build_grid_city(8, 250.0);
    for b in &mut city.buildings {
        b.use_type = BuildingUse::Residential;
        b.levels = 4.0;
        b.footprint_area_m2 = 80.0 * 25.0;
    }
    let expected = 100.0 * city.buildings.len() as f64;
    let estimate = estimate_realistic_population(&city) as f64;
    assert!(
        (estimate - expected).abs() <= 2_500.0,
        "{estimate} for {expected}"
    );

    for b in &mut city.buildings {
        b.use_type = BuildingUse::Outbuilding;
    }
    assert_eq!(estimate_realistic_population(&city), 5_000);
}

#[test]
fn brushes_can_be_applied_in_any_order_and_add_the_given_residents() {
    let city = build_grid_city(8, 250.0);
    let grow = DemandBrush {
        center: city.graph.node_xy[10],
        radius_m: 600.0,
        residents_multiplier: 2.0,
        jobs_multiplier: 1.0,
        added_residents: 0.0,
        added_jobs: 0.0,
    };
    let add = DemandBrush {
        residents_multiplier: 1.0,
        added_residents: 1_000.0,
        ..grow
    };
    let homes = |brushes: &[DemandBrush]| {
        let weights = compute_node_weights_for_population(&city, brushes, 10_000).unwrap();
        weights.home_weight
    };
    let total = |brushes: &[DemandBrush]| homes(brushes).iter().sum::<f64>();
    for (a, b) in homes(&[grow, add]).iter().zip(homes(&[add, grow])) {
        assert!((a - b).abs() < 1e-6 * a.max(1.0));
    }
    assert!((total(&[add]) / total(&[]) - 1.1).abs() < 1e-6);
}

#[test]
fn commuters_from_outside_only_use_connected_gateways() {
    let mut city = build_grid_city(8, 250.0);
    let isolated: NodeId = city.gateways[0].node;
    city.gateways[0].inflow_weight = 1e7;
    for e in 0..city.graph.num_edges() {
        if city.graph.edge_sources[e] == isolated || city.graph.edge_targets[e] == isolated {
            city.graph.edge_access[e] = AccessMask::WALK;
        }
    }
    let config = DemandConfig {
        external_commuter_share: 0.2,
        ..config(5_000)
    };
    let trips = demand(&city, &config).trips;
    let external: Vec<usize> = (0..trips.len())
        .filter(|&i| {
            matches!(
                trips.kind[i],
                TripKind::ExternalInbound | TripKind::ExternalOutbound
            )
        })
        .collect();
    assert_eq!(external.len(), 2 * 1_000);
    assert!(external
        .iter()
        .all(|&i| trips.origin_node[i] != isolated && trips.dest_node[i] != isolated));
}
