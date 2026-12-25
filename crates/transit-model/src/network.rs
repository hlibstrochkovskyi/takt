//! A transit network: lines, stops, depots and the walks between stops.

use crate::auto_line::PrecomputedLineTemplate;
use crate::error::TransitError;
use crate::line::{LockState, ServiceProfile, Station, TransitLine};
use crate::metro_profile::{
    segment_intersection_2d, solve_metro_vertical_profile, MetroVerticalProfile,
};
use crate::modes::{station_vertical_access_s, TransitMode, ESCALATOR_VERTICAL_SPEED_MPS};
use crate::street_routing::{access_of, main_component, route_surface_edges, snap, surface_access};
use core_types::{CityWorld, DepotId, EdgeId, LineId, MetersXY, NodeId, StopId};
use rstar::primitives::GeomWithData;
use rstar::RTree;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Longest walk between two stops to change lines.
const MAX_TRANSFER_WALK_M: f32 = 280.0;
const TRANSFER_WALK_MPS: f32 = 1.25;
/// Vertical distance between metro tracks that cross or meet.
const TUNNEL_CLEARANCE_M: f32 = 8.5;
/// Tunnels closer than this to each other need the vertical distance too.
const TUNNEL_SIDE_CLEARANCE_M: f32 = 18.0;
/// Metro stations this close to each other become one interchange on two levels.
const INTERCHANGE_RADIUS_M: f32 = 130.0;
const MIN_STATION_DEPTH_M: f32 = 9.0;
/// Park-and-ride makes sense from this distance to the centre.
const PARK_AND_RIDE_MIN_M: f32 = 1_500.0;

/// A walk from one stop to another.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct TransferLink {
    pub from_stop: StopId,
    pub to_stop: StopId,
    pub walk_time_s: f32,
    pub is_metro_interchange: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Depot {
    pub id: DepotId,
    pub name: String,
    pub mode: TransitMode,
    pub xy: MetersXY,
    pub capacity_vehicles: u32,
    /// Price of the land relative to the outskirts, see `estimate_depot_land_multiplier`.
    pub land_cost_mult: f32,
    /// Built already, so it needs no investment.
    #[serde(default)]
    pub is_existing: bool,
    /// Proposed by the optimizer, which may drop it again if no line uses it.
    #[serde(default)]
    pub is_optimizer_generated: bool,
}

/// Stops are never removed, since lines refer to them by their position in the list.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TransitNetwork {
    pub stops: Vec<Station>,
    pub lines: Vec<TransitLine>,
    pub depots: Vec<Depot>,
    pub transfers: Vec<TransferLink>,
    /// Travellers may cycle to and from the stops.
    pub bike_access_enabled: bool,
    /// Drivers may park at the outer ends of trams, metros and BRT lines.
    pub park_and_ride_enabled: bool,
}

/// What `TransitNetwork::add_line` needs to know.
pub(crate) struct NewLine<'a> {
    pub name: String,
    pub mode: TransitMode,
    pub waypoints: &'a [MetersXY],
    pub dedicated_lane: bool,
    pub tsp_enabled: bool,
    pub lock_state: LockState,
    pub color: Option<[u8; 3]>,
    pub both_directions: bool,
    /// For a metro: on the surface instead of in a tunnel.
    pub at_grade: bool,
}

/// A line whose way through the city is known.
struct RoutedLine<'a> {
    name: String,
    mode: TransitMode,
    stops: &'a [MetersXY],
    stop_nodes: &'a [NodeId],
    reverse_stops: ReverseStops<'a>,
    forward_edges: Vec<EdgeId>,
    reverse_edges: Vec<EdgeId>,
    in_tunnel: bool,
    dedicated_lane: bool,
    tsp_enabled: bool,
    lock_state: LockState,
    color: Option<[u8; 3]>,
    depot_id: Option<DepotId>,
    /// Centre of the city, which decides about park-and-ride.
    center: MetersXY,
}

enum ReverseStops<'a> {
    /// The line runs in one direction only.
    None,
    Same,
    /// Stops at these nodes. Those of the way out are used again where possible.
    At(&'a [NodeId]),
}

