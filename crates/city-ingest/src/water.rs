use crate::osm_raw::OsmRawData;
use core_types::{LocalProj, MetersXY, WaterBody, WaterId};

/// Projects OSM water polygons into local ENU meters with precomputed AABBs.
/// Skips incomplete polygons with missing nodes and orders deterministically by `osm_id`.
pub fn extract_water_bodies(raw: &OsmRawData, proj: &LocalProj) -> Vec<WaterBody> {
    let mut sorted: Vec<_> = raw.water_polys.iter().collect();
    sorted.sort_by_key(|wp| wp.osm_id);

    let mut out = Vec::with_capacity(sorted.len());
    for wp in sorted {
        if wp.node_ids.iter().any(|id| !raw.nodes.contains_key(id)) {
            continue;
        }
        let ring: Vec<MetersXY> = wp
            .node_ids
            .iter()
            .map(|id| proj.to_local(raw.nodes[id]))
            .collect();
        if ring.len() < 3 {
            continue;
        }
        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        for p in &ring {
            min_x = min_x.min(p.x);
            min_y = min_y.min(p.y);
            max_x = max_x.max(p.x);
            max_y = max_y.max(p.y);
        }
        out.push(WaterBody {
            id: WaterId::new(out.len() as u32),
            outer_ring: ring,
            bbox_min: MetersXY::new(min_x, min_y),
            bbox_max: MetersXY::new(max_x, max_y),
            is_river: wp.is_river,
        });
    }
    out
}
