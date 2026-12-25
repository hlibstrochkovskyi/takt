use crate::error::CoreError;
use crate::geo::{polyline_length, turn_deflection_rad, MetersXY};
use crate::ids::{EdgeId, NodeId};
use bitflags::bitflags;
use serde::{Deserialize, Serialize};
use std::ops::Range;

bitflags! {
    /// Mode access bitmask stored on every directed road edge.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
    pub struct AccessMask: u8 {
        const CAR  = 0b0000_0001;
        const BUS  = 0b0000_0010;
        const TRAM = 0b0000_0100;
        const WALK = 0b0000_1000;
    }
}

bitflags! {
    /// Structural and operational flags on directed road edges.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
    pub struct EdgeFlags: u16 {
        const BRIDGE         = 0b0000_0001;
        const TUNNEL         = 0b0000_0010;
        const ONEWAY         = 0b0000_0000_0100;
        const ROUNDABOUT     = 0b0000_0000_1000;
        const BUS_LANE       = 0b0000_0001_0000;
        const TRAM_TRACK     = 0b0000_0010_0000;
        const SIGNALIZED_END = 0b0000_0100_0000;
    }
}

bitflags! {
    /// Flags on road graph intersection nodes.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
    pub struct NodeFlags: u8 {
        const SIGNALIZED = 0b0000_0001;
        const GATEWAY    = 0b0000_0010;
        const ROUNDABOUT = 0b0000_0100;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum RoadClass {
    Motorway = 0,
    Trunk = 1,
    Primary = 2,
    Secondary = 3,
    Tertiary = 4,
    Residential = 5,
    LivingStreet = 6,
    Service = 7,
    Footway = 8,
    Steps = 9,
    Track = 10,
}

impl RoadClass {
    /// Default free-flow speed in km/h when OSM `maxspeed` is missing.
    pub const fn default_speed_kmh(self) -> f32 {
        match self {
            Self::Motorway => 100.0,
            Self::Trunk => 80.0,
            Self::Primary => 50.0,
            Self::Secondary => 50.0,
            Self::Tertiary => 40.0,
            Self::Residential => 30.0,
            Self::LivingStreet => 15.0,
            Self::Service => 20.0,
            Self::Footway | Self::Steps | Self::Track => 5.0,
        }
    }

    /// Default directional lanes when OSM `lanes` is missing.
    pub const fn default_lanes_per_dir(self) -> u8 {
        match self {
            Self::Motorway => 3,
            Self::Trunk => 2,
            Self::Primary => 2,
            Self::Secondary => 2,
            Self::Tertiary => 1,
            Self::Residential | Self::LivingStreet | Self::Service => 1,
            Self::Footway | Self::Steps | Self::Track => 0,
        }
    }

    /// Default carriageway width per direction in meters when OSM `width` is missing.
    pub const fn default_width_m(self, lanes: u8) -> f32 {
        let lane_w = match self {
            Self::Motorway | Self::Trunk => 3.6,
            Self::Primary | Self::Secondary => 3.3,
            Self::Tertiary => 3.1,
            Self::Residential | Self::LivingStreet | Self::Service => 2.9,
            Self::Footway | Self::Steps | Self::Track => 2.5,
        };
        if lanes == 0 {
            lane_w
        } else {
            (lanes as f32) * lane_w
        }
    }

    /// Nominal per-lane saturation flow capacity in vehicles/hour (before signal green split).
    pub const fn lane_capacity_vph(self) -> f32 {
        match self {
            Self::Motorway => 2000.0,
            Self::Trunk => 1800.0,
            Self::Primary => 1500.0,
            Self::Secondary => 1300.0,
            Self::Tertiary => 1100.0,
            Self::Residential | Self::Service => 800.0,
            Self::LivingStreet => 400.0,
            Self::Footway | Self::Steps | Self::Track => 0.0,
        }
    }

    pub const fn is_major(self) -> bool {
        matches!(
            self,
            Self::Motorway | Self::Trunk | Self::Primary | Self::Secondary
        )
    }

    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Motorway),
            1 => Some(Self::Trunk),
            2 => Some(Self::Primary),
            3 => Some(Self::Secondary),
            4 => Some(Self::Tertiary),
            5 => Some(Self::Residential),
            6 => Some(Self::LivingStreet),
            7 => Some(Self::Service),
            8 => Some(Self::Footway),
            9 => Some(Self::Steps),
            10 => Some(Self::Track),
            _ => None,
        }
    }
}

