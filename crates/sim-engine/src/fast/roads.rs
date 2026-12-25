use super::car_choice::{CarRoutes, RouteShares};
use crate::common::{
    dedicated_lane_edges, mixed_traffic_pcu, volume_delay_s, NUM_ROUTING_PERIODS, PERIOD_HOURS,
};
use crate::meso::road_queues::DEFAULT_CAR_OCCUPANCY;
use core_types::junction::{is_signal_controlled, saturation_vph, JunctionTopology};
use core_types::{CityWorld, EdgeId, RoadGraph};
use rayon::prelude::*;
use transit_model::TransitNetwork;

/// Person trips by car, `[period][edge]`.
pub(super) type EdgeVolumes = Vec<Vec<f32>>;
/// Volume in the busiest hour relative to capacity, `[period][edge]`.
pub(super) type EdgeLoads = Vec<Vec<f32>>;
/// Share of its capacity that a link keeps for cars per period.
pub(super) type OpenShares = Vec<[f32; NUM_ROUTING_PERIODS]>;

/// Volume in the busiest hour of a period relative to its mean hour. The agreement with the full
/// simulation hardly changes between 1.0 and 1.3.
const PEAK_HOUR: f32 = 1.25;
/// Route choices per round, and the change of travel times below which they have settled. With a
/// fixed small number of steps, streets that lose a lane end up in an arbitrary state.
const MAX_STEPS: usize = 8;
const SETTLED: f64 = 0.01;

/// Effect of transit that takes road space, `None` if no line uses a street.
pub(super) fn open_shares(world: &CityWorld, net: &TransitNetwork) -> Option<OpenShares> {
    let graph = &world.graph;
    if net.lines.iter().all(|l| l.forward_edges.is_empty()) {
        return None;
    }
    let dedicated = dedicated_lane_edges(graph, net);
    let pcu = mixed_traffic_pcu(graph, net);
    let shares = (0..graph.num_edges())
        .map(|e| {
            let shared = pcu.get(e).copied().unwrap_or_default();
            if !dedicated[e] && shared == [0.0; NUM_ROUTING_PERIODS] {
                return [1.0; NUM_ROUTING_PERIODS];
            }
            let lanes = graph.edge_lanes[e].max(1) as f32;
            let open = (lanes - f32::from(u8::from(dedicated[e]))) / lanes;
            let capacity = graph.edge_outflow_capacity_vps(EdgeId::new(e as u32));
            shared.map(|pcu| (open - pcu / capacity.max(1e-3)).max(0.25 * open))
        })
        .collect();
    Some(shares)
}

/// Streets with their simulated travel times without transit.
pub(super) struct Roads {
    pub baseline_tt: Vec<Vec<f32>>,
    free_flow_s: Vec<f32>,
    /// Vehicles per hour along the link and past its end during a continuous green phase.
    along_vph: Vec<f32>,
    saturation_vph: Vec<f32>,
    usual_green: Vec<f32>,
    topology: JunctionTopology,
    signals: Vec<usize>,
}

/// Routes and travel times that fit together.
#[derive(Clone)]
pub(super) struct Traffic {
    pub shares: RouteShares,
    pub times: Vec<Vec<f32>>,
    pub loads: EdgeLoads,
    /// Number of averaged route choices per period.
    steps: [u16; NUM_ROUTING_PERIODS],
}

impl Roads {
    pub fn new(graph: &RoadGraph, free_flow_s: Vec<f32>, baseline_tt: Vec<Vec<f32>>) -> Self {
        let topology = JunctionTopology::build(graph);
        let signalized = |&v: &usize| {
            topology
                .incoming(v)
                .any(|e| is_signal_controlled(graph, EdgeId::new(e as u32)))
        };
        let along =
            |e: usize| graph.edge_road_class[e].lane_capacity_vph() * graph.edge_lanes[e] as f32;
        Self {
            baseline_tt,
            free_flow_s,
            along_vph: (0..graph.num_edges()).map(along).collect(),
            saturation_vph: (0..graph.num_edges())
                .map(|e| saturation_vph(graph, e))
                .collect(),
            usual_green: graph.edge_green_ratio.clone(),
            signals: (0..graph.num_nodes()).filter(signalized).collect(),
            topology,
        }
    }

    /// Traffic at the simulated times without transit.
    pub fn undisturbed(&self, routes: &CarRoutes, drivers: &[f32]) -> Traffic {
        /// Bottlenecks in a row that a route may pass.
        const ROUNDS: usize = 8;
        const ALL: [bool; NUM_ROUTING_PERIODS] = [true; NUM_ROUTING_PERIODS];
        let shares = routes.shares(&self.baseline_tt);
        let mut loads = self.loads(&routes.volumes(drivers, &shares), None);
        for _ in 0..ROUNDS {
            let volumes = routes.metered_volumes(drivers, &shares, &loads, ALL);
            loads = self.loads(&volumes, None);
        }
        Traffic {
            shares,
            loads,
            times: self.baseline_tt.clone(),
            steps: [1; NUM_ROUTING_PERIODS],
        }
    }

    fn loads(&self, volumes: &EdgeVolumes, open: Option<&OpenShares>) -> EdgeLoads {
        let periods = volumes.par_iter().enumerate();
        periods
            .map(|(p, persons)| self.period_loads(p, persons, open))
            .collect()
    }

