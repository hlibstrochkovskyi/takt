//! 24-hour multi-modal simulation: travellers choose modes, routes and departure times, queues
//! turn the choices into travel times, and both sides are iterated towards equilibrium.

use super::car_batch::CarBatch;
use super::car_routing::{CarRequest, CarRoute, CarRouter};
use super::departure_time::DepartureTimes;
use super::equilibrium::{
    initial_greens, relative_gap, retime_for_simulated_flow, Assignment, Greens, RoadTimes,
};
use super::metrics::evaluate_day;
use super::mode_choice::{choose_modes, LegOptions};
use super::output::{SimOutput, SimProgress, SimProgressSink};
use super::plans::{apply_modes, car_request, chain_day, DayLeg, LegPlan};
use super::road_queues::{
    run_spatial_fifo_queues_with_workspace, QueueRunResult, QueueWorkspace, DEFAULT_CAR_OCCUPANCY,
};
use super::router_cache::SimRouterCache;
use super::tours::Schedule;
use super::transit_choice::{Place, TransitChoice};
use super::visuals::{active_trajectories, transit_trajectories, VisualSample};
use crate::common::{
    dedicated_lane_edges, mixed_traffic_pcu, transit_load::Ride, ParkingDensityGrid, SimConfig,
    TravelMode, SECONDS_PER_DAY,
};
use crate::crowding::{ride, TimetableLoads, TransitFeedback, TransitLoads, TransitSummary};
use crate::error::SimError;
use crate::raptor::{RaptorNetwork, TransitJourney, TransitRide, VehicleAccess};
use core_types::junction::JunctionTopology;
use core_types::{CityWorld, StageTiming};
use demand_gen::{DemandModel, SplitMix64};
use rayon::prelude::*;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;
use transit_model::TransitNetwork;

/// Smallest share of tours that reconsider their plan in an iteration.
const MIN_REPLAN_SHARE: f32 = 0.14;
/// Rounds of analytical assignment before the first queue simulation.
const START_ROUNDS: u32 = 10;

/// Simulates cars, walking and cycling without public transport.
pub fn run_meso_simulation(
    world: &CityWorld,
    demand: &DemandModel,
    config: &SimConfig,
    cancel: Option<&AtomicBool>,
    progress: Option<SimProgressSink>,
) -> Result<SimOutput, SimError> {
    run_meso_simulation_with_transit(world, demand, None, config, cancel, progress)
}

/// Simulates all modes.
pub fn run_meso_simulation_with_transit(
    world: &CityWorld,
    demand: &DemandModel,
    transit: Option<&TransitNetwork>,
    config: &SimConfig,
    cancel: Option<&AtomicBool>,
    progress: Option<SimProgressSink>,
) -> Result<SimOutput, SimError> {
    run_meso_simulation_with_transit_and_cache(
        world, demand, transit, config, None, cancel, progress,
    )
}

/// Same as `run_meso_simulation_with_transit`, reusing the routing structures of an earlier run
/// if they fit the city and configuration.
pub fn run_meso_simulation_with_transit_and_cache(
    world: &CityWorld,
    demand: &DemandModel,
    transit: Option<&TransitNetwork>,
    config: &SimConfig,
    router_cache: Option<&SimRouterCache>,
    cancel: Option<&AtomicBool>,
    progress: Option<SimProgressSink>,
) -> Result<SimOutput, SimError> {
    if demand.trips.is_empty() {
        return Err(SimError::EmptyDemand);
    }
    if config.equilibrium_iters == 0 {
        return Err(SimError::InvalidConfig(
            "equilibrium_iters must be >= 1".into(),
        ));
    }
    if let Some(net) = transit {
        net.check_consistency(world)
            .map_err(|e| SimError::InvalidConfig(format!("invalid transit network: {e}")))?;
    }
    let monitor = Monitor {
        cancel,
        sink: progress,
        iterations: config.equilibrium_iters,
    };
    monitor.report(0, 0.04, "Building routing structures")?;
    let started = Instant::now();
    let owned;
    let cache = match router_cache.filter(|c| c.matches(world, config)) {
        Some(cache) => cache,
        None => {
            owned = SimRouterCache::build_for_config(world, config);
            &owned
        }
    };
    let parking = ParkingDensityGrid::build(world);
    let schedule = Arc::new(Schedule::build(world, demand, config, cache, &parking));
    let transit = transit.filter(|net| !net.lines.is_empty());
    let mut stages = Stages::default();
    stages.setup = started.elapsed().as_secs_f64();
    let sim = Simulation {
        world,
        config,
        cache,
        schedule: &schedule,
        transit,
        choice: transit.map(|net| {
            let timetabled = net.lines.iter().any(|line| !line.timetable.is_empty());
            let place = |&xy| Place { xy, spread_m: 0.0 };
            TransitChoice::new(
                Arc::clone(&schedule),
                world.graph.node_xy.iter().map(place).collect(),
                schedule
                    .legs
                    .iter()
                    .map(|leg| [leg.origin.0, leg.dest.0])
                    .collect(),
                VehicleAccess {
                    bike: net.bike_access_enabled,
                    car: net.park_and_ride_enabled,
                },
                timetabled,
            )
        }),
        dedicated_lanes: transit.map(|net| dedicated_lane_edges(&world.graph, net)),
        scale: demand.trips.agent_scale.max(1),
        visual: VisualSample::new(schedule.legs.len(), config.max_visual_trips),
        monitor,
    };
    sim.run(stages)
}