/// Prohibited turn pair `(from_edge -> to_edge)` stored sorted for binary search.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct TurnRestriction {
    pub from_edge: EdgeId,
    pub to_edge: EdgeId,
}

/// Hot-path directed CSR road graph stored strictly in Structure-of-Arrays (SoA).
/// Polyline geometry and street names live separately in `EdgeGeometry` so routing
/// and queue simulation keep L1/L2 cache density maximal.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RoadGraph {
    // Node arrays (length = num_nodes, except node_offsets = num_nodes + 1)
    pub node_offsets: Vec<u32>,
    pub node_xy: Vec<MetersXY>,
    pub node_elev_m: Vec<f32>,
    pub node_flags: Vec<NodeFlags>,

    // Edge arrays (length = num_edges)
    pub edge_sources: Vec<NodeId>,
    pub edge_targets: Vec<NodeId>,
    /// Opposite directed edge for two-way roads, or `EdgeId::INVALID` if one-way.
    pub edge_twins: Vec<EdgeId>,
    pub edge_length_m: Vec<f32>,
    pub edge_lanes: Vec<u8>,
    pub edge_max_speed_mps: Vec<f32>,
    /// Signed average longitudinal grade `(elev_target - elev_source) / length * 100`.
    pub edge_grade_pct: Vec<f32>,
    /// Maximum absolute segment grade along the polyline in percent (for tram/metro checks).
    pub edge_max_grade_pct: Vec<f32>,
    pub edge_road_class: Vec<RoadClass>,
    pub edge_access: Vec<AccessMask>,
    pub edge_osm_layer: Vec<i8>,
    pub edge_flags: Vec<EdgeFlags>,
    /// Signal green-time ratio at target intersection (`1.0` if unsignalized).
    pub edge_green_ratio: Vec<f32>,
    pub edge_width_m: Vec<f32>,

    /// Sorted list of forbidden turns.
    pub turn_restrictions: Vec<TurnRestriction>,
}

/// Cold-path display & geometric detail separated from `RoadGraph`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct EdgeGeometry {
    /// Prefix sums into `points_xy` / `points_elev_m` (length = num_edges + 1).
    pub point_offsets: Vec<u32>,
    pub points_xy: Vec<MetersXY>,
    pub points_elev_m: Vec<f32>,
    /// Interned street name table to avoid per-edge heap allocations.
    pub name_table: Vec<String>,
    /// Index into `name_table`, or `u32::MAX` if unnamed.
    pub edge_name_idx: Vec<u32>,
}

impl RoadGraph {
    #[inline]
    pub fn num_nodes(&self) -> usize {
        self.node_xy.len()
    }

    #[inline]
    pub fn num_edges(&self) -> usize {
        self.edge_targets.len()
    }

    #[inline]
    pub fn outgoing_edge_range(&self, node: NodeId) -> Range<usize> {
        let i = node.as_usize();
        let start = self.node_offsets[i] as usize;
        let end = self.node_offsets[i + 1] as usize;
        start..end
    }

    #[inline]
    pub fn is_turn_forbidden(&self, from: EdgeId, to: EdgeId) -> bool {
        self.turn_restrictions
            .binary_search(&TurnRestriction {
                from_edge: from,
                to_edge: to,
            })
            .is_ok()
    }

    /// Effective outflow capacity of an edge in vehicles per second, accounting
    /// for signalized intersection green-time share.
    #[inline]
    pub fn edge_outflow_capacity_vps(&self, edge: EdgeId) -> f32 {
        let i = edge.as_usize();
        let lanes = self.edge_lanes[i] as f32;
        if lanes <= 0.0 || !self.edge_access[i].contains(AccessMask::CAR) {
            return 0.0;
        }
        let base_vph = self.edge_road_class[i].lane_capacity_vph() * lanes;
        (base_vph * self.edge_green_ratio[i]) / 3600.0
    }

