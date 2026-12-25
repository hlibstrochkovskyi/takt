use crate::geo::{BBox, LocalProj, LonLat, MetersXY};
use crate::graph::{build_csr_graph, AccessMask, EdgeFlags, NodeFlags, RawDirectedEdge, RoadClass};
use crate::ids::{BuildingId, GatewayId, NodeId, WaterId};
use crate::world::{
    BuildingRecord, BuildingUse, CityMeta, CityWorld, DemGrid, GatewayPortal, InferenceTier,
    WaterBody,
};
use uuid::Uuid;

/// Generates a deterministic NxN Manhattan-style grid test city (block spacing `block_m`).
/// Useful for physics, routing, and optimization unit tests with known analytical outcomes.
pub fn build_grid_city(grid_n: usize, block_m: f32) -> CityWorld {
    assert!(grid_n >= 2);
    let origin = LonLat::new(14.42, 50.08);
    let proj = LocalProj::from_origin(origin);
    let half = 0.5 * ((grid_n - 1) as f32) * block_m;

    let mut node_xy = Vec::with_capacity(grid_n * grid_n);
    let mut node_elev = Vec::with_capacity(grid_n * grid_n);
    let mut node_flags = Vec::with_capacity(grid_n * grid_n);

    for r in 0..grid_n {
        for c in 0..grid_n {
            let x = (c as f32) * block_m - half;
            let y = (r as f32) * block_m - half;
            node_xy.push(MetersXY::new(x, y));
            node_elev.push(100.0);
            let is_border = r == 0 || c == 0 || r == grid_n - 1 || c == grid_n - 1;
            let mut flags = NodeFlags::empty();
            if !is_border && r % 2 == 0 && c % 2 == 0 {
                flags.insert(NodeFlags::SIGNALIZED);
            }
            if is_border && (r == grid_n / 2 || c == grid_n / 2) {
                flags.insert(NodeFlags::GATEWAY);
            }
            node_flags.push(flags);
        }
    }

    let mut raw_edges = Vec::new();
    let mut pair_seq = 1u64;
    let mid = grid_n / 2;

    for r in 0..grid_n {
        for c in 0..grid_n {
            let u = NodeId::new((r * grid_n + c) as u32);
            // East edge pair
            if c + 1 < grid_n {
                let v = NodeId::new((r * grid_n + (c + 1)) as u32);
                let road_class = if r == mid {
                    RoadClass::Primary
                } else {
                    RoadClass::Secondary
                };
                let lanes = road_class.default_lanes_per_dir();
                let speed = road_class.default_speed_kmh() / 3.6;
                let width = road_class.default_width_m(lanes);
                let access =
                    AccessMask::CAR | AccessMask::BUS | AccessMask::TRAM | AccessMask::WALK;
                let pid = pair_seq;
                pair_seq += 1;

                raw_edges.push(RawDirectedEdge {
                    source: u,
                    target: v,
                    points_xy: vec![node_xy[u.as_usize()], node_xy[v.as_usize()]],
                    points_elev_m: vec![100.0, 100.0],
                    lanes,
                    max_speed_mps: speed,
                    road_class,
                    access,
                    osm_layer: 0,
                    flags: EdgeFlags::empty(),
                    width_m: width,
                    name: Some(format!("Avenue {r}")),
                    pair_id: Some(pid),
                    sort_key: (pid as i64, 0, 0),
                });
                raw_edges.push(RawDirectedEdge {
                    source: v,
                    target: u,
                    points_xy: vec![node_xy[v.as_usize()], node_xy[u.as_usize()]],
                    points_elev_m: vec![100.0, 100.0],
                    lanes,
                    max_speed_mps: speed,
                    road_class,
                    access,
                    osm_layer: 0,
                    flags: EdgeFlags::empty(),
                    width_m: width,
                    name: Some(format!("Avenue {r}")),
                    pair_id: Some(pid),
                    sort_key: (pid as i64, 0, 1),
                });
            }
            // North edge pair
            if r + 1 < grid_n {
                let v = NodeId::new(((r + 1) * grid_n + c) as u32);
                let road_class = if c == mid {
                    RoadClass::Primary
                } else {
                    RoadClass::Tertiary
                };
                let lanes = road_class.default_lanes_per_dir();
                let speed = road_class.default_speed_kmh() / 3.6;
                let width = road_class.default_width_m(lanes);
                let access = AccessMask::CAR | AccessMask::BUS | AccessMask::WALK;
                let pid = pair_seq;
                pair_seq += 1;

                raw_edges.push(RawDirectedEdge {
                    source: u,
                    target: v,
                    points_xy: vec![node_xy[u.as_usize()], node_xy[v.as_usize()]],
                    points_elev_m: vec![100.0, 100.0],
                    lanes,
                    max_speed_mps: speed,
                    road_class,
                    access,
                    osm_layer: 0,
                    flags: EdgeFlags::empty(),
                    width_m: width,
                    name: Some(format!("Street {c}")),
                    pair_id: Some(pid),
                    sort_key: (pid as i64, 0, 0),
                });
                raw_edges.push(RawDirectedEdge {
                    source: v,
                    target: u,
                    points_xy: vec![node_xy[v.as_usize()], node_xy[u.as_usize()]],
                    points_elev_m: vec![100.0, 100.0],
                    lanes,
                    max_speed_mps: speed,
                    road_class,
                    access,
                    osm_layer: 0,
                    flags: EdgeFlags::empty(),
                    width_m: width,
                    name: Some(format!("Street {c}")),
                    pair_id: Some(pid),
                    sort_key: (pid as i64, 0, 1),
                });
            }
        }
    }

    let (graph, geometry) =
        build_csr_graph(node_xy.clone(), node_elev, node_flags.clone(), raw_edges)
            .expect("synthetic grid graph must satisfy invariants");

    // Place residential buildings on outer blocks and offices near the center
    let mut buildings = Vec::new();
    let mut b_id = 0u32;
    for r in 0..(grid_n - 1) {
        for c in 0..(grid_n - 1) {
            let cx = (c as f32 + 0.5) * block_m - half;
            let cy = (r as f32 + 0.5) * block_m - half;
            let dist_center = (cx * cx + cy * cy).sqrt();
            let is_cbd = dist_center < block_m * 1.6;
            buildings.push(BuildingRecord {
                id: BuildingId::new(b_id),
                centroid: MetersXY::new(cx, cy),
                footprint_area_m2: if is_cbd { 1800.0 } else { 900.0 },
                height_m: if is_cbd { 36.0 } else { 15.0 },
                levels: if is_cbd { 10.0 } else { 5.0 },
                use_type: if is_cbd {
                    BuildingUse::Office
                } else {
                    BuildingUse::Residential
                },
                tier: InferenceTier::ExplicitTag,
            });
            b_id += 1;
        }
    }

    let mut gateways = Vec::new();
    for (idx, &flags) in node_flags.iter().enumerate() {
        if flags.contains(NodeFlags::GATEWAY) {
            gateways.push(GatewayPortal {
                id: GatewayId::new(gateways.len() as u32),
                node: NodeId::new(idx as u32),
                xy: node_xy[idx],
                road_class: RoadClass::Primary,
                inflow_weight: 1.0,
                is_inbound: true,
                is_outbound: true,
            });
        }
    }

    let sw = proj.to_lon_lat(MetersXY::new(-half, -half));
    let ne = proj.to_lon_lat(MetersXY::new(half, half));
    let bbox = BBox::new(sw.lon, sw.lat, ne.lon, ne.lat).expect("valid synthetic bbox");
    let dem = DemGrid::flat(
        -half - 50.0,
        -half - 50.0,
        half * 2.0 + 100.0,
        half * 2.0 + 100.0,
        100.0,
    );

    CityWorld {
        meta: CityMeta {
            id: Uuid::nil(),
            name: format!("Synthetic Grid {grid_n}x{grid_n}"),
            bbox,
            buffered_bbox: bbox,
            proj,
            area_km2: bbox.area_km2(),
            created_unix_s: 0,
            source: "synthetic".into(),
        },
        graph,
        geometry,
        dem,
        buildings,
        pois: Vec::new(),
        water_bodies: Vec::new(),
        gateways,
    }
}

