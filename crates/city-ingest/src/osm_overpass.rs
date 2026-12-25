use crate::error::IngestError;
use crate::osm_raw::{
    classify_poi_tags, parse_maxspeed_kmh, parse_meters, OsmBuildingWay, OsmLandusePoly, OsmPoi,
    OsmRawData, OsmRoadWay, OsmWaterPoly,
};
use crate::progress::CancelFlag;
use city_store::{fnv1a64, TileCache};
use core_types::{BBox, LonLat};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

const OVERPASS_MIRRORS: &[&str] = &[
    "https://overpass-api.de/api/interpreter",
    "https://overpass.kumi.systems/api/interpreter",
    "https://overpass.private.coffee/api/interpreter",
    "https://overpass.openstreetmap.fr/api/interpreter",
    "https://maps.mail.ru/osm/tools/overpass/api/interpreter",
];

const OVERPASS_CH_MIRROR: &str = "https://overpass.osm.ch/api/interpreter";

fn bbox_in_switzerland(b: &BBox) -> bool {
    b.min_lat >= 45.7 && b.max_lat <= 47.9 && b.min_lon >= 5.8 && b.max_lon <= 10.6
}
#[derive(Debug, Deserialize)]
struct OverpassCenter {
    lat: f64,
    lon: f64,
}

#[derive(Debug, Deserialize)]
struct OverpassBounds {
    minlat: f64,
    minlon: f64,
    maxlat: f64,
    maxlon: f64,
}

#[derive(Debug, Deserialize)]
struct OverpassResponse {
    #[serde(default)]
    remark: Option<String>,
    #[serde(default)]
    elements: Vec<OverpassElement>,
}

#[derive(Debug, Deserialize)]
struct OverpassMember {
    #[serde(rename = "type")]
    kind: String,
    #[serde(rename = "ref")]
    ref_id: i64,
    #[serde(default)]
    role: String,
}

#[derive(Debug, Deserialize)]
struct OverpassElement {
    #[serde(rename = "type")]
    kind: String,
    id: i64,
    lat: Option<f64>,
    lon: Option<f64>,
    #[serde(default)]
    nodes: Vec<i64>,
    #[serde(default)]
    center: Option<OverpassCenter>,
    #[serde(default)]
    bounds: Option<OverpassBounds>,
    #[serde(default)]
    members: Vec<OverpassMember>,
    #[serde(default)]
    tags: BTreeMap<String, String>,
}

fn validate_overpass_json(bytes: &[u8], label: &str) -> Result<OverpassResponse, String> {
    let resp: OverpassResponse =
        serde_json::from_slice(bytes).map_err(|e| format!("invalid JSON ({label}): {e}"))?;
    if let Some(ref remark) = resp.remark {
        let lower = remark.to_ascii_lowercase();
        if lower.contains("error") || lower.contains("timeout") || lower.contains("memory") {
            return Err(format!("Overpass runtime remark ({label}): {remark}"));
        }
    }
    Ok(resp)
}

