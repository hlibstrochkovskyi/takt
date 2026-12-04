use crate::osm_raw::{OsmBuildingWay, OsmRawData};
use core_types::geo::{point_in_polygon, polygon_area_and_centroid};
use core_types::{
    BuildingId, BuildingRecord, BuildingUse, InferenceTier, LocalProj, MetersXY, PoiId, PoiRecord,
};
use rstar::{RTree, RTreeObject, AABB};

struct LanduseItem {
    ring: Vec<MetersXY>,
    aabb: AABB<[f32; 2]>,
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
    if b.office.is_some() {
        return Some(BuildingUse::Office);
    }
    if b.shop.is_some() {
        return Some(BuildingUse::Retail);
    }
    match b.building.as_str() {
        "apartments" | "residential" | "house" | "detached" | "semidetached_house" | "terrace"
        | "dormitory" | "bungalow" => Some(BuildingUse::Residential),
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

/// Projects POIs and classifies buildings using the 3-tier fallback pipeline:
/// 1) Explicit OSM tags -> 2) Landuse polygon containment (R-tree) -> 3) Geometric + POI density heuristic.
pub fn extract_buildings_and_pois(
    raw: &OsmRawData,
    proj: &LocalProj,
) -> (Vec<BuildingRecord>, Vec<PoiRecord>) {
    // Project POIs first so they feed the Tier-3 spatial heuristic
    let mut pois = Vec::with_capacity(raw.pois.len());
    let mut poi_points = Vec::with_capacity(raw.pois.len());
    for p in &raw.pois {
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
    let poi_tree = RTree::bulk_load(poi_points);

    // Build R-tree of landuse polygons
    let mut lu_items = Vec::new();
    for lu in &raw.landuse_polys {
        let Some(use_type) = map_landuse(&lu.landuse) else {
            continue;
        };
        let ring: Vec<MetersXY> = lu
            .node_ids
            .iter()
            .filter_map(|id| raw.nodes.get(id).map(|&ll| proj.to_local(ll)))
            .collect();
        if ring.len() < 3 {
            continue;
        }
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
            use_type,
        });
    }
    let lu_tree = RTree::bulk_load(lu_items);

    let mut buildings = Vec::with_capacity(raw.building_ways.len());
    for b in &raw.building_ways {
        let ring: Vec<MetersXY> = b
            .node_ids
            .iter()
            .filter_map(|id| raw.nodes.get(id).map(|&ll| proj.to_local(ll)))
            .collect();
        if ring.len() < 3 {
            continue;
        }
        let (area, centroid) = polygon_area_and_centroid(&ring);
        if area < 15.0 {
            continue; // skip tiny sheds/garages
        }

        // Tier 1: Explicit OSM tags
        let (use_type, tier) = if let Some(u) = classify_explicit_tags(b) {
            (u, InferenceTier::ExplicitTag)
        } else {
            // Tier 2: Landuse polygon containment via R-tree
            let pt_env = AABB::from_point([centroid.x, centroid.y]);
            let mut from_lu = None;
            for item in lu_tree.locate_in_envelope_intersecting(&pt_env) {
                if point_in_polygon(centroid, &item.ring) {
                    from_lu = Some(item.use_type);
                    break;
                }
            }
            if let Some(u) = from_lu {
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
