use super::*;
use core_types::{synthetic::build_grid_city, EdgeFlags, NodeId};
use demand_gen::SplitMix64;

fn edge(g: &RoadGraph, from: u32, to: u32) -> EdgeId {
    EdgeId::new(
        g.outgoing_edge_range(NodeId::new(from))
            .find(|&e| g.edge_targets[e] == NodeId::new(to))
            .unwrap() as u32,
    )
}

/// Single-lane primary grid without any signals.
fn plain_grid(n: usize, block_m: f32) -> RoadGraph {
    let mut g = build_grid_city(n, block_m).graph;
    g.edge_lanes.fill(1);
    g.edge_green_ratio.fill(1.0);
    g.edge_road_class.fill(RoadClass::Primary);
    for flags in &mut g.edge_flags {
        flags.remove(EdgeFlags::SIGNALIZED_END);
    }
    g
}

fn batch(routes: &[(Vec<EdgeId>, u32)]) -> RoutedCarBatch {
    let mut b = RoutedCarBatch {
        trip_indices: (0..routes.len() as u32).collect(),
        departure_s: vec![],
        path_offsets: vec![0],
        path_ranges: vec![],
        path_edges: vec![],
        record_visual: vec![],
    };
    for (path, dep) in routes {
        b.path_edges.extend_from_slice(path);
        b.path_offsets.push(b.path_edges.len() as u32);
        b.departure_s.push(*dep);
    }
    b
}

fn platoon(path: Vec<EdgeId>, deps: impl IntoIterator<Item = u32>) -> RoutedCarBatch {
    batch(
        &deps
            .into_iter()
            .map(|d| (path.clone(), d))
            .collect::<Vec<_>>(),
    )
}

fn simulate(
    g: &RoadGraph,
    ff: &[f32],
    cars: &RoutedCarBatch,
    scale: u16,
    point_queues: bool,
) -> QueueRunResult {
    let mut ws = QueueWorkspace::new(g);
    ws.point_queues = point_queues;
    run_spatial_fifo_queues_with_workspace(g, ff, cars, scale, false, false, None, &mut ws).unwrap()
}

#[test]
fn free_flow_is_exact_and_an_overloaded_link_discharges_at_capacity() {
    let g = plain_grid(18, 25.0);
    let path: Vec<_> = (0..17).map(|i| edge(&g, i, i + 1)).collect();
    let ff = vec![2.5; g.num_edges()];
    for (n, scale) in [(1999, 2u32), (4000, 1)] {
        let cars = platoon(path.clone(), (0..n).map(|i| i * 5 * scale));
        let q = simulate(&g, &ff, &cars, scale as u16, false);
        assert_eq!((q.completed_count, q.gridlock_releases), (n, 0));
        assert!((0..n as usize).all(|i| q.arrival_s[i] - cars.departure_s[i] == 43));
    }
    // 1,800 veh/h demand on a 1,500 veh/h road.
    let cars = platoon(path, (0..2000).map(|i| i * 2));
    for point_queues in [false, true] {
        let q = simulate(&g, &ff, &cars, 1, point_queues);
        assert_eq!(q.completed_count, 2000);
        let last_wait = q.arrival_s[1999] - cars.departure_s[1999] - 43;
        assert!((795..=805).contains(&last_wait), "waited {last_wait}s");
    }
}

#[test]
fn uncontrolled_crossing_capacity_is_physical_and_independent_of_agent_scale() {
    let g = plain_grid(3, 200.0);
    let ff = vec![14.4; g.num_edges()];
    let route = |a, b| vec![edge(&g, a, 4), edge(&g, 4, b)];
    for scale in [1u16, 2, 4] {
        let per_approach = 3000 / scale as usize;
        let routes: Vec<_> = (0..per_approach)
            .flat_map(|_| [(route(3, 5), 0), (route(1, 7), 0)])
            .collect();
        for point_queues in [false, true] {
            let q = simulate(&g, &ff, &batch(&routes), scale, point_queues);
            let served = q
                .arrival_s
                .iter()
                .filter(|&&a| (600..4200).contains(&a))
                .count()
                * scale as usize;
            assert!(
                (1700..=1850).contains(&served),
                "scale {scale}: {served} crossing vehicles per hour"
            );
        }
    }
}

