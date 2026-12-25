//! Engineering Calibration & Validation Module (FHWA / UK DfT TAG M3.1).
//!
//! Provides standard traffic-engineering validation metrics against real-world loop-detector
//! traffic counts and transit ridership observations:
//! - **GEH statistic**: $\text{GEH}(M, C) = \sqrt{\frac{2(M - C)^2}{M + C}}$ (pass benchmark:
//!   `>= 85%` of observations with `GEH < 5.0` and `>= 95%` with `GEH < 10.0`).
//! - **RMSE**, **$R^2$**, and **MAPE (%)**.
//! - **Bounded Coordinate-Descent Parameter Auto-Tuner** over behavioral `SimConfig` parameters
//!   (`car_monetary_equiv_s`, `mnl_theta_per_min`, `bike_discomfort_mult`) minimizing mean GEH!

use crate::common::{LineRidershipSummary, SimConfig, NUM_ROUTING_PERIODS};
use crate::error::SimError;
use crate::fast::FastEvalContext;
use core_types::{AccessMask, CityWorld, LonLat};
use demand_gen::DemandModel;
use serde::{Deserialize, Serialize};
use transit_model::TransitNetwork;

/// Duration in hours of each of the 6 directional routing periods (sum = 24.0 h):
/// `0=Night(6h), 1=AM(4h), 2=Midday(5h), 3=PM(4h), 4=Evening(3h), 5=Late(2h)`.
pub const PERIOD_DURATION_HOURS: [f64; NUM_ROUTING_PERIODS] = [6.0, 4.0, 5.0, 4.0, 3.0, 2.0];

/// Returns the duration (hours) of routing period `p` (`0..NUM_ROUTING_PERIODS`).
#[inline]
pub fn period_duration_hours(p: usize) -> f64 {
    PERIOD_DURATION_HOURS.get(p).copied().unwrap_or(4.0)
}

/// Standard FHWA / UK DfT TAG M3.1 GEH statistic:
/// $$\text{GEH}(M, C) = \sqrt{\frac{2 (M - C)^2}{M + C}}$$
/// Returns `0.0` when both `modeled` and `observed` are non-positive or zero.
#[inline]
pub fn geh_statistic(modeled: f64, observed: f64) -> f64 {
    let m = if modeled.is_finite() {
        modeled.max(0.0)
    } else {
        0.0
    };
    let c = if observed.is_finite() {
        observed.max(0.0)
    } else {
        0.0
    };
    let denom = m + c;
    if denom <= 1e-9 {
        return 0.0;
    }
    let diff = m - c;
    (2.0 * diff * diff / denom).sqrt()
}

/// Real-world directional traffic count observation (loop detector / pneumatic tube / radar).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrafficCountObs {
    pub label: String,
    pub lon: Option<f64>,
    pub lat: Option<f64>,
    pub edge_id: Option<u32>,
    /// Optional compass bearing (degrees clockwise from North, `0..360`) to disambiguate
    /// opposite directions of a bidirectional road when snapping by `(lon, lat)`.
    #[serde(default)]
    pub bearing_deg: Option<f32>,
    /// Routing period index `0..6` (e.g., `1` = AM Peak 06:00–10:00, `3` = PM Peak 15:00–19:00).
    pub period: usize,
    /// Observed directional vehicle flow in vehicles per hour (veh/h).
    pub observed_vph: f64,
}

/// Real-world daily transit line ridership observation (APC / turnstile counts).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RidershipObs {
    pub line_name: String,
    pub observed_daily_boardings: f64,
}

/// Per-observation validation diagnostics.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CalibrationItemResult {
    pub label: String,
    pub modeled: f64,
    pub observed: f64,
    pub error_pct: f64,
    pub geh: f64,
    pub snapped_edge: Option<u32>,
    pub snap_dist_m: Option<f32>,
}

/// Aggregate FHWA / DfT TAG M3.1 calibration scorecard.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CalibrationReport {
    pub count_obs: usize,
    /// Number of input observations rejected (out-of-range period/edge_id or beyond max snap distance).
    pub rejected_obs: usize,
    pub median_geh: f64,
    pub mean_geh: f64,
    pub max_geh: f64,
    pub pct_geh_under_5: f64,
    pub pct_geh_under_10: f64,
    pub rmse: f64,
    pub r_squared: f64,
    pub mape_pct: f64,
    /// Standard UK DfT / FHWA pass threshold: `>= 1` matched obs, `0` rejected, and `>= 85%` with `GEH < 5.0`.
    pub passes_dft_85pct_under_5: bool,
    pub items: Vec<CalibrationItemResult>,
}

