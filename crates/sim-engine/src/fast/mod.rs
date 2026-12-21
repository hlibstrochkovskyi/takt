use crate::common::{
    bike_generalized_cost_min, bpr_travel_time_s, car_cordon_toll_min,
    car_generalized_cost_with_parking_min, mnl_probs_4mode, routing_period,
    transit_generalized_cost_min, walk_generalized_cost_min, LineRidershipSummary,
    ParkingDensityGrid, SimConfig, NUM_ROUTING_PERIODS,
};
use crate::raptor::{CompactJourney, RaptorNetwork, RaptorObjective, RaptorScratch};
use crate::routing::{bike_edge_time_s, walk_edge_time_s};
use core_types::{AccessMask, CityWorld, EdgeId, MetersXY, NodeId};
use demand_gen::{DemandModel, SplitMix64, TripKind};
use rayon::prelude::*;
use rstar::{PointDistance, RTree, RTreeObject, AABB};
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::cmp::Ordering;
use std::collections::{BTreeMap, BinaryHeap};
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::sync::Arc;
use transit_model::TransitNetwork;

thread_local! {
    static THREAD_RAPTOR_SCRATCHES: RefCell<[RaptorScratch; 4]> = RefCell::new([
        RaptorScratch::new(),
        RaptorScratch::new(),
        RaptorScratch::new(),
        RaptorScratch::new(),
    ]);
}

const FAST_PERIOD_REP_SECS: [u32; NUM_ROUTING_PERIODS] = [
    3 * 3600,
    8 * 3600,
    12 * 3600 + 1800,
    17 * 3600 + 1800,
    20 * 3600,
    22 * 3600 + 1800,
];

const FAST_PERIOD_DURATION_H: [f32; NUM_ROUTING_PERIODS] = [6.0, 4.0, 5.0, 4.0, 3.0, 2.0];

/// Empirical period road congestion multipliers used when no prior Meso period times are supplied.
const PERIOD_ROAD_CONG_MULT: [f32; NUM_ROUTING_PERIODS] = [1.0, 1.38, 1.12, 1.44, 1.10, 1.02];

/// Peak-hour concentration factor inside 4-hour AM/PM routing periods so crowding reflects peak-hour surges.
const PERIOD_PEAK_CONCENTRATION: [f32; NUM_ROUTING_PERIODS] = [1.0, 1.35, 1.05, 1.40, 1.10, 1.0];

struct CarNodeItem {
    node: NodeId,
    xy: [f32; 2],
}
impl RTreeObject for CarNodeItem {
    type Envelope = AABB<[f32; 2]>;
    fn envelope(&self) -> Self::Envelope {
        AABB::from_point(self.xy)
    }
}
impl PointDistance for CarNodeItem {
    fn distance_2(&self, point: &[f32; 2]) -> f32 {
        let dx = self.xy[0] - point[0];
        let dy = self.xy[1] - point[1];
        dx * dx + dy * dy
    }
}

#[derive(Clone, Copy)]
struct DijkItem {
    cost: f32,
    node: usize,
}
impl PartialEq for DijkItem {
    fn eq(&self, other: &Self) -> bool {
        self.cost.to_bits() == other.cost.to_bits() && self.node == other.node
    }
}
impl Eq for DijkItem {}
impl Ord for DijkItem {
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .cost
            .total_cmp(&self.cost)
            .then_with(|| other.node.cmp(&self.node))
    }
}
impl PartialOrd for DijkItem {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Debug, Clone)]
struct OdEntry {
    dest_zone: u16,
    represented_trips: f32,
    /// Exact trip breakdown across the 4 demographic availability classes matching Meso:
    /// `[0]=(has_car,has_bike), [1]=(has_car,!has_bike), [2]=(!has_car,has_bike), [3]=(!has_car,!has_bike)`.
    seg_trips: [f32; 4],
    /// Baseline car travel time in this period (measured Meso OR static BPR estimate).
    car_period_s: Option<f32>,
    /// Strict free-flow car travel time lower bound (BPR congestion relief NEVER undercuts free flow!).
    car_free_flow_s: Option<f32>,
    car_dist_m: f32,
    /// Shared immutable directed road edges on the baseline car route (zero-copy across periods!).
    car_edges: Arc<[EdgeId]>,
    walk_time_s: Option<f32>,
    bike_time_s: Option<f32>,
    /// Density-scaled destination parking/access overhead in seconds (shared identically with Meso!).
    parking_overhead_s: f32,
    /// Pre-classified per-trip cordon toll in generalized minutes (computed from exact road nodes,
    /// matching Meso even for intra-zone or near-boundary trips!).
    cordon_toll_min: f32,
}

#[derive(Debug, Clone)]
struct ZonePeriodBucket {
    origin_zone: u16,
    period: usize,
    entries: Vec<OdEntry>,
}

/// Fast-evaluator KPI summary returned in milliseconds for every candidate transit network.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FastEvalMetrics {
    pub total_trips: f64,
    pub transit_riders: u32,
    /// Served linked transit journeys (excludes denied boardings so farebox is never inflated).
    pub served_transit_riders: u32,
    pub daily_boardings: u32,
    pub car_share_pct: f32,
    pub walk_share_pct: f32,
    #[serde(default)]
    pub bike_share_pct: f32,
    pub transit_share_pct: f32,
    pub avg_travel_time_min: f32,
    pub p90_travel_time_min: f32,
    pub avg_transit_transfers: f32,
    pub peak_crowding_ratio: f32,
    pub denied_boardings: u32,
    pub car_vkt_km: f64,
    /// Signed VKT reduction vs baseline (`baseline_car_vkt_km - car_vkt_km`; negative if car VKT grew).
    pub car_vkt_saved_km: f64,
    pub eval_ms: f64,
    pub line_ridership: Vec<LineRidershipSummary>,
}

/// Reusable precomputed zone-to-zone OD & baseline road travel-time context for rapid
/// (~2–15ms) multi-modal candidate evaluation inside `transit-opt`.
pub struct FastEvalContext {
    pub sim_config: SimConfig,
    pub baseline_period_tt: Vec<Vec<f32>>,
    pub baseline_car_vkt_km: f64,
    pub baseline_avg_time_min: f32,
    pub surrogate_baseline_car_vkt_km: f64,
    pub surrogate_baseline_avg_time_min: f32,
    baseline_period_car_vkt_km: [f64; NUM_ROUTING_PERIODS],
    surrogate_baseline_period_car_vkt_km: [f64; NUM_ROUTING_PERIODS],
    pub total_trips: f64,
    pub num_zones: usize,
    zone_centers: Vec<MetersXY>,
    zone_sigma_m: Vec<f32>,
    /// Generalized time penalty (minutes) added to transit trips to reflect fare elasticity.
    pub transit_fare_equiv_min: f32,
    surrogate_bucket_indices: Vec<usize>,
    surrogate_trip_scale: f32,
    buckets: Vec<ZonePeriodBucket>,
}

/// Evaluates the exact 4-segment demographic mixture `(n_car, n_walk, n_tr_by_seg, n_bike)`
/// matching Meso's per-agent `(has_car, has_bike)` populations and vehicle-gated transit access!
#[inline]
fn eval_4seg_probs(
    seg_trips: &[f32; 4],
    car_own_min: Option<f32>,
    car_unavail_pen_min: f32,
    walk_min: Option<f32>,
    transit_by_seg: [Option<f32>; 4],
    bike_min: Option<f32>,
    theta: f32,
) -> (f64, f64, [f64; 4], f64) {
    let mut n_car = 0.0f64;
    let mut n_walk = 0.0f64;
    let mut n_tr = [0.0f64; 4];
    let mut n_bike = 0.0f64;
    let car_no_own = car_own_min.map(|c| c + car_unavail_pen_min);

    if seg_trips[0] > 0.0 {
        let w = seg_trips[0] as f64;
        let (pc, pw, pt, pb) =
            mnl_probs_4mode(car_own_min, walk_min, transit_by_seg[0], bike_min, theta);
        n_car += w * pc as f64;
        n_walk += w * pw as f64;
        n_tr[0] = w * pt as f64;
        n_bike += w * pb as f64;
    }
    if seg_trips[1] > 0.0 {
        let w = seg_trips[1] as f64;
        let (pc, pw, pt, _) = mnl_probs_4mode(car_own_min, walk_min, transit_by_seg[1], None, theta);
        n_car += w * pc as f64;
        n_walk += w * pw as f64;
        n_tr[1] = w * pt as f64;
    }
    if seg_trips[2] > 0.0 {
        let w = seg_trips[2] as f64;
        let (pc, pw, pt, pb) =
            mnl_probs_4mode(car_no_own, walk_min, transit_by_seg[2], bike_min, theta);
        n_car += w * pc as f64;
        n_walk += w * pw as f64;
        n_tr[2] = w * pt as f64;
        n_bike += w * pb as f64;
    }
    if seg_trips[3] > 0.0 {
        let w = seg_trips[3] as f64;
        let (pc, pw, pt, _) = mnl_probs_4mode(car_no_own, walk_min, transit_by_seg[3], None, theta);
        n_car += w * pc as f64;
        n_walk += w * pw as f64;
        n_tr[3] = w * pt as f64;
    }
    (n_car, n_walk, n_tr, n_bike)
}

