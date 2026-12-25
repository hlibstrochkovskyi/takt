use super::{city_span_m, is_in_water};
use core_types::{CityWorld, MetersXY, PoiKind, RoadClass};
use demand_gen::{DemandModel, H3ZoneSummary};
use std::collections::HashMap;

const CELL_M: f32 = 250.0;

/// Values added up in square cells.
#[derive(Default)]
struct Grid {
    cells: HashMap<(i32, i32), f32>,
    largest: f32,
}

impl Grid {
    fn cell(xy: MetersXY) -> (i32, i32) {
        (
            (xy.x / CELL_M).floor() as i32,
            (xy.y / CELL_M).floor() as i32,
        )
    }

    fn add(&mut self, xy: MetersXY, value: f32) {
        let sum = self.cells.entry(Self::cell(xy)).or_default();
        *sum += value;
        self.largest = self.largest.max(*sum);
    }

    /// Sum around a place relative to the largest cell.
    fn around(&self, xy: MetersXY) -> f32 {
        let (cx, cy) = Self::cell(xy);
        let neighbours = (-1..=1).flat_map(|dx| (-1..=1).map(move |dy| (cx + dx, cy + dy)));
        let sum: f32 = neighbours.filter_map(|cell| self.cells.get(&cell)).sum();
        sum / self.largest.max(1.0)
    }
}

/// Places where lines should meet, most important first: many residents and jobs nearby, busy
/// streets, and stations or public institutions.
pub(super) fn discover_hubs(
    world: &CityWorld,
    demand: &DemandModel,
    edge_flows: Option<&[f32]>,
) -> Vec<MetersXY> {
    let zones = &demand.patterns.zones;
    let span = city_span_m(zones);
    let max_hubs = match span {
        s if s >= 8_000.0 => 8,
        s if s >= 4_500.0 => 6,
        _ => 4,
    };
    let separation_m = (span * 0.14).clamp(550.0, 1250.0);

    let traffic = edge_flows.map(|flows| street_traffic(world, flows));
    let landmarks = landmarks(world);
    let activity = smoothed_activity(zones);
    let busiest = activity.iter().copied().fold(1.0, f32::max);
    let mut ranked: Vec<(f32, MetersXY)> = zones
        .iter()
        .zip(&activity)
        .filter(|(zone, _)| !is_in_water(world, zone.center_xy))
        .map(|(zone, activity)| {
            let xy = zone.center_xy;
            let people = activity / busiest;
            let landmark = (landmarks.around(xy) / 1.8).min(1.2);
            let score = match &traffic {
                Some(traffic) => {
                    let traffic = (traffic.around(xy) / 2.5).min(1.4);
                    0.48 * people + 0.34 * traffic + 0.18 * landmark
                }
                None => 0.78 * people + 0.22 * landmark,
            };
            (score, xy)
        })
        .collect();
    ranked.sort_by(|a, b| b.0.total_cmp(&a.0));

    let mut hubs: Vec<MetersXY> = Vec::new();
    for (_, xy) in ranked {
        if hubs.len() < max_hubs && hubs.iter().all(|h| h.distance_to(xy) >= separation_m) {
            hubs.push(xy);
        }
    }
    hubs
}

/// Traffic on streets where a line could stop.
fn street_traffic(world: &CityWorld, flows: &[f32]) -> Grid {
    let graph = &world.graph;
    let mut grid = Grid::default();
    for (e, &flow) in flows.iter().enumerate() {
        let weight = match graph.edge_road_class[e] {
            RoadClass::Motorway | RoadClass::Trunk => continue,
            RoadClass::Primary | RoadClass::Secondary => 1.3,
            RoadClass::Tertiary => 1.0,
            _ => 0.45,
        };
        let end = graph.node_xy[graph.edge_targets[e].as_usize()];
        grid.add(end, flow * weight * graph.edge_length_m[e] / 100.0);
    }
    grid
}

fn landmarks(world: &CityWorld) -> Grid {
    let mut grid = Grid::default();
    for poi in &world.pois {
        let weight = match poi.kind {
            PoiKind::TransitHub => 3.0,
            PoiKind::University | PoiKind::Hospital => 1.4,
            PoiKind::Mall | PoiKind::OfficeCluster => 1.2,
            _ => continue,
        };
        grid.add(poi.xy, poi.weight * weight);
    }
    grid
}

/// Residents and jobs around each zone, so that one large building does not make a hub.
fn smoothed_activity(zones: &[H3ZoneSummary]) -> Vec<f32> {
    const RADIUS_M: f32 = 450.0;
    let around = |centre: &H3ZoneSummary| {
        zones
            .iter()
            .map(|zone| {
                let near = centre.center_xy.distance_to(zone.center_xy) / RADIUS_M;
                if near > 1.0 {
                    return 0.0;
                }
                (2.0 * zone.jobs as f32 + zone.residents as f32) * (1.0 - 0.65 * near * near)
            })
            .sum()
    };
    zones.iter().map(around).collect()
}
