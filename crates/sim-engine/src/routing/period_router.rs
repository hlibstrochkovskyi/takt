use core_types::{AccessMask, EdgeId, NodeId, RoadGraph};
use rayon::prelude::*;
use std::cmp::Ordering;
use std::collections::BinaryHeap;

const NUM_LANDMARKS: usize = 12;

#[derive(Debug, Clone, Copy)]
struct HeapItem {
    key: f32,
    node: u32,
}

impl PartialEq for HeapItem {
    fn eq(&self, other: &Self) -> bool {
        self.key.to_bits() == other.key.to_bits() && self.node == other.node
    }
}

impl Eq for HeapItem {}

impl Ord for HeapItem {
    fn cmp(&self, other: &Self) -> Ordering {
        // Min-heap by (key, node) for deterministic tie-breaking
        other
            .key
            .total_cmp(&self.key)
            .then_with(|| other.node.cmp(&self.node))
    }
}

impl PartialOrd for HeapItem {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Reusable generation-stamped scratchpad for zero-allocation A*/ALT routing per worker thread.
pub struct SearchScratch {
    gen: u32,
    seen_f: Vec<u32>,
    dist_f: Vec<f32>,
    parent_edge_f: Vec<EdgeId>,
    closed_f: Vec<u32>,

    seen_b: Vec<u32>,
    dist_b: Vec<f32>,
    parent_edge_b: Vec<EdgeId>,
    closed_b: Vec<u32>,

    heap_f: BinaryHeap<HeapItem>,
    heap_b: BinaryHeap<HeapItem>,
}

impl SearchScratch {
    pub fn new(num_nodes: usize) -> Self {
        Self {
            gen: 1,
            seen_f: vec![0; num_nodes],
            dist_f: vec![f32::INFINITY; num_nodes],
            parent_edge_f: vec![EdgeId::INVALID; num_nodes],
            closed_f: vec![0; num_nodes],
            seen_b: vec![0; num_nodes],
            dist_b: vec![f32::INFINITY; num_nodes],
            parent_edge_b: vec![EdgeId::INVALID; num_nodes],
            closed_b: vec![0; num_nodes],
            heap_f: BinaryHeap::with_capacity(256),
            heap_b: BinaryHeap::with_capacity(256),
        }
    }

    pub fn ensure_size(&mut self, num_nodes: usize) {
        if self.seen_f.len() < num_nodes {
            self.seen_f.resize(num_nodes, 0);
            self.dist_f.resize(num_nodes, f32::INFINITY);
            self.parent_edge_f.resize(num_nodes, EdgeId::INVALID);
            self.closed_f.resize(num_nodes, 0);
            self.seen_b.resize(num_nodes, 0);
            self.dist_b.resize(num_nodes, f32::INFINITY);
            self.parent_edge_b.resize(num_nodes, EdgeId::INVALID);
            self.closed_b.resize(num_nodes, 0);
        }
    }

