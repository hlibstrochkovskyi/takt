use super::car_routing::{CarRequest, CarRoute, CarRouter};
use super::road_queues::QueueRunResult;
use super::tours::Schedule;
use crate::common::{routing_period, volume_delay_s, NUM_ROUTING_PERIODS, PERIOD_HOURS};
use core_types::junction::{
    is_signal_controlled, link_capacity_vph, saturation_vph, JunctionTopology,
};
use core_types::{EdgeId, RoadGraph};
use rayon::prelude::*;

/// Car legs used to measure the relative gap.
const GAP_SAMPLE: usize = 20_000;

/// Road travel times per period and edge that travellers expect, averaged over iterations with
/// self-regulated steps (Liu, He & He 2009).
pub(crate) struct RoadTimes {
    /// Including the wait to enter a full link. Used for car routes.
    pub routing: Vec<Vec<f32>>,
    /// Time on the link only. Used for buses and exported.
    pub link: Vec<Vec<f32>>,
    beta: f32,
    previous_residual: f32,
}

/// Outcome of one averaging step.
pub(crate) struct Step {
    /// Weight of the newest simulation in the averages.
    pub weight: f32,
    /// Difference between simulated and expected link times relative to the expected ones,
    /// weighted by vehicles. Not reduced by the step size, unlike the change of the average.
    pub residual: f32,
}

impl RoadTimes {
    pub fn free_flow(free_flow_s: &[f32]) -> Self {
        let table = vec![free_flow_s.to_vec(); NUM_ROUTING_PERIODS];
        Self {
            routing: table.clone(),
            link: table,
            // The analytical estimate counts as one earlier observation.
            beta: 2.0,
            previous_residual: f32::INFINITY,
        }
    }

    /// Starts from estimated times instead of free flow.
    pub fn assume(&mut self, estimate: Vec<Vec<f32>>) {
        self.link.clone_from(&estimate);
        self.routing = estimate;
    }

    pub fn update(&mut self, result: &QueueRunResult, free_flow_s: &[f32]) -> Step {
        let m = free_flow_s.len();
        let weight = (1.0 / self.beta).clamp(0.12, 1.0);
        let (difference, expected) = self
            .routing
            .par_iter_mut()
            .zip(&mut self.link)
            .enumerate()
            .map(|(p, (routing, link))| {
                let measured_routing = &result.routing_period_accum[p * m..(p + 1) * m];
                let measured_link = &result.period_accum[p * m..(p + 1) * m];
                let (mut difference, mut expected) = (0.0f64, 0.0f64);
                for e in 0..m {
                    let free = free_flow_s[e];
                    let seen = measured_routing[e].mean().map_or(free, |t| t.max(free));
                    let vehicles = measured_routing[e].count as f64;
                    difference += vehicles * (seen - routing[e]).abs() as f64;
                    expected += vehicles * routing[e] as f64;
                    routing[e] += weight * (seen - routing[e]);
                    let seen = measured_link[e].mean().map_or(free, |t| t.max(free));
                    link[e] += weight * (seen - link[e]);
                }
                (difference, expected)
            })
            .reduce(|| (0.0, 0.0), |a, b| (a.0 + b.0, a.1 + b.1));
        let residual = (difference / expected.max(1.0)) as f32;
        self.beta += if residual < self.previous_residual {
            0.3
        } else {
            1.0
        };
        self.previous_residual = residual;
        Step { weight, residual }
    }
}

/// Green split per edge and routing period.
pub(crate) type Greens = Vec<[f32; NUM_ROUTING_PERIODS]>;

pub(crate) fn initial_greens(graph: &RoadGraph) -> Greens {
    let split = |&g: &f32| [g; NUM_ROUTING_PERIODS];
    graph.edge_green_ratio.iter().map(split).collect()
}

/// Moves the green split of every signal towards the critical loads of its two directions, like
/// an operator who retimes fixed-time plans per period. `load(period, edge)` is the demand
/// relative to saturation flow.
fn retime_signals(
    graph: &RoadGraph,
    topology: &JunctionTopology,
    load: impl Fn(usize, usize) -> f32,
    step: f32,
    greens: &mut Greens,
) {
    for v in 0..graph.num_nodes() {
        let signalized = topology
            .incoming(v)
            .any(|e| is_signal_controlled(graph, EdgeId::new(e as u32)));
        if !signalized {
            continue;
        }
        #[allow(
            clippy::needless_range_loop,
            reason = "the period also selects the load"
        )]
        for p in 0..NUM_ROUTING_PERIODS {
            let Some(split) = topology.green_split(v, |e| load(p, e)) else {
                continue;
            };
            for e in topology.incoming(v) {
                let green = &mut greens[e][p];
                *green += step * (split[topology.edge_axis[e] as usize] - *green);
            }
        }
    }
}

