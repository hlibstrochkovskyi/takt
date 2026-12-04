use crate::error::TransitError;
use crate::modes::TransitMode;
use crate::network::{LockState, ServiceProfile, TransitNetwork};
use core_types::{CityWorld, LonLat, MetersXY};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::Read;
use std::path::Path;
use zip::ZipArchive;

fn parse_gtfs_route_type(raw: u16) -> Option<TransitMode> {
    match raw {
        0 | 900..=906 => Some(TransitMode::Tram),
        1 | 400..=405 => Some(TransitMode::Metro),
        2 | 100..=117 => Some(TransitMode::Metro), // Urban/suburban rail mapped to heavy rail
        3 | 700..=716 => Some(TransitMode::Bus),
        _ => None,
    }
}

fn parse_hex_color(raw: &str) -> Option<[u8; 3]> {
    let s = raw.trim().trim_start_matches('#');
    if s.len() != 6 {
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
    Some(h * 3600 + m * 60 + s)
}

fn read_zip_text(archive: &mut ZipArchive<File>, name: &str) -> Result<Option<String>, TransitError> {
    match archive.by_name(name) {
        Ok(mut f) => {
            let mut s = String::new();
            f.read_to_string(&mut s)?;
            Ok(Some(s))
        }
        Err(zip::result::ZipError::FileNotFound) => Ok(None),
        Err(e) => Err(TransitError::Gtfs(format!("reading {name}: {e}"))),
    }
}

/// Imports real-world public transit routes and headways from a standard `.gtfs.zip` archive,
/// cleanly clipping routes to `world.meta.buffered_bbox` and preserving boundary stops.
pub fn import_gtfs_zip(
    world: &CityWorld,
    gtfs_path: &Path,
    lock_imported: bool,
) -> Result<TransitNetwork, TransitError> {
    let file = File::open(gtfs_path)?;
    let mut archive =
        ZipArchive::new(file).map_err(|e| TransitError::Gtfs(format!("invalid zip: {e}")))?;

    // 1. Parse stops.txt and keep stops inside buffered_bbox
    let stops_csv = read_zip_text(&mut archive, "stops.txt")?
        .ok_or_else(|| TransitError::Gtfs("missing stops.txt".into()))?;
    let mut gtfs_stops: BTreeMap<String, (String, MetersXY)> = BTreeMap::new();
    {
        let mut rdr = csv::ReaderBuilder::new()
            .flexible(true)
            .from_reader(stops_csv.as_bytes());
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

    // 2. Parse routes.txt
    struct GtfsRoute {
        name: String,
        mode: TransitMode,
        color: Option<[u8; 3]>,
    }
    let routes_csv = read_zip_text(&mut archive, "routes.txt")?
        .ok_or_else(|| TransitError::Gtfs("missing routes.txt".into()))?;
    let mut gtfs_routes: BTreeMap<String, GtfsRoute> = BTreeMap::new();
    {
        let mut rdr = csv::ReaderBuilder::new()
            .flexible(true)
            .from_reader(routes_csv.as_bytes());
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

    // 3. Parse trips.txt -> map trip_id -> route_id
    let trips_csv = read_zip_text(&mut archive, "trips.txt")?
        .ok_or_else(|| TransitError::Gtfs("missing trips.txt".into()))?;
    let mut trip_to_route: BTreeMap<String, String> = BTreeMap::new();
    {
        let mut rdr = csv::ReaderBuilder::new()
            .flexible(true)
            .from_reader(trips_csv.as_bytes());
        let headers = rdr
            .headers()
            .map_err(|e| TransitError::Gtfs(e.to_string()))?
            .clone();
        let i_rid = headers.iter().position(|h| h.trim() == "route_id");
        let i_tid = headers.iter().position(|h| h.trim() == "trip_id");
        let (Some(i_rid), Some(i_tid)) = (i_rid, i_tid) else {
            return Err(TransitError::Gtfs("trips.txt missing required columns".into()));
        };
        for rec in rdr.records().flatten() {
            let (Some(rid), Some(tid)) = (rec.get(i_rid), rec.get(i_tid)) else {
                continue;
            };
            let rid = rid.trim();
            if gtfs_routes.contains_key(rid) {
                trip_to_route.insert(tid.trim().to_string(), rid.to_string());
            }
        }
    }

    // 4. Parse stop_times.txt -> collect per-trip stop sequence & peak departures
    let st_csv = read_zip_text(&mut archive, "stop_times.txt")?
        .ok_or_else(|| TransitError::Gtfs("missing stop_times.txt".into()))?;
    let mut trip_stops: BTreeMap<String, Vec<(u32, String, Option<u32>)>> = BTreeMap::new();
    {
        let mut rdr = csv::ReaderBuilder::new()
            .flexible(true)
            .from_reader(st_csv.as_bytes());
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
            let sid = sid.trim();
            if !trip_to_route.contains_key(tid) || !gtfs_stops.contains_key(sid) {
                continue;
            }
            let seq: u32 = rec.get(i_seq).unwrap_or("0").trim().parse().unwrap_or(0);
            let dep = i_dep.and_then(|i| rec.get(i)).and_then(parse_gtfs_time_s);
            trip_stops
                .entry(tid.to_string())
                .or_default()
                .push((seq, sid.to_string(), dep));
        }
    }

    // 5. Select canonical representative stop sequence per route (longest in-bbox trip) and infer peak headway
    let mut route_best_pattern: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut route_am_deps: BTreeMap<String, BTreeSet<u32>> = BTreeMap::new();

    for (tid, mut stops) in trip_stops {
        if stops.len() < 2 {
            continue;
        }
        stops.sort_by_key(|(seq, _, _)| *seq);
        let Some(rid) = trip_to_route.get(&tid) else {
            continue;
        };
        if let Some(dep0) = stops[0].2 {
            if (7 * 3600..9 * 3600).contains(&dep0) {
                route_am_deps.entry(rid.clone()).or_default().insert(dep0);
            }
        }
        let seq_ids: Vec<String> = stops.into_iter().map(|(_, sid, _)| sid).collect();
        let entry = route_best_pattern.entry(rid.clone()).or_default();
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

        if let Some(line_id) = net.add_line_from_waypoints(
            world,
            gr.name.clone(),
            gr.mode,
            &waypoints,
            gr.mode == TransitMode::Tram,
            gr.mode == TransitMode::Tram,
            lock_state,
            gr.color,
        ) {
            // Apply stop names from GTFS
            let line = &mut net.lines[line_id.as_usize()];
            for (k, &sid) in line.forward_stops.iter().enumerate() {
                if let Some((sname, _)) = stop_ids.get(k).and_then(|gs| gtfs_stops.get(gs)) {
                    net.stops[sid.as_usize()].name = sname.clone();
                }
            }
            // Infer peak headway from observed 07:00–09:00 departures (clamped to realistic bounds)
            if let Some(deps) = route_am_deps.get(&rid) {
                if deps.len() >= 2 {
                    let count = deps.len() as u32;
                    let inferred_peak = (7200 / count).clamp(gr.mode.spec().min_headway_s, 1800);
                    line.service = ServiceProfile {
                        peak_headway_s: inferred_peak,
                        offpeak_headway_s: ((inferred_peak as f32) * 1.6).round() as u32,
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

    Ok(net)
}
