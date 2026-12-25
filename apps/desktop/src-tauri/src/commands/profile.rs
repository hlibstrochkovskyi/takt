//! Height profile of a line, and how far one gets from a point.

use super::in_background;
use crate::state::AppState;
use core_types::{CityWorld, LonLat, MetersXY};
use serde::Serialize;
use sim_engine::{compute_isochrone, IsochroneMode, IsochroneResult};
use tauri::State;
use transit_model::{MetroVerticalProfile, TransitLine, TransitMode, TransitNetwork, TunnelRegime};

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

#[tauri::command]
pub async fn get_line_vertical_profile(
    line_id: u16,
    state: State<'_, AppState>,
) -> Result<Option<LineProfileDto>, String> {
    let world = state.world()?;
    let network = state.network();
    in_background(move || {
        let line = network.lines.iter().find(|line| line.id.0 == line_id)?;
        Some(match &line.metro_profile {
            Some(tunnel) => tunnel_profile(&network, line, tunnel),
            None => surface_profile(&world, &network, line),
        })
    })
    .await
}

fn tunnel_profile(
    network: &TransitNetwork,
    line: &TransitLine,
    tunnel: &MetroVerticalProfile,
) -> LineProfileDto {
    let samples = tunnel.samples.iter().map(|sample| ProfileSampleDto {
        dist_m: sample.dist_m,
        surface_z_m: sample.surface_z_m,
        alignment_z_m: sample.tunnel_z_m,
        depth_m: sample.depth_m,
        grade_pct: sample.grade_pct,
        regime: match sample.regime {
            TunnelRegime::CutAndCover => "Cut-and-Cover".into(),
            TunnelRegime::Transition => "Transition".into(),
            TunnelRegime::DeepTbm => "Deep TBM".into(),
        },
        under_water: sample.under_water,
    });
    let stations = tunnel.stations.iter().map(|station| {
        let stop = line.forward_stops.get(station.station_idx);
        let stop = stop.and_then(|id| network.stops.get(id.as_usize()));
        ProfileStationDto {
            name: stop.map_or_else(
                || format!("Station #{}", station.station_idx + 1),
                |stop| stop.name.clone(),
            ),
            dist_m: station.dist_m,
            surface_z_m: station.surface_z_m,
            alignment_z_m: station.platform_z_m,
            depth_m: station.depth_m,
            vertical_access_s: station.vertical_access_s,
        }
    });
    LineProfileDto {
        line_id: line.id.0,
        name: line.name.clone(),
        mode: line.mode,
        color: line.color,
        total_length_m: tunnel.total_length_m,
        max_grade_pct: tunnel.max_grade_pct,
        max_depth_m: tunnel.max_depth_m,
        cut_and_cover_m: tunnel.shallow_length_m,
        deep_tbm_m: tunnel.deep_tbm_length_m,
        samples: samples.collect(),
        stations: stations.collect(),
    }
}

/// Follows the terrain along the streets of the line, or between its stops if it has no route.
fn surface_profile(
    world: &CityWorld,
    network: &TransitNetwork,
    line: &TransitLine,
) -> LineProfileDto {
    let stops: Vec<_> = line
        .forward_stops
        .iter()
        .filter_map(|id| network.stops.get(id.as_usize()))
        .collect();
    let mut path: Vec<MetersXY> = Vec::new();
    for &edge in &line.forward_edges {
        // The first point of a street is the last one of the previous street.
        let known = usize::from(!path.is_empty());
        path.extend(world.geometry.edge_points(edge).iter().skip(known));
    }
    if path.is_empty() {
        path.extend(stops.iter().map(|stop| stop.xy));
    }

    let mut samples: Vec<ProfileSampleDto> = Vec::with_capacity(path.len());
    for (i, &point) in path.iter().enumerate() {
        let height = world.dem.sample(point);
        let step_m = if i == 0 {
            0.0
        } else {
            path[i - 1].distance_to(point)
        };
        let (dist_m, height_before) = samples
            .last()
            .map_or((0.0, height), |last| (last.dist_m, last.surface_z_m));
        let grade_pct = match step_m > 1.0 {
            true => ((height - height_before) / step_m * 100.0).clamp(-25.0, 25.0),
            false => 0.0,
        };
        samples.push(ProfileSampleDto {
            dist_m: dist_m + step_m,
            surface_z_m: height,
            alignment_z_m: height,
            depth_m: 0.0,
            grade_pct,
            regime: "Surface".into(),
            under_water: false,
        });
    }

    let stations = stops.iter().map(|stop| {
        let distance = |i: &usize| path[*i].distance_sq(stop.xy);
        let nearest = (0..path.len()).min_by(|a, b| distance(a).total_cmp(&distance(b)));
        ProfileStationDto {
            name: stop.name.clone(),
            dist_m: nearest.map_or(0.0, |i| samples[i].dist_m),
            surface_z_m: stop.surface_elev_m,
            alignment_z_m: stop.surface_elev_m,
            depth_m: 0.0,
            vertical_access_s: stop.vertical_access_s,
        }
    });
    LineProfileDto {
        line_id: line.id.0,
        name: line.name.clone(),
        mode: line.mode,
        color: line.color,
        total_length_m: samples.last().map_or(0.0, |last| last.dist_m),
        max_grade_pct: samples
            .iter()
            .map(|s| s.grade_pct.abs())
            .fold(0.0, f32::max),
        max_depth_m: 0.0,
        cut_and_cover_m: 0.0,
        deep_tbm_m: 0.0,
        stations: stations.collect(),
        samples,
    }
}

#[tauri::command]
pub async fn compute_isochrone_cmd(
    lon: f64,
    lat: f64,
    dep_s: u32,
    mode: IsochroneMode,
    state: State<'_, AppState>,
) -> Result<IsochroneResult, String> {
    let world = state.world()?;
    let network = state.network();
    let run = state.latest_sim();
    let origin = world.meta.proj.to_local(LonLat::new(lon, lat));
    in_background(move || {
        let network = Some(&network).filter(|network| !network.lines.is_empty());
        let road_times = run.as_ref().map(|run| &run.sim.period_road_tt[..]);
        compute_isochrone(&world, network, road_times, origin, dep_s, mode)
    })
    .await
}
