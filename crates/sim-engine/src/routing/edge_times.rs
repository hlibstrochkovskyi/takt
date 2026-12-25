use core_types::{RoadClass, RoadGraph};

/// Walking time over an edge. Uphill grades above 2% slow pedestrians down.
#[inline]
pub fn walk_edge_time_s(graph: &RoadGraph, edge: usize, walk_speed_mps: f32) -> f32 {
    let climb = (graph.edge_grade_pct[edge] - 2.0).max(0.0);
    graph.edge_length_m[edge] / walk_speed_mps.max(0.5) * (1.0 + 0.06 * climb)
}

/// Cycling time over an edge. Stairs mean carrying the bike.
#[inline]
pub fn bike_edge_time_s(graph: &RoadGraph, edge: usize, bike_speed_mps: f32) -> f32 {
    let length_m = graph.edge_length_m[edge];
    if graph.edge_road_class[edge] == RoadClass::Steps {
        return length_m / 0.55 + 18.0;
    }
    let climb = (graph.edge_grade_pct[edge] - 2.0).max(0.0);
    length_m / bike_speed_mps.max(1.5) * (1.0 + 0.14 * climb)
}
