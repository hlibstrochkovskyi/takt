//! Millisecond evaluation of transit networks for the optimizer.
//!
//! Uses the behavioural model of the full simulation (same travellers, tours, costs, crowding
//! rules) with three simplifications: mode shares are probabilities instead of draws, transit
//! access is computed per zone, and road times react to demand through a volume-delay function
//! on fixed routes instead of a queue simulation.

mod roads;
mod sample;
#[cfg(test)]
mod tests;

use crate::common::{
    nested_logit_probs_and_logsum_4mode, LineRidershipSummary, ParkingDensityGrid, SimConfig,
    TravelMode, NUM_ROUTING_PERIODS,
};
use crate::crowding::{ride, TimetableLoads, TransitFeedback, TransitLoads};
use crate::meso::car_routing::CarRouter;
use crate::meso::mode_choice::{transit_leg_cost_min, LegOptions, TourCosts};
use crate::meso::road_queues::DEFAULT_CAR_OCCUPANCY;
use crate::meso::tours::Schedule;
use crate::meso::{estimate_road_times, SimRouterCache};
use crate::raptor::{RaptorNetwork, TransitJourney, VehicleAccess};
use core_types::CityWorld;
use demand_gen::DemandModel;
use rayon::prelude::*;
use roads::{capacity_pressure, respond, EdgeVolumes};
use sample::{zone_places, Baseline, Sample};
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
    free_flow_s: Vec<f32>,
    pub baseline_period_tt: Vec<Vec<f32>>,
    pub baseline_car_vkt_km: f64,
    pub baseline_avg_time_min: f32,
    pub surrogate_baseline_avg_time_min: f32,
    pub total_trips: f64,
    num_zones: usize,
    full: Sample,
    search: Sample,
}

