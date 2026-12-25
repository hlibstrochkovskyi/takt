//! Public transport of a city: lines, stops and depots, where they can run, and whether they can
//! be built.

mod auto_line;
pub mod error;
pub mod gtfs;
mod line;
pub mod metro_profile;
pub mod modes;
pub mod network;
mod street_routing;
pub mod validator;

pub use auto_line::{precompute_auto_spaced_line, PrecomputedLineTemplate};
pub use error::TransitError;
pub use gtfs::{import_gtfs_zip, GtfsImport};
pub use line::{LockState, ServiceProfile, Station, TransitLine};
pub use metro_profile::{
    segment_intersection_2d, solve_metro_vertical_profile, MetroVerticalProfile, ProfileSample,
    StationProfilePoint, TunnelRegime,
};
pub use modes::{
    kinematic_segment_time_s, station_vertical_access_s, station_vertical_egress_s, ModeSpec,
    TransitMode, ESCALATOR_VERTICAL_SPEED_MPS,
};
pub use network::{estimate_depot_land_multiplier, Depot, TransferLink, TransitNetwork};
pub use street_routing::{compute_surface_scc_mask, route_surface_edges, snap_to_road_node};
pub use validator::{validate_transit_network, EngineeringIssue, IssueSeverity, ValidationReport};

#[cfg(test)]
mod tests {
    use super::*;
    use core_types::synthetic::{build_grid_city, build_river_city, build_steep_hill_city};
    use core_types::MetersXY;

    #[test]
    fn metro_profile_obeys_4pct_grade_on_steep_hill_and_clears_river() {
        let hill = build_steep_hill_city();
        let pts = vec![
            MetersXY::new(-500.0, 0.0),
            MetersXY::new(0.0, 0.0),
            MetersXY::new(500.0, 0.0),
        ];
        let prof = solve_metro_vertical_profile(&hill, &pts, None, &[]);
        assert!(
            prof.max_grade_pct <= 4.05,
            "metro grade must stay <=4.0%, got {}",
            prof.max_grade_pct
        );
        // Under the +80m central hill crest, the tunnel must go deep!
        assert!(
            prof.max_depth_m > 30.0,
            "tunnel under steep hill must go deep, got {}",
            prof.max_depth_m
        );
        // Deep center station must have significantly longer escalator access time than shallow ends
        assert!(prof.stations[1].vertical_access_s > prof.stations[0].vertical_access_s + 30.0);

        let river = build_river_city();
        let rpts = vec![MetersXY::new(-400.0, 0.0), MetersXY::new(400.0, 0.0)];
        let rprof = solve_metro_vertical_profile(&river, &rpts, None, &[]);
        assert!(rprof.water_crossing_length_m >= 120.0);
        // Must satisfy >= 22m riverbed clearance under water
        let under_water_min_depth = rprof
            .samples
            .iter()
            .filter(|s| s.under_water)
            .map(|s| s.depth_m)
            .fold(f32::INFINITY, f32::min);
        assert!(
            under_water_min_depth >= 21.5,
            "river cover too shallow: {under_water_min_depth}"
        );
    }

    #[test]
    fn validator_flags_steep_tram_and_metro_vertical_separation() {
        let hill = build_steep_hill_city();
        let mut net = TransitNetwork::default();
        net.add_line_from_waypoints(
            &hill,
            "Hill Tram".into(),
            TransitMode::Tram,
            &[MetersXY::new(-400.0, 0.0), MetersXY::new(0.0, 0.0)],
            true,
            true,
            LockState::Proposed,
            None,
        );
        let rep = validate_transit_network(&hill, &net);
        assert!(
            rep.issues
                .iter()
                .any(|i| i.code == "SURFACE_GRADE_EXCEEDED"),
            "expected SURFACE_GRADE_EXCEEDED on 12% hill tram, got {:?}",
            rep.issues
        );

        // Two intersecting Metro lines auto-separate vertically by >= 8m so no METRO_VERTICAL_CLASH!
        let grid = build_grid_city(8, 300.0);
        let mut mnet = TransitNetwork::default();
        mnet.add_depot(
            &grid,
            "North Yard".into(),
            TransitMode::Metro,
            MetersXY::new(-900.0, 900.0),
            30,
        );
        mnet.add_line_from_waypoints(
            &grid,
            "M1".into(),
            TransitMode::Metro,
            &[
                MetersXY::new(-900.0, 0.0),
                MetersXY::new(0.0, 0.0),
                MetersXY::new(900.0, 0.0),
            ],
            false,
            false,
            LockState::Proposed,
            None,
        );
        mnet.add_line_from_waypoints(
            &grid,
            "M2".into(),
            TransitMode::Metro,
            &[
                MetersXY::new(0.0, -900.0),
                MetersXY::new(0.0, 0.0),
                MetersXY::new(0.0, 900.0),
            ],
            false,
            false,
            LockState::Proposed,
            None,
        );
        let mrep = validate_transit_network(&grid, &mnet);
        assert!(
            !mrep.issues.iter().any(|i| i.code == "METRO_VERTICAL_CLASH"),
            "auto-separated metro lines should not clash: {:?}",
            mrep.issues
        );
        assert!(mrep.transfers_or_ic_ok(&mnet));
    }

