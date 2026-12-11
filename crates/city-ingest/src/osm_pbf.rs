use crate::error::IngestError;
use crate::osm_overpass::assemble_water_relations;
use crate::osm_raw::{
    classify_poi_tags, parse_maxspeed_kmh, parse_meters, split_contiguous_runs, OsmBuildingWay,
    OsmLandusePoly, OsmPoi, OsmRawData, OsmRoadWay, OsmWaterPoly,
};
use crate::progress::CancelFlag;
use core_types::{BBox, LonLat};
use osmpbf::{BlobDecode, BlobReader, Element, RelMemberType};
use std::collections::{BTreeMap, HashMap};
use std::path::Path;

/// Streams a local `.osm.pbf` file in two memory-bounded, blob-cancellable passes clipped
/// to `buffered_bbox`.
///
/// Road ways crossing outside `buffered_bbox` are split into contiguous in-bbox runs so no
/// fabricated shortcuts are ever created across out-of-box gaps.
pub fn parse_osm_pbf(
    pbf_path: &Path,
    buffered_bbox: &BBox,
    cancel: &CancelFlag,
) -> Result<OsmRawData, IngestError> {
    let mut raw = OsmRawData::default();
    let mut in_bbox_nodes: HashMap<i64, LonLat> = HashMap::new();

    // Pass 1: Blob-by-blob scan for nodes, signals, and POIs inside buffered_bbox
    let reader1 = BlobReader::from_path(pbf_path)
        .map_err(|e| IngestError::Pbf(format!("open failed: {e}")))?;

    for blob_res in reader1 {
        if cancel.is_cancelled() {
            return Err(IngestError::Cancelled);
        }
        let blob = blob_res.map_err(|e| IngestError::Pbf(format!("blob read pass 1: {e}")))?;
        let BlobDecode::OsmData(block) = blob
            .decode()
            .map_err(|e| IngestError::Pbf(format!("blob decode pass 1: {e}")))?
        else {
            continue;
        };

        for el in block.elements() {
            match el {
                Element::DenseNode(dn) => {
                    let coord = LonLat::new(dn.lon(), dn.lat());
                    if !buffered_bbox.contains(coord) {
                        continue;
                    }
                    in_bbox_nodes.insert(dn.id(), coord);
                    let (mut amenity, mut shop, mut office, mut railway, mut aeroway, mut leisure) =
                        (None, None, None, None, None, None);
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
                            osm_id: dn.id(),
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
                        continue;
                    }
                    in_bbox_nodes.insert(n.id(), coord);
                    let (mut amenity, mut shop, mut office, mut railway, mut aeroway, mut leisure) =
                        (None, None, None, None, None, None);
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
                            osm_id: n.id(),
                            coord,
                            kind,
                            weight,
                            name,
                        });
                    }
                }
                _ => {}
            }
        }
    }

    // Pass 2: Extract ways & water multipolygon relations with contiguous-run clipping
    let reader2 = BlobReader::from_path(pbf_path)
        .map_err(|e| IngestError::Pbf(format!("open pass 2 failed: {e}")))?;

    let mut all_way_nodes: BTreeMap<i64, Vec<i64>> = BTreeMap::new();
    let mut water_relations: Vec<(i64, bool, Vec<i64>)> = Vec::new();

    for blob_res in reader2 {
        if cancel.is_cancelled() {
            return Err(IngestError::Cancelled);
        }
        let blob = blob_res.map_err(|e| IngestError::Pbf(format!("blob read pass 2: {e}")))?;
        let BlobDecode::OsmData(block) = blob
            .decode()
            .map_err(|e| IngestError::Pbf(format!("blob decode pass 2: {e}")))?
        else {
            continue;
        };

        for el in block.elements() {
            match el {
                Element::Way(w) => {
                    let raw_refs: Vec<i64> = w.refs().collect();
                    if raw_refs.len() < 2 {
                        continue;
                    }
                    let any_in = raw_refs.iter().any(|id| in_bbox_nodes.contains_key(id));
                    if !any_in {
                        continue;
                    }
                    let all_in = raw_refs.iter().all(|id| in_bbox_nodes.contains_key(id));

                    let mut highway: Option<&str> = None;
                    let mut building: Option<&str> = None;
                    let mut natural: Option<&str> = None;
                    let mut waterway: Option<&str> = None;
                    let mut water: Option<&str> = None;
                    let mut landuse: Option<&str> = None;
                    let mut oneway: Option<String> = None;
                    let mut junction: Option<String> = None;
                    let mut access: Option<String> = None;
                    let mut motor_vehicle: Option<String> = None;
                    let mut area_yes = false;
                    let mut lanes: Option<u8> = None;
                    let mut lanes_forward: Option<u8> = None;
                    let mut lanes_backward: Option<u8> = None;
                    let mut maxspeed_kmh: Option<f32> = None;
                    let mut width_m: Option<f32> = None;
                    let mut layer: i8 = 0;
                    let mut is_bridge = false;
                    let mut is_tunnel = false;
                    let mut has_bus_lane = false;
                    let mut oneway_bus_no = false;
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
                            "access" => access = Some(v.to_string()),
                            "motor_vehicle" => motor_vehicle = Some(v.to_string()),
                            "area" => area_yes = v == "yes",
                            "lanes" => {
                                lanes = v.parse::<u8>().ok().filter(|&x| x > 0 && x <= 16);
                            }
                            "lanes:forward" => {
                                lanes_forward = v.parse::<u8>().ok().filter(|&x| x > 0 && x <= 12);
                            }
                            "lanes:backward" => {
                                lanes_backward =
                                    v.parse::<u8>().ok().filter(|&x| x > 0 && x <= 12);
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
                            "oneway:bus" | "oneway:psv" if v == "no" => oneway_bus_no = true,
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
                        let runs = split_contiguous_runs(&raw_refs, |id| {
                            in_bbox_nodes.contains_key(&id)
                        });
                        for (run_idx, run) in runs.into_iter().enumerate() {
                            raw.road_ways.push(OsmRoadWay {
                                osm_id: w.id(),
                                run_idx: run_idx as u16,
                                node_ids: run,
                                highway: hw.to_string(),
                                oneway: oneway.clone(),
                                junction: junction.clone(),
                                access: access.clone(),
                                motor_vehicle: motor_vehicle.clone(),
                                area_yes,
                                lanes,
                                lanes_forward,
                                lanes_backward,
                                maxspeed_kmh,
                                width_m,
                                layer,
                                is_bridge,
                                is_tunnel,
                                has_bus_lane,
                                oneway_bus_no,
                                has_tram_track,
                                name: name.clone(),
                            });
                        }
                    } else if all_in {
                        all_way_nodes.insert(w.id(), raw_refs.clone());
                        if let Some(bldg) = building {
                            if bldg != "no" && raw_refs.len() >= 3 {
                                raw.building_ways.push(OsmBuildingWay {
                                    osm_id: w.id(),
                                    node_ids: raw_refs,
                                    precomputed_footprint: None,
                                    building: bldg.to_string(),
                                    amenity,
                                    office,
                                    shop,
                                    name,
                                    levels,
                                    height_m,
                                });
                            }
                        } else if natural == Some("water") || waterway == Some("riverbank") {
                            if raw_refs.len() >= 3 {
                                raw.water_polys.push(OsmWaterPoly {
                                    osm_id: w.id(),
                                    node_ids: raw_refs,
                                    is_river: waterway == Some("riverbank")
                                        || water == Some("river"),
                                });
                            }
                        } else if let Some(lu) = landuse {
                            if raw_refs.len() >= 3 {
                                raw.landuse_polys.push(OsmLandusePoly {
                                    osm_id: w.id(),
                                    node_ids: raw_refs,
                                    landuse: lu.to_string(),
                                });
                            }
                        }
                    }
                }
                Element::Relation(rel) => {
                    let mut is_water = false;
                    let mut is_river = false;
                    for (k, v) in rel.tags() {
                        if k == "natural" && v == "water" {
                            is_water = true;
                        } else if k == "water" && (v == "river" || v == "canal") {
                            is_river = true;
                        }
                    }
                    if is_water {
                        let mut outer_ways = Vec::new();
                        for m in rel.members() {
                            if m.member_type == RelMemberType::Way {
                                let role = m.role().unwrap_or("");
                                if role == "outer" || role.is_empty() {
                                    outer_ways.push(m.member_id);
                                }
                            }
                        }
                        if !outer_ways.is_empty() {
                            water_relations.push((rel.id(), is_river, outer_ways));
                        }
                    }
                }
                _ => {}
            }
        }
    }

    assemble_water_relations(&mut raw, &all_way_nodes, water_relations);

    for (id, coord) in in_bbox_nodes {
        raw.nodes.insert(id, coord);
    }

    Ok(raw)
}
