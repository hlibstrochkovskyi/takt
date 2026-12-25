use serde::{Deserialize, Serialize};

pub const SECONDS_PER_DAY: u32 = 86_400;
pub const NUM_TIME_BINS: usize = 96; // 15-minute bins over 24h
pub const BIN_SECONDS: u32 = 900;
pub const NUM_ROUTING_PERIODS: usize = 6;
/// Length of each routing period in hours, see `routing_period`.
pub const PERIOD_HOURS: [f32; NUM_ROUTING_PERIODS] = [6.0, 4.0, 5.0, 4.0, 3.0, 2.0];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SimConfig {
    /// Number of day-to-day equilibrium iterations (MSA smoothing + bounded replanning).
    pub equilibrium_iters: u32,
    /// Use unlimited upstream storage but retain every link's discharge capacity.
    #[serde(default)]
    pub point_queues: bool,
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
    /// Multinomial Logit / upper-level Nested Logit scale parameter (in inverse minutes of generalized cost).
    pub mnl_theta_per_min: f32,
    /// Two-level Nested Logit nesting scale parameter `mu_active in (0.25..=1.0]` for the
    /// Active nest `{Walk, Bike}` (Ben-Akiva / McFadden 1978, eliminating IIA red-bus/blue-bus bias).
    /// `0.65` corresponds to intra-nest correlation `rho = 1 - mu^2 ≈ 0.58`; `1.0` recovers flat MNL.
    #[serde(default = "default_active_nest_mu")]
    pub active_nest_mu: f32,
    /// Enable Vickrey (1969) / Small (1982) departure-time peak spreading in Meso equilibrium.
    #[serde(default = "default_enable_peak_spreading")]
    pub enable_peak_spreading: bool,
    /// Value-of-time multiplier for walking discomfort relative to in-vehicle car time.
    pub walk_discomfort_mult: f32,
    /// Urban cycling speed in m/s (~15.5 km/h).
    #[serde(default = "default_bike_speed_mps")]
    pub bike_speed_mps: f32,
    /// Maximum straight-line distance in meters considered for bicycle trips.
    #[serde(default = "default_max_bike_dist_m")]
    pub max_bike_dist_m: f32,
    /// Fixed bicycle lock/unlock & access overhead in seconds.
    #[serde(default = "default_bike_overhead_s")]
    pub bike_overhead_s: f32,
    /// Value-of-time multiplier for cycling effort/exposure relative to in-vehicle time.
    #[serde(default = "default_bike_discomfort_mult")]
    pub bike_discomfort_mult: f32,
    /// Extra generalized time penalty (seconds) for car trips by non-car-owning households
    /// (representing taxi / ride-hail / car-share wait & fare friction).
    #[serde(default = "default_car_unavailable_penalty_s")]
    pub car_unavailable_penalty_s: f32,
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

fn default_bike_speed_mps() -> f32 {
    3.7
}

fn default_max_bike_dist_m() -> f32 {
    5_500.0
}

fn default_bike_overhead_s() -> f32 {
    240.0
}

fn default_bike_discomfort_mult() -> f32 {
    1.65
}

fn default_car_unavailable_penalty_s() -> f32 {
    1020.0
}

fn default_active_nest_mu() -> f32 {
    0.65
}

fn default_enable_peak_spreading() -> bool {
    true
}

impl Default for SimConfig {
    fn default() -> Self {
        Self {
            equilibrium_iters: 6,
            point_queues: false,
            max_visual_trips: 24_000,
            seed: 42,
            walk_speed_mps: 1.28,
            max_walk_dist_m: 3200.0,
            car_parking_overhead_s: 240.0,
            car_monetary_equiv_s: 630.0,
            mnl_theta_per_min: 0.18,
            active_nest_mu: default_active_nest_mu(),
            enable_peak_spreading: default_enable_peak_spreading(),
            walk_discomfort_mult: 1.35,
            bike_speed_mps: default_bike_speed_mps(),
            max_bike_dist_m: default_max_bike_dist_m(),
            bike_overhead_s: default_bike_overhead_s(),
            bike_discomfort_mult: default_bike_discomfort_mult(),
            car_unavailable_penalty_s: default_car_unavailable_penalty_s(),
            transit_fare_usd: default_transit_fare_usd(),
            value_of_time_usd_per_hr: default_value_of_time_usd_per_hr(),
            cordon_center: None,
            cordon_radius_m: 0.0,
            cordon_toll_usd: 0.0,
        }
    }
}
