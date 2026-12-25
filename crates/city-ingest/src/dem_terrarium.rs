//! Terrain heights from the Terrarium tiles on AWS (<https://registry.opendata.aws/terrain-tiles/>).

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

/// Position in the grid of the tiles at zoom `z`, with the part within the tile as fraction.
pub fn lon_lat_to_tile_f64(lon: f64, lat: f64, z: u8) -> (f64, f64) {
    let z = z.min(MAX_TERRARIUM_ZOOM);
    let n = (1u32 << z) as f64;
    let x = ((lon + 180.0) / 360.0 * n).clamp(0.0, n - 1e-9);
    let lat_rad = lat.clamp(-85.0511, 85.0511).to_radians();
    let y = ((1.0 - (lat_rad.tan() + 1.0 / lat_rad.cos()).ln() / std::f64::consts::PI) * 0.5 * n)
        .clamp(0.0, n - 1e-9);
    (x, y)
}

/// Metres above sea level of a pixel.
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

/// Removes single wrong pixels, which occur along coasts with errors of up to 1000 m. They are
/// replaced by the median of their surroundings.
fn remove_spikes(heights: &mut [f32], w: usize, h: usize) {
    const RADIUS: usize = 3;
    /// Smaller differences to the neighbours are normal.
    const SUSPICIOUS_STEP_M: f32 = 35.0;
    const MAX_DEVIATION_M: f32 = 55.0;
    let original = heights.to_vec();
    let mut nearby = Vec::with_capacity((2 * RADIUS + 1).pow(2));
    for y in 0..h {
        for x in 0..w {
            let height = original[y * w + x];
            let neighbours = [
                (y > 0).then(|| original[(y - 1) * w + x]),
                (y + 1 < h).then(|| original[(y + 1) * w + x]),
                (x > 0).then(|| original[y * w + x - 1]),
                (x + 1 < w).then(|| original[y * w + x + 1]),
            ];
            let is_step = |other: f32| (height - other).abs() > SUSPICIOUS_STEP_M;
            let suspicious = !height.is_finite() || neighbours.into_iter().flatten().any(is_step);
            if !suspicious || continues_in_a_line(&original, w, h, x, y) {
                continue;
            }
            nearby.clear();
            for row in y.saturating_sub(RADIUS)..(y + RADIUS + 1).min(h) {
                let start = row * w;
                let columns = start + x.saturating_sub(RADIUS)..start + (x + RADIUS + 1).min(w);
                nearby.extend(original[columns].iter().copied().filter(|v| v.is_finite()));
            }
            if nearby.is_empty() {
                continue;
            }
            let middle = nearby.len() / 2;
            let (_, median, _) = nearby.select_nth_unstable_by(middle, |a, b| a.total_cmp(b));
            if !height.is_finite() || (height - *median).abs() > MAX_DEVIATION_M {
                heights[y * w + x] = *median;
            }
        }
    }
}

