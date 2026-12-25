use crate::error::CoreError;
use serde::{Deserialize, Serialize};

/// WGS84 semi-major axis in meters.
const WGS84_A: f64 = 6_378_137.0;
/// WGS84 first eccentricity squared.
const WGS84_E2: f64 = 0.006_694_379_990_141_316;

/// Geographic coordinate in WGS84 degrees. Used only at system boundaries
/// (ingestion and map viewport); all internal math uses `MetersXY`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct LonLat {
    pub lon: f64,
    pub lat: f64,
}

impl LonLat {
    #[inline]
    pub const fn new(lon: f64, lat: f64) -> Self {
        Self { lon, lat }
    }
}

/// Local East-North planar coordinates in meters relative to `LocalProj::origin`.
/// +X points East, +Y points North. Matches `deck.gl` `COORDINATE_SYSTEM.METER_OFFSETS`.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct MetersXY {
    pub x: f32,
    pub y: f32,
}

impl MetersXY {
    #[inline]
    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }

    #[inline]
    pub fn distance_to(self, other: Self) -> f32 {
        let dx = self.x - other.x;
        let dy = self.y - other.y;
        (dx * dx + dy * dy).sqrt()
    }

    #[inline]
    pub fn distance_sq(self, other: Self) -> f32 {
        let dx = self.x - other.x;
        let dy = self.y - other.y;
        dx * dx + dy * dy
    }
}

/// Geographic bounding box in WGS84 degrees.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct BBox {
    pub min_lon: f64,
    pub min_lat: f64,
    pub max_lon: f64,
    pub max_lat: f64,
}

impl BBox {
    pub fn new(min_lon: f64, min_lat: f64, max_lon: f64, max_lat: f64) -> Result<Self, CoreError> {
        if !min_lon.is_finite()
            || !min_lat.is_finite()
            || !max_lon.is_finite()
            || !max_lat.is_finite()
            || min_lon >= max_lon
            || min_lat >= max_lat
            || min_lon < -180.0
            || max_lon > 180.0
            || min_lat < -85.0511
            || max_lat > 85.0511
        {
            return Err(CoreError::InvalidBBox {
                min_lon,
                min_lat,
                max_lon,
                max_lat,
            });
        }
        Ok(Self {
            min_lon,
            min_lat,
            max_lon,
            max_lat,
        })
    }

    #[inline]
    pub fn center(&self) -> LonLat {
        LonLat {
            lon: 0.5 * (self.min_lon + self.max_lon),
            lat: 0.5 * (self.min_lat + self.max_lat),
        }
    }

    #[inline]
    pub fn contains(&self, p: LonLat) -> bool {
        p.lon >= self.min_lon
            && p.lon <= self.max_lon
            && p.lat >= self.min_lat
            && p.lat <= self.max_lat
    }

    /// Expands the bounding box outward by `margin_m` meters on all four sides.
    pub fn expand_meters(&self, margin_m: f64) -> Self {
        let proj = LocalProj::from_origin(self.center());
        let d_lon = margin_m / proj.meters_per_deg_lon;
        let d_lat = margin_m / proj.meters_per_deg_lat;
        Self {
            min_lon: (self.min_lon - d_lon).max(-180.0),
            min_lat: (self.min_lat - d_lat).max(-85.0511),
            max_lon: (self.max_lon + d_lon).min(180.0),
            max_lat: (self.max_lat + d_lat).min(85.0511),
        }
    }

    /// Approximate area in square kilometers using WGS84 local ellipsoidal radii.
    pub fn area_km2(&self) -> f64 {
        let proj = LocalProj::from_origin(self.center());
        let width_m = (self.max_lon - self.min_lon) * proj.meters_per_deg_lon;
        let height_m = (self.max_lat - self.min_lat) * proj.meters_per_deg_lat;
        (width_m * height_m) / 1_000_000.0
    }
}

/// Local tangent-plane ellipsoidal projection centered on the city origin.
/// Uses exact WGS84 meridional (M) and prime-vertical (N) radii at `origin.lat`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct LocalProj {
    pub origin: LonLat,
    pub meters_per_deg_lon: f64,
    pub meters_per_deg_lat: f64,
}

impl LocalProj {
    pub fn from_origin(origin: LonLat) -> Self {
        let lat_rad = origin.lat.to_radians();
        let sin_lat = lat_rad.sin();
        let cos_lat = lat_rad.cos();
        let denom = (1.0 - WGS84_E2 * sin_lat * sin_lat).sqrt();

        // Prime-vertical radius of curvature (East-West)
        let n = WGS84_A / denom;
        // Meridional radius of curvature (North-South)
        let m = WGS84_A * (1.0 - WGS84_E2) / (denom * denom * denom);

        let deg_to_rad = std::f64::consts::PI / 180.0;
        let meters_per_deg_lon = (n * cos_lat * deg_to_rad).max(1e-6);
        let meters_per_deg_lat = m * deg_to_rad;

        Self {
            origin,
            meters_per_deg_lon,
            meters_per_deg_lat,
        }
    }