    /// Loads with signals that are timed for the volumes, as in the full simulation.
    fn period_loads(&self, p: usize, persons: &[f32], open: Option<&OpenShares>) -> Vec<f32> {
        let per_hour = PEAK_HOUR / PERIOD_HOURS[p] / DEFAULT_CAR_OCCUPANCY;
        let open = |e: usize| open.map_or(1.0, |shares| shares[e][p]);
        let mut green = self.usual_green.clone();
        let demand = |e: usize| persons[e] * per_hour / (self.saturation_vph[e] * open(e));
        let split = |&v: &usize| Some((v, self.topology.green_split(v, demand)?));
        let splits: Vec<_> = self
            .signals
            .par_iter()
            .with_min_len(256)
            .filter_map(split)
            .collect();
        for (v, split) in splits {
            for e in self.topology.incoming(v) {
                green[e] = split[self.topology.edge_axis[e] as usize];
            }
        }
        let capacity =
            |e: usize| self.along_vph[e].min(self.saturation_vph[e] * green[e]) * open(e);
        (0..persons.len())
            .map(|e| persons[e] * per_hour / capacity(e).max(1.0))
            .collect()
    }

    /// Link times after the loads changed from `before` to `after`. An unchanged link keeps its
    /// simulated time.
    fn period_times(&self, p: usize, before: &[f32], after: &[f32]) -> Vec<f32> {
        let time = |(e, &time_s): (usize, &f32)| {
            let free = self.free_flow_s[e];
            if (after[e] - before[e]).abs() < 1e-4 {
                return time_s;
            }
            let change = volume_delay_s(free, after[e]) - volume_delay_s(free, before[e]);
            (time_s + change).max(free)
        };
        self.baseline_tt[p].iter().enumerate().map(time).collect()
    }

    /// Lets drivers reconsider their routes for the new demand and capacity until travel times
    /// settle, separately for each period. The choices are averaged, so that times and volumes
    /// approach each other. `drivers` is the number of travellers who drive each leg.
    pub fn settle(
        &self,
        traffic: &mut Traffic,
        routes: &CarRoutes,
        drivers: &[f32],
        before: &EdgeLoads,
        open: Option<&OpenShares>,
    ) {
        let mut moving = [true; NUM_ROUTING_PERIODS];
        for _ in 0..MAX_STEPS {
            let change = self.reload(traffic, routes, drivers, before, open, moving);
            for (p, moving) in moving.iter_mut().enumerate() {
                *moving &= change[p] >= SETTLED;
                traffic.steps[p] += u16::from(*moving);
            }
            if moving == [false; NUM_ROUTING_PERIODS] {
                return;
            }
            let step = traffic.steps.map(|steps| 1.0 / f32::from(steps));
            routes.reconsider(&mut traffic.shares, &traffic.times, moving, step);
        }
        self.reload(traffic, routes, drivers, before, open, moving);
    }

    /// Updates volumes and times for the current routes in the given periods. Returns the change
    /// of travel times relative to the time that all drivers spend on the road.
    fn reload(
        &self,
        traffic: &mut Traffic,
        routes: &CarRoutes,
        drivers: &[f32],
        before: &EdgeLoads,
        open: Option<&OpenShares>,
        periods: [bool; NUM_ROUTING_PERIODS],
    ) -> [f64; NUM_ROUTING_PERIODS] {
        let volumes = routes.metered_volumes(drivers, &traffic.shares, &traffic.loads, periods);
        let mut change = [0.0; NUM_ROUTING_PERIODS];
        (
            &mut traffic.loads,
            &mut traffic.times,
            &mut change,
            &volumes,
        )
            .into_par_iter()
            .enumerate()
            .filter(|&(p, _)| periods[p])
            .for_each(|(p, (loads, times, change, volumes))| {
                *loads = self.period_loads(p, volumes, open);
                let new = self.period_times(p, &before[p], loads);
                let (mut changed, mut total) = (0.0f64, 0.0f64);
                for ((&volume, &old), &new) in volumes.iter().zip(times.iter()).zip(&new) {
                    changed += (volume * (new - old).abs()) as f64;
                    total += (volume * new) as f64;
                }
                *times = new;
                *change = changed / total.max(1.0);
            });
        change
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_types::synthetic::build_grid_city;

    #[test]
    fn unchanged_links_keep_their_time_and_relief_never_beats_free_flow() {
        let graph = &build_grid_city(4, 300.0).graph;
        let m = graph.num_edges();
        let free = vec![10.0f32; m];
        let mut simulated = vec![vec![10.0f32; m]; NUM_ROUTING_PERIODS];
        simulated[1][1] = 11.0;
        simulated[1][2] = 200.0;
        let roads = Roads::new(graph, free, simulated);
        let before = vec![0.8f32; m];
        assert_eq!(
            roads.period_times(1, &before, &before),
            roads.baseline_tt[1]
        );

        let mut after = before.clone();
        after[1] = 0.4;
        after[2] = 0.7;
        after[3] = 0.0;
        let relieved = roads.period_times(1, &before, &after);
        assert!(relieved[1] < 11.0 && relieved[2] < 200.0);
        assert!(relieved.iter().all(|&t| t >= 10.0));
        after[2] = 1.6;
        assert!(roads.period_times(1, &before, &after)[2] > 200.0);
    }

    #[test]
    fn a_street_that_loses_a_lane_gets_more_green() {
        let city = build_grid_city(6, 300.0);
        let roads = Roads::new(&city.graph, vec![10.0; city.graph.num_edges()], Vec::new());
        let v = roads.signals[roads.signals.len() / 2];
        let e = roads.topology.incoming(v).next().unwrap();
        let volumes = vec![vec![3000.0f32; city.graph.num_edges()]; NUM_ROUTING_PERIODS];
        let mut open = vec![[1.0; NUM_ROUTING_PERIODS]; city.graph.num_edges()];
        open[e] = [0.5; NUM_ROUTING_PERIODS];
        let before = roads.loads(&volumes, None)[1][e];
        let after = roads.loads(&volumes, Some(&open))[1][e];
        assert!(after > before && after < 2.0 * before, "{before} {after}");
    }
}