/// Runs ONE bounded forward active-mode (WALK/BIKE) Dijkstra tree from `start` over `edge_weights`,
/// stopping early as soon as `cost > max_cost_s` or every required target node is settled!
fn single_source_active_tree(
    world: &CityWorld,
    edge_weights: &[f32],
    start: NodeId,
    targets: &[NodeId],
    max_cost_s: f32,
) -> Vec<f32> {
    let g = &world.graph;
    let n = g.num_nodes();
    let mut dist = vec![f32::INFINITY; n];
    let s = start.as_usize();
    if s >= n || targets.is_empty() || max_cost_s <= 0.0 {
        return dist;
    }
    let mut is_target = vec![false; n];
    let mut rem_targets = 0usize;
    for &t in targets {
        let ti = t.as_usize();
        if ti < n && !is_target[ti] {
            is_target[ti] = true;
            rem_targets += 1;
        }
    }
    if rem_targets == 0 {
        return dist;
    }
    dist[s] = 0.0;
    let mut heap = BinaryHeap::new();
    heap.push(DijkItem { cost: 0.0, node: s });
    while let Some(DijkItem { cost, node: u }) = heap.pop() {
        if cost > max_cost_s {
            break;
        }
        if cost > dist[u] {
            continue;
        }
        if is_target[u] {
            is_target[u] = false;
            rem_targets -= 1;
            if rem_targets == 0 {
                break;
            }
        }
        for e in g.outgoing_edge_range(NodeId::new(u as u32)) {
            if !g.edge_access[e].contains(AccessMask::WALK) {
                continue;
            }
            let cand = cost + edge_weights[e];
            if cand <= max_cost_s {
                let v = g.edge_targets[e].as_usize();
                if cand < dist[v] {
                    dist[v] = cand;
                    heap.push(DijkItem { cost: cand, node: v });
                }
            }
        }
    }
    dist
}

/// Runs ONE forward car Dijkstra tree from `start` over `edge_weights`, stopping early as soon
/// as every required target node in `targets` has been settled!
fn single_source_car_tree(
    world: &CityWorld,
    edge_weights: &[f32],
    start: NodeId,
    targets: &[NodeId],
) -> (Vec<f32>, Vec<EdgeId>) {
    let g = &world.graph;
    let n = g.num_nodes();
    let mut dist = vec![f32::INFINITY; n];
    let mut parent_e = vec![EdgeId::INVALID; n];
    let s = start.as_usize();
    if s >= n {
        return (dist, parent_e);
    }
    let mut is_target = vec![false; n];
    let mut rem_targets = 0usize;
    for &t in targets {
        let ti = t.as_usize();
        if ti < n && !is_target[ti] {
            is_target[ti] = true;
            rem_targets += 1;
        }
    }
    dist[s] = 0.0;
    let mut heap = BinaryHeap::new();
    heap.push(DijkItem { cost: 0.0, node: s });
    while let Some(DijkItem { cost, node: u }) = heap.pop() {
        if cost > dist[u] {
            continue;
        }
        if is_target[u] {
            is_target[u] = false;
            rem_targets -= 1;
            if rem_targets == 0 {
                break;
            }
        }
        for e in g.outgoing_edge_range(NodeId::new(u as u32)) {
            if !g.edge_access[e].contains(AccessMask::CAR) {
                continue;
            }
            let cand = cost + edge_weights[e];
            let v = g.edge_targets[e].as_usize();
            if cand < dist[v] {
                dist[v] = cand;
                parent_e[v] = EdgeId::new(e as u32);
                heap.push(DijkItem { cost: cand, node: v });
            }
        }
    }
    (dist, parent_e)
}

impl FastEvalContext {
    /// Builds the fast BPR + Batched RAPTOR evaluation context ONCE for a `(CityWorld, DemandModel)`.
    /// Uses an R-tree for O(Z log N) zone snapping and O(Z) Dijkstra trees instead of O(Z^2) routing!
    pub fn build(
        world: &CityWorld,
        demand: &DemandModel,
        sim_config: SimConfig,
        measured_period_tt: Option<&[Vec<f32>]>,
    ) -> Self {
        Self::build_with_options(world, demand, sim_config, measured_period_tt, 0.0, None)
            .expect("uncancellable fast context build cannot fail")
    }

