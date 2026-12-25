//! Customizable contraction hierarchy (Dibbelt, Strasser & Wagner 2016).
//!
//! The metric-independent hierarchy is built once per city. `customize` derives shortcut weights
//! for any positive edge weights, queries climb the elimination tree without a priority queue.
//! Turn restrictions are part of the hierarchy itself, see `expand_turns`.

use core_types::{AccessMask, EdgeId, NodeId, RoadGraph};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

const NONE: u32 = u32::MAX;

/// One direction of an elimination-tree search. Labels are valid if `seen` matches `generation`.
struct Climb {
    generation: u32,
    seen: Vec<u32>,
    dist: Vec<f32>,
    parent: Vec<u32>,
}

impl Climb {
    fn new(n: usize) -> Self {
        Self {
            generation: 0,
            seen: vec![0; n],
            dist: vec![f32::INFINITY; n],
            parent: vec![NONE; n],
        }
    }

    fn start(&mut self, root: usize) {
        self.generation = self.generation.wrapping_add(1);
        if self.generation == 0 {
            self.seen.fill(0);
            self.generation = 1;
        }
        self.seen[root] = self.generation;
        self.dist[root] = 0.0;
        self.parent[root] = NONE;
    }

    #[inline]
    fn label(&self, v: usize) -> Option<f32> {
        (self.seen[v] == self.generation).then(|| self.dist[v])
    }

    #[inline]
    fn relax(&mut self, v: usize, dist: f32, via: u32) {
        if self.seen[v] != self.generation || dist < self.dist[v] {
            self.seen[v] = self.generation;
            self.dist[v] = dist;
            self.parent[v] = via;
        }
    }
}

/// Reusable search state. One instance per thread.
pub struct CchScratch {
    forward: Climb,
    backward: Climb,
    unpack_stack: Vec<(u32, bool)>,
}

impl CchScratch {
    pub fn new(num_nodes: usize) -> Self {
        Self {
            forward: Climb::new(num_nodes),
            backward: Climb::new(num_nodes),
            unpack_stack: Vec::new(),
        }
    }

    fn ensure_size(&mut self, num_nodes: usize) {
        if self.forward.seen.len() < num_nodes {
            *self = Self::new(num_nodes);
        }
    }
}

/// Shortcut weights for one set of edge weights.
pub struct CchMetric {
    /// Weight `x -> y` and `y -> x` of each chordal edge with `rank(x) < rank(y)`.
    up_w: Vec<f32>,
    down_w: Vec<f32>,
    /// Lower-rank middle vertex of the shortcut, `NONE` if it is an original edge.
    up_mid: Vec<u32>,
    down_mid: Vec<u32>,
    /// Original edge behind an entry without a middle vertex.
    up_orig: Vec<EdgeId>,
    down_orig: Vec<EdgeId>,
}

pub struct CarCch {
    /// Rank at which a path from / to an original node starts / ends.
    source_rank: Vec<u32>,
    target_rank: Vec<u32>,
    /// Elimination tree parent in rank space, `NONE` for a root.
    etree: Vec<u32>,
    up_offsets: Vec<u32>,
    up_sources: Vec<u32>,
    up_targets: Vec<u32>,
    /// `(chordal edge, original edge)` for original arcs that lead up / down in rank.
    orig_up_edges: Vec<(u32, EdgeId)>,
    orig_down_edges: Vec<(u32, EdgeId)>,
}

/// Search graph in which every path obeys the turn restrictions of the road graph.
struct TurnExpandedGraph {
    num_nodes: usize,
    /// Node where paths to an original node end.
    target_of: Vec<u32>,
    /// `(from, to, original edge)`.
    arcs: Vec<(u32, u32, EdgeId)>,
}

