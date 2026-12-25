//! Turns OSM ways into the road graph.

use crate::error::IngestError;
use crate::osm_raw::{split_contiguous_runs, OsmRawData, OsmRoadWay};
use core_types::connectivity::compute_car_sccs;
use core_types::{
    build_csr_graph, AccessMask, BBox, DemGrid, EdgeFlags, EdgeGeometry, EdgeId, GatewayId,
    GatewayPortal, LocalProj, MetersXY, NodeFlags, NodeId, RawDirectedEdge, RoadClass, RoadGraph,
    TurnRestriction,
};
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};

/// Contiguous part of a way inside the area.
struct Street<'a> {
    way: &'a OsmRoadWay,
    run: u32,
    nodes: Vec<i64>,
    class: RoadClass,
    access: AccessMask,
    oneway: OnewayDir,
}

/// Directed edge between two OSM nodes. `edge` gets its graph nodes at the end.
struct Link {
    from: i64,
    to: i64,
    edge: RawDirectedEdge,
}

struct Builder<'a> {
    raw: &'a OsmRawData,
    proj: &'a LocalProj,
    dem: &'a DemGrid,
    user_bbox: &'a BBox,
}

/// Builds the graph and the gateways where major roads cross `user_bbox`.
pub fn build_road_graph(
    raw: &OsmRawData,
    proj: &LocalProj,
    dem: &DemGrid,
    user_bbox: &BBox,
    buffered_bbox: &BBox,
) -> Result<(RoadGraph, EdgeGeometry, Vec<GatewayPortal>), IngestError> {
    let builder = Builder {
        raw,
        proj,
        dem,
        user_bbox,
    };
    let streets = streets(raw, buffered_bbox);
    if streets.is_empty() {
        return Err(IngestError::Empty(
            "no valid road or walkway ways found inside selected bounding box".into(),
        ));
    }
    let junctions = builder.junctions(&streets);
    let links = builder.links(&streets, &junctions);
    if links.is_empty() {
        return Err(IngestError::Empty(
            "no directed road edges constructed".into(),
        ));
    }
    builder.assemble(links)
}