fn query_overpass_cached(
    client: &reqwest::blocking::Client,
    cache: &TileCache,
    cancel: &CancelFlag,
    query: &str,
    label: &str,
    mirrors: &[&str],
) -> Result<OverpassResponse, IngestError> {
    if cancel.is_cancelled() {
        return Err(IngestError::Cancelled);
    }

    let key = format!("{label}_{:016x}", fnv1a64(query.as_bytes()));
    if let Some(cached) = cache.read_overpass(&key) {
        match validate_overpass_json(&cached, label) {
            Ok(parsed) => {
                tracing::info!("overpass cache hit for {label}");
                return Ok(parsed);
            }
            Err(err) => {
                tracing::warn!("Evicting poisoned Overpass cache ({label}): {err}");
                cache.remove_overpass(&key);
            }
        }
    }

    let mut errs = Vec::new();
    let mut retryable_mirrors: Vec<&str> = Vec::new();
    for pass in 0..2 {
        let targets: Vec<&str> = if pass == 0 {
            mirrors.to_vec()
        } else {
            if retryable_mirrors.is_empty() {
                break;
            }
            if cancel.is_cancelled() {
                return Err(IngestError::Cancelled);
            }
            tracing::info!("Overpass mirrors busy ({label}); backing off 3.5s before retry...");
            std::thread::sleep(Duration::from_millis(3500));
            std::mem::take(&mut retryable_mirrors)
        };

        for mirror in targets {
            if cancel.is_cancelled() {
                return Err(IngestError::Cancelled);
            }
            tracing::info!(
                "querying Overpass ({label}) via {mirror} (pass {})",
                pass + 1
            );
            match client.post(mirror).form(&[("data", query)]).send() {
                Ok(resp) if resp.status().is_success() => match resp.bytes() {
                    Ok(b) if !b.is_empty() => match validate_overpass_json(&b, label) {
                        Ok(parsed) => {
                            let _ = cache.write_overpass(&key, &b);
                            return Ok(parsed);
                        }
                        Err(err) => {
                            tracing::warn!("Overpass mirror error ({mirror}): {err}");
                            errs.push(format!("{mirror}: {err}"));
                        }
                    },
                    Ok(_) => errs.push(format!("{mirror}: empty response")),
                    Err(e) => errs.push(format!("{mirror}: body read failed: {e}")),
                },
                Ok(resp) => {
                    let status = resp.status();
                    tracing::warn!("Overpass mirror HTTP {status} ({mirror})");
                    errs.push(format!("{mirror}: HTTP {status}"));
                    if pass == 0
                        && matches!(status.as_u16(), 429 | 502 | 503 | 504)
                        && !retryable_mirrors.contains(&mirror)
                    {
                        retryable_mirrors.push(mirror);
                    }
                }
                Err(e) => {
                    tracing::warn!("Overpass mirror request failed ({mirror}): {e}");
                    errs.push(format!("{mirror}: {e}"));
                }
            }
            std::thread::sleep(Duration::from_millis(600));
        }
    }

    Err(IngestError::Overpass(format!(
        "All {} Overpass mirrors are currently overloaded or unavailable (last: {}). Wait a moment and retry, use a smaller zone, or import an offline .osm.pbf extract from download.geofabrik.de.",
        mirrors.len(),
        errs.last().map(|s| s.as_str()).unwrap_or("unknown error")
    )))
}

fn format_bbox(b: &BBox) -> String {
    format!(
        "{:.6},{:.6},{:.6},{:.6}",
        b.min_lat, b.min_lon, b.max_lat, b.max_lon
    )
}