    /// Free-flow travel time in seconds for cars (with uphill grade penalty).
    #[inline]
    pub fn free_flow_time_s(&self, edge: EdgeId) -> f32 {
        let i = edge.as_usize();
        let speed = self.edge_max_speed_mps[i].max(0.5);
        // Gentle uphill penalty above 3% grade
        let grade = self.edge_grade_pct[i];
        let grade_factor = if grade > 3.0 {
            1.0 + 0.04 * (grade - 3.0)
        } else {
            1.0
        };
        (self.edge_length_m[i] / speed) * grade_factor
    }

    /// Validates all CSR and SoA structural invariants.
    pub fn validate_invariants(&self, geom: &EdgeGeometry) -> Result<(), CoreError> {
        let n = self.num_nodes();
        let m = self.num_edges();

        if self.node_offsets.len() != n + 1 {
            return Err(CoreError::GraphInvariant(format!(
                "node_offsets len {} != num_nodes + 1 ({})",
                self.node_offsets.len(),
                n + 1
            )));
        }
        if self.node_offsets[0] != 0 {
            return Err(CoreError::GraphInvariant(format!(
                "node_offsets[0] must be 0, got {}",
                self.node_offsets[0]
            )));
        }
        if self.node_elev_m.len() != n || self.node_flags.len() != n {
            return Err(CoreError::GraphInvariant(
                "node attribute arrays length mismatch".into(),
            ));
        }
        for i in 0..n {
            if !self.node_xy[i].x.is_finite()
                || !self.node_xy[i].y.is_finite()
                || !self.node_elev_m[i].is_finite()
            {
                return Err(CoreError::GraphInvariant(format!(
                    "node {i} has non-finite coordinates or elevation"
                )));
            }
        }
        if *self.node_offsets.last().unwrap_or(&0) as usize != m {
            return Err(CoreError::GraphInvariant(format!(
                "last node_offset {} != num_edges {}",
                self.node_offsets.last().unwrap_or(&0),
                m
            )));
        }

        let same_m = self.edge_sources.len() == m
            && self.edge_twins.len() == m
            && self.edge_length_m.len() == m
            && self.edge_lanes.len() == m
            && self.edge_max_speed_mps.len() == m
            && self.edge_grade_pct.len() == m
            && self.edge_max_grade_pct.len() == m
            && self.edge_road_class.len() == m
            && self.edge_access.len() == m
            && self.edge_osm_layer.len() == m
            && self.edge_flags.len() == m
            && self.edge_green_ratio.len() == m
            && self.edge_width_m.len() == m;
        if !same_m {
            return Err(CoreError::GraphInvariant(
                "edge SoA attribute array length mismatch".into(),
            ));
        }

        if geom.point_offsets.len() != m + 1 || geom.edge_name_idx.len() != m {
            return Err(CoreError::GraphInvariant(
                "EdgeGeometry offsets/names length mismatch".into(),
            ));
        }
        if geom.point_offsets[0] != 0 {
            return Err(CoreError::GraphInvariant(format!(
                "point_offsets[0] must be 0, got {}",
                geom.point_offsets[0]
            )));
        }
        if geom.points_xy.len() != geom.points_elev_m.len() {
            return Err(CoreError::GraphInvariant(
                "EdgeGeometry points_xy/points_elev_m length mismatch".into(),
            ));
        }
        if *geom.point_offsets.last().unwrap_or(&0) as usize != geom.points_xy.len() {
            return Err(CoreError::GraphInvariant(
                "EdgeGeometry last point_offset != points_xy len".into(),
            ));
        }

        // Verify monotonicity and CSR source alignment
        for u in 0..n {
            let start = self.node_offsets[u] as usize;
            let end = self.node_offsets[u + 1] as usize;
            if start > end || end > m {
                return Err(CoreError::GraphInvariant(format!(
                    "non-monotonic node_offsets at node {u}: {start}..{end}"
                )));
            }
            for e in start..end {
                if self.edge_sources[e].as_usize() != u {
                    return Err(CoreError::GraphInvariant(format!(
                        "edge {e} source {} != owning node {u}",
                        self.edge_sources[e].0
                    )));
                }
                if self.edge_targets[e].as_usize() >= n {
                    return Err(CoreError::GraphInvariant(format!(
                        "edge {e} target {} out of bounds {n}",
                        self.edge_targets[e].0
                    )));
                }
                if self.edge_length_m[e] <= 0.0 || !self.edge_length_m[e].is_finite() {
                    return Err(CoreError::GraphInvariant(format!(
                        "edge {e} invalid length {}",
                        self.edge_length_m[e]
                    )));
                }
                let twin = self.edge_twins[e];
                if twin.is_valid() {
                    let ti = twin.as_usize();
                    if ti >= m {
                        return Err(CoreError::GraphInvariant(format!(
                            "edge {e} twin {} out of bounds",
                            twin.0
                        )));
                    }
                    if self.edge_twins[ti] != EdgeId::new(e as u32)
                        || self.edge_sources[ti] != self.edge_targets[e]
                        || self.edge_targets[ti] != self.edge_sources[e]
                    {
                        return Err(CoreError::GraphInvariant(format!(
                            "asymmetric or mismatched twin pair ({e}, {})",
                            twin.0
                        )));
                    }
                }
            }
        }

        // Verify geometry slice bounds and name indices
        for e in 0..m {
            let p0 = geom.point_offsets[e] as usize;
            let p1 = geom.point_offsets[e + 1] as usize;
            if p1 < p0 + 2 || p1 > geom.points_xy.len() {
                return Err(CoreError::GraphInvariant(format!(
                    "edge {e} geometry must have >= 2 points (got {}..{})",
                    p0, p1
                )));
            }
            let nidx = geom.edge_name_idx[e];
            if nidx != u32::MAX && (nidx as usize) >= geom.name_table.len() {
                return Err(CoreError::GraphInvariant(format!(
                    "edge {e} name_idx {nidx} out of bounds ({})",
                    geom.name_table.len()
                )));
            }
        }

        // Verify turn_restrictions are sorted and reference valid edges
        for (i, tr) in self.turn_restrictions.iter().enumerate() {
            if tr.from_edge.as_usize() >= m || tr.to_edge.as_usize() >= m {
                return Err(CoreError::GraphInvariant(format!(
                    "turn restriction {i} references out-of-bounds edge"
                )));
            }
            if i > 0 && self.turn_restrictions[i - 1] > *tr {
                return Err(CoreError::GraphInvariant(
                    "turn_restrictions must be sorted".into(),
                ));
            }
        }

        Ok(())
    }
}

