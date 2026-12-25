use super::{RaptorNetwork, RaptorObjective, RaptorRoute, VehicleAccess};
use core_types::{LineId, MetersXY, StopId};
use rstar::AABB;
use transit_model::TransitMode;

/// Boardings per journey, i.e. up to two transfers.
pub(super) const MAX_RIDES: usize = 3;
/// Expected wait for a frequency-based line as a share of its headway, and how it is perceived.
pub(super) const WAIT_SHARE: f32 = 0.5;
pub(super) const WAIT_WEIGHT: f32 = 1.5;
/// Perceived waiting time of one line as a share of its headway.
pub const WAIT_COST_PER_HEADWAY: f32 = WAIT_SHARE * WAIT_WEIGHT;
const WALK_WEIGHT: f32 = 1.30;
const TRANSFER_PENALTY_S: f32 = 180.0;

const WALK_MPS: f32 = 1.25;
const WALK_REACH_M: f32 = 1200.0;
/// Detour of the street network relative to the straight line.
const DETOUR: f32 = 1.18;

/// Perceived in-vehicle time relative to a bus. Travellers value the smoother and more reliable
/// ride on rails (TCRP Report 118).
const fn ride_comfort(mode: TransitMode) -> f32 {
    match mode {
        TransitMode::Bus => 1.00,
        TransitMode::Brt => 0.96,
        TransitMode::Tram => 0.92,
        TransitMode::Metro => 0.88,
    }
}

/// Cost of reaching a stop from a point, or a point from a stop.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StopReach {
    pub stop: u32,
    pub cost_s: f32,
    pub clock_s: f32,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct RideParent {
    pub prev_stop: StopId,
    pub prev_round: u8,
    pub prev_via_transfer: bool,
    pub route_idx: u32,
    pub board_pos: u16,
    pub alight_pos: u16,
    pub service_period: u8,
    pub run_idx: Option<u32>,
}

/// Direct ride on a frequency-based line, kept per stop so that parallel lines can be combined
/// into one strategy at the destination (Spiess & Florian 1989).
#[derive(Debug, Clone, Copy)]
pub(super) struct DirectRide {
    pub route_idx: u32,
    pub line_id: LineId,
    pub board_pos: u16,
    pub alight_pos: u16,
    pub service_period: u8,
    pub board_stop: StopId,
    /// Cost and time without the headway wait.
    pub cost_s: f32,
    pub clock_s: f32,
    /// Departures per second.
    pub frequency: f32,
}

impl DirectRide {
    pub fn key(&self, objective: RaptorObjective) -> f32 {
        match objective {
            RaptorObjective::Generalized => self.cost_s,
            RaptorObjective::Clock => self.clock_s,
        }
    }

    fn total(&self, objective: RaptorObjective) -> f32 {
        let wait = WAIT_SHARE / self.frequency;
        match objective {
            RaptorObjective::Generalized => self.cost_s + WAIT_WEIGHT * wait,
            RaptorObjective::Clock => self.clock_s + wait,
        }
    }
}

pub(super) const DIRECT_RIDES_PER_STOP: usize = 6;

/// Keeps the best ride per line, and the best lines if there are too many.
fn keep_direct_ride(
    slots: &mut [Option<DirectRide>; DIRECT_RIDES_PER_STOP],
    ride: DirectRide,
    objective: RaptorObjective,
) {
    if let Some(same) = slots
        .iter_mut()
        .flatten()
        .find(|r| r.line_id == ride.line_id)
    {
        if ride.key(objective) < same.key(objective) {
            *same = ride;
        }
        return;
    }
    let cost = |slot: &Option<DirectRide>| slot.map_or(f32::INFINITY, |r| r.total(objective));
    let worst = slots.iter_mut().max_by(|a, b| cost(a).total_cmp(&cost(b)));
    if let Some(worst) = worst {
        if ride.total(objective) < cost(worst) {
            *worst = Some(ride);
        }
    }
}