/// Fetches OSM roads, traffic signals, water ways/relations, landuse, POIs, and buildings
/// with strict JSON+remark validation before caching, deduplication, and mirror fallback.
pub fn fetch_overpass(
    buffered_bbox: &BBox,
    cache: &TileCache,
    cancel: &CancelFlag,
    include_buildings: bool,
) -> Result<OsmRawData, IngestError> {
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(120))
        .user_agent("Takt/2.0 (https://github.com/hlibstrochkovskyi/takt)")
        .build()
        .map_err(|e| IngestError::Network(e.to_string()))?;

    let mut mirrors: Vec<&str> = Vec::with_capacity(OVERPASS_MIRRORS.len() + 1);
    if bbox_in_switzerland(buffered_bbox) {
        mirrors.push(OVERPASS_CH_MIRROR);
    }
    mirrors.extend_from_slice(OVERPASS_MIRRORS);

    let bb = format_bbox(buffered_bbox);

    let infra_query = format!(
        "[out:json][timeout:60][maxsize:268435456];(\
            way[\"highway\"]({bb});\
            node[\"highway\"=\"traffic_signals\"]({bb});\
            way[\"natural\"=\"water\"]({bb});\
            relation[\"natural\"=\"water\"]({bb});\
            way[\"waterway\"=\"riverbank\"]({bb});\
            way[\"landuse\"~\"^(residential|commercial|retail|industrial|mixed|institutional|education|construction|garages|brownfield|civic|religious)$\"]({bb});\
            node[\"amenity\"~\"university|college|school|kindergarten|hospital|clinic|bus_station|ferry_terminal|marketplace|theatre|cinema|townhall\"]({bb});\
            node[\"railway\"~\"station|halt|subway_entrance\"]({bb});\
            node[\"aeroway\"~\"terminal|aerodrome\"]({bb});\
            node[\"leisure\"~\"stadium|sports_centre|park\"]({bb});\
            node[\"shop\"~\"mall|department_store|supermarket\"]({bb});\
            node[\"office\"]({bb});\
        );out body;>;out skel qt;"
    );

    let mut raw = OsmRawData::default();
    let mut seen_poi_nodes: BTreeSet<i64> = BTreeSet::new();
    let mut seen_road_ways: BTreeSet<i64> = BTreeSet::new();
    let mut seen_building_ways: BTreeSet<i64> = BTreeSet::new();
    let mut seen_water_ways: BTreeSet<i64> = BTreeSet::new();
    let mut seen_landuse_ways: BTreeSet<i64> = BTreeSet::new();
    let mut all_way_nodes: BTreeMap<i64, Vec<i64>> = BTreeMap::new();
    let mut water_relations: Vec<(i64, bool, Vec<i64>)> = Vec::new();

    let infra = query_overpass_cached(&client, cache, cancel, &infra_query, "infra", &mirrors)?;
    ingest_elements(
        &mut raw,
        infra.elements,
        &mut seen_poi_nodes,
        &mut seen_road_ways,
        &mut seen_building_ways,
        &mut seen_water_ways,
        &mut seen_landuse_ways,
        &mut all_way_nodes,
        &mut water_relations,
    );

    // Assemble multipolygon water relation outer rings (captures major rivers like Vltava/Thames)
    assemble_water_relations(&mut raw, &all_way_nodes, water_relations);

    if include_buildings {
        if cancel.is_cancelled() {
            return Err(IngestError::Cancelled);
        }
        // Polite delay between sequential Overpass queries to avoid burst 429 rate-limits
        std::thread::sleep(Duration::from_millis(900));
        // Compact `out tags bb qt;` returns tags + bounds WITHOUT fetching 500k+ polygon nodes (12-15x smaller!)
        let bldg_query = format!(
            "[out:json][timeout:60][maxsize:134217728];way[\"building\"]({bb});out tags bb qt;"
        );
        match query_overpass_cached(
            &client,
            cache,
            cancel,
            &bldg_query,
            "buildings_tags_bb",
            &mirrors,
        ) {
            Ok(resp) => {
                let mut unused_rels = Vec::new();
                ingest_elements(
                    &mut raw,
                    resp.elements,
                    &mut seen_poi_nodes,
                    &mut seen_road_ways,
                    &mut seen_building_ways,
                    &mut seen_water_ways,
                    &mut seen_landuse_ways,
                    &mut all_way_nodes,
                    &mut unused_rels,
                );
            }
            Err(IngestError::Cancelled) => return Err(IngestError::Cancelled),
            Err(err) => {
                // Gracefully degrade on huge boxes rather than failing the whole city download:
                // road hierarchy + POIs + landuse still generate realistic demand!
                tracing::warn!("Overpass buildings query failed, continuing without building footprints: {err}");
            }
        }
    }

    Ok(raw)
}