    #[inline]
    fn next_gen(&mut self) -> u32 {
        self.gen = self.gen.wrapping_add(1);
        if self.gen == 0 {
            self.seen_f.fill(0);
            self.closed_f.fill(0);
            self.seen_b.fill(0);
            self.closed_b.fill(0);
            self.gen = 1;
        }
        self.heap_f.clear();
        self.heap_b.clear();
        self.gen
    }
}

/// Precomputed Bidirectional ALT (A* + Landmarks + Triangle Inequality) car router.
///
/// Landmark distances are computed once on free-flow car travel times. Because traffic
/// congestion only increases edge travel times (`w_period[e] >= w_free_flow[e]`), the
/// free-flow landmark triangle inequality remains a 100% admissible, consistent lower bound
/// across all time periods and equilibrium iterations without recomputing landmarks!
pub struct CarAltRouter {
    /// Reverse CSR adjacency over CAR edges for backward search.
    rev_offsets: Vec<u32>,
    rev_sources: Vec<NodeId>,
    rev_edge_ids: Vec<EdgeId>,
    /// Max speed in the network (for admissible Euclidean fallback).
    max_speed_mps: f32,
    /// Node-major forward distances `[u * num_landmarks + k]` (`L_k -> u`) for L1 cache locality.
    dist_from_lm: Vec<f32>,
    /// Node-major backward distances `[u * num_landmarks + k]` (`u -> L_k`) for L1 cache locality.
    dist_to_lm: Vec<f32>,
    num_landmarks: usize,
}

impl CarAltRouter {
    pub fn build(graph: &RoadGraph, free_flow_s: &[f32]) -> Self {
        let n = graph.num_nodes();
        let m = graph.num_edges();

        // Build reverse CSR for CAR-accessible edges only
        let mut rev_offsets = vec![0u32; n + 1];
        let mut max_speed = 1.0f32;
        for e in 0..m {
            if graph.edge_access[e].contains(AccessMask::CAR) {
                rev_offsets[graph.edge_targets[e].as_usize() + 1] += 1;
                if graph.edge_max_speed_mps[e] > max_speed {
                    max_speed = graph.edge_max_speed_mps[e];
                }
            }
        }
        for i in 1..=n {
            rev_offsets[i] += rev_offsets[i - 1];
        }
        let rev_m = *rev_offsets.last().unwrap_or(&0) as usize;
        let mut rev_sources = vec![NodeId::INVALID; rev_m];
        let mut rev_edge_ids = vec![EdgeId::INVALID; rev_m];
        let mut write_pos = rev_offsets[..n].to_vec();

        for e in 0..m {
            if graph.edge_access[e].contains(AccessMask::CAR) {
                let t = graph.edge_targets[e].as_usize();
                let pos = write_pos[t] as usize;
                write_pos[t] += 1;
                rev_sources[pos] = graph.edge_sources[e];
                rev_edge_ids[pos] = EdgeId::new(e as u32);
            }
        }

        // Select deterministic farthest-point landmarks strictly from mutually reachable
        // nodes in the main CAR SCC (avoids getting stuck on one-way sinks!)
        let mut landmarks: Vec<usize> = Vec::with_capacity(NUM_LANDMARKS);
        let first_car_node = (0..n).find(|&u| {
            let has_out = graph
                .outgoing_edge_range(NodeId::new(u as u32))
                .any(|e| graph.edge_access[e].contains(AccessMask::CAR));
            let has_in = rev_offsets[u + 1] > rev_offsets[u];
            has_out && has_in
        });

        if let Some(seed_node) = first_car_node {
            let fwd0 = full_forward_dijkstra(graph, free_flow_s, seed_node);
            let bwd0 = full_backward_dijkstra(
                n,
                &rev_offsets,
                &rev_sources,
                &rev_edge_ids,
                free_flow_s,
                seed_node,
            );
            let mutual: Vec<bool> = (0..n)
                .map(|i| fwd0[i].is_finite() && bwd0[i].is_finite())
                .collect();

            let start_lm = (0..n)
                .filter(|&i| mutual[i])
                .max_by(|&a, &b| fwd0[a].min(bwd0[a]).total_cmp(&fwd0[b].min(bwd0[b])))
                .unwrap_or(seed_node);
            landmarks.push(start_lm);

            let mut min_dist_to_any = vec![f32::INFINITY; n];
            let update_min = |min_d: &mut [f32], fwd: &[f32], bwd: &[f32]| {
                for i in 0..n {
                    if mutual[i] {
                        let d = fwd[i].min(bwd[i]);
                        if d < min_d[i] {
                            min_d[i] = d;
                        }
                    }
                }
            };
            let f_start = full_forward_dijkstra(graph, free_flow_s, start_lm);
            let b_start = full_backward_dijkstra(
                n,
                &rev_offsets,
                &rev_sources,
                &rev_edge_ids,
                free_flow_s,
                start_lm,
            );
            update_min(&mut min_dist_to_any, &f_start, &b_start);

            while landmarks.len() < NUM_LANDMARKS {
                let next_lm = (0..n)
                    .filter(|&i| mutual[i] && min_dist_to_any[i].is_finite() && !landmarks.contains(&i))
                    .max_by(|&a, &b| {
                        min_dist_to_any[a]
                            .total_cmp(&min_dist_to_any[b])
                            .then_with(|| b.cmp(&a))
                    });
                let Some(next_lm) = next_lm else {
                    break;
                };
                landmarks.push(next_lm);
                let d_fwd = full_forward_dijkstra(graph, free_flow_s, next_lm);
                let d_bwd = full_backward_dijkstra(
                    n,
                    &rev_offsets,
                    &rev_sources,
                    &rev_edge_ids,
                    free_flow_s,
                    next_lm,
                );
                update_min(&mut min_dist_to_any, &d_fwd, &d_bwd);
            }
        }

        let num_landmarks = landmarks.len();
        // Compute forward (L -> u) and backward (u -> L) free-flow distances in parallel
        let lm_tables: Vec<(Vec<f32>, Vec<f32>)> = landmarks
            .par_iter()
            .map(|&lm| {
                let fwd = full_forward_dijkstra(graph, free_flow_s, lm);
                let bwd = full_backward_dijkstra(n, &rev_offsets, &rev_sources, &rev_edge_ids, free_flow_s, lm);
                (fwd, bwd)
            })
            .collect();

        // Transpose into node-major `[u * num_landmarks + k]` layout so every potential lookup
        // reads contiguous L1 cache lines instead of striding across all nodes!
        let mut dist_from_lm = vec![f32::INFINITY; n * num_landmarks];
        let mut dist_to_lm = vec![f32::INFINITY; n * num_landmarks];
        for (k, (fwd, bwd)) in lm_tables.into_iter().enumerate() {
            for u in 0..n {
                dist_from_lm[u * num_landmarks + k] = fwd[u];
                dist_to_lm[u * num_landmarks + k] = bwd[u];
            }
        }

        Self {
            rev_offsets,
            rev_sources,
            rev_edge_ids,
            max_speed_mps: max_speed,
            dist_from_lm,
            dist_to_lm,
            num_landmarks,
        }
    }