/// Road travel times `[period][edge]` from the analytical assignment alone, for evaluations
/// that have no simulated day to start from.
pub(crate) fn estimate_road_times(
    world: &CityWorld,
    config: &SimConfig,
    cache: &SimRouterCache,
    schedule: Arc<Schedule>,
    scale: u16,
) -> Vec<Vec<f32>> {
    let graph = &world.graph;
    let sim = Simulation {
        world,
        config,
        cache,
        schedule: &schedule,
        transit: None,
        choice: None,
        dedicated_lanes: None,
        scale,
        visual: VisualSample::new(0, 0),
        monitor: Monitor {
            cancel: None,
            sink: None,
            iterations: 1,
        },
    };
    let mut state = sim.initial_state();
    let topology = JunctionTopology::build(graph);
    sim.analytical_start(&mut state, &[], &topology, &mut Stages::default());
    state.times.link
}

/// Progress reports and cancellation.
struct Monitor<'a> {
    cancel: Option<&'a AtomicBool>,
    sink: Option<SimProgressSink>,
    iterations: u32,
}

impl Monitor<'_> {
    fn report(&self, iteration: u32, fraction: f32, message: &str) -> Result<(), SimError> {
        if self.cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            return Err(SimError::Cancelled);
        }
        if let Some(sink) = &self.sink {
            let message = if iteration == 0 {
                message.to_string()
            } else {
                format!("Iteration {iteration}/{}: {message}", self.iterations)
            };
            sink(SimProgress {
                iteration,
                total_iterations: self.iterations,
                fraction,
                message,
            });
        }
        Ok(())
    }

    /// Reports progress within an iteration (counted from 0).
    fn step(&self, iteration: u32, part: f32, message: &str) -> Result<(), SimError> {
        let done = (iteration as f32 + part) / self.iterations as f32;
        self.report(iteration + 1, 0.10 + 0.85 * done, message)
    }
}

/// Wall-clock seconds per stage.
#[derive(Default)]
struct Stages {
    setup: f64,
    transit: f64,
    choice: f64,
    routes: f64,
    queues: f64,
    results: f64,
}

impl Stages {
    fn timed<R>(slot: &mut f64, f: impl FnOnce() -> R) -> R {
        let started = Instant::now();
        let result = f();
        *slot += started.elapsed().as_secs_f64();
        result
    }

    fn timings(&self) -> Vec<StageTiming> {
        [
            ("sim_setup", self.setup),
            ("sim_transit_routing", self.transit),
            ("sim_choices", self.choice),
            ("sim_car_routing", self.routes),
            ("sim_queues", self.queues),
            ("sim_results", self.results),
        ]
        .into_iter()
        .filter(|(_, seconds)| *seconds > 0.0)
        .map(|(stage, seconds)| StageTiming {
            stage: stage.into(),
            duration_ms: seconds * 1000.0,
        })
        .collect()
    }
}

/// Everything that stays fixed during the iterations.
struct Simulation<'a> {
    world: &'a CityWorld,
    config: &'a SimConfig,
    cache: &'a SimRouterCache,
    schedule: &'a Schedule,
    transit: Option<&'a TransitNetwork>,
    choice: Option<TransitChoice>,
    dedicated_lanes: Option<Vec<bool>>,
    scale: u16,
    visual: VisualSample,
    monitor: Monitor<'a>,
}