/// Output of bounded behavioral parameter auto-calibration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ParameterCalibrationResult {
    pub initial_report: CalibrationReport,
    pub calibrated_report: CalibrationReport,
    pub calibrated_config: SimConfig,
    pub evaluations: u32,
}

/// Maximum distance (m) allowed when snapping a WGS84 count sensor coordinate to a road edge.
pub const MAX_SNAP_DIST_M: f32 = 75.0;

#[inline]
fn point_to_seg_dist_sq(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let abx = bx - ax;
    let aby = by - ay;
    let len2 = abx * abx + aby * aby;
    if len2 <= 1e-6 {
        let dx = px - ax;
        let dy = py - ay;
        return dx * dx + dy * dy;
    }
    let t = (((px - ax) * abx + (py - ay) * aby) / len2).clamp(0.0, 1.0);
    let dx = px - (ax + t * abx);
    let dy = py - (ay + t * aby);
    dx * dx + dy * dy
}

/// Snaps a WGS84 `(lon, lat)` sensor coordinate to the nearest car-accessible directed edge
/// using exact point-to-segment distance (rejecting edges farther than `MAX_SNAP_DIST_M`).
pub fn snap_lonlat_to_car_edge(world: &CityWorld, lon: f64, lat: f64) -> Option<(u32, f32)> {
    snap_lonlat_to_car_edge_with_bearing(world, lon, lat, None)
}

/// Direction-aware variant filtering candidate edges to within `±60°` of `bearing_deg` (clockwise from North).
pub fn snap_lonlat_to_car_edge_with_bearing(
    world: &CityWorld,
    lon: f64,
    lat: f64,
    bearing_deg: Option<f32>,
) -> Option<(u32, f32)> {
    let target = world.meta.proj.to_local(LonLat::new(lon, lat));
    let g = &world.graph;
    let max_d2 = MAX_SNAP_DIST_M * MAX_SNAP_DIST_M;
    let want_vec = bearing_deg.map(|deg| {
        let rad = deg.to_radians();
        (rad.sin(), rad.cos())
    });
    let mut best_e: Option<u32> = None;
    let mut best_d2 = max_d2;
    for e in 0..g.num_edges() {
        if !g.edge_access[e].contains(AccessMask::CAR) {
            continue;
        }
        let u = g.node_xy[g.edge_sources[e].as_usize()];
        let v = g.node_xy[g.edge_targets[e].as_usize()];
        if let Some((wx, wy)) = want_vec {
            let dx = v.x - u.x;
            let dy = v.y - u.y;
            let len = (dx * dx + dy * dy).sqrt();
            if len > 1e-3 && (dx * wx + dy * wy) / len < 0.5 {
                continue;
            }
        }
        let d2 = point_to_seg_dist_sq(target.x, target.y, u.x, u.y, v.x, v.y);
        if d2 <= best_d2 {
            best_d2 = d2;
            best_e = Some(e as u32);
        }
    }
    best_e.map(|e| (e, best_d2.sqrt()))
}

/// Converts per-period total car person-trips per edge into directional vehicles/hour (veh/h),
/// dividing by period duration and car occupancy (`DEFAULT_CAR_OCCUPANCY = 1.35` persons/veh).
pub fn period_trips_to_vph(period_edge_trips: &[Vec<f32>], car_occupancy: f32) -> Vec<Vec<f32>> {
    let occ = car_occupancy.max(0.5) as f64;
    period_edge_trips
        .iter()
        .enumerate()
        .map(|(p, edges)| {
            let denom = (period_duration_hours(p) * occ) as f32;
            edges.iter().map(|&t| (t / denom).max(0.0)).collect()
        })
        .collect()
}