    /// Admissible consistent lower bound on travel time from `u` to `t` using node-major slices.
    #[inline]
    fn lower_bound(&self, graph: &RoadGraph, u: usize, t: usize) -> f32 {
        let mut lb = graph.node_xy[u].distance_to(graph.node_xy[t]) / self.max_speed_mps;
        let nl = self.num_landmarks;
        let u_off = u * nl;
        let t_off = t * nl;
        let from_u = &self.dist_from_lm[u_off..u_off + nl];
        let from_t = &self.dist_from_lm[t_off..t_off + nl];
        let to_u = &self.dist_to_lm[u_off..u_off + nl];
        let to_t = &self.dist_to_lm[t_off..t_off + nl];
        for k in 0..nl {
            let d_lu = from_u[k];
            let d_lt = from_t[k];
            if d_lu.is_finite() && d_lt.is_finite() {
                let diff = d_lt - d_lu;
                if diff > lb {
                    lb = diff;
                }
            }
            let d_ul = to_u[k];
            let d_tl = to_t[k];
            if d_ul.is_finite() && d_tl.is_finite() {
                let diff = d_ul - d_tl;
                if diff > lb {
                    lb = diff;
                }
            }
        }
        lb
    }

    /// Consistent average potential `p_f(u) = 0.5 * (h_f(u) - h_b(u))` guaranteeing
    /// non-negative reduced edge weights in bidirectional ALT.
    #[inline]
    fn potential_f(&self, graph: &RoadGraph, origin: usize, target: usize, u: usize) -> f32 {
        let hf = self.lower_bound(graph, u, target);
        let hb = self.lower_bound(graph, origin, u);
        0.5 * (hf - hb)
    }

