//! Network design as a sequential decision problem for reinforcement learning. It builds and
//! scores networks exactly like the search, so what a policy learns applies there.

use crate::config::{OptError, OptimizerConfig};
use crate::corridors::CorridorRole;
use crate::design::{Candidate, DesignSpace, Genome, LineSpec, MAX_PEAK_HEADWAY_S};
use core_types::CityWorld;
use demand_gen::DemandModel;
use econ_model::EconomicsSummary;
use serde::{Deserialize, Serialize};
use sim_engine::{FastEvalMetrics, SampleSize, SimConfig};
use std::borrow::Cow;
use transit_model::TransitMode::{self, Brt, Bus, Metro, Tram};
use transit_model::{TransitNetwork, ValidationReport};

/// The most important corridors, the only ones that observations and actions refer to.
pub const RL_TOP_CORRIDORS: usize = 6;
const CITY_FEATURES: usize = 12;
const CORRIDOR_FEATURES: usize = 6;
/// Values of an observation: the city as a whole, then each corridor.
pub const RL_OBS_DIM: usize = CITY_FEATURES + RL_TOP_CORRIDORS * CORRIDOR_FEATURES;

const MODES: [TransitMode; 4] = [Bus, Brt, Tram, Metro];

/// Action 0 ends the episode. The following ones build or convert a line, four per corridor in
/// the order of `MODES`. The last four change the present network.
const FINISH: usize = 0;
const FIRST_EDIT: usize = 1 + RL_TOP_CORRIDORS * MODES.len();
/// Run the most crowded line more often.
const MORE_SERVICE: usize = FIRST_EDIT;
/// Run the emptiest line less often.
const LESS_SERVICE: usize = FIRST_EDIT + 1;
/// Separate the tracks of the busiest tram from the cars or give them back.
const TOGGLE_LANE: usize = FIRST_EDIT + 2;
/// Remove the line with the fewest passengers for its cost.
const REMOVE: usize = FIRST_EDIT + 3;
pub const RL_ACTION_DIM: usize = FIRST_EDIT + 4;

const HEADWAY_STEP_S: u32 = 60;
const INVALID_ACTION_REWARD: f64 = -0.5;
/// Largest distance of a score from that of the empty network. Networks that break a rule would
/// otherwise outweigh everything else that a policy learns.
const MAX_GAIN: f64 = 10.0;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RlResetResponse {
    pub obs: Vec<f32>,
    pub action_mask: Vec<bool>,
    pub obs_dim: usize,
    pub action_dim: usize,
    pub baseline_score: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RlStepResponse {
    pub obs: Vec<f32>,
    pub action_mask: Vec<bool>,
    pub reward: f64,
    pub terminated: bool,
    pub truncated: bool,
    pub score: f64,
    pub is_feasible: bool,
    pub within_budget: bool,
    pub step_index: u32,
    pub metrics: FastEvalMetrics,
    pub economics: EconomicsSummary,
    pub validation: ValidationReport,
}

/// Deterministic environment with the interface of Gymnasium.
pub struct TransitDesignEnv<'a> {
    world: Cow<'a, CityWorld>,
    space: Cow<'a, DesignSpace>,
    /// Trips in reach of the first corridors relative to the largest value.
    importance: Vec<f32>,
    /// Network without new lines.
    empty: Candidate,
    present: Candidate,
    max_steps: u32,
    /// Discount factor of the learning algorithm.
    gamma: f64,
    steps: u32,
    terminated: bool,
    truncated: bool,
}

impl TransitDesignEnv<'static> {
    pub fn new(
        world: CityWorld,
        demand: &DemandModel,
        network: &TransitNetwork,
        sim_config: &SimConfig,
        road_times: Option<&[Vec<f32>]>,
        config: &OptimizerConfig,
        max_steps: u32,
    ) -> Result<Self, OptError> {
        let space = DesignSpace::prepare(
            &world, demand, network, sim_config, road_times, config, None,
        )?;
        Self::build(Cow::Owned(world), Cow::Owned(space), max_steps)
    }
}

impl<'a> TransitDesignEnv<'a> {
    pub(crate) fn for_space(
        world: &'a CityWorld,
        space: &'a DesignSpace,
        max_steps: u32,
    ) -> Result<Self, OptError> {
        Self::build(Cow::Borrowed(world), Cow::Borrowed(space), max_steps)
    }

