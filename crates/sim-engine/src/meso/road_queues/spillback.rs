use super::*;
use std::collections::VecDeque;

/// Backward kinematic wave speed (18 km/h): how fast a freed slot travels upstream.
const BACKWARD_WAVE_MPS: f32 = 5.0;
/// Road length occupied by one queued car.
const JAM_SPACING_M: f32 = 7.5;

/// Finite-storage link. `occ_*` is the FIFO of cars on the link, `wait_*` the FIFO of cars that
/// reached the upstream node and wait for space. Both are intrusive lists over car ids.
#[derive(Clone, Copy)]
struct Link {
    occ_head: u32,
    occ_tail: u32,
    occ_len: u32,
    wait_head: u32,
    wait_tail: u32,
    /// Link whose waiting list holds this link's first car, `NONE` if that car is free to move.
    blocked_on: u32,
    next_exit: u32,
    storage: u32,
    wave_ms: u32,
}

#[derive(Clone, Copy)]
struct Car {
    start: u32,
    pos: u32,
    end: u32,
    edge: u32,
    entered: u32,
    /// When the car first asked to enter the network.
    origin_ready: u32,
    reserved: bool,
}

#[derive(Default)]
pub(super) struct SpillbackState {
    links: Vec<Link>,
    next_occ: Vec<u32>,
    next_wait: Vec<u32>,
    /// Freed slots still travelling upstream, as the times they become usable.
    holes: Vec<VecDeque<u32>>,
    /// True while a slot-arrival event is scheduled for the link.
    wave_scheduled: Vec<bool>,
    /// Links that may have closed a ring of full links during the current event.
    suspects: Vec<u32>,
    visited: Vec<u32>,
    visit_epoch: u32,
}

impl SpillbackState {
    fn reset(&mut self, graph: &RoadGraph, timing: &[LinkTiming], veh_scale: f32, n: usize) {
        let m = timing.len();
        self.links.clear();
        self.links.extend(timing.iter().enumerate().map(|(e, t)| {
            let length = graph.edge_length_m[e];
            let physical = (length * t.lanes / (JAM_SPACING_M * veh_scale)).ceil() as u32;
            // A link must hold the cars it discharges during one free-flow traversal, otherwise
            // short stubs would throttle flow below their own capacity.
            let in_transit = t.free_ms.div_ceil(t.min_headway_ms) + 1;
            let storage = physical.max(in_transit);
            // Triangular fundamental diagram: free-flow plus wave time may not exceed the time
            // needed to discharge a full link.
            let wave = (length / BACKWARD_WAVE_MPS * 1000.0).round() as u32;
            let slack = (storage - 1)
                .saturating_mul(t.min_headway_ms)
                .saturating_sub(t.free_ms);
            Link {
                occ_head: NONE,
                occ_tail: NONE,
                occ_len: 0,
                wait_head: NONE,
                wait_tail: NONE,
                blocked_on: NONE,
                next_exit: 0,
                storage,
                wave_ms: wave.min(slack),
            }
        }));
        for list in [&mut self.next_occ, &mut self.next_wait] {
            list.clear();
            list.resize(n, NONE);
        }
        self.holes.resize_with(m, VecDeque::new);
        self.holes.iter_mut().for_each(VecDeque::clear);
        self.wave_scheduled.clear();
        self.wave_scheduled.resize(m, false);
        self.suspects.clear();
        self.visited.clear();
        self.visited.resize(m, 0);
        self.visit_epoch = 0;
    }

    #[cfg(test)]
    pub(super) fn wave_ms(&self, e: usize) -> u32 {
        self.links[e].wave_ms
    }

    /// Slots of `e` that are usable at its upstream end.
    #[inline]
    fn free_slots(&mut self, e: usize, now: u32) -> u32 {
        let holes = &mut self.holes[e];
        while holes.front().is_some_and(|&t| t <= now) {
            holes.pop_front();
        }
        let link = &self.links[e];
        link.storage
            .saturating_sub(link.occ_len + holes.len() as u32)
    }

