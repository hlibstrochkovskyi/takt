use crate::error::TransitError;
use crate::modes::TransitMode;
use crate::network::{LockState, ServiceProfile, TransitNetwork};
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

/// Imports real-world public transit routes and headways from a standard `.gtfs.zip` archive,
/// enforcing ZIP-bomb byte caps, contiguous bounding-box clipping, and weekday single-direction
/// median headway inference.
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

    // 1. Parse optional calendar.txt to identify weekday services (Mon–Fri)
    let mut weekday_services: BTreeSet<String> = BTreeSet::new();
    if let Some(cal_bytes) = read_bounded_zip_bytes(&mut archive, "calendar.txt", &mut total_bytes_read)? {
        let mut rdr = csv::ReaderBuilder::new()
            .flexible(true)
            .from_reader(cal_bytes.as_slice());
        if let Ok(headers) = rdr.headers().cloned() {
            let i_sid = headers.iter().position(|h| h.trim() == "service_id");
            let i_mon = headers.iter().position(|h| h.trim() == "monday");
            let i_tue = headers.iter().position(|h| h.trim() == "tuesday");
            let i_wed = headers.iter().position(|h| h.trim() == "wednesday");
            let i_thu = headers.iter().position(|h| h.trim() == "thursday");
            let i_fri = headers.iter().position(|h| h.trim() == "friday");
            if let Some(i_sid) = i_sid {
                for rec in rdr.records().flatten() {
                    let Some(sid) = rec.get(i_sid) else { continue };
                    let days_active = [i_mon, i_tue, i_wed, i_thu, i_fri]
                        .into_iter()
                        .flatten()
                        .filter(|&col| rec.get(col).map(|v| v.trim() == "1").unwrap_or(false))
                        .count();
                    if days_active >= 3 {
                        weekday_services.insert(sid.trim().to_string());
                    }
                }
            }
        }
    }

    // 2. Parse stops.txt and keep stops inside buffered_bbox
    let stops_bytes = read_bounded_zip_bytes(&mut archive, "stops.txt", &mut total_bytes_read)?
        .ok_or_else(|| TransitError::Gtfs("missing stops.txt".into()))?;
    let mut gtfs_stops: BTreeMap<String, (String, MetersXY)> = BTreeMap::new();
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
            return Err(TransitError::Gtfs("stops.txt missing required columns".into()));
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
            if !world.meta.buffered_bbox.contains(ll) {
                continue;
            }
            let name = i_name
                .and_then(|i| rec.get(i))
                .unwrap_or(sid)
                .trim()
                .to_string();
            let xy = world.meta.proj.to_local(ll);
            gtfs_stops.insert(sid.trim().to_string(), (name, xy));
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
            return Err(TransitError::Gtfs("routes.txt missing required columns".into()));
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
    let mut service_trip_counts: BTreeMap<String, u32> = BTreeMap::new();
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
            return Err(TransitError::Gtfs("trips.txt missing required columns".into()));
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
            *service_trip_counts.entry(sid.clone()).or_insert(0) += 1;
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

    // Choose the single busiest weekday service_id (fallback: busiest service_id overall)
    // so headway inference NEVER mixes weekday + Saturday + Sunday + holiday timetables!
    let primary_service: Option<String> = service_trip_counts
        .iter()
        .filter(|(sid, _)| weekday_services.is_empty() || weekday_services.contains(*sid))
        .max_by_key(|(_, &cnt)| cnt)
        .or_else(|| service_trip_counts.iter().max_by_key(|(_, &cnt)| cnt))
        .map(|(sid, _)| sid.clone());

    // 5. Parse stop_times.txt -> preserve out-of-bounds markers (`Option<String>`) so we clip
    // contiguously without fabricating straight chords across out-of-bounds excursions!
    let st_bytes = read_bounded_zip_bytes(&mut archive, "stop_times.txt", &mut total_bytes_read)?
        .ok_or_else(|| TransitError::Gtfs("missing stop_times.txt".into()))?;
    let mut trip_stops: BTreeMap<String, Vec<(u32, Option<String>, Option<u32>)>> = BTreeMap::new();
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
            let in_bounds_sid = gtfs_stops
                .contains_key(sid_trimmed)
                .then(|| sid_trimmed.to_string());
            let dep = i_dep.and_then(|i| rec.get(i)).and_then(parse_gtfs_time_s);
            trip_stops
                .entry(tid.to_string())
                .or_default()
                .push((seq, in_bounds_sid, dep));
        }
    }

    // 6. Select canonical contiguous in-bounds pattern per route & single-direction weekday departures
    let mut route_best_pattern: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut route_dir_am_deps: BTreeMap<(String, u8), BTreeSet<u32>> = BTreeMap::new();

    for (tid, mut stops) in trip_stops {
        let Some(meta) = trip_meta.get(&tid) else {
            continue;
        };
        if stops.len() < 2 {
            continue;
        }
        stops.sort_by_key(|(seq, _, _)| *seq);

        // Extract longest contiguous in-bounds stop run (never bridge across out-of-bounds exits!)
        let mut best_run: Vec<(String, Option<u32>)> = Vec::new();
        let mut cur_run: Vec<(String, Option<u32>)> = Vec::new();
        for (_, sid_opt, dep) in stops {
            if let Some(sid) = sid_opt {
                cur_run.push((sid, dep));
            } else {
                if cur_run.len() > best_run.len() {
                    best_run = std::mem::take(&mut cur_run);
                } else {
                    cur_run.clear();
                }
            }
        }
        if cur_run.len() > best_run.len() {
            best_run = cur_run;
        }
        if best_run.len() < 2 {
            continue;
        }

        let is_primary_service = primary_service
            .as_deref()
            .map(|ps| ps == meta.service_id)
            .unwrap_or(true);
        if is_primary_service {
            if let Some(dep0) = best_run[0].1 {
                if (6 * 3600 + 30 * 60..9 * 3600 + 30 * 60).contains(&dep0) {
                    route_dir_am_deps
                        .entry((meta.route_id.clone(), meta.direction_id))
                        .or_default()
                        .insert(dep0);
                }
            }
        }

        // Prefer direction 0 for canonical line pattern; fallback to any direction
        let seq_ids: Vec<String> = best_run.into_iter().map(|(sid, _)| sid).collect();
        let entry = route_best_pattern.entry(meta.route_id.clone()).or_default();
        if seq_ids.len() > entry.len() {
            *entry = seq_ids;
        }
    }

    let mut net = TransitNetwork::default();
    let lock_state = if lock_imported {
        LockState::ExistingLocked
    } else {
        LockState::ExistingEditable
    };

    for (rid, stop_ids) in route_best_pattern {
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
        if let Some(_line_id) = net.add_line_from_waypoints_opts(
            world,
            gr.name.clone(),
            gr.mode,
            &waypoints,
            false,
            gr.mode == TransitMode::Tram,
            lock_state,
            gr.color,
            false, // Defer transfer graph build until all routes are added!
        ) {
            let line = net.lines.last_mut().unwrap();
            for (k, &sid) in line.forward_stops.iter().enumerate() {
                if let Some((sname, _)) = stop_ids.get(k).and_then(|gs| gtfs_stops.get(gs)) {
                    net.stops[sid.as_usize()].name = sname.clone();
                }
            }
            // Infer single-direction peak headway using median departure gap (prefers dir 0, falls back to dir 1)
            let deps_opt = route_dir_am_deps
                .get(&(rid.clone(), 0))
                .filter(|s| s.len() >= 2)
                .or_else(|| route_dir_am_deps.get(&(rid.clone(), 1)).filter(|s| s.len() >= 2));

            if let Some(deps) = deps_opt {
                let sorted: Vec<u32> = deps.iter().copied().collect();
                if let Some(med_hw) = median_headway_s(&sorted) {
                    let inferred_peak = med_hw.clamp(gr.mode.spec().min_headway_s, 1800);
                    line.service = ServiceProfile {
                        peak_headway_s: inferred_peak,
                        offpeak_headway_s: ((inferred_peak as f32) * 1.5).round() as u32,
                        night_headway_s: if gr.mode == TransitMode::Metro {
                            None
                        } else {
                            Some(1800)
                        },
                    };
                }
            }
        }
    }

    // Build inter-stop transfer links ONCE after all lines are imported
    net.rebuild_transfers();

    Ok(net)
}
