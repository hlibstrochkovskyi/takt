//! Round-based public transit routing (Delling, Pajor & Werneck 2015) with up to two transfers.

mod journey;
mod query;
mod route;
#[cfg(test)]
mod tests;

pub use journey::{TransitJourney, TransitLeg, TransitRide};
pub use query::{RaptorScratch, StopReach, WAIT_COST_PER_HEADWAY};
pub use route::RaptorRoute;

use crate::common::NUM_ROUTING_PERIODS;
use core_types::{CityWorld, EdgeId, MetersXY, StopId};
use rstar::{PointDistance, RTree, RTreeObject, AABB};
use transit_model::{station_vertical_egress_s, TransitNetwork};

/// What a transit query minimizes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RaptorObjective {
    /// Perceived cost: weighted waiting and walking, transfer penalty, crowding.
    Generalized,
    /// Clock time, used for accessibility isochrones.
    Clock,
}

impl RaptorObjective {
    #[inline]
    fn is_better(self, gen: f32, clock: f32, cur_gen: f32, cur_clock: f32) -> bool {
        match self {
            Self::Generalized => gen < cur_gen,
            Self::Clock => clock < cur_clock || (clock == cur_clock && gen < cur_gen),
        }
    }
}

/// Private vehicles a traveller can use at the home end of a transit trip.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct VehicleAccess {
    pub bike: bool,
    pub car: bool,
}

struct StopRTreeItem {
    stop_id: StopId,
    xy: [f32; 2],
}

impl RTreeObject for StopRTreeItem {
    type Envelope = AABB<[f32; 2]>;
    fn envelope(&self) -> Self::Envelope {
        AABB::from_point(self.xy)
    }
}

impl PointDistance for StopRTreeItem {
    fn distance_2(&self, point: &[f32; 2]) -> f32 {
        let dx = self.xy[0] - point[0];
        let dy = self.xy[1] - point[1];
        dx * dx + dy * dy
    }
}

/// Transit network compiled for routing with one set of road travel times.
pub struct RaptorNetwork {
    pub num_stops: usize,
    pub stop_xy: Vec<MetersXY>,
    pub stop_vertical_access_s: Vec<f32>,
    pub stop_vertical_egress_s: Vec<f32>,
    pub stop_is_pnr: Vec<bool>,
    pub routes: Vec<RaptorRoute>,
    /// For each stop: `(route, position in route)`.
    pub stop_to_routes: Vec<Vec<(u32, u16)>>,
    /// For each stop: `(other stop, walking time)`.
    pub transfers: Vec<Vec<(StopId, f32)>>,
    pub bike_access_enabled: bool,
    pub park_and_ride_enabled: bool,
    stop_tree: RTree<StopRTreeItem>,
}