/// Price of land for a depot: 1 on the outskirts, up to 4.5 among tall buildings.
pub fn estimate_depot_land_multiplier(world: &CityWorld, xy: MetersXY) -> f32 {
    const RADIUS_M: f32 = 250.0;
    let nearby = world
        .buildings
        .iter()
        .filter(|b| xy.distance_sq(b.centroid) <= RADIUS_M.powi(2));
    let floor_area: f32 = nearby
        .map(|b| b.footprint_area_m2 * b.levels.max(1.0))
        .sum();
    (1.0 + floor_area / 80_000.0).clamp(1.0, 4.5)
}

impl TransitNetwork {
    /// Computes the vehicles that the lines need at the given road times. Depots keep their size.
    /// Returns the size of the fleet with spares and how many vehicles have no place in a depot.
    pub fn update_peak_fleet(
        &mut self,
        world: &CityWorld,
        period_road_times: &[Vec<f32>],
    ) -> (u32, u32) {
        let depots = self.depots.iter();
        let mut free: BTreeMap<(DepotId, TransitMode), u32> = depots
            .map(|depot| ((depot.id, depot.mode), depot.capacity_vehicles))
            .collect();
        let (mut fleet, mut missing) = (0u32, 0u32);
        for line in &mut self.lines {
            let cycle_s = line.peak_cycle_s(world, &self.stops, period_road_times);
            line.planning_cycle_s = Some(cycle_s);
            let (_, needed) = line.fleet_requirement_from_round_trip(cycle_s);
            fleet = fleet.saturating_add(needed);
            let depot = line.depot_id.and_then(|id| free.get_mut(&(id, line.mode)));
            if let Some(places) = depot {
                missing = missing.saturating_add(needed.saturating_sub(*places));
                *places = places.saturating_sub(needed);
            } else if !line.lock_state.is_existing() {
                missing = missing.saturating_add(needed);
            }
        }
        (fleet, missing)
    }

    /// Checks that all indices refer to something and all times make sense.
    pub fn check_consistency(&self, world: &CityWorld) -> Result<(), TransitError> {
        let ensure = |valid: bool, problem: &dyn Fn() -> String| match valid {
            true => Ok(()),
            false => Err(TransitError::InvalidNetwork(problem())),
        };
        let (nodes, edges) = (world.graph.num_nodes(), world.graph.num_edges());
        for (index, stop) in self.stops.iter().enumerate() {
            let name = &stop.name;
            ensure(stop.id.as_usize() == index, &|| {
                format!("stop '{name}' has a wrong id")
            })?;
            let finite = stop.xy.x.is_finite() && stop.xy.y.is_finite();
            ensure(finite, &|| format!("stop '{name}' has no valid position"))?;
            let on_street = stop.snapped_node.as_usize() < nodes || nodes == 0;
            ensure(on_street, &|| {
                format!("stop '{name}' is at a node that does not exist")
            })?;
        }
        for line in &self.lines {
            let name = &line.name;
            ensure(has_valid_timetable(line), &|| {
                format!("line '{name}' has invalid stop times")
            })?;
            let longest = line.forward_stops.len().max(line.reverse_stops.len());
            ensure(longest <= u16::MAX.into(), &|| {
                format!("line '{name}' has too many stops")
            })?;
            let mut stops = line.forward_stops.iter().chain(&line.reverse_stops);
            let known = stops.all(|stop| stop.as_usize() < self.stops.len());
            ensure(known, &|| {
                format!("line '{name}' has a stop that does not exist")
            })?;
            let mut route = line.forward_edges.iter().chain(&line.reverse_edges);
            let known = route.all(|edge| edge.as_usize() < edges);
            ensure(known, &|| {
                format!("line '{name}' uses a street that does not exist")
            })?;
        }
        for transfer in &self.transfers {
            let mut ends = [transfer.from_stop, transfer.to_stop].into_iter();
            let known = ends.all(|stop| stop.as_usize() < self.stops.len());
            ensure(known, &|| {
                "a transfer leads to a stop that does not exist".into()
            })?;
            let valid = transfer.walk_time_s.is_finite() && transfer.walk_time_s >= 0.0;
            ensure(valid, &|| "a transfer has an invalid walking time".into())?;
        }
        Ok(())
    }

