use crate::error::IngestError;
use crate::osm_raw::{OsmRawData, OsmRoadWay};
use core_types::{
    build_csr_graph, AccessMask, BBox, DemGrid, EdgeFlags, EdgeGeometry, GatewayId, GatewayPortal,
    LocalProj, MetersXY, NodeFlags, NodeId, RawDirectedEdge, RoadClass, RoadGraph,
};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

fn classify_highway(hw: &str) -> Option<(RoadClass, AccessMask, bool)> {
    // Returns (RoadClass, AccessMask, default_oneway)
    match hw {
        "motorway" | "motorway_link" => Some((RoadClass::Motorway, AccessMask::CAR | AccessMask::BUS, true)),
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
        "service" => Some((RoadClass::Service, AccessMask::CAR | AccessMask::WALK, false)),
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
    if way.junction.as_deref() == Some("roundabout")
        || way.junction.as_deref() == Some("circular")
    {
        return OnewayDir::Forward;
    }
    match way.oneway.as_deref() {
        Some("yes") | Some("true") | Some("1") => OnewayDir::Forward,
        Some("-1") | Some("reverse") => OnewayDir::Reverse,
        Some("no") | Some("false") | Some("0") => OnewayDir::Both,
        _ => {
            if default_oneway {
                OnewayDir::Forward
            } else {
                OnewayDir::Both
            }
        }
    }
}

/// Builds a validated, layer-aware, degree-2 contracted Hot/Cold CSR `RoadGraph`,
/// `EdgeGeometry`, and boundary `GatewayPortal` list from `OsmRawData`.
pub fn build_road_graph(
    raw: &OsmRawData,
    proj: &LocalProj,
    dem: &DemGrid,
    user_bbox: &BBox,
) -> Result<(RoadGraph, EdgeGeometry, Vec<GatewayPortal>), IngestError> {
    // Filter to recognized road/walkway ways with >= 2 valid coordinate nodes
    struct ParsedWay<'a> {
        way: &'a OsmRoadWay,
        nodes: Vec<i64>,
        road_class: RoadClass,
        access: AccessMask,
        oneway: OnewayDir,
    }

    let mut parsed_ways: Vec<ParsedWay<'_>> = Vec::with_capacity(raw.road_ways.len());
    for way in &raw.road_ways {
        let Some((road_class, mut access, default_oneway)) = classify_highway(&way.highway) else {
            continue;
        };
        if way.has_tram_track {
            access.insert(AccessMask::TRAM);
        }
        let valid_nodes: Vec<i64> = way
            .node_ids
            .iter()
            .copied()
            .filter(|id| raw.nodes.contains_key(id))
            .collect();
        if valid_nodes.len() < 2 {
            continue;
        }
        let oneway = if access == AccessMask::WALK {
            OnewayDir::Both
        } else {
            parse_oneway(way, default_oneway)
        };
        parsed_ways.push(ParsedWay {
            way,
            nodes: valid_nodes,
            road_class,
            access,
            oneway,
        });
    }

    if parsed_ways.is_empty() {
        return Err(IngestError::Empty(
            "no valid road or walkway ways found inside selected bounding box".into(),
        ));
    }

    // Step 1: Identify true intersection / split nodes using osm_node_id occurrence counts.
    // Note: In OSM, ways sharing an osm_node_id physically meet at that node (even across layer transitions
    // at bridge abutments). Ways crossing without a shared osm_node_id never connect!
    let mut node_ref_count: BTreeMap<i64, u32> = BTreeMap::new();
    let mut split_nodes: BTreeSet<i64> = BTreeSet::new();
    for pw in &parsed_ways {
        if let Some(&first) = pw.nodes.first() {
            split_nodes.insert(first);
        }
        if let Some(&last) = pw.nodes.last() {
            split_nodes.insert(last);
        }
        for &nid in &pw.nodes {
            *node_ref_count.entry(nid).or_insert(0) += 1;
        }
        // Preserve boundary-crossing nodes on major roads so GatewayPortals sit right at user_bbox edge
        if pw.road_class.is_major() {
            for w in pw.nodes.windows(2) {
                let a_in = user_bbox.contains(raw.nodes[&w[0]]);
                let b_in = user_bbox.contains(raw.nodes[&w[1]]);
                if a_in != b_in {
                    split_nodes.insert(if a_in { w[0] } else { w[1] });
                }
            }
        }
    }

    let is_split_node = |nid: i64| -> bool {
        split_nodes.contains(&nid)
            || raw.signal_nodes.contains(&nid)
            || node_ref_count.get(&nid).copied().unwrap_or(0) >= 2
    };

    // Step 2: Split ways at split nodes into chains (contracting interior degree-2 shape points)
    struct ProtoEdge {
        src_osm: i64,
        dst_osm: i64,
        pts_xy: Vec<MetersXY>,
        pts_elev: Vec<f32>,
        lanes: u8,
        speed_mps: f32,
        road_class: RoadClass,
        access: AccessMask,
        osm_layer: i8,
        flags: EdgeFlags,
        width_m: f32,
        name: Option<String>,
        pair_id: Option<u64>,
    }

    let mut proto_edges: Vec<ProtoEdge> = Vec::with_capacity(parsed_ways.len() * 2);
    let mut next_pair_id = 1u64;

    for pw in &parsed_ways {
        let total_lanes = pw
            .way
            .lanes
            .unwrap_or_else(|| {
                let per_dir = pw.road_class.default_lanes_per_dir();
                match pw.oneway {
                    OnewayDir::Both => per_dir.saturating_mul(2),
                    _ => per_dir,
                }
            });
        let lanes_per_dir = match pw.oneway {
            OnewayDir::Both => (total_lanes / 2).max(pw.road_class.default_lanes_per_dir().min(1)),
            _ => total_lanes.max(if pw.access.contains(AccessMask::CAR) { 1 } else { 0 }),
        };
        let speed_mps = pw
            .way
            .maxspeed_kmh
            .unwrap_or_else(|| pw.road_class.default_speed_kmh())
            / 3.6;
        let width_m = match pw.way.width_m {
            Some(w) if pw.oneway == OnewayDir::Both => (w * 0.5).max(1.5),
            Some(w) => w.max(1.5),
            None => pw.road_class.default_width_m(lanes_per_dir),
        };

        let mut base_flags = EdgeFlags::empty();
        if pw.way.is_bridge {
            base_flags.insert(EdgeFlags::BRIDGE);
        }
        if pw.way.is_tunnel {
            base_flags.insert(EdgeFlags::TUNNEL);
        }
        if pw.oneway != OnewayDir::Both {
            base_flags.insert(EdgeFlags::ONEWAY);
        }
        if pw.way.junction.as_deref() == Some("roundabout") {
            base_flags.insert(EdgeFlags::ROUNDABOUT);
        }
        if pw.way.has_bus_lane {
            base_flags.insert(EdgeFlags::BUS_LANE);
        }
        if pw.way.has_tram_track {
            base_flags.insert(EdgeFlags::TRAM_TRACK);
        }

        let mut seg_start = 0usize;
        for i in 1..pw.nodes.len() {
            let is_last = i == pw.nodes.len() - 1;
            if !is_last && !is_split_node(pw.nodes[i]) {
                continue;
            }
            let src_osm = pw.nodes[seg_start];
            let dst_osm = pw.nodes[i];
            if src_osm != dst_osm {
                let mut pts_xy = Vec::with_capacity(i - seg_start + 1);
                let mut pts_elev = Vec::with_capacity(i - seg_start + 1);
                for &nid in &pw.nodes[seg_start..=i] {
                    let ll = raw.nodes[&nid];
                    let xy = proj.to_local(ll);
                    let z = dem.sample(xy);
                    pts_xy.push(xy);
                    pts_elev.push(z);
                }

                match pw.oneway {
                    OnewayDir::Forward => {
                        proto_edges.push(ProtoEdge {
                            src_osm,
                            dst_osm,
                            pts_xy,
                            pts_elev,
                            lanes: lanes_per_dir,
                            speed_mps,
                            road_class: pw.road_class,
                            access: pw.access,
                            osm_layer: pw.way.layer,
                            flags: base_flags,
                            width_m,
                            name: pw.way.name.clone(),
                            pair_id: None,
                        });
                    }
                    OnewayDir::Reverse => {
                        pts_xy.reverse();
                        pts_elev.reverse();
                        proto_edges.push(ProtoEdge {
                            src_osm: dst_osm,
                            dst_osm: src_osm,
                            pts_xy,
                            pts_elev,
                            lanes: lanes_per_dir,
                            speed_mps,
                            road_class: pw.road_class,
                            access: pw.access,
                            osm_layer: pw.way.layer,
                            flags: base_flags,
                            width_m,
                            name: pw.way.name.clone(),
                            pair_id: None,
                        });
                    }
                    OnewayDir::Both => {
                        let pid = next_pair_id;
                        next_pair_id += 1;
                        let mut rev_xy = pts_xy.clone();
                        rev_xy.reverse();
                        let mut rev_elev = pts_elev.clone();
                        rev_elev.reverse();

                        proto_edges.push(ProtoEdge {
                            src_osm,
                            dst_osm,
                            pts_xy,
                            pts_elev,
                            lanes: lanes_per_dir,
                            speed_mps,
                            road_class: pw.road_class,
                            access: pw.access,
                            osm_layer: pw.way.layer,
                            flags: base_flags,
                            width_m,
                            name: pw.way.name.clone(),
                            pair_id: Some(pid),
                        });
                        proto_edges.push(ProtoEdge {
                            src_osm: dst_osm,
                            dst_osm: src_osm,
                            pts_xy: rev_xy,
                            pts_elev: rev_elev,
                            lanes: lanes_per_dir,
                            speed_mps,
                            road_class: pw.road_class,
                            access: pw.access,
                            osm_layer: pw.way.layer,
                            flags: base_flags,
                            width_m,
                            name: pw.way.name.clone(),
                            pair_id: Some(pid),
                        });
                    }
                }
            }
            seg_start = i;
        }
    }

    if proto_edges.is_empty() {
        return Err(IngestError::Empty("no directed road edges constructed".into()));
    }

    // Step 3: Assign temporary contiguous node IDs and prune tiny disconnected fragments
    let mut osm_to_tmp: BTreeMap<i64, usize> = BTreeMap::new();
    let mut tmp_to_osm: Vec<i64> = Vec::new();
    for pe in &proto_edges {
        for &nid in &[pe.src_osm, pe.dst_osm] {
            if !osm_to_tmp.contains_key(&nid) {
                let idx = tmp_to_osm.len();
                osm_to_tmp.insert(nid, idx);
                tmp_to_osm.push(nid);
            }
        }
    }

    let tmp_n = tmp_to_osm.len();
    let mut undir_adj: Vec<Vec<usize>> = vec![Vec::new(); tmp_n];
    for pe in &proto_edges {
        let u = osm_to_tmp[&pe.src_osm];
        let v = osm_to_tmp[&pe.dst_osm];
        undir_adj[u].push(v);
        undir_adj[v].push(u);
    }

    let mut comp_id = vec![u32::MAX; tmp_n];
    let mut comp_sizes: Vec<usize> = Vec::new();
    let mut queue = VecDeque::new();
    for start in 0..tmp_n {
        if comp_id[start] != u32::MAX {
            continue;
        }
        let cid = comp_sizes.len() as u32;
        comp_id[start] = cid;
        queue.push_back(start);
        let mut size = 0usize;
        while let Some(u) = queue.pop_front() {
            size += 1;
            for &v in &undir_adj[u] {
                if comp_id[v] == u32::MAX {
                    comp_id[v] = cid;
                    queue.push_back(v);
                }
            }
        }
        comp_sizes.push(size);
    }

    let max_comp = comp_sizes.iter().copied().max().unwrap_or(0);
    // Keep the main network and any substantial peninsula/island (>= 5% of main or >= 60 nodes)
    let min_keep_size = (max_comp / 20).clamp(15, 60).min(max_comp);
    let keep_node: Vec<bool> = (0..tmp_n)
        .map(|i| comp_sizes[comp_id[i] as usize] >= min_keep_size)
        .collect();

    // Compact surviving nodes into final deterministic NodeIds
    let mut tmp_to_final: Vec<Option<NodeId>> = vec![None; tmp_n];
    let mut node_xy: Vec<MetersXY> = Vec::new();
    let mut node_elev_m: Vec<f32> = Vec::new();
    let mut node_flags: Vec<NodeFlags> = Vec::new();
    let mut final_to_osm: Vec<i64> = Vec::new();

    for (tmp_idx, &keep) in keep_node.iter().enumerate() {
        if !keep {
            continue;
        }
        let osm_id = tmp_to_osm[tmp_idx];
        let ll = raw.nodes[&osm_id];
        let xy = proj.to_local(ll);
        let elev = dem.sample(xy);
        let mut flags = NodeFlags::empty();
        if raw.signal_nodes.contains(&osm_id) {
            flags.insert(NodeFlags::SIGNALIZED);
        }
        let final_id = NodeId::new(node_xy.len() as u32);
        tmp_to_final[tmp_idx] = Some(final_id);
        node_xy.push(xy);
        node_elev_m.push(elev);
        node_flags.push(flags);
        final_to_osm.push(osm_id);
    }

    // Step 4: Detect boundary GatewayPortals where major roads cross or approach user_bbox edge
    let mut gateway_candidates: BTreeMap<NodeId, RoadClass> = BTreeMap::new();
    let mut raw_edges: Vec<RawDirectedEdge> = Vec::with_capacity(proto_edges.len());

    for pe in proto_edges {
        let Some(u) = tmp_to_final[osm_to_tmp[&pe.src_osm]] else {
            continue;
        };
        let Some(v) = tmp_to_final[osm_to_tmp[&pe.dst_osm]] else {
            continue;
        };

        if pe.road_class.is_major() {
            let u_in = user_bbox.contains(raw.nodes[&final_to_osm[u.as_usize()]]);
            let v_in = user_bbox.contains(raw.nodes[&final_to_osm[v.as_usize()]]);
            if u_in != v_in {
                let gw_node = if u_in { u } else { v };
                gateway_candidates
                    .entry(gw_node)
                    .and_modify(|rc| {
                        if pe.road_class < *rc {
                            *rc = pe.road_class;
                        }
                    })
                    .or_insert(pe.road_class);
            }
        }

        raw_edges.push(RawDirectedEdge {
            source: u,
            target: v,
            points_xy: pe.pts_xy,
            points_elev_m: pe.pts_elev,
            lanes: pe.lanes,
            max_speed_mps: pe.speed_mps,
            road_class: pe.road_class,
            access: pe.access,
            osm_layer: pe.osm_layer,
            flags: pe.flags,
            width_m: pe.width_m,
            name: pe.name,
            pair_id: pe.pair_id,
        });
    }

    let mut gateways = Vec::with_capacity(gateway_candidates.len());
    for (node, road_class) in gateway_candidates {
        node_flags[node.as_usize()].insert(NodeFlags::GATEWAY);
        let inflow_weight = match road_class {
            RoadClass::Motorway => 4.0,
            RoadClass::Trunk => 3.0,
            RoadClass::Primary => 2.0,
            RoadClass::Secondary => 1.2,
            _ => 0.8,
        };
        gateways.push(GatewayPortal {
            id: GatewayId::new(gateways.len() as u32),
            node,
            xy: node_xy[node.as_usize()],
            road_class,
            inflow_weight,
        });
    }

    let (graph, geometry) = build_csr_graph(node_xy, node_elev_m, node_flags, raw_edges)?;
    Ok((graph, geometry, gateways))
}