fn classify_highway(hw: &str) -> Option<(RoadClass, AccessMask, bool)> {
    // Returns (RoadClass, AccessMask, default_oneway)
    match hw {
        "motorway" | "motorway_link" => {
            Some((RoadClass::Motorway, AccessMask::CAR | AccessMask::BUS, true))
        }
        "trunk" | "trunk_link" => Some((
            RoadClass::Trunk,
            AccessMask::CAR | AccessMask::BUS,
            hw.ends_with("_link"),
        )),
        "primary" | "primary_link" => Some((
            RoadClass::Primary,
            AccessMask::CAR | AccessMask::BUS | AccessMask::TRAM | AccessMask::WALK,
            hw.ends_with("_link"),
        )),
        "secondary" | "secondary_link" => Some((
            RoadClass::Secondary,
            AccessMask::CAR | AccessMask::BUS | AccessMask::TRAM | AccessMask::WALK,
            hw.ends_with("_link"),
        )),
        "tertiary" | "tertiary_link" => Some((
            RoadClass::Tertiary,
            AccessMask::CAR | AccessMask::BUS | AccessMask::WALK,
            hw.ends_with("_link"),
        )),
        "busway" => Some((RoadClass::Secondary, AccessMask::BUS, false)),
        "residential" | "unclassified" | "road" => Some((
            RoadClass::Residential,
            AccessMask::CAR | AccessMask::BUS | AccessMask::WALK,
            false,
        )),
        "living_street" => Some((
            RoadClass::LivingStreet,
            AccessMask::CAR | AccessMask::WALK,
            false,
        )),
        "service" => Some((
            RoadClass::Service,
            AccessMask::CAR | AccessMask::WALK,
            false,
        )),
        "footway" | "pedestrian" | "path" | "cycleway" => {
            Some((RoadClass::Footway, AccessMask::WALK, false))
        }
        "steps" => Some((RoadClass::Steps, AccessMask::WALK, false)),
        "track" => Some((RoadClass::Track, AccessMask::WALK, false)),
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OnewayDir {
    Both,
    Forward,
    Reverse,
}

fn parse_oneway(way: &OsmRoadWay, default_oneway: bool) -> OnewayDir {
    // Explicit `oneway` tag takes precedence over `junction=circular`
    match way.oneway.as_deref() {
        Some("yes") | Some("true") | Some("1") => return OnewayDir::Forward,
        Some("-1") | Some("reverse") => return OnewayDir::Reverse,
        Some("no") | Some("false") | Some("0") => return OnewayDir::Both,
        _ => {}
    }
    if way.junction.as_deref() == Some("roundabout") || way.junction.as_deref() == Some("circular")
    {
        return OnewayDir::Forward;
    }
    if default_oneway {
        OnewayDir::Forward
    } else {
        OnewayDir::Both
    }
}

/// Lanes along and against the direction of the way.
fn lanes(way: &OsmRoadWay, class: RoadClass, access: AccessMask, oneway: OnewayDir) -> (u8, u8) {
    let minimum = u8::from(access.contains(AccessMask::CAR));
    let default = class.default_lanes_per_dir();
    let single = |tagged: Option<u8>| tagged.or(way.lanes).unwrap_or(default).max(minimum);
    match oneway {
        OnewayDir::Forward => (single(way.lanes_forward), 0),
        OnewayDir::Reverse => (0, single(way.lanes_backward)),
        OnewayDir::Both => {
            // Two-way streets without a tag have one lane per direction.
            let total = way.lanes.unwrap_or(2 * default.min(1));
            let total = total.saturating_sub(way.lanes_both_ways.unwrap_or(0));
            let forward = match (way.lanes_forward, way.lanes_backward) {
                (Some(forward), _) => forward,
                (None, Some(backward)) => total.saturating_sub(backward),
                (None, None) => total / 2,
            };
            let backward = way.lanes_backward.unwrap_or(total.saturating_sub(forward));
            (forward.max(minimum), backward.max(minimum))
        }
    }
}

fn way_flags(way: &OsmRoadWay, oneway: OnewayDir) -> EdgeFlags {
    let mut flags = EdgeFlags::empty();
    flags.set(EdgeFlags::BRIDGE, way.is_bridge);
    flags.set(EdgeFlags::TUNNEL, way.is_tunnel);
    flags.set(EdgeFlags::ONEWAY, oneway != OnewayDir::Both);
    flags.set(
        EdgeFlags::ROUNDABOUT,
        way.junction.as_deref() == Some("roundabout"),
    );
    flags.set(EdgeFlags::BUS_LANE, way.has_bus_lane);
    flags.set(EdgeFlags::TRAM_TRACK, way.has_tram_track);
    flags
}

/// Usable parts of all ways, clipped to the area, in the order of their OSM ids.
fn streets<'a>(raw: &'a OsmRawData, buffered_bbox: &BBox) -> Vec<Street<'a>> {
    let inside = |id: i64| {
        raw.nodes
            .get(&id)
            .is_some_and(|&ll| buffered_bbox.contains(ll))
    };
    let mut streets = Vec::with_capacity(raw.road_ways.len());
    for way in &raw.road_ways {
        if way.area_yes || way.is_private {
            continue;
        }
        let Some((class, mut access, default_oneway)) = classify_highway(&way.highway) else {
            continue;
        };
        if way.no_cars {
            access.remove(AccessMask::CAR);
            if !way.bus_allowed {
                access.remove(AccessMask::BUS);
            }
        }
        if way.has_tram_track {
            access.insert(AccessMask::TRAM);
        }
        if access.is_empty() {
            continue;
        }
        let oneway = if access == AccessMask::WALK {
            OnewayDir::Both
        } else {
            parse_oneway(way, default_oneway)
        };
        let runs = split_contiguous_runs(&way.node_ids, inside);
        streets.extend(runs.into_iter().zip(0..).map(|(nodes, run)| Street {
            way,
            run,
            nodes,
            class,
            access,
            oneway,
        }));
    }
    streets.sort_by_key(|s| (s.way.osm_id, s.run));
    streets
}

/// Ranges of a street between junctions. Loops are cut in half, as an edge cannot start and end
/// at the same node.
fn segments(nodes: &[i64], junctions: &BTreeSet<i64>) -> Vec<(usize, usize)> {
    let last = nodes.len() - 1;
    let mut cuts = vec![0];
    cuts.extend((1..last).filter(|&i| junctions.contains(&nodes[i])));
    cuts.push(last);
    let mut segments = Vec::with_capacity(cuts.len());
    for cut in cuts.windows(2) {
        let (a, b) = (cut[0], cut[1]);
        if nodes[a] != nodes[b] {
            segments.push((a, b));
        } else if b >= a + 2 {
            let middle = a + (b - a) / 2;
            segments.extend([(a, middle), (middle, b)]);
        }
    }
    segments.retain(|&(a, b)| nodes[a] != nodes[b]);
    segments
}

