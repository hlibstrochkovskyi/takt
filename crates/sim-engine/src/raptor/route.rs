use super::RaptorObjective;
use crate::common::{routing_period, NUM_ROUTING_PERIODS};
use core_types::{EdgeId, LineId, StopId};
use transit_model::{ServiceProfile, TransitMode};

/// Single directional transit pattern compiled for fast RAPTOR scanning.
#[derive(Debug, Clone)]
pub struct RaptorRoute {
    pub route_idx: u32,
    pub line_id: LineId,
    pub dir: u8,
    pub mode: TransitMode,
    pub stops: Vec<StopId>,
    /// Cumulative in-vehicle run time (seconds) from stop 0 to stop `k`, per routing period (0..6).
    pub cum_time_by_period: [Vec<f32>; NUM_ROUTING_PERIODS],
    /// Multiplicative in-vehicle crowding discomfort factor (`>= 1.0`) per segment `(k -> k+1)` per period.
    /// Affects generalized cost only (does not fabricate clock travel time).
    pub seg_crowd_mult_by_period: [Vec<f32>; NUM_ROUTING_PERIODS],
    /// Expected denied-boarding extra wait (seconds) at boarding stop position `k` per period.
    /// Charged ONCE upon boarding (affects both clock time and generalized cost).
    pub stop_denied_wait_by_period: [Vec<f32>; NUM_ROUTING_PERIODS],
    pub vehicle_capacity: u32,
    pub service: ServiceProfile,
    /// Surface road edges (empty for underground Metro).
    pub road_edges: Vec<EdgeId>,
    pub timetable: Vec<Vec<[u32; 2]>>,
    /// Per-run in-vehicle crowding multiplier `[run_idx][seg]` for scheduled GTFS routes (`>= 1.0`).
    pub run_crowd_mult: Vec<Vec<f32>>,
    /// Per-run denied-boarding wait penalty (seconds) `[run_idx][stop_pos]` for scheduled GTFS routes.
    pub run_denied_wait: Vec<Vec<f32>>,
    // Sorted `(departure_s, run_idx)` per stop within this FIFO (non-overtaking) run group.
    pub(super) departures: Vec<Vec<(u32, usize)>>,
}

impl RaptorRoute {
    pub fn departures_in_period(&self, p: usize) -> f32 {
        let bounds = [0, 6, 10, 15, 19, 22, 24];
        if self.timetable.is_empty() {
            self.service
                .departures_between(bounds[p] * 3600, bounds[p + 1] * 3600)
        } else {
            self.timetable
                .iter()
                .filter(|run| run[0][1] < 86_400 && routing_period(run[0][1]) == p)
                .count() as f32
        }
    }

    pub(super) fn boarding_candidates(
        &self,
        pos: usize,
        ready: f32,
        objective: RaptorObjective,
    ) -> ([Option<(f32, usize, Option<usize>, f32)>; 3], usize) {
        let mut out = [None; 3];
        let sec = ready.ceil() as u32;
        if sec >= 86400 {
            return (out, 0);
        }
        if self.timetable.is_empty() {
            let p = routing_period(sec);
            let penalty = self.stop_denied_wait_by_period[p][pos];
            if let Some(hw) = self.service.headway_at_s(sec) {
                let hw_f = hw as f32;
                out[0] = Some((hw_f * 0.5 + penalty, p, None, hw_f));
                return (out, 1);
            }
            return (out, 0);
        }
        let Some(times) = self.departures.get(pos) else {
            return (out, 0);
        };
        let idx = times.partition_point(|&(t, _)| (t as f32) < ready);
        let Some(slice) = times.get(idx..(idx + 3).min(times.len())) else {
            return (out, 0);
        };
        if objective == RaptorObjective::Clock {
            // Clock-only routing: earliest feasible departure with minimal denied-boarding wait dominates.
            let mut best: Option<(f32, usize, usize)> = None;
            for &(t, run) in slice {
                if t >= 86400 {
                    break;
                }
                let pen = self
                    .run_denied_wait
                    .get(run)
                    .and_then(|v| v.get(pos))
                    .copied()
                    .unwrap_or(0.0);
                let wait = (t as f32 - ready) + pen;
                if best.map(|(bw, _, _)| wait < bw).unwrap_or(true) {
                    best = Some((wait, routing_period(self.timetable[run][0][1]), run));
                }
                if pen <= 0.0 {
                    break;
                }
            }
            if let Some((wait, p, run)) = best {
                out[0] = Some((wait, p, Some(run), 0.0));
                return (out, 1);
            }
            return (out, 0);
        }
        // Generalized-cost routing: retain up to 3 consecutive runs whenever an earlier run carries
        // denied-boarding delay OR downstream in-vehicle crowding (`crowd_mult > 1.0`), stopping as
        // soon as an uncrowded zero-penalty run is reached (which strictly dominates all later runs!).
        let mut count = 0usize;
        for &(t, run) in slice {
            if t >= 86400 {
                break;
            }
            let pen = self
                .run_denied_wait
                .get(run)
                .and_then(|v| v.get(pos))
                .copied()
                .unwrap_or(0.0);
            let has_crowding = self
                .run_crowd_mult
                .get(run)
                .and_then(|v| v.get(pos..))
                .is_some_and(|tail| tail.iter().any(|&m| m > 1.0 + 1e-4));
            let wait = (t as f32 - ready) + pen;
            out[count] = Some((
                wait,
                routing_period(self.timetable[run][0][1]),
                Some(run),
                0.0,
            ));
            count += 1;
            if pen <= 0.0 && !has_crowding {
                break;
            }
        }
        (out, count)
    }
}
