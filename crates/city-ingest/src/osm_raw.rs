use core_types::{LonLat, PoiKind};
use std::collections::{BTreeMap, BTreeSet};

/// OSM data of one area, collected from the Overpass API or a `.osm.pbf` file. Ordered maps keep
/// the graph independent of the input order.
#[derive(Debug, Default)]
pub struct OsmRawData {
    pub nodes: BTreeMap<i64, LonLat>,
    pub signal_nodes: BTreeSet<i64>,
    pub road_ways: Vec<OsmRoadWay>,
    pub building_ways: Vec<OsmBuildingWay>,
    pub landuse_polys: Vec<OsmLandusePoly>,
    pub water_polys: Vec<OsmWaterPoly>,
    pub turn_restrictions: Vec<OsmTurnRestriction>,
    pub pois: Vec<OsmPoi>,
    /// Ways and tagged nodes already read, as several queries can return the same element.
    seen_ways: BTreeSet<i64>,
    seen_pois: BTreeSet<i64>,
    /// Nodes of ways without a use of their own, which may be part of a water multipolygon.
    outline_ways: BTreeMap<i64, Vec<i64>>,
    water_relations: Vec<(i64, bool, Vec<i64>)>,
}

#[derive(Debug, Clone, Default)]
pub struct OsmRoadWay {
    pub osm_id: i64,
    pub node_ids: Vec<i64>,
    pub highway: String,
    pub oneway: Option<String>,
    pub junction: Option<String>,
    /// Closed to the public.
    pub is_private: bool,
    /// Closed to general car traffic.
    pub no_cars: bool,
    /// Open to buses even if closed to cars.
    pub bus_allowed: bool,
    pub area_yes: bool,
    pub lanes: Option<u8>,
    pub lanes_forward: Option<u8>,
    pub lanes_backward: Option<u8>,
    /// Middle lanes for turning from either direction.
    pub lanes_both_ways: Option<u8>,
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

/// Centre, south-west and north-east corner of a building.
pub type Footprint = (LonLat, LonLat, LonLat);

#[derive(Debug, Clone, Default)]
pub struct OsmBuildingWay {
    pub osm_id: i64,
    pub node_ids: Vec<i64>,
    /// Bounding box if the outline was not requested, which keeps the response small.
    pub precomputed_footprint: Option<Footprint>,
    pub building: String,
    pub has_address: bool,
    pub amenity: Option<String>,
    pub office: Option<String>,
    pub shop: Option<String>,
    pub name: Option<String>,
    /// Attraction of a point of interest mapped as a building.
    pub poi: Option<(PoiKind, f32)>,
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

/// `type=restriction` relation via a single node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OsmTurnRestriction {
    pub from_way: i64,
    pub via_node: i64,
    pub to_way: i64,
    /// `only_*`: every other turn from the same way is forbidden.
    pub only: bool,
}

#[derive(Debug, Clone)]
pub struct OsmPoi {
    pub osm_id: i64,
    pub coord: LonLat,
    pub kind: PoiKind,
    pub weight: f32,
    pub name: Option<String>,
}

/// Tags of one OSM element.
#[derive(Debug, Default)]
pub struct Tags<'a>(BTreeMap<&'a str, &'a str>);

impl<'a> FromIterator<(&'a str, &'a str)> for Tags<'a> {
    fn from_iter<T: IntoIterator<Item = (&'a str, &'a str)>>(iter: T) -> Self {
        Self(iter.into_iter().collect())
    }
}

impl<'a> Tags<'a> {
    pub fn get(&self, key: &str) -> Option<&'a str> {
        self.0.get(key).copied()
    }

    fn is(&self, key: &str, value: &str) -> bool {
        self.get(key) == Some(value)
    }

    fn owned(&self, key: &str) -> Option<String> {
        self.get(key).map(str::to_string)
    }

    fn count(&self, key: &str) -> Option<u8> {
        let count = self.get(key)?.parse().ok()?;
        (1..=16).contains(&count).then_some(count)
    }

    /// True for any value but `no`.
    fn flag(&self, key: &str) -> bool {
        self.get(key).is_some_and(|v| v != "no" && !v.is_empty())
    }
}

