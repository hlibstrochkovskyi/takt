pub mod binary_export;
pub mod calibration;
pub mod common;
pub mod error;
pub mod fast;
pub mod isochrone;
pub mod meso;
pub mod raptor;
pub mod routing;

pub use binary_export::{
    encode_edge_loads_binary, encode_trajectories_binary, LOADS_BIN_MAGIC, LOADS_BIN_VERSION,
    TRIPS_BIN_MAGIC, TRIPS_BIN_VERSION,
};
pub use calibration::{
    calibrate_sim_parameters, evaluate_ridership_calibration, evaluate_traffic_calibration,
    geh_statistic, parse_traffic_counts_csv, period_duration_hours, period_trips_to_vph,
    snap_lonlat_to_car_edge, CalibrationItemResult, CalibrationReport, ParameterCalibrationResult,
    RidershipObs, TrafficCountObs, PERIOD_DURATION_HOURS,
};
pub use common::{
    bpr_travel_time_s, car_cordon_toll_min, car_generalized_cost_min, mnl_choose_3mode,
    mnl_walk_probability, routing_period, transit_generalized_cost_min, walk_generalized_cost_min,
    LineRidershipSummary, SimConfig, SimMetrics, TravelMode, BIN_SECONDS, NUM_ROUTING_PERIODS,
    NUM_TIME_BINS, SECONDS_PER_DAY,
};
pub use error::SimError;
pub use fast::{FastEvalContext, FastEvalMetrics};
pub use isochrone::{compute_isochrone, IsochroneHex, IsochroneMode, IsochroneResult};
pub use meso::{
    run_meso_simulation, run_meso_simulation_with_transit,
    run_meso_simulation_with_transit_and_cache, DirectTrajectory, SimOutput, SimProgress,
    SimProgressSink, SimRouterCache, SimXRayIndex,
};
pub use raptor::{
    RaptorNetwork, RaptorObjective, RaptorResult, RaptorRoute, TransitJourney, TransitLeg,
};
pub use routing::{
    walk_edge_time_s, CarAltRouter, CarCch, CchMetric, CchScratch, SearchScratch, WalkRouter,
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::routing::period_router::full_forward_dijkstra;
    use core_types::synthetic::build_grid_city;
    use core_types::{EdgeId, MetersXY, NodeId};
    use demand_gen::{generate_demand, DemandConfig, SplitMix64};
    use transit_model::{LockState, TransitMode, TransitNetwork};

    #[test]
    fn bidirectional_alt_matches_dijkstra_on_freeflow_and_congested_weights() {
        let city = build_grid_city(8, 220.0);
        let g = &city.graph;
        let ff: Vec<f32> = (0..g.num_edges())
            .map(|e| g.free_flow_time_s(EdgeId::new(e as u32)).max(0.5))
            .collect();
        let router = CarAltRouter::build(g, &ff);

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

        assert_eq!(out1.metrics.car_trips, out2.metrics.car_trips);
        assert_eq!(out1.metrics.walk_trips, out2.metrics.walk_trips);
        assert_eq!(
            out1.metrics.completed_car_trips,
            out2.metrics.completed_car_trips
        );
        assert_eq!(
            out1.metrics.gridlock_releases,
            out2.metrics.gridlock_releases
        );
        assert_eq!(out1.edge_congestion_x1000, out2.edge_congestion_x1000);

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
        let expected_s = path.iter().map(|e| ff[e.as_usize()]).sum::<f32>().round() as u32;

        let dep = 28_800u32;
        let batch = RoutedCarBatch {
            trip_indices: vec![0],
            departure_s: vec![dep],
            path_offsets: vec![0, path.len() as u32],
            path_ranges: Vec::new(),
            path_edges: path,
            record_visual: vec![false],
        };
        let res = run_spatial_fifo_queues(g, &ff, &batch, 4, 25, false, None).unwrap();
        assert_eq!(res.completed_count, 1);
        assert_eq!(res.arrival_s[0] - dep, expected_s);
    }

    #[test]
    fn multimodal_metro_and_tram_shift_mode_share_and_expand_isochrones() {
        let city = build_grid_city(8, 500.0);
        let demand = generate_demand(
            &city,
            &DemandConfig {
                population: 10_000,
                agent_scale: 1,
                seed: 55,
                ..Default::default()
            },
        )
        .unwrap();

        let sim_cfg = SimConfig {
            equilibrium_iters: 3,
            max_visual_trips: 300,
            seed: 55,
            ..Default::default()
        };

        let baseline = run_meso_simulation(&city, &demand, &sim_cfg, None, None).unwrap();

        // Build cross-town Metro M1 + N-S Tram T1 + Bus feeder ring
        let mut net = TransitNetwork::default();
        net.add_line_from_waypoints(
            &city,
            "M1 East-West".into(),
            TransitMode::Metro,
            &[
                MetersXY::new(-1500.0, 0.0),
                MetersXY::new(-750.0, 0.0),
                MetersXY::new(0.0, 0.0),
                MetersXY::new(750.0, 0.0),
                MetersXY::new(1500.0, 0.0),
            ],
            false,
            false,
            LockState::Proposed,
            None,
        );
        net.add_line_from_waypoints(
            &city,
            "T1 North-South".into(),
            TransitMode::Tram,
            &[
                MetersXY::new(0.0, -1500.0),
                MetersXY::new(0.0, -750.0),
                MetersXY::new(0.0, 0.0),
                MetersXY::new(0.0, 750.0),
                MetersXY::new(0.0, 1500.0),
            ],
            true,
            true,
            LockState::Proposed,
            None,
        );
        net.add_line_from_waypoints(
            &city,
            "B1 Cross-North".into(),
            TransitMode::Bus,
            &[
                MetersXY::new(-1250.0, 750.0),
                MetersXY::new(0.0, 750.0),
                MetersXY::new(1250.0, 750.0),
            ],
            false,
            false,
            LockState::Proposed,
            None,
        );
        net.add_line_from_waypoints(
            &city,
            "B2 Cross-South".into(),
            TransitMode::Bus,
            &[
                MetersXY::new(-1250.0, -750.0),
                MetersXY::new(0.0, -750.0),
                MetersXY::new(1250.0, -750.0),
            ],
            false,
            false,
            LockState::Proposed,
            None,
        );

        let with_transit =
            run_meso_simulation_with_transit(&city, &demand, Some(&net), &sim_cfg, None, None)
                .unwrap();

        assert!(
            with_transit.metrics.transit_trips > 500,
            "expected meaningful transit ridership, got {} (car={}, walk={}, total={})",
            with_transit.metrics.transit_trips,
            with_transit.metrics.car_trips,
            with_transit.metrics.walk_trips,
            with_transit.metrics.total_trips,
        );
        assert!(
            with_transit.metrics.transit_share_pct > 2.5,
            "expected transit share > 2.5%, got {:.1}%",
            with_transit.metrics.transit_share_pct,
        );
        assert!(
            with_transit.metrics.car_share_pct < baseline.metrics.car_share_pct,
            "transit must reduce car mode share ({} vs {})",
            with_transit.metrics.car_share_pct,
            baseline.metrics.car_share_pct
        );
        assert!(!with_transit.transit_trajectories.is_empty());

        let iso_tr = compute_isochrone(
            &city,
            Some(&net),
            Some(&with_transit.period_road_tt),
            MetersXY::new(0.0, 0.0),
            8 * 3600,
            IsochroneMode::Transit,
        );
        assert!(!iso_tr.hexes.is_empty());
        assert!(iso_tr.pct_buildings_30m > 50.0);

        // Car isochrone must include realistic access/parking overhead (>= 4 min) so even the
        // origin hex has travel_time_min >= 4.0 and never reports impossible 0-minute teleportation.
        let iso_car = compute_isochrone(
            &city,
            Some(&net),
            Some(&with_transit.period_road_tt),
            MetersXY::new(0.0, 0.0),
            8 * 3600,
            IsochroneMode::Car,
        );
        assert!(!iso_car.hexes.is_empty());
        let min_car_t = iso_car
            .hexes
            .iter()
            .map(|h| h.travel_time_min)
            .fold(f32::INFINITY, f32::min);
        assert!(
            min_car_t >= 3.9,
            "car isochrone must include realistic access+parking overhead, got min {min_car_t:.2}m"
        );
    }

    #[test]
    fn regression_raptor_immutable_ride_transfer_parents_and_zero_walk_cycle_safety() {
        use core_types::{MetersXY, StopId};
        use transit_model::{LockState, TransferLink, TransitMode, TransitNetwork};

        let city = build_grid_city(8, 500.0);
        let mut net = TransitNetwork::default();
        net.add_line_from_waypoints(
            &city,
            "M1".into(),
            TransitMode::Metro,
            &[
                MetersXY::new(-1200.0, 0.0),
                MetersXY::new(0.0, 0.0),
                MetersXY::new(1200.0, 0.0),
            ],
            false,
            false,
            LockState::Proposed,
            None,
        );
        net.add_line_from_waypoints(
            &city,
            "M2".into(),
            TransitMode::Metro,
            &[
                MetersXY::new(-1200.0, 40.0),
                MetersXY::new(0.0, 40.0),
                MetersXY::new(1200.0, 40.0),
            ],
            false,
            false,
            LockState::Proposed,
            None,
        );
        // Inject a zero-second bidirectional transfer to verify immutable ride/transfer parents never cycle
        net.transfers.push(TransferLink {
            from_stop: StopId::new(1),
            to_stop: StopId::new(4),
            walk_time_s: 0.0,
            is_metro_interchange: true,
        });
        net.transfers.push(TransferLink {
            from_stop: StopId::new(4),
            to_stop: StopId::new(1),
            walk_time_s: 0.0,
            is_metro_interchange: true,
        });

        let rn = RaptorNetwork::build(&city, &net, &[]);
        let res_gen = rn.query_one_to_all_with_objective(
            MetersXY::new(-1200.0, 0.0),
            8 * 3600,
            RaptorObjective::Generalized,
        );
        let res_clk = rn.query_one_to_all_with_objective(
            MetersXY::new(-1200.0, 0.0),
            8 * 3600,
            RaptorObjective::Clock,
        );
        let j_gen = rn
            .evaluate_destination(&res_gen, MetersXY::new(1200.0, 40.0))
            .expect("must reconstruct valid journey");
        let j_clk = rn
            .evaluate_destination(&res_clk, MetersXY::new(1200.0, 40.0))
            .expect("clock objective must reconstruct valid journey");
        assert!(!j_gen.legs.is_empty());
        assert!(j_clk.total_clock_s <= j_gen.total_clock_s + 1e-3);
    }

    #[test]
    fn regression_fast_eval_car_relief_never_below_free_flow_and_overlay_matches() {
        use core_types::MetersXY;
        use transit_model::{LockState, TransitMode, TransitNetwork};

        let city = build_grid_city(8, 500.0);
        let demand = generate_demand(
            &city,
            &DemandConfig {
                population: 8_000,
                agent_scale: 4,
                seed: 99,
                ..Default::default()
            },
        )
        .unwrap();

        let ctx = FastEvalContext::build(&city, &demand, SimConfig::default(), None);
        let base_eval = ctx.evaluate(&city, &TransitNetwork::default());
        assert!(base_eval.avg_travel_time_min > 0.0);

        let mut net = TransitNetwork::default();
        net.add_line_from_waypoints(
            &city,
            "M1 Express".into(),
            TransitMode::Metro,
            &[
                MetersXY::new(-1500.0, 0.0),
                MetersXY::new(0.0, 0.0),
                MetersXY::new(1500.0, 0.0),
            ],
            false,
            false,
            LockState::Proposed,
            None,
        );
        let with_metro = ctx.evaluate(&city, &net);
        assert!(with_metro.transit_share_pct > 0.0);
        // Average travel time must remain physically finite and positive even under strong transit relief
        assert!(with_metro.avg_travel_time_min.is_finite());
        assert!(with_metro.avg_travel_time_min > 1.0);
        // Car VKT must drop when transit attracts riders
        assert!(with_metro.car_vkt_km < base_eval.car_vkt_km);
    }

    #[test]
    fn cch_matches_exact_dijkstra_on_freeflow_and_congested_directed_weights() {
        let city = build_grid_city(8, 220.0);
        let g = &city.graph;
        let ff: Vec<f32> = (0..g.num_edges())
            .map(|e| g.free_flow_time_s(EdgeId::new(e as u32)).max(0.5))
            .collect();
        let mut rng = SplitMix64::new(777);
        let congested: Vec<f32> = ff
            .iter()
            .map(|&t| t * (1.0 + 7.5 * rng.next_f32()))
            .collect();

        let cch = CarCch::build(g);
        let m_ff = cch.customize(&ff);
        let m_cong = cch.customize(&congested);
        let mut scratch = CchScratch::new(g.num_nodes());
        let n = g.num_nodes();

        for i in 0..40u64 {
            let s = (rng.next_u64() as usize) % n;
            let t = (rng.next_u64() as usize) % n;
            let weights = if i % 2 == 0 { &ff } else { &congested };
            let metric = if i % 2 == 0 { &m_ff } else { &m_cong };

            let ref_dist = full_forward_dijkstra(g, weights, s)[t];
            let cch_dist = cch.query_dist(
                metric,
                NodeId::new(s as u32),
                NodeId::new(t as u32),
                &mut scratch,
            );
            let cch_path = cch.query_path(
                metric,
                weights,
                NodeId::new(s as u32),
                NodeId::new(t as u32),
                &mut scratch,
            );

            if ref_dist.is_finite() {
                let d_only = cch_dist.expect("CCH dist must find reachable path");
                let (d_path, edges) = cch_path.expect("CCH path must find reachable path");
                assert!(
                    (d_only - ref_dist).abs() < 1e-3 * ref_dist.max(1.0),
                    "CCH dist mismatch: {d_only} vs {ref_dist}"
                );
                assert!(
                    (d_path - ref_dist).abs() < 1e-3 * ref_dist.max(1.0),
                    "CCH path cost mismatch: {d_path} vs {ref_dist}"
                );
                // Verify unpacked edge chain is physically continuous s -> t
                let mut cur = NodeId::new(s as u32);
                for e in &edges {
                    assert_eq!(g.edge_sources[e.as_usize()], cur);
                    cur = g.edge_targets[e.as_usize()];
                }
                assert_eq!(cur, NodeId::new(t as u32));
            } else {
                assert!(cch_dist.is_none());
                assert!(cch_path.is_none());
            }
        }

        // Also verify batched one-to-many elimination-tree queries match exact Dijkstra with cutoff
        let s0 = NodeId::new(0);
        let ref0 = full_forward_dijkstra(g, &congested, 0);
        let targets: Vec<NodeId> = (0..n).map(|u| NodeId::new(u as u32)).collect();
        let mut out_all = vec![None; n];
        cch.query_dist_batch_from_origin(
            &m_cong,
            s0,
            &targets,
            f32::INFINITY,
            &mut scratch,
            &mut out_all,
        );
        for t in 0..n {
            if ref0[t].is_finite() {
                let d = out_all[t].expect("batched CCH must find reachable node");
                assert!((d - ref0[t]).abs() < 1e-3 * ref0[t].max(1.0));
            } else {
                assert!(out_all[t].is_none());
            }
        }
    }

    #[test]
    fn fifo_queue_engine_is_deterministic_and_conserves_mass() {
        // 20x20 grid has 400 nodes and 1,520 directed edges -> triggers 6-core 1-barrier parallel engine!
        let city = build_grid_city(20, 120.0);
        assert!(city.graph.num_edges() >= 1024);
        let demand = generate_demand(
            &city,
            &DemandConfig {
                population: 12_000,
                agent_scale: 2,
                seed: 77,
                ..Default::default()
            },
        )
        .unwrap();
        let cfg = SimConfig {
            equilibrium_iters: 2,
            seed: 77,
            max_visual_trips: 128,
            ..Default::default()
        };
        let r1 = run_meso_simulation(&city, &demand, &cfg, None, None).unwrap();
        let r2 = run_meso_simulation(&city, &demand, &cfg, None, None).unwrap();

        assert!(r1.metrics.car_trips >= 2000, "must exercise a large batch");
        assert_eq!(r1.metrics.car_trips, r2.metrics.car_trips);
        assert_eq!(r1.metrics.walk_trips, r2.metrics.walk_trips);
        assert_eq!(
            r1.metrics.completed_car_trips,
            r2.metrics.completed_car_trips
        );
        assert_eq!(r1.metrics.active_at_midnight, r2.metrics.active_at_midnight);
        assert_eq!(r1.metrics.gridlock_releases, r2.metrics.gridlock_releases);
        assert_eq!(
            r1.xray.completed.iter().filter(|&&done| done).count() as u32
                * demand.trips.agent_scale as u32
                + r1.metrics.active_at_midnight
                + r1.metrics.deferred_trips
                + r1.metrics.unreachable_trips,
            r1.metrics.total_trips
        );
        assert_eq!(r1.edge_congestion_x1000, r2.edge_congestion_x1000);
        assert!((r1.metrics.avg_travel_time_min - r2.metrics.avg_travel_time_min).abs() < 1e-6);
    }

    #[test]
    fn walk_alt_matches_exact_dijkstra() {
        let city = build_grid_city(14, 150.0);
        let g = &city.graph;
        let walk_speed = 1.35f32;
        let max_walk_m = 1_200.0f32;
        let router = WalkRouter::build(g, walk_speed, max_walk_m);
        let mut scratch = SearchScratch::new(g.num_nodes());

        let n = g.num_nodes();
        let mut checked = 0usize;
        for s in (0..n).step_by(7) {
            let targets: Vec<NodeId> = (0..n).step_by(5).map(|t| NodeId::new(t as u32)).collect();
            let want = vec![false; targets.len()];
            let mut ref_times = Vec::new();
            let mut ref_paths = Vec::new();
            router.batch_origin_times_and_sampled_paths(
                g,
                NodeId::new(s as u32),
                &targets,
                &want,
                &mut scratch,
                &mut ref_times,
                &mut ref_paths,
            );
            for (idx, &tn) in targets.iter().enumerate() {
                let alt_t = router.route_time_alt(g, NodeId::new(s as u32), tn, &mut scratch);
                let alt_p = router.route_path_alt(g, NodeId::new(s as u32), tn, &mut scratch);
                match (ref_times[idx], alt_t) {
                    (Some(rt), Some(at)) => {
                        assert!(
                            (rt - at).abs() < 1e-2 * rt.max(1.0),
                            "walk ALT mismatch ({s} -> {}): ref={rt} alt={at}",
                            tn.0
                        );
                        let (pt, edges) = alt_p.expect("route_path_alt must succeed");
                        assert!((pt - rt).abs() < 1e-2 * rt.max(1.0));
                        let mut cur = NodeId::new(s as u32);
                        for (e, _) in &edges {
                            assert_eq!(g.edge_sources[e.as_usize()], cur);
                            cur = g.edge_targets[e.as_usize()];
                        }
                        assert_eq!(cur, tn);
                    }
                    (None, None) => {
                        assert!(alt_p.is_none());
                    }
                    (r, a) => panic!(
                        "walk reachability mismatch ({s} -> {}): ref={r:?} alt={a:?}",
                        tn.0
                    ),
                }
                checked += 1;
            }
        }
        assert!(checked > 200);
    }

    #[test]
    fn walk_ch_matches_exact_dijkstra() {
        let city = build_grid_city(14, 150.0);
        let g = &city.graph;
        let walk_speed = 1.35f32;
        let max_walk_m = 1_200.0f32;
        let max_walk_t = (max_walk_m / walk_speed) * 1.4;
        let walk_edge_s: Vec<f32> = (0..g.num_edges())
            .map(|e| routing::walk_edge_time_s(g, e, walk_speed))
            .collect();
        let router = WalkRouter::build(g, walk_speed, max_walk_m);
        let ch = routing::WalkCh::build(g, &walk_edge_s, max_walk_t);
        let mut d_scratch = SearchScratch::new(g.num_nodes());
        let mut ch_scratch = routing::WalkChScratch::new(g.num_nodes());

        let n = g.num_nodes();
        let mut checked = 0usize;
        for s in (0..n).step_by(7) {
            let targets: Vec<NodeId> = (0..n).step_by(5).map(|t| NodeId::new(t as u32)).collect();
            let pairs: Vec<(u32, u32)> = targets.iter().map(|t| (s as u32, t.0)).collect();
            let want = vec![false; targets.len()];
            let mut ref_times = Vec::new();
            let mut ref_paths = Vec::new();
            router.batch_origin_times_and_sampled_paths(
                g,
                NodeId::new(s as u32),
                &targets,
                &want,
                &mut d_scratch,
                &mut ref_times,
                &mut ref_paths,
            );
            let mut ch_times = vec![None; targets.len()];
            ch.query_dist_batch_pair_slice(
                NodeId::new(s as u32),
                &pairs,
                &mut ch_scratch,
                &mut ch_times,
            );
            for (idx, &tn) in targets.iter().enumerate() {
                match (ref_times[idx], ch_times[idx]) {
                    (Some(rt), Some(ct)) => {
                        assert!(
                            (rt - ct).abs() < 1e-2 * rt.max(1.0),
                            "walk CH mismatch ({s} -> {}): ref={rt} ch={ct}",
                            tn.0
                        );
                        let (pt, edges) = ch
                            .query_path(NodeId::new(s as u32), tn, &mut ch_scratch)
                            .expect("WalkCh::query_path must succeed");
                        assert!((pt - rt).abs() < 1e-2 * rt.max(1.0));
                        let mut cur = NodeId::new(s as u32);
                        for e in &edges {
                            assert_eq!(g.edge_sources[e.as_usize()], cur);
                            cur = g.edge_targets[e.as_usize()];
                        }
                        assert_eq!(cur, tn);
                    }
                    (None, None) => {
                        assert!(ch
                            .query_path(NodeId::new(s as u32), tn, &mut ch_scratch)
                            .is_none());
                    }
                    (r, c) => panic!(
                        "walk CH reachability mismatch ({s} -> {}): ref={r:?} ch={c:?}",
                        tn.0
                    ),
                }
                checked += 1;
            }
        }
        assert!(checked > 200);
    }

    #[test]
    fn cordon_pricing_shifts_car_to_walk_and_transit_and_urtr_v2_exports_trip_ids() {
        let city = build_grid_city(8, 250.0);
        let demand = generate_demand(
            &city,
            &DemandConfig {
                population: 8_000,
                agent_scale: 1,
                seed: 55,
                ..Default::default()
            },
        )
        .unwrap();

        let base_cfg = SimConfig {
            equilibrium_iters: 3,
            max_visual_trips: 400,
            seed: 55,
            ..Default::default()
        };
        let mut cordon_cfg = base_cfg.clone();
        cordon_cfg.cordon_center = Some(MetersXY::new(0.0, 0.0));
        cordon_cfg.cordon_radius_m = 650.0;
        cordon_cfg.cordon_toll_usd = 18.0;

        let out_base = run_meso_simulation(&city, &demand, &base_cfg, None, None).unwrap();
        let out_cordon = run_meso_simulation(&city, &demand, &cordon_cfg, None, None).unwrap();

        assert!(
            out_cordon.metrics.car_share_pct < out_base.metrics.car_share_pct,
            "cordon toll should reduce car share: base={} vs cordon={}",
            out_base.metrics.car_share_pct,
            out_cordon.metrics.car_share_pct
        );
        // Verify SimXRayIndex populated and URTR v2 header + trip_ids section valid
        assert!(!out_cordon.xray.car_path_ranges.is_empty());
        assert_eq!(out_cordon.xray.trip_mode.len(), demand.trips.len());
        let urtr = encode_trajectories_binary(&city, &out_cordon);
        assert_eq!(&urtr[0..4], &TRIPS_BIN_MAGIC);
        let ver = u32::from_le_bytes(urtr[4..8].try_into().unwrap());
        assert_eq!(ver, TRIPS_BIN_VERSION);
        let num_trips = u32::from_le_bytes(urtr[8..12].try_into().unwrap()) as usize;
        let trip_ids_off = u32::from_le_bytes(urtr[32..36].try_into().unwrap()) as usize;
        assert!(trip_ids_off + num_trips * 4 <= urtr.len());
    }

    #[test]
    fn regression_surrogate_empty_network_reports_zero_vkt_savings() {
        let city = build_grid_city(8, 350.0);
        let demand = generate_demand(
            &city,
            &DemandConfig {
                population: 8_000,
                agent_scale: 4,
                seed: 77,
                ..Default::default()
            },
        )
        .unwrap();
        let ctx = FastEvalContext::build(&city, &demand, SimConfig::default(), None);
        let empty = transit_model::TransitNetwork::default();
        let surr = ctx.evaluate_surrogate(&city, &empty);
        assert!(
            surr.car_vkt_saved_km.abs() < 1e-3,
            "empty network surrogate must report ~0.0 km VKT saved, got {:.3} km",
            surr.car_vkt_saved_km
        );
    }

    #[test]
    fn agent_tours_never_overlap_and_conserve_inventory_in_both_queue_modes() {
        let city = build_grid_city(7, 250.0);
        let demand = generate_demand(
            &city,
            &DemandConfig {
                population: 12_000,
                agent_scale: 1,
                external_commuter_share: 0.14,
                seed: 42,
                ..Default::default()
            },
        )
        .unwrap();

        for point_queues in [true, false] {
            let cfg = SimConfig {
                equilibrium_iters: 4,
                point_queues,
                max_visual_trips: 0,
                seed: 42,
                ..Default::default()
            };
            let out = run_meso_simulation(&city, &demand, &cfg, None, None).unwrap();
            let scale = demand.trips.agent_scale as u32;
            let completed_cnt = out.xray.completed.iter().filter(|&&c| c).count() as u32 * scale;
            assert_eq!(
                completed_cnt
                    + out.metrics.active_at_midnight
                    + out.metrics.deferred_trips
                    + out.metrics.unreachable_trips,
                out.metrics.total_trips,
                "inventory mismatch for point_queues={point_queues}"
            );

            let mut by_agent: std::collections::BTreeMap<u32, Vec<usize>> =
                std::collections::BTreeMap::new();
            for ti in 0..demand.trips.len() {
                by_agent
                    .entry(demand.trips.agent_id[ti].0)
                    .or_default()
                    .push(ti);
            }
            for trips in by_agent.values_mut() {
                trips.sort_by_key(|&ti| (demand.trips.departure_s[ti], ti));
                let mut prev_end: Option<f32> = None;
                let mut stopped = false;
                for &ti in trips.iter() {
                    if out.xray.trip_mode[ti] == 255 {
                        continue; // unreachable
                    }
                    let dep = out.xray.departure_s[ti];
                    if stopped {
                        assert!(
                            dep >= SECONDS_PER_DAY,
                            "trip {ti} departed at {dep} after an unfinished earlier leg (point_queues={point_queues})"
                        );
                        continue;
                    }
                    if let Some(end) = prev_end {
                        if dep < SECONDS_PER_DAY {
                            assert!(
                                (dep as f32) + 1.5 >= end,
                                "overlapping tour legs for trip {ti}: dep={dep}, prev_end={end:.1} (point_queues={point_queues})"
                            );
                        }
                    }
                    if out.xray.completed[ti] {
                        prev_end = Some(dep as f32 + out.xray.trip_duration_s[ti]);
                    } else {
                        stopped = true;
                    }
                }
            }
        }
    }

    #[test]
    fn exported_period_road_tt_excludes_origin_admission_queue_across_iters() {
        use core_types::{AgentId, NodeId};
        use demand_gen::{DemandConfig, DemandModel, TripKind, TripTable};

        let mut city = build_grid_city(3, 5.0);
        city.graph.edge_lanes.fill(1);
        city.graph.edge_length_m.fill(5.0);
        city.graph.edge_max_speed_mps.fill(0.5); // 5m / 0.5 m/s = 10s free-flow per edge
        city.graph.edge_green_ratio.fill(1.0);
        let e01 = city
            .graph
            .outgoing_edge_range(NodeId::new(0))
            .find(|&e| city.graph.edge_targets[e] == NodeId::new(1))
            .unwrap();
        let ff = city
            .graph
            .free_flow_time_s(core_types::EdgeId::new(e01 as u32));

        // Two cars simultaneously enter storage=1 edge (0 -> 1) at 08:00 (period 1).
        // Car 1 traverses in 10s; Car 2 waits 10s in origin admission queue, then traverses in 10s.
        let demand = DemandModel {
            config: DemandConfig {
                population: 2,
                agent_scale: 1,
                ..Default::default()
            },
            trips: TripTable {
                agent_id: vec![AgentId::new(0), AgentId::new(1)],
                origin_node: vec![NodeId::new(0), NodeId::new(0)],
                dest_node: vec![NodeId::new(1), NodeId::new(1)],
                origin_zone: vec![0, 0],
                dest_zone: vec![0, 0],
                departure_s: vec![8 * 3600, 8 * 3600],
                kind: vec![TripKind::HomeToWork, TripKind::HomeToWork],
                agent_scale: 1,
            },
            patterns: Default::default(),
            timings: Vec::new(),
        };
        // Disable walking & biking so both agents deterministically drive!
        let mut cfg = SimConfig {
            equilibrium_iters: 3,
            point_queues: false,
            max_walk_dist_m: 0.0,
            max_bike_dist_m: 0.0,
            max_visual_trips: 0,
            seed: 1,
            ..Default::default()
        };
        for iters in [1u32, 3u32] {
            cfg.equilibrium_iters = iters;
            let out = run_meso_simulation(&city, &demand, &cfg, None, None).unwrap();
            assert_eq!(
                out.metrics.car_trips, 2,
                "iters={iters}: both agents must choose Car to exercise origin admission queueing"
            );
            let exported = out.period_road_tt[1][e01];
            assert!(
                (exported - ff).abs() < 0.25,
                "iters={iters}: exported link time must remain pure in-link {ff:.2}s without origin queue leak, got {exported:.2}s"
            );
        }
    }

    #[test]
    fn mnl_4mode_lower_bound_pruning_is_exact() {
        use crate::common::{mnl_choose_4mode, TravelMode};
        use demand_gen::SplitMix64;

        // Exact counterexamples from adversarial review: Car=30m, Tr=30m, Walk=None,
        // Bike lb=33.58m -> real=42.65m with u=0.450725; and Tr=28m, Bike lb=26.2m -> real=35.1m.
        let mut rng = SplitMix64::new(0xDEADBEEF_1234_5678);
        let theta = 0.18f32;
        for _ in 0..20_000 {
            let car = (rng.next_f32() < 0.92).then(|| 4.0 + rng.next_f32() * 60.0);
            let tr = (rng.next_f32() < 0.85).then(|| 6.0 + rng.next_f32() * 60.0);
            let walk_lb = (rng.next_f32() < 0.65).then(|| 2.0 + rng.next_f32() * 45.0);
            let walk_real =
                walk_lb.and_then(|lb| (rng.next_f32() < 0.80).then(|| lb + rng.next_f32() * 35.0));
            let bike_lb = (rng.next_f32() < 0.75).then(|| 3.0 + rng.next_f32() * 40.0);
            let bike_real =
                bike_lb.and_then(|lb| (rng.next_f32() < 0.80).then(|| lb + rng.next_f32() * 35.0));
            let u = rng.next_f32();
            let opt = mnl_choose_4mode(car, walk_lb, tr, bike_lb, theta, u);
            if matches!(opt, Some(TravelMode::Car) | Some(TravelMode::Transit)) {
                let exact = mnl_choose_4mode(car, walk_real, tr, bike_real, theta, u);
                assert_eq!(
                    opt, exact,
                    "lower-bound pruning disagreed with exact choice: car={car:?} tr={tr:?} w_lb={walk_lb:?} w={walk_real:?} b_lb={bike_lb:?} b={bike_real:?} u={u}"
                );
            }
        }
    }

    #[test]
    fn raptor_scratch_matches_original_for_generalized_and_clock() {
        use crate::raptor::{RaptorNetwork, RaptorObjective, RaptorScratch};
        use transit_model::{LockState, TransitMode, TransitNetwork};

        let city = core_types::synthetic::build_grid_city(8, 350.0);
        let mut net = TransitNetwork::default();
        // Build 3 crossing lines so zones have >10 stops in catchment + transfers!
        for (idx, (a, b, mode)) in [
            (0usize, 7usize, TransitMode::Bus),
            (16, 23, TransitMode::Bus),
            (0, 56, TransitMode::Metro),
            (3, 59, TransitMode::Tram),
        ]
        .into_iter()
        .enumerate()
        {
            let _ = net.add_line_from_waypoints(
                &city,
                format!("L{idx}"),
                mode,
                &[city.graph.node_xy[a], city.graph.node_xy[b]],
                false,
                false,
                LockState::Proposed,
                None,
            );
        }
        let ff: Vec<f32> = (0..city.graph.num_edges())
            .map(|e| {
                city.graph
                    .free_flow_time_s(core_types::EdgeId::new(e as u32))
            })
            .collect();
        let period_tt = vec![ff; crate::common::NUM_ROUTING_PERIODS];
        let rnet = RaptorNetwork::build(&city, &net, &period_tt);
        let pts: Vec<_> = (0..city.graph.num_nodes())
            .step_by(5)
            .map(|i| city.graph.node_xy[i])
            .collect();
        let sigmas = vec![0.0f32; pts.len()];

        for obj in [RaptorObjective::Generalized, RaptorObjective::Clock] {
            let (acc_all, egr_all) =
                rnet.precompute_zone_access_egress_with_options(&pts, &sigmas, obj, false, false);
            let mut sc = RaptorScratch::new();
            for (oi, &oxy) in pts.iter().enumerate() {
                let ref_res = rnet.query_one_to_all_with_objective(oxy, 8 * 3600, obj);
                rnet.query_one_to_all_into_scratch(&acc_all[oi], 8 * 3600, obj, &mut sc);
                for (di, &dxy) in pts.iter().enumerate() {
                    let j_ref = rnet.evaluate_destination(&ref_res, dxy);
                    let j_sc = rnet.evaluate_destination_from_scratch(&sc, &egr_all[di]);
                    assert_eq!(
                        j_ref.is_some(),
                        j_sc.is_some(),
                        "obj={obj:?} ({oi}->{di}) reach mismatch"
                    );
                    if let (Some(a), Some(b)) = (j_ref, j_sc) {
                        assert!(
                            (a.total_generalized_s - b.total_generalized_s).abs() < 1e-2
                                && (a.total_clock_s - b.total_clock_s).abs() < 1e-2,
                            "obj={obj:?} ({oi}->{di}) cost mismatch: ref=({},{}) scratch=({},{})",
                            a.total_generalized_s,
                            a.total_clock_s,
                            b.total_generalized_s,
                            b.total_clock_s
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn bike_edge_time_penalizes_staircases_and_preserves_lower_bound() {
        use crate::routing::bike_edge_time_s;
        let mut city = core_types::synthetic::build_grid_city(3, 120.0);
        let e0 = 0usize;
        let e1 = 1usize;
        city.graph.edge_road_class[e0] = core_types::RoadClass::Steps;
        city.graph.edge_road_class[e1] = core_types::RoadClass::Residential;
        city.graph.edge_grade_pct[e1] = 0.0;
        let speed = 3.7f32;
        let t_steps = bike_edge_time_s(&city.graph, e0, speed);
        let t_road = bike_edge_time_s(&city.graph, e1, speed);
        assert!(
            t_steps > t_road * 4.0,
            "carrying bike on stairs ({t_steps:.1}s) must be much slower than riding road ({t_road:.1}s)"
        );
        for e in 0..city.graph.num_edges() {
            let lb = city.graph.edge_length_m[e] / speed;
            assert!(
                bike_edge_time_s(&city.graph, e, speed) >= lb - 1e-3,
                "bike_edge_time_s violated Euclidean lower bound on edge {e}"
            );
        }
    }

    #[test]
    fn static_bpr_fallback_is_monotone_from_zero_volume() {
        let city = core_types::synthetic::build_grid_city(4, 250.0);
        let demand = demand_gen::generate_demand(
            &city,
            &demand_gen::DemandConfig {
                population: 500,
                agent_scale: 1,
                seed: 7,
                ..Default::default()
            },
        )
        .unwrap();
        let ctx = FastEvalContext::build(&city, &demand, SimConfig::default(), None);
        // On a uniform 4x4 grid where all edges share identical free-flow time, every loaded
        // car edge in AM peak must have travel time >= the minimum zero-volume car edge time!
        let mut min_ratio = f32::INFINITY;
        let mut max_ratio = 0.0f32;
        for e in 0..city.graph.num_edges() {
            if !city.graph.edge_access[e].contains(core_types::AccessMask::CAR) {
                continue;
            }
            let ff = city
                .graph
                .free_flow_time_s(core_types::EdgeId::new(e as u32))
                .max(0.5);
            let r = ctx.baseline_period_tt[1][e] / ff;
            min_ratio = min_ratio.min(r);
            max_ratio = max_ratio.max(r);
        }
        // Zero-volume AM peak blend is 0.30 * 1.38 + 0.70 * 1.0 = 1.114 (never jumps down from 1.38!)
        assert!(
            min_ratio >= 1.10 && min_ratio <= 1.13 && max_ratio >= min_ratio,
            "expected monotone static BPR blend from ~1.114x free-flow, got min={min_ratio:.4} max={max_ratio:.4}"
        );
    }

    #[test]
    fn nested_logit_eliminates_iia_and_pruning_is_exact() {
        use crate::common::{mnl_probs_4mode, nested_logit_choose_4mode, nested_logit_probs_4mode};
        // 1) mu = 1.0 collapses identically to flat 4-mode MNL
        let flat = mnl_probs_4mode(Some(22.0), Some(18.0), Some(20.0), Some(16.0), 0.18);
        let nl_1 =
            nested_logit_probs_4mode(Some(22.0), Some(18.0), Some(20.0), Some(16.0), 0.18, 1.0);
        assert!(
            (flat.0 - nl_1.0).abs() < 1e-5
                && (flat.1 - nl_1.1).abs() < 1e-5
                && (flat.2 - nl_1.2).abs() < 1e-5
                && (flat.3 - nl_1.3).abs() < 1e-5,
            "mu=1.0 must match flat MNL: flat={flat:?} nl_1={nl_1:?}"
        );

        // 2) IIA elimination: improving Bike draws a larger share from Walk (same Active nest)
        //    and cannibalizes Transit LESS under Nested Logit (mu=0.65) than flat MNL (mu=1.0)!
        let no_bike_flat =
            nested_logit_probs_4mode(Some(20.0), Some(16.0), Some(19.0), None, 0.18, 1.0);
        let with_bike_flat =
            nested_logit_probs_4mode(Some(20.0), Some(16.0), Some(19.0), Some(15.0), 0.18, 1.0);
        let no_bike_nl =
            nested_logit_probs_4mode(Some(20.0), Some(16.0), Some(19.0), None, 0.18, 0.65);
        let with_bike_nl =
            nested_logit_probs_4mode(Some(20.0), Some(16.0), Some(19.0), Some(15.0), 0.18, 0.65);
        let walk_share_of_bike_flat =
            (no_bike_flat.1 - with_bike_flat.1) / with_bike_flat.3.max(1e-6);
        let walk_share_of_bike_nl = (no_bike_nl.1 - with_bike_nl.1) / with_bike_nl.3.max(1e-6);
        let tr_drop_flat = no_bike_flat.2 - with_bike_flat.2;
        let tr_drop_nl = no_bike_nl.2 - with_bike_nl.2;
        assert!(
            walk_share_of_bike_nl > walk_share_of_bike_flat + 0.05 && tr_drop_nl < tr_drop_flat,
            "Nested Logit must eliminate IIA: walk_share NL={walk_share_of_bike_nl:.3} vs flat={walk_share_of_bike_flat:.3}, tr_drop NL={tr_drop_nl:.4} vs flat={tr_drop_flat:.4}"
        );

        // 3) Exhaustive randomized verification: lower-bound pruning on Car & Transit is 100% exact
        //    under Nested Logit because I_act(c_w, c_b) is monotonically non-decreasing in both!
        let mut rng = SplitMix64::new(0x5EED_9911);
        for _ in 0..20_000 {
            let car = (rng.next_f32() < 0.85).then(|| 5.0 + rng.next_f32() * 40.0);
            let tr = (rng.next_f32() < 0.75).then(|| 5.0 + rng.next_f32() * 40.0);
            let w_lb = (rng.next_f32() < 0.7).then(|| 2.0 + rng.next_f32() * 25.0);
            let b_lb = (rng.next_f32() < 0.7).then(|| 2.0 + rng.next_f32() * 25.0);
            let w_real =
                w_lb.and_then(|v| (rng.next_f32() < 0.85).then(|| v + rng.next_f32() * 20.0));
            let b_real =
                b_lb.and_then(|v| (rng.next_f32() < 0.85).then(|| v + rng.next_f32() * 20.0));
            let theta = 0.08 + rng.next_f32() * 0.25;
            let mu = 0.35 + rng.next_f32() * 0.65;
            let u = rng.next_f32();
            let lb_choice = nested_logit_choose_4mode(car, w_lb, tr, b_lb, theta, mu, u);
            if matches!(lb_choice, Some(TravelMode::Car | TravelMode::Transit)) {
                let exact_choice = nested_logit_choose_4mode(car, w_real, tr, b_real, theta, mu, u);
                assert_eq!(
                    lb_choice, exact_choice,
                    "Nested Logit lower-bound pruning mismatch: lb={lb_choice:?} exact={exact_choice:?}"
                );
            }
        }
    }

    #[test]
    fn heterogeneous_vot_creates_realistic_cordon_and_fare_elasticity() {
        use crate::common::{
            car_generalized_cost_with_parking_vot_min, nested_logit_probs_4mode,
            transit_generalized_cost_vot_min, VOT_CLASS_MULTS,
        };
        let recip_mean: f32 = VOT_CLASS_MULTS.iter().map(|&v| 1.0 / v).sum::<f32>() / 3.0;
        assert!(
            (recip_mean - 1.0).abs() < 0.02,
            "reciprocal VOT mean must preserve aggregate money cost (~1.0), got {recip_mean:.4}"
        );
        let cfg = SimConfig::default();
        let toll_min = 12.0f32;
        let car_shift = |vot: f32| -> (f32, f32) {
            let c0 = car_generalized_cost_with_parking_vot_min(900.0, 240.0, vot, &cfg);
            let c1 = c0 + toll_min / vot;
            let t = transit_generalized_cost_vot_min(1400.0, vot, &cfg);
            let p0 = nested_logit_probs_4mode(
                Some(c0),
                None,
                Some(t),
                None,
                cfg.mnl_theta_per_min,
                cfg.active_nest_mu,
            )
            .0;
            let p1 = nested_logit_probs_4mode(
                Some(c1),
                None,
                Some(t),
                None,
                cfg.mnl_theta_per_min,
                cfg.active_nest_mu,
            )
            .0;
            ((p0 - p1) / p0.max(1e-6), p1)
        };
        let (low_vot_rel_drop, low_p1) = car_shift(VOT_CLASS_MULTS[0]);
        let (high_vot_rel_drop, high_p1) = car_shift(VOT_CLASS_MULTS[2]);
        assert!(
            low_vot_rel_drop > high_vot_rel_drop * 1.4 && low_p1 < high_p1 * 0.5,
            "low-VOT commuters must have much stronger toll elasticity: low_rel={low_vot_rel_drop:.3} (p1={low_p1:.3}) vs high_rel={high_vot_rel_drop:.3} (p1={high_p1:.3})"
        );
    }

    #[test]
    fn spiess_florian_hyperpath_halves_wait_and_splits_flow_proportionally() {
        let city = build_grid_city(6, 400.0);
        let mut net = TransitNetwork::default();
        let a = MetersXY::new(-800.0, 0.0);
        let b = MetersXY::new(800.0, 0.0);
        // Parallel frequent lines B1 (300s headway) & B2 (600s headway) + slow detour B3
        let l1 = net
            .add_line_from_waypoints(
                &city,
                "B1".into(),
                TransitMode::Bus,
                &[a, b],
                false,
                false,
                LockState::Proposed,
                None,
            )
            .unwrap();
        net.lines[l1.as_usize()].service.peak_headway_s = 300;
        let l2 = net
            .add_line_from_waypoints(
                &city,
                "B2".into(),
                TransitMode::Bus,
                &[a, b],
                false,
                false,
                LockState::Proposed,
                None,
            )
            .unwrap();
        net.lines[l2.as_usize()].service.peak_headway_s = 600;
        let l3 = net
            .add_line_from_waypoints(
                &city,
                "B3-Detour".into(),
                TransitMode::Bus,
                &[a, MetersXY::new(0.0, 1200.0), b],
                false,
                false,
                LockState::Proposed,
                None,
            )
            .unwrap();
        net.lines[l3.as_usize()].service.peak_headway_s = 300;

        let rn = RaptorNetwork::build(&city, &net, &[]);
        let res_gen = rn.query_one_to_all_with_objective(a, 8 * 3600, RaptorObjective::Generalized);
        let res_clk = rn.query_one_to_all_with_objective(a, 8 * 3600, RaptorObjective::Clock);
        let j_gen = rn.evaluate_destination(&res_gen, b).expect("hyperpath gen");
        let j_clk = rn.evaluate_destination(&res_clk, b).expect("hyperpath clk");

        assert_eq!(
            j_gen.legs.len(),
            2,
            "must include B1 and B2 and exclude slow detour B3"
        );
        assert_eq!(
            j_gen.num_transfers, 0,
            "common-lines hyperpath is a 0-transfer direct strategy"
        );
        assert_eq!(j_gen.leg_weights.len(), 2);
        let mut weights = j_gen.leg_weights.clone();
        weights.sort_by(|x, y| y.total_cmp(x));
        assert!(
            (weights[0] - (2.0 / 3.0)).abs() < 0.02 && (weights[1] - (1.0 / 3.0)).abs() < 0.02,
            "expected exact Spiess-Florian 2/3 : 1/3 frequency split, got {weights:?}"
        );
        assert!(
            j_clk.total_clock_s <= j_gen.total_clock_s + 1e-3,
            "Clock hyperpath ({:.2}s) must never exceed Generalized clock ({:.2}s)",
            j_clk.total_clock_s,
            j_gen.total_clock_s
        );

        // Verify deterministic `realize_legs` reproduces the 2/3 : 1/3 split empirically!
        let mut cnt0 = 0usize;
        for ti in 0..3000 {
            let legs = j_gen.realize_legs(42, ti);
            assert_eq!(legs.len(), 1);
            if legs[0].route_idx == j_gen.legs[0].route_idx {
                cnt0 += 1;
            }
        }
        let frac0 = cnt0 as f32 / 3000.0;
        assert!(
            (frac0 - j_gen.leg_weights[0]).abs() < 0.025,
            "realize_legs empirical share {frac0:.3} drifted from weight {:.3}",
            j_gen.leg_weights[0]
        );
    }

    #[test]
    fn geh_calibration_report_matches_fhwa_formula_and_csv_parser() {
        // Exact FHWA GEH formula: sqrt(2 * (1100 - 1000)^2 / (1100 + 1000)) = sqrt(20000 / 2100)
        let g = geh_statistic(1100.0, 1000.0);
        let expected = (20_000.0f64 / 2100.0).sqrt();
        assert!((g - expected).abs() < 1e-9);
        assert_eq!(geh_statistic(0.0, 0.0), 0.0);

        let csv = "# comment\nlabel,edge_id,period,vph\nMain_AM,0,1,450\nSide_PM,1,3,300\n";
        let obs = parse_traffic_counts_csv(csv).unwrap();
        assert_eq!(obs.len(), 2);
        assert_eq!(obs[0].edge_id, Some(0));
        assert_eq!(obs[0].period, 1);

        let city = build_grid_city(4, 300.0);
        let demand = generate_demand(
            &city,
            &DemandConfig {
                population: 1_200,
                agent_scale: 2,
                seed: 17,
                ..Default::default()
            },
        )
        .unwrap();
        let ctx = FastEvalContext::build(&city, &demand, SimConfig::default(), None);
        let (_, period_trips) = ctx.evaluate_with_edge_volumes(&city, &TransitNetwork::default());
        let vph = period_trips_to_vph(
            &period_trips,
            crate::meso::road_queues::DEFAULT_CAR_OCCUPANCY,
        );
        // Self-calibration against exact modeled flows must yield GEH == 0.0 and DfT 100% pass!
        let synth_obs: Vec<TrafficCountObs> = (0..city.graph.num_edges())
            .filter(|&e| vph[1][e] > 5.0)
            .take(6)
            .map(|e| TrafficCountObs {
                label: format!("edge_{e}"),
                lon: None,
                lat: None,
                edge_id: Some(e as u32),
                bearing_deg: None,
                period: 1,
                observed_vph: vph[1][e] as f64,
            })
            .collect();
        assert!(!synth_obs.is_empty());
        let rep = evaluate_traffic_calibration(&city, &vph, &synth_obs);
        assert!(
            rep.mean_geh < 1e-6
                && rep.rejected_obs == 0
                && rep.passes_dft_85pct_under_5
                && (rep.r_squared - 1.0).abs() < 1e-6
        );

        // H7 regression: empty / unmatched datasets must NEVER pass validation, and malformed CSV fails!
        assert!(parse_traffic_counts_csv("bad,0,1,wrong\n").is_err());
        let bad_obs = vec![TrafficCountObs {
            label: "missing".into(),
            lon: None,
            lat: None,
            edge_id: Some(u32::MAX),
            bearing_deg: None,
            period: 1,
            observed_vph: 400.0,
        }];
        let empty_rep = evaluate_traffic_calibration(&city, &vph, &bad_obs);
        assert_eq!(empty_rep.count_obs, 0);
        assert_eq!(empty_rep.rejected_obs, 1);
        assert!(!empty_rep.passes_dft_85pct_under_5);
    }

    #[test]
    fn spiess_florian_hyperpath_is_monotone_and_handles_four_parallel_lines() {
        let city = build_grid_city(8, 300.0);
        let a = MetersXY::new(-600.0, 0.0);
        let b = MetersXY::new(600.0, 0.0);

        // 1) Four identical parallel lines (600s headway each) => exact combined F = 4/600,
        //    clock wait = 75s, equal 25% weights across all 4 lines (no 3-slot truncation!)
        let mut net4 = TransitNetwork::default();
        for k in 0..4 {
            let lid = net4
                .add_line_from_waypoints(
                    &city,
                    format!("P{k}"),
                    TransitMode::Bus,
                    &[a, b],
                    false,
                    false,
                    LockState::Proposed,
                    None,
                )
                .unwrap();
            net4.lines[lid.as_usize()].service.peak_headway_s = 600;
        }
        let rn4 = RaptorNetwork::build(&city, &net4, &[]);
        let r4 = rn4.query_one_to_all_with_objective(a, 8 * 3600, RaptorObjective::Clock);
        let j4 = rn4.evaluate_destination(&r4, b).expect("4-line hyperpath");
        assert_eq!(
            j4.legs.len(),
            4,
            "all 4 identical parallel lines must join hyperpath"
        );
        for &w in &j4.leg_weights {
            assert!(
                (w - 0.25).abs() < 0.01,
                "expected 0.25 weight per line, got {:?}",
                j4.leg_weights
            );
        }

        // 2) Monotonicity (H5 regression): adding a 3rd line at a stop ~300m away must NEVER worsen
        //    the optimal cost of two co-located lines!
        let mut net2 = TransitNetwork::default();
        for k in 0..2 {
            let lid = net2
                .add_line_from_waypoints(
                    &city,
                    format!("C{k}"),
                    TransitMode::Bus,
                    &[a, b],
                    false,
                    false,
                    LockState::Proposed,
                    None,
                )
                .unwrap();
            net2.lines[lid.as_usize()].service.peak_headway_s = 600;
        }
        let rn2 = RaptorNetwork::build(&city, &net2, &[]);
        let r2 = rn2.query_one_to_all_with_objective(a, 8 * 3600, RaptorObjective::Clock);
        let j2 = rn2.evaluate_destination(&r2, b).expect("2-line hyperpath");

        let mut net3 = net2.clone();
        let l3 = net3
            .add_line_from_waypoints(
                &city,
                "NearbyFast".into(),
                TransitMode::Metro,
                &[MetersXY::new(-600.0, 300.0), MetersXY::new(600.0, 300.0)],
                false,
                false,
                LockState::Proposed,
                None,
            )
            .unwrap();
        net3.lines[l3.as_usize()].service.peak_headway_s = 600;
        let rn3 = RaptorNetwork::build(&city, &net3, &[]);
        let r3 = rn3.query_one_to_all_with_objective(a, 8 * 3600, RaptorObjective::Clock);
        let j3 = rn3.evaluate_destination(&r3, b).expect("3-line network");
        assert!(
            j3.total_clock_s <= j2.total_clock_s + 1e-3,
            "adding service worsened optimum: 2-line={:.1}s vs 3-line={:.1}s",
            j2.total_clock_s,
            j3.total_clock_s
        );
    }

    #[test]
    fn nested_logit_logsum_welfare_strictly_improves_when_transit_is_added() {
        // 1) Analytic Williams/McFadden Logsum property with full 4-mode nest (including walk + bike
        //    so active_mu genuinely affects the active nest!)
        let (_, _, _, _, ls_no_pt) = common::nested_logit_probs_and_logsum_4mode(
            Some(22.0),
            Some(28.0),
            None,
            Some(19.0),
            0.18,
            0.70,
        );
        let (_, _, p_pt, _, ls_with_pt) = common::nested_logit_probs_and_logsum_4mode(
            Some(22.0),
            Some(28.0),
            Some(16.0),
            Some(19.0),
            0.18,
            0.70,
        );
        assert!(
            p_pt > 0.35,
            "attractive transit must win significant share, got {p_pt}"
        );
        assert!(
            ls_with_pt < ls_no_pt - 1.0,
            "adding attractive transit must strictly lower logsum cost: no_pt={ls_no_pt:.3}, with_pt={ls_with_pt:.3}"
        );

        // 2) FastEval integration: empty network reports ~0 welfare gain on both full & surrogate,
        //    adding trunk Metro yields >0 welfare_gain_min AND >0 daily_welfare_gain_usd,
        //    and scaling SimConfig::value_of_time_usd_per_hr scales monetary CS proportionally!
        let city = build_grid_city(8, 450.0);
        let demand = generate_demand(
            &city,
            &DemandConfig {
                population: 8_000,
                agent_scale: 4,
                seed: 101,
                ..Default::default()
            },
        )
        .unwrap();
        let ctx = FastEvalContext::build(&city, &demand, SimConfig::default(), None);
        let empty = TransitNetwork::default();
        let m_base = ctx.evaluate(&city, &empty);
        let m_base_surr = ctx.evaluate_surrogate(&city, &empty);
        assert!(m_base.welfare_gain_min.abs() < 1e-3);
        assert!(m_base.daily_welfare_gain_usd.abs() < 1e-2);
        assert!(m_base_surr.welfare_gain_min.abs() < 1e-3);

        let mut net = TransitNetwork::default();
        net.add_line_from_waypoints(
            &city,
            "M1".into(),
            TransitMode::Metro,
            &[
                MetersXY::new(-1400.0, 0.0),
                MetersXY::new(0.0, 0.0),
                MetersXY::new(1400.0, 0.0),
            ],
            false,
            false,
            LockState::Proposed,
            None,
        );
        let m_pt = ctx.evaluate(&city, &net);
        assert!(
            m_pt.welfare_gain_min > 0.05,
            "adding trunk Metro must yield strictly positive Logsum welfare gain, got {:.4} min",
            m_pt.welfare_gain_min
        );
        assert!(
            m_pt.daily_welfare_gain_usd > 1_000.0,
            "adding trunk Metro must yield strictly positive monetary CS, got ${:.1}/day",
            m_pt.daily_welfare_gain_usd
        );

        // 3) Negative baseline logsum regression (H2): small theta makes composite cost negative,
        //    yet welfare_gain_min and daily_welfare_gain_usd must remain strictly positive on BOTH
        //    full and surrogate evaluations!
        let mut low_theta_cfg = SimConfig::default();
        low_theta_cfg.mnl_theta_per_min = 0.025;
        let ctx_neg = FastEvalContext::build(&city, &demand, low_theta_cfg, None);
        assert!(
            ctx_neg.baseline_avg_logsum_cost_min.unwrap() < 0.0,
            "test fixture must exercise a negative baseline logsum"
        );
        let m_neg = ctx_neg.evaluate(&city, &net);
        let m_neg_surr = ctx_neg.evaluate_surrogate(&city, &net);
        assert!(
            m_neg.welfare_gain_min > 0.5 && m_neg.daily_welfare_gain_usd > 0.0,
            "negative baseline logsum must still produce positive full welfare gain: min={}, usd={}",
            m_neg.welfare_gain_min,
            m_neg.daily_welfare_gain_usd
        );
        assert!(
            m_neg_surr.welfare_gain_min > 0.5 && m_neg_surr.daily_welfare_gain_usd > 0.0,
            "negative baseline logsum must still produce positive surrogate welfare gain: min={}, usd={}",
            m_neg_surr.welfare_gain_min,
            m_neg_surr.daily_welfare_gain_usd
        );

        // 4) Disconnected OD -> newly connected by Metro regression (H1/M4): connecting previously
        //    unreachable trips must yield strictly POSITIVE welfare gain, never negative!
        let mut island_city = build_grid_city(6, 500.0);
        // Sever all edges crossing between left half (x < 0) and right half (x >= 0)
        for e in 0..island_city.graph.num_edges() {
            let sx = island_city.graph.node_xy[island_city.graph.edge_sources[e].as_usize()].x;
            let tx = island_city.graph.node_xy[island_city.graph.edge_targets[e].as_usize()].x;
            if (sx < 0.0) != (tx < 0.0) {
                island_city.graph.edge_access[e] = core_types::AccessMask::empty();
            }
        }
        let mut isl_demand = generate_demand(
            &island_city,
            &DemandConfig {
                population: 2_000,
                agent_scale: 4,
                seed: 7,
                ..Default::default()
            },
        )
        .unwrap();
        // Force trips across the severed river between left-most and right-most nodes
        let left_node = (0..island_city.graph.num_nodes())
            .min_by(|&a, &b| {
                island_city.graph.node_xy[a]
                    .x
                    .total_cmp(&island_city.graph.node_xy[b].x)
            })
            .unwrap();
        let right_node = (0..island_city.graph.num_nodes())
            .max_by(|&a, &b| {
                island_city.graph.node_xy[a]
                    .x
                    .total_cmp(&island_city.graph.node_xy[b].x)
            })
            .unwrap();
        let n_tr = isl_demand.trips.len();
        for i in 0..n_tr {
            if i % 2 == 0 {
                isl_demand.trips.origin_node[i] = NodeId::new(left_node as u32);
                isl_demand.trips.dest_node[i] = NodeId::new(right_node as u32);
                isl_demand.trips.origin_zone[i] = 0;
                isl_demand.trips.dest_zone[i] = 1;
            } else {
                isl_demand.trips.origin_node[i] = NodeId::new(left_node as u32);
                isl_demand.trips.dest_node[i] = NodeId::new(left_node as u32);
                isl_demand.trips.origin_zone[i] = 0;
                isl_demand.trips.dest_zone[i] = 0;
            }
        }
        let isl_ctx = FastEvalContext::build(&island_city, &isl_demand, SimConfig::default(), None);
        let mut bridge_metro = TransitNetwork::default();
        bridge_metro.add_line_from_waypoints(
            &island_city,
            "M1 Bridge".into(),
            TransitMode::Metro,
            &[
                island_city.graph.node_xy[left_node],
                island_city.graph.node_xy[right_node],
            ],
            false,
            false,
            LockState::Proposed,
            None,
        );
        let m_bridge = isl_ctx.evaluate(&island_city, &bridge_metro);
        assert!(
            m_bridge.welfare_gain_min > 10.0 && m_bridge.daily_welfare_gain_usd > 0.0,
            "connecting unreachable island trips via Metro must increase welfare, got min={}, usd={}",
            m_bridge.welfare_gain_min,
            m_bridge.daily_welfare_gain_usd
        );
    }
}
