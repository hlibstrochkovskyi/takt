pub mod connectivity;
pub mod error;
pub mod geo;
pub mod graph;
pub mod ids;
pub mod junction;
pub mod synthetic;
pub mod units;
pub mod world;

pub use error::CoreError;
pub use geo::{BBox, LocalProj, LonLat, MetersXY};
pub use graph::{
    build_csr_graph, AccessMask, EdgeFlags, EdgeGeometry, NodeFlags, RawDirectedEdge, RoadClass,
    RoadGraph, TurnRestriction,
};
pub use ids::{
    AgentId, BuildingId, DepotId, EdgeId, GatewayId, LineId, NodeId, PoiId, ScenarioId, StopId,
    WaterId,
};
pub use junction::JunctionTopology;
pub use units::{Currency, GradePct, Meters, Passengers, Seconds, SpeedMps};
pub use world::{
    BuildingRecord, BuildingUse, CityMeta, CityWorld, DemGrid, GatewayPortal, InferenceTier,
    PoiKind, PoiRecord, StageTiming, WaterBody,
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geo::{min_curve_radius_m, point_in_polygon, polygon_area_and_centroid};
    use crate::synthetic::{build_grid_city, build_river_city, build_steep_hill_city};

    #[test]
    fn local_proj_roundtrip_and_bbox_area() {
        let bbox = BBox::new(14.38, 50.06, 14.48, 50.11).unwrap();
        let proj = LocalProj::from_origin(bbox.center());
        let p = LonLat::new(14.45, 50.09);
        let xy = proj.to_local(p);
        let back = proj.to_lon_lat(xy);
        assert!((back.lon - p.lon).abs() < 1e-6);
        assert!((back.lat - p.lat).abs() < 1e-6);

        let area = bbox.area_km2();
        // ~7.15 km x 5.56 km ≈ 39.8 km² at lat 50°
        assert!(area > 38.0 && area < 42.0, "unexpected area: {area}");

        let expanded = bbox.expand_meters(500.0);
        assert!(expanded.area_km2() > area);
    }

    #[test]
    fn dem_bilinear_interpolation_and_slope() {
        // Linear ramp: z = 10 + 0.10 * x (exact 10% eastbound slope)
        let cols = 10u32;
        let rows = 10u32;
        let cell = 20.0f32;
        let mut data = Vec::with_capacity((cols * rows) as usize);
        for _r in 0..rows {
            for c in 0..cols {
                let x = (c as f32) * cell;
                data.push(10.0 + 0.10 * x);
            }
        }
        let dem = DemGrid::new(0.0, 0.0, cell, cols, rows, data).unwrap();
        let z = dem.sample(MetersXY::new(55.0, 42.0));
        assert!((z - 15.5).abs() < 1e-3, "got {z}");
        let slope = dem.sample_slope_pct(MetersXY::new(80.0, 80.0));
        assert!((slope - 10.0).abs() < 1e-2, "got {slope}");
    }

    #[test]
    fn polygon_helpers_and_curve_radius() {
        let sq = vec![
            MetersXY::new(0.0, 0.0),
            MetersXY::new(10.0, 0.0),
            MetersXY::new(10.0, 20.0),
            MetersXY::new(0.0, 20.0),
        ];
        let (area, centroid) = polygon_area_and_centroid(&sq);
        assert!((area - 200.0).abs() < 1e-3);
        assert!((centroid.x - 5.0).abs() < 1e-3);
        assert!((centroid.y - 10.0).abs() < 1e-3);
        assert!(point_in_polygon(MetersXY::new(5.0, 5.0), &sq));
        assert!(!point_in_polygon(MetersXY::new(15.0, 5.0), &sq));

        // 3 points on a circle of radius 100m
        let pts = vec![
            MetersXY::new(100.0, 0.0),
            MetersXY::new(0.0, 100.0),
            MetersXY::new(-100.0, 0.0),
        ];
        let r = min_curve_radius_m(&pts);
        assert!((r - 100.0).abs() < 0.1, "got {r}");
    }

    #[test]
    fn synthetic_cities_pass_invariants() {
        let grid = build_grid_city(6, 200.0);
        grid.validate().unwrap();
        assert_eq!(grid.graph.num_nodes(), 36);
        assert!(grid.graph.num_edges() > 100);
        assert!(!grid.gateways.is_empty());

        let hill = build_steep_hill_city();
        hill.validate().unwrap();
        let max_g = hill
            .graph
            .edge_max_grade_pct
            .iter()
            .copied()
            .fold(0.0f32, f32::max);
        assert!(
            max_g > 8.0,
            "steep hill should exceed tram 8% grade: {max_g}"
        );

        let river = build_river_city();
        river.validate().unwrap();
        assert_eq!(river.water_bodies.len(), 1);
    }
}