fn summarize_calibration_items(
    items: Vec<CalibrationItemResult>,
    rejected_obs: usize,
) -> CalibrationReport {
    let n = items.len();
    if n == 0 {
        return CalibrationReport {
            count_obs: 0,
            rejected_obs,
            median_geh: f64::INFINITY,
            mean_geh: f64::INFINITY,
            max_geh: f64::INFINITY,
            pct_geh_under_5: 0.0,
            pct_geh_under_10: 0.0,
            rmse: f64::INFINITY,
            r_squared: 0.0,
            mape_pct: f64::INFINITY,
            passes_dft_85pct_under_5: false,
            items,
        };
    }

    let mut gehs: Vec<f64> = items.iter().map(|it| it.geh).collect();
    gehs.sort_by(|a, b| a.total_cmp(b));
    let median_geh = if n % 2 == 1 {
        gehs[n / 2]
    } else {
        0.5 * (gehs[n / 2 - 1] + gehs[n / 2])
    };
    let mean_geh = gehs.iter().sum::<f64>() / n as f64;
    let max_geh = *gehs.last().unwrap_or(&0.0);
    let under_5 = gehs.iter().filter(|&&g| g < 5.0).count();
    let under_10 = gehs.iter().filter(|&&g| g < 10.0).count();
    let pct_geh_under_5 = 100.0 * (under_5 as f64) / (n as f64);
    let pct_geh_under_10 = 100.0 * (under_10 as f64) / (n as f64);

    let obs_mean = items.iter().map(|it| it.observed).sum::<f64>() / n as f64;
    let mut ss_res = 0.0f64;
    let mut ss_tot = 0.0f64;
    let mut ape_sum = 0.0f64;
    let mut ape_n = 0usize;
    for it in &items {
        let err = it.modeled - it.observed;
        ss_res += err * err;
        let dv = it.observed - obs_mean;
        ss_tot += dv * dv;
        if it.observed > 1e-6 {
            ape_sum += (err.abs() / it.observed) * 100.0;
            ape_n += 1;
        }
    }
    let rmse = (ss_res / n as f64).sqrt();
    let r_squared = if ss_tot > 1e-9 {
        1.0 - ss_res / ss_tot
    } else if ss_res <= 1e-9 {
        1.0
    } else {
        0.0
    };
    let mape_pct = if ape_n > 0 {
        ape_sum / ape_n as f64
    } else {
        0.0
    };

    CalibrationReport {
        count_obs: n,
        rejected_obs,
        median_geh,
        mean_geh,
        max_geh,
        pct_geh_under_5,
        pct_geh_under_10,
        rmse,
        r_squared,
        mape_pct,
        passes_dft_85pct_under_5: n > 0 && rejected_obs == 0 && pct_geh_under_5 >= 85.0,
        items,
    }
}

/// Evaluates modeled per-period edge flows (veh/h) against real-world traffic count observations.
pub fn evaluate_traffic_calibration(
    world: &CityWorld,
    period_edge_vph: &[Vec<f32>],
    obs: &[TrafficCountObs],
) -> CalibrationReport {
    let mut items = Vec::with_capacity(obs.len());
    let mut rejected = 0usize;
    for o in obs {
        if o.period >= period_edge_vph.len() {
            rejected += 1;
            continue;
        }
        let (edge_idx, snap_dist) = if let Some(eid) = o.edge_id {
            if (eid as usize) < period_edge_vph[o.period].len() {
                (Some(eid), Some(0.0f32))
            } else {
                (None, None)
            }
        } else if let (Some(lon), Some(lat)) = (o.lon, o.lat) {
            match snap_lonlat_to_car_edge_with_bearing(world, lon, lat, o.bearing_deg) {
                Some((eid, dist)) => (Some(eid), Some(dist)),
                None => (None, None),
            }
        } else {
            (None, None)
        };
        let Some(eid) = edge_idx else {
            rejected += 1;
            continue;
        };
        let modeled = period_edge_vph[o.period]
            .get(eid as usize)
            .copied()
            .unwrap_or(0.0) as f64;
        let observed = o.observed_vph.max(0.0);
        let geh = geh_statistic(modeled, observed);
        let error_pct = if observed > 1e-6 {
            ((modeled - observed) / observed) * 100.0
        } else {
            0.0
        };
        items.push(CalibrationItemResult {
            label: o.label.clone(),
            modeled,
            observed,
            error_pct,
            geh,
            snapped_edge: Some(eid),
            snap_dist_m: snap_dist,
        });
    }
    summarize_calibration_items(items, rejected)
}

/// Evaluates modeled daily transit ridership against real-world APC / turnstile observations.
/// GEH is evaluated on equivalent peak-hour flow (`daily / 10.0`) per standard transit validation
/// practice while RMSE, $R^2$, and MAPE are computed on full daily boardings.
pub fn evaluate_ridership_calibration(
    ridership: &[LineRidershipSummary],
    obs: &[RidershipObs],
) -> CalibrationReport {
    let mut items = Vec::with_capacity(obs.len());
    for o in obs {
        let needle = o.line_name.trim().to_ascii_lowercase();
        let modeled = ridership
            .iter()
            .find(|r| r.name.trim().to_ascii_lowercase() == needle)
            .map(|r| r.daily_boardings as f64)
            .unwrap_or(0.0);
        let observed = o.observed_daily_boardings.max(0.0);
        let geh = geh_statistic(modeled / 10.0, observed / 10.0);
        let error_pct = if observed > 1e-6 {
            ((modeled - observed) / observed) * 100.0
        } else {
            0.0
        };
        items.push(CalibrationItemResult {
            label: o.line_name.clone(),
            modeled,
            observed,
            error_pct,
            geh,
            snapped_edge: None,
            snap_dist_m: None,
        });
    }
    summarize_calibration_items(items, 0)
}

