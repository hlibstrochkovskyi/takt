use core_types::{CityWorld, MetersXY};
use std::collections::HashMap;

/// Building floor area on a grid. Stands in for parking pressure at the destination and for car
/// ownership at home, which both follow density.
#[derive(Debug, Clone, Default)]
pub struct ParkingDensityGrid {
    floor_area_m2: HashMap<(i32, i32), f32>,
}

const CELL_M: f32 = 250.0;
/// Density is measured over 3 × 3 cells.
const WINDOW_KM2: f32 = 9.0 * CELL_M * CELL_M / 1e6;
/// Floor area in m² per km² of a suburb and of a dense city centre.
const SUBURB_DENSITY: f32 = 120_000.0;
const CENTRE_DENSITY: f32 = 1_200_000.0;

/// Search and walk time relative to the configured parking time, suburb to centre.
const PARKING_TIME: (f32, f32) = (0.85, 1.85);
/// Share of residents with a car at hand, suburb to centre.
const CAR_AVAILABILITY: (f32, f32) = (0.88, 0.54);
const DEFAULT_CAR_AVAILABILITY: f32 = 0.80;

fn cell(xy: MetersXY) -> (i32, i32) {
    let index = |v: f32| (v / CELL_M).floor() as i32;
    (index(xy.x), index(xy.y))
}

fn between((low, high): (f32, f32), t: f32) -> f32 {
    low + (high - low) * t
}

impl ParkingDensityGrid {
    pub fn build(world: &CityWorld) -> Self {
        let mut floor_area_m2 = HashMap::new();
        for b in &world.buildings {
            *floor_area_m2.entry(cell(b.centroid)).or_insert(0.0) +=
                b.footprint_area_m2.max(20.0) * b.levels.max(1.0);
        }
        Self { floor_area_m2 }
    }

    /// How central a place is, from 0 (suburb) to 1 (centre). `None` without building data.
    fn centrality(&self, xy: MetersXY) -> Option<f32> {
        if self.floor_area_m2.is_empty() {
            return None;
        }
        let (cx, cy) = cell(xy);
        let floor_area: f32 = (-1..=1)
            .flat_map(|dx| (-1..=1).map(move |dy| (cx + dx, cy + dy)))
            .filter_map(|c| self.floor_area_m2.get(&c))
            .sum();
        let density = floor_area / WINDOW_KM2;
        let t = ((density - SUBURB_DENSITY) / (CENTRE_DENSITY - SUBURB_DENSITY)).clamp(0.0, 1.0);
        Some(t * t * (3.0 - 2.0 * t))
    }

    /// Time to park and walk to the destination in seconds.
    pub fn overhead_s(&self, destination: MetersXY, base_s: f32) -> f32 {
        self.centrality(destination)
            .map_or(base_s, |t| base_s * between(PARKING_TIME, t))
    }

    /// Probability that a resident of `home` has a car available.
    pub fn car_availability(&self, home: MetersXY) -> f32 {
        self.centrality(home)
            .map_or(DEFAULT_CAR_AVAILABILITY, |t| between(CAR_AVAILABILITY, t))
    }
}