/// Result of the last round of an evaluation.
struct Evaluation {
    metrics: FastEvalMetrics,
    daily_cost_usd: f64,
    /// Expected share of travellers who drive each leg.
    drivers: Vec<f32>,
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
        let baseline_period_tt = measured_period_tt
            .filter(|tt| {
                tt.len() == NUM_ROUTING_PERIODS && tt.iter().all(|t| t.len() == graph.num_edges())
            })
            .map(<[Vec<f32>]>::to_vec)
            .unwrap_or_else(|| {
                estimate_road_times(world, &sim_config, &cache, Arc::clone(&schedule), scale)
            });
        proceed()?;
        let places = zone_places(world, demand);
        let router = CarRouter::new(graph, &cache, &baseline_period_tt);
        let sample = |max_legs| Sample::new(&schedule, demand, &places, &router, max_legs);
        let mut context = Self {
            full: sample(FULL_LEGS),
            search: sample(SEARCH_LEGS),
            num_zones: places.len(),
            total_trips: demand.trips.len() as f64 * scale as f64,
            free_flow_s: cache.free_flow_s.clone(),
            sim_config,
            baseline_period_tt,
            baseline_car_vkt_km: 0.0,
            baseline_avg_time_min: 0.0,
            surrogate_baseline_avg_time_min: 0.0,
        };
        proceed()?;
        let reference = |sample: &Sample| {
            let without_transit = context.run(world, &TransitNetwork::default(), sample);
            let volumes = sample.edge_volumes(&without_transit.drivers, graph.num_edges());
            (volumes, Baseline::of(&without_transit))
        };
        let full = reference(&context.full);
        let search = reference(&context.search);
        (context.full.baseline_volumes, context.full.baseline) = full;
        (context.search.baseline_volumes, context.search.baseline) = search;
        context.baseline_car_vkt_km = context.full.baseline.car_vkt_km;
        context.baseline_avg_time_min = context.full.baseline.avg_time_min;
        context.surrogate_baseline_avg_time_min = context.search.baseline.avg_time_min;
        Some(context)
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
        let edges = world.graph.num_edges();
        let volumes = self.full.edge_volumes(&result.drivers, edges);
        (result.metrics, volumes)
    }

    /// Daily person trips per edge if everybody drove, as a map of travel desires.
    pub fn baseline_car_edge_flows(&self, num_edges: usize) -> Vec<f32> {
        let everybody = vec![1.0; self.full.routes.len()];
        let by_period = self.full.edge_volumes(&everybody, num_edges);
        (0..num_edges)
            .map(|e| by_period.iter().map(|volume| volume[e]).sum())
            .collect()
    }

    /// Road times with the lanes and road space the network takes from cars.
    pub fn period_tt_for_network(
        &self,
        world: &CityWorld,
        transit: &TransitNetwork,
    ) -> Cow<'_, [Vec<f32>]> {
        match capacity_pressure(world, transit) {
            Some(pressure) => Cow::Owned(self.road_times(Some(&pressure), None)),
            None => Cow::Borrowed(&self.baseline_period_tt),
        }
    }

    fn road_times(
        &self,
        pressure: Option<&[[f32; NUM_ROUTING_PERIODS]]>,
        demand: Option<(&EdgeVolumes, &EdgeVolumes)>,
    ) -> Vec<Vec<f32>> {
        respond(
            &self.free_flow_s,
            &self.baseline_period_tt,
            pressure,
            demand,
        )
    }

    /// Alternates transit routing, mode choice, vehicle loads and road response until bus
    /// speeds and crowding settle.
    fn run(&self, world: &CityWorld, net: &TransitNetwork, sample: &Sample) -> Evaluation {
        let started = std::time::Instant::now();
        let pressure = capacity_pressure(world, net);
        let mut road_tt = match &pressure {
            Some(pressure) => Cow::Owned(self.road_times(Some(pressure), None)),
            None => Cow::Borrowed(self.baseline_period_tt.as_slice()),
        };
        let mut transit = Transit::connect(world, net, sample, &road_tt);
        let mut round = 1;
        loop {
            let car_s = sample.car_times(&road_tt);
            let choices = self.choose(sample, &car_s, transit.as_ref());
            let drivers = choices.drivers(&sample.schedule);
            let loads = transit
                .as_ref()
                .map(|t| TransitLoads::new(&t.network, t.rides(self, sample, &choices)));
            let finish = |loads: Option<&TransitLoads>| {
                let mut result = self.summarize(sample, net, &car_s, &choices, &transit, loads);
                result.metrics.eval_ms = started.elapsed().as_secs_f64() * 1000.0;
                result
            };
            let (Some(current), Some(loaded)) = (&transit, &loads) else {
                return finish(None);
            };
            if round == MAX_ROUNDS {
                return finish(loads.as_ref());
            }
            let volumes = sample.edge_volumes(&drivers, world.graph.num_edges());
            let demand = (&sample.baseline_volumes, &volumes);
            let next_tt = self.road_times(pressure.as_deref(), Some(demand));
            let mut feedback = current.feedback.clone();
            let crowding_change = feedback.update(loaded, 1.0 / round as f32);
            let reroute = crowding_change.max(bus_time_change(net, &road_tt, &next_tt)) > TOLERANCE;
            if !reroute && round > 1 {
                return finish(loads.as_ref());
            }
            if reroute {
                drop(loads);
                transit = Some(Transit::route(world, net, sample, &next_tt, Some(feedback)));
            }
            road_tt = Cow::Owned(next_tt);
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
                let cost = TourCosts::of(&sample.schedule, config, tour, &options);
                let (car, walk, transit, bike, logsum) = nested_logit_probs_and_logsum_4mode(
                    cost.car,
                    cost.walk,
                    cost.transit,
                    cost.bike,
                    config.mnl_theta_per_min,
                    config.active_nest_mu,
                );
                let mut shares = [0.0; 4];
                shares[TravelMode::Car as usize] = car;
                shares[TravelMode::Walk as usize] = walk;
                shares[TravelMode::Transit as usize] = transit;
                shares[TravelMode::Bike as usize] = bike;
                let logsum = if logsum.is_finite() {
                    logsum
                } else {
                    UNREACHABLE_COST_MIN
                };
                (shares, logsum)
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
        car_s: &[Option<f32>],
        choices: &Choices,
        transit: &Option<Transit>,
        loads: Option<&TransitLoads>,
    ) -> Evaluation {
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
                    totals.persons += persons;
                    for i in tour.range() {
                        let journey = transit.as_ref().and_then(|t| t.journeys[i].as_ref());
                        let journey = journey.filter(|j| self.rides_leg(schedule, i, j));
                        let shares = choices.shares[t].map(|s| s as f64 * sample.weight as f64);
                        self.add_leg(&mut totals, sample, i, car_s[i], shares, journey);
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
        let baseline = (!sample.baseline_volumes.is_empty()).then_some(&sample.baseline);
        Evaluation {
            metrics: FastEvalMetrics {
                total_trips: self.total_trips,
                transit_riders,
                served_transit_riders: transit_riders.saturating_sub(ridership.denied),
                daily_boardings: ridership.lines.iter().map(|l| l.daily_boardings).sum(),
                car_share_pct: share(TravelMode::Car),
                walk_share_pct: share(TravelMode::Walk),
                bike_share_pct: share(TravelMode::Bike),
                transit_share_pct: share(TravelMode::Transit),
                avg_travel_time_min: (totals.time_s / travelled / 60.0) as f32,
                p90_travel_time_min: totals.percentile_min(0.90),
                avg_logsum_cost_min: logsum,
                welfare_gain_min: baseline.map_or(0.0, |b| b.logsum_cost_min - logsum),
                daily_welfare_gain_usd: baseline
                    .map_or(0.0, |b| b.daily_cost_usd - totals.cost_usd),
                avg_transit_transfers: (totals.transfers / riders.max(1.0)) as f32,
                peak_crowding_ratio: ridership.peak_load,
                denied_boardings: ridership.denied,
                car_vkt_km: vkt_km,
                car_vkt_saved_km: baseline.map_or(0.0, |b| b.car_vkt_km - vkt_km),
                eval_ms: 0.0,
                line_ridership: ridership.lines,
                line_seg_peak_pax: loads.map(|l| l.peak_segments(net)).unwrap_or_default(),
                top_unmet_od: Vec::new(),
            },
            daily_cost_usd: totals.cost_usd,
            drivers: choices.drivers(schedule),
        }
    }

    fn add_leg(
        &self,
        totals: &mut Totals,
        sample: &Sample,
        i: usize,
        car_s: Option<f32>,
        persons: [f64; 4],
        journey: Option<&TransitJourney>,
    ) {
        let leg = &sample.schedule.legs[i];
        let [car, walk, transit, bike] = persons;
        if let (Some(seconds), Some(route)) = (car_s, &sample.routes[i]) {
            totals.trip(TravelMode::Car, car, seconds + leg.parking_s);
            totals.car_person_m += car * route.length_m as f64;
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
            let Some(route) = &sample.routes[i] else {
                continue;
            };
            // Very long trips would otherwise dominate, although one line rarely serves them.
            let km = (route.length_m / 1000.0).clamp(0.4, 8.0);
            let traffic = drivers[i] * sample.weight * km;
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

impl Baseline {
    fn of(evaluation: &Evaluation) -> Self {
        Self {
            car_vkt_km: evaluation.metrics.car_vkt_km,
            avg_time_min: evaluation.metrics.avg_travel_time_min,
            logsum_cost_min: evaluation.metrics.avg_logsum_cost_min,
            daily_cost_usd: evaluation.daily_cost_usd,
        }
    }
}

impl Choices {
    /// Share of travellers who drive each leg.
    fn drivers(&self, schedule: &Schedule) -> Vec<f32> {
        let share = |tour: u32| self.shares[tour as usize][TravelMode::Car as usize];
        schedule.legs.iter().map(|leg| share(leg.tour)).collect()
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
struct Totals {
    /// Trips by `TravelMode`.
    trips: [f64; 4],
    time_s: f64,
    car_person_m: f64,
    transfers: f64,
    persons: f64,
    cost_min: f64,
    cost_usd: f64,
    /// Trips by door-to-door time in steps of `BIN_S`.
    histogram: Vec<f64>,
}

impl Default for Totals {
    fn default() -> Self {
        Self {
            trips: [0.0; 4],
            time_s: 0.0,
            car_person_m: 0.0,
            transfers: 0.0,
            persons: 0.0,
            cost_min: 0.0,
            cost_usd: 0.0,
            histogram: vec![0.0; Self::BINS],
        }
    }
}

impl Totals {
    const BIN_S: f32 = 10.0;
    const BINS: usize = 1440;

    fn trip(&mut self, mode: TravelMode, persons: f64, seconds: f32) {
        self.trips[mode as usize] += persons;
        self.time_s += persons * seconds as f64;
        let bin = (seconds / Self::BIN_S) as usize;
        self.histogram[bin.min(Self::BINS - 1)] += persons;
    }

    fn add(&mut self, other: &Self) {
        for (total, value) in self.trips.iter_mut().zip(other.trips) {
            *total += value;
        }
        for (total, value) in self.histogram.iter_mut().zip(&other.histogram) {
            *total += value;
        }
        self.time_s += other.time_s;
        self.car_person_m += other.car_person_m;
        self.transfers += other.transfers;
        self.persons += other.persons;
        self.cost_min += other.cost_min;
        self.cost_usd += other.cost_usd;
    }

    /// Travel time below which the given share of trips lies, interpolated within its bin.
    fn percentile_min(&self, share: f64) -> f32 {
        let target = self.histogram.iter().sum::<f64>() * share;
        let mut below = 0.0;
        for (bin, &trips) in self.histogram.iter().enumerate() {
            if trips > 0.0 && below + trips >= target {
                let within = ((target - below) / trips) as f32;
                return (bin as f32 + within) * Self::BIN_S / 60.0;
            }
            below += trips;
        }
        0.0
    }
}
