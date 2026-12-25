pub mod buildings;
pub mod dem_terrarium;
pub mod error;
pub mod graph_builder;
pub mod osm_overpass;
pub mod osm_pbf;
pub mod osm_raw;
pub mod osm_transit;
pub mod progress;
pub mod water;

pub use error::IngestError;
pub use osm_transit::{fetch_osm_transit_routes, OsmTransitRouteDraft};
pub use progress::{CancelFlag, IngestProgress, IngestStage, ProgressSink};

use crate::buildings::extract_buildings_and_pois;
use crate::dem_terrarium::build_dem_grid;
use crate::graph_builder::build_road_graph;
use crate::osm_overpass::fetch_overpass;
use crate::osm_pbf::parse_osm_pbf;
use crate::water::extract_water_bodies;
use city_store::{CachedCitySummary, CityStore};
use core_types::{BBox, CityMeta, CityWorld, LocalProj, StageTiming};
use std::path::Path;
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use uuid::Uuid;

/// Buffer added around the user's selected bbox so boundary intersections and DEM edges stay intact.
pub const DEFAULT_BUFFER_METERS: f64 = 500.0;

#[derive(Debug, Clone)]
pub struct IngestOptions {
    pub name: String,
    pub bbox: BBox,
    pub buffer_meters: f64,
    pub fetch_dem: bool,
    pub include_buildings: bool,
}

impl IngestOptions {
    pub fn new(name: impl Into<String>, bbox: BBox) -> Self {
        Self {
            name: name.into(),
            bbox,
            buffer_meters: DEFAULT_BUFFER_METERS,
            fetch_dem: true,
            include_buildings: true,
        }
    }
}

#[derive(Debug)]
pub struct IngestOutput {
    pub world: CityWorld,
    pub summary: CachedCitySummary,
    pub timings: Vec<StageTiming>,
}

fn emit(
    progress: &Option<ProgressSink>,
    stage: IngestStage,
    fraction: f32,
    msg: impl Into<String>,
) {
    if let Some(cb) = progress {
        cb(IngestProgress {
            stage,
            fraction,
            message: msg.into(),
        });
    }
}

fn now_unix_s() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Runs the full online Overpass + AWS Terrarium DEM ingestion pipeline and persists the `.city` bundle.
pub fn ingest_from_overpass(
    store: &CityStore,
    opts: &IngestOptions,
    cancel: &CancelFlag,
    progress: Option<ProgressSink>,
) -> Result<IngestOutput, IngestError> {
    let mut timings = Vec::new();
    emit(
        &progress,
        IngestStage::Preparing,
        0.02,
        "Computing local projection and buffer",
    );

    let buffered_bbox = opts.bbox.expand_meters(opts.buffer_meters);
    let proj = LocalProj::from_origin(opts.bbox.center());

    // 1. Fetch DEM elevation grid
    let t0 = Instant::now();
    emit(
        &progress,
        IngestStage::FetchingDem,
        0.10,
        "Fetching DEM elevation tiles",
    );
    let dem = build_dem_grid(
        &buffered_bbox,
        &proj,
        store.tile_cache(),
        cancel,
        opts.fetch_dem,
    )?;
    timings.push(StageTiming {
        stage: "dem_fetch".into(),
        duration_ms: t0.elapsed().as_secs_f64() * 1000.0,
    });

    // 2. Fetch OSM layers via Overpass API
    let t1 = Instant::now();
    emit(
        &progress,
        IngestStage::FetchingOsm,
        0.30,
        "Fetching OSM roads, water, POIs, and buildings",
    );
    let raw = fetch_overpass(
        &buffered_bbox,
        store.tile_cache(),
        cancel,
        opts.include_buildings,
    )?;
    timings.push(StageTiming {
        stage: "osm_overpass".into(),
        duration_ms: t1.elapsed().as_secs_f64() * 1000.0,
    });

    compile_and_save(
        store,
        opts,
        buffered_bbox,
        proj,
        dem,
        raw,
        "overpass",
        cancel,
        progress,
        timings,
    )
}

