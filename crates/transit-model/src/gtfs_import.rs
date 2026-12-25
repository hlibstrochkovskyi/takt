use crate::error::TransitError;
use crate::modes::TransitMode;
use crate::network::{LockState, TransitNetwork};
use core_types::{CityWorld, LonLat, MetersXY};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::Read;
use std::path::Path;
use zip::ZipArchive;

/// Strict memory-safety limits to prevent ZIP-bomb / OOM attacks on untrusted GTFS archives.
const MAX_ZIP_ENTRIES: usize = 256;
const MAX_ENTRY_DECOMPRESSED_BYTES: u64 = 128 * 1024 * 1024; // 128 MiB per CSV
const MAX_TOTAL_DECOMPRESSED_BYTES: u64 = 256 * 1024 * 1024; // 256 MiB total
const MAX_IMPORTED_ROUTES: usize = 1_500;

fn parse_gtfs_route_type(raw: u16) -> Option<TransitMode> {
    match raw {
        // Tram / Light Rail + Surface Commuter Rail (surface alignment, never forced into deep TBM!)
        0 | 2 | 100..=117 | 900..=906 => Some(TransitMode::Tram),
        // Underground Metro / Subway
        1 | 400..=402 => Some(TransitMode::Metro),
        // Bus & Trolleybus
        3 | 11 | 700..=716 | 800 => Some(TransitMode::Bus),
        _ => None,
    }
}

fn parse_hex_color(raw: &str) -> Option<[u8; 3]> {
    let s = raw.trim().trim_start_matches('#');
    if s.len() != 6 || !s.is_ascii() {
        return None;
    }
    let r = u8::from_str_radix(&s[0..2], 16).ok()?;
    let g = u8::from_str_radix(&s[2..4], 16).ok()?;
    let b = u8::from_str_radix(&s[4..6], 16).ok()?;
    Some([r, g, b])
}

fn parse_gtfs_time_s(raw: &str) -> Option<u32> {
    let mut parts = raw.trim().split(':');
    let h: u32 = parts.next()?.parse().ok()?;
    let m: u32 = parts.next()?.parse().ok()?;
    let s: u32 = parts.next()?.parse().ok()?;
    if parts.next().is_some() || h >= 48 || m >= 60 || s >= 60 {
        return None;
    }
    h.checked_mul(3600)?
        .checked_add(m.checked_mul(60)?)?
        .checked_add(s)
}

/// Streams a single ZIP entry into memory with strict actual-byte decompression caps
/// (never trusts the ZIP header's declared uncompressed size).
fn read_bounded_zip_bytes(
    archive: &mut ZipArchive<File>,
    name: &str,
    total_read: &mut u64,
) -> Result<Option<Vec<u8>>, TransitError> {
    match archive.by_name(name) {
        Ok(f) => {
            let remaining_total = MAX_TOTAL_DECOMPRESSED_BYTES.saturating_sub(*total_read);
            let cap = MAX_ENTRY_DECOMPRESSED_BYTES.min(remaining_total);
            let mut limited = f.take(cap.saturating_add(1));
            let mut buf = Vec::new();
            limited.read_to_end(&mut buf)?;
            if (buf.len() as u64) > cap {
                return Err(TransitError::Gtfs(format!(
                    "GTFS entry '{name}' exceeds decompressed safety limit ({cap} bytes)"
                )));
            }
            *total_read = total_read.saturating_add(buf.len() as u64);
            Ok(Some(buf))
        }
        Err(zip::result::ZipError::FileNotFound) => Ok(None),
        Err(e) => Err(TransitError::Gtfs(format!("reading {name}: {e}"))),
    }
}

/// Computes the median inter-departure gap (seconds) from a sorted list of departure timestamps.
fn median_headway_s(sorted_deps: &[u32]) -> Option<u32> {
    if sorted_deps.len() < 2 {
        return None;
    }
    let mut gaps: Vec<u32> = sorted_deps
        .windows(2)
        .filter_map(|w| {
            let dt = w[1].saturating_sub(w[0]);
            (dt >= 30 && dt <= 7200).then_some(dt)
        })
        .collect();
    if gaps.is_empty() {
        return None;
    }
    gaps.sort_unstable();
    Some(gaps[gaps.len() / 2])
}

/// Import one representative weekday service, retaining directional patterns
fn parse_gtfs_date_days(s: &str) -> Option<i32> {
    let s = s.trim();
    if s.len() != 8 || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let y: i32 = s[0..4].parse().ok()?;
    let m: u32 = s[4..6].parse().ok()?;
    let d: u32 = s[6..8].parse().ok()?;
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    // Howard Hinnant's civil-to-days algorithm (1970-01-01 = 0, Thursday)
    let y_adj = y - i32::from(m <= 2);
    let era = y_adj.div_euclid(400);
    let yoe = y_adj.rem_euclid(400) as u32;
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some(era * 146_097 + doe as i32 - 719_468)
}