    fn push_waiter(&mut self, e: usize, id: u32) {
        self.next_wait[id as usize] = NONE;
        let link = &mut self.links[e];
        if link.wait_tail == NONE {
            link.wait_head = id;
        } else {
            self.next_wait[link.wait_tail as usize] = id;
        }
        link.wait_tail = id;
    }

    fn pop_waiter(&mut self, e: usize) -> Option<u32> {
        let head = self.links[e].wait_head;
        if head == NONE {
            return None;
        }
        self.remove_waiter(e, head);
        Some(head)
    }

    fn remove_waiter(&mut self, e: usize, id: u32) {
        let mut prev = NONE;
        let mut cur = self.links[e].wait_head;
        while cur != id {
            debug_assert_ne!(cur, NONE, "blocked car missing from the waiting list");
            prev = cur;
            cur = self.next_wait[cur as usize];
        }
        let next = std::mem::replace(&mut self.next_wait[id as usize], NONE);
        if prev == NONE {
            self.links[e].wait_head = next;
        } else {
            self.next_wait[prev as usize] = next;
        }
        if self.links[e].wait_tail == id {
            self.links[e].wait_tail = prev;
        }
    }

    /// Follows `blocked_on` from `start`. Returns the ring through `start` if every link on it is
    /// physically full, which is the only situation that can never clear by itself: any link with
    /// a freed slot still in transit will admit a car when that slot arrives.
    fn full_ring(&mut self, start: u32) -> Option<Vec<u32>> {
        self.visit_epoch += 1;
        let mut ring = Vec::new();
        let mut at = start;
        loop {
            let link = &self.links[at as usize];
            if link.occ_len < link.storage || link.blocked_on == NONE {
                return None;
            }
            self.visited[at as usize] = self.visit_epoch;
            ring.push(at);
            at = link.blocked_on;
            if at == start {
                return Some(ring);
            }
            if self.visited[at as usize] == self.visit_epoch {
                return None;
            }
        }
    }
}

struct Kernel<'a> {
    graph: &'a RoadGraph,
    batch: &'a RoutedCarBatch,
    timing: &'a [LinkTiming],
    successors: &'a [Option<(usize, u32)>],
    topology: &'a JunctionTopology,
    crossings: &'a mut UncontrolledCrossings,
    wheel: &'a mut EventWheel,
    state: &'a mut SpillbackState,
    cars: Vec<Car>,
    log: TripLog,
    observer: Observer<'a>,
    gridlock_releases: u32,
}

/// Finite-storage kernel. Event ids `0..n` are cars, `n..n + m` are slot arrivals on links.
#[allow(clippy::too_many_arguments)]
pub(super) fn run(
    graph: &RoadGraph,
    free_flow_s: &[f32],
    batch: &RoutedCarBatch,
    veh_scale: f32,
    timing: &[LinkTiming],
    log: TripLog,
    record_96_bins: bool,
    ws: &mut QueueWorkspace,
) -> Result<QueueRunResult, SimError> {
    let m = graph.num_edges();
    let n = batch.trip_indices.len();
    let QueueWorkspace {
        successors,
        topology,
        crossings,
        wheel,
        bins,
        spill,
        ..
    } = ws;
    spill.reset(graph, timing, veh_scale, n);
    wheel.reset(n + m);
    schedule_departures(wheel, batch, successors);
    let cars = (0..n)
        .map(|i| {
            let (start, end) = batch.car_path_range(i);
            Car {
                start,
                pos: start,
                end,
                edge: NONE,
                entered: 0,
                origin_ready: 0,
                reserved: false,
            }
        })
        .collect();
    let mut kernel = Kernel {
        graph,
        batch,
        timing,
        successors,
        topology,
        crossings,
        wheel,
        state: spill,
        cars,
        log,
        observer: Observer::new(m, true, record_96_bins.then_some(bins)),
        gridlock_releases: 0,
    };
    while let Some((now, id)) = kernel.wheel.pop() {
        if (id as usize) < n {
            kernel.on_car_ready(id, now);
        } else {
            let e = id as usize - n;
            kernel.state.wave_scheduled[e] = false;
            kernel.admit_waiters(e, now);
        }
        kernel.release_full_rings(now);
    }
    let in_network = kernel.record_unfinished();
    let Kernel {
        log,
        observer,
        gridlock_releases,
        ..
    } = kernel;
    finish(log, observer, free_flow_s, in_network, gridlock_releases)
}

