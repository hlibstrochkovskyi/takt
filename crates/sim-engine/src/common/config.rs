use serde::{Deserialize, Serialize};

pub const SECONDS_PER_DAY: u32 = 86_400;
pub const NUM_TIME_BINS: usize = 96; // 15-minute bins over 24h
pub const BIN_SECONDS: u32 = 900;
pub const NUM_ROUTING_PERIODS: usize = 6;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SimConfig {
    /// Number of day-to-day equilibrium iterations (MSA smoothing + bounded replanning).
    pub equilibrium_iters: u32,
    /// Use unlimited upstream storage but retain every link's discharge capacity.
    #[serde(default)]
    pub point_queues: bool,
    /// Legacy input. FIFO events never bypass capacity after a timeout.
    pub stuck_time_s: u32,
    /// Maximum number of individual trips exported into GPU `TripsLayer` binary buffer.
    pub max_visual_trips: usize,
    /// Deterministic PRNG seed for mode choice and replanning selection.
    pub seed: u64,
    /// Pedestrian walking speed in m/s (~4.6 km/h).
    pub walk_speed_mps: f32,
    /// Maximum straight-line distance in meters considered for walk-only trips.
    pub max_walk_dist_m: f32,
    /// Fixed car access + parking search overhead in seconds.
    pub car_parking_overhead_s: f32,
    /// Equivalent time cost in seconds representing urban parking fee, fuel, and car ownership friction.
    pub car_monetary_equiv_s: f32,
    /// Multinomial Logit scale parameter (in inverse minutes of generalized cost).
    pub mnl_theta_per_min: f32,
    /// Value-of-time multiplier for walking discomfort relative to in-vehicle car time.
    pub walk_discomfort_mult: f32,
    /// Effective per-trip transit fare in USD used identically by BOTH Meso and FastEval MNL choice.
    #[serde(default = "default_transit_fare_usd")]
    pub transit_fare_usd: f32,
    /// Urban commuter Value of Time ($/hr) converting monetary transit fare into equivalent minutes
    /// (reflects blended single-ticket & monthly-pass commuter perception).
    #[serde(default = "default_value_of_time_usd_per_hr")]
    pub value_of_time_usd_per_hr: f32,
    /// Optional Congestion Pricing Cordon center in local ENU meters (`None` = disabled).
    #[serde(default)]
    pub cordon_center: Option<core_types::MetersXY>,
    /// Congestion Pricing Cordon radius in meters (`0.0` = disabled).
    #[serde(default)]
    pub cordon_radius_m: f32,
    /// Congestion pricing toll in USD charged to car trips entering or crossing the cordon.
    #[serde(default)]
    pub cordon_toll_usd: f32,
}

fn default_transit_fare_usd() -> f32 {
    1.75
}

fn default_value_of_time_usd_per_hr() -> f32 {
    30.0
}

impl Default for SimConfig {
    fn default() -> Self {
        Self {
            equilibrium_iters: 6,
            point_queues: false,
            stuck_time_s: 25,
            max_visual_trips: 24_000,
            seed: 42,
            walk_speed_mps: 1.28,
            max_walk_dist_m: 3200.0,
            car_parking_overhead_s: 240.0,
            car_monetary_equiv_s: 630.0,
            mnl_theta_per_min: 0.18,
            walk_discomfort_mult: 1.35,
            transit_fare_usd: default_transit_fare_usd(),
            value_of_time_usd_per_hr: default_value_of_time_usd_per_hr(),
            cordon_center: None,
            cordon_radius_m: 0.0,
            cordon_toll_usd: 0.0,
        }
    }
}