impl EdgeGeometry {
    #[inline]
    pub fn edge_points(&self, edge: EdgeId) -> &[MetersXY] {
        let i = edge.as_usize();
        let start = self.point_offsets[i] as usize;
        let end = self.point_offsets[i + 1] as usize;
        &self.points_xy[start..end]
    }

    #[inline]
    pub fn edge_elevations(&self, edge: EdgeId) -> &[f32] {
        let i = edge.as_usize();
        let start = self.point_offsets[i] as usize;
        let end = self.point_offsets[i + 1] as usize;
        &self.points_elev_m[start..end]
    }

    #[inline]
    pub fn edge_name(&self, edge: EdgeId) -> Option<&str> {
        let idx = self.edge_name_idx[edge.as_usize()];
        if idx == u32::MAX {
            None
        } else {
            self.name_table.get(idx as usize).map(String::as_str)
        }
    }

    /// Computes turn deflection angle in degrees between consecutive edges `from` -> `to`.
    /// Returns `0.0` for straight ahead, `180.0` for U-turn.
    pub fn turn_angle_deg(&self, from: EdgeId, to: EdgeId) -> f32 {
        let pts_a = self.edge_points(from);
        let pts_b = self.edge_points(to);
        if pts_a.len() < 2 || pts_b.len() < 2 {
            return 0.0;
        }
        let a = pts_a[pts_a.len() - 2];
        let b = pts_a[pts_a.len() - 1];
        let c = pts_b[1];
        turn_deflection_rad(a, b, c).to_degrees()
    }
}