/// Parses a CSV of traffic counts in either exact format:
/// - `label,lon,lat,period,vph` (5 columns; snaps WGS84 coordinates to nearest car edge)
/// - `label,edge_id,period,vph` (4 columns; binds directly to graph `EdgeId`)
/// Blank lines, `#` comments, and an explicit leading header row (`label,...`) are ignored.
pub fn parse_traffic_counts_csv(csv: &str) -> Result<Vec<TrafficCountObs>, SimError> {
    let mut out = Vec::new();
    let mut seen_first = false;
    for (line_no, raw) in csv.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let cols: Vec<&str> = line.split(',').map(|s| s.trim()).collect();
        if cols.len() != 4 && cols.len() != 5 {
            return Err(SimError::InvalidConfig(format!(
                "CSV line {}: expected 4 (label,edge_id,period,vph) or 5 (label,lon,lat,period,vph) columns, got {}",
                line_no + 1,
                cols.len()
            )));
        }
        // Skip only an explicit header row on the first non-empty line (never malformed data!).
        if !seen_first {
            seen_first = true;
            let is_header = cols[0].eq_ignore_ascii_case("label")
                || cols[0].eq_ignore_ascii_case("name")
                || cols[1].eq_ignore_ascii_case("lon")
                || cols[1].eq_ignore_ascii_case("edge_id");
            if is_header {
                continue;
            }
        }
        if cols.len() == 5 {
            let lon: f64 = cols[1].parse().map_err(|_| {
                SimError::InvalidConfig(format!(
                    "CSV line {}: invalid lon '{}'",
                    line_no + 1,
                    cols[1]
                ))
            })?;
            let lat: f64 = cols[2].parse().map_err(|_| {
                SimError::InvalidConfig(format!(
                    "CSV line {}: invalid lat '{}'",
                    line_no + 1,
                    cols[2]
                ))
            })?;
            let period: usize = cols[3].parse().map_err(|_| {
                SimError::InvalidConfig(format!(
                    "CSV line {}: invalid period '{}'",
                    line_no + 1,
                    cols[3]
                ))
            })?;
            let vph: f64 = cols[4].parse().map_err(|_| {
                SimError::InvalidConfig(format!(
                    "CSV line {}: invalid vph '{}'",
                    line_no + 1,
                    cols[4]
                ))
            })?;
            if !lon.is_finite()
                || !lat.is_finite()
                || !(-180.0..=180.0).contains(&lon)
                || !(-90.0..=90.0).contains(&lat)
                || period >= NUM_ROUTING_PERIODS
                || !vph.is_finite()
                || vph < 0.0
            {
                return Err(SimError::InvalidConfig(format!(
                    "CSV line {}: invalid lon/lat/period/vph",
                    line_no + 1,
                )));
            }
            out.push(TrafficCountObs {
                label: cols[0].to_string(),
                lon: Some(lon),
                lat: Some(lat),
                edge_id: None,
                bearing_deg: None,
                period,
                observed_vph: vph,
            });
        } else {
            let eid: u32 = cols[1].parse().map_err(|_| {
                SimError::InvalidConfig(format!(
                    "CSV line {}: invalid edge_id '{}'",
                    line_no + 1,
                    cols[1]
                ))
            })?;
            let period: usize = cols[2].parse().map_err(|_| {
                SimError::InvalidConfig(format!(
                    "CSV line {}: invalid period '{}'",
                    line_no + 1,
                    cols[2]
                ))
            })?;
            let vph: f64 = cols[3].parse().map_err(|_| {
                SimError::InvalidConfig(format!(
                    "CSV line {}: invalid vph '{}'",
                    line_no + 1,
                    cols[3]
                ))
            })?;
            if period >= NUM_ROUTING_PERIODS || !vph.is_finite() || vph < 0.0 {
                return Err(SimError::InvalidConfig(format!(
                    "CSV line {}: period must be 0..{} and vph >= 0",
                    line_no + 1,
                    NUM_ROUTING_PERIODS
                )));
            }
            out.push(TrafficCountObs {
                label: cols[0].to_string(),
                lon: None,
                lat: None,
                edge_id: Some(eid),
                bearing_deg: None,
                period,
                observed_vph: vph,
            });
        }
    }
    Ok(out)
}

