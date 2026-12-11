use crate::common::NUM_TIME_BINS;
use crate::meso::SimOutput;
use core_types::CityWorld;

pub const LOADS_BIN_MAGIC: [u8; 4] = *b"URTL";
pub const LOADS_BIN_VERSION: u32 = 1;

pub const TRIPS_BIN_MAGIC: [u8; 4] = *b"URTR";
pub const TRIPS_BIN_VERSION: u32 = 2;

#[inline]
fn align4(len: usize) -> usize {
    (len + 3) & !3
}

/// Encodes per-render-edge 15-minute congestion ratios (`u16` in `0..=1000`) into a 4-byte-aligned
/// binary buffer (`URTL`) matching the exact twin-deduplicated edge order of `URDS`!
///
/// Header (20 bytes):
/// - `[0..4]` magic `"URTL"`
/// - `[4..8]` version `1`
/// - `[8..12]` `num_render_edges`
/// - `[12..16]` `num_bins` (`96`)
/// - `[16..20]` `data_byte_off` (`20`)
/// Payload:
/// - `[u16; num_render_edges * num_bins]` (row-major: `render_edge * num_bins + bin`)
pub fn encode_edge_loads_binary(world: &CityWorld, sim: &SimOutput) -> Vec<u8> {
    let total_edges = world.graph.num_edges();
    let mut render_edges: Vec<usize> = Vec::with_capacity(total_edges);
    for e in 0..total_edges {
        let twin = world.graph.edge_twins[e];
        if twin.is_valid() && twin.as_usize() < e {
            continue;
        }
        render_edges.push(e);
    }

    let num_render_edges = render_edges.len();
    let header_len = 20usize;
    let payload_bytes = num_render_edges * NUM_TIME_BINS * 2;
    let total_bytes = align4(header_len + payload_bytes);
    let mut buf = vec![0u8; total_bytes];

    buf[0..4].copy_from_slice(&LOADS_BIN_MAGIC);
    buf[4..8].copy_from_slice(&LOADS_BIN_VERSION.to_le_bytes());
    buf[8..12].copy_from_slice(&(num_render_edges as u32).to_le_bytes());
    buf[12..16].copy_from_slice(&(NUM_TIME_BINS as u32).to_le_bytes());
    buf[16..20].copy_from_slice(&(header_len as u32).to_le_bytes());

    let mut cursor = header_len;
    for &e in &render_edges {
        let twin = world.graph.edge_twins[e];
        let base_e = e * NUM_TIME_BINS;
        let base_t = if twin.is_valid() {
            Some(twin.as_usize() * NUM_TIME_BINS)
        } else {
            None
        };
        for bin in 0..NUM_TIME_BINS {
            let mut val = sim.edge_congestion_x1000[base_e + bin];
            if let Some(bt) = base_t {
                val = val.max(sim.edge_congestion_x1000[bt + bin]);
            }
            buf[cursor..cursor + 2].copy_from_slice(&val.to_le_bytes());
            cursor += 2;
        }
    }

    buf
}

