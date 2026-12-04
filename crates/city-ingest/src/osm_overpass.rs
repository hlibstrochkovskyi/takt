use crate::error::IngestError;
use crate::osm_raw::{
    classify_poi_tags, parse_maxspeed_kmh, parse_meters, OsmBuildingWay, OsmLandusePoly, OsmPoi,
    OsmRawData, OsmRoadWay, OsmWaterPoly,
};
use crate::progress::CancelFlag;
use city_store::{fnv1a64, TileCache};
use core_types::{BBox, LonLat};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::time::Duration;

const OVERPASS_MIRRORS: &[&str] = &[
    "https://overpass-api.de/api/interpreter",
    "https://overpass.kumi.systems/api/interpreter",
    "https://maps.mail.ru/osm/tools/overpass/api/interpreter",
];

#[derive(Debug, Deserialize)]
struct OverpassResponse {
    #[serde(default)]
    elements: Vec<OverpassElement>,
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
    tags: BTreeMap<String, String>,
}

fn query_overpass_cached(
    client: &reqwest::blocking::Client,
    cache: &TileCache,
    cancel: &CancelFlag,
    query: &str,
    label: &str,
) -> Result<OverpassResponse, IngestError> {
    if cancel.is_cancelled() {
        return Err(IngestError::Cancelled);
    }

    let key = format!("{label}_{:016x}", fnv1a64(query.as_bytes()));
    let json_bytes = if let Some(cached) = cache.read_overpass(&key) {
        tracing::info!("overpass cache hit for {label}");
        cached
    } else {
        let mut last_err = String::new();
        let mut fetched = None;
        for &mirror in OVERPASS_MIRRORS {
            if cancel.is_cancelled() {
                return Err(IngestError::Cancelled);
            }
            tracing::info!("querying Overpass ({label}) via {mirror}");
            match client
                .post(mirror)
                .form(&[("data", query)])
                .send()
            {
                Ok(resp) if resp.status().is_success() => match resp.bytes() {
                    Ok(b) if !b.is_empty() => {
                        let bytes = b.to_vec();
                        let _ = cache.write_overpass(&key, &bytes);
                        fetched = Some(bytes);
                        break;
                    }
                    Ok(_) => last_err = format!("{mirror}: empty response"),
                    Err(e) => last_err = format!("{mirror}: body read failed: {e}"),
                },
                Ok(resp) => {
                    last_err = format!("{mirror}: HTTP {}", resp.status());
                }
                Err(e) => {
                    last_err = format!("{mirror}: {e}");
                }
            }
            std::thread::sleep(Duration::from_millis(600));
        }
        fetched.ok_or_else(|| IngestError::Overpass(last_err))?
    };

    serde_json::from_slice(&json_bytes)
        .map_err(|e| IngestError::Overpass(format!("failed to parse Overpass JSON ({label}): {e}")))
}

fn format_bbox(b: &BBox) -> String {
    format!("{:.6},{:.6},{:.6},{:.6}", b.min_lat, b.min_lon, b.max_lat, b.max_lon)
}

/// Fetches OSM roads, traffic signals, water bodies, landuse, POIs, and buildings
/// in layered queries with disk caching and mirror fallback.
pub fn fetch_overpass(
    buffered_bbox: &BBox,
    cache: &TileCache,
    cancel: &CancelFlag,
    include_buildings: bool,
) -> Result<OsmRawData, IngestError> {
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(90))
        .user_agent("urban-sim/0.1 (open urban mobility simulator)")
        .build()
        .map_err(|e| IngestError::Network(e.to_string()))?;

    let bb = format_bbox(buffered_bbox);

    // Layer 1: Roads, traffic signals, water, landuse, and POIs
    let infra_query = format!(
        "[out:json][timeout:60];(\
            way[\"highway\"]({bb});\
            node[\"highway\"=\"traffic_signals\"]({bb});\
            way[\"natural\"=\"water\"]({bb});\
            way[\"waterway\"=\"riverbank\"]({bb});\
            way[\"landuse\"]({bb});\
            node[\"amenity\"]({bb});\
            node[\"railway\"~\"station|halt|subway_entrance\"]({bb});\
            node[\"shop\"~\"mall|department_store|supermarket\"]({bb});\
            node[\"office\"]({bb});\
        );(._;>;);out body;"
    );

    let mut raw = OsmRawData::default();
    let infra = query_overpass_cached(&client, cache, cancel, &infra_query, "infra")?;
    ingest_overpass_elements(&mut raw, infra.elements);

    // Layer 2: Buildings (fetched separately so large zones don't timeout road queries)
    if include_buildings {
        if cancel.is_cancelled() {
            return Err(IngestError::Cancelled);
        }
        let bldg_query = format!(
            "[out:json][timeout:60];(\
                way[\"building\"]({bb});\
            );(._;>;);out body;"
        );
        match query_overpass_cached(&client, cache, cancel, &bldg_query, "buildings") {
            Ok(resp) => ingest_overpass_elements(&mut raw, resp.elements),
            Err(IngestError::Cancelled) => return Err(IngestError::Cancelled),
            Err(err) => {
                tracing::warn!("Building Overpass layer failed ({err}); continuing with roads/POIs only");
            }
        }
    }

    Ok(raw)
}

