//! Lines and stops: service, running times and the number of vehicles.

use crate::metro_profile::MetroVerticalProfile;
use crate::modes::{kinematic_segment_time_s, TransitMode};
use core_types::junction::uniform_signal_delay_s;
use core_types::{CityWorld, DepotId, EdgeId, LineId, MetersXY, NodeId, StopId};
use serde::{Deserialize, Serialize};

/// Green time a vehicle with signal priority gains, as a share of the cycle. Roughly halves the
/// red-phase wait, the upper end of what cities measure.
const TSP_GREEN_EXTENSION: f32 = 0.15;
/// Share of the delay of cars that a line on its own track still has where it shares the street
/// at crossings, and the most it can lose per edge.
const OWN_TRACK_DELAY_SHARE: f32 = 0.20;
const OWN_TRACK_MAX_DELAY_S: f32 = 35.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum LockState {
    ExistingLocked = 0,
    ExistingEditable = 1,
    ManualLocked = 2,
    Proposed = 3,
}

impl LockState {
    pub const fn is_locked(self) -> bool {
        matches!(self, Self::ExistingLocked | Self::ManualLocked)
    }

    /// Built already, so it needs no investment.
    pub const fn is_existing(self) -> bool {
        matches!(self, Self::ExistingLocked | Self::ExistingEditable)
    }
}

/// Seconds between two vehicles by time of day.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ServiceProfile {
    /// 6:30 to 9:30 and 16:00 to 19:00.
    pub peak_headway_s: u32,
    /// 5:30 to 6:30, 9:30 to 16:00 and 19:00 to 23:00.
    pub offpeak_headway_s: u32,
    /// 23:00 to 5:30, `None` without service at night.
    pub night_headway_s: Option<u32>,
}

impl ServiceProfile {
    pub fn default_for(mode: TransitMode) -> Self {
        let (peak_headway_s, offpeak_headway_s, night_headway_s) = match mode {
            TransitMode::Metro => (180, 360, None),
            TransitMode::Tram => (300, 480, Some(1200)),
            TransitMode::Brt => (240, 420, Some(1200)),
            TransitMode::Bus => (420, 720, Some(1800)),
        };
        Self {
            peak_headway_s,
            offpeak_headway_s,
            night_headway_s,
        }
    }

    /// Headway at a second of the day, `None` without service.
    pub fn headway_at_s(&self, sec: u32) -> Option<u32> {
        let tenth_of_hour = ((sec % 86_400) * 10) / 3600;
        match tenth_of_hour {
            65..95 | 160..190 => Some(self.peak_headway_s.max(30)),
            55..230 => Some(self.offpeak_headway_s.max(30)),
            _ => self.night_headway_s.map(|headway| headway.max(60)),
        }
    }

    /// Departures per direction between two seconds of the day.
    pub fn departures_between(&self, start: u32, end: u32) -> f32 {
        let changes = [0, 19_800, 23_400, 34_200, 57_600, 68_400, 82_800, 86_400];
        let parts = changes.windows(2).filter_map(|part| {
            let duration = end.min(part[1]).saturating_sub(start.max(part[0]));
            Some(duration as f32 / self.headway_at_s(part[0])? as f32)
        });
        parts.sum()
    }

