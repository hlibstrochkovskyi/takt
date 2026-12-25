use crate::osm_raw::{OsmBuildingWay, OsmRawData};
use core_types::geo::{point_in_polygon, polygon_area_and_centroid};
use core_types::{
    BuildingId, BuildingRecord, BuildingUse, InferenceTier, LocalProj, MetersXY, PoiId, PoiRecord,
};
use rstar::{RTree, RTreeObject, AABB};

struct Landuse {
    ring: Vec<MetersXY>,
    area_m2: f32,
    use_type: BuildingUse,
}

impl RTreeObject for Landuse {
    type Envelope = AABB<[f32; 2]>;
    fn envelope(&self) -> Self::Envelope {
        let points: Vec<[f32; 2]> = self.ring.iter().map(|p| [p.x, p.y]).collect();
        AABB::from_points(&points)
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

/// Share of a bounding box that a building covers on average.
const BOUNDING_BOX_FILL: f32 = 0.72;
const MIN_FOOTPRINT_M2: f32 = 15.0;
/// Buildings without any hint about their use below this size are garages and sheds.
const MIN_DWELLING_M2: f32 = 45.0;
const STOREY_M: f32 = 3.2;

/// Use according to the tags of the building itself.
fn tagged_use(b: &OsmBuildingWay) -> Option<BuildingUse> {
    use BuildingUse::*;
    match b.amenity.as_deref() {
        Some("school" | "university" | "college" | "kindergarten") => return Some(Education),
        Some("hospital" | "clinic") => return Some(Healthcare),
        Some(
            "townhall" | "courthouse" | "library" | "community_centre" | "place_of_worship"
            | "fire_station" | "police",
        ) => return Some(Civic),
        _ => {}
    }
    let by_type = match b.building.as_str() {
        "apartments" | "residential" | "house" | "detached" | "semidetached_house" | "terrace"
        | "dormitory" | "bungalow" | "farm" | "static_caravan" | "houseboat" => Some(Residential),
        "office" => Some(Office),
        "commercial" | "hotel" => Some(Commercial),
        "retail" | "supermarket" | "kiosk" => Some(Retail),
        "industrial" | "warehouse" | "manufacture" | "factory" | "hangar" => Some(Industrial),
        "school" | "university" | "college" | "kindergarten" => Some(Education),
        "hospital" => Some(Healthcare),
        "civic" | "public" | "government" | "train_station" | "transportation" | "church"
        | "chapel" | "cathedral" | "mosque" | "synagogue" | "temple" | "religious"
        | "monastery" | "fire_station" | "sports_hall" | "sports_centre" | "museum" => Some(Civic),
        "garage" | "garages" | "carport" | "shed" | "hut" | "roof" | "greenhouse" | "barn"
        | "stable" | "sty" | "cowshed" | "farm_auxiliary" | "outbuilding" | "allotment_house"
        | "storage_tank" | "silo" | "substation" | "service" | "transformer_tower"
        | "container" | "tent" | "bridge" | "parking" | "ruins" | "construction" | "bunker"
        | "toilets" | "guardhouse" | "gatehouse" | "boathouse" | "water_tower" | "grandstand" => {
            Some(Outbuilding)
        }
        _ => None,
    };
    // Shops and offices on the ground floor of a residential building.
    let has_business = b.shop.is_some() || b.office.is_some();
    match by_type {
        Some(Residential) if has_business => Some(Mixed),
        Some(Residential) => Some(Residential),
        _ if b.office.is_some() => Some(Office),
        _ if b.shop.is_some() => Some(Retail),
        other => other,
    }
}

fn landuse_use(landuse: &str) -> Option<BuildingUse> {
    match landuse {
        "residential" => Some(BuildingUse::Residential),
        "commercial" => Some(BuildingUse::Commercial),
        "retail" => Some(BuildingUse::Retail),
        "industrial" | "port" | "railway" => Some(BuildingUse::Industrial),
        "education" => Some(BuildingUse::Education),
        "institutional" | "civic" | "religious" => Some(BuildingUse::Civic),
        "garages" => Some(BuildingUse::Outbuilding),
        _ => None,
    }
}

/// Guess from the size and the points of interest within 180 m.
fn guessed_use(area_m2: f32, poi_weight: f32) -> BuildingUse {
    if area_m2 > 2200.0 && poi_weight < 4.0 {
        BuildingUse::Industrial
    } else if poi_weight >= 12.0 && area_m2 > 400.0 {
        BuildingUse::Mixed
    } else if poi_weight >= 20.0 {
        BuildingUse::Commercial
    } else {
        BuildingUse::Residential
    }
}

fn guessed_levels(use_type: BuildingUse, tag: &str, area_m2: f32) -> f32 {
    match use_type {
        BuildingUse::Outbuilding => 1.0,
        BuildingUse::Industrial => 1.5,
        BuildingUse::Mixed => 4.0,
        BuildingUse::Office | BuildingUse::Commercial if area_m2 > 1000.0 => 5.0,
        BuildingUse::Office | BuildingUse::Commercial => 3.0,
        _ if tag == "apartments" => 4.0,
        _ if area_m2 > 600.0 => 4.0,
        _ => 2.0,
    }
}

/// Footprint and centre. `None` if the outline is incomplete or too small.
fn footprint(b: &OsmBuildingWay, raw: &OsmRawData, proj: &LocalProj) -> Option<(f32, MetersXY)> {
    let (area, centroid) = match b.precomputed_footprint {
        Some((centre, south_west, north_east)) => {
            let (sw, ne) = (proj.to_local(south_west), proj.to_local(north_east));
            let area = (ne.x - sw.x).abs() * (ne.y - sw.y).abs() * BOUNDING_BOX_FILL;
            (area, proj.to_local(centre))
        }
        None => polygon_area_and_centroid(&ring(&b.node_ids, raw, proj)?),
    };
    (area >= MIN_FOOTPRINT_M2).then_some((area, centroid))
}

fn ring(node_ids: &[i64], raw: &OsmRawData, proj: &LocalProj) -> Option<Vec<MetersXY>> {
    let ring: Vec<MetersXY> = node_ids
        .iter()
        .map(|id| raw.nodes.get(id).map(|&ll| proj.to_local(ll)))
        .collect::<Option<_>>()?;
    (ring.len() >= 3).then_some(ring)
}

fn landuse_index(raw: &OsmRawData, proj: &LocalProj) -> RTree<Landuse> {
    let items = raw.landuse_polys.iter().filter_map(|poly| {
        let use_type = landuse_use(&poly.landuse)?;
        let ring = ring(&poly.node_ids, raw, proj)?;
        let (area_m2, _) = polygon_area_and_centroid(&ring);
        Some(Landuse {
            ring,
            area_m2,
            use_type,
        })
    });
    RTree::bulk_load(items.collect())
}

/// Use of the smallest land use polygon around a point.
fn surrounding_use(index: &RTree<Landuse>, at: MetersXY) -> Option<BuildingUse> {
    index
        .locate_in_envelope_intersecting(&AABB::from_point([at.x, at.y]))
        .filter(|item| point_in_polygon(at, &item.ring))
        .min_by(|a, b| {
            let by_use = (a.use_type as u8).cmp(&(b.use_type as u8));
            a.area_m2.total_cmp(&b.area_m2).then(by_use)
        })
        .map(|item| item.use_type)
}

/// Projects points of interest and buildings. The use of a building comes from its own tags, the
/// surrounding land use or, as a last resort, from its size and neighbourhood.
pub fn extract_buildings_and_pois(
    raw: &OsmRawData,
    proj: &LocalProj,
) -> (Vec<BuildingRecord>, Vec<PoiRecord>) {
    let mut ways: Vec<_> = raw
        .building_ways
        .iter()
        .filter_map(|b| Some((b, footprint(b, raw, proj)?)))
        .collect();
    ways.sort_by_key(|(b, _)| b.osm_id);
    let mut nodes: Vec<_> = raw.pois.iter().collect();
    nodes.sort_by_key(|p| p.osm_id);

    let from_nodes = nodes
        .iter()
        .map(|p| (proj.to_local(p.coord), p.kind, p.weight, &p.name));
    let from_buildings = ways.iter().filter_map(|(b, (_, centroid))| {
        let (kind, weight) = b.poi?;
        Some((*centroid, kind, weight, &b.name))
    });
    let pois: Vec<PoiRecord> = from_nodes
        .chain(from_buildings)
        .zip(0..)
        .map(|((xy, kind, weight, name), id)| PoiRecord {
            id: PoiId::new(id),
            xy,
            kind,
            weight,
            name: name.clone(),
        })
        .collect();

    let poi_index = RTree::bulk_load(
        pois.iter()
            .map(|p| PoiPoint {
                xy: [p.xy.x, p.xy.y],
                weight: p.weight,
            })
            .collect(),
    );
    let landuse = landuse_index(raw, proj);

    let buildings = ways
        .into_iter()
        .zip(0..)
        .map(|((b, (area, centroid)), id)| {
            let (use_type, tier) = if let Some(use_type) = tagged_use(b) {
                (use_type, InferenceTier::ExplicitTag)
            } else {
                let (use_type, tier) = match surrounding_use(&landuse, centroid) {
                    Some(use_type) => (use_type, InferenceTier::LandusePolygon),
                    None => {
                        let around = AABB::from_corners(
                            [centroid.x - 180.0, centroid.y - 180.0],
                            [centroid.x + 180.0, centroid.y + 180.0],
                        );
                        let poi_weight = poi_index
                            .locate_in_envelope_intersecting(&around)
                            .map(|p| p.weight)
                            .sum();
                        (guessed_use(area, poi_weight), InferenceTier::Heuristic)
                    }
                };
                let has_hint = b.has_address || b.levels.is_some();
                if use_type == BuildingUse::Residential && !has_hint && area < MIN_DWELLING_M2 {
                    (BuildingUse::Outbuilding, InferenceTier::Heuristic)
                } else {
                    (use_type, tier)
                }
            };
            let levels = b
                .levels
                .or_else(|| b.height_m.map(|h| (h / STOREY_M).clamp(1.0, 150.0)))
                .unwrap_or_else(|| guessed_levels(use_type, &b.building, area));
            BuildingRecord {
                id: BuildingId::new(id),
                centroid,
                footprint_area_m2: area,
                height_m: b.height_m.unwrap_or((levels * STOREY_M).max(3.5)),
                levels,
                use_type,
                tier,
            }
        })
        .collect();
    (buildings, pois)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::osm_raw::Tags;
    use core_types::LonLat;

    /// Classifies a square building with the given side length and tags.
    fn classify(side_m: f32, tags: &[(&str, &str)]) -> (BuildingUse, InferenceTier, f32) {
        let proj = LocalProj::from_origin(LonLat::new(14.41, 50.08));
        let mut raw = OsmRawData::default();
        let corners = [(0.0, 0.0), (side_m, 0.0), (side_m, side_m), (0.0, side_m)];
        for (&(x, y), id) in corners.iter().zip(1..) {
            let coord = proj.to_lon_lat(MetersXY::new(x, y));
            raw.add_node(id, coord, &Tags::default());
        }
        raw.add_way(
            1,
            vec![1, 2, 3, 4, 1],
            None,
            &tags.iter().copied().collect(),
        );
        let (buildings, _) = extract_buildings_and_pois(&raw, &proj);
        let b = &buildings[0];
        (b.use_type, b.tier, b.levels)
    }

    #[test]
    fn use_comes_from_the_tags_first() {
        use BuildingUse::*;
        let explicit = |tags: &[(&str, &str)]| {
            let (use_type, tier, _) = classify(20.0, tags);
            assert_eq!(tier, InferenceTier::ExplicitTag);
            use_type
        };
        assert_eq!(explicit(&[("building", "house")]), Residential);
        assert_eq!(
            explicit(&[("building", "apartments"), ("shop", "bakery")]),
            Mixed
        );
        assert_eq!(explicit(&[("building", "yes"), ("shop", "bakery")]), Retail);
        assert_eq!(
            explicit(&[("building", "yes"), ("amenity", "school")]),
            Education
        );
        assert_eq!(explicit(&[("building", "garages")]), Outbuilding);
    }

    #[test]
    fn small_buildings_without_an_address_are_outbuildings() {
        assert_eq!(
            classify(6.0, &[("building", "yes")]).0,
            BuildingUse::Outbuilding
        );
        let house = [("building", "yes"), ("addr:housenumber", "7")];
        assert_eq!(classify(6.0, &house).0, BuildingUse::Residential);
        assert_eq!(
            classify(12.0, &[("building", "yes")]).0,
            BuildingUse::Residential
        );
        assert_eq!(
            classify(60.0, &[("building", "yes")]).0,
            BuildingUse::Industrial
        );
    }

    #[test]
    fn storeys_come_from_the_tag_then_the_height_then_a_guess() {
        let levels =
            |tag: (&'static str, &'static str)| classify(12.0, &[("building", "house"), tag]).2;
        assert_eq!(levels(("building:levels", "3")), 3.0);
        assert_eq!(levels(("height", "16 m")), 5.0);
        assert_eq!(levels(("note", "")), 2.0);
    }
}