/// Bounded coordinate-descent behavioral calibration over `(car_monetary_equiv_s, mnl_theta_per_min,
/// bike_discomfort_mult)` minimizing mean GEH against observed traffic counts using `FastEvalContext`.
pub fn calibrate_sim_parameters(
    world: &CityWorld,
    demand: &DemandModel,
    tnet: &TransitNetwork,
    initial_config: SimConfig,
    measured_period_tt: Option<&[Vec<f32>]>,
    counts: &[TrafficCountObs],
    max_rounds: usize,
) -> Result<ParameterCalibrationResult, SimError> {
    let mut best_cfg = initial_config.clone();
    let eval_cfg = |cfg: &SimConfig| -> Result<CalibrationReport, SimError> {
        let ctx = FastEvalContext::build(world, demand, cfg.clone(), measured_period_tt);
        let (_, period_trips) = ctx.evaluate_with_edge_volumes(world, tnet);
        let period_vph = period_trips_to_vph(
            &period_trips,
            crate::meso::road_queues::DEFAULT_CAR_OCCUPANCY,
        );
        Ok(evaluate_traffic_calibration(world, &period_vph, counts))
    };

    let initial_report = eval_cfg(&best_cfg)?;
    if initial_report.count_obs == 0 {
        return Err(SimError::InvalidConfig(format!(
            "no valid traffic count observations matched the city graph ({} rejected)",
            initial_report.rejected_obs
        )));
    }
    let mut best_report = initial_report.clone();
    let mut evals = 1u32;

    if counts.is_empty() || max_rounds == 0 {
        return Ok(ParameterCalibrationResult {
            initial_report,
            calibrated_report: best_report,
            calibrated_config: best_cfg,
            evaluations: evals,
        });
    }

    let mut step_car = 120.0f32;
    let mut step_theta = 0.04f32;
    let mut step_bike = 0.25f32;

    for _round in 0..max_rounds {
        let mut improved = false;
        // 1) Car monetary equivalent (s)
        for dir in [-1.0f32, 1.0f32] {
            let mut cand = best_cfg.clone();
            cand.car_monetary_equiv_s =
                (cand.car_monetary_equiv_s + dir * step_car).clamp(30.0, 900.0);
            if (cand.car_monetary_equiv_s - best_cfg.car_monetary_equiv_s).abs() < 1.0 {
                continue;
            }
            let rep = eval_cfg(&cand)?;
            evals += 1;
            if rep.mean_geh + 1e-4 < best_report.mean_geh {
                best_cfg = cand;
                best_report = rep;
                improved = true;
            }
        }
        // 2) MNL/Nested Logit scale parameter theta (1/min)
        for dir in [-1.0f32, 1.0f32] {
            let mut cand = best_cfg.clone();
            cand.mnl_theta_per_min = (cand.mnl_theta_per_min + dir * step_theta).clamp(0.06, 0.35);
            if (cand.mnl_theta_per_min - best_cfg.mnl_theta_per_min).abs() < 1e-4 {
                continue;
            }
            let rep = eval_cfg(&cand)?;
            evals += 1;
            if rep.mean_geh + 1e-4 < best_report.mean_geh {
                best_cfg = cand;
                best_report = rep;
                improved = true;
            }
        }
        // 3) Bike discomfort multiplier
        for dir in [-1.0f32, 1.0f32] {
            let mut cand = best_cfg.clone();
            cand.bike_discomfort_mult =
                (cand.bike_discomfort_mult + dir * step_bike).clamp(0.80, 2.20);
            if (cand.bike_discomfort_mult - best_cfg.bike_discomfort_mult).abs() < 1e-3 {
                continue;
            }
            let rep = eval_cfg(&cand)?;
            evals += 1;
            if rep.mean_geh + 1e-4 < best_report.mean_geh {
                best_cfg = cand;
                best_report = rep;
                improved = true;
            }
        }
        if !improved {
            step_car *= 0.5;
            step_theta *= 0.5;
            step_bike *= 0.5;
            if step_car < 15.0 {
                break;
            }
        }
    }

    Ok(ParameterCalibrationResult {
        initial_report,
        calibrated_report: best_report,
        calibrated_config: best_cfg,
        evaluations: evals,
    })
}
