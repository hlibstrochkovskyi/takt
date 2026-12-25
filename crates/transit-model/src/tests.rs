use super::*;
use core_types::synthetic::{build_grid_city, build_river_city, build_steep_hill_city};
use core_types::{AccessMask, CityWorld, EdgeId, LineId, MetersXY, NodeId, RoadClass, StopId};

fn at(x: f32, y: f32) -> MetersXY {
    MetersXY::new(x, y)
}

/// Adds a line through the given points without a dedicated lane or signal priority.
fn draw(
    net: &mut TransitNetwork,
    city: &CityWorld,
    mode: TransitMode,
    points: &[MetersXY],
) -> LineId {
    let name = format!("{mode:?} {}", net.lines.len());
    net.add_line_from_waypoints(
        city,
        name,
        mode,
        points,
        false,
        false,
        LockState::Proposed,
        None,
    )
    .expect("the line can be drawn")
}

/// Adds an automatic line.
fn insert(
    net: &mut TransitNetwork,
    city: &CityWorld,
    line: &PrecomputedLineTemplate,
) -> Option<LineId> {
    let name = format!("{:?} {}", line.mode, net.lines.len());
    net.add_precomputed_line(
        city,
        name,
        line,
        false,
        false,
        LockState::Proposed,
        None,
        None,
    )
}

fn automatic(city: &CityWorld, mode: TransitMode, points: &[MetersXY]) -> PrecomputedLineTemplate {
    precompute_auto_spaced_line(city, mode, points, None, None).expect("there is a line")
}

fn has_issue(city: &CityWorld, net: &TransitNetwork, code: &str) -> bool {
    validate_transit_network(city, net)
        .issues
        .iter()
        .any(|i| i.code == code)
}

/// Closes an edge for everything but pedestrians.
fn close_for_vehicles(city: &mut CityWorld, edge: usize) {
    let graph = &mut city.graph;
    graph.edge_access[edge] = AccessMask::WALK;
    let twin = std::mem::replace(&mut graph.edge_twins[edge], EdgeId::INVALID);
    if twin != EdgeId::INVALID {
        graph.edge_twins[twin.as_usize()] = EdgeId::INVALID;
    }
}

/// Ends of an edge.
fn ends(city: &CityWorld, edge: usize) -> (MetersXY, MetersXY) {
    let position = |n: NodeId| city.graph.node_xy[n.as_usize()];
    (
        position(city.graph.edge_sources[edge]),
        position(city.graph.edge_targets[edge]),
    )
}

fn lowest_y(city: &CityWorld) -> f32 {
    city.graph
        .node_xy
        .iter()
        .map(|p| p.y)
        .fold(f32::INFINITY, f32::min)
}

#[test]
fn tunnels_go_deep_under_a_hill_to_keep_the_grade() {
    let hill = build_steep_hill_city();
    let stations = [at(-500.0, 0.0), at(0.0, 0.0), at(500.0, 0.0)];
    let profile = solve_metro_vertical_profile(&hill, &stations, None, &[]);
    assert!(profile.max_grade_pct <= 4.05, "{}", profile.max_grade_pct);
    assert!(profile.max_depth_m > 30.0, "{}", profile.max_depth_m);
    let access = |station: usize| profile.stations[station].vertical_access_s;
    assert!(access(1) > access(0) + 30.0);
}

#[test]
fn tunnels_keep_their_distance_from_a_riverbed() {
    let river = build_river_city();
    let profile =
        solve_metro_vertical_profile(&river, &[at(-400.0, 0.0), at(400.0, 0.0)], None, &[]);
    assert!(profile.water_crossing_length_m >= 120.0);
    let under_water = profile.samples.iter().filter(|s| s.under_water);
    let shallowest = under_water.map(|s| s.depth_m).fold(f32::INFINITY, f32::min);
    assert!(shallowest >= 21.5, "{shallowest}");
}

