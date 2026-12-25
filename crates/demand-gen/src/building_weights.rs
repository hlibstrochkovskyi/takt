//! Homes, jobs and errands per junction, from buildings and points of interest.

use crate::error::DemandError;
use core_types::{
    AccessMask, BuildingRecord, BuildingUse, CityWorld, MetersXY, NodeId, PoiKind, PoiRecord,
    RoadClass,
};
use rstar::primitives::GeomWithData;
use rstar::RTree;
use serde::{Deserialize, Serialize};

/// Residential floor area per resident as derived from OSM outlines and storeys. Fitted to the
/// 2022 census in Darmstadt (500 m grid, R² 0.88). The same value gives 4 % too few residents in
/// Frankfurt. Other countries can differ more.
const FLOOR_AREA_PER_RESIDENT_M2: f64 = 80.0;
/// Residents per junction where the buildings are not mapped.
const RESIDENTS_PER_JUNCTION: f64 = 5.5;
/// Buildings are assumed to be mapped if at least this share of the junctions has homes nearby.
const MAPPED_HOMES_SHARE: f64 = 0.15;
const MAPPED_JOBS_SHARE: f64 = 0.10;
/// Largest distance between a building and the street it belongs to.
const MAX_SNAP_M: f32 = 350.0;
/// Floor area equivalent to one unit of the weight of a point of interest.
const POI_FLOOR_AREA_M2: f64 = 500.0;

/// Change of the demand in a district.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct DemandBrush {
    pub center: MetersXY,
    pub radius_m: f32,
    pub residents_multiplier: f32,
    pub jobs_multiplier: f32,
    pub added_residents: f32,
    pub added_jobs: f32,
}

/// Attraction per node, in m² of floor area.
#[derive(Debug, Clone)]
pub struct NodeActivityWeights {
    /// Nodes in the city that can be reached by car or on foot.
    pub routable_nodes: Vec<NodeId>,
    pub home_weight: Vec<f64>,
    pub work_weight: Vec<f64>,
    pub errand_weight: Vec<f64>,
}

/// What a building or a point of interest offers, in m² of floor area.
#[derive(Debug, Clone, Copy, Default)]
struct Offer {
    home: f64,
    work: f64,
    errand: f64,
}

impl Offer {
    fn of_building(b: &BuildingRecord) -> Self {
        // Floor area that counts at most, so that one exhibition hall does not outweigh a district,
        // and how much of it serves as home, workplace and destination of errands.
        let (most, home, work, errand) = match b.use_type {
            BuildingUse::Residential => (120_000.0, 1.0, 0.0, 0.03),
            // The census shows few residents in buildings with this guess.
            BuildingUse::Mixed => (60_000.0, 0.15, 0.45, 0.35),
            BuildingUse::Office => (75_000.0, 0.0, 1.35, 0.15),
            BuildingUse::Commercial => (40_000.0, 0.0, 0.85, 0.70),
            BuildingUse::Retail => (45_000.0, 0.0, 0.55, 1.45),
            BuildingUse::Industrial => (28_000.0, 0.0, 0.32, 0.0),
            BuildingUse::Education => (60_000.0, 0.0, 1.15, 0.35),
            BuildingUse::Healthcare => (60_000.0, 0.0, 0.95, 0.80),
            BuildingUse::Civic => (50_000.0, 0.0, 0.80, 0.65),
            BuildingUse::Unknown => (35_000.0, 0.25, 0.25, 0.12),
            BuildingUse::Outbuilding => return Self::default(),
        };
        let floor_area = b.footprint_area_m2 as f64 * b.levels.max(1.0) as f64;
        let floor_area = floor_area.min(most);
        Self {
            home: home * floor_area,
            work: work * floor_area,
            errand: errand * floor_area,
        }
    }

    fn of_poi(poi: &PoiRecord) -> Self {
        let (work, errand) = match poi.kind {
            PoiKind::OfficeCluster | PoiKind::University | PoiKind::School => (1.5, 0.3),
            PoiKind::TransitHub => (1.8, 1.6),
            PoiKind::Hospital | PoiKind::Airport => (1.2, 1.0),
            PoiKind::Mall | PoiKind::Stadium | PoiKind::Park | PoiKind::Other => (0.4, 1.4),
        };
        let floor_area = poi.weight as f64 * POI_FLOOR_AREA_M2;
        Self {
            home: 0.0,
            work: work * floor_area,
            errand: errand * floor_area,
        }
    }
}

