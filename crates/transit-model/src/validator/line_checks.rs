//! Checks of a single line.

use super::curvature::{
    min_surface_chord_radius_m, min_vertex_deflection_radius_m, surface_hard_curve_error_radius_m,
    STREET_CHORD_M,
};
use super::{IssueSeverity, Issues};
use crate::line::{LockState, TransitLine};
use crate::modes::{ModeSpec, TransitMode};
use crate::network::TransitNetwork;
use core_types::{CityWorld, EdgeId, MetersXY, NodeId, StopId};

pub(super) struct LineCheck<'a> {
    world: &'a CityWorld,
    net: &'a TransitNetwork,
    line: &'a TransitLine,
    spec: ModeSpec,
}

impl<'a> LineCheck<'a> {
    pub(super) fn new(
        world: &'a CityWorld,
        net: &'a TransitNetwork,
        line: &'a TransitLine,
    ) -> Self {
        Self {
            world,
            net,
            line,
            spec: line.mode.spec(),
        }
    }

    /// Reports everything that is wrong with the course and the service of the line.
    pub(super) fn run(&self, issues: &mut Issues) {
        self.headways(issues);
        self.turnback(issues);
        self.station_spacing(issues);
        if self.line.mode == TransitMode::Metro {
            self.tunnel(issues);
        } else {
            self.connected_streets(issues);
            self.street_grade_and_width(issues);
            self.street_curves(issues);
        }
    }

    fn report(
        &self,
        issues: &mut Issues,
        severity: IssueSeverity,
        code: &str,
        xy: Option<MetersXY>,
        message: String,
    ) {
        issues.add(severity, code, Some(self.line.id), xy, message);
    }

    fn stop_positions(&self, stops: &[StopId]) -> Vec<MetersXY> {
        let position = |id: &StopId| self.net.stops.get(id.as_usize()).map(|s| s.xy);
        stops.iter().filter_map(position).collect()
    }

    /// Existing lines run in reality, whatever the map says about their streets.
    fn exists(&self) -> bool {
        matches!(
            self.line.lock_state,
            LockState::ExistingLocked | LockState::ExistingEditable
        )
    }

    /// Signals and terminals limit how often a line can run. Lines with a timetable follow that.
    fn headways(&self, issues: &mut Issues) {
        let (line, limit) = (self.line, self.spec.min_headway_s);
        if !line.timetable.is_empty() {
            return;
        }
        let service = &line.service;
        let periods = [
            ("peak", Some(service.peak_headway_s)),
            ("off-peak", Some(service.offpeak_headway_s)),
            ("night", service.night_headway_s),
        ];
        for (period, headway) in periods {
            let Some(headway) = headway.filter(|&h| h < limit) else {
                continue;
            };
            let message = format!(
                "Line '{}' {period} headway {headway}s is below {:?} signaling limit ({limit}s)",
                line.name, line.mode
            );
            self.report(
                issues,
                IssueSeverity::Error,
                "HEADWAY_BELOW_SIGNAL_LIMIT",
                None,
                message,
            );
        }
    }

    fn turnback(&self, issues: &mut Issues) {
        let line = self.line;
        let on_rails = matches!(line.mode, TransitMode::Metro | TransitMode::Tram);
        if on_rails && !line.has_turnback_sidings {
            let xy = self
                .net
                .stops
                .get(line.forward_stops[0].as_usize())
                .map(|s| s.xy);
            let message = format!("Rail line '{}' lacks terminal turnback sidings", line.name);
            self.report(
                issues,
                IssueSeverity::Warning,
                "MISSING_TURNBACK",
                xy,
                message,
            );
        }
    }

    fn station_spacing(&self, issues: &mut Issues) {
        let line = self.line;
        self.spacing_in_direction(issues, "", &line.forward_stops);
        let returns_by_same_stops = line
            .reverse_stops
            .iter()
            .eq(line.forward_stops.iter().rev());
        if !returns_by_same_stops {
            self.spacing_in_direction(issues, " (inbound)", &line.reverse_stops);
        }
    }

