//! Feedback from vehicle loads to the perceived cost of transit, shared by the full simulation
//! and the fast evaluator.

use crate::common::transit_load::{crowding_multiplier, load_service, Ride, StopLoad};
use crate::common::{routing_period, LineRidershipSummary, NUM_ROUTING_PERIODS};
use crate::raptor::{RaptorNetwork, RaptorRoute, TransitLeg};
use rayon::prelude::*;
use std::collections::HashMap;
use transit_model::TransitNetwork;

/// Whether passengers of a timetabled route are counted per run or per hour.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum TimetableLoads {
    /// Travellers choose runs by their own departure time.
    PerRun,
    /// Travellers of a longer time slot share one search, so their runs are only representative.
    PerHour,
}

/// Loads of a route in one hour or on one run.
struct ServiceLoad {
    route: usize,
    /// Hour of the day or index of the run.
    slot: usize,
    per_run: bool,
    capacity: f32,
    headway_s: f32,
    stops: Vec<StopLoad>,
}

/// Loads of all vehicles on one day.
pub(crate) struct TransitLoads<'a> {
    network: &'a RaptorNetwork,
    services: Vec<ServiceLoad>,
}

/// Ridership of one day.
#[derive(Default)]
pub(crate) struct TransitSummary {
    pub denied: u32,
    pub peak_load: f32,
    pub lines: Vec<LineRidershipSummary>,
}

/// Vehicles that start in an hour of the day.
fn hour_departures(route: &RaptorRoute, hour: usize) -> f32 {
    let (start, end) = (hour as u32 * 3600, (hour as u32 + 1) * 3600);
    if route.timetable.is_empty() {
        return route.service.departures_between(start, end);
    }
    let starts = route.timetable.iter().map(|run| run[0][1]);
    starts.filter(|t| (start..end).contains(t)).count() as f32
}

/// Hour in which a leg rides. Boarding can fall into the period after the departure from home.
fn service_hour(departure_s: u32, period: usize) -> usize {
    let hour = (departure_s / 3600) as usize;
    (hour..24)
        .find(|&h| routing_period(h as u32 * 3600) == period)
        .unwrap_or(hour)
}

/// One boarding of `passengers` travellers who left at `departure_s`.
pub(crate) fn ride(
    leg: &TransitLeg,
    departure_s: u32,
    passengers: f32,
    timetables: TimetableLoads,
) -> Ride {
    let run = leg.run_idx.filter(|_| timetables == TimetableLoads::PerRun);
    let slot = match run {
        Some(run) => run as usize,
        None => service_hour(departure_s, leg.service_period as usize),
    };
    Ride {
        service: (leg.route_idx as u64) << 33 | (run.is_some() as u64) << 32 | slot as u64,
        board: leg.board_pos,
        alight: leg.alight_pos,
        passengers,
    }
}

impl<'a> TransitLoads<'a> {
    pub fn new(network: &'a RaptorNetwork, mut rides: Vec<Ride>) -> Self {
        rides.par_sort_unstable_by_key(|r| (r.service, r.board, r.alight));
        let by_service: Vec<&[Ride]> = rides.chunk_by(|a, b| a.service == b.service).collect();
        let services = by_service
            .into_par_iter()
            .map(|rides| {
                let route = (rides[0].service >> 33) as usize;
                let per_run = rides[0].service >> 32 & 1 == 1;
                let slot = rides[0].service as u32 as usize;
                let r = &network.routes[route];
                let (vehicles, headway_s) = if per_run {
                    let next = r.timetable.get(slot + 1);
                    let gap = next.map_or(r.service.peak_headway_s, |next| {
                        next[0][1].saturating_sub(r.timetable[slot][0][1])
                    });
                    (1.0, gap.clamp(120, 3600) as f32)
                } else {
                    let vehicles = hour_departures(r, slot).max(1.0);
                    (vehicles, 3600.0 / vehicles)
                };
                let capacity = r.vehicle_capacity as f32 * vehicles;
                ServiceLoad {
                    route,
                    slot,
                    per_run,
                    capacity,
                    headway_s,
                    stops: load_service(rides, r.stops.len(), capacity),
                }
            })
            .collect();
        Self { network, services }
    }

    pub fn summary(&self, lines: &TransitNetwork) -> TransitSummary {
        let index = line_index(lines);
        let mut totals = vec![(0.0f64, 0.0f64, 0.0f32); lines.lines.len()];
        for service in &self.services {
            let line_id = self.network.routes[service.route].line_id;
            let Some(&line) = index.get(&line_id.0) else {
                continue;
            };
            let (boardings, denied, peak) = &mut totals[line];
            for stop in &service.stops {
                *boardings += stop.boarding as f64;
                *denied += stop.denied as f64;
                *peak = peak.max(stop.load);
            }
        }
        TransitSummary {
            denied: totals.iter().map(|t| t.1).sum::<f64>().round() as u32,
            peak_load: totals.iter().fold(0.0, |peak, t| peak.max(t.2)),
            lines: lines
                .lines
                .iter()
                .zip(totals)
                .map(|(line, (boardings, denied, peak))| LineRidershipSummary {
                    line_id: line.id,
                    name: line.name.clone(),
                    mode: format!("{:?}", line.mode),
                    daily_boardings: boardings.round() as u32,
                    peak_load_factor: peak,
                    denied_boardings: denied.round() as u32,
                })
                .collect(),
        }
    }

