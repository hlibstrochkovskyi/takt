//! The road graph with its geometry.

mod build;
mod invariants;

pub use build::{build_csr_graph, RawDirectedEdge};

use crate::geo::{turn_deflection_rad, MetersXY};
use crate::ids::{EdgeId, NodeId};
use crate::junction::{link_capacity_vph, uniform_signal_delay_s};
use bitflags::bitflags;
use serde::{Deserialize, Serialize};
use std::ops::Range;

bitflags! {
    /// Who may use an edge.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
    pub struct AccessMask: u8 {
        const CAR  = 0b0000_0001;
        const BUS  = 0b0000_0010;
        const TRAM = 0b0000_0100;
        const WALK = 0b0000_1000;
    }
}

bitflags! {
    /// Properties of an edge.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
    pub struct EdgeFlags: u16 {
        const BRIDGE         = 0b0000_0001;
        const TUNNEL         = 0b0000_0010;
        const ONEWAY         = 0b0000_0000_0100;
        const ROUNDABOUT     = 0b0000_0000_1000;
        const BUS_LANE       = 0b0000_0001_0000;
        const TRAM_TRACK     = 0b0000_0010_0000;
        const SIGNALIZED_END = 0b0000_0100_0000;
        /// Short link between two signalized nodes of the same physical junction.
        /// It shares the green split but does not add a second red-phase wait.
        const JUNCTION_INTERNAL = 0b0000_1000_0000;
    }
}

bitflags! {
    /// Properties of a junction.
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
    /// Speed limit where OpenStreetMap has none.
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

    /// Lanes per direction where OpenStreetMap has none.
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

    /// Width per direction where OpenStreetMap has none.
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

    /// Vehicles per hour and lane while there is green.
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

/// A turn that is not allowed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct TurnRestriction {
    pub from_edge: EdgeId,
    pub to_edge: EdgeId,
}

/// Directed road graph. The edges are sorted by their source, so that the edges leaving a node are
/// the range between two entries of `node_offsets`. Every attribute has its own array.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RoadGraph {
    /// First edge of each node, and the number of edges at the end.
    pub node_offsets: Vec<u32>,
    pub node_xy: Vec<MetersXY>,
    pub node_elev_m: Vec<f32>,
    pub node_flags: Vec<NodeFlags>,

    pub edge_sources: Vec<NodeId>,
    pub edge_targets: Vec<NodeId>,
    /// Opposite directed edge for two-way roads, or `EdgeId::INVALID` if one-way.
    pub edge_twins: Vec<EdgeId>,
    pub edge_length_m: Vec<f32>,
    pub edge_lanes: Vec<u8>,
    pub edge_max_speed_mps: Vec<f32>,
    /// Mean grade, positive uphill.
    pub edge_grade_pct: Vec<f32>,
    /// Steepest part of the edge, regardless of the direction.
    pub edge_max_grade_pct: Vec<f32>,
    pub edge_road_class: Vec<RoadClass>,
    pub edge_access: Vec<AccessMask>,
    pub edge_osm_layer: Vec<i8>,
    pub edge_flags: Vec<EdgeFlags>,
    /// Share of green at the end of the edge, 1 without a signal.
    pub edge_green_ratio: Vec<f32>,
    pub edge_width_m: Vec<f32>,

    /// Sorted.
    pub turn_restrictions: Vec<TurnRestriction>,
}

/// Course and name of every edge of a `RoadGraph`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct EdgeGeometry {
    /// First point of each edge, and the number of points at the end.
    pub point_offsets: Vec<u32>,
    pub points_xy: Vec<MetersXY>,
    pub points_elev_m: Vec<f32>,
    /// Every street name once.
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

    /// Vehicles per second that can leave an edge, given the share of green at its end.
    #[inline]
    pub fn edge_outflow_capacity_vps(&self, edge: EdgeId) -> f32 {
        let i = edge.as_usize();
        if !self.edge_access[i].contains(AccessMask::CAR) {
            return 0.0;
        }
        link_capacity_vph(self, i, self.edge_green_ratio[i]) / 3600.0
    }

    /// Mean wait at red at the end of an edge without other traffic, zero without a signal.
    #[inline]
    pub fn signal_delay_s(&self, edge: EdgeId) -> f32 {
        let i = edge.as_usize();
        let flags = self.edge_flags[i];
        if !flags.contains(EdgeFlags::SIGNALIZED_END)
            || flags.contains(EdgeFlags::JUNCTION_INTERNAL)
        {
            return 0.0;
        }
        uniform_signal_delay_s(self.edge_green_ratio[i])
    }

    /// Travel time by car without other traffic, including the mean wait at red. Grades of more
    /// than 3 percent slow down.
    #[inline]
    pub fn free_flow_time_s(&self, edge: EdgeId) -> f32 {
        let i = edge.as_usize();
        let speed = self.edge_max_speed_mps[i].max(0.5);
        let grade = self.edge_grade_pct[i];
        let grade_factor = if grade > 3.0 {
            1.0 + 0.04 * (grade - 3.0)
        } else {
            1.0
        };
        (self.edge_length_m[i] / speed) * grade_factor + self.signal_delay_s(edge)
    }
}

impl EdgeGeometry {
    fn point_range(&self, edge: EdgeId) -> Range<usize> {
        let i = edge.as_usize();
        self.point_offsets[i] as usize..self.point_offsets[i + 1] as usize
    }

    #[inline]
    pub fn edge_points(&self, edge: EdgeId) -> &[MetersXY] {
        &self.points_xy[self.point_range(edge)]
    }

    #[inline]
    pub fn edge_elevations(&self, edge: EdgeId) -> &[f32] {
        &self.points_elev_m[self.point_range(edge)]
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

    /// Change of direction between two consecutive edges in degrees: 0 for straight ahead and 180
    /// for turning back.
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
