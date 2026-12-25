//! Map layers as binary messages, which the window reads without parsing
//! (`apps/desktop/src/ipc/binary.ts`).
//!
//! A message starts with four letters for its kind, its version, two counts and the position of
//! each of its arrays. All numbers are little-endian, and arrays start at multiples of four bytes.

use crate::common::NUM_TIME_BINS;
use crate::meso::SimOutput;
use core_types::{CityWorld, EdgeId, MetersXY};

/// Points of all paths together. More are too much for the graphics memory of small computers.
const MAX_PATH_POINTS: usize = 2_500_000;
/// Part of the points that is kept for transit vehicles.
const MAX_VEHICLE_POINTS: usize = 250_000;
/// Points closer than this to a straight line are left out of the paths.
const MAX_DEVIATION_M: f32 = 2.5;
/// Stands for the trip of a transit vehicle, which belongs to no single traveller.
const NO_TRIP: u32 = u32::MAX;

fn message<const N: usize>(
    kind: &[u8; 4],
    version: u32,
    counts: [usize; 2],
    arrays: [Vec<u8>; N],
) -> Vec<u8> {
    let mut position = 16 + 4 * N;
    let mut out = kind.to_vec();
    out.extend(version.to_le_bytes());
    for count in counts {
        out.extend((count as u32).to_le_bytes());
    }
    for array in &arrays {
        out.extend((position as u32).to_le_bytes());
        position += array.len().next_multiple_of(4);
    }
    out.reserve_exact(position - out.len());
    for array in arrays {
        out.extend(array);
        out.resize(out.len().next_multiple_of(4), 0);
    }
    out
}

fn u16_array(values: impl Iterator<Item = u16>) -> Vec<u8> {
    values.flat_map(u16::to_le_bytes).collect()
}

fn u32_array(values: impl Iterator<Item = u32>) -> Vec<u8> {
    values.flat_map(u32::to_le_bytes).collect()
}

fn f32_array(values: impl Iterator<Item = f32>) -> Vec<u8> {
    values.flat_map(f32::to_le_bytes).collect()
}

/// The edges to draw, each with its opposite direction: streets appear only once on the map.
fn streets(world: &CityWorld) -> Vec<(usize, Option<usize>)> {
    let twins = world.graph.edge_twins.iter().enumerate();
    twins
        .map(|(edge, twin)| (edge, twin.is_valid().then(|| twin.as_usize())))
        .filter(|&(edge, twin)| twin.is_none_or(|twin| twin >= edge))
        .collect()
}

/// Streets with their course, class, steepest grade in tenths of a percent and number of lanes.
pub fn encode_roads_binary(world: &CityWorld) -> Vec<u8> {
    let graph = &world.graph;
    let streets = streets(world);
    let points = |edge: usize| world.geometry.edge_points(EdgeId::new(edge as u32));
    let mut starts = vec![0u32];
    for &(edge, _) in &streets {
        starts.push(starts[starts.len() - 1] + points(edge).len() as u32);
    }
    let total = starts[streets.len()] as usize;
    let course = streets
        .iter()
        .flat_map(|&(edge, _)| points(edge))
        .flat_map(|p| [p.x, p.y]);
    let grades = streets
        .iter()
        .map(|&(edge, _)| (graph.edge_max_grade_pct[edge].clamp(0.0, 99.9) * 10.0).round() as u16);
    let lanes = streets.iter().map(|&(edge, twin)| {
        graph.edge_lanes[edge].saturating_add(twin.map_or(0, |twin| graph.edge_lanes[twin]))
    });
    let arrays = [
        u32_array(starts.iter().copied()),
        f32_array(course),
        streets
            .iter()
            .map(|&(edge, _)| graph.edge_road_class[edge] as u8)
            .collect(),
        u16_array(grades),
        lanes.collect(),
    ];
    message(b"URDS", 1, [streets.len(), total], arrays)
}

