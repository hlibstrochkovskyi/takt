//! Search for good networks by an adaptive large neighbourhood search (Ropke & Pisinger 2006).
//!
//! Several searches with different goals run in turns and share everything they evaluate, so
//! that the result covers cheap as well as ambitious networks. The search uses a small sample of
//! travellers. The best networks are evaluated again with a large one.

use crate::config::{
    ObjectiveWeights, OptError, OptProgressSink, OptimizationResult, OptimizerConfig,
    OptimizerProgress, PreviewLine,
};
use crate::corridors::corridors_for_unmet_trips;
use crate::design::{Candidate, DesignSpace, Genome};
use crate::finalists::select_finalists;
use crate::headways::tune_headways;
use crate::moves::MOVES;
use crate::pareto::select_alternatives;
use crate::policy::MlpPolicy;
use crate::rl_env::TransitDesignEnv;
use crate::score::THRIFTY;
use crate::seeds::{combine_lines, starting_genomes};
use core_types::CityWorld;
use demand_gen::{DemandModel, SplitMix64};
use rayon::prelude::*;
use sim_engine::{SampleSize, SimConfig};
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;
use transit_model::TransitNetwork;

/// Networks evaluated in parallel per iteration, all derived from the same one.
const BATCH: usize = 4;
/// Iterations after which corridors are added for trips that no line serves well.
const NEW_CORRIDORS_AT: [f64; 2] = [0.25, 0.55];
/// Share of the iterations after which every search returns to its best network.
const RESTART_AT: f64 = 0.7;

/// The city, its travellers and the present network.
pub struct Problem<'a> {
    pub world: &'a CityWorld,
    pub demand: &'a DemandModel,
    /// Locked and existing lines are kept, the others replaced.
    pub network: &'a TransitNetwork,
    pub sim_config: &'a SimConfig,
    /// `[period][edge]` from a simulation without transit. Estimated if missing.
    pub road_times: Option<&'a [Vec<f32>]>,
}

/// Proposes networks. A policy adds the networks it designs to the start of the search.
pub fn optimize_transit_network(
    problem: &Problem,
    config: &OptimizerConfig,
    policy: Option<&MlpPolicy>,
    cancel: Option<&AtomicBool>,
    progress: Option<OptProgressSink>,
) -> Result<OptimizationResult, OptError> {
    let started = Instant::now();
    if let Some(policy) = policy {
        policy.validate()?;
    }
    let monitor = Monitor {
        cancel,
        progress,
        iterations: config.max_iterations,
        alternatives: config.pareto_count,
    };
    monitor.report(0, 0.0, "Measuring travel demand", None)?;
    let Problem {
        world,
        demand,
        network,
        sim_config,
        road_times,
    } = *problem;
    let space = DesignSpace::prepare(
        world, demand, network, sim_config, road_times, config, cancel,
    )?;
    let evaluator = space.evaluator.clone();

    let mut search = Search::new(world, demand, space, monitor);
    search.start(policy)?;
    search.improve()?;
    let finalists = search.evaluate_finalists()?;
    let feasible = finalists.iter().filter(|c| c.is_valid()).count() as u32;
    if feasible == 0 {
        return Err(no_feasible_solution(&finalists));
    }
    Ok(OptimizationResult {
        evaluated_candidates: search.evaluated,
        feasible_candidates: feasible,
        duration_ms: started.elapsed().as_secs_f64() * 1000.0,
        baseline_avg_time_min: evaluator.baseline().avg_travel_time_min,
        baseline_car_vkt_km: evaluator.baseline().car_vkt_km,
        alternatives: select_alternatives(finalists, &config.weights, config.pareto_count),
    })
}

fn no_feasible_solution(finalists: &[Candidate]) -> OptError {
    let lowest =
        |value: fn(&Candidate) -> f64| finalists.iter().map(value).fold(f64::INFINITY, f64::min);
    OptError::NoFeasibleSolution(format!(
        "the cheapest network needs an investment of ${:.1}M and ${:.1}M per year after fares, \
         and at least {:.0} rules are broken",
        lowest(|c| c.economics.capex_total_m),
        lowest(|c| c.economics.net_annual_subsidy_m.max(0.0)),
        lowest(|c| f64::from(c.validation.error_count)),
    ))
}

/// Progress reports and cancellation.
struct Monitor<'a> {
    cancel: Option<&'a AtomicBool>,
    progress: Option<OptProgressSink>,
    iterations: u32,
    alternatives: usize,
}

