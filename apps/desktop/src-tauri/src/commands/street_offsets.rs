//! Draws lines that share a street next to each other instead of on top of each other.

use core_types::{CityWorld, EdgeId, MetersXY};
use std::collections::BTreeMap;
use transit_model::{TransitLine, TransitMode, TransitNetwork};

/// Lines that share a street are squeezed into this width.
const MAX_BUNDLE_WIDTH_M: f32 = 38.0;
/// A line moves to its new side within this distance of a junction.
const RAMP_M: f32 = 10.0;

/// A street without its direction: both of its nodes, the smaller one first.
type Street = (u32, u32);

/// A line on a street, and whether it runs from the smaller to the larger node.
#[derive(Clone, Copy)]
struct Use {
    line: usize,
    upwards: bool,
}

/// Offsets to the right of the centre of a street, seen in the direction `upwards`.
struct Bundle {
    upwards: bool,
    offsets: BTreeMap<usize, f32>,
}

/// Paths of all lines on the surface, `None` for tunnels and lines without a route.
pub fn surface_paths(world: &CityWorld, network: &TransitNetwork) -> Vec<Option<Vec<[f32; 3]>>> {
    let bundles = bundles(world, network);
    let lines = network.lines.iter().enumerate();
    lines
        .map(|(index, line)| {
            on_surface(line).then(|| {
                let (points, offsets) = path_with_offsets(world, line, &bundles, index);
                shift_sideways(&points, &offsets)
            })
        })
        .collect()
}

fn on_surface(line: &TransitLine) -> bool {
    line.metro_profile.is_none() && !line.forward_edges.is_empty()
}

/// Width of a line on the map with the gap to the next one.
fn width_m(mode: TransitMode) -> f32 {
    match mode {
        TransitMode::Tram | TransitMode::Brt => 10.5,
        TransitMode::Bus => 7.5,
        TransitMode::Metro => 12.0,
    }
}

/// Order of the modes from one side of the street to the other.
fn rank(mode: TransitMode) -> u8 {
    match mode {
        TransitMode::Tram => 0,
        TransitMode::Brt => 1,
        TransitMode::Bus => 2,
        TransitMode::Metro => 3,
    }
}

fn street(world: &CityWorld, edge: EdgeId) -> (Street, bool) {
    let from = world.graph.edge_sources[edge.as_usize()].0;
    let to = world.graph.edge_targets[edge.as_usize()].0;
    ((from.min(to), from.max(to)), from <= to)
}

/// Offsets of the lines on every street that several of them use.
fn bundles(world: &CityWorld, network: &TransitNetwork) -> BTreeMap<Street, Bundle> {
    let mut uses: BTreeMap<Street, Vec<Use>> = BTreeMap::new();
    for (index, line) in network
        .lines
        .iter()
        .enumerate()
        .filter(|(_, line)| on_surface(line))
    {
        for &edge in &line.forward_edges {
            let (street, upwards) = street(world, edge);
            let on_street = uses.entry(street).or_default();
            if on_street.iter().all(|other| other.line != index) {
                on_street.push(Use {
                    line: index,
                    upwards,
                });
            }
        }
    }
    let shared = uses
        .into_iter()
        .filter(|(_, on_street)| on_street.len() > 1);
    shared
        .map(|(street, on_street)| (street, arrange(network, on_street)))
        .collect()
}

/// Places the lines side by side. The first one defines what is right and left, so the lines keep
/// their sides along the whole corridor whatever the numbers of its nodes are.
fn arrange(network: &TransitNetwork, mut on_street: Vec<Use>) -> Bundle {
    let line = |on_street: &Use| &network.lines[on_street.line];
    on_street.sort_by_key(|u| (rank(line(u).mode), line(u).id.0));
    let total: f32 = on_street.iter().map(|u| width_m(line(u).mode)).sum();
    let squeeze = (MAX_BUNDLE_WIDTH_M / total).min(1.0);
    let mut left = -0.5 * total;
    let mut offsets = BTreeMap::new();
    for on_street in &on_street {
        let width = width_m(line(on_street).mode);
        offsets.insert(on_street.line, (left + 0.5 * width) * squeeze);
        left += width;
    }
    Bundle {
        upwards: on_street[0].upwards,
        offsets,
    }
}

fn offset_on(
    world: &CityWorld,
    bundles: &BTreeMap<Street, Bundle>,
    edge: EdgeId,
    line: usize,
) -> f32 {
    let (street, upwards) = street(world, edge);
    let Some(bundle) = bundles.get(&street) else {
        return 0.0;
    };
    let offset = bundle.offsets.get(&line).copied().unwrap_or(0.0);
    if upwards == bundle.upwards {
        offset
    } else {
        -offset
    }
}

