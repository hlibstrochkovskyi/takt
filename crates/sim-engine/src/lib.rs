pub mod binary_export;
pub mod common;
pub mod error;
pub mod meso;
pub mod routing;

pub use binary_export::{
    encode_edge_loads_binary, encode_trajectories_binary, LOADS_BIN_MAGIC, LOADS_BIN_VERSION,
    TRIPS_BIN_MAGIC, TRIPS_BIN_VERSION,
};
pub use common::{
    bpr_travel_time_s, car_generalized_cost_min, mnl_walk_probability, routing_period,
    walk_generalized_cost_min, SimConfig, SimMetrics, TravelMode, BIN_SECONDS, NUM_ROUTING_PERIODS,
    NUM_TIME_BINS, SECONDS_PER_DAY,
};
pub use error::SimError;
pub use meso::{run_meso_simulation, SimOutput, SimProgress};
pub use routing::{CarAltRouter, SearchScratch, WalkRouter};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::routing::period_router::full_forward_dijkstra;
    use core_types::synthetic::build_grid_city;
    use core_types::{EdgeId, NodeId};
    use demand_gen::{generate_demand, DemandConfig, SplitMix64};

    #[test]
    fn bidirectional_alt_matches_dijkstra_on_freeflow_and_congested_weights() {
        let city = build_grid_city(8, 220.0);
        let g = &city.graph;
        let ff: Vec<f32> = (0..g.num_edges())
            .map(|e| g.free_flow_time_s(EdgeId::new(e as u32)).max(0.5))
            .collect();
        let router = CarAltRouter::build(g, &ff);

        // Congested weights: strictly >= free-flow (varying 1.0x .. 5.0x)
        let mut rng = SplitMix64::new(999);
        let congested: Vec<f32> = ff
            .iter()
            .map(|&t| t * (1.0 + 4.0 * rng.next_f32()))
            .collect();

        let mut scratch = SearchScratch::new(g.num_nodes());
        let n = g.num_nodes();

        for i in 0..40u64 {
            let s = (rng.next_u64() as usize) % n;
            let t = (rng.next_u64() as usize) % n;
            let weights = if i % 2 == 0 { &ff } else { &congested };

            let dijk = full_forward_dijkstra(g, weights, s);
            let alt = router.route(
                g,
                weights,
                NodeId::new(s as u32),
                NodeId::new(t as u32),
                &mut scratch,
            );

            if dijk[t].is_finite() {
                let (cost, path) = alt.expect("ALT must find reachable path");
                assert!(
                    (cost - dijk[t]).abs() < 1e-2,
                    "ALT cost {cost} != Dijkstra {} for {s}->{t}",
                    dijk[t]
                );
                let path_sum: f32 = path.iter().map(|e| weights[e.as_usize()]).sum();
                assert!((path_sum - cost).abs() < 1e-2);
            } else {
                assert!(alt.is_none());
            }
        }
    }

    #[test]
    fn meso_simulation_is_deterministic_conserves_mass_and_exports_binaries() {
        let city = build_grid_city(7, 250.0);
        let demand_cfg = DemandConfig {
            population: 8_000,
            agent_scale: 1,
            external_commuter_share: 0.12,
            max_desire_lines: 40,
            seed: 77,
            brushes: Vec::new(),
        };
        let demand = generate_demand(&city, &demand_cfg).unwrap();

        let sim_cfg = SimConfig {
            equilibrium_iters: 4,
            stuck_time_s: 20,
            max_visual_trips: 500,
            seed: 77,
            ..Default::default()
        };

        let out1 = run_meso_simulation(&city, &demand, &sim_cfg, None, None).unwrap();
        let out2 = run_meso_simulation(&city, &demand, &sim_cfg, None, None).unwrap();

        // Bit-for-bit determinism across runs
        assert_eq!(out1.metrics.car_trips, out2.metrics.car_trips);
        assert_eq!(out1.metrics.walk_trips, out2.metrics.walk_trips);
        assert_eq!(out1.metrics.completed_car_trips, out2.metrics.completed_car_trips);
        assert_eq!(out1.metrics.gridlock_releases, out2.metrics.gridlock_releases);
        assert_eq!(out1.edge_congestion_x1000, out2.edge_congestion_x1000);

        // Sanity checks on realized metrics
        assert!(out1.metrics.completed_car_trips > 0);
        assert!(out1.metrics.walk_trips > 0);
        assert!(out1.metrics.avg_travel_time_min > 0.5 && out1.metrics.avg_travel_time_min < 120.0);
        assert!(out1.metrics.avg_car_speed_kmh > 5.0 && out1.metrics.avg_car_speed_kmh < 90.0);
        assert_eq!(out1.metrics.iteration_deltas.len(), 4);

        // Binary exports valid & 4-byte aligned
        let loads = encode_edge_loads_binary(&city, &out1);
        assert_eq!(&loads[0..4], &LOADS_BIN_MAGIC);
        assert_eq!(loads.len() % 4, 0);

        let trips_bin = encode_trajectories_binary(&city, &out1);
        assert_eq!(&trips_bin[0..4], &TRIPS_BIN_MAGIC);
        assert_eq!(trips_bin.len() % 4, 0);
        assert!(!out1.sampled_trajectories.is_empty());
    }

    #[test]
    fn lone_car_has_zero_fake_headway_delay_at_high_agent_scale() {
        use crate::meso::road_queues::{run_spatial_fifo_queues, RoutedCarBatch};
        let city = build_grid_city(4, 150.0);
        let g = &city.graph;
        let ff: Vec<f32> = (0..g.num_edges())
            .map(|e| g.free_flow_time_s(EdgeId::new(e as u32)).max(0.5))
            .collect();
        let router = CarAltRouter::build(g, &ff);
        let mut scratch = SearchScratch::new(g.num_nodes());
        let (_, path) = router
            .route(g, &ff, NodeId::new(0), NodeId::new(15), &mut scratch)
            .unwrap();
        let expected_ticks: u32 = path
            .iter()
            .map(|e| (ff[e.as_usize()].round() as u32).max(1))
            .sum();

        let dep = 28_800u32;
        let batch = RoutedCarBatch {
            trip_indices: vec![0],
            departure_s: vec![dep],
            path_offsets: vec![0, path.len() as u32],
            path_edges: path,
            record_visual: vec![false],
        };
        let res = run_spatial_fifo_queues(g, &ff, &batch, 4, 25, false).unwrap();
        assert_eq!(res.completed_count, 1);
        let actual_ticks = res.arrival_s[0] - dep;
        assert_eq!(
            actual_ticks, expected_ticks,
            "lone car must exit at exact free-flow ticks without fake headway delay"
        );
    }
}