impl Monitor<'_> {
    fn check(&self) -> Result<(), OptError> {
        match self.cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            true => Err(OptError::Cancelled),
            false => Ok(()),
        }
    }

    fn report(
        &self,
        iteration: u32,
        fraction: f32,
        message: &str,
        search: Option<&Search>,
    ) -> Result<(), OptError> {
        self.check()?;
        let Some(progress) = &self.progress else {
            return Ok(());
        };
        let best = search
            .and_then(|s| s.tracks.first())
            .map(|track| track.best);
        let best = best.zip(search).map(|(i, s)| (&s.pool[i], s));
        progress(OptimizerProgress {
            iteration,
            total_iterations: self.iterations,
            evaluated_candidates: search.map_or(0, |s| s.evaluated),
            pareto_size: search.map_or(0, |s| {
                s.pool
                    .iter()
                    .filter(|c| c.is_valid())
                    .take(self.alternatives)
                    .count()
            }),
            best_score: best.map_or(0.0, |(c, s)| c.score(&s.space.config.weights)),
            fraction,
            message: message.to_string(),
            preview_lines: best.map(|(c, _)| preview(&c.network)),
        });
        Ok(())
    }
}

fn preview(network: &TransitNetwork) -> Vec<PreviewLine> {
    let lines = network.lines.iter();
    lines
        .map(|line| {
            let stops = line
                .forward_stops
                .iter()
                .filter_map(|s| network.stops.get(s.as_usize()));
            PreviewLine {
                name: line.name.clone(),
                mode: line.mode,
                color: line.color,
                path_xy: stops.map(|stop| [stop.xy.x, stop.xy.y]).collect(),
            }
        })
        .collect()
}

/// One of the searches, with indices into the pool.
struct Track {
    goal: ObjectiveWeights,
    current: usize,
    best: usize,
    /// Typical difference in score between networks, the unit of the temperature.
    spread: f64,
}

struct Search<'a> {
    world: &'a CityWorld,
    demand: &'a DemandModel,
    space: DesignSpace,
    monitor: Monitor<'a>,
    rng: SplitMix64,
    pool: Vec<Candidate>,
    seen: HashSet<Genome>,
    tracks: Vec<Track>,
    evaluated: u32,
}

impl<'a> Search<'a> {
    fn new(
        world: &'a CityWorld,
        demand: &'a DemandModel,
        space: DesignSpace,
        monitor: Monitor<'a>,
    ) -> Self {
        Self {
            rng: SplitMix64::new(space.config.seed),
            world,
            demand,
            space,
            monitor,
            pool: Vec::new(),
            seen: HashSet::new(),
            tracks: Vec::new(),
            evaluated: 0,
        }
    }

    /// What the user asked for, then the balance of benefits and costs, ridership and low cost.
    fn goals(&self) -> [ObjectiveWeights; 4] {
        let goal = |travel_time, transit_share, npv_cost| ObjectiveWeights {
            travel_time,
            transit_share,
            npv_cost,
            equity_p90: 0.0,
            co2_reduction: 0.0,
        };
        let user = self.space.config.weights;
        [user, goal(1.0, 0.0, 1.0), goal(1.0, 1.0, 0.2), THRIFTY]
    }

    /// Evaluates genomes that are new and returns their indices in the pool.
    fn evaluate(&mut self, genomes: Vec<Genome>) -> Result<Vec<usize>, OptError> {
        let new: Vec<Genome> = genomes
            .into_iter()
            .filter(|genome| self.seen.insert(genome.clone()))
            .collect();
        let (space, world, monitor) = (&self.space, self.world, &self.monitor);
        let results: Vec<Option<Candidate>> = new
            .into_par_iter()
            .map(|genome| {
                monitor.check().ok()?;
                space.evaluate(world, genome, SampleSize::Search)
            })
            .collect();
        self.monitor.check()?;
        let first = self.pool.len();
        self.pool.extend(results.into_iter().flatten());
        self.evaluated += (self.pool.len() - first) as u32;
        Ok((first..self.pool.len()).collect())
    }

