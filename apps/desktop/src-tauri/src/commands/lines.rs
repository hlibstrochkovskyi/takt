//! Editing of lines and depots by hand.

use super::in_background;
use super::snapshot::{build_transit_snapshot, TransitNetworkSnapshotDto};
use crate::state::{write, AppState};
use core_types::{CityWorld, DepotId, LonLat, MetersXY};
use serde::Deserialize;
use tauri::State;
use transit_model::{LockState, TransitLine, TransitMode, TransitNetwork};

const PEAK_HEADWAYS_S: std::ops::RangeInclusive<u32> = 90..=3600;
const OFFPEAK_HEADWAYS_S: std::ops::RangeInclusive<u32> = 120..=3600;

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

#[tauri::command]
pub fn get_transit_network(
    state: State<'_, AppState>,
) -> Result<TransitNetworkSnapshotDto, String> {
    Ok(build_transit_snapshot(&*state.world()?, &state.network()))
}

/// Routes a line through the given points. This takes a while, so it happens on a copy.
#[tauri::command]
pub async fn add_transit_line(
    req: AddTransitLineRequest,
    state: State<'_, AppState>,
) -> Result<TransitNetworkSnapshotDto, String> {
    if req.waypoints_lonlat.len() < 2 {
        return Err("A line needs at least two points.".into());
    }
    let revisions = state.revisions();
    let world = state.world()?;
    let mut network = state.network();
    let (network, snapshot) = in_background(move || {
        add_line(&world, &mut network, req)?;
        let snapshot = build_transit_snapshot(&world, &network);
        Ok::<_, String>((network, snapshot))
    })
    .await??;
    state.replace_network(revisions, network)?;
    Ok(snapshot)
}

fn add_line(
    world: &CityWorld,
    network: &mut TransitNetwork,
    req: AddTransitLineRequest,
) -> Result<(), String> {
    let points = req.waypoints_lonlat.iter();
    let points: Vec<MetersXY> = points
        .map(|&[lon, lat]| world.meta.proj.to_local(LonLat::new(lon, lat)))
        .collect();
    let lock = if req.locked {
        LockState::ManualLocked
    } else {
        LockState::Proposed
    };
    network
        .add_line_from_waypoints(
            world,
            req.name,
            req.mode,
            &points,
            req.dedicated_lane,
            req.tsp_enabled,
            lock,
            None,
        )
        .ok_or("No route connects these points.")?;
    if let Some((line, headway)) = network.lines.last_mut().zip(req.peak_headway_s) {
        let peak = clamp(headway, PEAK_HEADWAYS_S);
        line.service.peak_headway_s = peak;
        line.service.offpeak_headway_s = clamp(peak * 3 / 2, OFFPEAK_HEADWAYS_S);
    }
    Ok(())
}

#[tauri::command]
pub async fn update_transit_line(
    req: UpdateTransitLineRequest,
    state: State<'_, AppState>,
) -> Result<TransitNetworkSnapshotDto, String> {
    let world = state.world()?;
    let network = {
        let mut network = write(&state.transit);
        let line = network
            .lines
            .iter_mut()
            .find(|line| line.id.0 == req.line_id)
            .ok_or_else(|| format!("transit line #{} not found", req.line_id))?;
        // Results of the simulation stay valid if only the name or the lock changed.
        if update_line(line, &req)? {
            state.network_changed();
        }
        network.clone()
    };
    in_background(move || build_transit_snapshot(&world, &network)).await
}

/// Returns true if the change affects travellers.
fn update_line(line: &mut TransitLine, req: &UpdateTransitLineRequest) -> Result<bool, String> {
    let new_headway = req.peak_headway_s.is_some() || req.offpeak_headway_s.is_some();
    if new_headway && !line.timetable.is_empty() {
        return Err("The imported timetable fixes the departures of this line.".into());
    }
    if let Some(name) = req
        .name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
    {
        line.name = name.into();
    }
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
    let service = |line: &TransitLine| {
        let headways = (line.service.peak_headway_s, line.service.offpeak_headway_s);
        (line.dedicated_lane, line.tsp_enabled, headways)
    };
    let before = service(line);
    if let Some(own_lane) = req.dedicated_lane {
        line.dedicated_lane = own_lane || line.mode == TransitMode::Brt;
    }
    if let Some(priority) = req.tsp_enabled {
        line.tsp_enabled = priority && matches!(line.mode, TransitMode::Tram | TransitMode::Brt);
    }
    if let Some(headway) = req.peak_headway_s {
        line.service.peak_headway_s = clamp(headway, PEAK_HEADWAYS_S);
    }
    if let Some(headway) = req.offpeak_headway_s {
        line.service.offpeak_headway_s = clamp(headway, OFFPEAK_HEADWAYS_S);
    }
    if (line.dedicated_lane, line.tsp_enabled) != (before.0, before.1) {
        // The line is now faster or slower than the imported or simulated round trip.
        line.planning_cycle_s = None;
    }
    Ok(service(line) != before)
}

fn clamp(headway_s: u32, range: std::ops::RangeInclusive<u32>) -> u32 {
    headway_s.clamp(*range.start(), *range.end())
}

#[tauri::command]
pub fn delete_transit_line(
    line_id: u16,
    state: State<'_, AppState>,
) -> Result<TransitNetworkSnapshotDto, String> {
    edit(&state, |_, network| {
        network.lines.retain(|line| line.id.0 != line_id)
    })
}

#[tauri::command]
pub fn add_depot(
    req: AddDepotRequest,
    state: State<'_, AppState>,
) -> Result<TransitNetworkSnapshotDto, String> {
    edit(&state, |world, network| {
        let xy = world.meta.proj.to_local(LonLat::new(req.lon, req.lat));
        network.add_depot(world, req.name, req.mode, xy, req.capacity_vehicles);
    })
}

#[tauri::command]
pub fn delete_depot(
    depot_id: u16,
    state: State<'_, AppState>,
) -> Result<TransitNetworkSnapshotDto, String> {
    let id = DepotId::new(depot_id);
    edit(&state, |_, network| {
        network.depots.retain(|depot| depot.id != id);
        for line in network
            .lines
            .iter_mut()
            .filter(|line| line.depot_id == Some(id))
        {
            line.depot_id = None;
        }
    })
}

#[tauri::command]
pub fn clear_transit(state: State<'_, AppState>) -> Result<TransitNetworkSnapshotDto, String> {
    edit(&state, |_, network| *network = TransitNetwork::default())
}

/// Turns bringing a bicycle to the stop and park-and-ride on or off.
#[tauri::command]
pub fn set_transit_access_options(
    bike_access_enabled: bool,
    park_and_ride_enabled: bool,
    state: State<'_, AppState>,
) -> Result<TransitNetworkSnapshotDto, String> {
    edit(&state, |_, network| {
        network.bike_access_enabled = bike_access_enabled;
        network.park_and_ride_enabled = park_and_ride_enabled;
        network.sync_park_and_ride_stops(MetersXY::new(0.0, 0.0));
    })
}

fn edit(
    state: &AppState,
    change: impl FnOnce(&CityWorld, &mut TransitNetwork),
) -> Result<TransitNetworkSnapshotDto, String> {
    let world = state.world()?;
    let mut network = write(&state.transit);
    change(&world, &mut network);
    state.network_changed();
    Ok(build_transit_snapshot(&world, &network))
}
