use crate::error::IngestError;
use crate::osm_overpass::{mirrors_for, query_overpass_cached, OverpassElement, OverpassResponse};
use crate::progress::CancelFlag;
use city_store::TileCache;
use core_types::{BBox, LonLat};
use std::collections::BTreeMap;
use std::time::Duration;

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

    let mirrors = mirrors_for(bbox);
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
