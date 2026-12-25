//! When and why people travel on a working day. The shares give about three trips per resident and
//! day, as measured by the German household survey "Mobilität in Deutschland".

use crate::prng::SplitMix64;
use crate::trips::{Trip, TripKind};
use core_types::NodeId;
use std::ops::Range;

const HOUR: f32 = 3600.0;
const MINUTE: f32 = 60.0;

/// Residents who go to work, school or university.
const COMMUTER_SHARE: f32 = 0.62;
/// Commuters who stay all day. The others work part-time or go to school.
const FULL_TIME_SHARE: f32 = 0.65;
/// Full-time commuters who go out for lunch or an errand.
const LUNCH_SHARE: f32 = 0.24;
/// Commuters who leave home again in the evening.
const EVENING_SHARE: f32 = 0.40;
/// Other residents who leave home at all, and those of them who go out twice.
const OUTING_SHARE: f32 = 0.88;
const SECOND_OUTING_SHARE: f32 = 0.55;
/// No trip starts later, so that everybody gets home before midnight.
const LAST_DEPARTURE_S: f32 = 22.5 * HOUR;

/// Junction with the zone it lies in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Place {
    pub node: NodeId,
    pub zone: u16,
}

/// The trips of one person. Each starts where the previous one ended.
pub struct Day {
    pub trips: Vec<Trip>,
    at: Place,
}

impl Day {
    pub fn starting_at(place: Place) -> Self {
        Self {
            trips: Vec::with_capacity(6),
            at: place,
        }
    }

    pub fn go(&mut self, to: Place, departure_s: f32, kind: TripKind) {
        if to.node != self.at.node {
            self.trips.push(Trip {
                from: self.at,
                to,
                departure_s: departure_s as u32,
                kind,
            });
            self.at = to;
        }
    }
}

/// Normally distributed value within a range that contains the mean.
fn normal(rng: &mut SplitMix64, mean: f32, deviation: f32, range: Range<f32>) -> f32 {
    (0..16)
        .map(|_| mean + deviation * rng.next_normal_f32())
        .find(|value| range.contains(value))
        .unwrap_or(mean)
}

fn uniform(rng: &mut SplitMix64, range: Range<f32>) -> f32 {
    range.start + (range.end - range.start) * rng.next_f32()
}

pub fn is_commuter(rng: &mut SplitMix64) -> bool {
    rng.next_f32() < COMMUTER_SHARE
}

/// Departures to and from work.
pub struct WorkingHours {
    pub start_s: f32,
    pub end_s: f32,
    full_time: bool,
}

impl WorkingHours {
    pub fn draw(rng: &mut SplitMix64) -> Self {
        let full_time = rng.next_f32() < FULL_TIME_SHARE;
        let start_s = normal(rng, 8.05 * HOUR, 42.0 * MINUTE, 5.5 * HOUR..10.5 * HOUR);
        let duration = if full_time {
            normal(rng, 9.0 * HOUR, 45.0 * MINUTE, 7.0 * HOUR..11.5 * HOUR)
        } else {
            normal(rng, 5.75 * HOUR, 60.0 * MINUTE, 3.5 * HOUR..7.5 * HOUR)
        };
        Self {
            start_s,
            end_s: start_s + duration,
            full_time,
        }
    }
}

/// To work and back, for some with a break at midday and a round trip in the evening.
/// `errand_near` picks a destination around a place.
pub fn commuter_day(
    rng: &mut SplitMix64,
    home: Place,
    work: Place,
    errand_near: impl Fn(&mut SplitMix64, Place) -> Option<Place>,
) -> Day {
    let hours = WorkingHours::draw(rng);
    let mut day = Day::starting_at(home);
    day.go(work, hours.start_s, TripKind::HomeToWork);
    if hours.full_time && rng.next_f32() < LUNCH_SHARE {
        let latest = hours.end_s - 2.0 * HOUR;
        let out = normal(rng, 12.5 * HOUR, 35.0 * MINUTE, 11.0 * HOUR..14.5 * HOUR);
        if let Some(place) = errand_near(rng, work).filter(|_| out < latest) {
            day.go(place, out, TripKind::WorkToErrand);
            let back = out + uniform(rng, 35.0 * MINUTE..60.0 * MINUTE);
            day.go(work, back, TripKind::ErrandToWork);
        }
    }
    day.go(home, hours.end_s, TripKind::WorkToHome);
    if rng.next_f32() < EVENING_SHARE {
        let out = hours.end_s + uniform(rng, 0.75 * HOUR..3.0 * HOUR);
        outing(rng, &mut day, home, out, &errand_near);
    }
    day
}

/// Shopping, appointments and leisure of people who do not go to work.
pub fn free_day(
    rng: &mut SplitMix64,
    home: Place,
    errand_near: impl Fn(&mut SplitMix64, Place) -> Option<Place>,
) -> Day {
    let mut day = Day::starting_at(home);
    if rng.next_f32() < OUTING_SHARE {
        let out = normal(rng, 11.0 * HOUR, 2.25 * HOUR, 7.0 * HOUR..18.0 * HOUR);
        let back = outing(rng, &mut day, home, out, &errand_near);
        if rng.next_f32() < SECOND_OUTING_SHARE {
            let out = back + uniform(rng, 0.75 * HOUR..5.0 * HOUR);
            outing(rng, &mut day, home, out, &errand_near);
        }
    }
    day
}

/// Round trip from home, unless it is too late. Returns the time of the way back.
fn outing(
    rng: &mut SplitMix64,
    day: &mut Day,
    home: Place,
    out: f32,
    errand_near: impl Fn(&mut SplitMix64, Place) -> Option<Place>,
) -> f32 {
    let back = out + uniform(rng, 1.0 * HOUR..2.5 * HOUR);
    if let Some(place) = errand_near(rng, home).filter(|_| back < LAST_DEPARTURE_S) {
        day.go(place, out, TripKind::Leisure);
        day.go(home, back, TripKind::Leisure);
    }
    back
}
