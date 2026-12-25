//! Millisecond evaluation of transit networks for the optimizer.
//!
//! Uses the behavioural model of the full simulation (same travellers, tours, costs, crowding
//! rules) with three simplifications: mode shares are probabilities instead of draws, transit
//! access is computed per zone, and drivers choose among a few routes per trip whose times follow
//! from a volume-delay function instead of a queue simulation.

mod car_choice;
mod roads;
mod sample;
#[cfg(test)]
mod tests;

use crate::common::{
    LineRidershipSummary, ModeShares, ParkingDensityGrid, SimConfig, TravelMode,
    NUM_ROUTING_PERIODS,
};
use crate::crowding::{ride, TimetableLoads, TransitFeedback, TransitLoads};
use crate::meso::mode_choice::{tour_costs, transit_leg_cost_min, LegOptions};
use crate::meso::road_queues::DEFAULT_CAR_OCCUPANCY;
use crate::meso::tours::Schedule;
use crate::meso::{estimate_road_times, SimRouterCache};
use crate::raptor::{RaptorNetwork, TransitJourney, VehicleAccess};
use car_choice::{CarRoutes, Drives};
use core_types::CityWorld;
use demand_gen::DemandModel;
use rayon::prelude::*;
use roads::{open_shares, OpenShares, Roads, Traffic};
use sample::{zone_places, Sample};
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use transit_model::{TransitMode, TransitNetwork};

/// Legs in the sample for final figures and for comparing candidates during a search.
const FULL_LEGS: usize = 80_000;
const SEARCH_LEGS: usize = 20_000;
/// Rounds of transit routing, crowding and road response.
const MAX_ROUNDS: usize = 3;
/// Changes of crowding or bus speeds below this do not justify another round of routing.
const TOLERANCE: f32 = 0.03;
/// Perceived cost assigned to travellers without any mode, so that connecting them counts as a
/// gain instead of a loss.
const UNREACHABLE_COST_MIN: f32 = 180.0;
/// Riders below this expected number are ignored when loading vehicles.
const MIN_RIDERS: f32 = 1e-3;

/// KPIs of one candidate network.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FastEvalMetrics {
    pub total_trips: f64,
    pub transit_riders: u32,
    /// Transit trips without those left behind by full vehicles, the basis for fare revenue.
    pub served_transit_riders: u32,
    pub daily_boardings: u32,
    pub car_share_pct: f32,
    pub walk_share_pct: f32,
    #[serde(default)]
    pub bike_share_pct: f32,
    pub transit_share_pct: f32,
    pub avg_travel_time_min: f32,
    pub p90_travel_time_min: f32,
    /// Mean composite (logsum) cost per trip in minutes, lower is better.
    #[serde(default)]
    pub avg_logsum_cost_min: f32,
    /// Composite cost that a tenth of all trips exceeds.
    #[serde(default)]
    pub p90_logsum_cost_min: f32,
    /// Composite cost of all trips, valued at each traveller's value of time.
    #[serde(skip)]
    pub daily_cost_usd: f64,
    /// Consumer surplus per trip against no transit, in minutes (Williams 1977).
    #[serde(default)]
    pub welfare_gain_min: f32,
    /// The same in USD per day, valued at each traveller's value of time.
    #[serde(default)]
    pub daily_welfare_gain_usd: f64,
    pub avg_transit_transfers: f32,
    pub peak_crowding_ratio: f32,
    pub denied_boardings: u32,
    pub car_vkt_km: f64,
    /// Reduction against no transit, negative if car traffic grew.
    pub car_vkt_saved_km: f64,
    pub eval_ms: f64,
    pub line_ridership: Vec<LineRidershipSummary>,
    /// Passengers in the busiest hour per line and segment between forward stops.
    #[serde(skip)]
    pub line_seg_peak_pax: Vec<Vec<f32>>,
    /// Zone pairs with the most remaining car traffic `(zone, zone, vehicle-km)`, largest first.
    /// Only filled by `evaluate_with_unmet`.
    #[serde(skip)]
    pub top_unmet_od: Vec<(u16, u16, f32)>,
}

/// Everything about a city and its demand that does not depend on the candidate network.
pub struct FastEvalContext {
    pub sim_config: SimConfig,
    roads: Roads,
    total_trips: f64,
    num_zones: usize,
    full: Sample,
    search: Sample,
}

