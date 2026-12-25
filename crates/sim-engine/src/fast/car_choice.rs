use super::roads::{EdgeLoads, EdgeVolumes};
use crate::common::NUM_ROUTING_PERIODS;
use crate::meso::car_routing::{CarRequest, CarRoute, CarRouter};
use crate::meso::SimRouterCache;
use core_types::{RoadClass, RoadGraph};
use rayon::prelude::*;
use std::ops::Range;

/// Shortest drive worth getting into the car for, also for trips within one block.
const MIN_DRIVE_S: f32 = 30.0;
/// Sensitivity of route choice to relative differences in travel time: a route that takes 10 %
/// longer gets a quarter of the traffic.
const ROUTE_CHOICE: f32 = 14.0;
/// Extra time on streets that transit could narrow, used to find routes around them.
const DETOUR: f32 = 1.5;

/// The routes that drivers of each leg choose from.
pub(super) struct CarRoutes {
    /// Edges of all routes one after the other.
    edges: Vec<u32>,
    routes: Vec<Route>,
    /// Routes of each leg without duplicates, the fastest at the baseline travel times first.
    legs: Vec<Range<u32>>,
    periods: Vec<u8>,
    /// Legs that start in the same period one after the other.
    by_period: Vec<u32>,
    num_edges: usize,
}

struct Route {
    edges: Range<u32>,
    length_m: f32,
}

/// Share of the drivers of its leg who take each route.
#[derive(Clone, Default)]
pub(super) struct RouteShares(Vec<f32>);

/// Car trips at certain travel times, one entry per leg.
pub(super) struct Drives {
    /// Time of the fastest route, `None` if there is no route.
    pub time_s: Vec<Option<f32>>,
    /// Mean length of the routes in use.
    pub length_m: Vec<f32>,
}

impl CarRoutes {
    /// The fastest routes at the baseline travel times, around the main streets and on empty roads.
    pub fn find(
        graph: &RoadGraph,
        cache: &SimRouterCache,
        baseline_tt: &[Vec<f32>],
        requests: &[CarRequest],
    ) -> Self {
        let around_main_streets: Vec<Vec<f32>> = baseline_tt
            .iter()
            .map(|times| {
                let detour = |(&time, class): (&f32, &RoadClass)| {
                    let main_street = (RoadClass::Primary..=RoadClass::Tertiary).contains(class);
                    if main_street {
                        DETOUR * time
                    } else {
                        time
                    }
                };
                times
                    .iter()
                    .zip(&graph.edge_road_class)
                    .map(detour)
                    .collect()
            })
            .collect();
        let found = [
            CarRouter::new(graph, cache, baseline_tt),
            CarRouter::new(graph, cache, &around_main_streets),
            CarRouter::free_flow(graph, cache),
        ]
        .map(|router| router.routes(requests.iter().copied()));

        let mut all = Self {
            edges: Vec::new(),
            routes: Vec::new(),
            legs: Vec::with_capacity(requests.len()),
            periods: requests.iter().map(|r| r.0).collect(),
            by_period: (0..requests.len() as u32).collect(),
            num_edges: graph.num_edges(),
        };
        all.by_period.sort_by_key(|&leg| requests[leg as usize].0);
        for &request in requests {
            let first = all.routes.len() as u32;
            let mut known: Vec<&CarRoute> = Vec::new();
            for route in found.iter().filter_map(|answers| answers.get(request)) {
                if known.iter().any(|k| k.edges == route.edges) {
                    continue;
                }
                known.push(route);
                let start = all.edges.len() as u32;
                all.edges.extend(route.edges.iter().map(|e| e.0));
                all.routes.push(Route {
                    edges: start..all.edges.len() as u32,
                    length_m: route.length_m,
                });
            }
            all.legs.push(first..all.routes.len() as u32);
        }
        all
    }

    /// Length of the fastest route at the baseline travel times.
    pub fn length_m(&self, leg: usize) -> Option<f32> {
        self.routes_of(leg).first().map(|route| route.length_m)
    }

    fn routes_of(&self, leg: usize) -> &[Route] {
        &self.routes[self.leg_range(leg)]
    }

    fn leg_range(&self, leg: usize) -> Range<usize> {
        self.legs[leg].start as usize..self.legs[leg].end as usize
    }

    fn edges_of(&self, route: &Route) -> &[u32] {
        &self.edges[route.edges.start as usize..route.edges.end as usize]
    }