    pub fn build_with_options(
        world: &CityWorld,
        demand: &DemandModel,
        sim_config: SimConfig,
        measured_period_tt: Option<&[Vec<f32>]>,
        fare_per_trip_usd: f64,
        cancel: Option<&AtomicBool>,
    ) -> Option<Self> {
        let is_cancelled = || {
            cancel
                .map(|c| c.load(AtomicOrdering::Relaxed))
                .unwrap_or(false)
        };
        if is_cancelled() {
            return None;
        }

        let g = &world.graph;
        let num_nodes = g.num_nodes();
        let num_edges = g.num_edges();
        let free_flow_s: Vec<f32> = (0..num_edges)
            .map(|e| g.free_flow_time_s(EdgeId::new(e as u32)).max(0.5))
            .collect();

        let has_measured_tt = measured_period_tt
            .map(|pts| pts.len() == NUM_ROUTING_PERIODS && pts.iter().all(|v| v.len() == num_edges))
            .unwrap_or(false);
        let mut baseline_period_tt: Vec<Vec<f32>> = if has_measured_tt {
            measured_period_tt.unwrap().to_vec()
        } else {
            (0..NUM_ROUTING_PERIODS)
                .map(|p| {
                    let m = PERIOD_ROAD_CONG_MULT[p];
                    free_flow_s.iter().map(|&t| t * m).collect()
                })
                .collect()
        };

        // Build R-trees of car-accessible & walk-accessible road nodes ONCE -> O(Z log N) zone snapping!
        let car_items: Vec<CarNodeItem> = (0..num_nodes)
            .filter(|&u| {
                g.outgoing_edge_range(NodeId::new(u as u32))
                    .any(|e| g.edge_access[e].contains(AccessMask::CAR))
            })
            .map(|u| CarNodeItem {
                node: NodeId::new(u as u32),
                xy: [g.node_xy[u].x, g.node_xy[u].y],
            })
            .collect();
        let car_tree = RTree::bulk_load(car_items);

        let walk_items: Vec<CarNodeItem> = (0..num_nodes)
            .filter(|&u| {
                g.outgoing_edge_range(NodeId::new(u as u32))
                    .any(|e| g.edge_access[e].contains(AccessMask::WALK))
            })
            .map(|u| CarNodeItem {
                node: NodeId::new(u as u32),
                xy: [g.node_xy[u].x, g.node_xy[u].y],
            })
            .collect();
        let walk_tree = RTree::bulk_load(walk_items);

        let max_z = demand
            .patterns
            .zones
            .iter()
            .map(|z| z.zone_idx as usize)
            .max()
            .unwrap_or(0);
        let mut zone_centers = vec![MetersXY::default(); max_z + 1];
        for z in &demand.patterns.zones {
            zone_centers[z.zone_idx as usize] = z.center_xy;
        }
        // Compute true activity-weighted zone centroids and intra-zone RMS spatial dispersion
        // directly from exact trip endpoint nodes so `FastEval` reflects real Meso walking distances
        // instead of optimistic zero-distance centroid stops!
        let mut z_sum_x = vec![0.0f64; max_z + 1];
        let mut z_sum_y = vec![0.0f64; max_z + 1];
        let mut z_sum_r2 = vec![0.0f64; max_z + 1];
        let mut z_cnt = vec![0.0f64; max_z + 1];
        for ti in 0..demand.trips.len() {
            let oz = demand.trips.origin_zone[ti] as usize;
            let dz = demand.trips.dest_zone[ti] as usize;
            let oxy = world.graph.node_xy[demand.trips.origin_node[ti].as_usize()];
            let dxy = world.graph.node_xy[demand.trips.dest_node[ti].as_usize()];
            if oz < z_cnt.len() {
                z_sum_x[oz] += oxy.x as f64;
                z_sum_y[oz] += oxy.y as f64;
                z_sum_r2[oz] += (oxy.x as f64) * (oxy.x as f64) + (oxy.y as f64) * (oxy.y as f64);
                z_cnt[oz] += 1.0;
            }
            if dz < z_cnt.len() {
                z_sum_x[dz] += dxy.x as f64;
                z_sum_y[dz] += dxy.y as f64;
                z_sum_r2[dz] += (dxy.x as f64) * (dxy.x as f64) + (dxy.y as f64) * (dxy.y as f64);
                z_cnt[dz] += 1.0;
            }
        }
        let mut zone_sigma_m = vec![0.0f32; max_z + 1];
        for z in 0..=max_z {
            if z_cnt[z] >= 2.0 {
                let mx = z_sum_x[z] / z_cnt[z];
                let my = z_sum_y[z] / z_cnt[z];
                zone_centers[z] = MetersXY::new(mx as f32, my as f32);
                let var = (z_sum_r2[z] / z_cnt[z] - (mx * mx + my * my)).max(0.0);
                zone_sigma_m[z] = (var.sqrt() as f32).clamp(0.0, 500.0);
            }
        }
        let zone_car_nodes: Vec<NodeId> = zone_centers
            .iter()
            .map(|&xy| {
                car_tree
                    .nearest_neighbor(&[xy.x, xy.y])
                    .map(|item| item.node)
                    .unwrap_or(NodeId::new(0))
            })
            .collect();
        let zone_walk_nodes: Vec<Option<NodeId>> = zone_centers
            .iter()
            .map(|&xy| {
                walk_tree.nearest_neighbor(&[xy.x, xy.y]).and_then(|item| {
                    let d = xy.distance_to(MetersXY::new(item.xy[0], item.xy[1]));
                    (d <= 450.0).then_some(item.node)
                })
            })
            .collect();

        // Use the same destination node & per-agent `(has_car, has_bike)` availability as Meso!
        let parking_grid = ParkingDensityGrid::build(world);
        let mut parking_by_node = vec![None; num_nodes];
        let max_aid = demand
            .trips
            .agent_id
            .iter()
            .map(|a| a.as_usize())
            .max()
            .unwrap_or(0);
        let mut primary_trip_of_agent = vec![u32::MAX; max_aid + 1];
        for (ti, &aid) in demand.trips.agent_id.iter().enumerate() {
            let slot = &mut primary_trip_of_agent[aid.as_usize()];
            if *slot == u32::MAX {
                *slot = ti as u32;
            }
        }
        let mut agent_seg = vec![0u8; max_aid + 1];
        for aid in 0..=max_aid {
            let ti0 = primary_trip_of_agent[aid];
            if ti0 == u32::MAX {
                continue;
            }
            let kind0 = demand.trips.kind[ti0 as usize];
            let (has_car, has_bike) =
                if kind0 == TripKind::ExternalInbound || kind0 == TripKind::ExternalOutbound {
                    (true, false)
                } else {
                    let home_xy = world.graph.node_xy[demand.trips.origin_node[ti0 as usize].as_usize()];
                    let p_car = parking_grid.car_availability(home_xy);
                    let u_car =
                        SplitMix64::derived(sim_config.seed, aid as u64, 0xCA40_0001).next_f32();
                    let u_bike =
                        SplitMix64::derived(sim_config.seed, aid as u64, 0xB1CE_0001).next_f32();
                    (u_car < p_car, u_bike < 0.42)
                };
            agent_seg[aid] = match (has_car, has_bike) {
                (true, true) => 0,
                (true, false) => 1,
                (false, true) => 2,
                (false, false) => 3,
            };
        }

        let scale = demand.trips.agent_scale.max(1) as f32;
        let mut od_counts: BTreeMap<(u16, u16, usize, bool), ([f32; 4], f64)> = BTreeMap::new();
        let mut origin_dests: BTreeMap<u16, Vec<u16>> = BTreeMap::new();
        let mut total_trips = 0.0f64;
        let toll_min_if_crossed = if sim_config.cordon_toll_usd > 0.0
            && sim_config.cordon_radius_m > 10.0
            && sim_config.cordon_center.is_some()
        {
            (sim_config.cordon_toll_usd / sim_config.value_of_time_usd_per_hr.max(5.0)) * 60.0
        } else {
            0.0
        };
        for ti in 0..demand.trips.len() {
            let oz = demand.trips.origin_zone[ti];
            let dz = demand.trips.dest_zone[ti];
            let p = routing_period(demand.trips.departure_s[ti]);
            let dest = demand.trips.dest_node[ti].as_usize();
            let d_xy = world.graph.node_xy[dest];
            let tolled = if toll_min_if_crossed > 0.0 {
                let o_xy = world.graph.node_xy[demand.trips.origin_node[ti].as_usize()];
                car_cordon_toll_min(o_xy, d_xy, &sim_config) > 0.0
            } else {
                false
            };
            let trip_park_s = *parking_by_node[dest].get_or_insert_with(|| {
                parking_grid.overhead_s(d_xy, sim_config.car_parking_overhead_s)
            });
            let seg = agent_seg[demand.trips.agent_id[ti].as_usize()] as usize;
            let entry = od_counts.entry((oz, dz, p, tolled)).or_insert(([0.0; 4], 0.0));
            entry.0[seg] += scale;
            entry.1 += (trip_park_s as f64) * (scale as f64);
            origin_dests.entry(oz).or_default().push(dz);
            total_trips += scale as f64;
        }
        for v in origin_dests.values_mut() {
            v.sort_unstable();
            v.dedup();
        }

        if is_cancelled() {
            return None;
        }

        // Precompute exact street-network Walk & Bike edge times matching Meso (including stairs/hills)!
        let walk_speed = sim_config.walk_speed_mps.max(0.5);
        let bike_speed = sim_config.bike_speed_mps.max(1.5);
        let max_walk_time_s = (sim_config.max_walk_dist_m / walk_speed) * 1.4;
        let max_bike_time_s = (sim_config.max_bike_dist_m / bike_speed) * 1.45;
        let walk_edge_s: Vec<f32> = (0..num_edges)
            .map(|e| walk_edge_time_s(g, e, walk_speed))
            .collect();
        let bike_edge_s: Vec<f32> = (0..num_edges)
            .map(|e| bike_edge_time_s(g, e, bike_speed))
            .collect();

        // Run ONE Car Dijkstra tree + bounded Walk/Bike active trees per active origin zone in parallel -> O(Z)!
        let active_origins: Vec<(u16, Vec<u16>)> = origin_dests.into_iter().collect();
        let routed_by_origin: Vec<(
            Vec<((u16, u16), Option<(Vec<EdgeId>, f32)>)>,
            Vec<((u16, u16), (Option<f32>, Option<f32>))>,
        )> = active_origins
            .par_iter()
            .map(|(oz, dests)| {
                if is_cancelled() {
                    return (Vec::new(), Vec::new());
                }
                let on = zone_car_nodes[*oz as usize];
                let target_nodes: Vec<NodeId> = dests
                    .iter()
                    .map(|&dz| zone_car_nodes[dz as usize])
                    .collect();
                let (dist, parent_e) = single_source_car_tree(world, &free_flow_s, on, &target_nodes);
                let mut pairs = Vec::with_capacity(dests.len());
                for &dz in dests {
                    let dn = zone_car_nodes[dz as usize];
                    if on == dn {
                        pairs.push(((*oz, dz), Some((Vec::new(), 350.0))));
                        continue;
                    }
                    if !dist[dn.as_usize()].is_finite() {
                        pairs.push(((*oz, dz), None));
                        continue;
                    }
                    let mut edges = Vec::new();
                    let mut cur = dn.as_usize();
                    let mut total_d = 0.0f32;
                    let mut guard = 0usize;
                    while cur != on.as_usize() && guard <= num_nodes {
                        guard += 1;
                        let pe = parent_e[cur];
                        if !pe.is_valid() {
                            edges.clear();
                            break;
                        }
                        edges.push(pe);
                        total_d += g.edge_length_m[pe.as_usize()];
                        cur = g.edge_sources[pe.as_usize()].as_usize();
                    }
                    edges.reverse();
                    pairs.push(((*oz, dz), Some((edges, total_d.max(100.0)))));
                }

                // Exact bounded active-mode (Walk + Bike) network connectivity & travel time!
                let mut active_pairs = Vec::with_capacity(dests.len());
                let o_xy = zone_centers[*oz as usize];
                if let Some(won) = zone_walk_nodes[*oz as usize] {
                    let mut walk_targets = Vec::new();
                    let mut bike_targets = Vec::new();
                    for &dz in dests {
                        if dz == *oz {
                            continue;
                        }
                        let Some(wdn) = zone_walk_nodes[dz as usize] else {
                            continue;
                        };
                        let straight = o_xy.distance_to(zone_centers[dz as usize]);
                        if straight <= sim_config.max_walk_dist_m {
                            walk_targets.push(wdn);
                        }
                        if straight <= sim_config.max_bike_dist_m {
                            bike_targets.push(wdn);
                        }
                    }
                    let w_dist = if !walk_targets.is_empty() {
                        Some(single_source_active_tree(
                            world,
                            &walk_edge_s,
                            won,
                            &walk_targets,
                            max_walk_time_s,
                        ))
                    } else {
                        None
                    };
                    let b_dist = if !bike_targets.is_empty() {
                        Some(single_source_active_tree(
                            world,
                            &bike_edge_s,
                            won,
                            &bike_targets,
                            max_bike_time_s,
                        ))
                    } else {
                        None
                    };
                    for &dz in dests {
                        if dz == *oz {
                            let ws = (sim_config.max_walk_dist_m > 0.0)
                                .then(|| 350.0 / walk_speed + 30.0);
                            let bs = (sim_config.max_bike_dist_m > 0.0).then(|| 350.0 / bike_speed);
                            active_pairs.push(((*oz, dz), (ws, bs)));
                            continue;
                        }
                        let Some(wdn) = zone_walk_nodes[dz as usize] else {
                            active_pairs.push(((*oz, dz), (None, None)));
                            continue;
                        };
                        let straight = o_xy.distance_to(zone_centers[dz as usize]);
                        let ws = if straight <= sim_config.max_walk_dist_m {
                            w_dist
                                .as_ref()
                                .map(|d| d[wdn.as_usize()])
                                .filter(|&t| t.is_finite() && t <= max_walk_time_s)
                        } else {
                            None
                        };
                        let bs = if straight <= sim_config.max_bike_dist_m {
                            b_dist
                                .as_ref()
                                .map(|d| d[wdn.as_usize()])
                                .filter(|&t| t.is_finite() && t <= max_bike_time_s)
                        } else {
                            None
                        };
                        active_pairs.push(((*oz, dz), (ws, bs)));
                    }
                }
                (pairs, active_pairs)
            })
            .collect();

        if is_cancelled() {
            return None;
        }

        let mut pair_paths: BTreeMap<(u16, u16), Option<(Vec<EdgeId>, f32)>> = BTreeMap::new();
        let mut pair_active: BTreeMap<(u16, u16), (Option<f32>, Option<f32>)> = BTreeMap::new();
        for (chunk, a_chunk) in routed_by_origin {
            for (k, v) in chunk {
                pair_paths.insert(k, v);
            }
            for (k, v) in a_chunk {
                pair_active.insert(k, v);
            }
        }

        let empty_car_edges: Arc<[EdgeId]> = Arc::from([]);
        let pair_paths_arc: BTreeMap<(u16, u16), (Arc<[EdgeId]>, f32, f32)> = pair_paths
            .into_iter()
            .filter_map(|(k, v)| {
                v.map(|(edges, dist_m)| {
                    let ff_s = if edges.is_empty() {
                        65.0
                    } else {
                        edges
                            .iter()
                            .map(|e| free_flow_s[e.as_usize()])
                            .sum::<f32>()
                            .max(30.0)
                    };
                    (k, (Arc::<[EdgeId]>::from(edges), dist_m, ff_s))
                })
            })
            .collect();

        // When no measured 24h Meso road times were supplied, compute an analytical static BPR
        // congestion estimate directly from baseline car OD volumes vs physical street capacities
        // (< 15ms!) so dense cities immediately reflect peak bottleneck speeds instead of flat free-flow!
        if !has_measured_tt && num_edges > 0 {
            let car_unavail_pen = sim_config.car_unavailable_penalty_s.max(0.0) / 60.0;
            let occ = crate::meso::road_queues::DEFAULT_CAR_OCCUPANCY;
            let mut period_edge_vol = vec![vec![0.0f32; num_edges]; NUM_ROUTING_PERIODS];
            for (&(oz, dz, p, tolled), &(segs, park_sum_s)) in &od_counts {
                let reps: f32 = segs.iter().sum();
                if reps <= 0.0 {
                    continue;
                }
                let Some((edges, _, ff_s)) = pair_paths_arc.get(&(oz, dz)) else {
                    continue;
                };
                if edges.is_empty() {
                    continue;
                }
                let (walk_s, bike_s) = pair_active.get(&(oz, dz)).copied().unwrap_or((None, None));
                let walk_min = walk_s.map(|ws| walk_generalized_cost_min(ws, &sim_config));
                let bike_min = bike_s.map(|bs| bike_generalized_cost_min(bs, &sim_config));
                let park_s = (park_sum_s / (reps as f64)) as f32;
                let car_min = Some(
                    car_generalized_cost_with_parking_min(
                        ff_s * PERIOD_ROAD_CONG_MULT[p],
                        park_s,
                        &sim_config,
                    ) + if tolled { toll_min_if_crossed } else { 0.0 },
                );
                let (n_car, _, _, _) = eval_4seg_probs(
                    &segs,
                    car_min,
                    car_unavail_pen,
                    walk_min,
                    [None; 4],
                    bike_min,
                    sim_config.mnl_theta_per_min,
                );
                // Convert person-trips to vehicles and damp by 0.60 to reflect Wardrop multi-route spreading
                let veh = (n_car as f32) / occ * 0.60;
                if veh > 0.0 {
                    let pv = &mut period_edge_vol[p];
                    for &eid in edges.iter() {
                        let ei = eid.as_usize();
                        if ei < num_edges {
                            pv[ei] += veh;
                        }
                    }
                }
            }
            for p in 0..NUM_ROUTING_PERIODS {
                let dur_h = FAST_PERIOD_DURATION_H[p];
                let pk = PERIOD_PEAK_CONCENTRATION[p];
                let hm = PERIOD_ROAD_CONG_MULT[p];
                for e in 0..num_edges {
                    let ff = free_flow_s[e];
                    let cap_vph = g.edge_outflow_capacity_vps(EdgeId::new(e as u32)) * 3600.0;
                    // Apply the exact same blend to ALL positive-capacity car edges (including vol == 0)
                    // so travel time is strictly monotonically non-decreasing in volume!
                    if cap_vph > 1.0 && g.edge_access[e].contains(AccessMask::CAR) {
                        let vph = (period_edge_vol[p][e] / dur_h) * pk;
                        let bpr_t = bpr_travel_time_s(ff, vph, cap_vph).clamp(ff, ff * 5.0);
                        baseline_period_tt[p][e] =
                            (0.30 * (ff * hm) + 0.70 * bpr_t).clamp(ff, ff * 5.0);
                    }
                }
            }
        }

        // Build `(oz, period)` buckets using period-specific road times (measured Meso OR static BPR!)
        let mut grouped: BTreeMap<(u16, usize), Vec<OdEntry>> = BTreeMap::new();
        for ((oz, dz, p, tolled), (seg_trips, park_sum_s)) in od_counts {
            let reps: f32 = seg_trips.iter().sum();
            let o_xy = zone_centers[oz as usize];
            let d_xy = zone_centers[dz as usize];
            let straight = o_xy.distance_to(d_xy);
            let (walk_time_s, bike_time_s) =
                pair_active.get(&(oz, dz)).copied().unwrap_or((None, None));

            let (car_period_s, car_free_flow_s, car_dist_m, car_edges) =
                match pair_paths_arc.get(&(oz, dz)) {
                    Some((edges, dist_m, ff_s)) => {
                        let t_s = if edges.is_empty() {
                            65.0
                        } else {
                            edges
                                .iter()
                                .map(|e| baseline_period_tt[p][e.as_usize()])
                                .sum::<f32>()
                                .max(*ff_s)
                        };
                        (Some(t_s), Some(*ff_s), *dist_m, Arc::clone(edges))
                    }
                    None => (None, None, straight * 1.25, Arc::clone(&empty_car_edges)),
                };

            let parking_overhead_s = if reps > 0.0 {
                (park_sum_s / (reps as f64)) as f32
            } else {
                parking_grid.overhead_s(d_xy, sim_config.car_parking_overhead_s)
            };
            grouped.entry((oz, p)).or_default().push(OdEntry {
                dest_zone: dz,
                represented_trips: reps,
                seg_trips,
                car_period_s,
                car_free_flow_s,
                car_dist_m,
                car_edges,
                walk_time_s,
                bike_time_s,
                parking_overhead_s,
                cordon_toll_min: if tolled { toll_min_if_crossed } else { 0.0 },
            });
        }

        let buckets: Vec<ZonePeriodBucket> = grouped
            .into_iter()
            .map(|((oz, p), entries)| ZonePeriodBucket {
                origin_zone: oz,
                period: p,
                entries,
            })
            .collect();

        // Precompute balanced 3-period surrogate bucket subset (AM Peak + Midday + PM Peak)
        // so both inbound and return peak directions and crowding surges are represented!
        let mut surrogate_bucket_indices: Vec<usize> = Vec::new();
        let mut surr_trips = 0.0f64;
        for (bi, b) in buckets.iter().enumerate() {
            if matches!(b.period, 1..=3) {
                surrogate_bucket_indices.push(bi);
                for e in &b.entries {
                    surr_trips += e.represented_trips as f64;
                }
            }
        }
        let (surrogate_bucket_indices, surrogate_trip_scale) =
            if !surrogate_bucket_indices.is_empty() && surr_trips >= total_trips * 0.25 {
                (
                    surrogate_bucket_indices,
                    (total_trips / surr_trips.max(1.0)) as f32,
                )
            } else {
                ((0..buckets.len()).collect(), 1.0f32)
            };

        // Sync fare into `SimConfig` so FastEval & Meso execute the EXACT SAME `transit_generalized_cost_min`!
        let mut sim_config = sim_config;
        sim_config.transit_fare_usd = fare_per_trip_usd.max(0.0) as f32;
        let vot = sim_config.value_of_time_usd_per_hr.max(5.0);
        let transit_fare_equiv_min = (sim_config.transit_fare_usd / vot) * 60.0;

        let mut ctx = Self {
            sim_config,
            baseline_period_tt,
            baseline_car_vkt_km: 0.0,
            baseline_avg_time_min: 0.0,
            surrogate_baseline_car_vkt_km: 0.0,
            surrogate_baseline_avg_time_min: 0.0,
            baseline_period_car_vkt_km: [0.0; NUM_ROUTING_PERIODS],
            surrogate_baseline_period_car_vkt_km: [0.0; NUM_ROUTING_PERIODS],
            total_trips,
            num_zones: zone_centers.len(),
            zone_centers,
            zone_sigma_m,
            transit_fare_equiv_min,
            surrogate_bucket_indices,
            surrogate_trip_scale,
            buckets,
        };
        let empty = TransitNetwork::default();
        let (base, _, base_pvkt) = ctx.evaluate_internal(world, &empty, false, false);
        ctx.baseline_car_vkt_km = base.car_vkt_km;
        ctx.baseline_avg_time_min = base.avg_travel_time_min;
        ctx.baseline_period_car_vkt_km = base_pvkt;
        let (base_surr, _, surr_pvkt) = ctx.evaluate_internal(world, &empty, true, false);
        ctx.surrogate_baseline_car_vkt_km = base_surr.car_vkt_km;
        ctx.surrogate_baseline_avg_time_min = base_surr.avg_travel_time_min;
        ctx.surrogate_baseline_period_car_vkt_km = surr_pvkt;
        Some(ctx)
    }