    #[inline]
    pub fn to_local(&self, p: LonLat) -> MetersXY {
        let x = ((p.lon - self.origin.lon) * self.meters_per_deg_lon) as f32;
        let y = ((p.lat - self.origin.lat) * self.meters_per_deg_lat) as f32;
        MetersXY { x, y }
    }

    #[inline]
    pub fn to_lon_lat(&self, xy: MetersXY) -> LonLat {
        let lon = self.origin.lon + (xy.x as f64) / self.meters_per_deg_lon;
        let lat = self.origin.lat + (xy.y as f64) / self.meters_per_deg_lat;
        LonLat { lon, lat }
    }
}

/// Computes total Euclidean length of a polyline in local meters.
pub fn polyline_length(points: &[MetersXY]) -> f32 {
    if points.len() < 2 {
        return 0.0;
    }
    let mut sum = 0.0f32;
    for w in points.windows(2) {
        sum += w[0].distance_to(w[1]);
    }
    sum
}

/// Computes the deflection angle in radians between segment `(a -> b)` and `(b -> c)`.
/// Returns `0.0` for straight ahead and `PI` for a 180-degree U-turn.
pub fn turn_deflection_rad(a: MetersXY, b: MetersXY, c: MetersXY) -> f32 {
    let v1x = b.x - a.x;
    let v1y = b.y - a.y;
    let v2x = c.x - b.x;
    let v2y = c.y - b.y;
    let len1 = (v1x * v1x + v1y * v1y).sqrt();
    let len2 = (v2x * v2x + v2y * v2y).sqrt();
    if len1 < 1e-4 || len2 < 1e-4 {
        return 0.0;
    }
    let dot = ((v1x * v2x + v1y * v2y) / (len1 * len2)).clamp(-1.0, 1.0);
    dot.acos()
}

/// Estimates the minimum horizontal curve radius along a polyline via circumcircle
/// radius of consecutive point triples. Returns `f32::INFINITY` if straight.
pub fn min_curve_radius_m(points: &[MetersXY]) -> f32 {
    if points.len() < 3 {
        return f32::INFINITY;
    }
    let mut min_r = f32::INFINITY;
    for w in points.windows(3) {
        let a = w[0].distance_to(w[1]);
        let b = w[1].distance_to(w[2]);
        let c = w[0].distance_to(w[2]);
        let cross =
            ((w[1].x - w[0].x) * (w[2].y - w[0].y) - (w[1].y - w[0].y) * (w[2].x - w[0].x)).abs();
        let area2 = cross; // 2 * triangle area
        if area2 > 1e-3 {
            // Circumradius R = (a * b * c) / (4 * area) = (a * b * c) / (2 * area2)
            let r = (a * b * c) / (2.0 * area2);
            if r < min_r {
                min_r = r;
            }
        }
    }
    min_r
}

/// Computes polygon signed area (positive for CCW) and centroid in local meters.
/// Returns `(abs_area_m2, centroid)`.
pub fn polygon_area_and_centroid(ring: &[MetersXY]) -> (f32, MetersXY) {
    if ring.len() < 3 {
        let p = ring.first().copied().unwrap_or_default();
        return (0.0, p);
    }
    let mut area2 = 0.0f64;
    let mut cx = 0.0f64;
    let mut cy = 0.0f64;
    let n = ring.len();
    for i in 0..n {
        let p0 = ring[i];
        let p1 = ring[(i + 1) % n];
        let cross = (p0.x as f64) * (p1.y as f64) - (p1.x as f64) * (p0.y as f64);
        area2 += cross;
        cx += ((p0.x as f64) + (p1.x as f64)) * cross;
        cy += ((p0.y as f64) + (p1.y as f64)) * cross;
    }
    if area2.abs() < 1e-6 {
        let mut sx = 0.0f64;
        let mut sy = 0.0f64;
        for p in ring {
            sx += p.x as f64;
            sy += p.y as f64;
        }
        let inv = 1.0 / (n as f64);
        return (0.0, MetersXY::new((sx * inv) as f32, (sy * inv) as f32));
    }
    let area = (0.5 * area2.abs()) as f32;
    let factor = 1.0 / (3.0 * area2);
    (
        area,
        MetersXY::new((cx * factor) as f32, (cy * factor) as f32),
    )
}

/// Ray-casting point-in-polygon check in local meters.
pub fn point_in_polygon(p: MetersXY, ring: &[MetersXY]) -> bool {
    let n = ring.len();
    if n < 3 {
        return false;
    }
    let mut inside = false;
    let mut j = n - 1;
    for i in 0..n {
        let pi = ring[i];
        let pj = ring[j];
        let intersects = ((pi.y > p.y) != (pj.y > p.y))
            && (p.x < (pj.x - pi.x) * (p.y - pi.y) / (pj.y - pi.y + 1e-12) + pi.x);
        if intersects {
            inside = !inside;
        }
        j = i;
    }
    inside
}
