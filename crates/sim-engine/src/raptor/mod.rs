use crate::common::{routing_period, NUM_ROUTING_PERIODS};
use core_types::{CityWorld, EdgeId, LineId, MetersXY, StopId};
use rstar::{PointDistance, RTree, RTreeObject, AABB};
use std::collections::BTreeMap;
use transit_model::{kinematic_segment_time_s, ServiceProfile, TransitMode, TransitNetwork};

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
    /// Crowding / denied-boarding extra delay (seconds) per segment `(k -> k+1)`, per period.
    pub seg_crowding_delay_by_period: [Vec<f32>; NUM_ROUTING_PERIODS],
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
/// depth-dependent vertical escalator access, optional bike access, and crowding feedback.
pub struct RaptorNetwork {
    pub num_stops: usize,
    pub stop_xy: Vec<MetersXY>,
    pub stop_vertical_access_s: Vec<f32>,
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
enum LabelParent {
    Access,
    Ride {
        prev_stop: StopId,
        prev_round: u8,
        route_idx: u32,
        board_pos: u16,
        alight_pos: u16,
    },
    Transfer {
        prev_stop: StopId,
    },
}

/// Result of a One-to-All RAPTOR query from a single origin point & departure time.
/// Allows O(1) lookup & journey reconstruction to ANY destination point in the city!
pub struct RaptorResult {
    pub origin_xy: MetersXY,
    pub dep_s: u32,
    pub best_gen_s: Vec<f32>,
    pub best_clock_s: Vec<f32>,
    best_round: Vec<u8>,
    parents: Vec<[Option<LabelParent>; 4]>,
}

impl RaptorNetwork {
    pub fn build(
        world: &CityWorld,
        net: &TransitNetwork,
        period_road_tt: &[Vec<f32>],
    ) -> Self {
        let num_stops = net.stops.len();
        let stop_xy: Vec<MetersXY> = net.stops.iter().map(|s| s.xy).collect();
        let stop_vertical_access_s: Vec<f32> =
            net.stops.iter().map(|s| s.vertical_access_s).collect();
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
                if stops.len() < 2 {
                    continue;
                }

                // Compute cumulative stop-to-stop travel times per routing period
                // (shared-lane Bus/Tram reflects real road congestion; dedicated BRT/Tram/Metro stays fast!)
                let cum_time_by_period: [Vec<f32>; NUM_ROUTING_PERIODS] =
                    std::array::from_fn(|p| {
                        let mut cum = Vec::with_capacity(stops.len());
                        cum.push(0.0f32);

                        // Estimate average congestion multiplier along this line's road edges in period `p`
                        let road_cong_mult = if line.mode == TransitMode::Metro
                            || line.dedicated_lane
                            || edges.is_empty()
                        {
                            1.0f32
                        } else {
                            let mut ff_sum = 0.0f32;
                            let mut cur_sum = 0.0f32;
                            for &e in edges {
                                let ei = e.as_usize();
                                let ff = world.graph.free_flow_time_s(e).max(0.5);
                                let cur = period_road_tt
                                    .get(p)
                                    .and_then(|v| v.get(ei))
                                    .copied()
                                    .unwrap_or(ff);
                                ff_sum += ff;
                                cur_sum += cur;
                            }
                            if ff_sum > 0.0 {
                                (cur_sum / ff_sum).clamp(1.0, 4.5)
                            } else {
                                1.0
                            }
                        };

                        let tsp_factor = if line.tsp_enabled { 0.88 } else { 1.0 };
                        let mut acc = 0.0f32;
                        for w in stops.windows(2) {
                            let a = stop_xy[w[0].as_usize()];
                            let b = stop_xy[w[1].as_usize()];
                            let dist = if line.mode == TransitMode::Metro {
                                a.distance_to(b)
                            } else {
                                a.distance_to(b) * 1.22
                            };
                            let seg_run = kinematic_segment_time_s(dist, &spec, None)
                                * road_cong_mult
                                * tsp_factor;
                            acc += seg_run + spec.dwell_time_s;
                            cum.push(acc);
                        }
                        cum
                    });

                let num_segs = stops.len() - 1;
                let seg_crowding_delay_by_period: [Vec<f32>; NUM_ROUTING_PERIODS] =
                    std::array::from_fn(|_| vec![0.0f32; num_segs]);

                let route_idx = routes.len() as u32;
                for (pos, &sid) in stops.iter().enumerate() {
                    if sid.as_usize() < num_stops {
                        stop_to_routes[sid.as_usize()].push((route_idx, pos as u16));
                    }
                }

                routes.push(RaptorRoute {
                    route_idx,
                    line_id: line.id,
                    dir,
                    mode: line.mode,
                    stops: stops.clone(),
                    cum_time_by_period,
                    seg_crowding_delay_by_period,
                    vehicle_capacity: spec.vehicle_capacity,
                    service: line.service,
                    road_edges: edges.clone(),
                });
            }
        }