#[allow(clippy::too_many_arguments)]
fn ingest_elements(
    raw: &mut OsmRawData,
    elements: Vec<OverpassElement>,
    seen_poi_nodes: &mut BTreeSet<i64>,
    seen_road_ways: &mut BTreeSet<i64>,
    seen_building_ways: &mut BTreeSet<i64>,
    seen_water_ways: &mut BTreeSet<i64>,
    seen_landuse_ways: &mut BTreeSet<i64>,
    all_way_nodes: &mut BTreeMap<i64, Vec<i64>>,
    water_relations: &mut Vec<(i64, bool, Vec<i64>)>,
) {
    for el in elements {
        match el.kind.as_str() {
            "node" => {
                if let (Some(lon), Some(lat)) = (el.lon, el.lat) {
                    let coord = LonLat::new(lon, lat);
                    raw.nodes.insert(el.id, coord);
                    if el.tags.get("highway").map(String::as_str) == Some("traffic_signals") {
                        raw.signal_nodes.insert(el.id);
                    }
                    if !seen_poi_nodes.contains(&el.id) {
                        if let Some((kind, weight)) = classify_poi_tags(
                            el.tags.get("amenity").map(String::as_str),
                            el.tags.get("shop").map(String::as_str),
                            el.tags.get("office").map(String::as_str),
                            el.tags.get("railway").map(String::as_str),
                            el.tags.get("aeroway").map(String::as_str),
                            el.tags.get("leisure").map(String::as_str),
                        ) {
                            seen_poi_nodes.insert(el.id);
                            raw.pois.push(OsmPoi {
                                osm_id: el.id,
                                coord,
                                kind,
                                weight,
                                name: el.tags.get("name").cloned(),
                            });
                        }
                    }
                }
            }
            "way" => {
                let has_precomputed = el.bounds.is_some() || el.center.is_some();
                if el.nodes.len() < 2 && !has_precomputed {
                    continue;
                }
                if el.nodes.len() >= 2 {
                    all_way_nodes
                        .entry(el.id)
                        .or_insert_with(|| el.nodes.clone());
                }

                if let Some(hw) = el.tags.get("highway") {
                    if el.nodes.len() < 2 || !seen_road_ways.insert(el.id) {
                        continue;
                    }
                    let lanes = el
                        .tags
                        .get("lanes")
                        .and_then(|s| s.parse::<u8>().ok())
                        .filter(|&v| v > 0 && v <= 16);
                    let lanes_forward = el
                        .tags
                        .get("lanes:forward")
                        .and_then(|s| s.parse::<u8>().ok())
                        .filter(|&v| v > 0 && v <= 12);
                    let lanes_backward = el
                        .tags
                        .get("lanes:backward")
                        .and_then(|s| s.parse::<u8>().ok())
                        .filter(|&v| v > 0 && v <= 12);
                    let maxspeed_kmh = el.tags.get("maxspeed").and_then(|s| parse_maxspeed_kmh(s));
                    let width_m = el.tags.get("width").and_then(|s| parse_meters(s));
                    let layer = el
                        .tags
                        .get("layer")
                        .and_then(|s| s.parse::<i8>().ok())
                        .unwrap_or(0);
                    let is_bridge = el
                        .tags
                        .get("bridge")
                        .map(|s| s != "no" && !s.is_empty())
                        .unwrap_or(false);
                    let is_tunnel = el
                        .tags
                        .get("tunnel")
                        .map(|s| s != "no" && !s.is_empty())
                        .unwrap_or(false);
                    let has_bus_lane = el.tags.contains_key("bus:lanes")
                        || el.tags.contains_key("bus:lanes:forward")
                        || el.tags.contains_key("bus:lanes:backward")
                        || el.tags.get("psv").map(String::as_str) == Some("designated");
                    let oneway_bus_no = el.tags.get("oneway:bus").map(String::as_str) == Some("no")
                        || el.tags.get("oneway:psv").map(String::as_str) == Some("no");
                    let has_tram_track =
                        el.tags.get("embedded_rails").map(String::as_str) == Some("tram");
                    let area_yes = el.tags.get("area").map(String::as_str) == Some("yes");

                    raw.road_ways.push(OsmRoadWay {
                        osm_id: el.id,
                        run_idx: 0,
                        node_ids: el.nodes,
                        highway: hw.clone(),
                        oneway: el.tags.get("oneway").cloned(),
                        junction: el.tags.get("junction").cloned(),
                        access: el.tags.get("access").cloned(),
                        motor_vehicle: el.tags.get("motor_vehicle").cloned(),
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
                        name: el.tags.get("name").cloned(),
                    });
                } else if let Some(bldg) = el.tags.get("building") {
                    let precomputed_footprint = match (el.center, el.bounds) {
                        (Some(c), Some(b)) => Some((
                            LonLat::new(c.lon, c.lat),
                            LonLat::new(b.minlon, b.minlat),
                            LonLat::new(b.maxlon, b.maxlat),
                        )),
                        (None, Some(b)) => Some((
                            LonLat::new(0.5 * (b.minlon + b.maxlon), 0.5 * (b.minlat + b.maxlat)),
                            LonLat::new(b.minlon, b.minlat),
                            LonLat::new(b.maxlon, b.maxlat),
                        )),
                        (Some(c), None) => Some((
                            LonLat::new(c.lon, c.lat),
                            LonLat::new(c.lon - 0.00008, c.lat - 0.00006),
                            LonLat::new(c.lon + 0.00008, c.lat + 0.00006),
                        )),
                        (None, None) => None,
                    };
                    if bldg != "no"
                        && (el.nodes.len() >= 3 || precomputed_footprint.is_some())
                        && seen_building_ways.insert(el.id)
                    {
                        let levels = el
                            .tags
                            .get("building:levels")
                            .and_then(|s| s.parse::<f32>().ok())
                            .filter(|&v| v > 0.0 && v <= 200.0);
                        let height_m = el.tags.get("height").and_then(|s| parse_meters(s));
                        raw.building_ways.push(OsmBuildingWay {
                            osm_id: el.id,
                            node_ids: el.nodes,
                            precomputed_footprint,
                            building: bldg.clone(),
                            amenity: el.tags.get("amenity").cloned(),
                            office: el.tags.get("office").cloned(),
                            shop: el.tags.get("shop").cloned(),
                            name: el.tags.get("name").cloned(),
                            levels,
                            height_m,
                        });
                    }
                } else if el.tags.get("natural").map(String::as_str) == Some("water")
                    || el.tags.get("waterway").map(String::as_str) == Some("riverbank")
                {
                    if el.nodes.len() >= 3 && seen_water_ways.insert(el.id) {
                        let is_river = el.tags.get("waterway").map(String::as_str)
                            == Some("riverbank")
                            || el.tags.get("water").map(String::as_str) == Some("river");
                        raw.water_polys.push(OsmWaterPoly {
                            osm_id: el.id,
                            node_ids: el.nodes,
                            is_river,
                        });
                    }
                } else if let Some(lu) = el.tags.get("landuse") {
                    if el.nodes.len() >= 3 && seen_landuse_ways.insert(el.id) {
                        raw.landuse_polys.push(OsmLandusePoly {
                            osm_id: el.id,
                            node_ids: el.nodes,
                            landuse: lu.clone(),
                        });
                    }
                }
            }
            "relation" => {
                if el.tags.get("natural").map(String::as_str) == Some("water") {
                    let is_river = el.tags.get("water").map(String::as_str) == Some("river")
                        || el.tags.get("water").map(String::as_str) == Some("canal");
                    let outer_way_ids: Vec<i64> = el
                        .members
                        .iter()
                        .filter(|m| m.kind == "way" && (m.role == "outer" || m.role.is_empty()))
                        .map(|m| m.ref_id)
                        .collect();
                    if !outer_way_ids.is_empty() {
                        water_relations.push((el.id, is_river, outer_way_ids));
                    }
                }
            }
            _ => {}
        }
    }
}

