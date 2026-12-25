use super::{activity, city_span_m, CandidateCorridor};
use core_types::{CityWorld, MetersXY, RoadGraph};
use demand_gen::{DemandModel, H3ZoneSummary};
use rayon::prelude::*;
use std::cmp::Ordering;
use std::collections::HashMap;
use transit_model::{
    compute_surface_scc_mask, precompute_auto_spaced_line, PrecomputedLineTemplate, TransitMode,
};

const MODES: [TransitMode; 4] = [
    TransitMode::Bus,
    TransitMode::Brt,
    TransitMode::Tram,
    TransitMode::Metro,
];

/// Distance from which residents and jobs count as served by a stop.
const CATCHMENT_M: f32 = 520.0;

/// Finished lines for every corridor and mode, so that the search never has to route.
#[derive(Clone)]
pub struct CorridorRoutes {
    span_m: f32,
    modes: Vec<TransitMode>,
    /// Main connected part of the street network.
    reachable: Vec<bool>,
    /// Residents and jobs around each street node.
    node_activity: Vec<f32>,
    corridors: Vec<ServedCorridor>,
}

#[derive(Clone, Default)]
struct ServedCorridor {
    by_mode: [Option<Route>; 4],
    /// Zones within reach of its stops.
    zones: Vec<u16>,
}

#[derive(Clone)]
struct Route {
    line: PrecomputedLineTemplate,
    /// Streets used in either direction with their length, sorted by their end nodes.
    streets: Vec<((u32, u32), f32)>,
}

impl CorridorRoutes {
    pub fn build(
        world: &CityWorld,
        demand: &DemandModel,
        corridors: &[CandidateCorridor],
        modes: &[TransitMode],
    ) -> Self {
        let zones = &demand.patterns.zones;
        let mut routes = Self {
            span_m: city_span_m(zones),
            modes: modes.to_vec(),
            reachable: compute_surface_scc_mask(world),
            node_activity: node_activity(&world.graph, zones),
            corridors: Vec::new(),
        };
        routes.extend(world, demand, corridors);
        routes
    }

    /// Routes further corridors. Their indices follow the existing ones.
    pub fn extend(
        &mut self,
        world: &CityWorld,
        demand: &DemandModel,
        corridors: &[CandidateCorridor],
    ) {
        let zones = &demand.patterns.zones;
        let served: Vec<ServedCorridor> = corridors
            .par_iter()
            .map(|c| self.serve(world, zones, c))
            .collect();
        self.corridors.extend(served);
    }

    fn serve(
        &self,
        world: &CityWorld,
        zones: &[H3ZoneSummary],
        corridor: &CandidateCorridor,
    ) -> ServedCorridor {
        let anchors = corridor.anchors();
        let by_mode = MODES.map(|mode| {
            if !self.modes.contains(&mode) || !corridor.role.allows(mode) {
                return None;
            }
            let line = precompute_auto_spaced_line(
                world,
                mode,
                &anchors,
                Some(&self.reachable),
                Some(&self.node_activity),
            )?;
            // A bus can turn where a tram cannot.
            let buildable = line.geometry_clean || mode == TransitMode::Bus;
            (buildable && line.length_m >= min_length_m(mode, self.span_m)).then(|| Route {
                streets: streets(&world.graph, &line),
                line,
            })
        });
        let stops = by_mode
            .iter()
            .flatten()
            .next()
            .map_or(&[][..], |r| &r.line.stop_xy);
        let in_reach = |zone: &H3ZoneSummary| {
            stops
                .iter()
                .any(|stop| stop.distance_to(zone.center_xy) <= CATCHMENT_M)
        };
        let zones = zones
            .iter()
            .zip(0..)
            .filter(|(z, _)| in_reach(z))
            .map(|(_, i)| i)
            .collect();
        ServedCorridor { by_mode, zones }
    }

    pub fn get(&self, corridor: usize, mode: TransitMode) -> Option<&PrecomputedLineTemplate> {
        self.route(corridor, mode).map(|route| &route.line)
    }

    pub fn supports(&self, corridor: usize, mode: TransitMode) -> bool {
        self.route(corridor, mode).is_some()
    }

    fn route(&self, corridor: usize, mode: TransitMode) -> Option<&Route> {
        self.corridors.get(corridor)?.by_mode[mode as usize].as_ref()
    }

    /// Sum of `by_zone` over the zones that the corridor serves.
    pub fn demand_in_reach(&self, corridor: usize, by_zone: &[f32]) -> f32 {
        let zones = &self.corridors[corridor].zones;
        zones.iter().filter_map(|&z| by_zone.get(z as usize)).sum()
    }

    /// Part of the shorter of two lines that duplicates the other one. Lines on the surface are
    /// compared by street, metros by station. A metro never duplicates a line on the surface.
    pub fn overlap(&self, a: (usize, TransitMode), b: (usize, TransitMode)) -> f32 {
        let (Some(first), Some(second)) = (self.route(a.0, a.1), self.route(b.0, b.1)) else {
            return 0.0;
        };
        match [a.1, b.1]
            .iter()
            .filter(|&&mode| mode == TransitMode::Metro)
            .count()
        {
            0 => street_overlap(&first.streets, &second.streets),
            1 => 0.0,
            _ => station_overlap(&first.line.stop_xy, &second.line.stop_xy),
        }
    }