    /// Projects baseline OD demand onto directed road edges in `< 2 ms` (zero extra routing!),
    /// providing a street-level passenger desire flow map for arterial corridor & hub discovery.
    pub fn baseline_car_edge_flows(&self, num_edges: usize) -> Vec<f32> {
        let mut flow = vec![0.0f32; num_edges];
        for b in &self.buckets {
            for e in &b.entries {
                if e.car_edges.is_empty() || e.represented_trips <= 0.0 {
                    continue;
                }
                for &eid in e.car_edges.iter() {
                    let ei = eid.as_usize();
                    if ei < num_edges {
                        flow[ei] += e.represented_trips;
                    }
                }
            }
        }
        flow
    }

    /// Evaluates any candidate `TransitNetwork` in ~5–25 ms using exact 2-pass Batched RAPTOR
    /// (skipping Pass-2 RAPTOR automatically when `peak_crowding <= 0.75` for 0% error loss!),
    /// full-strength crowding & denied-boarding feedback, link-level dedicated-lane car capacity impact,
    /// density-scaled CBD parking, empirical mode comfort weights, and exact f64 weighted P90!
    pub fn evaluate(&self, world: &CityWorld, transit: &TransitNetwork) -> FastEvalMetrics {
        self.evaluate_internal(world, transit, false, false).0
    }

