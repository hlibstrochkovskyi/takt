use crate::common::{SimConfig, SimMetrics};
use crate::meso::road_queues::SampledTrajectory;
use core_types::{EdgeId, MetersXY, StageTiming};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SimProgress {
    pub iteration: u32,
    pub total_iterations: u32,
    pub fraction: f32,
    pub message: String,
}

pub type SimProgressSink = Arc<dyn Fn(SimProgress) + Send + Sync>;

/// Timed polyline of one transit vehicle run.
#[derive(Debug, Clone)]
pub struct DirectTrajectory {
    pub mode: u8,
    pub points_xy: Vec<MetersXY>,
    pub timestamps_s: Vec<f32>,
}

/// Per-trip results kept for select-link analysis and the agent inspector.
#[derive(Debug, Clone, Default)]
pub struct SimXRayIndex {
    /// Car trips (indices into `demand.trips`) and their `(start, end)` in `car_path_edges`.
    pub car_trip_indices: Vec<u32>,
    pub car_path_ranges: Vec<(u32, u32)>,
    pub car_path_edges: Vec<EdgeId>,
    /// `TravelMode` per trip, 255 if the trip could not be made.
    pub trip_mode: Vec<u8>,
    /// Door-to-door time per trip. For unfinished trips the time until midnight.
    pub trip_duration_s: Vec<f32>,
    pub departure_s: Vec<u32>,
    pub completed: Vec<bool>,
}

/// Index of a percentile in a sorted list.
#[inline]
pub(super) fn percentile_idx(len: usize, pct: f32) -> usize {
    ((len.saturating_sub(1)) as f32 * pct).round() as usize
}

impl SimXRayIndex {
    pub fn completed_times(&self) -> Arc<[Option<f32>]> {
        self.completed
            .iter()
            .zip(&self.trip_duration_s)
            .map(|(&done, &time)| done.then_some(time))
            .collect()
    }

    /// Compares trips completed in both runs of the same demand. Returns the number of trips
    /// they represent and the change of the mean and of the 90th percentile in minutes.
    pub fn paired_times(
        &self,
        base: &[Option<f32>],
        scale: u16,
    ) -> (u32, Option<f32>, Option<f32>) {
        if base.len() != self.completed.len() || base.len() != self.trip_duration_s.len() {
            return (0, None, None);
        }
        let (mut before, mut after): (Vec<f32>, Vec<f32>) = base
            .iter()
            .enumerate()
            .filter(|&(i, _)| self.completed[i])
            .filter_map(|(i, time)| Some(((*time)?, self.trip_duration_s[i])))
            .unzip();
        if before.is_empty() {
            return (0, None, None);
        }
        let n = before.len();
        let change: f64 = before
            .iter()
            .zip(&after)
            .map(|(&b, &a)| (a - b) as f64)
            .sum();
        let idx = percentile_idx(n, 0.90);
        let p90 = |v: &mut Vec<f32>| *v.select_nth_unstable_by(idx, f32::total_cmp).1;
        (
            (n as u32).saturating_mul(scale as u32),
            Some((change / n as f64 / 60.0) as f32),
            Some((p90(&mut after) - p90(&mut before)) / 60.0),
        )
    }
}

/// Result of a 24-hour simulation.
#[derive(Debug)]
pub struct SimOutput {
    pub config: SimConfig,
    pub metrics: SimMetrics,
    /// Road travel times `[period][edge]` of the final iteration.
    pub period_road_tt: Vec<Vec<f32>>,
    /// Delay share (0..=1000) per edge and 15-minute bin.
    pub edge_congestion_x1000: Vec<u16>,
    /// Sampled car, walk and bike trips.
    pub sampled_trajectories: Vec<SampledTrajectory>,
    pub transit_trajectories: Vec<DirectTrajectory>,
    pub xray: SimXRayIndex,
    pub timings: Vec<StageTiming>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::SimMetrics;

    #[test]
    fn only_trips_completed_in_both_runs_are_compared() {
        let run = SimXRayIndex {
            completed: vec![true, false, true],
            trip_duration_s: vec![120.0, 12.0, 500.0],
            ..Default::default()
        };
        let base = [Some(180.0), Some(30.0), None];
        assert_eq!(run.paired_times(&base, 2), (2, Some(-1.0), Some(-1.0)));
        assert_eq!(run.paired_times(&[None; 3], 2), (0, None, None));
    }

    #[test]
    fn people_left_behind_pay_no_fare() {
        let metrics = SimMetrics {
            transit_trips: 10,
            denied_boardings: 2,
            ..Default::default()
        };
        assert_eq!(metrics.fare_journeys(), 8);
    }
}