        let mut transfers = vec![Vec::new(); num_stops];
        for tr in &net.transfers {
            if tr.from_stop.as_usize() < num_stops && tr.to_stop.as_usize() < num_stops {
                transfers[tr.from_stop.as_usize()].push((tr.to_stop, tr.walk_time_s));
            }
        }

        Self {
            num_stops,
            stop_xy,
            stop_vertical_access_s,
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

    /// Runs a 3-round (up to 2 transfers) One-to-All RAPTOR query from `origin_xy` at `dep_s`.
    pub fn query_one_to_all(&self, origin_xy: MetersXY, dep_s: u32) -> RaptorResult {
        let n = self.num_stops;
        let period = routing_period(dep_s);
        let mut best_gen = vec![f32::INFINITY; n];
        let mut best_clock = vec![f32::INFINITY; n];
        let mut best_round = vec![0u8; n];
        let mut parents = vec![[None; 4]; n];

        let mut marked_stops = vec![false; n];
        let mut any_marked = false;

        // Round 0: Access stops by Walk (up to 1200m straight-line), optional Bike (2200m), or P&R (3500m)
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
                if g < access_gen {
                    access_gen = g;
                    access_clock = c;
                }
            }
            if self.park_and_ride_enabled && self.stop_is_pnr[sid] && d <= 3500.0 {
                let c = d / pnr_mps + 180.0 + vert;
                let g = c * 1.15;
                if g < access_gen {
                    access_gen = g;
                    access_clock = c;
                }
            }

            if access_gen < best_gen[sid] {
                best_gen[sid] = access_gen;
                best_clock[sid] = access_clock;
                best_round[sid] = 0;
                parents[sid][0] = Some(LabelParent::Access);
                marked_stops[sid] = true;
                any_marked = true;
            }
        }

        // Rounds 1..=3 (up to 2 transfers): track best transit-only arrival (`best_tr_*`)
        // separately from Round-0 walk access so stops within walk radius of the origin
        // remain valid alighting targets for transit rides!
        let transfer_penalty_s = 210.0f32;
        let mut round_gen = best_gen.clone();
        let mut round_clock = best_clock.clone();
        let mut board_round = vec![0u8; n];
        let mut best_tr_gen = vec![f32::INFINITY; n];
        let mut best_tr_clock = vec![f32::INFINITY; n];

