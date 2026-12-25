//! Continuous main streets with heavy traffic, found by following the busiest street in both
//! directions. Unlike lines through the hubs they do not assume a radial city.

use core_types::{CityWorld, MetersXY, RoadClass, RoadGraph};

/// Share of its traffic that a street keeps after a spine was laid on it, so that the next ones
/// go elsewhere.
const LEFT_OVER: f32 = 0.18;
/// A spine ends where the traffic drops below this share of its busiest street.
const MIN_TRAFFIC_SHARE: f32 = 0.14;
/// Cosine of the sharpest turn a spine takes, about 75 degrees.
const SHARPEST_TURN: f32 = 0.25;

struct Streets<'a> {
    graph: &'a RoadGraph,
    /// Traffic in both directions that no spine covers yet.
    traffic: Vec<f32>,
    /// Neighbours of each node with the edge that leads there, in both directions.
    neighbours: Vec<Vec<(usize, usize)>>,
}

/// Up to `count` spines as start, middle and end, the busiest first.
pub(super) fn busy_spines(
    world: &CityWorld,
    flows: &[f32],
    min_length_m: f32,
    max_length_m: f32,
    count: usize,
) -> Vec<[MetersXY; 3]> {
    let mut streets = Streets::new(&world.graph, flows);
    let spines = (0..count).map_while(|_| streets.take_spine(max_length_m));
    spines
        .filter(|(length_m, points)| {
            // A loop comes back to its start.
            *length_m >= min_length_m && points[0].distance_to(points[2]) >= 0.55 * min_length_m
        })
        .map(|(_, points)| points)
        .collect()
}

impl<'a> Streets<'a> {
    fn new(graph: &'a RoadGraph, flows: &[f32]) -> Self {
        let mut traffic = vec![0.0; graph.num_edges()];
        let mut neighbours = vec![Vec::new(); graph.num_nodes()];
        for (e, &flow) in flows.iter().enumerate() {
            let (from, to) = (
                graph.edge_sources[e].as_usize(),
                graph.edge_targets[e].as_usize(),
            );
            let usable = !matches!(
                graph.edge_road_class[e],
                RoadClass::Motorway | RoadClass::Trunk | RoadClass::Service | RoadClass::Track
            );
            if !usable || flow <= 1.0 || from == to {
                continue;
            }
            let twin = graph.edge_twins[e];
            let opposite = if twin.is_valid() {
                flows[twin.as_usize()]
            } else {
                0.0
            };
            traffic[e] = flow + opposite;
            neighbours[from].push((to, e));
            neighbours[to].push((from, e));
        }
        Self {
            graph,
            traffic,
            neighbours,
        }
    }

    /// Length and points of the spine through the busiest street, `None` if all are quiet.
    fn take_spine(&mut self, max_length_m: f32) -> Option<(f32, [MetersXY; 3])> {
        const QUIET: f32 = 10.0;
        let by_traffic = |a: &usize, b: &usize| self.traffic[*a].total_cmp(&self.traffic[*b]);
        let seed = (0..self.traffic.len()).max_by(by_traffic)?;
        if self.traffic[seed] < QUIET {
            return None;
        }
        let from = self.graph.edge_sources[seed].as_usize();
        let to = self.graph.edge_targets[seed].as_usize();
        let min_traffic = MIN_TRAFFIC_SHARE * self.traffic[seed];
        let mut visited = vec![false; self.graph.num_nodes()];
        visited[from] = true;
        visited[to] = true;
        let ahead = self.follow(from, to, min_traffic, max_length_m / 2.0, &mut visited);
        let behind = self.follow(to, from, min_traffic, max_length_m / 2.0, &mut visited);

        let edges: Vec<usize> = [seed]
            .into_iter()
            .chain(ahead.iter().chain(&behind).map(|step| step.1))
            .collect();
        for &e in &edges {
            self.traffic[e] *= LEFT_OVER;
            let twin = self.graph.edge_twins[e];
            if twin.is_valid() {
                self.traffic[twin.as_usize()] *= LEFT_OVER;
            }
        }
        let nodes: Vec<usize> = behind
            .iter()
            .rev()
            .map(|step| step.0)
            .chain([from, to])
            .chain(ahead.iter().map(|step| step.0))
            .collect();
        let points = [0, nodes.len() / 2, nodes.len() - 1].map(|i| self.graph.node_xy[nodes[i]]);
        Some((
            edges.iter().map(|&e| self.graph.edge_length_m[e]).sum(),
            points,
        ))
    }

    /// Follows the busiest street straight ahead. Returns the nodes passed and the edges taken.
    fn follow(
        &self,
        mut previous: usize,
        mut node: usize,
        min_traffic: f32,
        max_length_m: f32,
        visited: &mut [bool],
    ) -> Vec<(usize, usize)> {
        let direction = |from: usize, to: usize| {
            let (a, b) = (self.graph.node_xy[from], self.graph.node_xy[to]);
            let length = a.distance_to(b).max(1e-3);
            ((b.x - a.x) / length, (b.y - a.y) / length)
        };
        let mut steps = Vec::new();
        let mut length_m = 0.0;
        while length_m < max_length_m {
            let heading = direction(previous, node);
            let next = self.neighbours[node]
                .iter()
                .filter(|&&(n, e)| !visited[n] && self.traffic[e] >= min_traffic)
                .filter_map(|&(n, e)| {
                    let turn = direction(node, n);
                    let straight = heading.0 * turn.0 + heading.1 * turn.1;
                    (straight >= SHARPEST_TURN)
                        .then(|| (self.traffic[e] * (0.55 + 0.45 * straight), n, e))
                })
                .max_by(|a, b| a.0.total_cmp(&b.0));
            let Some((_, n, e)) = next else {
                break;
            };
            visited[n] = true;
            length_m += self.graph.edge_length_m[e];
            steps.push((n, e));
            previous = node;
            node = n;
        }
        steps
    }
}
