use super::*;
use core_types::synthetic::build_grid_city;
use transit_model::{LockState, TransferLink, TransitMode};

fn at(x: f32, y: f32) -> MetersXY {
    MetersXY::new(x, y)
}

fn add_line(
    net: &mut TransitNetwork,
    city: &CityWorld,
    mode: TransitMode,
    headway_s: u32,
    points: &[MetersXY],
) {
    let line = net
        .add_line_from_waypoints(
            city,
            format!("L{}", net.lines.len()),
            mode,
            points,
            false,
            false,
            LockState::Proposed,
            None,
        )
        .unwrap();
    net.lines[line.as_usize()].service.peak_headway_s = headway_s;
}

fn journey(
    net: &TransitNetwork,
    city: &CityWorld,
    objective: RaptorObjective,
    from: MetersXY,
    to: MetersXY,
) -> TransitJourney {
    let rn = RaptorNetwork::build(city, net, &[]);
    let found = rn.query_from(from, 8 * 3600, objective);
    rn.journey_to(&found, to).unwrap()
}

#[test]
fn parallel_lines_share_passengers_by_frequency_and_exclude_a_slow_detour() {
    let city = build_grid_city(6, 400.0);
    let (a, b) = (at(-800.0, 0.0), at(800.0, 0.0));
    let mut net = TransitNetwork::default();
    add_line(&mut net, &city, TransitMode::Bus, 300, &[a, b]);
    add_line(&mut net, &city, TransitMode::Bus, 600, &[a, b]);
    add_line(
        &mut net,
        &city,
        TransitMode::Bus,
        300,
        &[a, at(0.0, 1200.0), b],
    );

    let j = journey(&net, &city, RaptorObjective::Generalized, a, b);
    assert!(j.parallel_lines);
    assert_eq!(j.transfers(), 0);
    let mut shares = j.line_shares().to_vec();
    shares.sort_by(f32::total_cmp);
    assert_eq!(shares.len(), 2);
    assert!((shares[0] - 1.0 / 3.0).abs() < 0.02, "{shares:?}");

    let first = j.legs()[0].route_idx;
    let taken = (0..3000).filter(|&trip| j.realize(42, trip).legs()[0].route_idx == first);
    let share = taken.count() as f32 / 3000.0;
    assert!((share - j.line_shares()[0]).abs() < 0.025);

    let fastest = journey(&net, &city, RaptorObjective::Clock, a, b);
    assert!(fastest.total_clock_s <= j.total_clock_s + 1e-3);
}

#[test]
fn additional_service_never_makes_the_journey_longer() {
    let city = build_grid_city(8, 300.0);
    let (a, b) = (at(-600.0, 0.0), at(600.0, 0.0));
    let mut net = TransitNetwork::default();
    let mut last = f32::INFINITY;
    for lines in 1..=4 {
        add_line(&mut net, &city, TransitMode::Bus, 600, &[a, b]);
        let j = journey(&net, &city, RaptorObjective::Clock, a, b);
        assert_eq!(j.legs().len(), lines);
        for share in j.line_shares() {
            assert!((share - 1.0 / lines as f32).abs() < 0.01);
        }
        assert!(j.total_clock_s < last);
        last = j.total_clock_s;
    }
    let nearby = [at(-600.0, 300.0), at(600.0, 300.0)];
    add_line(&mut net, &city, TransitMode::Metro, 600, &nearby);
    let j = journey(&net, &city, RaptorObjective::Clock, a, b);
    assert!(j.total_clock_s <= last + 1e-3);
}

#[test]
fn transfers_without_walking_time_cannot_form_a_cycle() {
    let city = build_grid_city(8, 500.0);
    let mut net = TransitNetwork::default();
    for y in [0.0, 40.0] {
        let points = [at(-1200.0, y), at(0.0, y), at(1200.0, y)];
        add_line(&mut net, &city, TransitMode::Metro, 300, &points);
    }
    for (from, to) in [(1, 4), (4, 1)] {
        net.transfers.push(TransferLink {
            from_stop: StopId::new(from),
            to_stop: StopId::new(to),
            walk_time_s: 0.0,
            is_metro_interchange: true,
        });
    }
    let (from, to) = (at(-1200.0, 0.0), at(1200.0, 40.0));
    let cheapest = journey(&net, &city, RaptorObjective::Generalized, from, to);
    let fastest = journey(&net, &city, RaptorObjective::Clock, from, to);
    assert!(!cheapest.legs().is_empty());
    assert!(fastest.total_clock_s <= cheapest.total_clock_s + 1e-3);
}

