//! The network as the window shows it.

use super::street_offsets::surface_paths;
use core_types::CityWorld;
use serde::Serialize;
use transit_model::{
    validate_transit_network, LockState, TransitLine, TransitMode, TransitNetwork, ValidationReport,
};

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
    /// Points `[x, y, depth_m]` of the way out. The depth is 0 on the surface.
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

pub fn build_transit_snapshot(
    world: &CityWorld,
    network: &TransitNetwork,
) -> TransitNetworkSnapshotDto {
    let paths = surface_paths(world, network);
    let lines = network.lines.iter().zip(paths);
    let stops = network.stops.iter().map(|stop| TransitStopDto {
        id: stop.id.0,
        name: stop.name.clone(),
        x: stop.xy.x,
        y: stop.xy.y,
        surface_elev_m: stop.surface_elev_m,
        depth_m: stop.depth_m(),
        mode: stop.mode,
        vertical_access_s: stop.vertical_access_s,
    });
    let depots = network.depots.iter().map(|depot| DepotDto {
        id: depot.id.0,
        name: depot.name.clone(),
        mode: depot.mode,
        x: depot.xy.x,
        y: depot.xy.y,
        capacity_vehicles: depot.capacity_vehicles,
        land_cost_mult: depot.land_cost_mult,
    });
    TransitNetworkSnapshotDto {
        lines: lines
            .map(|(line, path)| describe_line(world, network, line, path))
            .collect(),
        stops: stops.collect(),
        depots: depots.collect(),
        validation: validate_transit_network(world, network),
        bike_access_enabled: network.bike_access_enabled,
        park_and_ride_enabled: network.park_and_ride_enabled,
    }
}

fn describe_line(
    world: &CityWorld,
    network: &TransitNetwork,
    line: &TransitLine,
    surface_path: Option<Vec<[f32; 3]>>,
) -> TransitLineDto {
    let stops = &network.stops;
    let cycle_s = line.planning_round_trip_s(world, stops);
    let one_way_s = match line.planning_cycle_s {
        Some(_) if line.is_loop || line.reverse_stops.is_empty() => cycle_s,
        Some(_) => 0.5 * cycle_s,
        None => line.free_flow_one_way_time_s(world, stops),
    };
    let (peak_fleet, total_fleet) = line.fleet_requirement_from_round_trip(cycle_s);
    let tunnel = line.metro_profile.as_ref();
    let mut stop_ids: Vec<u32> = line.forward_stops.iter().map(|stop| stop.0).collect();
    for stop in &line.reverse_stops {
        if !stop_ids.contains(&stop.0) {
            stop_ids.push(stop.0);
        }
    }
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
        length_km: line.one_way_length_m(world, stops) / 1000.0,
        one_way_time_min: one_way_s / 60.0,
        peak_fleet,
        total_fleet,
        cut_and_cover_km: tunnel.map_or(0.0, |t| t.shallow_length_m / 1000.0),
        deep_tbm_km: tunnel.map_or(0.0, |t| t.deep_tbm_length_m / 1000.0),
        max_depth_m: tunnel.map_or(0.0, |t| t.max_depth_m),
        max_grade_pct: tunnel.map_or_else(|| steepest_street(world, line), |t| t.max_grade_pct),
        path_xy_depth: match tunnel {
            Some(tunnel) => tunnel
                .samples
                .iter()
                .map(|s| [s.x, s.y, s.depth_m])
                .collect(),
            None => surface_path.unwrap_or_else(|| path_between_stops(network, line)),
        },
        stop_ids,
    }
}

fn steepest_street(world: &CityWorld, line: &TransitLine) -> f32 {
    let edges = line.forward_edges.iter().chain(&line.reverse_edges);
    edges
        .map(|edge| world.graph.edge_max_grade_pct[edge.as_usize()])
        .fold(0.0, f32::max)
}

fn path_between_stops(network: &TransitNetwork, line: &TransitLine) -> Vec<[f32; 3]> {
    let stops = line
        .forward_stops
        .iter()
        .filter_map(|id| network.stops.get(id.as_usize()));
    stops
        .map(|stop| [stop.xy.x, stop.xy.y, stop.depth_m()])
        .collect()
}