fn ingest_overpass_elements(raw: &mut OsmRawData, elements: Vec<OverpassElement>) {
    for el in elements {
        match el.kind.as_str() {
            "node" => {
                if let (Some(lon), Some(lat)) = (el.lon, el.lat) {
                    let coord = LonLat::new(lon, lat);
                    raw.nodes.insert(el.id, coord);
                    if el.tags.get("highway").map(String::as_str) == Some("traffic_signals") {
                        raw.signal_nodes.insert(el.id);
                    }
                    if let Some((kind, weight)) = classify_poi_tags(
                        el.tags.get("amenity").map(String::as_str),
                        el.tags.get("shop").map(String::as_str),
                        el.tags.get("office").map(String::as_str),
                        el.tags.get("railway").map(String::as_str),
                        el.tags.get("aeroway").map(String::as_str),
                        el.tags.get("leisure").map(String::as_str),
                    ) {
                        raw.pois.push(OsmPoi {
                            coord,
                            kind,
                            weight,
                            name: el.tags.get("name").cloned(),
                        });
                    }
                }
            }
            "way" => {
                if el.nodes.len() < 2 {
                    continue;
                }
                if let Some(hw) = el.tags.get("highway") {
                    let lanes = el
                        .tags
                        .get("lanes")
                        .and_then(|s| s.parse::<u8>().ok())
                        .filter(|&v| v > 0 && v <= 16);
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
                    let has_tram_track =
                        el.tags.get("embedded_rails").map(String::as_str) == Some("tram");

                    raw.road_ways.push(OsmRoadWay {
                        osm_id: el.id,
                        node_ids: el.nodes,
                        highway: hw.clone(),
                        oneway: el.tags.get("oneway").cloned(),
                        junction: el.tags.get("junction").cloned(),
                        lanes,
                        maxspeed_kmh,
                        width_m,
                        layer,
                        is_bridge,
                        is_tunnel,
                        has_bus_lane,
                        has_tram_track,
                        name: el.tags.get("name").cloned(),
                    });
                } else if let Some(bldg) = el.tags.get("building") {
                    if bldg != "no" && el.nodes.len() >= 3 {
                        let levels = el
                            .tags
                            .get("building:levels")
                            .and_then(|s| s.parse::<f32>().ok())
                            .filter(|&v| v > 0.0 && v <= 200.0);
                        let height_m = el.tags.get("height").and_then(|s| parse_meters(s));
                        raw.building_ways.push(OsmBuildingWay {
                            osm_id: el.id,
                            node_ids: el.nodes,
                            building: bldg.clone(),
                            amenity: el.tags.get("amenity").cloned(),
                            office: el.tags.get("office").cloned(),
                            shop: el.tags.get("shop").cloned(),
                            levels,
                            height_m,
                        });
                    }
                } else if el.tags.get("natural").map(String::as_str) == Some("water")
                    || el.tags.get("waterway").map(String::as_str) == Some("riverbank")
                {
                    if el.nodes.len() >= 3 {
                        let is_river =
                            el.tags.get("waterway").map(String::as_str) == Some("riverbank")
                                || el.tags.get("water").map(String::as_str) == Some("river");
                        raw.water_polys.push(OsmWaterPoly {
                            node_ids: el.nodes,
                            is_river,
                        });
                    }
                } else if let Some(lu) = el.tags.get("landuse") {
                    if el.nodes.len() >= 3 {
                        raw.landuse_polys.push(OsmLandusePoly {
                            node_ids: el.nodes,
                            landuse: lu.clone(),
                        });
                    }
                }
            }
            _ => {}
        }
    }
}
