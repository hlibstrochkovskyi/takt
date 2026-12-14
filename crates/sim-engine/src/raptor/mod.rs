use crate::common::{mode_in_vehicle_comfort_mult, routing_period, NUM_ROUTING_PERIODS};
use core_types::{CityWorld, EdgeId, LineId, MetersXY, StopId};
use rstar::{PointDistance, RTree, RTreeObject, AABB};
use transit_model::{
    kinematic_segment_time_s, station_vertical_egress_s, ServiceProfile, TransitMode,
    TransitNetwork,
};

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
}

#[derive(Debug, Clone)]
pub struct TransitJourney {
    pub total_generalized_s: f32,
    pub total_clock_s: f32,
    pub num_transfers: u8,
    pub legs: Vec<TransitLeg>,
}

#[derive(Debug, Clone, Copy)]
struct RideParent {
    prev_stop: StopId,
    prev_round: u8,
    prev_via_xfer: bool,
    route_idx: u32,
    board_pos: u16,
    alight_pos: u16,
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
}

impl RaptorNetwork {
    pub fn build(
        world: &CityWorld,
        net: &TransitNetwork,
        period_road_tt: &[Vec<f32>],
    ) -> Self {
        Self::build_with_overlay(world, net, period_road_tt, None, [0.0; NUM_ROUTING_PERIODS])
    }

