//! The streets of buses and trams: where they can stop and which way they take.

use crate::modes::{ModeSpec, TransitMode};
use core_types::{AccessMask, CityWorld, EdgeId, MetersXY, NodeId, RoadClass, RoadGraph};
use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashSet, VecDeque};

/// Streets that any vehicle on the surface may use.
pub(crate) fn surface_access() -> AccessMask {
    AccessMask::BUS | AccessMask::CAR | AccessMask::TRAM
}

/// Streets that a mode may use. Trams can get new tracks in any street for cars.
pub(crate) fn access_of(mode: TransitMode) -> AccessMask {
    match mode {
        TransitMode::Bus | TransitMode::Brt => AccessMask::BUS | AccessMask::CAR,
        TransitMode::Tram => surface_access(),
        TransitMode::Metro => AccessMask::WALK | AccessMask::CAR,
    }
}

/// Nodes that transit on the surface can reach from everywhere and leave again. Worth keeping,
/// since it depends only on the city.
pub fn compute_surface_scc_mask(world: &CityWorld) -> Vec<bool> {
    main_component(world, surface_access())
}

/// The strongly connected component around the best connected node.
pub(crate) fn main_component(world: &CityWorld, access: AccessMask) -> Vec<bool> {
    let graph = &world.graph;
    let n = graph.num_nodes();
    let mut sources: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut exits = vec![0u32; n];
    let mut public_exits = vec![0u32; n];
    for e in (0..graph.num_edges()).filter(|&e| graph.edge_access[e].intersects(access)) {
        let from = graph.edge_sources[e].as_usize();
        exits[from] += 1;
        if graph.edge_road_class[e] as u8 <= RoadClass::Residential as u8 {
            public_exits[from] += 1;
        }
        sources[graph.edge_targets[e].as_usize()].push(from);
    }

    let mut start = None;
    let mut best = 0;
    for node in (0..n).filter(|&node| exits[node] > 0 && !sources[node].is_empty()) {
        let score = public_exits[node] * 4 + exits[node] + sources[node].len() as u32;
        if score > best {
            best = score;
            start = Some(node);
        }
    }
    let Some(start) = start else {
        return vec![false; n];
    };
    let reachable = visit(n, start, |node, found| {
        for e in graph.outgoing_edge_range(NodeId::new(node as u32)) {
            if graph.edge_access[e].intersects(access) {
                found(graph.edge_targets[e].as_usize());
            }
        }
    });
    let returning = visit(n, start, |node, found| {
        sources[node].iter().for_each(|&s| found(s))
    });
    reachable
        .into_iter()
        .zip(returning)
        .map(|(there, back)| there && back)
        .collect()
}

/// Breadth-first search. `neighbours` calls its second argument for each neighbour of the first.
fn visit(n: usize, start: usize, neighbours: impl Fn(usize, &mut dyn FnMut(usize))) -> Vec<bool> {
    let mut visited = vec![false; n];
    visited[start] = true;
    let mut queue = VecDeque::from([start]);
    while let Some(node) = queue.pop_front() {
        neighbours(node, &mut |next| {
            if !visited[next] {
                visited[next] = true;
                queue.push_back(next);
            }
        });
    }
    visited
}

/// The nearest node of a kind that was found so far.
#[derive(Clone, Copy)]
struct Nearest {
    node: NodeId,
    distance2: f32,
}

impl Nearest {
    const NONE: Self = Self {
        node: NodeId::INVALID,
        distance2: f32::INFINITY,
    };

    fn offer(&mut self, node: NodeId, distance2: f32) {
        if distance2 < self.distance2 {
            *self = Self { node, distance2 };
        }
    }

    fn within(&self, distance_m: f32) -> Option<NodeId> {
        (self.distance2 <= distance_m * distance_m && self.node != NodeId::INVALID)
            .then_some(self.node)
    }
}

