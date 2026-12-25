//! Lines from a few given points: finds the way between them and places the stops.

use crate::modes::{ModeSpec, TransitMode};
use crate::street_routing::{
    access_of, main_component, route_surface_edges, route_with_preference, snap, surface_access,
};
use crate::validator::{min_surface_chord_radius_m, surface_hard_curve_error_radius_m};
use core_types::{CityWorld, EdgeId, MetersXY, NodeId, RoadGraph};
use std::collections::HashSet;

/// A line with its route and stops, ready to be added to a network.
#[derive(Debug, Clone)]
pub struct PrecomputedLineTemplate {
    pub mode: TransitMode,
    pub stop_xy: Vec<MetersXY>,
    pub stop_nodes: Vec<NodeId>,
    /// Stops of the way back. They differ from `stop_nodes` where the directions use different
    /// streets or carriageways.
    pub reverse_stop_nodes: Vec<NodeId>,
    pub forward_edges: Vec<EdgeId>,
    pub reverse_edges: Vec<EdgeId>,
    pub length_m: f32,
    pub max_grade_pct: f32,
    pub min_curve_radius_m: f32,
    /// No grade or curve is beyond the limits of the mode.
    pub geometry_clean: bool,
    pub warning_count: u32,
}

/// Builds a line through `anchors`, all of which get a stop. `component` is the result of
/// `compute_surface_scc_mask`, computed here if missing. `catchment` is the demand per node.
/// `None` if the points are too close, not connected, or too far apart in one direction.
pub fn precompute_auto_spaced_line(
    world: &CityWorld,
    mode: TransitMode,
    anchors: &[MetersXY],
    component: Option<&[bool]>,
    catchment: Option<&[f32]>,
) -> Option<PrecomputedLineTemplate> {
    if anchors.len() < 2 {
        return None;
    }
    if mode == TransitMode::Metro {
        return metro_line(world, anchors);
    }
    match component {
        Some(component) => surface_line(world, mode, anchors, component, catchment),
        None => {
            let component = main_component(world, surface_access());
            surface_line(world, mode, anchors, &component, catchment)
        }
    }
}

/// Usual distance between stops.
fn stop_spacing_m(mode: TransitMode) -> f32 {
    match mode {
        TransitMode::Bus => 360.0,
        TransitMode::Tram => 430.0,
        TransitMode::Brt => 520.0,
        TransitMode::Metro => 850.0,
    }
}

fn metro_line(world: &CityWorld, anchors: &[MetersXY]) -> Option<PrecomputedLineTemplate> {
    let spec = TransitMode::Metro.spec();
    let mut stops = metro_stops(anchors);
    if stops.len() < 2 {
        return None;
    }
    smooth_bends(&mut stops, spec.min_curve_radius_m);
    let stop_xy: Vec<MetersXY> = stops.into_iter().map(|stop| stop.xy).collect();
    let access = access_of(TransitMode::Metro);
    let stop_nodes: Vec<NodeId> = stop_xy
        .iter()
        .map(|&xy| snap(world, xy, access, None, false))
        .collect();
    let radii = stop_xy
        .windows(3)
        .filter_map(|w| curve_radius_m(w[0], w[1], w[2]));
    let min_curve_radius_m = radii.fold(f32::INFINITY, f32::min);
    let geometry_clean = min_curve_radius_m >= spec.min_curve_radius_m - 1.0;
    Some(PrecomputedLineTemplate {
        mode: TransitMode::Metro,
        length_m: stop_xy.windows(2).map(|w| w[0].distance_to(w[1])).sum(),
        reverse_stop_nodes: stop_nodes.iter().rev().copied().collect(),
        stop_xy,
        stop_nodes,
        forward_edges: Vec::new(),
        reverse_edges: Vec::new(),
        max_grade_pct: 3.5,
        min_curve_radius_m,
        geometry_clean,
        warning_count: u32::from(!geometry_clean),
    })
}

#[derive(Clone, Copy)]
struct MetroStop {
    xy: MetersXY,
    /// One of the given points, which must not move.
    fixed: bool,
}

