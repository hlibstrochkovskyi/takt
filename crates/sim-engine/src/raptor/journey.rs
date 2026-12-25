use super::query::{DirectRide, StopReach, MAX_RIDES, WAIT_SHARE, WAIT_WEIGHT};
use super::{RaptorNetwork, RaptorObjective, RaptorScratch, VehicleAccess};
use core_types::MetersXY;
use demand_gen::SplitMix64;

/// Most lines combined into one common-lines strategy.
const MAX_PARALLEL_LINES: usize = 6;

/// One ride within a journey.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct TransitLeg {
    pub route_idx: u32,
    pub board_pos: u16,
    pub alight_pos: u16,
    pub service_period: u8,
    /// Scheduled run within the route's timetable, `None` for frequency-based service.
    pub run_idx: Option<u32>,
}

/// Expected journey between two points. Either up to three rides in sequence, or a choice
/// between parallel direct lines where the traveller takes whichever comes first.
#[derive(Debug, Clone, Copy)]
pub struct TransitJourney {
    pub total_generalized_s: f32,
    pub total_clock_s: f32,
    /// True if `legs` are alternatives rather than consecutive rides.
    pub parallel_lines: bool,
    num_legs: u8,
    legs: [TransitLeg; MAX_PARALLEL_LINES],
    /// Probability and door-to-door time of each alternative.
    leg_weights: [f32; MAX_PARALLEL_LINES],
    leg_clock_s: [f32; MAX_PARALLEL_LINES],
}

/// The journey one traveller actually makes.
#[derive(Debug, Clone, Copy, Default)]
pub struct TransitRide {
    pub generalized_s: f32,
    pub clock_s: f32,
    num_legs: u8,
    legs: [TransitLeg; MAX_RIDES],
}

impl TransitRide {
    pub fn legs(&self) -> &[TransitLeg] {
        &self.legs[..self.num_legs as usize]
    }

    pub fn transfers(&self) -> u32 {
        (self.num_legs as u32).saturating_sub(1)
    }
}

impl TransitJourney {
    pub fn legs(&self) -> &[TransitLeg] {
        &self.legs[..self.num_legs as usize]
    }

    /// Boarding probabilities of the parallel lines, empty for a sequence of rides.
    pub fn line_shares(&self) -> &[f32] {
        if self.parallel_lines {
            &self.leg_weights[..self.num_legs as usize]
        } else {
            &[]
        }
    }

    pub fn transfers(&self) -> u32 {
        if self.parallel_lines {
            0
        } else {
            (self.num_legs as u32).saturating_sub(1)
        }
    }

    /// Draws the line a given traveller boards. The same trip always gets the same draw.
    pub fn realize(&self, seed: u64, trip: usize) -> TransitRide {
        let mut ride = TransitRide {
            generalized_s: self.total_generalized_s,
            clock_s: self.total_clock_s,
            ..TransitRide::default()
        };
        if !self.parallel_lines {
            ride.num_legs = self.num_legs.min(MAX_RIDES as u8);
            ride.legs.copy_from_slice(&self.legs[..MAX_RIDES]);
            return ride;
        }
        let u = SplitMix64::derived(seed, trip as u64, 0x11E5_0001).next_f32();
        let mut cumulative = 0.0;
        let last = self.num_legs as usize - 1;
        let line = self.leg_weights[..last]
            .iter()
            .position(|w| {
                cumulative += w;
                u < cumulative
            })
            .unwrap_or(last);
        ride.num_legs = 1;
        ride.legs[0] = self.legs[line];
        ride.clock_s = self.leg_clock_s[line];
        ride
    }
}

impl RaptorNetwork {
    /// Best journey of the last query to a destination described by its egress stops.
    pub fn journey(&self, sc: &RaptorScratch, egress: &[StopReach]) -> Option<TransitJourney> {
        let mut best: Option<(usize, f32, f32)> = None;
        for e in egress {
            let s = e.stop as usize;
            if sc.best_round[s] == 0 {
                continue;
            }
            let cost = sc.best_cost[s] + e.cost_s;
            let clock = sc.best_clock[s] + e.clock_s;
            if best.is_none_or(|(_, g, c)| sc.objective.is_better(cost, clock, g, c)) {
                best = Some((s, cost, clock));
            }
        }
        let (last_stop, cost, clock) = best?;
        self.common_lines(sc, egress, cost, clock)
            .or_else(|| self.sequence(sc, last_stop, cost, clock))
    }

    /// Same as `journey` for a point, using every vehicle the network allows at the far end.
    pub fn journey_to(&self, sc: &RaptorScratch, destination: MetersXY) -> Option<TransitJourney> {
        let mut egress = Vec::new();
        let walk = VehicleAccess::default();
        self.egress_stops(destination, 0.0, walk, sc.objective, &mut egress);
        self.journey(sc, &egress)
    }

    fn sequence(
        &self,
        sc: &RaptorScratch,
        last_stop: usize,
        cost: f32,
        clock: f32,
    ) -> Option<TransitJourney> {
        let mut legs = [TransitLeg::default(); MAX_PARALLEL_LINES];
        let mut n = 0;
        let mut stop = last_stop;
        let mut round = sc.best_round[stop] as usize;
        let mut via_transfer = sc.best_via_transfer[stop];
        while round > 0 && n < MAX_RIDES {
            if via_transfer {
                stop = sc.transfer_parents[stop][round]?.as_usize();
            }
            let ride = sc.ride_parents[stop][round]?;
            legs[n] = TransitLeg {
                route_idx: ride.route_idx,
                board_pos: ride.board_pos,
                alight_pos: ride.alight_pos,
                service_period: ride.service_period,
                run_idx: ride.run_idx,
            };
            n += 1;
            stop = ride.prev_stop.as_usize();
            round = ride.prev_round as usize;
            via_transfer = ride.prev_via_transfer;
        }
        legs[..n].reverse();
        (n > 0).then_some(TransitJourney {
            total_generalized_s: cost,
            total_clock_s: clock,
            parallel_lines: false,
            num_legs: n as u8,
            legs,
            leg_weights: [0.0; MAX_PARALLEL_LINES],
            leg_clock_s: [0.0; MAX_PARALLEL_LINES],
        })
    }

