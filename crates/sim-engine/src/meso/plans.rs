use super::car_routing::{CarRequest, CarRoute};
use super::departure_time::DepartureTimes;
use super::mode_choice::{transit_leg_cost_min, LegOptions};
use super::tours::Schedule;
use crate::common::{routing_period, SimConfig, TravelMode};
use crate::raptor::TransitRide;
use rayon::prelude::*;

/// How a leg is travelled in the current iteration.
#[derive(Clone, Default)]
pub(super) enum LegPlan {
    /// No mode or route is available, or an earlier leg of the day failed.
    #[default]
    Impossible,
    Car(CarRoute),
    Walk,
    Bike,
    Transit(TransitRide),
}

impl LegPlan {
    pub fn mode(&self) -> Option<TravelMode> {
        match self {
            Self::Impossible => None,
            Self::Car(_) => Some(TravelMode::Car),
            Self::Walk => Some(TravelMode::Walk),
            Self::Bike => Some(TravelMode::Bike),
            Self::Transit(_) => Some(TravelMode::Transit),
        }
    }

    pub fn car_route(&self) -> Option<&CarRoute> {
        match self {
            Self::Car(route) => Some(route),
            _ => None,
        }
    }

    pub fn ride(&self) -> Option<&TransitRide> {
        match self {
            Self::Transit(ride) => Some(ride),
            _ => None,
        }
    }
}

/// Request of a leg at its current departure time.
pub(super) fn car_request(schedule: &Schedule, times: &DepartureTimes, i: usize) -> CarRequest {
    let leg = &schedule.legs[i];
    let period = routing_period(times.departure_s(schedule, i)) as u8;
    (period, leg.origin.0, leg.dest.0)
}

/// Turns the chosen tour modes into leg plans. Tours that were not reconsidered keep theirs.
#[allow(clippy::too_many_arguments)]
pub(super) fn apply_modes(
    schedule: &Schedule,
    config: &SimConfig,
    replan: &[bool],
    modes: &[Option<TravelMode>],
    options: &LegOptions,
    rides: &[Option<TransitRide>],
    routes: &[Option<CarRoute>],
    plans: &mut [LegPlan],
) {
    plans.par_iter_mut().enumerate().for_each(|(i, plan)| {
        let leg = &schedule.legs[i];
        let tour = leg.tour as usize;
        if !replan[tour] {
            return;
        }
        *plan = match modes[tour] {
            None => LegPlan::Impossible,
            Some(TravelMode::Car) => routes[i].clone().map_or(LegPlan::Impossible, LegPlan::Car),
            Some(TravelMode::Walk) => LegPlan::Walk,
            Some(TravelMode::Bike) => LegPlan::Bike,
            Some(TravelMode::Transit) => {
                let agent = schedule.agent_of(leg);
                let best = transit_leg_cost_min(leg, (options.transit_s)(i), agent, config);
                match (best, rides.get(i).copied().flatten()) {
                    (Some((_, TravelMode::Transit)), Some(ride)) => LegPlan::Transit(ride),
                    (Some(_), _) => LegPlan::Walk,
                    (None, _) => LegPlan::Impossible,
                }
            }
        };
    });
}

/// Departure or arrival that does not happen before midnight.
pub(super) const NEVER: u32 = u32::MAX;

/// A leg as it is travelled, after delays from earlier legs of the day.
#[derive(Clone)]
pub(super) struct DayLeg {
    pub plan: LegPlan,
    /// `NEVER` if the traveller is still busy with an earlier leg at midnight.
    pub departure_s: u32,
    /// Arrival at the destination including parking, `NEVER` if unknown.
    pub arrival_s: u32,
}

/// Result of the queue simulation for one car leg.
#[derive(Clone, Copy)]
pub(super) struct CarTimes {
    pub departure_s: u32,
    pub arrival_s: u32,
}

/// Walks each traveller through the day: nobody leaves before arriving, or from a place not
/// reached. Without `driven` the arrival of car legs is unknown and does not delay later legs.
/// `delayed_ride(leg, departure, planned)` finds the ride of a traveller who is late.
pub(super) fn chain_day(
    schedule: &Schedule,
    config: &SimConfig,
    times: &DepartureTimes,
    delayed_ride: &(dyn Fn(usize, u32, TransitRide) -> Option<TransitRide> + Sync),
    plans: &[LegPlan],
    driven: Option<&(dyn Fn(usize) -> CarTimes + Sync)>,
) -> Vec<DayLeg> {
    let days: Vec<Vec<DayLeg>> = schedule
        .agents
        .par_iter()
        .map(|range| {
            let mut ready = 0u32;
            let mut location = schedule.legs[range.start].origin;
            let step = |i: usize| {
                let leg = &schedule.legs[i];
                let mut plan = plans[i].clone();
                if location != leg.origin {
                    plan = LegPlan::Impossible;
                }
                let preferred = match plan {
                    LegPlan::Car(_) => times.departure_s(schedule, i),
                    _ => leg.departure_s,
                };
                let mut departure = preferred.max(ready);
                if let LegPlan::Transit(ride) = plan {
                    let ride = delayed_ride(i, departure, ride);
                    plan = ride.map_or(LegPlan::Impossible, LegPlan::Transit);
                }
                let duration = match &plan {
                    LegPlan::Impossible => None,
                    LegPlan::Car(_) => Some(leg.parking_s),
                    LegPlan::Walk => leg.walk_s,
                    LegPlan::Bike => leg.bike_s.map(|s| s + config.bike_overhead_s),
                    LegPlan::Transit(ride) => Some(ride.clock_s),
                };
                let Some(duration) = duration else {
                    return DayLeg {
                        plan: LegPlan::Impossible,
                        departure_s: departure,
                        arrival_s: NEVER,
                    };
                };
                let mut start = departure;
                if let (LegPlan::Car(_), Some(driven)) = (&plan, driven) {
                    let car = driven(i);
                    (departure, start) = (car.departure_s, car.arrival_s);
                }
                location = leg.dest;
                ready = start.saturating_add(duration.ceil() as u32);
                DayLeg {
                    plan,
                    departure_s: departure,
                    arrival_s: ready,
                }
            };
            range.clone().map(step).collect()
        })
        .collect();
    days.into_iter().flatten().collect()
}
