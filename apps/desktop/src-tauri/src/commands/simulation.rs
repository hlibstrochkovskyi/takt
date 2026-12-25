//! The simulation of a full day and its results for the map.

use super::{in_background, text};
use crate::state::{read, write, AppState, ReferenceDay, SimSnapshot};
use core_types::{CityWorld, LonLat, MetersXY, StageTiming};
use demand_gen::{generate_demand, DemandBrush, DemandConfig, DemandModel, DemandPatterns};
use serde::{Deserialize, Serialize};
use sim_engine::{
    encode_edge_loads_binary, encode_trajectories_binary,
    run_meso_simulation_with_transit_and_cache, SimConfig, SimMetrics, SimProgress, SimRouterCache,
};
use std::sync::Arc;
use tauri::{ipc::Response, AppHandle, Emitter, Manager, State};
use transit_model::{validate_transit_network, TransitNetwork, ValidationReport};

pub const MAX_SIM_ITERATIONS: u32 = 20;
const MAX_VISUAL_TRIPS: usize = 150_000;

/// Zone around the city centre, or another point, that cars pay to enter.
#[derive(Debug, Clone, Copy, Default, Deserialize)]
#[serde(default)]
pub struct CordonRequest {
    pub cordon_enabled: bool,
    pub cordon_lon: Option<f64>,
    pub cordon_lat: Option<f64>,
    pub cordon_radius_m: f32,
    pub cordon_toll_usd: f32,
}