/// Result of the last round of an evaluation.
struct Evaluation {
    metrics: FastEvalMetrics,
    /// Expected number of travellers who drive each leg.
    drivers: Vec<f32>,
    traffic: Traffic,
}

/// Expected choices of all travellers of a sample.
struct Choices {
    /// Probabilities per tour, indexed by `TravelMode`.
    shares: Vec<[f32; 4]>,
    /// Composite cost per leg in minutes.
    logsum_min: Vec<f32>,
}

impl FastEvalContext {
    /// Prepares evaluations. `measured_period_tt` are the road times of a full simulation. They
    /// are estimated by an analytical assignment if missing.
    pub fn build(
        world: &CityWorld,
        demand: &DemandModel,
        sim_config: SimConfig,
        measured_period_tt: Option<&[Vec<f32>]>,
    ) -> Self {
        let fare = sim_config.transit_fare_usd as f64;
        Self::build_with_options(world, demand, sim_config, measured_period_tt, fare, None)
            .expect("only cancellation can stop the build")
    }

    /// Returns `None` if cancelled.
    pub fn build_with_options(
        world: &CityWorld,
        demand: &DemandModel,
        mut sim_config: SimConfig,
        measured_period_tt: Option<&[Vec<f32>]>,
        fare_per_trip_usd: f64,
        cancel: Option<&AtomicBool>,
    ) -> Option<Self> {
        let proceed = || (!cancel.is_some_and(|c| c.load(Ordering::Relaxed))).then_some(());
        proceed()?;
        sim_config.transit_fare_usd = fare_per_trip_usd.max(0.0) as f32;
        let graph = &world.graph;
        let cache = SimRouterCache::build_for_config(world, &sim_config);
        proceed()?;
        let parking = ParkingDensityGrid::build(world);
        let schedule = Arc::new(Schedule::build(
            world,
            demand,
            &sim_config,
            &cache,
            &parking,
        ));
        proceed()?;
        let scale = demand.trips.agent_scale.max(1);
        let baseline_tt = measured_period_tt
            .filter(|tt| {
                tt.len() == NUM_ROUTING_PERIODS && tt.iter().all(|t| t.len() == graph.num_edges())
            })
            .map(<[Vec<f32>]>::to_vec)
            .unwrap_or_else(|| {
                estimate_road_times(world, &sim_config, &cache, Arc::clone(&schedule), scale)
            });
        proceed()?;
        let places = zone_places(world, demand);
        let roads = Roads::new(graph, cache.free_flow_s.clone(), baseline_tt);
        let sample = |max_legs| {
            let find =
                |requests: &[_]| CarRoutes::find(graph, &cache, &roads.baseline_tt, requests);
            Sample::new(&schedule, demand, &places, &roads, find, max_legs)
        };
        let (full, search) = (sample(FULL_LEGS), sample(SEARCH_LEGS));
        let mut context = Self {
            num_zones: places.len(),
            total_trips: demand.trips.len() as f64 * scale as f64,
            sim_config,
            roads,
            full,
            search,
        };
        proceed()?;
        let without_transit = |sample| context.run(world, &TransitNetwork::default(), sample);
        let full = without_transit(&context.full);
        let search = without_transit(&context.search);
        context.full.set_baseline(full, &context.roads);
        context.search.set_baseline(search, &context.roads);
        Some(context)
    }

    /// The city without transit on the sample of `evaluate`.
    pub fn baseline(&self) -> &FastEvalMetrics {
        &self.full.baseline
    }

    /// The city without transit on the sample of `evaluate_surrogate`.
    pub fn surrogate_baseline(&self) -> &FastEvalMetrics {
        &self.search.baseline
    }

    /// Evaluates a network on the large sample.
    pub fn evaluate(&self, world: &CityWorld, transit: &TransitNetwork) -> FastEvalMetrics {
        self.run(world, transit, &self.full).metrics
    }

    /// Evaluates a network on the small sample. All candidates are compared on the same
    /// travellers, so their ranking is less noisy than the figures themselves.
    pub fn evaluate_surrogate(
        &self,
        world: &CityWorld,
        transit: &TransitNetwork,
    ) -> FastEvalMetrics {
        self.run(world, transit, &self.search).metrics
    }

    /// Like `evaluate_surrogate`, with the remaining car traffic per zone in vehicle-km and in
    /// `top_unmet_od`.
    pub fn evaluate_with_unmet(
        &self,
        world: &CityWorld,
        transit: &TransitNetwork,
    ) -> (FastEvalMetrics, Vec<f32>) {
        let mut result = self.run(world, transit, &self.search);
        let (by_zone, pairs) = self.unmet_demand(&self.search, &result.drivers);
        result.metrics.top_unmet_od = pairs;
        (result.metrics, by_zone)
    }