#[test]
fn trams_cannot_climb_a_steep_street() {
    let hill = build_steep_hill_city();
    let mut net = TransitNetwork::default();
    draw(
        &mut net,
        &hill,
        TransitMode::Tram,
        &[at(-400.0, 0.0), at(0.0, 0.0)],
    );
    assert!(has_issue(&hill, &net, "SURFACE_GRADE_EXCEEDED"));
}

#[test]
fn crossing_tunnels_are_built_at_different_depths() {
    let city = build_grid_city(10, 300.0);
    let west_east = [at(-900.0, 0.0), at(0.0, 0.0), at(900.0, 0.0)];
    let south_north = [at(0.0, -900.0), at(0.0, 0.0), at(0.0, 900.0)];
    let mut with_interchange = TransitNetwork::default();
    draw(&mut with_interchange, &city, TransitMode::Metro, &west_east);
    draw(
        &mut with_interchange,
        &city,
        TransitMode::Metro,
        &south_north,
    );
    assert!(!has_issue(&city, &with_interchange, "METRO_VERTICAL_CLASH"));
    assert!(with_interchange
        .transfers
        .iter()
        .any(|t| t.is_metro_interchange));

    let mut between_stations = TransitNetwork::default();
    draw(
        &mut between_stations,
        &city,
        TransitMode::Metro,
        &[at(-1000.0, 0.0), at(1000.0, 0.0)],
    );
    draw(
        &mut between_stations,
        &city,
        TransitMode::Metro,
        &[at(0.0, -1000.0), at(0.0, 1000.0)],
    );
    assert!(!has_issue(&city, &between_stations, "METRO_VERTICAL_CLASH"));

    for line in &mut between_stations.lines {
        let profile = line.metro_profile.as_mut().unwrap();
        profile.samples.iter_mut().for_each(|s| s.tunnel_z_m = 80.0);
    }
    assert!(has_issue(&city, &between_stations, "METRO_VERTICAL_CLASH"));
}

#[test]
fn parallel_tunnels_are_built_at_different_depths() {
    let city = build_grid_city(12, 300.0);
    let mut net = TransitNetwork::default();
    // The stations are 400 m apart, so the distance does not come from an interchange.
    for (x, y) in [(1200.0, 0.0), (800.0, 5.0)] {
        let line = automatic(&city, TransitMode::Metro, &[at(-x, y), at(x, y)]);
        insert(&mut net, &city, &line).unwrap();
    }
    let samples = |line: usize| &net.lines[line].metro_profile.as_ref().unwrap().samples;
    assert!(!samples(1).is_empty());
    for lower in samples(1) {
        let distance = |s: &ProfileSample| (s.x - lower.x).abs();
        let upper = samples(0)
            .iter()
            .min_by(|a, b| distance(a).total_cmp(&distance(b)))
            .unwrap();
        assert!(upper.tunnel_z_m - lower.tunnel_z_m >= 8.49);
    }
}

#[test]
fn a_right_angle_between_close_stations_is_too_tight_for_a_metro() {
    let city = build_grid_city(10, 300.0);
    let mut net = TransitNetwork::default();
    draw(
        &mut net,
        &city,
        TransitMode::Metro,
        &[at(-300.0, 0.0), at(0.0, 0.0), at(0.0, 300.0)],
    );
    assert!(has_issue(&city, &net, "METRO_SHARP_CURVE"));
}

#[test]
fn an_inconsistent_line_is_refused_and_leaves_the_network_unchanged() {
    let city = build_grid_city(12, 300.0);
    let mut line = automatic(
        &city,
        TransitMode::Metro,
        &[at(-1200.0, 0.0), at(1200.0, 0.0)],
    );
    line.stop_nodes.pop();
    let mut net = TransitNetwork::default();
    assert!(insert(&mut net, &city, &line).is_none());
    assert!(net.stops.is_empty() && net.lines.is_empty());
}

