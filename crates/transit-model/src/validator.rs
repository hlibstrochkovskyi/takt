use crate::metro_profile::segment_intersection_2d;
use crate::modes::TransitMode;
use crate::network::TransitNetwork;
use core_types::geo::point_in_polygon;
use core_types::{CityWorld, LineId, MetersXY};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Computes the minimum achievable tangent circular curve radius across interior polyline vertices.
/// For adjacent chords of lengths `a` and `b` meeting with deflection angle `theta` (`0..pi`),
/// the maximum tangent length available is `0.5 * min(a, b)`, so `R_max = 0.5 * min(a, b) / tan(theta / 2)`.
fn min_vertex_deflection_radius_m(pts: &[MetersXY]) -> (f32, Option<MetersXY>) {
    let mut min_r = f32::INFINITY;
    let mut worst_xy = None;
    for w in pts.windows(3) {
        let ux = w[1].x - w[0].x;
        let uy = w[1].y - w[0].y;
        let vx = w[2].x - w[1].x;
        let vy = w[2].y - w[1].y;
        let a = (ux * ux + uy * uy).sqrt();
        let b = (vx * vx + vy * vy).sqrt();
        if a < 1.0 || b < 1.0 {
            continue;
        }
        let cos_t = ((ux * vx + uy * vy) / (a * b)).clamp(-1.0, 1.0);
        if cos_t > 0.9992 {
            continue; // Essentially straight (< 2.3 deg)
        }
        // Exact algebraically safe identity for `0.5 * min(a, b) / tan(theta / 2)`:
        // avoids `f32::tan(pi/2)` sign-flip overflow on exact 180-degree reversals!
        let cot_half = ((1.0 + cos_t).max(0.0) / (1.0 - cos_t).max(1e-6)).sqrt();
        let r_max = 0.5 * a.min(b) * cot_half;
        if r_max < min_r {
            min_r = r_max;
            worst_xy = Some(w[1]);
        }
    }
    (min_r, worst_xy)
}

/// Samples a polyline at cumulative arc-length `target_s` using binary search + linear interpolation.
fn sample_polyline_at_s(pts: &[MetersXY], cum_s: &[f32], target_s: f32) -> MetersXY {
    let n = pts.len();
    if target_s <= 0.0 {
        return pts[0];
    }
    if target_s >= cum_s[n - 1] {
        return pts[n - 1];
    }
    let idx = match cum_s.binary_search_by(|s| s.total_cmp(&target_s)) {
        Ok(i) => return pts[i],
        Err(i) => i.saturating_sub(1).min(n - 2),
    };
    let ds = (cum_s[idx + 1] - cum_s[idx]).max(1e-5);
    let t = ((target_s - cum_s[idx]) / ds).clamp(0.0, 1.0);
    MetersXY::new(
        pts[idx].x + (pts[idx + 1].x - pts[idx].x) * t,
        pts[idx].y + (pts[idx + 1].y - pts[idx].y) * t,
    )
}

/// Computes minimum street-alignment horizontal curve radius over a physical vehicle-scale
/// arc-length chord window `±chord_m` using the algebraically safe tangent formula
/// `R = 0.5 * eff_chord * sqrt((1 + cos_t) / (1 - cos_t))`.
/// - Exact `R = 0.0m` on 180° collinear reversals (immune to `f32::tan(pi/2)` sign flip!).
/// - Clamps cleanly near polyline endpoints so sharp turns near termini are never skipped.
/// - Eliminates false-positive `2m` radii from 1–4m OSM crosswalk/intersection digitization nodes.
/// Hard curve-radius error threshold on raw 30m-chord OSM street centerlines.
///
/// An isolated 90°–105° urban arterial intersection measures `11.5–15m` on raw sharp OSM
/// centerline vertices even though real European trams/BRTs curve smoothly across the intersection
/// box (`R >= 18–22m` physical track, BOStrab urban tram curves). Genuine acute hairpins
/// (`>127°` for Tram at `7.5m`, `>133°` for BRT at `6.5m` on a 30m chord), U-turns (`0m`),
/// and tight S-chicanes fall below these thresholds and remain hard engineering errors.
#[inline]
pub(crate) fn surface_hard_curve_error_radius_m(mode: TransitMode) -> f32 {
    match mode {
        TransitMode::Tram => 7.5,
        TransitMode::Brt => 6.5,
        _ => 0.0,
    }
}

