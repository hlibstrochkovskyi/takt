use super::*;
use core_types::synthetic::build_grid_city;
use std::io::Write;
use std::sync::atomic::{AtomicU32, Ordering};

const STOP_TIMES: &str = "trip_id,stop_id,stop_sequence,arrival_time,departure_time\n";
const TRIPS: &str = "route_id,service_id,trip_id,direction_id\n";
const CALENDAR: &str =
    "service_id,monday,tuesday,wednesday,thursday,friday,saturday,sunday,start_date,end_date\n";

/// Imports a feed made of the given files.
fn import(city: &CityWorld, files: &[(&str, String)]) -> Result<GtfsImport, TransitError> {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!("takt-gtfs-{}-{id}.zip", std::process::id()));
    let mut zip = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
    for (name, text) in files {
        zip.start_file(*name, zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(text.as_bytes()).unwrap();
    }
    zip.finish().unwrap();
    let result = import_gtfs_zip(city, &path, true);
    std::fs::remove_file(path).unwrap();
    result
}

/// `stops.txt` with stops at the given places.
fn stops(city: &CityWorld, places: &[(&str, MetersXY)]) -> (&'static str, String) {
    let mut text = String::from("stop_id,stop_lat,stop_lon\n");
    for (id, xy) in places {
        let at = city.meta.proj.to_lon_lat(*xy);
        text.push_str(&format!("{id},{},{}\n", at.lat, at.lon));
    }
    ("stops.txt", text)
}