#[test]
fn signalized_crossing_serves_both_axes_at_their_green_share() {
    let mut g = plain_grid(3, 200.0);
    for from in [1, 3] {
        let e = edge(&g, from, 4).as_usize();
        g.edge_green_ratio[e] = 0.44;
        g.edge_flags[e].insert(EdgeFlags::SIGNALIZED_END);
    }
    let ff = vec![14.4; g.num_edges()];
    let route = |a, b| vec![edge(&g, a, 4), edge(&g, 4, b)];
    let routes: Vec<_> = (0..1500)
        .flat_map(|_| [(route(3, 5), 0), (route(1, 7), 0)])
        .collect();
    let q = simulate(&g, &ff, &batch(&routes), 1, false);
    for axis in 0..2 {
        let served = (0..1500)
            .filter(|i| (600..4200).contains(&q.arrival_s[2 * i + axis]))
            .count();
        // 1,750 vehicles per hour of green, 44% green.
        assert!((765..=775).contains(&served), "axis {axis}: {served}");
    }
}

#[test]
fn crossing_reservations_follow_arrival_time_not_link_entry_time() {
    // A enters a 30 s link at t=0, B enters a 2 s link at t=1 and must not wait for A.
    let g = plain_grid(3, 100.0);
    let (ew, ns) = (edge(&g, 3, 4), edge(&g, 1, 4));
    let mut ff = vec![10.0; g.num_edges()];
    let simultaneous = batch(&[(vec![ew], 0), (vec![ns], 0)]);
    for point_queues in [true, false] {
        let q = simulate(&g, &ff, &simultaneous, 1, point_queues);
        assert_eq!(q.arrival_s, [10, 12]);
    }
    ff[ew.as_usize()] = 30.0;
    ff[ns.as_usize()] = 2.0;
    let staggered = batch(&[(vec![ew], 0), (vec![ns], 1)]);
    for point_queues in [true, false] {
        assert_eq!(
            simulate(&g, &ff, &staggered, 1, point_queues).arrival_s,
            [30, 3]
        );
    }
}

#[test]
fn full_ring_of_links_exchanges_cars_without_a_timeout() {
    let g = plain_grid(3, 5.0);
    let (a, b) = (edge(&g, 0, 1), edge(&g, 1, 0));
    // Both links hold two cars and every car wants the opposite link.
    let cars = batch(&[
        (vec![a, b], 0),
        (vec![a, b], 0),
        (vec![b, a], 0),
        (vec![b, a], 0),
    ]);
    let q = simulate(&g, &vec![1.0; g.num_edges()], &cars, 1, false);
    assert_eq!(q.completed_count, 4);
    assert!(q.gridlock_releases >= 1);
    assert_eq!(q.total_vkt_m, 40.0);
    assert!(q.arrival_s.iter().all(|&t| t < 15));
}

/// A saturated grid must always clear: storage waits and wave waits can combine into rings that
/// never resolve if one of the waits is not tracked.
#[test]
fn saturated_grid_never_freezes() {
    let mut releases = 0;
    for seed in 0..40u64 {
        let n = 7u32;
        let g = plain_grid(n as usize, 40.0);
        let mut rng = SplitMix64::new(seed);
        let mut pick = |k: u32| (rng.next_u64() % k as u64) as u32;
        let routes: Vec<_> = (0..6000)
            .map(|_| {
                let (mut r, mut c) = (pick(n), pick(n));
                let (tr, tc) = (pick(n), pick(n));
                let rows_first = pick(2) == 0;
                let mut path = Vec::new();
                while (r, c) != (tr, tc) {
                    let (nr, nc) = if r != tr && (rows_first || c == tc) {
                        (if tr > r { r + 1 } else { r - 1 }, c)
                    } else {
                        (r, if tc > c { c + 1 } else { c - 1 })
                    };
                    path.push(edge(&g, r * n + c, nr * n + nc));
                    (r, c) = (nr, nc);
                }
                (path, 7 * 3600 + pick(1200))
            })
            .collect();
        let ff = vec![4.0; g.num_edges()];
        let q = simulate(&g, &ff, &batch(&routes), 1, false);
        assert_eq!(q.active_at_midnight, 0, "seed {seed} left cars frozen");
        releases += q.gridlock_releases;
    }
    assert!(
        releases > 0,
        "the grid is too small a load to test gridlock"
    );
}