/// Labels of one search. Reused between queries, so a query allocates nothing.
pub struct RaptorScratch {
    pub(super) objective: RaptorObjective,
    /// Best arrival per stop by at least one ride.
    pub(super) best_cost: Vec<f32>,
    pub(super) best_clock: Vec<f32>,
    pub(super) best_round: Vec<u8>,
    pub(super) best_via_transfer: Vec<bool>,
    pub(super) ride_parents: Vec<[Option<RideParent>; MAX_RIDES + 1]>,
    pub(super) transfer_parents: Vec<[Option<StopId>; MAX_RIDES + 1]>,
    pub(super) direct_rides: Vec<[Option<DirectRide>; DIRECT_RIDES_PER_STOP]>,
    /// Best arrival per stop including access from the origin, used for boarding.
    ready_cost: Vec<f32>,
    ready_clock: Vec<f32>,
    ready_round: Vec<u8>,
    ready_via_transfer: Vec<bool>,
    /// Copy of the boarding labels from the previous round.
    prev_cost: Vec<f32>,
    prev_clock: Vec<f32>,
    prev_round: Vec<u8>,
    prev_via_transfer: Vec<bool>,
    ride_cost: Vec<f32>,
    ride_clock: Vec<f32>,
    ride_improved: Vec<bool>,
    marked: Vec<bool>,
    route_min_pos: Vec<u16>,
    active_routes: Vec<u32>,
}

impl Default for RaptorScratch {
    fn default() -> Self {
        Self {
            objective: RaptorObjective::Generalized,
            best_cost: Vec::new(),
            best_clock: Vec::new(),
            best_round: Vec::new(),
            best_via_transfer: Vec::new(),
            ride_parents: Vec::new(),
            transfer_parents: Vec::new(),
            direct_rides: Vec::new(),
            ready_cost: Vec::new(),
            ready_clock: Vec::new(),
            ready_round: Vec::new(),
            ready_via_transfer: Vec::new(),
            prev_cost: Vec::new(),
            prev_clock: Vec::new(),
            prev_round: Vec::new(),
            prev_via_transfer: Vec::new(),
            ride_cost: Vec::new(),
            ride_clock: Vec::new(),
            ride_improved: Vec::new(),
            marked: Vec::new(),
            route_min_pos: Vec::new(),
            active_routes: Vec::new(),
        }
    }
}

fn refill<T: Clone>(v: &mut Vec<T>, n: usize, value: T) {
    v.clear();
    v.resize(n, value);
}

impl RaptorScratch {
    pub fn new() -> Self {
        Self::default()
    }

    /// Clock time to reach a stop by transit, infinite if there is no connection.
    pub fn arrival_clock_s(&self, stop: usize) -> f32 {
        self.best_clock[stop]
    }

    fn prepare(&mut self, stops: usize, routes: usize, objective: RaptorObjective) {
        self.objective = objective;
        for v in [
            &mut self.best_cost,
            &mut self.best_clock,
            &mut self.ready_cost,
            &mut self.ready_clock,
            &mut self.prev_cost,
            &mut self.prev_clock,
            &mut self.ride_cost,
            &mut self.ride_clock,
        ] {
            refill(v, stops, f32::INFINITY);
        }
        for v in [
            &mut self.best_round,
            &mut self.ready_round,
            &mut self.prev_round,
        ] {
            refill(v, stops, 0);
        }
        for v in [
            &mut self.best_via_transfer,
            &mut self.ready_via_transfer,
            &mut self.prev_via_transfer,
            &mut self.ride_improved,
            &mut self.marked,
        ] {
            refill(v, stops, false);
        }
        refill(&mut self.ride_parents, stops, [None; MAX_RIDES + 1]);
        refill(&mut self.transfer_parents, stops, [None; MAX_RIDES + 1]);
        refill(&mut self.direct_rides, stops, [None; DIRECT_RIDES_PER_STOP]);
        refill(&mut self.route_min_pos, routes, u16::MAX);
        self.active_routes.clear();
    }

    /// Improves the boarding label of a stop. Returns true if the stop must be scanned again.
    fn improve_ready(
        &mut self,
        s: usize,
        cost: f32,
        clock: f32,
        round: u8,
        transfer: bool,
    ) -> bool {
        if !self
            .objective
            .is_better(cost, clock, self.ready_cost[s], self.ready_clock[s])
        {
            return false;
        }
        self.ready_cost[s] = cost;
        self.ready_clock[s] = clock;
        self.ready_round[s] = round;
        self.ready_via_transfer[s] = transfer;
        self.marked[s] = true;
        true
    }

    /// Collects the routes that serve a marked stop, with the first marked position on each.
    fn collect_routes(&mut self, network: &RaptorNetwork) {
        self.active_routes.clear();
        for (s, marked) in self.marked.iter_mut().enumerate() {
            if !std::mem::take(marked) {
                continue;
            }
            for &(route, pos) in &network.stop_to_routes[s] {
                let first = &mut self.route_min_pos[route as usize];
                if *first == u16::MAX {
                    self.active_routes.push(route);
                }
                *first = (*first).min(pos);
            }
        }
        self.active_routes.sort_unstable();
    }
}