fn nodes(city: &CityWorld, ids: &[&'static str]) -> (&'static str, String) {
    let at = |id: &str| city.graph.node_xy[id.parse::<usize>().unwrap()];
    let places: Vec<_> = ids.iter().map(|&id| (id, at(id))).collect();
    stops(city, &places)
}

#[test]
fn runs_keep_their_times_in_one_direction() {
    let city = build_grid_city(6, 500.0);
    let files = [
        ("routes.txt", "route_id,route_type\nA,3\n".into()),
        nodes(&city, &["0", "2", "5"]),
        ("trips.txt", format!("{TRIPS}A,D,T1,0\nA,D,T2,0\n")),
        (
            "stop_times.txt",
            format!(
                "{STOP_TIMES}\
                 T1,0,1,07:00:00,07:00:00\nT1,2,2,07:03:00,07:04:00\nT1,5,3,07:08:00,07:08:00\n\
                 T2,0,1,09:00:00,09:00:00\nT2,2,2,09:13:00,09:14:00\nT2,5,3,09:28:00,09:28:00\n"
            ),
        ),
    ];
    let net = import(&city, &files).unwrap().network;
    net.check_consistency(&city).unwrap();
    let [line] = &net.lines[..] else {
        panic!("{} lines", net.lines.len())
    };
    assert!(line.reverse_stops.is_empty() && line.reverse_edges.is_empty());
    assert_eq!(line.timetable.len(), 2);
    assert_eq!(
        line.timetable[0],
        [[25_200; 2], [25_380, 25_440], [25_680; 2]]
    );
    assert_eq!(line.timetable[1][2][0] - line.timetable[1][0][1], 1_680);
}

#[test]
fn all_services_of_a_working_day_are_imported_and_gaps_are_filled() {
    let city = build_grid_city(6, 300.0);
    let files = [
        (
            "calendar.txt",
            format!(
                "\u{feff}{CALENDAR}OP1,1,1,1,1,1,0,0,20260101,20261231\n\
                 OP2,1,1,1,1,1,0,0,20260101,20261231\nSUN,0,0,0,0,0,0,1,20260101,20261231\n"
            ),
        ),
        (
            "routes.txt",
            "route_id,route_type\nR1,3\nR2,3\nR3,3\n".into(),
        ),
        nodes(&city, &["0", "2", "4"]),
        (
            "trips.txt",
            format!("{TRIPS}R1,OP1,T1,0\nR2,OP2,T2,0\nR3,SUN,T3,0\n"),
        ),
        (
            "stop_times.txt",
            format!(
                "{STOP_TIMES}T1,0,1,08:00:00,08:00:00\nT1,2,2,,\nT1,4,3,08:10:00,08:10:00\n\
                 T2,0,1,08:05:00,08:05:00\nT2,4,2,08:15:00,08:15:00\n\
                 T3,0,1,09:00:00,09:00:00\nT3,4,2,09:10:00,09:10:00\n"
            ),
        ),
    ];
    let net = import(&city, &files).unwrap().network;
    let names: Vec<&str> = net.lines.iter().map(|l| l.name.as_str()).collect();
    assert_eq!(names, ["R1", "R2"]);
    assert_eq!(net.lines[0].timetable[0][1], [29_100; 2]);
}

#[test]
fn cancelled_services_are_not_imported() {
    let city = build_grid_city(6, 300.0);
    let files = [
        (
            "calendar.txt",
            format!("{CALENDAR}S1,1,1,1,1,1,1,1,20260105,20260105\n"),
        ),
        (
            "calendar_dates.txt",
            "service_id,date,exception_type\nS1,20260105,2\n".into(),
        ),
        ("routes.txt", "route_id,route_type\nR1,3\n".into()),
        nodes(&city, &["1", "3"]),
        ("trips.txt", format!("{TRIPS}R1,S1,T1,0\n")),
        (
            "stop_times.txt",
            format!("{STOP_TIMES}T1,1,1,08:00:00,08:00:00\nT1,3,2,08:05:00,08:05:00\n"),
        ),
    ];
    assert!(import(&city, &files).is_err());
}

#[test]
fn trips_are_cut_at_the_border_and_the_headway_stays_feasible() {
    let city = build_grid_city(6, 300.0);
    let at = |i: usize, dx: f32| {
        let xy = city.graph.node_xy[i];
        MetersXY::new(xy.x + dx, xy.y)
    };
    let mut times = String::from(STOP_TIMES);
    for (trip, minute) in [("TR1", 0), ("TR2", 1)] {
        times.push_str(&format!(
            "{trip},O1,1,08:0{minute}:00,\n{trip},I1,2,,\n{trip},I2,3,,\n{trip},O2,4,08:2{minute}:00,\n"
        ));
    }
    let files = [
        ("routes.txt", "route_id,route_type\nT1,0\n".into()),
        stops(
            &city,
            &[
                ("O1", at(0, -5_000.0)),
                ("I1", at(1, 0.0)),
                ("I2", at(3, 0.0)),
                ("O2", at(5, 5_000.0)),
            ],
        ),
        ("trips.txt", format!("{TRIPS}T1,WK,TR1,0\nT1,WK,TR2,0\n")),
        ("stop_times.txt", times),
    ];
    let net = import(&city, &files).unwrap().network;
    assert_eq!(net.lines.len(), 1);
    assert_eq!(net.lines[0].forward_stops.len(), 2);
    assert_eq!(net.lines[0].timetable.len(), 2);
    let report = crate::validate_transit_network(&city, &net);
    assert!(!report
        .issues
        .iter()
        .any(|i| i.code == "HEADWAY_BELOW_SIGNAL_LIMIT"));
}

#[test]
fn railways_keep_off_the_streets_and_out_of_tunnels() {
    let city = build_grid_city(6, 500.0);
    let files = [
        ("routes.txt", "route_id,route_type\nS3,109\n".into()),
        nodes(&city, &["0", "35"]),
        ("trips.txt", format!("{TRIPS}S3,D,T1,0\n")),
        (
            "stop_times.txt",
            format!("{STOP_TIMES}T1,0,1,07:00:00,07:00:00\nT1,35,2,07:04:00,07:04:00\n"),
        ),
    ];
    let net = import(&city, &files).unwrap().network;
    net.check_consistency(&city).unwrap();
    let line = &net.lines[0];
    assert!(line.forward_edges.is_empty() && line.metro_profile.is_none());
    assert!(net.stops.iter().all(|stop| stop.depth_m() == 0.0));
}
