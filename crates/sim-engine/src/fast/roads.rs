use crate::common::{
    dedicated_lane_edges, implied_load, mixed_traffic_pcu, volume_delay_s, NUM_ROUTING_PERIODS,
};
use core_types::{CityWorld, EdgeId};
use rayon::prelude::*;
use transit_model::TransitNetwork;

/// Person trips by car, `[period][edge]`.
pub(super) type EdgeVolumes = Vec<Vec<f32>>;

/// Part of a local change in demand or capacity that remains on the link. Drivers who switch to
/// or from parallel streets absorb the rest. Applied as an exponent to relative changes.
const LOCAL_SHARE: f32 = 0.5;

/// Relative capacity demand of cars per edge and period when transit takes road space, 1 where
/// nothing changes. `None` if no line uses a street.
pub(super) fn capacity_pressure(
    world: &CityWorld,
    net: &TransitNetwork,
) -> Option<Vec<[f32; NUM_ROUTING_PERIODS]>> {
    let graph = &world.graph;
    if net.lines.iter().all(|l| l.forward_edges.is_empty()) {
        return None;
    }
    let dedicated = dedicated_lane_edges(graph, net);
    let pcu = mixed_traffic_pcu(graph, net);
    let pressure = (0..graph.num_edges())
        .map(|e| {
            let shared = pcu.get(e).copied().unwrap_or_default();
            if !dedicated[e] && shared == [0.0; NUM_ROUTING_PERIODS] {
                return [1.0; NUM_ROUTING_PERIODS];
            }
            let lanes = graph.edge_lanes[e].max(1) as f32;
            let capacity = graph
                .edge_outflow_capacity_vps(EdgeId::new(e as u32))
                .max(1e-3);
            let open = capacity * (lanes - f32::from(u8::from(dedicated[e]))) / lanes;
            shared.map(|pcu| capacity / (open - pcu).max(0.25 * open))
        })
        .collect();
    Some(pressure)
}

/// Link times after demand changed from `before` to `after` and capacity by `pressure`. Loads
/// are read off the baseline times, so an unchanged link keeps its simulated time.
pub(super) fn respond(
    free_flow_s: &[f32],
    baseline_tt: &[Vec<f32>],
    pressure: Option<&[[f32; NUM_ROUTING_PERIODS]]>,
    demand: Option<(&EdgeVolumes, &EdgeVolumes)>,
) -> Vec<Vec<f32>> {
    baseline_tt
        .par_iter()
        .enumerate()
        .map(|(p, baseline)| {
            let city_wide = demand.map_or(1.0, |(before, after)| {
                let total = |v: &EdgeVolumes| v[p].iter().map(|&v| v as f64).sum::<f64>();
                (total(after) / total(before).max(1e-6)) as f32
            });
            let city_wide = if city_wide > 0.0 { city_wide } else { 1.0 };
            baseline
                .iter()
                .enumerate()
                .map(|(e, &time_s)| {
                    let squeeze = pressure.map_or(1.0, |c| c[e][p]);
                    let volume = match demand {
                        Some((before, after)) if before[p][e] > 0.0 => after[p][e] / before[p][e],
                        _ => city_wide,
                    };
                    let change =
                        city_wide * (volume / city_wide * squeeze).max(0.0).powf(LOCAL_SHARE);
                    if (change - 1.0).abs() < 1e-4 {
                        return time_s;
                    }
                    let free = free_flow_s[e];
                    volume_delay_s(free, implied_load(free, time_s) * change)
                })
                .collect()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unchanged_links_keep_their_time_and_relief_never_beats_free_flow() {
        let free = vec![10.0f32; 4];
        let baseline = vec![vec![10.0, 11.0, 200.0, 11.0]];
        let before = vec![vec![100.0; 4]];
        let same = respond(&free, &baseline, None, Some((&before, &before)));
        assert_eq!(same, baseline);

        let after = vec![vec![100.0, 50.0, 80.0, 0.0]];
        let relieved = &respond(&free, &baseline, None, Some((&before, &after)))[0];
        assert!(relieved[1] < 11.0 && relieved[2] < 200.0);
        assert!(relieved.iter().all(|&t| t >= 10.0));

        let mut squeeze = vec![[1.0; NUM_ROUTING_PERIODS]; 4];
        squeeze[2] = [2.0; NUM_ROUTING_PERIODS];
        let narrowed = &respond(&free, &baseline, Some(&squeeze), None)[0];
        assert_eq!(narrowed[1], 11.0);
        assert!(narrowed[2] > 200.0);
    }
}
