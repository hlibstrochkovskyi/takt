//! Proposed networks: what they consist of, how they are built and what they are worth.

use crate::config::{ObjectiveWeights, OptError, OptimizerConfig};
use crate::corridors::{
    demand_depot_sites, discover_corridors, pick_depot_site_near, CandidateCorridor,
    CorridorRoutes, DepotSite,
};
use crate::score::Gains;
use core_types::{CityWorld, DepotId, MetersXY};
use demand_gen::DemandModel;
use econ_model::{evaluate_economics, EconomicsSummary};
use sim_engine::{FastEvalContext, FastEvalMetrics, SimConfig};
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use transit_model::{
    validate_transit_network, LockState, ServiceProfile, TransitMode, TransitNetwork,
    ValidationReport,
};

pub(crate) const MAX_PEAK_HEADWAY_S: u32 = 1200;
/// Headway off the peak relative to the peak.
pub(crate) const OFF_PEAK_HEADWAY: f32 = 1.5;
const NIGHT_HEADWAY_S: u32 = 1800;

/// One new line.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct LineSpec {
    pub corridor: usize,
    pub mode: TransitMode,
    /// Tram tracks separate from the cars. Rapid buses always have their own lane.
    pub own_lane: bool,
    pub signal_priority: bool,
    pub peak_headway_s: u32,
}

/// The new lines of a network. The order matters: a metro avoids the tunnels built before it.
pub(crate) type Genome = Vec<LineSpec>;

impl LineSpec {
    pub fn new(corridor: usize, mode: TransitMode) -> Self {
        let on_main_streets = matches!(mode, TransitMode::Brt | TransitMode::Tram);
        Self {
            corridor,
            mode,
            own_lane: on_main_streets,
            signal_priority: on_main_streets,
            peak_headway_s: match mode {
                TransitMode::Bus => 450,
                TransitMode::Brt | TransitMode::Tram => 360,
                TransitMode::Metro => 300,
            },
        }
    }

    fn service(&self) -> ServiceProfile {
        let peak = self
            .peak_headway_s
            .clamp(self.mode.spec().min_headway_s, MAX_PEAK_HEADWAY_S);
        ServiceProfile {
            peak_headway_s: peak,
            offpeak_headway_s: (peak as f32 * OFF_PEAK_HEADWAY).round() as u32,
            night_headway_s: (self.mode != TransitMode::Metro).then_some(NIGHT_HEADWAY_S),
        }
    }
}

/// Size of the sample of travellers in an evaluation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Precision {
    Search,
    Full,
}

/// An evaluated network.
#[derive(Clone)]
pub(crate) struct Candidate {
    pub genome: Genome,
    pub network: TransitNetwork,
    pub metrics: FastEvalMetrics,
    pub economics: EconomicsSummary,
    pub validation: ValidationReport,
    pub gains: Gains,
    /// Remaining car traffic per zone, only known from the search.
    pub unmet: Vec<f32>,
}

impl Candidate {
    /// Can be built and paid for.
    pub fn is_valid(&self) -> bool {
        self.validation.error_count == 0 && self.economics.within_budget
    }

    pub fn score(&self, weights: &ObjectiveWeights) -> f64 {
        self.gains.score(weights) - crate::score::penalty(&self.validation, &self.economics)
    }

    /// Daily boardings of a new line.
    pub fn riders(&self, space: &DesignSpace, line: usize) -> u32 {
        let ridership = self
            .metrics
            .line_ridership
            .get(space.first_new_line() + line);
        ridership.map_or(0, |l| l.daily_boardings)
    }

    /// Passengers in the busiest hour of a new line relative to its capacity.
    pub fn peak_load(&self, space: &DesignSpace, line: usize) -> f32 {
        let ridership = self
            .metrics
            .line_ridership
            .get(space.first_new_line() + line);
        ridership.map_or(0.0, |l| l.peak_load_factor)
    }

    /// Operation of a new line and a twentieth of its investment.
    pub fn annual_cost_m(&self, space: &DesignSpace, line: usize) -> f64 {
        let costs = self.economics.lines.get(space.first_new_line() + line);
        costs
            .map_or(1.0, |l| l.annual_opex_m + 0.05 * l.total_capex_m)
            .max(0.01)
    }
}

/// Everything needed to build and evaluate networks for a city.
#[derive(Clone)]
pub(crate) struct DesignSpace {
    pub evaluator: Arc<FastEvalContext>,
    /// Lines, stops and depots that every proposal contains.
    pub retained: TransitNetwork,
    pub corridors: Vec<CandidateCorridor>,
    pub hubs: Vec<MetersXY>,
    pub routes: CorridorRoutes,
    pub config: OptimizerConfig,
    /// Trips from and to each zone.
    pub zone_trips: Vec<f32>,
    depot_sites: Vec<DepotSite>,
}

