//! Import of timetables in the GTFS format (<https://gtfs.org/documentation/schedule/reference/>).

mod calendar;
mod feed;
#[cfg(test)]
mod tests;

use crate::error::TransitError;
use crate::line::LockState;
use crate::modes::TransitMode;
use crate::network::{NewLine, TransitNetwork};
use calendar::Calendar;
use core_types::{CityWorld, LonLat, MetersXY};
use feed::Feed;
use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::path::Path;

/// The busiest stop patterns are imported if a feed has more.
const MAX_PATTERNS: usize = 1_500;
const DAY_S: u32 = 86_400;

pub struct GtfsImport {
    pub network: TransitNetwork,
    /// Stop patterns that could not be placed on the streets of the city.
    pub skipped_patterns: usize,
}

struct Route {
    name: String,
    mode: TransitMode,
    /// Runs on tracks of its own on the surface instead of streets or tunnels.
    is_railway: bool,
    color: Option<[u8; 3]>,
}

struct Stop {
    name: String,
    xy: MetersXY,
    in_city: bool,
}

struct Trip {
    route: String,
    service: String,
    direction: u8,
    stops: Vec<StopTime>,
}

#[derive(Clone)]
struct StopTime {
    sequence: u32,
    stop: String,
    in_city: bool,
    /// Arrival and departure.
    time: Option<[u32; 2]>,
}

/// Route, direction and stops that several runs share.
type Pattern = (String, u8, Vec<String>);
/// Arrival and departure at each stop.
type Run = Vec<[u32; 2]>;

/// Mode for a GTFS route type, and whether it is a railway. Railways are treated like a metro on the
/// surface, as they do not use streets either.
fn parse_route_type(code: u16) -> Option<(TransitMode, bool)> {
    match code {
        0 | 900..=906 => Some((TransitMode::Tram, false)),
        1 | 400..=405 => Some((TransitMode::Metro, false)),
        2 | 100..=117 => Some((TransitMode::Metro, true)),
        3 | 11 | 200..=209 | 700..=716 | 800 => Some((TransitMode::Bus, false)),
        _ => None,
    }
}

fn parse_color(hex: &str) -> Option<[u8; 3]> {
    let hex = hex.trim_start_matches('#');
    let value = u32::from_str_radix(hex, 16)
        .ok()
        .filter(|_| hex.len() == 6)?;
    let [_, r, g, b] = value.to_be_bytes();
    Some([r, g, b])
}

/// Seconds since midnight. Hours above 23 belong to the following day.
fn parse_time(time: &str) -> Option<u32> {
    let mut parts = time.split(':').map(|part| part.trim().parse::<u32>().ok());
    let (h, m, s) = (parts.next()??, parts.next()??, parts.next()??);
    let valid = parts.next().is_none() && h < 48 && m < 60 && s < 60;
    valid.then_some(h * 3600 + m * 60 + s)
}

/// Imports the lines of a typical working day. Every stop pattern becomes a line in one direction
/// with its exact timetable. Trips that leave the city are cut at its border.
pub fn import_gtfs_zip(
    world: &CityWorld,
    path: &Path,
    lock_imported: bool,
) -> Result<GtfsImport, TransitError> {
    let mut feed = Feed::open(path)?;
    let calendar = Calendar::read(&mut feed)?;
    let stops = read_stops(&mut feed, world)?;
    let routes = read_routes(&mut feed)?;
    let trips = read_trips(&mut feed, &routes, &stops)?;

    let mut trips_per_service: BTreeMap<String, u32> = BTreeMap::new();
    for trip in trips.values() {
        if trip.stops.iter().filter(|s| s.in_city).count() >= 2 {
            *trips_per_service.entry(trip.service.clone()).or_default() += 1;
        }
    }
    let services = calendar.typical_day(&trips_per_service)?;

    let mut patterns: BTreeMap<Pattern, Vec<Run>> = BTreeMap::new();
    for mut trip in trips
        .into_values()
        .filter(|t| services.contains(&t.service))
    {
        trip.stops.sort_by_key(|s| s.sequence);
        // Before cutting, as the times that surround a gap may lie outside the city.
        if !fill_missing_times(&mut trip.stops, &stops) {
            continue;
        }
        for part in trip.stops.split(|s| !s.in_city) {
            if let Some((ids, run)) = timed_part(part) {
                let pattern = (trip.route.clone(), trip.direction, ids);
                patterns.entry(pattern).or_default().push(run);
            }
        }
    }
    let mut patterns: Vec<(Pattern, Vec<Run>)> = patterns.into_iter().collect();
    if patterns.len() > MAX_PATTERNS {
        patterns.sort_by_key(|(_, runs)| Reverse(runs.len()));
        patterns.truncate(MAX_PATTERNS);
        patterns.sort_by(|a, b| a.0.cmp(&b.0));
    }

    let mut network = TransitNetwork::default();
    let mut skipped_patterns = 0;
    for ((route, _, ids), runs) in patterns {
        let stops: Vec<&Stop> = ids.iter().map(|id| &stops[id]).collect();
        if !add_pattern(
            world,
            &mut network,
            &routes[&route],
            &stops,
            runs,
            lock_imported,
        ) {
            skipped_patterns += 1;
        }
    }
    if network.lines.is_empty() {
        return Err(TransitError::Gtfs("no usable trips in the city".into()));
    }
    network.rebuild_transfers();
    Ok(GtfsImport {
        network,
        skipped_patterns,
    })
}

