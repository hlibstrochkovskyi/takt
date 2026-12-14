use crate::osm_raw::{classify_poi_tags, OsmBuildingWay, OsmRawData};
use core_types::geo::{point_in_polygon, polygon_area_and_centroid};
use core_types::{
    BuildingId, BuildingRecord, BuildingUse, InferenceTier, LocalProj, MetersXY, PoiId, PoiRecord,
};
use rstar::{RTree, RTreeObject, AABB};

struct LanduseItem {
    ring: Vec<MetersXY>,
    aabb: AABB<[f32; 2]>,
    area_m2: f32,
    use_type: BuildingUse,
}

impl RTreeObject for LanduseItem {
    type Envelope = AABB<[f32; 2]>;
    fn envelope(&self) -> Self::Envelope {
        self.aabb
    }
}

struct PoiPoint {
    xy: [f32; 2],
    weight: f32,
}

impl RTreeObject for PoiPoint {
    type Envelope = AABB<[f32; 2]>;
    fn envelope(&self) -> Self::Envelope {
        AABB::from_point(self.xy)
    }
}

fn is_residential_tag(building: &str) -> bool {
    matches!(
        building,
        "apartments"
            | "residential"
            | "house"
            | "detached"
            | "semidetached_house"
            | "terrace"
            | "dormitory"
            | "bungalow"
    )
}

fn classify_explicit_tags(b: &OsmBuildingWay) -> Option<BuildingUse> {
    if let Some(ref am) = b.amenity {
        match am.as_str() {
            "school" | "university" | "college" | "kindergarten" => {
                return Some(BuildingUse::Education)
            }
            "hospital" | "clinic" => return Some(BuildingUse::Healthcare),
            "townhall" | "courthouse" | "library" | "community_centre" => {
                return Some(BuildingUse::Civic)
            }
            _ => {}
        }
    }
    // Residential buildings with ground-floor shops or offices are Mixed use (preserve residents!)
    if is_residential_tag(&b.building) && (b.shop.is_some() || b.office.is_some()) {
        return Some(BuildingUse::Mixed);
    }
    if b.office.is_some() {
        return Some(BuildingUse::Office);
    }
    if b.shop.is_some() {
        return Some(BuildingUse::Retail);
    }
    if is_residential_tag(&b.building) {
        return Some(BuildingUse::Residential);
    }
    match b.building.as_str() {
        "office" => Some(BuildingUse::Office),
        "commercial" => Some(BuildingUse::Commercial),
        "retail" | "supermarket" | "kiosk" => Some(BuildingUse::Retail),
        "industrial" | "warehouse" | "manufacture" | "factory" => Some(BuildingUse::Industrial),
        "school" | "university" | "college" | "kindergarten" => Some(BuildingUse::Education),
        "hospital" => Some(BuildingUse::Healthcare),
        "civic" | "public" | "government" | "train_station" => Some(BuildingUse::Civic),
        _ => None,
    }
}

fn map_landuse(lu: &str) -> Option<BuildingUse> {
    match lu {
        "residential" => Some(BuildingUse::Residential),
        "commercial" => Some(BuildingUse::Commercial),
        "retail" => Some(BuildingUse::Retail),
        "industrial" | "port" | "railway" => Some(BuildingUse::Industrial),
        "education" => Some(BuildingUse::Education),
        "institutional" => Some(BuildingUse::Civic),
        _ => None,
    }
}