/// True in valleys and on ridges: two opposite neighbours have about the same height. At the
/// border of a tile there may be only one of them.
fn continues_in_a_line(heights: &[f32], w: usize, h: usize, x: usize, y: usize) -> bool {
    const SIMILAR_M: f32 = 25.0;
    let is_similar = |dx: isize, dy: isize| {
        let (x2, y2) = (x.checked_add_signed(dx)?, y.checked_add_signed(dy)?);
        let inside = x2 < w && y2 < h;
        inside.then(|| (heights[y2 * w + x2] - heights[y * w + x]).abs() <= SIMILAR_M)
    };
    [(0, 1), (1, 0), (1, 1), (1, -1)].iter().any(|&(dx, dy)| {
        let opposite = [is_similar(dx, dy), is_similar(-dx, -dy)];
        opposite.contains(&Some(true)) && !opposite.contains(&Some(false))
    })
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
    remove_spikes(&mut elevs, TILE_SIZE, TILE_SIZE);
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

/// Tiles that together cover an area.
struct Mosaic {
    zoom: u8,
    tiles: BTreeMap<(u32, u32), Vec<f32>>,
}

impl Mosaic {
    /// Loads all tiles between two corners.
    fn load(
        south_west: LonLat,
        north_east: LonLat,
        zoom: u8,
        cache: &TileCache,
        cancel: &CancelFlag,
        client: Option<&reqwest::blocking::Client>,
    ) -> Result<Self, IngestError> {
        let (west, south) = lon_lat_to_tile_f64(south_west.lon, south_west.lat, zoom);
        let (east, north) = lon_lat_to_tile_f64(north_east.lon, north_east.lat, zoom);
        // Interpolation at the border also needs the neighbouring pixels.
        let margin = 1.5 / TILE_SIZE as f64;
        let last = f64::from((1u32 << zoom) - 1);
        let index = |position: f64| position.floor().clamp(0.0, last) as u32;
        let columns = index(west - margin)..=index(east + margin);
        let numbers: Vec<(u32, u32)> = (index(north - margin)..=index(south + margin))
            .flat_map(|ty| columns.clone().map(move |tx| (tx, ty)))
            .collect();
        let load = |&(tx, ty): &(u32, u32)| {
            if cancel.is_cancelled() {
                return Err(IngestError::Cancelled);
            }
            Ok((
                (tx, ty),
                fetch_or_load_tile(client, cache, cancel, zoom, tx, ty)?,
            ))
        };
        let tiles = numbers.par_iter().map(load).collect::<Result<_, _>>()?;
        Ok(Self { zoom, tiles })
    }

    fn pixel(&self, x: i64, y: i64) -> Option<f32> {
        let size = TILE_SIZE as i64;
        let last = (size << self.zoom) - 1;
        let (x, y) = (x.clamp(0, last), y.clamp(0, last));
        let tile = self.tiles.get(&((x / size) as u32, (y / size) as u32))?;
        tile.get((y % size * size + x % size) as usize).copied()
    }

    /// Height between the centres of the four nearest pixels.
    fn height(&self, at: LonLat) -> Option<f32> {
        let (x, y) = lon_lat_to_tile_f64(at.lon, at.lat, self.zoom);
        let (x, y) = (x * TILE_SIZE as f64 - 0.5, y * TILE_SIZE as f64 - 0.5);
        let (left, top) = (x.floor(), y.floor());
        let (dx, dy) = ((x - left) as f32, (y - top) as f32);
        let row = |y: i64| {
            let x = left as i64;
            let (a, b) = (self.pixel(x, y)?, self.pixel(x + 1, y)?);
            Some(a + dx * (b - a))
        };
        let (upper, lower) = (row(top as i64)?, row(top as i64 + 1)?);
        Some(upper + dy * (lower - upper))
    }
}

/// Terrain of a city, or `None` if no elevation data is available.
pub fn build_dem_grid(
    area: &BBox,
    proj: &LocalProj,
    cache: &TileCache,
    cancel: &CancelFlag,
    allow_network: bool,
) -> Result<Option<DemGrid>, IngestError> {
    let (origin, width_m, height_m) = extent(area, proj);
    let cell_m = (width_m.max(height_m) / MAX_GRID_DIM as f32).max(20.0);
    let points = |length_m: f32| ((length_m / cell_m).ceil() as u32 + 1).clamp(2, MAX_GRID_DIM + 1);
    let (cols, rows) = (points(width_m), points(height_m));
    let position = |col: u32, row: u32| {
        proj.to_lon_lat(MetersXY::new(
            origin.x + col as f32 * cell_m,
            origin.y + row as f32 * cell_m,
        ))
    };

    let client = if allow_network {
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(20))
            .user_agent("urban-sim/0.1 (open urban mobility simulator)")
            .build();
        Some(client.map_err(|e| IngestError::Network(e.to_string()))?)
    } else {
        None
    };
    let corners = (position(0, 0), position(cols - 1, rows - 1));
    let zoom = choose_dem_zoom(area);
    let mosaic = Mosaic::load(corners.0, corners.1, zoom, cache, cancel, client.as_ref());
    let mosaic = match mosaic {
        Ok(mosaic) => mosaic,
        Err(IngestError::Cancelled) => return Err(IngestError::Cancelled),
        Err(err) => {
            tracing::warn!("no elevation data: {err}");
            return Ok(None);
        }
    };
    let heights = (0..rows)
        .flat_map(|row| (0..cols).map(move |col| (col, row)))
        .map(|(col, row)| mosaic.height(position(col, row)))
        .collect::<Option<Vec<f32>>>()
        .ok_or_else(|| IngestError::Dem("the elevation tiles do not cover the city".into()))?;
    Ok(Some(DemGrid::new(
        origin.x, origin.y, cell_m, cols, rows, heights,
    )?))
}