    #[test]
    fn regression_midspan_metro_crossing_and_sharp_deflection_curve() {
        let grid = build_grid_city(10, 300.0);
        let mut net = TransitNetwork::default();
        net.add_depot(
            &grid,
            "Yard".into(),
            TransitMode::Metro,
            MetersXY::new(-1200.0, 1200.0),
            30,
        );
        // M1 runs West->East along y=0 (stations at x=-1000 and x=+1000; NO station near x=0!)
        net.add_line_from_waypoints(
            &grid,
            "M1".into(),
            TransitMode::Metro,
            &[MetersXY::new(-1000.0, 0.0), MetersXY::new(1000.0, 0.0)],
            false,
            false,
            LockState::Proposed,
            None,
        );
        // M2 crosses M1 strictly MID-SPAN at (0, 0) (stations at y=-1000 and y=+1000)
        net.add_line_from_waypoints(
            &grid,
            "M2".into(),
            TransitMode::Metro,
            &[MetersXY::new(0.0, -1000.0), MetersXY::new(0.0, 1000.0)],
            false,
            false,
            LockState::Proposed,
            None,
        );
        let rep = validate_transit_network(&grid, &net);
        assert!(
            !rep.issues.iter().any(|i| i.code == "METRO_VERTICAL_CLASH"),
            "mid-span crossing metro lines must auto-separate >= 7m: {:?}",
            rep.issues
        );

        // Sharp 90-deg kink on short 300m chords gives R_max = 150m < 250m -> MUST trigger METRO_SHARP_CURVE
        let mut kink_net = TransitNetwork::default();
        kink_net.add_line_from_waypoints(
            &grid,
            "M-Kink".into(),
            TransitMode::Metro,
            &[
                MetersXY::new(-300.0, 0.0),
                MetersXY::new(0.0, 0.0),
                MetersXY::new(0.0, 300.0),
            ],
            false,
            false,
            LockState::Proposed,
            None,
        );
        let krep = validate_transit_network(&grid, &kink_net);
        assert!(
            krep.issues.iter().any(|i| i.code == "METRO_SHARP_CURVE"),
            "expected METRO_SHARP_CURVE on 90-deg 300m kink, got {:?}",
            krep.issues
        );

        // Chord-based surface curvature ignores 2m OSM micro-kinks on a straight arterial
        // while still catching genuine acute hairpins.
        let micro_kink = vec![
            MetersXY::new(0.0, 0.0),
            MetersXY::new(40.0, 0.0),
            MetersXY::new(42.0, 1.0),
            MetersXY::new(44.0, 0.0),
            MetersXY::new(90.0, 0.0),
        ];
        let (r_kink, _) = validator::min_surface_chord_radius_m(&micro_kink, 30.0);
        assert!(
            r_kink > 100.0,
            "2m OSM micro-kink must not produce a fake tight radius, got {r_kink:.1}m"
        );
        let hairpin = vec![
            MetersXY::new(0.0, 0.0),
            MetersXY::new(50.0, 0.0),
            MetersXY::new(50.0, 4.0),
            MetersXY::new(0.0, 4.0),
        ];
        let (r_hairpin, _) = validator::min_surface_chord_radius_m(&hairpin, 30.0);
        assert!(
            r_hairpin < 10.0,
            "genuine hairpin turn must be flagged (<10m), got {r_hairpin:.1}m"
        );
        // Exact collinear 180-degree reversal must return ~0m (regression for f32::tan(pi/2) overflow!)
        let exact_u_turn = vec![
            MetersXY::new(0.0, 0.0),
            MetersXY::new(60.0, 0.0),
            MetersXY::new(0.0, 0.0),
        ];
        let (r_uturn, _) = validator::min_surface_chord_radius_m(&exact_u_turn, 30.0);
        assert!(
            r_uturn < 1.0,
            "exact 180-deg collinear reversal must report <1m radius, got {r_uturn:.1}m"
        );
    }

