use core_types::{LonLat, PoiKind};
use std::collections::{BTreeMap, BTreeSet};

/// Intermediate OSM representation shared between Overpass API and `.osm.pbf` importers.
/// Uses `BTreeMap` / `BTreeSet` for 100% deterministic graph construction.
#[derive(Debug, Default)]
pub struct OsmRawData {
    pub nodes: BTreeMap<i64, LonLat>,
    pub signal_nodes: BTreeSet<i64>,
    pub road_ways: Vec<OsmRoadWay>,
    pub building_ways: Vec<OsmBuildingWay>,
    pub landuse_polys: Vec<OsmLandusePoly>,
    pub water_polys: Vec<OsmWaterPoly>,
    pub pois: Vec<OsmPoi>,
}

#[derive(Debug, Clone)]
pub struct OsmRoadWay {
    pub osm_id: i64,
    pub run_idx: u16,
    pub node_ids: Vec<i64>,
    pub highway: String,
    pub oneway: Option<String>,
    pub junction: Option<String>,
    pub access: Option<String>,
    pub motor_vehicle: Option<String>,
    pub area_yes: bool,
    pub lanes: Option<u8>,
    pub lanes_forward: Option<u8>,
    pub lanes_backward: Option<u8>,
    pub maxspeed_kmh: Option<f32>,
    pub width_m: Option<f32>,
    pub layer: i8,
    pub is_bridge: bool,
    pub is_tunnel: bool,
    pub has_bus_lane: bool,
    pub oneway_bus_no: bool,
    pub has_tram_track: bool,
    pub name: Option<String>,
}

#[derive(Debug, Clone)]
pub struct OsmBuildingWay {
    pub osm_id: i64,
    pub node_ids: Vec<i64>,
    /// Compact Overpass `out bb center qt;` footprint `(center, sw, ne)` avoiding 10x–15x node bloat.
    pub precomputed_footprint: Option<(LonLat, LonLat, LonLat)>,
    pub building: String,
    pub amenity: Option<String>,
    pub office: Option<String>,
    pub shop: Option<String>,
    pub name: Option<String>,
    pub levels: Option<f32>,
    pub height_m: Option<f32>,
}

#[derive(Debug, Clone)]
pub struct OsmLandusePoly {
    pub osm_id: i64,
    pub node_ids: Vec<i64>,
    pub landuse: String,
}

#[derive(Debug, Clone)]
pub struct OsmWaterPoly {
    pub osm_id: i64,
    pub node_ids: Vec<i64>,
    pub is_river: bool,
}

#[derive(Debug, Clone)]
pub struct OsmPoi {
    pub osm_id: i64,
    pub coord: LonLat,
    pub kind: PoiKind,
    pub weight: f32,
    pub name: Option<String>,
}

/// Splits a sequence of node IDs into maximal contiguous runs whose nodes satisfy `pred`.
/// Prevents clipping from bridging gaps (`inside -> outside -> inside`) with fabricated straight edges.
pub fn split_contiguous_runs<F: Fn(i64) -> bool>(node_ids: &[i64], pred: F) -> Vec<Vec<i64>> {
    let mut runs = Vec::new();
    let mut current: Vec<i64> = Vec::new();
    for &nid in node_ids {
        if pred(nid) {
            current.push(nid);
        } else if current.len() >= 2 {
            runs.push(std::mem::take(&mut current));
        } else {
            current.clear();
        }
    }
    if current.len() >= 2 {
        runs.push(current);
    }
    runs
}

/// Parses OSM `maxspeed` strings (e.g. `"50"`, `"30 mph"`, `"RU:urban"`, `"DE:zone30"`).
pub fn parse_maxspeed_kmh(raw: &str) -> Option<f32> {
    let s = raw.trim().to_ascii_lowercase();
    if s.is_empty() || s == "none" || s == "signals" || s == "variable" {
        return None;
    }
    if s.contains("zone30") || s.contains("zone:30") {
        return Some(30.0);
    }
    if s.contains("zone20") || s.contains("zone:20") {
        return Some(20.0);
    }
    if s.contains("living_street") {
        return Some(15.0);
    }
    if s.contains("urban") {
        return Some(50.0);
    }
    if s.contains("rural") {
        return Some(90.0);
    }
    if s.contains("motorway") {
        return Some(120.0);
    }
    let is_mph = s.contains("mph");
    let num_str: String = s
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.' || *c == ',')
        .map(|c| if c == ',' { '.' } else { c })
        .collect();
    let val: f32 = num_str.parse().ok()?;
    if val <= 0.0 || val > 250.0 {
        return None;
    }
    Some(if is_mph { val * 1.60934 } else { val })
}

/// Parses OSM numeric lengths/heights (e.g. `"12"`, `"12.5 m"`, `"3,5"`, `"12 ft"`).
pub fn parse_meters(raw: &str) -> Option<f32> {
    let s = raw.trim().to_ascii_lowercase();
    let is_feet = s.contains("ft") || s.contains('\'');
    let num_str: String = s
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.' || *c == ',')
        .map(|c| if c == ',' { '.' } else { c })
        .collect();
    let mut val: f32 = num_str.parse().ok()?;
    if is_feet {
        val *= 0.3048;
    }
    if val > 0.0 && val < 1000.0 {
        Some(val)
    } else {
        None
    }
}

/// Maps common OSM POI tags to `(PoiKind, attraction_weight)`.
pub fn classify_poi_tags(
    amenity: Option<&str>,
    shop: Option<&str>,
    office: Option<&str>,
    railway: Option<&str>,
    aeroway: Option<&str>,
    leisure: Option<&str>,
) -> Option<(PoiKind, f32)> {
    if let Some(r) = railway {
        if matches!(r, "station" | "halt" | "subway_entrance") {
            return Some((PoiKind::TransitHub, 8.0));
        }
    }
    if let Some(a) = aeroway {
        if matches!(a, "terminal" | "aerodrome") {
            return Some((PoiKind::Airport, 15.0));
        }
    }
    if let Some(am) = amenity {
        return match am {
            "university" | "college" => Some((PoiKind::University, 10.0)),
            "school" | "kindergarten" => Some((PoiKind::School, 4.0)),
            "hospital" | "clinic" => Some((PoiKind::Hospital, 7.0)),
            "bus_station" | "ferry_terminal" => Some((PoiKind::TransitHub, 6.0)),
            "marketplace" | "theatre" | "cinema" | "townhall" => Some((PoiKind::Other, 3.0)),
            _ => None,
        };
    }
    if let Some(sh) = shop {
        return match sh {
            "mall" | "department_store" => Some((PoiKind::Mall, 9.0)),
            "supermarket" => Some((PoiKind::Mall, 3.0)),
            _ => Some((PoiKind::Other, 1.0)),
        };
    }
    if office.is_some() {
        return Some((PoiKind::OfficeCluster, 3.5));
    }
    if let Some(l) = leisure {
        return match l {
            "stadium" | "sports_centre" => Some((PoiKind::Stadium, 5.0)),
            "park" => Some((PoiKind::Park, 2.0)),
            _ => None,
        };
    }
    None
}