/// Streets that start at a node.
#[derive(Default)]
struct Streets {
    usable: bool,
    /// Passengers can get on and off, which excludes motorways and service roads.
    public: bool,
    two_way: bool,
    two_way_arterial: bool,
    /// Public streets lead to at least two other nodes, so a line can pass without turning.
    through: bool,
}

fn streets_at(graph: &RoadGraph, node: NodeId, access: AccessMask) -> Streets {
    let mut streets = Streets::default();
    let mut first_neighbour = None;
    for e in graph.outgoing_edge_range(node) {
        if !graph.edge_access[e].intersects(access) {
            continue;
        }
        streets.usable = true;
        let class = graph.edge_road_class[e];
        let arterial = matches!(
            class,
            RoadClass::Primary | RoadClass::Secondary | RoadClass::Tertiary
        );
        if !arterial && !matches!(class, RoadClass::Residential | RoadClass::LivingStreet) {
            continue;
        }
        streets.public = true;
        let neighbour = graph.edge_targets[e];
        streets.through |= *first_neighbour.get_or_insert(neighbour) != neighbour;
        if graph.edge_twins[e].is_valid() {
            streets.two_way = true;
            streets.two_way_arterial |= arterial;
        }
    }
    streets
}

/// The node for a stop at `xy`: the nearest one on a public street that belongs to `component`,
/// the nearest usable one if there is none. With `on_corridor`, a main street in both directions
/// within 240 m or any street in both directions within 200 m comes first. This suits stops that
/// the program chooses, while those of a person or a timetable should stay where they are.
pub(crate) fn snap(
    world: &CityWorld,
    xy: MetersXY,
    access: AccessMask,
    component: Option<&[bool]>,
    on_corridor: bool,
) -> NodeId {
    let graph = &world.graph;
    let mut main_street = Nearest::NONE;
    let mut two_way = Nearest::NONE;
    let mut public = Nearest::NONE;
    let mut connected = Nearest::NONE;
    let mut usable = Nearest::NONE;
    let mut any = Nearest::NONE;
    for (index, position) in graph.node_xy.iter().enumerate() {
        let node = NodeId::new(index as u32);
        let distance2 = position.distance_sq(xy);
        any.offer(node, distance2);
        let all = [&main_street, &two_way, &public, &connected, &usable];
        if all.iter().all(|nearest| nearest.distance2 <= distance2) {
            continue;
        }
        let streets = streets_at(graph, node, access);
        if !streets.usable {
            continue;
        }
        usable.offer(node, distance2);
        if !component.is_some_and(|component| component[index]) {
            continue;
        }
        connected.offer(node, distance2);
        if streets.public {
            public.offer(node, distance2);
        }
        if streets.two_way && streets.through {
            two_way.offer(node, distance2);
        }
        if streets.two_way_arterial && streets.through {
            main_street.offer(node, distance2);
        }
    }
    let corridor = || main_street.within(240.0).or_else(|| two_way.within(200.0));
    let anywhere = f32::INFINITY;
    on_corridor
        .then(corridor)
        .flatten()
        .or_else(|| public.within(anywhere))
        .or_else(|| connected.within(anywhere))
        .or_else(|| usable.within(anywhere))
        .or_else(|| any.within(anywhere))
        .unwrap_or(NodeId::new(0))
}

/// The nearest street node for `access`. Without pedestrians, it is one that vehicles can reach
/// from everywhere.
pub fn snap_to_road_node(world: &CityWorld, xy: MetersXY, access: AccessMask) -> NodeId {
    let component = (!access.contains(AccessMask::WALK)).then(|| main_component(world, access));
    snap(world, xy, access, component.as_deref(), false)
}

/// The way of a line through its stops. Main streets are preferred, sharp turns, narrow and steep
/// streets avoided. `None` if two stops are not connected.
pub fn route_surface_edges(
    world: &CityWorld,
    mode: TransitMode,
    stops: &[NodeId],
) -> Option<Vec<EdgeId>> {
    route_with_preference(world, mode, stops, None)
}

