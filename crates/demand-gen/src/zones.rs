//! Hexagonal zones and the choice of a destination zone.

use crate::building_weights::NodeActivityWeights;
use crate::error::DemandError;
use crate::prng::Weighted;
use core_types::{CityWorld, LonLat, MetersXY, NodeId};
use h3o::{CellIndex, LatLng, Resolution};
use rayon::prelude::*;
use std::collections::BTreeMap;

/// H3 cell with the places in it.
#[derive(Debug, Clone)]
pub struct Zone {
    pub cell: CellIndex,
    pub center_xy: MetersXY,
    pub ring_xy: Vec<MetersXY>,
    pub homes: Weighted<NodeId>,
    pub jobs: Weighted<NodeId>,
    pub errands: Weighted<NodeId>,
}

/// Cells of about 0.1 km² in a city and 0.7 or 5 km² in larger regions, as the choice of a
/// destination takes time in proportion to the square of their number.
fn resolution(area_km2: f64) -> Resolution {
    if area_km2 <= 95.0 {
        Resolution::Nine
    } else if area_km2 <= 450.0 {
        Resolution::Eight
    } else {
        Resolution::Seven
    }
}

pub fn build_zones(
    world: &CityWorld,
    weights: &NodeActivityWeights,
) -> Result<Vec<Zone>, DemandError> {
    let resolution = resolution(world.meta.area_km2);
    let proj = &world.meta.proj;
    let local = |p: LatLng| proj.to_local(LonLat::new(p.lng(), p.lat()));
    let mut zones: BTreeMap<CellIndex, Zone> = BTreeMap::new();
    for &node in &weights.routable_nodes {
        let i = node.as_usize();
        let (home, work, errand) = (
            weights.home_weight[i],
            weights.work_weight[i],
            weights.errand_weight[i],
        );
        if home + work + errand <= 0.0 {
            continue;
        }
        let at = proj.to_lon_lat(world.graph.node_xy[i]);
        let Ok(at) = LatLng::new(at.lat, at.lon) else {
            continue;
        };
        let cell = at.to_cell(resolution);
        let zone = zones.entry(cell).or_insert_with(|| {
            let mut ring_xy: Vec<_> = cell.boundary().iter().map(|&v| local(v)).collect();
            ring_xy.extend(ring_xy.first().copied());
            Zone {
                cell,
                center_xy: local(cell.into()),
                ring_xy,
                homes: Weighted::default(),
                jobs: Weighted::default(),
                errands: Weighted::default(),
            }
        });
        zone.homes.push(node, home);
        zone.jobs.push(node, work);
        zone.errands.push(node, errand);
    }
    if zones.is_empty() {
        return Err(DemandError::NoRoutableNodes);
    }
    Ok(zones.into_values().take(u16::MAX as usize).collect())
}

/// How the attraction of a destination falls with the distance:
/// `exp(-d / scale) / (1 + (d / half)^power)`.
struct Decay {
    scale_m: f64,
    half_m: f64,
    power: f64,
    /// Distance assumed within a zone.
    min_m: f64,
    /// Factor on destinations in the home zone.
    same_zone: f64,
}

const COMMUTE: Decay = Decay {
    scale_m: 8_000.0,
    half_m: 3_000.0,
    power: 1.2,
    min_m: 300.0,
    same_zone: 0.35,
};

const ERRAND: Decay = Decay {
    scale_m: 1_540.0,
    half_m: 800.0,
    power: 1.3,
    min_m: 200.0,
    same_zone: 1.0,
};

/// Destination zones to choose from in each origin zone.
pub struct Gravity {
    pub jobs: Vec<Weighted<u16>>,
    pub errands: Vec<Weighted<u16>>,
}

impl Gravity {
    pub fn new(zones: &[Zone]) -> Self {
        Self {
            jobs: destinations(zones, &COMMUTE, |zone| zone.jobs.total()),
            errands: destinations(zones, &ERRAND, |zone| zone.errands.total()),
        }
    }
}

fn destinations(
    zones: &[Zone],
    decay: &Decay,
    attraction: impl Fn(&Zone) -> f64 + Sync,
) -> Vec<Weighted<u16>> {
    zones
        .par_iter()
        .map(|from| {
            let weight = |to: &Zone| {
                let d = from.center_xy.distance_to(to.center_xy) as f64;
                let d = d.max(decay.min_m);
                let same = if to.cell == from.cell && zones.len() > 1 {
                    decay.same_zone
                } else {
                    1.0
                };
                let falloff = 1.0 + (d / decay.half_m).powf(decay.power);
                attraction(to) * same * (-d / decay.scale_m).exp() / falloff
            };
            zones
                .iter()
                .zip(0..)
                .map(|(to, i)| (i, weight(to)))
                .collect()
        })
        .collect()
}