/// Member of an OSM relation.
#[derive(Debug, Clone, Copy)]
pub struct Member<'a> {
    pub kind: MemberKind,
    pub id: i64,
    pub role: &'a str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemberKind {
    Node,
    Way,
    Relation,
}

impl OsmRoadWay {
    fn from_tags(osm_id: i64, node_ids: Vec<i64>, highway: &str, tags: &Tags) -> Self {
        // The most specific tag decides (https://wiki.openstreetmap.org/wiki/Key:access).
        let car_access = ["motorcar", "motor_vehicle", "vehicle", "access"]
            .into_iter()
            .find_map(|key| tags.get(key));
        let has_bus_lane = ["bus:lanes", "bus:lanes:forward", "bus:lanes:backward"]
            .into_iter()
            .any(|key| tags.get(key).is_some())
            || tags.is("psv", "designated");
        let bus_allowed = has_bus_lane
            || ["bus", "psv"]
                .into_iter()
                .any(|key| matches!(tags.get(key), Some("yes" | "designated")))
            || matches!(car_access, Some("psv" | "bus"));
        Self {
            osm_id,
            node_ids,
            highway: highway.to_string(),
            oneway: tags.owned("oneway"),
            junction: tags.owned("junction"),
            is_private: matches!(tags.get("access"), Some("no" | "private")),
            no_cars: matches!(
                car_access,
                Some(
                    "no" | "private"
                        | "agricultural"
                        | "forestry"
                        | "agricultural;forestry"
                        | "delivery"
                        | "emergency"
                        | "permit"
                        | "psv"
                        | "bus"
                )
            ),
            bus_allowed,
            area_yes: tags.is("area", "yes"),
            lanes: tags.count("lanes"),
            lanes_forward: tags.count("lanes:forward"),
            lanes_backward: tags.count("lanes:backward"),
            lanes_both_ways: tags.count("lanes:both_ways"),
            maxspeed_kmh: tags.get("maxspeed").and_then(parse_maxspeed_kmh),
            width_m: tags.get("width").and_then(parse_meters),
            layer: tags.get("layer").and_then(|v| v.parse().ok()).unwrap_or(0),
            is_bridge: tags.flag("bridge"),
            is_tunnel: tags.flag("tunnel"),
            has_bus_lane,
            oneway_bus_no: tags.is("oneway:bus", "no") || tags.is("oneway:psv", "no"),
            has_tram_track: tags.is("embedded_rails", "tram"),
            name: tags.owned("name"),
        }
    }
}

impl OsmRawData {
    pub fn add_node(&mut self, id: i64, coord: LonLat, tags: &Tags) {
        self.nodes.insert(id, coord);
        if tags.is("highway", "traffic_signals") {
            self.signal_nodes.insert(id);
        }
        if let Some((kind, weight)) = classify_poi_tags(tags) {
            if self.seen_pois.insert(id) {
                self.pois.push(OsmPoi {
                    osm_id: id,
                    coord,
                    kind,
                    weight,
                    name: tags.owned("name"),
                });
            }
        }
    }

    pub fn add_way(
        &mut self,
        id: i64,
        node_ids: Vec<i64>,
        footprint: Option<Footprint>,
        tags: &Tags,
    ) {
        let is_area = node_ids.len() >= 3;
        if let Some(highway) = tags.get("highway") {
            if node_ids.len() >= 2 && self.seen_ways.insert(id) {
                self.road_ways
                    .push(OsmRoadWay::from_tags(id, node_ids, highway, tags));
            }
            return;
        }
        if is_area {
            self.outline_ways
                .entry(id)
                .or_insert_with(|| node_ids.clone());
        } else if node_ids.len() == 2 {
            self.outline_ways.insert(id, node_ids);
            return;
        }
        if let Some(building) = tags.get("building").filter(|&b| b != "no") {
            if (is_area || footprint.is_some()) && self.seen_ways.insert(id) {
                self.building_ways.push(OsmBuildingWay {
                    osm_id: id,
                    node_ids,
                    precomputed_footprint: footprint,
                    building: building.to_string(),
                    has_address: tags.get("addr:housenumber").is_some(),
                    amenity: tags.owned("amenity"),
                    office: tags.owned("office"),
                    shop: tags.owned("shop"),
                    name: tags.owned("name"),
                    poi: classify_poi_tags(tags),
                    levels: tags
                        .get("building:levels")
                        .and_then(|v| v.parse().ok())
                        .filter(|v| (0.5..=200.0).contains(v)),
                    height_m: tags.get("height").and_then(parse_meters),
                });
            }
        } else if tags.is("natural", "water") || tags.is("waterway", "riverbank") {
            if is_area && self.seen_ways.insert(id) {
                self.water_polys.push(OsmWaterPoly {
                    osm_id: id,
                    node_ids,
                    is_river: tags.is("waterway", "riverbank") || tags.is("water", "river"),
                });
            }
        } else if let Some(landuse) = tags.get("landuse") {
            if is_area && self.seen_ways.insert(id) {
                self.landuse_polys.push(OsmLandusePoly {
                    osm_id: id,
                    node_ids,
                    landuse: landuse.to_string(),
                });
            }
        }
    }