/// Encodes sampled agent trajectories into a 4-byte-aligned binary buffer (`URTR`)
/// ready for zero-copy upload to `deck.gl` `TripsLayer` (`COORDINATE_SYSTEM.METER_OFFSETS`).
///
/// Header (36 bytes in v2):
/// - `[0..4]` magic `"URTR"`
/// - `[4..8]` version `2`
/// - `[8..12]` `num_trips`
/// - `[12..16]` `num_vertices`
/// - `[16..20]` `offsets_byte_off` (`u32[num_trips + 1]`)
/// - `[20..24]` `positions_byte_off` (`f32[num_vertices * 2]`)
/// - `[24..28]` `timestamps_byte_off` (`f32[num_vertices]`)
/// - `[28..32]` `modes_byte_off` (`u8[num_trips]`, padded to 4B)
/// - `[32..36]` `trip_ids_byte_off` (`u32[num_trips]`, `u32::MAX` for scheduled PT vehicles)
pub fn encode_trajectories_binary(world: &CityWorld, sim: &SimOutput) -> Vec<u8> {
    // Expand each edge traversal into its polyline endpoints with linearly interpolated timestamps.
    // To keep GPU buffers compact, emit start + midpoint (for curved edges) + end per edge.
    let mut offsets: Vec<u32> = Vec::with_capacity(sim.sampled_trajectories.len() + 1);
    let mut positions: Vec<f32> = Vec::new();
    let mut timestamps: Vec<f32> = Vec::new();
    let mut modes: Vec<u8> = Vec::with_capacity(sim.sampled_trajectories.len());
    let mut trip_ids: Vec<u32> = Vec::with_capacity(sim.sampled_trajectories.len());

    const MAX_URTR_VERTICES: usize = 2_500_000;
    const RESERVED_TRANSIT_VERTICES: usize = 250_000;
    let max_surface_vertices = MAX_URTR_VERTICES - RESERVED_TRANSIT_VERTICES;

    for traj in &sim.sampled_trajectories {
        if traj.edges.is_empty() {
            continue;
        }
        if timestamps.len() >= max_surface_vertices {
            break;
        }
        let Ok(start_v) = u32::try_from(timestamps.len()) else {
            break;
        };
        let mut emitted_first = false;

        for &(edge_id, t_enter, t_exit) in &traj.edges {
            let pts = world.geometry.edge_points(edge_id);
            if pts.len() < 2 {
                continue;
            }
            let dt = (t_exit - t_enter).max(0.5);
            if !emitted_first {
                positions.push(pts[0].x);
                positions.push(pts[0].y);
                timestamps.push(t_enter);
                emitted_first = true;
            }
            if pts.len() == 2 {
                let last = pts[1];
                positions.push(last.x);
                positions.push(last.y);
                timestamps.push(t_exit);
            } else {
                // Emit interior vertices ONLY when lateral deviation from chord exceeds 2.5m
                // (cuts URTR GPU payload by ~2.5-3.5x on dense OSM curves with visually identical paths!)
                let total_len = world.graph.edge_length_m[edge_id.as_usize()].max(0.5);
                let mut accum = 0.0f32;
                let mut last_emitted = pts[0];
                let end_pt = pts[pts.len() - 1];
                for i in 1..pts.len() {
                    accum += pts[i - 1].distance_to(pts[i]);
                    let is_last = i + 1 == pts.len();
                    if !is_last {
                        // Perpendicular distance from `pts[i]` to chord `(last_emitted -> end_pt)`
                        let ax = end_pt.x - last_emitted.x;
                        let ay = end_pt.y - last_emitted.y;
                        let chord_len2 = ax * ax + ay * ay;
                        let dev2 = if chord_len2 > 1e-3 {
                            let cross = (pts[i].x - last_emitted.x) * ay
                                - (pts[i].y - last_emitted.y) * ax;
                            (cross * cross) / chord_len2
                        } else {
                            pts[i].distance_sq(last_emitted)
                        };
                        if dev2 < 6.25 {
                            continue;
                        }
                    }
                    let frac = (accum / total_len).clamp(0.0, 1.0);
                    let ts = if is_last { t_exit } else { t_enter + dt * frac };
                    positions.push(pts[i].x);
                    positions.push(pts[i].y);
                    timestamps.push(ts);
                    last_emitted = pts[i];
                }
            }
        }

        if timestamps.len() > max_surface_vertices {
            positions.truncate((start_v as usize) * 2);
            timestamps.truncate(start_v as usize);
            break;
        }
        let Ok(end_v) = u32::try_from(timestamps.len()) else {
            positions.truncate((start_v as usize) * 2);
            timestamps.truncate(start_v as usize);
            break;
        };
        if end_v >= start_v + 2 {
            offsets.push(start_v);
            modes.push(traj.mode);
            trip_ids.push(traj.trip_index);
        } else {
            // Roll back degenerate trajectory
            positions.truncate((start_v as usize) * 2);
            timestamps.truncate(start_v as usize);
        }
    }

    // Append scheduled transit vehicle runs (Metro trains, Trams, Buses) within reserved URTR budget
    for dt in &sim.transit_trajectories {
        if dt.points_xy.len() < 2 || dt.points_xy.len() != dt.timestamps_s.len() {
            continue;
        }
        if timestamps.len().saturating_add(dt.points_xy.len()) > MAX_URTR_VERTICES {
            break;
        }
        let Ok(start_v) = u32::try_from(timestamps.len()) else {
            break;
        };
        for (pt, &ts) in dt.points_xy.iter().zip(dt.timestamps_s.iter()) {
            positions.push(pt.x);
            positions.push(pt.y);
            timestamps.push(ts);
        }
        offsets.push(start_v);
        modes.push(dt.mode);
        trip_ids.push(u32::MAX);
    }

    let num_trips = modes.len();
    let num_vertices = timestamps.len();
    let num_vertices_u32 = u32::try_from(num_vertices).expect("URTR vertex count fits in u32");
    offsets.push(num_vertices_u32);

    let header_len = 36usize;
    let offsets_off = header_len;
    let offsets_bytes = (num_trips + 1) * 4;
    let positions_off = align4(offsets_off + offsets_bytes);
    let positions_bytes = num_vertices * 2 * 4;
    let timestamps_off = align4(positions_off + positions_bytes);
    let timestamps_bytes = num_vertices * 4;
    let modes_off = align4(timestamps_off + timestamps_bytes);
    let trip_ids_off = align4(modes_off + num_trips);
    let total_bytes = align4(trip_ids_off + num_trips * 4);

    let num_trips_u32 = u32::try_from(num_trips).expect("URTR trip count fits in u32");
    let offsets_off_u32 = u32::try_from(offsets_off).expect("URTR offsets_off fits in u32");
    let positions_off_u32 = u32::try_from(positions_off).expect("URTR positions_off fits in u32");
    let timestamps_off_u32 =
        u32::try_from(timestamps_off).expect("URTR timestamps_off fits in u32");
    let modes_off_u32 = u32::try_from(modes_off).expect("URTR modes_off fits in u32");
    let trip_ids_off_u32 = u32::try_from(trip_ids_off).expect("URTR trip_ids_off fits in u32");

    let mut buf = vec![0u8; total_bytes];
    buf[0..4].copy_from_slice(&TRIPS_BIN_MAGIC);
    buf[4..8].copy_from_slice(&TRIPS_BIN_VERSION.to_le_bytes());
    buf[8..12].copy_from_slice(&num_trips_u32.to_le_bytes());
    buf[12..16].copy_from_slice(&num_vertices_u32.to_le_bytes());
    buf[16..20].copy_from_slice(&offsets_off_u32.to_le_bytes());
    buf[20..24].copy_from_slice(&positions_off_u32.to_le_bytes());
    buf[24..28].copy_from_slice(&timestamps_off_u32.to_le_bytes());
    buf[28..32].copy_from_slice(&modes_off_u32.to_le_bytes());
    buf[32..36].copy_from_slice(&trip_ids_off_u32.to_le_bytes());

    for (i, &off) in offsets.iter().enumerate() {
        let p = offsets_off + i * 4;
        buf[p..p + 4].copy_from_slice(&off.to_le_bytes());
    }
    for (i, &v) in positions.iter().enumerate() {
        let p = positions_off + i * 4;
        buf[p..p + 4].copy_from_slice(&v.to_le_bytes());
    }
    for (i, &ts) in timestamps.iter().enumerate() {
        let p = timestamps_off + i * 4;
        buf[p..p + 4].copy_from_slice(&ts.to_le_bytes());
    }
    buf[modes_off..modes_off + num_trips].copy_from_slice(&modes);
    for (i, &tid) in trip_ids.iter().enumerate() {
        let p = trip_ids_off + i * 4;
        buf[p..p + 4].copy_from_slice(&tid.to_le_bytes());
    }

    buf
}
