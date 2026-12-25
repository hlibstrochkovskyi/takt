use serde::{Deserialize, Serialize};

pub const SECONDS_PER_DAY: u32 = 86_400;
/// Bins of 15 minutes.
pub const NUM_TIME_BINS: usize = 96;
pub const BIN_SECONDS: u32 = 900;
pub const NUM_ROUTING_PERIODS: usize = 6;
/// First hour of each routing period, see `routing_period`.
pub const PERIOD_START_HOUR: [u32; NUM_ROUTING_PERIODS] = [0, 6, 10, 15, 19, 22];
/// Length of each routing period in hours.
pub const PERIOD_HOURS: [f32; NUM_ROUTING_PERIODS] = [6.0, 4.0, 5.0, 4.0, 3.0, 2.0];

/// Settings of a simulation. Fields missing in a stored configuration get their default.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SimConfig {
    /// Days that are simulated until travellers know what to expect.
    pub equilibrium_iters: u32,
    /// Queues take up no space and never block the street behind. Capacities still apply.
    pub point_queues: bool,
    /// Number of trips exported for the animation.
    pub max_visual_trips: usize,
    pub seed: u64,
    /// Let travellers leave earlier or later to avoid congestion.
    pub enable_peak_spreading: bool,

    /// Scale of the mode choice per minute of perceived time.
    pub mnl_theta_per_min: f32,
    /// How alike walking and cycling are: 1 is a plain logit, smaller values make them compete more
    /// with each other than with cars and transit. The correlation is `1 - mu²`.
    pub active_nest_mu: f32,
    pub value_of_time_usd_per_hr: f32,

    pub walk_speed_mps: f32,
    /// Longest trip on foot, as the crow flies.
    pub max_walk_dist_m: f32,
    /// Perceived minutes per minute of walking.
    pub walk_discomfort_mult: f32,

    pub bike_speed_mps: f32,
    pub max_bike_dist_m: f32,
    /// Perceived minutes per minute of cycling.
    pub bike_discomfort_mult: f32,
    /// Fixed burden of a ride as time: fetching, locking and parking the bicycle, weather, effort.
    pub bike_overhead_s: f32,
    /// Share of residents who would cycle at all.
    pub bike_availability: f32,

    /// Time to park and walk from the car. More in dense districts, see `ParkingDensityGrid`.
    pub car_parking_overhead_s: f32,
    /// Fuel, fees and trouble per trip, as time of an average traveller.
    pub car_monetary_equiv_s: f32,
    /// Extra time per trip for people without a car of their own, who need a taxi or a lift.
    pub car_unavailable_penalty_s: f32,
    /// Centre and radius of a zone that costs `cordon_toll_usd` to enter, leave or cross by car.
    pub cordon_center: Option<core_types::MetersXY>,
    pub cordon_radius_m: f32,
    pub cordon_toll_usd: f32,

    /// Average paid per trip, including holders of passes.
    pub transit_fare_usd: f32,
}

/// The parameters of the mode choice were fitted without public transport in Darmstadt. Targets were
/// the total shares of residents (37 % on foot, 30 % by bicycle and 33 % by car), in line with the
/// SrV 2023 survey of German cities, and the way the shares change with distance in the national
/// survey MiD 2017.
impl Default for SimConfig {
    fn default() -> Self {
        Self {
            equilibrium_iters: 6,
            point_queues: false,
            max_visual_trips: 24_000,
            seed: 42,
            enable_peak_spreading: true,
            mnl_theta_per_min: 0.105,
            active_nest_mu: 0.85,
            value_of_time_usd_per_hr: 30.0,
            walk_speed_mps: 1.28,
            max_walk_dist_m: 4_000.0,
            walk_discomfort_mult: 1.0,
            bike_speed_mps: 4.2,
            max_bike_dist_m: 8_000.0,
            bike_discomfort_mult: 1.25,
            bike_overhead_s: 780.0,
            bike_availability: 0.75,
            car_parking_overhead_s: 240.0,
            car_monetary_equiv_s: 1_020.0,
            car_unavailable_penalty_s: 1_020.0,
            cordon_center: None,
            cordon_radius_m: 0.0,
            cordon_toll_usd: 0.0,
            transit_fare_usd: 1.75,
        }
    }
}
