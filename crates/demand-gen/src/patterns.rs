use crate::od_model::{H3Zone, TripTable};
use core_types::MetersXY;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Per-H3-zone demand summary for 3D hex heatmaps and optimizer hub selection.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct H3ZoneSummary {
    pub zone_idx: u16,
    pub h3_index: String,
    pub center_xy: MetersXY,
    pub ring_xy: Vec<MetersXY>,
    pub residents: u32,
    pub jobs: u32,
    pub daily_departures: u32,
    pub daily_arrivals: u32,
}

/// Top aggregated origin-to-destination demand corridor (Desire Line).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DesireLine {
    pub from_zone: u16,
    pub to_zone: u16,
    pub from_xy: MetersXY,
    pub to_xy: MetersXY,
    pub distance_m: f32,
    pub daily_trips: u32,
    pub am_peak_trips: u32,
    pub pm_peak_trips: u32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DemandPatterns {
    pub zones: Vec<H3ZoneSummary>,
    pub top_desire_lines: Vec<DesireLine>,
}

/// Extracts H3 zone demand distributions and top-K Desire Line corridors from synthesized trips.
pub fn extract_demand_patterns(
    zones: &[H3Zone],
    trips: &TripTable,
    zone_residents: &[u32],
    zone_jobs: &[u32],
    max_desire_lines: usize,
) -> DemandPatterns {
    let z_count = zones.len();
    let scale = trips.agent_scale.max(1) as u32;
    let mut departures = vec![0u32; z_count];
    let mut arrivals = vec![0u32; z_count];

    // Key: (origin_zone, dest_zone) -> (daily, am_peak, pm_peak)
    let mut od_counts: BTreeMap<(u16, u16), (u32, u32, u32)> = BTreeMap::new();

    for i in 0..trips.len() {
        let oz = trips.origin_zone[i];
        let dz = trips.dest_zone[i];
        let dep = trips.departure_s[i];
        departures[oz as usize] = departures[oz as usize].saturating_add(scale);
        arrivals[dz as usize] = arrivals[dz as usize].saturating_add(scale);

        if oz == dz {
            continue;
        }
        let is_am = (6 * 3600..10 * 3600).contains(&dep);
        let is_pm = (15 * 3600 + 1800..19 * 3600 + 1800).contains(&dep);
        let entry = od_counts.entry((oz, dz)).or_insert((0, 0, 0));
        entry.0 = entry.0.saturating_add(scale);
        if is_am {
            entry.1 = entry.1.saturating_add(scale);
        }
        if is_pm {
            entry.2 = entry.2.saturating_add(scale);
        }
    }

    let zone_summaries: Vec<H3ZoneSummary> = zones
        .iter()
        .enumerate()
        .map(|(idx, z)| H3ZoneSummary {
            zone_idx: z.zone_idx,
            h3_index: z.cell.to_string(),
            center_xy: z.center_xy,
            ring_xy: z.ring_xy.clone(),
            residents: zone_residents[idx],
            jobs: zone_jobs[idx],
            daily_departures: departures[idx],
            daily_arrivals: arrivals[idx],
        })
        .collect();

    let mut lines: Vec<DesireLine> = od_counts
        .into_iter()
        .filter_map(|((oz, dz), (daily, am, pm))| {
            let from_xy = zones[oz as usize].center_xy;
            let to_xy = zones[dz as usize].center_xy;
            let distance_m = from_xy.distance_to(to_xy);
            if distance_m < 350.0 {
                return None;
            }
            Some(DesireLine {
                from_zone: oz,
                to_zone: dz,
                from_xy,
                to_xy,
                distance_m,
                daily_trips: daily,
                am_peak_trips: am,
                pm_peak_trips: pm,
            })
        })
        .collect();

    // Deterministic sort by (daily_trips DESC, from_zone ASC, to_zone ASC)
    lines.sort_by(|a, b| {
        b.daily_trips
            .cmp(&a.daily_trips)
            .then_with(|| a.from_zone.cmp(&b.from_zone))
            .then_with(|| a.to_zone.cmp(&b.to_zone))
    });
    lines.truncate(max_desire_lines);

    DemandPatterns {
        zones: zone_summaries,
        top_desire_lines: lines,
    }
}