/// Projects POIs (from both nodes and tagged building polygons) and classifies buildings
/// deterministically using the 3-tier fallback pipeline:
/// 1) Explicit OSM tags -> 2) Smallest containing landuse polygon (R-tree) -> 3) Geometric + POI heuristic.
pub fn extract_buildings_and_pois(
    raw: &OsmRawData,
    proj: &LocalProj,
) -> (Vec<BuildingRecord>, Vec<PoiRecord>) {
    // Canonical sort of node POIs by osm_id
    let mut sorted_node_pois: Vec<_> = raw.pois.iter().collect();
    sorted_node_pois.sort_by_key(|p| p.osm_id);

    let mut pois = Vec::with_capacity(sorted_node_pois.len());
    let mut poi_points = Vec::with_capacity(sorted_node_pois.len());
    for p in sorted_node_pois {
        let xy = proj.to_local(p.coord);
        poi_points.push(PoiPoint {
            xy: [xy.x, xy.y],
            weight: p.weight,
        });
        pois.push(PoiRecord {
            id: PoiId::new(pois.len() as u32),
            xy,
            kind: p.kind,
            weight: p.weight,
            name: p.name.clone(),
        });
    }

    // Canonical sort of buildings by osm_id and also harvest polygon-mapped POIs (hospitals/universities)
    let mut sorted_buildings: Vec<_> = raw.building_ways.iter().collect();
    sorted_buildings.sort_by_key(|b| b.osm_id);

    struct ProjectedBldg<'a> {
        raw: &'a OsmBuildingWay,
        area: f32,
        centroid: MetersXY,
    }
    let mut projected_bldgs = Vec::with_capacity(sorted_buildings.len());
    for b in sorted_buildings {
        let (area, centroid) = if let Some((center_ll, sw_ll, ne_ll)) = b.precomputed_footprint {
            let c = proj.to_local(center_ll);
            let sw = proj.to_local(sw_ll);
            let ne = proj.to_local(ne_ll);
            let w = (ne.x - sw.x).abs();
            let h = (ne.y - sw.y).abs();
            // Keep bbox fill factor consistent across cached and newly ingested bundles;
            // final residential density calibration lives solely in `demand-gen::estimate_realistic_population`.
            let est_area = (w * h * 0.72).max(16.0);
            (est_area, c)
        } else {
            if b.node_ids.iter().any(|id| !raw.nodes.contains_key(id)) {
                continue;
            }
            let ring: Vec<MetersXY> = b
                .node_ids
                .iter()
                .map(|id| proj.to_local(raw.nodes[id]))
                .collect();
            if ring.len() < 3 {
                continue;
            }
            polygon_area_and_centroid(&ring)
        };
        if area < 15.0 {
            continue;
        }
        if let Some((kind, weight)) = classify_poi_tags(
            b.amenity.as_deref(),
            b.shop.as_deref(),
            b.office.as_deref(),
            None,
            None,
            None,
        ) {
            poi_points.push(PoiPoint {
                xy: [centroid.x, centroid.y],
                weight,
            });
            pois.push(PoiRecord {
                id: PoiId::new(pois.len() as u32),
                xy: centroid,
                kind,
                weight,
                name: b.name.clone(),
            });
        }
        projected_bldgs.push(ProjectedBldg {
            raw: b,
            area,
            centroid,
        });
    }

    let poi_tree = RTree::bulk_load(poi_points);

    // Build R-tree of landuse polygons with area for deterministic smallest-polygon precedence
    let mut lu_items = Vec::new();
    for lu in &raw.landuse_polys {
        let Some(use_type) = map_landuse(&lu.landuse) else {
            continue;
        };
        if lu.node_ids.iter().any(|id| !raw.nodes.contains_key(id)) {
            continue;
        }
        let ring: Vec<MetersXY> = lu
            .node_ids
            .iter()
            .map(|id| proj.to_local(raw.nodes[id]))
            .collect();
        if ring.len() < 3 {
            continue;
        }
        let (area_m2, _) = polygon_area_and_centroid(&ring);
        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        for p in &ring {
            min_x = min_x.min(p.x);
            min_y = min_y.min(p.y);
            max_x = max_x.max(p.x);
            max_y = max_y.max(p.y);
        }
        lu_items.push(LanduseItem {
            ring,
            aabb: AABB::from_corners([min_x, min_y], [max_x, max_y]),
            area_m2,
            use_type,
        });
    }
    let lu_tree = RTree::bulk_load(lu_items);

    let mut buildings = Vec::with_capacity(projected_bldgs.len());
    for pb in projected_bldgs {
        let b = pb.raw;
        let area = pb.area;
        let centroid = pb.centroid;

        // Tier 1: Explicit OSM tags
        let (use_type, tier) = if let Some(u) = classify_explicit_tags(b) {
            (u, InferenceTier::ExplicitTag)
        } else {
            // Tier 2: Smallest containing landuse polygon (deterministic tie-break by BuildingUse)
            let pt_env = AABB::from_point([centroid.x, centroid.y]);
            let mut best_lu: Option<(f32, BuildingUse)> = None;
            for item in lu_tree.locate_in_envelope_intersecting(&pt_env) {
                if point_in_polygon(centroid, &item.ring) {
                    let replace = match best_lu {
                        None => true,
                        Some((best_area, best_use)) => {
                            item.area_m2 < best_area
                                || ((item.area_m2 - best_area).abs() < 1e-3
                                    && (item.use_type as u8) < (best_use as u8))
                        }
                    };
                    if replace {
                        best_lu = Some((item.area_m2, item.use_type));
                    }
                }
            }
            if let Some((_, u)) = best_lu {
                (u, InferenceTier::LandusePolygon)
            } else {
                // Tier 3: Geometric + nearby POI density heuristic
                let search = AABB::from_corners(
                    [centroid.x - 180.0, centroid.y - 180.0],
                    [centroid.x + 180.0, centroid.y + 180.0],
                );
                let local_poi_weight: f32 = poi_tree
                    .locate_in_envelope_intersecting(&search)
                    .map(|p| p.weight)
                    .sum();

                let inferred = if area > 2200.0 && local_poi_weight < 4.0 {
                    BuildingUse::Industrial
                } else if local_poi_weight >= 12.0 && area > 400.0 {
                    BuildingUse::Mixed
                } else if local_poi_weight >= 20.0 {
                    BuildingUse::Commercial
                } else {
                    BuildingUse::Residential
                };
                (inferred, InferenceTier::Heuristic)
            }
        };

        let levels = match (b.levels, b.height_m) {
            (Some(l), _) => l,
            (None, Some(h)) => (h / 3.2).clamp(1.0, 150.0),
            (None, None) => match use_type {
                BuildingUse::Office | BuildingUse::Commercial => {
                    if area > 1000.0 {
                        5.0
                    } else {
                        3.0
                    }
                }
                BuildingUse::Industrial => 1.5,
                BuildingUse::Mixed => 4.0,
                _ => {
                    if area > 600.0 {
                        4.0
                    } else {
                        2.0
                    }
                }
            },
        };
        let height_m = b.height_m.unwrap_or_else(|| (levels * 3.2).max(3.5));

        buildings.push(BuildingRecord {
            id: BuildingId::new(buildings.len() as u32),
            centroid,
            footprint_area_m2: area,
            height_m,
            levels,
            use_type,
            tier,
        });
    }

    (buildings, pois)
}