    #[test]
    fn regression_precomputed_metro_parallel_clearance_and_mismatched_template_guard() {
        let grid = build_grid_city(12, 300.0);
        let tpl_a = precompute_auto_spaced_line(
            &grid,
            TransitMode::Metro,
            &[MetersXY::new(-1200.0, 0.0), MetersXY::new(1200.0, 0.0)],
            None,
            None,
        )
        .expect("metro template A");
        let tpl_b = precompute_auto_spaced_line(
            &grid,
            TransitMode::Metro,
            &[MetersXY::new(-800.0, 5.0), MetersXY::new(800.0, 5.0)],
            None,
            None,
        )
        .expect("metro template B");

        let mut net = TransitNetwork::default();
        assert!(net
            .add_precomputed_line(
                &grid,
                "M1".into(),
                &tpl_a,
                false,
                false,
                LockState::Proposed,
                None,
                None,
            )
            .is_some());
        assert!(net
            .add_precomputed_line(
                &grid,
                "M2".into(),
                &tpl_b,
                false,
                false,
                LockState::Proposed,
                None,
                None,
            )
            .is_some());
        // Stagger the stations by 400 m so only the parallel-tunnel guard can
        // supply clearance. The crossing validator cannot detect parallel lines.
        let upper = net.lines[0].metro_profile.as_ref().unwrap();
        let lower = net.lines[1].metro_profile.as_ref().unwrap();
        assert!(!lower.samples.is_empty());
        for sample in &lower.samples {
            let nearest = upper
                .samples
                .iter()
                .min_by(|a, b| (a.x - sample.x).abs().total_cmp(&(b.x - sample.x).abs()))
                .unwrap();
            assert!(nearest.tunnel_z_m - sample.tunnel_z_m >= 8.49);
        }

        // Mismatched template arrays must fail BEFORE mutating stops or lines
        let stops_before = net.stops.len();
        let lines_before = net.lines.len();
        let mut bad_tpl = tpl_a.clone();
        bad_tpl.stop_nodes.pop();
        assert!(net
            .add_precomputed_line(
                &grid,
                "M-Bad".into(),
                &bad_tpl,
                false,
                false,
                LockState::Proposed,
                None,
                None,
            )
            .is_none());
        assert_eq!(net.stops.len(), stops_before);
        assert_eq!(net.lines.len(), lines_before);
    }

    #[test]
    fn regression_round_trip_metrics_and_oneway_reverse_circuity_rejection() {
        let mut city = build_grid_city(6, 400.0);
        let g = &mut city.graph;
        // A westbound bus on row 0 has to detour through row 1.
        let min_y = g.node_xy.iter().map(|p| p.y).fold(f32::INFINITY, f32::min);
        for ei in 0..g.num_edges() {
            let u = g.edge_sources[ei].as_usize();
            let v = g.edge_targets[ei].as_usize();
            if (g.node_xy[u].y - min_y).abs() < 1.0
                && (g.node_xy[v].y - min_y).abs() < 1.0
                && g.node_xy[v].x < g.node_xy[u].x
            {
                g.edge_access[ei] = core_types::AccessMask::WALK;
            }
        }
        let anchors = [MetersXY::new(-1000.0, min_y), MetersXY::new(1000.0, min_y)];
        assert!(
            precompute_auto_spaced_line(&city, TransitMode::Bus, &anchors, None, None).is_none()
        );
        // Manual lines are allowed, but must pay for the actual return trip.
        let mut net = TransitNetwork::default();
        net.add_line_from_waypoints(
            &city,
            "B1".into(),
            TransitMode::Bus,
            &anchors,
            false,
            false,
            LockState::Proposed,
            None,
        )
        .unwrap();
        let line = &mut net.lines[0];
        line.service.peak_headway_s = 90;
        assert_eq!(line.one_way_length_m(&city, &net.stops), 2000.0);
        assert_eq!(line.round_trip_length_m(&city, &net.stops), 4800.0);
        let rt = line.round_trip_free_flow_time_s(&city, &net.stops);
        let doubled = 2.0 * line.free_flow_one_way_time_s(&city, &net.stops);
        assert!(rt > doubled);
        let fleet = line.fleet_requirement_from_round_trip(rt).1;
        assert!(fleet > line.fleet_requirement_from_round_trip(doubled).1);
        let depot = net.add_depot_raw(
            &city,
            "Depot".into(),
            TransitMode::Bus,
            anchors[0],
            fleet - 1,
            true,
        );
        net.lines[0].depot_id = Some(depot);
        assert!(validate_transit_network(&city, &net)
            .issues
            .iter()
            .any(|e| e.code == "DEPOT_OVER_CAPACITY"));
        net.depots[0].capacity_vehicles = fleet;
        assert!(!validate_transit_network(&city, &net)
            .issues
            .iter()
            .any(|e| e.code == "DEPOT_OVER_CAPACITY"));
    }

