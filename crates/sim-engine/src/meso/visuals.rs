use super::output::DirectTrajectory;
use super::plans::DayLeg;
use super::road_queues::SampledTrajectory;
use super::router_cache::{ActiveMode, SimRouterCache};
use super::tours::Schedule;
use crate::common::{routing_period, TravelMode, SECONDS_PER_DAY};
use crate::raptor::{RaptorNetwork, RaptorRoute};
use core_types::{CityWorld, MetersXY};
use rayon::prelude::*;

/// Selects trips to animate, evenly spread over the trip table.
#[derive(Clone, Copy)]
pub(super) struct VisualSample {
    stride: usize,
    max: usize,
}

impl VisualSample {
    pub fn new(num_trips: usize, max: usize) -> Self {
        Self {
            stride: num_trips.div_ceil(max.max(1)).max(1),
            max,
        }
    }

    pub fn contains(&self, trip: u32) -> bool {
        self.max > 0 && (trip as usize).is_multiple_of(self.stride)
    }
}

/// Movement of the sampled walking and cycling trips.
pub(super) fn active_trajectories(
    schedule: &Schedule,
    day: &[DayLeg],
    cache: &SimRouterCache,
    sample: VisualSample,
) -> Vec<SampledTrajectory> {
    schedule
        .legs
        .par_iter()
        .zip(day)
        .filter(|(leg, day)| sample.contains(leg.trip) && day.departure_s < SECONDS_PER_DAY)
        .filter_map(|(leg, day)| {
            let mode = day.plan.mode()?;
            let (network, edge_s) = match mode {
                TravelMode::Walk => (ActiveMode::Walk, &cache.walk_edge_s),
                TravelMode::Bike => (ActiveMode::Bike, &cache.bike_edge_s),
                TravelMode::Car | TravelMode::Transit => return None,
            };
            let mut now = day.departure_s as f32;
            let edges: Vec<_> = cache
                .active_path(network, leg.origin, leg.dest)
                .into_iter()
                .map(|e| {
                    let enter = now;
                    now += edge_s[e.as_usize()].max(0.5);
                    (e, enter, now)
                })
                .collect();
            (!edges.is_empty()).then_some(SampledTrajectory {
                trip_index: leg.trip,
                mode: mode as u8,
                edges,
            })
        })
        .collect()
}

fn route_polyline(
    world: &CityWorld,
    network: &RaptorNetwork,
    route: &RaptorRoute,
) -> Vec<MetersXY> {
    if route.road_edges.is_empty() {
        let stop_xy = |s: &core_types::StopId| network.stop_xy[s.as_usize()];
        return route.stops.iter().map(stop_xy).collect();
    }
    let mut points: Vec<MetersXY> = Vec::new();
    for &e in &route.road_edges {
        let edge = world.geometry.edge_points(e);
        let skip = usize::from(!points.is_empty());
        points.extend_from_slice(edge.get(skip..).unwrap_or_default());
    }
    points
}

/// `(departure, running time)` of every vehicle of a route.
fn vehicle_runs(route: &RaptorRoute) -> Vec<(u32, f32)> {
    if !route.timetable.is_empty() {
        return route
            .timetable
            .iter()
            .filter_map(|run| {
                let start = run.first()?[1];
                Some((start, run.last()?[0].saturating_sub(start) as f32))
            })
            .collect();
    }
    let mut runs = Vec::new();
    let mut t = 0;
    while t < SECONDS_PER_DAY {
        let Some(headway) = route.service.headway_at_s(t) else {
            t += 900;
            continue;
        };
        let cumulative = &route.cum_time_by_period[routing_period(t)];
        runs.push((t, cumulative.last().map_or(600.0, |&s| s.max(30.0))));
        t += headway.max(60);
    }
    runs
}

/// Vehicles of all lines, thinned out so that large timetables do not flood the map.
pub(super) fn transit_trajectories(
    world: &CityWorld,
    network: &RaptorNetwork,
) -> Vec<DirectTrajectory> {
    const MAX_RUNS: usize = 2_400;
    let per_route = (MAX_RUNS / network.routes.len().max(1)).clamp(4, 160);
    let mut out = Vec::new();
    for route in &network.routes {
        let points = route_polyline(world, network, route);
        let mut distance = Vec::with_capacity(points.len());
        let mut total = 0.0f32;
        for (i, &point) in points.iter().enumerate() {
            total += points[i.saturating_sub(1)].distance_to(point);
            distance.push(total);
        }
        if total < 1.0 {
            continue;
        }
        let runs = vehicle_runs(route);
        let stride = runs.len().div_ceil(per_route).max(1);
        for &(start, duration) in runs.iter().step_by(stride).take(MAX_RUNS - out.len()) {
            out.push(DirectTrajectory {
                mode: TravelMode::Transit as u8,
                points_xy: points.clone(),
                timestamps_s: distance
                    .iter()
                    .map(|d| start as f32 + d / total * duration)
                    .collect(),
            });
        }
    }
    out
}
