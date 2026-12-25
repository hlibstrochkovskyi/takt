use crate::error::DemandError;
use core_types::{AccessMask, BuildingUse, CityWorld, MetersXY, NodeId, PoiKind, RoadClass};
use rstar::{PointDistance, RTree, RTreeObject, AABB};
use serde::{Deserialize, Serialize};

/// Optional interactive sandbox brush allowing users to boost or inject population/jobs in a district.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct DemandBrush {
    pub center: MetersXY,
    pub radius_m: f32,
    pub residents_multiplier: f32,
    pub jobs_multiplier: f32,
    pub added_residents: f32,
    pub added_jobs: f32,
}

#[derive(Debug, Clone)]
pub struct NodeActivityWeights {
    /// Routable road nodes participating in car/walk demand generation.
    pub routable_nodes: Vec<NodeId>,
    /// Parallel to `graph.num_nodes()`: relative residential weight per road node.
    pub home_weight: Vec<f64>,
    /// Parallel to `graph.num_nodes()`: relative workplace/education weight per road node.
    pub work_weight: Vec<f64>,
    /// Parallel to `graph.num_nodes()`: relative retail/errand/leisure attraction weight per road node.
    pub errand_weight: Vec<f64>,
    /// True if a node has at least one outgoing CAR edge.
    pub is_car_node: Vec<bool>,
}

struct NodePoint {
    node: NodeId,
    xy: [f32; 2],
}

impl RTreeObject for NodePoint {
    type Envelope = AABB<[f32; 2]>;
    fn envelope(&self) -> Self::Envelope {
        AABB::from_point(self.xy)
    }
}

impl PointDistance for NodePoint {
    fn distance_2(&self, point: &[f32; 2]) -> f32 {
        let dx = self.xy[0] - point[0];
        let dy = self.xy[1] - point[1];
        dx * dx + dy * dy
    }
}

/// Estimates a realistic resident population for the loaded city bbox by blending OSM residential
/// gross floor area (`footprint_m2 * levels / 38 m²/person`) with road-network density when OSM
/// building coverage is partial, clamped to sensible urban densities (`1,500 .. 16,000 / km²`).
pub fn estimate_realistic_population(world: &CityWorld) -> u32 {
    let area_km2 = world.meta.area_km2.max(0.25);

    // 1. Accumulate residential-equivalent gross floor area (GFA) inside the user bbox
    let mut res_gfa_m2 = 0.0f64;
    let mut total_footprint_m2 = 0.0f64;
    for b in &world.buildings {
        let ll = world.meta.proj.to_lon_lat(b.centroid);
        if !world.meta.bbox.contains(ll) {
            continue;
        }
        let fp = (b.footprint_area_m2 as f64).clamp(15.0, 25_000.0);
        total_footprint_m2 += fp;
        let gfa = (fp * (b.levels.max(1.0) as f64)).min(120_000.0);
        match b.use_type {
            BuildingUse::Residential => res_gfa_m2 += gfa,
            BuildingUse::Mixed => res_gfa_m2 += gfa * 0.45,
            BuildingUse::Unknown => res_gfa_m2 += gfa * 0.26,
            _ => {}
        }
    }

    // Coverage ratio: typical European urban fabric has 12–35% ground footprint coverage
    let coverage = (total_footprint_m2 / (area_km2 * 1_000_000.0)).clamp(0.0, 0.6);
    let gfa_confidence = ((coverage - 0.03) / 0.14).clamp(0.0, 1.0);
    // ~52 m² gross residential floor area per resident (accounts for walls, circulation,
    // ground-floor retail, and bbox-based footprint overestimation in cached bundles).
    let gfa_pop = res_gfa_m2 / 52.0;

    // 2. Road-network density fallback (count ONLY nodes inside the user bbox, excluding ingest buffer)
    let mut in_bbox_nodes = 0usize;
    for &xy in &world.graph.node_xy {
        if world.meta.bbox.contains(world.meta.proj.to_lon_lat(xy)) {
            in_bbox_nodes += 1;
        }
    }
    let nodes_per_km2 = (in_bbox_nodes as f64) / area_km2;
    let road_density_per_km2 = (nodes_per_km2 * 5.2).clamp(1_800.0, 7_500.0);
    let road_pop = road_density_per_km2 * area_km2;

    let blended_density = (gfa_confidence * (gfa_pop / area_km2)
        + (1.0 - gfa_confidence) * (road_pop / area_km2))
        .clamp(1_500.0, 9_500.0);
    let clamped = (blended_density * area_km2).clamp(5_000.0, 2_000_000.0);

    // Round cleanly to nearest 5,000 for crisp UI slider display
    (((clamped / 5_000.0).round() as u32) * 5_000).clamp(5_000, 2_000_000)
}