    /// Also returns daily car person trips `[period][edge]`, for comparison with traffic counts.
    pub fn evaluate_with_edge_volumes(
        &self,
        world: &CityWorld,
        transit: &TransitNetwork,
    ) -> (FastEvalMetrics, Vec<Vec<f32>>) {
        let result = self.run(world, transit, &self.full);
        (
            result.metrics,
            self.full
                .routes
                .volumes(&result.drivers, &result.traffic.shares),
        )
    }

    /// Daily person trips per edge if everybody drove, as a map of travel desires.
    pub fn car_desire_flows(&self) -> Vec<f32> {
        let sample = &self.full;
        let everybody = vec![sample.weight; sample.schedule.legs.len()];
        let by_period = sample
            .routes
            .volumes(&everybody, &sample.undisturbed.shares);
        (0..by_period[0].len())
            .map(|e| by_period.iter().map(|volume| volume[e]).sum())
            .collect()
    }

    /// Road times once drivers have adapted to the lanes and road space the network takes from
    /// them, as `[period][edge]`.
    pub fn period_tt_for_network(
        &self,
        world: &CityWorld,
        transit: &TransitNetwork,
    ) -> Cow<'_, [Vec<f32>]> {
        match open_shares(world, transit) {
            Some(open) => Cow::Owned(self.narrowed_roads(Some(&open), &self.search).times),
            None => Cow::Borrowed(&self.roads.baseline_tt),
        }
    }

    fn narrowed_roads(&self, open: Option<&OpenShares>, sample: &Sample) -> Traffic {
        let mut traffic = sample.undisturbed.clone();
        if open.is_some() {
            let (drivers, loads) = (&sample.baseline_drivers, &sample.undisturbed.loads);
            self.roads
                .settle(&mut traffic, &sample.routes, drivers, loads, open);
        }
        traffic
    }

    /// Alternates transit routing, mode choice, vehicle loads and road response until bus
    /// speeds and crowding settle.
    fn run(&self, world: &CityWorld, net: &TransitNetwork, sample: &Sample) -> Evaluation {
        let started = std::time::Instant::now();
        let open = open_shares(world, net);
        let mut traffic = self.narrowed_roads(open.as_ref(), sample);
        let mut transit = Transit::connect(world, net, sample, &traffic.times);
        let mut round = 1;
        loop {
            let drives = sample.routes.drives(&traffic.shares, &traffic.times);
            let choices = self.choose(sample, &drives.time_s, transit.as_ref());
            let drivers = choices.drivers(sample);
            let loads = transit
                .as_ref()
                .map(|t| TransitLoads::new(&t.network, t.rides(self, sample, &choices)));
            let next = match (&transit, &loads) {
                (Some(current), Some(loads)) if round < MAX_ROUNDS => {
                    let mut next = traffic.clone();
                    let before = &sample.undisturbed.loads;
                    self.roads
                        .settle(&mut next, &sample.routes, &drivers, before, open.as_ref());
                    let mut feedback = current.feedback.clone();
                    let crowding = feedback.update(loads, 1.0 / round as f32);
                    let slower = bus_time_change(net, &traffic.times, &next.times);
                    let reroute = crowding.max(slower) > TOLERANCE;
                    (reroute || round == 1).then_some((next, reroute.then_some(feedback)))
                }
                _ => None,
            };
            let Some((next, feedback)) = next else {
                let mut metrics =
                    self.summarize(sample, net, &drives, &choices, &transit, loads.as_ref());
                metrics.eval_ms = started.elapsed().as_secs_f64() * 1000.0;
                return Evaluation {
                    metrics,
                    drivers,
                    traffic,
                };
            };
            drop(loads);
            traffic = next;
            if feedback.is_some() {
                transit = Some(Transit::route(world, net, sample, &traffic.times, feedback));
            }
            round += 1;
        }
    }

    fn choose(&self, sample: &Sample, car_s: &[Option<f32>], transit: Option<&Transit>) -> Choices {
        let config = &self.sim_config;
        let options = LegOptions {
            car_s,
            schedule_delay_min: &[],
            transit_s: &|i| Some(transit?.journeys[i].as_ref()?.total_generalized_s),
        };
        let (shares, logsum_min) = sample
            .schedule
            .tours
            .par_iter()
            .map(|tour| {
                let costs = tour_costs(&sample.schedule, config, tour, &options);
                let mut shares = [0.0; 4];
                let Some(s) = ModeShares::of(&costs, config) else {
                    return (shares, UNREACHABLE_COST_MIN);
                };
                shares[TravelMode::Car as usize] = s.car;
                shares[TravelMode::Walk as usize] = s.walk;
                shares[TravelMode::Transit as usize] = s.transit;
                shares[TravelMode::Bike as usize] = s.bike;
                (shares, s.logsum_min)
            })
            .unzip();
        Choices { shares, logsum_min }
    }

    /// True if a traveller on a transit tour rides on this leg instead of walking it.
    fn rides_leg(&self, schedule: &Schedule, i: usize, journey: &TransitJourney) -> bool {
        let leg = &schedule.legs[i];
        let cost = Some(journey.total_generalized_s);
        transit_leg_cost_min(leg, cost, schedule.agent_of(leg), &self.sim_config)
            .is_some_and(|(_, mode)| mode == TravelMode::Transit)
    }

    fn summarize(
        &self,
        sample: &Sample,
        net: &TransitNetwork,
        drives: &Drives,
        choices: &Choices,
        transit: &Option<Transit>,
        loads: Option<&TransitLoads>,
    ) -> FastEvalMetrics {
        // Chunks of fixed size keep floating-point sums independent of the thread count.
        const CHUNK: usize = 2048;
        let schedule = &sample.schedule;
        let usd_per_min = self.sim_config.value_of_time_usd_per_hr.max(5.0) as f64 / 60.0;
        let chunks: Vec<Totals> = (0..schedule.tours.len())
            .into_par_iter()
            .chunks(CHUNK)
            .map(|tours| {
                let mut totals = Totals::default();
                for t in tours {
                    let tour = &schedule.tours[t];
                    let agent = &schedule.traits[tour.agent as usize];
                    let persons = sample.weight as f64 * tour.legs.len() as f64;
                    let cost_min = persons * choices.logsum_min[t] as f64;
                    totals.cost_min += cost_min;
                    totals.cost_usd += cost_min * usd_per_min * agent.vot_mult() as f64;
                    totals.costs.add(choices.logsum_min[t] * 60.0, persons);
                    totals.persons += persons;
                    for i in tour.range() {
                        let journey = transit.as_ref().and_then(|t| t.journeys[i].as_ref());
                        let journey = journey.filter(|j| self.rides_leg(schedule, i, j));
                        let shares = choices.shares[t].map(|s| s as f64 * sample.weight as f64);
                        self.add_leg(&mut totals, sample, i, drives, shares, journey);
                    }
                }
                totals
            })
            .collect();
        let mut totals = Totals::default();
        for chunk in &chunks {
            totals.add(chunk);
        }

        let ridership = loads.map(|l| l.summary(net)).unwrap_or_default();
        let travelled = totals.trips.iter().sum::<f64>().max(1.0);
        let share = |mode: TravelMode| (totals.trips[mode as usize] / travelled * 100.0) as f32;
        let riders = totals.trips[TravelMode::Transit as usize];
        let transit_riders = riders.round() as u32;
        let logsum = (totals.cost_min / totals.persons.max(1.0)) as f32;
        let vkt_km = totals.car_person_m / 1000.0 / DEFAULT_CAR_OCCUPANCY as f64;
        let baseline = (!sample.baseline_drivers.is_empty()).then_some(&sample.baseline);
        FastEvalMetrics {
            total_trips: self.total_trips,
            transit_riders,
            served_transit_riders: transit_riders.saturating_sub(ridership.denied),
            daily_boardings: ridership.lines.iter().map(|l| l.daily_boardings).sum(),
            car_share_pct: share(TravelMode::Car),
            walk_share_pct: share(TravelMode::Walk),
            bike_share_pct: share(TravelMode::Bike),
            transit_share_pct: share(TravelMode::Transit),
            avg_travel_time_min: (totals.time_s / travelled / 60.0) as f32,
            p90_travel_time_min: totals.times.percentile_min(0.90),
            avg_logsum_cost_min: logsum,
            p90_logsum_cost_min: totals.costs.percentile_min(0.90),
            daily_cost_usd: totals.cost_usd,
            welfare_gain_min: baseline.map_or(0.0, |b| b.avg_logsum_cost_min - logsum),
            daily_welfare_gain_usd: baseline.map_or(0.0, |b| b.daily_cost_usd - totals.cost_usd),
            avg_transit_transfers: (totals.transfers / riders.max(1.0)) as f32,
            peak_crowding_ratio: ridership.peak_load,
            denied_boardings: ridership.denied,
            car_vkt_km: vkt_km,
            car_vkt_saved_km: baseline.map_or(0.0, |b| b.car_vkt_km - vkt_km),
            eval_ms: 0.0,
            line_ridership: ridership.lines,
            line_seg_peak_pax: loads.map(|l| l.peak_segments(net)).unwrap_or_default(),
            top_unmet_od: Vec::new(),
        }
    }

    fn add_leg(
        &self,
        totals: &mut Totals,
        sample: &Sample,
        i: usize,
        drives: &Drives,
        persons: [f64; 4],
        journey: Option<&TransitJourney>,
    ) {
        let leg = &sample.schedule.legs[i];
        let [car, walk, transit, bike] = persons;
        if let Some(seconds) = drives.time_s[i] {
            totals.trip(TravelMode::Car, car, seconds + leg.parking_s);
            totals.car_person_m += car * drives.length_m[i] as f64;
        }
        if let Some(seconds) = leg.bike_s {
            let door = seconds + self.sim_config.bike_overhead_s;
            totals.trip(TravelMode::Bike, bike, door);
        }
        let walkers = match journey {
            Some(journey) => {
                totals.trip(TravelMode::Transit, transit, journey.total_clock_s);
                totals.transfers += transit * journey.transfers() as f64;
                walk
            }
            None => walk + transit,
        };
        if let Some(seconds) = leg.walk_s {
            totals.trip(TravelMode::Walk, walkers, seconds);
        }
    }

    /// Remaining car traffic per zone (half at each end) and the heaviest zone pairs.
    fn unmet_demand(&self, sample: &Sample, drivers: &[f32]) -> (Vec<f32>, Vec<(u16, u16, f32)>) {
        const PAIRS: usize = 32;
        let mut by_zone = vec![0.0f32; self.num_zones];
        let mut pairs: BTreeMap<(u16, u16), f32> = BTreeMap::new();
        for (i, &[origin, dest]) in sample.zones.iter().enumerate() {
            let Some(length_m) = sample.routes.length_m(i) else {
                continue;
            };
            // Very long trips would otherwise dominate, although one line rarely serves them.
            let km = (length_m / 1000.0).clamp(0.4, 8.0);
            let traffic = drivers[i] * km;
            by_zone[origin as usize] += 0.5 * traffic;
            by_zone[dest as usize] += 0.5 * traffic;
            if origin != dest {
                let pair = (origin.min(dest) as u16, origin.max(dest) as u16);
                *pairs.entry(pair).or_default() += traffic;
            }
        }
        let mut pairs: Vec<_> = pairs.into_iter().map(|((a, b), v)| (a, b, v)).collect();
        pairs.sort_by(|a, b| b.2.total_cmp(&a.2));
        pairs.truncate(PAIRS);
        (by_zone, pairs)
    }
}