    pub fn add_relation(&mut self, id: i64, members: &[Member], tags: &Tags) {
        if tags.is("natural", "water") {
            let is_river = matches!(tags.get("water"), Some("river" | "canal"));
            let outer: Vec<i64> = members
                .iter()
                .filter(|m| m.kind == MemberKind::Way && matches!(m.role, "outer" | ""))
                .map(|m| m.id)
                .collect();
            if !outer.is_empty() {
                self.water_relations.push((id, is_river, outer));
            }
        } else if tags.is("type", "restriction") {
            self.add_turn_restriction(members, tags);
        }
    }

    /// Restrictions via a way, by time of day or only for some vehicles are left out.
    fn add_turn_restriction(&mut self, members: &[Member], tags: &Tags) {
        let Some(kind) = tags
            .get("restriction")
            .or_else(|| tags.get("restriction:motorcar"))
        else {
            return;
        };
        let only = kind.starts_with("only_");
        let exempt = tags
            .get("except")
            .is_some_and(|v| v.split(';').any(|v| v.trim() == "motorcar"));
        if exempt || !(only || kind.starts_with("no_")) {
            return;
        }
        let with_role = |role: &str, kind: MemberKind| {
            members
                .iter()
                .filter(|m| m.role == role && m.kind == kind)
                .map(|m| m.id)
                .collect::<Vec<_>>()
        };
        let [via_node] = with_role("via", MemberKind::Node)[..] else {
            return;
        };
        if !self.nodes.contains_key(&via_node) {
            return;
        }
        for &from_way in &with_role("from", MemberKind::Way) {
            for &to_way in &with_role("to", MemberKind::Way) {
                self.turn_restrictions.push(OsmTurnRestriction {
                    from_way,
                    via_node,
                    to_way,
                    only,
                });
            }
        }
    }

