use crate::modes::TransitMode;
use crate::network::TransitNetwork;
use core_types::geo::{min_curve_radius_m, point_in_polygon};
use core_types::{CityWorld, LineId, MetersXY};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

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

/// Validates physical, geometric, and operational civil-engineering constraints across
/// all lines, stops, and depots in `TransitNetwork`.
pub fn validate_transit_network(world: &CityWorld, net: &TransitNetwork) -> ValidationReport {
    let mut issues = Vec::new();
    let mut depot_fleet_demand: BTreeMap<u16, u32> = BTreeMap::new();

    // 1. Validate depots (must not sit inside rivers/lakes!)
    for depot in &net.depots {
        let in_water = world.water_bodies.iter().any(|wb| {
            depot.xy.x >= wb.bbox_min.x
                && depot.xy.x <= wb.bbox_max.x
                && depot.xy.y >= wb.bbox_min.y
                && depot.xy.y <= wb.bbox_max.y
                && point_in_polygon(depot.xy, &wb.outer_ring)
        });
        if in_water {
            issues.push(EngineeringIssue {
                severity: IssueSeverity::Error,
                code: "DEPOT_IN_WATER".into(),
                message: format!("Depot '{}' cannot be placed inside a water body", depot.name),
                line_id: None,
                xy: Some(depot.xy),
            });
        }
        if depot.land_cost_mult > 3.0 {
            issues.push(EngineeringIssue {
                severity: IssueSeverity::Warning,
                code: "DEPOT_HIGH_LAND_COST".into(),
                message: format!(
                    "Depot '{}' is in high-density urban core ({:.1}x land acquisition cost)",
                    depot.name, depot.land_cost_mult
                ),
                line_id: None,
                xy: Some(depot.xy),
            });
        }
    }

    // 2. Validate each transit line
    for line in &net.lines {
        let spec = line.mode.spec();
        if line.forward_stops.len() < 2 {
            issues.push(EngineeringIssue {
                severity: IssueSeverity::Error,
                code: "LINE_TOO_SHORT".into(),
                message: format!("Line '{}' must have at least 2 stops", line.name),
                line_id: Some(line.id),
                xy: None,
            });
            continue;
        }

        // Physical minimum headway (signaling & turnback ceiling)
        if line.service.peak_headway_s < spec.min_headway_s {
            issues.push(EngineeringIssue {
                severity: IssueSeverity::Error,
                code: "HEADWAY_BELOW_SIGNAL_LIMIT".into(),
                message: format!(
                    "Line '{}' peak headway {}s is below {:?} signaling limit ({}s)",
                    line.name, line.service.peak_headway_s, line.mode, spec.min_headway_s
                ),
                line_id: Some(line.id),
                xy: None,
            });
        }

        // Turnback sidings check on rail lines
        if matches!(line.mode, TransitMode::Metro | TransitMode::Tram) && !line.has_turnback_sidings
        {
            issues.push(EngineeringIssue {
                severity: IssueSeverity::Warning,
                code: "MISSING_TURNBACK".into(),
                message: format!("Rail line '{}' lacks terminal turnback sidings", line.name),
                line_id: Some(line.id),
                xy: net.stops.get(line.forward_stops[0].as_usize()).map(|s| s.xy),
            });
        }

        // Station spacing & horizontal curve radius checks
        let stop_xys: Vec<MetersXY> = line
            .forward_stops
            .iter()
            .filter_map(|sid| net.stops.get(sid.as_usize()).map(|s| s.xy))
            .collect();

        for (i, w) in stop_xys.windows(2).enumerate() {
            let d = w[0].distance_to(w[1]);
            if d < spec.min_station_spacing_m * 0.75 {
                issues.push(EngineeringIssue {
                    severity: IssueSeverity::Warning,
                    code: "STATIONS_TOO_CLOSE".into(),
                    message: format!(
                        "Line '{}' stops {}–{} are only {:.0}m apart (recommended >= {:.0}m)",
                        line.name,
                        i + 1,
                        i + 2,
                        d,
                        spec.min_station_spacing_m
                    ),
                    line_id: Some(line.id),
                    xy: Some(w[1]),
                });
            } else if d > spec.max_station_spacing_m * 1.4 {
                issues.push(EngineeringIssue {
                    severity: IssueSeverity::Warning,
                    code: "STATIONS_TOO_FAR".into(),
                    message: format!(
                        "Line '{}' stops {}–{} gap is {:.0}m (recommended <= {:.0}m)",
                        line.name,
                        i + 1,
                        i + 2,
                        d,
                        spec.max_station_spacing_m
                    ),
                    line_id: Some(line.id),
                    xy: Some(MetersXY::new(
                        0.5 * (w[0].x + w[1].x),
                        0.5 * (w[0].y + w[1].y),
                    )),
                });
            }
        }

        if line.mode == TransitMode::Metro {
            let min_r = min_curve_radius_m(&stop_xys);
            if min_r < spec.min_curve_radius_m {
                issues.push(EngineeringIssue {
                    severity: IssueSeverity::Error,
                    code: "METRO_SHARP_CURVE".into(),
                    message: format!(
                        "Metro '{}' alignment has tight curve radius {:.0}m (min {:.0}m)",
                        line.name, min_r, spec.min_curve_radius_m
                    ),
                    line_id: Some(line.id),
                    xy: stop_xys.get(1).copied(),
                });
            }
            if let Some(ref prof) = line.metro_profile {
                if prof.max_grade_pct > spec.max_grade_pct + 0.15 {
                    issues.push(EngineeringIssue {
                        severity: IssueSeverity::Error,
                        code: "METRO_GRADE_EXCEEDED".into(),
                        message: format!(
                            "Metro '{}' tunnel grade {:.1}% exceeds {:.1}% hard limit",
                            line.name, prof.max_grade_pct, spec.max_grade_pct
                        ),
                        line_id: Some(line.id),
                        xy: None,
                    });
                }
                if prof.foundation_conflict_length_m > 40.0 {
                    issues.push(EngineeringIssue {
                        severity: IssueSeverity::Warning,
                        code: "SHALLOW_FOUNDATION_CONFLICT".into(),
                        message: format!(
                            "Metro '{}' has {:.0}m of shallow tunnel under dense buildings",
                            line.name, prof.foundation_conflict_length_m
                        ),
                        line_id: Some(line.id),
                        xy: None,
                    });
                }
            }
        } else {
            // Surface mode checks: DEM street grade & road width/lanes
            let mut worst_grade = 0.0f32;
            let mut worst_grade_xy = None;
            let mut narrow_edges = 0u32;
            let mut narrow_xy = None;

            for &eid in &line.forward_edges {
                let ei = eid.as_usize();
                if ei >= world.graph.num_edges() {
                    continue;
                }
                let g = world.graph.edge_max_grade_pct[ei];
                if g > worst_grade {
                    worst_grade = g;
                    worst_grade_xy = Some(world.graph.node_xy[world.graph.edge_targets[ei].as_usize()]);
                }
                if (line.mode == TransitMode::Tram || line.dedicated_lane)
                    && world.graph.edge_width_m[ei] < spec.min_road_width_m
                {
                    narrow_edges += 1;
                    if narrow_xy.is_none() {
                        narrow_xy =
                            Some(world.graph.node_xy[world.graph.edge_sources[ei].as_usize()]);
                    }
                }
            }

            if worst_grade > spec.max_grade_pct {
                issues.push(EngineeringIssue {
                    severity: IssueSeverity::Error,
                    code: "SURFACE_GRADE_EXCEEDED".into(),
                    message: format!(
                        "{:?} '{}' climbs {:.1}% street grade (max {:.1}%)",
                        line.mode, line.name, worst_grade, spec.max_grade_pct
                    ),
                    line_id: Some(line.id),
                    xy: worst_grade_xy,
                });
            }
            if narrow_edges > 0 {
                issues.push(EngineeringIssue {
                    severity: IssueSeverity::Warning,
                    code: "NARROW_STREET_CORRIDOR".into(),
                    message: format!(
                        "{:?} '{}' uses {} narrow street segments (< {:.1}m width)",
                        line.mode, line.name, narrow_edges, spec.min_road_width_m
                    ),
                    line_id: Some(line.id),
                    xy: narrow_xy,
                });
            }
        }

        // Fleet & Depot stabling capacity check
        let one_way_s = line.free_flow_one_way_time_s(world, &net.stops);
        let (_, total_fleet) = line.fleet_requirement(one_way_s);
        match line.depot_id {
            Some(did) if (did.as_usize()) < net.depots.len() => {
                *depot_fleet_demand.entry(did.0).or_insert(0) += total_fleet;
            }
            _ => {
                issues.push(EngineeringIssue {
                    severity: IssueSeverity::Warning,
                    code: "MISSING_DEPOT".into(),
                    message: format!(
                        "Line '{}' needs {} vehicles (incl. spares) but has no assigned {:?} depot",
                        line.name, total_fleet, line.mode
                    ),
                    line_id: Some(line.id),
                    xy: None,
                });
            }
        }
    }

    // 3. Check depot stabling capacities against total assigned fleet
    for depot in &net.depots {
        let used = depot_fleet_demand.get(&depot.id.0).copied().unwrap_or(0);
        if used > depot.capacity_vehicles {
            issues.push(EngineeringIssue {
                severity: IssueSeverity::Error,
                code: "DEPOT_OVER_CAPACITY".into(),
                message: format!(
                    "Depot '{}' assigned {} vehicles > capacity {}",
                    depot.name, used, depot.capacity_vehicles
                ),
                line_id: None,
                xy: Some(depot.xy),
            });
        }
    }

    // 4. Verify >= 7.0m vertical clearance between distinct intersecting Metro lines
    let metro_lines: Vec<_> = net
        .lines
        .iter()
        .filter(|l| l.mode == TransitMode::Metro && l.metro_profile.is_some())
        .collect();
    for i in 0..metro_lines.len() {
        for j in (i + 1)..metro_lines.len() {
            let p_a = metro_lines[i].metro_profile.as_ref().unwrap();
            let p_b = metro_lines[j].metro_profile.as_ref().unwrap();
            'outer: for sa in &p_a.samples {
                let xy_a = MetersXY::new(sa.x, sa.y);
                for sb in &p_b.samples {
                    let xy_b = MetersXY::new(sb.x, sb.y);
                    if xy_a.distance_sq(xy_b) <= 35.0 * 35.0
                        && (sa.tunnel_z_m - sb.tunnel_z_m).abs() < 7.0
                    {
                        issues.push(EngineeringIssue {
                            severity: IssueSeverity::Error,
                            code: "METRO_VERTICAL_CLASH".into(),
                            message: format!(
                                "Metro '{}' and '{}' cross with only {:.1}m vertical clearance (min 7.0m)",
                                metro_lines[i].name,
                                metro_lines[j].name,
                                (sa.tunnel_z_m - sb.tunnel_z_m).abs()
                            ),
                            line_id: Some(metro_lines[j].id),
                            xy: Some(xy_a),
                        });
                        break 'outer;
                    }
                }
            }
        }
    }

    let error_count = issues
        .iter()
        .filter(|i| i.severity == IssueSeverity::Error)
        .count() as u32;
    let warning_count = (issues.len() as u32) - error_count;

    ValidationReport {
        is_valid: error_count == 0,
        error_count,
        warning_count,
        issues,
    }
}