impl DesignSpace {
    /// `road_times` are those of a simulation without transit. They are estimated if missing.
    pub fn prepare(
        world: &CityWorld,
        demand: &DemandModel,
        network: &TransitNetwork,
        sim_config: &SimConfig,
        road_times: Option<&[Vec<f32>]>,
        config: &OptimizerConfig,
        cancel: Option<&AtomicBool>,
    ) -> Result<Self, OptError> {
        if config.allowed_modes.is_empty() {
            return Err(OptError::InvalidConfig(
                "no mode of transport is allowed".into(),
            ));
        }
        network
            .check_consistency(world)
            .map_err(|e| OptError::InvalidConfig(format!("inconsistent network: {e}")))?;
        let mut config = config.clone();
        config.allowed_modes.sort();
        config.allowed_modes.dedup();

        let fare = match config.econ.include_farebox_revenue {
            true => config.econ.fare_per_boarding_usd,
            false => 0.0,
        };
        let evaluator = FastEvalContext::build_with_options(
            world,
            demand,
            sim_config.clone(),
            road_times,
            fare,
            cancel,
        )
        .ok_or(OptError::Cancelled)?;
        let desires = evaluator.car_desire_flows();
        let count = (config.max_new_lines * 3).clamp(64, 128);
        let (corridors, hubs) = discover_corridors(world, demand, Some(&desires), count);
        if corridors.is_empty() {
            return Err(OptError::NoCorridors);
        }
        Ok(Self {
            routes: CorridorRoutes::build(world, demand, &corridors, &config.allowed_modes),
            evaluator: Arc::new(evaluator),
            retained: retained_network(network),
            corridors,
            hubs,
            config,
            depot_sites: demand_depot_sites(world, demand),
            zone_trips: {
                let zones = demand.patterns.zones.iter();
                zones
                    .map(|z| (z.daily_departures + z.daily_arrivals) as f32)
                    .collect()
            },
        })
    }

    /// Index of the first new line in the networks built here.
    pub fn first_new_line(&self) -> usize {
        self.retained.lines.len()
    }

    pub fn allows(&self, mode: TransitMode) -> bool {
        self.config.allowed_modes.contains(&mode)
    }

    /// The preferred mode if the corridor has room for it, else the closest cheaper one, else the
    /// closest more expensive one.
    pub fn mode_for(&self, corridor: usize, preferred: TransitMode) -> Option<TransitMode> {
        let available = |mode: &&TransitMode| self.routes.supports(corridor, **mode);
        let modes = &self.config.allowed_modes;
        let cheaper = modes
            .iter()
            .rev()
            .filter(|&&mode| mode <= preferred)
            .find(available);
        cheaper.or_else(|| modes.iter().find(available)).copied()
    }

    /// Largest part of a line that would duplicate one of `lines`.
    pub fn overlap(&self, lines: &[LineSpec], corridor: usize, mode: TransitMode) -> f32 {
        let shared = |line: &LineSpec| {
            self.routes
                .overlap((line.corridor, line.mode), (corridor, mode))
        };
        lines.iter().map(shared).fold(0.0, f32::max)
    }

    /// Adds the lines to the retained network, `None` if one of them cannot be built.
    pub fn build(&self, world: &CityWorld, genome: &[LineSpec]) -> Option<TransitNetwork> {
        let mut net = self.retained.clone();
        for spec in genome {
            let route = self.routes.get(spec.corridor, spec.mode)?;
            let prefix = match spec.mode {
                TransitMode::Metro => "M",
                TransitMode::Tram => "T",
                TransitMode::Brt => "BRT",
                TransitMode::Bus => "B",
            };
            let number = 1 + net
                .lines
                .iter()
                .filter(|line| line.mode == spec.mode)
                .count();
            let own_lane = match spec.mode {
                TransitMode::Brt => true,
                TransitMode::Tram => spec.own_lane,
                TransitMode::Bus | TransitMode::Metro => false,
            };
            let priority =
                spec.signal_priority && matches!(spec.mode, TransitMode::Brt | TransitMode::Tram);
            net.add_precomputed_line(
                world,
                format!("{prefix}{number}"),
                route,
                own_lane,
                priority,
                LockState::Proposed,
                None,
                None,
            )?;
            net.lines.last_mut()?.service = spec.service();
        }
        self.plan_cycles(world, &mut net);
        self.assign_depots(world, &mut net);
        self.connect_stops(&mut net);
        Some(net)
    }

    /// Routes further corridors for the search, which then come after the existing ones.
    pub fn add_corridors(
        &mut self,
        world: &CityWorld,
        demand: &DemandModel,
        corridors: Vec<CandidateCorridor>,
    ) {
        self.routes.extend(world, demand, &corridors);
        self.corridors.extend(corridors);
    }

    /// Computes the round trip times in the peak with the lanes that the network takes from cars.
    pub fn plan_cycles(&self, world: &CityWorld, net: &mut TransitNetwork) {
        let road_times = self.evaluator.period_tt_for_network(world, net);
        for line in &mut net.lines {
            line.planning_cycle_s = Some(line.peak_cycle_s(world, &net.stops, &road_times));
        }
    }