/// A traveller on board of the route being scanned.
#[derive(Clone, Copy, Default)]
struct OnBoard {
    run: Option<usize>,
    period: usize,
    board_pos: usize,
    cost: f32,
    clock: f32,
    headway_s: f32,
}

/// Labels kept per route. Scheduled routes need several, because a later run may be less crowded.
const MAX_ON_BOARD: usize = 4;

#[derive(Default)]
struct OnBoardList {
    items: [OnBoard; MAX_ON_BOARD],
    len: usize,
}

impl OnBoardList {
    fn as_slice(&self) -> &[OnBoard] {
        &self.items[..self.len]
    }

    fn as_mut_slice(&mut self) -> &mut [OnBoard] {
        &mut self.items[..self.len]
    }

    fn push_or_replace_worst(&mut self, rider: OnBoard) {
        if self.len < MAX_ON_BOARD {
            self.items[self.len] = rider;
            self.len += 1;
            return;
        }
        let worst = self
            .items
            .iter_mut()
            .max_by(|a, b| a.cost.total_cmp(&b.cost));
        if let Some(worst) = worst.filter(|w| rider.cost < w.cost) {
            *worst = rider;
        }
    }
}

impl RaptorRoute {
    /// Ride from stop `pos - 1` to `pos`, `(clock seconds, crowding multiplier)`. Includes the
    /// dwell at `pos - 1` unless the traveller boarded there.
    fn segment(&self, rider: &OnBoard, pos: usize) -> (f32, f32) {
        match rider.run {
            Some(run) => {
                let times = &self.timetable[run];
                let boarded_here = rider.board_pos == pos - 1;
                let start = times[pos - 1][usize::from(boarded_here)];
                let crowding = self.run_crowd_mult[run][pos - 1];
                (times[pos][0].saturating_sub(start) as f32, crowding)
            }
            None => {
                let cum = &self.cum_time_by_period[rider.period];
                let crowding = self.seg_crowd_mult_by_period[rider.period][pos - 1];
                ((cum[pos] - cum[pos - 1]).max(0.0), crowding)
            }
        }
    }

    /// Dwell at `pos` for riders who stay on board, `(cost, clock)`.
    fn dwell(&self, run: Option<usize>, pos: usize) -> (f32, f32) {
        let Some(run) = run.filter(|_| pos + 1 < self.stops.len()) else {
            return (0.0, 0.0);
        };
        let [arrive, depart] = self.timetable[run][pos];
        let dwell = depart.saturating_sub(arrive) as f32;
        let comfort = ride_comfort(self.mode);
        (dwell * comfort * self.run_crowd_mult[run][pos], dwell)
    }
}

impl RaptorNetwork {
    /// Number of separate stop clusters (at least 120 m apart, at most 6) within reach of a zone.
    /// With `k` spread stops, the distance from a random resident to the nearest one shrinks as
    /// `1 / sqrt(k)`.
    fn local_stop_cluster_count(&self, center: MetersXY, sigma_m: f32) -> f32 {
        if sigma_m <= 1.0 {
            return 1.0;
        }
        let r = (sigma_m * 1.4).max(160.0);
        let mut found: Vec<MetersXY> = Vec::with_capacity(6);
        for item in self
            .stop_tree
            .locate_in_envelope_intersecting(&square(center, r))
        {
            let xy = self.stop_xy[item.stop_id.as_usize()];
            if center.distance_to(xy) <= r && found.iter().all(|p| p.distance_to(xy) >= 120.0) {
                found.push(xy);
                if found.len() == 6 {
                    break;
                }
            }
        }
        found.len().max(1) as f32
    }