/// Residents of the city according to its buildings, in steps of 5,000.
pub fn estimate_realistic_population(world: &CityWorld) -> u32 {
    let residents = match Junctions::find(world) {
        Ok(junctions) => {
            let weights = junctions.offers(world);
            if junctions.share_with(&weights.home_weight) >= MAPPED_HOMES_SHARE {
                weights.home_weight.iter().sum::<f64>() / FLOOR_AREA_PER_RESIDENT_M2
            } else {
                junctions.routable.len() as f64 * RESIDENTS_PER_JUNCTION
            }
        }
        Err(_) => 0.0,
    };
    (((residents / 5_000.0).round() as u32) * 5_000).clamp(5_000, 2_000_000)
}

/// Weights with the changes of `brushes`. Added residents and jobs are relative to
/// `base_population`, the population without them.
pub fn compute_node_weights_for_population(
    world: &CityWorld,
    brushes: &[DemandBrush],
    base_population: u32,
) -> Result<NodeActivityWeights, DemandError> {
    let junctions = Junctions::find(world)?;
    let mut weights = junctions.offers(world);
    junctions.fill_unmapped_areas(world, &mut weights);
    apply_brushes(world, brushes, base_population, &mut weights);
    Ok(weights)
}

/// Junctions within the city.
struct Junctions {
    routable: Vec<NodeId>,
    /// Those that demand is attached to: with car access if there are any, so that every mode is
    /// possible.
    targets: Vec<NodeId>,
}

impl Junctions {
    fn find(world: &CityWorld) -> Result<Self, DemandError> {
        let graph = &world.graph;
        let n = graph.num_nodes();
        let (mut car_out, mut car_in) = (vec![false; n], vec![false; n]);
        let mut walk = vec![false; n];
        for (e, access) in graph.edge_access.iter().enumerate() {
            let from = graph.edge_sources[e].as_usize();
            let to = graph.edge_targets[e].as_usize();
            if access.contains(AccessMask::CAR) {
                car_out[from] = true;
                car_in[to] = true;
            }
            if access.contains(AccessMask::WALK) {
                walk[from] = true;
                walk[to] = true;
            }
        }
        let has_car = |node: &NodeId| car_out[node.as_usize()] && car_in[node.as_usize()];
        let routable: Vec<NodeId> = (0..n as u32)
            .map(NodeId::new)
            .filter(|node| has_car(node) || walk[node.as_usize()])
            .filter(|node| in_city(world, graph.node_xy[node.as_usize()]))
            .collect();
        if routable.is_empty() {
            return Err(DemandError::NoRoutableNodes);
        }
        let mut targets: Vec<NodeId> = routable.iter().copied().filter(has_car).collect();
        if targets.is_empty() {
            targets.clone_from(&routable);
        }
        Ok(Self { routable, targets })
    }

    /// Adds up buildings and points of interest at the nearest junction.
    fn offers(&self, world: &CityWorld) -> NodeActivityWeights {
        let n = world.graph.num_nodes();
        let mut weights = NodeActivityWeights {
            routable_nodes: self.routable.clone(),
            home_weight: vec![0.0; n],
            work_weight: vec![0.0; n],
            errand_weight: vec![0.0; n],
        };
        let points = self.targets.iter().map(|&node| {
            let xy = world.graph.node_xy[node.as_usize()];
            GeomWithData::new([xy.x, xy.y], node)
        });
        let index = RTree::bulk_load(points.collect());
        let buildings = world
            .buildings
            .iter()
            .map(|b| (b.centroid, Offer::of_building(b)));
        let pois = world.pois.iter().map(|p| (p.xy, Offer::of_poi(p)));
        for (at, offer) in buildings.chain(pois).filter(|(at, _)| in_city(world, *at)) {
            let Some(nearest) = index.nearest_neighbor(&[at.x, at.y]) else {
                continue;
            };
            let [x, y] = *nearest.geom();
            if at.distance_to(MetersXY::new(x, y)) <= MAX_SNAP_M {
                let i = nearest.data.as_usize();
                weights.home_weight[i] += offer.home;
                weights.work_weight[i] += offer.work;
                weights.errand_weight[i] += offer.errand;
            }
        }
        weights
    }

    /// Share of the junctions that have some weight.
    fn share_with(&self, weight: &[f64]) -> f64 {
        let with = self
            .targets
            .iter()
            .filter(|n| weight[n.as_usize()] > 0.0)
            .count();
        with as f64 / self.targets.len() as f64
    }