    /// Alignment of a new tunnel that keeps clear of the existing ones, and the depth of its
    /// stations.
    fn metro_profile(
        &self,
        world: &CityWorld,
        stops: &[MetersXY],
    ) -> (MetroVerticalProfile, Vec<f32>) {
        let min_depths: Vec<f32> = stops
            .iter()
            .map(|&xy| self.min_station_depth_m(xy))
            .collect();
        let ceilings = self.ceilings_from_other_tunnels(stops);
        let profile = solve_metro_vertical_profile(world, stops, Some(&min_depths), &ceilings);
        let mut depths = vec![0.0; stops.len()];
        for station in &profile.stations {
            if let Some(depth) = depths.get_mut(station.station_idx) {
                *depth = station.depth_m;
            }
        }
        (profile, depths)
    }

    /// A station next to an existing one lies below it.
    fn min_station_depth_m(&self, xy: MetersXY) -> f32 {
        let stations = self.stops.iter().filter(|stop| {
            stop.mode == TransitMode::Metro && stop.xy.distance_to(xy) < INTERCHANGE_RADIUS_M
        });
        let depths = stations.map(|stop| stop.depth_m() + TUNNEL_CLEARANCE_M);
        depths.fold(MIN_STATION_DEPTH_M, f32::max)
    }

    /// Where the new tunnel meets existing ones: the distance from its start and the height it
    /// must stay below.
    fn ceilings_from_other_tunnels(&self, stops: &[MetersXY]) -> Vec<(f32, f32)> {
        let mut ceilings = Vec::new();
        let mut start_m = 0.0;
        for section in stops.windows(2) {
            let (from, to) = (section[0], section[1]);
            let length = from.distance_to(to).max(1.0);
            let (dx, dy) = (to.x - from.x, to.y - from.y);
            for tunnel in self
                .lines
                .iter()
                .filter_map(|line| line.metro_profile.as_ref())
            {
                for w in tunnel.samples.windows(2) {
                    let [a, b] = [&w[0], &w[1]].map(|s| MetersXY::new(s.x, s.y));
                    let (za, zb) = (w[0].tunnel_z_m, w[1].tunnel_z_m);
                    if let Some((t, u, _)) = segment_intersection_2d(from, to, a, b) {
                        let z = za + u * (zb - za);
                        ceilings.push((start_m + t * length, z - TUNNEL_CLEARANCE_M));
                        continue;
                    }
                    for (point, z) in [(a, za), (b, zb)] {
                        let along = (point.x - from.x) * dx + (point.y - from.y) * dy;
                        let t = (along / (dx * dx + dy * dy).max(1.0)).clamp(0.0, 1.0);
                        let nearest = MetersXY::new(from.x + t * dx, from.y + t * dy);
                        if point.distance_sq(nearest) <= TUNNEL_SIDE_CLEARANCE_M.powi(2) {
                            ceilings.push((start_m + t * length, z - TUNNEL_CLEARANCE_M));
                        }
                    }
                }
            }
            start_m += length;
        }
        ceilings
    }

    fn park_and_ride_at(&self, mode: TransitMode, xy: MetersXY, center: MetersXY) -> bool {
        self.park_and_ride_enabled
            && mode != TransitMode::Bus
            && xy.distance_to(center) >= PARK_AND_RIDE_MIN_M
    }

    /// Updates the stops with parking after `park_and_ride_enabled` or the lines changed.
    pub fn sync_park_and_ride_stops(&mut self, center: MetersXY) {
        let ends = self.lines.iter().flat_map(|line| {
            let ends = [line.forward_stops.first(), line.forward_stops.last()];
            ends.into_iter()
                .flatten()
                .map(|stop| (line.mode, stop.as_usize()))
        });
        let with_parking: Vec<usize> = ends
            .filter(|&(mode, stop)| {
                let stop = self.stops.get(stop);
                stop.is_some_and(|stop| self.park_and_ride_at(mode, stop.xy, center))
            })
            .map(|(_, stop)| stop)
            .collect();
        for stop in &mut self.stops {
            stop.is_park_and_ride = false;
        }
        for stop in with_parking {
            self.stops[stop].is_park_and_ride = true;
        }
    }

