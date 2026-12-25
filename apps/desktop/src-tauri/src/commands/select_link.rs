//! Who drives through a street: the trips that use it and the other streets they pass.

use super::in_background;
use crate::state::{AppState, SimSnapshot};
use core_types::{AccessMask, EdgeId, LonLat, MetersXY, RoadClass};
use serde::Serialize;
use sim_engine::NUM_TIME_BINS;
use std::collections::HashMap;
use std::hash::Hash;
use std::time::Instant;
use tauri::State;

/// The clicked street must be this close.
const SNAP_RADIUS_M: f32 = 95.0;
/// Number of streets and relations to show.
const MAX_STREETS: usize = 320;
const MAX_RELATIONS: usize = 5;

#[derive(Debug, Clone, Serialize)]
pub struct SelectLinkEdgeDto {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
    pub flow_veh: u32,
    pub norm_flow: f32,
}

#[derive(Debug, Clone, Serialize)]
pub struct SelectLinkOdDto {
    pub from_xy: [f32; 2],
    pub to_xy: [f32; 2],
    pub daily_vehicles: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct SelectLinkResultDto {
    pub edge_id: u32,
    pub road_class: String,
    pub click_xy: [f32; 2],
    pub edge_length_m: f32,
    pub daily_vehicles: u32,
    pub peak_congestion_ratio: f32,
    pub compute_ms: f64,
    pub bundle_edges: Vec<SelectLinkEdgeDto>,
    pub top_od_pairs: Vec<SelectLinkOdDto>,
    pub suggested_corridor_lonlat: Vec<[f64; 2]>,
}

#[tauri::command]
pub async fn select_link_analysis(
    lon: f64,
    lat: f64,
    state: State<'_, AppState>,
) -> Result<Option<SelectLinkResultDto>, String> {
    let Some(run) = state.latest_sim() else {
        return Ok(None);
    };
    in_background(move || {
        let click = run.world.meta.proj.to_local(LonLat::new(lon, lat));
        find_street(&run, click).map(|edge| analyse(&run, edge))
    })
    .await
}

/// Delay shares of the day on an edge, in thousandths per 15 minutes.
fn congestion(run: &SimSnapshot, edge: EdgeId) -> &[u16] {
    let start = edge.as_usize() * NUM_TIME_BINS;
    run.sim
        .edge_congestion_x1000
        .get(start..start + NUM_TIME_BINS)
        .unwrap_or(&[])
}

/// The street at the clicked point. Main and congested streets win over side streets that are
/// a few metres closer.
fn find_street(run: &SimSnapshot, click: MetersXY) -> Option<EdgeId> {
    let graph = &run.world.graph;
    let edges = (0..graph.num_edges()).filter(|&e| graph.edge_access[e].contains(AccessMask::CAR));
    let candidates = edges.filter_map(|e| {
        let edge = EdgeId::new(e as u32);
        let segments = run.world.geometry.edge_points(edge).windows(2);
        let distance = segments
            .map(|s| distance_to_segment(click, s[0], s[1]))
            .reduce(f32::min)?;
        if distance >= SNAP_RADIUS_M {
            return None;
        }
        let class_bonus = match graph.edge_road_class[e] {
            RoadClass::Motorway | RoadClass::Trunk | RoadClass::Primary | RoadClass::Secondary => {
                6.0
            }
            RoadClass::Tertiary => 3.0,
            _ => 0.0,
        };
        let delayed = congestion(run, edge).iter().any(|&delay| delay > 0);
        Some((
            edge,
            distance - class_bonus - if delayed { 14.0 } else { 0.0 },
        ))
    });
    candidates
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(edge, _)| edge)
}

fn distance_to_segment(point: MetersXY, from: MetersXY, to: MetersXY) -> f32 {
    let (dx, dy) = (to.x - from.x, to.y - from.y);
    let length2 = dx * dx + dy * dy;
    let along = ((point.x - from.x) * dx + (point.y - from.y) * dy) / length2.max(1e-4);
    let along = along.clamp(0.0, 1.0);
    point.distance_to(MetersXY::new(from.x + along * dx, from.y + along * dy))
}

