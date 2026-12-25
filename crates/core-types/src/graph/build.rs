//! Construction of a road graph from single edges.

use super::{AccessMask, EdgeFlags, EdgeGeometry, NodeFlags, RoadClass, RoadGraph};
use crate::error::CoreError;
use crate::geo::{polyline_length, MetersXY};
use crate::ids::{EdgeId, NodeId};
use std::collections::{BTreeMap, HashMap};

/// Steepest grade that is believed. Steeper ones come from errors in the elevation model.
const MAX_GRADE_PCT: f32 = 35.0;

/// One direction of a street between two junctions.
#[derive(Debug, Clone)]
pub struct RawDirectedEdge {
    pub source: NodeId,
    pub target: NodeId,
    /// A straight line between the nodes if there are no points.
    pub points_xy: Vec<MetersXY>,
    pub points_elev_m: Vec<f32>,
    pub lanes: u8,
    pub max_speed_mps: f32,
    pub road_class: RoadClass,
    pub access: AccessMask,
    pub osm_layer: i8,
    pub flags: EdgeFlags,
    pub width_m: f32,
    pub name: Option<String>,
    /// The same for both directions of a street.
    pub pair_id: Option<u64>,
    /// Way, segment and direction. Makes the order of parallel edges the same in every import.
    pub sort_key: (i64, u32, u8),
}

impl RawDirectedEdge {
    /// Order of the edges in a finished graph.
    pub fn graph_order(&self, other: &Self) -> std::cmp::Ordering {
        let key = |e: &Self| (e.source, e.target, e.road_class, e.sort_key, e.pair_id);
        key(self).cmp(&key(other))
    }
}

/// Builds a graph from its nodes and edges, with grades and the timing of the signals.
pub fn build_csr_graph(
    node_xy: Vec<MetersXY>,
    node_elev_m: Vec<f32>,
    node_flags: Vec<NodeFlags>,
    mut raw_edges: Vec<RawDirectedEdge>,
) -> Result<(RoadGraph, EdgeGeometry), CoreError> {
    let nodes = node_xy.len();
    if node_elev_m.len() != nodes || node_flags.len() != nodes {
        return Err(invalid("nodes without elevation or flags"));
    }
    if raw_edges
        .iter()
        .any(|e| e.source.as_usize().max(e.target.as_usize()) >= nodes)
    {
        return Err(invalid("an edge refers to an unknown node"));
    }
    raw_edges.sort_by(RawDirectedEdge::graph_order);

    let mut graph = RoadGraph {
        node_offsets: offsets_by_source(nodes, &raw_edges)?,
        edge_twins: twins(&raw_edges),
        edge_green_ratio: vec![1.0; raw_edges.len()],
        node_xy,
        node_elev_m,
        node_flags,
        ..RoadGraph::default()
    };
    let mut geometry = EdgeGeometry {
        point_offsets: vec![0],
        ..EdgeGeometry::default()
    };
    let mut names = HashMap::new();
    for edge in raw_edges {
        append_edge(&mut graph, &mut geometry, &mut names, edge)?;
    }
    crate::junction::assign_signal_timing(&mut graph);
    graph.validate_invariants(&geometry)?;
    Ok((graph, geometry))
}

fn invalid(problem: &str) -> CoreError {
    CoreError::GraphInvariant(problem.into())
}

/// Indices have 32 bits, and the largest one means "none".
fn index(count: usize) -> Result<u32, CoreError> {
    let index = u32::try_from(count).ok().filter(|&i| i < u32::MAX);
    index.ok_or_else(|| invalid("the road graph is too large"))
}

fn offsets_by_source(nodes: usize, edges: &[RawDirectedEdge]) -> Result<Vec<u32>, CoreError> {
    index(edges.len())?;
    let mut offsets = vec![0u32; nodes + 1];
    for edge in edges {
        offsets[edge.source.as_usize() + 1] += 1;
    }
    for node in 0..nodes {
        offsets[node + 1] += offsets[node];
    }
    Ok(offsets)
}

/// The opposite direction of each edge.
fn twins(edges: &[RawDirectedEdge]) -> Vec<EdgeId> {
    let mut twins = vec![EdgeId::INVALID; edges.len()];
    let mut unmatched: BTreeMap<u64, usize> = BTreeMap::new();
    for (i, edge) in edges.iter().enumerate() {
        let Some(pair) = edge.pair_id else { continue };
        let Some(other) = unmatched.remove(&pair) else {
            unmatched.insert(pair, i);
            continue;
        };
        if edges[other].source == edge.target && edges[other].target == edge.source {
            twins[i] = EdgeId::new(other as u32);
            twins[other] = EdgeId::new(i as u32);
        }
    }
    twins
}

