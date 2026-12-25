use core_types::LineId;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LineRidershipSummary {
    pub line_id: LineId,
    pub name: String,
    pub mode: String,
    pub daily_boardings: u32,
    pub peak_load_factor: f32,
    pub denied_boardings: u32,
}

/// Results of a simulated day. Counts refer to people, not to simulated agents.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SimMetrics {
    pub total_trips: u32,
    pub car_trips: u32,
    pub walk_trips: u32,
    #[serde(default)]
    pub bike_trips: u32,
    pub transit_trips: u32,
    #[serde(default)]
    pub point_queues: bool,
    pub completed_car_trips: u32,
    pub active_at_midnight: u32,
    #[serde(default)]
    pub deferred_trips: u32,
    #[serde(default)]
    pub deferred_transit_trips: u32,
    pub unreachable_trips: u32,
    pub gridlock_releases: u32,

    pub car_share_pct: f32,
    pub walk_share_pct: f32,
    #[serde(default)]
    pub bike_share_pct: f32,
    pub transit_share_pct: f32,

    pub avg_travel_time_min: f32,
    pub p50_travel_time_min: f32,
    pub p90_travel_time_min: f32,
    pub avg_car_time_min: f32,
    pub avg_transit_time_min: f32,
    pub avg_car_speed_kmh: f32,
    pub total_vkt_km: f64,
    /// Extra time of all drivers because of other traffic, relative to empty streets.
    pub congestion_index: f32,

    pub avg_transit_transfers: f32,
    pub denied_boardings: u32,
    pub peak_crowding_ratio: f32,
    pub line_ridership: Vec<LineRidershipSummary>,

    /// Departures in each hour of the day.
    pub hourly_departures: Vec<u32>,
    /// Mean speed of cars in each hour of the day.
    pub hourly_avg_speed_kmh: Vec<f32>,
    /// Vehicle-weighted difference between simulated and expected link times per iteration.
    pub iteration_deltas: Vec<f32>,
    /// Extra travel time of drivers compared with the fastest route, relative to the latter.
    /// Zero in a user equilibrium.
    #[serde(default)]
    pub relative_gap: f32,
    #[serde(default)]
    pub iteration_gaps: Vec<f32>,
    /// Car trips that leave at another time than preferred to avoid congestion.
    #[serde(default)]
    pub shifted_departures: u32,
}

impl SimMetrics {
    /// Journeys that pay a fare: one fare includes all transfers. People who cannot board or do not
    /// leave before midnight pay nothing. Somebody can be denied several times, so that this is
    /// rather too low than too high.
    pub fn fare_journeys(&self) -> u32 {
        self.transit_trips
            .saturating_sub(self.deferred_transit_trips)
            .saturating_sub(self.denied_boardings)
    }

    pub fn completed_trips(&self) -> u32 {
        self.total_trips
            .saturating_sub(self.unreachable_trips)
            .saturating_sub(self.active_at_midnight)
            .saturating_sub(self.deferred_trips)
    }
}