impl Choices {
    /// Expected number of travellers who drive each leg.
    fn drivers(&self, sample: &Sample) -> Vec<f32> {
        let share = |tour: u32| self.shares[tour as usize][TravelMode::Car as usize];
        let legs = &sample.schedule.legs;
        legs.iter()
            .map(|leg| share(leg.tour) * sample.weight)
            .collect()
    }
}

/// Largest relative change of street running time among lines without a lane of their own.
fn bus_time_change(net: &TransitNetwork, before: &[Vec<f32>], after: &[Vec<f32>]) -> f32 {
    let mut largest = 0.0f32;
    for line in &net.lines {
        if line.mode == TransitMode::Metro || line.dedicated_lane {
            continue;
        }
        for (before, after) in before.iter().zip(after) {
            let time =
                |tt: &[f32]| -> f32 { line.forward_edges.iter().map(|e| tt[e.as_usize()]).sum() };
            let old = time(before);
            if old > 0.0 {
                largest = largest.max((time(after) / old - 1.0).abs());
            }
        }
    }
    largest
}

/// Compiled network with the best journey of every leg.
struct Transit {
    network: RaptorNetwork,
    journeys: Vec<Option<TransitJourney>>,
    feedback: TransitFeedback,
}

impl Transit {
    fn connect(
        world: &CityWorld,
        net: &TransitNetwork,
        sample: &Sample,
        road_tt: &[Vec<f32>],
    ) -> Option<Self> {
        (!net.lines.is_empty()).then(|| Self::route(world, net, sample, road_tt, None))
    }

