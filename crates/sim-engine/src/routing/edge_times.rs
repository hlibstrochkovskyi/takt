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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn climbing_costs_time_and_stairs_cost_more_on_a_bike() {
        let mut graph = core_types::synthetic::build_grid_city(3, 120.0).graph;
        graph.edge_grade_pct.fill(0.0);
        graph.edge_length_m.fill(120.0);
        graph.edge_road_class.fill(RoadClass::Residential);
        graph.edge_grade_pct[1] = 6.0;
        graph.edge_road_class[2] = RoadClass::Steps;
        assert_eq!(bike_edge_time_s(&graph, 0, 4.0), 30.0);
        assert_eq!(walk_edge_time_s(&graph, 0, 1.25), 96.0);
        assert!(bike_edge_time_s(&graph, 1, 4.0) > 40.0);
        assert!(walk_edge_time_s(&graph, 1, 1.2) > 110.0);
        assert!(bike_edge_time_s(&graph, 2, 4.0) > 120.0);
    }
}
