//! Checks whether a network can be built and operated.

mod curvature;
mod line_checks;

pub(crate) use curvature::{
    min_surface_chord_radius_m, surface_hard_curve_error_radius_m, STREET_CHORD_M,
};

use crate::line::TransitLine;
use crate::metro_profile::{segment_intersection_2d, MetroVerticalProfile, ProfileSample};
use crate::modes::TransitMode;
use crate::network::{Depot, TransitNetwork};
use core_types::geo::point_in_polygon;
use core_types::{CityWorld, LineId, MetersXY};
use line_checks::LineCheck;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Vertical distance that two crossing tunnels need.
const MIN_TUNNEL_CLEARANCE_M: f32 = 7.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[repr(u8)]
pub enum IssueSeverity {
    Warning = 0,
    Error = 1,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EngineeringIssue {
    pub severity: IssueSeverity,
    pub code: String,
    pub message: String,
    pub line_id: Option<LineId>,
    pub xy: Option<MetersXY>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ValidationReport {
    pub is_valid: bool,
    pub error_count: u32,
    pub warning_count: u32,
    pub issues: Vec<EngineeringIssue>,
}

#[derive(Default)]
struct Issues(Vec<EngineeringIssue>);

impl Issues {
    fn add(
        &mut self,
        severity: IssueSeverity,
        code: &str,
        line_id: Option<LineId>,
        xy: Option<MetersXY>,
        message: String,
    ) {
        self.0.push(EngineeringIssue {
            severity,
            code: code.into(),
            message,
            line_id,
            xy,
        });
    }

    fn into_report(self) -> ValidationReport {
        let errors = self
            .0
            .iter()
            .filter(|i| i.severity == IssueSeverity::Error)
            .count();
        ValidationReport {
            is_valid: errors == 0,
            error_count: errors as u32,
            warning_count: (self.0.len() - errors) as u32,
            issues: self.0,
        }
    }
}

/// Lists everything that prevents a network from being built or operated (errors) or makes it
/// worse than it could be (warnings).
pub fn validate_transit_network(world: &CityWorld, net: &TransitNetwork) -> ValidationReport {
    let mut issues = Issues::default();
    for depot in &net.depots {
        check_depot_site(world, depot, &mut issues);
    }

    let mut vehicles_in_depot: BTreeMap<u16, u32> = BTreeMap::new();
    for line in &net.lines {
        if line.forward_stops.len() < 2 {
            let message = format!("Line '{}' must have at least 2 stops", line.name);
            issues.add(
                IssueSeverity::Error,
                "LINE_TOO_SHORT",
                Some(line.id),
                None,
                message,
            );
            continue;
        }
        LineCheck::new(world, net, line).run(&mut issues);
        if let Some((depot, vehicles)) = check_depot_of_line(world, net, line, &mut issues) {
            *vehicles_in_depot.entry(depot.id.0).or_insert(0) += vehicles;
        }
    }

    for depot in &net.depots {
        let used = vehicles_in_depot.get(&depot.id.0).copied().unwrap_or(0);
        if used > depot.capacity_vehicles {
            let message = format!(
                "Depot '{}' assigned {used} vehicles > capacity {}",
                depot.name, depot.capacity_vehicles
            );
            issues.add(
                IssueSeverity::Error,
                "DEPOT_OVER_CAPACITY",
                None,
                Some(depot.xy),
                message,
            );
        }
    }
    check_tunnel_crossings(net, &mut issues);
    issues.into_report()
}

fn check_depot_site(world: &CityWorld, depot: &Depot, issues: &mut Issues) {
    let xy = depot.xy;
    let in_water = world.water_bodies.iter().any(|w| {
        (w.bbox_min.x..=w.bbox_max.x).contains(&xy.x)
            && (w.bbox_min.y..=w.bbox_max.y).contains(&xy.y)
            && point_in_polygon(xy, &w.outer_ring)
    });
    if in_water {
        let message = format!(
            "Depot '{}' cannot be placed inside a water body",
            depot.name
        );
        issues.add(
            IssueSeverity::Error,
            "DEPOT_IN_WATER",
            None,
            Some(xy),
            message,
        );
    }
    if depot.land_cost_mult > 3.0 {
        let message = format!(
            "Depot '{}' is in high-density urban core ({:.1}x land acquisition cost)",
            depot.name, depot.land_cost_mult
        );
        issues.add(
            IssueSeverity::Warning,
            "DEPOT_HIGH_LAND_COST",
            None,
            Some(xy),
            message,
        );
    }
}

/// The depot of a line and how many vehicles the line keeps there.
fn check_depot_of_line<'a>(
    world: &CityWorld,
    net: &'a TransitNetwork,
    line: &TransitLine,
    issues: &mut Issues,
) -> Option<(&'a Depot, u32)> {
    let round_trip_s = line.planning_round_trip_s(world, &net.stops);
    let (_, vehicles) = line.fleet_requirement_from_round_trip(round_trip_s);
    let depot = line
        .depot_id
        .and_then(|id| net.depots.iter().find(|d| d.id == id));
    let Some(depot) = depot else {
        let message = format!(
            "Line '{}' needs {vehicles} vehicles (incl. spares) but has no assigned {:?} depot",
            line.name, line.mode
        );
        issues.add(
            IssueSeverity::Warning,
            "MISSING_DEPOT",
            Some(line.id),
            None,
            message,
        );
        return None;
    };
    if depot.mode != line.mode {
        let message = format!(
            "Line '{}' ({:?}) is assigned to incompatible {:?} depot '{}'",
            line.name, line.mode, depot.mode, depot.name
        );
        let xy = Some(depot.xy);
        issues.add(
            IssueSeverity::Error,
            "DEPOT_MODE_MISMATCH",
            Some(line.id),
            xy,
            message,
        );
        return None;
    }
    Some((depot, vehicles))
}

fn check_tunnel_crossings(net: &TransitNetwork, issues: &mut Issues) {
    let tunnels: Vec<(&TransitLine, &MetroVerticalProfile)> = net
        .lines
        .iter()
        .filter(|l| l.mode == TransitMode::Metro)
        .filter_map(|l| Some((l, l.metro_profile.as_ref()?)))
        .collect();
    for (i, (upper, a)) in tunnels.iter().enumerate() {
        for (line, b) in &tunnels[i + 1..] {
            if let Some((clearance, xy)) = first_clash(a, b) {
                let message = format!(
                    "Metro '{}' and '{}' cross with only {clearance:.1}m vertical clearance (min {MIN_TUNNEL_CLEARANCE_M:.1}m)",
                    upper.name, line.name
                );
                let (id, xy) = (Some(line.id), Some(xy));
                issues.add(
                    IssueSeverity::Error,
                    "METRO_VERTICAL_CLASH",
                    id,
                    xy,
                    message,
                );
            }
        }
    }
}

/// First point at which two tunnels cross too closely, with the vertical distance there.
fn first_clash(a: &MetroVerticalProfile, b: &MetroVerticalProfile) -> Option<(f32, MetersXY)> {
    let xy = |s: &ProfileSample| MetersXY::new(s.x, s.y);
    let height =
        |w: &[ProfileSample], t: f32| w[0].tunnel_z_m + t * (w[1].tunnel_z_m - w[0].tunnel_z_m);
    a.samples.windows(2).find_map(|wa| {
        b.samples.windows(2).find_map(|wb| {
            let (ta, tb, crossing) =
                segment_intersection_2d(xy(&wa[0]), xy(&wa[1]), xy(&wb[0]), xy(&wb[1]))?;
            let clearance = (height(wa, ta) - height(wb, tb)).abs();
            (clearance < MIN_TUNNEL_CLEARANCE_M).then_some((clearance, crossing))
        })
    })
}
