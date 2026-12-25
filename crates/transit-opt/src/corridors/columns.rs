use super::{city_span_m, project, CandidateCorridor, CorridorRole};
use core_types::{CityWorld, MetersXY};
use demand_gen::DemandModel;

/// New corridors for the zone pairs that still produce the most car traffic: through the centre
/// if it is on the way, past it if not, and to the centre for short trips.
/// `pairs` holds two zones and their traffic, the busiest first.
pub(crate) fn corridors_for_unmet_trips(
    world: &CityWorld,
    demand: &DemandModel,
    known: &[CandidateCorridor],
    hubs: &[MetersXY],
    pairs: &[(u16, u16, f32)],
    limit: usize,
) -> Vec<CandidateCorridor> {
    const DUPLICATE_RADIUS_M: f32 = 750.0;
    let zones = &demand.patterns.zones;
    let span_m = city_span_m(zones);
    let shortest_direct_m = (span_m * 0.22).clamp(1800.0, 3200.0);
    let shortest_feeder_m = (span_m * 0.14).clamp(1300.0, 2200.0);
    let Some((&centre, other_hubs)) = hubs.split_first() else {
        return Vec::new();
    };

    let mut found: Vec<CandidateCorridor> = Vec::new();
    for &(from, to, _) in pairs {
        if found.len() >= limit {
            break;
        }
        let (a, b) = (zones[from as usize].center_xy, zones[to as usize].center_xy);
        let (role, points) = if a.distance_to(b) < shortest_direct_m {
            let further = |x: MetersXY, y: MetersXY| {
                if x.distance_to(centre) >= y.distance_to(centre) {
                    x
                } else {
                    y
                }
            };
            (CorridorRole::Feeder, vec![further(a, b), centre])
        } else if is_on_the_way(centre, a, b, 1500.0, 1.28) {
            (CorridorRole::Trunk, vec![a, centre, b])
        } else {
            let hub = other_hubs
                .iter()
                .find(|&&hub| is_on_the_way(hub, a, b, 900.0, 1.22));
            let points = [a].into_iter().chain(hub.copied()).chain([b]).collect();
            (CorridorRole::Ring, points)
        };
        let (start, end) = (points[0], points[points.len() - 1]);
        let too_short = role == CorridorRole::Feeder && start.distance_to(end) < shortest_feeder_m;
        let duplicate = known
            .iter()
            .chain(&found)
            .any(|c| c.connects(start, end, DUPLICATE_RADIUS_M));
        if !too_short && !duplicate {
            let label = format!("Unmet {role:?} {}", found.len() + 1);
            found.push(CandidateCorridor::new(world, role, label, points));
        }
    }
    found
}

/// True if a line from `a` to `b` can pass `hub` without a long detour. The hub must not be next
/// to one of the ends.
fn is_on_the_way(
    hub: MetersXY,
    a: MetersXY,
    b: MetersXY,
    max_distance_m: f32,
    max_detour: f32,
) -> bool {
    const MIN_GAP_M: f32 = 700.0;
    let (first, second) = (a.distance_to(hub), hub.distance_to(b));
    project(hub, a, b).1 <= max_distance_m
        && first + second <= max_detour * a.distance_to(b)
        && first.min(second) >= MIN_GAP_M
}
