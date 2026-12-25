//! Existing tram and metro lines from OpenStreetMap.

use crate::error::IngestError;
use crate::osm_overpass::{
    mirrors_for, query_overpass_cached, OverpassElement, OverpassMember, OverpassResponse,
};
use crate::progress::CancelFlag;
use city_store::TileCache;
use core_types::{BBox, LocalProj, LonLat};
use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap};
use std::time::Duration;

/// Only the lines with the most stops are imported.
const MAX_LINES: usize = 16;
/// Stops of a line that are closer to each other are one stop with several positions.
const MIN_STOP_DISTANCE_M: f32 = 120.0;

/// A line with its stops in the selected area.
#[derive(Debug, Clone)]
pub struct OsmTransitRouteDraft {
    pub name: String,
    /// `"Metro"` for `subway`, `"Tram"` for `tram` and `light_rail`.
    pub mode: String,
    pub color: Option<[u8; 3]>,
    pub stop_lonlats: Vec<LonLat>,
}

/// Loads the tram and metro lines in an area, from the cache if they were loaded before.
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

    let mirrors = mirrors_for(bbox);
    let b = bbox.expand_meters(250.0);
    // The routes with their stops and platforms, but without the tracks, which are far more data.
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

    let label = "transit_routes_v2";
    let response = query_overpass_cached(&client, cache, cancel, &query, label, &mirrors)?;
    Ok(parse_transit_routes(bbox, response))
}

/// Positions of stops and platforms. A platform that is an area counts with its centre.
struct Places(HashMap<(String, i64), LonLat>);

impl Places {
    fn of(elements: &[OverpassElement]) -> Self {
        let position = |e: &OverpassElement| match &e.center {
            Some(center) => Some(LonLat::new(center.lon, center.lat)),
            None => Some(LonLat::new(e.lon?, e.lat?)),
        };
        let place = |e: &OverpassElement| Some(((e.kind.clone(), e.id), position(e)?));
        Self(elements.iter().filter_map(place).collect())
    }

    fn get(&self, member: &OverpassMember) -> Option<LonLat> {
        self.0.get(&(member.kind.clone(), member.ref_id)).copied()
    }
}

fn parse_transit_routes(bbox: &BBox, response: OverpassResponse) -> Vec<OsmTransitRouteDraft> {
    let places = Places::of(&response.elements);
    // OpenStreetMap has every direction and variant of a line. The one with the most stops in the
    // area stands for all of them.
    let mut lines: BTreeMap<(&str, String, String), OsmTransitRouteDraft> = BTreeMap::new();
    for relation in response.elements.iter().filter(|e| e.kind == "relation") {
        let tag = |key: &str| relation.tags.get(key).map(|value| value.trim());
        let mode = match tag("route") {
            Some("subway") => "Metro",
            Some("tram" | "light_rail") => "Tram",
            _ => continue,
        };
        let stops = longest_run(&relation.members, "stop", &places, bbox);
        let platforms = longest_run(&relation.members, "platform", &places, bbox);
        let stop_lonlats = if stops.len() >= platforms.len() {
            stops
        } else {
            platforms
        };
        if stop_lonlats.len() < 2 {
            continue;
        }

        let number = tag("ref")
            .or_else(|| tag("name"))
            .filter(|name| !name.is_empty());
        let number = number.map_or_else(|| format!("{mode}-{}", relation.id), str::to_owned);
        let agency = tag("operator")
            .or_else(|| tag("network"))
            .unwrap_or_default();
        let key = (
            mode,
            agency.to_ascii_lowercase(),
            number.to_ascii_lowercase(),
        );
        let known_stops = lines.get(&key).map_or(0, |line| line.stop_lonlats.len());
        if stop_lonlats.len() > known_stops {
            let name = if number.len() <= 8 {
                format!("{}{number}", &mode[..1])
            } else {
                number.chars().take(16).collect()
            };
            let color = tag("colour").and_then(parse_hex_color);
            lines.insert(
                key,
                OsmTransitRouteDraft {
                    name,
                    mode: mode.into(),
                    color,
                    stop_lonlats,
                },
            );
        }
    }

    let mut lines: Vec<OsmTransitRouteDraft> = lines.into_values().collect();
    lines.sort_by_key(|line| Reverse(line.stop_lonlats.len()));
    lines.truncate(MAX_LINES);
    lines
}

/// The longest part of a route that does not leave the area. `role` is `stop` or `platform`, also
/// with an addition like in `stop_entry_only`.
fn longest_run(
    members: &[OverpassMember],
    role: &str,
    places: &Places,
    area: &BBox,
) -> Vec<LonLat> {
    let proj = LocalProj::from_origin(area.center());
    let distance_m = |a: LonLat, b: LonLat| proj.to_local(a).distance_to(proj.to_local(b));
    let has_role = |member: &&OverpassMember| {
        member
            .role
            .strip_prefix(role)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('_'))
    };
    let mut longest = Vec::new();
    let mut run: Vec<LonLat> = Vec::new();
    for member in members.iter().filter(has_role) {
        if let Some(place) = places.get(member).filter(|&place| area.contains(place)) {
            if run
                .last()
                .is_none_or(|&last| distance_m(last, place) >= MIN_STOP_DISTANCE_M)
            {
                run.push(place);
            }
            continue;
        }
        if run.len() > longest.len() {
            std::mem::swap(&mut run, &mut longest);
        }
        run.clear();
    }
    if run.len() > longest.len() {
        run
    } else {
        longest
    }
}

/// Reads a colour like `#1a2b3c`.
fn parse_hex_color(text: &str) -> Option<[u8; 3]> {
    let digits = text.trim().trim_start_matches('#');
    if digits.len() != 6 || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let [_, r, g, b] = u32::from_str_radix(digits, 16).ok()?.to_be_bytes();
    Some([r, g, b])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_longest_run_of_stops_or_platforms_is_imported_for_each_operator() {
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
    fn colors_that_are_not_hexadecimal_are_ignored() {
        assert_eq!(parse_hex_color("#ff00aa"), Some([255, 0, 170]));
        assert_eq!(parse_hex_color("00AA11"), Some([0, 170, 17]));
        assert_eq!(parse_hex_color("黄色"), None);
        assert_eq!(parse_hex_color("aé123"), None);
        assert_eq!(parse_hex_color("#123"), None);
    }
}
