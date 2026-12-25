//! How tightly a line turns.

use crate::modes::TransitMode;
use core_types::{CityWorld, EdgeId, MetersXY};

/// Deflections with a cosine above this (less than 2.3 degrees) count as straight.
const STRAIGHT_COS: f32 = 0.9992;

/// Turns on the streets are measured over this distance before and after the corner, so that
/// digitization noise of a few metres does not look like a tight curve.
const STREET_CHORD_M: f32 = 30.0;

/// The smallest radius of a line and where it is. The radius is infinite if the line is straight.
pub(crate) type TightestCurve = (f32, Option<MetersXY>);

/// Radius below which a street route cannot be driven at all.
///
/// A plain right-angled corner measures 11 to 15 m on the centre lines of OpenStreetMap, although
/// vehicles take it with 18 m and more by using the whole junction. Only hairpins (more than about
/// 130 degrees) and turning back on the spot stay below these limits.
pub(crate) fn surface_hard_curve_error_radius_m(mode: TransitMode) -> f32 {
    match mode {
        TransitMode::Tram => 7.5,
        TransitMode::Brt => 6.5,
        _ => 0.0,
    }
}

/// Cosine of the change of direction at `b` and the lengths of both sides.
fn deflection(a: MetersXY, b: MetersXY, c: MetersXY) -> (f32, f32, f32) {
    let (ux, uy) = (b.x - a.x, b.y - a.y);
    let (vx, vy) = (c.x - b.x, c.y - b.y);
    let before = (ux * ux + uy * uy).sqrt();
    let after = (vx * vx + vy * vy).sqrt();
    let cos = ((ux * vx + uy * vy) / (before * after)).clamp(-1.0, 1.0);
    (cos, before, after)
}

/// Radius of the arc that touches both sides of a corner at the distance `tangent_m` from it:
/// `tangent / tan(angle / 2)`. Written with the cosine, because the tangent overflows with a
/// change of sign when the line turns back.
fn arc_radius_m(tangent_m: f32, cos: f32) -> f32 {
    tangent_m * ((1.0 + cos).max(0.0) / (1.0 - cos).max(1e-6)).sqrt()
}

/// Tightest curve of a tunnel through the given points, if every curve may use half of the
/// distance to the next point.
pub(super) fn min_vertex_deflection_radius_m(pts: &[MetersXY]) -> TightestCurve {
    let mut tightest = (f32::INFINITY, None);
    for w in pts.windows(3) {
        let (cos, before, after) = deflection(w[0], w[1], w[2]);
        if before < 1.0 || after < 1.0 || cos > STRAIGHT_COS {
            continue;
        }
        let radius = arc_radius_m(0.5 * before.min(after), cos);
        if radius < tightest.0 {
            tightest = (radius, Some(w[1]));
        }
    }
    tightest
}

/// A polyline that can be sampled by the distance from its start.
struct Path<'a> {
    pts: &'a [MetersXY],
    distance_m: Vec<f32>,
}

impl<'a> Path<'a> {
    fn new(pts: &'a [MetersXY]) -> Self {
        let mut distance_m = Vec::with_capacity(pts.len());
        let mut s = 0.0f32;
        distance_m.push(s);
        for w in pts.windows(2) {
            s += w[0].distance_to(w[1]);
            distance_m.push(s);
        }
        Self { pts, distance_m }
    }

    fn length_m(&self) -> f32 {
        *self.distance_m.last().unwrap_or(&0.0)
    }

    fn at(&self, s: f32) -> MetersXY {
        let last = self.pts.len() - 1;
        if s <= 0.0 {
            return self.pts[0];
        }
        if s >= self.distance_m[last] {
            return self.pts[last];
        }
        let i = match self.distance_m.binary_search_by(|d| d.total_cmp(&s)) {
            Ok(i) => return self.pts[i],
            Err(i) => i.saturating_sub(1).min(last - 1),
        };
        let (a, b) = (self.pts[i], self.pts[i + 1]);
        let length = (self.distance_m[i + 1] - self.distance_m[i]).max(1e-5);
        let t = ((s - self.distance_m[i]) / length).clamp(0.0, 1.0);
        MetersXY::new(a.x + (b.x - a.x) * t, a.y + (b.y - a.y) * t)
    }

