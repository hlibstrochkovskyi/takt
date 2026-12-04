pub mod error;
pub mod gtfs_import;
pub mod metro_profile;
pub mod modes;
pub mod network;
pub mod validator;

pub use error::TransitError;
pub use gtfs_import::import_gtfs_zip;
pub use metro_profile::{
    solve_metro_vertical_profile, MetroVerticalProfile, ProfileSample, StationProfilePoint,
    TunnelRegime,
};
pub use modes::{kinematic_segment_time_s, station_vertical_access_s, ModeSpec, TransitMode};
pub use network::{
    estimate_depot_land_multiplier, route_surface_edges, snap_to_road_node, Depot, LockState,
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

    trait Helper {
        fn transfers_or_ic_ok(&self, net: &TransitNetwork) -> bool;
    }
    impl Helper for ValidationReport {
        fn transfers_or_ic_ok(&self, net: &TransitNetwork) -> bool {
            net.transfers.iter().any(|t| t.is_metro_interchange)
        }
    }
}