    fn reach(
        &self,
        xy: MetersXY,
        sigma_m: f32,
        vehicles: VehicleAccess,
        objective: RaptorObjective,
        vertical_s: &[f32],
        out: &mut Vec<StopReach>,
    ) {
        let bike = self.bike_access_enabled && vehicles.bike;
        let car = self.park_and_ride_enabled && vehicles.car;
        // (allowed, speed, maximum distance along streets, fixed time, perceived weight)
        let modes = [
            (true, WALK_MPS, WALK_REACH_M * DETOUR, 0.0, WALK_WEIGHT),
            (bike, 3.8, 2200.0, 75.0, 1.25),
            (car, 8.5, 3500.0, 180.0, 1.15),
        ];
        let search_m = modes
            .iter()
            .filter(|m| m.0)
            .fold(WALK_REACH_M, |r, m| r.max(m.2 / DETOUR));
        let spread = 0.5 * sigma_m * sigma_m / self.local_stop_cluster_count(xy, sigma_m);
        for item in self
            .stop_tree
            .locate_in_envelope_intersecting(&square(xy, search_m))
        {
            let stop = item.stop_id.as_usize();
            let straight = (xy.distance_sq(self.stop_xy[stop]) + spread).sqrt();
            let street_m = straight * DETOUR;
            let mut best = (f32::INFINITY, f32::INFINITY);
            for (i, &(allowed, mps, max_m, fixed_s, weight)) in modes.iter().enumerate() {
                if !allowed || street_m > max_m || (i == 2 && !self.stop_is_pnr[stop]) {
                    continue;
                }
                let clock = street_m / mps + fixed_s + vertical_s[stop];
                if objective.is_better(clock * weight, clock, best.0, best.1) {
                    best = (clock * weight, clock);
                }
            }
            if best.0.is_finite() {
                out.push(StopReach {
                    stop: stop as u32,
                    cost_s: best.0,
                    clock_s: best.1,
                });
            }
        }
    }

    /// Stops reachable from `origin`. `sigma_m` is the spread of a zone's addresses around it.
    pub fn access_stops(
        &self,
        origin: MetersXY,
        sigma_m: f32,
        vehicles: VehicleAccess,
        objective: RaptorObjective,
        out: &mut Vec<StopReach>,
    ) {
        let vertical = &self.stop_vertical_access_s;
        self.reach(origin, sigma_m, vehicles, objective, vertical, out);
    }

    /// Stops from which `destination` can be reached.
    pub fn egress_stops(
        &self,
        destination: MetersXY,
        sigma_m: f32,
        vehicles: VehicleAccess,
        objective: RaptorObjective,
        out: &mut Vec<StopReach>,
    ) {
        let vertical = &self.stop_vertical_egress_s;
        self.reach(destination, sigma_m, vehicles, objective, vertical, out);
    }

    /// Best connections from one origin to all stops for a departure at `dep_s`.
    pub fn query(
        &self,
        access: &[StopReach],
        dep_s: u32,
        objective: RaptorObjective,
        sc: &mut RaptorScratch,
    ) {
        sc.prepare(self.num_stops, self.routes.len(), objective);
        let mut improved = false;
        for a in access {
            improved |= sc.improve_ready(a.stop as usize, a.cost_s, a.clock_s, 0, false);
        }
        for round in 1..=MAX_RIDES {
            if !improved {
                break;
            }
            sc.prev_cost.copy_from_slice(&sc.ready_cost);
            sc.prev_clock.copy_from_slice(&sc.ready_clock);
            sc.prev_round.copy_from_slice(&sc.ready_round);
            sc.prev_via_transfer.copy_from_slice(&sc.ready_via_transfer);
            sc.collect_routes(self);
            sc.ride_cost.fill(f32::INFINITY);
            sc.ride_clock.fill(f32::INFINITY);
            sc.ride_improved.fill(false);
            improved = false;
            for i in 0..sc.active_routes.len() {
                let route = sc.active_routes[i];
                let start = std::mem::replace(&mut sc.route_min_pos[route as usize], u16::MAX);
                improved |= self.scan_route(route, start as usize, round, dep_s, sc);
            }
            improved |= self.scan_transfers(round, sc);
        }
    }

