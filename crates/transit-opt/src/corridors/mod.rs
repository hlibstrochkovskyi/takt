//! Corridors in which new lines could run: found from the demand, routed once for every mode and
//! then combined into networks by the search.

mod columns;
mod depots;
mod discover;
mod hubs;
mod routes;
mod spines;

pub(crate) use columns::corridors_for_unmet_trips;
pub use depots::{demand_depot_sites, pick_depot_site_near, road_depot_sites, DepotSite};
pub use discover::discover_corridors;
pub use routes::CorridorRoutes;

use core_types::geo::point_in_polygon;
use core_types::{CityWorld, MetersXY};
use demand_gen::H3ZoneSummary;
use transit_model::TransitMode;

/// Weight of a job compared with a resident as a source of trips.
const JOB_WEIGHT: f32 = 1.15;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CorridorRole {
    /// Through the centre or between hubs.
    Trunk,
    /// From a residential district to the nearest hub.
    Feeder,
    /// Between outer districts, past the centre.
    Ring,
}

impl CorridorRole {
    /// Feeders are too weak for anything but buses, and rings for a metro.
    pub fn allows(self, mode: TransitMode) -> bool {
        match self {
            Self::Feeder => mode == TransitMode::Bus,
            Self::Ring => mode != TransitMode::Metro,
            Self::Trunk => true,
        }
    }
}

#[derive(Debug, Clone)]
pub struct CandidateCorridor {
    pub label: String,
    pub role: CorridorRole,
    /// Both ends and the hubs in between.
    pub points: Vec<MetersXY>,
    pub length_m: f32,
    /// Steepest slope of the ground along the straight lines between the points.
    pub max_grade_pct: f32,
}

impl CandidateCorridor {
    fn new(world: &CityWorld, role: CorridorRole, label: String, points: Vec<MetersXY>) -> Self {
        let legs = || points.windows(2).map(|w| (w[0], w[1]));
        Self {
            label,
            role,
            length_m: legs().map(|(a, b)| a.distance_to(b)).sum(),
            max_grade_pct: legs()
                .map(|(a, b)| ground_slope_pct(world, a, b))
                .fold(0.0, f32::max),
            points,
        }
    }

    pub fn start(&self) -> MetersXY {
        self.points[0]
    }

    pub fn end(&self) -> MetersXY {
        self.points[self.points.len() - 1]
    }

    /// True if both ends are within `radius_m` of `a` and `b`, in any order.
    fn connects(&self, a: MetersXY, b: MetersXY, radius_m: f32) -> bool {
        let near = |p: MetersXY, q: MetersXY| p.distance_to(q) < radius_m;
        let (start, end) = (self.start(), self.end());
        near(start, a) && near(end, b) || near(start, b) && near(end, a)
    }

    /// Points to route through, without those too close to their neighbours.
    pub fn anchors(&self) -> Vec<MetersXY> {
        const MIN_GAP_M: f32 = 220.0;
        let end = self.end();
        let mut anchors = vec![self.start()];
        for &hub in &self.points[1..self.points.len() - 1] {
            let last = anchors[anchors.len() - 1];
            if last.distance_to(hub) >= MIN_GAP_M && hub.distance_to(end) >= MIN_GAP_M {
                anchors.push(hub);
            }
        }
        anchors.push(end);
        anchors
    }
}

fn activity(zone: &H3ZoneSummary) -> f32 {
    zone.residents as f32 + JOB_WEIGHT * zone.jobs as f32
}

/// Longer side of the area covered by the zones.
fn city_span_m(zones: &[H3ZoneSummary]) -> f32 {
    let extent = |coordinate: fn(&H3ZoneSummary) -> f32| {
        let values = zones.iter().map(coordinate);
        values.clone().fold(f32::MIN, f32::max) - values.fold(f32::MAX, f32::min)
    };
    if zones.is_empty() {
        return 800.0;
    }
    extent(|z| z.center_xy.x)
        .max(extent(|z| z.center_xy.y))
        .max(800.0)
}

fn is_in_water(world: &CityWorld, xy: MetersXY) -> bool {
    world.water_bodies.iter().any(|water| {
        (water.bbox_min.x..=water.bbox_max.x).contains(&xy.x)
            && (water.bbox_min.y..=water.bbox_max.y).contains(&xy.y)
            && point_in_polygon(xy, &water.outer_ring)
    })
}

fn ground_slope_pct(world: &CityWorld, a: MetersXY, b: MetersXY) -> f32 {
    let length_m = a.distance_to(b).max(1.0);
    let steps = ((length_m / 80.0).ceil() as usize).clamp(2, 60);
    let height = |k: usize| {
        let t = k as f32 / steps as f32;
        world
            .dem
            .sample(MetersXY::new(a.x + t * (b.x - a.x), a.y + t * (b.y - a.y)))
    };
    let rise_m = (0..steps)
        .map(|k| (height(k + 1) - height(k)).abs())
        .fold(0.0, f32::max);
    rise_m / (length_m / steps as f32) * 100.0
}

/// Position of the closest point on the line from `a` (0) to `b` (1), and its distance from `p`.
fn project(p: MetersXY, a: MetersXY, b: MetersXY) -> (f32, f32) {
    let (dx, dy) = (b.x - a.x, b.y - a.y);
    let t = ((p.x - a.x) * dx + (p.y - a.y) * dy) / (dx * dx + dy * dy).max(1.0);
    let t = t.clamp(0.0, 1.0);
    (t, p.distance_to(MetersXY::new(a.x + t * dx, a.y + t * dy)))
}

#[cfg(test)]
mod tests;
