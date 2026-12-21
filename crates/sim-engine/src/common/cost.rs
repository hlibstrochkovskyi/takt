use crate::common::config::{SimConfig, NUM_ROUTING_PERIODS};
use core_types::{CityWorld, MetersXY};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use transit_model::TransitMode;

/// Spatial 250m grid of local building floor-area density (m²/km²) used to model realistic
/// destination parking search + egress + tariff friction symmetrically in BOTH Meso and FastEval!
/// Active whenever `world.buildings` is non-empty; falls back smoothly to flat `cfg.car_parking_overhead_s`
/// only when the city has zero building footprints.
#[derive(Debug, Clone, Default)]
pub struct ParkingDensityGrid {
    cell_gfa_m2: HashMap<(i32, i32), f32>,
    has_buildings: bool,
}

impl ParkingDensityGrid {
    const CELL_M: f32 = 250.0;

    pub fn build(world: &CityWorld) -> Self {
        if world.buildings.is_empty() {
            return Self::default();
        }
        let mut cell_gfa_m2: HashMap<(i32, i32), f32> =
            HashMap::with_capacity((world.buildings.len() / 8).max(64));
        let inv = 1.0 / Self::CELL_M;
        for b in &world.buildings {
            let cx = (b.centroid.x * inv).floor() as i32;
            let cy = (b.centroid.y * inv).floor() as i32;
            let gfa = (b.footprint_area_m2.max(20.0)) * (b.levels.max(1.0));
            *cell_gfa_m2.entry((cx, cy)).or_insert(0.0) += gfa;
        }
        Self {
            cell_gfa_m2,
            has_buildings: true,
        }
    }

    /// Returns destination-specific car parking/access overhead in seconds.
    /// - Zero-building world: exact `base_s` (default 240s)
    /// - Low-density suburb (<= 120k m²/km²): `0.85 * base_s` (~204s / 3.4 min)
    /// - Medium urban district (~350k m²/km²): `0.97 * base_s` (~232s / 3.9 min)
    /// - Dense urban district (~660k m²/km²): `1.35 * base_s` (~324s / 5.4 min)
    /// - Dense European CBD core (>= 1.2M m²/km²): `1.85 * base_s` (~444s / 7.4 min, search + walk + meter equiv)
    #[inline]
    pub fn overhead_s(&self, dest_xy: MetersXY, base_s: f32) -> f32 {
        if !self.has_buildings {
            return base_s;
        }
        let inv = 1.0 / Self::CELL_M;
        let cx = (dest_xy.x * inv).floor() as i32;
        let cy = (dest_xy.y * inv).floor() as i32;
        // 3x3 smoothed neighborhood = 750m x 750m = 0.5625 km²
        let mut gfa_sum = 0.0f32;
        for dx in -1..=1 {
            for dy in -1..=1 {
                if let Some(&v) = self.cell_gfa_m2.get(&(cx + dx, cy + dy)) {
                    gfa_sum += v;
                }
            }
        }
        let density_m2_per_km2 = gfa_sum / 0.5625;
        let t = ((density_m2_per_km2 - 120_000.0) / 1_080_000.0).clamp(0.0, 1.0);
        // Smoothstep ramp from 0.85x (suburban) to 1.85x (dense CBD core)
        let s = t * t * (3.0 - 2.0 * t);
        base_s * (0.85 + 1.00 * s)
    }

    /// Returns realistic private-car availability probability `[0.54 .. 0.88]` at a residential
    /// origin based on local 750m×750m built-up floor-area density (Destatis / MiD / Eurostat).
    /// Low-density suburbs (~88% car-available) transition smoothly to dense European city cores
    /// (~54% car-available), shared identically by Meso and FastEval!
    #[inline]
    pub fn car_availability(&self, home_xy: MetersXY) -> f32 {
        if !self.has_buildings {
            return 0.80;
        }
        let inv = 1.0 / Self::CELL_M;
        let cx = (home_xy.x * inv).floor() as i32;
        let cy = (home_xy.y * inv).floor() as i32;
        let mut gfa_sum = 0.0f32;
        for dx in -1..=1 {
            for dy in -1..=1 {
                if let Some(&v) = self.cell_gfa_m2.get(&(cx + dx, cy + dy)) {
                    gfa_sum += v;
                }
            }
        }
        let density_m2_per_km2 = gfa_sum / 0.5625;
        let t = ((density_m2_per_km2 - 120_000.0) / 1_080_000.0).clamp(0.0, 1.0);
        let s = t * t * (3.0 - 2.0 * t);
        0.88 - 0.34 * s
    }
}