    /// Adds a line through the given points and updates the transfers. Returns `None` if no
    /// streets connect the points.
    #[allow(clippy::too_many_arguments)]
    pub fn add_line_from_waypoints(
        &mut self,
        world: &CityWorld,
        name: String,
        mode: TransitMode,
        waypoints: &[MetersXY],
        dedicated_lane: bool,
        tsp_enabled: bool,
        lock_state: LockState,
        color: Option<[u8; 3]>,
    ) -> Option<LineId> {
        self.add_line_from_waypoints_opts(
            world,
            name,
            mode,
            waypoints,
            dedicated_lane,
            tsp_enabled,
            lock_state,
            color,
            true,
        )
    }

    /// Like `add_line_from_waypoints`. When adding many lines, it is faster to call
    /// `rebuild_transfers` once at the end.
    #[allow(clippy::too_many_arguments)]
    pub fn add_line_from_waypoints_opts(
        &mut self,
        world: &CityWorld,
        name: String,
        mode: TransitMode,
        waypoints: &[MetersXY],
        dedicated_lane: bool,
        tsp_enabled: bool,
        lock_state: LockState,
        color: Option<[u8; 3]>,
        rebuild_transfers_now: bool,
    ) -> Option<LineId> {
        let line = NewLine {
            name,
            mode,
            waypoints,
            dedicated_lane,
            tsp_enabled,
            lock_state,
            color,
            both_directions: true,
            at_grade: false,
        };
        let id = self.add_line(world, line)?;
        if rebuild_transfers_now {
            self.rebuild_transfers();
        }
        Some(id)
    }

    /// Adds a line through the given points. Returns `None` if no streets connect them.
    pub(crate) fn add_line(&mut self, world: &CityWorld, line: NewLine) -> Option<LineId> {
        let NewLine {
            mode, waypoints, ..
        } = line;
        if waypoints.len() < 2 {
            return None;
        }
        let access = match mode {
            TransitMode::Metro => access_of(mode),
            _ => surface_access(),
        };
        let component = (mode != TransitMode::Metro).then(|| main_component(world, access));
        let at = |&xy: &MetersXY| snap(world, xy, access, component.as_deref(), false);
        let mut nodes: Vec<NodeId> = waypoints.iter().map(at).collect();
        let (mut forward_edges, mut reverse_edges) = (Vec::new(), Vec::new());
        if mode.spec().uses_road_network {
            forward_edges = route_surface_edges(world, mode, &nodes).filter(|r| !r.is_empty())?;
            if line.both_directions {
                nodes.reverse();
                reverse_edges =
                    route_surface_edges(world, mode, &nodes).filter(|r| !r.is_empty())?;
                nodes.reverse();
            }
        }
        Some(
            self.insert(
                world,
                RoutedLine {
                    name: line.name,
                    mode,
                    stops: waypoints,
                    stop_nodes: &nodes,
                    reverse_stops: match line.both_directions {
                        true => ReverseStops::Same,
                        false => ReverseStops::None,
                    },
                    forward_edges,
                    reverse_edges,
                    in_tunnel: mode == TransitMode::Metro && !line.at_grade,
                    dedicated_lane: line.dedicated_lane,
                    tsp_enabled: line.tsp_enabled,
                    lock_state: line.lock_state,
                    color: line.color,
                    depot_id: self
                        .depots
                        .iter()
                        .find(|depot| depot.mode == mode)
                        .map(|d| d.id),
                    center: MetersXY::new(0.0, 0.0),
                },
            ),
        )
    }