/// Congestion of the same streets in thousandths, for one time bin after the other. The worse
/// direction counts.
pub fn encode_edge_loads_binary(world: &CityWorld, sim: &SimOutput) -> Vec<u8> {
    let streets = streets(world);
    let congestion =
        |edge: usize, bin: usize| sim.edge_congestion_x1000[edge * NUM_TIME_BINS + bin];
    let loads = streets.iter().flat_map(|&(edge, twin)| {
        (0..NUM_TIME_BINS)
            .map(move |bin| congestion(edge, bin).max(twin.map_or(0, |twin| congestion(twin, bin))))
    });
    message(
        b"URTL",
        1,
        [streets.len(), NUM_TIME_BINS],
        [u16_array(loads)],
    )
}

/// Paths of the sampled travellers and of the transit vehicles, with a time for every point.
pub fn encode_trajectories_binary(world: &CityWorld, sim: &SimOutput) -> Vec<u8> {
    let mut paths = Paths::default();
    for traveller in &sim.sampled_trajectories {
        let course = simplified_course(world, &traveller.edges);
        let limit = MAX_PATH_POINTS - MAX_VEHICLE_POINTS;
        if !paths.add(
            course.into_iter(),
            traveller.mode,
            traveller.trip_index,
            limit,
        ) {
            break;
        }
    }
    for vehicle in &sim.transit_trajectories {
        let course = vehicle
            .points_xy
            .iter()
            .copied()
            .zip(vehicle.timestamps_s.iter().copied());
        if !paths.add(course, vehicle.mode, NO_TRIP, MAX_PATH_POINTS) {
            break;
        }
    }

    let counts = [paths.modes.len(), paths.times.len()];
    let end = paths.times.len() as u32;
    let arrays = [
        u32_array(paths.starts.into_iter().chain([end])),
        f32_array(paths.points.iter().flat_map(|p| [p.x, p.y])),
        f32_array(paths.times.into_iter()),
        paths.modes,
        u32_array(paths.trips.into_iter()),
    ];
    message(b"URTR", 2, counts, arrays)
}

#[derive(Default)]
struct Paths {
    /// First point of each path.
    starts: Vec<u32>,
    modes: Vec<u8>,
    trips: Vec<u32>,
    points: Vec<MetersXY>,
    times: Vec<f32>,
}

impl Paths {
    /// Adds a path of at least two points. Returns false if there would be more than `limit`
    /// points in all paths.
    fn add(
        &mut self,
        course: impl Iterator<Item = (MetersXY, f32)>,
        mode: u8,
        trip: u32,
        limit: usize,
    ) -> bool {
        let start = self.times.len();
        for (point, time) in course {
            self.points.push(point);
            self.times.push(time);
        }
        let fits = self.times.len() <= limit;
        if fits && self.times.len() >= start + 2 {
            self.starts.push(start as u32);
            self.modes.push(mode);
            self.trips.push(trip);
        } else {
            self.points.truncate(start);
            self.times.truncate(start);
        }
        fits
    }
}

/// Points and times along edges with the times of entering and leaving them.
fn simplified_course(world: &CityWorld, edges: &[(EdgeId, f32, f32)]) -> Vec<(MetersXY, f32)> {
    let mut course = Vec::new();
    for &(edge, enter_s, exit_s) in edges {
        let points = world.geometry.edge_points(edge);
        let end = points[points.len() - 1];
        if course.is_empty() {
            course.push((points[0], enter_s));
        }
        let length_m = world.graph.edge_length_m[edge.as_usize()].max(0.5);
        let duration_s = (exit_s - enter_s).max(0.5);
        let mut last = points[0];
        let mut distance_m = 0.0f32;
        for w in points[..points.len() - 1].windows(2) {
            distance_m += w[0].distance_to(w[1]);
            if squared_distance_from_line(w[1], last, end) >= MAX_DEVIATION_M * MAX_DEVIATION_M {
                let progress = (distance_m / length_m).clamp(0.0, 1.0);
                course.push((w[1], enter_s + duration_s * progress));
                last = w[1];
            }
        }
        course.push((end, exit_s));
    }
    course
}

fn squared_distance_from_line(p: MetersXY, a: MetersXY, b: MetersXY) -> f32 {
    let (dx, dy) = (b.x - a.x, b.y - a.y);
    let squared_length = dx * dx + dy * dy;
    if squared_length <= 1e-3 {
        return p.distance_sq(a);
    }
    let cross = (p.x - a.x) * dy - (p.y - a.y) * dx;
    cross * cross / squared_length
}