    /// Optimal strategy over parallel direct lines (Spiess & Florian 1989): passengers at a group
    /// of neighbouring stops take the first useful line. Returns `None` unless that beats the
    /// best single itinerary.
    fn common_lines(
        &self,
        sc: &RaptorScratch,
        egress: &[StopReach],
        single_cost: f32,
        single_clock: f32,
    ) -> Option<TransitJourney> {
        /// Stops served by one strategy lie within walking sight of each other.
        const CLUSTER_RADIUS_M: f32 = 120.0;
        const CLUSTER_WIDTH_M: f32 = 160.0;
        const MAX_CANDIDATES: usize = 16;

        let objective = sc.objective;
        let mut rides: [Option<DirectRide>; MAX_CANDIDATES] = [None; MAX_CANDIDATES];
        let mut n = 0;
        for e in egress {
            for mut ride in sc.direct_rides[e.stop as usize].iter().flatten().copied() {
                ride.cost_s += e.cost_s;
                ride.clock_s += e.clock_s;
                let key = ride.key(objective);
                let same = rides[..n]
                    .iter_mut()
                    .flatten()
                    .find(|r| r.line_id == ride.line_id && r.board_stop == ride.board_stop);
                if let Some(same) = same {
                    if key < same.key(objective) {
                        *same = ride;
                    }
                } else if n < MAX_CANDIDATES {
                    rides[n] = Some(ride);
                    n += 1;
                } else if let Some(worst) = rides
                    .iter_mut()
                    .flatten()
                    .max_by(|a, b| a.key(objective).total_cmp(&b.key(objective)))
                    .filter(|w| key < w.key(objective))
                {
                    *worst = ride;
                }
            }
        }
        if n < 2 {
            return None;
        }
        rides[..n].sort_by(|a, b| {
            let key = |r: &Option<DirectRide>| r.map_or(f32::INFINITY, |r| r.key(objective));
            key(a).total_cmp(&key(b))
        });

        let mut best: Option<TransitJourney> = None;
        let (mut best_cost, mut best_clock) = (single_cost - 1e-3, single_clock - 1e-3);
        for (i, anchor) in rides[..n].iter().flatten().enumerate() {
            let seen = |r: &DirectRide| r.board_stop == anchor.board_stop;
            if rides[..i].iter().flatten().any(seen) {
                continue;
            }
            let at = |r: &DirectRide| self.stop_xy[r.board_stop.as_usize()];
            let mut lines: [Option<DirectRide>; MAX_PARALLEL_LINES] = [None; MAX_PARALLEL_LINES];
            let mut used = 0;
            let (mut frequency, mut cost_sum, mut clock_sum) = (0.0f32, 0.0f32, 0.0f32);
            let mut expected = f32::INFINITY;
            // Lines sorted by cost without waiting: adding one helps as long as riding it is
            // faster than the expected total of the strategy so far.
            for ride in rides[..n].iter().flatten() {
                let chosen = || lines[..used].iter().flatten();
                if at(ride).distance_to(at(anchor)) > CLUSTER_RADIUS_M
                    || chosen().any(|l| {
                        l.line_id == ride.line_id || at(l).distance_to(at(ride)) > CLUSTER_WIDTH_M
                    })
                {
                    continue;
                }
                if used == MAX_PARALLEL_LINES || ride.key(objective) >= expected {
                    break;
                }
                lines[used] = Some(*ride);
                used += 1;
                frequency += ride.frequency;
                cost_sum += ride.frequency * ride.cost_s;
                clock_sum += ride.frequency * ride.clock_s;
                expected = match objective {
                    RaptorObjective::Generalized => {
                        (cost_sum + WAIT_SHARE * WAIT_WEIGHT) / frequency
                    }
                    RaptorObjective::Clock => (clock_sum + WAIT_SHARE) / frequency,
                };
            }
            if used < 2 {
                continue;
            }
            let cost = (cost_sum + WAIT_SHARE * WAIT_WEIGHT) / frequency;
            let clock = (clock_sum + WAIT_SHARE) / frequency;
            if !objective.is_better(cost, clock, best_cost, best_clock) {
                continue;
            }
            (best_cost, best_clock) = (cost, clock);
            let mut journey = TransitJourney {
                total_generalized_s: cost,
                total_clock_s: clock,
                parallel_lines: true,
                num_legs: used as u8,
                legs: [TransitLeg::default(); MAX_PARALLEL_LINES],
                leg_weights: [0.0; MAX_PARALLEL_LINES],
                leg_clock_s: [0.0; MAX_PARALLEL_LINES],
            };
            for (k, ride) in lines.iter().flatten().enumerate() {
                journey.legs[k] = TransitLeg {
                    route_idx: ride.route_idx,
                    board_pos: ride.board_pos,
                    alight_pos: ride.alight_pos,
                    service_period: ride.service_period,
                    run_idx: None,
                };
                journey.leg_weights[k] = ride.frequency / frequency;
                journey.leg_clock_s[k] = ride.clock_s + WAIT_SHARE / frequency;
            }
            best = Some(journey);
        }
        best
    }
}