/// Splits each node that has turn restrictions:
/// - the original node keeps all outgoing edges and the incoming edges without a restriction;
/// - every restricted incoming edge gets its own copy with only the permitted outgoing edges;
/// - one more copy without outgoing edges collects all paths that end at the node.
fn expand_turns(graph: &RoadGraph, access: AccessMask) -> TurnExpandedGraph {
    let n = graph.num_nodes();
    let usable = |e: usize| {
        graph.edge_access[e].contains(access) && graph.edge_sources[e] != graph.edge_targets[e]
    };
    let mut banned: BTreeMap<EdgeId, BTreeSet<EdgeId>> = BTreeMap::new();
    if access.contains(AccessMask::CAR) {
        for tr in &graph.turn_restrictions {
            if usable(tr.from_edge.as_usize()) && usable(tr.to_edge.as_usize()) {
                banned.entry(tr.from_edge).or_default().insert(tr.to_edge);
            }
        }
    }
    let mut num_nodes = n;
    let mut fresh = || {
        num_nodes += 1;
        (num_nodes - 1) as u32
    };
    let mut target_of: Vec<u32> = (0..n as u32).collect();
    // Copies of a node by restricted incoming edge.
    let mut copies: BTreeMap<NodeId, Vec<(EdgeId, u32)>> = BTreeMap::new();
    for &from in banned.keys() {
        let v = graph.edge_targets[from.as_usize()];
        if !copies.contains_key(&v) {
            target_of[v.as_usize()] = fresh();
        }
        copies.entry(v).or_default().push((from, fresh()));
    }
    let mut arcs = Vec::with_capacity(graph.num_edges());
    for e in (0..graph.num_edges()).filter(|&e| usable(e)) {
        let id = EdgeId::new(e as u32);
        let (u, v) = (graph.edge_sources[e], graph.edge_targets[e]);
        let through = copies
            .get(&v)
            .and_then(|c| c.iter().find(|&&(from, _)| from == id))
            .map_or(v.0, |&(_, copy)| copy);
        let end = target_of[v.as_usize()];
        let tails = std::iter::once(u.0).chain(
            copies
                .get(&u)
                .into_iter()
                .flatten()
                .filter(|&&(from, _)| !banned[&from].contains(&id))
                .map(|&(_, copy)| copy),
        );
        for tail in tails {
            arcs.push((tail, through, id));
            if end != v.0 {
                arcs.push((tail, end, id));
            }
        }
    }
    TurnExpandedGraph {
        num_nodes,
        target_of,
        arcs,
    }
}

impl CarCch {
    /// Hierarchy over all car edges.
    pub fn build(graph: &RoadGraph) -> Self {
        Self::build_for_access(graph, AccessMask::CAR)
    }