/// Like `route_surface_edges`, but other streets than the preferred ones count as 25 % longer.
pub(crate) fn route_with_preference(
    world: &CityWorld,
    mode: TransitMode,
    stops: &[NodeId],
    preferred: Option<&HashSet<EdgeId>>,
) -> Option<Vec<EdgeId>> {
    if stops.len() < 2 || mode == TransitMode::Metro {
        return Some(Vec::new());
    }
    let mut search = StreetSearch::new(&world.graph, mode, preferred);
    let mut route: Vec<EdgeId> = Vec::new();
    for pair in stops.windows(2) {
        if pair
            .iter()
            .any(|node| node.as_usize() >= world.graph.num_nodes())
        {
            return None;
        }
        if pair[0] == pair[1] {
            continue;
        }
        // Steep streets and turning around are the last resort.
        let arrived_by = route.last().copied();
        let section = search
            .run(pair[0], pair[1], arrived_by, true)
            .or_else(|| search.run(pair[0], pair[1], arrived_by, false))?;
        route.extend(section);
    }
    Some(route)
}

/// A* search. Its states are the edges by which a node is reached, since the cost of going on
/// depends on the turn.
struct StreetSearch<'a> {
    graph: &'a RoadGraph,
    mode: TransitMode,
    spec: ModeSpec,
    preferred: Option<&'a HashSet<EdgeId>>,
    cost: Vec<f32>,
    parent: Vec<u32>,
    /// Round in which a state got its cost. Older values are outdated.
    round_of: Vec<u32>,
    round: u32,
    queue: BinaryHeap<Arrival>,
}

const NO_PARENT: u32 = u32::MAX;

#[derive(Clone, Copy, PartialEq)]
struct Arrival {
    /// Cost so far and distance to the destination.
    estimate: f32,
    state: usize,
}

impl Eq for Arrival {}

impl Ord for Arrival {
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .estimate
            .total_cmp(&self.estimate)
            .then_with(|| other.state.cmp(&self.state))
    }
}

impl PartialOrd for Arrival {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl<'a> StreetSearch<'a> {
    fn new(
        graph: &'a RoadGraph,
        mode: TransitMode,
        preferred: Option<&'a HashSet<EdgeId>>,
    ) -> Self {
        // One state per edge and one for the start.
        let states = graph.num_edges() + 1;
        Self {
            graph,
            mode,
            spec: mode.spec(),
            preferred,
            cost: vec![f32::INFINITY; states],
            parent: vec![NO_PARENT; states],
            round_of: vec![0; states],
            round: 0,
            queue: BinaryHeap::new(),
        }
    }

    fn run(
        &mut self,
        from: NodeId,
        to: NodeId,
        arrived_by: Option<EdgeId>,
        strict: bool,
    ) -> Option<Vec<EdgeId>> {
        let graph = self.graph;
        let start = graph.num_edges();
        let goal = graph.node_xy[to.as_usize()];
        let distance = |node: NodeId| graph.node_xy[node.as_usize()].distance_to(goal);
        self.round += 1;
        self.queue.clear();
        self.reach(start, 0.0, NO_PARENT, distance(from));
        while let Some(Arrival { estimate, state }) = self.queue.pop() {
            let node = if state == start {
                from
            } else {
                graph.edge_targets[state]
            };
            if node == to {
                return Some(self.way_to(state));
            }
            let cost = self.cost[state];
            if estimate > cost + distance(node) + 1e-3 {
                continue;
            }
            let previous = if state == start {
                arrived_by
            } else {
                Some(EdgeId::new(state as u32))
            };
            for next in graph.outgoing_edge_range(node) {
                let Some(step) = self.step_cost(previous, next, strict) else {
                    continue;
                };
                let known = self.round_of[next] == self.round;
                if !known || cost + step < self.cost[next] {
                    let remaining = distance(graph.edge_targets[next]);
                    self.reach(next, cost + step, state as u32, remaining);
                }
            }
        }
        None
    }