/// Runs the local `.osm.pbf` + optional AWS Terrarium DEM ingestion pipeline and persists the `.city` bundle.
pub fn ingest_from_pbf(
    store: &CityStore,
    pbf_path: &Path,
    opts: &IngestOptions,
    cancel: &CancelFlag,
    progress: Option<ProgressSink>,
) -> Result<IngestOutput, IngestError> {
    let mut timings = Vec::new();
    emit(
        &progress,
        IngestStage::Preparing,
        0.02,
        "Computing local projection and buffer",
    );

    let buffered_bbox = opts.bbox.expand_meters(opts.buffer_meters);
    let proj = LocalProj::from_origin(opts.bbox.center());

    // 1. Fetch DEM elevation grid
    let t0 = Instant::now();
    emit(
        &progress,
        IngestStage::FetchingDem,
        0.10,
        "Fetching DEM elevation tiles",
    );
    let dem = build_dem_grid(
        &buffered_bbox,
        &proj,
        store.tile_cache(),
        cancel,
        opts.fetch_dem,
    )?;
    timings.push(StageTiming {
        stage: "dem_fetch".into(),
        duration_ms: t0.elapsed().as_secs_f64() * 1000.0,
    });

    // 2. Stream-parse local PBF clipped to buffered_bbox
    let t1 = Instant::now();
    emit(
        &progress,
        IngestStage::ParsingPbf,
        0.30,
        "Streaming local .osm.pbf extract",
    );
    let raw = parse_osm_pbf(pbf_path, &buffered_bbox, cancel)?;
    timings.push(StageTiming {
        stage: "osm_pbf".into(),
        duration_ms: t1.elapsed().as_secs_f64() * 1000.0,
    });

    let source = format!(
        "pbf:{}",
        pbf_path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("local")
    );
    compile_and_save(
        store,
        opts,
        buffered_bbox,
        proj,
        dem,
        raw,
        &source,
        cancel,
        progress,
        timings,
    )
}