/// Empirical perceived in-vehicle time multiplier by transit mode (TRB TCRP 118 / ETH Zurich VSS).
/// Reflects smoother ride quality, legibility, and reliability of guided rail vs mixed-traffic bus.
/// Affects generalized behavioral choice ONLY (never alters physical clock travel time!).
#[inline]
pub const fn mode_in_vehicle_comfort_mult(mode: TransitMode) -> f32 {
    match mode {
        TransitMode::Bus => 1.00,
        TransitMode::Brt => 0.96,
        TransitMode::Tram => 0.92,
        TransitMode::Metro => 0.88,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum TravelMode {
    Car = 0,
    Walk = 1,
    Transit = 2,
    Bike = 3,
}

/// Maps integer second-of-day (`0..86400`) to one of 6 directional routing periods:
/// - 0: Night (00:00..06:00)
/// - 1: AM Peak (06:00..10:00)
/// - 2: Midday (10:00..15:00)
/// - 3: PM Peak (15:00..19:00)
/// - 4: Evening (19:00..22:00)
/// - 5: Late (22:00..24:00)
#[inline]
pub fn routing_period(sec: u32) -> usize {
    let h = (sec / 3600).min(23);
    let p = match h {
        0..=5 => 0,
        6..=9 => 1,
        10..=14 => 2,
        15..=18 => 3,
        19..=21 => 4,
        _ => 5,
    };
    debug_assert!(p < NUM_ROUTING_PERIODS);
    p
}

/// Standard Bureau of Public Roads (BPR) link travel time curve.
/// Shared between fast analytical surrogate (Stage 4) and congestion estimation.
#[inline]
pub fn bpr_travel_time_s(free_flow_s: f32, volume_vph: f32, capacity_vph: f32) -> f32 {
    if capacity_vph <= 1.0 {
        return free_flow_s * 10.0;
    }
    let vc = (volume_vph / capacity_vph).clamp(0.0, 3.0);
    let vc2 = vc * vc;
    free_flow_s * (1.0 + 0.15 * vc2 * vc2)
}

/// Computes generalized cost in equivalent minutes for Car travel (in-vehicle + parking + monetary cost).
#[inline]
pub fn car_generalized_cost_min(in_vehicle_s: f32, cfg: &SimConfig) -> f32 {
    car_generalized_cost_with_parking_min(in_vehicle_s, cfg.car_parking_overhead_s, cfg)
}

/// Computes generalized cost in equivalent minutes for Car travel with location-specific parking overhead.
#[inline]
pub fn car_generalized_cost_with_parking_min(
    in_vehicle_s: f32,
    parking_overhead_s: f32,
    cfg: &SimConfig,
) -> f32 {
    (in_vehicle_s + parking_overhead_s + cfg.car_monetary_equiv_s) / 60.0
}

/// Computes Congestion Pricing Cordon equivalent time penalty in minutes for a car trip
/// crossing the cordon boundary (entry, exit, or through-traffic OD chord).
/// Shared identically by BOTH full 24h Meso simulation and `FastEvalContext`!
#[inline]
pub fn car_cordon_toll_min(
    origin_xy: core_types::MetersXY,
    dest_xy: core_types::MetersXY,
    cfg: &SimConfig,
) -> f32 {
    if cfg.cordon_toll_usd <= 0.0 || cfg.cordon_radius_m <= 10.0 {
        return 0.0;
    }
    let Some(center) = cfg.cordon_center else {
        return 0.0;
    };
    let r2 = cfg.cordon_radius_m * cfg.cordon_radius_m;
    let in_o = origin_xy.distance_sq(center) <= r2;
    let in_d = dest_xy.distance_sq(center) <= r2;
    let crosses = if in_o != in_d {
        // Symmetric boundary crossing (entry OR exit) so tour-level Meso & trip-level FastEval agree!
        true
    } else if !in_o && !in_d {
        let dx = dest_xy.x - origin_xy.x;
        let dy = dest_xy.y - origin_xy.y;
        let len2 = dx * dx + dy * dy;
        if len2 > 1.0 {
            let t = (((center.x - origin_xy.x) * dx + (center.y - origin_xy.y) * dy) / len2)
                .clamp(0.0, 1.0);
            let px = origin_xy.x + t * dx;
            let py = origin_xy.y + t * dy;
            (px - center.x) * (px - center.x) + (py - center.y) * (py - center.y) <= r2
        } else {
            false
        }
    } else {
        false
    };
    if crosses {
        let vot = cfg.value_of_time_usd_per_hr.max(5.0);
        (cfg.cordon_toll_usd / vot) * 60.0
    } else {
        0.0
    }
}

/// Computes generalized cost in equivalent minutes for Walk travel.
#[inline]
pub fn walk_generalized_cost_min(walk_s: f32, cfg: &SimConfig) -> f32 {
    (walk_s * cfg.walk_discomfort_mult) / 60.0
}

/// Computes generalized cost in equivalent minutes for Bicycle travel (riding + lock/unlock overhead).
#[inline]
pub fn bike_generalized_cost_min(bike_s: f32, cfg: &SimConfig) -> f32 {
    (bike_s * cfg.bike_discomfort_mult + cfg.bike_overhead_s) / 60.0
}

/// Computes generalized cost in equivalent minutes for Transit travel (access + wait + ride + transfers + fare).
/// Shared identically by BOTH full 24h Meso simulation and `FastEvalContext` so Optimizer & Verify always agree!
#[inline]
pub fn transit_generalized_cost_min(generalized_s: f32, cfg: &SimConfig) -> f32 {
    let vot = cfg.value_of_time_usd_per_hr.max(5.0);
    let fare_equiv_min = (cfg.transit_fare_usd.max(0.0) / vot) * 60.0;
    generalized_s / 60.0 + fare_equiv_min
}

/// Binary/Multinomial Logit probability of choosing Walk over Car given generalized costs in minutes.
#[inline]
pub fn mnl_walk_probability(car_cost_min: f32, walk_cost_min: f32, theta: f32) -> f32 {
    let diff = (theta * (walk_cost_min - car_cost_min)).clamp(-30.0, 30.0);
    1.0 / (1.0 + diff.exp())
}

/// 3-mode Multinomial Logit choice (`Car`, `Walk`, `Transit`), delegating to `mnl_choose_4mode`.
#[inline]
pub fn mnl_choose_3mode(
    car_cost_min: Option<f32>,
    walk_cost_min: Option<f32>,
    transit_cost_min: Option<f32>,
    theta: f32,
    u: f32,
) -> Option<TravelMode> {
    mnl_choose_4mode(car_cost_min, walk_cost_min, transit_cost_min, None, theta, u)
}

/// 4-mode Multinomial Logit probabilities `(p_car, p_walk, p_transit, p_bike)` from generalized
/// costs in minutes, stabilized via log-sum-exp shift.
#[inline]
pub fn mnl_probs_4mode(
    car_cost_min: Option<f32>,
    walk_cost_min: Option<f32>,
    transit_cost_min: Option<f32>,
    bike_cost_min: Option<f32>,
    theta: f32,
) -> (f32, f32, f32, f32) {
    let c_car = car_cost_min.filter(|v| v.is_finite());
    let c_walk = walk_cost_min.filter(|v| v.is_finite());
    let c_tr = transit_cost_min.filter(|v| v.is_finite());
    let c_bike = bike_cost_min.filter(|v| v.is_finite());

    let mut min_c = f32::INFINITY;
    for c in [c_car, c_walk, c_tr, c_bike].into_iter().flatten() {
        if c < min_c {
            min_c = c;
        }
    }
    if !min_c.is_finite() {
        return (0.0, 0.0, 0.0, 0.0);
    }

    let w_car = c_car
        .map(|c| (-theta * (c - min_c)).clamp(-30.0, 0.0).exp())
        .unwrap_or(0.0);
    let w_walk = c_walk
        .map(|c| (-theta * (c - min_c)).clamp(-30.0, 0.0).exp())
        .unwrap_or(0.0);
    let w_tr = c_tr
        .map(|c| (-theta * (c - min_c)).clamp(-30.0, 0.0).exp())
        .unwrap_or(0.0);
    let w_bike = c_bike
        .map(|c| (-theta * (c - min_c)).clamp(-30.0, 0.0).exp())
        .unwrap_or(0.0);
    let sum = w_car + w_walk + w_tr + w_bike;
    if sum <= 1e-12 {
        (0.0, 0.0, 0.0, 0.0)
    } else {
        (w_car / sum, w_walk / sum, w_tr / sum, w_bike / sum)
    }
}

/// 4-mode Multinomial Logit choice (`Car`, `Walk`, `Transit`, `Bike`) stabilized via log-sum-exp shift.
/// Any mode with `None` or non-finite cost receives zero probability.
#[inline]
pub fn mnl_choose_4mode(
    car_cost_min: Option<f32>,
    walk_cost_min: Option<f32>,
    transit_cost_min: Option<f32>,
    bike_cost_min: Option<f32>,
    theta: f32,
    u: f32,
) -> Option<TravelMode> {
    let c_car = car_cost_min.filter(|v| v.is_finite());
    let c_walk = walk_cost_min.filter(|v| v.is_finite());
    let c_tr = transit_cost_min.filter(|v| v.is_finite());
    let c_bike = bike_cost_min.filter(|v| v.is_finite());

    let mut min_c = f32::INFINITY;
    for c in [c_car, c_walk, c_tr, c_bike].into_iter().flatten() {
        if c < min_c {
            min_c = c;
        }
    }
    if !min_c.is_finite() {
        return None;
    }

    let w_car = c_car
        .map(|c| (-theta * (c - min_c)).clamp(-30.0, 0.0).exp())
        .unwrap_or(0.0);
    let w_walk = c_walk
        .map(|c| (-theta * (c - min_c)).clamp(-30.0, 0.0).exp())
        .unwrap_or(0.0);
    let w_tr = c_tr
        .map(|c| (-theta * (c - min_c)).clamp(-30.0, 0.0).exp())
        .unwrap_or(0.0);
    let w_bike = c_bike
        .map(|c| (-theta * (c - min_c)).clamp(-30.0, 0.0).exp())
        .unwrap_or(0.0);
    let sum = w_car + w_walk + w_tr + w_bike;
    if sum <= 0.0 {
        return None;
    }
    let draw = u.clamp(0.0, 0.999_999) * sum;
    // Draw order: Car -> Walk -> Bike -> Transit.
    // Putting Car FIRST and Transit LAST guarantees that lower-bound pruning on active modes
    // (Walk + Bike) is 100% mathematically exact: when true Walk/Bike costs increase (weights
    // shrink), both the lower tail [0, w_car/Z) and the upper tail [1 - w_tr/Z, 1) strictly
    // expand, so an optimistic Car or Transit draw can NEVER flip to another mode!
    if draw < w_car && c_car.is_some() {
        Some(TravelMode::Car)
    } else if draw < w_car + w_walk && c_walk.is_some() {
        Some(TravelMode::Walk)
    } else if draw < w_car + w_walk + w_bike && c_bike.is_some() {
        Some(TravelMode::Bike)
    } else if c_tr.is_some() {
        Some(TravelMode::Transit)
    } else if c_bike.is_some() {
        Some(TravelMode::Bike)
    } else if c_car.is_some() {
        Some(TravelMode::Car)
    } else {
        Some(TravelMode::Walk)
    }
}