/// Input edge record for deterministic CSR construction.
#[derive(Debug, Clone)]
pub struct RawDirectedEdge {
    pub source: NodeId,
    pub target: NodeId,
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
    /// Optional pairing key used during CSR build to link opposite twin edges.
    pub pair_id: Option<u64>,
    /// Canonical tie-breaker `(source_way_id, segment_ordinal, direction)` for deterministic EdgeIds.
    pub sort_key: (i64, u32, u8),
}

/// Direction-independent smoothed maximum absolute segment grade in percent.
/// Computes the max grade over >=35m chords scanning both forward and backward so
/// opposite directions of the same physical street always agree and 30m Terrarium DEM
/// micro-jitter on short OSM intersections does not fabricate false 6–10% cliffs.
fn compute_symmetric_max_grade(pts: &[MetersXY], elevs: &[f32], avg_grade: f32) -> f32 {
    let scan = |rev: bool| -> f32 {
        let mut best = avg_grade.abs();
        let n = pts.len();
        let mut accum_len = 0.0f32;
        let idx = |k: usize| if rev { n - 1 - k } else { k };
        let mut seg_start_elev = elevs[idx(0)];
        for k in 1..n {
            let prev = idx(k - 1);
            let curr = idx(k);
            accum_len += pts[prev].distance_to(pts[curr]);
            if accum_len >= 35.0 {
                let g = ((elevs[curr] - seg_start_elev) / accum_len * 100.0).abs();
                if g > best {
                    best = g;
                }
                accum_len = 0.0;
                seg_start_elev = elevs[curr];
            } else if k == n - 1 && accum_len >= 18.0 {
                let g = ((elevs[curr] - seg_start_elev) / accum_len.max(30.0) * 100.0).abs();
                if g > best {
                    best = g;
                }
            }
        }
        best
    };
    scan(false).max(scan(true))
}