impl CordonRequest {
    pub fn apply(&self, world: &CityWorld, config: &mut SimConfig) {
        if !self.cordon_enabled || self.cordon_toll_usd <= 0.0 || self.cordon_radius_m < 100.0 {
            return;
        }
        let center = self.cordon_lon.zip(self.cordon_lat);
        config.cordon_center = Some(center.map_or(MetersXY::new(0.0, 0.0), |(lon, lat)| {
            world.meta.proj.to_local(LonLat::new(lon, lat))
        }));
        config.cordon_radius_m = self.cordon_radius_m.clamp(200.0, 10_000.0);
        config.cordon_toll_usd = self.cordon_toll_usd.min(40.0);
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct RunSimRequest {
    pub population: u32,
    pub external_commuter_share: f32,
    pub equilibrium_iters: u32,
    pub point_queues: bool,
    pub seed: u64,
    pub max_visual_trips: usize,
    pub transit_fare_usd: f32,
    #[serde(flatten)]
    pub cordon: CordonRequest,
}

impl RunSimRequest {
    pub(super) fn sim_config(&self, world: &CityWorld) -> SimConfig {
        let mut config = SimConfig {
            equilibrium_iters: self.equilibrium_iters.clamp(1, MAX_SIM_ITERATIONS),
            point_queues: self.point_queues,
            max_visual_trips: self.max_visual_trips.min(MAX_VISUAL_TRIPS),
            seed: self.seed,
            transit_fare_usd: self.transit_fare_usd.max(0.0),
            ..Default::default()
        };
        self.cordon.apply(world, &mut config);
        config
    }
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
    /// Line, vehicles in the peak, the same with spares, and longest one-way time in minutes.
    pub verified_fleet: Vec<(u16, u32, u32, f32)>,
    pub verified_validation: ValidationReport,
}

/// Settings of the demand. Housing placed on the map adds to the population.
pub fn demand_config(
    population: u32,
    external_commuter_share: f32,
    seed: u64,
    brushes: Vec<DemandBrush>,
) -> DemandConfig {
    let added = brushes
        .iter()
        .map(|b| b.added_residents.max(0.0).round() as u32);
    let population = added.fold(population, u32::saturating_add);
    DemandConfig {
        population: population.clamp(5_000, 2_000_000),
        agent_scale: 0,
        external_commuter_share,
        max_desire_lines: 160,
        seed,
        brushes,
    }
}

#[tauri::command]
pub fn cancel_simulation(state: State<'_, AppState>) {
    state.sim_cancel.cancel();
}

#[tauri::command]
pub async fn run_simulation(
    req: RunSimRequest,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<SimulationPayload, String> {
    let revisions = state.revisions();
    let run_id = state.start_sim_run();
    let world = state.world()?;
    let network = state.network();
    let cancel = state.sim_cancel.start();
    let config = req.sim_config(&world);
    let brushes = state.brushes();
    let demand_config = demand_config(
        req.population,
        req.external_commuter_share,
        req.seed,
        brushes,
    );
    let known_demand = state.known_demand(&demand_config);
    let known_routers = read(&state.router_cache).clone();
    let known_routers = known_routers.filter(|(city, _)| *city == revisions.city);

    let progress = Arc::new(move |progress: SimProgress| {
        if app.state::<AppState>().latest_sim_run() == run_id {
            let _ = app.emit("sim:progress", progress);
        }
    });
    let world_bg = Arc::clone(&world);
    let (demand, sim, routers, network) = in_background(move || {
        progress(SimProgress {
            iteration: 0,
            total_iterations: config.equilibrium_iters,
            fraction: 0.02,
            message: "Generating the trips of the day".into(),
        });
        let demand = demand_or_new(&world_bg, &demand_config, known_demand)?;
        let routers = match known_routers {
            Some((_, routers)) if routers.matches(&world_bg, &config) => routers,
            _ => Arc::new(SimRouterCache::build_for_config(&world_bg, &config)),
        };
        let sim = run_meso_simulation_with_transit_and_cache(
            &world_bg,
            &demand,
            Some(&network).filter(|network| !network.lines.is_empty()),
            &config,
            Some(&routers),
            Some(&cancel),
            Some(progress),
        )
        .map_err(text)?;
        Ok::<_, String>((demand, Arc::new(sim), routers, network))
    })
    .await??;

    if state.revisions() != revisions || state.latest_sim_run() != run_id {
        return Err(
            "The city, demand or transit network changed during the simulation, so its \
                    result was discarded."
                .into(),
        );
    }
    *write(&state.router_cache) = Some((revisions.city, routers));
    if network.lines.is_empty() {
        *write(&state.reference_day) = Some(ReferenceDay {
            city: revisions.city,
            demand: Arc::clone(&demand),
            sim: Arc::clone(&sim),
        });
    }

    let mut network = network;
    let (required_fleet, depot_shortfall) = network.update_peak_fleet(&world, &sim.period_road_tt);
    let payload = SimulationPayload {
        run_id,
        metrics: sim.metrics.clone(),
        patterns: demand.patterns.clone(),
        timings: demand.timings.iter().chain(&sim.timings).cloned().collect(),
        agent_scale: demand.trips.agent_scale,
        sampled_visual_trips: sim.sampled_trajectories.len() + sim.transit_trajectories.len(),
        required_fleet,
        depot_shortfall,
        verified_fleet: fleet_per_line(&world, &network),
        verified_validation: validate_transit_network(&world, &network),
    };
    *write(&state.sim_snapshot) = Some(Arc::new(SimSnapshot {
        run_id,
        revisions,
        world,
        transit: Arc::new(network),
        demand,
        sim,
    }));
    Ok(payload)
}

/// Demand of an earlier run, or new one if there is none with these settings.
pub fn demand_or_new(
    world: &CityWorld,
    config: &DemandConfig,
    known: Option<Arc<DemandModel>>,
) -> Result<Arc<DemandModel>, String> {
    match known {
        Some(demand) => Ok(demand),
        None => generate_demand(world, config).map(Arc::new).map_err(text),
    }
}

fn fleet_per_line(world: &CityWorld, network: &TransitNetwork) -> Vec<(u16, u32, u32, f32)> {
    let lines = network.lines.iter().map(|line| {
        let cycle_s = line.planning_round_trip_s(world, &network.stops);
        let (peak, total) = line.fleet_requirement_from_round_trip(cycle_s);
        let directions = if line.is_loop || line.reverse_stops.is_empty() {
            1.0
        } else {
            2.0
        };
        (line.id.0, peak, total, cycle_s / directions / 60.0)
    });
    lines.collect()
}

#[tauri::command]
pub async fn get_edge_loads_bin(
    run_id: Option<u64>,
    state: State<'_, AppState>,
) -> Result<Response, String> {
    let run = finished_run(&state, run_id)?;
    in_background(move || Response::new(encode_edge_loads_binary(&run.world, &run.sim))).await
}

#[tauri::command]
pub async fn get_trajectories_bin(
    run_id: Option<u64>,
    state: State<'_, AppState>,
) -> Result<Response, String> {
    let run = finished_run(&state, run_id)?;
    in_background(move || Response::new(encode_trajectories_binary(&run.world, &run.sim))).await
}

/// The latest simulation, which must be `run_id` if that is given.
fn finished_run(state: &AppState, run_id: Option<u64>) -> Result<Arc<SimSnapshot>, String> {
    let run = state
        .latest_sim()
        .ok_or("no simulation results available")?;
    if run_id.is_some_and(|expected| expected != run.run_id) {
        return Err("a newer simulation has replaced this one".into());
    }
    Ok(run)
}
