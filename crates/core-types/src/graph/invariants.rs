//! Checks that a graph from a file or from the import does not contradict itself.

use super::{EdgeGeometry, RoadGraph};
use crate::error::CoreError;
use crate::ids::EdgeId;

fn ensure(valid: bool, problem: impl FnOnce() -> String) -> Result<(), CoreError> {
    if valid {
        Ok(())
    } else {
        Err(CoreError::GraphInvariant(problem()))
    }
}

/// Checks the starts of consecutive ranges that together cover `total` entries.
fn check_offsets(
    offsets: &[u32],
    ranges: usize,
    total: usize,
    what: &str,
) -> Result<(), CoreError> {
    let covers_all = offsets.len() == ranges + 1
        && offsets[0] == 0
        && offsets[ranges] as usize == total
        && offsets.is_sorted();
    ensure(covers_all, || {
        format!("offsets of the {what} do not cover all {total} of them")
    })
}

impl RoadGraph {
    /// Checks that all arrays have the right length and all indices refer to something.
    pub fn validate_invariants(&self, geom: &EdgeGeometry) -> Result<(), CoreError> {
        self.check_lengths(geom)?;
        check_offsets(
            &self.node_offsets,
            self.num_nodes(),
            self.num_edges(),
            "edges",
        )?;
        check_offsets(
            &geom.point_offsets,
            self.num_edges(),
            geom.points_xy.len(),
            "points",
        )?;
        for node in 0..self.num_nodes() {
            let xy = self.node_xy[node];
            let finite = xy.x.is_finite() && xy.y.is_finite() && self.node_elev_m[node].is_finite();
            ensure(finite, || format!("node {node} has no valid position"))?;
            let edges = self.node_offsets[node] as usize..self.node_offsets[node + 1] as usize;
            let own = self.edge_sources[edges]
                .iter()
                .all(|source| source.as_usize() == node);
            ensure(own, || {
                format!("an edge of node {node} starts somewhere else")
            })?;
        }
        for edge in 0..self.num_edges() {
            self.check_edge(geom, edge)?;
        }
        self.check_turn_restrictions()
    }

    fn check_lengths(&self, geom: &EdgeGeometry) -> Result<(), CoreError> {
        let nodes = [self.node_elev_m.len(), self.node_flags.len()];
        let edges = [
            self.edge_sources.len(),
            self.edge_twins.len(),
            self.edge_length_m.len(),
            self.edge_lanes.len(),
            self.edge_max_speed_mps.len(),
            self.edge_grade_pct.len(),
            self.edge_max_grade_pct.len(),
            self.edge_road_class.len(),
            self.edge_access.len(),
            self.edge_osm_layer.len(),
            self.edge_flags.len(),
            self.edge_green_ratio.len(),
            self.edge_width_m.len(),
            geom.edge_name_idx.len(),
        ];
        let complete = nodes.iter().all(|&len| len == self.num_nodes())
            && edges.iter().all(|&len| len == self.num_edges())
            && geom.points_elev_m.len() == geom.points_xy.len();
        ensure(complete, || {
            "the arrays of the graph have different lengths".into()
        })
    }

    fn check_edge(&self, geom: &EdgeGeometry, edge: usize) -> Result<(), CoreError> {
        let target = self.edge_targets[edge].as_usize();
        ensure(target < self.num_nodes(), || {
            format!("edge {edge} leads to unknown node {target}")
        })?;
        let length = self.edge_length_m[edge];
        ensure(length > 0.0 && length.is_finite(), || {
            format!("edge {edge} is {length} m long")
        })?;
        let points = geom.point_offsets[edge + 1] - geom.point_offsets[edge];
        ensure(points >= 2, || format!("edge {edge} has {points} points"))?;
        let name = geom.edge_name_idx[edge];
        let known_name = name == u32::MAX || (name as usize) < geom.name_table.len();
        ensure(known_name, || {
            format!("edge {edge} has unknown name {name}")
        })?;

        let twin = self.edge_twins[edge];
        if !twin.is_valid() {
            return Ok(());
        }
        let t = twin.as_usize();
        let opposite = t < self.num_edges()
            && self.edge_twins[t] == EdgeId::new(edge as u32)
            && self.edge_sources[t] == self.edge_targets[edge]
            && self.edge_targets[t] == self.edge_sources[edge];
        ensure(opposite, || {
            format!("edges {edge} and {t} are not opposite directions of a street")
        })
    }

    fn check_turn_restrictions(&self) -> Result<(), CoreError> {
        let known = |edge: EdgeId| edge.as_usize() < self.num_edges();
        let all_known = self
            .turn_restrictions
            .iter()
            .all(|t| known(t.from_edge) && known(t.to_edge));
        ensure(all_known, || {
            "a turn restriction refers to an unknown edge".into()
        })?;
        ensure(self.turn_restrictions.is_sorted(), || {
            "turn restrictions are not sorted".into()
        })
    }
}
