use super::plans::{CarTimes, DayLeg, NEVER};
use super::road_queues::{QueueRunResult, RoutedCarBatch};
use super::tours::Schedule;
use core_types::EdgeId;
use std::collections::HashMap;

/// All car legs of a day in the form the queue simulation needs.
pub(super) struct CarBatch {
    pub cars: RoutedCarBatch,
    /// `(next car leg of the traveller, earliest departure after this arrival)`.
    pub successors: Vec<Option<(usize, u32)>>,
    /// Car index per leg, `NEVER` for other modes.
    car_of_leg: Vec<u32>,
}

impl CarBatch {
    /// `record_visual` selects the trips whose movement is recorded for the map.
    pub fn build(schedule: &Schedule, day: &[DayLeg], record_visual: impl Fn(u32) -> bool) -> Self {
        let mut cars = RoutedCarBatch {
            trip_indices: Vec::new(),
            departure_s: Vec::new(),
            path_offsets: Vec::new(),
            path_ranges: Vec::new(),
            path_edges: Vec::new(),
            record_visual: Vec::new(),
        };
        let mut successors: Vec<Option<(usize, u32)>> = Vec::new();
        let mut car_of_leg = vec![NEVER; day.len()];
        // Trips on the same route share its edges.
        let mut stored: HashMap<*const EdgeId, (u32, u32)> = HashMap::new();
        for range in &schedule.agents {
            // Last car leg and the time from its arrival until the traveller is free again.
            let mut previous: Option<(usize, u32)> = None;
            for i in range.clone() {
                let leg = &day[i];
                let Some(route) = leg.plan.car_route() else {
                    if let (Some(_), Some((_, busy))) = (leg.plan.mode(), &mut previous) {
                        *busy += leg.arrival_s.saturating_sub(leg.departure_s);
                    }
                    continue;
                };
                let car = cars.trip_indices.len();
                car_of_leg[i] = car as u32;
                let trip = schedule.legs[i].trip;
                cars.trip_indices.push(trip);
                cars.departure_s.push(leg.departure_s);
                cars.record_visual.push(record_visual(trip));
                cars.path_ranges
                    .push(*stored.entry(route.edges.as_ptr()).or_insert_with(|| {
                        let start = cars.path_edges.len() as u32;
                        cars.path_edges.extend_from_slice(&route.edges);
                        (start, cars.path_edges.len() as u32)
                    }));
                successors.push(None);
                if let Some((from, busy)) = previous {
                    successors[from] = Some((car, busy));
                }
                previous = Some((car, schedule.legs[i].parking_s.ceil() as u32));
            }
        }
        Self {
            cars,
            successors,
            car_of_leg,
        }
    }

    /// Simulated times of a car leg.
    pub fn times(&self, result: &QueueRunResult, leg: usize) -> CarTimes {
        let car = self.car_of_leg[leg] as usize;
        CarTimes {
            departure_s: result.departure_s.get(car).copied().unwrap_or(NEVER),
            arrival_s: result.arrival_s.get(car).copied().unwrap_or(NEVER),
        }
    }
}