    fn route(
        world: &CityWorld,
        net: &TransitNetwork,
        sample: &Sample,
        road_tt: &[Vec<f32>],
        feedback: Option<TransitFeedback>,
    ) -> Self {
        let mut network = RaptorNetwork::build(world, net, road_tt);
        let feedback =
            feedback.unwrap_or_else(|| TransitFeedback::new(&network, TimetableLoads::PerHour));
        feedback.apply(&mut network);
        let allowed = VehicleAccess {
            bike: net.bike_access_enabled,
            car: net.park_and_ride_enabled,
        };
        let choice = sample.transit_choice(allowed);
        let journeys = choice.journeys(&network, |_| true, |_, journey| *journey);
        Self {
            network,
            journeys,
            feedback,
        }
    }

    /// Expected boardings of all travellers.
    fn rides(
        &self,
        context: &FastEvalContext,
        sample: &Sample,
        choices: &Choices,
    ) -> Vec<crate::common::transit_load::Ride> {
        let schedule = &sample.schedule;
        self.journeys
            .par_iter()
            .enumerate()
            .filter_map(|(i, journey)| {
                let journey = journey.as_ref()?;
                let tour = schedule.legs[i].tour as usize;
                let share = choices.shares[tour][TravelMode::Transit as usize];
                let riders = share * sample.weight;
                (riders > MIN_RIDERS && context.rides_leg(schedule, i, journey))
                    .then_some((i, journey, riders))
            })
            .flat_map_iter(|(i, journey, riders)| {
                let departure_s = schedule.legs[i].departure_s;
                let line_share = |k: usize| journey.line_shares().get(k).copied().unwrap_or(1.0);
                journey.legs().iter().enumerate().map(move |(k, leg)| {
                    let passengers = riders * line_share(k);
                    ride(leg, departure_s, passengers, TimetableLoads::PerHour)
                })
            })
            .collect()
    }
}

