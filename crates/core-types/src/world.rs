use crate::error::CoreError;
use crate::geo::{BBox, LocalProj, MetersXY};
use crate::graph::{EdgeGeometry, RoadClass, RoadGraph};
use crate::ids::{BuildingId, GatewayId, NodeId, PoiId, WaterId};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Regular elevation grid in local ENU meters (`MetersXY`), built from DEM tiles.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DemGrid {
    pub origin_x: f32,
    pub origin_y: f32,
    pub cell_size_m: f32,
    pub cols: u32,
    pub rows: u32,
    /// Row-major (`row * cols + col`) elevation in meters above sea level.
    pub elevations_m: Vec<f32>,
    pub min_elev_m: f32,
    pub max_elev_m: f32,
}

impl DemGrid {
    pub fn new(
        origin_x: f32,
        origin_y: f32,
        cell_size_m: f32,
        cols: u32,
        rows: u32,
        elevations_m: Vec<f32>,
    ) -> Result<Self, CoreError> {
        if cols < 2 || rows < 2 || cell_size_m <= 0.0 {
            return Err(CoreError::DemInvariant(format!(
                "invalid DemGrid dimensions: {cols}x{rows}, cell={cell_size_m}"
            )));
        }
        let expected = (cols as usize) * (rows as usize);
        if elevations_m.len() != expected {
            return Err(CoreError::DemInvariant(format!(
                "DemGrid data len {} != {}x{} ({})",
                elevations_m.len(),
                cols,
                rows,
                expected
            )));
        }
        let mut min_e = f32::INFINITY;
        let mut max_e = f32::NEG_INFINITY;
        for &e in &elevations_m {
            if e.is_finite() {
                if e < min_e {
                    min_e = e;
                }
                if e > max_e {
                    max_e = e;
                }
            }
        }
        if !min_e.is_finite() {
            min_e = 0.0;
            max_e = 0.0;
        }
        Ok(Self {
            origin_x,
            origin_y,
            cell_size_m,
            cols,
            rows,
            elevations_m,
            min_elev_m: min_e,
            max_elev_m: max_e,
        })
    }

    /// Flat zero-elevation fallback grid for tests or missing DEM.
    pub fn flat(origin_x: f32, origin_y: f32, width_m: f32, height_m: f32, elev_m: f32) -> Self {
        let cell = (width_m.max(height_m) / 4.0).max(10.0);
        let cols = 5;
        let rows = 5;
        Self {
            origin_x,
            origin_y,
            cell_size_m: cell,
            cols,
            rows,
            elevations_m: vec![elev_m; (cols * rows) as usize],
            min_elev_m: elev_m,
            max_elev_m: elev_m,
        }
    }

    /// Bilinearly samples terrain elevation in meters at local `(x, y)`.
    /// Clamps smoothly to grid borders if queried slightly outside.
    pub fn sample(&self, xy: MetersXY) -> f32 {
        if self.cols < 2 || self.rows < 2 || self.elevations_m.is_empty() {
            return 0.0;
        }
        let gx =
            ((xy.x - self.origin_x) / self.cell_size_m).clamp(0.0, (self.cols - 1) as f32 - 1e-4);
        let gy =
            ((xy.y - self.origin_y) / self.cell_size_m).clamp(0.0, (self.rows - 1) as f32 - 1e-4);

        let x0 = gx.floor() as usize;
        let y0 = gy.floor() as usize;
        let x1 = (x0 + 1).min(self.cols as usize - 1);
        let y1 = (y0 + 1).min(self.rows as usize - 1);

        let tx = gx - (x0 as f32);
        let ty = gy - (y0 as f32);

        let cols = self.cols as usize;
        let z00 = self.elevations_m[y0 * cols + x0];
        let z10 = self.elevations_m[y0 * cols + x1];
        let z01 = self.elevations_m[y1 * cols + x0];
        let z11 = self.elevations_m[y1 * cols + x1];

        let z0 = z00 + tx * (z10 - z00);
        let z1 = z01 + tx * (z11 - z01);
        z0 + ty * (z1 - z0)
    }