/// Returns `0 = Monday .. 6 = Sunday` for a Unix day index (`1970-01-01 = 0`, Thursday).
#[inline]
fn weekday_from_days(days: i32) -> usize {
    (days + 3).rem_euclid(7) as usize
}

/// Interpolates missing interior stop times linearly by Euclidean stop-to-stop distance
/// across the FULL ordered GTFS trip (including out-of-bounds anchor timepoints) BEFORE
/// geographic bbox clipping so clipped interior segments retain valid schedules!
fn interpolate_trip_times(
    stops: &mut [(u32, String, bool, Option<[u32; 2]>)],
    all_stop_xy: &BTreeMap<String, MetersXY>,
) -> bool {
    let Some(first_timed) = stops.iter().position(|row| row.3.is_some()) else {
        return false;
    };
    let Some(last_timed) = stops.iter().rposition(|row| row.3.is_some()) else {
        return false;
    };
    if last_timed <= first_timed {
        return false;
    }
    let slice = &mut stops[first_timed..=last_timed];
    let len = slice.len();
    let mut cum_dist = vec![0.0f64; len];
    for i in 1..len {
        let d = match (
            all_stop_xy.get(&slice[i - 1].1),
            all_stop_xy.get(&slice[i].1),
        ) {
            (Some(&a), Some(&b)) => (a.distance_to(b) as f64).max(1.0),
            _ => 100.0,
        };
        cum_dist[i] = cum_dist[i - 1] + d;
    }

    let mut i = 0usize;
    while i < len {
        if slice[i].3.is_some() {
            i += 1;
            continue;
        }
        let prev = i - 1; // Safe: slice[0] is guaranteed timed
        let mut next = i + 1;
        while next < len && slice[next].3.is_none() {
            next += 1;
        }
        let (Some(tp), Some(tn)) = (slice[prev].3, slice[next].3) else {
            return false;
        };
        let t_prev = tp[1] as f64;
        let t_next = tn[0] as f64;
        if t_next < t_prev {
            return false;
        }
        let d_prev = cum_dist[prev];
        let d_span = (cum_dist[next] - d_prev).max(1.0);
        for k in i..next {
            let frac = ((cum_dist[k] - d_prev) / d_span).clamp(0.0, 1.0);
            let t = (t_prev + frac * (t_next - t_prev)).round() as u32;
            slice[k].3 = Some([t, t]);
        }
        i = next;
    }
    true
}

/// Extracts a clean, monotonic in-bounds stop/time sequence from an already-interpolated
/// contiguous in-bounds slice of a trip.
fn extract_timed_part(
    part: &[(u32, String, bool, Option<[u32; 2]>)],
) -> Option<(Vec<String>, Vec<[u32; 2]>)> {
    let first_timed = part.iter().position(|row| row.3.is_some())?;
    let last_timed = part.iter().rposition(|row| row.3.is_some())?;
    if last_timed <= first_timed {
        return None;
    }
    let slice = &part[first_timed..=last_timed];
    let len = slice.len();
    if len < 2 || len > u16::MAX as usize {
        return None;
    }
    let mut ids = Vec::with_capacity(len);
    let mut out_times = Vec::with_capacity(len);
    for row in slice {
        let t = row.3?;
        ids.push(row.1.clone());
        out_times.push(t);
    }
    if out_times[0][1] >= 86_400
        || out_times.iter().any(|t| t[0] > t[1])
        || out_times.windows(2).any(|w| w[0][1] > w[1][0])
    {
        return None;
    }
    Some((ids, out_times))
}