/// All stops, as those outside the city help to estimate missing times.
fn read_stops(feed: &mut Feed, world: &CityWorld) -> Result<BTreeMap<String, Stop>, TransitError> {
    let mut stops = BTreeMap::new();
    feed.read("stops.txt", &["stop_id", "stop_lat", "stop_lon"], |row| {
        let at = row
            .parse::<f64>("stop_lon")
            .zip(row.parse::<f64>("stop_lat"));
        let at = at.filter(|(lon, lat)| lon.is_finite() && lat.is_finite());
        let (Some(id), Some((lon, lat))) = (row.get("stop_id"), at) else {
            return;
        };
        let at = LonLat::new(lon, lat);
        let stop = Stop {
            name: row.get("stop_name").unwrap_or(id).to_string(),
            xy: world.meta.proj.to_local(at),
            in_city: world.meta.buffered_bbox.contains(at),
        };
        stops.insert(id.to_string(), stop);
    })?;
    if stops.values().any(|s| s.in_city) {
        Ok(stops)
    } else {
        Err(TransitError::Gtfs(
            "none of the stops is in the city".into(),
        ))
    }
}

fn read_routes(feed: &mut Feed) -> Result<BTreeMap<String, Route>, TransitError> {
    let mut routes = BTreeMap::new();
    feed.read("routes.txt", &["route_id", "route_type"], |row| {
        let kind = row.parse("route_type").and_then(parse_route_type);
        let (Some(id), Some((mode, is_railway))) = (row.get("route_id"), kind) else {
            return;
        };
        let name = row.get("route_short_name").or(row.get("route_long_name"));
        let route = Route {
            name: name.unwrap_or(id).to_string(),
            mode,
            is_railway,
            color: row.get("route_color").and_then(parse_color),
        };
        routes.insert(id.to_string(), route);
    })?;
    Ok(routes)
}

fn read_trips(
    feed: &mut Feed,
    routes: &BTreeMap<String, Route>,
    stops: &BTreeMap<String, Stop>,
) -> Result<BTreeMap<String, Trip>, TransitError> {
    let mut trips = BTreeMap::new();
    feed.read("trips.txt", &["route_id", "trip_id"], |row| {
        let route = row.get("route_id").filter(|r| routes.contains_key(*r));
        let (Some(id), Some(route)) = (row.get("trip_id"), route) else {
            return;
        };
        let trip = Trip {
            route: route.to_string(),
            service: row.get("service_id").unwrap_or("default").to_string(),
            direction: u8::from(row.get("direction_id") == Some("1")),
            stops: Vec::new(),
        };
        trips.insert(id.to_string(), trip);
    })?;
    let columns = ["trip_id", "stop_id", "stop_sequence"];
    feed.read("stop_times.txt", &columns, |row| {
        let trip = row.get("trip_id").and_then(|id| trips.get_mut(id));
        let stop = row.get("stop_id").and_then(|id| Some((id, stops.get(id)?)));
        let (Some(trip), Some((id, stop)), Some(sequence)) =
            (trip, stop, row.parse("stop_sequence"))
        else {
            return;
        };
        let arrival = row.get("arrival_time").and_then(parse_time);
        let departure = row.get("departure_time").and_then(parse_time);
        let time = arrival.or(departure).zip(departure.or(arrival));
        trip.stops.push(StopTime {
            sequence,
            stop: id.to_string(),
            in_city: stop.in_city,
            time: time.map(|(arrival, departure)| [arrival, departure]),
        });
    })?;
    Ok(trips)
}