    /// Fast 3-period (AM Peak + Midday + PM Peak) surrogate evaluation for high-throughput batch-parallel ALNS!
    /// Uses identical generalized cost & crowding physics and a matched surrogate baseline VKT;
    /// final Pareto candidates are ALWAYS re-verified with full 6-period `evaluate()`.
    pub fn evaluate_surrogate(
        &self,
        world: &CityWorld,
        transit: &TransitNetwork,
    ) -> FastEvalMetrics {
        self.evaluate_internal(world, transit, true, false).0
    }

    /// Evaluates `transit` and also returns per-H3-zone unmet car demand (car trip-km still on roads),
    /// enabling demand-guided ALNS operators to target the exact corridors stuck in cars!
    pub fn evaluate_with_unmet(
        &self,
        world: &CityWorld,
        transit: &TransitNetwork,
    ) -> (FastEvalMetrics, Vec<f32>) {
        let (m, unmet, _) = self.evaluate_internal(world, transit, true, true);
        (m, unmet)
    }

    /// Builds the shared per-edge, per-period dedicated-lane Wardrop/BPR car penalty table used
    /// identically by FastEval cars, RAPTOR mixed-traffic buses, AND optimizer fleet/depot sizing!
    /// Returns `None` if `transit` has no dedicated lanes on multi-lane (`lanes >= 2`) streets.
    pub fn compute_dedicated_lane_overlay(
        &self,
        world: &CityWorld,
        transit: &TransitNetwork,
    ) -> Option<Vec<[f32; NUM_ROUTING_PERIODS]>> {
        if transit.lines.is_empty() {
            return None;
        }
        let g = &world.graph;
        let num_edges = g.num_edges();
        let mut ded_mask = vec![false; num_edges];
        let mut has_dedicated_lanes = false;
        for line in &transit.lines {
            if line.dedicated_lane {
                for &e in line.forward_edges.iter().chain(line.reverse_edges.iter()) {
                    let ei = e.as_usize();
                    if ei < num_edges && g.edge_lanes[ei] >= 2 {
                        ded_mask[ei] = true;
                        has_dedicated_lanes = true;
                    }
                }
            }
        }
        if !has_dedicated_lanes {
            return None;
        }
        let period_ded_scale: [f32; NUM_ROUTING_PERIODS] =
            std::array::from_fn(|p| (PERIOD_ROAD_CONG_MULT[p] - 1.0).max(0.15));
        let mut overlay = vec![[0.0f32; NUM_ROUTING_PERIODS]; num_edges];
        for ei in 0..num_edges {
            if ded_mask[ei] {
                let lanes = g.edge_lanes[ei].max(2) as f32;
                let ratio = lanes / (lanes - 1.0).max(1.0);
                // Wardrop route diversion absorbs ~55% of excess link load
                let ratio_eff = 1.0 + 0.45 * (ratio - 1.0);
                let bpr_mult = (ratio_eff.powi(4) - 1.0).min(3.5);
                let ff = g.free_flow_time_s(EdgeId::new(ei as u32)).max(0.5);
                for p in 0..NUM_ROUTING_PERIODS {
                    let base_delay = (self.baseline_period_tt[p][ei] - ff).max(0.0);
                    overlay[ei][p] = base_delay * bpr_mult
                        + ff * 0.14 * (ratio - 1.0) * period_ded_scale[p];
                }
            }
        }
        Some(overlay)
    }