/// Stops on straight lines between the anchors.
fn metro_stops(anchors: &[MetersXY]) -> Vec<MetroStop> {
    let mut stops: Vec<MetroStop> = Vec::new();
    for pair in anchors.windows(2) {
        let (from, to) = (pair[0], pair[1]);
        let length = from.distance_to(to);
        if length < 120.0 {
            continue;
        }
        if stops.is_empty() {
            stops.push(MetroStop {
                xy: from,
                fixed: true,
            });
        }
        let sections = (length / stop_spacing_m(TransitMode::Metro))
            .round()
            .clamp(1.0, 10.0);
        for section in 1..=sections as usize {
            let share = section as f32 / sections;
            let stop = MetroStop {
                xy: MetersXY::new(
                    from.x + share * (to.x - from.x),
                    from.y + share * (to.y - from.y),
                ),
                fixed: section == sections as usize,
            };
            let Some(last) = stops.last_mut() else {
                continue;
            };
            let gap = last.xy.distance_to(stop.xy);
            if stop.fixed && !last.fixed && gap < 180.0 {
                *last = stop;
            } else if stop.fixed || gap >= 350.0 {
                stops.push(stop);
            }
        }
    }
    stops
}

/// Moves stops towards their neighbours where the tunnel would bend too sharply.
fn smooth_bends(stops: &mut Vec<MetroStop>, min_radius_m: f32) {
    for _ in 0..2 {
        let mut smoothed = stops.clone();
        for (i, w) in stops.windows(3).enumerate().filter(|(_, w)| !w[1].fixed) {
            let [a, b, c] = [w[0].xy, w[1].xy, w[2].xy];
            if curve_radius_m(a, b, c).is_some_and(|radius| radius < min_radius_m) {
                smoothed[i + 1].xy = MetersXY::new(
                    0.25 * a.x + 0.50 * b.x + 0.25 * c.x,
                    0.25 * a.y + 0.50 * b.y + 0.25 * c.y,
                );
            }
        }
        *stops = smoothed;
    }
}

/// Radius of an arc at `b` that starts and ends halfway to the nearer neighbour. `None` if the
/// line is straight or the points coincide.
fn curve_radius_m(a: MetersXY, b: MetersXY, c: MetersXY) -> Option<f32> {
    let (ux, uy) = (b.x - a.x, b.y - a.y);
    let (vx, vy) = (c.x - b.x, c.y - b.y);
    let before = (ux * ux + uy * uy).sqrt();
    let after = (vx * vx + vy * vy).sqrt();
    if before <= 1.0 || after <= 1.0 {
        return None;
    }
    let cos = ((ux * vx + uy * vy) / (before * after)).clamp(-1.0, 1.0);
    let half = 0.5 * before.min(after);
    (cos < 0.9999).then(|| half * ((1.0 + cos).max(0.0) / (1.0 - cos).max(1e-6)).sqrt())
}

/// A node on the way of a line.
#[derive(Clone, Copy)]
struct Waypoint {
    node: NodeId,
    distance_m: f32,
    anchor: bool,
}