#[test]
fn chained_trips_wait_for_arrival_and_conserve_midnight_inventory() {
    let g = plain_grid(3, 100.0);
    let cars = platoon(vec![edge(&g, 0, 1)], [10, 11, 86_395, 86_396]);
    let mut ws = QueueWorkspace::new(&g);
    ws.successors = vec![Some((1, 5)), None, Some((3, 0)), None];
    for point_queues in [false, true] {
        ws.point_queues = point_queues;
        let q = run_spatial_fifo_queues_with_workspace(
            &g,
            &vec![10.0; g.num_edges()],
            &cars,
            1,
            false,
            false,
            None,
            &mut ws,
        )
        .unwrap();
        assert_eq!(q.arrival_s, [20, 35, NONE, NONE]);
        assert_eq!(q.departure_s, [10, 25, 86_395, NONE]);
        assert_eq!((q.completed_count, q.active_at_midnight), (2, 2));
    }
}

#[test]
fn entry_wait_counts_for_routing_but_not_for_link_times() {
    let g = plain_grid(3, 5.0);
    let e = edge(&g, 1, 2);
    let q = simulate(
        &g,
        &vec![10.0; g.num_edges()],
        &platoon(vec![e], vec![0; 30]),
        1,
        false,
    );
    let routing = q.routing_period_accum[e.as_usize()];
    let link = q.period_accum[e.as_usize()];
    assert_eq!((routing.count, link.count), (30, 30));
    assert!(routing.mean().unwrap() > link.mean().unwrap() + 5.0);
}

#[test]
fn freed_slot_reaches_the_upstream_end_after_the_backward_wave() {
    let mut g = plain_grid(4, 45.0);
    let (e0, e1, e2) = (edge(&g, 0, 1), edge(&g, 1, 2), edge(&g, 2, 3));
    g.edge_length_m[e2.as_usize()] = 5.0;
    let mut ff = vec![3.0; g.num_edges()];
    ff[e2.as_usize()] = 20.0;
    // The bottleneck fills, then the 45 m link behind it, then cars wait on the first link.
    let cars = platoon(vec![e0, e1, e2], vec![0; 40]);
    let mut ws = QueueWorkspace::new(&g);
    let q = run_spatial_fifo_queues_with_workspace(&g, &ff, &cars, 1, false, false, None, &mut ws)
        .unwrap();
    assert_eq!(q.completed_count, 40);
    assert!(ws.spill.wave_ms(e1.as_usize()) >= 3000);
    assert!(q.arrival_s.windows(2).all(|w| w[1] >= w[0]));
}

#[test]
fn buses_in_mixed_traffic_take_road_capacity() {
    let g = plain_grid(3, 100.0);
    let e = edge(&g, 3, 4);
    let cars = platoon(vec![e], vec![0; 40]);
    let ff = vec![10.0; g.num_edges()];
    let without = simulate(&g, &ff, &cars, 1, true);
    let mut ws = QueueWorkspace::new(&g);
    ws.point_queues = true;
    ws.transit_bus_pcu_by_period = vec![[0.0; NUM_ROUTING_PERIODS]; g.num_edges()];
    ws.transit_bus_pcu_by_period[e.as_usize()] = [0.12; NUM_ROUTING_PERIODS];
    let with =
        run_spatial_fifo_queues_with_workspace(&g, &ff, &cars, 1, false, false, None, &mut ws)
            .unwrap();
    assert!(with.arrival_s[39] > without.arrival_s[39] + 15);
}