    /// Returns period road travel times incorporating `transit`'s dedicated-lane overlay
    /// (zero-clone borrow of `baseline_period_tt` when `transit` has no dedicated lanes!).
    pub fn period_tt_for_network<'a>(
        &'a self,
        world: &CityWorld,
        transit: &TransitNetwork,
    ) -> std::borrow::Cow<'a, [Vec<f32>]> {
        let Some(overlay) = self.compute_dedicated_lane_overlay(world, transit) else {
            return std::borrow::Cow::Borrowed(&self.baseline_period_tt);
        };
        let mut tt = self.baseline_period_tt.clone();
        for (p, p_tt) in tt.iter_mut().enumerate() {
            for (ei, val) in p_tt.iter_mut().enumerate() {
                *val += overlay[ei][p];
            }
        }
        std::borrow::Cow::Owned(tt)
    }

    fn evaluate_internal(
        &self,
        world: &CityWorld,
        transit: &TransitNetwork,
        surrogate_only: bool,
        collect_unmet: bool,
    ) -> (FastEvalMetrics, Vec<f32>, [f64; NUM_ROUTING_PERIODS]) {
        let t0 = std::time::Instant::now();
        let g = &world.graph;
        let num_edges = g.num_edges();
        let has_transit = !transit.lines.is_empty();

        // Build ONE shared per-edge, per-period dedicated-lane Wardrop/BPR car penalty table used
        // identically by BOTH car OD times AND mixed-traffic buses inside RAPTOR!
        let edge_ded_penalty_by_period = self.compute_dedicated_lane_overlay(world, transit);

        let mut rnet_opt = if has_transit {
            Some(RaptorNetwork::build_with_overlay(
                world,
                transit,
                &self.baseline_period_tt,
                edge_ded_penalty_by_period.as_deref(),
            ))
        } else {
            None
        };

        // Precompute lossless zone access & egress stop lists ONCE per candidate per active
        // vehicle-eligibility mask (`0=walk`, `1=bike`, `2=pnr`, `3=bike+pnr`). When both Bike+Ride
        // and P&R are disabled (default), only mask 0 is computed (zero overhead!).
        let bike_on = rnet_opt.as_ref().is_some_and(|r| r.bike_access_enabled);
        let pnr_on = rnet_opt.as_ref().is_some_and(|r| r.park_and_ride_enabled);
        let seg_to_mask: [usize; 4] = [
            (bike_on as usize) | ((pnr_on as usize) << 1), // seg 0: car + bike
            (pnr_on as usize) << 1,                        // seg 1: car only
            bike_on as usize,                              // seg 2: bike only
            0,                                             // seg 3: walk only
        ];
        let mut active_masks: Vec<usize> = Vec::with_capacity(4);
        for &m in &seg_to_mask {
            if !active_masks.contains(&m) {
                active_masks.push(m);
            }
        }
        let mut zone_access_by_mask: [Vec<Vec<(usize, f32, f32)>>; 4] = Default::default();
        let mut zone_egress: Vec<Vec<(usize, f32, f32)>> = Vec::new();
        if let Some(rn) = rnet_opt.as_ref() {
            for (mi, &mask) in active_masks.iter().enumerate() {
                let (acc, egr) = rn.precompute_zone_access_egress_with_options(
                    &self.zone_centers,
                    &self.zone_sigma_m,
                    RaptorObjective::Generalized,
                    (mask & 1) != 0,
                    (mask & 2) != 0,
                );
                zone_access_by_mask[mask] = acc;
                if mi == 0 {
                    zone_egress = egr;
                }
            }
        }

        let line_id_to_idx: BTreeMap<u16, usize> = transit
            .lines
            .iter()
            .enumerate()
            .map(|(i, l)| (l.id.0, i))
            .collect();

        let active_indices: Vec<usize> = if surrogate_only {
            self.surrogate_bucket_indices.clone()
        } else {
            (0..self.buckets.len()).collect()
        };
        let daily_scale: f64 = if surrogate_only {
            self.surrogate_trip_scale as f64
        } else {
            1.0
        };

        // Precompute per-active-bucket dedicated-lane car penalties ONCE from the exact same
        // per-period overlay supplied to RAPTOR!
        let bucket_ded_penalties: Vec<Vec<f32>> = if let Some(ref ded_ref) = edge_ded_penalty_by_period {
            active_indices
                .par_iter()
                .map(|&bi| {
                    let b = &self.buckets[bi];
                    let p = b.period;
                    b.entries
                        .iter()
                        .map(|e| {
                            if e.car_period_s.is_none() || e.car_edges.is_empty() {
                                return 0.0;
                            }
                            let mut extra = 0.0f32;
                            for &eid in e.car_edges.iter() {
                                let ei = eid.as_usize();
                                if ei < num_edges {
                                    extra += ded_ref[ei][p];
                                }
                            }
                            extra
                        })
                        .collect()
                })
                .collect()
        } else {
            Vec::new()
        };

        let passes = if has_transit { 2usize } else { 1usize };
        let mut period_car_relief = [1.0f32; NUM_ROUTING_PERIODS];
        let mut final_metrics = FastEvalMetrics::default();
        let mut final_period_car_vkt_km = [0.0f64; NUM_ROUTING_PERIODS];
        let mut unmet_car_by_zone: Vec<f32> = if collect_unmet {
            vec![0.0f32; self.num_zones]
        } else {
            Vec::new()
        };

        // Cached Pass-0 stack `CompactJourney`s per access mask so Pass 1 skips redundant RAPTOR queries whenever `peak_crowding <= 0.75`!
        let mut cached_pass0_journeys: Vec<Vec<[Option<CompactJourney>; 4]>> = Vec::new();
        let mut needs_raptor_pass2 = true;
        let car_unavail_pen_min = self.sim_config.car_unavailable_penalty_s.max(0.0) / 60.0;

        for pass in 0..passes {
            let is_last_pass = pass + 1 == passes;
            let rnet_ref = rnet_opt.as_ref();
            let zone_acc_ref = &zone_access_by_mask;
            let zone_egr_ref = &zone_egress;
            let active_masks_ref = &active_masks;
            let ded_buckets_ref = &bucket_ded_penalties;
            let reuse_cached = pass == 1 && !needs_raptor_pass2 && !cached_pass0_journeys.is_empty();
            let cache_ref = &cached_pass0_journeys;
            let save_cache = pass == 0 && passes > 1;

            let bucket_outputs: Vec<_> = active_indices
                .par_iter()
                .enumerate()
                .map(|(slot, &bi)| {
                    let b = &self.buckets[bi];
                    let p_relief = period_car_relief[b.period];
                    let bpr_delay_scale = (p_relief.powi(4)).clamp(0.15, 2.2);
                    let ded_slice = ded_buckets_ref.get(slot).map(|v| v.as_slice());

                    let mut b_car = 0.0f64;
                    let mut b_walk = 0.0f64;
                    let mut b_bike = 0.0f64;
                    let mut b_tr = 0.0f64;
                    let mut b_vkt_m = 0.0f64;
                    let mut b_time_sum_s = 0.0f64;
                    let mut b_xfers_sum = 0.0f64;
                    let mut time_samples: Vec<(f32, f64)> = Vec::new();
                    let mut leg_flows: Vec<(u32, u16, u16, usize, f32)> = Vec::new();
                    let mut unmet_pairs: Vec<(u16, u16, f32)> = Vec::new();
                    let mut slot_journeys: Vec<[Option<CompactJourney>; 4]> = if save_cache {
                        Vec::with_capacity(b.entries.len())
                    } else {
                        Vec::new()
                    };

                    THREAD_RAPTOR_SCRATCHES.with(|cell| {
                        let mut scratches = cell.borrow_mut();
                        let mut ran_mask = [false; 4];
                        if !reuse_cached {
                            if let Some(rn) = rnet_ref {
                                for &mask in active_masks_ref {
                                    let acc = &zone_acc_ref[mask][b.origin_zone as usize];
                                    if !acc.is_empty() {
                                        rn.query_one_to_all_into_scratch(
                                            acc,
                                            FAST_PERIOD_REP_SECS[b.period],
                                            RaptorObjective::Generalized,
                                            &mut scratches[mask],
                                        );
                                        ran_mask[mask] = true;
                                    }
                                }
                            }
                        }

                        for (ei_od, e) in b.entries.iter().enumerate() {
                            let car_s = match (e.car_period_s, e.car_free_flow_s) {
                                (Some(base_s), Some(ff_s)) => {
                                    let extra_ded = ded_slice.map(|s| s[ei_od]).unwrap_or(0.0);
                                    let squeezed = base_s + extra_ded;
                                    let cong_delay = (squeezed - ff_s).max(0.0);
                                    Some(ff_s + cong_delay * bpr_delay_scale)
                                }
                                (Some(base_s), None) => Some(base_s),
                                _ => None,
                            };
                            let car_gen = car_s.map(|s| {
                                car_generalized_cost_with_parking_min(
                                    s,
                                    e.parking_overhead_s,
                                    &self.sim_config,
                                ) + e.cordon_toll_min
                            });
                            let walk_gen = e
                                .walk_time_s
                                .map(|ws| walk_generalized_cost_min(ws, &self.sim_config));
                            let bike_gen = e
                                .bike_time_s
                                .map(|bs| bike_generalized_cost_min(bs, &self.sim_config));

                            let mut mask_journeys: [Option<CompactJourney>; 4] = [None; 4];
                            if reuse_cached {
                                mask_journeys = cache_ref[slot][ei_od];
                            } else if e.dest_zone != b.origin_zone {
                                if let Some(rn) = rnet_ref {
                                    let egr = &zone_egr_ref[e.dest_zone as usize];
                                    if !egr.is_empty() {
                                        for &mask in active_masks_ref {
                                            if ran_mask[mask] {
                                                mask_journeys[mask] = rn
                                                    .evaluate_destination_from_scratch(
                                                        &scratches[mask],
                                                        egr,
                                                    );
                                            }
                                        }
                                    }
                                }
                            }

                            let tr_gen_by_seg: [Option<f32>; 4] = std::array::from_fn(|s| {
                                mask_journeys[seg_to_mask[s]].map(|j| {
                                    transit_generalized_cost_min(
                                        j.total_generalized_s,
                                        &self.sim_config,
                                    )
                                })
                            });

                            let (n_car_p, n_walk_p, n_tr_by_seg, n_bike_p) = eval_4seg_probs(
                                &e.seg_trips,
                                car_gen,
                                car_unavail_pen_min,
                                walk_gen,
                                tr_gen_by_seg,
                                bike_gen,
                                self.sim_config.mnl_theta_per_min,
                            );

                            let n_tr_p: f64 = n_tr_by_seg.iter().sum();
                            let n_car = n_car_p * daily_scale;
                            let n_walk = n_walk_p * daily_scale;
                            let n_bike = n_bike_p * daily_scale;
                            let n_tr = n_tr_p * daily_scale;

                            b_car += n_car;
                            b_walk += n_walk;
                            b_bike += n_bike;
                            b_tr += n_tr;
                            b_vkt_m += n_car * (e.car_dist_m as f64);

                            if is_last_pass && collect_unmet && n_car > 0.1 {
                                let vkt_km = (n_car as f32) * (e.car_dist_m * 0.001).clamp(0.4, 8.0);
                                unmet_pairs.push((b.origin_zone, e.dest_zone, vkt_km));
                            }

                            if let Some(cs) = car_s {
                                if n_car > 0.0 {
                                    let door_car_s = cs + e.parking_overhead_s;
                                    b_time_sum_s += n_car * (door_car_s as f64);
                                    if is_last_pass {
                                        time_samples.push((door_car_s, n_car));
                                    }
                                }
                            }
                            if let Some(ws) = e.walk_time_s {
                                if n_walk > 0.0 {
                                    b_time_sum_s += n_walk * (ws as f64);
                                    if is_last_pass {
                                        time_samples.push((ws, n_walk));
                                    }
                                }
                            }
                            if let Some(bs) = e.bike_time_s {
                                if n_bike > 0.0 {
                                    let door_bike_s = bs + self.sim_config.bike_overhead_s;
                                    b_time_sum_s += n_bike * (door_bike_s as f64);
                                    if is_last_pass {
                                        time_samples.push((door_bike_s, n_bike));
                                    }
                                }
                            }
                            if n_tr_p > 0.0 {
                                for &mask in active_masks_ref {
                                    let mut mask_pax = 0.0f64;
                                    for s in 0..4 {
                                        if seg_to_mask[s] == mask {
                                            mask_pax += n_tr_by_seg[s];
                                        }
                                    }
                                    if mask_pax > 0.0 {
                                        if let Some(j) = mask_journeys[mask] {
                                            let scaled_pax = mask_pax * daily_scale;
                                            b_time_sum_s += scaled_pax * (j.total_clock_s as f64);
                                            b_xfers_sum += scaled_pax * (j.num_transfers() as f64);
                                            if is_last_pass {
                                                time_samples.push((j.total_clock_s, scaled_pax));
                                            }
                                            for leg in j.leg_slice() {
                                                leg_flows.push((
                                                    leg.route_idx,
                                                    leg.board_pos,
                                                    leg.alight_pos,
                                                    leg.service_period,
                                                    mask_pax as f32,
                                                ));
                                            }
                                        }
                                    }
                                }
                            }

                            if save_cache {
                                slot_journeys.push(mask_journeys);
                            }
                        }
                    });

                    (
                        b.period,
                        b_car,
                        b_walk,
                        b_bike,
                        b_tr,
                        b_vkt_m,
                        b_time_sum_s,
                        b_xfers_sum,
                        time_samples,
                        leg_flows,
                        unmet_pairs,
                        slot_journeys,
                    )
                })
                .collect();

            let mut tot_car = 0.0f64;
            let mut tot_walk = 0.0f64;
            let mut tot_bike = 0.0f64;
            let mut tot_tr = 0.0f64;
            let mut tot_vkt_m = 0.0f64;
            let mut tot_time_s = 0.0f64;
            let mut tot_xfers = 0.0f64;
            let mut period_car_vkt_m = [0.0f64; NUM_ROUTING_PERIODS];
            let mut all_samples: Vec<(f32, f64)> = Vec::new();

            let num_routes = rnet_opt.as_ref().map(|r| r.routes.len()).unwrap_or(0);
            let mut seg_pax: Vec<[Vec<f32>; NUM_ROUTING_PERIODS]> = rnet_opt
                .as_ref()
                .map(|rn| {
                    rn.routes
                        .iter()
                        .map(|r| {
                            let ns = r.stops.len().saturating_sub(1);
                            std::array::from_fn(|_| vec![0.0f32; ns])
                        })
                        .collect()
                })
                .unwrap_or_default();
            let mut board_pax: Vec<[Vec<f32>; NUM_ROUTING_PERIODS]> = rnet_opt
                .as_ref()
                .map(|rn| {
                    rn.routes
                        .iter()
                        .map(|r| std::array::from_fn(|_| vec![0.0f32; r.stops.len()]))
                        .collect()
                })
                .unwrap_or_default();
            let mut line_boardings = vec![0.0f64; transit.lines.len()];
            let mut daily_boardings_sum = 0.0f64;

            if save_cache {
                cached_pass0_journeys.clear();
                cached_pass0_journeys.reserve(bucket_outputs.len());
            }

            for (
                p,
                bc,
                bw,
                bb,
                bt,
                bvkt,
                bts,
                bxf,
                samples,
                legs,
                unmet_pairs,
                slot_journeys,
            ) in bucket_outputs
            {
                tot_car += bc;
                tot_walk += bw;
                tot_bike += bb;
                tot_tr += bt;
                tot_vkt_m += bvkt;
                tot_time_s += bts;
                tot_xfers += bxf;
                period_car_vkt_m[p] += bvkt;
                if is_last_pass {
                    all_samples.extend(samples);
                    if collect_unmet {
                        for (oz, dz, w) in unmet_pairs {
                            if (oz as usize) < unmet_car_by_zone.len() {
                                unmet_car_by_zone[oz as usize] += 0.5 * w;
                            }
                            if (dz as usize) < unmet_car_by_zone.len() {
                                unmet_car_by_zone[dz as usize] += 0.5 * w;
                            }
                        }
                    }
                }
                if save_cache {
                    cached_pass0_journeys.push(slot_journeys);
                }
                if let Some(ref rn) = rnet_opt {
                    for (ri_u32, bpos, apos, p, flow_period) in legs {
                        let ri = ri_u32 as usize;
                        if ri >= num_routes {
                            continue;
                        }
                        let flow_daily = (flow_period as f64) * daily_scale;
                        daily_boardings_sum += flow_daily;
                        if let Some(&li) = line_id_to_idx.get(&rn.routes[ri].line_id.0) {
                            line_boardings[li] += flow_daily;
                        }
                        let b = bpos as usize;
                        let a = (apos as usize).min(seg_pax[ri][p].len());
                        if b < board_pax[ri][p].len() {
                            board_pax[ri][p][b] += flow_period;
                        }
                        for s in b..a {
                            seg_pax[ri][p][s] += flow_period;
                        }
                    }
                }
            }

            let occ_div = 1000.0 * (crate::meso::road_queues::DEFAULT_CAR_OCCUPANCY as f64);
            let car_vkt_km = tot_vkt_m / occ_div;
            let period_car_vkt_km: [f64; NUM_ROUTING_PERIODS] =
                std::array::from_fn(|p| period_car_vkt_m[p] / occ_div);
            let (base_vkt_km, base_period_vkt) = if surrogate_only {
                (
                    self.surrogate_baseline_car_vkt_km,
                    &self.surrogate_baseline_period_car_vkt_km,
                )
            } else {
                (self.baseline_car_vkt_km, &self.baseline_period_car_vkt_km)
            };
            // Exact period-local VKT ratio vs THIS city's actual baseline (zero cross-period leakage
            // and 1.000 exactly when no transit!). Falls back to `global_r` only for empty periods.
            let global_r = if base_vkt_km > 1.0 {
                (car_vkt_km / base_vkt_km) as f32
            } else {
                1.0
            };
            for p in 0..NUM_ROUTING_PERIODS {
                if base_period_vkt[p] > 1.0 {
                    let p_vkt_r = (period_car_vkt_km[p] / base_period_vkt[p]) as f32;
                    period_car_relief[p] = p_vkt_r.clamp(0.45, 1.15);
                } else {
                    period_car_relief[p] = global_r.clamp(0.45, 1.15);
                }
            }
            if is_last_pass {
                final_period_car_vkt_km = period_car_vkt_km;
            }

            let mut peak_crowding = 0.0f32;
            let mut total_denied = 0u32;
            let mut line_peak = vec![0.0f32; transit.lines.len()];
            let mut line_denied = vec![0u32; transit.lines.len()];

            if let Some(ref mut rn) = rnet_opt {
                for (ri, r) in rn.routes.iter_mut().enumerate() {
                    let li_opt = line_id_to_idx.get(&r.line_id.0).copied();
                    for p in 0..NUM_ROUTING_PERIODS {
                        let departures = r.departures_in_period(p);
                        if departures <= 0. {
                            continue;
                        }
                        let hw = FAST_PERIOD_DURATION_H[p] * 3600. / departures;
                        let cap = r.vehicle_capacity as f32 * departures;
                        let pk_factor = PERIOD_PEAK_CONCENTRATION[p];

                        for (s, &pax) in seg_pax[ri][p].iter().enumerate() {
                            let eff_pax = pax * pk_factor;
                            let load = eff_pax / cap;
                            if load > peak_crowding {
                                peak_crowding = load;
                            }
                            if let Some(li) = li_opt {
                                if load > line_peak[li] {
                                    line_peak[li] = load;
                                }
                            }
                            let excess = (eff_pax - cap).max(0.0) / pk_factor;
                            let denied_s = (excess.min(board_pax[ri][p][s]) * (daily_scale as f32))
                                .round() as u32;
                            total_denied = total_denied.saturating_add(denied_s);
                            if let Some(li) = li_opt {
                                line_denied[li] = line_denied[li].saturating_add(denied_s);
                            }

                            let mult = if load <= 0.75 {
                                1.0
                            } else {
                                1.0 + 0.45 * (load - 0.75).min(2.0)
                            };
                            let dw = if load > 1.0 {
                                (load - 1.0).min(2.5) * 0.5 * hw
                            } else {
                                0.0
                            };
                            if pass == 0 {
                                r.seg_crowd_mult_by_period[p][s] = mult;
                                r.stop_denied_wait_by_period[p][s] = dw;
                            } else {
                                r.seg_crowd_mult_by_period[p][s] =
                                    0.5 * r.seg_crowd_mult_by_period[p][s] + 0.5 * mult;
                                r.stop_denied_wait_by_period[p][s] =
                                    0.5 * r.stop_denied_wait_by_period[p][s] + 0.5 * dw;
                            }
                        }
                    }
                    // Propagate period crowding & denied-boarding feedback into per-run arrays on
                    // scheduled GTFS routes so Pass 2 RAPTOR responds symmetrically to Meso!
                    if !r.timetable.is_empty() {
                        for (run_idx, run) in r.timetable.iter().enumerate() {
                            if run.is_empty() {
                                continue;
                            }
                            let p = routing_period(run[0][1]);
                            if let Some(rcm) = r.run_crowd_mult.get_mut(run_idx) {
                                let n_seg = rcm.len().min(r.seg_crowd_mult_by_period[p].len());
                                rcm[..n_seg]
                                    .copy_from_slice(&r.seg_crowd_mult_by_period[p][..n_seg]);
                            }
                            if let Some(rdw) = r.run_denied_wait.get_mut(run_idx) {
                                let n_st = rdw.len().min(r.stop_denied_wait_by_period[p].len());
                                rdw[..n_st]
                                    .copy_from_slice(&r.stop_denied_wait_by_period[p][..n_st]);
                            }
                        }
                    }
                }
            }

            // Exact conditional Pass-2 RAPTOR skip: if NO segment exceeded 75% load, RAPTOR weights are unchanged!
            if pass == 0 {
                needs_raptor_pass2 = peak_crowding > 0.75;
                if needs_raptor_pass2 {
                    // Release Pass-0 journey cache immediately when Pass 1 will recompute RAPTOR.
                    cached_pass0_journeys = Vec::new();
                }
            }

            if is_last_pass {
                let reachable = (tot_car + tot_walk + tot_bike + tot_tr).max(1.0);
                all_samples.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
                let total_sample_w: f64 = all_samples.iter().map(|(_, w)| *w).sum();
                let target_w = total_sample_w * 0.90;
                let mut acc_w = 0.0f64;
                let mut p90_s = 0.0f32;
                for (ts, w) in &all_samples {
                    acc_w += *w;
                    if acc_w >= target_w {
                        p90_s = *ts;
                        break;
                    }
                }
                if p90_s == 0.0 {
                    p90_s = all_samples.last().map(|x| x.0).unwrap_or(0.0);
                }

                let line_ridership: Vec<LineRidershipSummary> = transit
                    .lines
                    .iter()
                    .enumerate()
                    .map(|(i, l)| LineRidershipSummary {
                        line_id: l.id,
                        name: l.name.clone(),
                        mode: format!("{:?}", l.mode),
                        daily_boardings: line_boardings[i].round() as u32,
                        peak_load_factor: line_peak[i],
                        denied_boardings: line_denied[i],
                    })
                    .collect();

                let transit_riders = tot_tr.round() as u32;
                let served_transit_riders = transit_riders.saturating_sub(total_denied);
                let vkt_saved = base_vkt_km - car_vkt_km;

                final_metrics = FastEvalMetrics {
                    total_trips: self.total_trips,
                    transit_riders,
                    served_transit_riders,
                    daily_boardings: daily_boardings_sum.round() as u32,
                    car_share_pct: ((tot_car / reachable) * 100.0) as f32,
                    walk_share_pct: ((tot_walk / reachable) * 100.0) as f32,
                    bike_share_pct: ((tot_bike / reachable) * 100.0) as f32,
                    transit_share_pct: ((tot_tr / reachable) * 100.0) as f32,
                    avg_travel_time_min: ((tot_time_s / reachable) / 60.0) as f32,
                    p90_travel_time_min: p90_s / 60.0,
                    avg_transit_transfers: if tot_tr > 1.0 {
                        (tot_xfers / tot_tr) as f32
                    } else {
                        0.0
                    },
                    peak_crowding_ratio: peak_crowding,
                    denied_boardings: total_denied,
                    car_vkt_km,
                    car_vkt_saved_km: vkt_saved,
                    eval_ms: t0.elapsed().as_secs_f64() * 1000.0,
                    line_ridership,
                };
            }
        }

        (final_metrics, unmet_car_by_zone, final_period_car_vkt_km)
    }
}