/// Chains outer member ways of OSM water multipolygon relations into closed rings.
pub(crate) fn assemble_water_relations(
    raw: &mut OsmRawData,
    all_way_nodes: &BTreeMap<i64, Vec<i64>>,
    relations: Vec<(i64, bool, Vec<i64>)>,
) {
    for (rel_id, is_river, way_ids) in relations {
        let mut segments: Vec<Vec<i64>> = way_ids
            .iter()
            .filter_map(|wid| all_way_nodes.get(wid).cloned())
            .filter(|v| v.len() >= 2)
            .collect();

        while let Some(mut ring) = segments.pop() {
            loop {
                let Some(&end_node) = ring.last() else { break };
                if ring.len() >= 4 && ring.first() == Some(&end_node) {
                    break;
                }
                let next_pos = segments.iter().position(|seg| {
                    seg.first() == Some(&end_node) || seg.last() == Some(&end_node)
                });
                let Some(idx) = next_pos else { break };
                let mut seg = segments.swap_remove(idx);
                if seg.last() == Some(&end_node) {
                    seg.reverse();
                }
                ring.extend_from_slice(&seg[1..]);
            }
            if ring.len() >= 3 {
                raw.water_polys.push(OsmWaterPoly {
                    osm_id: -rel_id,
                    node_ids: ring,
                    is_river,
                });
            }
        }
    }
}