/// Sums over expected trips.
#[derive(Default)]
struct Totals {
    /// Trips by `TravelMode`.
    trips: [f64; 4],
    time_s: f64,
    car_person_m: f64,
    transfers: f64,
    persons: f64,
    cost_min: f64,
    cost_usd: f64,
    /// Trips by door-to-door time and by composite cost.
    times: Histogram,
    costs: Histogram,
}

impl Totals {
    fn trip(&mut self, mode: TravelMode, persons: f64, seconds: f32) {
        self.trips[mode as usize] += persons;
        self.time_s += persons * seconds as f64;
        self.times.add(seconds, persons);
    }

    fn add(&mut self, other: &Self) {
        for (total, value) in self.trips.iter_mut().zip(other.trips) {
            *total += value;
        }
        self.time_s += other.time_s;
        self.car_person_m += other.car_person_m;
        self.transfers += other.transfers;
        self.persons += other.persons;
        self.cost_min += other.cost_min;
        self.cost_usd += other.cost_usd;
        self.times.merge(&other.times);
        self.costs.merge(&other.costs);
    }
}

/// Trips by duration in steps of `STEP_S` up to four hours.
struct Histogram(Vec<f64>);

impl Default for Histogram {
    fn default() -> Self {
        Self(vec![0.0; Self::BINS])
    }
}

impl Histogram {
    const STEP_S: f32 = 10.0;
    const BINS: usize = 1440;

    fn add(&mut self, seconds: f32, trips: f64) {
        let bin = (seconds / Self::STEP_S) as usize;
        self.0[bin.min(Self::BINS - 1)] += trips;
    }

    fn merge(&mut self, other: &Self) {
        for (total, value) in self.0.iter_mut().zip(&other.0) {
            *total += value;
        }
    }

    /// Duration below which the given share of trips lies, interpolated within its bin.
    fn percentile_min(&self, share: f64) -> f32 {
        let target = self.0.iter().sum::<f64>() * share;
        let mut below = 0.0;
        for (bin, &trips) in self.0.iter().enumerate() {
            if trips > 0.0 && below + trips >= target {
                let within = ((target - below) / trips) as f32;
                return (bin as f32 + within) * Self::STEP_S / 60.0;
            }
            below += trips;
        }
        0.0
    }
}