#[test]
fn surrogate_includes_pm_and_averages_parking_at_destination_nodes() {
    use demand_gen::{generate_demand, DemandConfig};
    let mut city = core_types::synthetic::build_grid_city(8, 350.0);
    let mut demand = generate_demand(
        &city,
        &DemandConfig {
            population: 8000,
            agent_scale: 4,
            seed: 77,
            ..Default::default()
        },
    )
    .unwrap();
    // Two PM destinations in one bucket, only one of them in a dense cell.
    city.buildings.truncate(1);
    city.buildings[0].centroid = city.graph.node_xy[0];
    city.buildings[0].footprint_area_m2 = 100_000.0;
    city.buildings[0].levels = 10.0;
    let trips = &mut demand.trips;
    trips.origin_node = vec![NodeId::new(1); 5];
    trips.dest_node = vec![NodeId::new(63); 5];
    trips.dest_node[2] = NodeId::new(0);
    trips.origin_zone = vec![0; 5];
    trips.dest_zone = vec![1; 5];
    trips.agent_id.truncate(5);
    trips.kind.truncate(5);
    trips.departure_s = vec![8, 12, 16, 17, 22]
        .into_iter()
        .map(|h| h * 3600)
        .collect();
    let config = SimConfig::default();
    let base = config.car_parking_overhead_s;
    let ctx = FastEvalContext::build(&city, &demand, config, None);
    let periods: Vec<_> = ctx
        .surrogate_bucket_indices
        .iter()
        .map(|&i| ctx.buckets[i].period)
        .collect();
    assert_eq!(periods, [1, 2, 3]);
    let pm = &ctx.buckets[ctx.surrogate_bucket_indices[2]];
    assert_eq!(pm.entries.len(), 1);
    assert!((pm.entries[0].parking_overhead_s - 1.35 * base).abs() < 0.01);
}