    fn reach(&mut self, state: usize, cost: f32, parent: u32, remaining: f32) {
        self.round_of[state] = self.round;
        self.cost[state] = cost;
        self.parent[state] = parent;
        self.queue.push(Arrival {
            estimate: cost + remaining,
            state,
        });
    }

    fn way_to(&self, mut state: usize) -> Vec<EdgeId> {
        let mut way = Vec::new();
        while self.parent[state] != NO_PARENT {
            way.push(EdgeId::new(state as u32));
            state = self.parent[state] as usize;
        }
        way.reverse();
        way
    }

    /// Length of an edge in metres, longer for streets that suit the mode badly. `None` if it
    /// cannot be used.
    fn step_cost(&self, previous: Option<EdgeId>, e: usize, strict: bool) -> Option<f32> {
        let graph = self.graph;
        let too_steep = graph.edge_max_grade_pct[e] > self.spec.max_grade_pct;
        if !graph.edge_access[e].intersects(access_of(self.mode)) || (strict && too_steep) {
            return None;
        }
        let turn = self.turn_cost(previous, e, strict)?;
        let on_tracks = matches!(self.mode, TransitMode::Tram | TransitMode::Brt);
        let grade = if too_steep { 50.0 } else { 1.0 };
        let width = match graph.edge_width_m[e] < self.spec.min_road_width_m {
            true if on_tracks => 3.2,
            true => 2.0,
            false => 1.0,
        };
        let class = match graph.edge_road_class[e] {
            // No stops for pedestrians there.
            RoadClass::Motorway | RoadClass::Trunk => 6.0,
            RoadClass::Primary | RoadClass::Secondary | RoadClass::Tertiary => 1.0,
            RoadClass::Residential
            | RoadClass::LivingStreet
            | RoadClass::Service
            | RoadClass::Track => {
                if on_tracks {
                    1.8
                } else {
                    1.35
                }
            }
            _ => 2.5,
        };
        let preference = match self.preferred {
            Some(preferred) if !preferred.contains(&EdgeId::new(e as u32)) => 1.25,
            _ => 1.0,
        };
        Some(graph.edge_length_m[e] * grade * width * class * preference + turn)
    }

    fn turn_cost(&self, previous: Option<EdgeId>, e: usize, strict: bool) -> Option<f32> {
        let graph = self.graph;
        let Some(previous) = previous else {
            return Some(0.0);
        };
        let turns_back = graph.edge_twins[e] == previous
            || graph.edge_sources[previous.as_usize()] == graph.edge_targets[e];
        if turns_back {
            return (!strict).then_some(450.0);
        }
        let directions = direction(graph, previous.as_usize()).zip(direction(graph, e));
        let Some(((ax, ay), (bx, by))) = directions else {
            return Some(0.0);
        };
        let straightness = (ax * bx + ay * by).clamp(-1.0, 1.0);
        let on_tracks = matches!(self.mode, TransitMode::Tram | TransitMode::Brt);
        if strict && on_tracks && straightness < -0.5 {
            return None;
        }
        let (corner, hairpin) = match self.mode {
            TransitMode::Tram => (45.0, 280.0),
            TransitMode::Brt => (25.0, 180.0),
            _ => (10.0, 60.0),
        };
        Some(match straightness {
            s if s < -0.25 => hairpin,
            s if s < 0.25 => corner,
            _ => 0.0,
        })
    }
}

/// Unit vector from the start to the end of an edge.
fn direction(graph: &RoadGraph, e: usize) -> Option<(f32, f32)> {
    let from = graph.node_xy[graph.edge_sources[e].as_usize()];
    let to = graph.node_xy[graph.edge_targets[e].as_usize()];
    let (dx, dy) = (to.x - from.x, to.y - from.y);
    let length = (dx * dx + dy * dy).sqrt();
    (length > 1e-3).then_some((dx / length, dy / length))
}