    #[test]
    fn park_and_ride_is_consistent_for_manual_and_cached_termini() {
        let city = build_grid_city(11, 400.0);
        let pts = [
            MetersXY::new(0.0, 0.0),
            MetersXY::new(1600.0, 0.0),
            MetersXY::new(2000.0, 0.0),
        ];
        let mut net = TransitNetwork {
            park_and_ride_enabled: true,
            ..Default::default()
        };
        net.add_line_from_waypoints(
            &city,
            "M1".into(),
            TransitMode::Metro,
            &pts,
            false,
            false,
            LockState::ManualLocked,
            None,
        )
        .unwrap();
        let tpl = precompute_auto_spaced_line(&city, TransitMode::Metro, &pts, None, None).unwrap();
        net.add_precomputed_line(
            &city,
            "M2".into(),
            &tpl,
            false,
            false,
            LockState::Proposed,
            None,
            None,
        )
        .unwrap();
        let flags = |net: &TransitNetwork| {
            net.stops
                .iter()
                .map(|s| s.is_park_and_ride)
                .collect::<Vec<_>>()
        };
        let original = flags(&net);
        assert_eq!(&original[..3], &[false, false, true]);
        assert_eq!(original.iter().filter(|&&b| b).count(), 2);
        net.park_and_ride_enabled = false;
        net.sync_park_and_ride_stops(pts[0]);
        assert!(flags(&net).iter().all(|&b| !b));
        net.park_and_ride_enabled = true;
        net.sync_park_and_ride_stops(pts[0]);
        assert_eq!(flags(&net), original);
    }

    #[test]
    fn divided_oneway_boulevard_pairs_inbound_platforms_and_validates_cleanly() {
        // 8x6 grid with 120m spacing: row 2 (eastbound) & row 3 (westbound) form a divided 120m
        // one-way boulevard couplet crossed by 2-way north-south cross streets!
        let mut city = build_grid_city(8, 120.0);
        let g = &mut city.graph;
        let mut ys: Vec<f32> = g.node_xy.iter().map(|p| p.y).collect();
        ys.sort_by(|a, b| a.total_cmp(b));
        ys.dedup_by(|a, b| (*a - *b).abs() < 1.0);
        let y_eb = ys[2];
        let y_wb = ys[3];
        for ei in 0..g.num_edges() {
            let u = g.edge_sources[ei].as_usize();
            let v = g.edge_targets[ei].as_usize();
            let same_eb =
                (g.node_xy[u].y - y_eb).abs() < 1.0 && (g.node_xy[v].y - y_eb).abs() < 1.0;
            let same_wb =
                (g.node_xy[u].y - y_wb).abs() < 1.0 && (g.node_xy[v].y - y_wb).abs() < 1.0;
            if (same_eb && g.node_xy[v].x < g.node_xy[u].x)
                || (same_wb && g.node_xy[v].x > g.node_xy[u].x)
            {
                g.edge_access[ei] = core_types::AccessMask::WALK;
                g.edge_twins[ei] = core_types::EdgeId::INVALID;
                // Also clear twin pointer on the surviving opposite edge
                for ej in g.outgoing_edge_range(core_types::NodeId::new(v as u32)) {
                    if g.edge_targets[ej] == core_types::NodeId::new(u as u32) {
                        g.edge_twins[ej] = core_types::EdgeId::INVALID;
                    }
                }
            }
        }
        let min_x = g.node_xy.iter().map(|p| p.x).fold(f32::INFINITY, f32::min);
        let max_x = g
            .node_xy
            .iter()
            .map(|p| p.x)
            .fold(f32::NEG_INFINITY, f32::max);
        let anchors = [MetersXY::new(min_x, y_eb), MetersXY::new(max_x, y_eb)];
        let tpl = precompute_auto_spaced_line(&city, TransitMode::Bus, &anchors, None, None)
            .expect("120m divided boulevard couplet must route cleanly");
        assert!(tpl.reverse_stop_nodes.len() >= 2);
        let mut net = TransitNetwork::default();
        let lid = net
            .add_precomputed_line(
                &city,
                "Couplet B1".into(),
                &tpl,
                false,
                false,
                LockState::Proposed,
                None,
                None,
            )
            .expect("precomputed couplet line should insert");
        let depot = net.add_depot_raw(&city, "D1".into(), TransitMode::Bus, anchors[0], 50, false);
        net.lines[lid.as_usize()].depot_id = Some(depot);
        let report = validate_transit_network(&city, &net);
        assert!(
            !report
                .issues
                .iter()
                .any(|i| i.code == "SURFACE_DISCONNECTED_ROUTE"),
            "paired inbound platforms must satisfy strict surface chain validation: {:?}",
            report.issues
        );
        assert_eq!(
            report.error_count, 0,
            "expected 0 errors, got {:?}",
            report.issues
        );
    }

