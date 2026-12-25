use super::car_routing::CarRoute;
use super::plans::LegPlan;
use super::tours::Schedule;
use crate::common::{routing_period, SimConfig, BIN_SECONDS, NUM_TIME_BINS, SECONDS_PER_DAY};
use demand_gen::SplitMix64;
use rayon::prelude::*;

/// Share of residents whose working hours allow a different departure.
const FLEXIBLE_SHARE: f32 = 0.55;
const OFFSETS_S: [i32; 5] = [-1800, -900, 0, 900, 1800];
/// Cost of a minute of early / late departure in minutes of travel time (Small 1982).
const EARLY_WEIGHT: f32 = 0.45;
const LATE_WEIGHT: f32 = 1.05;
/// Nobody rearranges the day for a smaller delay.
const MIN_DELAY_S: f32 = 300.0;

/// Departure-time choice of car commuters: they leave earlier or later if the time saved on
/// their own route outweighs the inconvenience.
pub(super) struct DepartureTimes {
    flexible: Vec<bool>,
    offset_s: Vec<i32>,
    pub schedule_delay_min: Vec<f32>,
}

/// Driving time along a route from the delay shares per edge and 15-minute bin.
fn route_time_s(
    route: &CarRoute,
    free_flow_s: &[f32],
    delay_x1000: &[u16],
    departure_s: u32,
) -> f32 {
    let mut elapsed = 0.0f32;
    for e in route.edges.iter().map(|e| e.as_usize()) {
        let now = departure_s + elapsed as u32;
        let bin = ((now / BIN_SECONDS) as usize).min(NUM_TIME_BINS - 1);
        let delay_share = delay_x1000[e * NUM_TIME_BINS + bin].min(998) as f32 / 1000.0;
        elapsed += free_flow_s[e] / (1.0 - delay_share);
    }
    elapsed
}

impl DepartureTimes {
    pub fn new(schedule: &Schedule, config: &SimConfig) -> Self {
        let n = schedule.legs.len();
        let flexible = (0..n)
            .into_par_iter()
            .map(|i| {
                let leg = &schedule.legs[i];
                let tour = &schedule.tours[leg.tour as usize];
                let draw = SplitMix64::derived(config.seed, tour.agent as u64, 0xF1EC_0001);
                config.enable_peak_spreading
                    && !schedule.traits[tour.agent as usize].external
                    && (schedule.is_first(i) || schedule.is_last(i))
                    && matches!(routing_period(leg.departure_s), 1 | 3)
                    && draw.clone().next_f32() < FLEXIBLE_SHARE
            })
            .collect();
        Self {
            flexible,
            offset_s: vec![0; n],
            schedule_delay_min: vec![0.0; n],
        }
    }

    /// Lets the car travellers among the selected tours reconsider their departure, given the
    /// delays they met on their current route.
    pub fn update(
        &mut self,
        schedule: &Schedule,
        plans: &[LegPlan],
        replan: &[bool],
        free_flow_s: &[f32],
        delay_x1000: &[u16],
    ) {
        let flexible = &self.flexible;
        let choices: Vec<Option<(i32, f32)>> = plans
            .par_iter()
            .enumerate()
            .map(|(i, plan)| {
                let leg = &schedule.legs[i];
                if !replan[leg.tour as usize] {
                    return None;
                }
                let route = plan.car_route().filter(|_| flexible[i]);
                let Some(route) = route else {
                    return Some((0, 0.0));
                };
                let time = |offset: i32| {
                    let departure = shifted(leg.departure_s, offset);
                    route_time_s(route, free_flow_s, delay_x1000, departure)
                };
                if time(0) - route.free_flow_s < MIN_DELAY_S {
                    return Some((0, 0.0));
                }
                OFFSETS_S
                    .iter()
                    .map(|&offset| {
                        let weight = if offset < 0 {
                            EARLY_WEIGHT
                        } else {
                            LATE_WEIGHT
                        };
                        let inconvenience = weight * offset.abs() as f32;
                        (offset, inconvenience, time(offset) + inconvenience)
                    })
                    .min_by(|a, b| a.2.total_cmp(&b.2))
                    .map(|(offset, inconvenience, _)| (offset, inconvenience / 60.0))
            })
            .collect();
        for (i, choice) in choices.into_iter().enumerate() {
            if let Some((offset, delay)) = choice {
                self.offset_s[i] = offset;
                self.schedule_delay_min[i] = delay;
            }
        }
    }

    /// Back to the preferred time, used when a traveller gives up the car.
    pub fn reset(&mut self, i: usize) {
        self.offset_s[i] = 0;
        self.schedule_delay_min[i] = 0.0;
    }

    pub fn departure_s(&self, schedule: &Schedule, i: usize) -> u32 {
        shifted(schedule.legs[i].departure_s, self.offset_s[i])
    }

    /// Number of legs that leave at another time than preferred.
    pub fn shifted_legs(&self) -> usize {
        self.offset_s.iter().filter(|&&o| o != 0).count()
    }
}

fn shifted(departure_s: u32, offset_s: i32) -> u32 {
    (departure_s as i32 + offset_s).clamp(0, SECONDS_PER_DAY as i32 - 60) as u32
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_types::EdgeId;

    #[test]
    fn route_time_follows_the_delay_of_the_bin_in_which_each_edge_is_entered() {
        let route = CarRoute {
            edges: [0u32, 1].map(EdgeId::new).into(),
            length_m: 200.0,
            free_flow_s: 200.0,
        };
        let mut delay = vec![0u16; 2 * NUM_TIME_BINS];
        // Edge 1 is twice as slow from 07:15.
        delay[NUM_TIME_BINS + 29] = 500;
        let at = |sec| route_time_s(&route, &[100.0, 100.0], &delay, sec);
        assert_eq!(at(7 * 3600), 200.0);
        assert_eq!(at(7 * 3600 + 850), 300.0);
        assert_eq!(at(7 * 3600 + 1800), 200.0);
    }
}