    fn spacing_in_direction(&self, issues: &mut Issues, direction: &str, stops: &[StopId]) {
        let (min, max) = (
            self.spec.min_station_spacing_m,
            self.spec.max_station_spacing_m,
        );
        for (i, w) in self.stop_positions(stops).windows(2).enumerate() {
            let distance = w[0].distance_to(w[1]);
            let stops = format!(
                "Line '{}'{direction} stops {}–{}",
                self.line.name,
                i + 1,
                i + 2
            );
            if distance < min * 0.75 {
                let message =
                    format!("{stops} are only {distance:.0}m apart (recommended >= {min:.0}m)");
                self.report(
                    issues,
                    IssueSeverity::Warning,
                    "STATIONS_TOO_CLOSE",
                    Some(w[1]),
                    message,
                );
            } else if distance > max * 1.4 {
                let middle = MetersXY::new(0.5 * (w[0].x + w[1].x), 0.5 * (w[0].y + w[1].y));
                let message = format!("{stops} gap is {distance:.0}m (recommended <= {max:.0}m)");
                self.report(
                    issues,
                    IssueSeverity::Warning,
                    "STATIONS_TOO_FAR",
                    Some(middle),
                    message,
                );
            }
        }
    }

    fn tunnel(&self, issues: &mut Issues) {
        let (line, spec) = (self.line, &self.spec);
        let stations = self.stop_positions(&line.forward_stops);
        let (radius, xy) = min_vertex_deflection_radius_m(&stations);
        if radius < spec.min_curve_radius_m {
            let message = format!(
                "Metro '{}' alignment has tight curve radius {radius:.0}m (min {:.0}m)",
                line.name, spec.min_curve_radius_m
            );
            self.report(
                issues,
                IssueSeverity::Error,
                "METRO_SHARP_CURVE",
                xy,
                message,
            );
        }
        let grade = line.metro_profile.as_ref().map_or(0.0, |p| p.max_grade_pct);
        if grade > spec.max_grade_pct + 0.05 {
            let message = format!(
                "Metro '{}' tunnel grade {grade:.2}% exceeds {:.1}% hard limit",
                line.name, spec.max_grade_pct
            );
            self.report(
                issues,
                IssueSeverity::Error,
                "METRO_GRADE_EXCEEDED",
                None,
                message,
            );
        }
    }

    fn connected_streets(&self, issues: &mut Issues) {
        let line = self.line;
        if !self.streets_connect_stops(&line.forward_stops, &line.forward_edges)
            || !self.streets_connect_stops(&line.reverse_stops, &line.reverse_edges)
        {
            let xy = self.stop_positions(&line.forward_stops).first().copied();
            let message = format!(
                "{:?} '{}' has disconnected or missing street edges between consecutive stops",
                line.mode, line.name
            );
            self.report(
                issues,
                IssueSeverity::Error,
                "SURFACE_DISCONNECTED_ROUTE",
                xy,
                message,
            );
        }
    }

    /// Whether the edges form an unbroken way that passes all stops in their order.
    fn streets_connect_stops(&self, stops: &[StopId], edges: &[EdgeId]) -> bool {
        let graph = &self.world.graph;
        let mut nodes: Vec<NodeId> = stops
            .iter()
            .filter_map(|id| self.net.stops.get(id.as_usize()).map(|s| s.snapped_node))
            .collect();
        if nodes.len() < 2 {
            return true;
        }
        nodes.dedup();
        if nodes.len() == 1 {
            return self.exists();
        }
        let mut at = nodes[0];
        let mut ahead = nodes[1..].iter().peekable();
        for edge in edges.iter().map(|e| e.as_usize()) {
            if edge >= graph.num_edges() || graph.edge_sources[edge] != at {
                return false;
            }
            at = graph.edge_targets[edge];
            ahead.next_if(|&&stop| stop == at);
        }
        ahead.peek().is_none()
    }

