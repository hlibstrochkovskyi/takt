use crate::binary::encode_roads_binary;
use crate::state::AppState;
use city_ingest::{ingest_from_overpass, ingest_from_pbf, IngestOptions, IngestProgress};
use city_store::CachedCitySummary;
use core_types::{BBox, CityMeta, CityWorld, LonLat, StageTiming};
use demand_gen::{generate_demand, DemandConfig, DemandPatterns};
use serde::{Deserialize, Serialize};
use sim_engine::{
    encode_edge_loads_binary, encode_trajectories_binary, run_meso_simulation, SimConfig,
    SimMetrics, SimProgress,
};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;
use tauri::{AppHandle, Emitter, State};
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

fn build_payload(world: &CityWorld, timings: Vec<StageTiming>) -> LoadedCityPayload {
    let mut steep6 = 0u32;
    let mut steep8 = 0u32;
    let mut max_grade = 0.0f32;
    for &g in &world.graph.edge_max_grade_pct {
        if g > max_grade {
            max_grade = g;
        }
        if g > 6.0 {
            steep6 += 1;
        }
        if g > 8.0 {
            steep8 += 1;
        }
    }

    let gateways = world
        .gateways
        .iter()
        .map(|g| GatewayDto {
            x: g.xy.x,
            y: g.xy.y,
            road_class: g.road_class as u8,
            inflow_weight: g.inflow_weight,
        })
        .collect();

    let water_bodies = world
        .water_bodies
        .iter()
        .map(|w| WaterDto {
            polygon: w.outer_ring.iter().map(|p| [p.x, p.y]).collect(),
            is_river: w.is_river,
        })
        .collect();

    LoadedCityPayload {
        meta: world.meta.clone(),
        stats: CityStatsDto {
            num_nodes: world.graph.num_nodes() as u32,
            num_edges: world.graph.num_edges() as u32,
            num_buildings: world.buildings.len() as u32,
            num_pois: world.pois.len() as u32,
            num_water_bodies: world.water_bodies.len() as u32,
            num_gateways: world.gateways.len() as u32,
            steep_edges_gt6: steep6,
            steep_edges_gt8: steep8,
            min_elev_m: world.dem.min_elev_m,
            max_elev_m: world.dem.max_elev_m,
            max_grade_pct: max_grade,
        },
        gateways,
        water_bodies,
        timings,
    }
}

