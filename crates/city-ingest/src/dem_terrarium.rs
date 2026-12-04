use crate::error::IngestError;
use crate::progress::CancelFlag;
use city_store::TileCache;
use core_types::{BBox, DemGrid, LocalProj, LonLat, MetersXY};
use image::GenericImageView;
use rayon::prelude::*;
use std::collections::BTreeMap;
use std::time::Duration;

const TERRARIUM_BASE_URL: &str = "https://s3.amazonaws.com/elevation-tiles-prod/terrarium";
const TILE_SIZE: usize = 256;

/// Converts WGS84 `(lon, lat)` to fractional Web Mercator tile coordinates at zoom `z`.
#[inline]
pub fn lon_lat_to_tile_f64(lon: f64, lat: f64, z: u8) -> (f64, f64) {
    let n = (1u32 << z) as f64;
    let x = (lon + 180.0) / 360.0 * n;
    let lat_rad = lat.clamp(-85.0511, 85.0511).to_radians();
    let y = (1.0 - (lat_rad.tan() + 1.0 / lat_rad.cos()).ln() / std::f64::consts::PI) * 0.5 * n;
    (x, y)
}

/// Decodes AWS Terrarium RGB pixel into elevation in meters above sea level.
#[inline]
pub fn decode_terrarium_rgb(r: u8, g: u8, b: u8) -> f32 {
    (r as f32) * 256.0 + (g as f32) + (b as f32) / 256.0 - 32768.0
}

fn choose_dem_zoom(bbox: &BBox) -> u8 {
    let area = bbox.area_km2();
    if area <= 45.0 {
        13
    } else if area <= 220.0 {
        12
    } else {
        11
    }
}

fn fetch_or_load_tile(
    client: &reqwest::blocking::Client,
    cache: &TileCache,
    z: u8,
    tx: u32,
    ty: u32,
) -> Result<Vec<f32>, IngestError> {
    let png_bytes = if let Some(cached) = cache.read_dem_tile(z, tx, ty) {
        cached
    } else {
        let url = format!("{TERRARIUM_BASE_URL}/{z}/{tx}/{ty}.png");
        let resp = client
            .get(&url)
            .send()
            .map_err(|e| IngestError::Dem(format!("failed to fetch {url}: {e}")))?;
        if !resp.status().is_success() {
            return Err(IngestError::Dem(format!(
                "HTTP {} fetching {url}",
                resp.status()
            )));
        }
        let bytes = resp
            .bytes()
            .map_err(|e| IngestError::Dem(format!("failed reading {url}: {e}")))?
            .to_vec();
        let _ = cache.write_dem_tile(z, tx, ty, &bytes);
        bytes
    };

    let img = image::load_from_memory_with_format(&png_bytes, image::ImageFormat::Png)
        .map_err(|e| IngestError::Dem(format!("PNG decode failed for {z}/{tx}/{ty}: {e}")))?;
    let (w, h) = img.dimensions();
    if w as usize != TILE_SIZE || h as usize != TILE_SIZE {
        return Err(IngestError::Dem(format!(
            "unexpected DEM tile dimensions {w}x{h}"
        )));
    }
    let rgb = img.to_rgb8();
    let mut elevs = Vec::with_capacity(TILE_SIZE * TILE_SIZE);
    for px in rgb.pixels() {
        elevs.push(decode_terrarium_rgb(px[0], px[1], px[2]));
    }
    Ok(elevs)
}

