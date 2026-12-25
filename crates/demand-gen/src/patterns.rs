use crate::trips::Synthesis;
use crate::zones::Zone;
use core_types::MetersXY;
use serde::{Deserialize, Serialize};
use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::ops::Range;

/// Demand of one zone.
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

/// Trips from one zone to another.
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

/// Shorter relations are of no interest for public transport.
const MIN_DISTANCE_M: f32 = 350.0;
const AM_PEAK_S: Range<u32> = 6 * 3600..10 * 3600;
const PM_PEAK_S: Range<u32> = 15 * 3600..19 * 3600;

/// Adds up the trips of each zone and lists the `max_lines` busiest relations between zones.
pub(crate) fn extract(zones: &[Zone], synthesis: &Synthesis, max_lines: usize) -> DemandPatterns {
    let trips = &synthesis.trips;
    let scale = trips.agent_scale.max(1) as u32;
    let mut summaries: Vec<H3ZoneSummary> = zones
        .iter()
        .zip(0..)
        .map(|(zone, i)| H3ZoneSummary {
            zone_idx: i,
            h3_index: zone.cell.to_string(),
            center_xy: zone.center_xy,
            ring_xy: zone.ring_xy.clone(),
            residents: synthesis.residents[i as usize],
            jobs: synthesis.jobs[i as usize],
            daily_departures: 0,
            daily_arrivals: 0,
        })
        .collect();
    let mut relations: BTreeMap<(u16, u16), DesireLine> = BTreeMap::new();
    for i in 0..trips.len() {
        let (from, to) = (trips.origin_zone[i], trips.dest_zone[i]);
        summaries[from as usize].daily_departures += scale;
        summaries[to as usize].daily_arrivals += scale;
        let (from_xy, to_xy) = (zones[from as usize].center_xy, zones[to as usize].center_xy);
        let line = relations.entry((from, to)).or_insert_with(|| DesireLine {
            from_zone: from,
            to_zone: to,
            from_xy,
            to_xy,
            distance_m: from_xy.distance_to(to_xy),
            daily_trips: 0,
            am_peak_trips: 0,
            pm_peak_trips: 0,
        });
        line.daily_trips += scale;
        if AM_PEAK_S.contains(&trips.departure_s[i]) {
            line.am_peak_trips += scale;
        }
        if PM_PEAK_S.contains(&trips.departure_s[i]) {
            line.pm_peak_trips += scale;
        }
    }
    let mut lines: Vec<DesireLine> = relations
        .into_values()
        .filter(|line| line.distance_m >= MIN_DISTANCE_M)
        .collect();
    // The sort is stable, so equally busy relations stay in the order of their zones.
    lines.sort_by_key(|line| Reverse(line.daily_trips));
    lines.truncate(max_lines);
    DemandPatterns {
        zones: summaries,
        top_desire_lines: lines,
    }
}