    /// Adds a line that was prepared by `precompute_auto_spaced_line`, without a depot and
    /// without updating the transfers. Returns `None` if it does not belong to this city.
    #[allow(clippy::too_many_arguments)]
    pub fn add_precomputed_line(
        &mut self,
        world: &CityWorld,
        name: String,
        template: &PrecomputedLineTemplate,
        dedicated_lane: bool,
        tsp_enabled: bool,
        lock_state: LockState,
        color: Option<[u8; 3]>,
        center: Option<MetersXY>,
    ) -> Option<LineId> {
        if !fits(world, template) {
            return None;
        }
        let mode = template.mode;
        let same_back = template.reverse_stop_nodes.is_empty() || mode == TransitMode::Metro;
        Some(self.insert(
            world,
            RoutedLine {
                name,
                mode,
                stops: &template.stop_xy,
                stop_nodes: &template.stop_nodes,
                reverse_stops: match same_back {
                    true => ReverseStops::Same,
                    false => ReverseStops::At(&template.reverse_stop_nodes),
                },
                forward_edges: template.forward_edges.clone(),
                reverse_edges: template.reverse_edges.clone(),
                in_tunnel: mode == TransitMode::Metro,
                dedicated_lane,
                tsp_enabled,
                lock_state,
                color,
                depot_id: None,
                center: center.unwrap_or(MetersXY::new(0.0, 0.0)),
            },
        ))
    }

    fn insert(&mut self, world: &CityWorld, line: RoutedLine) -> LineId {
        let mode = line.mode;
        let (metro_profile, depths) = match line.in_tunnel {
            true => {
                let (profile, depths) = self.metro_profile(world, line.stops);
                (Some(profile), depths)
            }
            false => (None, vec![0.0; line.stops.len()]),
        };
        let first_stop = self.stops.len();
        let last = line.stops.len() - 1;
        for (i, (&xy, &node)) in line.stops.iter().zip(line.stop_nodes).enumerate() {
            let name = format!("{} #{}", line.name, i + 1);
            let parking = (i == 0 || i == last) && self.park_and_ride_at(mode, xy, line.center);
            self.add_stop(world, name, mode, xy, node, depths[i])
                .is_park_and_ride = parking;
        }
        let stop_ids = |stops: std::ops::Range<usize>| stops.map(|stop| StopId::new(stop as u32));
        let forward_stops: Vec<StopId> = stop_ids(first_stop..self.stops.len()).collect();
        let reverse_stops = match line.reverse_stops {
            ReverseStops::None => Vec::new(),
            ReverseStops::Same => forward_stops.iter().rev().copied().collect(),
            ReverseStops::At(nodes) => {
                let mut stops = Vec::with_capacity(nodes.len());
                for (i, &node) in nodes.iter().enumerate() {
                    let known = line.stop_nodes.iter().position(|&other| other == node);
                    stops.push(match known {
                        Some(stop) => forward_stops[stop],
                        None => {
                            let name = format!("{} #R{}", line.name, i + 1);
                            let xy = world.graph.node_xy[node.as_usize()];
                            self.add_stop(world, name, mode, xy, node, 0.0).id
                        }
                    });
                }
                stops
            }
        };
        let id = self
            .lines
            .iter()
            .map(|line| line.id.0.saturating_add(1))
            .max()
            .unwrap_or(0);
        let id = LineId::new(id);
        self.lines.push(TransitLine {
            id,
            name: line.name,
            color: line.color.unwrap_or_else(|| self.next_color_for_mode(mode)),
            mode,
            lock_state: line.lock_state,
            dedicated_lane: mode == TransitMode::Brt || line.dedicated_lane,
            tsp_enabled: matches!(mode, TransitMode::Tram | TransitMode::Brt) && line.tsp_enabled,
            is_loop: false,
            forward_stops,
            reverse_stops,
            forward_edges: line.forward_edges,
            reverse_edges: line.reverse_edges,
            metro_profile,
            service: ServiceProfile::default_for(mode),
            depot_id: line.depot_id,
            has_turnback_sidings: true,
            planning_cycle_s: None,
            timetable: Vec::new(),
        });
        id
    }