/// Fetches AWS Terrarium tiles covering `buffered_bbox` (using disk cache) and builds
/// a regular local-meter `DemGrid`.
pub fn build_dem_grid(
    buffered_bbox: &BBox,
    proj: &LocalProj,
    cache: &TileCache,
    cancel: &CancelFlag,
    allow_network: bool,
) -> Result<DemGrid, IngestError> {
    let sw = proj.to_local(LonLat::new(buffered_bbox.min_lon, buffered_bbox.min_lat));
    let ne = proj.to_local(LonLat::new(buffered_bbox.max_lon, buffered_bbox.max_lat));
    let width_m = (ne.x - sw.x).max(50.0);
    let height_m = (ne.y - sw.y).max(50.0);

    // Choose regular grid cell size ~25m, capped at 512 cells per axis (~1 MB max RAM)
    let cell_size_m = (width_m.max(height_m) / 512.0).max(25.0);
    let cols = ((width_m / cell_size_m).ceil() as u32 + 1).clamp(2, 513);
    let rows = ((height_m / cell_size_m).ceil() as u32 + 1).clamp(2, 513);

    if !allow_network {
        return Ok(DemGrid::flat(sw.x, sw.y, width_m, height_m, 0.0));
    }

    let z = choose_dem_zoom(buffered_bbox);
    let max_tile = (1u32 << z) - 1;
    let (tx_min_f, ty_max_f) =
        lon_lat_to_tile_f64(buffered_bbox.min_lon, buffered_bbox.min_lat, z);
    let (tx_max_f, ty_min_f) =
        lon_lat_to_tile_f64(buffered_bbox.max_lon, buffered_bbox.max_lat, z);

    let tx_min = (tx_min_f.floor() as i64).clamp(0, max_tile as i64) as u32;
    let tx_max = (tx_max_f.floor() as i64).clamp(0, max_tile as i64) as u32;
    let ty_min = (ty_min_f.floor() as i64).clamp(0, max_tile as i64) as u32;
    let ty_max = (ty_max_f.floor() as i64).clamp(0, max_tile as i64) as u32;

    let mut tile_coords = Vec::new();
    for ty in ty_min..=ty_max {
        for tx in tx_min..=tx_max {
            tile_coords.push((tx, ty));
        }
    }

    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(20))
        .user_agent("urban-sim/0.1 (open urban mobility simulator)")
        .build()
        .map_err(|e| IngestError::Network(e.to_string()))?;

    let fetched: Result<Vec<((u32, u32), Vec<f32>)>, IngestError> = tile_coords
        .par_iter()
        .map(|&(tx, ty)| {
            if cancel.is_cancelled() {
                return Err(IngestError::Cancelled);
            }
            let data = fetch_or_load_tile(&client, cache, z, tx, ty)?;
            Ok(((tx, ty), data))
        })
        .collect();

    let tiles_vec = match fetched {
        Ok(v) => v,
        Err(IngestError::Cancelled) => return Err(IngestError::Cancelled),
        Err(err) => {
            tracing::warn!("DEM fetch failed ({err}); falling back to flat 0m elevation grid");
            return Ok(DemGrid::flat(sw.x, sw.y, width_m, height_m, 0.0));
        }
    };

    let tile_map: BTreeMap<(u32, u32), Vec<f32>> = tiles_vec.into_iter().collect();

    let mut elevations_m = vec![0.0f32; (cols as usize) * (rows as usize)];
    for r in 0..rows {
        let y = sw.y + (r as f32) * cell_size_m;
        for c in 0..cols {
            let x = sw.x + (c as f32) * cell_size_m;
            let ll = proj.to_lon_lat(MetersXY::new(x, y));
            let (fx, fy) = lon_lat_to_tile_f64(ll.lon, ll.lat, z);
            let tx = (fx.floor() as i64).clamp(0, max_tile as i64) as u32;
            let ty = (fy.floor() as i64).clamp(0, max_tile as i64) as u32;

            let elev = if let Some(tile) = tile_map.get(&(tx, ty)) {
                let px_f = ((fx - tx as f64) * (TILE_SIZE as f64)).clamp(0.0, (TILE_SIZE - 1) as f64);
                let py_f = ((fy - ty as f64) * (TILE_SIZE as f64)).clamp(0.0, (TILE_SIZE - 1) as f64);
                let px0 = px_f.floor() as usize;
                let py0 = py_f.floor() as usize;
                let px1 = (px0 + 1).min(TILE_SIZE - 1);
                let py1 = (py0 + 1).min(TILE_SIZE - 1);
                let dx = (px_f - px0 as f64) as f32;
                let dy = (py_f - py0 as f64) as f32;

                let z00 = tile[py0 * TILE_SIZE + px0];
                let z10 = tile[py0 * TILE_SIZE + px1];
                let z01 = tile[py1 * TILE_SIZE + px0];
                let z11 = tile[py1 * TILE_SIZE + px1];
                let z0 = z00 + dx * (z10 - z00);
                let z1 = z01 + dx * (z11 - z01);
                z0 + dy * (z1 - z0)
            } else {
                0.0
            };
            elevations_m[(r as usize) * (cols as usize) + (c as usize)] = elev;
        }
    }

    Ok(DemGrid::new(sw.x, sw.y, cell_size_m, cols, rows, elevations_m)?)
}