    fn scan_route(
        &self,
        route_idx: u32,
        start: usize,
        round: usize,
        dep_s: u32,
        sc: &mut RaptorScratch,
    ) -> bool {
        let objective = sc.objective;
        let route = &self.routes[route_idx as usize];
        let comfort = ride_comfort(route.mode);
        let single_label = route.timetable.is_empty() || objective == RaptorObjective::Clock;
        let mut riders = OnBoardList::default();
        let mut improved = false;
        for pos in start..route.stops.len() {
            let stop = route.stops[pos];
            let s = stop.as_usize();
            for rider in riders.as_mut_slice() {
                let (seconds, crowding) = route.segment(rider, pos);
                rider.cost += seconds * comfort * crowding;
                rider.clock += seconds;
            }
            for rider in riders.as_slice() {
                let board_stop = route.stops[rider.board_pos];
                if round == 1 && route.timetable.is_empty() && rider.headway_s > 0.0 {
                    let wait = WAIT_SHARE * rider.headway_s;
                    keep_direct_ride(
                        &mut sc.direct_rides[s],
                        DirectRide {
                            route_idx,
                            line_id: route.line_id,
                            board_pos: rider.board_pos as u16,
                            alight_pos: pos as u16,
                            service_period: rider.period as u8,
                            board_stop,
                            cost_s: (rider.cost - WAIT_WEIGHT * wait).max(0.0),
                            clock_s: (rider.clock - wait).max(0.0),
                            frequency: 1.0 / rider.headway_s,
                        },
                        objective,
                    );
                }
                if !objective.is_better(rider.cost, rider.clock, sc.ride_cost[s], sc.ride_clock[s])
                    || !objective.is_better(
                        rider.cost,
                        rider.clock,
                        sc.best_cost[s],
                        sc.best_clock[s],
                    )
                {
                    continue;
                }
                let b = board_stop.as_usize();
                sc.ride_parents[s][round] = Some(RideParent {
                    prev_stop: board_stop,
                    prev_round: sc.prev_round[b],
                    prev_via_transfer: sc.prev_via_transfer[b],
                    route_idx,
                    board_pos: rider.board_pos as u16,
                    alight_pos: pos as u16,
                    service_period: rider.period as u8,
                    run_idx: rider.run.map(|r| r as u32),
                });
                sc.ride_cost[s] = rider.cost;
                sc.ride_clock[s] = rider.clock;
                sc.ride_improved[s] = true;
                sc.best_cost[s] = rider.cost;
                sc.best_clock[s] = rider.clock;
                sc.best_round[s] = round as u8;
                sc.best_via_transfer[s] = false;
                improved |= sc.improve_ready(s, rider.cost, rider.clock, round as u8, false);
            }

            let (cost, clock) = (sc.prev_cost[s], sc.prev_clock[s]);
            if !cost.is_finite() {
                continue;
            }
            let transfer = if round > 1 { TRANSFER_PENALTY_S } else { 0.0 };
            let ready = dep_s as f32 + clock;
            for departure in route.departures_after(pos, ready, objective) {
                let boarding = OnBoard {
                    run: departure.run,
                    period: departure.period,
                    board_pos: pos,
                    cost: cost + departure.wait_s * WAIT_WEIGHT + transfer,
                    clock: clock + departure.wait_s,
                    headway_s: departure.headway_s,
                };
                let rival = if single_label {
                    riders.as_mut_slice().first_mut()
                } else {
                    riders
                        .as_mut_slice()
                        .iter_mut()
                        .find(|r| r.run == boarding.run)
                };
                match rival {
                    Some(rival) => {
                        let (dwell_cost, dwell) = route.dwell(rival.run, pos);
                        if objective.is_better(
                            boarding.cost,
                            boarding.clock,
                            rival.cost + dwell_cost,
                            rival.clock + dwell,
                        ) {
                            *rival = boarding;
                        }
                    }
                    None => riders.push_or_replace_worst(boarding),
                }
            }
        }
        improved
    }

    fn scan_transfers(&self, round: usize, sc: &mut RaptorScratch) -> bool {
        let mut improved = false;
        for s in 0..self.num_stops {
            if !sc.ride_improved[s] {
                continue;
            }
            for &(to, walk_s) in &self.transfers[s] {
                let t = to.as_usize();
                let cost = sc.ride_cost[s] + walk_s * WALK_WEIGHT;
                let clock = sc.ride_clock[s] + walk_s;
                if t == s
                    || !sc
                        .objective
                        .is_better(cost, clock, sc.best_cost[t], sc.best_clock[t])
                {
                    continue;
                }
                sc.best_cost[t] = cost;
                sc.best_clock[t] = clock;
                sc.best_round[t] = round as u8;
                sc.best_via_transfer[t] = true;
                sc.transfer_parents[t][round] = Some(StopId::new(s as u32));
                improved |= sc.improve_ready(t, cost, clock, round as u8, true);
            }
        }
        improved
    }

    /// Single-origin search with all vehicle access the network allows.
    pub fn query_from(
        &self,
        origin: MetersXY,
        dep_s: u32,
        objective: RaptorObjective,
    ) -> RaptorScratch {
        let vehicles = VehicleAccess {
            bike: true,
            car: true,
        };
        let mut access = Vec::new();
        self.access_stops(origin, 0.0, vehicles, objective, &mut access);
        let mut sc = RaptorScratch::new();
        self.query(&access, dep_s, objective, &mut sc);
        sc
    }
}

fn square(center: MetersXY, r: f32) -> AABB<[f32; 2]> {
    AABB::from_corners([center.x - r, center.y - r], [center.x + r, center.y + r])
}
