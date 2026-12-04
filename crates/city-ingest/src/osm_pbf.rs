use crate::error::IngestError;
use crate::osm_raw::{
    classify_poi_tags, parse_maxspeed_kmh, parse_meters, OsmBuildingWay, OsmLandusePoly, OsmPoi,
    OsmRawData, OsmRoadWay, OsmWaterPoly,
};
use crate::progress::CancelFlag;
use core_types::{BBox, LonLat};
use osmpbf::{Element, ElementReader};
use std::collections::HashMap;
use std::path::Path;

/// Streams a local `.osm.pbf` file in two memory-bounded passes clipped to `buffered_bbox`.
/// Works cleanly even on multi-gigabyte country extracts because only in-bbox nodes are retained.
pub fn parse_osm_pbf(
    pbf_path: &Path,
    buffered_bbox: &BBox,
    cancel: &CancelFlag,
) -> Result<OsmRawData, IngestError> {
    let mut raw = OsmRawData::default();
    let mut in_bbox_nodes: HashMap<i64, LonLat> = HashMap::new();

    // Pass 1: Extract nodes, traffic signals, and POIs inside buffered_bbox
    let reader1 = ElementReader::from_path(pbf_path)
        .map_err(|e| IngestError::Pbf(format!("open failed: {e}")))?;

    reader1
        .for_each(|el| {
            if cancel.is_cancelled() {
                return;
            }
            match el {
                Element::DenseNode(dn) => {
                    let coord = LonLat::new(dn.lon(), dn.lat());
                    if !buffered_bbox.contains(coord) {
                        return;
                    }
                    in_bbox_nodes.insert(dn.id(), coord);
                    let mut amenity = None;
                    let mut shop = None;
                    let mut office = None;
                    let mut railway = None;
                    let mut aeroway = None;
                    let mut leisure = None;
                    let mut name = None;
                    for (k, v) in dn.tags() {
                        match k {
                            "highway" if v == "traffic_signals" => {
                                raw.signal_nodes.insert(dn.id());
                            }
                            "amenity" => amenity = Some(v),
                            "shop" => shop = Some(v),
                            "office" => office = Some(v),
                            "railway" => railway = Some(v),
                            "aeroway" => aeroway = Some(v),
                            "leisure" => leisure = Some(v),
                            "name" => name = Some(v.to_string()),
                            _ => {}
                        }
                    }
                    if let Some((kind, weight)) =
                        classify_poi_tags(amenity, shop, office, railway, aeroway, leisure)
                    {
                        raw.pois.push(OsmPoi {
                            coord,
                            kind,
                            weight,
                            name,
                        });
                    }
                }
                Element::Node(n) => {
                    let coord = LonLat::new(n.lon(), n.lat());
                    if !buffered_bbox.contains(coord) {
                        return;
                    }
                    in_bbox_nodes.insert(n.id(), coord);
                    let mut amenity = None;
                    let mut shop = None;
                    let mut office = None;
                    let mut railway = None;
                    let mut aeroway = None;
                    let mut leisure = None;
                    let mut name = None;
                    for (k, v) in n.tags() {
                        match k {
                            "highway" if v == "traffic_signals" => {
                                raw.signal_nodes.insert(n.id());
                            }
                            "amenity" => amenity = Some(v),
                            "shop" => shop = Some(v),
                            "office" => office = Some(v),
                            "railway" => railway = Some(v),
                            "aeroway" => aeroway = Some(v),
                            "leisure" => leisure = Some(v),
                            "name" => name = Some(v.to_string()),
                            _ => {}
                        }
                    }
                    if let Some((kind, weight)) =
                        classify_poi_tags(amenity, shop, office, railway, aeroway, leisure)
                    {
                        raw.pois.push(OsmPoi {
                            coord,
                            kind,
                            weight,
                            name,
                        });
                    }
                }
                _ => {}
            }
        })
        .map_err(|e| IngestError::Pbf(format!("pass 1 failed: {e}")))?;

    if cancel.is_cancelled() {
        return Err(IngestError::Cancelled);
    }

    // Pass 2: Extract ways whose nodes intersect the buffered bbox
    let reader2 = ElementReader::from_path(pbf_path)
        .map_err(|e| IngestError::Pbf(format!("open pass 2 failed: {e}")))?;

    reader2
        .for_each(|el| {
            if cancel.is_cancelled() {
                return;
            }
            if let Element::Way(w) = el {
                let refs: Vec<i64> = w
                    .refs()
                    .filter(|id| in_bbox_nodes.contains_key(id))
                    .collect();
                if refs.len() < 2 {
                    return;
                }

                let mut highway: Option<&str> = None;
                let mut building: Option<&str> = None;
                let mut natural: Option<&str> = None;
                let mut waterway: Option<&str> = None;
                let mut water: Option<&str> = None;
                let mut landuse: Option<&str> = None;
                let mut oneway: Option<String> = None;
                let mut junction: Option<String> = None;
                let mut lanes: Option<u8> = None;
                let mut maxspeed_kmh: Option<f32> = None;
                let mut width_m: Option<f32> = None;
                let mut layer: i8 = 0;
                let mut is_bridge = false;
                let mut is_tunnel = false;
                let mut has_bus_lane = false;
                let mut has_tram_track = false;
                let mut name: Option<String> = None;
                let mut amenity: Option<String> = None;
                let mut office: Option<String> = None;
                let mut shop: Option<String> = None;
                let mut levels: Option<f32> = None;
                let mut height_m: Option<f32> = None;

                for (k, v) in w.tags() {
                    match k {
                        "highway" => highway = Some(v),
                        "building" => building = Some(v),
                        "natural" => natural = Some(v),
                        "waterway" => waterway = Some(v),
                        "water" => water = Some(v),
                        "landuse" => landuse = Some(v),
                        "oneway" => oneway = Some(v.to_string()),
                        "junction" => junction = Some(v.to_string()),
                        "lanes" => {
                            lanes = v.parse::<u8>().ok().filter(|&x| x > 0 && x <= 16);
                        }
                        "maxspeed" => maxspeed_kmh = parse_maxspeed_kmh(v),
                        "width" => width_m = parse_meters(v),
                        "layer" => layer = v.parse::<i8>().unwrap_or(0),
                        "bridge" => is_bridge = v != "no" && !v.is_empty(),
                        "tunnel" => is_tunnel = v != "no" && !v.is_empty(),
                        "bus:lanes" | "bus:lanes:forward" | "bus:lanes:backward" => {
                            has_bus_lane = true;
                        }
                        "psv" if v == "designated" => has_bus_lane = true,
                        "embedded_rails" if v == "tram" => has_tram_track = true,
                        "name" => name = Some(v.to_string()),
                        "amenity" => amenity = Some(v.to_string()),
                        "office" => office = Some(v.to_string()),
                        "shop" => shop = Some(v.to_string()),
                        "building:levels" => {
                            levels = v.parse::<f32>().ok().filter(|&x| x > 0.0 && x <= 200.0);
                        }
                        "height" => height_m = parse_meters(v),
                        _ => {}
                    }
                }

                if let Some(hw) = highway {
                    raw.road_ways.push(OsmRoadWay {
                        osm_id: w.id(),
                        node_ids: refs,
                        highway: hw.to_string(),
                        oneway,
                        junction,
                        lanes,
                        maxspeed_kmh,
                        width_m,
                        layer,
                        is_bridge,
                        is_tunnel,
                        has_bus_lane,
                        has_tram_track,
                        name,
                    });
                } else if let Some(bldg) = building {
                    if bldg != "no" && refs.len() >= 3 {
                        raw.building_ways.push(OsmBuildingWay {
                            osm_id: w.id(),
                            node_ids: refs,
                            building: bldg.to_string(),
                            amenity,
                            office,
                            shop,
                            levels,
                            height_m,
                        });
                    }
                } else if natural == Some("water") || waterway == Some("riverbank") {
                    if refs.len() >= 3 {
                        raw.water_polys.push(OsmWaterPoly {
                            node_ids: refs,
                            is_river: waterway == Some("riverbank") || water == Some("river"),
                        });
                    }
                } else if let Some(lu) = landuse {
                    if refs.len() >= 3 {
                        raw.landuse_polys.push(OsmLandusePoly {
                            node_ids: refs,
                            landuse: lu.to_string(),
                        });
                    }
                }
            }
        })
        .map_err(|e| IngestError::Pbf(format!("pass 2 failed: {e}")))?;

    if cancel.is_cancelled() {
        return Err(IngestError::Cancelled);
    }

    // Move retained nodes into deterministic BTreeMap
    for (id, coord) in in_bbox_nodes {
        raw.nodes.insert(id, coord);
    }

    Ok(raw)
}
