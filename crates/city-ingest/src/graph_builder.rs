use crate::error::IngestError;
use crate::osm_raw::{split_contiguous_runs, OsmRawData, OsmRoadWay};
use core_types::{
    build_csr_graph, AccessMask, BBox, DemGrid, EdgeFlags, EdgeGeometry, GatewayId, GatewayPortal,
    LocalProj, MetersXY, NodeFlags, NodeId, RawDirectedEdge, RoadClass, RoadGraph,
};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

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
    // Explicit `oneway` tag takes precedence over `junction=circular`
    match way.oneway.as_deref() {
        Some("yes") | Some("true") | Some("1") => return OnewayDir::Forward,
        Some("-1") | Some("reverse") => return OnewayDir::Reverse,
        Some("no") | Some("false") | Some("0") => return OnewayDir::Both,
        _ => {}
    }
    if way.junction.as_deref() == Some("roundabout")
        || way.junction.as_deref() == Some("circular")
    {
        return OnewayDir::Forward;
    }
    if default_oneway {
        OnewayDir::Forward
    } else {
        OnewayDir::Both
    }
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

/// Computes Strongly Connected Components (iterative Tarjan's algorithm) on directed CAR edges.
/// Returns `(component_id_per_node, component_sizes)`.
fn compute_car_sccs(num_nodes: usize, adj: &[Vec<usize>]) -> (Vec<u32>, Vec<usize>) {
    let mut index_counter = 0u32;
    let mut indices = vec![u32::MAX; num_nodes];
    let mut lowlink = vec![0u32; num_nodes];
    let mut on_stack = vec![false; num_nodes];
    let mut tarjan_stack: Vec<usize> = Vec::new();
    let mut comp_id = vec![u32::MAX; num_nodes];
    let mut comp_sizes: Vec<usize> = Vec::new();

    // Iterative DFS stack: (node, next_neighbor_idx)
    let mut call_stack: Vec<(usize, usize)> = Vec::new();

    for start in 0..num_nodes {
        if indices[start] != u32::MAX {
            continue;
        }
        indices[start] = index_counter;
        lowlink[start] = index_counter;
        index_counter += 1;
        tarjan_stack.push(start);
        on_stack[start] = true;
        call_stack.push((start, 0));

        while let Some((u, next_i)) = call_stack.last_mut() {
            let u = *u;
            if *next_i < adj[u].len() {
                let v = adj[u][*next_i];
                *next_i += 1;
                if indices[v] == u32::MAX {
                    indices[v] = index_counter;
                    lowlink[v] = index_counter;
                    index_counter += 1;
                    tarjan_stack.push(v);
                    on_stack[v] = true;
                    call_stack.push((v, 0));
                } else if on_stack[v] {
                    lowlink[u] = lowlink[u].min(indices[v]);
                }
            } else {
                call_stack.pop();
                if let Some(&(parent, _)) = call_stack.last() {
                    lowlink[parent] = lowlink[parent].min(lowlink[u]);
                }
                if lowlink[u] == indices[u] {
                    let cid = comp_sizes.len() as u32;
                    let mut size = 0usize;
                    while let Some(w) = tarjan_stack.pop() {
                        on_stack[w] = false;
                        comp_id[w] = cid;
                        size += 1;
                        if w == u {
                            break;
                        }
                    }
                    comp_sizes.push(size);
                }
            }
        }
    }

    (comp_id, comp_sizes)
}