#[allow(clippy::too_many_arguments)]
fn compile_and_save(
    store: &CityStore,
    opts: &IngestOptions,
    buffered_bbox: BBox,
    proj: LocalProj,
    dem: core_types::DemGrid,
    raw: osm_raw::OsmRawData,
    source: &str,
    cancel: &CancelFlag,
    progress: Option<ProgressSink>,
    mut timings: Vec<StageTiming>,
) -> Result<IngestOutput, IngestError> {
    if cancel.is_cancelled() {
        return Err(IngestError::Cancelled);
    }

    let t_graph = Instant::now();
    emit(
        &progress,
        IngestStage::BuildingGraph,
        0.60,
        "Building directed CSR road graph and gateways",
    );
    let (graph, geometry, gateways) =
        build_road_graph(&raw, &proj, &dem, &opts.bbox, &buffered_bbox)?;
    timings.push(StageTiming {
        stage: "build_graph".into(),
        duration_ms: t_graph.elapsed().as_secs_f64() * 1000.0,
    });

    if cancel.is_cancelled() {
        return Err(IngestError::Cancelled);
    }

    let t_bldg = Instant::now();
    emit(
        &progress,
        IngestStage::ClassifyingBuildings,
        0.78,
        "Classifying buildings and extracting POIs",
    );
    let (buildings, pois) = extract_buildings_and_pois(&raw, &proj);
    timings.push(StageTiming {
        stage: "classify_buildings".into(),
        duration_ms: t_bldg.elapsed().as_secs_f64() * 1000.0,
    });

    let t_water = Instant::now();
    emit(
        &progress,
        IngestStage::ExtractingWater,
        0.88,
        "Extracting rivers and water bodies",
    );
    let water_bodies = extract_water_bodies(&raw, &proj);
    timings.push(StageTiming {
        stage: "extract_water".into(),
        duration_ms: t_water.elapsed().as_secs_f64() * 1000.0,
    });

    // Release raw OSM memory before serializing & compressing the compiled bundle
    drop(raw);

    if cancel.is_cancelled() {
        return Err(IngestError::Cancelled);
    }

    let world = CityWorld {
        meta: CityMeta {
            id: Uuid::new_v4(),
            name: opts.name.clone(),
            bbox: opts.bbox,
            buffered_bbox,
            proj,
            area_km2: opts.bbox.area_km2(),
            created_unix_s: now_unix_s(),
            source: source.to_string(),
        },
        graph,
        geometry,
        dem,
        buildings,
        pois,
        water_bodies,
        gateways,
    };

    let t_save = Instant::now();
    emit(
        &progress,
        IngestStage::SavingBundle,
        0.94,
        "Saving compressed .city bundle",
    );
    let summary = store.save_city(&world)?;
    timings.push(StageTiming {
        stage: "save_bundle".into(),
        duration_ms: t_save.elapsed().as_secs_f64() * 1000.0,
    });

    emit(&progress, IngestStage::Completed, 1.0, "City ready");
    Ok(IngestOutput {
        world,
        summary,
        timings,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dem_terrarium::{decode_terrarium_rgb, lon_lat_to_tile_f64};
    use crate::osm_raw::{parse_maxspeed_kmh, OsmBuildingWay, OsmRawData, OsmRoadWay};
    use core_types::{BuildingUse, DemGrid, InferenceTier, LonLat};

    #[test]
    fn terrarium_decoder_and_tile_math() {
        // Sea level: 32768 = 128 * 256 + 0 + 0/256
        assert!((decode_terrarium_rgb(128, 0, 0) - 0.0).abs() < 1e-4);
        // +256.5m: 33024.5 = 129 * 256 + 0 + 128/256
        assert!((decode_terrarium_rgb(129, 0, 128) - 256.5).abs() < 1e-3);

        let (tx, ty) = lon_lat_to_tile_f64(0.0, 0.0, 1);
        assert!((tx - 1.0).abs() < 1e-6);
        assert!((ty - 1.0).abs() < 1e-6);
    }

    #[test]
    fn maxspeed_parser_handles_units() {
        assert_eq!(parse_maxspeed_kmh("50"), Some(50.0));
        assert!((parse_maxspeed_kmh("30 mph").unwrap() - 48.28).abs() < 0.05);
        assert_eq!(parse_maxspeed_kmh("RU:urban"), Some(50.0));
        assert_eq!(parse_maxspeed_kmh("none"), None);
    }

    #[test]
    fn graph_builder_contracts_degree2_and_detects_gateways() {
        let bbox = BBox::new(14.40, 50.07, 14.42, 50.09).unwrap();
        let buffered = bbox.expand_meters(600.0);
        let proj = LocalProj::from_origin(bbox.center());
        let dem = DemGrid::flat(-3000.0, -3000.0, 6000.0, 6000.0, 200.0);

        let mut raw = OsmRawData::default();
        raw.nodes.insert(1, LonLat::new(14.395, 50.08)); // outside user bbox, inside buffer
        raw.nodes.insert(2, LonLat::new(14.405, 50.08)); // inside bbox -> gateway!
        raw.nodes.insert(3, LonLat::new(14.410, 50.081)); // degree-2 shape bend (contracts!)
        raw.nodes.insert(4, LonLat::new(14.415, 50.08)); // intersection
        raw.nodes.insert(5, LonLat::new(14.415, 50.085)); // cross street north

        raw.road_ways.push(OsmRoadWay {
            osm_id: 100,
            node_ids: vec![1, 2, 3, 4],
            highway: "primary".into(),
            oneway: None,
            junction: None,
            is_private: false,
            no_cars: false,
            bus_allowed: false,
            area_yes: false,
            lanes: Some(4),
            lanes_forward: None,
            lanes_backward: None,
            lanes_both_ways: None,
            maxspeed_kmh: Some(50.0),
            width_m: None,
            layer: 0,
            is_bridge: false,
            is_tunnel: false,
            has_bus_lane: false,
            oneway_bus_no: false,
            has_tram_track: false,
            name: Some("Main Ave".into()),
        });
        raw.road_ways.push(OsmRoadWay {
            osm_id: 101,
            node_ids: vec![4, 5],
            highway: "secondary".into(),
            oneway: None,
            junction: None,
            is_private: false,
            no_cars: false,
            bus_allowed: false,
            area_yes: false,
            lanes: Some(2),
            lanes_forward: None,
            lanes_backward: None,
            lanes_both_ways: None,
            maxspeed_kmh: Some(40.0),
            width_m: None,
            layer: 0,
            is_bridge: false,
            is_tunnel: false,
            has_bus_lane: false,
            oneway_bus_no: false,
            has_tram_track: false,
            name: Some("Cross St".into()),
        });

        raw.nodes.insert(10, LonLat::new(14.410, 50.075));
        raw.nodes.insert(11, LonLat::new(14.411, 50.075));
        raw.nodes.insert(12, LonLat::new(14.411, 50.0756));
        raw.nodes.insert(13, LonLat::new(14.410, 50.0756));
        raw.building_ways.push(OsmBuildingWay {
            osm_id: 200,
            node_ids: vec![10, 11, 12, 13],
            precomputed_footprint: None,
            building: "yes".into(),
            has_address: false,
            amenity: None,
            office: None,
            shop: None,
            name: None,
            poi: None,
            levels: None,
            height_m: None,
        });

        let (graph, geom, gateways) =
            build_road_graph(&raw, &proj, &dem, &bbox, &buffered).unwrap();
        graph.validate_invariants(&geom).unwrap();
        assert_eq!(graph.num_nodes(), 4);
        assert_eq!(graph.num_edges(), 6);
        assert_eq!(gateways.len(), 1);
        assert!(gateways[0].is_inbound && gateways[0].is_outbound);

        let (buildings, _) = extract_buildings_and_pois(&raw, &proj);
        assert_eq!(buildings.len(), 1);
        assert_eq!(buildings[0].use_type, BuildingUse::Industrial);
        assert_eq!(buildings[0].tier, InferenceTier::Heuristic);
    }

    #[test]
    fn regression_bridge_flat_grade_oneway_walk_and_loops() {
        use core_types::AccessMask;
        let bbox = BBox::new(14.40, 50.07, 14.42, 50.09).unwrap();
        let buffered = bbox.expand_meters(500.0);
        let proj = LocalProj::from_origin(bbox.center());

        // Valley DEM: 200m at x <= -150 and x >= 150, dropping to 160m at x = 0
        let cols = 21u32;
        let rows = 5u32;
        let cell = 25.0f32;
        let ox = -250.0f32;
        let oy = -50.0f32;
        let mut elevs = Vec::with_capacity((cols * rows) as usize);
        for _r in 0..rows {
            for c in 0..cols {
                let x = ox + (c as f32) * cell;
                let z = if x.abs() < 120.0 { 160.0 } else { 200.0 };
                elevs.push(z);
            }
        }
        let dem = DemGrid::new(ox, oy, cell, cols, rows, elevs).unwrap();

        let mut raw = OsmRawData::default();
        let ll = |x: f32, y: f32| proj.to_lon_lat(core_types::MetersXY::new(x, y));
        // Bridge crossing the valley from (-200, 0) through (0, 0) to (+200, 0)
        raw.nodes.insert(1, ll(-200.0, 0.0));
        raw.nodes.insert(2, ll(0.0, 0.0));
        raw.nodes.insert(3, ll(200.0, 0.0));
        // Closed residential loop attached at node 3: 3 -> 4 -> 5 -> 3 (one-way!)
        raw.nodes.insert(4, ll(250.0, 40.0));
        raw.nodes.insert(5, ll(250.0, -40.0));

        raw.road_ways.push(OsmRoadWay {
            osm_id: 10,
            node_ids: vec![1, 2, 3],
            highway: "primary".into(),
            oneway: None,
            junction: None,
            is_private: false,
            no_cars: false,
            bus_allowed: false,
            area_yes: false,
            lanes: Some(2),
            lanes_forward: None,
            lanes_backward: None,
            lanes_both_ways: None,
            maxspeed_kmh: Some(50.0),
            width_m: None,
            layer: 1,
            is_bridge: true,
            is_tunnel: false,
            has_bus_lane: false,
            oneway_bus_no: false,
            has_tram_track: false,
            name: Some("Valley Bridge".into()),
        });
        raw.road_ways.push(OsmRoadWay {
            osm_id: 11,
            node_ids: vec![3, 4, 5, 3],
            highway: "residential".into(),
            oneway: Some("yes".into()),
            junction: None,
            is_private: false,
            no_cars: false,
            bus_allowed: false,
            area_yes: false,
            lanes: Some(1),
            lanes_forward: None,
            lanes_backward: None,
            lanes_both_ways: None,
            maxspeed_kmh: Some(30.0),
            width_m: None,
            layer: 0,
            is_bridge: false,
            is_tunnel: false,
            has_bus_lane: false,
            oneway_bus_no: false,
            has_tram_track: false,
            name: Some("Cul-de-sac Loop".into()),
        });

        let (graph, geom, _) = build_road_graph(&raw, &proj, &dem, &bbox, &buffered).unwrap();
        graph.validate_invariants(&geom).unwrap();

        // Bridge edge must have ~0% grade (interpolated between 200m abutments, NOT 160m valley floor!)
        let bridge_edges: Vec<usize> = (0..graph.num_edges())
            .filter(|&e| geom.edge_name(core_types::EdgeId::new(e as u32)) == Some("Valley Bridge"))
            .collect();
        assert_eq!(bridge_edges.len(), 2);
        for e in bridge_edges {
            assert!(
                graph.edge_max_grade_pct[e] < 0.5,
                "bridge grade should be flat, got {}",
                graph.edge_max_grade_pct[e]
            );
        }

        // Closed one-way loop must NOT be dropped AND must have reverse WALK-only edges!
        let loop_car_edges = (0..graph.num_edges())
            .filter(|&e| {
                geom.edge_name(core_types::EdgeId::new(e as u32)) == Some("Cul-de-sac Loop")
                    && graph.edge_access[e].contains(AccessMask::CAR)
            })
            .count();
        let loop_walk_only_edges = (0..graph.num_edges())
            .filter(|&e| {
                geom.edge_name(core_types::EdgeId::new(e as u32)) == Some("Cul-de-sac Loop")
                    && graph.edge_access[e] == AccessMask::WALK
            })
            .count();
        assert_eq!(
            loop_car_edges, 2,
            "closed loop should split into 2 forward car edges"
        );
        assert_eq!(
            loop_walk_only_edges, 2,
            "one-way residential loop must retain reverse WALK-only edges"
        );
    }

    #[test]
    fn contiguous_run_clipping_does_not_fabricate_shortcuts() {
        let runs = crate::osm_raw::split_contiguous_runs(&[1, 2, 99, 100, 3, 4], |id| id < 50);
        assert_eq!(runs, vec![vec![1, 2], vec![3, 4]]);
    }
}
