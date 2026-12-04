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
const MAX_TERRARIUM_ZOOM: u8 = 15;
const MAX_GRID_DIM: u32 = 1024;

/// Converts WGS84 `(lon, lat)` to fractional Web Mercator tile coordinates at zoom `z`.
#[inline]
pub fn lon_lat_to_tile_f64(lon: f64, lat: f64, z: u8) -> (f64, f64) {
    let z = z.min(MAX_TERRARIUM_ZOOM);
    let n = (1u32 << z) as f64;
    let x = ((lon + 180.0) / 360.0 * n).clamp(0.0, n - 1e-9);
    let lat_rad = lat.clamp(-85.0511, 85.0511).to_radians();
    let y = ((1.0 - (lat_rad.tan() + 1.0 / lat_rad.cos()).ln() / std::f64::consts::PI) * 0.5 * n)
        .clamp(0.0, n - 1e-9);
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

fn decode_tile_png(png_bytes: &[u8], z: u8, tx: u32, ty: u32) -> Result<Vec<f32>, IngestError> {
    let img = image::load_from_memory_with_format(png_bytes, image::ImageFormat::Png)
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

fn fetch_or_load_tile(
    client: Option<&reqwest::blocking::Client>,
    cache: &TileCache,
    cancel: &CancelFlag,
    z: u8,
    tx: u32,
    ty: u32,
) -> Result<Vec<f32>, IngestError> {
    if let Some(cached) = cache.read_dem_tile(z, tx, ty) {
        match decode_tile_png(&cached, z, tx, ty) {
            Ok(elevs) => return Ok(elevs),
            Err(err) => {
                tracing::warn!("Evicting corrupt cached DEM tile {z}/{tx}/{ty}: {err}");
                cache.remove_dem_tile(z, tx, ty);
            }
        }
    }

    let Some(client) = client else {
        return Err(IngestError::Dem(format!(
            "DEM tile {z}/{tx}/{ty} not in offline cache"
        )));
    };

    let url = format!("{TERRARIUM_BASE_URL}/{z}/{tx}/{ty}.png");
    let mut last_err = String::new();
    for attempt in 0..3u32 {
        if cancel.is_cancelled() {
            return Err(IngestError::Cancelled);
        }
        match client.get(&url).send() {
            Ok(resp) if resp.status().is_success() => match resp.bytes() {
                Ok(b) => match decode_tile_png(&b, z, tx, ty) {
                    Ok(elevs) => {
                        let _ = cache.write_dem_tile(z, tx, ty, &b);
                        return Ok(elevs);
                    }
                    Err(e) => last_err = e.to_string(),
                },
                Err(e) => last_err = format!("body read failed: {e}"),
            },
            Ok(resp) => last_err = format!("HTTP {}", resp.status()),
            Err(e) => last_err = e.to_string(),
        }
        if attempt < 2 {
            std::thread::sleep(Duration::from_millis(300 * (attempt as u64 + 1)));
        }
    }
    Err(IngestError::Dem(format!("failed {url}: {last_err}")))
}

/// Samples a global pixel `(gpx, gpy)` seamlessly across the fetched Terrarium tile mosaic.
fn sample_global_pixel(
    tile_map: &BTreeMap<(u32, u32), Vec<f32>>,
    max_tile: u32,
    gpx: i64,
    gpy: i64,
) -> Option<f32> {
    let max_px = ((max_tile as i64) + 1) * (TILE_SIZE as i64) - 1;
    let cx = gpx.clamp(0, max_px);
    let cy = gpy.clamp(0, max_px);
    let tx = (cx / (TILE_SIZE as i64)) as u32;
    let ty = (cy / (TILE_SIZE as i64)) as u32;
    let lx = (cx % (TILE_SIZE as i64)) as usize;
    let ly = (cy % (TILE_SIZE as i64)) as usize;
    tile_map.get(&(tx, ty)).map(|t| t[ly * TILE_SIZE + lx])
}

/// Fetches AWS Terrarium tiles covering the exact rounded-up `DemGrid` footprint
/// (including a 1-pixel interpolation halo across tile seams) and builds a local-meter `DemGrid`.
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

    let cell_size_m = (width_m.max(height_m) / (MAX_GRID_DIM as f32)).max(20.0);
    let cols = ((width_m / cell_size_m).ceil() as u32 + 1).clamp(2, MAX_GRID_DIM + 1);
    let rows = ((height_m / cell_size_m).ceil() as u32 + 1).clamp(2, MAX_GRID_DIM + 1);

    // Compute exact actual extent of the grid corners (including rounded-up east/north bounds)
    let actual_max_x = sw.x + ((cols - 1) as f32) * cell_size_m;
    let actual_max_y = sw.y + ((rows - 1) as f32) * cell_size_m;
    let grid_sw_ll = proj.to_lon_lat(MetersXY::new(sw.x, sw.y));
    let grid_ne_ll = proj.to_lon_lat(MetersXY::new(actual_max_x, actual_max_y));

    let z = choose_dem_zoom(buffered_bbox);
    let max_tile = (1u32 << z) - 1;
    let (tx_min_f, ty_max_f) = lon_lat_to_tile_f64(grid_sw_ll.lon, grid_sw_ll.lat, z);
    let (tx_max_f, ty_min_f) = lon_lat_to_tile_f64(grid_ne_ll.lon, grid_ne_ll.lat, z);

    // Add 1-pixel interpolation halo before converting to tile indices so seam taps never miss a tile
    let px_per_tile = TILE_SIZE as f64;
    let halo = 1.5 / px_per_tile;
    let tx_min = ((tx_min_f - halo).floor() as i64).clamp(0, max_tile as i64) as u32;
    let tx_max = ((tx_max_f + halo).floor() as i64).clamp(0, max_tile as i64) as u32;
    let ty_min = ((ty_min_f - halo).floor() as i64).clamp(0, max_tile as i64) as u32;
    let ty_max = ((ty_max_f + halo).floor() as i64).clamp(0, max_tile as i64) as u32;

    let mut tile_coords = Vec::new();
    for ty in ty_min..=ty_max {
        for tx in tx_min..=tx_max {
            tile_coords.push((tx, ty));
        }
    }

    let client = if allow_network {
        Some(
            reqwest::blocking::Client::builder()
                .timeout(Duration::from_secs(20))
                .user_agent("urban-sim/0.1 (open urban mobility simulator)")
                .build()
                .map_err(|e| IngestError::Network(e.to_string()))?,
        )
    } else {
        None
    };

    let fetched: Result<Vec<((u32, u32), Vec<f32>)>, IngestError> = tile_coords
        .par_iter()
        .map(|&(tx, ty)| {
            if cancel.is_cancelled() {
                return Err(IngestError::Cancelled);
            }
            let data = fetch_or_load_tile(client.as_ref(), cache, cancel, z, tx, ty)?;
            Ok(((tx, ty), data))
        })
        .collect();

    let tiles_vec = match fetched {
        Ok(v) => v,
        Err(IngestError::Cancelled) => return Err(IngestError::Cancelled),
        Err(err) => {
            if allow_network {
                tracing::warn!("DEM fetch failed ({err}); falling back to flat 0m elevation grid");
            }
            return Ok(DemGrid::flat(sw.x, sw.y, width_m, height_m, 0.0));
        }
    };

    let tile_map: BTreeMap<(u32, u32), Vec<f32>> = tiles_vec.into_iter().collect();

    // Seam-free bilinear sampling in global pixel space (pixel-center aligned: -0.5 px)
    let mut elevations_m = vec![0.0f32; (cols as usize) * (rows as usize)];
    for r in 0..rows {
        let y = sw.y + (r as f32) * cell_size_m;
        for c in 0..cols {
            let x = sw.x + (c as f32) * cell_size_m;
            let ll = proj.to_lon_lat(MetersXY::new(x, y));
            let (fx, fy) = lon_lat_to_tile_f64(ll.lon, ll.lat, z);

            let gx = fx * px_per_tile - 0.5;
            let gy = fy * px_per_tile - 0.5;
            let x0 = gx.floor() as i64;
            let y0 = gy.floor() as i64;
            let dx = (gx - x0 as f64) as f32;
            let dy = (gy - y0 as f64) as f32;

            let z00 = sample_global_pixel(&tile_map, max_tile, x0, y0)
                .ok_or_else(|| IngestError::Dem("missing DEM mosaic pixel (0,0)".into()))?;
            let z10 = sample_global_pixel(&tile_map, max_tile, x0 + 1, y0).unwrap_or(z00);
            let z01 = sample_global_pixel(&tile_map, max_tile, x0, y0 + 1).unwrap_or(z00);
            let z11 = sample_global_pixel(&tile_map, max_tile, x0 + 1, y0 + 1).unwrap_or(z00);

            let z0 = z00 + dx * (z10 - z00);
            let z1 = z01 + dx * (z11 - z01);
            elevations_m[(r as usize) * (cols as usize) + (c as usize)] = z0 + dy * (z1 - z0);
        }
    }

    Ok(DemGrid::new(sw.x, sw.y, cell_size_m, cols, rows, elevations_m)?)
}
