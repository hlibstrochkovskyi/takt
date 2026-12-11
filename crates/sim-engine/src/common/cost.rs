use crate::common::config::{SimConfig, NUM_ROUTING_PERIODS};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum TravelMode {
    Car = 0,
    Walk = 1,
    Transit = 2,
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
    (in_vehicle_s + cfg.car_parking_overhead_s + cfg.car_monetary_equiv_s) / 60.0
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

/// 3-mode Multinomial Logit choice (`Car`, `Walk`, `Transit`) stabilized via log-sum-exp shift.
/// Any mode with `None` or non-finite cost receives zero probability.
#[inline]
pub fn mnl_choose_3mode(
    car_cost_min: Option<f32>,
    walk_cost_min: Option<f32>,
    transit_cost_min: Option<f32>,
    theta: f32,
    u: f32,
) -> Option<TravelMode> {
    let c_car = car_cost_min.filter(|v| v.is_finite());
    let c_walk = walk_cost_min.filter(|v| v.is_finite());
    let c_tr = transit_cost_min.filter(|v| v.is_finite());

    let mut min_c = f32::INFINITY;
    for c in [c_car, c_walk, c_tr].into_iter().flatten() {
        if c < min_c {
            min_c = c;
        }
    }
    if !min_c.is_finite() {
        return None;
    }

    let w_car = c_car.map(|c| (-theta * (c - min_c)).clamp(-30.0, 0.0).exp()).unwrap_or(0.0);
    let w_walk = c_walk.map(|c| (-theta * (c - min_c)).clamp(-30.0, 0.0).exp()).unwrap_or(0.0);
    let w_tr = c_tr.map(|c| (-theta * (c - min_c)).clamp(-30.0, 0.0).exp()).unwrap_or(0.0);
    let sum = w_car + w_walk + w_tr;
    if sum <= 0.0 {
        return None;
    }
    let draw = u.clamp(0.0, 0.999_999) * sum;
    if draw < w_car && c_car.is_some() {
        Some(TravelMode::Car)
    } else if draw < w_car + w_walk && c_walk.is_some() {
        Some(TravelMode::Walk)
    } else if c_tr.is_some() {
        Some(TravelMode::Transit)
    } else if c_car.is_some() {
        Some(TravelMode::Car)
    } else {
        Some(TravelMode::Walk)
    }
}
