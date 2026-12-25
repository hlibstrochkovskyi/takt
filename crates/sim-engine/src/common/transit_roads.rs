use crate::common::{routing_period, NUM_ROUTING_PERIODS, PERIOD_HOURS, SECONDS_PER_DAY};
use core_types::RoadGraph;
use transit_model::{TransitLine, TransitMode, TransitNetwork};

/// Edges on which a dedicated bus or tram lane takes one car lane. Single-lane streets stay
/// mixed traffic.
pub fn dedicated_lane_edges(graph: &RoadGraph, net: &TransitNetwork) -> Vec<bool> {
    let mut mask = vec![false; graph.num_edges()];
    for line in net.lines.iter().filter(|l| l.dedicated_lane) {
        for e in street_edges(line).filter(|&e| graph.edge_lanes[e] >= 2) {
            mask[e] = true;
        }
    }
    mask
}

/// Road capacity taken by buses and trams in mixed traffic, in passenger car units per second
/// by edge and period. Empty if no line runs on a street.
pub fn mixed_traffic_pcu(
    graph: &RoadGraph,
    net: &TransitNetwork,
) -> Vec<[f32; NUM_ROUTING_PERIODS]> {
    let mut pcu = vec![[0.0f32; NUM_ROUTING_PERIODS]; graph.num_edges()];
    let mut any = false;
    for line in &net.lines {
        let weight = match line.mode {
            TransitMode::Metro => continue,
            TransitMode::Tram => 3.5,
            TransitMode::Bus | TransitMode::Brt => 2.5,
        };
        let departures = departures_by_period(line);
        for e in street_edges(line) {
            if line.dedicated_lane && graph.edge_lanes[e] > 1 {
                continue;
            }
            any = true;
            for p in 0..NUM_ROUTING_PERIODS {
                pcu[e][p] += weight * departures[p] / (PERIOD_HOURS[p] * 3600.0);
            }
        }
    }
    if any {
        pcu
    } else {
        Vec::new()
    }
}

fn street_edges(line: &TransitLine) -> impl Iterator<Item = usize> + '_ {
    line.forward_edges
        .iter()
        .chain(&line.reverse_edges)
        .map(|e| e.as_usize())
}

/// Departures per direction in each routing period.
fn departures_by_period(line: &TransitLine) -> [f32; NUM_ROUTING_PERIODS] {
    let mut departures = [0.0f32; NUM_ROUTING_PERIODS];
    if line.timetable.is_empty() {
        let mut start = 0;
        for (count, hours) in departures.iter_mut().zip(PERIOD_HOURS) {
            let end = start + hours as u32 * 3600;
            *count = line.service.departures_between(start, end);
            start = end;
        }
    } else {
        let starts = line
            .timetable
            .iter()
            .filter_map(|run| Some(run.first()?[1]));
        for start in starts.filter(|&s| s < SECONDS_PER_DAY) {
            departures[routing_period(start)] += 1.0;
        }
    }
    departures
}
