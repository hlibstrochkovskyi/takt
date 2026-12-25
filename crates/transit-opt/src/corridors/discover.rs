use super::hubs::discover_hubs;
use super::spines::busy_spines;
use super::{activity, city_span_m, is_in_water, project, CandidateCorridor, CorridorRole};
use core_types::{CityWorld, MetersXY};
use demand_gen::{DemandModel, H3ZoneSummary};
use std::f32::consts::{FRAC_PI_2, PI, TAU};

/// Compass directions in which the best district is looked for.
const SECTORS: usize = 8;

/// Best district in each direction from a hub, with its score.
type Districts = [Option<(f32, MetersXY)>; SECTORS];

/// Finds up to `max_corridors` corridors and the hubs they meet at. Trunks come first, then rings
/// and feeders. `edge_flows` is the car traffic per street.
pub fn discover_corridors(
    world: &CityWorld,
    demand: &DemandModel,
    edge_flows: Option<&[f32]>,
    max_corridors: usize,
) -> (Vec<CandidateCorridor>, Vec<MetersXY>) {
    let hubs = discover_hubs(world, demand, edge_flows);
    let mut search = Discovery::new(world, demand, max_corridors);
    let trunks = match max_corridors {
        0..=10 => max_corridors,
        11..=23 => max_corridors - 6,
        _ => max_corridors * 54 / 100,
    };
    let districts = hubs.first().map(|&hub| search.districts_around(hub));
    search.limit = trunks;
    if let (Some(&hub), Some(districts)) = (hubs.first(), &districts) {
        search.add_diameters(hub, districts, SECTORS / 2);
    }
    search.add_hub_connections(&hubs);
    for &hub in hubs.iter().skip(1).take(2) {
        let districts = search.districts_around(hub);
        search.add_diameters(hub, &districts, 3);
    }
    if let Some(flows) = edge_flows {
        search.add_spines(flows, (max_corridors / 5).clamp(6, 20));
    }
    search.add_desire_lines(&hubs);

    search.limit = max_corridors;
    if let (Some(&hub), Some(districts)) = (hubs.first(), &districts) {
        let rings = match max_corridors {
            0..=23 => 2,
            24..=63 => 8,
            _ => (max_corridors / 6).clamp(10, 18),
        };
        search.add_rings(hub, districts, rings);
    }
    search.add_feeders(&hubs);
    (search.found, hubs)
}

struct Discovery<'a> {
    world: &'a CityWorld,
    demand: &'a DemandModel,
    /// Districts on dry land with enough residents or jobs for a terminal.
    districts: Vec<(f32, MetersXY)>,
    span_m: f32,
    min_length_m: f32,
    /// Corridors whose ends are both this close are the same.
    duplicate_radius_m: f32,
    limit: usize,
    found: Vec<CandidateCorridor>,
}

impl<'a> Discovery<'a> {
    fn new(world: &'a CityWorld, demand: &'a DemandModel, limit: usize) -> Self {
        let zones = &demand.patterns.zones;
        let span_m = city_span_m(zones);
        let busiest = zones.iter().map(activity).fold(1.0, f32::max);
        let min_activity = (busiest * 0.06).clamp(10.0, 180.0);
        let populated =
            |z: &&H3ZoneSummary| activity(z) >= min_activity && !is_in_water(world, z.center_xy);
        Self {
            world,
            demand,
            districts: zones
                .iter()
                .filter(populated)
                .map(|z| (activity(z), z.center_xy))
                .collect(),
            span_m,
            min_length_m: (span_m * 0.25).clamp(400.0, 1200.0).min(span_m * 0.45),
            duplicate_radius_m: (span_m * 0.095).clamp(200.0, 420.0),
            limit,
            found: Vec::new(),
        }
    }

    /// Adds a corridor unless it is too short, already known or one too many.
    fn add(&mut self, role: CorridorRole, points: Vec<MetersXY>, min_length_m: f32) -> bool {
        let (a, b) = (points[0], points[points.len() - 1]);
        let known = self
            .found
            .iter()
            .any(|c| c.connects(a, b, self.duplicate_radius_m));
        if known || self.found.len() >= self.limit {
            return false;
        }
        let number = 1 + self.found.iter().filter(|c| c.role == role).count();
        let corridor =
            CandidateCorridor::new(self.world, role, format!("{role:?} {number}"), points);
        if corridor.length_m < min_length_m {
            return false;
        }
        self.found.push(corridor);
        true
    }