#[test]
fn fast_eval_low_car_share_has_no_phantom_relief_on_tiny_transit() {
    use demand_gen::{generate_demand, DemandConfig};
    let city = core_types::synthetic::build_grid_city(8, 350.0);
    let demand = generate_demand(
        &city,
        &DemandConfig {
            population: 6_000,
            agent_scale: 4,
            seed: 55,
            ..Default::default()
        },
    )
    .unwrap();
    // Inject strong measured AM peak congestion (2.5x free-flow) on a pedestrian-heavy city (<50% car share)
    let ff: Vec<f32> = (0..city.graph.num_edges())
        .map(|ei| city.graph.free_flow_time_s(EdgeId::new(ei as u32)))
        .collect();
    let mut period_tt = vec![ff.clone(); NUM_ROUTING_PERIODS];
    for e in &mut period_tt[1] {
        *e *= 2.5;
    }
    let ctx = FastEvalContext::build(&city, &demand, SimConfig::default(), Some(&period_tt));
    let base = ctx.evaluate(&city, &TransitNetwork::default());
    // Add a tiny peripheral bus stop pair far from most trips so VKT barely moves (~0-1%).
    let mut tiny = TransitNetwork::default();
    let p0 = city.graph.node_xy[0];
    let p1 = city.graph.node_xy[1];
    tiny.add_line_from_waypoints(
        &city,
        "Stub".into(),
        transit_model::TransitMode::Bus,
        &[p0, p1],
        false,
        false,
        transit_model::LockState::Proposed,
        None,
    );
    let eval = ctx.evaluate(&city, &tiny);
    // Previously `/ 0.70` caused a massive ~40% artificial avg-time drop even on a 0.5% PT stub!
    assert!(
        eval.avg_travel_time_min >= base.avg_travel_time_min * 0.90,
        "tiny stub must not trigger phantom congestion relief: base={:.2}m vs eval={:.2}m (PT={:.2}%)",
        base.avg_travel_time_min,
        eval.avg_travel_time_min,
        eval.transit_share_pct
    );
}
