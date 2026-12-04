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

/// Computes generalized cost in equivalent minutes for Car travel.
#[inline]
pub fn car_generalized_cost_min(in_vehicle_s: f32, cfg: &SimConfig) -> f32 {
    (in_vehicle_s + cfg.car_parking_overhead_s) / 60.0
}

/// Computes generalized cost in equivalent minutes for Walk travel.
#[inline]
pub fn walk_generalized_cost_min(walk_s: f32, cfg: &SimConfig) -> f32 {
    (walk_s * cfg.walk_discomfort_mult) / 60.0
}

/// Binary/Multinomial Logit probability of choosing Walk over Car given generalized costs in minutes.
#[inline]
pub fn mnl_walk_probability(car_cost_min: f32, walk_cost_min: f32, theta: f32) -> f32 {
    // Log-sum-exp stabilized sigmoid: P(walk) = 1 / (1 + exp(theta * (walk - car)))
    let diff = (theta * (walk_cost_min - car_cost_min)).clamp(-30.0, 30.0);
    1.0 / (1.0 + diff.exp())
}