    /// Computes local terrain slope magnitude in percent via Horn's (1981) 3x3 smoothed
    /// finite-difference kernel (standard GIS slope operator: exact on planes, suppresses single-pixel DEM noise).
    pub fn sample_slope_pct(&self, xy: MetersXY) -> f32 {
        let h = self.cell_size_m.max(25.0);
        let z_nw = self.sample(MetersXY::new(xy.x - h, xy.y + h));
        let z_n = self.sample(MetersXY::new(xy.x, xy.y + h));
        let z_ne = self.sample(MetersXY::new(xy.x + h, xy.y + h));
        let z_w = self.sample(MetersXY::new(xy.x - h, xy.y));
        let z_e = self.sample(MetersXY::new(xy.x + h, xy.y));
        let z_sw = self.sample(MetersXY::new(xy.x - h, xy.y - h));
        let z_s = self.sample(MetersXY::new(xy.x, xy.y - h));
        let z_se = self.sample(MetersXY::new(xy.x + h, xy.y - h));

        let dz_dx = ((z_ne + 2.0 * z_e + z_se) - (z_nw + 2.0 * z_w + z_sw)) / (8.0 * h);
        let dz_dy = ((z_nw + 2.0 * z_n + z_ne) - (z_sw + 2.0 * z_s + z_se)) / (8.0 * h);
        (dz_dx * dz_dx + dz_dy * dz_dy).sqrt() * 100.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum BuildingUse {
    Residential = 0,
    Commercial = 1,
    Office = 2,
    Industrial = 3,
    Retail = 4,
    Education = 5,
    Healthcare = 6,
    Civic = 7,
    Mixed = 8,
    Unknown = 9,
    /// Garages, sheds and roofs, where nobody lives or works.
    Outbuilding = 10,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum InferenceTier {
    ExplicitTag = 0,
    LandusePolygon = 1,
    Heuristic = 2,
}

/// Compact building record used by demand generation and metro foundation-conflict checks.
/// Visual 3D building extrusion is rendered directly from MapLibre vector tiles.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct BuildingRecord {
    pub id: BuildingId,
    pub centroid: MetersXY,
    pub footprint_area_m2: f32,
    pub height_m: f32,
    pub levels: f32,
    pub use_type: BuildingUse,
    pub tier: InferenceTier,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum PoiKind {
    TransitHub = 0,
    University = 1,
    School = 2,
    Hospital = 3,
    Mall = 4,
    OfficeCluster = 5,
    Park = 6,
    Stadium = 7,
    Airport = 8,
    Other = 9,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PoiRecord {
    pub id: PoiId,
    pub xy: MetersXY,
    pub kind: PoiKind,
    pub weight: f32,
    pub name: Option<String>,
}

/// River or water body polygon in local meters for metro river-crossing depth/cost penalties.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WaterBody {
    pub id: WaterId,
    pub outer_ring: Vec<MetersXY>,
    pub bbox_min: MetersXY,
    pub bbox_max: MetersXY,
    pub is_river: bool,
}

/// Boundary portal where a major road or rail corridor crosses the selected city bbox edge.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct GatewayPortal {
    pub id: GatewayId,
    pub node: NodeId,
    pub xy: MetersXY,
    pub road_class: RoadClass,
    pub inflow_weight: f32,
    pub is_inbound: bool,
    pub is_outbound: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CityMeta {
    pub id: Uuid,
    pub name: String,
    pub bbox: BBox,
    pub buffered_bbox: BBox,
    pub proj: LocalProj,
    pub area_km2: f64,
    pub created_unix_s: i64,
    pub source: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StageTiming {
    pub stage: String,
    pub duration_ms: f64,
}

/// Immutable compiled representation of a city zone.
/// Shared lock-free via `Arc<CityWorld>` across simulation, optimization, and UI queries.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CityWorld {
    pub meta: CityMeta,
    pub graph: RoadGraph,
    pub geometry: EdgeGeometry,
    pub dem: DemGrid,
    pub buildings: Vec<BuildingRecord>,
    pub pois: Vec<PoiRecord>,
    pub water_bodies: Vec<WaterBody>,
    pub gateways: Vec<GatewayPortal>,
}

impl DemGrid {
    pub fn validate(&self) -> Result<(), CoreError> {
        if self.cols < 2
            || self.rows < 2
            || !self.cell_size_m.is_finite()
            || self.cell_size_m <= 0.0
            || !self.origin_x.is_finite()
            || !self.origin_y.is_finite()
        {
            return Err(CoreError::DemInvariant(format!(
                "invalid DemGrid dimensions or origin: {}x{}, cell={}",
                self.cols, self.rows, self.cell_size_m
            )));
        }
        let expected = (self.cols as usize)
            .checked_mul(self.rows as usize)
            .ok_or_else(|| CoreError::DemInvariant("DemGrid dimensions overflow".into()))?;
        if self.elevations_m.len() != expected {
            return Err(CoreError::DemInvariant(format!(
                "DemGrid data len {} != {}x{} ({expected})",
                self.elevations_m.len(),
                self.cols,
                self.rows
            )));
        }
        if !self.elevations_m.iter().all(|z| z.is_finite()) {
            return Err(CoreError::DemInvariant(
                "DemGrid contains non-finite elevation sample".into(),
            ));
        }
        Ok(())
    }
}

impl CityWorld {
    pub fn validate(&self) -> Result<(), CoreError> {
        self.graph.validate_invariants(&self.geometry)?;
        self.dem.validate()?;
        let n = self.graph.num_nodes();
        for gw in &self.gateways {
            if gw.node.as_usize() >= n {
                return Err(CoreError::GraphInvariant(format!(
                    "gateway {} references out-of-bounds node {}",
                    gw.id.0, gw.node.0
                )));
            }
        }
        Ok(())
    }
}