/// Terrain at sea level for cities without elevation data.
pub fn flat_dem_grid(area: &BBox, proj: &LocalProj) -> DemGrid {
    let (origin, width_m, height_m) = extent(area, proj);
    DemGrid::flat(origin.x, origin.y, width_m, height_m, 0.0)
}

/// South-western corner, width and height.
fn extent(area: &BBox, proj: &LocalProj) -> (MetersXY, f32, f32) {
    let origin = proj.to_local(LonLat::new(area.min_lon, area.min_lat));
    let end = proj.to_local(LonLat::new(area.max_lon, area.max_lat));
    (
        origin,
        (end.x - origin.x).max(50.0),
        (end.y - origin.y).max(50.0),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIZE: usize = 32;

    fn terrain(height: impl Fn(usize, usize) -> f32) -> Vec<f32> {
        (0..SIZE * SIZE)
            .map(|i| height(i % SIZE, i / SIZE))
            .collect()
    }

    #[test]
    fn terrarium_colours_and_tile_numbers() {
        assert_eq!(decode_terrarium_rgb(128, 0, 0), 0.0);
        assert_eq!(decode_terrarium_rgb(129, 0, 128), 256.5);
        let (x, y) = lon_lat_to_tile_f64(0.0, 0.0, 1);
        assert!((x - 1.0).abs() < 1e-6 && (y - 1.0).abs() < 1e-6);
    }

    #[test]
    fn single_wrong_pixels_are_replaced() {
        let slope = terrain(|x, _| 100.0 + 10.0 * x as f32);
        let mut damaged = slope.clone();
        // Values from a tile at the coast near Odesa.
        let wrong = [
            (15, 15, -1450.0),
            (16, 15, 1076.0),
            (15, 16, -486.0),
            (16, 16, 460.0),
        ];
        for (x, y, height) in wrong {
            damaged[y * SIZE + x] = height;
        }
        remove_spikes(&mut damaged, SIZE, SIZE);
        for (repaired, height) in damaged.iter().zip(&slope) {
            assert!(
                (repaired - height).abs() <= 20.0,
                "{repaired} instead of {height}"
            );
        }
    }

    #[test]
    fn steep_valleys_stay_as_they_are() {
        let valley = terrain(|x, _| 40.0 * x.abs_diff(16) as f32);
        let mut filtered = valley.clone();
        remove_spikes(&mut filtered, SIZE, SIZE);
        assert!(filtered == valley);
    }

    #[test]
    fn heights_are_interpolated_across_the_border_of_two_tiles() {
        let tile = |first: usize| {
            (0..TILE_SIZE * TILE_SIZE)
                .map(|i| (first + i % TILE_SIZE) as f32)
                .collect::<Vec<_>>()
        };
        let tiles = BTreeMap::from([((0, 0), tile(0)), ((1, 0), tile(TILE_SIZE))]);
        let mosaic = Mosaic { zoom: 1, tiles };
        // The border between the tiles is at the prime meridian.
        let height = mosaic.height(LonLat::new(0.0, 60.0)).unwrap();
        assert!((height - (TILE_SIZE as f32 - 0.5)).abs() < 1e-3, "{height}");
        assert!(mosaic.height(LonLat::new(10.0, -60.0)).is_none());
    }
}