fn surface_line(
    world: &CityWorld,
    mode: TransitMode,
    anchors: &[MetersXY],
    component: &[bool],
    catchment: Option<&[f32]>,
) -> Option<PrecomputedLineTemplate> {
    let graph = &world.graph;
    let spec = mode.spec();
    let access = surface_access();
    let mut anchor_nodes: Vec<NodeId> = anchors
        .iter()
        .map(|&xy| snap(world, xy, access, Some(component), true))
        .collect();
    anchor_nodes.dedup();
    if anchor_nodes.len() < 2 {
        return None;
    }
    let forward = route_surface_edges(world, mode, &anchor_nodes)?;
    if forward.is_empty() {
        return None;
    }
    let way = waypoints(graph, &forward, &anchor_nodes);
    let length_m = way.last()?.distance_m;
    let stop_nodes = place_stops(graph, &forward, &way, mode, &spec, catchment);
    let stop_xy: Vec<MetersXY> = stop_nodes
        .iter()
        .map(|n| graph.node_xy[n.as_usize()])
        .collect();

    let reverse = way_back(world, mode, &forward, &way)?;
    let reverse_length_m: f32 = reverse
        .iter()
        .map(|e| graph.edge_length_m[e.as_usize()])
        .sum();
    // One direction with a long detour is of little use.
    if reverse_length_m > length_m * 1.65 || length_m > reverse_length_m * 1.65 {
        return None;
    }
    let reverse_stop_nodes = opposite_stops(graph, &reverse, &stop_nodes)?;

    let all_edges = forward.iter().chain(&reverse).map(|edge| edge.as_usize());
    let max_grade_pct = all_edges
        .map(|e| graph.edge_max_grade_pct[e])
        .fold(0.0, f32::max);
    let min_curve_radius_m = [&forward, &reverse]
        .map(|edges| tightest_curve_m(world, edges))
        .into_iter()
        .fold(f32::INFINITY, f32::min);
    let narrow = |edge: &&EdgeId| graph.edge_width_m[edge.as_usize()] < spec.min_road_width_m;
    let often_narrow = forward.iter().filter(narrow).count() > (forward.len() / 3).max(2);
    let tight = min_curve_radius_m < spec.min_curve_radius_m;
    Some(PrecomputedLineTemplate {
        mode,
        stop_xy,
        stop_nodes,
        reverse_stop_nodes,
        forward_edges: forward,
        reverse_edges: reverse,
        length_m,
        max_grade_pct,
        min_curve_radius_m,
        geometry_clean: max_grade_pct <= spec.max_grade_pct + 0.05
            && min_curve_radius_m >= surface_hard_curve_error_radius_m(mode),
        warning_count: u32::from(tight) + u32::from(often_narrow),
    })
}

fn waypoints(graph: &RoadGraph, route: &[EdgeId], anchors: &[NodeId]) -> Vec<Waypoint> {
    let mut remaining = anchors[1..].iter().peekable();
    let mut distance_m = 0.0;
    let mut way = vec![Waypoint {
        node: graph.edge_sources[route[0].as_usize()],
        distance_m,
        anchor: true,
    }];
    for edge in route {
        distance_m += graph.edge_length_m[edge.as_usize()];
        let node = graph.edge_targets[edge.as_usize()];
        way.push(Waypoint {
            node,
            distance_m,
            anchor: remaining.next_if_eq(&&node).is_some(),
        });
    }
    if let Some(last) = way.last_mut() {
        last.anchor = true;
    }
    way
}

/// Both directions use the streets before and after waypoint `i`, so one place serves both.
fn serves_both_directions(graph: &RoadGraph, route: &[EdgeId], i: usize) -> bool {
    let two_way = |edge: EdgeId| graph.edge_twins[edge.as_usize()].is_valid();
    i > 0 && i < route.len() && two_way(route[i - 1]) && two_way(route[i])
}

/// A stop at every anchor and evenly spaced ones in between, each at the best node nearby.
fn place_stops(
    graph: &RoadGraph,
    route: &[EdgeId],
    way: &[Waypoint],
    mode: TransitMode,
    spec: &ModeSpec,
    catchment: Option<&[f32]>,
) -> Vec<NodeId> {
    let access = surface_access();
    let quality = |i: usize| -> f32 {
        let node = way[i].node;
        let demand = catchment
            .and_then(|c| c.get(node.as_usize()).copied())
            .unwrap_or(0.0);
        let streets = graph.outgoing_edge_range(node);
        let streets = streets
            .filter(|&e| graph.edge_access[e].intersects(access))
            .count();
        let both = if serves_both_directions(graph, route, i) {
            2500.0
        } else {
            0.0
        };
        demand + streets as f32 * 30.0 + both
    };
    let position = |node: NodeId| graph.node_xy[node.as_usize()];
    let anchors: Vec<usize> = (0..way.len()).filter(|&i| way[i].anchor).collect();
    let mut stops = vec![way[0].node];
    for section in anchors.windows(2) {
        let (from, to) = (section[0], section[1]);
        let start_m = way[from].distance_m;
        let length_m = way[to].distance_m - start_m;
        let end = way[to].node;
        let gaps = (length_m / stop_spacing_m(mode)).round().max(1.0);
        let gap_m = length_m / gaps;
        let search_m = (gap_m * 0.28).min(110.0);
        for k in 1..gaps as usize {
            let ideal_m = start_m + k as f32 * gap_m;
            let nearby = (from + 1..to)
                .map(|i| (i, (way[i].distance_m - ideal_m).abs()))
                .filter(|&(_, off_m)| off_m <= search_m)
                .map(|(i, off_m)| (i, quality(i) - off_m * 0.15));
            let best = nearby.reduce(|best, next| if next.1 > best.1 { next } else { best });
            let Some((best, _)) = best else {
                continue;
            };
            let place = position(way[best].node);
            let after_last = stops
                .last()
                .map_or(f32::INFINITY, |&s| position(s).distance_to(place));
            if after_last >= spec.min_station_spacing_m * 0.72
                && place.distance_to(position(end)) >= spec.min_station_spacing_m * 0.65
            {
                stops.push(way[best].node);
            }
        }
        if stops.last() != Some(&end) {
            stops.push(end);
        }
    }
    stops
}