#[test]
fn a_detour_on_the_way_back_costs_time_and_vehicles() {
    let mut city = build_grid_city(6, 400.0);
    // Vehicles cannot go west on the southernmost street.
    let y = lowest_y(&city);
    for edge in 0..city.graph.num_edges() {
        let (from, to) = ends(&city, edge);
        if from.y.max(to.y) < y + 1.0 && to.x < from.x {
            close_for_vehicles(&mut city, edge);
        }
    }
    let points = [at(-1000.0, y), at(1000.0, y)];
    assert!(precompute_auto_spaced_line(&city, TransitMode::Bus, &points, None, None).is_none());

    let mut net = TransitNetwork::default();
    draw(&mut net, &city, TransitMode::Bus, &points);
    let line = &mut net.lines[0];
    line.service.peak_headway_s = 90;
    assert_eq!(line.one_way_length_m(&city, &net.stops), 2000.0);
    assert_eq!(line.round_trip_length_m(&city, &net.stops), 4800.0);
    let round_trip_s = line.round_trip_free_flow_time_s(&city, &net.stops);
    let doubled_s = 2.0 * line.free_flow_one_way_time_s(&city, &net.stops);
    assert!(round_trip_s > doubled_s);
    let (_, fleet) = line.fleet_requirement_from_round_trip(round_trip_s);
    assert!(fleet > line.fleet_requirement_from_round_trip(doubled_s).1);

    let depot = net.add_depot_raw(
        &city,
        "Depot".into(),
        TransitMode::Bus,
        points[0],
        fleet - 1,
        true,
    );
    net.lines[0].depot_id = Some(depot);
    assert!(has_issue(&city, &net, "DEPOT_OVER_CAPACITY"));
    net.depots[0].capacity_vehicles = fleet;
    assert!(!has_issue(&city, &net, "DEPOT_OVER_CAPACITY"));
}

#[test]
fn drawn_and_automatic_lines_get_park_and_ride_at_the_outer_terminus() {
    let city = build_grid_city(11, 400.0);
    let points = [at(0.0, 0.0), at(1600.0, 0.0), at(2000.0, 0.0)];
    let mut net = TransitNetwork {
        park_and_ride_enabled: true,
        ..Default::default()
    };
    draw(&mut net, &city, TransitMode::Metro, &points);
    insert(
        &mut net,
        &city,
        &automatic(&city, TransitMode::Metro, &points),
    )
    .unwrap();

    let car_parks = |net: &TransitNetwork| {
        net.stops
            .iter()
            .map(|s| s.is_park_and_ride)
            .collect::<Vec<_>>()
    };
    let original = car_parks(&net);
    assert_eq!(original[..3], [false, false, true]);
    assert_eq!(original.iter().filter(|&&p| p).count(), 2);
    net.park_and_ride_enabled = false;
    net.sync_park_and_ride_stops(points[0]);
    assert!(!car_parks(&net).contains(&true));
    net.park_and_ride_enabled = true;
    net.sync_park_and_ride_stops(points[0]);
    assert_eq!(car_parks(&net), original);
}

#[test]
fn a_bus_uses_both_carriageways_of_a_divided_boulevard() {
    // Two neighbouring streets form the boulevard: one leads east and the other one west.
    let mut city = build_grid_city(8, 120.0);
    let eastbound = lowest_y(&city) + 240.0;
    let westbound = eastbound + 120.0;
    for edge in 0..city.graph.num_edges() {
        let (from, to) = ends(&city, edge);
        let on = |y: f32| (from.y - y).abs() < 1.0 && (to.y - y).abs() < 1.0;
        if (on(eastbound) && to.x < from.x) || (on(westbound) && to.x > from.x) {
            close_for_vehicles(&mut city, edge);
        }
    }
    let line = automatic(
        &city,
        TransitMode::Bus,
        &[at(-420.0, eastbound), at(420.0, eastbound)],
    );
    assert!(line.reverse_stop_nodes.len() >= 2);

    let mut net = TransitNetwork::default();
    let id = insert(&mut net, &city, &line).unwrap();
    let depot = net.add_depot_raw(
        &city,
        "Depot".into(),
        TransitMode::Bus,
        at(-420.0, eastbound),
        50,
        false,
    );
    net.lines[id.as_usize()].depot_id = Some(depot);
    let report = validate_transit_network(&city, &net);
    assert_eq!(report.error_count, 0, "{:?}", report.issues);
}