/// Generates a city with a steep 12% hill across its center to test DEM gradient constraints.
pub fn build_steep_hill_city() -> CityWorld {
    let mut city = build_grid_city(6, 200.0);
    city.meta.name = "Synthetic Steep Hill".into();

    // Build a DEM with a Gaussian hill peaking at +80m (slopes > 12%)
    let cols = 30u32;
    let rows = 30u32;
    let cell = 50.0f32;
    let origin_x = -750.0f32;
    let origin_y = -750.0f32;
    let mut elevs = Vec::with_capacity((cols * rows) as usize);
    for r in 0..rows {
        for c in 0..cols {
            let x = origin_x + (c as f32) * cell;
            let y = origin_y + (r as f32) * cell;
            let d2 = x * x + y * y;
            let z = 100.0 + 80.0 * (-d2 / (2.0 * 220.0 * 220.0)).exp();
            elevs.push(z);
        }
    }
    let dem = DemGrid::new(origin_x, origin_y, cell, cols, rows, elevs).expect("valid hill DEM");

    // Re-sample node and edge grades against the steep hill DEM
    for i in 0..city.graph.num_nodes() {
        city.graph.node_elev_m[i] = dem.sample(city.graph.node_xy[i]);
    }
    for e in 0..city.graph.num_edges() {
        let p0 = city.geometry.point_offsets[e] as usize;
        let p1 = city.geometry.point_offsets[e + 1] as usize;
        for p in p0..p1 {
            city.geometry.points_elev_m[p] = dem.sample(city.geometry.points_xy[p]);
        }
        let dz = city.geometry.points_elev_m[p1 - 1] - city.geometry.points_elev_m[p0];
        let g = (dz / city.graph.edge_length_m[e]) * 100.0;
        city.graph.edge_grade_pct[e] = g;
        city.graph.edge_max_grade_pct[e] = g.abs();
    }
    city.dem = dem;
    city
}