    /// Stables the new lines in existing depots with free space, else in one new depot per mode.
    fn assign_depots(&self, world: &CityWorld, net: &mut TransitNetwork) {
        /// Space for later growth in a new depot.
        const RESERVE: f32 = 1.15;
        const MIN_CAPACITY: u32 = 10;
        let fleets: Vec<u32> = net
            .lines
            .iter()
            .map(|line| {
                let round_trip_s = line.planning_round_trip_s(world, &net.stops);
                line.fleet_requirement_from_round_trip(round_trip_s).1
            })
            .collect();
        let mut free: HashMap<DepotId, u32> = net
            .depots
            .iter()
            .map(|d| (d.id, d.capacity_vehicles))
            .collect();
        for (line, &fleet) in net.lines.iter().zip(&fleets).take(self.first_new_line()) {
            if let Some(space) = line.depot_id.and_then(|id| free.get_mut(&id)) {
                *space = space.saturating_sub(fleet);
            }
        }
        let mut homeless: BTreeMap<TransitMode, Vec<usize>> = BTreeMap::new();
        for i in self.first_new_line()..net.lines.len() {
            let line = &mut net.lines[i];
            let depot = net
                .depots
                .iter()
                .find(|d| d.mode == line.mode && free[&d.id] >= fleets[i]);
            line.depot_id = depot.map(|d| d.id);
            match line.depot_id {
                Some(id) => *free.entry(id).or_default() -= fleets[i],
                None => homeless.entry(line.mode).or_default().push(i),
            }
        }
        for (mode, lines) in homeless {
            let fleet: u32 = lines.iter().map(|&i| fleets[i]).sum();
            let capacity = ((fleet as f32 * RESERVE).ceil() as u32).max(MIN_CAPACITY);
            let terminal = net.lines[lines[0]].forward_stops[0];
            let anchor = net.stops[terminal.as_usize()].xy;
            let site = pick_depot_site_near(&self.depot_sites, anchor, mode as usize);
            let name = format!("{mode:?} depot");
            let id = net.add_depot_raw(world, name, mode, site, capacity, false);
            if let Some(depot) = net.depots.last_mut() {
                depot.is_optimizer_generated = true;
            }
            for i in lines {
                net.lines[i].depot_id = Some(id);
            }
        }
    }

    /// Computes the transfers between nearby stops but keeps those drawn by the user.
    fn connect_stops(&self, net: &mut TransitNetwork) {
        net.rebuild_transfers();
        let ends = |t: &transit_model::TransferLink| (t.from_stop, t.to_stop);
        let mut links: BTreeMap<_, _> = net.transfers.drain(..).map(|t| (ends(&t), t)).collect();
        links.extend(self.retained.transfers.iter().map(|t| (ends(t), t.clone())));
        net.transfers = links.into_values().collect();
    }

    /// Builds and evaluates a network, `None` if one of its lines cannot be built.
    pub fn evaluate(
        &self,
        world: &CityWorld,
        genome: Genome,
        precision: Precision,
    ) -> Option<Candidate> {
        let network = self.build(world, &genome)?;
        Some(self.assess(world, genome, network, precision))
    }

    pub fn assess(
        &self,
        world: &CityWorld,
        genome: Genome,
        network: TransitNetwork,
        precision: Precision,
    ) -> Candidate {
        let ((metrics, unmet), baseline) = match precision {
            Precision::Search => (
                self.evaluator.evaluate_with_unmet(world, &network),
                self.evaluator.surrogate_baseline(),
            ),
            Precision::Full => (
                (self.evaluator.evaluate(world, &network), Vec::new()),
                self.evaluator.baseline(),
            ),
        };
        let economics = evaluate_economics(
            world,
            &network,
            &self.config.econ,
            metrics.served_transit_riders,
            metrics.car_vkt_saved_km,
        );
        Candidate {
            validation: validate_transit_network(world, &network),
            gains: Gains::of(&metrics, &economics, baseline, self.usd_per_min()),
            genome,
            network,
            metrics,
            economics,
            unmet,
        }
    }

    pub fn usd_per_min(&self) -> f64 {
        self.evaluator.sim_config.value_of_time_usd_per_hr as f64 / 60.0
    }
}

/// The part of the network that proposals must keep: locked and existing lines with their depots,
/// and depots that somebody placed by hand.
pub(crate) fn retained_network(network: &TransitNetwork) -> TransitNetwork {
    let mut retained = network.clone();
    retained.lines.retain(|line| {
        line.lock_state.is_locked() || line.lock_state == LockState::ExistingEditable
    });
    let lines = &retained.lines;
    retained.depots.retain(|depot| {
        depot.is_existing
            || !depot.is_optimizer_generated
            || lines.iter().any(|line| line.depot_id == Some(depot.id))
    });
    for depot in &mut retained.depots {
        depot.is_existing |= lines
            .iter()
            .any(|line| line.depot_id == Some(depot.id) && line.lock_state.is_existing());
    }
    retained
}