    fn start(&mut self, policy: Option<&MlpPolicy>) -> Result<(), OptError> {
        const ROLLOUTS: usize = 4;
        self.monitor
            .report(0, 0.05, "Evaluating typical networks", None)?;
        let mut genomes = starting_genomes(&self.space);
        if let Some(policy) = policy {
            const MAX_STEPS: u32 = 16;
            let mut env = TransitDesignEnv::for_space(self.world, &self.space, MAX_STEPS)?;
            let seed = self.space.config.seed;
            genomes.extend(policy.design_networks(
                &mut env,
                ROLLOUTS,
                seed,
                self.monitor.cancel,
            )?);
        }
        self.evaluate(genomes)?;
        if self.pool.is_empty() {
            return Err(OptError::InvalidConfig(
                "the present network cannot be evaluated".into(),
            ));
        }
        self.combine_best_lines()?;
        self.tracks = self
            .goals()
            .into_iter()
            .map(|goal| {
                let mut scores: Vec<f64> = self
                    .pool
                    .iter()
                    .filter(|c| c.is_valid())
                    .map(|c| c.score(&goal))
                    .collect();
                scores.sort_by(f64::total_cmp);
                let quartile = |k: usize| scores.get(k * scores.len() / 4).copied().unwrap_or(0.0);
                let best = self.best_for(&goal);
                Track {
                    goal,
                    current: best,
                    best,
                    spread: (quartile(3) - quartile(1)).max(0.1),
                }
            })
            .collect();
        Ok(())
    }

    /// Tries networks of the lines that are better than nothing on their own, for every goal.
    fn combine_best_lines(&mut self) -> Result<(), OptError> {
        let mut genomes = Vec::new();
        for goal in self.goals() {
            let nothing = self.pool.iter().find(|c| c.genome.is_empty());
            let nothing = nothing.map_or(0.0, |c| c.score(&goal));
            let useful = |c: &Candidate| {
                let line = (c.genome.len() == 1).then(|| c.genome[0].clone())?;
                let gain = c.score(&goal) - nothing;
                (gain > 0.0).then_some((gain, line))
            };
            genomes.extend(combine_lines(
                &self.space,
                self.pool.iter().filter_map(useful).collect(),
            ));
        }
        self.evaluate(genomes).map(drop)
    }

    fn best_for(&self, goal: &ObjectiveWeights) -> usize {
        let score = |i: &usize| self.pool[*i].score(goal);
        (0..self.pool.len())
            .max_by(|a, b| score(a).total_cmp(&score(b)))
            .unwrap_or(0)
    }

    fn improve(&mut self) -> Result<(), OptError> {
        let iterations = self.monitor.iterations;
        if self.space.config.max_new_lines == 0 {
            return Ok(());
        }
        let mut usefulness = [1.0; MOVES.len()];
        let at = |share: f64| (share * iterations as f64) as u32;
        for iteration in 0..iterations {
            if iteration > 0 && NEW_CORRIDORS_AT.map(at).contains(&iteration) {
                self.add_corridors();
            }
            if iteration == at(RESTART_AT) {
                self.tracks
                    .iter_mut()
                    .for_each(|track| track.current = track.best);
            }
            let left = 1.0 - iteration as f64 / iterations as f64;
            self.step(
                iteration as usize % self.tracks.len(),
                left,
                &mut usefulness,
            )?;
            let fraction = 0.15 + 0.70 * (iteration + 1) as f32 / iterations as f32;
            let message = format!("Searching · {} networks tested", self.evaluated);
            self.monitor
                .report(iteration + 1, fraction, &message, Some(self))?;
        }
        Ok(())
    }