    fn times<'a>(
        &'a self,
        leg: usize,
        period_tt: &'a [Vec<f32>],
    ) -> impl Iterator<Item = f32> + 'a {
        let edge_s = &period_tt[self.periods[leg] as usize];
        let time = |route| {
            self.edges_of(route)
                .iter()
                .map(|&e| edge_s[e as usize])
                .sum::<f32>()
        };
        self.routes_of(leg).iter().map(time)
    }

    /// Logit choice among the routes of each leg.
    pub fn shares(&self, period_tt: &[Vec<f32>]) -> RouteShares {
        let of_leg = |leg: usize| {
            let times: Vec<f32> = self.times(leg, period_tt).collect();
            let fastest = times.iter().copied().fold(f32::INFINITY, f32::min).max(1.0);
            let weight = |time: &f32| (ROUTE_CHOICE * (1.0 - time / fastest)).exp();
            let total: f32 = times.iter().map(weight).sum();
            times
                .into_iter()
                .map(move |time| weight(&time) / total)
                .collect::<Vec<_>>()
        };
        RouteShares(
            (0..self.legs.len())
                .into_par_iter()
                .flat_map_iter(of_leg)
                .collect(),
        )
    }

    pub fn drives(&self, shares: &RouteShares, period_tt: &[Vec<f32>]) -> Drives {
        let (time_s, length_m) = (0..self.legs.len())
            .into_par_iter()
            .map(|leg| {
                let fastest = self.times(leg, period_tt).reduce(f32::min);
                let shares = &shares.0[self.leg_range(leg)];
                let lengths = self.routes_of(leg).iter().zip(shares);
                let length_m = lengths
                    .map(|(route, share)| route.length_m * share)
                    .sum::<f32>();
                (fastest.map(|time| time.max(MIN_DRIVE_S)), length_m)
            })
            .unzip();
        Drives { time_s, length_m }
    }

    /// Person trips per period and edge, given the number of travellers who drive each leg.
    pub fn volumes(&self, drivers: &[f32], shares: &RouteShares) -> EdgeVolumes {
        self.load(drivers, shares, |_, _| 1.0)
    }

    /// Like `volumes`, but links that are overloaded only pass on what they can discharge, so
    /// that the queue at one bottleneck relieves the streets behind it (Bliemer et al. 2014).
    pub fn metered_volumes(
        &self,
        drivers: &[f32],
        shares: &RouteShares,
        loads: &EdgeLoads,
    ) -> EdgeVolumes {
        let passed: EdgeLoads = loads
            .iter()
            .map(|x| x.iter().map(|x| 1.0 / x.max(1.0)).collect())
            .collect();
        self.load(drivers, shares, |p, e| passed[p][e])
    }

    /// `passed(period, edge)` is the share of the traffic on an edge that leaves it.
    fn load(
        &self,
        drivers: &[f32],
        shares: &RouteShares,
        passed: impl Fn(usize, usize) -> f32 + Sync,
    ) -> EdgeVolumes {
        // Parts of fixed size keep floating-point sums independent of the thread count.
        const PARTS: usize = 24;
        let size = self.legs.len().div_ceil(PARTS).max(1);
        let parts: Vec<[Vec<f32>; NUM_ROUTING_PERIODS]> = self
            .by_period
            .par_chunks(size)
            .map(|legs| {
                let mut volumes: [Vec<f32>; NUM_ROUTING_PERIODS] = Default::default();
                for leg in legs.iter().map(|&leg| leg as usize) {
                    let p = self.periods[leg] as usize;
                    let volume = &mut volumes[p];
                    volume.resize(self.num_edges, 0.0);
                    let shares = &shares.0[self.leg_range(leg)];
                    for (route, share) in self.routes_of(leg).iter().zip(shares) {
                        let mut persons = drivers[leg] * share;
                        for &e in self.edges_of(route) {
                            volume[e as usize] += persons;
                            persons *= passed(p, e as usize);
                        }
                    }
                }
                volumes
            })
            .collect();
        (0..NUM_ROUTING_PERIODS)
            .into_par_iter()
            .map(|p| {
                let mut total = vec![0.0; self.num_edges];
                for part in &parts {
                    for (total, value) in total.iter_mut().zip(&part[p]) {
                        *total += value;
                    }
                }
                total
            })
            .collect()
    }
}

impl RouteShares {
    /// Moves the shares towards newer ones by the given step.
    pub fn approach(&mut self, latest: &Self, step: f32) {
        for (share, latest) in self.0.iter_mut().zip(&latest.0) {
            *share += step * (latest - *share);
        }
    }
}