/// Parsed existing rail/tram/subway transit route imported from OpenStreetMap `type=route` relations.
#[derive(Debug, Clone)]
pub struct OsmTransitRouteDraft {
    pub name: String,
    /// `"Metro"` for `subway`, `"Tram"` for `tram` / `light_rail`.
    pub mode: String,
    pub color: Option<[u8; 3]>,
    pub stop_lonlats: Vec<LonLat>,
}

fn parse_hex_color(s: &str) -> Option<[u8; 3]> {
    let hex = s.trim().trim_start_matches('#');
    if !hex.is_ascii() || hex.len() != 6 {
        return None;
    }
    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
    Some([r, g, b])
}

/// Queries OpenStreetMap Overpass (cached on disk, 5 resilient mirrors) for existing
/// `tram`, `light_rail`, and `subway` route relations inside `bbox`, deduplicating bidirectional
/// variants and extracting ordered stop coordinates for Locked Baseline A import!
pub fn fetch_osm_transit_routes(
    bbox: &BBox,
    cache: &TileCache,
    cancel: &CancelFlag,
) -> Result<Vec<OsmTransitRouteDraft>, IngestError> {
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(60))
        .user_agent("TaktUrbanTransitSimulator/2.0 (desktop; open-source)")
        .build()
        .map_err(|e| IngestError::Network(e.to_string()))?;

    let mut mirrors: Vec<&str> = Vec::with_capacity(OVERPASS_MIRRORS.len() + 1);
    if bbox_in_switzerland(bbox) {
        mirrors.push(OVERPASS_CH_MIRROR);
    }
    mirrors.extend_from_slice(OVERPASS_MIRRORS);

    let b = bbox.expand_meters(250.0);
    // Targeted Overpass query: fetch ONLY route relations plus stop/platform member nodes and
    // platform way centers (never `>;` which over-fetches every railway track way and node!).
    let query = format!(
        "[out:json][timeout:45];\
        relation[\"type\"=\"route\"][\"route\"~\"^(tram|light_rail|subway)$\"]({:.6},{:.6},{:.6},{:.6})->.r;\
        .r out body;\
        (\
          node(r.r:\"stop\");node(r.r:\"stop_entry_only\");node(r.r:\"stop_exit_only\");\
          node(r.r:\"platform\");node(r.r:\"platform_entry_only\");node(r.r:\"platform_exit_only\");\
          way(r.r:\"platform\");way(r.r:\"platform_entry_only\");way(r.r:\"platform_exit_only\");\
        );\
        out center qt;",
        b.min_lat, b.min_lon, b.max_lat, b.max_lon
    );

    let resp = query_overpass_cached(
        &client,
        cache,
        cancel,
        &query,
        "transit_routes_v2",
        &mirrors,
    )?;

    Ok(parse_transit_routes(bbox, resp))
}

