use super::tours::Schedule;
use crate::common::SECONDS_PER_DAY;
use crate::raptor::{
    RaptorNetwork, RaptorObjective, RaptorScratch, StopReach, TransitJourney, VehicleAccess,
};
use core_types::MetersXY;
use rayon::prelude::*;
use std::cell::RefCell;
use std::sync::Arc;

#[derive(Default)]
struct Buffers {
    scratch: RaptorScratch,
    access: Vec<StopReach>,
    egress: Vec<StopReach>,
}

thread_local! {
    static BUFFERS: RefCell<Buffers> = RefCell::default();
}

/// Representative departure of a stretch of the day with constant frequency-based service.
/// The boundaries include service start and end, so a 05:45 departure is not treated like the
/// closed night hours.
fn frequency_slot(sec: u32) -> u32 {
    const BOUNDS: [u32; 12] = [
        0, 19800, 21600, 23400, 34200, 36000, 54000, 57600, 68400, 79200, 82800, 86400,
    ];
    let end = BOUNDS.partition_point(|&b| b <= sec);
    if end == BOUNDS.len() {
        return sec;
    }
    (BOUNDS[end - 1] + BOUNDS[end]) / 2
}

/// Start or end of transit journeys: a street node, or a zone whose addresses are spread
/// around its centre.
#[derive(Clone, Copy)]
pub(crate) struct Place {
    pub xy: MetersXY,
    pub spread_m: f32,
}

/// Legs that share one RAPTOR search, sorted by destination and vehicle use after the ride.
struct SearchGroup {
    origin: u32,
    departure_s: u32,
    vehicles: VehicleAccess,
    legs: Vec<u32>,
}

/// Transit routing for a schedule.
pub(crate) struct TransitChoice {
    schedule: Arc<Schedule>,
    places: Arc<[Place]>,
    /// Origin and destination place of each leg.
    ends: Arc<[[u32; 2]]>,
    /// Private vehicles that may be combined with transit in this network.
    allowed: VehicleAccess,
    exact_departures: bool,
    groups: Vec<SearchGroup>,
}

impl TransitChoice {
    /// `exact_departures` runs one search per departure second, which timetables need. Otherwise
    /// all departures within a stretch of constant headways share one.
    pub fn new(
        schedule: Arc<Schedule>,
        places: Arc<[Place]>,
        ends: Arc<[[u32; 2]]>,
        allowed: VehicleAccess,
        exact_departures: bool,
    ) -> Self {
        let mut choice = Self {
            schedule: Arc::clone(&schedule),
            places,
            ends,
            allowed,
            exact_departures,
            groups: Vec::new(),
        };
        let mut keyed: Vec<_> = (0..schedule.legs.len())
            .into_par_iter()
            .map(|i| {
                let [origin, dest] = choice.ends[i];
                let departure = choice.slot(schedule.legs[i].departure_s);
                let search = (origin, departure, choice.access(i));
                (search, dest, choice.egress(i), i as u32)
            })
            .collect();
        keyed.par_sort_unstable();
        choice.groups = keyed
            .chunk_by(|a, b| a.0 == b.0)
            .map(|group| {
                let (origin, departure_s, vehicles) = group[0].0;
                SearchGroup {
                    origin,
                    departure_s,
                    vehicles,
                    legs: group.iter().map(|leg| leg.3).collect(),
                }
            })
            .collect();
        choice
    }

    fn slot(&self, departure_s: u32) -> u32 {
        if self.exact_departures {
            departure_s
        } else {
            frequency_slot(departure_s)
        }
    }

    fn vehicles(&self, i: usize, at_home: bool) -> VehicleAccess {
        let agent = self.schedule.agent_of(&self.schedule.legs[i]);
        VehicleAccess {
            bike: self.allowed.bike && at_home && agent.has_bike,
            car: self.allowed.car && at_home && agent.has_car,
        }
    }

    /// Vehicles are at home, so they help before the first ride of a tour and after the last.
    fn access(&self, i: usize) -> VehicleAccess {
        self.vehicles(i, self.schedule.is_first(i))
    }

    fn egress(&self, i: usize) -> VehicleAccess {
        self.vehicles(i, self.schedule.is_last(i))
    }

    fn search(
        &self,
        network: &RaptorNetwork,
        origin: u32,
        departure_s: u32,
        vehicles: VehicleAccess,
        buffers: &mut Buffers,
    ) {
        let place = self.places[origin as usize];
        let objective = RaptorObjective::Generalized;
        let access = &mut buffers.access;
        access.clear();
        network.access_stops(place.xy, place.spread_m, vehicles, objective, access);
        network.query(access, departure_s, objective, &mut buffers.scratch);
    }

    fn journey(
        &self,
        network: &RaptorNetwork,
        i: usize,
        buffers: &mut Buffers,
    ) -> Option<TransitJourney> {
        let place = self.places[self.ends[i][1] as usize];
        let objective = RaptorObjective::Generalized;
        let egress = &mut buffers.egress;
        egress.clear();
        network.egress_stops(place.xy, place.spread_m, self.egress(i), objective, egress);
        network.journey(&buffers.scratch, egress)
    }

    /// Best journeys at preferred departure times for the legs selected by `wanted`, converted
    /// by `finish(leg, journey)`.
    pub fn journeys<R: Send + Clone>(
        &self,
        network: &RaptorNetwork,
        wanted: impl Fn(usize) -> bool + Sync,
        finish: impl Fn(usize, &TransitJourney) -> R + Sync,
    ) -> Vec<Option<R>> {
        let found: Vec<Vec<(u32, R)>> = self
            .groups
            .par_iter()
            .map(|group| {
                let mut legs = group
                    .legs
                    .iter()
                    .map(|&i| i as usize)
                    .filter(|&i| wanted(i));
                let Some(first) = legs.next() else {
                    return Vec::new();
                };
                BUFFERS.with(|cell| {
                    let buffers = &mut cell.borrow_mut();
                    self.search(
                        network,
                        group.origin,
                        group.departure_s,
                        group.vehicles,
                        buffers,
                    );
                    let mut results = Vec::with_capacity(group.legs.len());
                    let target = |i: usize| (self.ends[i][1], self.egress(i));
                    let mut current = target(first);
                    let mut journey = self.journey(network, first, buffers);
                    for i in std::iter::once(first).chain(legs) {
                        if target(i) != current {
                            current = target(i);
                            journey = self.journey(network, i, buffers);
                        }
                        if let Some(journey) = &journey {
                            results.push((i as u32, finish(i, journey)));
                        }
                    }
                    results
                })
            })
            .collect();
        let mut journeys = vec![None; self.schedule.legs.len()];
        for (i, result) in found.into_iter().flatten() {
            journeys[i as usize] = Some(result);
        }
        journeys
    }

    /// True if a departure at another time than preferred meets a different service.
    pub fn service_changes(&self, i: usize, departure_s: u32) -> bool {
        departure_s < SECONDS_PER_DAY
            && self.slot(departure_s) != self.slot(self.schedule.legs[i].departure_s)
    }

    /// Best journey of one leg for the given departure time.
    pub fn journey_at(
        &self,
        network: &RaptorNetwork,
        i: usize,
        departure_s: u32,
    ) -> Option<TransitJourney> {
        BUFFERS.with(|cell| {
            let buffers = &mut cell.borrow_mut();
            let origin = self.ends[i][0];
            let departure = self.slot(departure_s);
            self.search(network, origin, departure, self.access(i), buffers);
            self.journey(network, i, buffers)
        })
    }
}
