//! Import of existing networks from a timetable (GTFS) or from OpenStreetMap.

use super::snapshot::{build_transit_snapshot, TransitNetworkSnapshotDto};
use super::{in_background, text};
use crate::state::AppState;
use city_ingest::{fetch_osm_transit_routes, CancelFlag, OsmTransitRouteDraft};
use core_types::{CityWorld, MetersXY};
use serde::Serialize;
use std::path::PathBuf;
use tauri::State;
use transit_model::{import_gtfs_zip, LockState, ServiceProfile, TransitMode, TransitNetwork};
use transit_opt::{pick_depot_site_near, road_depot_sites};

#[derive(Debug, Clone, Serialize)]
pub struct GtfsImportDto {
    pub snapshot: TransitNetworkSnapshotDto,
    pub imported_lines: usize,
    pub imported_stops: usize,
    pub skipped_routes: usize,
}

/// A network, and how many routes could not be placed on the streets of the city.
struct Imported {
    network: TransitNetwork,
    skipped: usize,
}

#[tauri::command]
pub async fn import_gtfs_cmd(
    path: String,
    state: State<'_, AppState>,
) -> Result<GtfsImportDto, String> {
    let path = PathBuf::from(path);
    import(&state, move |world| {
        let import = import_gtfs_zip(world, &path, true).map_err(text)?;
        Ok(Imported {
            network: import.network,
            skipped: import.skipped_patterns,
        })
    })
    .await
}

/// Loads the tram and metro lines in the area of the city from OpenStreetMap.
#[tauri::command]
pub async fn import_osm_transit_cmd(state: State<'_, AppState>) -> Result<GtfsImportDto, String> {
    let tiles = state.store.tile_cache().clone();
    let active = state.network();
    import(&state, move |world| {
        let routes =
            fetch_osm_transit_routes(&world.meta.bbox, &tiles, &CancelFlag::new()).map_err(text)?;
        build_osm_network(world, &active, routes)
    })
    .await
}

async fn import(
    state: &AppState,
    load: impl FnOnce(&CityWorld) -> Result<Imported, String> + Send + 'static,
) -> Result<GtfsImportDto, String> {
    let revisions = state.revisions();
    let world = state.world()?;
    let (imported, snapshot) = in_background(move || {
        let imported = load(&world)?;
        let snapshot = build_transit_snapshot(&world, &imported.network);
        Ok::<_, String>((imported, snapshot))
    })
    .await??;
    let (imported_lines, imported_stops) =
        (imported.network.lines.len(), imported.network.stops.len());
    state.replace_network(revisions, imported.network)?;
    Ok(GtfsImportDto {
        snapshot,
        imported_lines,
        imported_stops,
        skipped_routes: imported.skipped,
    })
}

/// OpenStreetMap has no timetables, so the lines get a usual service.
fn usual_service(mode: TransitMode) -> ServiceProfile {
    let (peak_headway_s, offpeak_headway_s, night_headway_s) = match mode {
        TransitMode::Metro => (240, 360, None),
        _ => (420, 600, Some(1800)),
    };
    ServiceProfile {
        peak_headway_s,
        offpeak_headway_s,
        night_headway_s,
    }
}

fn build_osm_network(
    world: &CityWorld,
    active: &TransitNetwork,
    routes: Vec<OsmTransitRouteDraft>,
) -> Result<Imported, String> {
    if routes.is_empty() {
        return Err("OpenStreetMap has no tram, light rail or metro lines in this area.".into());
    }
    let mut network = TransitNetwork {
        bike_access_enabled: active.bike_access_enabled,
        park_and_ride_enabled: active.park_and_ride_enabled,
        ..Default::default()
    };
    let mut skipped = 0;
    for route in routes {
        let mode = match route.mode.as_str() {
            "Metro" => TransitMode::Metro,
            _ => TransitMode::Tram,
        };
        let stops = route.stop_lonlats.iter();
        let stops: Vec<MetersXY> = stops.map(|&stop| world.meta.proj.to_local(stop)).collect();
        let own_track = mode == TransitMode::Tram;
        let lock = LockState::ExistingLocked;
        let added = network.add_line_from_waypoints_opts(
            world,
            route.name,
            mode,
            &stops,
            own_track,
            own_track,
            lock,
            route.color,
            false,
        );
        match (added, network.lines.last_mut()) {
            (Some(_), Some(line)) => line.service = usual_service(mode),
            _ => skipped += 1,
        }
    }
    if network.lines.is_empty() {
        return Err("The lines from OpenStreetMap do not match the streets of this city.".into());
    }
    add_existing_depots(world, &mut network)?;
    network.sync_park_and_ride_stops(MetersXY::new(0.0, 0.0));
    network.rebuild_transfers();
    Ok(Imported { network, skipped })
}

/// Adds one depot per mode with just enough space for the vehicles of today, so that new lines
/// have to pay for theirs.
fn add_existing_depots(world: &CityWorld, network: &mut TransitNetwork) -> Result<(), String> {
    let sites = road_depot_sites(world);
    if sites.is_empty() {
        return Err("There is no street on dry land for the depot of the existing lines.".into());
    }
    for mode in [TransitMode::Tram, TransitMode::Metro] {
        let lines = network.lines.iter().filter(|line| line.mode == mode);
        let fleet = lines.map(|line| {
            let cycle_s = line.planning_round_trip_s(world, &network.stops);
            line.fleet_requirement_from_round_trip(cycle_s).1
        });
        let fleet: u32 = fleet.sum();
        let first_line = network.lines.iter().find(|line| line.mode == mode);
        let first_stop = first_line.and_then(|line| line.forward_stops.first());
        let Some(stop) = first_stop.and_then(|id| network.stops.get(id.as_usize())) else {
            continue;
        };
        let site = pick_depot_site_near(&sites, stop.xy, 0);
        let name = format!("Existing {mode:?} Depot");
        let depot = network.add_depot_raw(world, name, mode, site, fleet, true);
        let lines = network.lines.iter_mut().filter(|line| line.mode == mode);
        for line in lines.filter(|line| line.depot_id.is_none()) {
            line.depot_id = Some(depot);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_from_osm_are_locked_and_have_a_depot_for_their_fleet() {
        let city = core_types::synthetic::build_river_city();
        let ends = [city.graph.node_xy[0], city.graph.node_xy[2]];
        let route = OsmTransitRouteDraft {
            name: "T1".into(),
            mode: "Tram".into(),
            color: None,
            stop_lonlats: ends.map(|xy| city.meta.proj.to_lon_lat(xy)).to_vec(),
        };
        let active = TransitNetwork {
            bike_access_enabled: true,
            park_and_ride_enabled: true,
            ..Default::default()
        };
        let Imported { network, skipped } = build_osm_network(&city, &active, vec![route]).unwrap();
        assert_eq!((network.lines.len(), skipped), (1, 0));
        assert_eq!(network.lines[0].lock_state, LockState::ExistingLocked);
        let snapshot = build_transit_snapshot(&city, &network);
        assert!(snapshot.bike_access_enabled && snapshot.park_and_ride_enabled);
        assert_eq!(network.depots.len(), 1);
        let depot = &network.depots[0];
        assert!(depot.is_existing && depot.xy.x.abs() > 75.0);
        assert_eq!(depot.capacity_vehicles, snapshot.lines[0].total_fleet);
    }
}
