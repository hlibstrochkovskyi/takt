//! Loading, importing and deleting cities, and what the map shows of them.

use super::{in_background, text};
use crate::binary::encode_roads_binary;
use crate::state::AppState;
use city_ingest::{
    ingest_from_overpass, ingest_from_pbf, CancelFlag, IngestError, IngestOptions, IngestOutput,
    IngestProgress, ProgressSink,
};
use city_store::{CachedCitySummary, CityStore};
use core_types::synthetic::build_demo_sandbox_city;
use core_types::{BBox, CityMeta, CityWorld, LonLat, StageTiming};
use demand_gen::estimate_realistic_population;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;
use tauri::{ipc::Response, AppHandle, Emitter, State};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize)]
pub struct GatewayDto {
    pub x: f32,
    pub y: f32,
    pub road_class: u8,
    pub inflow_weight: f32,
}

#[derive(Debug, Clone, Serialize)]
pub struct WaterDto {
    pub polygon: Vec<[f32; 2]>,
    pub is_river: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct CityStatsDto {
    pub num_nodes: u32,
    pub num_edges: u32,
    pub num_buildings: u32,
    pub num_pois: u32,
    pub num_water_bodies: u32,
    pub num_gateways: u32,
    pub steep_edges_gt6: u32,
    pub steep_edges_gt8: u32,
    pub min_elev_m: f32,
    pub max_elev_m: f32,
    pub max_grade_pct: f32,
    pub estimated_population: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct LoadedCityPayload {
    pub meta: CityMeta,
    pub stats: CityStatsDto,
    pub gateways: Vec<GatewayDto>,
    pub water_bodies: Vec<WaterDto>,
    pub timings: Vec<StageTiming>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct FetchBboxRequest {
    pub name: String,
    pub min_lon: f64,
    pub min_lat: f64,
    pub max_lon: f64,
    pub max_lat: f64,
    pub fetch_dem: bool,
    pub include_buildings: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ImportPbfRequest {
    pub name: String,
    pub pbf_path: String,
    pub min_lon: f64,
    pub min_lat: f64,
    pub max_lon: f64,
    pub max_lat: f64,
    pub fetch_dem: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct ElevationSampleDto {
    pub elev_m: f32,
    pub slope_pct: f32,
    pub local_x: f32,
    pub local_y: f32,
}

#[tauri::command]
pub fn list_cities(state: State<'_, AppState>) -> Result<Vec<CachedCitySummary>, String> {
    state.store.list_cities().map_err(text)
}

#[tauri::command]
pub async fn load_city(
    city_id: String,
    state: State<'_, AppState>,
) -> Result<LoadedCityPayload, String> {
    let id = parse_id(&city_id)?;
    let store = state.store.clone();
    let start = Instant::now();
    let world = in_background(move || store.load_city(id).map_err(text)).await??;
    Ok(activate(&state, world, vec![timing("load_bundle", start)]))
}

#[tauri::command]
pub fn delete_city(city_id: String, state: State<'_, AppState>) -> Result<(), String> {
    state.store.delete_city(parse_id(&city_id)?).map_err(text)
}

#[tauri::command]
pub fn cancel_ingest(state: State<'_, AppState>) {
    state.cancel_ingest();
}

#[tauri::command]
pub async fn fetch_city_bbox(
    req: FetchBboxRequest,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<LoadedCityPayload, String> {
    let bbox = BBox::new(req.min_lon, req.min_lat, req.max_lon, req.max_lat).map_err(text)?;
    let options = IngestOptions {
        fetch_dem: req.fetch_dem,
        include_buildings: req.include_buildings,
        ..IngestOptions::new(req.name, bbox)
    };
    ingest(app, &state, move |store, cancel, progress| {
        ingest_from_overpass(store, &options, cancel, Some(progress))
    })
    .await
}

#[tauri::command]
pub async fn import_city_pbf(
    req: ImportPbfRequest,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<LoadedCityPayload, String> {
    let bbox = BBox::new(req.min_lon, req.min_lat, req.max_lon, req.max_lat).map_err(text)?;
    let options = IngestOptions {
        fetch_dem: req.fetch_dem,
        ..IngestOptions::new(req.name, bbox)
    };
    let path = PathBuf::from(req.pbf_path);
    ingest(app, &state, move |store, cancel, progress| {
        ingest_from_pbf(store, &path, &options, cancel, Some(progress))
    })
    .await
}

#[tauri::command]
pub async fn load_demo_city(state: State<'_, AppState>) -> Result<LoadedCityPayload, String> {
    let store = state.store.clone();
    let start = Instant::now();
    let world = in_background(move || {
        let demo = build_demo_sandbox_city();
        if let Err(error) = store.save_city(&demo) {
            tracing::warn!("the demo city was not stored: {error}");
        }
        demo
    })
    .await?;
    Ok(activate(
        &state,
        world,
        vec![timing("load_demo_city", start)],
    ))
}

#[tauri::command]
pub async fn get_roads_bin(state: State<'_, AppState>) -> Result<Response, String> {
    let world = state.world()?;
    in_background(move || Response::new(encode_roads_binary(&world))).await
}

#[tauri::command]
pub fn sample_elevation(
    lon: f64,
    lat: f64,
    state: State<'_, AppState>,
) -> Option<ElevationSampleDto> {
    let world = state.world().ok()?;
    let xy = world.meta.proj.to_local(LonLat::new(lon, lat));
    Some(ElevationSampleDto {
        elev_m: world.dem.sample(xy),
        slope_pct: world.dem.sample_slope_pct(xy),
        local_x: xy.x,
        local_y: xy.y,
    })
}

fn parse_id(id: &str) -> Result<Uuid, String> {
    Uuid::parse_str(id).map_err(|e| format!("invalid city UUID: {e}"))
}

fn timing(stage: &str, start: Instant) -> StageTiming {
    StageTiming {
        stage: stage.into(),
        duration_ms: start.elapsed().as_secs_f64() * 1000.0,
    }
}

/// Builds a city in the background, cancels an earlier import and shows the progress.
async fn ingest(
    app: AppHandle,
    state: &AppState,
    build: impl FnOnce(&CityStore, &CancelFlag, ProgressSink) -> Result<IngestOutput, IngestError>
        + Send
        + 'static,
) -> Result<LoadedCityPayload, String> {
    let store = state.store.clone();
    let cancel = state.start_ingest();
    let progress = Arc::new(move |progress: IngestProgress| {
        let _ = app.emit("ingest:progress", progress);
    });
    let output = in_background(move || build(&store, &cancel, progress).map_err(text)).await??;
    Ok(activate(state, output.world, output.timings))
}

fn activate(state: &AppState, world: CityWorld, timings: Vec<StageTiming>) -> LoadedCityPayload {
    let world = Arc::new(world);
    state.set_world(Arc::clone(&world));
    describe(&world, timings)
}

fn describe(world: &CityWorld, timings: Vec<StageTiming>) -> LoadedCityPayload {
    let grades = &world.graph.edge_max_grade_pct;
    let steeper_than = |limit: f32| grades.iter().filter(|&&grade| grade > limit).count() as u32;
    let gateways = world.gateways.iter().map(|gateway| GatewayDto {
        x: gateway.xy.x,
        y: gateway.xy.y,
        road_class: gateway.road_class as u8,
        inflow_weight: gateway.inflow_weight,
    });
    let water_bodies = world.water_bodies.iter().map(|water| WaterDto {
        polygon: water.outer_ring.iter().map(|p| [p.x, p.y]).collect(),
        is_river: water.is_river,
    });
    LoadedCityPayload {
        meta: world.meta.clone(),
        stats: CityStatsDto {
            num_nodes: world.graph.num_nodes() as u32,
            num_edges: world.graph.num_edges() as u32,
            num_buildings: world.buildings.len() as u32,
            num_pois: world.pois.len() as u32,
            num_water_bodies: world.water_bodies.len() as u32,
            num_gateways: world.gateways.len() as u32,
            steep_edges_gt6: steeper_than(6.0),
            steep_edges_gt8: steeper_than(8.0),
            min_elev_m: world.dem.min_elev_m,
            max_elev_m: world.dem.max_elev_m,
            max_grade_pct: grades.iter().copied().fold(0.0, f32::max),
            estimated_population: estimate_realistic_population(world),
        },
        gateways: gateways.collect(),
        water_bodies: water_bodies.collect(),
        timings,
    }
}