    fn districts_around(&self, hub: MetersXY) -> Districts {
        let nearest_m = (self.span_m * 0.16).max(400.0);
        let furthest_m = (self.span_m * 0.48).max(nearest_m + 300.0);
        let mut best: Districts = [None; SECTORS];
        for &(activity, xy) in &self.districts {
            let distance_m = xy.distance_to(hub);
            if !(nearest_m..=furthest_m).contains(&distance_m) {
                continue;
            }
            // Longer lines collect more passengers, but not in proportion to their length.
            let score = activity * (distance_m / nearest_m).sqrt().clamp(0.75, 1.35);
            let angle = (xy.y - hub.y).atan2(xy.x - hub.x) + PI;
            let sector = (angle / TAU * SECTORS as f32) as usize % SECTORS;
            if best[sector].is_none_or(|(other, _)| score > other) {
                best[sector] = Some((score, xy));
            }
        }
        best
    }

    /// Connects districts on opposite sides of a hub.
    fn add_diameters(&mut self, hub: MetersXY, districts: &Districts, count: usize) {
        let mut pairs: Vec<(f32, MetersXY, MetersXY)> = (0..SECTORS / 2)
            .filter_map(|s| {
                let ((x, a), (y, b)) = (districts[s]?, districts[s + SECTORS / 2]?);
                Some((x + y, a, b))
            })
            .collect();
        pairs.sort_by(|a, b| b.0.total_cmp(&a.0));
        for (_, a, b) in pairs.into_iter().take(count) {
            self.add(CorridorRole::Trunk, vec![a, hub, b], self.min_length_m);
        }
    }

    /// Connects pairs of hubs and continues beyond both to an outer district.
    fn add_hub_connections(&mut self, hubs: &[MetersXY]) {
        let from_centre = (1..hubs.len()).map(|i| (0, i));
        let others = [(1, 2), (1, 3), (2, 3)]
            .into_iter()
            .filter(|p| p.1 < hubs.len());
        for (i, j) in from_centre.chain(others) {
            let (a, b) = (hubs[i], hubs[j]);
            let before = self.district_beyond(a, b);
            let after = self.district_beyond(b, a);
            let points = before.into_iter().chain([a, b]).chain(after).collect();
            self.add(CorridorRole::Trunk, points, self.min_length_m);
        }
    }