/// Builds a validated Hot/Cold CSR `RoadGraph` and `EdgeGeometry` from nodes and raw edges.
/// Deterministically sorts outgoing edges per node and computes grades, twins, and signal green ratios.
pub fn build_csr_graph(
    node_xy: Vec<MetersXY>,
    node_elev_m: Vec<f32>,
    node_flags: Vec<NodeFlags>,
    mut raw_edges: Vec<RawDirectedEdge>,
) -> Result<(RoadGraph, EdgeGeometry), CoreError> {
    let num_nodes = node_xy.len();
    if num_nodes > u32::MAX as usize - 1 || raw_edges.len() > u32::MAX as usize - 1 {
        return Err(CoreError::GraphInvariant(
            "graph exceeds u32 index capacity".into(),
        ));
    }
    if node_elev_m.len() != num_nodes || node_flags.len() != num_nodes {
        return Err(CoreError::GraphInvariant(
            "node arrays length mismatch in build_csr_graph".into(),
        ));
    }

    // Deterministic sort by (source, target, road_class, canonical sort_key, pair_id)
    raw_edges.sort_by(|a, b| {
        a.source
            .cmp(&b.source)
            .then_with(|| a.target.cmp(&b.target))
            .then_with(|| a.road_class.cmp(&b.road_class))
            .then_with(|| a.sort_key.cmp(&b.sort_key))
            .then_with(|| a.pair_id.cmp(&b.pair_id))
    });

    let num_edges = raw_edges.len();
    let mut node_offsets = vec![0u32; num_nodes + 1];
    for e in &raw_edges {
        if e.source.as_usize() >= num_nodes || e.target.as_usize() >= num_nodes {
            return Err(CoreError::GraphInvariant(
                "raw edge references out-of-bounds node".into(),
            ));
        }
        node_offsets[e.source.as_usize() + 1] = node_offsets[e.source.as_usize() + 1]
            .checked_add(1)
            .ok_or_else(|| CoreError::GraphInvariant("node_offsets overflow".into()))?;
    }
    for i in 1..=num_nodes {
        node_offsets[i] = node_offsets[i]
            .checked_add(node_offsets[i - 1])
            .ok_or_else(|| CoreError::GraphInvariant("node_offsets prefix sum overflow".into()))?;
    }

    let mut edge_sources = Vec::with_capacity(num_edges);
    let mut edge_targets = Vec::with_capacity(num_edges);
    let mut edge_twins = vec![EdgeId::INVALID; num_edges];
    let mut edge_length_m = Vec::with_capacity(num_edges);
    let mut edge_lanes = Vec::with_capacity(num_edges);
    let mut edge_max_speed_mps = Vec::with_capacity(num_edges);
    let mut edge_grade_pct = Vec::with_capacity(num_edges);
    let mut edge_max_grade_pct = Vec::with_capacity(num_edges);
    let mut edge_road_class = Vec::with_capacity(num_edges);
    let mut edge_access = Vec::with_capacity(num_edges);
    let mut edge_osm_layer = Vec::with_capacity(num_edges);
    let mut edge_flags = Vec::with_capacity(num_edges);
    let mut edge_green_ratio = vec![1.0f32; num_edges];
    let mut edge_width_m = Vec::with_capacity(num_edges);

    let mut point_offsets = Vec::with_capacity(num_edges + 1);
    let mut points_xy = Vec::new();
    let mut points_elev_m = Vec::new();
    let mut name_table: Vec<String> = Vec::new();
    let mut name_index: std::collections::BTreeMap<String, u32> = std::collections::BTreeMap::new();
    let mut edge_name_idx = Vec::with_capacity(num_edges);

    // Track pair_id -> first EdgeId to link opposite twins deterministically
    let mut pair_map: std::collections::BTreeMap<u64, EdgeId> = std::collections::BTreeMap::new();

    for (idx, e) in raw_edges.into_iter().enumerate() {
        let edge_id = EdgeId::new(idx as u32);
        let (pts, elevs) = if e.points_xy.is_empty() && e.points_elev_m.is_empty() {
            (
                vec![node_xy[e.source.as_usize()], node_xy[e.target.as_usize()]],
                vec![
                    node_elev_m[e.source.as_usize()],
                    node_elev_m[e.target.as_usize()],
                ],
            )
        } else if e.points_xy.len() < 2 || e.points_xy.len() != e.points_elev_m.len() {
            return Err(CoreError::GraphInvariant(format!(
                "edge {idx} mismatched polyline points ({}) vs elevations ({})",
                e.points_xy.len(),
                e.points_elev_m.len()
            )));
        } else {
            (e.points_xy, e.points_elev_m)
        };

        let len = polyline_length(&pts).max(0.5);
        let dz = elevs[elevs.len() - 1] - elevs[0];
        // Attenuate sub-pixel (~30m) DEM building/DSM noise on short intersection segments (< 30m)
        let eff_grade_span = if dz.abs() < 1.2 {
            len.max(30.0)
        } else {
            len.max(15.0)
        };
        let avg_grade = ((dz / eff_grade_span) * 100.0).clamp(-35.0, 35.0);
        let max_grade = compute_symmetric_max_grade(&pts, &elevs, avg_grade).clamp(0.0, 35.0);

        if let Some(pid) = e.pair_id {
            if let Some(other_id) = pair_map.remove(&pid) {
                if edge_sources[other_id.as_usize()] == e.target
                    && edge_targets[other_id.as_usize()] == e.source
                {
                    edge_twins[idx] = other_id;
                    edge_twins[other_id.as_usize()] = edge_id;
                }
            } else {
                pair_map.insert(pid, edge_id);
            }
        }

        let name_idx = match e.name {
            Some(n) if !n.is_empty() => {
                if let Some(&existing) = name_index.get(&n) {
                    existing
                } else {
                    let new_idx = name_table.len() as u32;
                    name_index.insert(n.clone(), new_idx);
                    name_table.push(n);
                    new_idx
                }
            }
            _ => u32::MAX,
        };

        let pt_off = u32::try_from(points_xy.len()).map_err(|_| {
            CoreError::GraphInvariant("points_xy exceeds u32 index capacity".into())
        })?;
        point_offsets.push(pt_off);
        points_xy.extend_from_slice(&pts);
        points_elev_m.extend_from_slice(&elevs);
        edge_name_idx.push(name_idx);

        edge_sources.push(e.source);
        edge_targets.push(e.target);
        edge_length_m.push(len);
        edge_lanes.push(e.lanes);
        edge_max_speed_mps.push(e.max_speed_mps.max(0.5));
        edge_grade_pct.push(avg_grade);
        edge_max_grade_pct.push(max_grade);
        edge_road_class.push(e.road_class);
        edge_access.push(e.access);
        edge_osm_layer.push(e.osm_layer);
        edge_flags.push(e.flags);
        edge_width_m.push(e.width_m.max(1.0));
    }
    let final_pt_off = u32::try_from(points_xy.len())
        .map_err(|_| CoreError::GraphInvariant("points_xy exceeds u32 index capacity".into()))?;
    point_offsets.push(final_pt_off);

    // Compute intersection green-time ratios: decide signalization per intersection node FIRST,
    // then apply green split consistently to ALL incoming car approaches of that junction.
    let mut incoming_car_weight = vec![0.0f32; num_nodes];
    let mut incoming_car_count = vec![0u16; num_nodes];
    let mut has_major_incoming = vec![false; num_nodes];
    for e in 0..num_edges {
        if edge_access[e].contains(AccessMask::CAR) {
            let t = edge_targets[e].as_usize();
            incoming_car_count[t] = incoming_car_count[t].saturating_add(1);
            if edge_road_class[e].is_major() {
                has_major_incoming[t] = true;
            }
            let w = match edge_road_class[e] {
                RoadClass::Motorway | RoadClass::Trunk => 3.0,
                RoadClass::Primary => 2.5,
                RoadClass::Secondary => 2.0,
                RoadClass::Tertiary => 1.4,
                _ => 1.0,
            };
            incoming_car_weight[t] += w;
        }
    }

    let node_is_signalized_junction: Vec<bool> = (0..num_nodes)
        .map(|u| {
            incoming_car_count[u] >= 3
                && (node_flags[u].contains(NodeFlags::SIGNALIZED)
                    || (incoming_car_count[u] >= 4 && has_major_incoming[u]))
        })
        .collect();

    for e in 0..num_edges {
        if !edge_access[e].contains(AccessMask::CAR) {
            continue;
        }
        let t = edge_targets[e].as_usize();
        if node_is_signalized_junction[t] {
            let w = match edge_road_class[e] {
                RoadClass::Motorway | RoadClass::Trunk => 3.0,
                RoadClass::Primary => 2.5,
                RoadClass::Secondary => 2.0,
                RoadClass::Tertiary => 1.4,
                _ => 1.0,
            };
            let raw_share = (2.0 * w / incoming_car_weight[t].max(w)) * 0.88;
            edge_green_ratio[e] = raw_share.clamp(0.18, 0.72);
            edge_flags[e].insert(EdgeFlags::SIGNALIZED_END);
        }
    }

    let graph = RoadGraph {
        node_offsets,
        node_xy,
        node_elev_m,
        node_flags,
        edge_sources,
        edge_targets,
        edge_twins,
        edge_length_m,
        edge_lanes,
        edge_max_speed_mps,
        edge_grade_pct,
        edge_max_grade_pct,
        edge_road_class,
        edge_access,
        edge_osm_layer,
        edge_flags,
        edge_green_ratio,
        edge_width_m,
        turn_restrictions: Vec::new(),
    };
    let geom = EdgeGeometry {
        point_offsets,
        points_xy,
        points_elev_m,
        name_table,
        edge_name_idx,
    };

    graph.validate_invariants(&geom)?;
    Ok((graph, geom))
}