    /// Finds the exact shortest directed CAR path from `origin` to `target` using
    /// period-specific edge weights `edge_weights_s` (must satisfy `edge_weights_s[e] >= free_flow_s[e]`).
    /// Returns `Some((total_time_s, edge_path))`.
    pub fn route(
        &self,
        graph: &RoadGraph,
        edge_weights_s: &[f32],
        origin: NodeId,
        target: NodeId,
        scratch: &mut SearchScratch,
    ) -> Option<(f32, Vec<EdgeId>)> {
        let s = origin.as_usize();
        let t = target.as_usize();
        if s == t {
            return Some((0.0, Vec::new()));
        }

        let gen = scratch.next_gen();

        let ps = self.potential_f(graph, s, t, s);
        let pt = self.potential_f(graph, s, t, t);

        scratch.seen_f[s] = gen;
        scratch.dist_f[s] = 0.0;
        scratch.parent_edge_f[s] = EdgeId::INVALID;
        scratch.heap_f.push(HeapItem {
            key: ps,
            node: s as u32,
        });

        scratch.seen_b[t] = gen;
        scratch.dist_b[t] = 0.0;
        scratch.parent_edge_b[t] = EdgeId::INVALID;
        scratch.heap_b.push(HeapItem {
            key: -pt,
            node: t as u32,
        });

        let mut best_mu = f32::INFINITY;
        let mut meeting_node = usize::MAX;

        while let (Some(&top_f), Some(&top_b)) = (scratch.heap_f.peek(), scratch.heap_b.peek()) {
            // Exact bidirectional stopping criterion for consistent average potential, with tiny
            // f32 tolerance so floating-point subtraction never stops prematurely on near-ties
            if top_f.key + top_b.key >= best_mu + 1e-3 {
                break;
            }

            // Expand side with smaller heap key (balances forward/backward search cones)
            if top_f.key <= top_b.key {
                let item = scratch.heap_f.pop().unwrap();
                let u = item.node as usize;
                if scratch.closed_f[u] == gen {
                    continue;
                }
                scratch.closed_f[u] = gen;
                let du = scratch.dist_f[u];

                let range = graph.outgoing_edge_range(NodeId::new(u as u32));
                for e in range {
                    if !graph.edge_access[e].contains(AccessMask::CAR) {
                        continue;
                    }
                    let v = graph.edge_targets[e].as_usize();
                    let w = edge_weights_s[e];
                    let cand = du + w;
                    let cur_v = if scratch.seen_f[v] == gen {
                        scratch.dist_f[v]
                    } else {
                        f32::INFINITY
                    };
                    if cand < cur_v {
                        scratch.seen_f[v] = gen;
                        scratch.dist_f[v] = cand;
                        scratch.parent_edge_f[v] = EdgeId::new(e as u32);
                        let pv = self.potential_f(graph, s, t, v);
                        scratch.heap_f.push(HeapItem {
                            key: cand + pv,
                            node: v as u32,
                        });
                        if scratch.seen_b[v] == gen {
                            let total = cand + scratch.dist_b[v];
                            if total < best_mu {
                                best_mu = total;
                                meeting_node = v;
                            }
                        }
                    }
                }
            } else {
                let item = scratch.heap_b.pop().unwrap();
                let v = item.node as usize;
                if scratch.closed_b[v] == gen {
                    continue;
                }
                scratch.closed_b[v] = gen;
                let dv = scratch.dist_b[v];

                let r0 = self.rev_offsets[v] as usize;
                let r1 = self.rev_offsets[v + 1] as usize;
                for ri in r0..r1 {
                    let u = self.rev_sources[ri].as_usize();
                    let e = self.rev_edge_ids[ri].as_usize();
                    let w = edge_weights_s[e];
                    let cand = dv + w;
                    let cur_u = if scratch.seen_b[u] == gen {
                        scratch.dist_b[u]
                    } else {
                        f32::INFINITY
                    };
                    if cand < cur_u {
                        scratch.seen_b[u] = gen;
                        scratch.dist_b[u] = cand;
                        scratch.parent_edge_b[u] = EdgeId::new(e as u32);
                        let pu = self.potential_f(graph, s, t, u);
                        scratch.heap_b.push(HeapItem {
                            key: cand - pu,
                            node: u as u32,
                        });
                        if scratch.seen_f[u] == gen {
                            let total = scratch.dist_f[u] + cand;
                            if total < best_mu {
                                best_mu = total;
                                meeting_node = u;
                            }
                        }
                    }
                }
            }
        }

        if meeting_node == usize::MAX || !best_mu.is_finite() {
            return None;
        }

        // Reconstruct path: origin -> meeting_node -> target
        let mut path_fwd = Vec::new();
        let mut cur = meeting_node;
        while cur != s {
            let e = scratch.parent_edge_f[cur];
            debug_assert!(e.is_valid());
            path_fwd.push(e);
            cur = graph.edge_sources[e.as_usize()].as_usize();
        }
        path_fwd.reverse();

        let mut cur_b = meeting_node;
        while cur_b != t {
            let e = scratch.parent_edge_b[cur_b];
            debug_assert!(e.is_valid());
            path_fwd.push(e);
            cur_b = graph.edge_targets[e.as_usize()].as_usize();
        }

        Some((best_mu, path_fwd))
    }
}

/// Shared per-edge pedestrian walk time in seconds (Tobler-style uphill grade penalty).
#[inline]
pub fn walk_edge_time_s(graph: &RoadGraph, edge_idx: usize, walk_speed_mps: f32) -> f32 {
    let grade = graph.edge_grade_pct[edge_idx];
    let grade_mult = if grade > 2.0 {
        1.0 + 0.06 * (grade - 2.0)
    } else {
        1.0
    };
    (graph.edge_length_m[edge_idx] / walk_speed_mps.max(0.5)) * grade_mult
}

/// Fast Euclidean A* pedestrian router bounded by `max_walk_dist_m`.
pub struct WalkRouter {
    walk_speed_mps: f32,
    max_walk_time_s: f32,
}

impl WalkRouter {
    pub fn new(walk_speed_mps: f32, max_walk_dist_m: f32) -> Self {
        let speed = walk_speed_mps.max(0.5);
        Self {
            walk_speed_mps: speed,
            max_walk_time_s: (max_walk_dist_m / speed) * 1.4,
        }
    }