impl Builder<'_> {
    fn in_city(&self, node: i64) -> bool {
        self.user_bbox.contains(self.raw.nodes[&node])
    }

    /// Nodes at which streets are split into edges: shared nodes, ends, signals, the middle of
    /// loops and the crossing points of major roads with the city border.
    fn junctions(&self, streets: &[Street]) -> BTreeSet<i64> {
        let mut junctions = self.raw.signal_nodes.clone();
        let mut seen = BTreeSet::new();
        for street in streets {
            let nodes = &street.nodes;
            junctions.extend(nodes.first());
            junctions.extend(nodes.last());
            junctions.extend(nodes.iter().filter(|&&node| !seen.insert(node)));
            if street.class.is_major() {
                for pair in nodes.windows(2) {
                    let (a, b) = (self.in_city(pair[0]), self.in_city(pair[1]));
                    if a != b {
                        junctions.insert(if a { pair[0] } else { pair[1] });
                    }
                }
            }
            if nodes.len() >= 4 && nodes.first() == nodes.last() {
                junctions.insert(nodes[nodes.len() / 2]);
            }
        }
        junctions
    }

    fn links(&self, streets: &[Street], junctions: &BTreeSet<i64>) -> Vec<Link> {
        let mut links = Vec::with_capacity(streets.len() * 2);
        for street in streets {
            for (range, segment) in segments(&street.nodes, junctions).into_iter().zip(0..) {
                self.push_links(&mut links, street, range, segment);
            }
        }
        links
    }

    /// Adds both directions of one segment. Pedestrians, and buses where tagged, may go against
    /// a one-way street.
    fn push_links(
        &self,
        links: &mut Vec<Link>,
        street: &Street,
        range: (usize, usize),
        segment: u32,
    ) {
        let way = street.way;
        let nodes = &street.nodes[range.0..=range.1];
        let xy: Vec<MetersXY> = nodes
            .iter()
            .map(|node| self.proj.to_local(self.raw.nodes[node]))
            .collect();
        let mut elevation: Vec<f32> = xy.iter().map(|&p| self.dem.sample(p)).collect();
        if way.is_bridge || way.is_tunnel {
            interpolate_bridge_or_tunnel_elevs(&xy, &mut elevation);
        }

        let (forward, backward) = lanes(way, street.class, street.access, street.oneway);
        let both = street.oneway == OnewayDir::Both;
        let speed_kmh = way
            .maxspeed_kmh
            .unwrap_or_else(|| street.class.default_speed_kmh());
        let pair_id = both.then_some(links.len() as u64 + 1);
        let mut push = |reversed: bool, lanes: u8, contraflow: Option<AccessMask>| {
            let (mut points_xy, mut points_elev_m) = (xy.clone(), elevation.clone());
            let mut ends = (nodes[0], nodes[nodes.len() - 1]);
            if reversed {
                points_xy.reverse();
                points_elev_m.reverse();
                ends = (ends.1, ends.0);
            }
            let tagged_width = way.width_m.map(|w| if both { 0.5 * w } else { w }.max(1.5));
            let mut edge = RawDirectedEdge {
                source: NodeId::new(0),
                target: NodeId::new(0),
                points_xy,
                points_elev_m,
                lanes,
                max_speed_mps: speed_kmh / 3.6,
                road_class: street.class,
                access: street.access,
                osm_layer: way.layer,
                flags: way_flags(way, street.oneway),
                width_m: tagged_width.unwrap_or_else(|| street.class.default_width_m(lanes)),
                name: way.name.clone(),
                pair_id,
                sort_key: (
                    way.osm_id,
                    (street.run << 12) | (segment & 0x0FFF),
                    u8::from(reversed) + 2 * u8::from(contraflow.is_some()),
                ),
            };
            if let Some(access) = contraflow {
                edge.access = access;
                edge.width_m = 2.0;
                if !access.contains(AccessMask::BUS) {
                    edge.road_class = RoadClass::Footway;
                    edge.max_speed_mps = 5.0 / 3.6;
                }
            }
            links.push(Link {
                from: ends.0,
                to: ends.1,
                edge,
            });
        };
        if both {
            push(false, forward, None);
            push(true, backward, None);
            return;
        }
        let reversed = street.oneway == OnewayDir::Reverse;
        push(reversed, forward.max(backward), None);
        let mut against = street.access & AccessMask::WALK;
        against.set(AccessMask::BUS, way.oneway_bus_no);
        if !against.is_empty() {
            push(!reversed, u8::from(way.oneway_bus_no), Some(against));
        }
    }

    /// Numbers the nodes in the order of their OSM ids and drops what is cut off.
    fn assemble(
        &self,
        mut links: Vec<Link>,
    ) -> Result<(RoadGraph, EdgeGeometry, Vec<GatewayPortal>), IngestError> {
        self.close_car_traps(&mut links);
        let kept = connected_nodes(&links);
        links.retain(|l| kept.contains(&l.from));

        let ids: BTreeMap<i64, NodeId> = kept
            .iter()
            .zip(0..)
            .map(|(&osm, i)| (osm, NodeId::new(i)))
            .collect();
        let node_xy: Vec<MetersXY> = kept
            .iter()
            .map(|node| self.proj.to_local(self.raw.nodes[node]))
            .collect();
        let elevation = node_xy.iter().map(|&p| self.dem.sample(p)).collect();
        let mut flags: Vec<NodeFlags> = kept
            .iter()
            .map(|node| {
                let mut flags = NodeFlags::empty();
                flags.set(NodeFlags::SIGNALIZED, self.raw.signal_nodes.contains(node));
                flags
            })
            .collect();
        let gateways = self.gateways(&links, &ids, &node_xy);
        for gateway in &gateways {
            flags[gateway.node.as_usize()].insert(NodeFlags::GATEWAY);
        }

        let mut edges: Vec<RawDirectedEdge> = links
            .into_iter()
            .map(|link| RawDirectedEdge {
                source: ids[&link.from],
                target: ids[&link.to],
                ..link.edge
            })
            .collect();
        // The order of the finished graph, so that the index is the edge id.
        edges.sort_by(RawDirectedEdge::graph_order);
        let way_of_edge: Vec<i64> = edges.iter().map(|e| e.sort_key.0).collect();
        let (mut graph, geometry) = build_csr_graph(node_xy, elevation, flags, edges)?;
        graph.turn_restrictions = self.turn_restrictions(&graph, &way_of_edge, &ids);
        graph.validate_invariants(&geometry)?;
        Ok((graph, geometry, gateways))
    }

    /// Closes streets to cars that cannot be left or reached again. Roads that leave the city are
    /// exempt, as they continue outside.
    fn close_car_traps(&self, links: &mut Vec<Link>) {
        let nodes: BTreeSet<i64> = links.iter().flat_map(|l| [l.from, l.to]).collect();
        let index: HashMap<i64, usize> = nodes.iter().zip(0..).map(|(&n, i)| (n, i)).collect();
        let mut next = vec![Vec::new(); nodes.len()];
        for link in links
            .iter()
            .filter(|l| l.edge.access.contains(AccessMask::CAR))
        {
            next[index[&link.from]].push(index[&link.to]);
        }
        let (component, sizes) = compute_car_sccs(nodes.len(), &next);
        let largest = sizes.iter().copied().max().unwrap_or(0);
        if largest < 20 {
            return;
        }
        let minimum = (largest / 20).clamp(10, 40);
        let trapped =
            |node: i64| self.in_city(node) && sizes[component[index[&node]] as usize] < minimum;
        for link in links.iter_mut() {
            let city_street = self.in_city(link.from) && self.in_city(link.to);
            if city_street && (trapped(link.from) || trapped(link.to)) {
                link.edge.access.remove(AccessMask::CAR);
            }
        }
        links.retain(|l| !l.edge.access.is_empty());
    }

    /// Where major roads cross the border of the city, with the directions they allow.
    fn gateways(
        &self,
        links: &[Link],
        ids: &BTreeMap<i64, NodeId>,
        node_xy: &[MetersXY],
    ) -> Vec<GatewayPortal> {
        let mut found: BTreeMap<NodeId, (RoadClass, bool, bool)> = BTreeMap::new();
        for link in links {
            let class = link.edge.road_class;
            let (from_in, to_in) = (self.in_city(link.from), self.in_city(link.to));
            if from_in == to_in || !class.is_major() || !link.edge.access.contains(AccessMask::CAR)
            {
                continue;
            }
            let node = ids[if from_in { &link.from } else { &link.to }];
            let gateway = found.entry(node).or_insert((class, false, false));
            gateway.0 = gateway.0.min(class);
            gateway.1 |= to_in;
            gateway.2 |= from_in;
        }
        found
            .into_iter()
            .zip(0..)
            .map(|((node, (road_class, is_inbound, is_outbound)), id)| {
                let weight = match road_class {
                    RoadClass::Motorway => 4.0,
                    RoadClass::Trunk => 3.0,
                    RoadClass::Primary => 2.0,
                    RoadClass::Secondary => 1.2,
                    _ => 0.8,
                };
                GatewayPortal {
                    id: GatewayId::new(id),
                    node,
                    xy: node_xy[node.as_usize()],
                    road_class,
                    inflow_weight: if is_inbound { weight } else { 0.0 },
                    is_inbound,
                    is_outbound,
                }
            })
            .collect()
    }

    /// Translates the OSM relations into forbidden pairs of edges.
    fn turn_restrictions(
        &self,
        graph: &RoadGraph,
        way_of_edge: &[i64],
        ids: &BTreeMap<i64, NodeId>,
    ) -> Vec<TurnRestriction> {
        let is_car = |e: usize| graph.edge_access[e].contains(AccessMask::CAR);
        let mut arrivals: HashMap<(NodeId, i64), Vec<usize>> = HashMap::new();
        for e in (0..graph.num_edges()).filter(|&e| is_car(e)) {
            let key = (graph.edge_targets[e], way_of_edge[e]);
            arrivals.entry(key).or_default().push(e);
        }
        let mut forbidden = BTreeSet::new();
        for rule in &self.raw.turn_restrictions {
            let Some(&via) = ids.get(&rule.via_node) else {
                continue;
            };
            let exits: Vec<usize> = graph
                .outgoing_edge_range(via)
                .filter(|&e| is_car(e))
                .collect();
            let targets: Vec<usize> = exits
                .iter()
                .copied()
                .filter(|&e| way_of_edge[e] == rule.to_way)
                .collect();
            for &from in arrivals.get(&(via, rule.from_way)).into_iter().flatten() {
                let turns_back = |e: usize| graph.edge_targets[e] == graph.edge_sources[from];
                let banned: Vec<usize> = if rule.only {
                    let mut banned = exits.clone();
                    banned.retain(|e| !targets.contains(e));
                    banned
                } else if rule.from_way == rule.to_way {
                    exits.iter().copied().filter(|&e| turns_back(e)).collect()
                } else if targets.len() == 1 {
                    targets.clone()
                } else {
                    // The way continues on both sides, so the relation does not say which.
                    continue;
                };
                // A contradictory rule must not turn the street into a dead end.
                let is_banned =
                    |e: &usize| banned.contains(e) || forbidden.contains(&turn(from, *e));
                if exits.iter().any(|e| !is_banned(e) && !turns_back(*e)) {
                    forbidden.extend(banned.iter().map(|&to| turn(from, to)));
                }
            }
        }
        forbidden.into_iter().collect()
    }
}

