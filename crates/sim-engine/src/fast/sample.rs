use super::car_choice::CarRoutes;
use super::roads::{EdgeLoads, Roads, Traffic};
use super::{Evaluation, FastEvalMetrics};
use crate::common::routing_period;
use crate::meso::car_routing::CarRequest;
use crate::meso::tours::Schedule;
use crate::meso::transit_choice::{Place, TransitChoice};
use crate::raptor::VehicleAccess;
use core_types::{CityWorld, MetersXY};
use demand_gen::DemandModel;
use std::sync::Arc;

/// Largest distance of a zone's addresses from its centre that enters transit access times.
const MAX_SPREAD_M: f32 = 500.0;

/// Activity-weighted centre and spread of every zone. Transit access is computed per zone, all
/// other travel times between the actual trip ends.
pub(super) fn zone_places(world: &CityWorld, demand: &DemandModel) -> Arc<[Place]> {
    let trips = &demand.trips;
    let zones = &demand.patterns.zones;
    let listed = zones.iter().map(|z| z.zone_idx as usize + 1).max();
    let used = trips.origin_zone.iter().chain(&trips.dest_zone);
    let count = used.map(|&z| z as usize + 1).max().max(listed).unwrap_or(0);
    // Number of trip ends, sums of x and y, and sum of squared distances from the origin.
    let mut sums = vec![[0.0f64; 4]; count];
    let origins = trips.origin_zone.iter().zip(&trips.origin_node);
    let dests = trips.dest_zone.iter().zip(&trips.dest_node);
    for (&zone, node) in origins.chain(dests) {
        let xy = world.graph.node_xy[node.as_usize()];
        let (x, y) = (xy.x as f64, xy.y as f64);
        let sum = &mut sums[zone as usize];
        for (total, value) in sum.iter_mut().zip([1.0, x, y, x * x + y * y]) {
            *total += value;
        }
    }
    let mut places = vec![
        Place {
            xy: MetersXY::default(),
            spread_m: 0.0,
        };
        count
    ];
    for zone in zones {
        places[zone.zone_idx as usize].xy = zone.center_xy;
    }
    for (place, [n, x, y, squares]) in places.iter_mut().zip(sums) {
        if n < 2.0 {
            continue;
        }
        let (x, y) = (x / n, y / n);
        let variance = (squares / n - x * x - y * y).max(0.0);
        *place = Place {
            xy: MetersXY::new(x as f32, y as f32),
            spread_m: (variance.sqrt() as f32).min(MAX_SPREAD_M),
        };
    }
    places.into()
}

/// Travellers whose complete days are evaluated, each representing `weight` persons.
pub(super) struct Sample {
    pub schedule: Arc<Schedule>,
    pub weight: f32,
    pub routes: CarRoutes,
    pub zones: Arc<[[u32; 2]]>,
    /// Transit searches by the vehicles that may be combined with transit.
    searches: [TransitChoice; 4],
    /// Without transit: traffic, number of drivers per leg, link loads and all key figures.
    pub undisturbed: Traffic,
    pub baseline_drivers: Vec<f32>,
    pub baseline_loads: EdgeLoads,
    pub baseline: FastEvalMetrics,
}

impl Sample {
    /// Takes every n-th traveller so that about `max_legs` legs remain.
    pub fn new(
        full: &Schedule,
        demand: &DemandModel,
        places: &Arc<[Place]>,
        roads: &Roads,
        find_routes: impl FnOnce(&[CarRequest]) -> CarRoutes,
        max_legs: usize,
    ) -> Self {
        let stride = full.legs.len().div_ceil(max_legs).max(1);
        let schedule = full.sample(stride);
        let trips = &demand.trips;
        let represented = trips.len() as f32 * trips.agent_scale.max(1) as f32;
        let requests: Vec<CarRequest> = schedule
            .legs
            .iter()
            .map(|leg| {
                (
                    routing_period(leg.departure_s) as u8,
                    leg.origin.0,
                    leg.dest.0,
                )
            })
            .collect();
        let routes = find_routes(&requests);
        let zones: Arc<[[u32; 2]]> = schedule
            .legs
            .iter()
            .map(|leg| {
                let trip = leg.trip as usize;
                [trips.origin_zone[trip], trips.dest_zone[trip]].map(u32::from)
            })
            .collect();
        let schedule = Arc::new(schedule);
        // Not on demand: initialising a shared cell with parallel code while networks are
        // evaluated in parallel can block all threads.
        let searches = [0, 1, 2, 3].map(|vehicles| {
            let allowed = VehicleAccess {
                bike: vehicles & 1 != 0,
                car: vehicles & 2 != 0,
            };
            let (schedule, places) = (Arc::clone(&schedule), Arc::clone(places));
            TransitChoice::new(schedule, places, Arc::clone(&zones), allowed, false)
        });
        Self {
            weight: represented / schedule.legs.len().max(1) as f32,
            schedule,
            undisturbed: roads.undisturbed(&routes),
            routes,
            zones,
            searches,
            baseline_drivers: Vec::new(),
            baseline_loads: Vec::new(),
            baseline: FastEvalMetrics::default(),
        }
    }

    /// Keeps the evaluation without transit as the reference for all others.
    pub fn set_baseline(&mut self, without_transit: Evaluation, roads: &Roads) {
        let volumes = self
            .routes
            .volumes(&without_transit.drivers, &self.undisturbed.shares);
        self.baseline_loads = roads.loads(&volumes, None);
        self.baseline_drivers = without_transit.drivers;
        self.baseline = without_transit.metrics;
    }

    pub fn transit_choice(&self, allowed: VehicleAccess) -> &TransitChoice {
        &self.searches[usize::from(allowed.bike) | usize::from(allowed.car) << 1]
    }
}