    pub fn build_for_access(graph: &RoadGraph, access: AccessMask) -> Self {
        let search = expand_turns(graph, access);
        let n = search.num_nodes;

        // 1. Undirected skeleton, deduplicated and sorted.
        let mut adj: Vec<Vec<u32>> = vec![Vec::new(); n];
        for &(a, b, _) in &search.arcs {
            adj[a as usize].push(b);
            adj[b as usize].push(a);
        }
        for nb in &mut adj {
            nb.sort_unstable();
            nb.dedup();
        }

        // 2. Greedy minimum-degree contraction using a deterministic bucket queue
        //    (peels planar degree-1/2/3/4 leaves first for minimal fill-in on OSM road graphs!)
        let mut buckets: Vec<Vec<u32>> = Vec::with_capacity(64);
        let push_bucket = |buckets: &mut Vec<Vec<u32>>, deg: usize, u: u32| {
            if deg >= buckets.len() {
                buckets.resize_with(deg + 1, Vec::new);
            }
            buckets[deg].push(u);
        };
        for u in (0..n).rev() {
            push_bucket(&mut buckets, adj[u].len(), u as u32);
        }

        let mut contracted = vec![false; n];
        let mut rank = vec![0u32; n];
        let mut up_raw_orig: Vec<Vec<u32>> = vec![Vec::new(); n];
        let mut min_deg_hint = 0usize;
        let mut next_rank = 0usize;

        while next_rank < n {
            let mut chosen = NONE;
            while min_deg_hint < buckets.len() {
                while let Some(cand) = buckets[min_deg_hint].pop() {
                    let cu = cand as usize;
                    if !contracted[cu] && adj[cu].len() == min_deg_hint {
                        chosen = cand;
                        break;
                    }
                }
                if chosen != NONE {
                    break;
                }
                min_deg_hint += 1;
            }
            if chosen == NONE {
                if let Some(u) = (0..n).find(|&i| !contracted[i]) {
                    chosen = u as u32;
                } else {
                    break;
                }
            }

            let v = chosen as usize;
            contracted[v] = true;
            rank[v] = next_rank as u32;

            let nb = std::mem::take(&mut adj[v]);
            for &x_raw in &nb {
                let x = x_raw as usize;
                if let Ok(pos) = adj[x].binary_search(&chosen) {
                    adj[x].remove(pos);
                }
            }
            let k = nb.len();
            for i in 0..k {
                let a = nb[i] as usize;
                let a_raw = nb[i];
                for j in (i + 1)..k {
                    let b_raw = nb[j];
                    let b = b_raw as usize;
                    if let Err(pos) = adj[a].binary_search(&b_raw) {
                        adj[a].insert(pos, b_raw);
                        if let Err(pos_b) = adj[b].binary_search(&a_raw) {
                            adj[b].insert(pos_b, a_raw);
                        }
                    }
                }
            }
            for &x_raw in &nb {
                let x = x_raw as usize;
                let d = adj[x].len();
                if d < min_deg_hint {
                    min_deg_hint = d;
                }
                push_bucket(&mut buckets, d, x_raw);
            }

            up_raw_orig[next_rank] = nb;
            next_rank += 1;
        }

        // 3. Translate upward chordal edges into rank space & sort ascending per rank
        let mut up_offsets = vec![0u32; n + 1];
        let mut total_up = 0usize;
        for r in 0..n {
            for target_orig in &mut up_raw_orig[r] {
                *target_orig = rank[*target_orig as usize];
            }
            up_raw_orig[r].sort_unstable();
            total_up += up_raw_orig[r].len();
            up_offsets[r + 1] = total_up as u32;
        }

        let mut up_sources = Vec::with_capacity(total_up);
        let mut up_targets = Vec::with_capacity(total_up);
        let mut etree = vec![NONE; n];
        for r in 0..n {
            if let Some(&first_parent) = up_raw_orig[r].first() {
                etree[r] = first_parent;
            }
            for &t_rank in &up_raw_orig[r] {
                up_sources.push(r as u32);
                up_targets.push(t_rank);
            }
        }

        // 4. Attach every original arc to its chordal edge.
        let mut orig_up_edges = Vec::with_capacity(search.arcs.len() / 2);
        let mut orig_down_edges = Vec::with_capacity(search.arcs.len() / 2);
        for &(a, b, id) in &search.arcs {
            let (ra, rb) = (rank[a as usize], rank[b as usize]);
            let (low, high) = (ra.min(rb) as usize, ra.max(rb));
            let start = up_offsets[low] as usize;
            let end = up_offsets[low + 1] as usize;
            let Ok(rel) = up_targets[start..end].binary_search(&high) else {
                continue;
            };
            let list = if ra < rb {
                &mut orig_up_edges
            } else {
                &mut orig_down_edges
            };
            list.push(((start + rel) as u32, id));
        }

        Self {
            source_rank: rank[..graph.num_nodes()].to_vec(),
            target_rank: search.target_of.iter().map(|&v| rank[v as usize]).collect(),
            etree,
            up_offsets,
            up_sources,
            up_targets,
            orig_up_edges,
            orig_down_edges,
        }
    }

    /// Derives shortcut weights for positive edge weights (indexed by `EdgeId`).
    pub fn customize(&self, edge_weights_s: &[f32]) -> CchMetric {
        let n = self.etree.len();
        let m_up = self.up_targets.len();

        let mut up_w = vec![f32::INFINITY; m_up];
        let mut down_w = vec![f32::INFINITY; m_up];
        let mut up_mid = vec![NONE; m_up];
        let mut down_mid = vec![NONE; m_up];
        let mut up_orig = vec![EdgeId::INVALID; m_up];
        let mut down_orig = vec![EdgeId::INVALID; m_up];

        for &(ue_raw, eid) in &self.orig_up_edges {
            let ue = ue_raw as usize;
            let w = edge_weights_s[eid.as_usize()];
            if w < up_w[ue] {
                up_w[ue] = w;
                up_orig[ue] = eid;
            }
        }
        for &(ue_raw, eid) in &self.orig_down_edges {
            let ue = ue_raw as usize;
            let w = edge_weights_s[eid.as_usize()];
            if w < down_w[ue] {
                down_w[ue] = w;
                down_orig[ue] = eid;
            }
        }

        let up_offsets = &self.up_offsets;
        let up_targets = &self.up_targets;

        // Bottom-up chordal triangle relaxation in rank order `0..n`
        for u in 0..n {
            let u_start = up_offsets[u] as usize;
            let u_end = up_offsets[u + 1] as usize;
            if u_end <= u_start + 1 {
                continue;
            }
            for i in u_start..(u_end - 1) {
                let dux_down = down_w[i]; // x -> u
                let dux_up = up_w[i]; // u -> x
                if !dux_down.is_finite() && !dux_up.is_finite() {
                    continue;
                }
                let x = up_targets[i] as usize;
                let mut k = up_offsets[x] as usize;
                for j in (i + 1)..u_end {
                    let y = up_targets[j];
                    while up_targets[k] < y {
                        k += 1;
                    }
                    // Triangle (u, x, y) with u < x < y:
                    // Path x -> u -> y updates upward edge x -> y
                    let c_up = dux_down + up_w[j];
                    if c_up < up_w[k] {
                        up_w[k] = c_up;
                        up_mid[k] = u as u32;
                    }
                    // Path y -> u -> x updates downward edge y -> x
                    let c_dn = down_w[j] + dux_up;
                    if c_dn < down_w[k] {
                        down_w[k] = c_dn;
                        down_mid[k] = u as u32;
                    }
                    k += 1;
                }
            }
        }

        CchMetric {
            up_w,
            down_w,
            up_mid,
            down_mid,
            up_orig,
            down_orig,
        }
    }

