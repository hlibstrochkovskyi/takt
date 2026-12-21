use crate::building_weights::NodeActivityWeights;
use crate::error::DemandError;
use crate::prng::{sample_cdf, SplitMix64};
use core_types::{AgentId, CityWorld, MetersXY, NodeId};
use h3o::{CellIndex, LatLng, Resolution};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum TripKind {
    HomeToWork = 0,
    WorkToErrand = 1,
    ErrandToWork = 2,
    WorkToHome = 3,
    OffPeakLeisure = 4,
    ExternalInbound = 5,
    ExternalOutbound = 6,
}

/// Structure-of-Arrays (SoA) table of all daily trips generated for the city.
/// Compact & cache-friendly for parallel simulation across 100k–1M residents.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TripTable {
    pub agent_id: Vec<AgentId>,
    pub origin_node: Vec<NodeId>,
    pub dest_node: Vec<NodeId>,
    pub origin_zone: Vec<u16>,
    pub dest_zone: Vec<u16>,
    /// Departure time in integer seconds since midnight (`0..86400`).
    pub departure_s: Vec<u32>,
    pub kind: Vec<TripKind>,
    /// Scaling factor represented by each simulated agent (`1` for 1:1, `2` or `4` for megacity scaling).
    pub agent_scale: u16,
}

impl TripTable {
    #[inline]
    pub fn len(&self) -> usize {
        self.origin_node.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.origin_node.is_empty()
    }
}

/// Spatial H3 zone aggregating nodes, residents, and jobs for O(Z²) gravity OD modeling.
#[derive(Debug, Clone)]
pub struct H3Zone {
    pub zone_idx: u16,
    pub cell: CellIndex,
    pub center_xy: MetersXY,
    pub ring_xy: Vec<MetersXY>,
    pub home_nodes: Vec<NodeId>,
    pub home_cdf: Vec<f64>,
    pub work_nodes: Vec<NodeId>,
    pub work_cdf: Vec<f64>,
    pub errand_nodes: Vec<NodeId>,
    pub errand_cdf: Vec<f64>,
    pub total_home_w: f64,
    pub total_work_w: f64,
    pub total_errand_w: f64,
}

pub fn choose_h3_resolution(area_km2: f64) -> Resolution {
    if area_km2 <= 95.0 {
        Resolution::Nine // ~0.10 km² hexes (~175m edge, ~350m neighborhood resolution)
    } else if area_km2 <= 450.0 {
        Resolution::Eight // ~0.73 km² hexes (~460m edge)
    } else {
        Resolution::Seven // ~5.16 km² hexes
    }
}