fn turn(from: usize, to: usize) -> TurnRestriction {
    TurnRestriction {
        from_edge: EdgeId::new(from as u32),
        to_edge: EdgeId::new(to as u32),
    }
}

/// Nodes without the islands that are too small to matter, e.g. driveways cut off at the border.
fn connected_nodes(links: &[Link]) -> BTreeSet<i64> {
    let mut neighbours: BTreeMap<i64, Vec<i64>> = BTreeMap::new();
    for link in links {
        neighbours.entry(link.from).or_default().push(link.to);
        neighbours.entry(link.to).or_default().push(link.from);
    }
    let mut seen = BTreeSet::new();
    let mut islands: Vec<Vec<i64>> = Vec::new();
    for &start in neighbours.keys() {
        if !seen.insert(start) {
            continue;
        }
        let mut island = Vec::new();
        let mut queue = VecDeque::from([start]);
        while let Some(node) = queue.pop_front() {
            island.push(node);
            queue.extend(neighbours[&node].iter().filter(|&&n| seen.insert(n)));
        }
        islands.push(island);
    }
    let largest = islands.iter().map(Vec::len).max().unwrap_or(0);
    let minimum = (largest / 20).clamp(15, 60).min(largest);
    islands.retain(|island| island.len() >= minimum);
    islands.into_iter().flatten().collect()
}