    fn add_stop(
        &mut self,
        world: &CityWorld,
        name: String,
        mode: TransitMode,
        xy: MetersXY,
        node: NodeId,
        depth_m: f32,
    ) -> &mut Station {
        let surface_elev_m = world.dem.sample(xy);
        self.stops.push(Station {
            id: StopId::new(self.stops.len() as u32),
            name,
            xy,
            surface_elev_m,
            platform_elev_m: surface_elev_m - depth_m,
            snapped_node: node,
            mode,
            vertical_access_s: station_vertical_access_s(mode, depth_m),
            is_park_and_ride: false,
        });
        let last = self.stops.len() - 1;
        &mut self.stops[last]
    }

    /// The colour of the mode that the fewest lines have.
    pub fn next_color_for_mode(&self, mode: TransitMode) -> [u8; 3] {
        let same_mode = || self.lines.iter().filter(|line| line.mode == mode);
        let lines_with = |color: &[u8; 3]| same_mode().filter(|line| line.color == *color).count();
        let palette = mode.color_palette();
        palette
            .iter()
            .copied()
            .min_by_key(lines_with)
            .unwrap_or(palette[0])
    }

    /// Adds a depot without assigning lines to it.
    pub fn add_depot_raw(
        &mut self,
        world: &CityWorld,
        name: String,
        mode: TransitMode,
        xy: MetersXY,
        capacity_vehicles: u32,
        is_existing: bool,
    ) -> DepotId {
        let id = self
            .depots
            .iter()
            .map(|depot| depot.id.0.saturating_add(1))
            .max()
            .unwrap_or(0);
        let id = DepotId::new(id);
        let min_capacity = if is_existing { 0 } else { 5 };
        self.depots.push(Depot {
            id,
            name,
            mode,
            xy,
            capacity_vehicles: capacity_vehicles.max(min_capacity),
            land_cost_mult: estimate_depot_land_multiplier(world, xy),
            is_existing,
            is_optimizer_generated: false,
        });
        id
    }

    /// Adds a depot for the lines of its mode that have none and are not locked.
    pub fn add_depot(
        &mut self,
        world: &CityWorld,
        name: String,
        mode: TransitMode,
        xy: MetersXY,
        capacity_vehicles: u32,
    ) -> DepotId {
        let id = self.add_depot_raw(world, name, mode, xy, capacity_vehicles, false);
        let lines = self.lines.iter_mut().filter(|line| line.mode == mode);
        for line in lines.filter(|line| line.depot_id.is_none() && !line.lock_state.is_locked()) {
            line.depot_id = Some(id);
        }
        id
    }

    /// Connects all stops within walking distance of each other.
    pub fn rebuild_transfers(&mut self) {
        let points = self
            .stops
            .iter()
            .map(|stop| GeomWithData::new([stop.xy.x, stop.xy.y], stop.id));
        let tree = RTree::bulk_load(points.collect());
        let radius2 = MAX_TRANSFER_WALK_M * MAX_TRANSFER_WALK_M;
        let mut transfers = Vec::new();
        for from in &self.stops {
            let start = transfers.len();
            for near in tree.locate_within_distance([from.xy.x, from.xy.y], radius2) {
                if near.data != from.id {
                    transfers.push(transfer(from, &self.stops[near.data.as_usize()]));
                }
            }
            transfers[start..].sort_unstable_by_key(|transfer| transfer.to_stop);
        }
        self.transfers = transfers;
    }
}

fn transfer(from: &Station, to: &Station) -> TransferLink {
    let distance = from.xy.distance_to(to.xy);
    let between_metros = from.mode == TransitMode::Metro && to.mode == TransitMode::Metro;
    let walk_time_s = if between_metros {
        let climb = (from.platform_elev_m - to.platform_elev_m).abs();
        45.0 + distance * 1.15 / TRANSFER_WALK_MPS + climb / ESCALATOR_VERTICAL_SPEED_MPS
    } else {
        let climb = from.depth_m() + to.depth_m();
        25.0 + distance * 1.25 / TRANSFER_WALK_MPS + climb / ESCALATOR_VERTICAL_SPEED_MPS
    };
    TransferLink {
        from_stop: from.id,
        to_stop: to.id,
        walk_time_s,
        is_metro_interchange: between_metros,
    }
}