    /// Passengers in the busiest hour or run on each segment of each line, both directions
    /// folded onto the forward stops.
    pub fn peak_segments(&self, lines: &TransitNetwork) -> Vec<Vec<f32>> {
        let index = line_index(lines);
        let mut peaks: Vec<Vec<f32>> = lines
            .lines
            .iter()
            .map(|l| vec![0.0; l.forward_stops.len().saturating_sub(1)])
            .collect();
        for service in &self.services {
            let route = &self.network.routes[service.route];
            let Some(&line) = index.get(&route.line_id.0) else {
                continue;
            };
            let segments = service.stops.len().saturating_sub(1);
            let forward = peaks[line].len();
            for (s, stop) in service.stops.iter().take(segments).enumerate() {
                let along = if route.dir == 0 { s } else { segments - 1 - s };
                if let Some(peak) = peaks[line].get_mut(along * forward / segments) {
                    *peak = peak.max(stop.load * service.capacity);
                }
            }
        }
        peaks
    }
}

fn line_index(lines: &TransitNetwork) -> HashMap<u16, usize> {
    let ids = lines.lines.iter().enumerate();
    ids.map(|(i, line)| (line.id.0, i)).collect()
}

/// Crowding of one route as seen by the router: discomfort per segment and extra wait per stop,
/// by routing period or by run.
#[derive(Clone)]
struct RouteCrowding {
    per_run: bool,
    discomfort: Vec<Vec<f32>>,
    extra_wait_s: Vec<Vec<f32>>,
}

impl RouteCrowding {
    fn neutral(route: &RaptorRoute, timetables: TimetableLoads) -> Self {
        let per_run = !route.timetable.is_empty() && timetables == TimetableLoads::PerRun;
        let services = if per_run {
            route.timetable.len()
        } else {
            NUM_ROUTING_PERIODS
        };
        let stops = route.stops.len();
        Self {
            per_run,
            discomfort: vec![vec![1.0; stops.saturating_sub(1)]; services],
            extra_wait_s: vec![vec![0.0; stops]; services],
        }
    }

    /// Moves towards `new` and returns the largest change relative to neutral conditions.
    fn blend(&mut self, new: &Self, step: f32) -> f32 {
        /// Extra wait that weighs as much as doubling the perceived riding time.
        const WAIT_SCALE_S: f32 = 600.0;
        let mix = |old: &mut Vec<Vec<f32>>, new: &Vec<Vec<f32>>| {
            let mut change = 0.0f32;
            for (old, &new) in old.iter_mut().flatten().zip(new.iter().flatten()) {
                change = change.max((step * (new - *old)).abs());
                *old += step * (new - *old);
            }
            change
        };
        let discomfort = mix(&mut self.discomfort, &new.discomfort);
        let wait = mix(&mut self.extra_wait_s, &new.extra_wait_s);
        discomfort.max(wait / WAIT_SCALE_S)
    }

    fn apply(&self, route: &mut RaptorRoute) {
        if self.per_run {
            route.run_crowd_mult.clone_from(&self.discomfort);
            route.run_denied_wait.clone_from(&self.extra_wait_s);
            return;
        }
        for p in 0..NUM_ROUTING_PERIODS {
            route.seg_crowd_mult_by_period[p].clone_from(&self.discomfort[p]);
            route.stop_denied_wait_by_period[p].clone_from(&self.extra_wait_s[p]);
        }
        for (run, times) in route.timetable.iter().enumerate() {
            let p = routing_period(times[0][1]);
            route.run_crowd_mult[run].clone_from(&self.discomfort[p]);
            route.run_denied_wait[run].clone_from(&self.extra_wait_s[p]);
        }
    }
}

/// Passes vehicle loads of one iteration on to the transit routing of the next.
#[derive(Clone)]
pub(crate) struct TransitFeedback {
    timetables: TimetableLoads,
    routes: Vec<RouteCrowding>,
}

impl TransitFeedback {
    pub fn new(network: &RaptorNetwork, timetables: TimetableLoads) -> Self {
        let neutral = |route| RouteCrowding::neutral(route, timetables);
        Self {
            timetables,
            routes: network.routes.iter().map(neutral).collect(),
        }
    }

    pub fn apply(&self, network: &mut RaptorNetwork) {
        for (route, crowding) in network.routes.iter_mut().zip(&self.routes) {
            crowding.apply(route);
        }
    }

    /// Moves the crowding state by `step` towards the given loads and returns the largest
    /// change. Hours of a period count by the passengers who experience them.
    pub fn update(&mut self, loads: &TransitLoads, step: f32) -> f32 {
        let network = loads.network;
        let mut fresh = Self::new(network, self.timetables);
        let mut weights: HashMap<(usize, usize), (Vec<f32>, Vec<f32>)> = HashMap::new();
        for load in &loads.services {
            let crowding = &mut fresh.routes[load.route];
            let service = if load.per_run {
                load.slot
            } else {
                routing_period(load.slot as u32 * 3600)
            };
            let discomfort = &mut crowding.discomfort[service];
            let extra_wait = &mut crowding.extra_wait_s[service];
            let (riding, boarding) = weights
                .entry((load.route, service))
                .or_insert_with(|| (vec![0.0; discomfort.len()], vec![0.0; extra_wait.len()]));
            let average = |mean: &mut f32, total: &mut f32, value: f32, weight: f32| {
                if weight > 0.0 {
                    *total += weight;
                    *mean += (value - *mean) * weight / *total;
                }
            };
            for (s, stop) in load.stops.iter().enumerate() {
                let wait = stop.missed_vehicles() * load.headway_s;
                average(&mut extra_wait[s], &mut boarding[s], wait, stop.boarding);
                if s < discomfort.len() {
                    let value = crowding_multiplier(stop.load);
                    average(&mut discomfort[s], &mut riding[s], value, stop.load);
                }
            }
        }
        self.routes
            .iter_mut()
            .zip(&fresh.routes)
            .map(|(state, fresh)| state.blend(fresh, step))
            .fold(0.0, f32::max)
    }
}
