use crate::common::routing_period;
use crate::raptor::{RaptorNetwork, RaptorObjective};
use crate::routing::walk_edge_time_s;
use core_types::{AccessMask, CityWorld, MetersXY, NodeId, RoadClass, RoadGraph};
use h3o::{LatLng, Resolution};
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap};
use transit_model::{station_vertical_egress_s, TransitNetwork};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[repr(u8)]
pub enum IsochroneMode {
    Car = 0,
    Transit = 1,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IsochroneHex {
    pub h3_index: String,
    pub ring_xy: Vec<MetersXY>,
    /// Fastest reachable time in minutes (`<= 45.0`).
    pub travel_time_min: f32,
    /// Band bucket: `0` = <=15m, `1` = 15..30m, `2` = 30..45m.
    pub band: u8,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IsochroneResult {
    pub origin_xy: MetersXY,
    pub mode: IsochroneMode,
    pub dep_s: u32,
    pub compute_ms: f64,
    pub hexes: Vec<IsochroneHex>,
    pub pct_buildings_15m: f32,
    pub pct_buildings_30m: f32,
    pub pct_buildings_45m: f32,
}

#[derive(Clone, Copy)]
struct DijkItem {
    time_s: f32,
    node: usize,
}
impl PartialEq for DijkItem {
    fn eq(&self, other: &Self) -> bool {
        self.time_s.to_bits() == other.time_s.to_bits() && self.node == other.node
    }
}
impl Eq for DijkItem {}
impl Ord for DijkItem {
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .time_s
            .total_cmp(&self.time_s)
            .then_with(|| other.node.cmp(&self.node))
    }
}
impl PartialOrd for DijkItem {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Realistic urban car access + parking search + egress overhead (4.0 min).
const CAR_ACCESS_PARKING_OVERHEAD_S: f32 = 240.0;

/// Precomputes whether each node is a genuine multi-way CAR intersection (>= 3 distinct
/// car-accessible neighbor nodes), ignoring footpaths/crosswalks and degree-2 road midpoints.
fn build_car_junction_flags(g: &RoadGraph) -> Vec<bool> {
    let n = g.num_nodes();
    let mut flags = vec![false; n];
    let mut seen: Vec<u32> = Vec::with_capacity(8);
    for u in 0..n {
        seen.clear();
        for e in g.outgoing_edge_range(NodeId::new(u as u32)) {
            if !g.edge_access[e].contains(AccessMask::CAR) {
                continue;
            }
            let nb = g.edge_targets[e].0;
            if !seen.contains(&nb) {
                seen.push(nb);
                if seen.len() >= 3 {
                    flags[u] = true;
                    break;
                }
            }
        }
    }
    flags
}

/// Returns `(routing_cost_s, actual_time_s)` for a car edge in accessibility isochrones:
/// - `actual_time_s` uses true simulated congested period times plus a light `+3.5s` signal/yield
///   delay ONLY at uncongested genuine car intersections (never double-counting queue delay!).
/// - `routing_cost_s` adds a gentle `1.35x` free-flow preference against rat-running through
///   residential/service alleys WITHOUT inflating the reported travel minutes!
#[inline]
fn car_isochrone_edge_costs_s(
    g: &RoadGraph,
    period_road_tt: Option<&[Vec<f32>]>,
    period: usize,
    e: usize,
    car_junctions: Option<&[bool]>,
) -> (f32, f32) {
    let ff = g
        .free_flow_time_s(core_types::EdgeId::new(e as u32))
        .max(0.5);
    let measured = period_road_tt
        .and_then(|pts| pts.get(period))
        .and_then(|v| v.get(e))
        .copied()
        .unwrap_or(ff);
    let junction_s = match car_junctions {
        Some(flags) if flags[g.edge_targets[e].as_usize()] && measured <= ff * 1.15 => 3.5,
        _ => 0.0,
    };
    let actual_time_s = measured + junction_s;
    let local_routing_penalty = match g.edge_road_class[e] {
        RoadClass::Residential
        | RoadClass::LivingStreet
        | RoadClass::Service
        | RoadClass::Track => ff * 0.35,
        _ => 0.0,
    };
    (actual_time_s + local_routing_penalty, actual_time_s)
}

/// Computes 15 / 30 / 45-minute accessibility isochrones from any local point `origin_xy`
/// for either Car (congested road network) or Multi-Modal Transit + Walk (RAPTOR + footpath).
pub fn compute_isochrone(
    world: &CityWorld,
    transit_net: Option<&TransitNetwork>,
    period_road_tt: Option<&[Vec<f32>]>,
    origin_xy: MetersXY,
    dep_s: u32,
    mode: IsochroneMode,
) -> IsochroneResult {
    let t0 = std::time::Instant::now();
    let g = &world.graph;
    let n = g.num_nodes();
    let max_time_s = 45.0 * 60.0;
    let walk_mps = 1.25f32;

    if n == 0 {
        return IsochroneResult {
            origin_xy,
            mode,
            dep_s,
            compute_ms: t0.elapsed().as_secs_f64() * 1000.0,
            hexes: Vec::new(),
            pct_buildings_15m: 0.0,
            pct_buildings_30m: 0.0,
            pct_buildings_45m: 0.0,
        };
    }

    // Snap origin strictly to a node routable by the chosen mode (WALK for Transit, CAR for Car)
    let req_mask = match mode {
        IsochroneMode::Car => AccessMask::CAR,
        IsochroneMode::Transit => AccessMask::WALK,
    };
    let mut start_node: Option<usize> = None;
    let mut best_d2 = f32::INFINITY;
    for u in 0..n {
        let has = g
            .outgoing_edge_range(NodeId::new(u as u32))
            .any(|e| g.edge_access[e].contains(req_mask));
        if !has {
            continue;
        }
        let d2 = g.node_xy[u].distance_sq(origin_xy);
        if d2 < best_d2 {
            best_d2 = d2;
            start_node = Some(u);
        }
    }

    let Some(start_node) = start_node else {
        return IsochroneResult {
            origin_xy,
            mode,
            dep_s,
            compute_ms: t0.elapsed().as_secs_f64() * 1000.0,
            hexes: Vec::new(),
            pct_buildings_15m: 0.0,
            pct_buildings_30m: 0.0,
            pct_buildings_45m: 0.0,
        };
    };

    let period = routing_period(dep_s);
    let mut node_time_s = vec![f32::INFINITY; n];
    let connector_s = best_d2.sqrt() / walk_mps;

    match mode {
        IsochroneMode::Car => {
            let car_start_s = connector_s + CAR_ACCESS_PARKING_OVERHEAD_S;
            if car_start_s <= max_time_s {
                let car_junctions = build_car_junction_flags(g);
                let mut node_cost_s = vec![f32::INFINITY; n];
                let mut heap = BinaryHeap::new();
                node_cost_s[start_node] = car_start_s;
                node_time_s[start_node] = car_start_s;
                heap.push(DijkItem {
                    time_s: car_start_s,
                    node: start_node,
                });
                while let Some(DijkItem {
                    time_s: cost_u,
                    node: u,
                }) = heap.pop()
                {
                    if cost_u > node_cost_s[u] {
                        continue;
                    }
                    let real_u = node_time_s[u];
                    if real_u > max_time_s {
                        continue;
                    }
                    for e in g.outgoing_edge_range(NodeId::new(u as u32)) {
                        if !g.edge_access[e].contains(AccessMask::CAR) {
                            continue;
                        }
                        let (w_cost, w_real) = car_isochrone_edge_costs_s(
                            g,
                            period_road_tt,
                            period,
                            e,
                            Some(&car_junctions),
                        );
                        let cand_cost = cost_u + w_cost;
                        let cand_real = real_u + w_real;
                        let v = g.edge_targets[e].as_usize();
                        if cand_real <= max_time_s && cand_cost < node_cost_s[v] {
                            node_cost_s[v] = cand_cost;
                            node_time_s[v] = cand_real;
                            heap.push(DijkItem {
                                time_s: cand_cost,
                                node: v,
                            });
                        }
                    }
                }
            }
        }
        IsochroneMode::Transit => {
            if connector_s <= max_time_s {
                // Multi-source Dijkstra initialized with (a) origin walk connector and (b) earliest-clock RAPTOR arrivals
                let mut heap = BinaryHeap::new();
                node_time_s[start_node] = connector_s;
                heap.push(DijkItem {
                    time_s: connector_s,
                    node: start_node,
                });

                if let Some(net) = transit_net {
                    if !net.lines.is_empty() {
                        let dummy_tt: Vec<Vec<f32>> = Vec::new();
                        let raptor =
                            RaptorNetwork::build(world, net, period_road_tt.unwrap_or(&dummy_tt));
                        let res = raptor.query_one_to_all_with_objective(
                            origin_xy,
                            dep_s,
                            RaptorObjective::Clock,
                        );
                        for (si, st) in net.stops.iter().enumerate() {
                            let arr_raw = res.best_clock_s[si];
                            if arr_raw.is_finite() {
                                let exit_vert = station_vertical_egress_s(st.mode, st.depth_m());
                                let u = st.snapped_node.as_usize();
                                if u < n {
                                    let snap_walk = st.xy.distance_to(g.node_xy[u]) / walk_mps;
                                    let arr = arr_raw + exit_vert + snap_walk;
                                    if arr <= max_time_s && arr < node_time_s[u] {
                                        node_time_s[u] = arr;
                                        heap.push(DijkItem {
                                            time_s: arr,
                                            node: u,
                                        });
                                    }
                                }
                            }
                        }
                    }
                }

                while let Some(DijkItem { time_s, node: u }) = heap.pop() {
                    if time_s > max_time_s || time_s > node_time_s[u] {
                        continue;
                    }
                    for e in g.outgoing_edge_range(NodeId::new(u as u32)) {
                        if !g.edge_access[e].contains(AccessMask::WALK) {
                            continue;
                        }
                        let cand = time_s + walk_edge_time_s(g, e, walk_mps);
                        let v = g.edge_targets[e].as_usize();
                        if cand < node_time_s[v] && cand <= max_time_s {
                            node_time_s[v] = cand;
                            heap.push(DijkItem {
                                time_s: cand,
                                node: v,
                            });
                        }
                    }
                }
            }
        }
    }

    // Aggregate minimum reachable time into H3 resolution-9/8 hexagons, sampling admissible
    // edges using upstream arrival + partial edge traversal cost (including reachable prefixes).
    let h3_res = if world.meta.area_km2 <= 50.0 {
        Resolution::Nine
    } else {
        Resolution::Eight
    };

    // Track populated H3 cells (cells containing roads or buildings) so 1-ring fill never paints rivers/voids
    let mut valid_land_cells: BTreeSet<h3o::CellIndex> = BTreeSet::new();
    for u in 0..n {
        let ll = world.meta.proj.to_lon_lat(g.node_xy[u]);
        if let Ok(latlng) = LatLng::new(ll.lat, ll.lon) {
            valid_land_cells.insert(latlng.to_cell(h3_res));
        }
    }
    for b in &world.buildings {
        let ll = world.meta.proj.to_lon_lat(b.centroid);
        if let Ok(latlng) = LatLng::new(ll.lat, ll.lon) {
            valid_land_cells.insert(latlng.to_cell(h3_res));
        }
    }

    let mut cell_min_time: BTreeMap<h3o::CellIndex, f32> = BTreeMap::new();
    let mut record_sample = |xy: MetersXY, ts: f32| {
        if !ts.is_finite() || ts > max_time_s {
            return;
        }
        let ll = world.meta.proj.to_lon_lat(xy);
        if let Ok(latlng) = LatLng::new(ll.lat, ll.lon) {
            let cell = latlng.to_cell(h3_res);
            cell_min_time
                .entry(cell)
                .and_modify(|cur| {
                    if ts < *cur {
                        *cur = ts;
                    }
                })
                .or_insert(ts);
        }
    };

    for u in 0..n {
        let tu = node_time_s[u];
        if !tu.is_finite() || tu > max_time_s {
            continue;
        }
        record_sample(g.node_xy[u], tu);
        // Sample along admissible outgoing edges every ~120m (including reachable prefix when far end > 45m)
        for e in g.outgoing_edge_range(NodeId::new(u as u32)) {
            if !g.edge_access[e].contains(req_mask) {
                continue;
            }
            let edge_w = match mode {
                IsochroneMode::Car => {
                    car_isochrone_edge_costs_s(g, period_road_tt, period, e, None).1
                }
                IsochroneMode::Transit => walk_edge_time_s(g, e, walk_mps),
            };
            let len = g.edge_length_m[e];
            if len > 120.0 {
                let steps = ((len / 120.0).ceil() as usize).clamp(2, 16);
                let p0 = g.node_xy[u];
                let p1 = g.node_xy[g.edge_targets[e].as_usize()];
                for s in 1..steps {
                    let frac = (s as f32) / (steps as f32);
                    let ts = tu + edge_w * frac;
                    if ts > max_time_s {
                        break;
                    }
                    let pt =
                        MetersXY::new(p0.x + (p1.x - p0.x) * frac, p0.y + (p1.y - p0.y) * frac);
                    record_sample(pt, ts);
                }
            }
        }
    }

    // Fill 1-ring H3 neighbor cells ONLY where land/buildings/roads exist (never across rivers or voids)
    let seed_cells: Vec<(h3o::CellIndex, f32)> =
        cell_min_time.iter().map(|(&c, &t)| (c, t)).collect();
    for (cell, base_t) in seed_cells {
        let c_ll = LatLng::from(cell);
        let c_xy = world.meta.proj.to_local(core_types::LonLat {
            lon: c_ll.lng(),
            lat: c_ll.lat(),
        });
        for nb in cell.grid_disk::<Vec<_>>(1) {
            if nb == cell || !valid_land_cells.contains(&nb) {
                continue;
            }
            let nb_ll = LatLng::from(nb);
            let nb_xy = world.meta.proj.to_local(core_types::LonLat {
                lon: nb_ll.lng(),
                lat: nb_ll.lat(),
            });
            let d = c_xy.distance_to(nb_xy);
            let cand = base_t + d / walk_mps;
            if cand <= max_time_s {
                cell_min_time
                    .entry(nb)
                    .and_modify(|cur| {
                        if cand < *cur {
                            *cur = cand;
                        }
                    })
                    .or_insert(cand);
            }
        }
    }

    // Compute % of city buildings reachable within 15 / 30 / 45 min
    let mut b15 = 0u32;
    let mut b30 = 0u32;
    let mut b45 = 0u32;
    let total_b = world.buildings.len().max(1) as f32;
    for b in &world.buildings {
        let ll = world.meta.proj.to_lon_lat(b.centroid);
        if let Ok(latlng) = LatLng::new(ll.lat, ll.lon) {
            let cell = latlng.to_cell(h3_res);
            if let Some(&ts) = cell_min_time.get(&cell) {
                if ts <= 15.0 * 60.0 {
                    b15 += 1;
                }
                if ts <= 30.0 * 60.0 {
                    b30 += 1;
                }
                if ts <= 45.0 * 60.0 {
                    b45 += 1;
                }
            }
        }
    }

    let mut hexes = Vec::with_capacity(cell_min_time.len());
    for (cell, ts) in cell_min_time {
        let mins = ts / 60.0;
        let band = if mins <= 15.0 {
            0
        } else if mins <= 30.0 {
            1
        } else {
            2
        };
        let mut ring_xy: Vec<MetersXY> = cell
            .boundary()
            .iter()
            .map(|v| {
                world
                    .meta
                    .proj
                    .to_local(core_types::LonLat::new(v.lng(), v.lat()))
            })
            .collect();
        if let Some(&first) = ring_xy.first() {
            ring_xy.push(first);
        }
        hexes.push(IsochroneHex {
            h3_index: cell.to_string(),
            ring_xy,
            travel_time_min: mins,
            band,
        });
    }

    IsochroneResult {
        origin_xy,
        mode,
        dep_s,
        compute_ms: t0.elapsed().as_secs_f64() * 1000.0,
        hexes,
        pct_buildings_15m: (b15 as f32 / total_b) * 100.0,
        pct_buildings_30m: (b30 as f32 / total_b) * 100.0,
        pct_buildings_45m: (b45 as f32 / total_b) * 100.0,
    }
}