/// Linearly interpolates interior vertex elevations by cumulative arc length between
/// endpoints so bridges over rivers and tunnels under hills do not inherit terrain dips/peaks.
fn interpolate_bridge_or_tunnel_elevs(pts: &[MetersXY], elevs: &mut [f32]) {
    if pts.len() <= 2 || elevs.len() != pts.len() {
        return;
    }
    let z0 = elevs[0];
    let z1 = elevs[elevs.len() - 1];
    let mut cum = Vec::with_capacity(pts.len());
    cum.push(0.0f32);
    let mut total = 0.0f32;
    for w in pts.windows(2) {
        total += w[0].distance_to(w[1]);
        cum.push(total);
    }
    if total < 1e-3 {
        for z in elevs.iter_mut() {
            *z = 0.5 * (z0 + z1);
        }
        return;
    }
    for i in 1..(pts.len() - 1) {
        let t = cum[i] / total;
        elevs[i] = z0 + t * (z1 - z0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::osm_raw::OsmTurnRestriction;

    /// Streets on a flat or given terrain, with nodes in metres around the city centre.
    struct Town {
        raw: OsmRawData,
        proj: LocalProj,
        bbox: BBox,
        dem: DemGrid,
    }

    impl Town {
        fn new(nodes: &[(i64, f32, f32)]) -> Self {
            let bbox = BBox::new(14.40, 50.07, 14.42, 50.09).unwrap();
            let proj = LocalProj::from_origin(bbox.center());
            let mut raw = OsmRawData::default();
            for &(id, x, y) in nodes {
                raw.nodes.insert(id, proj.to_lon_lat(MetersXY::new(x, y)));
            }
            Self {
                raw,
                proj,
                bbox,
                dem: DemGrid::flat(-3000.0, -3000.0, 6000.0, 6000.0, 200.0),
            }
        }

        fn street(&mut self, osm_id: i64, highway: &str, nodes: &[i64]) -> &mut OsmRoadWay {
            self.raw.road_ways.push(OsmRoadWay {
                osm_id,
                node_ids: nodes.to_vec(),
                highway: highway.into(),
                name: Some(osm_id.to_string()),
                ..Default::default()
            });
            self.raw.road_ways.last_mut().unwrap()
        }

        fn build(&self) -> (RoadGraph, EdgeGeometry, Vec<GatewayPortal>) {
            let buffered = self.bbox.expand_meters(600.0);
            build_road_graph(&self.raw, &self.proj, &self.dem, &self.bbox, &buffered).unwrap()
        }
    }

    fn edges_of(graph: &RoadGraph, geometry: &EdgeGeometry, name: &str) -> Vec<usize> {
        (0..graph.num_edges())
            .filter(|&e| geometry.edge_name(EdgeId::new(e as u32)) == Some(name))
            .collect()
    }

    /// Way 1 runs from west to east through node 2, way 2 leads north from there.
    fn crossing() -> Town {
        let mut town = Town::new(&[
            (1, -200.0, 0.0),
            (2, 0.0, 0.0),
            (3, 200.0, 0.0),
            (4, 0.0, 200.0),
        ]);
        town.street(1, "secondary", &[1, 2]);
        town.street(2, "secondary", &[2, 4]);
        town.street(3, "secondary", &[2, 3]);
        town
    }

    fn turns(town: &Town) -> Vec<(String, String)> {
        let (graph, geometry, _) = town.build();
        let name = |e: EdgeId| geometry.edge_name(e).unwrap().to_string();
        graph
            .turn_restrictions
            .iter()
            .map(|t| (name(t.from_edge), name(t.to_edge)))
            .collect()
    }

    fn rule(from_way: i64, to_way: i64, only: bool) -> OsmTurnRestriction {
        OsmTurnRestriction {
            from_way,
            via_node: 2,
            to_way,
            only,
        }
    }

    #[test]
    fn bends_are_merged_and_major_roads_get_gateways() {
        let mut town = Town::new(&[
            (1, -1050.0, 0.0), // outside the city, inside the buffer
            (2, -350.0, 0.0),
            (3, 0.0, 100.0),
            (4, 350.0, 0.0),
            (5, 350.0, 500.0),
        ]);
        town.street(100, "primary", &[1, 2, 3, 4]).lanes = Some(4);
        town.street(101, "secondary", &[4, 5]).lanes = Some(2);
        let (graph, _, gateways) = town.build();
        assert_eq!((graph.num_nodes(), graph.num_edges()), (4, 6));
        assert_eq!(gateways.len(), 1);
        assert!(gateways[0].is_inbound && gateways[0].is_outbound);
    }

    #[test]
    fn bridges_are_level_between_their_ends() {
        let mut town = Town::new(&[(1, -200.0, 0.0), (2, 0.0, 0.0), (3, 200.0, 0.0)]);
        let column = |c: u32| {
            if (c as f32 * 25.0 - 250.0).abs() < 120.0 {
                160.0
            } else {
                200.0
            }
        };
        let valley = (0..5).flat_map(|_| (0..21).map(column)).collect();
        town.dem = DemGrid::new(-250.0, -50.0, 25.0, 21, 5, valley).unwrap();
        town.street(10, "primary", &[1, 2, 3]).is_bridge = true;
        let (graph, _, _) = town.build();
        assert_eq!(graph.num_edges(), 2);
        assert!(graph.edge_max_grade_pct.iter().all(|&grade| grade < 0.5));
    }

    #[test]
    fn one_way_loops_are_kept_and_open_to_pedestrians_both_ways() {
        let mut town = Town::new(&[
            (1, -200.0, 0.0),
            (3, 200.0, 0.0),
            (4, 250.0, 40.0),
            (5, 250.0, -40.0),
        ]);
        town.street(10, "primary", &[1, 3]);
        town.street(11, "residential", &[3, 4, 5, 3]).oneway = Some("yes".into());
        let (graph, geometry, _) = town.build();
        let edges = edges_of(&graph, &geometry, "11");
        let with = |access: fn(AccessMask) -> bool| {
            edges
                .iter()
                .filter(|&&e| access(graph.edge_access[e]))
                .count()
        };
        assert_eq!(with(|a| a.contains(AccessMask::CAR)), 2);
        assert_eq!(with(|a| a == AccessMask::WALK), 2);
    }

    #[test]
    fn lanes_follow_the_tags_and_default_to_one_per_direction() {
        let lanes_of = |edit: fn(&mut OsmRoadWay)| {
            let mut way = OsmRoadWay::default();
            edit(&mut way);
            lanes(
                &way,
                RoadClass::Primary,
                AccessMask::CAR,
                parse_oneway(&way, false),
            )
        };
        assert_eq!(lanes_of(|_| ()), (1, 1));
        assert_eq!(lanes_of(|w| w.lanes = Some(4)), (2, 2));
        assert_eq!(lanes_of(|w| w.lanes = Some(1)), (1, 1));
        assert_eq!(
            lanes_of(|w| (w.lanes, w.lanes_backward) = (Some(3), Some(1))),
            (2, 1)
        );
        assert_eq!(
            lanes_of(|w| (w.lanes, w.lanes_both_ways) = (Some(3), Some(1))),
            (1, 1)
        );
        assert_eq!(
            lanes_of(|w| (w.lanes, w.oneway) = (Some(3), Some("yes".into()))),
            (3, 0)
        );
    }

    #[test]
    fn turn_restrictions_apply_to_the_right_edges() {
        let pair = |a: &str, b: &str| (a.to_string(), b.to_string());
        let mut town = crossing();
        town.raw.turn_restrictions = vec![rule(1, 2, false)];
        assert_eq!(turns(&town), [pair("1", "2")]);

        town.raw.turn_restrictions = vec![rule(1, 3, true)];
        let mut only = turns(&town);
        only.sort();
        assert_eq!(only, [pair("1", "1"), pair("1", "2")]);
    }

    #[test]
    fn contradictory_turn_restrictions_leave_a_way_out() {
        let mut town = crossing();
        town.raw.turn_restrictions = vec![rule(1, 2, false), rule(1, 3, false)];
        assert_eq!(turns(&town).len(), 1);
    }

    #[test]
    fn a_street_that_continues_on_both_sides_makes_a_rule_ambiguous() {
        let mut town = crossing();
        town.raw.road_ways.retain(|way| way.osm_id != 3);
        town.raw.road_ways[1].node_ids = vec![3, 2, 4];
        town.raw.turn_restrictions = vec![rule(1, 2, false)];
        assert!(turns(&town).is_empty());
    }
}