#[test]
fn boarding_uses_actual_run_including_wait_and_intermediate_dwell() {
    let city = build_grid_city(8, 500.);
    let mut net = TransitNetwork::default();
    let points = [0, 3, 7].map(|i| city.graph.node_xy[i]);
    net.add_line_from_waypoints(
        &city,
        "B".into(),
        TransitMode::Bus,
        &points,
        false,
        false,
        LockState::ExistingLocked,
        None,
    )
    .unwrap();
    let line = &mut net.lines[0];
    line.reverse_stops.clear();
    line.reverse_edges.clear();
    line.timetable = vec![
        vec![[25200, 25200], [25380, 25440], [25680, 25680]],
        vec![[32400, 32400], [33180, 33240], [34080, 34080]],
    ];
    let rn = RaptorNetwork::build(&city, &net, &[]);
    assert_eq!(rn.routes.len(), 1);
    assert_eq!(rn.routes[0].departures_in_period(1), 2.);
    assert_eq!(rn.routes[0].departures_in_period(2), 0.);
    for (depart, expected) in [(25100, 580.), (25300, 8780.), (32300, 1780.)] {
        let result = rn.query_from(points[0], depart, RaptorObjective::Generalized);
        assert_eq!(result.arrival_clock_s(2), expected);
    }
    let late = rn.query_from(points[0], 32500, RaptorObjective::Generalized);
    assert!(!late.arrival_clock_s(2).is_finite());
    let reverse = rn.query_from(points[2], 25000, RaptorObjective::Generalized);
    assert!(!reverse.arrival_clock_s(0).is_finite());
}

#[test]
fn boarding_at_intermediate_stop_accounts_for_onboard_dwell_and_ignores_post_midnight_runs() {
    let city = build_grid_city(8, 300.);
    let mut net = TransitNetwork::default();
    let points = [0, 1, 5].map(|i| city.graph.node_xy[i]);
    net.add_line_from_waypoints(
        &city,
        "B".into(),
        TransitMode::Bus,
        &points,
        false,
        false,
        LockState::ExistingLocked,
        None,
    )
    .unwrap();
    let line = &mut net.lines[0];
    line.reverse_stops.clear();
    line.reverse_edges.clear();
    // Run 0 departs stop 0 at 07:00, arrives stop 1 at 07:01, dwells 600s until 07:11, arrives stop 2 at 07:16.
    // Run 1 overtakes during that dwell: departs stop 1 at 07:02 and arrives stop 2 at 07:05.
    // Run 2 departs after midnight (24:30) and must not inflate period-5 capacity.
    line.timetable = vec![
        vec![[25200, 25200], [25260, 25860], [26160, 26160]],
        vec![[25140, 25140], [25320, 25320], [25500, 25500]],
        vec![[88200, 88200], [88300, 88300], [88600, 88600]],
    ];
    let rn = RaptorNetwork::build(&city, &net, &[]);
    let p1_deps: f32 = rn.routes.iter().map(|r| r.departures_in_period(1)).sum();
    let p5_deps: f32 = rn.routes.iter().map(|r| r.departures_in_period(5)).sum();
    assert_eq!(p1_deps, 2.);
    assert_eq!(p5_deps, 0.);

    // Two thirds of the way to stop 1, at 06:56:50. Walking back to stop 0 catches run 0 at 07:00,
    // walking on to stop 1 catches run 1 at 07:02, which arrives 11 minutes earlier. The search
    // must not discard it because run 0 reaches stop 1 before run 1 leaves.
    let origin = MetersXY::new(
        (points[0].x + points[1].x * 2.0) / 3.0,
        (points[0].y + points[1].y * 2.0) / 3.0,
    );
    let res = rn.query_from(origin, 25010, RaptorObjective::Generalized);
    assert!(
        (res.arrival_clock_s(2) - 490.0).abs() < 1e-3,
        "expected overtaking Run 1 arrival in 490s, got {}",
        res.arrival_clock_s(2)
    );
    let j = rn.journey_to(&res, points[2]).unwrap();
    assert_eq!(j.legs().len(), 1);
    assert_eq!(j.legs()[0].board_pos, 1);
    assert!(j.legs()[0].run_idx.is_some());
}