    pub fn daily_departures_per_dir(&self) -> f32 {
        self.departures_between(0, 86_400)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Station {
    pub id: StopId,
    pub name: String,
    pub xy: MetersXY,
    pub surface_elev_m: f32,
    pub platform_elev_m: f32,
    /// Node of the street network where passengers enter.
    pub snapped_node: NodeId,
    pub mode: TransitMode,
    /// Time from the street to the platform.
    pub vertical_access_s: f32,
    pub is_park_and_ride: bool,
}

impl Station {
    #[inline]
    pub fn depth_m(&self) -> f32 {
        (self.surface_elev_m - self.platform_elev_m).max(0.0)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransitLine {
    pub id: LineId,
    pub name: String,
    pub color: [u8; 3],
    pub mode: TransitMode,
    pub lock_state: LockState,
    /// The line has its own lane, which takes one from the cars.
    pub dedicated_lane: bool,
    /// Traffic signals turn green earlier or stay green longer for the line.
    pub tsp_enabled: bool,
    pub is_loop: bool,
    pub forward_stops: Vec<StopId>,
    pub reverse_stops: Vec<StopId>,
    /// Streets in both directions, empty for a metro.
    pub forward_edges: Vec<EdgeId>,
    pub reverse_edges: Vec<EdgeId>,
    /// Alignment of the tunnel of a metro.
    pub metro_profile: Option<MetroVerticalProfile>,
    pub service: ServiceProfile,
    pub depot_id: Option<DepotId>,
    /// Vehicles can turn at the ends without delaying others.
    pub has_turnback_sidings: bool,
    /// Longest round trip of the day with simulated road times, without the break at the ends.
    #[serde(default)]
    pub planning_cycle_s: Option<f32>,
    /// Runs of an imported timetable in the forward direction, each with `[arrival, departure]`
    /// per stop in seconds from midnight. Empty for lines with a headway.
    #[serde(default)]
    pub timetable: Vec<Vec<[u32; 2]>>,
}

impl TransitLine {
    /// Seconds from the first stop to each stop. `road_time` is the time of cars on an edge. Only
    /// its excess over the free flow delays the line, as it has its own speed.
    pub fn direction_times_s(
        &self,
        world: &CityWorld,
        stops: &[Station],
        reverse: bool,
        road_time: impl Fn(usize) -> f32,
    ) -> Vec<f32> {
        let (ids, edges) = match reverse {
            true => (&self.reverse_stops, &self.reverse_edges),
            false => (&self.forward_stops, &self.forward_edges),
        };
        if ids.len() < 2 {
            return vec![0.0; ids.len()];
        }
        if let Some(times) = self.timetable_times_s(ids.len()).filter(|_| !reverse) {
            return times;
        }
        let dwell_s = self.mode.spec().dwell_time_s;
        let graph = &world.graph;
        let edges = if self.mode == TransitMode::Metro {
            &[][..]
        } else {
            &edges[..]
        };
        let mut times = vec![0.0; ids.len()];
        let mut next = 1;
        let mut running = 0.0;
        for &edge in edges
            .iter()
            .filter(|edge| edge.as_usize() < graph.num_edges())
        {
            running += self.edge_time_s(world, edge, road_time(edge.as_usize()));
            let node = graph.edge_targets[edge.as_usize()];
            let stop = ids.get(next).and_then(|id| stops.get(id.as_usize()));
            if stop.is_some_and(|stop| stop.snapped_node == node) {
                times[next] = running + next as f32 * dwell_s;
                next += 1;
            }
        }
        if next == ids.len() {
            times[next - 1] = running + (next - 1) as f32 * dwell_s;
            return times;
        }
        self.spread_over_stops(ids, stops, running)
    }

    /// Mean of the runs in the timetable, `None` without one.
    fn timetable_times_s(&self, stops: usize) -> Option<Vec<f32>> {
        let runs: Vec<_> = self
            .timetable
            .iter()
            .filter(|run| run.len() == stops)
            .collect();
        if runs.is_empty() {
            return None;
        }
        let mean = |stop: usize| {
            let times = runs
                .iter()
                .map(|run| run[stop][0].saturating_sub(run[0][1]) as f32);
            times.sum::<f32>() / runs.len() as f32
        };
        Some(
            (0..stops)
                .map(|stop| if stop == 0 { 0.0 } else { mean(stop) })
                .collect(),
        )
    }

    fn edge_time_s(&self, world: &CityWorld, edge: EdgeId, road_time_s: f32) -> f32 {
        let graph = &world.graph;
        let e = edge.as_usize();
        let speed = graph.edge_max_speed_mps[e]
            .min(self.mode.spec().cruise_speed_mps)
            .max(0.5);
        let signal_s = match graph.signal_delay_s(edge) {
            wait if wait > 0.0 && self.tsp_enabled => {
                uniform_signal_delay_s(graph.edge_green_ratio[e] + TSP_GREEN_EXTENSION)
            }
            wait => wait,
        };
        let car_delay_s = (road_time_s - graph.free_flow_time_s(edge)).max(0.0);
        let own_track = matches!(self.mode, TransitMode::Tram | TransitMode::Brt);
        let delay_s = if !self.dedicated_lane {
            car_delay_s
        } else if graph.edge_lanes[e] >= 2 {
            0.0
        } else if own_track {
            (car_delay_s * OWN_TRACK_DELAY_SHARE).min(OWN_TRACK_MAX_DELAY_S)
        } else {
            car_delay_s
        };
        graph.edge_length_m[e] / speed + signal_s + delay_s
    }

    /// Times for a line whose stops are not all on its streets: the running time is divided by the
    /// distances between the stops. Without streets it follows from acceleration and top speed.
    fn spread_over_stops(&self, ids: &[StopId], stops: &[Station], running_s: f32) -> Vec<f32> {
        let spec = self.mode.spec();
        let mut times = vec![0.0; ids.len()];
        let mut sum = 0.0;
        for (i, pair) in ids.windows(2).enumerate() {
            if let (Some(a), Some(b)) =
                (stops.get(pair[0].as_usize()), stops.get(pair[1].as_usize()))
            {
                let distance = a.xy.distance_to(b.xy);
                sum += match running_s > 0.0 {
                    true => distance.max(0.01),
                    false => kinematic_segment_time_s(distance, &spec, None),
                };
            }
            times[i + 1] = sum;
        }
        let scale = if running_s > 0.0 && sum > 0.0 {
            running_s / sum
        } else {
            1.0
        };
        for (i, time) in times.iter_mut().enumerate() {
            *time = *time * scale + i as f32 * spec.dwell_time_s;
        }
        times
    }

    pub fn free_flow_one_way_time_s(&self, world: &CityWorld, stops: &[Station]) -> f32 {
        self.one_way_time_s(world, stops, false, &[])
    }

    fn one_way_time_s(
        &self,
        world: &CityWorld,
        stops: &[Station],
        reverse: bool,
        road_times: &[f32],
    ) -> f32 {
        let road_time = |edge: usize| road_times.get(edge).copied().unwrap_or(0.0);
        let times = self.direction_times_s(world, stops, reverse, road_time);
        times.last().copied().unwrap_or(0.0)
    }

    fn cycle_s(&self, world: &CityWorld, stops: &[Station], road_times: &[f32]) -> f32 {
        let there = self.one_way_time_s(world, stops, false, road_times);
        match self.is_loop {
            true => there,
            false => there + self.one_way_time_s(world, stops, true, road_times),
        }
    }

    pub fn round_trip_free_flow_time_s(&self, world: &CityWorld, stops: &[Station]) -> f32 {
        self.cycle_s(world, stops, &[])
    }

    /// The longer round trip of both peaks. `period_road_times` has one list per routing period.
    pub fn peak_cycle_s(
        &self,
        world: &CityWorld,
        stops: &[Station],
        period_road_times: &[Vec<f32>],
    ) -> f32 {
        const PEAKS: [usize; 2] = [1, 3];
        let peaks = PEAKS
            .iter()
            .filter_map(|&period| period_road_times.get(period));
        peaks
            .map(|road_times| self.cycle_s(world, stops, road_times))
            .reduce(f32::max)
            .unwrap_or_else(|| self.round_trip_free_flow_time_s(world, stops))
    }

    pub fn planning_round_trip_s(&self, world: &CityWorld, stops: &[Station]) -> f32 {
        self.planning_cycle_s
            .unwrap_or_else(|| self.round_trip_free_flow_time_s(world, stops))
    }

    pub fn one_way_length_m(&self, world: &CityWorld, stops: &[Station]) -> f32 {
        if let Some(tunnel) = &self.metro_profile {
            return tunnel.total_length_m;
        }
        if !self.forward_edges.is_empty() {
            return length_of(world, &self.forward_edges);
        }
        let pairs = self.forward_stops.windows(2).filter_map(|pair| {
            let from = stops.get(pair[0].as_usize())?;
            Some(from.xy.distance_to(stops.get(pair[1].as_usize())?.xy))
        });
        pairs.sum()
    }

    /// Length of a round trip, which for a loop or a one-way line is a single run.
    pub fn round_trip_length_m(&self, world: &CityWorld, stops: &[Station]) -> f32 {
        let there = self.one_way_length_m(world, stops);
        if self.is_loop || self.reverse_stops.is_empty() {
            there
        } else if self.mode == TransitMode::Metro || self.reverse_edges.is_empty() {
            2.0 * there
        } else {
            there + length_of(world, &self.reverse_edges)
        }
    }

    /// Vehicles in service during the peak, and all vehicles including spares.
    pub fn fleet_requirement_from_round_trip(&self, round_trip_s: f32) -> (u32, u32) {
        let spec = self.mode.spec();
        let in_service = if self.timetable.is_empty() {
            let cycle_s = round_trip_s * (1.0 + spec.recovery_ratio);
            let headway_s = self.service.peak_headway_s.max(spec.min_headway_s);
            (cycle_s / headway_s as f32).ceil().max(1.0) as u32
        } else {
            self.simultaneous_runs()
        };
        let all = (in_service as f32 * (1.0 + spec.spare_fleet_ratio)).ceil();
        (in_service, all as u32)
    }

    /// Largest number of runs of the timetable at the same time. This is the least number of
    /// vehicles, since a timetable does not tell which runs follow each other.
    fn simultaneous_runs(&self) -> u32 {
        let mut changes: Vec<(u32, i32)> = Vec::new();
        for run in &self.timetable {
            if let (Some(first), Some(last)) = (run.first(), run.last()) {
                changes.push((first[1], 1));
                changes.push((last[0].max(first[1] + 1), -1));
            }
        }
        changes.sort_unstable();
        let (mut now, mut most) = (0, 0);
        for (_, change) in changes {
            now += change;
            most = most.max(now);
        }
        most as u32
    }
}

fn length_of(world: &CityWorld, edges: &[EdgeId]) -> f32 {
    edges
        .iter()
        .filter_map(|edge| world.graph.edge_length_m.get(edge.as_usize()))
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn service_changes_at_the_boundaries_of_the_peaks() {
        let service = ServiceProfile {
            peak_headway_s: 300,
            offpeak_headway_s: 600,
            night_headway_s: None,
        };
        assert_eq!(service.departures_between(0, 21_600), 3.0);
        assert_eq!(service.departures_between(21_600, 36_000), 42.0);
        assert_eq!(service.departures_between(79_200, 86_400), 6.0);
        assert_eq!(service.daily_departures_per_dir(), 141.0);
    }
}