    #[inline]
    fn find_up_edge(&self, u_rank: usize, target_rank: u32) -> u32 {
        let start = self.up_offsets[u_rank] as usize;
        let end = self.up_offsets[u_rank + 1] as usize;
        let rel = self.up_targets[start..end]
            .binary_search(&target_rank)
            .expect("chordal CCH invariant: triangle edge must exist");
        (start + rel) as u32
    }

    /// Relaxes all edges on the way from `root` to the root of its elimination tree.
    fn climb_forward(&self, metric: &CchMetric, root: usize, max_dist: f32, climb: &mut Climb) {
        climb.start(root);
        let mut u = root as u32;
        while u != NONE {
            if let Some(du) = climb.label(u as usize) {
                for e in self.up_offsets[u as usize]..self.up_offsets[u as usize + 1] {
                    let cand = du + metric.up_w[e as usize];
                    if cand <= max_dist && cand.is_finite() {
                        climb.relax(self.up_targets[e as usize] as usize, cand, e);
                    }
                }
            }
            u = self.etree[u as usize];
        }
    }

    /// Climbs from `root` against the edge direction until the shortest connection to the forward
    /// labels is known. Returns its length and the highest vertex on it.
    fn climb_backward(
        &self,
        metric: &CchMetric,
        root: usize,
        max_dist: f32,
        forward: &Climb,
        climb: &mut Climb,
    ) -> Option<(f32, usize)> {
        climb.start(root);
        let mut best = max_dist;
        let mut meeting = NONE;
        let mut v = root as u32;
        while v != NONE {
            if let Some(dv) = climb.label(v as usize) {
                if let Some(df) = forward.label(v as usize) {
                    let total = df + dv;
                    if total < best || (total <= best && meeting == NONE) {
                        best = total;
                        meeting = v;
                    }
                }
                if dv <= best {
                    for e in self.up_offsets[v as usize]..self.up_offsets[v as usize + 1] {
                        let cand = dv + metric.down_w[e as usize];
                        if cand <= best && cand.is_finite() {
                            climb.relax(self.up_targets[e as usize] as usize, cand, e);
                        }
                    }
                }
            }
            v = self.etree[v as usize];
        }
        (meeting != NONE).then_some((best, meeting as usize))
    }

    /// Distances from one origin to many targets, sharing a single forward search.
    /// Targets farther than `max_dist` yield `None`.
    pub fn distances_from(
        &self,
        metric: &CchMetric,
        origin: NodeId,
        targets: impl Iterator<Item = NodeId>,
        max_dist: f32,
        scratch: &mut CchScratch,
        out: &mut Vec<Option<f32>>,
    ) {
        scratch.ensure_size(self.etree.len());
        let CchScratch {
            forward, backward, ..
        } = scratch;
        let root = self.source_rank[origin.as_usize()] as usize;
        self.climb_forward(metric, root, max_dist, forward);
        out.extend(targets.map(|target| {
            if target == origin {
                return Some(0.0);
            }
            let root = self.target_rank[target.as_usize()] as usize;
            self.climb_backward(metric, root, max_dist, forward, backward)
                .map(|(dist, _)| dist)
        }));
    }