    fn build(
        world: Cow<'a, CityWorld>,
        space: Cow<'a, DesignSpace>,
        max_steps: u32,
    ) -> Result<Self, OptError> {
        let empty = space
            .evaluate(&world, Genome::new(), SampleSize::Search)
            .ok_or_else(|| OptError::InvalidConfig("the present network is broken".into()))?;
        // Trunks come first in the list of corridors.
        let first = space.corridors.iter().take(RL_TOP_CORRIDORS).enumerate();
        let trips: Vec<f32> = first
            .take_while(|(_, corridor)| corridor.role == CorridorRole::Trunk)
            .map(|(c, _)| space.routes.demand_in_reach(c, &space.zone_trips))
            .collect();
        if trips.is_empty() {
            return Err(OptError::NoCorridors);
        }
        let most = trips.iter().copied().fold(1.0, f32::max);
        Ok(Self {
            world,
            space,
            importance: trips.into_iter().map(|t| t / most).collect(),
            present: empty.clone(),
            empty,
            max_steps: max_steps.clamp(1, 32),
            gamma: 1.0,
            steps: 0,
            terminated: false,
            truncated: false,
        })
    }

    pub fn max_steps(&self) -> u32 {
        self.max_steps
    }

    pub fn set_gamma(&mut self, gamma: f64) {
        if gamma > 0.0 && gamma <= 1.0 {
            self.gamma = gamma;
        }
    }

    pub fn reset(&mut self) -> RlResetResponse {
        self.steps = 0;
        self.terminated = false;
        self.truncated = false;
        self.present = self.empty.clone();
        RlResetResponse {
            obs: self.encode_observation(),
            action_mask: self.action_mask(),
            obs_dim: RL_OBS_DIM,
            action_dim: RL_ACTION_DIM,
            baseline_score: self.score(&self.empty),
        }
    }

    pub fn current_network(&self) -> &TransitNetwork {
        &self.present.network
    }

    pub(crate) fn current_genome(&self) -> &Genome {
        &self.present.genome
    }

    fn score(&self, candidate: &Candidate) -> f64 {
        candidate.score(&self.space.config.weights)
    }

    /// Gain over the empty network. Rewards are its differences, so they add up to the gain of
    /// the final network and no detour pays off (Ng et al. 1999).
    fn potential(&self) -> f64 {
        let gain = self.score(&self.present) - self.score(&self.empty);
        gain.clamp(-MAX_GAIN, MAX_GAIN)
    }

    /// Line of the present network with the largest value among those that pass the filter.
    fn line_with_most(
        &self,
        filter: impl Fn(&LineSpec) -> bool,
        value: impl Fn(usize) -> f64,
    ) -> Option<usize> {
        let lines = self.present.genome.iter().enumerate();
        lines
            .filter(|(_, line)| filter(line))
            .map(|(i, _)| i)
            .max_by(|&a, &b| value(a).total_cmp(&value(b)).then(b.cmp(&a)))
    }

    /// The line that an edit changes, `None` if it does not apply.
    fn target(&self, edit: usize) -> Option<usize> {
        let load = |i: usize| self.present.peak_load(&self.space, i) as f64;
        match edit {
            MORE_SERVICE => {
                let slower = |l: &LineSpec| l.peak_headway_s > l.mode.spec().min_headway_s;
                self.line_with_most(slower, load)
            }
            LESS_SERVICE => {
                self.line_with_most(|l| l.peak_headway_s < MAX_PEAK_HEADWAY_S, |i| -load(i))
            }
            TOGGLE_LANE => self.line_with_most(|l| l.mode == Tram, load),
            REMOVE if self.present.economics.within_budget => self.line_with_most(
                |_| true,
                |i| {
                    let riders = self.present.riders(&self.space, i) as f64;
                    -riders / self.present.annual_cost_m(&self.space, i)
                },
            ),
            REMOVE => self.line_with_most(|_| true, |i| self.present.annual_cost_m(&self.space, i)),
            _ => None,
        }
    }

    /// The network after an action, `None` if the action is not possible.
    fn change(&self, action: usize) -> Option<Genome> {
        let mut genome = self.present.genome.clone();
        if action >= FIRST_EDIT {
            let line = self.target(action)?;
            let spec = &mut genome[line];
            let headway = spec.peak_headway_s;
            match action {
                MORE_SERVICE => {
                    let shortest = spec.mode.spec().min_headway_s;
                    spec.peak_headway_s = headway.saturating_sub(HEADWAY_STEP_S).max(shortest);
                }
                LESS_SERVICE => {
                    spec.peak_headway_s = (headway + HEADWAY_STEP_S).min(MAX_PEAK_HEADWAY_S);
                }
                TOGGLE_LANE => spec.own_lane = !spec.own_lane,
                _ => {
                    genome.remove(line);
                }
            }
            return Some(genome);
        }
        let build = action.checked_sub(1)?;
        let (corridor, mode) = (build / MODES.len(), MODES[build % MODES.len()]);
        let known = corridor < self.importance.len();
        if !known || !self.space.allows(mode) || !self.space.routes.supports(corridor, mode) {
            return None;
        }
        let new = LineSpec::new(corridor, mode);
        match genome.iter().position(|line| line.corridor == corridor) {
            Some(i) if genome[i].mode == mode => return None,
            Some(i) => genome[i] = new,
            None if genome.len() < self.space.config.max_new_lines => genome.push(new),
            None => return None,
        }
        Some(genome)
    }

