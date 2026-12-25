use crate::modes::{station_vertical_access_s, TransitMode};
use core_types::geo::point_in_polygon;
use core_types::{CityWorld, MetersXY};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[repr(u8)]
pub enum TunnelRegime {
    /// Built in an open pit, less than 15 m deep.
    CutAndCover = 0,
    /// Between 15 and 20 m deep, partly open and partly bored.
    Transition = 1,
    /// Bored below foundations and rivers.
    DeepTbm = 2,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ProfileSample {
    pub dist_m: f32,
    pub x: f32,
    pub y: f32,
    pub surface_z_m: f32,
    pub tunnel_z_m: f32,
    /// Below the surface.
    pub depth_m: f32,
    pub grade_pct: f32,
    pub under_water: bool,
    pub regime: TunnelRegime,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct StationProfilePoint {
    pub station_idx: usize,
    pub dist_m: f32,
    pub x: f32,
    pub y: f32,
    pub surface_z_m: f32,
    pub platform_z_m: f32,
    pub depth_m: f32,
    pub regime: TunnelRegime,
    pub vertical_access_s: f32,
}

/// Vertical alignment of an underground line.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MetroVerticalProfile {
    pub total_length_m: f32,
    pub samples: Vec<ProfileSample>,
    pub stations: Vec<StationProfilePoint>,
    pub max_grade_pct: f32,
    pub max_depth_m: f32,
    pub shallow_length_m: f32,
    pub deep_tbm_length_m: f32,
    pub water_crossing_length_m: f32,
}

const SAMPLE_STEP_M: f32 = 40.0;
const MIN_SHALLOW_COVER_M: f32 = 9.0;
/// Below the water surface: 6 m of water and 18 m of ground.
const MIN_DEPTH_UNDER_WATER_M: f32 = 24.0;
const MIN_DEPTH_UNDER_BUILDINGS_M: f32 = 20.0;
const MAX_GRADE: f32 = 0.04;
/// Smaller buildings have no deep foundations.
const DEEP_FOUNDATION_LEVELS: f32 = 3.0;
const DEEP_FOUNDATION_AREA_M2: f32 = 250.0;
/// Buildings are treated as circles of their footprint area with a radius in this range.
const BUILDING_RADIUS_M: (f32, f32) = (8.0, 45.0);

/// Crossing of the segments `a0`–`a1` and `b0`–`b1`, with its position along each from 0 to 1.
pub fn segment_intersection_2d(
    a0: MetersXY,
    a1: MetersXY,
    b0: MetersXY,
    b1: MetersXY,
) -> Option<(f32, f32, MetersXY)> {
    let r_x = a1.x - a0.x;
    let r_y = a1.y - a0.y;
    let s_x = b1.x - b0.x;
    let s_y = b1.y - b0.y;
    let denom = r_x * s_y - r_y * s_x;
    if denom.abs() < 1e-6 {
        return None;
    }
    let qpx = b0.x - a0.x;
    let qpy = b0.y - a0.y;
    let t = (qpx * s_y - qpy * s_x) / denom;
    let u = (qpx * r_y - qpy * r_x) / denom;
    if (0.0..=1.0).contains(&t) && (0.0..=1.0).contains(&u) {
        Some((t, u, MetersXY::new(a0.x + t * r_x, a0.y + t * r_y)))
    } else {
        None
    }
}

/// Point of the line on the map, about every 40 m and at each station.
struct TrackPoint {
    dist_m: f32,
    xy: MetersXY,
    station: Option<usize>,
}

fn track_points(stations: &[MetersXY]) -> Vec<TrackPoint> {
    let mut points = vec![TrackPoint {
        dist_m: 0.0,
        xy: stations[0],
        station: Some(0),
    }];
    let mut start_m = 0.0;
    for (i, pair) in stations.windows(2).enumerate() {
        let (a, b) = (pair[0], pair[1]);
        let length_m = a.distance_to(b).max(1.0);
        let steps = (length_m / SAMPLE_STEP_M).ceil() as usize;
        for k in 1..=steps {
            let t = k as f32 / steps as f32;
            points.push(TrackPoint {
                dist_m: start_m + t * length_m,
                xy: MetersXY::new(a.x + t * (b.x - a.x), a.y + t * (b.y - a.y)),
                station: (k == steps).then_some(i + 1),
            });
        }
        start_m += length_m;
    }
    points
}

/// Marks the points under water, and both neighbours of a canal that lies between them.
fn mark_water(world: &CityWorld, points: &[TrackPoint]) -> Vec<bool> {
    let mut under_water = vec![false; points.len()];
    for water in &world.water_bodies {
        let (min, max) = (water.bbox_min, water.bbox_max);
        let ring = &water.outer_ring;
        if ring.len() < 3 {
            continue;
        }
        for (i, pair) in points.windows(2).enumerate() {
            let (a, b) = (pair[0].xy, pair[1].xy);
            let apart = a.x.max(b.x) < min.x
                || a.x.min(b.x) > max.x
                || a.y.max(b.y) < min.y
                || a.y.min(b.y) > max.y;
            if apart {
                continue;
            }
            let (wet_a, wet_b) = (point_in_polygon(a, ring), point_in_polygon(b, ring));
            let crosses = !wet_a && !wet_b && {
                let shifted = ring.iter().skip(1).chain(ring.first());
                let mut shores = ring.iter().zip(shifted);
                shores.any(|(&p, &q)| segment_intersection_2d(a, b, p, q).is_some())
            };
            under_water[i] |= wet_a || crosses;
            under_water[i + 1] |= wet_b || crosses;
        }
    }
    under_water
}

/// Marks the points under buildings with deep foundations. The points are sorted into a grid, so
/// that each of the many buildings of a city only has to be compared with those around it.
fn mark_foundations(world: &CityWorld, points: &[TrackPoint]) -> Vec<bool> {
    const CELL_M: f32 = BUILDING_RADIUS_M.1;
    let cell = |xy: MetersXY| {
        (
            (xy.x / CELL_M).floor() as i32,
            (xy.y / CELL_M).floor() as i32,
        )
    };
    let mut grid: HashMap<(i32, i32), Vec<usize>> = HashMap::new();
    let (mut min, mut max) = (points[0].xy, points[0].xy);
    for (i, point) in points.iter().enumerate() {
        grid.entry(cell(point.xy)).or_default().push(i);
        min = MetersXY::new(min.x.min(point.xy.x), min.y.min(point.xy.y));
        max = MetersXY::new(max.x.max(point.xy.x), max.y.max(point.xy.y));
    }
    let mut marked = vec![false; points.len()];
    for b in &world.buildings {
        let at = b.centroid;
        let near = at.x >= min.x - CELL_M
            && at.x <= max.x + CELL_M
            && at.y >= min.y - CELL_M
            && at.y <= max.y + CELL_M;
        let deep =
            b.levels >= DEEP_FOUNDATION_LEVELS || b.footprint_area_m2 >= DEEP_FOUNDATION_AREA_M2;
        if !near || !deep {
            continue;
        }
        let radius = (b.footprint_area_m2 / std::f32::consts::PI).sqrt();
        let radius = radius.clamp(BUILDING_RADIUS_M.0, BUILDING_RADIUS_M.1);
        let (cx, cy) = cell(at);
        for key in (-1..=1).flat_map(|dx| (-1..=1).map(move |dy| (cx + dx, cy + dy))) {
            for &i in grid.get(&key).into_iter().flatten() {
                marked[i] |= points[i].xy.distance_sq(at) <= radius * radius;
            }
        }
    }
    marked
}

/// Lowers the tunnel where needed so that it is nowhere steeper than `MAX_GRADE`.
fn limit_grade(z: &mut [f32], points: &[TrackPoint]) {
    let rise = |i: usize| MAX_GRADE * (points[i].dist_m - points[i - 1].dist_m).max(0.1);
    for i in 1..z.len() {
        z[i] = z[i].min(z[i - 1] + rise(i));
    }
    for i in (1..z.len()).rev() {
        z[i - 1] = z[i - 1].min(z[i] + rise(i));
    }
}

/// Highest tunnel below `ceiling` that respects the grade, with rounded changes of slope.
fn tunnel_elevation(ceiling: &[f32], points: &[TrackPoint]) -> Vec<f32> {
    let mut z = ceiling.to_vec();
    limit_grade(&mut z, points);
    for _ in 0..2 {
        let before = z.clone();
        for i in 1..z.len() - 1 {
            let smooth = 0.25 * before[i - 1] + 0.5 * before[i] + 0.25 * before[i + 1];
            if smooth <= ceiling[i] {
                z[i] = smooth;
            }
        }
        limit_grade(&mut z, points);
    }
    z
}

fn regime(depth_m: f32) -> TunnelRegime {
    if depth_m < 15.0 {
        TunnelRegime::CutAndCover
    } else if depth_m < 20.0 {
        TunnelRegime::Transition
    } else {
        TunnelRegime::DeepTbm
    }
}

/// Finds a vertical alignment below the terrain, rivers and foundations.
/// `station_min_depths_m` keeps stations below those of other lines, and `ceilings` are
/// (distance along the line, highest elevation) where the line passes below another tunnel.
pub fn solve_metro_vertical_profile(
    world: &CityWorld,
    station_xys: &[MetersXY],
    station_min_depths_m: Option<&[f32]>,
    ceilings: &[(f32, f32)],
) -> MetroVerticalProfile {
    if station_xys.len() < 2 {
        return MetroVerticalProfile::default();
    }
    let points = track_points(station_xys);
    let surface: Vec<f32> = points.iter().map(|p| world.dem.sample(p.xy)).collect();
    let under_water = mark_water(world, &points);
    let foundations = mark_foundations(world, &points);
    let ceiling: Vec<f32> = (0..points.len())
        .map(|i| {
            let mut depth = if under_water[i] {
                MIN_DEPTH_UNDER_WATER_M
            } else if foundations[i] {
                MIN_DEPTH_UNDER_BUILDINGS_M
            } else {
                MIN_SHALLOW_COVER_M
            };
            let required = points[i].station.and_then(|s| station_min_depths_m?.get(s));
            depth = depth.max(required.copied().unwrap_or(0.0));
            ceilings
                .iter()
                .filter(|(dist_m, _)| (points[i].dist_m - dist_m).abs() <= SAMPLE_STEP_M)
                .fold(surface[i] - depth, |z, &(_, highest)| z.min(highest))
        })
        .collect();
    let tunnel = tunnel_elevation(&ceiling, &points);
    build_profile(&points, &surface, &tunnel, &under_water)
}

fn build_profile(
    points: &[TrackPoint],
    surface: &[f32],
    tunnel: &[f32],
    under_water: &[bool],
) -> MetroVerticalProfile {
    let mut profile = MetroVerticalProfile {
        total_length_m: points.last().map_or(0.0, |p| p.dist_m),
        ..Default::default()
    };
    let depth = |i: usize| (surface[i] - tunnel[i]).max(0.0);
    let grade_pct = |i: usize| {
        let run_m = (points[i].dist_m - points[i - 1].dist_m).max(0.1);
        (tunnel[i] - tunnel[i - 1]) / run_m * 100.0
    };
    for (i, point) in points.iter().enumerate() {
        let sample = ProfileSample {
            dist_m: point.dist_m,
            x: point.xy.x,
            y: point.xy.y,
            surface_z_m: surface[i],
            tunnel_z_m: tunnel[i],
            depth_m: depth(i),
            grade_pct: grade_pct(i.max(1)),
            under_water: under_water[i],
            regime: regime(depth(i)),
        };
        profile.max_depth_m = profile.max_depth_m.max(sample.depth_m);
        profile.max_grade_pct = profile.max_grade_pct.max(sample.grade_pct.abs());
        if let Some(station_idx) = point.station {
            profile.stations.push(StationProfilePoint {
                station_idx,
                dist_m: sample.dist_m,
                x: sample.x,
                y: sample.y,
                surface_z_m: sample.surface_z_m,
                platform_z_m: sample.tunnel_z_m,
                depth_m: sample.depth_m,
                regime: sample.regime,
                vertical_access_s: station_vertical_access_s(TransitMode::Metro, sample.depth_m),
            });
        }
        profile.samples.push(sample);
        if i == 0 {
            continue;
        }
        let length_m = point.dist_m - points[i - 1].dist_m;
        let wet_ends = u8::from(under_water[i - 1]) + u8::from(under_water[i]);
        profile.water_crossing_length_m += 0.5 * f32::from(wet_ends) * length_m;
        let bored = match regime(0.5 * (depth(i - 1) + depth(i))) {
            TunnelRegime::CutAndCover => 0.0,
            TunnelRegime::Transition => 0.5,
            TunnelRegime::DeepTbm => 1.0,
        };
        profile.deep_tbm_length_m += bored * length_m;
        profile.shallow_length_m += (1.0 - bored) * length_m;
    }
    profile
}