/// Generates a two-bank city divided by a 150m river for testing water crossings & bridges.
pub fn build_river_city() -> CityWorld {
    let mut city = build_grid_city(6, 250.0);
    city.meta.name = "Synthetic River City".into();
    let ring = vec![
        MetersXY::new(-75.0, -900.0),
        MetersXY::new(75.0, -900.0),
        MetersXY::new(75.0, 900.0),
        MetersXY::new(-75.0, 900.0),
    ];
    city.water_bodies.push(WaterBody {
        id: WaterId::new(0),
        outer_ring: ring,
        bbox_min: MetersXY::new(-75.0, -900.0),
        bbox_max: MetersXY::new(75.0, 900.0),
        is_river: true,
    });
    city
}

/// Generates a rich ~9 km² interactive Demo Sandbox City centered on Prague with a scenic river,
/// rolling hillside DEM (slopes up to ~9% for Grade % & Metro 4% C&C/TBM showcase), CBD towers,
/// residential districts, and major transit POIs. Works 100% offline in <50ms!
pub fn build_demo_sandbox_city() -> CityWorld {
    use crate::ids::PoiId;
    use crate::world::{PoiKind, PoiRecord};

    let mut city = build_grid_city(10, 320.0);
    // Stable deterministic UUID so clicking "Instant Demo City" reuses the same catalog entry
    city.meta.id = Uuid::from_u128(0xD3A0_5A1D_B0C1_4000_8000_0000_0000_0001);
    city.meta.name = "Demo River & Hills (Prague)".into();
    city.meta.source = "demo-sandbox".into();

    // Rolling valley DEM: low river channel near x=-160..+160, steep western Petrin-like hill (+68m),
    // and gentle eastern plateau (+42m) so both Tram grade limits and Metro C&C vs Deep TBM shine!
    let cols = 64u32;
    let rows = 64u32;
    let cell = 55.0f32;
    let origin_x = -1760.0f32;
    let origin_y = -1760.0f32;
    let mut elevs = Vec::with_capacity((cols * rows) as usize);
    for r in 0..rows {
        for c in 0..cols {
            let x = origin_x + (c as f32) * cell;
            let y = origin_y + (r as f32) * cell;
            let d_west = (x + 820.0).powi(2) + (y - 120.0).powi(2);
            let west_hill = 68.0 * (-d_west / (2.0 * 440.0 * 440.0)).exp();
            let d_east = (x - 900.0).powi(2) + (y + 260.0).powi(2);
            let east_plateau = 44.0 * (-d_east / (2.0 * 520.0 * 520.0)).exp();
            let river_trough = -12.0 * (-((x + 60.0 * (y / 900.0).sin()) / 150.0).powi(2)).exp();
            elevs.push(190.0 + west_hill + east_plateau + river_trough);
        }
    }
    let dem = DemGrid::new(origin_x, origin_y, cell, cols, rows, elevs).expect("valid demo DEM");

    for i in 0..city.graph.num_nodes() {
        city.graph.node_elev_m[i] = dem.sample(city.graph.node_xy[i]);
    }
    for e in 0..city.graph.num_edges() {
        let p0 = city.geometry.point_offsets[e] as usize;
        let p1 = city.geometry.point_offsets[e + 1] as usize;
        for p in p0..p1 {
            city.geometry.points_elev_m[p] = dem.sample(city.geometry.points_xy[p]);
        }
        let dz = city.geometry.points_elev_m[p1 - 1] - city.geometry.points_elev_m[p0];
        let g = (dz / city.graph.edge_length_m[e].max(1.0)) * 100.0;
        city.graph.edge_grade_pct[e] = g;
        city.graph.edge_max_grade_pct[e] = g.abs();
    }
    city.dem = dem;

    // Scenic north-south river curving gently through the valley
    let mut left_bank = Vec::new();
    let mut right_bank = Vec::new();
    for step in -10..=10 {
        let y = (step as f32) * 160.0;
        let cx = -60.0 * (y / 900.0).sin();
        left_bank.push(MetersXY::new(cx - 85.0, y));
        right_bank.push(MetersXY::new(cx + 85.0, y));
    }
    right_bank.reverse();
    let mut ring = left_bank;
    ring.extend(right_bank);
    city.water_bodies.push(WaterBody {
        id: WaterId::new(0),
        outer_ring: ring,
        bbox_min: MetersXY::new(-160.0, -1600.0),
        bbox_max: MetersXY::new(160.0, 1600.0),
        is_river: true,
    });

    // Major urban trip attractors (Central Station, University, Hospital, Retail Hub, Stadium)
    city.pois = vec![
        PoiRecord {
            id: PoiId::new(0),
            xy: MetersXY::new(320.0, 0.0),
            kind: PoiKind::TransitHub,
            weight: 3.5,
            name: Some("Central Station".into()),
        },
        PoiRecord {
            id: PoiId::new(1),
            xy: MetersXY::new(-640.0, 320.0),
            kind: PoiKind::University,
            weight: 2.8,
            name: Some("West Hill University".into()),
        },
        PoiRecord {
            id: PoiId::new(2),
            xy: MetersXY::new(640.0, -640.0),
            kind: PoiKind::Hospital,
            weight: 2.4,
            name: Some("Metropolitan Hospital".into()),
        },
        PoiRecord {
            id: PoiId::new(3),
            xy: MetersXY::new(160.0, 640.0),
            kind: PoiKind::Mall,
            weight: 2.6,
            name: Some("North Market Square".into()),
        },
        PoiRecord {
            id: PoiId::new(4),
            xy: MetersXY::new(-960.0, -640.0),
            kind: PoiKind::Stadium,
            weight: 2.2,
            name: Some("Riverside Arena".into()),
        },
    ];

    city
}