impl RaptorNetwork {
    /// Compiles the network with road travel times `[period][edge]`.
    pub fn build(world: &CityWorld, net: &TransitNetwork, period_road_tt: &[Vec<f32>]) -> Self {
        let num_stops = net.stops.len();
        let stop_xy: Vec<MetersXY> = net.stops.iter().map(|s| s.xy).collect();
        let stop_vertical_access_s: Vec<f32> =
            net.stops.iter().map(|s| s.vertical_access_s).collect();
        let stop_vertical_egress_s: Vec<f32> = net
            .stops
            .iter()
            .map(|s| station_vertical_egress_s(s.mode, s.depth_m()))
            .collect();
        let stop_is_pnr: Vec<bool> = net.stops.iter().map(|s| s.is_park_and_ride).collect();

        let mut routes = Vec::new();
        let mut stop_to_routes = vec![Vec::new(); num_stops];

        for line in &net.lines {
            let spec = line.mode.spec();
            let dirs: [(u8, &Vec<StopId>, &Vec<EdgeId>); 2] = [
                (0, &line.forward_stops, &line.forward_edges),
                (1, &line.reverse_stops, &line.reverse_edges),
            ];
            for (dir, stops, edges) in dirs {
                if dir == 1 && line.is_loop {
                    continue;
                }
                if stops.len() < 2 || stops.len() > u16::MAX as usize {
                    continue;
                }
                if stops.iter().any(|sid| sid.as_usize() >= num_stops) {
                    continue;
                }

                let cum_time_by_period = std::array::from_fn(|p| {
                    let road_s = |e| period_road_tt.get(p).and_then(|tt| tt.get(e));
                    line.direction_times_s(world, &net.stops, dir == 1, |e| {
                        road_s(e).copied().unwrap_or(0.0)
                    })
                });

                let num_segs = stops.len() - 1;
                // Partition scheduled timetables into FIFO (non-overtaking) run groups (Delling et al. 2015)
                // so express runs overtaking local runs on the same stop sequence are always evaluated!
                let run_groups: Vec<Vec<Vec<[u32; 2]>>> = if line.timetable.is_empty() {
                    vec![Vec::new()]
                } else {
                    let mut sorted: Vec<Vec<[u32; 2]>> = line
                        .timetable
                        .iter()
                        .filter(|run| run.len() == stops.len())
                        .cloned()
                        .collect();
                    sorted.sort_by_key(|run| (run[0][1], run.last().map(|t| t[0]).unwrap_or(0)));
                    let mut groups: Vec<Vec<Vec<[u32; 2]>>> = Vec::new();
                    for run in sorted {
                        if let Some(g) = groups.iter_mut().find(|g| {
                            let prev = g.last().unwrap();
                            prev.iter()
                                .zip(run.iter())
                                .all(|(a, b)| a[0] <= b[0] && a[1] <= b[1])
                        }) {
                            g.push(run);
                        } else {
                            groups.push(vec![run]);
                        }
                    }
                    if groups.is_empty() {
                        vec![Vec::new()]
                    } else {
                        groups
                    }
                };

                for group_tt in run_groups {
                    let seg_crowd_mult_by_period: [Vec<f32>; NUM_ROUTING_PERIODS] =
                        std::array::from_fn(|_| vec![1.0f32; num_segs]);
                    let stop_denied_wait_by_period: [Vec<f32>; NUM_ROUTING_PERIODS] =
                        std::array::from_fn(|_| vec![0.0f32; stops.len()]);

                    let route_idx = routes.len() as u32;
                    for (pos, &sid) in stops.iter().enumerate() {
                        stop_to_routes[sid.as_usize()].push((route_idx, pos as u16));
                    }

                    let mut departures = Vec::new();
                    let run_crowd_mult = if group_tt.is_empty() {
                        Vec::new()
                    } else {
                        for i in 0..stops.len() {
                            let mut times: Vec<_> = group_tt
                                .iter()
                                .enumerate()
                                .map(|(r, run)| (run[i][1], r))
                                .collect();
                            times.sort_unstable();
                            departures.push(times);
                        }
                        vec![vec![1.0f32; num_segs]; group_tt.len()]
                    };
                    let run_denied_wait = if group_tt.is_empty() {
                        Vec::new()
                    } else {
                        vec![vec![0.0f32; stops.len()]; group_tt.len()]
                    };

                    routes.push(RaptorRoute {
                        departures,
                        timetable: group_tt,
                        run_crowd_mult,
                        run_denied_wait,
                        route_idx,
                        line_id: line.id,
                        dir,
                        mode: line.mode,
                        stops: stops.clone(),
                        cum_time_by_period: cum_time_by_period.clone(),
                        seg_crowd_mult_by_period,
                        stop_denied_wait_by_period,
                        vehicle_capacity: spec.vehicle_capacity,
                        service: line.service,
                        road_edges: edges.clone(),
                    });
                }
            }
        }

        // Index ONLY actively served stops in the spatial R-tree so deleted/orphan stations
        // never bias Voronoi stop-cluster dispersion or nearest-stop accessibility!
        let tree_items: Vec<StopRTreeItem> = net
            .stops
            .iter()
            .enumerate()
            .filter(|(si, _)| !stop_to_routes[*si].is_empty())
            .map(|(_, s)| StopRTreeItem {
                stop_id: s.id,
                xy: [s.xy.x, s.xy.y],
            })
            .collect();
        let stop_tree = RTree::bulk_load(tree_items);

        let mut transfers = vec![Vec::new(); num_stops];
        for tr in &net.transfers {
            if tr.from_stop.as_usize() < num_stops
                && tr.to_stop.as_usize() < num_stops
                && !stop_to_routes[tr.from_stop.as_usize()].is_empty()
                && !stop_to_routes[tr.to_stop.as_usize()].is_empty()
                && tr.walk_time_s.is_finite()
                && tr.walk_time_s >= 0.0
            {
                transfers[tr.from_stop.as_usize()].push((tr.to_stop, tr.walk_time_s));
            }
        }

        Self {
            num_stops,
            stop_xy,
            stop_vertical_access_s,
            stop_vertical_egress_s,
            stop_is_pnr,
            routes,
            stop_to_routes,
            transfers,
            bike_access_enabled: net.bike_access_enabled,
            park_and_ride_enabled: net.park_and_ride_enabled,
            stop_tree,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.routes.is_empty() || self.num_stops == 0
    }
}