    /// Shortest paths from one origin to many targets, sharing a single forward search.
    pub fn paths_from(
        &self,
        metric: &CchMetric,
        origin: NodeId,
        targets: impl Iterator<Item = NodeId>,
        scratch: &mut CchScratch,
        out: &mut Vec<Option<Arc<[EdgeId]>>>,
    ) {
        scratch.ensure_size(self.etree.len());
        let CchScratch {
            forward,
            backward,
            unpack_stack,
        } = scratch;
        let from = self.source_rank[origin.as_usize()] as usize;
        self.climb_forward(metric, from, f32::INFINITY, forward);
        let mut edges = Vec::new();
        out.extend(targets.map(|target| {
            edges.clear();
            if target != origin {
                let to = self.target_rank[target.as_usize()] as usize;
                let (_, meeting) =
                    self.climb_backward(metric, to, f32::INFINITY, forward, backward)?;
                self.unpack(metric, forward, backward, meeting, unpack_stack, &mut edges);
            }
            Some(Arc::from(edges.as_slice()))
        }));
    }

    pub fn query_dist(
        &self,
        metric: &CchMetric,
        origin: NodeId,
        target: NodeId,
        scratch: &mut CchScratch,
    ) -> Option<f32> {
        let mut out = Vec::with_capacity(1);
        let targets = std::iter::once(target);
        self.distances_from(metric, origin, targets, f32::INFINITY, scratch, &mut out);
        out[0]
    }

    pub fn query_path(
        &self,
        metric: &CchMetric,
        origin: NodeId,
        target: NodeId,
        scratch: &mut CchScratch,
    ) -> Option<Arc<[EdgeId]>> {
        let mut out = Vec::with_capacity(1);
        self.paths_from(metric, origin, std::iter::once(target), scratch, &mut out);
        out.pop().flatten()
    }