pub(crate) fn min_surface_chord_radius_m(
    pts: &[MetersXY],
    chord_m: f32,
) -> (f32, Option<MetersXY>) {
    if pts.len() < 3 {
        return (f32::INFINITY, None);
    }
    let mut cum_s = Vec::with_capacity(pts.len());
    cum_s.push(0.0f32);
    for w in pts.windows(2) {
        let d = w[0].distance_to(w[1]);
        cum_s.push(cum_s.last().copied().unwrap_or(0.0) + d);
    }
    let total_s = *cum_s.last().unwrap_or(&0.0);
    if total_s < 8.0 {
        return (f32::INFINITY, None);
    }

    let eff_chord = chord_m.min(total_s * 0.45).max(4.0);
    let step = (eff_chord * 0.25).max(4.0);
    let mut min_r = f32::INFINITY;
    let mut worst_xy = None;

    let mut eval_at = |s: f32| {
        let half = eff_chord.min(s).min(total_s - s);
        if half < 3.0 {
            return;
        }
        let p0 = sample_polyline_at_s(pts, &cum_s, s - half);
        let p1 = sample_polyline_at_s(pts, &cum_s, s);
        let p2 = sample_polyline_at_s(pts, &cum_s, s + half);
        let ux = p1.x - p0.x;
        let uy = p1.y - p0.y;
        let vx = p2.x - p1.x;
        let vy = p2.y - p1.y;
        let a = (ux * ux + uy * uy).sqrt();
        let b = (vx * vx + vy * vy).sqrt();
        if a > 0.5 && b > 0.5 {
            let cos_t = ((ux * vx + uy * vy) / (a * b)).clamp(-1.0, 1.0);
            if cos_t <= 0.9992 {
                let cot_half = ((1.0 + cos_t).max(0.0) / (1.0 - cos_t).max(1e-6)).sqrt();
                // Near line termini where `half` shrinks below `eff_chord`, normalize non-reversal
                // turns (`cos_t >= -0.50`, <=120°) to `eff_chord` so an ordinary 90° terminal street
                // corner isn't scaled into a fake hard error, while genuine reversals (>120°) still
                // measure their exact tiny radius!
                let norm_half = if half < eff_chord && cos_t >= -0.50 {
                    eff_chord
                } else {
                    half
                };
                let r = 0.5 * norm_half * cot_half;
                if r < min_r {
                    min_r = r;
                    worst_xy = Some(p1);
                }
            }
        }
    };

    // Sample uniformly along arc length AND directly at interior polyline vertices
    let mut s = 6.0f32.min(total_s * 0.5);
    while s <= total_s - 6.0f32.min(total_s * 0.5) {
        eval_at(s);
        s += step;
    }
    for &vs in &cum_s[1..cum_s.len() - 1] {
        eval_at(vs);
    }

    (min_r, worst_xy)
}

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
                message: format!(
                    "Depot '{}' cannot be placed inside a water body",
                    depot.name
                ),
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

        // Physical minimum headway across ALL active service periods (signaling & turnback ceiling)
        // for frequency-based lines (timetabled lines are governed directly by their schedule).
        if line.timetable.is_empty() {
            let active_headways = [
                ("peak", Some(line.service.peak_headway_s)),
                ("off-peak", Some(line.service.offpeak_headway_s)),
                ("night", line.service.night_headway_s),
            ];
            for (label, hw_opt) in active_headways {
                if let Some(hw) = hw_opt {
                    if hw < spec.min_headway_s {
                        issues.push(EngineeringIssue {
                            severity: IssueSeverity::Error,
                            code: "HEADWAY_BELOW_SIGNAL_LIMIT".into(),
                            message: format!(
                                "Line '{}' {} headway {}s is below {:?} signaling limit ({}s)",
                                line.name, label, hw, line.mode, spec.min_headway_s
                            ),
                            line_id: Some(line.id),
                            xy: None,
                        });
                    }
                }
            }
        }

        // Turnback sidings check on rail lines
        if matches!(line.mode, TransitMode::Metro | TransitMode::Tram) && !line.has_turnback_sidings
        {
            issues.push(EngineeringIssue {
                severity: IssueSeverity::Warning,
                code: "MISSING_TURNBACK".into(),
                message: format!("Rail line '{}' lacks terminal turnback sidings", line.name),
                line_id: Some(line.id),
                xy: net
                    .stops
                    .get(line.forward_stops[0].as_usize())
                    .map(|s| s.xy),
            });
        }

        // Station spacing & horizontal curve radius checks (check reverse_stops too when paired
        // inbound platforms differ from a simple reversal of forward_stops!)
        let stop_xys: Vec<MetersXY> = line
            .forward_stops
            .iter()
            .filter_map(|sid| net.stops.get(sid.as_usize()).map(|s| s.xy))
            .collect();
        let rev_distinct = !line.reverse_stops.is_empty()
            && (line.reverse_stops.len() != line.forward_stops.len()
                || line
                    .reverse_stops
                    .iter()
                    .zip(line.forward_stops.iter().rev())
                    .any(|(a, b)| a != b));
        let rev_stop_xys: Vec<MetersXY> = if rev_distinct {
            line.reverse_stops
                .iter()
                .filter_map(|sid| net.stops.get(sid.as_usize()).map(|s| s.xy))
                .collect()
        } else {
            Vec::new()
        };

        for (dir_tag, dir_xys) in [("", &stop_xys), (" (inbound)", &rev_stop_xys)] {
            for (i, w) in dir_xys.windows(2).enumerate() {
                let d = w[0].distance_to(w[1]);
                if d < spec.min_station_spacing_m * 0.75 {
                    issues.push(EngineeringIssue {
                        severity: IssueSeverity::Warning,
                        code: "STATIONS_TOO_CLOSE".into(),
                        message: format!(
                            "Line '{}'{} stops {}–{} are only {:.0}m apart (recommended >= {:.0}m)",
                            line.name,
                            dir_tag,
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
                            "Line '{}'{} stops {}–{} gap is {:.0}m (recommended <= {:.0}m)",
                            line.name,
                            dir_tag,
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
        }

        if line.mode == TransitMode::Metro {
            let (min_r, worst_curve_xy) = min_vertex_deflection_radius_m(&stop_xys);
            if min_r < spec.min_curve_radius_m {
                issues.push(EngineeringIssue {
                    severity: IssueSeverity::Error,
                    code: "METRO_SHARP_CURVE".into(),
                    message: format!(
                        "Metro '{}' alignment has tight curve radius {:.0}m (min {:.0}m)",
                        line.name, min_r, spec.min_curve_radius_m
                    ),
                    line_id: Some(line.id),
                    xy: worst_curve_xy,
                });
            }
            if let Some(ref prof) = line.metro_profile {
                if prof.max_grade_pct > spec.max_grade_pct + 0.05 {
                    issues.push(EngineeringIssue {
                        severity: IssueSeverity::Error,
                        code: "METRO_GRADE_EXCEEDED".into(),
                        message: format!(
                            "Metro '{}' tunnel grade {:.2}% exceeds {:.1}% hard limit",
                            line.name, prof.max_grade_pct, spec.max_grade_pct
                        ),
                        line_id: Some(line.id),
                        xy: None,
                    });
                }
            }
        } else {
            // Surface mode checks: continuous road connectivity in both directions,
            // DEM street grade, road width/lanes, and tram/BRT turn radii
            let verify_surface_chain = |stops: &[core_types::StopId],
                                        edges: &[core_types::EdgeId]|
             -> bool {
                let nodes: Vec<core_types::NodeId> = stops
                    .iter()
                    .filter_map(|sid| net.stops.get(sid.as_usize()).map(|s| s.snapped_node))
                    .collect();
                if nodes.len() < 2 {
                    return true;
                }
                let has_distinct_pair = nodes.windows(2).any(|w| w[0] != w[1]);
                if !has_distinct_pair {
                    return matches!(
                        line.lock_state,
                        crate::LockState::ExistingLocked | crate::LockState::ExistingEditable
                    );
                }
                if edges.is_empty() {
                    return false;
                }
                let mut target_idx = 0usize;
                while target_idx + 1 < nodes.len() && nodes[target_idx] == nodes[target_idx + 1] {
                    target_idx += 1;
                }
                let mut cur_node = nodes[target_idx];
                let mut next_stop = target_idx + 1;
                for &eid in edges {
                    let ei = eid.as_usize();
                    if ei >= world.graph.num_edges() {
                        return false;
                    }
                    if world.graph.edge_sources[ei] != cur_node {
                        return false;
                    }
                    cur_node = world.graph.edge_targets[ei];
                    while next_stop < nodes.len() && cur_node == nodes[next_stop] {
                        next_stop += 1;
                    }
                }
                next_stop >= nodes.len()
            };

            if !verify_surface_chain(&line.forward_stops, &line.forward_edges)
                || !verify_surface_chain(&line.reverse_stops, &line.reverse_edges)
            {
                issues.push(EngineeringIssue {
                    severity: IssueSeverity::Error,
                    code: "SURFACE_DISCONNECTED_ROUTE".into(),
                    message: format!(
                        "{:?} '{}' has disconnected or missing street edges between consecutive stops",
                        line.mode, line.name
                    ),
                    line_id: Some(line.id),
                    xy: stop_xys.first().copied(),
                });
            }

            // Inspect BOTH forward AND reverse directed edges!
            let mut worst_grade = 0.0f32;
            let mut worst_grade_xy = None;
            let mut narrow_edges = 0u32;
            let mut narrow_xy = None;

            for &eid in line.forward_edges.iter().chain(line.reverse_edges.iter()) {
                let ei = eid.as_usize();
                if ei >= world.graph.num_edges() {
                    continue;
                }
                let g = world.graph.edge_max_grade_pct[ei];
                if g > worst_grade {
                    worst_grade = g;
                    worst_grade_xy =
                        Some(world.graph.node_xy[world.graph.edge_targets[ei].as_usize()]);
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

            // Check horizontal turn radius across BOTH directions so a mild forward warning
            // can never mask a severe reverse-direction hard curvature error!
            if matches!(line.mode, TransitMode::Tram | TransitMode::Brt) {
                let mut worst_curve_r = f32::INFINITY;
                let mut worst_curve_xy: Option<MetersXY> = None;
                for edges in [&line.forward_edges, &line.reverse_edges] {
                    if edges.is_empty() {
                        continue;
                    }
                    let mut poly: Vec<MetersXY> = Vec::new();
                    for &eid in edges {
                        let ei = eid.as_usize();
                        if ei >= world.graph.num_edges() {
                            continue;
                        }
                        let p0 = world.geometry.point_offsets[ei] as usize;
                        let p1 = world.geometry.point_offsets[ei + 1] as usize;
                        for (k, &pt) in world.geometry.points_xy[p0..p1].iter().enumerate() {
                            if k == 0 && !poly.is_empty() {
                                continue;
                            }
                            poly.push(pt);
                        }
                    }
                    let (min_r, xy) = min_surface_chord_radius_m(&poly, 30.0);
                    if min_r < worst_curve_r {
                        worst_curve_r = min_r;
                        worst_curve_xy = xy;
                    }
                }
                if worst_curve_r < spec.min_curve_radius_m {
                    let hard_r = surface_hard_curve_error_radius_m(line.mode);
                    let is_existing = matches!(
                        line.lock_state,
                        crate::LockState::ExistingLocked | crate::LockState::ExistingEditable
                    );
                    issues.push(EngineeringIssue {
                        severity: if !is_existing && worst_curve_r < hard_r {
                            IssueSeverity::Error
                        } else {
                            IssueSeverity::Warning
                        },
                        code: "SURFACE_SHARP_CURVE".into(),
                        message: format!(
                            "{:?} '{}' has tight street turn radius {:.0}m (min {:.0}m)",
                            line.mode, line.name, worst_curve_r, spec.min_curve_radius_m
                        ),
                        line_id: Some(line.id),
                        xy: worst_curve_xy,
                    });
                }
            }
        }

        // Fleet & Depot stabling capacity check (match by depot.id AND compatible mode!)
        let round_trip_s = line.planning_round_trip_s(world, &net.stops);
        let (_, total_fleet) = line.fleet_requirement_from_round_trip(round_trip_s);
        match line
            .depot_id
            .and_then(|did| net.depots.iter().find(|d| d.id == did))
        {
            Some(depot) if depot.mode == line.mode => {
                *depot_fleet_demand.entry(depot.id.0).or_insert(0) += total_fleet;
            }
            Some(depot) => {
                issues.push(EngineeringIssue {
                    severity: IssueSeverity::Error,
                    code: "DEPOT_MODE_MISMATCH".into(),
                    message: format!(
                        "Line '{}' ({:?}) is assigned to incompatible {:?} depot '{}'",
                        line.name, line.mode, depot.mode, depot.name
                    ),
                    line_id: Some(line.id),
                    xy: Some(depot.xy),
                });
            }
            None => {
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

    // 4. Verify >= 7.0m vertical clearance at EXACT 2D segment crossings between Metro lines
    let metro_lines: Vec<_> = net
        .lines
        .iter()
        .filter(|l| l.mode == TransitMode::Metro && l.metro_profile.is_some())
        .collect();
    for i in 0..metro_lines.len() {
        for j in (i + 1)..metro_lines.len() {
            let p_a = metro_lines[i].metro_profile.as_ref().unwrap();
            let p_b = metro_lines[j].metro_profile.as_ref().unwrap();
            'outer: for wa in p_a.samples.windows(2) {
                let a0 = MetersXY::new(wa[0].x, wa[0].y);
                let a1 = MetersXY::new(wa[1].x, wa[1].y);
                for wb in p_b.samples.windows(2) {
                    let b0 = MetersXY::new(wb[0].x, wb[0].y);
                    let b1 = MetersXY::new(wb[1].x, wb[1].y);
                    if let Some((ta, tb, cross_xy)) = segment_intersection_2d(a0, a1, b0, b1) {
                        let za = wa[0].tunnel_z_m + ta * (wa[1].tunnel_z_m - wa[0].tunnel_z_m);
                        let zb = wb[0].tunnel_z_m + tb * (wb[1].tunnel_z_m - wb[0].tunnel_z_m);
                        let sep = (za - zb).abs();
                        if sep < 7.0 {
                            issues.push(EngineeringIssue {
                                severity: IssueSeverity::Error,
                                code: "METRO_VERTICAL_CLASH".into(),
                                message: format!(
                                    "Metro '{}' and '{}' cross with only {:.1}m vertical clearance (min 7.0m)",
                                    metro_lines[i].name, metro_lines[j].name, sep
                                ),
                                line_id: Some(metro_lines[j].id),
                                xy: Some(cross_xy),
                            });
                            break 'outer;
                        }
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
