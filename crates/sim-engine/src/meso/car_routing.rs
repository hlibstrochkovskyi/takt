use super::router_cache::{batch_by, SimRouterCache};
use crate::common::NUM_ROUTING_PERIODS;
use crate::routing::CchMetric;
use core_types::{EdgeId, NodeId, RoadGraph};
use rayon::prelude::*;
use std::sync::Arc;

/// `(period, origin, destination)`.
pub(crate) type CarRequest = (u8, u32, u32);

/// A car route shared by all trips with the same request.
#[derive(Clone, Default)]
pub(crate) struct CarRoute {
    pub edges: Arc<[EdgeId]>,
    pub length_m: f32,
    pub free_flow_s: f32,
}

impl CarRoute {
    fn new(edges: Arc<[EdgeId]>, graph: &RoadGraph, free_flow_s: &[f32]) -> Self {
        let sum = |v: &[f32]| edges.iter().map(|e| v[e.as_usize()]).sum();
        Self {
            length_m: sum(&graph.edge_length_m),
            free_flow_s: sum(free_flow_s),
            edges,
        }
    }

    /// Travel time with the given edge times.
    pub fn time_s(&self, edge_s: &[f32]) -> f32 {
        self.edges.iter().map(|e| edge_s[e.as_usize()]).sum()
    }
}

/// Answers for a sorted list of unique requests.
pub(crate) struct Answers<T> {
    requests: Vec<CarRequest>,
    values: Vec<Option<T>>,
}

impl<T> Answers<T> {
    pub fn get(&self, request: CarRequest) -> Option<&T> {
        let i = self.requests.binary_search(&request).ok()?;
        self.values[i].as_ref()
    }
}

/// Shortest car routes for the current travel times of each period.
pub(crate) struct CarRouter<'a> {
    graph: &'a RoadGraph,
    cache: &'a SimRouterCache,
    /// `None` where the period is practically free-flowing.
    periods: Vec<Option<CchMetric>>,
}

impl<'a> CarRouter<'a> {
    pub fn free_flow(graph: &'a RoadGraph, cache: &'a SimRouterCache) -> Self {
        Self {
            graph,
            cache,
            periods: (0..NUM_ROUTING_PERIODS).map(|_| None).collect(),
        }
    }

    pub fn new(graph: &'a RoadGraph, cache: &'a SimRouterCache, period_tt: &[Vec<f32>]) -> Self {
        let periods = period_tt
            .par_iter()
            .map(|tt| {
                let congested = tt
                    .iter()
                    .zip(&cache.free_flow_s)
                    .any(|(&t, &ff)| t > ff * 1.005);
                congested.then(|| cache.car.customize(tt))
            })
            .collect();
        Self {
            graph,
            cache,
            periods,
        }
    }

    fn metric(&self, period: u8) -> &CchMetric {
        self.periods[period as usize]
            .as_ref()
            .unwrap_or(&self.cache.car_free_flow)
    }

    fn unique(requests: impl Iterator<Item = CarRequest>) -> Vec<CarRequest> {
        let mut requests: Vec<CarRequest> = requests.collect();
        requests.par_sort_unstable();
        requests.dedup();
        requests
    }

    pub fn times(&self, requests: impl Iterator<Item = CarRequest>) -> Answers<f32> {
        let requests = Self::unique(requests);
        let values = batch_by(
            &requests,
            |r| (r.0, r.1),
            |group, scratch| {
                let mut out = Vec::with_capacity(group.len());
                self.cache.car.distances_from(
                    self.metric(group[0].0),
                    NodeId::new(group[0].1),
                    group.iter().map(|r| NodeId::new(r.2)),
                    f32::INFINITY,
                    scratch,
                    &mut out,
                );
                out
            },
        );
        Answers { requests, values }
    }

    pub fn routes(&self, requests: impl Iterator<Item = CarRequest>) -> Answers<CarRoute> {
        let requests = Self::unique(requests);
        let values = batch_by(
            &requests,
            |r| (r.0, r.1),
            |group, scratch| {
                let mut paths = Vec::with_capacity(group.len());
                self.cache.car.paths_from(
                    self.metric(group[0].0),
                    NodeId::new(group[0].1),
                    group.iter().map(|r| NodeId::new(r.2)),
                    scratch,
                    &mut paths,
                );
                paths
                    .into_iter()
                    .map(|path| path.map(|p| CarRoute::new(p, self.graph, &self.cache.free_flow_s)))
                    .collect()
            },
        );
        Answers { requests, values }
    }
}