    /// Writes the original edges of the path through `meeting` in travel order.
    fn unpack(
        &self,
        metric: &CchMetric,
        forward: &Climb,
        backward: &Climb,
        meeting: usize,
        stack: &mut Vec<(u32, bool)>,
        edges: &mut Vec<EdgeId>,
    ) {
        // The stack is popped from the end, so the last part of the path goes in first.
        stack.clear();
        let mut cur = meeting;
        while backward.parent[cur] != NONE {
            let e = backward.parent[cur];
            stack.push((e, false));
            cur = self.up_sources[e as usize] as usize;
        }
        stack.reverse();
        cur = meeting;
        while forward.parent[cur] != NONE {
            let e = forward.parent[cur];
            stack.push((e, true));
            cur = self.up_sources[e as usize] as usize;
        }
        while let Some((e, up)) = stack.pop() {
            let i = e as usize;
            let (mid, orig) = if up {
                (metric.up_mid[i], metric.up_orig[i])
            } else {
                (metric.down_mid[i], metric.down_orig[i])
            };
            if mid == NONE {
                edges.push(orig);
                continue;
            }
            let (low, high) = (self.up_sources[i], self.up_targets[i]);
            let (first, second) = if up { (low, high) } else { (high, low) };
            stack.push((self.find_up_edge(mid as usize, second), true));
            stack.push((self.find_up_edge(mid as usize, first), false));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_types::synthetic::build_grid_city;
    use core_types::TurnRestriction;
    use demand_gen::SplitMix64;
    use std::cmp::Reverse;
    use std::collections::BinaryHeap;

    fn weights(graph: &RoadGraph, rng: &mut SplitMix64) -> Vec<f32> {
        (0..graph.num_edges())
            .map(|_| 1.0 + (rng.next_u64() % 1000) as f32)
            .collect()
    }

    /// Reference search over (edge just used) states, which can check each turn directly.
    fn edge_based_dijkstra(graph: &RoadGraph, w: &[f32], from: usize, to: usize) -> Option<f32> {
        if from == to {
            return Some(0.0);
        }
        let mut dist = vec![u64::MAX; graph.num_edges()];
        let mut heap = BinaryHeap::new();
        let out = |v: usize| graph.outgoing_edge_range(NodeId::new(v as u32));
        let car = |e: usize| graph.edge_access[e].contains(AccessMask::CAR);
        for e in out(from).filter(|&e| car(e)) {
            dist[e] = w[e] as u64;
            heap.push(Reverse((dist[e], e)));
        }
        while let Some(Reverse((d, e))) = heap.pop() {
            if d > dist[e] {
                continue;
            }
            let v = graph.edge_targets[e].as_usize();
            if v == to {
                return Some(d as f32);
            }
            for next in out(v).filter(|&f| car(f)) {
                let turn = TurnRestriction {
                    from_edge: EdgeId::new(e as u32),
                    to_edge: EdgeId::new(next as u32),
                };
                if graph.turn_restrictions.contains(&turn) {
                    continue;
                }
                let cand = d + w[next] as u64;
                if cand < dist[next] {
                    dist[next] = cand;
                    heap.push(Reverse((cand, next)));
                }
            }
        }
        None
    }

    #[test]
    fn matches_an_edge_based_search_with_and_without_turn_restrictions() {
        let mut graph = build_grid_city(9, 180.0).graph;
        let mut rng = SplitMix64::new(5);
        let n = graph.num_nodes();
        for with_restrictions in [false, true] {
            if with_restrictions {
                let mut turns = Vec::new();
                for e in 0..graph.num_edges() {
                    for next in graph.outgoing_edge_range(graph.edge_targets[e]) {
                        if rng.next_u64() % 4 == 0 {
                            turns.push(TurnRestriction {
                                from_edge: EdgeId::new(e as u32),
                                to_edge: EdgeId::new(next as u32),
                            });
                        }
                    }
                }
                turns.sort_unstable();
                graph.turn_restrictions = turns;
            }
            let cch = CarCch::build(&graph);
            let mut scratch = CchScratch::new(0);
            let mut detours = 0;
            for _ in 0..6 {
                let w = weights(&graph, &mut rng);
                let metric = cch.customize(&w);
                for _ in 0..60 {
                    let from = (rng.next_u64() % n as u64) as usize;
                    let to = (rng.next_u64() % n as u64) as usize;
                    let expected = edge_based_dijkstra(&graph, &w, from, to);
                    let (o, d) = (NodeId::new(from as u32), NodeId::new(to as u32));
                    assert_eq!(cch.query_dist(&metric, o, d, &mut scratch), expected);
                    let Some(cost) = expected else { continue };
                    let path = cch.query_path(&metric, o, d, &mut scratch).unwrap();
                    assert_eq!(path.iter().map(|e| w[e.as_usize()]).sum::<f32>(), cost);
                    let mut at = o;
                    for &e in path.iter() {
                        assert_eq!(graph.edge_sources[e.as_usize()], at);
                        at = graph.edge_targets[e.as_usize()];
                    }
                    assert_eq!(at, d);
                    for t in path.windows(2) {
                        let turn = TurnRestriction {
                            from_edge: t[0],
                            to_edge: t[1],
                        };
                        assert!(!graph.turn_restrictions.contains(&turn));
                    }
                    let mut visited: Vec<_> = path
                        .iter()
                        .map(|e| graph.edge_targets[e.as_usize()])
                        .collect();
                    visited.sort_unstable();
                    detours += usize::from(visited.windows(2).any(|v| v[0] == v[1]));
                }
            }
            // Some optimal paths pass a restricted node twice, e.g. around the block.
            assert_eq!(detours > 0, with_restrictions);
        }
    }

    #[test]
    fn distance_bound_is_inclusive_and_exact() {
        let graph = build_grid_city(8, 180.0).graph;
        let mut rng = SplitMix64::new(11);
        let w = weights(&graph, &mut rng);
        let cch = CarCch::build(&graph);
        let metric = cch.customize(&w);
        let mut scratch = CchScratch::new(0);
        let targets = || (0..graph.num_nodes()).map(|v| NodeId::new(v as u32));
        let mut all = Vec::new();
        let origin = NodeId::new(0);
        cch.distances_from(
            &metric,
            origin,
            targets(),
            f32::INFINITY,
            &mut scratch,
            &mut all,
        );
        for bound in [all[9].unwrap(), all[40].unwrap(), 1.0] {
            let mut near = Vec::new();
            cch.distances_from(&metric, origin, targets(), bound, &mut scratch, &mut near);
            for (near, full) in near.iter().zip(&all) {
                assert_eq!(*near, full.filter(|&d| d <= bound));
            }
        }
    }
}