impl Kernel<'_> {
    /// The car reached the end of its link (or wants to depart) and may move if there is space.
    fn on_car_ready(&mut self, id: u32, now: u32) {
        let i = id as usize;
        if self.log.departure_s[i] == NONE {
            self.log.departure_s[i] = now / 1000;
            self.cars[i].origin_ready = now;
        }
        let car = self.cars[i];
        if car.edge != NONE && !car.reserved {
            let e = car.edge as usize;
            let node = self.graph.edge_targets[e].as_usize();
            let axis = self.topology.edge_axis[e];
            let slot = self
                .crossings
                .reserve(node, axis, now, self.timing[e].clearance_ms);
            self.cars[i].reserved = true;
            if slot > now {
                self.wheel.schedule(slot, id);
                return;
            }
        }
        if car.pos == car.end {
            self.advance(id, now);
            return;
        }
        let target = self.batch.path_edges[car.pos as usize].as_usize();
        self.admit_waiters(target, now);
        if self.state.links[target].wait_head == NONE && self.state.free_slots(target, now) > 0 {
            self.advance(id, now);
            return;
        }
        self.state.push_waiter(target, id);
        if car.edge != NONE {
            self.state.links[car.edge as usize].blocked_on = target as u32;
            self.state.suspects.push(car.edge);
        }
        self.schedule_slot_arrival(target);
    }

    fn admit_waiters(&mut self, e: usize, now: u32) {
        while self.state.links[e].wait_head != NONE && self.state.free_slots(e, now) > 0 {
            if let Some(waiter) = self.state.pop_waiter(e) {
                self.advance(waiter, now);
            }
        }
        self.schedule_slot_arrival(e);
    }

    fn schedule_slot_arrival(&mut self, e: usize) {
        if self.state.links[e].wait_head == NONE || self.state.wave_scheduled[e] {
            return;
        }
        if let Some(&t) = self.state.holes[e].front() {
            self.state.wave_scheduled[e] = true;
            self.wheel.schedule(t, (self.cars.len() + e) as u32);
        }
    }

    /// Moves a car past its current node. A slot that is usable at once passes straight to the
    /// next waiting car, which may free another slot further upstream.
    fn advance(&mut self, id: u32, now: u32) {
        let mut moving = id;
        loop {
            let source = self.leave_link(moving, now);
            self.enter_next(moving, now);
            let Some(e) = source else { return };
            let wave_ms = self.state.links[e].wave_ms;
            if wave_ms > 0 {
                self.state.holes[e].push_back(now.saturating_add(wave_ms));
            }
            self.schedule_head(e);
            if self.state.links[e].wait_head == NONE || self.state.free_slots(e, now) == 0 {
                self.schedule_slot_arrival(e);
                return;
            }
            let Some(waiter) = self.state.pop_waiter(e) else {
                return;
            };
            moving = waiter;
        }
    }

    /// Takes the first car off its link and records the traversal.
    fn leave_link(&mut self, id: u32, now: u32) -> Option<usize> {
        let i = id as usize;
        let car = self.cars[i];
        if car.edge == NONE {
            return None;
        }
        let e = car.edge as usize;
        let link = &mut self.state.links[e];
        debug_assert_eq!(link.occ_head, id);
        link.occ_head = std::mem::replace(&mut self.state.next_occ[i], NONE);
        if link.occ_head == NONE {
            link.occ_tail = NONE;
        }
        link.occ_len -= 1;
        link.blocked_on = NONE;
        link.next_exit = now.saturating_add(self.timing[e].headway_ms[routing_period(now / 1000)]);

        self.observer
            .traversal(e, self.link_ready(&car), car.entered, now);
        self.observer.total_vkt_m += self.graph.edge_length_m[e] as f64;
        self.log.edge_done(i, e, car.entered, now);
        Some(e)
    }

    /// Start of the wait attributed to the car's current link.
    fn link_ready(&self, car: &Car) -> u32 {
        if car.pos == car.start + 1 {
            car.origin_ready
        } else {
            car.entered
        }
    }

    fn enter_next(&mut self, id: u32, now: u32) {
        let i = id as usize;
        let car = &mut self.cars[i];
        if car.pos == car.end {
            car.edge = NONE;
            self.log
                .arrive(i, now, self.batch, self.successors, self.wheel);
            return;
        }
        let e = self.batch.path_edges[car.pos as usize].as_usize();
        car.pos += 1;
        car.edge = e as u32;
        car.entered = now;
        car.reserved = false;
        let link = &mut self.state.links[e];
        if link.occ_tail == NONE {
            link.occ_head = id;
        } else {
            self.state.next_occ[link.occ_tail as usize] = id;
        }
        link.occ_tail = id;
        link.occ_len += 1;
        if link.occ_len == 1 {
            self.schedule_head(e);
        } else if link.occ_len >= link.storage && link.blocked_on != NONE {
            self.state.suspects.push(e as u32);
        }
    }

    /// Schedules the first car of `e` for the moment it may reach the downstream node.
    fn schedule_head(&mut self, e: usize) {
        let link = &self.state.links[e];
        if link.occ_head != NONE {
            let ready = self.cars[link.occ_head as usize]
                .entered
                .saturating_add(self.timing[e].free_ms);
            self.wheel
                .schedule(ready.max(link.next_exit), link.occ_head);
        }
    }

    /// Gridlock: in a ring of full links whose first cars wait for each other, every first car
    /// moves at the same instant, so no link ever exceeds its storage.
    fn release_full_rings(&mut self, now: u32) {
        while let Some(start) = self.state.suspects.pop() {
            let Some(ring) = self.state.full_ring(start) else {
                continue;
            };
            let first_cars: Vec<u32> = ring
                .iter()
                .map(|&e| self.state.links[e as usize].occ_head)
                .collect();
            for (&e, &car) in ring.iter().zip(&first_cars) {
                let target = self.state.links[e as usize].blocked_on as usize;
                self.state.remove_waiter(target, car);
                self.leave_link(car, now);
            }
            for &car in &first_cars {
                self.enter_next(car, now);
            }
            for &e in &ring {
                // With a single car on the link `enter_next` has already scheduled it.
                if self.state.links[e as usize].occ_len > 1 {
                    self.schedule_head(e as usize);
                }
            }
            self.gridlock_releases += 1;
        }
    }

    /// Charges cars still queued at midnight with the time waited so far.
    fn record_unfinished(&mut self) -> usize {
        let mut count = 0;
        for e in 0..self.state.links.len() {
            let link = self.state.links[e];
            let mut cur = link.occ_head;
            while cur != NONE {
                let car = self.cars[cur as usize];
                self.observer
                    .traversal(e, self.link_ready(&car), car.entered, DAY_MS);
                count += 1;
                cur = self.state.next_occ[cur as usize];
            }
            let mut cur = link.wait_head;
            while cur != NONE {
                let car = self.cars[cur as usize];
                if car.edge == NONE {
                    self.observer.entry_wait(e, car.origin_ready, DAY_MS);
                    count += 1;
                }
                cur = self.state.next_wait[cur as usize];
            }
        }
        count
    }
}