    /// Tries a batch of moves on the current network of a track. `left` falls from 1 to 0.
    fn step(
        &mut self,
        track: usize,
        left: f64,
        usefulness: &mut [f64; MOVES.len()],
    ) -> Result<(), OptError> {
        /// Temperature at the start relative to the spread of the scores.
        const HEAT: f64 = 0.15;
        const ATTEMPTS: usize = 6 * BATCH;
        let parent = self.tracks[track].current;
        let mut proposals: Vec<(usize, Genome)> = Vec::new();
        for _ in 0..ATTEMPTS {
            if proposals.len() == BATCH {
                break;
            }
            let chosen = draw(usefulness, &mut self.rng);
            let genome = MOVES[chosen].apply(&self.pool[parent], &self.space, &mut self.rng);
            let Some(genome) = genome else {
                continue;
            };
            let known = proposals.iter().any(|(_, g)| *g == genome) || self.seen.contains(&genome);
            if !known {
                proposals.push((chosen, genome));
            }
        }
        let moves: Vec<(usize, Genome)> = proposals.clone();
        let found = self.evaluate(proposals.into_iter().map(|p| p.1).collect())?;

        let goal = self.tracks[track].goal;
        let parent_score = self.pool[parent].score(&goal);
        let temperature = HEAT * self.tracks[track].spread * left.max(0.02);
        let mut accepted: Option<usize> = None;
        for i in found {
            let mut record = false;
            for t in 0..self.tracks.len() {
                let goal = self.tracks[t].goal;
                if self.pool[i].score(&goal) > self.pool[self.tracks[t].best].score(&goal) {
                    self.tracks[t].best = i;
                    record = true;
                }
            }
            let score = self.pool[i].score(&goal);
            let accept = ((score - parent_score) / temperature).exp() > self.rng.next_f64();
            if accept && accepted.is_none_or(|a| score > self.pool[a].score(&goal)) {
                accepted = Some(i);
            }
            let reward = match (record, accept) {
                (true, _) => 4.0,
                (false, true) => 1.0,
                (false, false) => 0.2,
            };
            if let Some((chosen, _)) = moves.iter().find(|(_, g)| *g == self.pool[i].genome) {
                usefulness[*chosen] = 0.85 * usefulness[*chosen] + 0.15 * reward;
            }
        }
        if let Some(i) = accepted {
            self.tracks[track].current = i;
        }
        Ok(())
    }

    /// Adds corridors for the trips that the best networks leave to the car, and shorter versions
    /// of lines that run almost empty at their ends.
    fn add_corridors(&mut self) {
        const PER_NETWORK: usize = 6;
        let mut found = Vec::new();
        let mut best: Vec<usize> = self.tracks.iter().map(|track| track.best).collect();
        best.sort_unstable();
        best.dedup();
        for i in best {
            let candidate = &self.pool[i];
            let known: Vec<_> = self.space.corridors.iter().chain(&found).cloned().collect();
            found.extend(corridors_for_unmet_trips(
                self.world,
                self.demand,
                &known,
                &self.space.hubs,
                &candidate.unmet_pairs,
                PER_NETWORK,
            ));
            for (line, spec) in (self.space.first_new_line()..).zip(&candidate.genome) {
                let Some(riders) = candidate.metrics.line_seg_peak_pax.get(line) else {
                    continue;
                };
                let corridor = &self.space.corridors[spec.corridor];
                found.extend(self.space.routes.busy_part(
                    self.world,
                    corridor,
                    spec.corridor,
                    spec.mode,
                    riders,
                ));
            }
        }
        self.space.add_corridors(self.world, self.demand, found);
    }

    /// Evaluates the finalists with the large sample, as they are and with the headways that suit
    /// their ridership best.
    fn evaluate_finalists(&mut self) -> Result<Vec<Candidate>, OptError> {
        let iterations = self.monitor.iterations;
        let message = "Evaluating the best networks with more travellers";
        self.monitor.report(iterations, 0.87, message, Some(self))?;
        let indices = select_finalists(&self.pool, &self.goals(), &self.space.config.econ);
        let (space, world, monitor) = (&self.space, self.world, &self.monitor);
        let finalists: Vec<Vec<Candidate>> = indices
            .par_iter()
            .map(|&i| {
                if monitor.check().is_err() {
                    return Vec::new();
                }
                let genome = self.pool[i].genome.clone();
                let Some(candidate) = space.evaluate(world, genome, SampleSize::Full) else {
                    return Vec::new();
                };
                let tuned = tune_headways(&candidate, space);
                let tuned = (tuned != candidate.genome)
                    .then(|| space.evaluate(world, tuned, SampleSize::Full))
                    .flatten();
                tuned.into_iter().chain([candidate]).collect()
            })
            .collect();
        monitor.check()?;
        let finalists: Vec<Candidate> = finalists.into_iter().flatten().collect();
        self.evaluated += (finalists.len() - indices.len()) as u32;
        Ok(finalists)
    }
}

/// Index drawn with a probability proportional to its weight.
fn draw(weights: &[f64], rng: &mut SplitMix64) -> usize {
    let mut left = rng.next_f64() * weights.iter().sum::<f64>();
    for (i, weight) in weights.iter().enumerate() {
        left -= weight;
        if left <= 0.0 {
            return i;
        }
    }
    weights.len() - 1
}
