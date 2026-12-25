use super::RaptorObjective;
use crate::common::{
    routing_period, NUM_ROUTING_PERIODS, PERIOD_HOURS, PERIOD_START_HOUR, SECONDS_PER_DAY,
};
use core_types::{CityWorld, EdgeId, LineId, StopId};
use transit_model::{ServiceProfile, TransitLine, TransitMode, TransitNetwork};

/// Runs that a waiting passenger considers.
const MAX_OPTIONS: usize = 3;

/// Arrival and departure at every stop of one vehicle.
type Run = Vec<[u32; 2]>;

/// One direction of a line. A line with a timetable has several routes if faster runs overtake
/// slower ones, because the search relies on the order of the runs.
#[derive(Debug, Clone)]
pub struct RaptorRoute {
    pub route_idx: u32,
    pub line_id: LineId,
    pub dir: u8,
    pub mode: TransitMode,
    pub stops: Vec<StopId>,
    /// Riding time from the first stop to each stop, for every routing period.
    pub cum_time_by_period: [Vec<f32>; NUM_ROUTING_PERIODS],
    /// How much worse than its duration the ride to the next stop feels because of crowding.
    pub seg_crowd_mult_by_period: [Vec<f32>; NUM_ROUTING_PERIODS],
    /// Expected extra wait at each stop because vehicles are full.
    pub stop_denied_wait_by_period: [Vec<f32>; NUM_ROUTING_PERIODS],
    pub vehicle_capacity: u32,
    pub service: ServiceProfile,
    /// Empty for lines in tunnels.
    pub road_edges: Vec<EdgeId>,
    pub timetable: Vec<Run>,
    /// Like `seg_crowd_mult_by_period`, for each run of the timetable.
    pub run_crowd_mult: Vec<Vec<f32>>,
    /// Like `stop_denied_wait_by_period`, for each run of the timetable.
    pub run_denied_wait: Vec<Vec<f32>>,
    /// Departures at each stop with their runs, sorted by time.
    departures: Vec<Vec<(u32, usize)>>,
}

/// A departure that a waiting passenger can take.
#[derive(Clone, Copy)]
pub(super) struct Departure {
    pub wait_s: f32,
    pub period: usize,
    /// `None` without a timetable.
    pub run: Option<usize>,
    /// Zero with a timetable.
    pub headway_s: f32,
}

impl RaptorRoute {
    /// The routes of one direction of a line. `road_times` has the travel time of every edge in
    /// every routing period.
    pub(super) fn of_direction(
        world: &CityWorld,
        net: &TransitNetwork,
        line: &TransitLine,
        reverse: bool,
        road_times: &[Vec<f32>],
    ) -> Vec<Self> {
        let (stops, edges) = if reverse {
            (&line.reverse_stops, &line.reverse_edges)
        } else {
            (&line.forward_stops, &line.forward_edges)
        };
        let known = stops.iter().all(|stop| stop.as_usize() < net.stops.len());
        let has_direction = (2..=usize::from(u16::MAX)).contains(&stops.len());
        if !known || !has_direction || (reverse && line.is_loop) {
            return Vec::new();
        }

        let cum_time_by_period: [Vec<f32>; NUM_ROUTING_PERIODS] = std::array::from_fn(|p| {
            line.direction_times_s(world, &net.stops, reverse, |edge| {
                road_times
                    .get(p)
                    .and_then(|times| times.get(edge))
                    .copied()
                    .unwrap_or(0.0)
            })
        });
        let comfortable = || vec![1.0f32; stops.len() - 1];
        let no_wait = || vec![0.0f32; stops.len()];
        let route = |timetable: Vec<Run>| Self {
            route_idx: 0,
            line_id: line.id,
            dir: u8::from(reverse),
            mode: line.mode,
            stops: stops.clone(),
            cum_time_by_period: cum_time_by_period.clone(),
            seg_crowd_mult_by_period: std::array::from_fn(|_| comfortable()),
            stop_denied_wait_by_period: std::array::from_fn(|_| no_wait()),
            vehicle_capacity: line.mode.spec().vehicle_capacity,
            service: line.service,
            road_edges: edges.clone(),
            run_crowd_mult: vec![comfortable(); timetable.len()],
            run_denied_wait: vec![no_wait(); timetable.len()],
            departures: departures_by_stop(&timetable, stops.len()),
            timetable,
        };
        if line.timetable.is_empty() {
            return vec![route(Vec::new())];
        }
        let runs = line
            .timetable
            .iter()
            .filter(|run| run.len() == stops.len())
            .cloned();
        without_overtaking(runs.collect())
            .into_iter()
            .map(route)
            .collect()
    }