#[test]
fn raptor_selects_faster_overtaking_express_over_earlier_local() {
    let city = build_grid_city(6, 400.);
    let mut net = TransitNetwork::default();
    let points = [0, 4].map(|i| city.graph.node_xy[i]);
    net.add_line_from_waypoints(
        &city,
        "E".into(),
        TransitMode::Bus,
        &points,
        false,
        false,
        LockState::ExistingLocked,
        None,
    )
    .unwrap();
    let line = &mut net.lines[0];
    line.reverse_stops.clear();
    line.reverse_edges.clear();
    // Local departs 07:00 -> arrives 07:30; Express departs 07:05 -> arrives 07:15
    line.timetable = vec![
        vec![[25200, 25200], [27000, 27000]],
        vec![[25500, 25500], [26100, 26100]],
    ];
    let rn = RaptorNetwork::build(&city, &net, &[]);
    assert_eq!(
        rn.routes.len(),
        2,
        "overtaking runs must split into 2 FIFO groups"
    );
    // Ready at 06:59 (25140s): Express arrives at 07:15 (960s total), beating Local at 07:30 (1860s)
    let res = rn.query_from(points[0], 25140, RaptorObjective::Clock);
    assert!(
        (res.arrival_clock_s(1) - 960.0).abs() < 1e-3,
        "expected Express arrival in 960s, got {}",
        res.arrival_clock_s(1)
    );
    let j = rn.journey_to(&res, points[1]).unwrap();
    assert_eq!(j.legs().len(), 1);
    assert!(j.legs()[0].run_idx.is_some());
}

#[test]
fn raptor_prefers_less_crowded_later_scheduled_run_for_generalized_objective() {
    let city = build_grid_city(6, 400.);
    let mut net = TransitNetwork::default();
    let points = [0, 4].map(|i| city.graph.node_xy[i]);
    net.add_line_from_waypoints(
        &city,
        "C".into(),
        TransitMode::Bus,
        &points,
        false,
        false,
        LockState::ExistingLocked,
        None,
    )
    .unwrap();
    let line = &mut net.lines[0];
    line.reverse_stops.clear();
    line.reverse_edges.clear();
    // Two 20-minute runs departing 1 minute apart (07:00 and 07:01), zero denied wait on both.
    line.timetable = vec![
        vec![[25200, 25200], [26400, 26400]],
        vec![[25260, 25260], [26460, 26460]],
    ];
    let mut rn = RaptorNetwork::build(&city, &net, &[]);
    assert_eq!(rn.routes.len(), 1);
    // Run 0 is crowded (1.15x generalized in-vehicle discomfort -> +180s > 1.5 * 60s = 90s wait)
    rn.routes[0].run_crowd_mult[0][0] = 1.15;
    rn.routes[0].run_crowd_mult[1][0] = 1.0;

    // Depart at 06:59:30 (25170s) so after 15s platform access (ready=25185s) BOTH 07:00 and 07:01 are catchable!
    // Generalized routing must pick uncrowded Run 1 instead of prematurely breaking on Run 0!
    let res_gen = rn.query_from(points[0], 25170, RaptorObjective::Generalized);
    let j_gen = rn.journey_to(&res_gen, points[1]).unwrap();
    assert_eq!(
        j_gen.legs()[0].run_idx,
        Some(1),
        "Generalized RAPTOR must choose uncrowded Run 1 (gen={:.1}s), got run {:?}",
        j_gen.total_generalized_s,
        j_gen.legs()[0].run_idx
    );

    // Clock-only routing still picks the earliest arrival (Run 0)
    let res_clk = rn.query_from(points[0], 25170, RaptorObjective::Clock);
    let j_clk = rn.journey_to(&res_clk, points[1]).unwrap();
    assert_eq!(j_clk.legs()[0].run_idx, Some(0));
}