    /// Radius of the turn within `chord_m` before and after `s`, with the point there.
    fn turn_at(&self, s: f32, chord_m: f32) -> Option<(f32, MetersXY)> {
        let half = chord_m.min(s).min(self.length_m() - s);
        if half < 3.0 {
            return None;
        }
        let here = self.at(s);
        let (cos, before, after) = deflection(self.at(s - half), here, self.at(s + half));
        if before <= 0.5 || after <= 0.5 || cos > STRAIGHT_COS {
            return None;
        }
        // Close to the ends of the line there is less than a full chord to measure with. A turn of
        // up to 120 degrees is judged like the same corner in the middle of the line.
        let tangent = if cos >= -0.50 { chord_m } else { half };
        Some((arc_radius_m(0.5 * tangent, cos), here))
    }
}

/// Tightest turn of a route on the streets. Edges that the city does not have are left out.
pub(crate) fn tightest_street_curve(world: &CityWorld, route: &[EdgeId]) -> TightestCurve {
    let mut course: Vec<MetersXY> = Vec::new();
    for &edge in route
        .iter()
        .filter(|e| e.as_usize() < world.graph.num_edges())
    {
        // The first point of an edge is the last one of the edge before.
        let shared = usize::from(!course.is_empty());
        course.extend(world.geometry.edge_points(edge).iter().skip(shared));
    }
    tightest_turn(&course, STREET_CHORD_M)
}

/// Tightest turn of a polyline, measured with chords of `chord_m`.
fn tightest_turn(pts: &[MetersXY], chord_m: f32) -> TightestCurve {
    let mut tightest = (f32::INFINITY, None);
    if pts.len() < 3 {
        return tightest;
    }
    let path = Path::new(pts);
    let length = path.length_m();
    if length < 8.0 {
        return tightest;
    }
    let chord = chord_m.min(length * 0.45).max(4.0);
    let step = (chord * 0.25).max(4.0);
    let margin = 6.0f32.min(length * 0.5);

    let regular = std::iter::successors(Some(margin), |s| Some(s + step))
        .take_while(|&s| s <= length - margin);
    let corners = path.distance_m[1..pts.len() - 1].iter().copied();
    for s in regular.chain(corners) {
        if let Some((radius, xy)) = path.turn_at(s, chord) {
            if radius < tightest.0 {
                tightest = (radius, Some(xy));
            }
        }
    }
    tightest
}

#[cfg(test)]
mod tests {
    use super::*;

    fn radius(points: &[(f32, f32)]) -> f32 {
        let pts: Vec<MetersXY> = points.iter().map(|&(x, y)| MetersXY::new(x, y)).collect();
        tightest_turn(&pts, STREET_CHORD_M).0
    }

    #[test]
    fn small_kinks_in_a_straight_street_are_not_curves() {
        let r = radius(&[
            (0.0, 0.0),
            (40.0, 0.0),
            (42.0, 1.0),
            (44.0, 0.0),
            (90.0, 0.0),
        ]);
        assert!(r > 100.0, "{r}");
    }

    #[test]
    fn a_hairpin_is_tight_and_turning_back_has_no_radius() {
        let hairpin = radius(&[(0.0, 0.0), (50.0, 0.0), (50.0, 4.0), (0.0, 4.0)]);
        assert!(hairpin < 10.0, "{hairpin}");
        let back = radius(&[(0.0, 0.0), (60.0, 0.0), (0.0, 0.0)]);
        assert!(back < 1.0, "{back}");
    }

    #[test]
    fn a_right_angled_corner_near_the_end_can_be_driven() {
        let r = radius(&[(0.0, 0.0), (20.0, 0.0), (20.0, 120.0)]);
        assert!(
            r >= surface_hard_curve_error_radius_m(TransitMode::Tram),
            "{r}"
        );
    }
}