    /// Guesses homes and jobs from the streets if most buildings are missing in OSM. Mapped
    /// districts keep more weight.
    fn fill_unmapped_areas(&self, world: &CityWorld, weights: &mut NodeActivityWeights) {
        let no_homes = self.share_with(&weights.home_weight) < MAPPED_HOMES_SHARE;
        let no_jobs = self.share_with(&weights.work_weight) < MAPPED_JOBS_SHARE;
        if !no_homes && !no_jobs {
            return;
        }
        let typical = |weight: &[f64]| {
            let known = weight.iter().filter(|&&w| w > 0.0).count();
            (weight.iter().sum::<f64>() / known.max(1) as f64).clamp(150.0, 4_500.0) / 3.0
        };
        let home_unit = typical(&weights.home_weight);
        let work_unit = typical(&weights.work_weight);
        let class = best_road_class(world);
        let radius = |node: &NodeId| {
            world.graph.node_xy[node.as_usize()].distance_to(MetersXY::new(0.0, 0.0)) as f64
        };
        let city_radius = self.targets.iter().map(radius).fold(1.0, f64::max);
        for node in &self.targets {
            let i = node.as_usize();
            let r = radius(node) / city_radius;
            if no_homes && weights.home_weight[i] <= 0.0 {
                let street = match class[i] {
                    RoadClass::Residential | RoadClass::LivingStreet => 2.2,
                    RoadClass::Tertiary => 1.5,
                    RoadClass::Secondary => 1.0,
                    _ => 0.3,
                };
                weights.home_weight[i] = street * (0.4 + 0.8 * r) * home_unit;
            }
            if no_jobs && weights.work_weight[i] <= 0.0 {
                let street = match class[i] {
                    RoadClass::Primary => 2.5,
                    RoadClass::Secondary => 1.8,
                    RoadClass::Tertiary => 1.0,
                    _ => 0.3,
                };
                weights.work_weight[i] = street * (0.25 + 1.5 * (-2.2 * r * r).exp()) * work_unit;
            }
            if weights.errand_weight[i] <= 0.0 {
                weights.errand_weight[i] =
                    0.5 * weights.work_weight[i] + 0.1 * weights.home_weight[i];
            }
        }
    }
}

fn in_city(world: &CityWorld, at: MetersXY) -> bool {
    world.meta.bbox.contains(world.meta.proj.to_lon_lat(at))
}

/// Most important road at each node.
fn best_road_class(world: &CityWorld) -> Vec<RoadClass> {
    let graph = &world.graph;
    let mut best = vec![RoadClass::Track; graph.num_nodes()];
    for (e, &class) in graph.edge_road_class.iter().enumerate() {
        for node in [graph.edge_sources[e], graph.edge_targets[e]] {
            let best = &mut best[node.as_usize()];
            *best = (*best).min(class);
        }
    }
    best
}

/// Multiplies and then adds, so that the order of the brushes does not matter. Changes are
/// strongest at the centre of a brush.
fn apply_brushes(
    world: &CityWorld,
    brushes: &[DemandBrush],
    base_population: u32,
    weights: &mut NodeActivityWeights,
) {
    let per_person =
        |weight: &[f64]| weight.iter().sum::<f64>().max(1.0) / base_population.max(1_000) as f64;
    let home_unit = per_person(&weights.home_weight);
    let work_unit = per_person(&weights.work_weight);
    let mut added = Vec::new();
    for brush in brushes {
        let r2 = brush.radius_m.max(10.0).powi(2);
        let affected: Vec<(usize, f64)> = weights
            .routable_nodes
            .iter()
            .filter_map(|node| {
                let d2 = world.graph.node_xy[node.as_usize()].distance_sq(brush.center);
                (d2 <= r2).then(|| (node.as_usize(), (1.0 - d2 / r2).max(0.05) as f64))
            })
            .collect();
        let total: f64 = affected.iter().map(|&(_, strength)| strength).sum();
        for (i, strength) in affected {
            let factor = |multiplier: f32| 1.0 + (multiplier.max(0.0) as f64 - 1.0) * strength;
            weights.home_weight[i] *= factor(brush.residents_multiplier);
            weights.work_weight[i] *= factor(brush.jobs_multiplier);
            let share = strength / total;
            let homes = brush.added_residents.max(0.0) as f64 * home_unit * share;
            let jobs = brush.added_jobs.max(0.0) as f64 * work_unit * share;
            added.push((i, homes, jobs));
        }
    }
    for (i, homes, jobs) in added {
        weights.home_weight[i] += homes;
        weights.work_weight[i] += jobs;
    }
}