    /// Edges of both directions. Edges that the city does not have are left out.
    fn edges(&self) -> impl Iterator<Item = usize> + '_ {
        let known = self.world.graph.num_edges();
        let both = self
            .line
            .forward_edges
            .iter()
            .chain(&self.line.reverse_edges);
        both.map(|e| e.as_usize()).filter(move |&e| e < known)
    }

    fn street_grade_and_width(&self, issues: &mut Issues) {
        let (line, spec, graph) = (self.line, &self.spec, &self.world.graph);
        let mut steepest = (0.0f32, None);
        for e in self.edges() {
            if graph.edge_max_grade_pct[e] > steepest.0 {
                steepest = (graph.edge_max_grade_pct[e], Some(graph.edge_targets[e]));
            }
        }
        let position = |node: Option<NodeId>| node.map(|n| graph.node_xy[n.as_usize()]);
        if steepest.0 > spec.max_grade_pct {
            let message = format!(
                "{:?} '{}' climbs {:.1}% street grade (max {:.1}%)",
                line.mode, line.name, steepest.0, spec.max_grade_pct
            );
            let xy = position(steepest.1);
            self.report(
                issues,
                IssueSeverity::Error,
                "SURFACE_GRADE_EXCEEDED",
                xy,
                message,
            );
        }

        if line.mode != TransitMode::Tram && !line.dedicated_lane {
            return;
        }
        let mut narrow = self
            .edges()
            .filter(|&e| graph.edge_width_m[e] < spec.min_road_width_m);
        if let Some(first) = narrow.next() {
            let message = format!(
                "{:?} '{}' uses {} narrow street segments (< {:.1}m width)",
                line.mode,
                line.name,
                1 + narrow.count(),
                spec.min_road_width_m
            );
            let xy = position(Some(graph.edge_sources[first]));
            self.report(
                issues,
                IssueSeverity::Warning,
                "NARROW_STREET_CORRIDOR",
                xy,
                message,
            );
        }
    }

    /// Reports the tightest turn of both directions. Buses can turn anywhere.
    fn street_curves(&self, issues: &mut Issues) {
        let (line, limit) = (self.line, self.spec.min_curve_radius_m);
        if !matches!(line.mode, TransitMode::Tram | TransitMode::Brt) {
            return;
        }
        let mut tightest = (f32::INFINITY, None);
        for edges in [&line.forward_edges, &line.reverse_edges] {
            let curve = min_surface_chord_radius_m(&self.street_course(edges), STREET_CHORD_M);
            if curve.0 < tightest.0 {
                tightest = curve;
            }
        }
        let (radius, xy) = tightest;
        if radius < limit {
            let impossible = radius < surface_hard_curve_error_radius_m(line.mode);
            let severity = if impossible && !self.exists() {
                IssueSeverity::Error
            } else {
                IssueSeverity::Warning
            };
            let message = format!(
                "{:?} '{}' has tight street turn radius {radius:.0}m (min {limit:.0}m)",
                line.mode, line.name
            );
            self.report(issues, severity, "SURFACE_SHARP_CURVE", xy, message);
        }
    }

    fn street_course(&self, edges: &[EdgeId]) -> Vec<MetersXY> {
        let geometry = &self.world.geometry;
        let mut course: Vec<MetersXY> = Vec::new();
        for e in edges.iter().map(|e| e.as_usize()) {
            if e >= self.world.graph.num_edges() {
                continue;
            }
            let points = geometry.point_offsets[e] as usize..geometry.point_offsets[e + 1] as usize;
            // The first point of an edge is the last one of the edge before.
            let shared = usize::from(!course.is_empty());
            course.extend(geometry.points_xy[points].iter().skip(shared));
        }
        course
    }
}