/// True without a timetable. Otherwise the line has one direction and its runs visit all stops
/// one after the other, at most until the end of the following day.
fn has_valid_timetable(line: &TransitLine) -> bool {
    let valid_run = |run: &Vec<[u32; 2]>| {
        run.len() == line.forward_stops.len()
            && run.len() >= 2
            && run.iter().all(|[arrival, departure]| arrival <= departure)
            && run.iter().all(|[_, departure]| *departure < 2 * 86_400)
            && run.windows(2).all(|pair| pair[0][1] <= pair[1][0])
    };
    line.timetable.is_empty()
        || (line.reverse_stops.is_empty() && line.timetable.iter().all(valid_run))
}

/// True if a prepared line has stops at all of its nodes and refers only to streets of this city.
fn fits(world: &CityWorld, template: &PrecomputedLineTemplate) -> bool {
    let (nodes, edges) = (world.graph.num_nodes(), world.graph.num_edges());
    let known = |stops: &[NodeId]| nodes == 0 || stops.iter().all(|node| node.as_usize() < nodes);
    let mut route = template.forward_edges.iter().chain(&template.reverse_edges);
    template.stop_xy.len() >= 2
        && template.stop_xy.len() == template.stop_nodes.len()
        && template.reverse_stop_nodes.len() != 1
        && template
            .stop_xy
            .iter()
            .all(|xy| xy.x.is_finite() && xy.y.is_finite())
        && known(&template.stop_nodes)
        && known(&template.reverse_stop_nodes)
        && route.all(|edge| edge.as_usize() < edges)
        && (!template.mode.spec().uses_road_network || (nodes > 0 && edges > 0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_types::synthetic::build_grid_city;

    #[test]
    fn the_fleet_follows_the_slower_peak_and_leaves_depots_alone() {
        let city = build_grid_city(6, 400.0);
        let mut network = TransitNetwork::default();
        let points = [0, 2, 5].map(|node| city.graph.node_xy[node]);
        let (bus, lock) = (TransitMode::Bus, LockState::Proposed);
        let depot = network.add_depot_raw(&city, "D".into(), bus, points[0], 1, true);
        network
            .add_line_from_waypoints(&city, "B".into(), bus, &points, false, false, lock, None)
            .unwrap();
        assert_eq!(network.lines[0].depot_id, Some(depot));

        let line = &network.lines[0];
        let free_s = line.round_trip_free_flow_time_s(&city, &network.stops);
        let mut road_times = vec![vec![0.0; city.graph.num_edges()]; 6];
        let jammed = *line.reverse_edges.last().unwrap();
        road_times[3][jammed.as_usize()] = city.graph.free_flow_time_s(jammed) + 1200.0;
        let peak_s = line.peak_cycle_s(&city, &network.stops, &road_times);
        assert!((peak_s - free_s - 1200.0).abs() < 0.01);
        let needed = line.fleet_requirement_from_round_trip(peak_s).1;
        assert!(needed > line.fleet_requirement_from_round_trip(free_s).1);

        assert_eq!(
            network.update_peak_fleet(&city, &road_times),
            (needed, needed - 1)
        );
        assert_eq!(network.depots[0].capacity_vehicles, 1);
        assert_eq!(
            network.lines[0].planning_round_trip_s(&city, &network.stops),
            peak_s
        );
    }

    #[test]
    fn ids_stay_unique_after_deletions() {
        let city = build_grid_city(6, 400.0);
        let mut network = TransitNetwork::default();
        for name in ["A", "B", "C"] {
            network.add_depot(
                &city,
                name.into(),
                TransitMode::Bus,
                city.graph.node_xy[0],
                10,
            );
        }
        network.depots.remove(0);
        let new = network.add_depot(
            &city,
            "D".into(),
            TransitMode::Bus,
            city.graph.node_xy[1],
            10,
        );
        assert_eq!(
            network
                .depots
                .iter()
                .filter(|depot| depot.id == new)
                .count(),
            1
        );
    }
}
