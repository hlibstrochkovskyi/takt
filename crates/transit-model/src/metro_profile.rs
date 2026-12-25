use crate::modes::{station_vertical_access_s, TransitMode};
use core_types::geo::point_in_polygon;
use core_types::{CityWorld, MetersXY};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[repr(u8)]
pub enum TunnelRegime {
    /// Shallow cut-and-cover (< 15m cover): cheap stations, penalized under dense building foundations.
    CutAndCover = 0,
    /// Transition zone (15–20m cover).
    Transition = 1,
    /// Deep TBM bore (>= 20m cover): freely passes under skyscrapers & rivers, expensive deep stations.
    DeepTbm = 2,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ProfileSample {
    pub dist_m: f32,
    pub x: f32,
    pub y: f32,
    pub surface_z_m: f32,
    pub tunnel_z_m: f32,
    /// Positive depth below surface (`surface_z_m - tunnel_z_m`).
    pub depth_m: f32,
    /// Signed longitudinal tunnel grade in percent (`%`).
    pub grade_pct: f32,
    pub under_water: bool,
    pub foundation_conflict: bool,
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

/// Complete 3D civil-engineering vertical alignment of an underground Metro line.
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
    pub foundation_conflict_length_m: f32,
}

const SAMPLE_STEP_M: f32 = 40.0;
const MIN_SHALLOW_COVER_M: f32 = 9.0;
/// Assumed water depth (6m) + riverbed crown cover (18m) = 24m minimum below DEM water surface.
const MIN_RIVER_WATER_SURFACE_DEPTH_M: f32 = 24.0;
const MIN_BUILDING_TBM_COVER_M: f32 = 20.0;
const MAX_METRO_GRADE: f32 = 0.04; // 4.0% hard civil engineering limit

/// Exact 2D proper/touching segment-segment intersection.
/// Returns `Some((t_a, t_b, point))` with `t_a, t_b in [0, 1]` when segments `a0->a1` and `b0->b1` cross.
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

fn is_under_water(world: &CityWorld, xy: MetersXY) -> bool {
    for wb in &world.water_bodies {
        if xy.x >= wb.bbox_min.x
            && xy.x <= wb.bbox_max.x
            && xy.y >= wb.bbox_min.y
            && xy.y <= wb.bbox_max.y
            && point_in_polygon(xy, &wb.outer_ring)
        {
            return true;
        }
    }
    false
}

/// Checks if a segment `a -> b` enters or crosses ANY water body polygon (even narrow canals < 40m).
fn segment_crosses_water(world: &CityWorld, a: MetersXY, b: MetersXY) -> bool {
    let min_x = a.x.min(b.x);
    let max_x = a.x.max(b.x);
    let min_y = a.y.min(b.y);
    let max_y = a.y.max(b.y);
    for wb in &world.water_bodies {
        if max_x < wb.bbox_min.x
            || min_x > wb.bbox_max.x
            || max_y < wb.bbox_min.y
            || min_y > wb.bbox_max.y
        {
            continue;
        }
        let ring = &wb.outer_ring;
        if ring.len() < 3 {
            continue;
        }
        for i in 0..ring.len() {
            let p0 = ring[i];
            let p1 = ring[(i + 1) % ring.len()];
            if segment_intersection_2d(a, b, p0, p1).is_some() {
                return true;
            }
        }
    }
    false
}

/// Checks if a point lies inside a dense building footprint (approximated by building radius).
fn near_building_foundation(world: &CityWorld, xy: MetersXY) -> bool {
    // Only consider substantial multi-story structures (levels >= 3 or area >= 250 m²)
    for b in &world.buildings {
        if b.levels < 3.0 && b.footprint_area_m2 < 250.0 {
            continue;
        }
        let r = (b.footprint_area_m2 / std::f32::consts::PI)
            .sqrt()
            .clamp(8.0, 45.0);
        if xy.distance_sq(b.centroid) <= r * r {
            return true;
        }
    }
    false
}

/// Solves a smooth, physically feasible 3D vertical alignment (`|grade| <= 4.0%`) for an
/// underground Metro line given station coordinates, terrain DEM, water bodies, and buildings.
///
/// Optional `station_min_depths_m` allows enforcing vertical separation at multi-line interchanges,
/// and `crossing_z_ceilings` enforces `(chainage_dist_m, max_tunnel_z_m)` upper bounds at mid-span
/// crossings with existing Metro tunnels!
pub fn solve_metro_vertical_profile(
    world: &CityWorld,
    station_xys: &[MetersXY],
    station_min_depths_m: Option<&[f32]>,
) -> MetroVerticalProfile {
    solve_metro_vertical_profile_with_crossings(world, station_xys, station_min_depths_m, &[])
}

pub fn solve_metro_vertical_profile_with_crossings(
    world: &CityWorld,
    station_xys: &[MetersXY],
    station_min_depths_m: Option<&[f32]>,
    crossing_z_ceilings: &[(f32, f32)],
) -> MetroVerticalProfile {
    if station_xys.len() < 2 {
        return MetroVerticalProfile::default();
    }

    // 1. Discretize alignment every ~40m along station-to-station segments
    let mut raw_pts: Vec<(f32, MetersXY, Option<usize>)> = Vec::new();
    let mut cum_dist = 0.0f32;
    raw_pts.push((0.0, station_xys[0], Some(0)));

    for seg in 0..(station_xys.len() - 1) {
        let a = station_xys[seg];
        let b = station_xys[seg + 1];
        let seg_len = a.distance_to(b).max(1.0);
        let steps = ((seg_len / SAMPLE_STEP_M).ceil() as usize).max(1);
        for k in 1..=steps {
            let t = (k as f32) / (steps as f32);
            let xy = MetersXY::new(a.x + t * (b.x - a.x), a.y + t * (b.y - a.y));
            let d = cum_dist + t * seg_len;
            let st_idx = if k == steps { Some(seg + 1) } else { None };
            raw_pts.push((d, xy, st_idx));
        }
        cum_dist += seg_len;
    }

    let m = raw_pts.len();
    let mut surface_z = vec![0.0f32; m];
    let mut under_water = vec![false; m];
    let mut near_bldg = vec![false; m];
    let mut max_allowed_z = vec![0.0f32; m];

    for i in 0..m {
        let (_, xy, _) = raw_pts[i];
        surface_z[i] = world.dem.sample(xy);
        under_water[i] = is_under_water(world, xy);
    }
    // Also detect narrow canals/rivers that lie completely between two 40m samples!
    for i in 1..m {
        if !under_water[i - 1]
            && !under_water[i]
            && segment_crosses_water(world, raw_pts[i - 1].1, raw_pts[i].1)
        {
            under_water[i - 1] = true;
            under_water[i] = true;
        }
    }

    for i in 0..m {
        let (dist_m, xy, st_idx) = raw_pts[i];
        let sz = surface_z[i];
        let uw = under_water[i];
        let nb = !uw && near_building_foundation(world, xy);

        let mut req_cover = if uw {
            MIN_RIVER_WATER_SURFACE_DEPTH_M
        } else if nb {
            MIN_BUILDING_TBM_COVER_M
        } else {
            MIN_SHALLOW_COVER_M
        };

        if let (Some(idx), Some(min_depths)) = (st_idx, station_min_depths_m) {
            if let Some(&forced_d) = min_depths.get(idx) {
                req_cover = req_cover.max(forced_d);
            }
        }

        let mut ceiling_z = sz - req_cover;
        // Apply exact mid-span crossing ceilings against existing Metro tunnels
        for &(c_dist, c_max_z) in crossing_z_ceilings {
            if (dist_m - c_dist).abs() <= SAMPLE_STEP_M {
                ceiling_z = ceiling_z.min(c_max_z);
            }
        }

        near_bldg[i] = nb;
        max_allowed_z[i] = ceiling_z;
    }

    // 2. Enforce hard <= 4.0% longitudinal grade via exact forward-backward lower envelope!
    // Every point starts at `max_allowed_z[i]`. Pushing z DOWN where needed guarantees:
    //   (a) z[i] <= max_allowed_z[i] everywhere (never breaches terrain, river bed, or TBM cover)
    //   (b) |z[i+1] - z[i]| <= MAX_METRO_GRADE * (dist[i+1] - dist[i]) everywhere!
    let mut tunnel_z = max_allowed_z.clone();
    // Forward pass: tunnel_z[i] <= tunnel_z[i-1] + MAX_GRADE * ds
    for i in 1..m {
        let ds = (raw_pts[i].0 - raw_pts[i - 1].0).max(0.1);
        let cap = tunnel_z[i - 1] + MAX_METRO_GRADE * ds;
        if tunnel_z[i] > cap {
            tunnel_z[i] = cap;
        }
    }
    // Backward pass: tunnel_z[i] <= tunnel_z[i+1] + MAX_GRADE * ds
    for i in (0..(m - 1)).rev() {
        let ds = (raw_pts[i + 1].0 - raw_pts[i].0).max(0.1);
        let cap = tunnel_z[i + 1] + MAX_METRO_GRADE * ds;
        if tunnel_z[i] > cap {
            tunnel_z[i] = cap;
        }
    }

    // Gentle 2-pass smoothing that NEVER violates `tunnel_z[i] <= max_allowed_z[i]` or 4% grade
    for _ in 0..2 {
        let prev = tunnel_z.clone();
        for i in 1..(m - 1) {
            let avg = 0.25 * prev[i - 1] + 0.5 * prev[i] + 0.25 * prev[i + 1];
            if avg <= max_allowed_z[i] {
                tunnel_z[i] = avg;
            }
        }
        for i in 1..m {
            let ds = (raw_pts[i].0 - raw_pts[i - 1].0).max(0.1);
            tunnel_z[i] = tunnel_z[i].min(tunnel_z[i - 1] + MAX_METRO_GRADE * ds);
        }
        for i in (0..(m - 1)).rev() {
            let ds = (raw_pts[i + 1].0 - raw_pts[i].0).max(0.1);
            tunnel_z[i] = tunnel_z[i].min(tunnel_z[i + 1] + MAX_METRO_GRADE * ds);
        }
    }

    // 3. Build output profile & engineering summary lengths
    let mut samples = Vec::with_capacity(m);
    let mut stations = Vec::with_capacity(station_xys.len());
    let mut max_grade_pct = 0.0f32;
    let mut max_depth_m = 0.0f32;
    let mut shallow_length_m = 0.0f32;
    let mut deep_tbm_length_m = 0.0f32;
    let mut water_crossing_length_m = 0.0f32;
    let mut foundation_conflict_length_m = 0.0f32;

    for i in 0..m {
        let (dist_m, xy, st_idx) = raw_pts[i];
        let depth_m = (surface_z[i] - tunnel_z[i]).max(0.0);
        if depth_m > max_depth_m {
            max_depth_m = depth_m;
        }
        let grade_pct = if i > 0 {
            let ds = (dist_m - raw_pts[i - 1].0).max(0.1);
            ((tunnel_z[i] - tunnel_z[i - 1]) / ds) * 100.0
        } else if m > 1 {
            let ds = (raw_pts[1].0 - dist_m).max(0.1);
            ((tunnel_z[1] - tunnel_z[0]) / ds) * 100.0
        } else {
            0.0
        };
        if grade_pct.abs() > max_grade_pct {
            max_grade_pct = grade_pct.abs();
        }

        let regime = if depth_m < 15.0 {
            TunnelRegime::CutAndCover
        } else if depth_m < 20.0 {
            TunnelRegime::Transition
        } else {
            TunnelRegime::DeepTbm
        };
        let foundation_conflict = near_bldg[i] && depth_m < 15.0;

        if i > 0 {
            let seg_ds = dist_m - raw_pts[i - 1].0;
            if under_water[i] && under_water[i - 1] {
                water_crossing_length_m += seg_ds;
            } else if under_water[i] || under_water[i - 1] {
                water_crossing_length_m += 0.5 * seg_ds;
            }
            if foundation_conflict {
                foundation_conflict_length_m += seg_ds;
            }
            let avg_depth = 0.5 * (depth_m + (surface_z[i - 1] - tunnel_z[i - 1]).max(0.0));
            if avg_depth < 15.0 {
                shallow_length_m += seg_ds;
            } else if avg_depth < 20.0 {
                // Transition zone splits half cut-and-cover, half bored
                shallow_length_m += 0.5 * seg_ds;
                deep_tbm_length_m += 0.5 * seg_ds;
            } else {
                deep_tbm_length_m += seg_ds;
            }
        }

        if let Some(s_idx) = st_idx {
            stations.push(StationProfilePoint {
                station_idx: s_idx,
                dist_m,
                x: xy.x,
                y: xy.y,
                surface_z_m: surface_z[i],
                platform_z_m: tunnel_z[i],
                depth_m,
                regime,
                vertical_access_s: station_vertical_access_s(TransitMode::Metro, depth_m),
            });
        }

        samples.push(ProfileSample {
            dist_m,
            x: xy.x,
            y: xy.y,
            surface_z_m: surface_z[i],
            tunnel_z_m: tunnel_z[i],
            depth_m,
            grade_pct,
            under_water: under_water[i],
            foundation_conflict,
            regime,
        });
    }

    MetroVerticalProfile {
        total_length_m: cum_dist,
        samples,
        stations,
        max_grade_pct,
        max_depth_m,
        shallow_length_m,
        deep_tbm_length_m,
        water_crossing_length_m,
        foundation_conflict_length_m,
    }
}