/// The same streets backwards. Where they are one-way, a new route between the anchors that stays
/// close to them.
fn way_back(
    world: &CityWorld,
    mode: TransitMode,
    route: &[EdgeId],
    way: &[Waypoint],
) -> Option<Vec<EdgeId>> {
    let graph = &world.graph;
    let usable_twin = |edge: &EdgeId| {
        let twin = graph.edge_twins[edge.as_usize()];
        let usable =
            twin.is_valid() && graph.edge_access[twin.as_usize()].intersects(access_of(mode));
        usable.then_some(twin)
    };
    if let Some(same_streets) = route.iter().rev().map(usable_twin).collect() {
        return Some(same_streets);
    }
    // An anchor in a one-way street would force the way back into it.
    let last = way.len() - 1;
    let useful = |&i: &usize| {
        way[i].anchor && (i == 0 || i == last || serves_both_directions(graph, route, i))
    };
    let mut anchors: Vec<NodeId> = (0..way.len())
        .rev()
        .filter(useful)
        .map(|i| way[i].node)
        .collect();
    anchors.dedup();
    if anchors.len() < 2 {
        return None;
    }
    let preferred: HashSet<EdgeId> = route.iter().filter_map(usable_twin).collect();
    route_with_preference(world, mode, &anchors, Some(&preferred)).filter(|back| !back.is_empty())
}

/// Stops of the way back, in its direction, each as close as possible to one of the way out.
/// `None` if passengers would have to look for them.
fn opposite_stops(
    graph: &RoadGraph,
    route: &[EdgeId],
    stops_out: &[NodeId],
) -> Option<Vec<NodeId>> {
    let position = |node: NodeId| graph.node_xy[node.as_usize()];
    let mut way = vec![graph.edge_sources[route[0].as_usize()]];
    way.extend(route.iter().map(|edge| graph.edge_targets[edge.as_usize()]));
    let last = way.len() - 1;
    let mut stops: Vec<NodeId> = Vec::with_capacity(stops_out.len());
    let mut at = 0;
    let (mut total_m, mut farthest_m) = (0.0f32, 0.0f32);
    for (i, &out) in stops_out.iter().enumerate().rev() {
        let xy = position(out);
        at = if i + 1 == stops_out.len() {
            0
        } else if i == 0 {
            last
        } else {
            let distance2 = |&j: &usize| position(way[j]).distance_sq(xy);
            (at..=last)
                .find(|&j| way[j] == out)
                .or_else(|| (at..=last).min_by(|a, b| distance2(a).total_cmp(&distance2(b))))?
        };
        let apart_m = position(way[at]).distance_to(xy);
        farthest_m = farthest_m.max(apart_m);
        total_m += apart_m;
        if stops.last() != Some(&way[at]) {
            stops.push(way[at]);
        }
    }
    let mean_m = total_m / stops_out.len() as f32;
    (stops.len() >= 2 && farthest_m <= 380.0 && mean_m <= 190.0).then_some(stops)
}

fn tightest_curve_m(world: &CityWorld, route: &[EdgeId]) -> f32 {
    let mut line: Vec<MetersXY> = Vec::new();
    for &edge in route {
        // The first point of an edge is the last one of the edge before.
        let known = usize::from(!line.is_empty());
        line.extend(world.geometry.edge_points(edge).iter().skip(known));
    }
    min_surface_chord_radius_m(&line, 30.0).0
}
