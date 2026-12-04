use core_types::CityWorld;

pub const ROADS_BIN_MAGIC: [u8; 4] = *b"URDS";
pub const ROADS_BIN_VERSION: u32 = 1;
const HEADER_LEN: usize = 36;

#[inline]
fn align4(len: usize) -> usize {
    (len + 3) & !3
}

/// Packs the directed road graph into a 4-byte-aligned binary buffer ready for
/// zero-copy TypedArray views in `deck.gl` (`COORDINATE_SYSTEM.METER_OFFSETS`).
///
/// Layout (all little-endian, every section starts at a multiple of 4 bytes):
/// - `[0..36]` header: magic, version, num_edges, num_vertices,
///   offsets_off, positions_off, road_class_off, grade_x10_off, lanes_off
/// - `point_offsets`: `[u32; num_edges + 1]`
/// - `positions_xy`: `[f32; num_vertices * 2]` (local ENU meters)
/// - `road_classes`: `[u8; num_edges]` (padded to 4B)
/// - `max_grades_x10`: `[u16; num_edges]` (padded to 4B)
/// - `lanes`: `[u8; num_edges]` (padded to 4B)
pub fn encode_roads_binary(world: &CityWorld) -> Vec<u8> {
    // Deduplicate opposite twin edges for rendering (keep edge_id < twin_id, or all one-way edges)
    // so two-way streets aren't drawn twice on GPU, while preserving worst-case grade!
    let total_edges = world.graph.num_edges();
    let mut render_edges: Vec<usize> = Vec::with_capacity(total_edges);
    let mut num_vertices = 0usize;

    for e in 0..total_edges {
        let twin = world.graph.edge_twins[e];
        if twin.is_valid() && (twin.as_usize() < e) {
            continue;
        }
        render_edges.push(e);
        let p0 = world.geometry.point_offsets[e] as usize;
        let p1 = world.geometry.point_offsets[e + 1] as usize;
        num_vertices += p1 - p0;
    }

    let num_edges = render_edges.len();
    let offsets_off = HEADER_LEN;
    let offsets_bytes = (num_edges + 1) * 4;
    let positions_off = align4(offsets_off + offsets_bytes);
    let positions_bytes = num_vertices * 2 * 4;
    let road_class_off = align4(positions_off + positions_bytes);
    let road_class_bytes = align4(num_edges);
    let grade_x10_off = align4(road_class_off + road_class_bytes);
    let grade_x10_bytes = align4(num_edges * 2);
    let lanes_off = align4(grade_x10_off + grade_x10_bytes);
    let total_bytes = align4(lanes_off + num_edges);

    let mut buf = vec![0u8; total_bytes];

    // Write 36-byte header
    buf[0..4].copy_from_slice(&ROADS_BIN_MAGIC);
    buf[4..8].copy_from_slice(&ROADS_BIN_VERSION.to_le_bytes());
    buf[8..12].copy_from_slice(&(num_edges as u32).to_le_bytes());
    buf[12..16].copy_from_slice(&(num_vertices as u32).to_le_bytes());
    buf[16..20].copy_from_slice(&(offsets_off as u32).to_le_bytes());
    buf[20..24].copy_from_slice(&(positions_off as u32).to_le_bytes());
    buf[24..28].copy_from_slice(&(road_class_off as u32).to_le_bytes());
    buf[28..32].copy_from_slice(&(grade_x10_off as u32).to_le_bytes());
    buf[32..36].copy_from_slice(&(lanes_off as u32).to_le_bytes());

    let mut v_cursor = 0u32;
    let mut pos_byte = positions_off;

    for (out_idx, &e) in render_edges.iter().enumerate() {
        let off_byte = offsets_off + out_idx * 4;
        buf[off_byte..off_byte + 4].copy_from_slice(&v_cursor.to_le_bytes());

        let p0 = world.geometry.point_offsets[e] as usize;
        let p1 = world.geometry.point_offsets[e + 1] as usize;
        for pt in &world.geometry.points_xy[p0..p1] {
            buf[pos_byte..pos_byte + 4].copy_from_slice(&pt.x.to_le_bytes());
            buf[pos_byte + 4..pos_byte + 8].copy_from_slice(&pt.y.to_le_bytes());
            pos_byte += 8;
            v_cursor += 1;
        }

        buf[road_class_off + out_idx] = world.graph.edge_road_class[e] as u8;

        let grade = world.graph.edge_max_grade_pct[e].clamp(0.0, 99.9);
        let grade_x10 = (grade * 10.0).round() as u16;
        let g_byte = grade_x10_off + out_idx * 2;
        buf[g_byte..g_byte + 2].copy_from_slice(&grade_x10.to_le_bytes());

        let twin = world.graph.edge_twins[e];
        let total_lanes = if twin.is_valid() {
            world.graph.edge_lanes[e].saturating_add(world.graph.edge_lanes[twin.as_usize()])
        } else {
            world.graph.edge_lanes[e]
        };
        buf[lanes_off + out_idx] = total_lanes;
    }

    // Final sentinel offset
    let last_off_byte = offsets_off + num_edges * 4;
    buf[last_off_byte..last_off_byte + 4].copy_from_slice(&v_cursor.to_le_bytes());

    buf
}