/// Estimates the times at stops without one from the distance to the stops around them. Returns
/// false if the trip has fewer than two times or runs backwards in time.
fn fill_missing_times(trip: &mut [StopTime], stops: &BTreeMap<String, Stop>) -> bool {
    let timed: Vec<usize> = (0..trip.len())
        .filter(|&i| trip[i].time.is_some())
        .collect();
    for pair in timed.windows(2) {
        let (first, last) = (pair[0], pair[1]);
        let (Some([_, start]), Some([end, _])) = (trip[first].time, trip[last].time) else {
            return false;
        };
        if end < start {
            return false;
        }
        let mut distance_m = vec![0.0];
        for stop in trip[first..=last].windows(2) {
            let leg_m = stops[&stop[0].stop].xy.distance_to(stops[&stop[1].stop].xy);
            distance_m.push(distance_m[distance_m.len() - 1] + leg_m.max(1.0));
        }
        let total_m = distance_m[last - first];
        for i in first + 1..last {
            let share = distance_m[i - first] / total_m;
            let time = start + (share * (end - start) as f32).round() as u32;
            trip[i].time = Some([time, time]);
        }
    }
    timed.len() >= 2
}

/// Stops and times of a part of a trip, without stops before the first and after the last time.
fn timed_part(part: &[StopTime]) -> Option<(Vec<String>, Run)> {
    let timed: Vec<(&String, [u32; 2])> = part
        .iter()
        .filter_map(|s| Some((&s.stop, s.time?)))
        .collect();
    let run: Run = timed.iter().map(|&(_, time)| time).collect();
    let in_order = run.iter().all(|t| t[0] <= t[1]) && run.windows(2).all(|w| w[0][1] <= w[1][0]);
    if run.len() < 2 || run[0][1] >= DAY_S || !in_order {
        return None;
    }
    Some((timed.into_iter().map(|(id, _)| id.clone()).collect(), run))
}

/// Median time between departures, without the breaks in service.
fn median_headway_s(departures: &[u32]) -> Option<u32> {
    let mut gaps: Vec<u32> = departures
        .windows(2)
        .map(|w| w[1] - w[0])
        .filter(|gap| (30..=7_200).contains(gap))
        .collect();
    gaps.sort_unstable();
    gaps.get(gaps.len() / 2).copied()
}

/// Returns false if the stops cannot be connected.
fn add_pattern(
    world: &CityWorld,
    network: &mut TransitNetwork,
    route: &Route,
    stops: &[&Stop],
    mut runs: Vec<Run>,
    lock: bool,
) -> bool {
    let points: Vec<MetersXY> = stops.iter().map(|s| s.xy).collect();
    let line = NewLine {
        name: route.name.clone(),
        mode: route.mode,
        waypoints: &points,
        dedicated_lane: false,
        tsp_enabled: route.mode == TransitMode::Tram,
        lock_state: if lock {
            LockState::ExistingLocked
        } else {
            LockState::ExistingEditable
        },
        color: route.color,
        both_directions: false,
        at_grade: route.is_railway,
    };
    if network.add_line(world, line).is_none() {
        return false;
    }
    let Some(line) = network.lines.last_mut() else {
        return false;
    };
    for (id, stop) in line.forward_stops.iter().zip(stops) {
        network.stops[id.as_usize()].name.clone_from(&stop.name);
    }
    runs.sort_by_key(|run| run[0][1]);
    let departures: Vec<u32> = runs.iter().map(|run| run[0][1]).collect();
    // Only shown in the editor. Everything else uses the timetable.
    if let Some(headway) = median_headway_s(&departures) {
        let headway = headway.max(route.mode.spec().min_headway_s);
        line.service.peak_headway_s = headway;
        line.service.offpeak_headway_s = headway;
    }
    line.service.night_headway_s = None;
    line.timetable = runs;
    true
}