/// Builds a validated, canonical, deterministic Hot/Cold CSR `RoadGraph`, `EdgeGeometry`,
/// and directional boundary `GatewayPortal` list from `OsmRawData`.
pub fn build_road_graph(
    raw: &OsmRawData,
    proj: &LocalProj,
    dem: &DemGrid,
    user_bbox: &BBox,
    buffered_bbox: &BBox,
) -> Result<(RoadGraph, EdgeGeometry, Vec<GatewayPortal>), IngestError> {
    struct ParsedWay<'a> {
        way: &'a OsmRoadWay,
        run_ord: u32,
        nodes: Vec<i64>,
        road_class: RoadClass,
        access: AccessMask,
        oneway: OnewayDir,
    }

    let mut parsed_ways: Vec<ParsedWay<'_>> = Vec::with_capacity(raw.road_ways.len());
    for way in &raw.road_ways {
        if way.area_yes {
            continue;
        }
        if matches!(way.access.as_deref(), Some("no") | Some("private")) {
            continue;
        }
        let Some((road_class, mut access, default_oneway)) = classify_highway(&way.highway) else {
            continue;
        };
        if matches!(way.motor_vehicle.as_deref(), Some("no") | Some("private")) {
            access.remove(AccessMask::CAR);
            if !way.has_bus_lane {
                access.remove(AccessMask::BUS);
            }
        }
        if way.has_tram_track {
            access.insert(AccessMask::TRAM);
        }
        if access.is_empty() {
            continue;
        }

        // Split way into contiguous runs strictly inside buffered_bbox so Overpass & PBF behave
        // identically and no missing/out-of-bounds gap ever invents a shortcut edge!
        let runs = split_contiguous_runs(&way.node_ids, |id| {
            raw.nodes
                .get(&id)
                .map(|&ll| buffered_bbox.contains(ll))
                .unwrap_or(false)
        });

        let oneway = if access == AccessMask::WALK {
            OnewayDir::Both
        } else {
            parse_oneway(way, default_oneway)
        };

        for (sub_idx, run) in runs.into_iter().enumerate() {
            let run_ord = ((way.run_idx as u32) << 16) | (sub_idx as u32);
            parsed_ways.push(ParsedWay {
                way,
                run_ord,
                nodes: run,
                road_class,
                access,
                oneway,
            });
        }
    }

    if parsed_ways.is_empty() {
        return Err(IngestError::Empty(
            "no valid road or walkway ways found inside selected bounding box".into(),
        ));
    }

    // Canonicalize way order by (osm_id, run_ord) for input-order independence
    parsed_ways.sort_by(|a, b| {
        a.way
            .osm_id
            .cmp(&b.way.osm_id)
            .then_with(|| a.run_ord.cmp(&b.run_ord))
    });

    // Step 1: Identify true intersection / split nodes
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
        // Preserve boundary-crossing nodes on major roads so GatewayPortals sit near user_bbox edge
        if pw.road_class.is_major() {
            for w in pw.nodes.windows(2) {
                let a_in = user_bbox.contains(raw.nodes[&w[0]]);
                let b_in = user_bbox.contains(raw.nodes[&w[1]]);
                if a_in != b_in {
                    split_nodes.insert(if a_in { w[0] } else { w[1] });
                }
            }
        }
        // Preserve closed loops (A -> B -> C -> A) by splitting deterministically at their midpoint
        if pw.nodes.len() >= 4 && pw.nodes.first() == pw.nodes.last() {
            split_nodes.insert(pw.nodes[pw.nodes.len() / 2]);
        }
    }

    let is_split_node = |nid: i64| -> bool {
        split_nodes.contains(&nid)
            || raw.signal_nodes.contains(&nid)
            || node_ref_count.get(&nid).copied().unwrap_or(0) >= 2
    };

    // Step 2: Split ways at split nodes (contracting interior degree-2 shape points)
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
        sort_key: (i64, u32, u8),
    }

    let mut proto_edges: Vec<ProtoEdge> = Vec::with_capacity(parsed_ways.len() * 2);
    let mut next_pair_id = 1u64;

    for pw in &parsed_ways {
        let default_per_dir = pw.road_class.default_lanes_per_dir();
        let (fwd_lanes, bwd_lanes) = match pw.oneway {
            OnewayDir::Both => {
                let total = pw.way.lanes.unwrap_or(default_per_dir.saturating_mul(2));
                let fl = pw
                    .way
                    .lanes_forward
                    .unwrap_or_else(|| (total / 2).max(if pw.access.contains(AccessMask::CAR) { 1 } else { 0 }));
                let bl = pw
                    .way
                    .lanes_backward
                    .unwrap_or_else(|| (total.saturating_sub(fl)).max(if pw.access.contains(AccessMask::CAR) { 1 } else { 0 }));
                (fl, bl)
            }
            OnewayDir::Forward => {
                let fl = pw
                    .way
                    .lanes_forward
                    .or(pw.way.lanes)
                    .unwrap_or(default_per_dir)
                    .max(if pw.access.contains(AccessMask::CAR) { 1 } else { 0 });
                (fl, 0)
            }
            OnewayDir::Reverse => {
                let bl = pw
                    .way
                    .lanes_backward
                    .or(pw.way.lanes)
                    .unwrap_or(default_per_dir)
                    .max(if pw.access.contains(AccessMask::CAR) { 1 } else { 0 });
                (0, bl)
            }
        };

        let speed_mps = pw
            .way
            .maxspeed_kmh
            .unwrap_or_else(|| pw.road_class.default_speed_kmh())
            / 3.6;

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

        // Collect split indices along this run (splitting any closed sub-loop deterministically)
        let mut split_indices = vec![0usize];
        for i in 1..(pw.nodes.len() - 1) {
            if is_split_node(pw.nodes[i]) {
                split_indices.push(i);
            }
        }
        split_indices.push(pw.nodes.len() - 1);

        let mut expanded_segments: Vec<(usize, usize)> = Vec::new();
        for w in split_indices.windows(2) {
            let (a, b) = (w[0], w[1]);
            if pw.nodes[a] == pw.nodes[b] && b >= a + 2 {
                let mid = a + (b - a) / 2;
                expanded_segments.push((a, mid));
                expanded_segments.push((mid, b));
            } else if pw.nodes[a] != pw.nodes[b] {
                expanded_segments.push((a, b));
            }
        }

        for (seg_idx, (seg_start, seg_end)) in expanded_segments.into_iter().enumerate() {
            let src_osm = pw.nodes[seg_start];
            let dst_osm = pw.nodes[seg_end];
            if src_osm == dst_osm {
                continue;
            }
            let mut pts_xy = Vec::with_capacity(seg_end - seg_start + 1);
            let mut pts_elev = Vec::with_capacity(seg_end - seg_start + 1);
            for &nid in &pw.nodes[seg_start..=seg_end] {
                let xy = proj.to_local(raw.nodes[&nid]);
                let z = dem.sample(xy);
                pts_xy.push(xy);
                pts_elev.push(z);
            }
            // Fix H1: Linearly interpolate elevations on bridges/tunnels between abutments
            if pw.way.is_bridge || pw.way.is_tunnel {
                interpolate_bridge_or_tunnel_elevs(&pts_xy, &mut pts_elev);
            }

            let seg_ord = (pw.run_ord << 12) | (seg_idx as u32 & 0x0FFF);
            let width_fwd = match pw.way.width_m {
                Some(w) if pw.oneway == OnewayDir::Both => (w * 0.5).max(1.5),
                Some(w) => w.max(1.5),
                None => pw.road_class.default_width_m(fwd_lanes),
            };
            let width_bwd = match pw.way.width_m {
                Some(w) if pw.oneway == OnewayDir::Both => (w * 0.5).max(1.5),
                Some(w) => w.max(1.5),
                None => pw.road_class.default_width_m(bwd_lanes),
            };

            let mut rev_xy = pts_xy.clone();
            rev_xy.reverse();
            let mut rev_elev = pts_elev.clone();
            rev_elev.reverse();

            match pw.oneway {
                OnewayDir::Both => {
                    let pid = next_pair_id;
                    next_pair_id += 1;
                    proto_edges.push(ProtoEdge {
                        src_osm,
                        dst_osm,
                        pts_xy,
                        pts_elev,
                        lanes: fwd_lanes,
                        speed_mps,
                        road_class: pw.road_class,
                        access: pw.access,
                        osm_layer: pw.way.layer,
                        flags: base_flags,
                        width_m: width_fwd,
                        name: pw.way.name.clone(),
                        pair_id: Some(pid),
                        sort_key: (pw.way.osm_id, seg_ord, 0),
                    });
                    proto_edges.push(ProtoEdge {
                        src_osm: dst_osm,
                        dst_osm: src_osm,
                        pts_xy: rev_xy,
                        pts_elev: rev_elev,
                        lanes: bwd_lanes,
                        speed_mps,
                        road_class: pw.road_class,
                        access: pw.access,
                        osm_layer: pw.way.layer,
                        flags: base_flags,
                        width_m: width_bwd,
                        name: pw.way.name.clone(),
                        pair_id: Some(pid),
                        sort_key: (pw.way.osm_id, seg_ord, 1),
                    });
                }
                OnewayDir::Forward => {
                    proto_edges.push(ProtoEdge {
                        src_osm,
                        dst_osm,
                        pts_xy,
                        pts_elev,
                        lanes: fwd_lanes,
                        speed_mps,
                        road_class: pw.road_class,
                        access: pw.access,
                        osm_layer: pw.way.layer,
                        flags: base_flags,
                        width_m: width_fwd,
                        name: pw.way.name.clone(),
                        pair_id: None,
                        sort_key: (pw.way.osm_id, seg_ord, 0),
                    });
                    // Fix H2: Preserve reverse pedestrian walk (and contraflow bus if tagged)
                    let mut rev_access = AccessMask::empty();
                    if pw.access.contains(AccessMask::WALK) {
                        rev_access.insert(AccessMask::WALK);
                    }
                    if pw.way.oneway_bus_no {
                        rev_access.insert(AccessMask::BUS);
                    }
                    if !rev_access.is_empty() {
                        proto_edges.push(ProtoEdge {
                            src_osm: dst_osm,
                            dst_osm: src_osm,
                            pts_xy: rev_xy,
                            pts_elev: rev_elev,
                            lanes: if pw.way.oneway_bus_no { 1 } else { 0 },
                            speed_mps: if pw.way.oneway_bus_no { speed_mps } else { 5.0 / 3.6 },
                            road_class: if pw.way.oneway_bus_no {
                                pw.road_class
                            } else {
                                RoadClass::Footway
                            },
                            access: rev_access,
                            osm_layer: pw.way.layer,
                            flags: base_flags,
                            width_m: 2.0,
                            name: pw.way.name.clone(),
                            pair_id: None,
                            sort_key: (pw.way.osm_id, seg_ord, 2),
                        });
                    }
                }
                OnewayDir::Reverse => {
                    proto_edges.push(ProtoEdge {
                        src_osm: dst_osm,
                        dst_osm: src_osm,
                        pts_xy: rev_xy,
                        pts_elev: rev_elev,
                        lanes: bwd_lanes,
                        speed_mps,
                        road_class: pw.road_class,
                        access: pw.access,
                        osm_layer: pw.way.layer,
                        flags: base_flags,
                        width_m: width_bwd,
                        name: pw.way.name.clone(),
                        pair_id: None,
                        sort_key: (pw.way.osm_id, seg_ord, 1),
                    });
                    let mut fwd_access = AccessMask::empty();
                    if pw.access.contains(AccessMask::WALK) {
                        fwd_access.insert(AccessMask::WALK);
                    }
                    if pw.way.oneway_bus_no {
                        fwd_access.insert(AccessMask::BUS);
                    }
                    if !fwd_access.is_empty() {
                        proto_edges.push(ProtoEdge {
                            src_osm,
                            dst_osm,
                            pts_xy,
                            pts_elev,
                            lanes: if pw.way.oneway_bus_no { 1 } else { 0 },
                            speed_mps: if pw.way.oneway_bus_no { speed_mps } else { 5.0 / 3.6 },
                            road_class: if pw.way.oneway_bus_no {
                                pw.road_class
                            } else {
                                RoadClass::Footway
                            },
                            access: fwd_access,
                            osm_layer: pw.way.layer,
                            flags: base_flags,
                            width_m: 2.0,
                            name: pw.way.name.clone(),
                            pair_id: None,
                            sort_key: (pw.way.osm_id, seg_ord, 3),
                        });
                    }
                }
            }
        }
    }

    if proto_edges.is_empty() {
        return Err(IngestError::Empty("no directed road edges constructed".into()));
    }

    // Step 3: Canonical node ordering by OSM node ID
    let mut used_osm_nodes: BTreeSet<i64> = BTreeSet::new();
    for pe in &proto_edges {
        used_osm_nodes.insert(pe.src_osm);
        used_osm_nodes.insert(pe.dst_osm);
    }
    let tmp_to_osm: Vec<i64> = used_osm_nodes.into_iter().collect();
    let mut osm_to_tmp: BTreeMap<i64, usize> = BTreeMap::new();
    for (idx, &osm_id) in tmp_to_osm.iter().enumerate() {
        osm_to_tmp.insert(osm_id, idx);
    }
    let tmp_n = tmp_to_osm.len();

    // Undirected connectivity pruning (removes isolated driveway islands while keeping major peninsulas)
    let mut undir_adj: Vec<Vec<usize>> = vec![Vec::new(); tmp_n];
    let mut car_dir_adj: Vec<Vec<usize>> = vec![Vec::new(); tmp_n];
    for pe in &proto_edges {
        let u = osm_to_tmp[&pe.src_osm];
        let v = osm_to_tmp[&pe.dst_osm];
        undir_adj[u].push(v);
        undir_adj[v].push(u);
        if pe.access.contains(AccessMask::CAR) {
            car_dir_adj[u].push(v);
        }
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
    let min_keep_size = (max_comp / 20).clamp(15, 60).min(max_comp);
    let keep_node: Vec<bool> = (0..tmp_n)
        .map(|i| comp_sizes[comp_id[i] as usize] >= min_keep_size)
        .collect();

    // Car Strongly Connected Component check (prevents one-way traps from stranding cars)
    let (car_scc_id, car_scc_sizes) = compute_car_sccs(tmp_n, &car_dir_adj);
    let max_car_scc = car_scc_sizes.iter().copied().max().unwrap_or(0);
    let min_car_scc_keep = (max_car_scc / 20).clamp(10, 40).min(max_car_scc);

    // Compact surviving nodes in canonical OSM-ID order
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

    // Step 4: Detect directional boundary GatewayPortals & assemble final RawDirectedEdges
    struct GwAccum {
        road_class: RoadClass,
        is_inbound: bool,
        is_outbound: bool,
    }
    let mut gateway_candidates: BTreeMap<NodeId, GwAccum> = BTreeMap::new();
    let mut raw_edges: Vec<RawDirectedEdge> = Vec::with_capacity(proto_edges.len());

    for mut pe in proto_edges {
        let u_tmp = osm_to_tmp[&pe.src_osm];
        let v_tmp = osm_to_tmp[&pe.dst_osm];
        let Some(u) = tmp_to_final[u_tmp] else {
            continue;
        };
        let Some(v) = tmp_to_final[v_tmp] else {
            continue;
        };

        // Strip CAR access on tiny one-way traps outside substantial car SCCs (keep non-border traps clean)
        if pe.access.contains(AccessMask::CAR) && max_car_scc >= 20 {
            let u_scc_ok = car_scc_sizes[car_scc_id[u_tmp] as usize] >= min_car_scc_keep;
            let v_scc_ok = car_scc_sizes[car_scc_id[v_tmp] as usize] >= min_car_scc_keep;
            let u_in = user_bbox.contains(raw.nodes[&final_to_osm[u.as_usize()]]);
            let v_in = user_bbox.contains(raw.nodes[&final_to_osm[v.as_usize()]]);
            // Keep boundary-crossing motorway ramps (gateways) intact; prune interior dead-end traps
            if u_in && v_in && (!u_scc_ok || !v_scc_ok) {
                pe.access.remove(AccessMask::CAR);
                if pe.access.is_empty() {
                    continue;
                }
            }
        }

        if pe.road_class.is_major() && pe.access.contains(AccessMask::CAR) {
            let u_in = user_bbox.contains(raw.nodes[&final_to_osm[u.as_usize()]]);
            let v_in = user_bbox.contains(raw.nodes[&final_to_osm[v.as_usize()]]);
            if u_in != v_in {
                // Edge u -> v: if !u_in && v_in it's INBOUND to user_bbox; if u_in && !v_in it's OUTBOUND
                let gw_node = if u_in { u } else { v };
                let inbound = !u_in && v_in;
                let outbound = u_in && !v_in;
                gateway_candidates
                    .entry(gw_node)
                    .and_modify(|acc| {
                        if pe.road_class < acc.road_class {
                            acc.road_class = pe.road_class;
                        }
                        acc.is_inbound |= inbound;
                        acc.is_outbound |= outbound;
                    })
                    .or_insert(GwAccum {
                        road_class: pe.road_class,
                        is_inbound: inbound,
                        is_outbound: outbound,
                    });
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
            sort_key: pe.sort_key,
        });
    }

    let mut gateways = Vec::with_capacity(gateway_candidates.len());
    for (node, acc) in gateway_candidates {
        node_flags[node.as_usize()].insert(NodeFlags::GATEWAY);
        let base_weight = match acc.road_class {
            RoadClass::Motorway => 4.0,
            RoadClass::Trunk => 3.0,
            RoadClass::Primary => 2.0,
            RoadClass::Secondary => 1.2,
            _ => 0.8,
        };
        let inflow_weight = if acc.is_inbound { base_weight } else { 0.0 };
        gateways.push(GatewayPortal {
            id: GatewayId::new(gateways.len() as u32),
            node,
            xy: node_xy[node.as_usize()],
            road_class: acc.road_class,
            inflow_weight,
            is_inbound: acc.is_inbound,
            is_outbound: acc.is_outbound,
        });
    }

    let (graph, geometry) = build_csr_graph(node_xy, node_elev_m, node_flags, raw_edges)?;
    Ok((graph, geometry, gateways))
}