fn analyse(run: &SimSnapshot, edge: EdgeId) -> SelectLinkResultDto {
    let start = Instant::now();
    let graph = &run.world.graph;
    let trips = &run.demand.trips;
    let routes = &run.sim.xray;
    let twin = Some(graph.edge_twins[edge.as_usize()]).filter(|twin| twin.is_valid());
    let scale = u32::from(trips.agent_scale.max(1));

    // Many trips share a route, so each route is looked at only once.
    let mut vehicles_on_route: HashMap<(u32, u32), u32> = HashMap::new();
    let mut uses_street: HashMap<(u32, u32), bool> = HashMap::new();
    let mut relations: HashMap<(u16, u16), u32> = HashMap::new();
    let mut daily_vehicles = 0;
    let edges_of = |(from, to): (u32, u32)| &routes.car_path_edges[from as usize..to as usize];
    for (&route, &trip) in routes.car_path_ranges.iter().zip(&routes.car_trip_indices) {
        let trip = trip as usize;
        let passes = |e: &EdgeId| *e == edge || Some(*e) == twin;
        if !routes.completed[trip]
            || !*uses_street
                .entry(route)
                .or_insert_with(|| edges_of(route).iter().any(passes))
        {
            continue;
        }
        daily_vehicles += scale;
        *vehicles_on_route.entry(route).or_default() += scale;
        let relation = (trips.origin_zone[trip], trips.dest_zone[trip]);
        *relations.entry(relation).or_default() += scale;
    }

    // Both directions of a street count as one.
    let mut streets: HashMap<u32, u32> = HashMap::new();
    for (route, vehicles) in vehicles_on_route {
        for &passed in edges_of(route) {
            let twin = graph.edge_twins[passed.as_usize()];
            let street = if twin.is_valid() {
                passed.0.min(twin.0)
            } else {
                passed.0
            };
            *streets.entry(street).or_default() += vehicles;
        }
    }

    let ends = |edge: usize| {
        let (from, to) = (graph.edge_sources[edge], graph.edge_targets[edge]);
        (graph.node_xy[from.as_usize()], graph.node_xy[to.as_usize()])
    };
    let mut streets = busiest_first(streets);
    streets.truncate(MAX_STREETS);
    let most = streets.first().map_or(1, |street| street.1).max(1) as f32;
    let bundle_edges = streets.into_iter().map(|(street, vehicles)| {
        let (from, to) = ends(street as usize);
        SelectLinkEdgeDto {
            x0: from.x,
            y0: from.y,
            x1: to.x,
            y1: to.y,
            flow_veh: vehicles,
            norm_flow: (vehicles as f32 / most).clamp(0.05, 1.0),
        }
    });

    let zones = &run.demand.patterns.zones;
    let relations = busiest_first(relations)
        .into_iter()
        .filter(|((from, to), _)| from != to);
    let top_od_pairs = relations.filter_map(|((from, to), vehicles)| {
        let (from, to) = (zones.get(from as usize)?, zones.get(to as usize)?);
        Some(SelectLinkOdDto {
            from_xy: [from.center_xy.x, from.center_xy.y],
            to_xy: [to.center_xy.x, to.center_xy.y],
            daily_vehicles: vehicles,
        })
    });
    let top_od_pairs: Vec<SelectLinkOdDto> = top_od_pairs.take(MAX_RELATIONS).collect();

    let (from, to) = ends(edge.as_usize());
    let middle = [0.5 * (from.x + to.x), 0.5 * (from.y + to.y)];
    let lon_lat = |[x, y]: [f32; 2]| {
        let point = run.world.meta.proj.to_lon_lat(MetersXY::new(x, y));
        [point.lon, point.lat]
    };
    let corridor = top_od_pairs
        .first()
        .map(|top| [top.from_xy, middle, top.to_xy].map(lon_lat).to_vec());
    let delays = [Some(edge), twin]
        .into_iter()
        .flatten()
        .flat_map(|e| congestion(run, e));
    SelectLinkResultDto {
        edge_id: edge.0,
        road_class: format!("{:?}", graph.edge_road_class[edge.as_usize()]),
        click_xy: middle,
        edge_length_m: graph.edge_length_m[edge.as_usize()],
        daily_vehicles,
        peak_congestion_ratio: f32::from(delays.copied().max().unwrap_or(0)) / 1000.0,
        bundle_edges: bundle_edges.collect(),
        top_od_pairs,
        suggested_corridor_lonlat: corridor.unwrap_or_default(),
        compute_ms: start.elapsed().as_secs_f64() * 1000.0,
    }
}

/// Sorted by the number of vehicles, and by key if that is equal, so that the order is stable.
fn busiest_first<K: Ord + Hash + Copy>(vehicles: HashMap<K, u32>) -> Vec<(K, u32)> {
    let mut sorted: Vec<(K, u32)> = vehicles.into_iter().collect();
    sorted.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    sorted
}