    pub fn route(
        &self,
        graph: &RoadGraph,
        origin: NodeId,
        target: NodeId,
        scratch: &mut SearchScratch,
    ) -> Option<(f32, Vec<EdgeId>)> {
        let s = origin.as_usize();
        let t = target.as_usize();
        if s == t {
            return Some((0.0, Vec::new()));
        }
        let straight_s = graph.node_xy[s].distance_to(graph.node_xy[t]) / self.walk_speed_mps;
        if straight_s > self.max_walk_time_s {
            return None;
        }

        let gen = scratch.next_gen();
        scratch.seen_f[s] = gen;
        scratch.dist_f[s] = 0.0;
        scratch.parent_edge_f[s] = EdgeId::INVALID;
        scratch.heap_f.push(HeapItem {
            key: straight_s,
            node: s as u32,
        });

        while let Some(item) = scratch.heap_f.pop() {
            if item.key > self.max_walk_time_s {
                return None;
            }
            let u = item.node as usize;
            if u == t {
                let total = scratch.dist_f[t];
                let mut path = Vec::new();
                let mut cur = t;
                while cur != s {
                    let e = scratch.parent_edge_f[cur];
                    path.push(e);
                    cur = graph.edge_sources[e.as_usize()].as_usize();
                }
                path.reverse();
                return Some((total, path));
            }
            if scratch.closed_f[u] == gen {
                continue;
            }
            scratch.closed_f[u] = gen;
            let du = scratch.dist_f[u];

            for e in graph.outgoing_edge_range(NodeId::new(u as u32)) {
                if !graph.edge_access[e].contains(AccessMask::WALK) {
                    continue;
                }
                let v = graph.edge_targets[e].as_usize();
                let w = walk_edge_time_s(graph, e, self.walk_speed_mps);
                let cand = du + w;
                let cur_v = if scratch.seen_f[v] == gen {
                    scratch.dist_f[v]
                } else {
                    f32::INFINITY
                };
                if cand < cur_v {
                    let h = graph.node_xy[v].distance_to(graph.node_xy[t]) / self.walk_speed_mps;
                    if cand + h <= self.max_walk_time_s {
                        scratch.seen_f[v] = gen;
                        scratch.dist_f[v] = cand;
                        scratch.parent_edge_f[v] = EdgeId::new(e as u32);
                        scratch.heap_f.push(HeapItem {
                            key: cand + h,
                            node: v as u32,
                        });
                    }
                }
            }
        }
        None
    }
}

pub(crate) fn full_forward_dijkstra(
    graph: &RoadGraph,
    weights: &[f32],
    origin: usize,
) -> Vec<f32> {
    let n = graph.num_nodes();
    let mut dist = vec![f32::INFINITY; n];
    let mut heap = BinaryHeap::new();
    dist[origin] = 0.0;
    heap.push(HeapItem {
        key: 0.0,
        node: origin as u32,
    });
    while let Some(item) = heap.pop() {
        let u = item.node as usize;
        if item.key > dist[u] {
            continue;
        }
        for e in graph.outgoing_edge_range(NodeId::new(u as u32)) {
            if !graph.edge_access[e].contains(AccessMask::CAR) {
                continue;
            }
            let v = graph.edge_targets[e].as_usize();
            let cand = item.key + weights[e];
            if cand < dist[v] {
                dist[v] = cand;
                heap.push(HeapItem {
                    key: cand,
                    node: v as u32,
                });
            }
        }
    }
    dist
}

fn full_backward_dijkstra(
    n: usize,
    rev_offsets: &[u32],
    rev_sources: &[NodeId],
    rev_edge_ids: &[EdgeId],
    weights: &[f32],
    target: usize,
) -> Vec<f32> {
    let mut dist = vec![f32::INFINITY; n];
    let mut heap = BinaryHeap::new();
    dist[target] = 0.0;
    heap.push(HeapItem {
        key: 0.0,
        node: target as u32,
    });
    while let Some(item) = heap.pop() {
        let v = item.node as usize;
        if item.key > dist[v] {
            continue;
        }
        let r0 = rev_offsets[v] as usize;
        let r1 = rev_offsets[v + 1] as usize;
        for ri in r0..r1 {
            let u = rev_sources[ri].as_usize();
            let e = rev_edge_ids[ri].as_usize();
            let cand = item.key + weights[e];
            if cand < dist[u] {
                dist[u] = cand;
                heap.push(HeapItem {
                    key: cand,
                    node: u as u32,
                });
            }
        }
    }
    dist
}