/// What travellers know and plan, carried from one iteration to the next.
struct State<'a> {
    router: CarRouter<'a>,
    times: RoadTimes,
    departures: DepartureTimes,
    plans: Vec<LegPlan>,
    crowding: Option<TransitFeedback>,
    /// Delay shares per edge and 15-minute bin of the last simulated day.
    delay_x1000: Vec<u16>,
    residuals: Vec<f32>,
    gaps: Vec<f32>,
}

/// One simulated day.
struct SimulatedDay {
    legs: Vec<DayLeg>,
    batch: CarBatch,
    roads: QueueRunResult,
    network: Option<RaptorNetwork>,
    ridership: TransitSummary,
}

impl<'a> Simulation<'a> {
    fn run(&self, mut stages: Stages) -> Result<SimOutput, SimError> {
        let graph = &self.world.graph;
        let mut queues = QueueWorkspace::new(graph);
        queues.point_queues = self.config.point_queues;
        queues.car_occupancy = DEFAULT_CAR_OCCUPANCY;
        if let Some(net) = self.transit {
            queues.transit_bus_pcu_by_period = mixed_traffic_pcu(graph, net);
        }
        let mut state = self.initial_state();
        let mut last = self.simulate_day(0, &mut state, &mut queues, &mut stages)?;
        for iteration in 1..self.config.equilibrium_iters {
            last = self.simulate_day(iteration, &mut state, &mut queues, &mut stages)?;
        }
        let started = Instant::now();
        let mut output = self.output(state, last);
        stages.results = started.elapsed().as_secs_f64();
        output.timings = stages.timings();
        self.monitor
            .report(self.config.equilibrium_iters, 1.0, "finished")?;
        Ok(output)
    }