pub fn build_h3_zones(
    world: &CityWorld,
    weights: &NodeActivityWeights,
    resolution: Resolution,
) -> Result<Vec<H3Zone>, DemandError> {
    struct Accum {
        home_nodes: Vec<(NodeId, f64)>,
        work_nodes: Vec<(NodeId, f64)>,
        errand_nodes: Vec<(NodeId, f64)>,
    }

    let mut cell_map: BTreeMap<CellIndex, Accum> = BTreeMap::new();
    for &nid in &weights.routable_nodes {
        let idx = nid.as_usize();
        let hw = weights.home_weight[idx];
        let ww = weights.work_weight[idx];
        let ew = weights.errand_weight[idx];
        if hw <= 0.0 && ww <= 0.0 && ew <= 0.0 {
            continue;
        }
        let ll = world.meta.proj.to_lon_lat(world.graph.node_xy[idx]);
        let Ok(latlng) = LatLng::new(ll.lat, ll.lon) else {
            continue;
        };
        let cell = latlng.to_cell(resolution);
        let acc = cell_map.entry(cell).or_insert_with(|| Accum {
            home_nodes: Vec::new(),
            work_nodes: Vec::new(),
            errand_nodes: Vec::new(),
        });
        if hw > 0.0 {
            acc.home_nodes.push((nid, hw));
        }
        if ww > 0.0 {
            acc.work_nodes.push((nid, ww));
        }
        if ew > 0.0 {
            acc.errand_nodes.push((nid, ew));
        }
    }

    if cell_map.is_empty() {
        return Err(DemandError::NoRoutableNodes);
    }

    let mut zones = Vec::with_capacity(cell_map.len());
    for (z_idx, (cell, acc)) in cell_map.into_iter().enumerate() {
        if z_idx >= u16::MAX as usize {
            break;
        }
        let center_ll = LatLng::from(cell);
        let center_xy = world
            .meta
            .proj
            .to_local(core_types::LonLat::new(center_ll.lng(), center_ll.lat()));
        let boundary = cell.boundary();
        let mut ring_xy: Vec<MetersXY> = boundary
            .iter()
            .map(|v| {
                world
                    .meta
                    .proj
                    .to_local(core_types::LonLat::new(v.lng(), v.lat()))
            })
            .collect();
        if let Some(&first) = ring_xy.first() {
            ring_xy.push(first);
        }

        let build_cdf = |items: Vec<(NodeId, f64)>| -> (Vec<NodeId>, Vec<f64>, f64) {
            let mut nodes = Vec::with_capacity(items.len());
            let mut cdf = Vec::with_capacity(items.len());
            let mut acc_w = 0.0;
            for (nid, w) in items {
                acc_w += w;
                nodes.push(nid);
                cdf.push(acc_w);
            }
            (nodes, cdf, acc_w)
        };

        let (home_nodes, home_cdf, total_home_w) = build_cdf(acc.home_nodes);
        let (work_nodes, work_cdf, total_work_w) = build_cdf(acc.work_nodes);
        let (errand_nodes, errand_cdf, total_errand_w) = build_cdf(acc.errand_nodes);

        zones.push(H3Zone {
            zone_idx: z_idx as u16,
            cell,
            center_xy,
            ring_xy,
            home_nodes,
            home_cdf,
            work_nodes,
            work_cdf,
            errand_nodes,
            errand_cdf,
            total_home_w,
            total_work_w,
            total_errand_w,
        });
    }

    Ok(zones)
}