#[test]
fn drawn_stops_stay_on_their_street_although_a_main_road_is_near() {
    let mut city = build_grid_city(6, 100.0);
    let main_road = lowest_y(&city);
    for edge in 0..city.graph.num_edges() {
        let (from, to) = ends(&city, edge);
        let on_main_road = from.y.max(to.y) < main_road + 1.0;
        city.graph.edge_road_class[edge] = if on_main_road {
            RoadClass::Primary
        } else {
            RoadClass::Residential
        };
    }
    let street = main_road + 200.0;
    let mut net = TransitNetwork::default();
    draw(
        &mut net,
        &city,
        TransitMode::Bus,
        &[at(-250.0, street), at(50.0, street)],
    );
    for stop in &net.stops {
        let y = city.graph.node_xy[stop.snapped_node.as_usize()].y;
        assert!((y - street).abs() < 5.0, "{y}");
    }
}

#[test]
fn a_timetable_with_too_many_stops_is_cut() {
    let city = build_grid_city(6, 100.0);
    let mut net = TransitNetwork::default();
    let id = draw(
        &mut net,
        &city,
        TransitMode::Bus,
        &[at(-250.0, -50.0), at(50.0, -50.0)],
    );
    let line = &mut net.lines[id.as_usize()];
    line.timetable
        .push(vec![[100, 100], [200, 200], [300, 300]]);
    assert_eq!(
        line.direction_times_s(&city, &net.stops, false, |_| 0.0)
            .len(),
        2
    );
}

#[test]
fn automatic_lines_start_at_the_first_point() {
    let city = build_grid_city(6, 300.0);
    let points = [at(0.0, 0.0), at(150.0, 0.0), at(1000.0, 0.0)];
    let line = automatic(&city, TransitMode::Metro, &points);
    assert!(
        line.stop_xy[0].distance_to(points[0]) < 1.0,
        "{:?}",
        line.stop_xy
    );
}

#[test]
fn close_stops_on_the_way_back_are_reported() {
    let city = build_grid_city(6, 300.0);
    let mut net = TransitNetwork::default();
    let id = draw(
        &mut net,
        &city,
        TransitMode::Bus,
        &[city.graph.node_xy[0], city.graph.node_xy[3]],
    );
    let first = net.lines[id.as_usize()].reverse_stops[0];
    let mut close = net.stops[first.as_usize()].clone();
    close.id = StopId::new(net.stops.len() as u32);
    close.xy.x -= 80.0;
    net.lines[id.as_usize()].reverse_stops.insert(1, close.id);
    net.stops.push(close);
    let report = validate_transit_network(&city, &net);
    let is_reported =
        |i: &EngineeringIssue| i.code == "STATIONS_TOO_CLOSE" && i.message.contains("(inbound)");
    assert!(report.issues.iter().any(is_reported), "{:?}", report.issues);
}

#[test]
fn lines_of_one_mode_get_different_colors() {
    let city = build_grid_city(6, 300.0);
    let points = [city.graph.node_xy[0], city.graph.node_xy[4]];
    let mut net = TransitNetwork::default();
    for _ in 0..4 {
        draw(&mut net, &city, TransitMode::Bus, &points);
    }
    let colors: Vec<[u8; 3]> = net.lines.iter().map(|l| l.color).collect();
    assert_eq!(colors, TransitMode::Bus.color_palette()[..4]);

    // The color of a deleted line is free again.
    net.lines.remove(0);
    draw(&mut net, &city, TransitMode::Bus, &points);
    assert_eq!(net.lines.last().unwrap().color, colors[0]);
    draw(&mut net, &city, TransitMode::Brt, &points);
    assert_eq!(
        net.lines.last().unwrap().color,
        TransitMode::Brt.default_color()
    );
}