        for round in 1..=3usize {
            if !any_marked {
                break;
            }
            let prev_gen = round_gen.clone();
            let prev_clock = round_clock.clone();
            let prev_board_round = board_round.clone();

            // Accumulate routes served by marked stops: route_idx -> earliest marked stop position
            let mut q_routes: BTreeMap<u32, u16> = BTreeMap::new();
            for s in 0..n {
                if !marked_stops[s] {
                    continue;
                }
                for &(r_idx, pos) in &self.stop_to_routes[s] {
                    q_routes
                        .entry(r_idx)
                        .and_modify(|e| {
                            if pos < *e {
                                *e = pos;
                            }
                        })
                        .or_insert(pos);
                }
            }

            marked_stops.fill(false);
            any_marked = false;
            let mut ride_improved = vec![false; n];

            // Scan each active route linearly from its earliest marked stop
            for (r_idx, start_pos) in q_routes {
                let route = &self.routes[r_idx as usize];
                let Some(headway_s) = route.service.headway_at_s(dep_s) else {
                    continue;
                };
                // Expected wait time = 0.5 * headway, weighted by 1.5x waiting discomfort
                let wait_clock = 0.5 * (headway_s as f32);
                let wait_gen = wait_clock * 1.5 + if round > 1 { transfer_penalty_s } else { 0.0 };
                let cum_t = &route.cum_time_by_period[period];
                let crowd_d = &route.seg_crowding_delay_by_period[period];

                let mut boarded: Option<(u16, StopId, f32, f32, u8)> = None;
                let mut acc_crowd_s = 0.0f32;

                for pos in (start_pos as usize)..route.stops.len() {
                    let sid = route.stops[pos];
                    let si = sid.as_usize();

                    if pos > 0 && boarded.is_some() {
                        acc_crowd_s += crowd_d[pos - 1];
                    }

                    // Try alighting if currently on board
                    if let Some((b_pos, b_sid, b_gen, b_clock, b_round)) = boarded {
                        let in_veh_s = (cum_t[pos] - cum_t[b_pos as usize]).max(0.0);
                        let cand_clock = b_clock + wait_clock + in_veh_s + acc_crowd_s * 0.5;
                        let cand_gen = b_gen + wait_gen + in_veh_s + acc_crowd_s;
                        if cand_gen < best_tr_gen[si] {
                            best_tr_gen[si] = cand_gen;
                            best_tr_clock[si] = cand_clock;
                            best_round[si] = round as u8;
                            parents[si][round] = Some(LabelParent::Ride {
                                prev_stop: b_sid,
                                prev_round: b_round,
                                route_idx: r_idx,
                                board_pos: b_pos,
                                alight_pos: pos as u16,
                            });
                            ride_improved[si] = true;
                            if cand_gen < round_gen[si] {
                                round_gen[si] = cand_gen;
                                round_clock[si] = cand_clock;
                                board_round[si] = round as u8;
                                marked_stops[si] = true;
                                any_marked = true;
                            }
                        }
                    }

                    // Check if boarding at `pos` from previous round improves current boarded state
                    let prev_g = prev_gen[si];
                    if prev_g.is_finite() {
                        let replace = match boarded {
                            None => true,
                            Some((b_pos, _, b_gen, _, _)) => {
                                let cur_in_veh = (cum_t[pos] - cum_t[b_pos as usize]).max(0.0);
                                prev_g < b_gen + cur_in_veh + acc_crowd_s
                            }
                        };
                        if replace {
                            boarded = Some((
                                pos as u16,
                                sid,
                                prev_g,
                                prev_clock[si],
                                prev_board_round[si],
                            ));
                            acc_crowd_s = 0.0;
                        }
                    }
                }
            }

            // Relax footpath & underground interchange transfers from Ride-improved stops
            // using a frozen post-ride snapshot so transfers are strictly 1-hop and acyclic.
            let snap_gen = best_tr_gen.clone();
            let snap_clock = best_tr_clock.clone();
            for s in 0..n {
                if !ride_improved[s] {
                    continue;
                }
                let base_g = snap_gen[s];
                let base_c = snap_clock[s];
                if !base_g.is_finite() {
                    continue;
                }
                for &(to_stop, walk_s) in &self.transfers[s] {
                    let ti = to_stop.as_usize();
                    let cand_c = base_c + walk_s;
                    let cand_g = base_g + walk_s * 1.30;
                    if cand_g < best_tr_gen[ti] {
                        best_tr_gen[ti] = cand_g;
                        best_tr_clock[ti] = cand_c;
                        best_round[ti] = round as u8;
                        parents[ti][round] = Some(LabelParent::Transfer {
                            prev_stop: StopId::new(s as u32),
                        });
                        if cand_g < round_gen[ti] {
                            round_gen[ti] = cand_g;
                            round_clock[ti] = cand_c;
                            board_round[ti] = round as u8;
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
            best_gen_s: best_tr_gen,
            best_clock_s: best_tr_clock,
            best_round,
            parents,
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
            // Egress includes escalator rise out of deep stations, without repeating entry turnstile wait
            let exit_vert = (self.stop_vertical_access_s[si] - 25.0).max(0.0);
            let egress_c = d / walk_mps + exit_vert;
            let cand_g = res.best_gen_s[si] + egress_c * 1.30;
            if cand_g < best_total_gen {
                best_total_gen = cand_g;
                best_total_clock = res.best_clock_s[si] + egress_c;
                best_stop = Some(si);
            }
        }

        let end_stop = best_stop?;
        let mut legs = Vec::new();
        let mut cur_stop = end_stop;
        let mut cur_round = res.best_round[end_stop] as usize;

        let mut steps = 0usize;
        while cur_round > 0 && steps < 16 {
            steps += 1;
            match res.parents[cur_stop][cur_round] {
                Some(LabelParent::Ride {
                    prev_stop,
                    prev_round,
                    route_idx,
                    board_pos,
                    alight_pos,
                }) => {
                    legs.push(TransitLeg {
                        route_idx,
                        board_pos,
                        alight_pos,
                    });
                    cur_stop = prev_stop.as_usize();
                    cur_round = prev_round as usize;
                }
                Some(LabelParent::Transfer { prev_stop }) => {
                    cur_stop = prev_stop.as_usize();
                }
                _ => break,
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