fn append_edge(
    graph: &mut RoadGraph,
    geometry: &mut EdgeGeometry,
    names: &mut HashMap<String, u32>,
    mut edge: RawDirectedEdge,
) -> Result<(), CoreError> {
    if edge.points_xy.is_empty() && edge.points_elev_m.is_empty() {
        let ends = [edge.source.as_usize(), edge.target.as_usize()];
        edge.points_xy = ends.map(|n| graph.node_xy[n]).to_vec();
        edge.points_elev_m = ends.map(|n| graph.node_elev_m[n]).to_vec();
    }
    if edge.points_xy.len() < 2 || edge.points_xy.len() != edge.points_elev_m.len() {
        return Err(invalid(
            "an edge has too few points or points without elevation",
        ));
    }

    let length_m = polyline_length(&edge.points_xy).max(0.5);
    let grade_pct = mean_grade_pct(&edge.points_elev_m, length_m);
    let steepest_pct = steepest_grade_pct(&edge.points_xy, &edge.points_elev_m);
    graph.edge_sources.push(edge.source);
    graph.edge_targets.push(edge.target);
    graph.edge_length_m.push(length_m);
    graph.edge_lanes.push(edge.lanes);
    graph.edge_max_speed_mps.push(edge.max_speed_mps.max(0.5));
    graph.edge_grade_pct.push(grade_pct);
    graph
        .edge_max_grade_pct
        .push(steepest_pct.max(grade_pct.abs()).min(MAX_GRADE_PCT));
    graph.edge_road_class.push(edge.road_class);
    graph.edge_access.push(edge.access);
    graph.edge_osm_layer.push(edge.osm_layer);
    graph.edge_flags.push(edge.flags);
    graph.edge_width_m.push(edge.width_m.max(1.0));

    let name = match edge.name.filter(|name| !name.is_empty()) {
        Some(name) => *names.entry(name).or_insert_with_key(|name| {
            geometry.name_table.push(name.clone());
            geometry.name_table.len() as u32 - 1
        }),
        None => u32::MAX,
    };
    geometry.edge_name_idx.push(name);
    geometry.points_xy.extend(edge.points_xy);
    geometry.points_elev_m.extend(edge.points_elev_m);
    geometry
        .point_offsets
        .push(index(geometry.points_xy.len())?);
    Ok(())
}

/// Grade between the ends of an edge. The elevation model has cells of about 30 m, so that the
/// difference along a shorter edge is mostly noise and counts as if it was spread over a cell.
fn mean_grade_pct(elevations: &[f32], length_m: f32) -> f32 {
    let climb = elevations[elevations.len() - 1] - elevations[0];
    let distance = length_m.max(if climb.abs() < 1.2 { 30.0 } else { 15.0 });
    (climb / distance * 100.0).clamp(-MAX_GRADE_PCT, MAX_GRADE_PCT)
}

/// Steepest part of an edge, measured over at least 35 m because of the noise in the elevation
/// model. Scanning from both ends gives both directions of a street the same value.
fn steepest_grade_pct(points: &[MetersXY], elevations: &[f32]) -> f32 {
    let forward = points.iter().copied().zip(elevations.iter().copied());
    steepest_part_pct(forward.clone()).max(steepest_part_pct(forward.rev()))
}

fn steepest_part_pct(mut points: impl ExactSizeIterator<Item = (MetersXY, f32)>) -> f32 {
    let Some((mut last_xy, mut start_elevation)) = points.next() else {
        return 0.0;
    };
    let mut steepest = 0.0f32;
    let mut distance = 0.0f32;
    while let Some((xy, elevation)) = points.next() {
        distance += last_xy.distance_to(xy);
        last_xy = xy;
        let grade = |over_m: f32| ((elevation - start_elevation) / over_m * 100.0).abs();
        if distance >= 35.0 {
            steepest = steepest.max(grade(distance));
            distance = 0.0;
            start_elevation = elevation;
        } else if points.len() == 0 && distance >= 18.0 {
            steepest = steepest.max(grade(distance.max(30.0)));
        }
    }
    steepest
}
