use crate::binary::encode_roads_binary;
use crate::state::{AppState, DemandBrushEntry, PinnedScenario, SimSnapshot};
use city_ingest::{ingest_from_overpass, ingest_from_pbf, IngestOptions, IngestProgress};
use city_store::CachedCitySummary;
use core_types::{BBox, CityMeta, CityWorld, LonLat, StageTiming};
use demand_gen::{
    estimate_realistic_population, generate_demand, DemandBrush, DemandConfig, DemandPatterns,
};
use econ_model::{evaluate_economics, BudgetMode, EconConfig, EconomicsSummary};
use serde::{Deserialize, Serialize};
use sim_engine::{
    compute_isochrone, encode_edge_loads_binary, encode_trajectories_binary,
    run_meso_simulation_with_transit_and_cache, FastEvalMetrics, IsochroneMode, IsochroneResult,
    SimConfig, SimMetrics, SimProgress, SimRouterCache,
};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;
use tauri::{AppHandle, Emitter, State};
use transit_model::{
    import_gtfs_zip, validate_transit_network, LockState, TransitMode, TransitNetwork,
    TunnelRegime, ValidationReport,
};
use transit_opt::{
    optimize_transit_network, MlpPolicy, ObjectiveWeights, OptimizerConfig, OptimizerProgress,
    PolicySummary, Problem, ScenarioDiff,
};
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
            estimated_population: estimate_realistic_population(world),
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
    let bbox =
        BBox::new(req.min_lon, req.min_lat, req.max_lon, req.max_lat).map_err(|e| e.to_string())?;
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
    let bbox =
        BBox::new(req.min_lon, req.min_lat, req.max_lon, req.max_lat).map_err(|e| e.to_string())?;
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
pub async fn load_demo_city(state: State<'_, AppState>) -> Result<LoadedCityPayload, String> {
    let store = state.store.clone();
    let (world, elapsed_ms) = tokio::task::spawn_blocking(move || {
        let t0 = std::time::Instant::now();
        let demo = core_types::synthetic::build_demo_sandbox_city();
        let _ = store.save_city(&demo);
        Ok::<_, String>((demo, t0.elapsed().as_secs_f64() * 1000.0))
    })
    .await
    .map_err(|e| e.to_string())??;

    let arc_world = Arc::new(world);
    state.set_world(Arc::clone(&arc_world));
    Ok(build_payload(
        &arc_world,
        vec![StageTiming {
            stage: "load_demo_city".into(),
            duration_ms: elapsed_ms,
        }],
    ))
}

#[tauri::command]
pub async fn get_roads_bin(state: State<'_, AppState>) -> Result<tauri::ipc::Response, String> {
    let world = state
        .current_world()
        .ok_or_else(|| "no active city loaded".to_string())?;
    let bytes = tokio::task::spawn_blocking(move || encode_roads_binary(&world))
        .await
        .map_err(|e| e.to_string())?;
    Ok(tauri::ipc::Response::new(bytes))
}

#[derive(Debug, Clone, Deserialize)]
pub struct RunSimRequest {
    pub population: u32,
    pub equilibrium_iters: u32,
    #[serde(default)]
    pub point_queues: bool,
    pub external_commuter_share: f32,
    pub seed: u64,
    pub max_visual_trips: usize,
    #[serde(default)]
    pub transit_fare_usd: Option<f32>,
    #[serde(default)]
    pub cordon_enabled: bool,
    #[serde(default)]
    pub cordon_lon: Option<f64>,
    #[serde(default)]
    pub cordon_lat: Option<f64>,
    #[serde(default)]
    pub cordon_radius_m: f32,
    #[serde(default)]
    pub cordon_toll_usd: f32,
}

#[derive(Debug, Clone, Serialize)]
pub struct SimulationPayload {
    pub run_id: u64,
    pub metrics: SimMetrics,
    pub patterns: DemandPatterns,
    pub timings: Vec<StageTiming>,
    pub agent_scale: u16,
    pub sampled_visual_trips: usize,
    pub required_fleet: u32,
    pub depot_shortfall: u32,
    /// Line ID, peak vehicles, fleet with spares, and peak one-way time (min).
    pub verified_fleet: Vec<(u16, u32, u32, f32)>,
    pub verified_validation: ValidationReport,
}

#[tauri::command]
pub fn cancel_simulation(state: State<'_, AppState>) {
    state.cancel_sim();
}

/// Computes effective simulated population = base slider population + incremental residents
/// added by active `+Housing` / `+Mixed` demand brushes (clamped cleanly to `[5_000, 2_000_000]`).
fn effective_population_with_brushes(base_pop: u32, brushes: &[DemandBrush]) -> u32 {
    let added: u32 = brushes
        .iter()
        .map(|b| b.added_residents.max(0.0).round() as u32)
        .fold(0u32, |acc, v| acc.saturating_add(v));
    base_pop.saturating_add(added).clamp(5_000, 2_000_000)
}