/// Retimes signals for the simulated flows. Queued approaches count more than their served
/// flow, because the queue hides demand.
pub(crate) fn retime_for_simulated_flow(
    graph: &RoadGraph,
    topology: &JunctionTopology,
    result: &QueueRunResult,
    free_flow_s: &[f32],
    vehicles_per_agent: f32,
    step: f32,
    greens: &mut Greens,
) {
    /// Limits the weight of queued demand relative to served flow.
    const MAX_QUEUE_FACTOR: f32 = 3.0;
    let m = graph.num_edges();
    let load = |p: usize, e: usize| {
        let seen = &result.period_accum[p * m + e];
        let Some(mean) = seen.mean() else {
            return 0.0;
        };
        let vph = seen.count as f32 * vehicles_per_agent / PERIOD_HOURS[p];
        let queue = (mean / free_flow_s[e].max(0.5)).sqrt();
        vph / saturation_vph(graph, e) * queue.clamp(1.0, MAX_QUEUE_FACTOR)
    };
    retime_signals(graph, topology, load, step, greens);
}

/// Analytical traffic assignment that prepares the first queue simulation: travel times and
/// signals follow from the peak-hour volume on each link.
pub(crate) struct Assignment {
    /// Share of a period's departures that falls into its busiest hour.
    peak_share: [f32; NUM_ROUTING_PERIODS],
    vehicles_per_agent: f32,
}

impl Assignment {
    pub fn new(schedule: &Schedule, vehicles_per_agent: f32) -> Self {
        let mut hourly = [0u32; 24];
        for leg in &schedule.legs {
            hourly[(leg.departure_s / 3600).min(23) as usize] += 1;
        }
        let mut total = [0u32; NUM_ROUTING_PERIODS];
        let mut busiest = [0u32; NUM_ROUTING_PERIODS];
        for (hour, &count) in hourly.iter().enumerate() {
            let p = routing_period(hour as u32 * 3600);
            total[p] += count;
            busiest[p] = busiest[p].max(count);
        }
        Self {
            peak_share: std::array::from_fn(|p| busiest[p] as f32 / total[p].max(1) as f32),
            vehicles_per_agent,
        }
    }

    /// Retimes the signals for the given routes and returns the link times per period.
    pub fn load<'r>(
        &self,
        graph: &RoadGraph,
        topology: &JunctionTopology,
        free_flow_s: &[f32],
        routes: impl Iterator<Item = (u8, &'r CarRoute)>,
        greens: &mut Greens,
    ) -> Vec<Vec<f32>> {
        let m = graph.num_edges();
        let mut peak_vph = vec![vec![0.0f32; m]; NUM_ROUTING_PERIODS];
        for (period, route) in routes {
            let vph = self.vehicles_per_agent * self.peak_share[period as usize];
            let volume = &mut peak_vph[period as usize];
            for e in route.edges.iter() {
                volume[e.as_usize()] += vph;
            }
        }
        let load = |p: usize, e: usize| peak_vph[p][e] / saturation_vph(graph, e).max(1.0);
        retime_signals(graph, topology, load, 1.0, greens);
        peak_vph
            .par_iter()
            .enumerate()
            .map(|(p, volume)| {
                (0..m)
                    .map(|e| {
                        let capacity = link_capacity_vph(graph, e, greens[e][p]).max(1.0);
                        volume_delay_s(free_flow_s[e], volume[e] / capacity)
                    })
                    .collect()
            })
            .collect()
    }
}

/// Extra time drivers spend compared with the fastest route at the current travel times,
/// relative to the latter. Zero in a user equilibrium.
pub(crate) fn relative_gap(
    router: &CarRouter,
    times: &RoadTimes,
    driven: &[(CarRequest, &CarRoute)],
) -> f32 {
    let stride = driven.len().div_ceil(GAP_SAMPLE).max(1);
    let sample = || driven.iter().step_by(stride);
    let fastest = router.times(sample().map(|d| d.0));
    let (mut used, mut best) = (0.0f64, 0.0f64);
    for &(request, route) in sample() {
        if let Some(&time) = fastest.get(request) {
            used += route.time_s(&times.routing[request.0 as usize]) as f64;
            best += time as f64;
        }
    }
    if best > 0.0 {
        ((used - best) / best).max(0.0) as f32
    } else {
        0.0
    }
}
