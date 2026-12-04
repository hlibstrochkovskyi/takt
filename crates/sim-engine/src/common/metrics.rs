use serde::{Deserialize, Serialize};

/// Comprehensive analytical KPIs produced by every simulation run.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SimMetrics {
    pub total_trips: u32,
    pub car_trips: u32,
    pub walk_trips: u32,
    pub transit_trips: u32,
    pub completed_car_trips: u32,
    pub active_at_midnight: u32,
    pub unreachable_trips: u32,
    pub gridlock_releases: u32,

    pub car_share_pct: f32,
    pub walk_share_pct: f32,
    pub transit_share_pct: f32,

    pub avg_travel_time_min: f32,
    pub p50_travel_time_min: f32,
    pub p90_travel_time_min: f32,
    pub avg_car_time_min: f32,
    pub avg_car_speed_kmh: f32,
    pub total_vkt_km: f64,
    /// Weighted ratio `(actual_car_time / free_flow_car_time) - 1.0` (`0.0` = free flow, `0.5` = 50% slower).
    pub congestion_index: f32,

    /// Total trip departures per hour `0..24` (scaled to real human population).
    pub hourly_departures: Vec<u32>,
    /// Mean realized car speed in km/h per hour `0..24`.
    pub hourly_avg_speed_kmh: Vec<f32>,
    /// Relative travel-time change across equilibrium iterations (convergence trace).
    pub iteration_deltas: Vec<f32>,
}