/// Imports a GTFS `.zip` archive into a `TransitNetwork` clipped to `world.meta.buffered_bbox`.
/// Automatically chooses a representative active weekday date (retaining ALL simultaneously
/// active services on that date including `calendar_dates.txt` exceptions), interpolates GTFS
/// timepoint stops, and preserves exact directional schedules within each contiguous in-bounds run.
pub fn import_gtfs_zip(
    world: &CityWorld,
    gtfs_path: &Path,
    lock_imported: bool,
) -> Result<TransitNetwork, TransitError> {
    let file = File::open(gtfs_path)?;
    let mut archive =
        ZipArchive::new(file).map_err(|e| TransitError::Gtfs(format!("invalid zip: {e}")))?;
    if archive.len() > MAX_ZIP_ENTRIES {
        return Err(TransitError::Gtfs(format!(
            "GTFS archive has {} entries (max {})",
            archive.len(),
            MAX_ZIP_ENTRIES
        )));
    }
    let mut total_bytes_read = 0u64;

    // 1. Parse optional calendar.txt and calendar_dates.txt to select a representative service date
    struct CalendarRule {
        service_id: String,
        days: [bool; 7], // Mon..Sun
        start_day: i32,
        end_day: i32,
    }
    let mut calendar_rules: Vec<CalendarRule> = Vec::new();
    if let Some(cal_bytes) =
        read_bounded_zip_bytes(&mut archive, "calendar.txt", &mut total_bytes_read)?
    {
        let mut rdr = csv::ReaderBuilder::new()
            .flexible(true)
            .from_reader(cal_bytes.as_slice());
        if let Ok(headers) = rdr.headers().cloned() {
            let i_sid = headers.iter().position(|h| h.trim() == "service_id");
            let day_cols = [
                headers.iter().position(|h| h.trim() == "monday"),
                headers.iter().position(|h| h.trim() == "tuesday"),
                headers.iter().position(|h| h.trim() == "wednesday"),
                headers.iter().position(|h| h.trim() == "thursday"),
                headers.iter().position(|h| h.trim() == "friday"),
                headers.iter().position(|h| h.trim() == "saturday"),
                headers.iter().position(|h| h.trim() == "sunday"),
            ];
            let i_start = headers.iter().position(|h| h.trim() == "start_date");
            let i_end = headers.iter().position(|h| h.trim() == "end_date");
            if let Some(i_sid) = i_sid {
                for rec in rdr.records().flatten() {
                    let Some(sid) = rec.get(i_sid) else { continue };
                    let mut days = [false; 7];
                    for (k, col) in day_cols.iter().enumerate() {
                        days[k] = col
                            .and_then(|c| rec.get(c))
                            .map(|v| v.trim() == "1")
                            .unwrap_or(false);
                    }
                    let start_day = i_start
                        .and_then(|c| rec.get(c))
                        .and_then(parse_gtfs_date_days)
                        .unwrap_or(0);
                    let end_day = i_end
                        .and_then(|c| rec.get(c))
                        .and_then(parse_gtfs_date_days)
                        .unwrap_or(i32::MAX / 2);
                    if start_day <= end_day {
                        calendar_rules.push(CalendarRule {
                            service_id: sid.trim().to_string(),
                            days,
                            start_day,
                            end_day,
                        });
                    }
                }
            }
        }
    }

    let mut cal_added: BTreeMap<i32, BTreeSet<String>> = BTreeMap::new();
    let mut cal_removed: BTreeMap<i32, BTreeSet<String>> = BTreeMap::new();
    if let Some(cd_bytes) =
        read_bounded_zip_bytes(&mut archive, "calendar_dates.txt", &mut total_bytes_read)?
    {
        let mut rdr = csv::ReaderBuilder::new()
            .flexible(true)
            .from_reader(cd_bytes.as_slice());
        if let Ok(headers) = rdr.headers().cloned() {
            let i_sid = headers.iter().position(|h| h.trim() == "service_id");
            let i_date = headers.iter().position(|h| h.trim() == "date");
            let i_exc = headers.iter().position(|h| h.trim() == "exception_type");
            if let (Some(i_sid), Some(i_date), Some(i_exc)) = (i_sid, i_date, i_exc) {
                for rec in rdr.records().flatten() {
                    let (Some(sid), Some(date_s), Some(exc_s)) =
                        (rec.get(i_sid), rec.get(i_date), rec.get(i_exc))
                    else {
                        continue;
                    };
                    let Some(day) = parse_gtfs_date_days(date_s) else {
                        continue;
                    };
                    match exc_s.trim() {
                        "1" => {
                            cal_added
                                .entry(day)
                                .or_default()
                                .insert(sid.trim().to_string());
                        }
                        "2" => {
                            cal_removed
                                .entry(day)
                                .or_default()
                                .insert(sid.trim().to_string());
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    // 2. Parse stops.txt: retain local coordinates for ALL stops (for full-trip timepoint
    // interpolation across bbox boundaries) and keep in-bounds stops inside `gtfs_stops`.
    let stops_bytes = read_bounded_zip_bytes(&mut archive, "stops.txt", &mut total_bytes_read)?
        .ok_or_else(|| TransitError::Gtfs("missing stops.txt".into()))?;
    let mut gtfs_stops: BTreeMap<String, (String, MetersXY)> = BTreeMap::new();
    let mut all_stop_xy: BTreeMap<String, MetersXY> = BTreeMap::new();
    {
        let mut rdr = csv::ReaderBuilder::new()
            .flexible(true)
            .from_reader(stops_bytes.as_slice());
        let headers = rdr
            .headers()
            .map_err(|e| TransitError::Gtfs(e.to_string()))?
            .clone();
        let i_id = headers.iter().position(|h| h.trim() == "stop_id");
        let i_name = headers.iter().position(|h| h.trim() == "stop_name");
        let i_lat = headers.iter().position(|h| h.trim() == "stop_lat");
        let i_lon = headers.iter().position(|h| h.trim() == "stop_lon");
        let (Some(i_id), Some(i_lat), Some(i_lon)) = (i_id, i_lat, i_lon) else {
            return Err(TransitError::Gtfs(
                "stops.txt missing required columns".into(),
            ));
        };
        for rec in rdr.records().flatten() {
            let Some(sid) = rec.get(i_id) else { continue };
            let (Ok(lat), Ok(lon)) = (
                rec.get(i_lat).unwrap_or("").trim().parse::<f64>(),
                rec.get(i_lon).unwrap_or("").trim().parse::<f64>(),
            ) else {
                continue;
            };
            if !lat.is_finite() || !lon.is_finite() {
                continue;
            }
            let ll = LonLat::new(lon, lat);
            let xy = world.meta.proj.to_local(ll);
            let sid_key = sid.trim().to_string();
            all_stop_xy.insert(sid_key.clone(), xy);
            if !world.meta.buffered_bbox.contains(ll) {
                continue;
            }
            let name = i_name
                .and_then(|i| rec.get(i))
                .unwrap_or(sid)
                .trim()
                .to_string();
            gtfs_stops.insert(sid_key, (name, xy));
        }
    }

    if gtfs_stops.is_empty() {
        return Err(TransitError::Gtfs(
            "no GTFS stops fall inside the active city bounding box".into(),
        ));
    }

    // 3. Parse routes.txt
    struct GtfsRoute {
        name: String,
        mode: TransitMode,
        color: Option<[u8; 3]>,
    }
    let routes_bytes = read_bounded_zip_bytes(&mut archive, "routes.txt", &mut total_bytes_read)?
        .ok_or_else(|| TransitError::Gtfs("missing routes.txt".into()))?;
    let mut gtfs_routes: BTreeMap<String, GtfsRoute> = BTreeMap::new();
    {
        let mut rdr = csv::ReaderBuilder::new()
            .flexible(true)
            .from_reader(routes_bytes.as_slice());
        let headers = rdr
            .headers()
            .map_err(|e| TransitError::Gtfs(e.to_string()))?
            .clone();
        let i_id = headers.iter().position(|h| h.trim() == "route_id");
        let i_short = headers.iter().position(|h| h.trim() == "route_short_name");
        let i_long = headers.iter().position(|h| h.trim() == "route_long_name");
        let i_type = headers.iter().position(|h| h.trim() == "route_type");
        let i_color = headers.iter().position(|h| h.trim() == "route_color");
        let (Some(i_id), Some(i_type)) = (i_id, i_type) else {
            return Err(TransitError::Gtfs(
                "routes.txt missing required columns".into(),
            ));
        };
        for rec in rdr.records().flatten() {
            if gtfs_routes.len() >= MAX_IMPORTED_ROUTES {
                break;
            }
            let Some(rid) = rec.get(i_id) else { continue };
            let Ok(rt) = rec.get(i_type).unwrap_or("").trim().parse::<u16>() else {
                continue;
            };
            let Some(mode) = parse_gtfs_route_type(rt) else {
                continue;
            };
            let short = i_short.and_then(|i| rec.get(i)).unwrap_or("").trim();
            let long = i_long.and_then(|i| rec.get(i)).unwrap_or("").trim();
            let name = if !short.is_empty() {
                short.to_string()
            } else if !long.is_empty() {
                long.to_string()
            } else {
                rid.trim().to_string()
            };
            let color = i_color.and_then(|i| rec.get(i)).and_then(parse_hex_color);
            gtfs_routes.insert(rid.trim().to_string(), GtfsRoute { name, mode, color });
        }
    }

    // 4. Parse trips.txt -> map trip_id -> (route_id, service_id, direction_id)
    struct TripMeta {
        route_id: String,
        service_id: String,
        direction_id: u8,
    }
    let trips_bytes = read_bounded_zip_bytes(&mut archive, "trips.txt", &mut total_bytes_read)?
        .ok_or_else(|| TransitError::Gtfs("missing trips.txt".into()))?;
    let mut trip_meta: BTreeMap<String, TripMeta> = BTreeMap::new();
    {
        let mut rdr = csv::ReaderBuilder::new()
            .flexible(true)
            .from_reader(trips_bytes.as_slice());
        let headers = rdr
            .headers()
            .map_err(|e| TransitError::Gtfs(e.to_string()))?
            .clone();
        let i_rid = headers.iter().position(|h| h.trim() == "route_id");
        let i_tid = headers.iter().position(|h| h.trim() == "trip_id");
        let i_sid = headers.iter().position(|h| h.trim() == "service_id");
        let i_dir = headers.iter().position(|h| h.trim() == "direction_id");
        let (Some(i_rid), Some(i_tid)) = (i_rid, i_tid) else {
            return Err(TransitError::Gtfs(
                "trips.txt missing required columns".into(),
            ));
        };
        for rec in rdr.records().flatten() {
            let (Some(rid), Some(tid)) = (rec.get(i_rid), rec.get(i_tid)) else {
                continue;
            };
            let rid = rid.trim();
            if !gtfs_routes.contains_key(rid) {
                continue;
            }
            let sid = i_sid
                .and_then(|i| rec.get(i))
                .unwrap_or("default")
                .trim()
                .to_string();
            let dir = i_dir
                .and_then(|i| rec.get(i))
                .and_then(|v| v.trim().parse::<u8>().ok())
                .map(|d| if d > 0 { 1 } else { 0 })
                .unwrap_or(0);
            trip_meta.insert(
                tid.trim().to_string(),
                TripMeta {
                    route_id: rid.to_string(),
                    service_id: sid,
                    direction_id: dir,
                },
            );
        }
    }

    // 5. Parse stop_times.txt -> preserve stop_id & in-bounds flag so we interpolate full-trip
    // timepoints BEFORE clipping contiguously on out-of-bounds excursions!
    let st_bytes = read_bounded_zip_bytes(&mut archive, "stop_times.txt", &mut total_bytes_read)?
        .ok_or_else(|| TransitError::Gtfs("missing stop_times.txt".into()))?;
    let mut trip_stops: BTreeMap<String, Vec<(u32, String, bool, Option<[u32; 2]>)>> =
        BTreeMap::new();
    {
        let mut rdr = csv::ReaderBuilder::new()
            .flexible(true)
            .from_reader(st_bytes.as_slice());
        let headers = rdr
            .headers()
            .map_err(|e| TransitError::Gtfs(e.to_string()))?
            .clone();
        let i_tid = headers.iter().position(|h| h.trim() == "trip_id");
        let i_sid = headers.iter().position(|h| h.trim() == "stop_id");
        let i_seq = headers.iter().position(|h| h.trim() == "stop_sequence");
        let i_arr = headers.iter().position(|h| h.trim() == "arrival_time");
        let i_dep = headers.iter().position(|h| h.trim() == "departure_time");
        let (Some(i_tid), Some(i_sid), Some(i_seq)) = (i_tid, i_sid, i_seq) else {
            return Err(TransitError::Gtfs(
                "stop_times.txt missing required columns".into(),
            ));
        };
        for rec in rdr.records().flatten() {
            let (Some(tid), Some(sid)) = (rec.get(i_tid), rec.get(i_sid)) else {
                continue;
            };
            let tid = tid.trim();
            if !trip_meta.contains_key(tid) {
                continue;
            }
            let Ok(seq) = rec.get(i_seq).unwrap_or("").trim().parse::<u32>() else {
                continue; // Reject malformed stop_sequence instead of silently defaulting to 0
            };
            let sid_trimmed = sid.trim();
            let in_bounds = gtfs_stops.contains_key(sid_trimmed);
            let dep = i_dep.and_then(|i| rec.get(i)).and_then(parse_gtfs_time_s);
            let arr = i_arr.and_then(|i| rec.get(i)).and_then(parse_gtfs_time_s);
            let time = arr.or(dep).zip(dep.or(arr)).map(|(a, d)| [a, d]);
            trip_stops.entry(tid.to_string()).or_default().push((
                seq,
                sid_trimmed.to_string(),
                in_bounds,
                time,
            ));
        }
    }

    // 6. Determine representative active service set using ONLY trips that actually serve stops
    // inside this city (preventing out-of-city operators from drowning out local services, and
    // retaining ALL simultaneously active weekday services on that representative date!).
    let mut local_service_counts: BTreeMap<String, u32> = BTreeMap::new();
    for (tid, stops) in &trip_stops {
        let Some(meta) = trip_meta.get(tid) else {
            continue;
        };
        let in_bounds_cnt = stops.iter().filter(|row| row.2).count();
        if in_bounds_cnt >= 2 {
            *local_service_counts
                .entry(meta.service_id.clone())
                .or_insert(0) += 1;
        }
    }

    let active_services_on_day = |day: i32| -> BTreeSet<String> {
        let wd = weekday_from_days(day);
        let mut active = BTreeSet::new();
        for rule in &calendar_rules {
            if day >= rule.start_day && day <= rule.end_day && rule.days[wd] {
                active.insert(rule.service_id.clone());
            }
        }
        if let Some(rem) = cal_removed.get(&day) {
            for sid in rem {
                active.remove(sid);
            }
        }
        if let Some(add) = cal_added.get(&day) {
            for sid in add {
                active.insert(sid.clone());
            }
        }
        active
    };

    let selected_services: BTreeSet<String> = if !calendar_rules.is_empty() || !cal_added.is_empty()
    {
        let mut candidate_days: BTreeSet<i32> = BTreeSet::new();
        for &d in cal_added.keys().chain(cal_removed.keys()) {
            candidate_days.insert(d);
        }
        for rule in &calendar_rules {
            if !local_service_counts.contains_key(&rule.service_id) {
                continue;
            }
            let span_end = rule.end_day.min(rule.start_day.saturating_add(13));
            for d in rule.start_day..=span_end {
                candidate_days.insert(d);
            }
            let mid = rule.start_day + (rule.end_day - rule.start_day) / 2;
            let mid_end = rule.end_day.min(mid.saturating_add(6));
            for d in mid..=mid_end {
                candidate_days.insert(d);
            }
        }
        let mut best_weekday: Option<(u32, i32, BTreeSet<String>)> = None;
        let mut best_any: Option<(u32, i32, BTreeSet<String>)> = None;
        for day in candidate_days {
            let active = active_services_on_day(day);
            let count: u32 = active
                .iter()
                .filter_map(|sid| local_service_counts.get(sid))
                .sum();
            if count == 0 {
                continue;
            }
            if weekday_from_days(day) < 5 {
                if best_weekday
                    .as_ref()
                    .map(|(c, _, _)| count > *c)
                    .unwrap_or(true)
                {
                    best_weekday = Some((count, day, active.clone()));
                }
            }
            if best_any
                .as_ref()
                .map(|(c, _, _)| count > *c)
                .unwrap_or(true)
            {
                best_any = Some((count, day, active));
            }
        }
        // When a calendar is explicitly provided, NEVER resurrect cancelled services if zero
        // calendar dates have active local service!
        best_weekday
            .or(best_any)
            .map(|(_, _, s)| s)
            .ok_or_else(|| {
                TransitError::Gtfs("no active scheduled service in GTFS calendar".into())
            })?
    } else {
        // No calendar.txt or calendar_dates.txt: keep busiest local service_id (calendarless feed)
        local_service_counts
            .iter()
            .max_by_key(|(_, &c)| c)
            .map(|(sid, _)| BTreeSet::from([sid.clone()]))
            .unwrap_or_default()
    };

    // Keep distinct branches and directions. Interpolate GTFS timepoint gaps across the FULL
    // ordered trip FIRST (preserving exterior timepoint anchors), THEN clip on `!in_bounds`!
    type Pattern = (String, u8, Vec<String>);
    let mut patterns: BTreeMap<Pattern, Vec<Vec<[u32; 2]>>> = BTreeMap::new();
    for (tid, mut stops) in trip_stops {
        let Some(meta) = trip_meta.get(&tid) else {
            continue;
        };
        if !selected_services.is_empty() && !selected_services.contains(&meta.service_id) {
            continue;
        }
        stops.sort_by_key(|row| row.0);
        if !interpolate_trip_times(&mut stops, &all_stop_xy) {
            continue;
        }
        for part in stops.split(|(_, _, in_bounds, _)| !*in_bounds) {
            let Some((ids, times)) = extract_timed_part(part) else {
                continue;
            };
            patterns
                .entry((meta.route_id.clone(), meta.direction_id, ids))
                .or_default()
                .push(times);
        }
    }

    // If a large metro-area feed produces more than MAX_IMPORTED_ROUTES directional branches,
    // deterministically keep the busiest patterns instead of aborting the whole import!
    let mut ranked_patterns: Vec<(Pattern, Vec<Vec<[u32; 2]>>)> = patterns.into_iter().collect();
    if ranked_patterns.len() > MAX_IMPORTED_ROUTES {
        ranked_patterns.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then_with(|| a.0.cmp(&b.0)));
        ranked_patterns.truncate(MAX_IMPORTED_ROUTES);
        ranked_patterns.sort_by(|a, b| a.0.cmp(&b.0));
    }

    let mut net = TransitNetwork::default();
    let lock_state = if lock_imported {
        LockState::ExistingLocked
    } else {
        LockState::ExistingEditable
    };

    for ((rid, _direction, stop_ids), mut runs) in ranked_patterns {
        if net.lines.len() >= MAX_IMPORTED_ROUTES {
            break;
        }
        if stop_ids.len() < 2 {
            continue;
        }
        let Some(gr) = gtfs_routes.get(&rid) else {
            continue;
        };
        let waypoints: Vec<MetersXY> = stop_ids
            .iter()
            .filter_map(|sid| gtfs_stops.get(sid).map(|(_, xy)| *xy))
            .collect();
        if waypoints.len() < 2 {
            continue;
        }

        // Do NOT force `dedicated_lane = true` on imported existing trams (OSM lanes already exclude tram tracks)
        if let Some(_line_id) = net.add_directional_line(
            world,
            gr.name.clone(),
            gr.mode,
            &waypoints,
            false,
            gr.mode == TransitMode::Tram,
            lock_state,
            gr.color,
            false, // defer transfer graph
            false, // no synthetic reverse direction
        ) {
            let line = net.lines.last_mut().unwrap();
            for (k, &sid) in line.forward_stops.iter().enumerate() {
                if let Some((sname, _)) = stop_ids.get(k).and_then(|gs| gtfs_stops.get(gs)) {
                    net.stops[sid.as_usize()].name = sname.clone();
                }
            }
            runs.sort_by_key(|run| run[0][1]);
            let starts: Vec<_> = runs.iter().map(|run| run[0][1]).collect();
            // The median only describes the line in the editor (clamped to physical signaling min
            // headway so imported schedules remain engineering-valid). Routing, capacity and
            // vehicle-km use the actual timetable runs.
            if let Some(headway) = median_headway_s(&starts) {
                let clamped = headway.max(gr.mode.spec().min_headway_s);
                line.service.peak_headway_s = clamped;
                line.service.offpeak_headway_s = clamped;
            }
            line.service.night_headway_s = None;
            line.timetable = runs;
        }
    }
    if net.lines.is_empty() {
        return Err(TransitError::Gtfs(
            "no usable scheduled patterns in the selected area".into(),
        ));
    }

    // Build inter-stop transfer links ONCE after all lines are imported
    net.rebuild_transfers();

    Ok(net)
}

#[test]
fn directional_schedule_preserves_run_times_and_gaps() {
    use std::io::Write;
    let city = core_types::synthetic::build_grid_city(6, 500.);
    let path = std::env::temp_dir().join(format!("takt-schedule-{}.zip", std::process::id()));
    let file = std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&path)
        .unwrap();
    let mut zip = zip::ZipWriter::new(file);
    let mut stops = String::from("stop_id,stop_lat,stop_lon\n");
    for i in [0, 2, 5] {
        let ll = city.meta.proj.to_lon_lat(city.graph.node_xy[i]);
        stops.push_str(&format!("{i},{},{}\n", ll.lat, ll.lon));
    }
    for (name, data) in
        [
            ("routes.txt", "route_id,route_type\nA,3\n"),
            ("stops.txt", stops.as_str()),
            (
                "trips.txt",
                "route_id,service_id,trip_id,direction_id\nA,D,T1,0\nA,D,T2,0\n",
            ),
            (
                "stop_times.txt",
                concat!("trip_id,stop_id,stop_sequence,arrival_time,departure_time\n",
            "T1,0,1,07:00:00,07:00:00\nT1,2,2,07:03:00,07:04:00\nT1,5,3,07:08:00,07:08:00\n",
            "T2,0,1,09:00:00,09:00:00\nT2,2,2,09:13:00,09:14:00\nT2,5,3,09:28:00,09:28:00\n"),
            ),
        ]
    {
        zip.start_file(name, zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(data.as_bytes()).unwrap();
    }
    drop(zip.finish().unwrap());
    let imported = import_gtfs_zip(&city, &path, true);
    std::fs::remove_file(path).unwrap();
    let net = imported.unwrap();
    net.check_consistency(&city).unwrap();
    assert_eq!(net.lines.len(), 1);
    let line = &net.lines[0];
    assert!(line.reverse_stops.is_empty() && line.reverse_edges.is_empty());
    assert_eq!(
        line.round_trip_length_m(&city, &net.stops),
        line.one_way_length_m(&city, &net.stops)
    );
    assert_eq!(line.timetable.len(), 2);
    assert_eq!(line.timetable[0][1], [25380, 25440]);
    assert_eq!(line.timetable[0][2][0] - line.timetable[0][0][1], 480);
    assert_eq!(line.timetable[1][2][0] - line.timetable[1][0][1], 1680);
}

#[test]
fn gtfs_keeps_concurrent_weekday_services_and_interpolates_timepoints() {
    use std::io::Write;

    let city = core_types::synthetic::build_grid_city(6, 300.);
    let path = std::env::temp_dir().join(format!(
        "takt-gtfs-multi-{}-{}.zip",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let mut zip = zip::ZipWriter::new(File::create(&path).unwrap());
    let mut stops = String::from("stop_id,stop_name,stop_lat,stop_lon\n");
    for i in [0, 2, 4] {
        let ll = city.meta.proj.to_lon_lat(city.graph.node_xy[i]);
        stops.push_str(&format!("{i},S{i},{},{}\n", ll.lat, ll.lon));
    }
    for (name, data) in [
        (
            "calendar.txt",
            concat!(
                "service_id,monday,tuesday,wednesday,thursday,friday,saturday,sunday,start_date,end_date\n",
                "OP1,1,1,1,1,1,0,0,20260101,20261231\n",
                "OP2,1,1,1,1,1,0,0,20260101,20261231\n",
                "SUN,0,0,0,0,0,0,1,20260101,20261231\n",
            ),
        ),
        ("routes.txt", "route_id,route_type\nR1,3\nR2,3\nR3,3\n"),
        ("stops.txt", stops.as_str()),
        (
            "trips.txt",
            concat!(
                "route_id,service_id,trip_id,direction_id\n",
                "R1,OP1,T1,0\n",
                "R2,OP2,T2,0\n",
                "R3,SUN,T3,0\n",
            ),
        ),
        (
            "stop_times.txt",
            concat!(
                "trip_id,stop_id,stop_sequence,arrival_time,departure_time\n",
                // T1 has an untimed intermediate stop (timepoint interpolation!)
                "T1,0,1,08:00:00,08:00:00\nT1,2,2,,\nT1,4,3,08:10:00,08:10:00\n",
                "T2,0,1,08:05:00,08:05:00\nT2,4,2,08:15:00,08:15:00\n",
                "T3,0,1,09:00:00,09:00:00\nT3,4,2,09:10:00,09:10:00\n",
            ),
        ),
    ] {
        zip.start_file(name, zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(data.as_bytes()).unwrap();
    }
    drop(zip.finish().unwrap());
    let imported = import_gtfs_zip(&city, &path, true);
    std::fs::remove_file(path).unwrap();
    let net = imported.unwrap();
    // Both weekday operators OP1 & OP2 survive; Sunday-only SUN is excluded!
    assert_eq!(
        net.lines.len(),
        2,
        "expected 2 weekday lines, got {}",
        net.lines.len()
    );
    let r1 = net
        .lines
        .iter()
        .find(|l| l.name == "R1")
        .expect("R1 missing");
    assert_eq!(r1.forward_stops.len(), 3);
    // Midpoint stop 2 is halfway between stop 0 (08:00 = 28800s) and stop 4 (08:10 = 29400s) -> 29100s
    assert_eq!(r1.timetable[0][1], [29100, 29100]);
}

#[test]
fn gtfs_rejects_cancelled_calendar_interpolates_across_bbox_and_clamps_headway() {
    use std::io::Write;

    let city = core_types::synthetic::build_grid_city(6, 300.);
    let write_zip = |tag: &str, files: &[(&str, &str)]| {
        let path = std::env::temp_dir().join(format!(
            "takt-gtfs-{tag}-{}-{}.zip",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mut zip = zip::ZipWriter::new(File::create(&path).unwrap());
        for (name, data) in files {
            zip.start_file(*name, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(data.as_bytes()).unwrap();
        }
        drop(zip.finish().unwrap());
        path
    };

    let s_in1 = city.meta.proj.to_lon_lat(city.graph.node_xy[1]);
    let s_in2 = city.meta.proj.to_lon_lat(city.graph.node_xy[3]);
    let s_out1 = city.meta.proj.to_lon_lat(MetersXY::new(
        city.graph.node_xy[0].x - 5000.0,
        city.graph.node_xy[0].y,
    ));
    let s_out2 = city.meta.proj.to_lon_lat(MetersXY::new(
        city.graph.node_xy[5].x + 5000.0,
        city.graph.node_xy[5].y,
    ));
    let stops_csv = format!(
        "stop_id,stop_name,stop_lat,stop_lon\n\
         O1,Out1,{},{}\nI1,In1,{},{}\nI2,In2,{},{}\nO2,Out2,{},{}\n",
        s_out1.lat, s_out1.lon, s_in1.lat, s_in1.lon, s_in2.lat, s_in2.lon, s_out2.lat, s_out2.lon
    );

    // 1. Explicitly cancelled sole calendar service must NOT be resurrected!
    let p_cancel = write_zip(
        "cancel",
        &[
            (
                "calendar.txt",
                "service_id,monday,tuesday,wednesday,thursday,friday,saturday,sunday,start_date,end_date\n\
                 S1,1,1,1,1,1,1,1,20260105,20260105\n",
            ),
            ("calendar_dates.txt", "service_id,date,exception_type\nS1,20260105,2\n"),
            ("routes.txt", "route_id,route_type\nR1,3\n"),
            ("stops.txt", &stops_csv),
            ("trips.txt", "route_id,service_id,trip_id,direction_id\nR1,S1,T1,0\n"),
            (
                "stop_times.txt",
                "trip_id,stop_id,stop_sequence,arrival_time,departure_time\n\
                 T1,I1,1,08:00:00,08:00:00\nT1,I2,2,08:05:00,08:05:00\n",
            ),
        ],
    );
    let cancel_res = import_gtfs_zip(&city, &p_cancel, true);
    std::fs::remove_file(p_cancel).unwrap();
    assert!(
        cancel_res.is_err(),
        "cancelled calendar service must not be imported"
    );

    // 2. Exterior timed anchors + untimed interior stops must survive bbox clipping,
    //    and a 60s Tram median gap must clamp to >= 150s so validate_transit_network passes!
    let p_clip = write_zip(
        "clip",
        &[
            ("routes.txt", "route_id,route_type\nT1,0\n"),
            ("stops.txt", &stops_csv),
            (
                "trips.txt",
                "route_id,service_id,trip_id,direction_id\n\
                 T1,WK,TR1,0\nT1,WK,TR2,0\n",
            ),
            (
                "stop_times.txt",
                "trip_id,stop_id,stop_sequence,arrival_time,departure_time\n\
                 TR1,O1,1,08:00:00,08:00:00\nTR1,I1,2,,\nTR1,I2,3,,\nTR1,O2,4,08:20:00,08:20:00\n\
                 TR2,O1,1,08:01:00,08:01:00\nTR2,I1,2,,\nTR2,I2,3,,\nTR2,O2,4,08:21:00,08:21:00\n",
            ),
        ],
    );
    let net = import_gtfs_zip(&city, &p_clip, true).expect("clipped untimed interior must import");
    std::fs::remove_file(p_clip).unwrap();
    assert_eq!(net.lines.len(), 1);
    assert_eq!(net.lines[0].forward_stops.len(), 2);
    assert_eq!(net.lines[0].timetable.len(), 2);
    assert!(
        net.lines[0].service.peak_headway_s >= TransitMode::Tram.spec().min_headway_s,
        "imported tram display headway must clamp to min_headway_s"
    );
    let val = crate::validate_transit_network(&city, &net);
    assert!(
        !val.issues
            .iter()
            .any(|i| i.code == "HEADWAY_BELOW_SIGNAL_LIMIT"),
        "imported GTFS tram must not trigger HEADWAY_BELOW_SIGNAL_LIMIT: {:?}",
        val.issues
    );
}
