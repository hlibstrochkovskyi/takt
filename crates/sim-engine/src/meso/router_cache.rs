use crate::common::SimConfig;
use crate::routing::{bike_edge_time_s, walk_edge_time_s, CarCch, CchMetric, CchScratch};
use core_types::{AccessMask, CityWorld, EdgeId, NodeId};
use rayon::prelude::*;
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Mutex;

thread_local! {
    static SCRATCH: RefCell<CchScratch> = RefCell::new(CchScratch::new(0));
}

pub(crate) fn with_scratch<R>(f: impl FnOnce(&mut CchScratch) -> R) -> R {
    SCRATCH.with(|cell| f(&mut cell.borrow_mut()))
}

/// Runs `solve` for every group of consecutive requests with the same key, in parallel, and
/// concatenates the results in order.
pub(crate) fn batch_by<T: Sync, K: PartialEq, R: Send>(
    requests: &[T],
    key: impl Fn(&T) -> K + Sync,
    solve: impl Fn(&[T], &mut CchScratch) -> Vec<R> + Sync,
) -> Vec<R> {
    let groups: Vec<&[T]> = requests.chunk_by(|a, b| key(a) == key(b)).collect();
    let solved: Vec<Vec<R>> = groups
        .par_iter()
        .map(|group| with_scratch(|scratch| solve(group, scratch)))
        .collect();
    solved.into_iter().flatten().collect()
}

type PairTimes = Mutex<HashMap<(u32, u32), Option<f32>>>;

/// Walking or cycling network with its solved origin-destination pairs.
struct ActiveNetwork {
    metric: CchMetric,
    max_time_s: f32,
    solved: PairTimes,
}

/// Routing structures that depend only on the city and on walking and cycling settings.
/// The desktop app keeps one between runs.
pub struct SimRouterCache {
    fingerprint: (usize, usize, u64),
    settings: [f32; 4],
    pub(crate) free_flow_s: Vec<f32>,
    pub(crate) walk_edge_s: Vec<f32>,
    pub(crate) bike_edge_s: Vec<f32>,
    pub(crate) car: CarCch,
    pub(crate) car_free_flow: CchMetric,
    active: CarCch,
    walk: ActiveNetwork,
    bike: ActiveNetwork,
}

/// Mode of an active trip, selects the metric of the shared pedestrian and cycling hierarchy.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum ActiveMode {
    Walk,
    Bike,
}

fn fingerprint(world: &CityWorld) -> (usize, usize, u64) {
    let graph = &world.graph;
    let length: f64 = graph.edge_length_m.iter().map(|&l| l as f64).sum();
    (graph.num_nodes(), graph.num_edges(), length.to_bits())
}

fn active_settings(config: &SimConfig) -> [f32; 4] {
    [
        config.walk_speed_mps.max(0.5),
        config.max_walk_dist_m,
        config.bike_speed_mps.max(1.5),
        config.max_bike_dist_m,
    ]
}

impl SimRouterCache {
    pub fn build_for_config(world: &CityWorld, config: &SimConfig) -> Self {
        let graph = &world.graph;
        let settings = active_settings(config);
        let [walk_mps, max_walk_m, bike_mps, max_bike_m] = settings;
        let per_edge = |f: &dyn Fn(usize) -> f32| (0..graph.num_edges()).map(f).collect::<Vec<_>>();
        let free_flow_s = per_edge(&|e| graph.free_flow_time_s(EdgeId::new(e as u32)).max(0.5));
        let walk_edge_s = per_edge(&|e| walk_edge_time_s(graph, e, walk_mps));
        let bike_edge_s = per_edge(&|e| bike_edge_time_s(graph, e, bike_mps));
        let ((car, car_free_flow), (active, walk, bike)) = rayon::join(
            || {
                let cch = CarCch::build(graph);
                let metric = cch.customize(&free_flow_s);
                (cch, metric)
            },
            || {
                let cch = CarCch::build_for_access(graph, AccessMask::WALK);
                // The limits are straight-line distances, routes are allowed a detour.
                let network = |metric, max_time_s| ActiveNetwork {
                    metric,
                    max_time_s,
                    solved: Mutex::default(),
                };
                let walk = network(cch.customize(&walk_edge_s), max_walk_m / walk_mps * 1.4);
                let bike = network(cch.customize(&bike_edge_s), max_bike_m / bike_mps * 1.45);
                (cch, walk, bike)
            },
        );
        Self {
            fingerprint: fingerprint(world),
            settings,
            free_flow_s,
            walk_edge_s,
            bike_edge_s,
            car,
            car_free_flow,
            active,
            walk,
            bike,
        }
    }

    pub fn matches(&self, world: &CityWorld, config: &SimConfig) -> bool {
        self.fingerprint == fingerprint(world) && self.settings == active_settings(config)
    }

    fn network(&self, mode: ActiveMode) -> &ActiveNetwork {
        match mode {
            ActiveMode::Walk => &self.walk,
            ActiveMode::Bike => &self.bike,
        }
    }

    /// Walking or cycling times of all pairs, `None` where the route exceeds the limit.
    pub(crate) fn active_times(
        &self,
        mode: ActiveMode,
        pairs: &[(u32, u32)],
    ) -> HashMap<(u32, u32), Option<f32>> {
        let network = self.network(mode);
        let lock = || network.solved.lock().unwrap_or_else(|e| e.into_inner());
        let mut missing: Vec<(u32, u32)> = {
            let solved = lock();
            pairs
                .iter()
                .filter(|pair| !solved.contains_key(pair))
                .copied()
                .collect()
        };
        // Not under the lock: a thread that waits for parallel work may start another simulation,
        // which would then wait for the lock forever.
        missing.par_sort_unstable();
        missing.dedup();
        let times = batch_by(
            &missing,
            |pair| pair.0,
            |group, scratch| {
                let mut out = Vec::with_capacity(group.len());
                self.active.distances_from(
                    &network.metric,
                    NodeId::new(group[0].0),
                    group.iter().map(|pair| NodeId::new(pair.1)),
                    network.max_time_s,
                    scratch,
                    &mut out,
                );
                out
            },
        );
        let mut solved = lock();
        solved.extend(missing.into_iter().zip(times));
        pairs.iter().map(|pair| (*pair, solved[pair])).collect()
    }

    /// Edges of the best walking or cycling route.
    pub(crate) fn active_path(&self, mode: ActiveMode, from: NodeId, to: NodeId) -> Vec<EdgeId> {
        with_scratch(|scratch| {
            self.active
                .query_path(&self.network(mode).metric, from, to, scratch)
                .map(|path| path.to_vec())
                .unwrap_or_default()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_types::synthetic::build_grid_city;

    #[test]
    fn simulations_that_run_in_parallel_share_the_cache_without_blocking() {
        let city = build_grid_city(12, 200.0);
        let cache = SimRouterCache::build_for_config(&city, &SimConfig::default());
        let n = city.graph.num_nodes() as u32;
        let pairs: Vec<_> = (0..n).flat_map(|a| (0..n).map(move |b| (a, b))).collect();
        let simulate = |run: usize| {
            let mut found = 0;
            for part in pairs.chunks(500) {
                // Parallel work of different length lets some threads run idle in between.
                found += (0..run * 50).into_par_iter().filter(|i| i % 7 == 8).count();
                found += cache
                    .active_times(ActiveMode::Walk, part)
                    .values()
                    .flatten()
                    .count();
            }
            found
        };
        let found: Vec<_> = (0..64).into_par_iter().map(simulate).collect();
        assert!(found[0] > 1000 && found.iter().all(|&f| f == found[0]));
    }
}