    /// Best district behind `hub` seen from `other`, at most 44 degrees off the straight line.
    fn district_beyond(&self, hub: MetersXY, other: MetersXY) -> Option<MetersXY> {
        const MIN_COSINE: f32 = 0.72;
        let nearest_m = (self.span_m * 0.14).clamp(450.0, 1400.0);
        let furthest_m = (self.span_m * 0.50).max(nearest_m + 400.0);
        let axis = (hub.x - other.x, hub.y - other.y);
        let axis_length = hub.distance_to(other).max(1e-3);
        self.districts
            .iter()
            .filter_map(|&(activity, xy)| {
                let distance_m = xy.distance_to(hub);
                if !(nearest_m..=furthest_m).contains(&distance_m) {
                    return None;
                }
                let dot = axis.0 * (xy.x - hub.x) + axis.1 * (xy.y - hub.y);
                let cosine = dot / (axis_length * distance_m);
                let reach = (distance_m / nearest_m).sqrt().clamp(0.8, 1.5);
                (cosine >= MIN_COSINE).then_some((activity * cosine * reach, xy))
            })
            .max_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(_, xy)| xy)
    }

    fn add_spines(&mut self, flows: &[f32], count: usize) {
        let longest_m = (self.span_m * 0.85).max(self.min_length_m + 800.0);
        let spines = busy_spines(self.world, flows, self.min_length_m, longest_m, count);
        for points in spines {
            if !is_in_water(self.world, points[0]) && !is_in_water(self.world, points[2]) {
                self.add(CorridorRole::Trunk, points.to_vec(), self.min_length_m);
            }
        }
    }

    /// Connects the zones with the most trips between them, through a hub if one is on the way.
    fn add_desire_lines(&mut self, hubs: &[MetersXY]) {
        const HUB_DETOUR_M: f32 = 650.0;
        let populated = |xy: MetersXY| self.districts.iter().any(|d| d.1 == xy);
        let mut lines: Vec<(f32, MetersXY, MetersXY)> = self
            .demand
            .patterns
            .top_desire_lines
            .iter()
            .filter(|line| line.distance_m >= self.min_length_m)
            .filter(|line| populated(line.from_xy) && populated(line.to_xy))
            .map(|line| {
                let reach = (line.distance_m / 1000.0).sqrt().clamp(0.8, 2.8);
                (line.daily_trips as f32 * reach, line.from_xy, line.to_xy)
            })
            .collect();
        lines.sort_by(|a, b| b.0.total_cmp(&a.0));
        for (_, a, b) in lines {
            let on_the_way = hubs.iter().find(|&&hub| {
                let (position, distance_m) = project(hub, a, b);
                (0.2..=0.8).contains(&position) && distance_m <= HUB_DETOUR_M
            });
            let points = [a]
                .into_iter()
                .chain(on_the_way.copied())
                .chain([b])
                .collect();
            self.add(CorridorRole::Trunk, points, self.min_length_m);
        }
        // In a tiny town all relations are short.
        if self.found.is_empty() {
            let line = self.demand.patterns.top_desire_lines.first();
            if let Some(line) = line.filter(|line| line.daily_trips > 0) {
                self.add(CorridorRole::Trunk, vec![line.from_xy, line.to_xy], 150.0);
            }
        }
    }

    /// Connects districts a quarter turn apart around the hub, preferably through one in between.
    fn add_rings(&mut self, hub: MetersXY, districts: &Districts, count: usize) {
        let angle = |xy: MetersXY| (xy.y - hub.y).atan2(xy.x - hub.x);
        let between = |a: f32, b: f32| {
            let turn = (b - a).rem_euclid(TAU);
            turn.min(TAU - turn)
        };
        let outer: Vec<MetersXY> = districts.iter().flatten().map(|d| d.1).collect();
        let mut rings: Vec<(f32, Vec<MetersXY>)> = Vec::new();
        for (i, &a) in outer.iter().enumerate() {
            for &b in &outer[i + 1..] {
                let arc = between(angle(a), angle(b));
                if !(60f32.to_radians()..=135f32.to_radians()).contains(&arc) {
                    continue;
                }
                let halves =
                    |m: MetersXY| (between(angle(a), angle(m)), between(angle(m), angle(b)));
                let middle = outer
                    .iter()
                    .copied()
                    .filter(|&m| {
                        let (first, second) = halves(m);
                        (first + second - arc).abs() < 0.15 && first.min(second) > 0.25
                    })
                    .min_by(|&x, &y| {
                        let uneven = |m| (halves(m).0 - halves(m).1).abs();
                        uneven(x).total_cmp(&uneven(y))
                    });
                let through_centre = project(hub, a, b).1 < self.span_m * 0.12;
                if middle.is_none() && through_centre {
                    continue;
                }
                let bonus = if middle.is_some() { 0.35 } else { 0.0 };
                let points = [a].into_iter().chain(middle).chain([b]).collect();
                rings.push((bonus - (arc - FRAC_PI_2).abs(), points));
            }
        }
        rings.sort_by(|a, b| b.0.total_cmp(&a.0));
        let mut added = 0;
        for (_, points) in rings {
            if added < count && self.add(CorridorRole::Ring, points, self.min_length_m) {
                added += 1;
            }
        }
    }

    /// Connects residential districts to the nearest hub, the most populated first.
    fn add_feeders(&mut self, hubs: &[MetersXY]) {
        const MIN_RESIDENTS: u32 = 80;
        let shortest_m = (self.min_length_m * 0.72)
            .clamp(350.0, 1100.0)
            .min(self.span_m * 0.45);
        let mut homes: Vec<&H3ZoneSummary> = self
            .demand
            .patterns
            .zones
            .iter()
            .filter(|z| z.residents >= MIN_RESIDENTS && !is_in_water(self.world, z.center_xy))
            .collect();
        homes.sort_by_key(|z| std::cmp::Reverse(z.residents));
        for home in homes.into_iter().map(|z| z.center_xy) {
            let distance = |hub: &&MetersXY| hub.distance_to(home);
            let nearest = hubs
                .iter()
                .min_by(|a, b| distance(a).total_cmp(&distance(b)));
            if let Some(&hub) = nearest.filter(|hub| distance(hub) <= self.span_m * 0.65) {
                self.add(CorridorRole::Feeder, vec![home, hub], shortest_m);
            }
        }
    }
}