    pub fn departures_in_period(&self, p: usize) -> f32 {
        if self.timetable.is_empty() {
            let start = PERIOD_START_HOUR[p] * 3600;
            return self
                .service
                .departures_between(start, start + PERIOD_HOURS[p] as u32 * 3600);
        }
        let starts = self.timetable.iter().map(|run| run[0][1]);
        starts
            .filter(|&s| s < SECONDS_PER_DAY && routing_period(s) == p)
            .count() as f32
    }

    /// The next departures at a stop that a passenger who is there at the time `ready_s` may
    /// choose. Later runs only matter if they are less crowded than the ones before.
    pub(super) fn departures_after(
        &self,
        pos: usize,
        ready_s: f32,
        objective: RaptorObjective,
    ) -> impl Iterator<Item = Departure> {
        let mut options = [None; MAX_OPTIONS];
        let second = ready_s.ceil() as u32;
        if second >= SECONDS_PER_DAY {
            return options.into_iter().flatten();
        }
        if self.timetable.is_empty() {
            let period = routing_period(second);
            options[0] = self.service.headway_at_s(second).map(|headway| {
                let headway_s = headway as f32;
                let denied_s = self.stop_denied_wait_by_period[period][pos];
                Departure {
                    wait_s: headway_s * 0.5 + denied_s,
                    period,
                    run: None,
                    headway_s,
                }
            });
            return options.into_iter().flatten();
        }

        let times = &self.departures[pos];
        let next = times.partition_point(|&(time, _)| (time as f32) < ready_s);
        let today = times[next..]
            .iter()
            .take_while(|(time, _)| *time < SECONDS_PER_DAY);
        for (option, &(time, run)) in options.iter_mut().zip(today) {
            let denied_s = self.run_denied_wait[run][pos];
            *option = Some(Departure {
                wait_s: time as f32 - ready_s + denied_s,
                period: routing_period(self.timetable[run][0][1]),
                run: Some(run),
                headway_s: 0.0,
            });
            let crowded = objective == RaptorObjective::Generalized
                && self.run_crowd_mult[run][pos..]
                    .iter()
                    .any(|&factor| factor > 1.0 + 1e-4);
            if denied_s <= 0.0 && !crowded {
                break;
            }
        }
        if objective == RaptorObjective::Clock {
            let waits = options.iter().flatten().copied();
            options = [
                waits.min_by(|a, b| a.wait_s.total_cmp(&b.wait_s)),
                None,
                None,
            ];
        }
        options.into_iter().flatten()
    }
}

/// Divides the runs into groups in which nobody overtakes (Delling, Pajor & Werneck 2015).
fn without_overtaking(mut runs: Vec<Run>) -> Vec<Vec<Run>> {
    runs.sort_by_key(|run| (run[0][1], run[run.len() - 1][0]));
    let mut groups: Vec<Vec<Run>> = Vec::new();
    for run in runs {
        let is_behind = |other: &Run| {
            other
                .iter()
                .zip(&run)
                .all(|(first, then)| first[0] <= then[0] && first[1] <= then[1])
        };
        match groups
            .iter_mut()
            .find(|group| group.last().is_some_and(is_behind))
        {
            Some(group) => group.push(run),
            None => groups.push(vec![run]),
        }
    }
    groups
}

fn departures_by_stop(timetable: &[Run], stops: usize) -> Vec<Vec<(u32, usize)>> {
    let at_stop = |stop: usize| {
        let mut times: Vec<(u32, usize)> = timetable
            .iter()
            .enumerate()
            .map(|(i, run)| (run[stop][1], i))
            .collect();
        times.sort_unstable();
        times
    };
    (0..stops).map(at_stop).collect()
}
