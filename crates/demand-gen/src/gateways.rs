//! Roads on which commuters enter and leave the city.

use crate::prng::Weighted;
use crate::zones::Zone;
use core_types::connectivity::compute_car_sccs;
use core_types::{AccessMask, CityWorld, NodeId};

/// Entry and the nearest exit, which belong to the same road in most cases.
#[derive(Debug, Clone, Copy)]
pub struct Gateway {
    pub entry: NodeId,
    pub entry_zone: u16,
    pub exit: NodeId,
    pub exit_zone: u16,
}

pub struct Gateways {
    pub entries: Weighted<Gateway>,
    /// Nodes that a car can reach from any entry and leave again.
    pub in_core: Vec<bool>,
}

impl Gateways {
    /// Gateways that are connected to the part of the road network with most jobs. The imported
    /// flags are not enough, as cities stored earlier can contain isolated ones.
    pub fn find(world: &CityWorld, zones: &[Zone]) -> Self {
        let graph = &world.graph;
        let mut next = vec![Vec::new(); graph.num_nodes()];
        let mut previous = vec![Vec::new(); graph.num_nodes()];
        for (e, access) in graph.edge_access.iter().enumerate() {
            if access.contains(AccessMask::CAR) {
                let from = graph.edge_sources[e].as_usize();
                let to = graph.edge_targets[e].as_usize();
                next[from].push(to);
                previous[to].push(from);
            }
        }
        let in_core = core_nodes(&next, zones);
        let can_enter = reachable(&in_core, &previous);
        let can_leave = reachable(&in_core, &next);

        let xy = |node: NodeId| graph.node_xy[node.as_usize()];
        let zone_of = |node: NodeId| {
            let distance = |zone: &Zone| xy(node).distance_sq(zone.center_xy);
            let nearest = (0u16..)
                .zip(zones)
                .min_by(|a, b| distance(a.1).total_cmp(&distance(b.1)));
            nearest.map_or(0, |(i, _)| i)
        };
        let exits: Vec<NodeId> = world
            .gateways
            .iter()
            .filter(|g| g.is_outbound && can_leave[g.node.as_usize()])
            .map(|g| g.node)
            .collect();
        let entries = world
            .gateways
            .iter()
            .filter(|g| g.is_inbound && can_enter[g.node.as_usize()])
            .filter_map(|g| {
                let distance = |exit: NodeId| xy(g.node).distance_sq(xy(exit));
                let nearest = |a: &&NodeId, b: &&NodeId| distance(**a).total_cmp(&distance(**b));
                let &exit = exits.iter().min_by(nearest)?;
                let gateway = Gateway {
                    entry: g.node,
                    entry_zone: zone_of(g.node),
                    exit,
                    exit_zone: zone_of(exit),
                };
                Some((gateway, g.inflow_weight as f64))
            })
            .collect();
        Self { entries, in_core }
    }
}

/// The strongly connected part of the road network with most jobs.
fn core_nodes(next: &[Vec<usize>], zones: &[Zone]) -> Vec<bool> {
    let (component, sizes) = compute_car_sccs(next.len(), next);
    let mut jobs = vec![0.0; sizes.len()];
    for (node, weight) in zones.iter().flat_map(|zone| zone.jobs.iter()) {
        jobs[component[node.as_usize()] as usize] += weight;
    }
    let core = (0..sizes.len())
        .filter(|&c| sizes[c] > 1)
        .max_by(|&a, &b| jobs[a].total_cmp(&jobs[b]));
    component
        .iter()
        .map(|&c| Some(c as usize) == core)
        .collect()
}

fn reachable(from: &[bool], next: &[Vec<usize>]) -> Vec<bool> {
    let mut seen = from.to_vec();
    let mut stack: Vec<usize> = (0..seen.len()).filter(|&i| seen[i]).collect();
    while let Some(node) = stack.pop() {
        for &n in &next[node] {
            if !seen[n] {
                seen[n] = true;
                stack.push(n);
            }
        }
    }
    seen
}
