use crate::common::{mode_in_vehicle_comfort_mult, routing_period, NUM_ROUTING_PERIODS};
use core_types::{CityWorld, EdgeId, LineId, MetersXY, StopId};
use rstar::{PointDistance, RTree, RTreeObject, AABB};
use transit_model::{station_vertical_egress_s, ServiceProfile, TransitMode, TransitNetwork};

/// Optimization objective for RAPTOR label comparisons.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RaptorObjective {
    /// Behavioral generalized cost (weighted wait, transfer penalty, in-vehicle crowding discomfort).
    Generalized,
    /// Earliest physical clock arrival time (used for 15/30/45-minute accessibility isochrones).
    Clock,
}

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
    departures: Vec<Vec<(u32, usize)>>,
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

    fn boarding_candidates(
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

/// Compiled flat RAPTOR transit router supporting Bus, BRT, Tram, Metro, transfers,
/// depth-dependent vertical escalator access/egress, optional bike/P&R access, and split crowding feedback.
pub struct RaptorNetwork {
    pub num_stops: usize,
    pub stop_xy: Vec<MetersXY>,
    pub stop_vertical_access_s: Vec<f32>,
    pub stop_vertical_egress_s: Vec<f32>,
    pub stop_is_pnr: Vec<bool>,
    pub routes: Vec<RaptorRoute>,
    /// For each stop: list of `(route_idx, stop_position_in_route)`.
    pub stop_to_routes: Vec<Vec<(u32, u16)>>,
    /// For each stop: outgoing walking/interchange transfers `(to_stop, walk_time_s)`.
    pub transfers: Vec<Vec<(StopId, f32)>>,
    pub bike_access_enabled: bool,
    pub park_and_ride_enabled: bool,
    stop_tree: RTree<StopRTreeItem>,
}

/// One boarded leg in a reconstructed transit journey.
#[derive(Debug, Clone, Copy)]
pub struct TransitLeg {
    pub route_idx: u32,
    pub board_pos: u16,
    pub alight_pos: u16,
    pub service_period: usize,
    /// Index of the exact scheduled departure within `RaptorRoute::timetable`, or `None` for frequency service.
    pub run_idx: Option<u32>,
}

#[derive(Debug, Clone)]
pub struct TransitJourney {
    pub total_generalized_s: f32,
    pub total_clock_s: f32,
    pub num_transfers: u8,
    /// Sequential legs (when `leg_weights.is_empty()`), OR attractive common lines in a
    /// Spiess & Florian (1989) hyperpath (when `!leg_weights.is_empty()`, weights sum to 1.0).
    pub legs: Vec<TransitLeg>,
    /// Empty for sequential multi-leg itineraries; `f_k / sum(f)` for Spiess-Florian hyperpaths.
    pub leg_weights: Vec<f32>,
    /// Per-alternative realized clock time `non_wait_clock_k + 0.5 / sum(f)` for Spiess-Florian hyperpaths
    /// (empty for sequential itineraries), so Meso agents experience the actual boarded line's physical time!
    pub leg_clock_s: Vec<f32>,
}

impl TransitJourney {
    /// Realizes BOTH the physical boarded leg sequence AND its exact physical clock duration:
    /// - Sequential itineraries return `(self.legs.clone(), self.total_clock_s)`.
    /// - Spiess-Florian common-line hyperpaths deterministically draw ONE boarded line `k` with exact
    ///   frequency-proportional probability `f_k / sum(f)` and return line `k`'s actual duration
    ///   `non_wait_clock_k + 0.5 / F` (so slower lines never finish physically early!).
    pub fn realize_legs_and_clock(&self, seed: u64, trip_idx: usize) -> (Vec<TransitLeg>, f32) {
        if self.leg_weights.is_empty() || self.legs.len() <= 1 {
            return (self.legs.clone(), self.total_clock_s);
        }
        let mut z = seed.wrapping_add((trip_idx as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15))
            ^ 0x5F1E_5501_A3B4_C5D6;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^= z >> 31;
        let u = ((z >> 40) as f32) * (1.0 / ((1u32 << 24) as f32));
        let mut acc = 0.0f32;
        for (i, &w) in self.leg_weights.iter().enumerate() {
            acc += w;
            if u < acc && i < self.legs.len() {
                let clk = self
                    .leg_clock_s
                    .get(i)
                    .copied()
                    .unwrap_or(self.total_clock_s);
                return (vec![self.legs[i]], clk);
            }
        }
        let last_i = self.legs.len() - 1;
        let clk = self
            .leg_clock_s
            .get(last_i)
            .copied()
            .unwrap_or(self.total_clock_s);
        (vec![self.legs[last_i]], clk)
    }

    /// Realizes a concrete physical leg sequence for an individual agent.
    pub fn realize_legs(&self, seed: u64, trip_idx: usize) -> Vec<TransitLeg> {
        self.realize_legs_and_clock(seed, trip_idx).0
    }
}

#[derive(Debug, Clone, Copy)]
struct RideParent {
    prev_stop: StopId,
    prev_round: u8,
    prev_via_xfer: bool,
    route_idx: u32,
    board_pos: u16,
    alight_pos: u16,
    service_period: usize,
    run_idx: Option<u32>,
}

/// Round-1 frequency-based arrival label retained per stop for exact Spiess & Florian (1989)
/// Optimal Strategies (Common-Lines Hyperpath) combination at destination evaluation!
#[derive(Debug, Clone, Copy)]
struct FreqCand {
    route_idx: u32,
    line_id: LineId,
    board_pos: u16,
    alight_pos: u16,
    service_period: u8,
    board_stop: StopId,
    /// Access + ride + denied-boarding cost (generalized seconds), EXCLUDING headway wait (`0.75 / f`).
    non_wait_gen_s: f32,
    /// Access + ride + denied-boarding time (clock seconds), EXCLUDING headway wait (`0.5 / f`).
    non_wait_clock_s: f32,
    /// Line departure frequency `1.0 / headway_s` (veh/s).
    freq_vps: f32,
}

#[inline]
fn record_r1_freq(slots: &mut [Option<FreqCand>; 6], cand: FreqCand, objective: RaptorObjective) {
    let key = |c: &FreqCand| match objective {
        RaptorObjective::Generalized => c.non_wait_gen_s,
        RaptorObjective::Clock => c.non_wait_clock_s,
    };
    let single_score = |c: &FreqCand| match objective {
        RaptorObjective::Generalized => c.non_wait_gen_s + 0.75 / c.freq_vps,
        RaptorObjective::Clock => c.non_wait_clock_s + 0.5 / c.freq_vps,
    };
    for slot in slots.iter_mut() {
        if let Some(existing) = slot {
            if existing.line_id == cand.line_id {
                if key(&cand) < key(existing) {
                    *existing = cand;
                }
                return;
            }
        }
    }
    for slot in slots.iter_mut() {
        if slot.is_none() {
            *slot = Some(cand);
            return;
        }
    }
    let mut worst_i = 0usize;
    let mut worst_c = f32::NEG_INFINITY;
    for (i, slot) in slots.iter().enumerate() {
        if let Some(c) = slot {
            let score = single_score(c);
            if score > worst_c {
                worst_c = score;
                worst_i = i;
            }
        }
    }
    if single_score(&cand) < worst_c {
        slots[worst_i] = Some(cand);
    }
}

/// Stack-allocated zero-heap-allocation transit journey returned by `RaptorNetwork::evaluate_destination_from_scratch`.
/// Supports either sequential RAPTOR journeys (1..=3 legs) OR Spiess & Florian (1989) common-line
/// hyperpaths (up to 6 parallel attractive frequency lines with exact boarding probabilities `f_k / sum(f)`).
#[derive(Debug, Clone, Copy)]
pub struct CompactJourney {
    pub total_generalized_s: f32,
    pub total_clock_s: f32,
    pub num_legs: u8,
    pub is_hyperpath: bool,
    pub legs: [TransitLeg; 6],
    pub leg_weights: [f32; 6],
    pub leg_clock_s: [f32; 6],
}

impl CompactJourney {
    #[inline]
    pub fn leg_slice(&self) -> &[TransitLeg] {
        &self.legs[..(self.num_legs as usize).min(6)]
    }

    #[inline]
    pub fn weight_slice(&self) -> &[f32] {
        &self.leg_weights[..(self.num_legs as usize).min(6)]
    }

    #[inline]
    pub fn clock_slice(&self) -> &[f32] {
        &self.leg_clock_s[..(self.num_legs as usize).min(6)]
    }

    #[inline]
    pub fn num_transfers(&self) -> u8 {
        if self.is_hyperpath {
            0
        } else {
            self.num_legs.saturating_sub(1)
        }
    }
}

/// Reusable per-thread RAPTOR scratch workspace eliminating ALL heap allocations per query!
pub struct RaptorScratch {
    objective: RaptorObjective,
    round_gen: Vec<f32>,
    round_clock: Vec<f32>,
    board_round: Vec<u8>,
    board_via_xfer: Vec<bool>,
    best_tr_gen: Vec<f32>,
    best_tr_clock: Vec<f32>,
    best_round: Vec<u8>,
    best_via_xfer: Vec<bool>,
    ride_parents: Vec<[Option<RideParent>; 4]>,
    xfer_parents: Vec<[Option<StopId>; 4]>,
    r1_freq: Vec<[Option<FreqCand>; 6]>,
    marked_stops: Vec<bool>,
    prev_gen: Vec<f32>,
    prev_clock: Vec<f32>,
    prev_board_round: Vec<u8>,
    prev_board_xfer: Vec<bool>,
    ride_gen: Vec<f32>,
    ride_clock: Vec<f32>,
    ride_improved: Vec<bool>,
    route_min_pos: Vec<u16>,
    active_routes: Vec<u32>,
}

impl Default for RaptorScratch {
    fn default() -> Self {
        Self {
            objective: RaptorObjective::Generalized,
            round_gen: Vec::new(),
            round_clock: Vec::new(),
            board_round: Vec::new(),
            board_via_xfer: Vec::new(),
            best_tr_gen: Vec::new(),
            best_tr_clock: Vec::new(),
            best_round: Vec::new(),
            best_via_xfer: Vec::new(),
            ride_parents: Vec::new(),
            xfer_parents: Vec::new(),
            r1_freq: Vec::new(),
            marked_stops: Vec::new(),
            prev_gen: Vec::new(),
            prev_clock: Vec::new(),
            prev_board_round: Vec::new(),
            prev_board_xfer: Vec::new(),
            ride_gen: Vec::new(),
            ride_clock: Vec::new(),
            ride_improved: Vec::new(),
            route_min_pos: Vec::new(),
            active_routes: Vec::new(),
        }
    }
}

impl RaptorScratch {
    pub fn new() -> Self {
        Self::default()
    }

    #[inline]
    fn prepare(&mut self, n: usize, num_routes: usize) {
        self.round_gen.clear();
        self.round_gen.resize(n, f32::INFINITY);
        self.round_clock.clear();
        self.round_clock.resize(n, f32::INFINITY);
        self.board_round.clear();
        self.board_round.resize(n, 0);
        self.board_via_xfer.clear();
        self.board_via_xfer.resize(n, false);

        self.best_tr_gen.clear();
        self.best_tr_gen.resize(n, f32::INFINITY);
        self.best_tr_clock.clear();
        self.best_tr_clock.resize(n, f32::INFINITY);
        self.best_round.clear();
        self.best_round.resize(n, 0);
        self.best_via_xfer.clear();
        self.best_via_xfer.resize(n, false);

        self.ride_parents.clear();
        self.ride_parents.resize(n, [None; 4]);
        self.xfer_parents.clear();
        self.xfer_parents.resize(n, [None; 4]);
        self.r1_freq.clear();
        self.r1_freq.resize(n, [None; 6]);

        self.marked_stops.clear();
        self.marked_stops.resize(n, false);
        self.prev_gen.clear();
        self.prev_gen.resize(n, f32::INFINITY);
        self.prev_clock.clear();
        self.prev_clock.resize(n, f32::INFINITY);
        self.prev_board_round.clear();
        self.prev_board_round.resize(n, 0);
        self.prev_board_xfer.clear();
        self.prev_board_xfer.resize(n, false);
        self.ride_gen.clear();
        self.ride_gen.resize(n, f32::INFINITY);
        self.ride_clock.clear();
        self.ride_clock.resize(n, f32::INFINITY);
        self.ride_improved.clear();
        self.ride_improved.resize(n, false);

        self.route_min_pos.clear();
        self.route_min_pos.resize(num_routes, u16::MAX);
        self.active_routes.clear();
    }
}

/// Result of a One-to-All RAPTOR query from a single origin point & departure time.
/// Maintains separate immutable ride labels and footpath transfer labels per round so
/// reconstructed itineraries ALWAYS match the exact priced cost with zero possibility of cycles.
pub struct RaptorResult {
    pub origin_xy: MetersXY,
    pub dep_s: u32,
    pub objective: RaptorObjective,
    pub best_gen_s: Vec<f32>,
    pub best_clock_s: Vec<f32>,
    best_round: Vec<u8>,
    best_via_xfer: Vec<bool>,
    ride_parents: Vec<[Option<RideParent>; 4]>,
    xfer_parents: Vec<[Option<StopId>; 4]>,
    r1_freq: Vec<[Option<FreqCand>; 6]>,
}

impl RaptorNetwork {
    pub fn build(world: &CityWorld, net: &TransitNetwork, period_road_tt: &[Vec<f32>]) -> Self {
        Self::build_with_overlay(world, net, period_road_tt, None)
    }

    /// Zero-clone variant that applies a shared per-edge, per-period dedicated-lane car-penalty
    /// overlay directly without cloning `period_road_tt`.
    pub fn build_with_overlay(
        world: &CityWorld,
        net: &TransitNetwork,
        period_road_tt: &[Vec<f32>],
        edge_ded_penalty_by_period: Option<&[[f32; NUM_ROUTING_PERIODS]]>,
    ) -> Self {
        let num_stops = net.stops.len();
        let stop_xy: Vec<MetersXY> = net.stops.iter().map(|s| s.xy).collect();
        let stop_vertical_access_s: Vec<f32> =
            net.stops.iter().map(|s| s.vertical_access_s).collect();
        let stop_vertical_egress_s: Vec<f32> = net
            .stops
            .iter()
            .map(|s| station_vertical_egress_s(s.mode, s.depth_m()))
            .collect();
        let stop_is_pnr: Vec<bool> = net.stops.iter().map(|s| s.is_park_and_ride).collect();

        let mut routes = Vec::new();
        let mut stop_to_routes = vec![Vec::new(); num_stops];

        for line in &net.lines {
            let spec = line.mode.spec();
            let dirs: [(u8, &Vec<StopId>, &Vec<EdgeId>); 2] = [
                (0, &line.forward_stops, &line.forward_edges),
                (1, &line.reverse_stops, &line.reverse_edges),
            ];
            for (dir, stops, edges) in dirs {
                if dir == 1 && line.is_loop {
                    continue;
                }
                if stops.len() < 2 || stops.len() > u16::MAX as usize {
                    continue;
                }
                if stops.iter().any(|sid| sid.as_usize() >= num_stops) {
                    continue;
                }

                let cum_time_by_period = std::array::from_fn(|p| {
                    line.direction_times_s(world, &net.stops, dir == 1, |e| {
                        let time = period_road_tt
                            .get(p)
                            .and_then(|v| v.get(e))
                            .copied()
                            .unwrap_or(0.);
                        let extra = edge_ded_penalty_by_period
                            .and_then(|v| v.get(e))
                            .map(|arr| arr[p])
                            .unwrap_or(0.);
                        time + extra
                    })
                });

                let num_segs = stops.len() - 1;
                // Partition scheduled timetables into FIFO (non-overtaking) run groups (Delling et al. 2015)
                // so express runs overtaking local runs on the same stop sequence are always evaluated!
                let run_groups: Vec<Vec<Vec<[u32; 2]>>> = if line.timetable.is_empty() {
                    vec![Vec::new()]
                } else {
                    let mut sorted: Vec<Vec<[u32; 2]>> = line
                        .timetable
                        .iter()
                        .filter(|run| run.len() == stops.len())
                        .cloned()
                        .collect();
                    sorted.sort_by_key(|run| (run[0][1], run.last().map(|t| t[0]).unwrap_or(0)));
                    let mut groups: Vec<Vec<Vec<[u32; 2]>>> = Vec::new();
                    for run in sorted {
                        if let Some(g) = groups.iter_mut().find(|g| {
                            let prev = g.last().unwrap();
                            prev.iter()
                                .zip(run.iter())
                                .all(|(a, b)| a[0] <= b[0] && a[1] <= b[1])
                        }) {
                            g.push(run);
                        } else {
                            groups.push(vec![run]);
                        }
                    }
                    if groups.is_empty() {
                        vec![Vec::new()]
                    } else {
                        groups
                    }
                };

                for group_tt in run_groups {
                    let seg_crowd_mult_by_period: [Vec<f32>; NUM_ROUTING_PERIODS] =
                        std::array::from_fn(|_| vec![1.0f32; num_segs]);
                    let stop_denied_wait_by_period: [Vec<f32>; NUM_ROUTING_PERIODS] =
                        std::array::from_fn(|_| vec![0.0f32; stops.len()]);

                    let route_idx = routes.len() as u32;
                    for (pos, &sid) in stops.iter().enumerate() {
                        stop_to_routes[sid.as_usize()].push((route_idx, pos as u16));
                    }

                    let mut departures = Vec::new();
                    let run_crowd_mult = if group_tt.is_empty() {
                        Vec::new()
                    } else {
                        for i in 0..stops.len() {
                            let mut times: Vec<_> = group_tt
                                .iter()
                                .enumerate()
                                .map(|(r, run)| (run[i][1], r))
                                .collect();
                            times.sort_unstable();
                            departures.push(times);
                        }
                        vec![vec![1.0f32; num_segs]; group_tt.len()]
                    };
                    let run_denied_wait = if group_tt.is_empty() {
                        Vec::new()
                    } else {
                        vec![vec![0.0f32; stops.len()]; group_tt.len()]
                    };

                    routes.push(RaptorRoute {
                        departures,
                        timetable: group_tt,
                        run_crowd_mult,
                        run_denied_wait,
                        route_idx,
                        line_id: line.id,
                        dir,
                        mode: line.mode,
                        stops: stops.clone(),
                        cum_time_by_period: cum_time_by_period.clone(),
                        seg_crowd_mult_by_period,
                        stop_denied_wait_by_period,
                        vehicle_capacity: spec.vehicle_capacity,
                        service: line.service,
                        road_edges: edges.clone(),
                    });
                }
            }
        }

        // Index ONLY actively served stops in the spatial R-tree so deleted/orphan stations
        // never bias Voronoi stop-cluster dispersion or nearest-stop accessibility!
        let tree_items: Vec<StopRTreeItem> = net
            .stops
            .iter()
            .enumerate()
            .filter(|(si, _)| !stop_to_routes[*si].is_empty())
            .map(|(_, s)| StopRTreeItem {
                stop_id: s.id,
                xy: [s.xy.x, s.xy.y],
            })
            .collect();
        let stop_tree = RTree::bulk_load(tree_items);

        let mut transfers = vec![Vec::new(); num_stops];
        for tr in &net.transfers {
            if tr.from_stop.as_usize() < num_stops
                && tr.to_stop.as_usize() < num_stops
                && !stop_to_routes[tr.from_stop.as_usize()].is_empty()
                && !stop_to_routes[tr.to_stop.as_usize()].is_empty()
                && tr.walk_time_s.is_finite()
                && tr.walk_time_s >= 0.0
            {
                transfers[tr.from_stop.as_usize()].push((tr.to_stop, tr.walk_time_s));
            }
        }

        Self {
            num_stops,
            stop_xy,
            stop_vertical_access_s,
            stop_vertical_egress_s,
            stop_is_pnr,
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

    /// Runs a 3-round (up to 2 transfers) One-to-All RAPTOR query optimizing generalized cost.
    pub fn query_one_to_all(&self, origin_xy: MetersXY, dep_s: u32) -> RaptorResult {
        self.query_one_to_all_inner(
            origin_xy,
            dep_s,
            RaptorObjective::Generalized,
            0.0,
            self.bike_access_enabled,
            self.park_and_ride_enabled,
        )
    }

    /// Runs a 3-round One-to-All RAPTOR query gated by the traveler's actual vehicle availability
    /// (`allow_bike` for Bike+Ride, `allow_pnr` for Park & Ride, intersected with network settings).
    pub fn query_one_to_all_with_access(
        &self,
        origin_xy: MetersXY,
        dep_s: u32,
        objective: RaptorObjective,
        allow_bike: bool,
        allow_pnr: bool,
    ) -> RaptorResult {
        self.query_one_to_all_inner(
            origin_xy,
            dep_s,
            objective,
            0.0,
            self.bike_access_enabled && allow_bike,
            self.park_and_ride_enabled && allow_pnr,
        )
    }

    /// Runs a 3-round One-to-All RAPTOR query for a spatially aggregated zone centroid with
    /// intra-zone RMS dispersion `origin_sigma_m` (`E[||X - s||] ≈ sqrt(d^2 + 0.5 * sigma^2)`),
    /// eliminating the centroid-on-stop zero-walk optimism bias in `FastEval`.
    pub fn query_one_to_all_with_dispersion(
        &self,
        origin_xy: MetersXY,
        dep_s: u32,
        origin_sigma_m: f32,
    ) -> RaptorResult {
        self.query_one_to_all_inner(
            origin_xy,
            dep_s,
            RaptorObjective::Generalized,
            origin_sigma_m.max(0.0),
            self.bike_access_enabled,
            self.park_and_ride_enabled,
        )
    }

    /// Runs a 3-round One-to-All RAPTOR query optimizing either `Generalized` cost or earliest `Clock` arrival.
    pub fn query_one_to_all_with_objective(
        &self,
        origin_xy: MetersXY,
        dep_s: u32,
        objective: RaptorObjective,
    ) -> RaptorResult {
        self.query_one_to_all_inner(
            origin_xy,
            dep_s,
            objective,
            0.0,
            self.bike_access_enabled,
            self.park_and_ride_enabled,
        )
    }

    /// Counts spatially distinct stop clusters (`>= 120m` apart, up to `6`) inside `1.4 * sigma_m`
    /// of `center`. By 2D Poisson/Voronoi geometry, when a zone has `k` spatially spread stops
    /// (dense multi-line network), the expected distance from a random resident to their NEAREST
    /// stop shrinks as `sigma / sqrt(k)` while remaining exact (`k = 1`) for a single corridor!
    #[inline]
    fn local_stop_cluster_count(&self, center: MetersXY, sigma_m: f32) -> f32 {
        if sigma_m <= 1.0 {
            return 1.0;
        }
        let r = (sigma_m * 1.4).max(160.0);
        let r2 = r * r;
        let sep2 = 120.0f32 * 120.0f32;
        let env = AABB::from_corners([center.x - r, center.y - r], [center.x + r, center.y + r]);
        let mut reps = [MetersXY::new(0.0, 0.0); 6];
        let mut count = 0usize;
        for item in self.stop_tree.locate_in_envelope_intersecting(&env) {
            let xy = self.stop_xy[item.stop_id.as_usize()];
            if center.distance_sq(xy) > r2 {
                continue;
            }
            if reps[..count].iter().all(|p| p.distance_sq(xy) >= sep2) {
                reps[count] = xy;
                count += 1;
                if count == reps.len() {
                    break;
                }
            }
        }
        (count.max(1)) as f32
    }

    /// Precomputes lossless access `(stop_idx, access_gen_s, access_clock_s)` and egress
    /// `(stop_idx, egress_gen_s, egress_clock_s)` stop lists ONCE per zone for a candidate
    /// `RaptorNetwork`, turning O(Z²) R-Tree lookups in FastEval into O(Z) with exact parity!
    pub fn precompute_zone_access_egress(
        &self,
        zone_centers: &[MetersXY],
        zone_sigmas: &[f32],
    ) -> (Vec<Vec<(usize, f32, f32)>>, Vec<Vec<(usize, f32, f32)>>) {
        self.precompute_zone_access_egress_with_options(
            zone_centers,
            zone_sigmas,
            RaptorObjective::Generalized,
            self.bike_access_enabled,
            self.park_and_ride_enabled,
        )
    }

    /// Precomputes lossless zone access & egress lists with explicit objective and traveler-level
    /// Bike+Ride / Park & Ride eligibility (intersected with network policy flags).
    pub fn precompute_zone_access_egress_with_options(
        &self,
        zone_centers: &[MetersXY],
        zone_sigmas: &[f32],
        objective: RaptorObjective,
        allow_bike: bool,
        allow_pnr: bool,
    ) -> (Vec<Vec<(usize, f32, f32)>>, Vec<Vec<(usize, f32, f32)>>) {
        let bike_on = self.bike_access_enabled && allow_bike;
        let pnr_on = self.park_and_ride_enabled && allow_pnr;
        let search_r = if pnr_on {
            3500.0f32
        } else if bike_on {
            2200.0f32
        } else {
            1200.0f32
        };
        let egress_r = 1200.0f32;
        let walk_mps = 1.25f32;
        let bike_mps = 3.8f32;
        let pnr_mps = 8.5f32;

        let is_better = |cand_g: f32, cand_c: f32, cur_g: f32, cur_c: f32| -> bool {
            match objective {
                RaptorObjective::Generalized => cand_g < cur_g,
                RaptorObjective::Clock => cand_c < cur_c || (cand_c == cur_c && cand_g < cur_g),
            }
        };

        let mut access_all = Vec::with_capacity(zone_centers.len());
        let mut egress_all = Vec::with_capacity(zone_centers.len());

        for (&xy, &sigma_raw) in zone_centers.iter().zip(zone_sigmas.iter()) {
            let sigma = sigma_raw.max(0.0);
            let k_clusters = self.local_stop_cluster_count(xy, sigma);
            let sigma2_half = 0.5 * sigma * sigma / k_clusters;

            let env_a = AABB::from_corners(
                [xy.x - search_r, xy.y - search_r],
                [xy.x + search_r, xy.y + search_r],
            );
            let mut acc = Vec::new();
            let mut egr = Vec::new();
            for item in self.stop_tree.locate_in_envelope_intersecting(&env_a) {
                let sid = item.stop_id.as_usize();
                let raw_straight = xy.distance_to(self.stop_xy[sid]);
                let straight = if sigma2_half > 0.0 {
                    (raw_straight * raw_straight + sigma2_half).sqrt()
                } else {
                    raw_straight
                };
                let d = straight * 1.18;
                let vert = self.stop_vertical_access_s[sid];
                let mut access_clock = f32::INFINITY;
                let mut access_gen = f32::INFINITY;
                if straight <= 1200.0 {
                    let c = d / walk_mps + vert;
                    access_clock = c;
                    access_gen = c * 1.30;
                }
                if bike_on && d <= 2200.0 {
                    let c = d / bike_mps + 75.0 + vert;
                    let g = c * 1.25;
                    if is_better(g, c, access_gen, access_clock) {
                        access_gen = g;
                        access_clock = c;
                    }
                }
                if pnr_on && self.stop_is_pnr[sid] && d <= 3500.0 {
                    let c = d / pnr_mps + 180.0 + vert;
                    let g = c * 1.15;
                    if is_better(g, c, access_gen, access_clock) {
                        access_gen = g;
                        access_clock = c;
                    }
                }
                if access_gen.is_finite() {
                    acc.push((sid, access_gen, access_clock));
                }
                if straight <= egress_r {
                    let ec = d / walk_mps + self.stop_vertical_egress_s[sid];
                    egr.push((sid, ec * 1.30, ec));
                }
            }
            // Retain the complete spatial catchment without lossy route-count pruning so
            // timetable boarding, earlier alighting, and transfer-only stops match Meso exactly.
            access_all.push(acc);
            egress_all.push(egr);
        }
        (access_all, egress_all)
    }

    /// Zero-allocation One-to-All RAPTOR query writing directly into a reusable `RaptorScratch` buffer!
    pub fn query_one_to_all_into_scratch(
        &self,
        access_stops: &[(usize, f32, f32)],
        dep_s: u32,
        objective: RaptorObjective,
        sc: &mut RaptorScratch,
    ) {
        let n = self.num_stops;
        let num_routes = self.routes.len();
        sc.prepare(n, num_routes);
        sc.objective = objective;

        let is_better = |cand_g: f32, cand_c: f32, cur_g: f32, cur_c: f32| -> bool {
            match objective {
                RaptorObjective::Generalized => cand_g < cur_g,
                RaptorObjective::Clock => cand_c < cur_c || (cand_c == cur_c && cand_g < cur_g),
            }
        };

        let mut any_marked = false;
        for &(sid, access_gen, access_clock) in access_stops {
            if is_better(
                access_gen,
                access_clock,
                sc.round_gen[sid],
                sc.round_clock[sid],
            ) {
                sc.round_gen[sid] = access_gen;
                sc.round_clock[sid] = access_clock;
                sc.board_round[sid] = 0;
                sc.board_via_xfer[sid] = false;
                sc.marked_stops[sid] = true;
                any_marked = true;
            }
        }

        let transfer_penalty_s = 180.0f32;
        for round in 1..=3usize {
            if !any_marked {
                break;
            }
            sc.prev_gen.copy_from_slice(&sc.round_gen);
            sc.prev_clock.copy_from_slice(&sc.round_clock);
            sc.prev_board_round.copy_from_slice(&sc.board_round);
            sc.prev_board_xfer.copy_from_slice(&sc.board_via_xfer);

            sc.active_routes.clear();
            for s in 0..n {
                if !sc.marked_stops[s] {
                    continue;
                }
                for &(r_idx, pos) in &self.stop_to_routes[s] {
                    let ri = r_idx as usize;
                    if sc.route_min_pos[ri] == u16::MAX {
                        sc.route_min_pos[ri] = pos;
                        sc.active_routes.push(r_idx);
                    } else if pos < sc.route_min_pos[ri] {
                        sc.route_min_pos[ri] = pos;
                    }
                }
            }
            if sc.active_routes.len() > 1 {
                sc.active_routes.sort_unstable();
            }

            sc.marked_stops.fill(false);
            any_marked = false;
            sc.ride_gen.fill(f32::INFINITY);
            sc.ride_clock.fill(f32::INFINITY);
            sc.ride_improved.fill(false);

            for ar_i in 0..sc.active_routes.len() {
                let r_idx = sc.active_routes[ar_i];
                let start_pos = sc.route_min_pos[r_idx as usize];
                sc.route_min_pos[r_idx as usize] = u16::MAX;
                let route = &self.routes[r_idx as usize];
                let mode_comfort = mode_in_vehicle_comfort_mult(route.mode);

                #[derive(Clone, Copy)]
                struct Onboard {
                    run_index: Option<usize>,
                    b_pos: u16,
                    b_sid: StopId,
                    service_period: usize,
                    b_gen_w: f32,
                    b_clock_w: f32,
                    b_round: u8,
                    b_xfer: bool,
                    acc_g: f32,
                    acc_c: f32,
                    hw_s: f32,
                }
                let mut onboard = [Onboard {
                    run_index: None,
                    b_pos: 0,
                    b_sid: StopId::new(0),
                    service_period: 0,
                    b_gen_w: 0.0,
                    b_clock_w: 0.0,
                    b_round: 0,
                    b_xfer: false,
                    acc_g: 0.0,
                    acc_c: 0.0,
                    hw_s: 0.0,
                }; 4];
                let mut onboard_len = 0usize;

                for pos in (start_pos as usize)..route.stops.len() {
                    let sid = route.stops[pos];
                    let si = sid.as_usize();

                    if pos > 0 && onboard_len > 0 {
                        for b in &mut onboard[..onboard_len] {
                            let bp = b.service_period;
                            let cum_t = &route.cum_time_by_period[bp];
                            let seg_dt = if let Some(idx) = b.run_index {
                                let run = &route.timetable[idx];
                                let from = if pos - 1 == b.b_pos as usize {
                                    run[pos - 1][1]
                                } else {
                                    run[pos - 1][0]
                                };
                                run[pos][0].saturating_sub(from) as f32
                            } else {
                                (cum_t[pos] - cum_t[pos - 1]).max(0.0)
                            };
                            let mult = if let Some(idx) = b.run_index {
                                route
                                    .run_crowd_mult
                                    .get(idx)
                                    .and_then(|v| v.get(pos - 1))
                                    .copied()
                                    .unwrap_or(1.0)
                            } else {
                                route.seg_crowd_mult_by_period[bp][pos - 1]
                            };
                            b.acc_g += seg_dt * mode_comfort * mult;
                            b.acc_c += seg_dt;
                        }
                    }

                    for b in &onboard[..onboard_len] {
                        let cand_gen = b.b_gen_w + b.acc_g;
                        let cand_clock = b.b_clock_w + b.acc_c;
                        if round == 1
                            && route.timetable.is_empty()
                            && b.hw_s > 0.0
                            && (pos as u16) > b.b_pos
                        {
                            record_r1_freq(
                                &mut sc.r1_freq[si],
                                FreqCand {
                                    route_idx: r_idx,
                                    line_id: route.line_id,
                                    board_pos: b.b_pos,
                                    alight_pos: pos as u16,
                                    service_period: b.service_period as u8,
                                    board_stop: b.b_sid,
                                    non_wait_gen_s: (cand_gen - 0.75 * b.hw_s).max(0.0),
                                    non_wait_clock_s: (cand_clock - 0.5 * b.hw_s).max(0.0),
                                    freq_vps: 1.0 / b.hw_s,
                                },
                                objective,
                            );
                        }
                        if is_better(cand_gen, cand_clock, sc.ride_gen[si], sc.ride_clock[si])
                            && is_better(
                                cand_gen,
                                cand_clock,
                                sc.best_tr_gen[si],
                                sc.best_tr_clock[si],
                            )
                        {
                            sc.ride_gen[si] = cand_gen;
                            sc.ride_clock[si] = cand_clock;
                            sc.ride_parents[si][round] = Some(RideParent {
                                prev_stop: b.b_sid,
                                prev_round: b.b_round,
                                prev_via_xfer: b.b_xfer,
                                route_idx: r_idx,
                                board_pos: b.b_pos,
                                alight_pos: pos as u16,
                                service_period: b.service_period,
                                run_idx: b.run_index.map(|i| i as u32),
                            });
                            sc.ride_improved[si] = true;

                            sc.best_tr_gen[si] = cand_gen;
                            sc.best_tr_clock[si] = cand_clock;
                            sc.best_round[si] = round as u8;
                            sc.best_via_xfer[si] = false;

                            if is_better(cand_gen, cand_clock, sc.round_gen[si], sc.round_clock[si])
                            {
                                sc.round_gen[si] = cand_gen;
                                sc.round_clock[si] = cand_clock;
                                sc.board_round[si] = round as u8;
                                sc.board_via_xfer[si] = false;
                                sc.marked_stops[si] = true;
                                any_marked = true;
                            }
                        }
                    }

                    let prev_g = sc.prev_gen[si];
                    let prev_c = sc.prev_clock[si];
                    if prev_g.is_finite() && prev_c.is_finite() {
                        let ready = dep_s as f32 + prev_c.max(0.);
                        let (cands, cand_cnt) = route.boarding_candidates(pos, ready, objective);
                        for (wait_clock, bp, run, hw_s) in
                            cands[..cand_cnt].iter().flatten().copied()
                        {
                            let wait_gen =
                                wait_clock * 1.5 + if round > 1 { transfer_penalty_s } else { 0.0 };
                            let cand_b_gen = prev_g + wait_gen;
                            let cand_b_clock = prev_c + wait_clock;
                            let new_label = Onboard {
                                run_index: run,
                                b_pos: pos as u16,
                                b_sid: sid,
                                service_period: bp,
                                b_gen_w: cand_b_gen,
                                b_clock_w: cand_b_clock,
                                b_round: sc.prev_board_round[si],
                                b_xfer: sc.prev_board_xfer[si],
                                acc_g: 0.0,
                                acc_c: 0.0,
                                hw_s,
                            };

                            if route.timetable.is_empty() || objective == RaptorObjective::Clock {
                                let replace = if onboard_len == 0 {
                                    true
                                } else {
                                    let cur = &onboard[0];
                                    let dwell = cur
                                        .run_index
                                        .filter(|_| pos + 1 < route.stops.len())
                                        .map(|idx| {
                                            let r = &route.timetable[idx];
                                            r[pos][1].saturating_sub(r[pos][0]) as f32
                                        })
                                        .unwrap_or(0.0);
                                    let dwell_g = if dwell > 0.0 {
                                        let m = cur
                                            .run_index
                                            .and_then(|idx| {
                                                route
                                                    .run_crowd_mult
                                                    .get(idx)
                                                    .and_then(|v| v.get(pos))
                                                    .copied()
                                            })
                                            .unwrap_or_else(|| {
                                                route.seg_crowd_mult_by_period[cur.service_period]
                                                    [pos]
                                            });
                                        dwell * mode_comfort * m
                                    } else {
                                        0.0
                                    };
                                    is_better(
                                        cand_b_gen,
                                        cand_b_clock,
                                        cur.b_gen_w + cur.acc_g + dwell_g,
                                        cur.b_clock_w + cur.acc_c + dwell,
                                    )
                                };
                                if replace {
                                    onboard[0] = new_label;
                                    onboard_len = 1;
                                }
                            } else if let Some(cur) = onboard[..onboard_len]
                                .iter_mut()
                                .find(|b| b.run_index == run)
                            {
                                let dwell = run
                                    .filter(|_| pos + 1 < route.stops.len())
                                    .map(|idx| {
                                        let r = &route.timetable[idx];
                                        r[pos][1].saturating_sub(r[pos][0]) as f32
                                    })
                                    .unwrap_or(0.0);
                                let dwell_g = if dwell > 0.0 {
                                    let m = run
                                        .and_then(|idx| {
                                            route
                                                .run_crowd_mult
                                                .get(idx)
                                                .and_then(|v| v.get(pos))
                                                .copied()
                                        })
                                        .unwrap_or(1.0);
                                    dwell * mode_comfort * m
                                } else {
                                    0.0
                                };
                                if is_better(
                                    cand_b_gen,
                                    cand_b_clock,
                                    cur.b_gen_w + cur.acc_g + dwell_g,
                                    cur.b_clock_w + cur.acc_c + dwell,
                                ) {
                                    *cur = new_label;
                                }
                            } else if onboard_len < 4 {
                                onboard[onboard_len] = new_label;
                                onboard_len += 1;
                            } else if let Some((wi, _)) = onboard[..onboard_len]
                                .iter()
                                .enumerate()
                                .max_by(|(_, a), (_, b)| {
                                    (a.b_gen_w + a.acc_g).total_cmp(&(b.b_gen_w + b.acc_g))
                                })
                            {
                                if cand_b_gen < onboard[wi].b_gen_w + onboard[wi].acc_g {
                                    onboard[wi] = new_label;
                                }
                            }
                        }
                    }
                }
            }

            for s in 0..n {
                if !sc.ride_improved[s] {
                    continue;
                }
                let base_g = sc.ride_gen[s];
                let base_c = sc.ride_clock[s];
                for &(to_stop, walk_s) in &self.transfers[s] {
                    let ti = to_stop.as_usize();
                    if ti == s {
                        continue;
                    }
                    let cand_c = base_c + walk_s;
                    let cand_g = base_g + walk_s * 1.30;
                    if is_better(cand_g, cand_c, sc.best_tr_gen[ti], sc.best_tr_clock[ti]) {
                        sc.best_tr_gen[ti] = cand_g;
                        sc.best_tr_clock[ti] = cand_c;
                        sc.best_round[ti] = round as u8;
                        sc.best_via_xfer[ti] = true;
                        sc.xfer_parents[ti][round] = Some(StopId::new(s as u32));

                        if is_better(cand_g, cand_c, sc.round_gen[ti], sc.round_clock[ti]) {
                            sc.round_gen[ti] = cand_g;
                            sc.round_clock[ti] = cand_c;
                            sc.board_round[ti] = round as u8;
                            sc.board_via_xfer[ti] = true;
                            sc.marked_stops[ti] = true;
                            any_marked = true;
                        }
                    }
                }
            }
        }
    }

    /// Solves the exact Spiess & Florian (1989) Common-Lines Optimal Strategy (Hyperpath) over
    /// direct frequency-based lines reaching `egress_stops` from a shared boarding hub (`<= 120m`
    /// radius, `<= 160m` pairwise stop separation). Evaluates EVERY distinct boarding stop cluster
    /// so adding any service is strictly monotonically non-worsening. Supports up to 6 parallel
    /// attractive lines with zero heap allocations!
    #[inline]
    fn solve_spiess_florian_hyperpath(
        &self,
        r1_freq: &[[Option<FreqCand>; 6]],
        egress_stops: &[(usize, f32, f32)],
        objective: RaptorObjective,
        best_single_gen: f32,
        best_single_clock: f32,
    ) -> Option<CompactJourney> {
        let mut cands: [Option<FreqCand>; 16] = [None; 16];
        let mut count = 0usize;
        let cand_key = |c: &FreqCand| match objective {
            RaptorObjective::Generalized => c.non_wait_gen_s,
            RaptorObjective::Clock => c.non_wait_clock_s,
        };

        for &(si, eg_g, eg_c) in egress_stops {
            for slot in &r1_freq[si] {
                let Some(mut c) = *slot else {
                    continue;
                };
                c.non_wait_gen_s += eg_g;
                c.non_wait_clock_s += eg_c;
                // Deduplicate by (physical `line_id`, `board_stop`) so the same line boarding at
                // different clusters stays available for its cluster while keeping best alighting stop.
                let mut merged = false;
                for existing in cands[..count].iter_mut().flatten() {
                    if existing.line_id == c.line_id && existing.board_stop == c.board_stop {
                        if cand_key(&c) < cand_key(existing) {
                            *existing = c;
                        }
                        merged = true;
                        break;
                    }
                }
                if !merged {
                    if count < 16 {
                        cands[count] = Some(c);
                        count += 1;
                    } else {
                        let mut worst_i = 0usize;
                        let mut worst_k = f32::NEG_INFINITY;
                        for (i, ec) in cands.iter().enumerate() {
                            if let Some(v) = ec {
                                let k = cand_key(v);
                                if k > worst_k {
                                    worst_k = k;
                                    worst_i = i;
                                }
                            }
                        }
                        if cand_key(&c) < worst_k {
                            cands[worst_i] = Some(c);
                        }
                    }
                }
            }
        }
        if count < 2 {
            return None;
        }

        // Insertion sort by objective non-wait cost ascending (exact Spiess & Florian greedy order!)
        let mut sorted = [cands[0].unwrap(); 16];
        for i in 1..count {
            let key = cands[i].unwrap();
            let mut j = i;
            while j > 0 && cand_key(&sorted[j - 1]) > cand_key(&key) {
                sorted[j] = sorted[j - 1];
                j -= 1;
            }
            sorted[j] = key;
        }

        let mut best_hp: Option<CompactJourney> = None;
        let mut best_hp_gen = best_single_gen;
        let mut best_hp_clock = best_single_clock;
        // Tight boarding-plaza cluster (<= 120m to anchor, <= 160m pairwise across all selected stops)
        const CLUSTER_R2: f32 = 120.0 * 120.0;
        const PAIRWISE_R2: f32 = 160.0 * 160.0;

        // Evaluate EVERY distinct boarding stop anchor so adding a line elsewhere can NEVER mask
        // a valid common-lines cluster (guarantees strict monotonicity!).
        for anchor_i in 0..count {
            let anchor_stop = sorted[anchor_i].board_stop;
            if sorted[..anchor_i]
                .iter()
                .any(|prev| prev.board_stop == anchor_stop)
            {
                continue;
            }
            let anchor_xy = self.stop_xy[anchor_stop.as_usize()];
            let mut sel = [sorted[0]; 6];
            let mut sel_n = 0usize;
            let mut f_sum = 0.0f32;
            let mut g_sum = 0.0f32;
            let mut c_sum = 0.0f32;
            let mut opt_obj = f32::INFINITY;

            for &c in &sorted[..count] {
                let bxy = self.stop_xy[c.board_stop.as_usize()];
                if bxy.distance_sq(anchor_xy) > CLUSTER_R2 {
                    continue;
                }
                // Deduplicate physical `line_id` within the cluster (best non-wait already comes first)
                if sel[..sel_n].iter().any(|s| s.line_id == c.line_id) {
                    continue;
                }
                if sel[..sel_n]
                    .iter()
                    .any(|s| self.stop_xy[s.board_stop.as_usize()].distance_sq(bxy) > PAIRWISE_R2)
                {
                    continue;
                }
                let ck = cand_key(&c);
                if sel_n == 0 || (sel_n < 6 && ck < opt_obj) {
                    sel[sel_n] = c;
                    sel_n += 1;
                    f_sum += c.freq_vps;
                    g_sum += c.freq_vps * c.non_wait_gen_s;
                    c_sum += c.freq_vps * c.non_wait_clock_s;
                    opt_obj = match objective {
                        RaptorObjective::Generalized => (g_sum + 0.75) / f_sum,
                        RaptorObjective::Clock => (c_sum + 0.5) / f_sum,
                    };
                } else if sel_n >= 1 && ck >= opt_obj {
                    break;
                }
            }
            if sel_n >= 2 {
                let opt_g = (g_sum + 0.75) / f_sum;
                let opt_c = (c_sum + 0.5) / f_sum;
                let improves = match objective {
                    RaptorObjective::Generalized => opt_g + 1e-3 < best_hp_gen,
                    RaptorObjective::Clock => {
                        opt_c + 1e-3 < best_hp_clock
                            || ((opt_c - best_hp_clock).abs() <= 1e-3 && opt_g + 1e-3 < best_hp_gen)
                    }
                };
                if improves {
                    let dummy = TransitLeg {
                        route_idx: 0,
                        board_pos: 0,
                        alight_pos: 0,
                        service_period: 0,
                        run_idx: None,
                    };
                    let mut legs = [dummy; 6];
                    let mut weights = [0.0f32; 6];
                    let mut clocks = [0.0f32; 6];
                    let exp_wait_c = 0.5 / f_sum;
                    for j in 0..sel_n {
                        legs[j] = TransitLeg {
                            route_idx: sel[j].route_idx,
                            board_pos: sel[j].board_pos,
                            alight_pos: sel[j].alight_pos,
                            service_period: sel[j].service_period as usize,
                            run_idx: None,
                        };
                        weights[j] = sel[j].freq_vps / f_sum;
                        clocks[j] = sel[j].non_wait_clock_s + exp_wait_c;
                    }
                    best_hp_gen = opt_g;
                    best_hp_clock = opt_c;
                    best_hp = Some(CompactJourney {
                        total_generalized_s: opt_g,
                        total_clock_s: opt_c,
                        num_legs: sel_n as u8,
                        is_hyperpath: true,
                        legs,
                        leg_weights: weights,
                        leg_clock_s: clocks,
                    });
                }
            }
        }
        best_hp
    }

    /// Zero-allocation destination evaluation reading directly from `RaptorScratch` + precomputed
    /// `egress_stops: &[(stop_idx, egress_gen_s, egress_clock_s)]`! Returns stack `CompactJourney`
    /// (combining parallel frequency lines via Spiess & Florian 1989 optimal strategies when beneficial).
    #[inline]
    pub fn evaluate_destination_from_scratch(
        &self,
        sc: &RaptorScratch,
        egress_stops: &[(usize, f32, f32)],
    ) -> Option<CompactJourney> {
        let mut best_stop = usize::MAX;
        let mut best_total_gen = f32::INFINITY;
        let mut best_total_clock = f32::INFINITY;
        for &(si, eg_g, eg_c) in egress_stops {
            if sc.best_round[si] == 0 {
                continue;
            }
            let bg = sc.best_tr_gen[si];
            if !bg.is_finite() {
                continue;
            }
            let cand_g = bg + eg_g;
            let cand_c = sc.best_tr_clock[si] + eg_c;
            let better = match sc.objective {
                RaptorObjective::Generalized => cand_g < best_total_gen,
                RaptorObjective::Clock => {
                    cand_c < best_total_clock
                        || (cand_c == best_total_clock && cand_g < best_total_gen)
                }
            };
            if better {
                best_total_gen = cand_g;
                best_total_clock = cand_c;
                best_stop = si;
            }
        }
        if best_stop == usize::MAX {
            return None;
        }
        if let Some(hp) = self.solve_spiess_florian_hyperpath(
            &sc.r1_freq,
            egress_stops,
            sc.objective,
            best_total_gen,
            best_total_clock,
        ) {
            return Some(hp);
        }
        let dummy = TransitLeg {
            route_idx: 0,
            board_pos: 0,
            alight_pos: 0,
            service_period: 0,
            run_idx: None,
        };
        let mut legs = [dummy; 6];
        let mut num_legs = 0usize;
        let mut cur_stop = best_stop;
        let mut cur_round = sc.best_round[best_stop] as usize;
        let mut cur_via_xfer = sc.best_via_xfer[best_stop];
        while cur_round > 0 && num_legs < 3 {
            if cur_via_xfer {
                let Some(prev_s) = sc.xfer_parents[cur_stop][cur_round] else {
                    break;
                };
                cur_stop = prev_s.as_usize();
                cur_via_xfer = false;
            } else {
                let Some(rp) = sc.ride_parents[cur_stop][cur_round] else {
                    break;
                };
                legs[num_legs] = TransitLeg {
                    route_idx: rp.route_idx,
                    board_pos: rp.board_pos,
                    alight_pos: rp.alight_pos,
                    service_period: rp.service_period,
                    run_idx: rp.run_idx,
                };
                num_legs += 1;
                cur_stop = rp.prev_stop.as_usize();
                cur_round = rp.prev_round as usize;
                cur_via_xfer = rp.prev_via_xfer;
            }
        }
        if num_legs == 0 {
            return None;
        }
        legs[..num_legs].reverse();
        Some(CompactJourney {
            total_generalized_s: best_total_gen,
            total_clock_s: best_total_clock,
            num_legs: num_legs as u8,
            is_hyperpath: false,
            legs,
            leg_weights: [1.0, 0.0, 0.0, 0.0, 0.0, 0.0],
            leg_clock_s: [best_total_clock, 0.0, 0.0, 0.0, 0.0, 0.0],
        })
    }

    fn query_one_to_all_inner(
        &self,
        origin_xy: MetersXY,
        dep_s: u32,
        objective: RaptorObjective,
        origin_sigma_m: f32,
        allow_bike: bool,
        allow_pnr: bool,
    ) -> RaptorResult {
        let n = self.num_stops;
        let mut round_gen = vec![f32::INFINITY; n];
        let mut round_clock = vec![f32::INFINITY; n];
        let mut board_round = vec![0u8; n];
        let mut board_via_xfer = vec![false; n];

        let mut best_tr_gen = vec![f32::INFINITY; n];
        let mut best_tr_clock = vec![f32::INFINITY; n];
        let mut best_round = vec![0u8; n];
        let mut best_via_xfer = vec![false; n];
        let mut ride_parents: Vec<[Option<RideParent>; 4]> = vec![[None; 4]; n];
        let mut xfer_parents: Vec<[Option<StopId>; 4]> = vec![[None; 4]; n];
        let mut r1_freq: Vec<[Option<FreqCand>; 6]> = vec![[None; 6]; n];

        let mut marked_stops = vec![false; n];
        let mut any_marked = false;

        let is_better = |cand_g: f32, cand_c: f32, cur_g: f32, cur_c: f32| -> bool {
            match objective {
                RaptorObjective::Generalized => cand_g < cur_g,
                RaptorObjective::Clock => cand_c < cur_c || (cand_c == cur_c && cand_g < cur_g),
            }
        };

        // Round 0: Access stops by Walk (up to 1200m), optional Bike (2200m), or P&R (3500m)
        let search_r = if allow_pnr {
            3500.0f32
        } else if allow_bike {
            2200.0f32
        } else {
            1200.0f32
        };
        let env = AABB::from_corners(
            [origin_xy.x - search_r, origin_xy.y - search_r],
            [origin_xy.x + search_r, origin_xy.y + search_r],
        );

        let walk_mps = 1.25f32;
        let bike_mps = 3.8f32;
        let pnr_mps = 8.5f32;

        let k_clusters = self.local_stop_cluster_count(origin_xy, origin_sigma_m);
        let sigma2_half = 0.5 * origin_sigma_m * origin_sigma_m / k_clusters;
        for item in self.stop_tree.locate_in_envelope_intersecting(&env) {
            let sid = item.stop_id.as_usize();
            let raw_straight = origin_xy.distance_to(self.stop_xy[sid]);
            let straight = if sigma2_half > 0.0 {
                (raw_straight * raw_straight + sigma2_half).sqrt()
            } else {
                raw_straight
            };
            let d = straight * 1.18;
            let vert = self.stop_vertical_access_s[sid];

            let mut access_clock = f32::INFINITY;
            let mut access_gen = f32::INFINITY;

            if straight <= 1200.0 {
                let c = d / walk_mps + vert;
                access_clock = c;
                access_gen = c * 1.30;
            }
            if allow_bike && d <= 2200.0 {
                let c = d / bike_mps + 75.0 + vert;
                let g = c * 1.25;
                if is_better(g, c, access_gen, access_clock) {
                    access_gen = g;
                    access_clock = c;
                }
            }
            if allow_pnr && self.stop_is_pnr[sid] && d <= 3500.0 {
                let c = d / pnr_mps + 180.0 + vert;
                let g = c * 1.15;
                if is_better(g, c, access_gen, access_clock) {
                    access_gen = g;
                    access_clock = c;
                }
            }

            if is_better(access_gen, access_clock, round_gen[sid], round_clock[sid]) {
                round_gen[sid] = access_gen;
                round_clock[sid] = access_clock;
                board_round[sid] = 0;
                board_via_xfer[sid] = false;
                marked_stops[sid] = true;
                any_marked = true;
            }
        }

        let transfer_penalty_s = 180.0f32;
        let num_routes = self.routes.len();
        let mut prev_gen = vec![f32::INFINITY; n];
        let mut prev_clock = vec![f32::INFINITY; n];
        let mut prev_board_round = vec![0u8; n];
        let mut prev_board_xfer = vec![false; n];
        let mut ride_gen = vec![f32::INFINITY; n];
        let mut ride_clock = vec![f32::INFINITY; n];
        let mut ride_improved = vec![false; n];
        let mut route_min_pos = vec![u16::MAX; num_routes];
        let mut active_routes: Vec<u32> = Vec::with_capacity(num_routes.min(32));

        for round in 1..=3usize {
            if !any_marked {
                break;
            }
            prev_gen.copy_from_slice(&round_gen);
            prev_clock.copy_from_slice(&round_clock);
            prev_board_round.copy_from_slice(&board_round);
            prev_board_xfer.copy_from_slice(&board_via_xfer);

            // Accumulate routes served by marked stops using flat O(1) array instead of BTreeMap!
            active_routes.clear();
            for s in 0..n {
                if !marked_stops[s] {
                    continue;
                }
                for &(r_idx, pos) in &self.stop_to_routes[s] {
                    let ri = r_idx as usize;
                    if route_min_pos[ri] == u16::MAX {
                        route_min_pos[ri] = pos;
                        active_routes.push(r_idx);
                    } else if pos < route_min_pos[ri] {
                        route_min_pos[ri] = pos;
                    }
                }
            }
            if active_routes.len() > 1 {
                active_routes.sort_unstable();
            }

            marked_stops.fill(false);
            any_marked = false;

            // Separate per-round ride arrival arrays (`tau_k`) so footpaths NEVER mutate ride parents!
            ride_gen.fill(f32::INFINITY);
            ride_clock.fill(f32::INFINITY);
            ride_improved.fill(false);

            // Scan each active route linearly from its earliest marked stop
            for &r_idx in &active_routes {
                let start_pos = route_min_pos[r_idx as usize];
                route_min_pos[r_idx as usize] = u16::MAX;
                let route = &self.routes[r_idx as usize];

                let mode_comfort = mode_in_vehicle_comfort_mult(route.mode);

                // Active boarded labels (1 for frequency/uncrowded routes; up to 3 competing runs
                // when scheduled runs have differing in-vehicle crowding multipliers so a less crowded
                // slightly later departure is never prematurely discarded before alighting!).
                #[derive(Clone, Copy)]
                struct Onboard {
                    run_index: Option<usize>,
                    b_pos: u16,
                    b_sid: StopId,
                    service_period: usize,
                    b_gen_w: f32,
                    b_clock_w: f32,
                    b_round: u8,
                    b_xfer: bool,
                    acc_g: f32,
                    acc_c: f32,
                    hw_s: f32,
                }
                let mut onboard: Vec<Onboard> = Vec::with_capacity(4);

                for pos in (start_pos as usize)..route.stops.len() {
                    let sid = route.stops[pos];
                    let si = sid.as_usize();

                    // Advance on-board in-vehicle time, empirical mode comfort, & multiplicative crowding discomfort across segment (pos-1 -> pos)
                    if pos > 0 {
                        for b in &mut onboard {
                            let bp = b.service_period;
                            let cum_t = &route.cum_time_by_period[bp];
                            let seg_dt = if let Some(idx) = b.run_index {
                                let run = &route.timetable[idx];
                                let from = if pos - 1 == b.b_pos as usize {
                                    run[pos - 1][1]
                                } else {
                                    run[pos - 1][0]
                                };
                                run[pos][0].saturating_sub(from) as f32
                            } else {
                                (cum_t[pos] - cum_t[pos - 1]).max(0.0)
                            };
                            let mult = if let Some(idx) = b.run_index {
                                route
                                    .run_crowd_mult
                                    .get(idx)
                                    .and_then(|v| v.get(pos - 1))
                                    .copied()
                                    .unwrap_or(1.0)
                            } else {
                                route.seg_crowd_mult_by_period[bp][pos - 1]
                            };
                            b.acc_g += seg_dt * mode_comfort * mult; // Generalized in-vehicle time (comfort + crowding)
                            b.acc_c += seg_dt; // Pure clock in-vehicle time (NO fake time distortion)
                        }
                    }

                    // Try alighting from any currently active onboard run
                    for b in &onboard {
                        let cand_gen = b.b_gen_w + b.acc_g;
                        let cand_clock = b.b_clock_w + b.acc_c;
                        if round == 1
                            && route.timetable.is_empty()
                            && b.hw_s > 0.0
                            && (pos as u16) > b.b_pos
                        {
                            record_r1_freq(
                                &mut r1_freq[si],
                                FreqCand {
                                    route_idx: r_idx,
                                    line_id: route.line_id,
                                    board_pos: b.b_pos,
                                    alight_pos: pos as u16,
                                    service_period: b.service_period as u8,
                                    board_stop: b.b_sid,
                                    non_wait_gen_s: (cand_gen - 0.75 * b.hw_s).max(0.0),
                                    non_wait_clock_s: (cand_clock - 0.5 * b.hw_s).max(0.0),
                                    freq_vps: 1.0 / b.hw_s,
                                },
                                objective,
                            );
                        }
                        if is_better(cand_gen, cand_clock, ride_gen[si], ride_clock[si])
                            && is_better(cand_gen, cand_clock, best_tr_gen[si], best_tr_clock[si])
                        {
                            ride_gen[si] = cand_gen;
                            ride_clock[si] = cand_clock;
                            ride_parents[si][round] = Some(RideParent {
                                prev_stop: b.b_sid,
                                prev_round: b.b_round,
                                prev_via_xfer: b.b_xfer,
                                route_idx: r_idx,
                                board_pos: b.b_pos,
                                alight_pos: pos as u16,
                                service_period: b.service_period,
                                run_idx: b.run_index.map(|i| i as u32),
                            });
                            ride_improved[si] = true;

                            best_tr_gen[si] = cand_gen;
                            best_tr_clock[si] = cand_clock;
                            best_round[si] = round as u8;
                            best_via_xfer[si] = false;

                            if is_better(cand_gen, cand_clock, round_gen[si], round_clock[si]) {
                                round_gen[si] = cand_gen;
                                round_clock[si] = cand_clock;
                                board_round[si] = round as u8;
                                board_via_xfer[si] = false;
                                marked_stops[si] = true;
                                any_marked = true;
                            }
                        }
                    }

                    // Check if boarding at `pos` from previous round improves or introduces a competing run.
                    let prev_g = prev_gen[si];
                    let prev_c = prev_clock[si];
                    if prev_g.is_finite() && prev_c.is_finite() {
                        let ready = dep_s as f32 + prev_c.max(0.);
                        let (cands, cand_cnt) = route.boarding_candidates(pos, ready, objective);
                        for (wait_clock, bp, run, hw_s) in
                            cands[..cand_cnt].iter().flatten().copied()
                        {
                            let wait_gen =
                                wait_clock * 1.5 + if round > 1 { transfer_penalty_s } else { 0.0 };
                            let cand_b_gen = prev_g + wait_gen;
                            let cand_b_clock = prev_c + wait_clock;
                            let new_label = Onboard {
                                run_index: run,
                                b_pos: pos as u16,
                                b_sid: sid,
                                service_period: bp,
                                b_gen_w: cand_b_gen,
                                b_clock_w: cand_b_clock,
                                b_round: prev_board_round[si],
                                b_xfer: prev_board_xfer[si],
                                acc_g: 0.0,
                                acc_c: 0.0,
                                hw_s,
                            };

                            if route.timetable.is_empty() || objective == RaptorObjective::Clock {
                                let replace = match onboard.first() {
                                    None => true,
                                    Some(cur) => {
                                        let dwell = cur
                                            .run_index
                                            .filter(|_| pos + 1 < route.stops.len())
                                            .map(|idx| {
                                                let r = &route.timetable[idx];
                                                r[pos][1].saturating_sub(r[pos][0]) as f32
                                            })
                                            .unwrap_or(0.0);
                                        let dwell_g = if dwell > 0.0 {
                                            let m = cur
                                                .run_index
                                                .and_then(|idx| {
                                                    route
                                                        .run_crowd_mult
                                                        .get(idx)
                                                        .and_then(|v| v.get(pos))
                                                        .copied()
                                                })
                                                .unwrap_or_else(|| {
                                                    route.seg_crowd_mult_by_period
                                                        [cur.service_period][pos]
                                                });
                                            dwell * mode_comfort * m
                                        } else {
                                            0.0
                                        };
                                        is_better(
                                            cand_b_gen,
                                            cand_b_clock,
                                            cur.b_gen_w + cur.acc_g + dwell_g,
                                            cur.b_clock_w + cur.acc_c + dwell,
                                        )
                                    }
                                };
                                if replace {
                                    onboard.clear();
                                    onboard.push(new_label);
                                }
                            } else {
                                // Scheduled Generalized routing: compare only against the same `run_index`
                                // (keeping distinct competing runs alive until alighting!).
                                if let Some(cur) = onboard.iter_mut().find(|b| b.run_index == run) {
                                    let dwell = run
                                        .filter(|_| pos + 1 < route.stops.len())
                                        .map(|idx| {
                                            let r = &route.timetable[idx];
                                            r[pos][1].saturating_sub(r[pos][0]) as f32
                                        })
                                        .unwrap_or(0.0);
                                    let dwell_g = if dwell > 0.0 {
                                        let m = run
                                            .and_then(|idx| {
                                                route
                                                    .run_crowd_mult
                                                    .get(idx)
                                                    .and_then(|v| v.get(pos))
                                                    .copied()
                                            })
                                            .unwrap_or(1.0);
                                        dwell * mode_comfort * m
                                    } else {
                                        0.0
                                    };
                                    if is_better(
                                        cand_b_gen,
                                        cand_b_clock,
                                        cur.b_gen_w + cur.acc_g + dwell_g,
                                        cur.b_clock_w + cur.acc_c + dwell,
                                    ) {
                                        *cur = new_label;
                                    }
                                } else {
                                    // Keep at most 4 distinct active runs per route scan (pruning worst generalized)
                                    if onboard.len() < 4 {
                                        onboard.push(new_label);
                                    } else if let Some((wi, _)) =
                                        onboard.iter().enumerate().max_by(|(_, a), (_, b)| {
                                            (a.b_gen_w + a.acc_g).total_cmp(&(b.b_gen_w + b.acc_g))
                                        })
                                    {
                                        if cand_b_gen < onboard[wi].b_gen_w + onboard[wi].acc_g {
                                            onboard[wi] = new_label;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // Relax footpaths strictly from immutable `ride_gen`/`ride_clock` labels of THIS round.
            // Transfers write ONLY to `xfer_parents[*][round]` and NEVER overwrite `ride_parents`!
            for s in 0..n {
                if !ride_improved[s] {
                    continue;
                }
                let base_g = ride_gen[s];
                let base_c = ride_clock[s];
                for &(to_stop, walk_s) in &self.transfers[s] {
                    let ti = to_stop.as_usize();
                    if ti == s {
                        continue;
                    }
                    let cand_c = base_c + walk_s;
                    let cand_g = base_g + walk_s * 1.30;
                    if is_better(cand_g, cand_c, best_tr_gen[ti], best_tr_clock[ti]) {
                        best_tr_gen[ti] = cand_g;
                        best_tr_clock[ti] = cand_c;
                        best_round[ti] = round as u8;
                        best_via_xfer[ti] = true;
                        xfer_parents[ti][round] = Some(StopId::new(s as u32));

                        if is_better(cand_g, cand_c, round_gen[ti], round_clock[ti]) {
                            round_gen[ti] = cand_g;
                            round_clock[ti] = cand_c;
                            board_round[ti] = round as u8;
                            board_via_xfer[ti] = true;
                            marked_stops[ti] = true;
                            any_marked = true;
                        }
                    }
                }
            }
        }

        RaptorResult {
            origin_xy,
            dep_s,
            objective,
            best_gen_s: best_tr_gen,
            best_clock_s: best_tr_clock,
            best_round,
            best_via_xfer,
            ride_parents,
            xfer_parents,
            r1_freq,
        }
    }

    /// Evaluates the best multi-modal transit journey to `dest_xy` using a precomputed `RaptorResult`.
    pub fn evaluate_destination(
        &self,
        res: &RaptorResult,
        dest_xy: MetersXY,
    ) -> Option<TransitJourney> {
        self.evaluate_destination_with_dispersion(res, dest_xy, 0.0)
    }

    /// Evaluates the best multi-modal transit journey to a spatially aggregated destination zone
    /// with intra-zone RMS dispersion `dest_sigma_m`.
    pub fn evaluate_destination_with_dispersion(
        &self,
        res: &RaptorResult,
        dest_xy: MetersXY,
        dest_sigma_m: f32,
    ) -> Option<TransitJourney> {
        let egress_r = 1200.0f32;
        let walk_mps = 1.25f32;
        let env = AABB::from_corners(
            [dest_xy.x - egress_r, dest_xy.y - egress_r],
            [dest_xy.x + egress_r, dest_xy.y + egress_r],
        );

        let mut best_stop: Option<usize> = None;
        let mut best_total_gen = f32::INFINITY;
        let mut best_total_clock = f32::INFINITY;
        let eff_sigma = dest_sigma_m.max(0.0);
        let k_clusters = self.local_stop_cluster_count(dest_xy, eff_sigma);
        let sigma2_half = 0.5 * eff_sigma * eff_sigma / k_clusters;
        let mut egress_buf: Vec<(usize, f32, f32)> = Vec::new();

        for item in self.stop_tree.locate_in_envelope_intersecting(&env) {
            let si = item.stop_id.as_usize();
            if res.best_round[si] == 0 || !res.best_gen_s[si].is_finite() {
                continue; // Must take at least 1 transit ride
            }
            let raw_straight = dest_xy.distance_to(self.stop_xy[si]);
            let straight = if sigma2_half > 0.0 {
                (raw_straight * raw_straight + sigma2_half).sqrt()
            } else {
                raw_straight
            };
            if straight > egress_r {
                continue;
            }
            let d = straight * 1.18;
            let exit_vert = self.stop_vertical_egress_s[si];
            let egress_c = d / walk_mps + exit_vert;
            let egress_g = egress_c * 1.30;
            egress_buf.push((si, egress_g, egress_c));
            let cand_c = res.best_clock_s[si] + egress_c;
            let cand_g = res.best_gen_s[si] + egress_g;
            let better = match res.objective {
                RaptorObjective::Generalized => cand_g < best_total_gen,
                RaptorObjective::Clock => {
                    cand_c < best_total_clock
                        || (cand_c == best_total_clock && cand_g < best_total_gen)
                }
            };
            if better {
                best_total_gen = cand_g;
                best_total_clock = cand_c;
                best_stop = Some(si);
            }
        }

        let end_stop = best_stop?;
        if !egress_buf.is_empty() {
            if let Some(hp) = self.solve_spiess_florian_hyperpath(
                &res.r1_freq,
                &egress_buf,
                res.objective,
                best_total_gen,
                best_total_clock,
            ) {
                return Some(TransitJourney {
                    total_generalized_s: hp.total_generalized_s,
                    total_clock_s: hp.total_clock_s,
                    num_transfers: 0,
                    legs: hp.leg_slice().to_vec(),
                    leg_weights: hp.weight_slice().to_vec(),
                    leg_clock_s: hp.clock_slice().to_vec(),
                });
            }
        }
        let mut legs = Vec::new();
        let mut cur_stop = end_stop;
        let mut cur_round = res.best_round[end_stop] as usize;
        let mut cur_via_xfer = res.best_via_xfer[end_stop];

        while cur_round > 0 {
            if cur_via_xfer {
                let Some(prev_s) = res.xfer_parents[cur_stop][cur_round] else {
                    break;
                };
                cur_stop = prev_s.as_usize();
                cur_via_xfer = false; // Always resolves to the immutable Ride label in `cur_round`
            } else {
                let Some(rp) = res.ride_parents[cur_stop][cur_round] else {
                    break;
                };
                legs.push(TransitLeg {
                    route_idx: rp.route_idx,
                    board_pos: rp.board_pos,
                    alight_pos: rp.alight_pos,
                    service_period: rp.service_period,
                    run_idx: rp.run_idx,
                });
                cur_stop = rp.prev_stop.as_usize();
                cur_round = rp.prev_round as usize;
                cur_via_xfer = rp.prev_via_xfer;
            }
        }
        legs.reverse();

        if legs.is_empty() {
            return None;
        }

        Some(TransitJourney {
            total_generalized_s: best_total_gen,
            total_clock_s: best_total_clock,
            num_transfers: (legs.len().saturating_sub(1)) as u8,
            legs,
            leg_weights: Vec::new(),
            leg_clock_s: Vec::new(),
        })
    }
}

#[test]
fn boarding_uses_actual_run_including_wait_and_intermediate_dwell() {
    let city = core_types::synthetic::build_grid_city(8, 500.);
    let mut net = TransitNetwork::default();
    let points = [0, 3, 7].map(|i| city.graph.node_xy[i]);
    net.add_line_from_waypoints(
        &city,
        "B".into(),
        TransitMode::Bus,
        &points,
        false,
        false,
        transit_model::LockState::ExistingLocked,
        None,
    )
    .unwrap();
    let line = &mut net.lines[0];
    line.reverse_stops.clear();
    line.reverse_edges.clear();
    line.timetable = vec![
        vec![[25200, 25200], [25380, 25440], [25680, 25680]],
        vec![[32400, 32400], [33180, 33240], [34080, 34080]],
    ];
    let rn = RaptorNetwork::build(&city, &net, &[]);
    assert_eq!(rn.routes.len(), 1);
    assert_eq!(rn.routes[0].departures_in_period(1), 2.);
    assert_eq!(rn.routes[0].departures_in_period(2), 0.);
    for (depart, expected) in [(25100, 580.), (25300, 8780.), (32300, 1780.)] {
        let result = rn.query_one_to_all(points[0], depart);
        assert_eq!(result.best_clock_s[2], expected);
    }
    let late = rn.query_one_to_all(points[0], 32500);
    assert!(!late.best_clock_s[2].is_finite());
    let reverse = rn.query_one_to_all(points[2], 25000);
    assert!(!reverse.best_clock_s[0].is_finite());
}

#[test]
fn boarding_at_intermediate_stop_accounts_for_onboard_dwell_and_ignores_post_midnight_runs() {
    let city = core_types::synthetic::build_grid_city(8, 300.);
    let mut net = TransitNetwork::default();
    let points = [0, 1, 5].map(|i| city.graph.node_xy[i]);
    net.add_line_from_waypoints(
        &city,
        "B".into(),
        TransitMode::Bus,
        &points,
        false,
        false,
        transit_model::LockState::ExistingLocked,
        None,
    )
    .unwrap();
    let line = &mut net.lines[0];
    line.reverse_stops.clear();
    line.reverse_edges.clear();
    // Run 0 departs stop 0 at 07:00, arrives stop 1 at 07:01, dwells 600s until 07:11, arrives stop 2 at 07:16.
    // Run 1 overtakes during that dwell: departs stop 1 at 07:02 and arrives stop 2 at 07:05.
    // Run 2 departs after midnight (24:30) and must not inflate period-5 capacity.
    line.timetable = vec![
        vec![[25200, 25200], [25260, 25860], [26160, 26160]],
        vec![[25140, 25140], [25320, 25320], [25500, 25500]],
        vec![[88200, 88200], [88300, 88300], [88600, 88600]],
    ];
    let rn = RaptorNetwork::build(&city, &net, &[]);
    let p1_deps: f32 = rn.routes.iter().map(|r| r.departures_in_period(1)).sum();
    let p5_deps: f32 = rn.routes.iter().map(|r| r.departures_in_period(5)).sum();
    assert_eq!(p1_deps, 2.);
    assert_eq!(p5_deps, 0.);

    // Departing at 07:00:00 (25200s) from 50m west of stop 1 (250m east of stop 0):
    // stop 0 is missed for Run 1 (06:59) and missed for Run 0 (07:00, walk takes 236s);
    // test instead from stop 0 at 07:00:00 (25200s): boarding Run 0 at stop 0 is instant (0s wait),
    // arrives stop 1 at 07:01 (60s), dwells 600s -> arrives stop 2 at 07:16 (960s).
    // Walking 100m? Use origin at 50m from stop 1? At 25200s, from origin 20m from stop 0,
    // actually put origin at stop 0 departing 06:59:50 (25190s) with stop 1 90m away (walk ~85s -> 07:01:15):
    // Wait: grid spacing is 300m, so place origin 100m from stop 1 (walk ~94s) and 200m from stop 0 (walk ~189s),
    // departing at 06:56:50 (25010s):
    //   - Stop 0: arrives 06:59:59 -> boards Run 0 at 07:00:00 (1s wait), arrives stop 1 at 07:01:00, dwells to 07:11:00 -> stop 2 at 07:16:00 (1150s).
    //   - Stop 1: arrives 06:58:24 -> boards Run 1 at 07:02:00 (216s wait) -> stop 2 at 07:05:00 (490s!).
    // Without accounting for Run 0's 600s dwell at stop 1, RAPTOR would compare arrival 07:01 against departure 07:02 and refuse Run 1!
    let origin = MetersXY::new(
        (points[0].x + points[1].x * 2.0) / 3.0,
        (points[0].y + points[1].y * 2.0) / 3.0,
    );
    let res = rn.query_one_to_all(origin, 25010);
    assert!(
        (res.best_clock_s[2] - 490.0).abs() < 1e-3,
        "expected overtaking Run 1 arrival in 490s, got {}",
        res.best_clock_s[2]
    );
    let j = rn.evaluate_destination(&res, points[2]).unwrap();
    assert_eq!(j.legs.len(), 1);
    assert_eq!(j.legs[0].board_pos, 1);
    assert!(j.legs[0].run_idx.is_some());
}

#[test]
fn raptor_selects_faster_overtaking_express_over_earlier_local() {
    let city = core_types::synthetic::build_grid_city(6, 400.);
    let mut net = TransitNetwork::default();
    let points = [0, 4].map(|i| city.graph.node_xy[i]);
    net.add_line_from_waypoints(
        &city,
        "E".into(),
        TransitMode::Bus,
        &points,
        false,
        false,
        transit_model::LockState::ExistingLocked,
        None,
    )
    .unwrap();
    let line = &mut net.lines[0];
    line.reverse_stops.clear();
    line.reverse_edges.clear();
    // Local departs 07:00 -> arrives 07:30; Express departs 07:05 -> arrives 07:15
    line.timetable = vec![
        vec![[25200, 25200], [27000, 27000]],
        vec![[25500, 25500], [26100, 26100]],
    ];
    let rn = RaptorNetwork::build(&city, &net, &[]);
    assert_eq!(
        rn.routes.len(),
        2,
        "overtaking runs must split into 2 FIFO groups"
    );
    // Ready at 06:59 (25140s): Express arrives at 07:15 (960s total), beating Local at 07:30 (1860s)
    let res = rn.query_one_to_all_with_objective(points[0], 25140, RaptorObjective::Clock);
    assert!(
        (res.best_clock_s[1] - 960.0).abs() < 1e-3,
        "expected Express arrival in 960s, got {}",
        res.best_clock_s[1]
    );
    let j = rn.evaluate_destination(&res, points[1]).unwrap();
    assert_eq!(j.legs.len(), 1);
    assert!(j.legs[0].run_idx.is_some());
}

#[test]
fn raptor_prefers_less_crowded_later_scheduled_run_for_generalized_objective() {
    let city = core_types::synthetic::build_grid_city(6, 400.);
    let mut net = TransitNetwork::default();
    let points = [0, 4].map(|i| city.graph.node_xy[i]);
    net.add_line_from_waypoints(
        &city,
        "C".into(),
        TransitMode::Bus,
        &points,
        false,
        false,
        transit_model::LockState::ExistingLocked,
        None,
    )
    .unwrap();
    let line = &mut net.lines[0];
    line.reverse_stops.clear();
    line.reverse_edges.clear();
    // Two 20-minute runs departing 1 minute apart (07:00 and 07:01), zero denied wait on both.
    line.timetable = vec![
        vec![[25200, 25200], [26400, 26400]],
        vec![[25260, 25260], [26460, 26460]],
    ];
    let mut rn = RaptorNetwork::build(&city, &net, &[]);
    assert_eq!(rn.routes.len(), 1);
    // Run 0 is crowded (1.15x generalized in-vehicle discomfort -> +180s > 1.5 * 60s = 90s wait)
    rn.routes[0].run_crowd_mult[0][0] = 1.15;
    rn.routes[0].run_crowd_mult[1][0] = 1.0;

    // Depart at 06:59:30 (25170s) so after 15s platform access (ready=25185s) BOTH 07:00 and 07:01 are catchable!
    // Generalized routing must pick uncrowded Run 1 instead of prematurely breaking on Run 0!
    let res_gen = rn.query_one_to_all(points[0], 25170);
    let j_gen = rn.evaluate_destination(&res_gen, points[1]).unwrap();
    assert_eq!(
        j_gen.legs[0].run_idx,
        Some(1),
        "Generalized RAPTOR must choose uncrowded Run 1 (gen={:.1}s), got run {:?}",
        j_gen.total_generalized_s,
        j_gen.legs[0].run_idx
    );

    // Clock-only routing still picks the earliest arrival (Run 0)
    let res_clk = rn.query_one_to_all_with_objective(points[0], 25170, RaptorObjective::Clock);
    let j_clk = rn.evaluate_destination(&res_clk, points[1]).unwrap();
    assert_eq!(j_clk.legs[0].run_idx, Some(0));
}