/// Computes per-road-node residential, workplace, and errand weights from OSM buildings, POIs,
/// and optional user `DemandBrush` overrides, with automatic road-network fallback when buildings are sparse.
pub fn compute_node_weights(
    world: &CityWorld,
    brushes: &[DemandBrush],
) -> Result<NodeActivityWeights, DemandError> {
    let base_pop = estimate_realistic_population(world).max(1_000);
    compute_node_weights_for_population(world, brushes, base_pop)
}

/// Computes per-road-node activity weights with brush additive increments scaled precisely
/// to the city's natural weight per resident (`natural_home_sum / base_pop`), applying all
/// multipliers commutatively before additive increments so brush order never alters OD results.
pub fn compute_node_weights_for_population(
    world: &CityWorld,
    brushes: &[DemandBrush],
    base_population: u32,
) -> Result<NodeActivityWeights, DemandError> {
    let n = world.graph.num_nodes();
    if n == 0 {
        return Err(DemandError::NoRoutableNodes);
    }

    // Identify car-routable and walk-routable nodes (prefer snapping demand to nodes that have
    // both outgoing and incoming connectivity inside the user's bbox!)
    let mut has_car_out = vec![false; n];
    let mut has_car_in = vec![false; n];
    let mut has_walk = vec![false; n];
    let mut node_best_class = vec![RoadClass::Track; n];

    for e in 0..world.graph.num_edges() {
        let u = world.graph.edge_sources[e].as_usize();
        let v = world.graph.edge_targets[e].as_usize();
        let acc = world.graph.edge_access[e];
        let rc = world.graph.edge_road_class[e];
        if acc.contains(AccessMask::CAR) {
            has_car_out[u] = true;
            has_car_in[v] = true;
        }
        if acc.contains(AccessMask::WALK) {
            has_walk[u] = true;
            has_walk[v] = true;
        }
        if rc < node_best_class[u] {
            node_best_class[u] = rc;
        }
        if rc < node_best_class[v] {
            node_best_class[v] = rc;
        }
    }

    let is_car_node: Vec<bool> = (0..n).map(|i| has_car_out[i] && has_car_in[i]).collect();

    // Prefer snapping buildings to car+walk nodes inside user_bbox; fall back to any routable node
    let mut snap_points = Vec::new();
    let mut routable_nodes = Vec::new();
    for i in 0..n {
        if !is_car_node[i] && !has_walk[i] {
            continue;
        }
        let xy = world.graph.node_xy[i];
        let ll = world.meta.proj.to_lon_lat(xy);
        if !world.meta.bbox.contains(ll) {
            continue;
        }
        let nid = NodeId::new(i as u32);
        routable_nodes.push(nid);
        // Prefer car-connected nodes as snapping targets for buildings so trips can use either Car or Walk
        if is_car_node[i] {
            snap_points.push(NodePoint {
                node: nid,
                xy: [xy.x, xy.y],
            });
        }
    }

    if snap_points.is_empty() {
        for &nid in &routable_nodes {
            let xy = world.graph.node_xy[nid.as_usize()];
            snap_points.push(NodePoint {
                node: nid,
                xy: [xy.x, xy.y],
            });
        }
    }
    if routable_nodes.is_empty() || snap_points.is_empty() {
        return Err(DemandError::NoRoutableNodes);
    }

    let snap_tree = RTree::bulk_load(snap_points);

    let mut home_weight = vec![0.0f64; n];
    let mut work_weight = vec![0.0f64; n];
    let mut errand_weight = vec![0.0f64; n];

    // 1. Accumulate building floor-area weights onto nearest snapped road node
    for b in &world.buildings {
        let ll = world.meta.proj.to_lon_lat(b.centroid);
        if !world.meta.bbox.contains(ll) {
            continue;
        }
        let Some(nearest) = snap_tree.nearest_neighbor(&[b.centroid.x, b.centroid.y]) else {
            continue;
        };
        if nearest.distance_2(&[b.centroid.x, b.centroid.y]) > 350.0 * 350.0 {
            continue;
        }
        let idx = nearest.node.as_usize();
        // Effective gross floor area capped by building typology so single giant warehouses /
        // exhibition halls (e.g. trade fair halls) don't overpower dense multi-block downtown cores.
        let raw_gfa = (b.footprint_area_m2 as f64) * (b.levels.max(1.0) as f64);
        let gfa = raw_gfa.min(120_000.0);

        match b.use_type {
            BuildingUse::Residential => {
                home_weight[idx] += gfa * 1.0;
                errand_weight[idx] += gfa * 0.03;
            }
            BuildingUse::Mixed => {
                home_weight[idx] += gfa * 0.55;
                work_weight[idx] += gfa.min(60_000.0) * 0.45;
                errand_weight[idx] += gfa.min(60_000.0) * 0.35;
            }
            BuildingUse::Office => {
                work_weight[idx] += gfa.min(75_000.0) * 1.35;
                errand_weight[idx] += gfa.min(60_000.0) * 0.18;
            }
            BuildingUse::Commercial => {
                let eff = gfa.min(40_000.0);
                work_weight[idx] += eff * 0.85;
                errand_weight[idx] += eff * 0.70;
            }
            BuildingUse::Retail => {
                let eff = gfa.min(45_000.0);
                work_weight[idx] += eff * 0.55;
                errand_weight[idx] += eff * 1.45;
            }
            BuildingUse::Industrial => {
                work_weight[idx] += gfa.min(28_000.0) * 0.32;
            }
            BuildingUse::Education => {
                work_weight[idx] += gfa.min(60_000.0) * 1.15;
                errand_weight[idx] += gfa.min(60_000.0) * 0.35;
            }
            BuildingUse::Healthcare => {
                work_weight[idx] += gfa.min(60_000.0) * 0.95;
                errand_weight[idx] += gfa.min(60_000.0) * 0.80;
            }
            BuildingUse::Civic => {
                work_weight[idx] += gfa.min(50_000.0) * 0.80;
                errand_weight[idx] += gfa.min(50_000.0) * 0.65;
            }
            BuildingUse::Outbuilding => {}
            BuildingUse::Unknown => {
                home_weight[idx] += gfa.min(50_000.0) * 0.50;
                work_weight[idx] += gfa.min(35_000.0) * 0.25;
                errand_weight[idx] += gfa.min(35_000.0) * 0.12;
            }
        }
    }

    // 2. Accumulate POI attraction weights (works even when building polygons are missing!)
    for poi in &world.pois {
        let ll = world.meta.proj.to_lon_lat(poi.xy);
        if !world.meta.bbox.contains(ll) {
            continue;
        }
        let Some(nearest) = snap_tree.nearest_neighbor(&[poi.xy.x, poi.xy.y]) else {
            continue;
        };
        if nearest.distance_2(&[poi.xy.x, poi.xy.y]) > 350.0 * 350.0 {
            continue;
        }
        let idx = nearest.node.as_usize();
        let w = (poi.weight as f64) * 500.0;
        match poi.kind {
            PoiKind::OfficeCluster | PoiKind::University | PoiKind::School => {
                work_weight[idx] += w * 1.5;
                errand_weight[idx] += w * 0.3;
            }
            PoiKind::TransitHub => {
                work_weight[idx] += w * 1.8;
                errand_weight[idx] += w * 1.6;
            }
            PoiKind::Hospital | PoiKind::Airport => {
                work_weight[idx] += w * 1.2;
                errand_weight[idx] += w * 1.0;
            }
            PoiKind::Mall | PoiKind::Stadium | PoiKind::Park | PoiKind::Other => {
                work_weight[idx] += w * 0.4;
                errand_weight[idx] += w * 1.4;
            }
        }
    }

    // 3. Sparse-building coverage fallback: if <15% of car-routable nodes received building
    // weights (e.g. only downtown is mapped in OSM), blend road-hierarchy weights onto unweighted nodes!
    let car_node_count = routable_nodes
        .iter()
        .filter(|nid| is_car_node[nid.as_usize()])
        .count()
        .max(1);
    let weighted_home_nodes = routable_nodes
        .iter()
        .filter(|nid| home_weight[nid.as_usize()] > 0.0)
        .count();
    let weighted_work_nodes = routable_nodes
        .iter()
        .filter(|nid| work_weight[nid.as_usize()] > 0.0)
        .count();
    let sparse_home = (weighted_home_nodes as f64 / car_node_count as f64) < 0.15;
    let sparse_work = (weighted_work_nodes as f64 / car_node_count as f64) < 0.10;

    if sparse_home || sparse_work {
        let any_car_nodes = routable_nodes.iter().any(|nid| is_car_node[nid.as_usize()]);
        let mut max_r = 1.0f32;
        for &nid in &routable_nodes {
            let xy = world.graph.node_xy[nid.as_usize()];
            let r = (xy.x * xy.x + xy.y * xy.y).sqrt();
            if r > max_r {
                max_r = r;
            }
        }
        // Scale fallback weights relative to median existing node weight so mapped downtown stays dominant
        let mean_home = if weighted_home_nodes > 0 {
            home_weight.iter().sum::<f64>() / (weighted_home_nodes as f64)
        } else {
            250.0
        };
        let mean_work = if weighted_work_nodes > 0 {
            work_weight.iter().sum::<f64>() / (weighted_work_nodes as f64)
        } else {
            250.0
        };
        let fallback_home_unit = (mean_home * 0.35).clamp(50.0, 1500.0);
        let fallback_work_unit = (mean_work * 0.30).clamp(50.0, 1500.0);

        for &nid in &routable_nodes {
            let idx = nid.as_usize();
            if any_car_nodes && !is_car_node[idx] {
                continue;
            }
            let xy = world.graph.node_xy[idx];
            let norm_r = ((xy.x * xy.x + xy.y * xy.y).sqrt() / max_r).clamp(0.0, 1.0) as f64;
            let rc = node_best_class[idx];
            if sparse_home && home_weight[idx] <= 0.0 {
                let street_mult = match rc {
                    RoadClass::Residential | RoadClass::LivingStreet => 2.2,
                    RoadClass::Tertiary => 1.5,
                    RoadClass::Secondary => 1.0,
                    _ => 0.3,
                };
                home_weight[idx] += street_mult * (0.4 + 0.8 * norm_r) * fallback_home_unit;
            }
            if sparse_work && work_weight[idx] <= 0.0 {
                let street_mult = match rc {
                    RoadClass::Primary => 2.5,
                    RoadClass::Secondary => 1.8,
                    RoadClass::Tertiary => 1.0,
                    _ => 0.3,
                };
                let center_bias = (-2.2 * norm_r * norm_r).exp();
                work_weight[idx] += street_mult * (0.25 + 1.5 * center_bias) * fallback_work_unit;
            }
            if errand_weight[idx] <= 0.0 {
                errand_weight[idx] += 20.0;
            }
        }
    }

    // Ensure errand_weight is non-zero wherever work_weight exists
    let total_errand: f64 = errand_weight.iter().sum();
    if total_errand < 1e-3 {
        for i in 0..n {
            errand_weight[i] = work_weight[i] * 0.5 + home_weight[i] * 0.1;
        }
    }

    // 4. Apply user interactive DemandBrush overrides COMMUTATIVELY (order-independent!):
    //    First compute the natural total weight per resident/job so `added_residents` / `added_jobs`
    //    produce the exact intended share of city demand regardless of building tag density;
    //    then apply the product of all multipliers to base weights, and finally add all increments.
    if !brushes.is_empty() {
        let base_pop_f = (base_population.max(1_000)) as f64;
        let nat_home_sum: f64 = home_weight.iter().sum::<f64>().max(1.0);
        let nat_work_sum: f64 = work_weight.iter().sum::<f64>().max(1.0);
        let home_unit = nat_home_sum / base_pop_f;
        let work_unit = nat_work_sum / base_pop_f;

        let mut home_mult_acc = vec![1.0f64; n];
        let mut work_mult_acc = vec![1.0f64; n];
        let mut home_add_acc = vec![0.0f64; n];
        let mut work_add_acc = vec![0.0f64; n];

        for brush in brushes {
            let r2 = (brush.radius_m.max(10.0)) * (brush.radius_m.max(10.0));
            let mut affected = Vec::new();
            for &nid in &routable_nodes {
                let xy = world.graph.node_xy[nid.as_usize()];
                let dx = xy.x - brush.center.x;
                let dy = xy.y - brush.center.y;
                let d2 = dx * dx + dy * dy;
                if d2 <= r2 {
                    let falloff = (1.0 - d2 / r2).max(0.05) as f64;
                    affected.push((nid.as_usize(), falloff));
                }
            }
            if affected.is_empty() {
                continue;
            }
            let sum_f: f64 = affected.iter().map(|&(_, f)| f).sum();
            for (idx, falloff) in affected {
                let share = falloff / sum_f;
                if brush.residents_multiplier >= 0.0
                    && (brush.residents_multiplier - 1.0).abs() > 1e-4
                {
                    let m = 1.0 + ((brush.residents_multiplier as f64) - 1.0) * falloff;
                    home_mult_acc[idx] *= m.max(0.0);
                }
                if brush.jobs_multiplier >= 0.0 && (brush.jobs_multiplier - 1.0).abs() > 1e-4 {
                    let m = 1.0 + ((brush.jobs_multiplier as f64) - 1.0) * falloff;
                    work_mult_acc[idx] *= m.max(0.0);
                }
                if brush.added_residents > 0.0 {
                    home_add_acc[idx] += (brush.added_residents as f64) * home_unit * share;
                }
                if brush.added_jobs > 0.0 {
                    work_add_acc[idx] += (brush.added_jobs as f64) * work_unit * share;
                }
            }
        }

        for i in 0..n {
            home_weight[i] = home_weight[i] * home_mult_acc[i] + home_add_acc[i];
            work_weight[i] = work_weight[i] * work_mult_acc[i] + work_add_acc[i];
        }
    }

    Ok(NodeActivityWeights {
        routable_nodes,
        home_weight,
        work_weight,
        errand_weight,
        is_car_node,
    })
}