    /// The part of a corridor between its first and last busy segment, if a line on it runs
    /// almost empty at the ends. `segment_riders` are the passengers between consecutive stops.
    pub fn busy_part(
        &self,
        world: &CityWorld,
        corridor: &CandidateCorridor,
        index: usize,
        mode: TransitMode,
        segment_riders: &[f32],
    ) -> Option<CandidateCorridor> {
        const EMPTY_SHARE: f32 = 0.08;
        const MIN_STOPS: usize = 4;
        let stops = &self.get(index, mode)?.stop_xy;
        let busiest = segment_riders.iter().copied().fold(0.0, f32::max);
        let busy = |riders: &f32| *riders >= EMPTY_SHARE * busiest;
        let first = segment_riders.iter().position(busy)?;
        let last = segment_riders.iter().rposition(busy)? + 1;
        if stops.len() != segment_riders.len() + 1 {
            return None;
        }
        let dropped = first + (stops.len() - 1 - last);
        if busiest <= 0.0 || dropped < 2 || last - first + 1 < MIN_STOPS {
            return None;
        }
        let points = vec![stops[first], stops[(first + last) / 2], stops[last]];
        let label = format!("{} (short)", corridor.label);
        Some(CandidateCorridor::new(world, corridor.role, label, points))
    }
}

/// Shortest line worth building, less in a small town.
fn min_length_m(mode: TransitMode, city_span_m: f32) -> f32 {
    match mode {
        TransitMode::Bus => (city_span_m * 0.22).clamp(350.0, 1600.0),
        TransitMode::Brt => (city_span_m * 0.36).clamp(500.0, 3200.0),
        TransitMode::Tram => (city_span_m * 0.34).clamp(500.0, 3000.0),
        TransitMode::Metro => (city_span_m * 0.45).clamp(700.0, 4200.0),
    }
}

fn streets(graph: &RoadGraph, line: &PrecomputedLineTemplate) -> Vec<((u32, u32), f32)> {
    let edges = line.forward_edges.iter().chain(&line.reverse_edges);
    let mut streets: Vec<_> = edges
        .map(|edge| {
            let e = edge.as_usize();
            let (a, b) = (graph.edge_sources[e].0, graph.edge_targets[e].0);
            ((a.min(b), a.max(b)), graph.edge_length_m[e])
        })
        .collect();
    streets.sort_unstable_by_key(|street| street.0);
    streets.dedup_by_key(|street| street.0);
    streets
}

fn street_overlap(a: &[((u32, u32), f32)], b: &[((u32, u32), f32)]) -> f32 {
    let length = |streets: &[((u32, u32), f32)]| streets.iter().map(|s| s.1).sum::<f32>();
    let shorter = length(a).min(length(b));
    if shorter <= 0.0 {
        return 0.0;
    }
    let (mut i, mut j, mut shared) = (0, 0, 0.0);
    while i < a.len() && j < b.len() {
        match a[i].0.cmp(&b[j].0) {
            Ordering::Less => i += 1,
            Ordering::Greater => j += 1,
            Ordering::Equal => {
                shared += a[i].1.min(b[j].1);
                i += 1;
                j += 1;
            }
        }
    }
    (shared / shorter).min(1.0)
}

/// Pairs up stations that are close to each other. One pair is an interchange, more are a
/// duplicate.
pub(super) fn station_overlap(a: &[MetersXY], b: &[MetersXY]) -> f32 {
    const SAME_STATION_M: f32 = 650.0;
    let mut pairs: Vec<(f32, usize, usize)> = Vec::new();
    for (i, x) in a.iter().enumerate() {
        for (j, y) in b.iter().enumerate() {
            let distance_m = x.distance_to(*y);
            if distance_m <= SAME_STATION_M {
                pairs.push((distance_m, i, j));
            }
        }
    }
    pairs.sort_by(|x, y| x.0.total_cmp(&y.0));
    let (mut used_a, mut used_b) = (vec![false; a.len()], vec![false; b.len()]);
    let mut shared = 0usize;
    for (_, i, j) in pairs {
        if !used_a[i] && !used_b[j] {
            used_a[i] = true;
            used_b[j] = true;
            shared += 1;
        }
    }
    let segments = a.len().min(b.len()).saturating_sub(1).max(1);
    (shared.saturating_sub(1) as f32 / segments as f32).min(1.0)
}

/// Residents and jobs near each node: those of its cell and a third of those around it.
fn node_activity(graph: &RoadGraph, zones: &[H3ZoneSummary]) -> Vec<f32> {
    const CELL_M: f32 = 300.0;
    let cell = |xy: MetersXY| {
        (
            (xy.x / CELL_M).floor() as i32,
            (xy.y / CELL_M).floor() as i32,
        )
    };
    let mut cells: HashMap<(i32, i32), f32> = HashMap::new();
    for zone in zones {
        *cells.entry(cell(zone.center_xy)).or_default() += activity(zone);
    }
    let near = |&xy: &MetersXY| {
        let (x, y) = cell(xy);
        let mut sum = 0.0;
        for (dx, dy) in (-1..=1).flat_map(|dx| (-1..=1).map(move |dy| (dx, dy))) {
            let weight = if (dx, dy) == (0, 0) { 1.0 } else { 0.35 };
            sum += weight * cells.get(&(x + dx, y + dy)).copied().unwrap_or(0.0);
        }
        sum
    };
    graph.node_xy.iter().map(near).collect()
}