/// Points of the route and the offset at each of them. At junctions where the offset changes, the
/// line meets the average of both sides.
fn path_with_offsets(
    world: &CityWorld,
    line: &TransitLine,
    bundles: &BTreeMap<Street, Bundle>,
    index: usize,
) -> (Vec<MetersXY>, Vec<f32>) {
    let edges = &line.forward_edges;
    let offsets: Vec<f32> = edges
        .iter()
        .map(|&edge| offset_on(world, bundles, edge, index))
        .collect();
    let mut path: Vec<(MetersXY, f32)> = Vec::new();
    for (i, &edge) in edges.iter().enumerate() {
        let points = world.geometry.edge_points(edge);
        let (Some(&first), Some(&last)) = (points.first(), points.last()) else {
            continue;
        };
        let own = offsets[i];
        let before = if i > 0 { offsets[i - 1] } else { own };
        let after = offsets.get(i + 1).copied().unwrap_or(own);
        push(&mut path, first, 0.5 * (before + own));
        if points.len() > 2 {
            for &point in &points[1..points.len() - 1] {
                push(&mut path, point, own);
            }
        } else {
            let length = first.distance_to(last);
            let ramp = RAMP_M / length.max(1.0);
            let between = |share: f32| {
                let (dx, dy) = (last.x - first.x, last.y - first.y);
                MetersXY::new(first.x + dx * share, first.y + dy * share)
            };
            if ramp < 0.45 && before != own {
                push(&mut path, between(ramp), own);
            }
            if ramp < 0.45 && after != own {
                push(&mut path, between(1.0 - ramp), own);
            }
        }
        push(&mut path, last, 0.5 * (own + after));
    }
    path.into_iter().unzip()
}

/// Adds a point unless the path is there already.
fn push(path: &mut Vec<(MetersXY, f32)>, point: MetersXY, offset: f32) {
    if path
        .last()
        .is_none_or(|(last, _)| last.distance_sq(point) >= 1e-4)
    {
        path.push((point, offset));
    }
}

/// Moves every point to the right by its offset, at bends along the bisector of the angle.
fn shift_sideways(points: &[MetersXY], offsets: &[f32]) -> Vec<[f32; 3]> {
    let right = |from: MetersXY, to: MetersXY| {
        let length = from.distance_to(to).max(1e-4);
        ((to.y - from.y) / length, (from.x - to.x) / length)
    };
    let last = points.len().saturating_sub(1);
    let shift = |i: usize| {
        if offsets[i] == 0.0 || last == 0 {
            return (0.0, 0.0);
        }
        let before = right(points[i.max(1) - 1], points[i.max(1)]);
        let after = right(points[i.min(last - 1)], points[i.min(last - 1) + 1]);
        let sum = (before.0 + after.0, before.1 + after.1);
        let length = (sum.0 * sum.0 + sum.1 * sum.1).sqrt();
        if length < 0.25 {
            // The line turns around, so there is no bisector.
            return after;
        }
        let bisector = (sum.0 / length, sum.1 / length);
        let cos_half_angle = bisector.0 * after.0 + bisector.1 * after.1;
        let stretch = 1.0 / cos_half_angle.max(0.65);
        (bisector.0 * stretch, bisector.1 * stretch)
    };
    let shifted = points.iter().enumerate().map(|(i, point)| {
        let (x, y) = shift(i);
        [point.x + x * offsets[i], point.y + y * offsets[i], 0.0]
    });
    shifted.collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_types::synthetic::build_grid_city;
    use transit_model::LockState;

    fn add(network: &mut TransitNetwork, world: &CityWorld, mode: TransitMode, ends: [usize; 2]) {
        let ends = ends.map(|node| world.graph.node_xy[node]);
        let lock = LockState::Proposed;
        network
            .add_line_from_waypoints(world, "L".into(), mode, &ends, false, false, lock, None)
            .unwrap();
    }

    #[test]
    fn a_line_on_its_own_stays_in_the_middle_of_the_street() {
        let world = build_grid_city(6, 300.0);
        let mut network = TransitNetwork::default();
        add(&mut network, &world, TransitMode::Brt, [0, 4]);
        let paths = surface_paths(&world, &network);
        let street_y = world.graph.node_xy[0].y;
        assert!(paths[0]
            .as_ref()
            .unwrap()
            .iter()
            .all(|p| (p[1] - street_y).abs() < 1e-3));
    }

    #[test]
    fn lines_keep_their_side_of_a_shared_street_in_both_directions() {
        let world = build_grid_city(6, 300.0);
        let mut network = TransitNetwork::default();
        add(&mut network, &world, TransitMode::Brt, [0, 4]);
        add(&mut network, &world, TransitMode::Bus, [4, 0]);
        let paths = surface_paths(&world, &network);
        let street_y = world.graph.node_xy[0].y;
        let sides = |line: usize| -> Vec<f32> {
            paths[line]
                .as_ref()
                .unwrap()
                .iter()
                .map(|p| p[1] - street_y)
                .collect()
        };
        let (brt, bus) = (sides(0), sides(1));
        assert!(brt.iter().all(|y| (y - brt[0]).abs() < 1e-3));
        assert!(bus.iter().all(|y| (y - bus[0]).abs() < 1e-3));
        // Half of both widths.
        assert!(
            ((brt[0] - bus[0]).abs() - 9.0).abs() < 1e-3,
            "{} {}",
            brt[0],
            bus[0]
        );
        assert!(brt[0] * bus[0] < 0.0);
    }
}