/// Generates deterministic synthetic agents and their 24-hour trip chains via a
/// distance-decay Gravity model over H3 zones + external boundary gateways.
pub fn synthesize_trips(
    world: &CityWorld,
    zones: &[H3Zone],
    target_population: u32,
    agent_scale: u16,
    external_commuter_share: f32,
    seed: u64,
) -> Result<(TripTable, Vec<u32>, Vec<u32>), DemandError> {
    let z_count = zones.len();
    if z_count == 0 {
        return Err(DemandError::NoRoutableNodes);
    }

    // Build global home zone CDF
    let mut home_zone_cdf = Vec::with_capacity(z_count);
    let mut home_sum = 0.0f64;
    for z in zones {
        home_sum += z.total_home_w;
        home_zone_cdf.push(home_sum);
    }
    if home_sum <= 0.0 {
        return Err(DemandError::NoRoutableNodes);
    }

    // Precompute O(Z²) gravity destination CDFs for work and errands (exponential + power decay)
    // Characteristic urban commute length ~3.5 km (prevents unrealistic 100m or 30km collapse)
    let beta_work = 0.000_28f64;
    let beta_errand = 0.000_65f64;

    let work_cdfs: Vec<Vec<f64>> = (0..z_count)
        .into_par_iter()
        .map(|i| {
            let ci = zones[i].center_xy;
            let mut cdf = Vec::with_capacity(z_count);
            let mut acc = 0.0f64;
            for j in 0..z_count {
                let w = zones[j].total_work_w;
                if w > 0.0 {
                    // Self-zone gets slight minimum distance (300m) so gravity doesn't blow up at d=0
                    let d = ci.distance_to(zones[j].center_xy).max(300.0) as f64;
                    // Smooth gravity kernel: W_j * exp(-beta * d) / (1 + (d / 1200)^1.2)
                    let decay = (-beta_work * d).exp() / (1.0 + (d / 1200.0).powf(1.2));
                    // Slight discount for same-zone commutes when other zones exist
                    let self_factor = if i == j && z_count > 1 { 0.35 } else { 1.0 };
                    acc += w * decay * self_factor;
                }
                cdf.push(acc);
            }
            cdf
        })
        .collect();

    let errand_cdfs: Vec<Vec<f64>> = (0..z_count)
        .into_par_iter()
        .map(|i| {
            let ci = zones[i].center_xy;
            let mut cdf = Vec::with_capacity(z_count);
            let mut acc = 0.0f64;
            for j in 0..z_count {
                let w = zones[j].total_errand_w;
                if w > 0.0 {
                    let d = ci.distance_to(zones[j].center_xy).max(200.0) as f64;
                    let decay = (-beta_errand * d).exp() / (1.0 + (d / 800.0).powf(1.3));
                    acc += w * decay;
                }
                cdf.push(acc);
            }
            cdf
        })
        .collect();

    // Check the final graph, including cities cached before this check existed.
    // A one-way portal need not itself belong to the job component.
    let g = &world.graph;
    let mut forward = vec![Vec::new(); g.num_nodes()];
    let mut reverse = vec![Vec::new(); g.num_nodes()];
    for (e, access) in g.edge_access.iter().enumerate() {
        if access.contains(core_types::AccessMask::CAR) {
            let from = g.edge_sources[e].as_usize();
            let to = g.edge_targets[e].as_usize();
            forward[from].push(to);
            reverse[to].push(from);
        }
    }
    let (component, sizes) = core_types::connectivity::compute_car_sccs(g.num_nodes(), &forward);
    let mut jobs = vec![0.0; sizes.len()];
    for z in zones {
        let mut previous = 0.0;
        for (&node, &cum) in z.work_nodes.iter().zip(&z.work_cdf) {
            jobs[component[node.as_usize()] as usize] += cum - previous;
            previous = cum;
        }
    }
    let core = (0..sizes.len())
        .filter(|&i| sizes[i] > 1)
        .max_by(|&a, &b| jobs[a].total_cmp(&jobs[b]))
        .unwrap_or(usize::MAX);
    let connected = |adj: &[Vec<usize>]| {
        let mut seen: Vec<_> = component.iter().map(|&c| c as usize == core).collect();
        let mut stack: Vec<_> = (0..seen.len()).filter(|&i| seen[i]).collect();
        while let Some(u) = stack.pop() {
            for &v in &adj[u] {
                if !seen[v] {
                    seen[v] = true;
                    stack.push(v);
                }
            }
        }
        seen
    };
    let can_enter = connected(&reverse);
    let can_leave = connected(&forward);
    // Inbound & outbound gateways for external commuter traffic
    let mut inbound_gws: Vec<(NodeId, f64)> = Vec::new();
    let mut outbound_gws: Vec<(NodeId, f64)> = Vec::new();
    for gw in &world.gateways {
        if gw.is_inbound
            && can_enter.get(gw.node.as_usize()) == Some(&true)
            && gw.inflow_weight > 0.0
        {
            inbound_gws.push((gw.node, gw.inflow_weight as f64));
        }
        if gw.is_outbound && can_leave.get(gw.node.as_usize()) == Some(&true) {
            let w = gw.inflow_weight.max(1.0) as f64;
            outbound_gws.push((gw.node, w));
        }
    }
    let build_gw_cdf = |gws: &[(NodeId, f64)]| -> Vec<f64> {
        let mut cdf = Vec::with_capacity(gws.len());
        let mut s = 0.0;
        for &(_, w) in gws {
            s += w;
            cdf.push(s);
        }
        cdf
    };
    let in_gw_cdf = build_gw_cdf(&inbound_gws);

    // Map each gateway node to its nearest zone index for desire-line aggregation
    let gw_zone_of = |node: NodeId| -> u16 {
        let xy = world.graph.node_xy[node.as_usize()];
        let mut best_z = 0u16;
        let mut best_d2 = f32::INFINITY;
        for z in zones {
            let d2 = xy.distance_sq(z.center_xy);
            if d2 < best_d2 {
                best_d2 = d2;
                best_z = z.zone_idx;
            }
        }
        best_z
    };
    let in_gw_zones: Vec<u16> = inbound_gws.iter().map(|&(n, _)| gw_zone_of(n)).collect();
    let out_gw_zones: Vec<u16> = outbound_gws.iter().map(|&(n, _)| gw_zone_of(n)).collect();

    let scale = agent_scale.max(1);
    let num_agents = (target_population / (scale as u32)).max(100);
    // Only generate external commuters when BOTH inbound and outbound gateways exist;
    // pair each inbound gateway with its nearest outbound gateway (same corridor!).
    let ext_share = if inbound_gws.is_empty() || outbound_gws.is_empty() {
        0.0
    } else {
        external_commuter_share.clamp(0.0, 0.45)
    };
    let in_to_nearest_out: Vec<usize> = inbound_gws
        .iter()
        .map(|&(in_node, _)| {
            let xy = world.graph.node_xy[in_node.as_usize()];
            outbound_gws
                .iter()
                .enumerate()
                .min_by(|(_, (a, _)), (_, (b, _))| {
                    let da = xy.distance_sq(world.graph.node_xy[a.as_usize()]);
                    let db = xy.distance_sq(world.graph.node_xy[b.as_usize()]);
                    da.total_cmp(&db)
                })
                .map(|(idx, _)| idx)
                .unwrap_or(0)
        })
        .collect();
    let num_ext_agents = ((num_agents as f32) * ext_share) as u32;
    let num_res_agents = num_agents.saturating_sub(num_ext_agents);

    struct AgentTrips {
        home_zone: Option<u16>,
        work_zone: Option<u16>,
        trips: Vec<(AgentId, NodeId, NodeId, u16, u16, u32, TripKind)>,
    }

    // Parallel deterministic generation: each agent derives its own independent SplitMix64 stream!
    let per_agent: Vec<AgentTrips> = (0..num_agents)
        .into_par_iter()
        .map(|a_idx| {
            let agent_id = AgentId::new(a_idx);
            let mut rng = SplitMix64::derived(seed, a_idx as u64, 0xD3A4_0001);
            let mut trips = Vec::with_capacity(4);

            if a_idx < num_res_agents {
                // Resident agent
                let hz = sample_cdf(&home_zone_cdf, rng.next_f64());
                let home_z = &zones[hz];
                let hn = home_z.home_nodes[sample_cdf(&home_z.home_cdf, rng.next_f64())];

                // ~74% are commuters/students; ~26% make off-peak daytime errands/leisure trips
                let is_commuter = rng.next_f32() < 0.74;
                if is_commuter {
                    let wz = sample_cdf(&work_cdfs[hz], rng.next_f64());
                    let work_z = &zones[wz];
                    if !work_z.work_nodes.is_empty() {
                        let wn = work_z.work_nodes[sample_cdf(&work_z.work_cdf, rng.next_f64())];
                        if wn != hn {
                            // Morning peak: N(08:05, 42 min) clamped to 05:30..10:30
                            let dep_am = (8.08 * 3600.0 + rng.next_normal_f32() * 2520.0)
                                .clamp(5.5 * 3600.0, 10.5 * 3600.0)
                                as u32;
                            // Evening peak: ~9h after AM departure + N(0, 45 min), strictly >= 15:30
                            let dep_pm =
                                ((dep_am as f32) + 9.0 * 3600.0 + rng.next_normal_f32() * 2700.0)
                                    .clamp(15.5 * 3600.0, 21.5 * 3600.0)
                                    as u32;

                            trips.push((
                                agent_id,
                                hn,
                                wn,
                                hz as u16,
                                wz as u16,
                                dep_am,
                                TripKind::HomeToWork,
                            ));

                            // ~24% take a midday lunch/errand round-trip strictly before evening departure
                            if rng.next_f32() < 0.24 {
                                let ez = sample_cdf(&errand_cdfs[wz], rng.next_f64());
                                let err_z = &zones[ez];
                                if !err_z.errand_nodes.is_empty() {
                                    let en = err_z.errand_nodes
                                        [sample_cdf(&err_z.errand_cdf, rng.next_f64())];
                                    let latest_mid_ret = dep_pm.saturating_sub(2400);
                                    if en != wn && latest_mid_ret > 11 * 3600 + 1800 {
                                        let dep_mid = (12.5 * 3600.0
                                            + rng.next_normal_f32() * 2100.0)
                                            .clamp(11.0 * 3600.0, (latest_mid_ret - 1800) as f32)
                                            as u32;
                                        let ret_mid =
                                            (dep_mid + 2100 + (rng.next_u64() % 1500) as u32)
                                                .min(latest_mid_ret);
                                        trips.push((
                                            agent_id,
                                            wn,
                                            en,
                                            wz as u16,
                                            ez as u16,
                                            dep_mid,
                                            TripKind::WorkToErrand,
                                        ));
                                        trips.push((
                                            agent_id,
                                            en,
                                            wn,
                                            ez as u16,
                                            wz as u16,
                                            ret_mid,
                                            TripKind::ErrandToWork,
                                        ));
                                    }
                                }
                            }

                            trips.push((
                                agent_id,
                                wn,
                                hn,
                                wz as u16,
                                hz as u16,
                                dep_pm,
                                TripKind::WorkToHome,
                            ));
                        }
                        return AgentTrips {
                            home_zone: Some(hz as u16),
                            work_zone: Some(wz as u16),
                            trips,
                        };
                    }
                } else {
                    // Non-commuter off-peak round-trip (shopping, healthcare, leisure)
                    let ez = sample_cdf(&errand_cdfs[hz], rng.next_f64());
                    let err_z = &zones[ez];
                    if !err_z.errand_nodes.is_empty() {
                        let en = err_z.errand_nodes[sample_cdf(&err_z.errand_cdf, rng.next_f64())];
                        if en != hn {
                            let dep_out = (13.5 * 3600.0 + rng.next_normal_f32() * 9000.0)
                                .clamp(7.0 * 3600.0, 20.0 * 3600.0)
                                as u32;
                            let dep_back =
                                (dep_out + 3600 + (rng.next_u64() % 5400) as u32).min(23 * 3600);
                            trips.push((
                                agent_id,
                                hn,
                                en,
                                hz as u16,
                                ez as u16,
                                dep_out,
                                TripKind::OffPeakLeisure,
                            ));
                            trips.push((
                                agent_id,
                                en,
                                hn,
                                ez as u16,
                                hz as u16,
                                dep_back,
                                TripKind::OffPeakLeisure,
                            ));
                        }
                    }
                }

                AgentTrips {
                    home_zone: Some(hz as u16),
                    work_zone: None,
                    trips,
                }
            } else {
                // External commuter entering via inbound gateway in AM, exiting via outbound gateway in PM
                let gw_i = sample_cdf(&in_gw_cdf, rng.next_f64());
                let in_node = inbound_gws[gw_i].0;
                let in_z = in_gw_zones[gw_i] as usize;
                // Keep the original gravity draw whenever possible. Reject destinations
                // outside the common core, or coincident with an arrival/departure gate.
                let out_node = outbound_gws[in_to_nearest_out[gw_i]].0;
                let destination = (0..32).find_map(|_| {
                    let wz = sample_cdf(&work_cdfs[in_z], rng.next_f64());
                    let z = &zones[wz];
                    if z.work_nodes.is_empty() {
                        return None;
                    }
                    let node = z.work_nodes[sample_cdf(&z.work_cdf, rng.next_f64())];
                    (component[node.as_usize()] as usize == core
                        && node != in_node
                        && node != out_node)
                        .then_some((wz, node))
                });
                // Rare sparse networks can miss the core on every draw. Reuse
                // the highest-weight eligible node instead of dropping the tour.
                let destination = destination.or_else(|| {
                    zones
                        .iter()
                        .enumerate()
                        .flat_map(|(wz, z)| {
                            z.work_nodes
                                .iter()
                                .enumerate()
                                .filter_map(move |(j, &node)| {
                                    let weight =
                                        z.work_cdf[j] - if j == 0 { 0. } else { z.work_cdf[j - 1] };
                                    (weight > 0.).then_some((wz, node, weight))
                                })
                        })
                        .filter(|&(_, n, _)| {
                            n != in_node
                                && n != out_node
                                && component[n.as_usize()] as usize == core
                        })
                        .max_by(|a, b| a.2.total_cmp(&b.2))
                        .map(|(z, n, _)| (z, n))
                });
                if let Some((wz, wn)) = destination {
                    let dep_am = (7.9 * 3600.0 + rng.next_normal_f32() * 2400.0)
                        .clamp(5.5 * 3600.0, 10.5 * 3600.0) as u32;
                    trips.push((
                        agent_id,
                        in_node,
                        wn,
                        in_z as u16,
                        wz as u16,
                        dep_am,
                        TripKind::ExternalInbound,
                    ));
                    let out_i = in_to_nearest_out[gw_i];
                    let out_z = out_gw_zones[out_i];
                    let dep_pm = ((dep_am as f32) + 9.2 * 3600.0 + rng.next_normal_f32() * 2400.0)
                        .clamp(15.5 * 3600.0, 21.5 * 3600.0)
                        as u32;
                    trips.push((
                        agent_id,
                        wn,
                        out_node,
                        wz as u16,
                        out_z,
                        dep_pm,
                        TripKind::ExternalOutbound,
                    ));
                    return AgentTrips {
                        home_zone: None,
                        work_zone: Some(wz as u16),
                        trips,
                    };
                }
                AgentTrips {
                    home_zone: None,
                    work_zone: None,
                    trips,
                }
            }
        })
        .collect();

    // Assemble SoA TripTable & zone resident/job totals in deterministic agent order
    let total_trips: usize = per_agent.iter().map(|a| a.trips.len()).sum();
    let mut table = TripTable {
        agent_id: Vec::with_capacity(total_trips),
        origin_node: Vec::with_capacity(total_trips),
        dest_node: Vec::with_capacity(total_trips),
        origin_zone: Vec::with_capacity(total_trips),
        dest_zone: Vec::with_capacity(total_trips),
        departure_s: Vec::with_capacity(total_trips),
        kind: Vec::with_capacity(total_trips),
        agent_scale: scale,
    };
    let mut zone_residents = vec![0u32; z_count];
    let mut zone_jobs = vec![0u32; z_count];

    for a in per_agent {
        if let Some(hz) = a.home_zone {
            zone_residents[hz as usize] = zone_residents[hz as usize].saturating_add(scale as u32);
        }
        if let Some(wz) = a.work_zone {
            zone_jobs[wz as usize] = zone_jobs[wz as usize].saturating_add(scale as u32);
        }
        for (aid, on, dn, oz, dz, dep, kind) in a.trips {
            table.agent_id.push(aid);
            table.origin_node.push(on);
            table.dest_node.push(dn);
            table.origin_zone.push(oz);
            table.dest_zone.push(dz);
            table.departure_s.push(dep);
            table.kind.push(kind);
        }
    }

    Ok((table, zone_residents, zone_jobs))
}