    /// Actions that are possible. An episode can only end with a network that can be built, or if
    /// nothing else is left.
    pub fn action_mask(&self) -> Vec<bool> {
        if self.terminated || self.truncated {
            return vec![false; RL_ACTION_DIM];
        }
        let mut mask: Vec<bool> = (0..RL_ACTION_DIM)
            .map(|action| self.change(action).is_some())
            .collect();
        mask[FINISH] = self.present.is_valid() || !mask.contains(&true);
        mask
    }

    pub fn encode_observation(&self) -> Vec<f32> {
        let (metrics, economics) = (&self.present.metrics, &self.present.economics);
        let genome = &self.present.genome;
        let usual_min = self.empty.metrics.avg_travel_time_min.max(5.0);
        let share = |pct: f64| (pct as f32 / 100.0).clamp(0.0, 2.0);
        let mut obs = vec![
            (usual_min / 60.0).min(2.0),
            (metrics.avg_travel_time_min / usual_min).min(2.0),
            (metrics.p90_travel_time_min / (2.0 * usual_min)).min(2.0),
            metrics.transit_share_pct / 100.0,
            metrics.car_share_pct / 100.0,
            share(economics.capex_utilization_pct),
            share(economics.opex_utilization_pct),
            metrics.peak_crowding_ratio.min(2.5) / 2.5,
            (economics.annual_co2_saved_tons as f32 / 50_000.0).clamp(-1.0, 2.0),
            (genome.len() as f32 / 12.0).min(1.0),
            self.steps as f32 / self.max_steps as f32,
            if self.present.is_valid() { 1.0 } else { -1.0 },
        ];
        for (c, &importance) in self.importance.iter().enumerate() {
            let corridor = &self.space.corridors[c];
            obs.extend([
                importance,
                (corridor.length_m / 10_000.0).min(2.0),
                (corridor.max_grade_pct / 10.0).min(2.0),
            ]);
            let line = genome.iter().position(|line| line.corridor == c);
            obs.extend(line.map_or([0.0; 3], |i| {
                let mode = match genome[i].mode {
                    Bus => 0.25,
                    Brt => 0.5,
                    Tram if !genome[i].own_lane => 0.65,
                    Tram => 0.8,
                    Metro => 1.0,
                };
                let load = self.present.peak_load(&self.space, i);
                [
                    mode,
                    genome[i].peak_headway_s as f32 / 1200.0,
                    (load / 1.5).min(2.0),
                ]
            }));
        }
        obs.resize(RL_OBS_DIM, 0.0);
        obs
    }

    pub fn step(&mut self, action: usize) -> RlStepResponse {
        if self.terminated || self.truncated {
            return self.respond(0.0);
        }
        let possible = self.action_mask().get(action) == Some(&true);
        let before = self.potential();
        self.steps += 1;
        self.terminated = possible && action == FINISH;
        self.truncated = !self.terminated && self.steps >= self.max_steps;
        if !possible {
            return self.respond(INVALID_ACTION_REWARD);
        }
        if let Some(genome) = self.change(action) {
            // Lines that cannot be built leave the network as it is.
            if let Some(next) = self.space.evaluate(&self.world, genome, SampleSize::Search) {
                self.present = next;
            }
        }
        self.respond(self.gamma * self.potential() - before)
    }

    fn respond(&self, reward: f64) -> RlStepResponse {
        RlStepResponse {
            obs: self.encode_observation(),
            action_mask: self.action_mask(),
            reward,
            terminated: self.terminated,
            truncated: self.truncated,
            score: self.score(&self.present),
            is_feasible: self.present.validation.error_count == 0,
            within_budget: self.present.economics.within_budget,
            step_index: self.steps,
            metrics: self.present.metrics.clone(),
            economics: self.present.economics.clone(),
            validation: self.present.validation.clone(),
        }
    }
}