#[tauri::command]
pub async fn run_simulation(
    req: RunSimRequest,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<SimulationPayload, String> {
    let (city_rev, net_rev) = state.current_revisions();
    let demand_rev = state.current_demand_revision();
    let run_id = state.next_sim_run_id();
    let world = state
        .current_world()
        .ok_or_else(|| "no active city loaded".to_string())?;
    let cancel = state.start_sim_cancel();

    let app_for_progress = app.clone();
    let run_id_ref = Arc::clone(&state.active_sim_run_id);
    let city_rev_ref = Arc::clone(&state.city_revision);
    let progress = Arc::new(move |p: SimProgress| {
        if run_id_ref.load(std::sync::atomic::Ordering::Relaxed) == run_id
            && city_rev_ref.load(std::sync::atomic::Ordering::Relaxed) == city_rev
        {
            let _ = app_for_progress.emit("sim:progress", p);
        }
    });

    let world_bg = Arc::clone(&world);
    let transit_snap = state.current_transit();
    let mut verified_net = transit_snap.clone();
    let brushes = state.current_demand_brushes();
    let demand_sig = AppState::demand_brushes_signature(&brushes);
    let effective_pop = effective_population_with_brushes(req.population, &brushes);
    let existing_router_cache = state.active_router_cache.read().ok().and_then(|g| {
        g.as_ref()
            .filter(|(rev, _)| *rev == city_rev)
            .map(|(_, c)| Arc::clone(c))
    });
    let run_id_init = Arc::clone(&state.active_sim_run_id);
    let city_rev_init = Arc::clone(&state.city_revision);
    let (demand, sim, used_router_cache) = tokio::task::spawn_blocking(move || {
        if run_id_init.load(std::sync::atomic::Ordering::Relaxed) == run_id
            && city_rev_init.load(std::sync::atomic::Ordering::Relaxed) == city_rev
        {
            let _ = app.emit(
                "sim:progress",
                SimProgress {
                    iteration: 0,
                    total_iterations: req.equilibrium_iters,
                    fraction: 0.02,
                    message: "Synthesizing population & H3 gravity OD matrix".into(),
                },
            );
        }
        let d_cfg = DemandConfig {
            population: effective_pop,
            agent_scale: 0,
            external_commuter_share: req.external_commuter_share,
            max_desire_lines: 160,
            seed: req.seed,
            brushes,
        };
        let demand = generate_demand(&world_bg, &d_cfg).map_err(|e| e.to_string())?;

        let mut s_cfg = SimConfig {
            equilibrium_iters: req.equilibrium_iters.clamp(1, 20),
            point_queues: req.point_queues,
            max_visual_trips: req.max_visual_trips.min(150_000),
            seed: req.seed,
            ..Default::default()
        };
        if let Some(fare) = req.transit_fare_usd {
            s_cfg.transit_fare_usd = fare.max(0.0);
        }
        if req.cordon_enabled && req.cordon_toll_usd > 0.0 && req.cordon_radius_m >= 100.0 {
            let center = match (req.cordon_lon, req.cordon_lat) {
                (Some(lon), Some(lat)) => world_bg.meta.proj.to_local(LonLat::new(lon, lat)),
                _ => core_types::MetersXY::new(0.0, 0.0),
            };
            s_cfg.cordon_center = Some(center);
            s_cfg.cordon_radius_m = req.cordon_radius_m.clamp(200.0, 10_000.0);
            s_cfg.cordon_toll_usd = req.cordon_toll_usd.clamp(0.0, 40.0);
        }
        let router_cache = match existing_router_cache {
            Some(c) if c.matches(&world_bg, &s_cfg) => c,
            _ => Arc::new(SimRouterCache::build_for_config(&world_bg, &s_cfg)),
        };
        let transit_opt = if transit_snap.lines.is_empty() {
            None
        } else {
            Some(&transit_snap)
        };
        let sim = run_meso_simulation_with_transit_and_cache(
            &world_bg,
            &demand,
            transit_opt,
            &s_cfg,
            Some(&router_cache),
            Some(&cancel),
            Some(progress),
        )
        .map_err(|e| e.to_string())?;
        Ok::<_, String>((demand, sim, router_cache))
    })
    .await
    .map_err(|e| e.to_string())??;

    // Guard against stale runs: discard if user switched cities, edited transit/brushes, or launched a newer sim!
    let (cur_city_rev, cur_net_rev) = state.current_revisions();
    if cur_city_rev != city_rev
        || cur_net_rev != net_rev
        || state.current_demand_revision() != demand_rev
        || state.current_sim_run_id() != run_id
    {
        return Err(
            "Simulation result discarded because the city, demand, or transit network changed during the run."
                .into(),
        );
    }
    if let Ok(mut g) = state.active_router_cache.write() {
        *g = Some((city_rev, used_router_cache));
    }

    let mut timings = demand.timings.clone();
    timings.extend(sim.timings.clone());

    let cordon_sig =
        if req.cordon_enabled && req.cordon_toll_usd > 0.0 && req.cordon_radius_m >= 100.0 {
            (
                true,
                req.cordon_radius_m.round() as i32,
                (req.cordon_toll_usd * 100.0).round() as i32,
            )
        } else {
            (false, 0, 0)
        };

    let (required_fleet, depot_shortfall) =
        verified_net.update_peak_fleet(&world, &sim.period_road_tt);
    let payload = SimulationPayload {
        required_fleet,
        depot_shortfall,
        verified_validation: validate_transit_network(&world, &verified_net),
        verified_fleet: verified_net
            .lines
            .iter()
            .map(|line| {
                let time = line.planning_round_trip_s(&world, &verified_net.stops);
                let (peak, total) = line.fleet_requirement_from_round_trip(time);
                let one_way_min = if line.is_loop || line.reverse_stops.is_empty() {
                    time / 60.0
                } else {
                    time / 120.0
                };
                (line.id.0, peak, total, one_way_min)
            })
            .collect(),
        run_id,
        metrics: sim.metrics.clone(),
        patterns: demand.patterns.clone(),
        timings,
        agent_scale: demand.trips.agent_scale,
        sampled_visual_trips: sim.sampled_trajectories.len() + sim.transit_trajectories.len(),
    };

    state.set_sim_snapshot(SimSnapshot {
        run_id,
        city_revision: city_rev,
        network_revision: net_rev,
        demand_revision: demand_rev,
        demand_signature: demand_sig,
        cordon_signature: cordon_sig,
        world,
        transit: Arc::new(verified_net),
        demand: Arc::new(demand),
        sim: Arc::new(sim),
    });
    Ok(payload)
}

#[tauri::command]
pub async fn get_edge_loads_bin(
    run_id: Option<u64>,
    state: State<'_, AppState>,
) -> Result<tauri::ipc::Response, String> {
    let snap = state
        .current_sim_snapshot()
        .ok_or_else(|| "no simulation results available".to_string())?;
    if let Some(expected) = run_id {
        if snap.run_id != expected {
            return Err("simulation snapshot superseded before edge loads fetch".into());
        }
    }
    let bytes =
        tokio::task::spawn_blocking(move || encode_edge_loads_binary(&snap.world, &snap.sim))
            .await
            .map_err(|e| e.to_string())?;
    Ok(tauri::ipc::Response::new(bytes))
}

#[tauri::command]
pub async fn get_trajectories_bin(
    run_id: Option<u64>,
    state: State<'_, AppState>,
) -> Result<tauri::ipc::Response, String> {
    let snap = state
        .current_sim_snapshot()
        .ok_or_else(|| "no simulation results available".to_string())?;
    if let Some(expected) = run_id {
        if snap.run_id != expected {
            return Err("simulation snapshot superseded before trajectories fetch".into());
        }
    }
    let bytes =
        tokio::task::spawn_blocking(move || encode_trajectories_binary(&snap.world, &snap.sim))
            .await
            .map_err(|e| e.to_string())?;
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

// ---------------------------------------------------------------------------
// Stage 3: Multi-Modal Public Transit, GTFS, Vertical Cross-Section & Isochrones
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
pub struct TransitStopDto {
    pub id: u32,
    pub name: String,
    pub x: f32,
    pub y: f32,
    pub surface_elev_m: f32,
    pub depth_m: f32,
    pub mode: TransitMode,
    pub vertical_access_s: f32,
}

#[derive(Debug, Clone, Serialize)]
pub struct TransitLineDto {
    pub id: u16,
    pub name: String,
    pub color: [u8; 3],
    pub mode: TransitMode,
    pub lock_state: LockState,
    pub locked: bool,
    pub dedicated_lane: bool,
    pub tsp_enabled: bool,
    pub peak_headway_s: u32,
    pub offpeak_headway_s: u32,
    pub scheduled_runs: usize,
    pub stop_count: usize,
    pub length_km: f32,
    pub one_way_time_min: f32,
    pub peak_fleet: u32,
    pub total_fleet: u32,
    pub cut_and_cover_km: f32,
    pub deep_tbm_km: f32,
    pub max_depth_m: f32,
    pub max_grade_pct: f32,
    /// Ordered 3D ENU coordinates `[x, y, depth_m]` for deck.gl rendering.
    /// Surface modes have `depth_m == 0`; Metro carries real positive depth so X-Ray can render underground geometry.
    pub path_xy_depth: Vec<[f32; 3]>,
    pub stop_ids: Vec<u32>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DepotDto {
    pub id: u16,
    pub name: String,
    pub mode: TransitMode,
    pub x: f32,
    pub y: f32,
    pub capacity_vehicles: u32,
    pub land_cost_mult: f32,
}

#[derive(Debug, Clone, Serialize)]
pub struct TransitNetworkSnapshotDto {
    pub lines: Vec<TransitLineDto>,
    pub stops: Vec<TransitStopDto>,
    pub depots: Vec<DepotDto>,
    pub validation: ValidationReport,
    pub bike_access_enabled: bool,
    pub park_and_ride_enabled: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct AddTransitLineRequest {
    pub name: String,
    pub mode: TransitMode,
    pub waypoints_lonlat: Vec<[f64; 2]>,
    pub dedicated_lane: bool,
    pub tsp_enabled: bool,
    pub locked: bool,
    pub peak_headway_s: Option<u32>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct UpdateTransitLineRequest {
    pub line_id: u16,
    pub locked: Option<bool>,
    pub dedicated_lane: Option<bool>,
    pub tsp_enabled: Option<bool>,
    pub peak_headway_s: Option<u32>,
    pub offpeak_headway_s: Option<u32>,
    pub name: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct AddDepotRequest {
    pub name: String,
    pub mode: TransitMode,
    pub lon: f64,
    pub lat: f64,
    pub capacity_vehicles: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct GtfsImportDto {
    pub snapshot: TransitNetworkSnapshotDto,
    pub imported_lines: usize,
    pub imported_stops: usize,
    pub skipped_routes: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProfileSampleDto {
    pub dist_m: f32,
    pub surface_z_m: f32,
    pub alignment_z_m: f32,
    pub depth_m: f32,
    pub grade_pct: f32,
    pub regime: String,
    pub under_water: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProfileStationDto {
    pub name: String,
    pub dist_m: f32,
    pub surface_z_m: f32,
    pub alignment_z_m: f32,
    pub depth_m: f32,
    pub vertical_access_s: f32,
}

#[derive(Debug, Clone, Serialize)]
pub struct LineProfileDto {
    pub line_id: u16,
    pub name: String,
    pub mode: TransitMode,
    pub color: [u8; 3],
    pub total_length_m: f32,
    pub max_grade_pct: f32,
    pub max_depth_m: f32,
    pub cut_and_cover_m: f32,
    pub deep_tbm_m: f32,
    pub samples: Vec<ProfileSampleDto>,
    pub stations: Vec<ProfileStationDto>,
}

/// Computes cartographic parallel-offset centerlines for surface transit lines sharing the same
/// undirected street segments so overlapping Bus/BRT/Tram routes render side-by-side like a real
/// transit diagram instead of Z-fighting on top of each other. Solo streets stay dead-center (0m).
fn build_bundled_surface_paths(
    world: &CityWorld,
    net: &TransitNetwork,
) -> Vec<Option<(Vec<[f32; 3]>, f32)>> {
    use std::collections::BTreeMap;

    let g = &world.graph;
    let mode_rank = |m: TransitMode| -> u8 {
        match m {
            TransitMode::Tram => 0,
            TransitMode::Brt => 1,
            TransitMode::Bus => 2,
            TransitMode::Metro => 3,
        }
    };
    let ribbon_slot_m = |m: TransitMode| -> f32 {
        match m {
            TransitMode::Tram | TransitMode::Brt => 10.5, // 9m ribbon + 1.5m hairline gap
            TransitMode::Bus => 7.5,                      // 6m ribbon + 1.5m hairline gap
            TransitMode::Metro => 12.0,
        }
    };

    // 1) Group all surface lines traversing each canonical undirected street segment `(min(u,v), max(u,v))`.
    // Each entry: `(line_idx, dir_min_to_max, mode_rank, line_id_raw)`.
    let mut bundles: BTreeMap<(u32, u32), Vec<(usize, bool, u8, u16)>> = BTreeMap::new();
    for (li, line) in net.lines.iter().enumerate() {
        if line.metro_profile.is_some() || line.forward_edges.is_empty() {
            continue;
        }
        let mr = mode_rank(line.mode);
        let lid = line.id.0;
        for &e in &line.forward_edges {
            let ei = e.as_usize();
            if ei >= g.num_edges() {
                continue;
            }
            let u = g.edge_sources[ei].0;
            let v = g.edge_targets[ei].0;
            let key = if u <= v { (u, v) } else { (v, u) };
            let dir_min_to_max = u <= v;
            let list = bundles.entry(key).or_default();
            if !list.iter().any(|x| x.0 == li) {
                list.push((li, dir_min_to_max, mr, lid));
            }
        }
    }

    // 2) Deterministically order each shared street bundle by `(mode_rank, line_id)` and use
    //    `bundle[0]`'s traversal direction as the canonical orientation of that edge so co-routed
    //    lines NEVER swap sides around bends or across arbitrary OSM node IDs!
    //    Store `(canon_dir, offsets_by_line_idx)` per shared undirected segment.
    let mut bundle_offsets: BTreeMap<(u32, u32), (bool, Vec<(usize, f32)>)> = BTreeMap::new();
    for (key, mut list) in bundles {
        if list.len() <= 1 {
            continue;
        }
        list.sort_by_key(|&(_, _, mr, lid)| (mr, lid));
        let canon_dir = list[0].1;
        let total_w: f32 = list
            .iter()
            .map(|&(li, _, _, _)| ribbon_slot_m(net.lines[li].mode))
            .sum();
        let compress = if total_w > 38.0 { 38.0 / total_w } else { 1.0 };
        let mut cursor = -0.5 * total_w;
        let mut offs = Vec::with_capacity(list.len());
        for &(li, _, _, _) in &list {
            let w = ribbon_slot_m(net.lines[li].mode);
            let center = (cursor + 0.5 * w) * compress;
            cursor += w;
            offs.push((li, center));
        }
        bundle_offsets.insert(key, (canon_dir, offs));
    }

    // 3) Build miter-clamped parallel-offset polylines with smooth junction transitions.
    let mut out = vec![None; net.lines.len()];
    for (li, line) in net.lines.iter().enumerate() {
        if line.metro_profile.is_some() || line.forward_edges.is_empty() {
            continue;
        }
        let mut edge_offs: Vec<f32> = Vec::with_capacity(line.forward_edges.len());
        let mut mg = 0.0f32;
        for &e in &line.forward_edges {
            let ei = e.as_usize();
            if ei >= g.num_edges() {
                edge_offs.push(0.0);
                continue;
            }
            mg = mg.max(g.edge_max_grade_pct[ei]);
            let u = g.edge_sources[ei].0;
            let v = g.edge_targets[ei].0;
            let key = if u <= v { (u, v) } else { (v, u) };
            let my_dir = u <= v;
            let off = bundle_offsets
                .get(&key)
                .and_then(|(canon_dir, offs)| {
                    offs.iter().find(|&&(idx, _)| idx == li).map(|&(_, c)| {
                        if my_dir == *canon_dir {
                            c
                        } else {
                            -c
                        }
                    })
                })
                .unwrap_or(0.0);
            edge_offs.push(off);
        }
        for &e in &line.reverse_edges {
            let ei = e.as_usize();
            if ei < g.num_edges() {
                mg = mg.max(g.edge_max_grade_pct[ei]);
            }
        }

        // Assemble `(MetersXY, target_offset_m)` polyline with ~10m smooth ramp anchors at
        // junctions where a route enters/leaves a shared corridor.
        let mut raw_xy: Vec<core_types::MetersXY> = Vec::new();
        let mut raw_off: Vec<f32> = Vec::new();
        let push_pt = |xy: core_types::MetersXY,
                       off: f32,
                       rxy: &mut Vec<core_types::MetersXY>,
                       roff: &mut Vec<f32>| {
            if let Some(last) = rxy.last() {
                if last.distance_sq(xy) < 1e-4 {
                    if let Some(lo) = roff.last_mut() {
                        *lo = 0.5 * (*lo + off);
                    }
                    return;
                }
            }
            rxy.push(xy);
            roff.push(off);
        };

        let n_edges = line.forward_edges.len();
        for (idx_e, &e) in line.forward_edges.iter().enumerate() {
            let ei = e.as_usize();
            if ei >= g.num_edges() {
                continue;
            }
            let p0 = world.geometry.point_offsets[ei] as usize;
            let p1 = world.geometry.point_offsets[ei + 1] as usize;
            let slice = &world.geometry.points_xy[p0..p1];
            if slice.is_empty() {
                continue;
            }
            let off_e = edge_offs[idx_e];
            let prev_off = if idx_e > 0 {
                edge_offs[idx_e - 1]
            } else {
                off_e
            };
            let next_off = if idx_e + 1 < n_edges {
                edge_offs[idx_e + 1]
            } else {
                off_e
            };
            let start_changed = (prev_off - off_e).abs() > 0.25;
            let end_changed = (next_off - off_e).abs() > 0.25;
            let off_start = if start_changed {
                0.5 * (prev_off + off_e)
            } else {
                off_e
            };
            let off_end = if end_changed {
                0.5 * (off_e + next_off)
            } else {
                off_e
            };

            if slice.len() == 2 && (start_changed || end_changed) {
                let a = slice[0];
                let b = slice[1];
                let seg_len = a.distance_to(b);
                push_pt(a, off_start, &mut raw_xy, &mut raw_off);
                if seg_len > 22.0 {
                    let ramp = (10.0 / seg_len).min(0.32);
                    if start_changed {
                        push_pt(
                            core_types::MetersXY::new(
                                a.x + (b.x - a.x) * ramp,
                                a.y + (b.y - a.y) * ramp,
                            ),
                            off_e,
                            &mut raw_xy,
                            &mut raw_off,
                        );
                    }
                    if end_changed {
                        let t = 1.0 - ramp;
                        push_pt(
                            core_types::MetersXY::new(a.x + (b.x - a.x) * t, a.y + (b.y - a.y) * t),
                            off_e,
                            &mut raw_xy,
                            &mut raw_off,
                        );
                    }
                }
                push_pt(b, off_end, &mut raw_xy, &mut raw_off);
            } else {
                let last_k = slice.len() - 1;
                for (k, &xy) in slice.iter().enumerate() {
                    let off = if k == 0 {
                        off_start
                    } else if k == last_k {
                        off_end
                    } else {
                        off_e
                    };
                    push_pt(xy, off, &mut raw_xy, &mut raw_off);
                }
            }
        }

        // Apply miter-clamped lateral normal offset per vertex (fast-path zero work when all 0)
        let has_any_offset = raw_off.iter().any(|&o| o.abs() > 1e-3);
        let n_pts = raw_xy.len();
        let mut pts = Vec::with_capacity(n_pts);
        if !has_any_offset || n_pts < 2 {
            for xy in raw_xy {
                pts.push([xy.x, xy.y, 0.0]);
            }
        } else {
            let unit_right_normal =
                |a: core_types::MetersXY, b: core_types::MetersXY| -> (f32, f32) {
                    let dx = b.x - a.x;
                    let dy = b.y - a.y;
                    let len = (dx * dx + dy * dy).sqrt();
                    if len > 1e-4 {
                        (dy / len, -dx / len)
                    } else {
                        (0.0, 0.0)
                    }
                };
            for i in 0..n_pts {
                let xy = raw_xy[i];
                let off = raw_off[i];
                if off.abs() <= 1e-3 {
                    pts.push([xy.x, xy.y, 0.0]);
                    continue;
                }
                let (nx, ny) = if i == 0 {
                    unit_right_normal(raw_xy[0], raw_xy[1])
                } else if i + 1 == n_pts {
                    unit_right_normal(raw_xy[n_pts - 2], raw_xy[n_pts - 1])
                } else {
                    let n1 = unit_right_normal(raw_xy[i - 1], raw_xy[i]);
                    let n2 = unit_right_normal(raw_xy[i], raw_xy[i + 1]);
                    let mx = n1.0 + n2.0;
                    let my = n1.1 + n2.1;
                    let mlen = (mx * mx + my * my).sqrt();
                    if mlen > 0.25 {
                        let hx = mx / mlen;
                        let hy = my / mlen;
                        let dot = (hx * n2.0 + hy * n2.1).max(0.55);
                        let miter = (1.0 / dot).min(1.55);
                        (hx * miter, hy * miter)
                    } else {
                        n2
                    }
                };
                pts.push([xy.x + nx * off, xy.y + ny * off, 0.0]);
            }
        }
        out[li] = Some((pts, mg));
    }
    out
}

fn build_transit_snapshot(world: &CityWorld, net: &TransitNetwork) -> TransitNetworkSnapshotDto {
    let validation = validate_transit_network(world, net);

    let stops: Vec<TransitStopDto> = net
        .stops
        .iter()
        .map(|s| TransitStopDto {
            id: s.id.0,
            name: s.name.clone(),
            x: s.xy.x,
            y: s.xy.y,
            surface_elev_m: s.surface_elev_m,
            depth_m: s.depth_m(),
            mode: s.mode,
            vertical_access_s: s.vertical_access_s,
        })
        .collect();

    let mut bundled_surface = build_bundled_surface_paths(world, net);

    let lines: Vec<TransitLineDto> = net
        .lines
        .iter()
        .enumerate()
        .map(|(li, line)| {
            let round_trip_s = line.planning_round_trip_s(world, &net.stops);
            let one_way_s = if line.planning_cycle_s.is_some() {
                if line.is_loop || line.reverse_stops.is_empty() {
                    round_trip_s
                } else {
                    round_trip_s * 0.5
                }
            } else {
                line.free_flow_one_way_time_s(world, &net.stops)
            };
            let len_m = line.one_way_length_m(world, &net.stops);
            let (peak_fleet, total_fleet) = line.fleet_requirement_from_round_trip(round_trip_s);

            let (path_xy_depth, cut_m, tbm_m, max_depth, max_grade) =
                if let Some(ref prof) = line.metro_profile {
                    let pts: Vec<[f32; 3]> =
                        prof.samples.iter().map(|s| [s.x, s.y, s.depth_m]).collect();
                    (
                        pts,
                        prof.shallow_length_m,
                        prof.deep_tbm_length_m,
                        prof.max_depth_m,
                        prof.max_grade_pct,
                    )
                } else if let Some((pts, mg)) = bundled_surface[li].take() {
                    (pts, 0.0, 0.0, 0.0, mg)
                } else {
                    let pts: Vec<[f32; 3]> = line
                        .forward_stops
                        .iter()
                        .filter_map(|sid| net.stops.get(sid.as_usize()))
                        .map(|st| [st.xy.x, st.xy.y, st.depth_m()])
                        .collect();
                    (pts, 0.0, 0.0, 0.0, 0.0)
                };

            TransitLineDto {
                id: line.id.0,
                name: line.name.clone(),
                color: line.color,
                mode: line.mode,
                lock_state: line.lock_state,
                locked: line.lock_state.is_locked(),
                dedicated_lane: line.dedicated_lane,
                tsp_enabled: line.tsp_enabled,
                peak_headway_s: line.service.peak_headway_s,
                offpeak_headway_s: line.service.offpeak_headway_s,
                scheduled_runs: line.timetable.len(),
                stop_count: line.forward_stops.len(),
                length_km: len_m / 1000.0,
                one_way_time_min: one_way_s / 60.0,
                peak_fleet,
                total_fleet,
                cut_and_cover_km: cut_m / 1000.0,
                deep_tbm_km: tbm_m / 1000.0,
                max_depth_m: max_depth,
                max_grade_pct: max_grade,
                path_xy_depth,
                stop_ids: {
                    let mut ids: Vec<u32> = line.forward_stops.iter().map(|s| s.0).collect();
                    for s in &line.reverse_stops {
                        if !ids.contains(&s.0) {
                            ids.push(s.0);
                        }
                    }
                    ids
                },
            }
        })
        .collect();

    let depots: Vec<DepotDto> = net
        .depots
        .iter()
        .map(|d| DepotDto {
            id: d.id.0,
            name: d.name.clone(),
            mode: d.mode,
            x: d.xy.x,
            y: d.xy.y,
            capacity_vehicles: d.capacity_vehicles,
            land_cost_mult: d.land_cost_mult,
        })
        .collect();

    TransitNetworkSnapshotDto {
        lines,
        stops,
        depots,
        validation,
        bike_access_enabled: net.bike_access_enabled,
        park_and_ride_enabled: net.park_and_ride_enabled,
    }
}

#[tauri::command]
pub fn get_transit_network(
    state: State<'_, AppState>,
) -> Result<TransitNetworkSnapshotDto, String> {
    let world = state
        .current_world()
        .ok_or_else(|| "no active city loaded".to_string())?;
    let net = state.current_transit();
    Ok(build_transit_snapshot(&world, &net))
}

#[tauri::command]
pub async fn add_transit_line(
    req: AddTransitLineRequest,
    state: State<'_, AppState>,
) -> Result<TransitNetworkSnapshotDto, String> {
    let (city_rev, net_rev) = state.current_revisions();
    let world = state
        .current_world()
        .ok_or_else(|| "no active city loaded".to_string())?;
    if req.waypoints_lonlat.len() < 2 {
        return Err("at least 2 waypoints are required to build a transit line".into());
    }
    let waypoints: Vec<core_types::MetersXY> = req
        .waypoints_lonlat
        .iter()
        .map(|&[lon, lat]| world.meta.proj.to_local(LonLat::new(lon, lat)))
        .collect();

    let lock_state = if req.locked {
        LockState::ManualLocked
    } else {
        LockState::Proposed
    };

    // Perform heavy surface A* routing / 3D TBM metro profile solving OFF the main thread & OFF the write lock!
    let mut candidate_net = state.current_transit();
    let world_bg = Arc::clone(&world);
    let (updated_net, snapshot) = tokio::task::spawn_blocking(move || {
        let next_id_num = candidate_net
            .lines
            .iter()
            .map(|l| l.id.0.saturating_add(1))
            .max()
            .unwrap_or(0);
        let line_id = candidate_net
            .add_line_from_waypoints(
                &world_bg,
                req.name,
                req.mode,
                &waypoints,
                req.dedicated_lane,
                req.tsp_enabled,
                lock_state,
                None,
            )
            .ok_or_else(|| "failed to build transit line".to_string())?;

        if let Some(line) = candidate_net.lines.last_mut() {
            // Ensure unique monotonically increasing LineId even after deletions
            line.id = core_types::LineId::new(next_id_num.max(line_id.0));
            if let Some(hw) = req.peak_headway_s {
                line.service.peak_headway_s = hw.clamp(90, 3600);
                line.service.offpeak_headway_s =
                    (line.service.peak_headway_s * 3 / 2).clamp(120, 3600);
            }
        }
        let snap = build_transit_snapshot(&world_bg, &candidate_net);
        Ok::<_, String>((candidate_net, snap))
    })
    .await
    .map_err(|e| e.to_string())??;

    state.replace_transit_if_current((city_rev, net_rev), updated_net)?;
    Ok(snapshot)
}

#[tauri::command]
pub async fn update_transit_line(
    req: UpdateTransitLineRequest,
    state: State<'_, AppState>,
) -> Result<TransitNetworkSnapshotDto, String> {
    let world = state
        .current_world()
        .ok_or_else(|| "no active city loaded".to_string())?;
    let updated_net = {
        let mut guard = state
            .active_transit
            .write()
            .map_err(|_| "transit lock poisoned".to_string())?;

        let line = guard
            .lines
            .iter_mut()
            .find(|l| l.id.0 == req.line_id)
            .ok_or_else(|| format!("transit line #{} not found", req.line_id))?;

        if !line.timetable.is_empty()
            && (req.peak_headway_s.is_some() || req.offpeak_headway_s.is_some())
        {
            return Err("GTFS departures are fixed by the imported timetable".into());
        }
        let mut sim_changed = false;
        if let Some(locked) = req.locked {
            let existing = matches!(
                line.lock_state,
                LockState::ExistingLocked | LockState::ExistingEditable
            );
            line.lock_state = match (existing, locked) {
                (true, true) => LockState::ExistingLocked,
                (true, false) => LockState::ExistingEditable,
                (false, true) => LockState::ManualLocked,
                (false, false) => LockState::Proposed,
            };
        }
        if req.dedicated_lane.is_some() || req.tsp_enabled.is_some() {
            line.planning_cycle_s = None;
        }
        if let Some(ded) = req.dedicated_lane {
            let next_ded = line.mode == TransitMode::Brt || ded;
            if next_ded != line.dedicated_lane {
                line.dedicated_lane = next_ded;
                sim_changed = true;
            }
        }
        if let Some(tsp) = req.tsp_enabled {
            let next_tsp = matches!(line.mode, TransitMode::Tram | TransitMode::Brt) && tsp;
            if next_tsp != line.tsp_enabled {
                line.tsp_enabled = next_tsp;
                sim_changed = true;
            }
        }
        if let Some(hw) = req.peak_headway_s {
            let next_hw = hw.clamp(90, 3600);
            if next_hw != line.service.peak_headway_s {
                line.service.peak_headway_s = next_hw;
                sim_changed = true;
            }
        }
        if let Some(ohw) = req.offpeak_headway_s {
            let next_ohw = ohw.clamp(120, 3600);
            if next_ohw != line.service.offpeak_headway_s {
                line.service.offpeak_headway_s = next_ohw;
                sim_changed = true;
            }
        }
        if let Some(name) = req.name {
            if !name.trim().is_empty() {
                line.name = name.trim().to_string();
            }
        }
        // Only bump network_revision when simulation-affecting service/infra fields change
        // so locking or renaming a line preserves verified 24h economics, A/B diff & baseline!
        if sim_changed {
            state.bump_network_revision();
        }
        guard.clone()
    };

    tokio::task::spawn_blocking(move || build_transit_snapshot(&world, &updated_net))
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub fn delete_transit_line(
    line_id: u16,
    state: State<'_, AppState>,
) -> Result<TransitNetworkSnapshotDto, String> {
    let world = state
        .current_world()
        .ok_or_else(|| "no active city loaded".to_string())?;
    let mut guard = state
        .active_transit
        .write()
        .map_err(|_| "transit lock poisoned".to_string())?;
    guard.lines.retain(|l| l.id.0 != line_id);
    state.bump_network_revision();
    Ok(build_transit_snapshot(&world, &guard))
}

#[tauri::command]
pub fn add_depot(
    req: AddDepotRequest,
    state: State<'_, AppState>,
) -> Result<TransitNetworkSnapshotDto, String> {
    let world = state
        .current_world()
        .ok_or_else(|| "no active city loaded".to_string())?;
    let xy = world.meta.proj.to_local(LonLat::new(req.lon, req.lat));
    let mut guard = state
        .active_transit
        .write()
        .map_err(|_| "transit lock poisoned".to_string())?;
    let next_id = guard
        .depots
        .iter()
        .map(|d| d.id.0.saturating_add(1))
        .max()
        .unwrap_or(0);
    let assigned = guard.add_depot(&world, req.name, req.mode, xy, req.capacity_vehicles);
    if let Some(d) = guard.depots.last_mut() {
        let final_id = core_types::DepotId::new(next_id.max(assigned.0));
        if final_id != assigned {
            d.id = final_id;
            for l in &mut guard.lines {
                if l.depot_id == Some(assigned) {
                    l.depot_id = Some(final_id);
                }
            }
        }
    }
    state.bump_network_revision();
    Ok(build_transit_snapshot(&world, &guard))
}

#[tauri::command]
pub fn delete_depot(
    depot_id: u16,
    state: State<'_, AppState>,
) -> Result<TransitNetworkSnapshotDto, String> {
    let world = state
        .current_world()
        .ok_or_else(|| "no active city loaded".to_string())?;
    let mut guard = state
        .active_transit
        .write()
        .map_err(|_| "transit lock poisoned".to_string())?;
    guard.depots.retain(|d| d.id.0 != depot_id);
    for l in &mut guard.lines {
        if l.depot_id.map(|id| id.0) == Some(depot_id) {
            l.depot_id = None;
        }
    }
    state.bump_network_revision();
    Ok(build_transit_snapshot(&world, &guard))
}

#[tauri::command]
pub fn clear_transit(state: State<'_, AppState>) -> Result<TransitNetworkSnapshotDto, String> {
    let world = state
        .current_world()
        .ok_or_else(|| "no active city loaded".to_string())?;
    let mut guard = state
        .active_transit
        .write()
        .map_err(|_| "transit lock poisoned".to_string())?;
    *guard = TransitNetwork::default();
    state.bump_network_revision();
    Ok(build_transit_snapshot(&world, &guard))
}

#[tauri::command]
pub async fn import_gtfs_cmd(
    path: String,
    state: State<'_, AppState>,
) -> Result<GtfsImportDto, String> {
    let revisions = state.current_revisions();
    let world = state
        .current_world()
        .ok_or_else(|| "no active city loaded".to_string())?;
    let world_bg = Arc::clone(&world);
    let path_buf = PathBuf::from(path);

    let import = tokio::task::spawn_blocking(move || {
        import_gtfs_zip(&world_bg, &path_buf, true).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())??;

    let net = import.network;
    let imported_lines = net.lines.len();
    let imported_stops = net.stops.len();
    let snapshot = build_transit_snapshot(&world, &net);
    state.replace_transit_if_current(revisions, net)?;

    Ok(GtfsImportDto {
        snapshot,
        imported_lines,
        imported_stops,
        skipped_routes: import.skipped_patterns,
    })
}

fn build_osm_network(
    world: &CityWorld,
    current_net: &TransitNetwork,
    drafts: Vec<city_ingest::OsmTransitRouteDraft>,
) -> Result<(TransitNetwork, usize, usize), String> {
    if drafts.is_empty() {
        return Err(
            "No existing OSM tram, light_rail, or subway relations found in this zone.".into(),
        );
    }

    let mut net = TransitNetwork {
        bike_access_enabled: current_net.bike_access_enabled,
        park_and_ride_enabled: current_net.park_and_ride_enabled,
        ..Default::default()
    };
    let mut added = 0usize;
    let mut skipped = 0usize;
    let mut mode_has_lines = [false; 4];

    for d in drafts {
        let mode = match d.mode.as_str() {
            "Metro" => TransitMode::Metro,
            _ => TransitMode::Tram,
        };
        let waypoints: Vec<core_types::MetersXY> = d
            .stop_lonlats
            .iter()
            .map(|&ll| world.meta.proj.to_local(ll))
            .collect();
        let ded = mode == TransitMode::Tram;
        let tsp = mode == TransitMode::Tram;
        if net
            .add_line_from_waypoints_opts(
                world,
                d.name,
                mode,
                &waypoints,
                ded,
                tsp,
                LockState::ExistingLocked,
                d.color,
                false,
            )
            .is_some()
        {
            if let Some(line) = net.lines.last_mut() {
                line.service = if mode == TransitMode::Metro {
                    transit_model::ServiceProfile {
                        peak_headway_s: 240,
                        offpeak_headway_s: 360,
                        night_headway_s: None,
                    }
                } else {
                    transit_model::ServiceProfile {
                        peak_headway_s: 420,
                        offpeak_headway_s: 600,
                        night_headway_s: Some(1800),
                    }
                };
            }
            mode_has_lines[mode as usize] = true;
            added += 1;
        } else {
            skipped += 1;
        }
    }

    if added == 0 {
        return Err("OSM transit routes could not be snapped onto the local street graph.".into());
    }

    // Add existing baseline depots at dry peripheral sites sized strictly to the imported
    // fleet (no speculative +25% free spare capacity for proposed optimizer lines!).
    let sites = transit_opt::corridors::road_depot_sites(world);
    if sites.is_empty() {
        return Err("No dry road node available for an existing depot.".into());
    }
    for mode in [TransitMode::Tram, TransitMode::Metro] {
        if !mode_has_lines[mode as usize] {
            continue;
        }
        let total_fleet: u32 = net
            .lines
            .iter()
            .filter(|l| l.mode == mode)
            .map(|l| {
                let rt = l.planning_round_trip_s(world, &net.stops);
                l.fleet_requirement_from_round_trip(rt).1
            })
            .sum();
        let anchor_xy = net
            .lines
            .iter()
            .find(|l| l.mode == mode)
            .and_then(|l| l.forward_stops.first())
            .and_then(|sid| net.stops.get(sid.as_usize()))
            .map(|s| s.xy)
            .unwrap_or_else(|| core_types::MetersXY::new(0.0, 0.0));
        let depot_xy = transit_opt::pick_depot_site_near(&sites, anchor_xy, 0);
        let did = net.add_depot_raw(
            world,
            format!("Existing {mode:?} Depot"),
            mode,
            depot_xy,
            total_fleet,
            true,
        );
        for l in &mut net.lines {
            if l.mode == mode && l.depot_id.is_none() {
                l.depot_id = Some(did);
            }
        }
    }

    net.sync_park_and_ride_stops(core_types::MetersXY::new(0.0, 0.0));
    net.rebuild_transfers();
    Ok((net, added, skipped))
}

/// Queries OpenStreetMap Overpass for existing `tram`, `light_rail`, and `subway` relations
/// inside the active city's bbox and imports them as `ExistingLocked` Baseline A lines!
#[tauri::command]
pub async fn import_osm_transit_cmd(state: State<'_, AppState>) -> Result<GtfsImportDto, String> {
    let (city_rev, net_rev) = state.current_revisions();
    let world = state
        .current_world()
        .ok_or_else(|| "no active city loaded".to_string())?;
    let world_bg = Arc::clone(&world);
    let tile_cache = state.store.tile_cache().clone();
    let current_net = state.current_transit();

    let (net, imported_lines, skipped_routes) = tokio::task::spawn_blocking(move || {
        let cancel = city_ingest::CancelFlag::new();
        let drafts =
            city_ingest::fetch_osm_transit_routes(&world_bg.meta.bbox, &tile_cache, &cancel)
                .map_err(|e| e.to_string())?;

        build_osm_network(&world_bg, &current_net, drafts)
    })
    .await
    .map_err(|e| e.to_string())??;

    let imported_stops = net.stops.len();
    let snapshot = build_transit_snapshot(&world, &net);
    state.replace_transit_if_current((city_rev, net_rev), net)?;

    Ok(GtfsImportDto {
        snapshot,
        imported_lines,
        imported_stops,
        skipped_routes,
    })
}

/// Updates multimodal first/last-mile access options (`Bike+Ride` and `Park & Ride`) on the active network.
#[tauri::command]
pub fn set_transit_access_options(
    bike_access_enabled: bool,
    park_and_ride_enabled: bool,
    state: State<'_, AppState>,
) -> Result<TransitNetworkSnapshotDto, String> {
    let world = state
        .current_world()
        .ok_or_else(|| "no active city loaded".to_string())?;
    let mut guard = state
        .active_transit
        .write()
        .map_err(|_| "transit lock poisoned".to_string())?;
    guard.bike_access_enabled = bike_access_enabled;
    guard.park_and_ride_enabled = park_and_ride_enabled;
    guard.sync_park_and_ride_stops(core_types::MetersXY::new(0.0, 0.0));

    state.bump_network_revision();
    Ok(build_transit_snapshot(&world, &guard))
}

#[tauri::command]
pub async fn get_line_vertical_profile(
    line_id: u16,
    state: State<'_, AppState>,
) -> Result<Option<LineProfileDto>, String> {
    let world = state
        .current_world()
        .ok_or_else(|| "no active city loaded".to_string())?;
    let net = state.current_transit();
    tokio::task::spawn_blocking(move || build_line_vertical_profile(&world, &net, line_id))
        .await
        .map_err(|e| e.to_string())
}

fn build_line_vertical_profile(
    world: &CityWorld,
    net: &TransitNetwork,
    line_id: u16,
) -> Option<LineProfileDto> {
    let line = net.lines.iter().find(|l| l.id.0 == line_id)?;

    if let Some(ref prof) = line.metro_profile {
        let samples: Vec<ProfileSampleDto> = prof
            .samples
            .iter()
            .map(|s| ProfileSampleDto {
                dist_m: s.dist_m,
                surface_z_m: s.surface_z_m,
                alignment_z_m: s.tunnel_z_m,
                depth_m: s.depth_m,
                grade_pct: s.grade_pct,
                regime: match s.regime {
                    TunnelRegime::CutAndCover => "Cut-and-Cover".into(),
                    TunnelRegime::Transition => "Transition".into(),
                    TunnelRegime::DeepTbm => "Deep TBM".into(),
                },
                under_water: s.under_water,
            })
            .collect();

        let stations: Vec<ProfileStationDto> = prof
            .stations
            .iter()
            .map(|sp| {
                let st_name = line
                    .forward_stops
                    .get(sp.station_idx)
                    .and_then(|sid| net.stops.get(sid.as_usize()))
                    .map(|st| st.name.clone())
                    .unwrap_or_else(|| format!("Station #{}", sp.station_idx + 1));
                ProfileStationDto {
                    name: st_name,
                    dist_m: sp.dist_m,
                    surface_z_m: sp.surface_z_m,
                    alignment_z_m: sp.platform_z_m,
                    depth_m: sp.depth_m,
                    vertical_access_s: sp.vertical_access_s,
                }
            })
            .collect();

        return Some(LineProfileDto {
            line_id: line.id.0,
            name: line.name.clone(),
            mode: line.mode,
            color: line.color,
            total_length_m: prof.total_length_m,
            max_grade_pct: prof.max_grade_pct,
            max_depth_m: prof.max_depth_m,
            cut_and_cover_m: prof.shallow_length_m,
            deep_tbm_m: prof.deep_tbm_length_m,
            samples,
            stations,
        });
    }

    // Surface mode (Tram / BRT / Bus): build exact surface DEM longitudinal profile
    let mut raw_pts: Vec<core_types::MetersXY> = Vec::new();
    if !line.forward_edges.is_empty() {
        for &e in &line.forward_edges {
            let ei = e.as_usize();
            let p0 = world.geometry.point_offsets[ei] as usize;
            let p1 = world.geometry.point_offsets[ei + 1] as usize;
            for (k, &xy) in world.geometry.points_xy[p0..p1].iter().enumerate() {
                if k == 0 && !raw_pts.is_empty() {
                    continue;
                }
                raw_pts.push(xy);
            }
        }
    } else {
        for &sid in &line.forward_stops {
            if let Some(st) = net.stops.get(sid.as_usize()) {
                raw_pts.push(st.xy);
            }
        }
    }

    let mut samples = Vec::new();
    let mut cum_d = 0.0f32;
    let mut max_grade = 0.0f32;
    let mut prev_z = raw_pts.first().map(|&p| world.dem.sample(p)).unwrap_or(0.0);

    for (idx, &pt) in raw_pts.iter().enumerate() {
        let z = world.dem.sample(pt);
        let step_d = if idx == 0 {
            0.0
        } else {
            raw_pts[idx - 1].distance_to(pt)
        };
        cum_d += step_d;
        let grade = if step_d > 1.0 {
            ((z - prev_z) / step_d * 100.0).clamp(-25.0, 25.0)
        } else {
            0.0
        };
        max_grade = max_grade.max(grade.abs());
        prev_z = z;
        samples.push(ProfileSampleDto {
            dist_m: cum_d,
            surface_z_m: z,
            alignment_z_m: z,
            depth_m: 0.0,
            grade_pct: grade,
            regime: "Surface".into(),
            under_water: false,
        });
    }

    // Map each stop to nearest cumulative distance along surface polyline
    let mut stations = Vec::new();
    for &sid in &line.forward_stops {
        let Some(st) = net.stops.get(sid.as_usize()) else {
            continue;
        };
        let mut best_d = 0.0f32;
        let mut best_dist2 = f32::INFINITY;
        for (i, &pt) in raw_pts.iter().enumerate() {
            let d2 = pt.distance_sq(st.xy);
            if d2 < best_dist2 {
                best_dist2 = d2;
                best_d = samples[i].dist_m;
            }
        }
        stations.push(ProfileStationDto {
            name: st.name.clone(),
            dist_m: best_d,
            surface_z_m: st.surface_elev_m,
            alignment_z_m: st.surface_elev_m,
            depth_m: 0.0,
            vertical_access_s: st.vertical_access_s,
        });
    }

    Some(LineProfileDto {
        line_id: line.id.0,
        name: line.name.clone(),
        mode: line.mode,
        color: line.color,
        total_length_m: cum_d,
        max_grade_pct: max_grade,
        max_depth_m: 0.0,
        cut_and_cover_m: 0.0,
        deep_tbm_m: 0.0,
        samples,
        stations,
    })
}

#[tauri::command]
pub async fn compute_isochrone_cmd(
    lon: f64,
    lat: f64,
    dep_s: u32,
    mode: IsochroneMode,
    state: State<'_, AppState>,
) -> Result<IsochroneResult, String> {
    let world = state
        .current_world()
        .ok_or_else(|| "no active city loaded".to_string())?;
    let transit = state.current_transit();
    let sim_opt = state.current_sim();
    let origin_xy = world.meta.proj.to_local(LonLat::new(lon, lat));

    tokio::task::spawn_blocking(move || {
        let t_opt = if transit.lines.is_empty() {
            None
        } else {
            Some(&transit)
        };
        let tt_opt = sim_opt.as_ref().map(|s| s.period_road_tt.as_slice());
        compute_isochrone(&world, t_opt, tt_opt, origin_xy, dep_s, mode)
    })
    .await
    .map_err(|e| e.to_string())
}

// ---------------------------------------------------------------------------
// Stage 4: Economics (CAPEX/OPEX/NPV), Lock & Optimize Pareto Front, A/B Diff
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize)]
pub struct EconParamsRequest {
    pub realistic_budget: bool,
    pub max_capex_m: f64,
    pub max_annual_opex_m: f64,
    pub horizon_years: u32,
    pub discount_rate: f64,
    pub fare_per_boarding_usd: f64,
    pub include_farebox_revenue: bool,
}

impl EconParamsRequest {
    fn to_econ_config(&self) -> EconConfig {
        let budget_mode = if self.realistic_budget {
            BudgetMode::RealisticBudget {
                max_capex_m: self.max_capex_m.max(0.0),
                max_annual_opex_m: self.max_annual_opex_m.max(0.0),
            }
        } else {
            BudgetMode::InfiniteSandbox
        };
        EconConfig {
            budget_mode,
            horizon_years: self.horizon_years.clamp(10, 40),
            discount_rate: self.discount_rate.clamp(0.0, 0.20),
            fare_per_boarding_usd: self.fare_per_boarding_usd.max(0.0),
            include_farebox_revenue: self.include_farebox_revenue,
            regional_cost_mult: 1.0,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct RunOptimizerRequest {
    #[serde(default)]
    pub point_queues: bool,
    #[serde(default)]
    pub equilibrium_iters: u32,
    pub population: u32,
    pub econ: EconParamsRequest,
    pub weights: ObjectiveWeights,
    pub allowed_modes: Vec<TransitMode>,
    pub max_new_lines: usize,
    pub max_iterations: u32,
    pub pareto_count: usize,
    pub seed: u64,
    #[serde(default = "default_true")]
    pub use_rl_policy: bool,
    #[serde(default)]
    pub cordon_enabled: bool,
    #[serde(default)]
    pub cordon_lon: Option<f64>,
    #[serde(default)]
    pub cordon_lat: Option<f64>,
    #[serde(default)]
    pub cordon_radius_m: f32,
    #[serde(default)]
    pub cordon_toll_usd: f32,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize)]
pub struct ParetoAlternativeDto {
    pub id: u32,
    pub label: String,
    pub summary: String,
    pub score: f64,
    pub is_feasible: bool,
    pub within_budget: bool,
    pub line_count: usize,
    pub depot_count: usize,
    pub mode_counts: [usize; 4],
    pub fast_metrics: FastEvalMetrics,
    pub economics: EconomicsSummary,
    pub validation: ValidationReport,
}

#[derive(Debug, Clone, Serialize)]
pub struct OptimizationPayloadDto {
    pub used_simulated_roads: bool,
    pub run_id: u64,
    pub policy_name: Option<String>,
    pub evaluated_candidates: u32,
    pub feasible_candidates: u32,
    pub duration_ms: f64,
    pub baseline_avg_time_min: f32,
    pub baseline_car_vkt_km: f64,
    pub alternatives: Vec<ParetoAlternativeDto>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ApplyParetoPayloadDto {
    pub snapshot: TransitNetworkSnapshotDto,
    pub economics: EconomicsSummary,
}

fn trip_signature(snap: &SimSnapshot) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let t = &snap.demand.trips;
    let mut hash = DefaultHasher::new();
    t.agent_scale.hash(&mut hash);
    t.agent_id.hash(&mut hash);
    t.origin_node.hash(&mut hash);
    t.dest_node.hash(&mut hash);
    t.departure_s.hash(&mut hash);
    hash.finish()
}

fn current_journeys_and_vkt_saved(state: &AppState, snap: &SimSnapshot) -> (u32, f64) {
    let base = state.baseline_scenario.read().ok().and_then(|g| g.clone());
    let saved = base
        .filter(|a| {
            a.point_queues == snap.sim.config.point_queues
                && a.iterations == snap.sim.config.equilibrium_iters
                && a.demand_signature == snap.demand_signature
                && a.trip_signature == trip_signature(snap)
        })
        .map_or(0., |a| {
            a.metrics.total_vkt_km - snap.sim.metrics.total_vkt_km
        });
    (snap.sim.metrics.fare_journeys(), saved)
}

#[tauri::command]
pub fn evaluate_transit_economics(
    req: EconParamsRequest,
    state: State<'_, AppState>,
) -> Result<EconomicsSummary, String> {
    let world = state
        .current_world()
        .ok_or_else(|| "no active city loaded".to_string())?;
    let cfg = req.to_econ_config();
    if let Some(snap) = state.current_sim_snapshot().filter(|s| {
        (s.city_revision, s.network_revision) == state.current_revisions()
            && s.demand_revision == state.current_demand_revision()
    }) {
        let (journeys, vkt_saved) = current_journeys_and_vkt_saved(&state, &snap);
        Ok(evaluate_economics(
            &snap.world,
            &snap.transit,
            &cfg,
            journeys,
            vkt_saved,
        ))
    } else {
        Ok(evaluate_economics(
            &world,
            &state.current_transit(),
            &cfg,
            0,
            0.0,
        ))
    }
}

#[tauri::command]
pub fn cancel_optimizer(state: State<'_, AppState>) {
    state.cancel_opt();
}

#[tauri::command]
pub async fn run_optimizer_cmd(
    req: RunOptimizerRequest,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<OptimizationPayloadDto, String> {
    let (city_rev, net_rev) = state.current_revisions();
    let demand_rev = state.current_demand_revision();
    let run_id = state.next_opt_run_id();
    let world = state
        .current_world()
        .ok_or_else(|| "no active city loaded".to_string())?;
    let cordon_sig =
        if req.cordon_enabled && req.cordon_toll_usd > 0.0 && req.cordon_radius_m >= 100.0 {
            (
                true,
                req.cordon_radius_m.round() as i32,
                (req.cordon_toll_usd * 100.0).round() as i32,
            )
        } else {
            (false, 0, 0)
        };
    let brushes = state.current_demand_brushes();
    let effective_pop = effective_population_with_brushes(req.population, &brushes);
    let base_net = state.current_transit();
    let effective_fare = if req.econ.include_farebox_revenue {
        req.econ.fare_per_boarding_usd as f32
    } else {
        0.0
    };
    let existing_snap = state.current_sim_snapshot();
    let existing_demand = existing_snap
        .as_ref()
        .filter(|s| {
            s.demand_revision == demand_rev
                && s.demand.config.population == effective_pop
                && s.demand.config.seed == req.seed
                && s.demand.config.external_commuter_share == 0.14
        })
        .map(|s| Arc::clone(&s.demand));
    let existing_sim = existing_snap
        .as_ref()
        .filter(|s| {
            // Only reuse measured 24h road times as the FastEval no-transit baseline when the
            // cached simulation was itself a clean no-transit baseline (prevents double-counting
            // dedicated-lane penalties or biasing VKT relief against an already-built network!).
            s.transit.lines.is_empty()
                && s.demand_revision == demand_rev
                && s.demand.config.population == effective_pop
                && s.demand.config.seed == req.seed
                && s.demand.config.external_commuter_share == 0.14
                && (s.sim.config.transit_fare_usd - effective_fare).abs() < 0.001
                && s.sim.config.point_queues == req.point_queues
                && s.sim.config.equilibrium_iters == req.equilibrium_iters.clamp(1, 20)
                && s.cordon_signature == cordon_sig
        })
        .map(|s| Arc::clone(&s.sim));
    let used_simulated_roads = existing_sim.is_some();
    let active_policy = if req.use_rl_policy {
        state.current_policy()
    } else {
        None
    };
    let policy_name = active_policy.as_ref().map(|p| p.name.clone());
    let cancel = state.start_opt_cancel();

    let app_for_progress = app.clone();
    let run_id_ref = Arc::clone(&state.active_opt_run_id);
    let city_rev_ref = Arc::clone(&state.city_revision);
    let demand_rev_ref = Arc::clone(&state.demand_revision);
    let progress = Arc::new(move |p: OptimizerProgress| {
        if run_id_ref.load(std::sync::atomic::Ordering::Relaxed) == run_id
            && city_rev_ref.load(std::sync::atomic::Ordering::Relaxed) == city_rev
            && demand_rev_ref.load(std::sync::atomic::Ordering::Relaxed) == demand_rev
        {
            let _ = app_for_progress.emit("opt:progress", p);
        }
    });

    let world_bg = Arc::clone(&world);
    let opt_res = tokio::task::spawn_blocking(move || {
        // Reuse active demand if already synthesized for this population, else synthesize deterministically
        let demand = match existing_demand {
            Some(d) => d,
            None => {
                let d_cfg = DemandConfig {
                    population: effective_pop,
                    agent_scale: 0,
                    external_commuter_share: 0.14,
                    max_desire_lines: 160,
                    seed: req.seed,
                    brushes,
                };
                Arc::new(generate_demand(&world_bg, &d_cfg).map_err(|e| e.to_string())?)
            }
        };

        let opt_cfg = OptimizerConfig {
            econ: req.econ.to_econ_config(),
            weights: req.weights,
            allowed_modes: req.allowed_modes,
            max_new_lines: req.max_new_lines.clamp(1, 60),
            max_iterations: req.max_iterations.clamp(8, 200),
            pareto_count: req.pareto_count.clamp(2, 6),
            seed: req.seed,
        };
        let tt_opt = existing_sim.as_ref().map(|s| s.period_road_tt.as_slice());

        let mut opt_sim_cfg = SimConfig {
            point_queues: req.point_queues,
            equilibrium_iters: req.equilibrium_iters.clamp(1, 20),
            transit_fare_usd: effective_fare,
            seed: req.seed,
            ..SimConfig::default()
        };
        if req.cordon_enabled && req.cordon_toll_usd > 0.0 && req.cordon_radius_m >= 100.0 {
            let center = match (req.cordon_lon, req.cordon_lat) {
                (Some(lon), Some(lat)) => world_bg.meta.proj.to_local(LonLat::new(lon, lat)),
                _ => core_types::MetersXY::new(0.0, 0.0),
            };
            opt_sim_cfg.cordon_center = Some(center);
            opt_sim_cfg.cordon_radius_m = req.cordon_radius_m.clamp(200.0, 10_000.0);
            opt_sim_cfg.cordon_toll_usd = req.cordon_toll_usd.clamp(0.0, 40.0);
        }

        optimize_transit_network(
            &Problem {
                world: &world_bg,
                demand: &demand,
                network: &base_net,
                sim_config: &opt_sim_cfg,
                road_times: tt_opt,
            },
            &opt_cfg,
            active_policy.as_deref(),
            Some(&cancel),
            Some(progress),
        )
        .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())??;

    // Guard against stale runs: discard if city, demand brushes, transit lines, or run changed!
    let (cur_city_rev, cur_net_rev) = state.current_revisions();
    if cur_city_rev != city_rev
        || cur_net_rev != net_rev
        || state.current_demand_revision() != demand_rev
        || state.current_opt_run_id() != run_id
    {
        return Err(
            "Optimization result discarded because the city, demand, or transit network changed during the run."
                .into(),
        );
    }

    let alt_dtos: Vec<ParetoAlternativeDto> = opt_res
        .alternatives
        .iter()
        .map(|a| {
            let mut mode_counts = [0usize; 4];
            for l in &a.network.lines {
                mode_counts[l.mode as usize] += 1;
            }
            ParetoAlternativeDto {
                id: a.id,
                label: a.label.clone(),
                summary: a.summary.clone(),
                score: a.score,
                is_feasible: a.is_feasible,
                within_budget: a.within_budget,
                line_count: a.network.lines.len(),
                depot_count: a.network.depots.len(),
                mode_counts,
                fast_metrics: a.fast_metrics.clone(),
                economics: a.economics.clone(),
                validation: a.validation.clone(),
            }
        })
        .collect();

    let pre_opt_network = state
        .active_transit
        .read()
        .map_err(|_| "transit lock poisoned".to_string())?
        .clone();

    {
        let mut guard = state
            .active_pareto
            .write()
            .map_err(|_| "pareto lock poisoned".to_string())?;
        *guard = crate::state::ParetoArchive {
            run_id,
            city_revision: city_rev,
            network_revision: net_rev,
            demand_revision: demand_rev,
            last_applied_revision: None,
            pre_opt_network: Some(pre_opt_network),
            alternatives: opt_res.alternatives,
        };
    }

    Ok(OptimizationPayloadDto {
        used_simulated_roads,
        run_id,
        policy_name,
        evaluated_candidates: opt_res.evaluated_candidates,
        feasible_candidates: opt_res.feasible_candidates,
        duration_ms: opt_res.duration_ms,
        baseline_avg_time_min: opt_res.baseline_avg_time_min,
        baseline_car_vkt_km: opt_res.baseline_car_vkt_km,
        alternatives: alt_dtos,
    })
}

#[tauri::command]
pub async fn apply_pareto_solution(
    solution_id: u32,
    state: State<'_, AppState>,
) -> Result<ApplyParetoPayloadDto, String> {
    let world = state
        .current_world()
        .ok_or_else(|| "no active city loaded".to_string())?;
    let (cur_city_rev, cur_net_rev) = state.current_revisions();
    let cur_demand_rev = state.current_demand_revision();

    // Clone the chosen alternative under a brief read lock, then build the validation snapshot off-thread.
    let (alt, opt_run_id) = {
        let archive = state
            .active_pareto
            .read()
            .map_err(|_| "pareto lock poisoned".to_string())?;
        if archive.alternatives.is_empty() {
            return Err("No Pareto optimization results available to apply.".into());
        }
        if archive.run_id != state.current_opt_run_id() {
            return Err(
                "Stale Pareto alternative rejected: a newer optimization run was started.".into(),
            );
        }
        if archive.city_revision != cur_city_rev {
            return Err("Stale Pareto alternative rejected: active city has changed.".into());
        }
        if archive.demand_revision != cur_demand_rev {
            return Err(
                "Stale Pareto alternative rejected: demand brushes changed after optimization. Please re-run Lock & Optimize."
                    .into(),
            );
        }
        if archive.network_revision != cur_net_rev
            && archive.last_applied_revision != Some(cur_net_rev)
        {
            return Err(
                "Stale Pareto alternative rejected: transit lines or locks were edited after optimization. Please re-run Lock & Optimize."
                    .into(),
            );
        }

        let alt = archive
            .alternatives
            .iter()
            .find(|a| a.id == solution_id)
            .cloned()
            .ok_or_else(|| format!("Pareto alternative #{solution_id} not found"))?;
        (alt, archive.run_id)
    };

    let (alt, snapshot) = tokio::task::spawn_blocking(move || {
        let snap = build_transit_snapshot(&world, &alt.network);
        (alt, snap)
    })
    .await
    .map_err(|e| e.to_string())?;

    // Re-validate revisions under write lock before committing
    let (post_city_rev, post_net_rev) = state.current_revisions();
    if post_city_rev != cur_city_rev
        || post_net_rev != cur_net_rev
        || state.current_demand_revision() != cur_demand_rev
        || state.current_opt_run_id() != opt_run_id
    {
        return Err(
            "City, demand, or transit network changed while applying Pareto alternative.".into(),
        );
    }
    let mut archive = state
        .active_pareto
        .write()
        .map_err(|_| "pareto lock poisoned".to_string())?;
    let new_rev = state.replace_transit_if_current((cur_city_rev, cur_net_rev), alt.network)?;
    archive.last_applied_revision = Some(new_rev);

    Ok(ApplyParetoPayloadDto {
        snapshot,
        economics: alt.economics,
    })
}

#[tauri::command]
pub async fn restore_pre_optimizer_network(
    state: State<'_, AppState>,
) -> Result<TransitNetworkSnapshotDto, String> {
    let world = state
        .current_world()
        .ok_or_else(|| "no active city loaded".to_string())?;
    let (cur_city_rev, cur_net_rev) = state.current_revisions();

    let (prev_net, opt_run_id) = {
        let archive = state
            .active_pareto
            .read()
            .map_err(|_| "pareto lock poisoned".to_string())?;
        if archive.city_revision != cur_city_rev {
            return Err("Cannot restore: active city has changed.".into());
        }
        if archive.run_id != state.current_opt_run_id() {
            return Err("Cannot restore: a newer optimization run was started.".into());
        }
        if archive.network_revision != cur_net_rev
            && archive.last_applied_revision != Some(cur_net_rev)
        {
            return Err(
                "Cannot restore: network was manually edited after applying an optimizer result."
                    .into(),
            );
        }
        let prev = archive
            .pre_opt_network
            .clone()
            .ok_or_else(|| "No pre-optimizer network snapshot available.".to_string())?;
        (prev, archive.run_id)
    };

    let (prev_net, snapshot) = tokio::task::spawn_blocking(move || {
        let snap = build_transit_snapshot(&world, &prev_net);
        (prev_net, snap)
    })
    .await
    .map_err(|e| e.to_string())?;

    let (post_city_rev, post_net_rev) = state.current_revisions();
    if post_city_rev != cur_city_rev
        || post_net_rev != cur_net_rev
        || state.current_opt_run_id() != opt_run_id
    {
        return Err("City or network changed while restoring previous network.".into());
    }

    let mut archive = state
        .active_pareto
        .write()
        .map_err(|_| "pareto lock poisoned".to_string())?;
    let new_rev = state.replace_transit_if_current((cur_city_rev, cur_net_rev), prev_net)?;
    archive.last_applied_revision = Some(new_rev);

    Ok(snapshot)
}

#[tauri::command]
pub fn pin_scenario_baseline(
    name: String,
    req: EconParamsRequest,
    state: State<'_, AppState>,
) -> Result<String, String> {
    let world = state
        .current_world()
        .ok_or_else(|| "no active city loaded".to_string())?;
    let snap = state
        .current_sim_snapshot()
        .ok_or_else(|| "run a 24h simulation before pinning Scenario A baseline".to_string())?;
    if (snap.city_revision, snap.network_revision) != state.current_revisions()
        || snap.demand_revision != state.current_demand_revision()
    {
        return Err("Re-run the simulation before pinning this network".into());
    }
    let sim = &snap.sim;
    // Price Baseline A against the EXACT transit network that produced `snap` (never a later edit!)
    let net = &snap.transit;
    let cfg = req.to_econ_config();
    let boardings = sim.metrics.fare_journeys();
    let economics = evaluate_economics(&world, net, &cfg, boardings, 0.0);
    let pinned_name = if name.trim().is_empty() {
        "Baseline A".to_string()
    } else {
        name.trim().to_string()
    };

    if let Ok(mut g) = state.baseline_scenario.write() {
        *g = Some(PinnedScenario {
            name: pinned_name.clone(),
            population: snap.demand.config.population,
            demand_revision: snap.demand_revision,
            demand_signature: snap.demand_signature,
            trip_signature: trip_signature(&snap),
            iterations: sim.config.equilibrium_iters,
            point_queues: sim.config.point_queues,
            completed_times: sim.xray.completed_times(),
            metrics: sim.metrics.clone(),
            economics,
        });
    }
    Ok(pinned_name)
}

#[tauri::command]
pub fn clear_scenario_baseline(state: State<'_, AppState>) {
    if let Ok(mut g) = state.baseline_scenario.write() {
        *g = None;
    }
}

#[tauri::command]
pub async fn get_scenario_diff(
    req: EconParamsRequest,
    state: State<'_, AppState>,
) -> Result<Option<ScenarioDiff>, String> {
    let Some(snap) = state.current_sim_snapshot() else {
        return Ok(None);
    };
    if (snap.city_revision, snap.network_revision) != state.current_revisions()
        || snap.demand_revision != state.current_demand_revision()
    {
        return Ok(None);
    }
    let baseline = match state.baseline_scenario.read() {
        Ok(g) => g.clone(),
        Err(_) => None,
    };
    let Some(base) = baseline else {
        return Ok(None);
    };

    let cfg = req.to_econ_config();
    tokio::task::spawn_blocking(move || {
        let net = &snap.transit;
        let demand_changed = base.population != snap.demand.config.population
            || base.demand_signature != snap.demand_signature
            || base.trip_signature != trip_signature(&snap);
        let model_changed = base.point_queues != snap.sim.config.point_queues
            || base.iterations != snap.sim.config.equilibrium_iters;
        let comparable = !demand_changed && !model_changed;
        let (matched_trips, delta_avg_travel_time_min, delta_p90_travel_time_min) = if comparable {
            snap.sim
                .xray
                .paired_times(&base.completed_times, snap.demand.trips.agent_scale)
        } else {
            (0, None, None)
        };
        let vkt_saved = if comparable {
            base.metrics.total_vkt_km - snap.sim.metrics.total_vkt_km
        } else {
            0.
        };
        let cand_econ = evaluate_economics(
            &snap.world,
            net,
            &cfg,
            snap.sim.metrics.fare_journeys(),
            vkt_saved,
        );

        let candidate_name = if demand_changed {
            if base.population != snap.demand.config.population {
                format!(
                    "Current ({} lines · pop {}k→{}k)",
                    net.lines.len(),
                    base.population / 1000,
                    snap.demand.config.population / 1000
                )
            } else {
                format!("Current ({} lines · brushes changed)", net.lines.len())
            }
        } else {
            format!("Current ({} lines)", net.lines.len())
        };

        Some(ScenarioDiff {
            baseline_name: base.name,
            candidate_name,
            matched_trips,
            model_changed,
            delta_avg_travel_time_min,
            delta_p90_travel_time_min,
            delta_transit_share_pct: snap.sim.metrics.transit_share_pct
                - base.metrics.transit_share_pct,
            delta_car_share_pct: snap.sim.metrics.car_share_pct - base.metrics.car_share_pct,
            delta_car_vkt_km: snap.sim.metrics.total_vkt_km - base.metrics.total_vkt_km,
            delta_congestion_pct: (snap.sim.metrics.congestion_index
                - base.metrics.congestion_index)
                * 100.0,
            delta_capex_m: cand_econ.capex_total_m - base.economics.capex_total_m,
            delta_annual_opex_m: cand_econ.net_annual_subsidy_m
                - base.economics.net_annual_subsidy_m,
            delta_npv_net_m: cand_econ.npv_net_cost_m - base.economics.npv_net_cost_m,
            delta_annual_co2_saved_tons: cand_econ.annual_co2_saved_tons
                - base.economics.annual_co2_saved_tons,
            demand_changed,
        })
    })
    .await
    .map_err(|e| e.to_string())
}

// ---------------------------------------------------------------------------
// Stage 5: RL Neural Policy Plug-in (.onnx / .json)
// ---------------------------------------------------------------------------

#[tauri::command]
pub async fn load_rl_policy(
    path: String,
    state: State<'_, AppState>,
) -> Result<PolicySummary, String> {
    let path_buf = PathBuf::from(path);
    let policy = tokio::task::spawn_blocking(move || {
        MlpPolicy::load_from_path(&path_buf).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())??;
    let summary = policy.summary();
    let mut guard = state
        .active_policy
        .write()
        .map_err(|_| "policy lock poisoned".to_string())?;
    *guard = Some(Arc::new(policy));
    Ok(summary)
}

#[tauri::command]
pub fn clear_rl_policy(state: State<'_, AppState>) -> Result<(), String> {
    let mut guard = state
        .active_policy
        .write()
        .map_err(|_| "policy lock poisoned".to_string())?;
    *guard = None;
    Ok(())
}

#[tauri::command]
pub fn get_rl_policy_status(state: State<'_, AppState>) -> Option<PolicySummary> {
    state.current_policy().map(|p| p.summary())
}

// ---------------------------------------------------------------------------
// Interactive Land-Use / Demand Brushes (Residential / Jobs / Mixed)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize)]
pub struct AddDemandBrushRequest {
    pub lon: f64,
    pub lat: f64,
    pub radius_m: f32,
    pub kind: String,   // "residents" | "jobs" | "mixed"
    pub intensity: f32, // e.g. 1.0..=5.0
}

#[tauri::command]
pub fn list_demand_brushes(state: State<'_, AppState>) -> Vec<DemandBrushEntry> {
    state
        .demand_brushes
        .read()
        .map(|g| g.clone())
        .unwrap_or_default()
}

#[tauri::command]
pub fn add_demand_brush(
    req: AddDemandBrushRequest,
    state: State<'_, AppState>,
) -> Result<Vec<DemandBrushEntry>, String> {
    let world = state
        .current_world()
        .ok_or_else(|| "no active city loaded".to_string())?;
    let center = world.meta.proj.to_local(LonLat::new(req.lon, req.lat));
    let radius_m = req.radius_m.clamp(150.0, 2_500.0);
    let intensity = req.intensity.clamp(0.5, 6.0);
    let kind_norm = match req.kind.as_str() {
        "jobs" => "jobs",
        "mixed" => "mixed",
        _ => "residents",
    };
    // Reject brushes placed completely over water or outside the routable street graph so they
    // never inflate population without placing residents/jobs inside the brushed footprint!
    let r2 = radius_m * radius_m;
    let has_routable_node = world.graph.node_xy.iter().enumerate().any(|(u, xy)| {
        let dx = xy.x - center.x;
        let dy = xy.y - center.y;
        dx * dx + dy * dy <= r2
            && world
                .graph
                .outgoing_edge_range(core_types::NodeId::new(u as u32))
                .any(|e| {
                    world.graph.edge_access[e]
                        .intersects(core_types::AccessMask::CAR | core_types::AccessMask::WALK)
                })
    });
    if !has_routable_node {
        return Err(
            "No routable streets inside brush radius (water or outside city boundary).".to_string(),
        );
    }

    // Scale incremental development realistically by circle area (km²) and intensity,
    // rounded to crisp 500-person increments. Pure additive weights (multiplier = 1.0)
    // preserve existing residents across the rest of the city while adding the exact new cohort.
    let area_km2 = std::f32::consts::PI * (radius_m / 1000.0) * (radius_m / 1000.0);
    let raw_units = (area_km2 * 5_500.0 * intensity).clamp(1_000.0, 50_000.0);
    let rounded_units = (raw_units / 500.0).round() * 500.0;
    let (res_mult, job_mult, added_res, added_jobs, label) = match kind_norm {
        "jobs" => (
            1.0,
            1.0,
            0.0,
            rounded_units,
            format!("Jobs Hub (+{:.1}k jobs)", rounded_units / 1000.0),
        ),
        "mixed" => {
            let half = ((rounded_units * 0.6) / 500.0).round() * 500.0;
            (
                1.0,
                1.0,
                half,
                half,
                format!(
                    "Mixed (+{:.1}k res / +{:.1}k jobs)",
                    half / 1000.0,
                    half / 1000.0
                ),
            )
        }
        _ => (
            1.0,
            1.0,
            rounded_units,
            0.0,
            format!("Housing (+{:.1}k res)", rounded_units / 1000.0),
        ),
    };

    let mut guard = state
        .demand_brushes
        .write()
        .map_err(|_| "demand brushes lock poisoned".to_string())?;
    let next_id = guard.iter().map(|e| e.id).max().unwrap_or(0) + 1;
    guard.push(DemandBrushEntry {
        id: next_id,
        label,
        kind: kind_norm.to_string(),
        brush: DemandBrush {
            center,
            radius_m,
            residents_multiplier: res_mult,
            jobs_multiplier: job_mult,
            added_residents: added_res,
            added_jobs,
        },
    });
    let snapshot = guard.clone();
    drop(guard);
    state.bump_demand_revision();
    Ok(snapshot)
}

#[tauri::command]
pub fn clear_demand_brushes(state: State<'_, AppState>) -> Result<Vec<DemandBrushEntry>, String> {
    let mut guard = state
        .demand_brushes
        .write()
        .map_err(|_| "demand brushes lock poisoned".to_string())?;
    if guard.is_empty() {
        return Ok(Vec::new());
    }
    guard.clear();
    drop(guard);
    state.bump_demand_revision();
    Ok(Vec::new())
}

// ---------------------------------------------------------------------------
// Phase 3: City X-Ray — Select-Link Analysis & Agent Daily Tour Inspector
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
pub struct SelectLinkEdgeDto {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
    pub flow_veh: u32,
    pub norm_flow: f32,
}

#[derive(Debug, Clone, Serialize)]
pub struct SelectLinkOdDto {
    pub from_xy: [f32; 2],
    pub to_xy: [f32; 2],
    pub daily_vehicles: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct SelectLinkResultDto {
    pub edge_id: u32,
    pub road_class: String,
    pub click_xy: [f32; 2],
    pub edge_length_m: f32,
    pub daily_vehicles: u32,
    pub peak_congestion_ratio: f32,
    pub compute_ms: f64,
    pub bundle_edges: Vec<SelectLinkEdgeDto>,
    pub top_od_pairs: Vec<SelectLinkOdDto>,
    pub suggested_corridor_lonlat: Vec<[f64; 2]>,
}

#[derive(Debug, Clone, Serialize)]
pub struct AgentLegDto {
    pub trip_id: u32,
    pub purpose: String,
    pub departure_s: u32,
    pub duration_min: f32,
    pub mode: String,
    pub origin_xy: [f32; 2],
    pub dest_xy: [f32; 2],
    pub distance_km: f32,
}

#[derive(Debug, Clone, Serialize)]
pub struct AgentTourDto {
    pub agent_id: u32,
    pub selected_trip_id: u32,
    pub primary_mode: String,
    pub total_daily_travel_min: f32,
    pub legs: Vec<AgentLegDto>,
}

fn point_to_seg_dist2(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let dx = bx - ax;
    let dy = by - ay;
    let len2 = dx * dx + dy * dy;
    if len2 <= 1e-4 {
        let ex = px - ax;
        let ey = py - ay;
        return ex * ex + ey * ey;
    }
    let t = (((px - ax) * dx + (py - ay) * dy) / len2).clamp(0.0, 1.0);
    let qx = ax + t * dx;
    let qy = ay + t * dy;
    (px - qx) * (px - qx) + (py - qy) * (py - qy)
}

#[tauri::command]
pub async fn select_link_analysis(
    lon: f64,
    lat: f64,
    state: State<'_, AppState>,
) -> Result<Option<SelectLinkResultDto>, String> {
    let Some(snap) = state.current_sim_snapshot() else {
        return Ok(None);
    };
    tokio::task::spawn_blocking(move || {
        let t0 = std::time::Instant::now();
        let world = &snap.world;
        let g = &world.graph;
        let sim = &snap.sim;
        let demand = &snap.demand;
        let click = world.meta.proj.to_local(LonLat::new(lon, lat));

        // 1. Snap click to nearest car-accessible road edge using FULL curved polyline geometry (<= 95m),
        // gently preferring loaded arterials over empty residential side alleys under the cursor.
        let mut best_edge: Option<usize> = None;
        let mut best_score = f32::INFINITY;
        let max_d2 = 95.0f32 * 95.0f32;
        for e in 0..g.num_edges() {
            if !g.edge_access[e].contains(core_types::AccessMask::CAR) {
                continue;
            }
            let pts = world
                .geometry
                .edge_points(core_types::EdgeId::new(e as u32));
            let mut edge_d2 = f32::INFINITY;
            if pts.len() >= 2 {
                for w in pts.windows(2) {
                    let d2 = point_to_seg_dist2(click.x, click.y, w[0].x, w[0].y, w[1].x, w[1].y);
                    if d2 < edge_d2 {
                        edge_d2 = d2;
                    }
                }
            } else {
                let s = g.node_xy[g.edge_sources[e].as_usize()];
                let t = g.node_xy[g.edge_targets[e].as_usize()];
                edge_d2 = point_to_seg_dist2(click.x, click.y, s.x, s.y, t.x, t.y);
            }
            if edge_d2 >= max_d2 {
                continue;
            }
            let mut has_traffic = false;
            let base_idx = e * sim_engine::NUM_TIME_BINS;
            if base_idx + sim_engine::NUM_TIME_BINS <= sim.edge_congestion_x1000.len() {
                has_traffic = sim.edge_congestion_x1000
                    [base_idx..base_idx + sim_engine::NUM_TIME_BINS]
                    .iter()
                    .any(|&v| v > 0);
            }
            let class_bonus = match g.edge_road_class[e] {
                core_types::RoadClass::Motorway
                | core_types::RoadClass::Trunk
                | core_types::RoadClass::Primary
                | core_types::RoadClass::Secondary => 6.0f32,
                core_types::RoadClass::Tertiary => 3.0f32,
                _ => 0.0f32,
            };
            let traffic_bonus = if has_traffic { 14.0f32 } else { 0.0f32 };
            let score = edge_d2.sqrt() - traffic_bonus - class_bonus;
            if score < best_score {
                best_score = score;
                best_edge = Some(e);
            }
        }
        let Some(target_e) = best_edge else {
            return Ok(None);
        };
        let target_twin = g.edge_twins[target_e];
        let target_a = core_types::EdgeId::new(target_e as u32);
        let target_b = if target_twin.is_valid() {
            Some(target_twin)
        } else {
            None
        };

        // 2. Aggregate matching routes by unique `(r0, r1)` range FIRST (10x faster: expands each unique route once!)
        let xray = &sim.xray;
        let scale = demand.trips.agent_scale.max(1) as u32;
        let mut range_matches: std::collections::HashMap<(u32, u32), bool> =
            std::collections::HashMap::with_capacity(4096);
        let mut matching_range_weights: std::collections::HashMap<(u32, u32), u32> =
            std::collections::HashMap::with_capacity(1024);
        let mut od_counts: std::collections::HashMap<(u16, u16), u32> =
            std::collections::HashMap::with_capacity(256);
        let mut total_passing = 0u32;

        for (ci, &(r0, r1)) in xray.car_path_ranges.iter().enumerate() {
            let Some(&ti) = xray.car_trip_indices.get(ci) else {
                continue;
            };
            if !xray.completed[ti as usize] {
                continue;
            }
            let hits = *range_matches.entry((r0, r1)).or_insert_with(|| {
                let slice = &xray.car_path_edges[r0 as usize..r1 as usize];
                slice
                    .iter()
                    .any(|&eid| eid == target_a || Some(eid) == target_b)
            });
            if !hits {
                continue;
            }
            total_passing = total_passing.saturating_add(scale);
            *matching_range_weights.entry((r0, r1)).or_insert(0) += scale;
            if let Some(&ti) = xray.car_trip_indices.get(ci) {
                let oz = demand.trips.origin_zone[ti as usize];
                let dz = demand.trips.dest_zone[ti as usize];
                *od_counts.entry((oz, dz)).or_insert(0) += scale;
            }
        }

        let mut edge_counts: std::collections::HashMap<u32, u32> =
            std::collections::HashMap::with_capacity(1024);
        for ((r0, r1), weight) in matching_range_weights {
            let slice = &xray.car_path_edges[r0 as usize..r1 as usize];
            for &eid in slice {
                let ei = eid.as_usize();
                let tw = g.edge_twins[ei];
                let canon = if tw.is_valid() && tw.as_usize() < ei {
                    tw.0
                } else {
                    eid.0
                };
                *edge_counts.entry(canon).or_insert(0) += weight;
            }
        }

        // Peak congestion ratio on clicked road (max over 96 bins & twin)
        let mut peak_x1000 = 0u16;
        let base_a = target_e * sim_engine::NUM_TIME_BINS;
        if base_a + sim_engine::NUM_TIME_BINS <= sim.edge_congestion_x1000.len() {
            for &v in &sim.edge_congestion_x1000[base_a..base_a + sim_engine::NUM_TIME_BINS] {
                if v > peak_x1000 {
                    peak_x1000 = v;
                }
            }
        }
        if let Some(tb) = target_b {
            let base_b = tb.as_usize() * sim_engine::NUM_TIME_BINS;
            if base_b + sim_engine::NUM_TIME_BINS <= sim.edge_congestion_x1000.len() {
                for &v in &sim.edge_congestion_x1000[base_b..base_b + sim_engine::NUM_TIME_BINS] {
                    if v > peak_x1000 {
                        peak_x1000 = v;
                    }
                }
            }
        }

        // 3. Top 320 bundle edges for crisp <25KB map X-Ray highlight (deterministic tie-break!)
        let mut ranked_edges: Vec<(u32, u32)> = edge_counts.into_iter().collect();
        ranked_edges.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        ranked_edges.truncate(320);
        let max_flow = ranked_edges.first().map(|x| x.1).unwrap_or(1).max(1) as f32;
        let bundle_edges: Vec<SelectLinkEdgeDto> = ranked_edges
            .into_iter()
            .filter_map(|(eid, flow)| {
                let ei = eid as usize;
                if ei >= g.num_edges() {
                    return None;
                }
                let p0 = g.node_xy[g.edge_sources[ei].as_usize()];
                let p1 = g.node_xy[g.edge_targets[ei].as_usize()];
                Some(SelectLinkEdgeDto {
                    x0: p0.x,
                    y0: p0.y,
                    x1: p1.x,
                    y1: p1.y,
                    flow_veh: flow,
                    norm_flow: (flow as f32 / max_flow).clamp(0.05, 1.0),
                })
            })
            .collect();

        // 4. Top 5 OD pairs + suggested corridor passing through the SNAPPED link midpoint
        let s_xy = g.node_xy[g.edge_sources[target_e].as_usize()];
        let t_xy = g.node_xy[g.edge_targets[target_e].as_usize()];
        let mid_xy = [0.5 * (s_xy.x + t_xy.x), 0.5 * (s_xy.y + t_xy.y)];

        let mut ranked_od: Vec<((u16, u16), u32)> = od_counts.into_iter().collect();
        ranked_od.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        let zones = &demand.patterns.zones;
        let top_od_pairs: Vec<SelectLinkOdDto> = ranked_od
            .iter()
            .filter_map(|&((oz, dz), cnt)| {
                let za = zones.get(oz as usize)?;
                let zb = zones.get(dz as usize)?;
                if oz == dz {
                    return None;
                }
                Some(SelectLinkOdDto {
                    from_xy: [za.center_xy.x, za.center_xy.y],
                    to_xy: [zb.center_xy.x, zb.center_xy.y],
                    daily_vehicles: cnt,
                })
            })
            .take(5)
            .collect();

        let suggested_corridor_lonlat = if let Some(top) = top_od_pairs.first() {
            let ll_a = world
                .meta
                .proj
                .to_lon_lat(core_types::MetersXY::new(top.from_xy[0], top.from_xy[1]));
            let ll_m = world
                .meta
                .proj
                .to_lon_lat(core_types::MetersXY::new(mid_xy[0], mid_xy[1]));
            let ll_b = world
                .meta
                .proj
                .to_lon_lat(core_types::MetersXY::new(top.to_xy[0], top.to_xy[1]));
            vec![
                [ll_a.lon, ll_a.lat],
                [ll_m.lon, ll_m.lat],
                [ll_b.lon, ll_b.lat],
            ]
        } else {
            Vec::new()
        };

        Ok(Some(SelectLinkResultDto {
            edge_id: target_e as u32,
            road_class: format!("{:?}", g.edge_road_class[target_e]),
            click_xy: mid_xy,
            edge_length_m: g.edge_length_m[target_e],
            daily_vehicles: total_passing,
            peak_congestion_ratio: (peak_x1000 as f32) / 1000.0,
            compute_ms: t0.elapsed().as_secs_f64() * 1000.0,
            bundle_edges,
            top_od_pairs,
            suggested_corridor_lonlat,
        }))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn inspect_agent(
    trip_id: u32,
    state: State<'_, AppState>,
) -> Result<Option<AgentTourDto>, String> {
    let Some(snap) = state.current_sim_snapshot() else {
        return Ok(None);
    };
    tokio::task::spawn_blocking(move || {
        let demand = &snap.demand;
        let sim = &snap.sim;
        let g = &snap.world.graph;
        let ti = trip_id as usize;
        if ti >= demand.trips.len() {
            return Ok(None);
        }
        let aid = demand.trips.agent_id[ti];
        let mode_label = |m: u8| -> String {
            match m {
                0 => "Car".into(),
                1 => "Walk".into(),
                2 => "Transit".into(),
                3 => "Bike".into(),
                _ => "Unreachable".into(),
            }
        };

        let mut legs = Vec::new();
        let mut total_min = 0.0f32;
        for (idx, &a) in demand.trips.agent_id.iter().enumerate() {
            if a != aid {
                continue;
            }
            let o = g.node_xy[demand.trips.origin_node[idx].as_usize()];
            let d = g.node_xy[demand.trips.dest_node[idx].as_usize()];
            let m = sim.xray.trip_mode.get(idx).copied().unwrap_or(255);
            let dur_min = sim.xray.trip_duration_s.get(idx).copied().unwrap_or(0.0) / 60.0;
            total_min += dur_min;
            legs.push(AgentLegDto {
                trip_id: idx as u32,
                purpose: format!("{:?}", demand.trips.kind[idx]),
                departure_s: sim.xray.departure_s[idx].min(86_400),
                duration_min: dur_min,
                mode: if m == 255 {
                    mode_label(m)
                } else if sim.xray.departure_s[idx] >= 86_400 {
                    "Deferred".into()
                } else if !sim.xray.completed[idx] {
                    format!("{} · in progress", mode_label(m))
                } else {
                    mode_label(m)
                },
                origin_xy: [o.x, o.y],
                dest_xy: [d.x, d.y],
                distance_km: o.distance_to(d) / 1000.0,
            });
        }
        legs.sort_by_key(|l| l.departure_s);
        let primary_mode = sim
            .xray
            .trip_mode
            .get(ti)
            .copied()
            .map(mode_label)
            .unwrap_or_else(|| "Car".into());

        Ok(Some(AgentTourDto {
            agent_id: aid.0,
            selected_trip_id: trip_id,
            primary_mode,
            total_daily_travel_min: total_min,
            legs,
        }))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn save_html_report(path: String, html: String) -> Result<(), String> {
    let target = PathBuf::from(path);
    tokio::task::spawn_blocking(move || {
        std::fs::write(&target, html.as_bytes()).map_err(|e| format!("failed to save report: {e}"))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod e2e_tests {
    use super::*;
    use core_types::synthetic::build_grid_city;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn takt_v2_full_desktop_pipeline_end_to_end() {
        // 1. Synthesize realistic city + estimate auto-population
        let world = Arc::new(build_grid_city(10, 260.0));
        let est_pop = estimate_realistic_population(&world);
        assert!(est_pop >= 5_000 && est_pop <= 2_000_000);

        // 2. Demand synthesis with & without interactive DemandBrush
        let base_demand = generate_demand(
            &world,
            &DemandConfig {
                population: 12_000,
                agent_scale: 1,
                seed: 42,
                ..Default::default()
            },
        )
        .unwrap();
        let brushed_demand = generate_demand(
            &world,
            &DemandConfig {
                population: 12_000,
                agent_scale: 1,
                seed: 42,
                brushes: vec![DemandBrush {
                    center: core_types::MetersXY::new(500.0, 500.0),
                    radius_m: 450.0,
                    residents_multiplier: 3.5,
                    jobs_multiplier: 1.0,
                    added_residents: 250_000.0,
                    added_jobs: 0.0,
                }],
                ..Default::default()
            },
        )
        .unwrap();
        assert_ne!(
            base_demand.trips.origin_zone, brushed_demand.trips.origin_zone,
            "demand brush must alter spatial trip origins"
        );

        // 3. Baseline 24h Simulation + URDS / URTL / URTR v2 binary export
        let sim_cfg = SimConfig {
            equilibrium_iters: 4,
            max_visual_trips: 1_000,
            seed: 42,
            ..Default::default()
        };
        let router_cache = SimRouterCache::build_for_config(&world, &sim_cfg);
        let sim_base = run_meso_simulation_with_transit_and_cache(
            &world,
            &base_demand,
            None,
            &sim_cfg,
            Some(&router_cache),
            None,
            None,
        )
        .unwrap();
        assert!(sim_base.metrics.total_trips > 15_000);
        assert!(!sim_base.xray.car_path_ranges.is_empty());

        let urds = encode_roads_binary(&world);
        let urtl = encode_edge_loads_binary(&world, &sim_base);
        let urtr = encode_trajectories_binary(&world, &sim_base);
        assert_eq!(&urds[0..4], b"URDS");
        assert_eq!(&urtl[0..4], b"URTL");
        assert_eq!(&urtr[0..4], b"URTR");
        assert_eq!(u32::from_le_bytes(urtr[4..8].try_into().unwrap()), 2);

        // 4. Manual crossing Metro lines -> auto grade separation + vertical transfer link
        let mut net = TransitNetwork::default();
        net.add_depot(
            &world,
            "Metro Yard".into(),
            TransitMode::Metro,
            core_types::MetersXY::new(-1000.0, 1000.0),
            40,
        );
        net.add_line_from_waypoints(
            &world,
            "M1".into(),
            TransitMode::Metro,
            &[
                core_types::MetersXY::new(-900.0, 0.0),
                core_types::MetersXY::new(0.0, 0.0),
                core_types::MetersXY::new(900.0, 0.0),
            ],
            false,
            false,
            LockState::ManualLocked,
            None,
        )
        .unwrap();
        net.add_line_from_waypoints(
            &world,
            "M2".into(),
            TransitMode::Metro,
            &[
                core_types::MetersXY::new(0.0, -900.0),
                core_types::MetersXY::new(0.0, 0.0),
                core_types::MetersXY::new(0.0, 900.0),
            ],
            false,
            false,
            LockState::Proposed,
            None,
        )
        .unwrap();
        let val = validate_transit_network(&world, &net);
        assert!(
            val.is_valid,
            "crossing metros should auto-separate cleanly: {:?}",
            val.issues
        );
        assert!(net.transfers.iter().any(|t| t.is_metro_interchange));

        // 5. Lock & Optimize with Congestion Pricing Cordon + Live Evolution preview callback
        let mut cordon_sim_cfg = sim_cfg.clone();
        cordon_sim_cfg.cordon_center = Some(core_types::MetersXY::new(0.0, 0.0));
        cordon_sim_cfg.cordon_radius_m = 700.0;
        cordon_sim_cfg.cordon_toll_usd = 12.0;

        let preview_emits = Arc::new(AtomicUsize::new(0));
        let preview_counter = Arc::clone(&preview_emits);
        let opt_res = optimize_transit_network(
            &Problem {
                world: &world,
                demand: &base_demand,
                network: &net,
                sim_config: &cordon_sim_cfg,
                road_times: Some(&sim_base.period_road_tt),
            },
            &OptimizerConfig {
                max_new_lines: 4,
                max_iterations: 16,
                pareto_count: 4,
                seed: 2026,
                ..Default::default()
            },
            None,
            None,
            Some(Arc::new(move |p: OptimizerProgress| {
                if p.preview_lines
                    .as_ref()
                    .map(|v| !v.is_empty())
                    .unwrap_or(false)
                {
                    preview_counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
            })),
        )
        .unwrap();
        assert!(!opt_res.alternatives.is_empty());
        assert!(
            preview_emits.load(std::sync::atomic::Ordering::Relaxed) >= 1,
            "Live Evolution must emit at least one non-empty preview snapshot"
        );

        // 6. Scenario B 24h Verification with best Pareto network + Cordon Pricing
        let best_net = &opt_res.alternatives.last().unwrap().network;
        let sim_b = run_meso_simulation_with_transit_and_cache(
            &world,
            &base_demand,
            Some(best_net),
            &cordon_sim_cfg,
            Some(&router_cache),
            None,
            None,
        )
        .unwrap();
        assert!(
            sim_b.metrics.transit_share_pct > 5.0,
            "optimized network + cordon must achieve substantial PT share, got {:.1}%",
            sim_b.metrics.transit_share_pct
        );
        assert!(
            sim_b.metrics.car_share_pct < sim_base.metrics.car_share_pct,
            "Scenario B must reduce car share vs baseline"
        );

        // 7. Verify URTR v2 contains BOTH surface trips (with valid trip_ids) AND transit capsules
        let urtr_b = encode_trajectories_binary(&world, &sim_b);
        let num_trips = u32::from_le_bytes(urtr_b[8..12].try_into().unwrap()) as usize;
        let modes_off = u32::from_le_bytes(urtr_b[28..32].try_into().unwrap()) as usize;
        let tids_off = u32::from_le_bytes(urtr_b[32..36].try_into().unwrap()) as usize;
        let modes = &urtr_b[modes_off..modes_off + num_trips];
        assert!(
            modes.iter().any(|&m| m == 0),
            "URTR must contain car comets"
        );
        assert!(
            modes.iter().any(|&m| m == 2),
            "URTR must contain PT vehicle capsules"
        );

        // Extract a real sampled car trip_id and verify its agent tour in demand + xray
        let first_car_slot = modes.iter().position(|&m| m == 0).unwrap();
        let sampled_tid = u32::from_le_bytes(
            urtr_b[tids_off + first_car_slot * 4..tids_off + first_car_slot * 4 + 4]
                .try_into()
                .unwrap(),
        );
        assert!((sampled_tid as usize) < base_demand.trips.len());
        assert_eq!(sim_b.xray.trip_mode[sampled_tid as usize], 0);
        assert!(sim_b.xray.trip_duration_s[sampled_tid as usize] > 0.0);

        // 8. Verify canonical demand_brushes_signature stays 0 when cleared and is order-independent
        assert_eq!(AppState::demand_brushes_signature(&[]), 0);
        let b1 = demand_gen::DemandBrush {
            center: core_types::MetersXY::new(200.0, -150.0),
            radius_m: 450.0,
            residents_multiplier: 2.5,
            jobs_multiplier: 1.0,
            added_residents: 0.0,
            added_jobs: 0.0,
        };
        let b2 = demand_gen::DemandBrush {
            center: core_types::MetersXY::new(-300.0, 400.0),
            radius_m: 600.0,
            residents_multiplier: 1.0,
            jobs_multiplier: 3.0,
            added_residents: 0.0,
            added_jobs: 0.0,
        };
        let sig_ab = AppState::demand_brushes_signature(&[b1, b2]);
        let sig_ba = AppState::demand_brushes_signature(&[b2, b1]);
        assert_ne!(sig_ab, 0);
        assert_eq!(sig_ab, sig_ba);
    }
}

#[test]
fn osm_import_checks_existing_depot_and_access() {
    let city = core_types::synthetic::build_river_city();
    let draft = city_ingest::OsmTransitRouteDraft {
        name: "T1".into(),
        mode: "Tram".into(),
        color: None,
        stop_lonlats: [city.graph.node_xy[0], city.graph.node_xy[2]]
            .map(|xy| city.meta.proj.to_lon_lat(xy))
            .to_vec(),
    };
    let active = TransitNetwork {
        bike_access_enabled: true,
        park_and_ride_enabled: true,
        ..Default::default()
    };
    let (net, added, skipped) = build_osm_network(&city, &active, vec![draft]).unwrap();
    assert_eq!((added, skipped), (1, 0));
    let snapshot = build_transit_snapshot(&city, &net);
    assert!(snapshot.bike_access_enabled && snapshot.park_and_ride_enabled);
    assert_eq!(net.depots.len(), 1);
    assert_eq!(
        net.depots[0].capacity_vehicles,
        snapshot.lines[0].total_fleet
    );
    assert!(net.depots[0].xy.x.abs() > 75.0);
    assert!(net.depots[0].is_existing);
    assert_eq!(net.lines[0].lock_state, LockState::ExistingLocked);
}
#[cfg(test)]
#[test]
fn paired_times_exclude_unfinished_and_fares_exclude_transfers() {
    let candidate = sim_engine::SimXRayIndex {
        completed: vec![true, false, true],
        trip_duration_s: vec![120., 12., 500.],
        ..Default::default()
    };
    assert_eq!(
        candidate.paired_times(&[Some(180.), Some(30.), None], 2),
        (2, Some(-1.), Some(-1.))
    );
    assert_eq!(candidate.paired_times(&[None; 3], 2), (0, None, None));
    let m = SimMetrics {
        transit_trips: 10,
        denied_boardings: 2,
        ..Default::default()
    };
    assert_eq!(m.fare_journeys(), 8);
}

#[cfg(test)]
#[test]
fn shared_street_lines_offset_side_by_side_even_in_opposite_directions() {
    let city = core_types::synthetic::build_grid_city(6, 300.0);
    let a = city.graph.node_xy[0];
    let b = city.graph.node_xy[4];
    let mut net = TransitNetwork::default();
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
    // Solo line must stay dead-center along the road (y == a.y)
    let solo_snap = build_transit_snapshot(&city, &net);
    for pt in &solo_snap.lines[0].path_xy_depth {
        assert!(
            (pt[1] - a.y).abs() < 1e-3,
            "solo line must not offset laterally"
        );
    }

    // Add a Bus traversing the EXACT SAME street in the OPPOSITE direction (b -> a)
    net.add_line_from_waypoints(
        &city,
        "B1".into(),
        TransitMode::Bus,
        &[b, a],
        false,
        false,
        LockState::Proposed,
        None,
    )
    .unwrap();
    let shared_snap = build_transit_snapshot(&city, &net);
    let brt_y = shared_snap.lines[0].path_xy_depth[1][1];
    let bus_y = shared_snap.lines[1].path_xy_depth[1][1];
    let sep = (brt_y - bus_y).abs();
    assert!(
        sep >= 8.0 && sep <= 11.0,
        "shared BRT + opposite-direction Bus must separate cleanly (~9m), got sep={sep:.2}m (brt_y={brt_y:.2}, bus_y={bus_y:.2})"
    );
    // Verify consistent side along the entire shared street (no spurious mid-corridor crossings!)
    let sign0 = (brt_y - a.y).signum();
    for pt in &shared_snap.lines[0].path_xy_depth {
        assert_eq!(
            (pt[1] - a.y).signum(),
            sign0,
            "BRT must stay on the same side of centerline"
        );
    }
    let bus_sign0 = (bus_y - a.y).signum();
    assert_eq!(
        bus_sign0, -sign0,
        "Bus must sit on the opposite side of centerline from BRT"
    );
    for pt in &shared_snap.lines[1].path_xy_depth {
        assert_eq!(
            (pt[1] - a.y).signum(),
            bus_sign0,
            "Bus must stay on its side without crossing"
        );
    }
}