    #[test]
    fn manual_snapping_stays_local_and_malformed_timetable_does_not_panic() {
        let mut city = build_grid_city(6, 100.0);
        // Mark row 0 as Primary arterial and rows 1..5 as Residential
        let min_y = city
            .graph
            .node_xy
            .iter()
            .map(|p| p.y)
            .fold(f32::INFINITY, f32::min);
        for ei in 0..city.graph.num_edges() {
            let u = city.graph.edge_sources[ei].as_usize();
            let v = city.graph.edge_targets[ei].as_usize();
            if (city.graph.node_xy[u].y - min_y).abs() < 1.0
                && (city.graph.node_xy[v].y - min_y).abs() < 1.0
            {
                city.graph.edge_road_class[ei] = core_types::RoadClass::Primary;
            } else {
                city.graph.edge_road_class[ei] = core_types::RoadClass::Residential;
            }
        }
        // Place manual bus stops on row 2 (200m away from row 0 arterial)
        let target_y = min_y + 200.0;
        let min_x = city
            .graph
            .node_xy
            .iter()
            .map(|p| p.x)
            .fold(f32::INFINITY, f32::min);
        let mut net = TransitNetwork::default();
        let lid = net
            .add_line_from_waypoints(
                &city,
                "Local B1".into(),
                TransitMode::Bus,
                &[
                    MetersXY::new(min_x, target_y),
                    MetersXY::new(min_x + 300.0, target_y),
                ],
                false,
                false,
                LockState::ManualLocked,
                None,
            )
            .expect("manual residential bus should snap locally");
        // Must NOT have been dragged 200m onto row 0 arterial!
        for &sid in &net.lines[lid.as_usize()].forward_stops {
            let nd = net.stops[sid.as_usize()].snapped_node.as_usize();
            assert!(
                (city.graph.node_xy[nd].y - target_y).abs() < 5.0,
                "manual stop should stay on residential street, got y={}",
                city.graph.node_xy[nd].y
            );
        }
        // Inject a malformed longer timetable run; direction_times_s must not panic!
        net.lines[lid.as_usize()]
            .timetable
            .push(vec![[100, 100], [200, 200], [300, 300]]);
        let times = net.lines[lid.as_usize()].direction_times_s(&city, &net.stops, false, |_| 0.0);
        assert_eq!(times.len(), 2);
    }

