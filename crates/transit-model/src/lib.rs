pub mod error;
pub mod gtfs_import;
pub mod metro_profile;
pub mod modes;
pub mod network;
pub mod validator;

pub use error::TransitError;
pub use gtfs_import::import_gtfs_zip;
pub use metro_profile::{
    segment_intersection_2d, solve_metro_vertical_profile,
    solve_metro_vertical_profile_with_crossings, MetroVerticalProfile, ProfileSample,
    StationProfilePoint, TunnelRegime,
};
pub use modes::{
    kinematic_segment_time_s, station_vertical_access_s, station_vertical_egress_s, ModeSpec,
    TransitMode, ESCALATOR_VERTICAL_SPEED_MPS,
};
pub use network::{
    compute_surface_scc_mask, estimate_depot_land_multiplier, precompute_auto_spaced_line,
    route_surface_edges, snap_to_road_node, Depot, LockState, PrecomputedLineTemplate,
    ServiceProfile, Station, TransferLink, TransitLine, TransitNetwork,
};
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
        let prof = solve_metro_vertical_profile(&hill, &pts, None);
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
        let rprof = solve_metro_vertical_profile(&river, &rpts, None);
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
            rep.issues.iter().any(|i| i.code == "SURFACE_GRADE_EXCEEDED"),
            "expected SURFACE_GRADE_EXCEEDED on 12% hill tram, got {:?}",
            rep.issues
        );

        // Two intersecting Metro lines auto-separate vertically by >= 8m so no METRO_VERTICAL_CLASH!
        let grid = build_grid_city(8, 300.0);
        let mut mnet = TransitNetwork::default();
        mnet.add_depot(&grid, "North Yard".into(), TransitMode::Metro, MetersXY::new(-900.0, 900.0), 30);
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

    trait Helper {
        fn transfers_or_ic_ok(&self, net: &TransitNetwork) -> bool;
    }
    impl Helper for ValidationReport {
        fn transfers_or_ic_ok(&self, net: &TransitNetwork) -> bool {
            net.transfers.iter().any(|t| t.is_metro_interchange)
        }
    }
}