#[tauri::command]
pub fn list_cities(state: State<'_, AppState>) -> Result<Vec<CachedCitySummary>, String> {
    state.store.list_cities().map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn load_city(
    city_id: String,
    state: State<'_, AppState>,
) -> Result<LoadedCityPayload, String> {
    let uuid = Uuid::parse_str(&city_id).map_err(|e| format!("invalid city UUID: {e}"))?;
    let store = state.store.clone();
    let (world, load_ms) = tokio::task::spawn_blocking(move || {
        let t0 = Instant::now();
        let world = store.load_city(uuid).map_err(|e| e.to_string())?;
        Ok::<_, String>((world, t0.elapsed().as_secs_f64() * 1000.0))
    })
    .await
    .map_err(|e| e.to_string())??;

    let arc_world = Arc::new(world);
    state.set_world(Arc::clone(&arc_world));

    let timings = vec![StageTiming {
        stage: "load_bundle".into(),
        duration_ms: load_ms,
    }];
    Ok(build_payload(&arc_world, timings))
}

#[tauri::command]
pub fn delete_city(city_id: String, state: State<'_, AppState>) -> Result<(), String> {
    let uuid = Uuid::parse_str(&city_id).map_err(|e| format!("invalid city UUID: {e}"))?;
    state.store.delete_city(uuid).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn cancel_ingest(state: State<'_, AppState>) {
    state.cancel_current();
}

#[tauri::command]
pub async fn fetch_city_bbox(
    req: FetchBboxRequest,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<LoadedCityPayload, String> {
    let bbox = BBox::new(req.min_lon, req.min_lat, req.max_lon, req.max_lat)
        .map_err(|e| e.to_string())?;
    let mut opts = IngestOptions::new(req.name, bbox);
    opts.fetch_dem = req.fetch_dem;
    opts.include_buildings = req.include_buildings;

    let store = state.store.clone();
    let cancel = state.start_cancel_token();
    let progress = Arc::new(move |p: IngestProgress| {
        let _ = app.emit("ingest:progress", p);
    });

    let out = tokio::task::spawn_blocking(move || {
        ingest_from_overpass(&store, &opts, &cancel, Some(progress)).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())??;

    let arc_world = Arc::new(out.world);
    state.set_world(Arc::clone(&arc_world));
    Ok(build_payload(&arc_world, out.timings))
}

#[tauri::command]
pub async fn import_city_pbf(
    req: ImportPbfRequest,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<LoadedCityPayload, String> {
    let bbox = BBox::new(req.min_lon, req.min_lat, req.max_lon, req.max_lat)
        .map_err(|e| e.to_string())?;
    let mut opts = IngestOptions::new(req.name, bbox);
    opts.fetch_dem = req.fetch_dem;
    let pbf_path = PathBuf::from(req.pbf_path);

    let store = state.store.clone();
    let cancel = state.start_cancel_token();
    let progress = Arc::new(move |p: IngestProgress| {
        let _ = app.emit("ingest:progress", p);
    });

    let out = tokio::task::spawn_blocking(move || {
        ingest_from_pbf(&store, &pbf_path, &opts, &cancel, Some(progress))
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())??;

    let arc_world = Arc::new(out.world);
    state.set_world(Arc::clone(&arc_world));
    Ok(build_payload(&arc_world, out.timings))
}

#[tauri::command]
pub fn get_roads_bin(state: State<'_, AppState>) -> Result<tauri::ipc::Response, String> {
    let world = state
        .current_world()
        .ok_or_else(|| "no active city loaded".to_string())?;
    let bytes = encode_roads_binary(&world);
    Ok(tauri::ipc::Response::new(bytes))
}

#[derive(Debug, Clone, Deserialize)]
pub struct RunSimRequest {
    pub population: u32,
    pub equilibrium_iters: u32,
    pub external_commuter_share: f32,
    pub seed: u64,
    pub max_visual_trips: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct SimulationPayload {
    pub metrics: SimMetrics,
    pub patterns: DemandPatterns,
    pub timings: Vec<StageTiming>,
    pub agent_scale: u16,
    pub sampled_visual_trips: usize,
}

#[tauri::command]
pub fn cancel_simulation(state: State<'_, AppState>) {
    state.cancel_sim();
}

#[tauri::command]
pub async fn run_simulation(
    req: RunSimRequest,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<SimulationPayload, String> {
    let world = state
        .current_world()
        .ok_or_else(|| "no active city loaded".to_string())?;
    let cancel = state.start_sim_cancel();

    let app_for_progress = app.clone();
    let progress = Arc::new(move |p: SimProgress| {
        let _ = app_for_progress.emit("sim:progress", p);
    });

    let world_bg = Arc::clone(&world);
    let (demand, sim) = tokio::task::spawn_blocking(move || {
        let _ = app.emit(
            "sim:progress",
            SimProgress {
                iteration: 0,
                total_iterations: req.equilibrium_iters,
                fraction: 0.02,
                message: "Synthesizing population & H3 gravity OD matrix".into(),
            },
        );
        let d_cfg = DemandConfig {
            population: req.population,
            agent_scale: 0,
            external_commuter_share: req.external_commuter_share,
            max_desire_lines: 160,
            seed: req.seed,
            brushes: Vec::new(),
        };
        let demand = generate_demand(&world_bg, &d_cfg).map_err(|e| e.to_string())?;

        let s_cfg = SimConfig {
            equilibrium_iters: req.equilibrium_iters.clamp(1, 20),
            max_visual_trips: req.max_visual_trips.min(40_000),
            seed: req.seed,
            ..Default::default()
        };
        let sim = run_meso_simulation(&world_bg, &demand, &s_cfg, Some(&cancel), Some(progress))
            .map_err(|e| e.to_string())?;
        Ok::<_, String>((demand, sim))
    })
    .await
    .map_err(|e| e.to_string())??;

    let mut timings = demand.timings.clone();
    timings.extend(sim.timings.clone());

    let payload = SimulationPayload {
        metrics: sim.metrics.clone(),
        patterns: demand.patterns.clone(),
        timings,
        agent_scale: demand.trips.agent_scale,
        sampled_visual_trips: sim.sampled_trajectories.len(),
    };

    state.set_simulation(Arc::new(demand), Arc::new(sim));
    Ok(payload)
}

#[tauri::command]
pub fn get_edge_loads_bin(state: State<'_, AppState>) -> Result<tauri::ipc::Response, String> {
    let world = state
        .current_world()
        .ok_or_else(|| "no active city loaded".to_string())?;
    let sim = state
        .current_sim()
        .ok_or_else(|| "no simulation results available".to_string())?;
    let bytes = encode_edge_loads_binary(&world, &sim);
    Ok(tauri::ipc::Response::new(bytes))
}

#[tauri::command]
pub fn get_trajectories_bin(state: State<'_, AppState>) -> Result<tauri::ipc::Response, String> {
    let world = state
        .current_world()
        .ok_or_else(|| "no active city loaded".to_string())?;
    let sim = state
        .current_sim()
        .ok_or_else(|| "no simulation results available".to_string())?;
    let bytes = encode_trajectories_binary(&world, &sim);
    Ok(tauri::ipc::Response::new(bytes))
}

#[tauri::command]
pub fn sample_elevation(
    lon: f64,
    lat: f64,
    state: State<'_, AppState>,
) -> Result<Option<ElevationSampleDto>, String> {
    let Some(world) = state.current_world() else {
        return Ok(None);
    };
    let xy = world.meta.proj.to_local(LonLat::new(lon, lat));
    let elev_m = world.dem.sample(xy);
    let slope_pct = world.dem.sample_slope_pct(xy);
    Ok(Some(ElevationSampleDto {
        elev_m,
        slope_pct,
        local_x: xy.x,
        local_y: xy.y,
    }))
}