    fn initial_state(&self) -> State<'a> {
        State {
            router: CarRouter::free_flow(&self.world.graph, self.cache),
            times: RoadTimes::free_flow(&self.cache.free_flow_s),
            departures: DepartureTimes::new(self.schedule, self.config),
            plans: vec![LegPlan::default(); self.schedule.legs.len()],
            crowding: None,
            delay_x1000: Vec::new(),
            residuals: Vec::new(),
            gaps: Vec::new(),
        }
    }

    /// Plans and simulates one day, then updates the travel times and signals for the next.
    fn simulate_day(
        &self,
        iteration: u32,
        state: &mut State<'a>,
        queues: &mut QueueWorkspace,
        stages: &mut Stages,
    ) -> Result<SimulatedDay, SimError> {
        // Everyone plans during the analytical start. Later days change only part of the tours.
        let everyone = vec![true; self.schedule.tours.len()];
        let replan = if iteration == 0 {
            everyone
        } else {
            let share = (1.0 / (iteration + 3) as f32).max(MIN_REPLAN_SHARE);
            self.replanning_tours(0x51A0_0000 ^ iteration as u64, share)
        };
        self.monitor.step(iteration, 0.0, "public transport")?;
        let (network, rides) =
            Stages::timed(&mut stages.transit, || self.transit_options(state, &replan));
        self.monitor.step(iteration, 0.2, "mode and route choice")?;
        if iteration == 0 {
            queues.period_green = self.analytical_start(state, &rides, queues.topology(), stages);
        } else {
            if self.config.enable_peak_spreading {
                state.departures.update(
                    self.schedule,
                    &state.plans,
                    &replan,
                    &self.cache.free_flow_s,
                    &state.delay_x1000,
                );
            }
            self.replan(state, &replan, &rides, stages);
        }

        self.monitor.step(iteration, 0.4, "traffic")?;
        let connected = self.choice.as_ref().zip(network.as_ref());
        let delayed_ride = |leg: usize, departure_s: u32, planned: TransitRide| match connected {
            Some((choice, network)) if choice.service_changes(leg, departure_s) => choice
                .journey_at(network, leg, departure_s)
                .map(|journey| self.realize(leg, &journey)),
            _ => Some(planned),
        };
        let started = Instant::now();
        let is_last = iteration + 1 == self.config.equilibrium_iters;
        let chain = |driven| {
            chain_day(
                self.schedule,
                self.config,
                &state.departures,
                &delayed_ride,
                &state.plans,
                driven,
            )
        };
        let batch = CarBatch::build(self.schedule, &chain(None), |trip| {
            is_last && self.visual.contains(trip)
        });
        queues.successors.clone_from(&batch.successors);
        let mut roads = run_spatial_fifo_queues_with_workspace(
            &self.world.graph,
            &self.cache.free_flow_s,
            &batch.cars,
            self.scale,
            is_last,
            is_last || self.config.enable_peak_spreading,
            self.dedicated_lanes.as_deref(),
            queues,
        )?;
        let legs = chain(Some(&|leg| batch.times(&roads, leg)));
        stages.queues += started.elapsed().as_secs_f64();

        let ridership = self.learn(state, &legs, &roads, network.as_ref(), queues, stages);
        state.delay_x1000 = std::mem::take(&mut roads.edge_congestion_x1000);
        Ok(SimulatedDay {
            legs,
            batch,
            roads,
            network,
            ridership,
        })
    }

    /// Random selection of tours that reconsider mode, route and departure time.
    fn replanning_tours(&self, stream: u64, share: f32) -> Vec<bool> {
        (0..self.schedule.tours.len() as u64)
            .map(|tour| SplitMix64::derived(self.config.seed, tour, stream).next_f32() < share)
            .collect()
    }

    /// Finds plans that are consistent with volume-based travel times (method of successive
    /// averages), so that the first simulated day does not start from free-flow choices.
    fn analytical_start(
        &self,
        state: &mut State<'a>,
        rides: &[Option<TransitRide>],
        topology: &JunctionTopology,
        stages: &mut Stages,
    ) -> Greens {
        let graph = &self.world.graph;
        let assignment = Assignment::new(self.schedule, self.vehicles_per_agent());
        let mut greens = initial_greens(graph);
        for round in 0..START_ROUNDS {
            let share = 1.0 / (round + 1) as f32;
            let replan = self.replanning_tours(0x57A7_0000 ^ round as u64, share);
            self.replan(state, &replan, rides, stages);
            let routes = state.plans.iter().enumerate().filter_map(|(i, plan)| {
                let (period, ..) = car_request(self.schedule, &state.departures, i);
                Some((period, plan.car_route()?))
            });
            let times = assignment.load(
                graph,
                topology,
                &self.cache.free_flow_s,
                routes,
                &mut greens,
            );
            state.router = CarRouter::new(graph, self.cache, &times);
            state.times.assume(times);
        }
        greens
    }

    fn vehicles_per_agent(&self) -> f32 {
        self.scale as f32 / DEFAULT_CAR_OCCUPANCY
    }

    /// The line this traveller boards if several run in parallel.
    fn realize(&self, leg: usize, journey: &TransitJourney) -> TransitRide {
        let trip = self.schedule.legs[leg].trip;
        journey.realize(self.config.seed, trip as usize)
    }

    fn transit_options(
        &self,
        state: &mut State,
        replan: &[bool],
    ) -> (Option<RaptorNetwork>, Vec<Option<TransitRide>>) {
        let Some((net, choice)) = self.transit.zip(self.choice.as_ref()) else {
            return (None, Vec::new());
        };
        let mut network = RaptorNetwork::build(self.world, net, &state.times.link);
        state
            .crowding
            .get_or_insert_with(|| TransitFeedback::new(&network, TimetableLoads::PerRun))
            .apply(&mut network);
        let rides = choice.journeys(
            &network,
            |i| replan[self.schedule.legs[i].tour as usize],
            |i, journey| self.realize(i, journey),
        );
        (Some(network), rides)
    }

    /// Mode and route choice of the selected tours at the current travel times.
    fn replan(
        &self,
        state: &mut State<'a>,
        replan: &[bool],
        rides: &[Option<TransitRide>],
        stages: &mut Stages,
    ) {
        let schedule = self.schedule;
        let started = Instant::now();
        let selected = |i: &usize| replan[schedule.legs[*i].tour as usize];
        let request = |i: usize| car_request(schedule, &state.departures, i);
        let all = 0..schedule.legs.len();
        let known = state
            .router
            .times(all.clone().filter(selected).map(request));
        let car_s: Vec<Option<f32>> = all
            .clone()
            .map(|i| {
                selected(&i)
                    .then(|| known.get(request(i)).copied())
                    .flatten()
            })
            .collect();
        let options = LegOptions {
            car_s: &car_s,
            schedule_delay_min: &state.departures.schedule_delay_min,
            transit_s: &|i| Some(rides.get(i)?.as_ref()?.generalized_s),
        };
        let modes = choose_modes(schedule, self.config, replan, &options);
        stages.choice += started.elapsed().as_secs_f64();

        let started = Instant::now();
        let drivers: Vec<usize> = all
            .filter(selected)
            .filter(|&i| modes[schedule.legs[i].tour as usize] == Some(TravelMode::Car))
            .collect();
        let mut routes: Vec<Option<CarRoute>> = vec![None; schedule.legs.len()];
        let found = state.router.routes(drivers.iter().map(|&i| request(i)));
        for &i in &drivers {
            routes[i] = found.get(request(i)).cloned();
        }
        apply_modes(
            schedule,
            self.config,
            replan,
            &modes,
            &options,
            rides,
            &routes,
            &mut state.plans,
        );
        for i in (0..schedule.legs.len()).filter(selected) {
            if state.plans[i].car_route().is_none() {
                state.departures.reset(i);
            }
        }
        stages.routes += started.elapsed().as_secs_f64();
    }

    /// Feeds the simulated day back into expected travel times, signals and crowding.
    fn learn(
        &self,
        state: &mut State<'a>,
        day: &[DayLeg],
        roads: &QueueRunResult,
        network: Option<&RaptorNetwork>,
        queues: &mut QueueWorkspace,
        stages: &mut Stages,
    ) -> TransitSummary {
        let graph = &self.world.graph;
        let free_flow_s = &self.cache.free_flow_s;
        let started = Instant::now();
        let step = state.times.update(roads, free_flow_s);
        state.residuals.push(step.residual);
        let mut greens = std::mem::take(&mut queues.period_green);
        retime_for_simulated_flow(
            graph,
            queues.topology(),
            roads,
            free_flow_s,
            self.vehicles_per_agent(),
            step.weight,
            &mut greens,
        );
        queues.period_green = greens;
        state.router = CarRouter::new(graph, self.cache, &state.times.routing);
        let driven: Vec<(CarRequest, &CarRoute)> = state
            .plans
            .iter()
            .enumerate()
            .filter_map(|(i, plan)| {
                let request = car_request(self.schedule, &state.departures, i);
                Some((request, plan.car_route()?))
            })
            .collect();
        state
            .gaps
            .push(relative_gap(&state.router, &state.times, &driven));
        stages.routes += started.elapsed().as_secs_f64();

        let started = Instant::now();
        let ridership = match (network, self.transit, &mut state.crowding) {
            (Some(network), Some(net), Some(crowding)) => {
                let loads = TransitLoads::new(network, self.boardings(day));
                crowding.update(&loads, step.weight);
                loads.summary(net)
            }
            _ => TransitSummary::default(),
        };
        stages.transit += started.elapsed().as_secs_f64();
        ridership
    }

    fn boardings(&self, day: &[DayLeg]) -> Vec<Ride> {
        day.par_iter()
            .filter(|leg| leg.departure_s < SECONDS_PER_DAY)
            .filter_map(|leg| Some((leg.plan.ride()?, leg.departure_s)))
            .flat_map_iter(|(journey, departure_s)| {
                let passengers = self.scale as f32;
                journey
                    .legs()
                    .iter()
                    .map(move |l| ride(l, departure_s, passengers, TimetableLoads::PerRun))
            })
            .collect()
    }

    fn output(&self, state: State, day: SimulatedDay) -> SimOutput {
        let scale = self.scale as u32;
        let (mut metrics, mut xray) = evaluate_day(self.schedule, &day.legs, day.ridership, scale);
        metrics.point_queues = self.config.point_queues;
        metrics.gridlock_releases = day.roads.gridlock_releases;
        metrics.total_vkt_km =
            day.roads.total_vkt_m / 1000.0 * scale as f64 / DEFAULT_CAR_OCCUPANCY as f64;
        metrics.relative_gap = state.gaps.last().copied().unwrap_or(0.0);
        metrics.iteration_gaps = state.gaps;
        metrics.iteration_deltas = state.residuals;
        metrics.shifted_departures = state.departures.shifted_legs() as u32 * scale;
        xray.car_trip_indices = day.batch.cars.trip_indices;
        xray.car_path_ranges = day.batch.cars.path_ranges;
        xray.car_path_edges = day.batch.cars.path_edges;
        let mut sampled = day.roads.sampled_trajectories;
        sampled.extend(active_trajectories(
            self.schedule,
            &day.legs,
            self.cache,
            self.visual,
        ));
        SimOutput {
            config: self.config.clone(),
            metrics,
            period_road_tt: state.times.link,
            edge_congestion_x1000: state.delay_x1000,
            sampled_trajectories: sampled,
            transit_trajectories: day
                .network
                .map(|network| transit_trajectories(self.world, &network))
                .unwrap_or_default(),
            xray,
            timings: Vec::new(),
        }
    }
}
