use crate::error::IngestError;
use crate::osm_raw::{Footprint, Member, MemberKind, OsmRawData};
use crate::progress::CancelFlag;
use city_store::{fnv1a64, TileCache};
use core_types::{BBox, LonLat};
use serde::Deserialize;
use std::collections::BTreeMap;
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
pub(crate) struct OverpassCenter {
    pub lat: f64,
    pub lon: f64,
}

#[derive(Debug, Deserialize)]
struct OverpassBounds {
    minlat: f64,
    minlon: f64,
    maxlat: f64,
    maxlon: f64,
}

#[derive(Debug, Deserialize)]
pub(crate) struct OverpassResponse {
    #[serde(default)]
    remark: Option<String>,
    #[serde(default)]
    pub elements: Vec<OverpassElement>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct OverpassMember {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(rename = "ref")]
    pub ref_id: i64,
    #[serde(default)]
    pub role: String,
}

#[derive(Debug, Deserialize)]
pub(crate) struct OverpassElement {
    #[serde(rename = "type")]
    pub kind: String,
    pub id: i64,
    pub lat: Option<f64>,
    pub lon: Option<f64>,
    #[serde(default)]
    pub nodes: Vec<i64>,
    #[serde(default)]
    pub center: Option<OverpassCenter>,
    #[serde(default)]
    bounds: Option<OverpassBounds>,
    #[serde(default)]
    pub members: Vec<OverpassMember>,
    #[serde(default)]
    pub tags: BTreeMap<String, String>,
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

/// Runs a query, or reads its cached response. Mirrors that are busy are tried a second time.
pub(crate) fn query_overpass_cached(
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

/// Mirrors to try in order. The Swiss one only covers Switzerland.
pub(crate) fn mirrors_for(bbox: &BBox) -> Vec<&'static str> {
    let swiss = bbox_in_switzerland(bbox).then_some(OVERPASS_CH_MIRROR);
    swiss
        .into_iter()
        .chain(OVERPASS_MIRRORS.iter().copied())
        .collect()
}

fn format_bbox(b: &BBox) -> String {
    format!(
        "{:.6},{:.6},{:.6},{:.6}",
        b.min_lat, b.min_lon, b.max_lat, b.max_lon
    )
}

/// Pause between queries, as public mirrors reject bursts.
const QUERY_PAUSE: Duration = Duration::from_millis(900);

/// Fetches roads, signals, turn restrictions, water, land use, points of interest and buildings.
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
    let mirrors = mirrors_for(buffered_bbox);
    let bb = format_bbox(buffered_bbox);
    let fetch = |query: &str, label: &str| {
        query_overpass_cached(&client, cache, cancel, query, label, &mirrors)
    };
    let mut raw = OsmRawData::default();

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
    read_elements(&mut raw, fetch(&infra_query, "infra")?.elements);
    raw.assemble_water_relations();

    // The rest is worth having, but a city without it still works.
    let turns =
        format!("[out:json][timeout:60];relation[\"type\"=\"restriction\"]({bb});out body qt;");
    // Tags and bounding boxes only, as outlines make the response several times larger.
    let buildings = format!(
        "[out:json][timeout:60][maxsize:134217728];way[\"building\"]({bb});out tags bb qt;"
    );
    let mut optional = vec![(turns, "turn_restrictions")];
    if include_buildings {
        optional.push((buildings, "buildings_tags_bb"));
    }
    for (query, label) in optional {
        if cancel.is_cancelled() {
            return Err(IngestError::Cancelled);
        }
        std::thread::sleep(QUERY_PAUSE);
        match fetch(&query, label) {
            Ok(response) => read_elements(&mut raw, response.elements),
            Err(IngestError::Cancelled) => return Err(IngestError::Cancelled),
            Err(err) => tracing::warn!("continuing without {label}: {err}"),
        }
    }
    Ok(raw)
}

fn footprint(element: &OverpassElement) -> Option<Footprint> {
    let b = element.bounds.as_ref()?;
    let centre = match &element.center {
        Some(c) => LonLat::new(c.lon, c.lat),
        None => LonLat::new(0.5 * (b.minlon + b.maxlon), 0.5 * (b.minlat + b.maxlat)),
    };
    Some((
        centre,
        LonLat::new(b.minlon, b.minlat),
        LonLat::new(b.maxlon, b.maxlat),
    ))
}

fn read_elements(raw: &mut OsmRawData, elements: Vec<OverpassElement>) {
    for element in elements {
        let tags = element
            .tags
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        match element.kind.as_str() {
            "node" => {
                if let (Some(lon), Some(lat)) = (element.lon, element.lat) {
                    raw.add_node(element.id, LonLat::new(lon, lat), &tags);
                }
            }
            "way" => {
                let footprint = footprint(&element);
                raw.add_way(element.id, element.nodes, footprint, &tags);
            }
            "relation" => {
                let members: Vec<Member> = element
                    .members
                    .iter()
                    .map(|m| Member {
                        kind: match m.kind.as_str() {
                            "node" => MemberKind::Node,
                            "way" => MemberKind::Way,
                            _ => MemberKind::Relation,
                        },
                        id: m.ref_id,
                        role: &m.role,
                    })
                    .collect();
                raw.add_relation(element.id, &members, &tags);
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buildings_are_read_from_tags_and_bounds() {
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
        read_elements(&mut raw, parsed.elements);
        assert_eq!(raw.building_ways.len(), 1);
        assert_eq!(raw.building_ways[0].building, "commercial");
        assert_eq!(raw.building_ways[0].levels, Some(5.0));
        assert!(raw.building_ways[0].precomputed_footprint.is_some());
    }
}