fn parse_transit_routes(bbox: &BBox, resp: OverpassResponse) -> Vec<OsmTransitRouteDraft> {
    let mut nodes: BTreeMap<i64, LonLat> = BTreeMap::new();
    let mut ways_raw: Vec<(i64, Vec<i64>)> = Vec::new();
    let mut way_centers: BTreeMap<i64, LonLat> = BTreeMap::new();
    let mut rels: Vec<OverpassElement> = Vec::new();

    for el in resp.elements {
        match el.kind.as_str() {
            "node" => {
                if let (Some(lat), Some(lon)) = (el.lat, el.lon) {
                    nodes.insert(el.id, LonLat::new(lon, lat));
                }
            }
            "way" => {
                if let Some(c) = el.center {
                    way_centers.insert(el.id, LonLat::new(c.lon, c.lat));
                } else {
                    ways_raw.push((el.id, el.nodes));
                }
            }
            "relation" => {
                rels.push(el);
            }
            _ => {}
        }
    }

    for (wid, nids) in ways_raw {
        let mut sx = 0.0f64;
        let mut sy = 0.0f64;
        let mut cnt = 0u32;
        for nid in nids {
            if let Some(ll) = nodes.get(&nid) {
                sx += ll.lon;
                sy += ll.lat;
                cnt += 1;
            }
        }
        if cnt > 0 {
            way_centers.insert(wid, LonLat::new(sx / (cnt as f64), sy / (cnt as f64)));
        }
    }

    let proj = core_types::LocalProj::from_origin(bbox.center());
    let clip_box = bbox;

    // Deduplicate bidirectional variants by `(mode, operator_or_network, canonical_ref)` keeping the
    // variant with the longest contiguous in-bbox stop sequence.
    let mut best_by_key: BTreeMap<(String, String, String), OsmTransitRouteDraft> = BTreeMap::new();

    let flush_run = |cur: &mut Vec<LonLat>, best: &mut Vec<LonLat>| {
        if cur.len() > best.len() {
            *best = std::mem::take(cur);
        } else {
            cur.clear();
        }
    };

    for rel in rels {
        let route_tag = rel.tags.get("route").map(|s| s.as_str()).unwrap_or("");
        let mode = match route_tag {
            "subway" => "Metro",
            "tram" | "light_rail" => "Tram",
            _ => continue,
        };
        let ref_str = rel
            .tags
            .get("ref")
            .or_else(|| rel.tags.get("name"))
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("{mode}-{}", rel.id));
        let agency_tag = rel
            .tags
            .get("operator")
            .or_else(|| rel.tags.get("network"))
            .map(|s| s.trim().to_ascii_lowercase())
            .unwrap_or_default();

        let mut cur_stop_run: Vec<LonLat> = Vec::new();
        let mut best_stop_run: Vec<LonLat> = Vec::new();
        let mut cur_plat_run: Vec<LonLat> = Vec::new();
        let mut best_plat_run: Vec<LonLat> = Vec::new();

        for m in &rel.members {
            let role = m.role.as_str();
            let is_stop = role == "stop" || role.starts_with("stop_");
            let is_plat = role == "platform" || role.starts_with("platform_");
            if !is_stop && !is_plat {
                continue;
            }
            let ll_opt = match m.kind.as_str() {
                "node" => nodes.get(&m.ref_id).copied(),
                "way" => way_centers.get(&m.ref_id).copied(),
                _ => None,
            };
            let (run, best) = if is_stop {
                (&mut cur_stop_run, &mut best_stop_run)
            } else {
                (&mut cur_plat_run, &mut best_plat_run)
            };
            let Some(ll) = ll_opt.filter(|ll| {
                ll.lon >= clip_box.min_lon
                    && ll.lon <= clip_box.max_lon
                    && ll.lat >= clip_box.min_lat
                    && ll.lat <= clip_box.max_lat
            }) else {
                flush_run(run, best);
                continue;
            };
            // Count distinct stops before choosing the longer run or role.
            if run
                .last()
                .is_none_or(|&prev| proj.to_local(prev).distance_to(proj.to_local(ll)) >= 120.0)
            {
                run.push(ll);
            }
        }
        flush_run(&mut cur_stop_run, &mut best_stop_run);
        flush_run(&mut cur_plat_run, &mut best_plat_run);

        // Pick whichever role (stop positions vs platforms) produced the richer contiguous sequence!
        let clean_pts = if best_stop_run.len() >= best_plat_run.len() {
            best_stop_run
        } else {
            best_plat_run
        };
        if clean_pts.len() < 2 {
            continue;
        }

        let key = (mode.to_string(), agency_tag, ref_str.to_ascii_lowercase());
        let replace = match best_by_key.get(&key) {
            None => true,
            Some(prev) => clean_pts.len() > prev.stop_lonlats.len(),
        };
        if replace {
            let color = rel.tags.get("colour").and_then(|c| parse_hex_color(c));
            let prefix = if mode == "Metro" { "M" } else { "T" };
            let display_name = if ref_str.len() <= 8 {
                format!("{prefix}{ref_str}")
            } else {
                ref_str.chars().take(16).collect()
            };
            best_by_key.insert(
                key,
                OsmTransitRouteDraft {
                    name: display_name,
                    mode: mode.to_string(),
                    color,
                    stop_lonlats: clean_pts,
                },
            );
        }
    }

    let mut out: Vec<OsmTransitRouteDraft> = best_by_key.into_values().collect();
    out.sort_by(|a, b| b.stop_lonlats.len().cmp(&a.stop_lonlats.len()));
    out.truncate(16);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overpass_out_tags_bb_qt_buildings_parse_without_nodes() {
        let json = br#"{
            "elements": [
                {
                    "type": "way",
                    "id": 30480230,
                    "bounds": { "minlat": 47.3760, "minlon": 8.5380, "maxlat": 47.3762, "maxlon": 8.5383 },
                    "tags": { "building": "commercial", "building:levels": "5" }
                }
            ]
        }"#;
        let parsed = validate_overpass_json(json, "buildings_tags_bb").unwrap();
        let mut raw = OsmRawData::default();
        let mut s1 = BTreeSet::new();
        let mut s2 = BTreeSet::new();
        let mut s3 = BTreeSet::new();
        let mut s4 = BTreeSet::new();
        let mut s5 = BTreeSet::new();
        let mut ways = BTreeMap::new();
        let mut rels = Vec::new();
        ingest_elements(
            &mut raw,
            parsed.elements,
            &mut s1,
            &mut s2,
            &mut s3,
            &mut s4,
            &mut s5,
            &mut ways,
            &mut rels,
        );
        assert_eq!(raw.building_ways.len(), 1);
        assert_eq!(raw.building_ways[0].building, "commercial");
        assert_eq!(raw.building_ways[0].levels, Some(5.0));
        assert!(raw.building_ways[0].precomputed_footprint.is_some());
    }

    #[test]
    fn transit_import_splits_gaps_prefers_longer_platform_runs_and_keeps_agencies() {
        let bbox = BBox::new(8.60, 49.85, 8.69, 49.91).unwrap();
        let data = serde_json::json!({"elements":[
            {"type":"relation","id":1,"tags":{"route":"tram","ref":"1","operator":"A"},"members":[
                {"type":"node","ref":1,"role":"stop"},
                {"type":"node","ref":2,"role":"stop"},
                {"type":"node","ref":1,"role":"platform"},
                {"type":"node","ref":2,"role":"platform"},
                {"type":"node","ref":3,"role":"platform"},
                {"type":"way","ref":4,"role":"platform"},
                {"type":"node","ref":5,"role":"platform"},
                {"type":"node","ref":6,"role":"platform_exit_only"}
            ]},
            {"type":"relation","id":2,"tags":{"route":"tram","ref":"1","operator":"B"},"members":[
                {"type":"node","ref":1,"role":"stop"},
                {"type":"node","ref":2,"role":"stop"}
            ]},
            {"type":"node","id":1,"lon":8.61,"lat":49.88},
            {"type":"node","id":2,"lon":8.62,"lat":49.88},
            {"type":"node","id":3,"lon":8.691,"lat":49.88},
            {"type":"way","id":4,"center":{"lon":8.64,"lat":49.88}},
            {"type":"node","id":5,"lon":8.65,"lat":49.88},
            {"type":"node","id":6,"lon":8.66,"lat":49.88}
        ]});
        let routes = parse_transit_routes(&bbox, serde_json::from_value(data).unwrap());
        assert_eq!(routes.len(), 2);
        assert_eq!(
            routes[0]
                .stop_lonlats
                .iter()
                .map(|ll| ll.lon)
                .collect::<Vec<_>>(),
            vec![8.64, 8.65, 8.66]
        );
        assert_eq!(routes[1].stop_lonlats.len(), 2);
    }

    #[test]
    fn parse_hex_color_handles_non_ascii_without_panicking() {
        assert_eq!(parse_hex_color("#ff00aa"), Some([255, 0, 170]));
        assert_eq!(parse_hex_color("00AA11"), Some([0, 170, 17]));
        assert_eq!(parse_hex_color("黄色"), None);
        assert_eq!(parse_hex_color("aé123"), None);
        assert_eq!(parse_hex_color("#123"), None);
    }
}