    /// Zero-clone variant that applies a sparse per-edge dedicated-lane car-penalty overlay directly
    /// without cloning `period_road_tt`.
    pub fn build_with_overlay(
        world: &CityWorld,
        net: &TransitNetwork,
        period_road_tt: &[Vec<f32>],
        edge_ded_penalty_s: Option<&[f32]>,
        period_ded_scale: [f32; NUM_ROUTING_PERIODS],
    ) -> Self {
        let num_stops = net.stops.len();
        let num_edges = world.graph.num_edges();
        let stop_xy: Vec<MetersXY> = net.stops.iter().map(|s| s.xy).collect();
        let stop_vertical_access_s: Vec<f32> =
            net.stops.iter().map(|s| s.vertical_access_s).collect();
        let stop_vertical_egress_s: Vec<f32> = net
            .stops
            .iter()
            .map(|s| station_vertical_egress_s(s.mode, s.depth_m()))
            .collect();
        let stop_is_pnr: Vec<bool> = net.stops.iter().map(|s| s.is_park_and_ride).collect();

        let tree_items: Vec<StopRTreeItem> = net
            .stops
            .iter()
            .map(|s| StopRTreeItem {
                stop_id: s.id,
                xy: [s.xy.x, s.xy.y],
            })
            .collect();
        let stop_tree = RTree::bulk_load(tree_items);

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

                // Compute cumulative stop-to-stop travel times per routing period.
                // Dedicated lanes only insulate from traffic on edges that actually have >= 2 lanes
                // (single-lane streets cannot physically separate a lane without closing to cars).
                let cum_time_by_period: [Vec<f32>; NUM_ROUTING_PERIODS] =
                    std::array::from_fn(|p| {
                        let mut cum = Vec::with_capacity(stops.len());
                        cum.push(0.0f32);

                        let road_cong_mult = if line.mode == TransitMode::Metro || edges.is_empty()
                        {
                            1.0f32
                        } else {
                            let mut ff_sum = 0.0f32;
                            let mut cur_sum = 0.0f32;
                            for &e in edges {
                                let ei = e.as_usize();
                                if ei >= num_edges {
                                    continue;
                                }
                                let ff = world.graph.free_flow_time_s(e).max(0.5);
                                let edge_has_dedicated_sep =
                                    line.dedicated_lane && world.graph.edge_lanes[ei] >= 2;
                                let cur = if edge_has_dedicated_sep {
                                    ff
                                } else {
                                    let base_tt = period_road_tt
                                        .get(p)
                                        .and_then(|v| v.get(ei))
                                        .copied()
                                        .unwrap_or(ff);
                                    let extra = edge_ded_penalty_s
                                        .and_then(|ov| ov.get(ei))
                                        .copied()
                                        .unwrap_or(0.0)
                                        * period_ded_scale[p];
                                    base_tt + extra
                                };
                                ff_sum += ff;
                                cur_sum += cur;
                            }
                            if ff_sum > 0.0 {
                                (cur_sum / ff_sum).clamp(1.0, 4.5)
                            } else {
                                1.0
                            }
                        };

                        // TSP reduces signal delay rather than speeding up kinematic acceleration
                        let tsp_signal_saving = if line.tsp_enabled { 4.5 } else { 0.0 };
                        let mut acc = 0.0f32;
                        for w in stops.windows(2) {
                            let a = stop_xy[w[0].as_usize()];
                            let b = stop_xy[w[1].as_usize()];
                            let dist = if line.mode == TransitMode::Metro {
                                a.distance_to(b)
                            } else {
                                a.distance_to(b) * 1.22
                            };
                            let base_run = kinematic_segment_time_s(dist, &spec, None);
                            let seg_run = (base_run * road_cong_mult - tsp_signal_saving)
                                .max(base_run * 0.85);
                            acc += seg_run + spec.dwell_time_s;
                            cum.push(acc);
                        }
                        cum
                    });

                let num_segs = stops.len() - 1;
                let seg_crowd_mult_by_period: [Vec<f32>; NUM_ROUTING_PERIODS] =
                    std::array::from_fn(|_| vec![1.0f32; num_segs]);
                let stop_denied_wait_by_period: [Vec<f32>; NUM_ROUTING_PERIODS] =
                    std::array::from_fn(|_| vec![0.0f32; stops.len()]);

                let route_idx = routes.len() as u32;
                for (pos, &sid) in stops.iter().enumerate() {
                    stop_to_routes[sid.as_usize()].push((route_idx, pos as u16));
                }

                routes.push(RaptorRoute {
                    route_idx,
                    line_id: line.id,
                    dir,
                    mode: line.mode,
                    stops: stops.clone(),
                    cum_time_by_period,
                    seg_crowd_mult_by_period,
                    stop_denied_wait_by_period,
                    vehicle_capacity: spec.vehicle_capacity,
                    service: line.service,
                    road_edges: edges.clone(),
                });
            }
        }

        let mut transfers = vec![Vec::new(); num_stops];
        for tr in &net.transfers {
            if tr.from_stop.as_usize() < num_stops
                && tr.to_stop.as_usize() < num_stops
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
        self.query_one_to_all_with_objective(origin_xy, dep_s, RaptorObjective::Generalized)
    }

    /// Runs a 3-round One-to-All RAPTOR query optimizing either `Generalized` cost or earliest `Clock` arrival.
    pub fn query_one_to_all_with_objective(
        &self,
        origin_xy: MetersXY,
        dep_s: u32,
        objective: RaptorObjective,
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

        let mut marked_stops = vec![false; n];
        let mut any_marked = false;

        let is_better = |cand_g: f32, cand_c: f32, cur_g: f32, cur_c: f32| -> bool {
            match objective {
                RaptorObjective::Generalized => cand_g < cur_g,
                RaptorObjective::Clock => cand_c < cur_c || (cand_c == cur_c && cand_g < cur_g),
            }
        };

        // Round 0: Access stops by Walk (up to 1200m), optional Bike (2200m), or P&R (3500m)
        let search_r = if self.park_and_ride_enabled {
            3500.0f32
        } else if self.bike_access_enabled {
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

        for item in self.stop_tree.locate_in_envelope_intersecting(&env) {
            let sid = item.stop_id.as_usize();
            let straight = origin_xy.distance_to(self.stop_xy[sid]);
            let d = straight * 1.18;
            let vert = self.stop_vertical_access_s[sid];

            let mut access_clock = f32::INFINITY;
            let mut access_gen = f32::INFINITY;

            if straight <= 1200.0 {
                let c = d / walk_mps + vert;
                access_clock = c;
                access_gen = c * 1.30;
            }
            if self.bike_access_enabled && d <= 2200.0 {
                let c = d / bike_mps + 75.0 + vert;
                let g = c * 1.25;
                if is_better(g, c, access_gen, access_clock) {
                    access_gen = g;
                    access_clock = c;
                }
            }
            if self.park_and_ride_enabled && self.stop_is_pnr[sid] && d <= 3500.0 {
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

                // Active boarded state: (board_pos, board_stop, board_period, b_gen_with_wait, b_clock_with_wait, b_round, b_via_xfer, acc_gen_inveh, acc_clock_inveh)
                let mut boarded: Option<(u16, StopId, usize, f32, f32, u8, bool, f32, f32)> = None;

                for pos in (start_pos as usize)..route.stops.len() {
                    let sid = route.stops[pos];
                    let si = sid.as_usize();

                    // Advance on-board in-vehicle time, empirical mode comfort, & multiplicative crowding discomfort across segment (pos-1 -> pos)
                    if pos > 0 {
                        if let Some(ref mut b) = boarded {
                            let bp = b.2;
                            let cum_t = &route.cum_time_by_period[bp];
                            let seg_dt = (cum_t[pos] - cum_t[pos - 1]).max(0.0);
                            let mult = route.seg_crowd_mult_by_period[bp][pos - 1];
                            b.7 += seg_dt * mode_comfort * mult; // Generalized in-vehicle time (comfort + crowding)
                            b.8 += seg_dt; // Pure clock in-vehicle time (NO fake time distortion)
                        }
                    }

                    // Try alighting if currently on board
                    if let Some((b_pos, b_sid, _, b_gen_w, b_clock_w, b_round, b_xfer, acc_g, acc_c)) =
                        boarded
                    {
                        let cand_gen = b_gen_w + acc_g;
                        let cand_clock = b_clock_w + acc_c;
                        if is_better(cand_gen, cand_clock, ride_gen[si], ride_clock[si])
                            && is_better(cand_gen, cand_clock, best_tr_gen[si], best_tr_clock[si])
                        {
                            ride_gen[si] = cand_gen;
                            ride_clock[si] = cand_clock;
                            ride_parents[si][round] = Some(RideParent {
                                prev_stop: b_sid,
                                prev_round: b_round,
                                prev_via_xfer: b_xfer,
                                route_idx: r_idx,
                                board_pos: b_pos,
                                alight_pos: pos as u16,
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

                    // Check if boarding at `pos` from previous round improves current boarded state.
                    // Evaluate service availability & headway at the ACTUAL boarding stop clock time!
                    let prev_g = prev_gen[si];
                    let prev_c = prev_clock[si];
                    if prev_g.is_finite() && prev_c.is_finite() {
                        let board_abs_s = dep_s.saturating_add(prev_c.max(0.0) as u32);
                        if let Some(headway_s) = route.service.headway_at_s(board_abs_s) {
                            let bp = routing_period(board_abs_s);
                            let denied_w = route.stop_denied_wait_by_period[bp][pos];
                            let wait_clock = 0.5 * (headway_s as f32) + denied_w;
                            let wait_gen = wait_clock * 1.5
                                + if round > 1 { transfer_penalty_s } else { 0.0 };
                            let cand_b_gen = prev_g + wait_gen;
                            let cand_b_clock = prev_c + wait_clock;

                            let replace = match boarded {
                                None => true,
                                Some((_, _, _, cur_bg, cur_bc, _, _, acc_g, acc_c)) => {
                                    is_better(cand_b_gen, cand_b_clock, cur_bg + acc_g, cur_bc + acc_c)
                                }
                            };
                            if replace {
                                boarded = Some((
                                    pos as u16,
                                    sid,
                                    bp,
                                    cand_b_gen,
                                    cand_b_clock,
                                    prev_board_round[si],
                                    prev_board_xfer[si],
                                    0.0,
                                    0.0,
                                ));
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
        }
    }

    /// Evaluates the best multi-modal transit journey to `dest_xy` using a precomputed `RaptorResult`.
    pub fn evaluate_destination(
        &self,
        res: &RaptorResult,
        dest_xy: MetersXY,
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

        for item in self.stop_tree.locate_in_envelope_intersecting(&env) {
            let si = item.stop_id.as_usize();
            if res.best_round[si] == 0 || !res.best_gen_s[si].is_finite() {
                continue; // Must take at least 1 transit ride
            }
            let straight = dest_xy.distance_to(self.stop_xy[si]);
            if straight > egress_r {
                continue;
            }
            let d = straight * 1.18;
            let exit_vert = self.stop_vertical_egress_s[si];
            let egress_c = d / walk_mps + exit_vert;
            let cand_c = res.best_clock_s[si] + egress_c;
            let cand_g = res.best_gen_s[si] + egress_c * 1.30;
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
        })
    }
}