    /// Joins the outer ways of water multipolygons to closed rings. Call once after reading.
    pub fn assemble_water_relations(&mut self) {
        let ways = std::mem::take(&mut self.outline_ways);
        for (relation, is_river, way_ids) in std::mem::take(&mut self.water_relations) {
            let mut segments: Vec<Vec<i64>> = way_ids
                .iter()
                .filter_map(|way| ways.get(way).cloned())
                .collect();
            while let Some(mut ring) = segments.pop() {
                while ring.len() < 4 || ring.first() != ring.last() {
                    let end = ring.last().copied();
                    let next = segments
                        .iter()
                        .position(|s| s.first().copied() == end || s.last().copied() == end);
                    let Some(next) = next else { break };
                    let mut segment = segments.swap_remove(next);
                    if segment.last().copied() == end {
                        segment.reverse();
                    }
                    ring.extend_from_slice(&segment[1..]);
                }
                if ring.len() >= 3 {
                    self.water_polys.push(OsmWaterPoly {
                        osm_id: -relation,
                        node_ids: ring,
                        is_river,
                    });
                }
            }
        }
    }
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

/// Kind and attraction of a point of interest.
pub fn classify_poi_tags(tags: &Tags) -> Option<(PoiKind, f32)> {
    if matches!(
        tags.get("railway"),
        Some("station" | "halt" | "subway_entrance")
    ) {
        return Some((PoiKind::TransitHub, 8.0));
    }
    if matches!(tags.get("aeroway"), Some("terminal" | "aerodrome")) {
        return Some((PoiKind::Airport, 15.0));
    }
    if let Some(amenity) = tags.get("amenity") {
        return match amenity {
            "university" | "college" => Some((PoiKind::University, 10.0)),
            "school" | "kindergarten" => Some((PoiKind::School, 4.0)),
            "hospital" | "clinic" => Some((PoiKind::Hospital, 7.0)),
            "bus_station" | "ferry_terminal" => Some((PoiKind::TransitHub, 6.0)),
            "marketplace" | "theatre" | "cinema" | "townhall" => Some((PoiKind::Other, 3.0)),
            _ => None,
        };
    }
    if let Some(shop) = tags.get("shop") {
        return Some(match shop {
            "mall" | "department_store" => (PoiKind::Mall, 9.0),
            "supermarket" => (PoiKind::Mall, 3.0),
            _ => (PoiKind::Other, 1.0),
        });
    }
    if tags.get("office").is_some() {
        return Some((PoiKind::OfficeCluster, 3.5));
    }
    match tags.get("leisure") {
        Some("stadium" | "sports_centre") => Some((PoiKind::Stadium, 5.0)),
        Some("park") => Some((PoiKind::Park, 2.0)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tags<'a>(pairs: &[(&'a str, &'a str)]) -> Tags<'a> {
        pairs.iter().copied().collect()
    }

    #[test]
    fn maxspeed_units_and_zones() {
        assert_eq!(parse_maxspeed_kmh("50"), Some(50.0));
        assert!((parse_maxspeed_kmh("30 mph").unwrap() - 48.28).abs() < 0.05);
        assert_eq!(parse_maxspeed_kmh("RU:urban"), Some(50.0));
        assert_eq!(parse_maxspeed_kmh("none"), None);
    }

    #[test]
    fn clipping_splits_a_way_instead_of_bridging_the_gap() {
        let runs = split_contiguous_runs(&[1, 2, 99, 100, 3, 4], |id| id < 50);
        assert_eq!(runs, vec![vec![1, 2], vec![3, 4]]);
    }

    #[test]
    fn the_most_specific_access_tag_decides_for_cars() {
        let no_cars = |pairs: &[(&str, &str)]| {
            OsmRoadWay::from_tags(1, vec![1, 2], "residential", &tags(pairs)).no_cars
        };
        assert!(!no_cars(&[]));
        assert!(no_cars(&[("vehicle", "no")]));
        assert!(no_cars(&[("motor_vehicle", "agricultural")]));
        assert!(!no_cars(&[("vehicle", "no"), ("motor_vehicle", "yes")]));
        assert!(!no_cars(&[("motor_vehicle", "destination")]));
    }

    #[test]
    fn turn_restrictions_keep_plain_ones_for_cars_only() {
        let member = |kind, id, role| Member { kind, id, role };
        let members = [
            member(MemberKind::Way, 1, "from"),
            member(MemberKind::Node, 7, "via"),
            member(MemberKind::Way, 2, "to"),
        ];
        let via_way = [members[0], member(MemberKind::Way, 9, "via"), members[2]];
        let mut raw = OsmRawData::default();
        raw.nodes.insert(7, LonLat::new(8.6, 49.8));
        let mut add = |members: &[Member], pairs: &[(&'static str, &'static str)]| {
            let mut pairs = pairs.to_vec();
            pairs.push(("type", "restriction"));
            raw.add_relation(1, members, &tags(&pairs));
        };
        add(&members, &[("restriction", "no_left_turn")]);
        add(&members, &[("restriction", "only_straight_on")]);
        add(
            &members,
            &[("restriction:conditional", "no_left_turn @ (07:00-09:00)")],
        );
        add(&members, &[("restriction:hgv", "no_left_turn")]);
        add(
            &members,
            &[("restriction", "no_u_turn"), ("except", "psv; motorcar")],
        );
        add(&via_way, &[("restriction", "no_u_turn")]);
        let expected = |only| OsmTurnRestriction {
            from_way: 1,
            via_node: 7,
            to_way: 2,
            only,
        };
        assert_eq!(raw.turn_restrictions, [expected(false), expected(true)]);
    }
}
