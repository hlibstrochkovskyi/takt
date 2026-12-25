use super::*;
use core_types::synthetic::build_grid_city;
use core_types::{AccessMask, EdgeId, MetersXY, NodeId};
use demand_gen::{generate_demand, DemandConfig};
use transit_model::{LockState, TransitMode};

fn demand(city: &CityWorld, population: u32) -> DemandModel {
    let config = DemandConfig {
        population,
        agent_scale: 4,
        seed: 77,
        ..Default::default()
    };
    generate_demand(city, &config).unwrap()
}

fn line(city: &CityWorld, mode: TransitMode, points: &[MetersXY]) -> TransitNetwork {
    let mut net = TransitNetwork::default();
    let state = LockState::Proposed;
    net.add_line_from_waypoints(city, "L1".into(), mode, points, false, false, state, None)
        .unwrap();
    net
}

fn metro(city: &CityWorld) -> TransitNetwork {
    let points = [-1400.0, 0.0, 1400.0].map(|x| MetersXY::new(x, 0.0));
    line(city, TransitMode::Metro, &points)
}

fn free_flow(city: &CityWorld) -> Vec<f32> {
    (0..city.graph.num_edges())
        .map(|e| city.graph.free_flow_time_s(EdgeId::new(e as u32)))
        .collect()
}

#[test]
fn no_transit_means_no_change_and_a_metro_line_helps() {
    let city = build_grid_city(8, 450.0);
    let demand = demand(&city, 8_000);
    // With a flat logit the composite cost becomes negative, the gain must not.
    for theta in [SimConfig::default().mnl_theta_per_min, 0.025] {
        let config = SimConfig {
            mnl_theta_per_min: theta,
            ..Default::default()
        };
        let ctx = FastEvalContext::build(&city, &demand, config, None);
        for evaluate in [
            FastEvalContext::evaluate,
            FastEvalContext::evaluate_surrogate,
        ] {
            let none = evaluate(&ctx, &city, &TransitNetwork::default());
            assert_eq!(none.transit_share_pct, 0.0);
            assert!(
                none.car_vkt_saved_km.abs() < 1e-3,
                "{}",
                none.car_vkt_saved_km
            );
            assert!(
                none.welfare_gain_min.abs() < 1e-3,
                "{}",
                none.welfare_gain_min
            );
            assert!(none.daily_welfare_gain_usd.abs() < 1e-2);

            let some = evaluate(&ctx, &city, &metro(&city));
            assert!(some.transit_share_pct > 0.0);
            assert!(some.car_vkt_km < none.car_vkt_km);
            assert!(some.avg_travel_time_min > 1.0);
            assert!(some.welfare_gain_min > 0.02, "{}", some.welfare_gain_min);
            assert!(some.daily_welfare_gain_usd > 0.0);
        }
    }
}

#[test]
fn a_bus_stub_changes_almost_nothing_on_congested_roads() {
    let city = build_grid_city(8, 350.0);
    let demand = demand(&city, 6_000);
    let mut measured = vec![free_flow(&city); NUM_ROUTING_PERIODS];
    measured[1].iter_mut().for_each(|t| *t *= 2.5);
    let ctx = FastEvalContext::build(&city, &demand, SimConfig::default(), Some(&measured));
    let before = ctx.evaluate(&city, &TransitNetwork::default());
    let stub = line(&city, TransitMode::Bus, &city.graph.node_xy[0..2]);
    let after = ctx.evaluate(&city, &stub);
    let change = after.avg_travel_time_min / before.avg_travel_time_min - 1.0;
    assert!(change.abs() < 0.03, "{change}");
}

#[test]
fn estimated_road_times_are_bounded_by_free_flow() {
    let city = build_grid_city(4, 250.0);
    let ctx = FastEvalContext::build(&city, &demand(&city, 500), SimConfig::default(), None);
    for (e, free_s) in free_flow(&city).into_iter().enumerate() {
        if city.graph.edge_access[e].contains(AccessMask::CAR) {
            for period in &ctx.baseline_period_tt {
                assert!((0.99 * free_s..1.6 * free_s).contains(&period[e]));
            }
        }
    }
}

#[test]
fn connecting_places_that_nobody_could_reach_is_a_gain() {
    let mut city = build_grid_city(6, 500.0);
    let g = &mut city.graph;
    for e in 0..g.num_edges() {
        let x = |node: NodeId| g.node_xy[node.as_usize()].x;
        if (x(g.edge_sources[e]) < 0.0) != (x(g.edge_targets[e]) < 0.0) {
            g.edge_access[e] = AccessMask::empty();
        }
    }
    let by_x = |a: &usize, b: &usize| g.node_xy[*a].x.total_cmp(&g.node_xy[*b].x);
    let west = (0..g.num_nodes()).min_by(by_x).unwrap();
    let east = (0..g.num_nodes()).max_by(by_x).unwrap();
    let mut demand = demand(&city, 2_000);
    let trips = &mut demand.trips;
    for i in 0..trips.len() {
        // Everybody commutes across the severed river.
        let (from, to) = if i % 2 == 0 {
            (west, east)
        } else {
            (east, west)
        };
        trips.agent_id[i] = core_types::AgentId::new(i as u32 / 2);
        trips.origin_node[i] = NodeId::new(from as u32);
        trips.dest_node[i] = NodeId::new(to as u32);
    }
    let ctx = FastEvalContext::build(&city, &demand, SimConfig::default(), None);
    let ends = [west, east].map(|n| city.graph.node_xy[n]);
    let m = ctx.evaluate(&city, &line(&city, TransitMode::Metro, &ends));
    assert!(m.welfare_gain_min > 10.0, "{}", m.welfare_gain_min);
    assert!(m.daily_welfare_gain_usd > 0.0);
}
