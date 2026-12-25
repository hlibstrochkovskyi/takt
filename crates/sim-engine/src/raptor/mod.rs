//! Round-based public transit routing (Delling, Pajor & Werneck 2015) with up to two transfers.

mod journey;
mod query;
mod route;
#[cfg(test)]
mod tests;

pub use journey::{TransitJourney, TransitLeg, TransitRide};
pub use query::{RaptorScratch, StopReach, WAIT_COST_PER_HEADWAY};
pub use route::RaptorRoute;

use core_types::{CityWorld, MetersXY, StopId};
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
        let directions = net
            .lines
            .iter()
            .flat_map(|line| [(line, false), (line, true)]);
        let mut routes: Vec<RaptorRoute> = directions
            .flat_map(|(line, reverse)| {
                RaptorRoute::of_direction(world, net, line, reverse, period_road_tt)
            })
            .collect();
        let mut stop_to_routes = vec![Vec::new(); net.stops.len()];
        for (i, route) in routes.iter_mut().enumerate() {
            route.route_idx = i as u32;
            for (pos, stop) in route.stops.iter().enumerate() {
                stop_to_routes[stop.as_usize()].push((i as u32, pos as u16));
            }
        }

        // Stops of deleted lines stay in the network, but nobody can use them.
        let served = |stop: StopId| {
            stop_to_routes
                .get(stop.as_usize())
                .is_some_and(|routes| !routes.is_empty())
        };
        let mut transfers = vec![Vec::new(); net.stops.len()];
        for transfer in &net.transfers {
            let walk_s = transfer.walk_time_s;
            let possible = walk_s.is_finite() && walk_s >= 0.0;
            if possible && served(transfer.from_stop) && served(transfer.to_stop) {
                transfers[transfer.from_stop.as_usize()].push((transfer.to_stop, walk_s));
            }
        }
        let positions = net.stops.iter().filter(|stop| served(stop.id));
        let positions = positions.map(|stop| StopRTreeItem {
            stop_id: stop.id,
            xy: [stop.xy.x, stop.xy.y],
        });
        let stop_tree = RTree::bulk_load(positions.collect());

        Self {
            num_stops: net.stops.len(),
            stop_xy: net.stops.iter().map(|s| s.xy).collect(),
            stop_vertical_access_s: net.stops.iter().map(|s| s.vertical_access_s).collect(),
            stop_vertical_egress_s: net
                .stops
                .iter()
                .map(|s| station_vertical_egress_s(s.depth_m()))
                .collect(),
            stop_is_pnr: net.stops.iter().map(|s| s.is_park_and_ride).collect(),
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