    #[test]
    fn validator_checks_inbound_spacing_normalizes_terminal_90deg_and_keeps_metro_anchors() {
        // 1. Metro anchor at 0m must NOT be overwritten when second anchor is 150m away
        let city = build_grid_city(6, 300.0);
        let metro_tpl = precompute_auto_spaced_line(
            &city,
            TransitMode::Metro,
            &[
                MetersXY::new(0.0, 0.0),
                MetersXY::new(150.0, 0.0),
                MetersXY::new(1000.0, 0.0),
            ],
            None,
            None,
        )
        .expect("metro template");
        assert!(
            metro_tpl.stop_xy[0].distance_to(MetersXY::new(0.0, 0.0)) < 1.0,
            "start anchor must be preserved, got {:?}",
            metro_tpl.stop_xy
        );

        // 2. Ordinary 90° turn 20m from terminus must normalize to ~15m (warning, NOT 10m hard error)
        let poly_90_near_end = vec![
            MetersXY::new(0.0, 0.0),
            MetersXY::new(20.0, 0.0),
            MetersXY::new(20.0, 120.0),
        ];
        let (r_term, _) = crate::validator::min_surface_chord_radius_m(&poly_90_near_end, 30.0);
        assert!(
            r_term >= crate::validator::surface_hard_curve_error_radius_m(TransitMode::Tram),
            "ordinary 90° turn 20m from terminus must not become a hard error: r={r_term:.1}m"
        );

        // 3. Inbound platform spacing issues must be checked independently of outbound stops
        let mut net = TransitNetwork::default();
        let lid = net
            .add_line_from_waypoints(
                &city,
                "Split B1".into(),
                TransitMode::Bus,
                &[city.graph.node_xy[0], city.graph.node_xy[3]],
                false,
                false,
                LockState::Proposed,
                None,
            )
            .unwrap();
        let depot = net.add_depot_raw(
            &city,
            "D1".into(),
            TransitMode::Bus,
            city.graph.node_xy[0],
            50,
            false,
        );
        net.lines[lid.as_usize()].depot_id = Some(depot);
        // Inject a tightly spaced inbound intermediate stop (80m apart < 0.75 * 220m)
        let close_sid = core_types::StopId::new(net.stops.len() as u32);
        let p0 = net.stops[net.lines[lid.as_usize()].reverse_stops[0].as_usize()].xy;
        net.stops.push(Station {
            id: close_sid,
            name: "Split B1 #R2".into(),
            xy: MetersXY::new(p0.x - 80.0, p0.y),
            surface_elev_m: 0.0,
            platform_elev_m: 0.0,
            snapped_node: net.stops[0].snapped_node,
            mode: TransitMode::Bus,
            vertical_access_s: 15.0,
            is_park_and_ride: false,
        });
        net.lines[lid.as_usize()].reverse_stops.insert(1, close_sid);
        let rep = validate_transit_network(&city, &net);
        assert!(
            rep.issues
                .iter()
                .any(|i| i.code == "STATIONS_TOO_CLOSE" && i.message.contains("(inbound)")),
            "expected inbound STATIONS_TOO_CLOSE warning, got {:?}",
            rep.issues
        );
    }

    #[test]
    fn sibling_lines_get_distinct_mode_shades_and_reuse_freed_colors() {
        let city = build_grid_city(6, 300.0);
        let a = city.graph.node_xy[0];
        let b = city.graph.node_xy[4];
        let mut net = TransitNetwork::default();

        for i in 0..4 {
            net.add_line_from_waypoints(
                &city,
                format!("B{}", i + 1),
                TransitMode::Bus,
                &[a, b],
                false,
                false,
                LockState::Proposed,
                None,
            )
            .unwrap();
        }
        let palette = TransitMode::Bus.color_palette();
        assert_eq!(net.lines[0].color, palette[0]);
        assert_eq!(net.lines[1].color, palette[1]);
        assert_eq!(net.lines[2].color, palette[2]);
        assert_eq!(net.lines[3].color, palette[3]);

        // Removing the first line frees palette[0], so the next added Bus reuses it without colliding
        net.lines.remove(0);
        net.add_line_from_waypoints(
            &city,
            "B5".into(),
            TransitMode::Bus,
            &[a, b],
            false,
            false,
            LockState::Proposed,
            None,
        )
        .unwrap();
        assert_eq!(net.lines.last().unwrap().color, palette[0]);

        // Adding a BRT starts cleanly at BRT's palette[0], independent of Bus lines
        net.add_line_from_waypoints(
            &city,
            "BRT1".into(),
            TransitMode::Brt,
            &[a, b],
            true,
            true,
            LockState::Proposed,
            None,
        )
        .unwrap();
        assert_eq!(
            net.lines.last().unwrap().color,
            TransitMode::Brt.default_color()
        );
    }

    trait Helper {
        fn transfers_or_ic_ok(&self, net: &TransitNetwork) -> bool;
    }
    impl Helper for ValidationReport {
        fn transfers_or_ic_ok(&self, net: &TransitNetwork) -> bool {
            net.transfers.iter().any(|t| t.is_metro_interchange)
        }
    }
}
