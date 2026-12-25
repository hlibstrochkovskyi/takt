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

/// Removes isolated SRTM/Terrarium resampling spikes & ringing craters (e.g. coastal ±1000m
/// glitches) using a fast 7x7 selective median filter while preserving genuine hills, sharp peaks,
/// and narrow V-shaped river valleys/gorges.
pub(crate) fn despike_dem_tile(elevs: &mut [f32], w: usize, h: usize) {
    if w < 3 || h < 3 || elevs.len() != w * h {
        return;
    }
    const RADIUS: usize = 3;
    const JUMP_PRECHECK_M: f32 = 35.0;
    const MEDIAN_THRESH_M: f32 = 55.0;
    const AXIS_CONTINUITY_M: f32 = 25.0;
    let src = elevs.to_vec();
    let mut win = Vec::with_capacity((2 * RADIUS + 1) * (2 * RADIUS + 1));
    for y in 0..h {
        let y0 = y.saturating_sub(RADIUS);
        let y1 = (y + RADIUS + 1).min(h);
        for x in 0..w {
            let v = src[y * w + x];
            let has_jump = !v.is_finite()
                || (y > 0 && (v - src[(y - 1) * w + x]).abs() > JUMP_PRECHECK_M)
                || (y + 1 < h && (v - src[(y + 1) * w + x]).abs() > JUMP_PRECHECK_M)
                || (x > 0 && (v - src[y * w + (x - 1)]).abs() > JUMP_PRECHECK_M)
                || (x + 1 < w && (v - src[y * w + (x + 1)]).abs() > JUMP_PRECHECK_M);
            if !has_jump {
                continue;
            }
            // Preserve genuine narrow 1-D valleys, gorges, and ridges: if any collinear pair of
            // opposite 8-neighbors agrees with `v` within `AXIS_CONTINUITY_M`, it's a continuous
            // topographic feature rather than an isolated ringing spike!
            if v.is_finite() && y > 0 && y + 1 < h && x > 0 && x + 1 < w {
                let axes = [
                    (src[(y - 1) * w + x], src[(y + 1) * w + x]),
                    (src[y * w + (x - 1)], src[y * w + (x + 1)]),
                    (src[(y - 1) * w + (x - 1)], src[(y + 1) * w + (x + 1)]),
                    (src[(y - 1) * w + (x + 1)], src[(y + 1) * w + (x - 1)]),
                ];
                let continuous_feature = axes.iter().any(|&(a, b)| {
                    (v - a).abs() <= AXIS_CONTINUITY_M && (v - b).abs() <= AXIS_CONTINUITY_M
                });
                if continuous_feature {
                    continue;
                }
            }
            let x0 = x.saturating_sub(RADIUS);
            let x1 = (x + RADIUS + 1).min(w);
            win.clear();
            for ny in y0..y1 {
                for nx in x0..x1 {
                    let nv = src[ny * w + nx];
                    if nv.is_finite() {
                        win.push(nv);
                    }
                }
            }
            if win.is_empty() {
                continue;
            }
            let mid = win.len() / 2;
            let (_, med, _) = win.select_nth_unstable_by(mid, |a, b| a.total_cmp(b));
            if !v.is_finite() || (v - *med).abs() > MEDIAN_THRESH_M {
                elevs[y * w + x] = *med;
            }
        }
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
    despike_dem_tile(&mut elevs, TILE_SIZE, TILE_SIZE);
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

    Ok(DemGrid::new(
        sw.x,
        sw.y,
        cell_size_m,
        cols,
        rows,
        elevations_m,
    )?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terrarium_colours_and_tile_numbers() {
        assert_eq!(decode_terrarium_rgb(128, 0, 0), 0.0);
        assert_eq!(decode_terrarium_rgb(129, 0, 128), 256.5);
        let (x, y) = lon_lat_to_tile_f64(0.0, 0.0, 1);
        assert!((x - 1.0).abs() < 1e-6 && (y - 1.0).abs() < 1e-6);
    }

    #[test]
    fn despike_removes_terrarium_ringing_craters_and_preserves_slopes() {
        let (w, h) = (32, 32);
        // Smooth linear mountain slope rising 10m per pixel (~25% grade at 40m pixels -> real hills)
        let mut grid = vec![0.0f32; w * h];
        for y in 0..h {
            for x in 0..w {
                grid[y * w + x] = 100.0 + (x as f32) * 10.0;
            }
        }
        let clean = grid.clone();
        // Inject a 3x3 coastal ringing crater (-1450m / +1076m like Odesa tile 12/2398/1449)
        grid[15 * w + 15] = -1450.0;
        grid[15 * w + 16] = 1076.0;
        grid[16 * w + 15] = -486.0;
        grid[16 * w + 16] = 460.0;

        despike_dem_tile(&mut grid, w, h);

        // Ringing crater pixels must be snapped back near the true slope (~250..260m)
        for &(y, x) in &[(15, 15), (15, 16), (16, 15), (16, 16)] {
            assert!(
                (grid[y * w + x] - clean[y * w + x]).abs() <= 20.0,
                "corrupt pixel ({y},{x}) not despiked: got {}, expected ~{}",
                grid[y * w + x],
                clean[y * w + x]
            );
        }
        // Genuine mountain slope pixels far from the spike remain untouched
        assert!((grid[5 * w + 28] - clean[5 * w + 28]).abs() < 1e-4);

        // Steep V-shaped river valley (25 m/px walls, 0m floor along Y) must NOT invert into a ridge!
        let mut valley = vec![0.0f32; w * h];
        for y in 0..h {
            for x in 0..w {
                valley[y * w + x] = ((x as isize - 16).abs() as f32) * 25.0;
            }
        }
        let valley_clean = valley.clone();
        despike_dem_tile(&mut valley, w, h);
        assert!(
            (valley[16 * w + 16] - valley_clean[16 * w + 16]).abs() < 1e-4,
            "valley floor must stay 0m, got {}",
            valley[16 * w + 16]
        );
    }
}
