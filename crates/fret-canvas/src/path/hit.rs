use std::f64::consts::TAU;

use super::super::geometry::{
    Point, Wide, distance, distance_sq, finite, lerp, narrow, normal, on_segment, project, sub,
    tolerance_or_default, wide,
};
use super::{Bezier, Curve, FlattenedEdge, Span, VectorPath};

/// Closest point on a tested centerline within the caller's distance threshold.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PathHit {
    /// Picked point in path coordinates.
    pub point: Point,
    /// Euclidean distance to the query in the same units as the path.
    pub distance: f32,
    /// Local parameter on the original segment.
    pub t: f32,
    /// Approximate length from the beginning of the path to the picked point.
    pub arc_length: f64,
    /// Zero-based subpath containing the point.
    pub subpath_index: usize,
    /// Zero-based segment within that subpath.
    pub segment_index: usize,
}

/// Position and frame evaluated at one point on a cubic Bézier curve.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PathSample {
    /// Point on the curve in path coordinates.
    pub point: Point,
    /// Unit direction of travel, or zero for a constant curve.
    pub tangent: Point,
    /// Perpendicular unit direction, or zero for a constant curve.
    pub normal: Point,
    /// Parameter in the inclusive range from zero to one.
    pub t: f32,
    /// Approximate length measured from the start of the curve.
    pub arc_length: f64,
}

/// Finds the nearest point on the polyline, including a closing edge when requested.
/// Degenerate edges remain pickable as points. Edges incident to non-finite points are skipped.
pub fn hit_test_polyline(
    points: &[Point],
    closed: bool,
    query: Point,
    max_distance: f32,
) -> Option<PathHit> {
    let mut nearest = Nearest::new(query, max_distance)?;
    let first = *points.first()?;
    let last = *points.last()?;
    let closing = (closed || points.len() == 1).then_some([last, first]);
    let mut arc = 0.0;
    for (index, points) in points
        .windows(2)
        .map(|pair| [pair[0], pair[1]])
        .chain(closing)
        .enumerate()
    {
        if points.into_iter().all(finite) {
            let next = arc + distance(wide(points[0]), wide(points[1]));
            nearest.visit(
                FlattenedEdge {
                    points,
                    t: [0.0, 1.0],
                    arc_length: [arc, next],
                    subpath_index: 0,
                    segment_index: index,
                },
                Span::Line,
            );
            arc = next;
        }
    }
    nearest.hit
}

/// Refines candidate chords against the original cubic, including near the distance threshold.
pub fn hit_test_cubic(
    cubic: [Point; 4],
    query: Point,
    tolerance: f32,
    max_distance: f32,
) -> Option<PathHit> {
    let curve = Bezier::cubic(cubic)?;
    let mut nearest = Nearest::new(query, max_distance)?;
    if curve.bounds().distance_sq(nearest.query) > nearest.best_sq {
        return None;
    }
    let mut arc = 0.0;
    Curve::Bezier(curve).flatten(tolerance, |points, range, span| {
        let next = arc + distance(wide(points[0]), wide(points[1]));
        nearest.visit(
            FlattenedEdge {
                points,
                t: range.map(|parameter| parameter as f32),
                arc_length: [arc, next],
                subpath_index: 0,
                segment_index: 0,
            },
            span,
        );
        arc = next;
    });
    nearest.hit
}

/// Finds the nearest point on a multi-subpath centerline within `max_distance`.
/// Both the distance threshold and chord tolerance use path coordinates.
pub fn hit_test_path(
    path: &VectorPath,
    query: Point,
    tolerance: f32,
    max_distance: f32,
) -> Option<PathHit> {
    let mut nearest = Nearest::new(query, max_distance)?;
    if path.control_bounds()?.distance_sq(nearest.query) > nearest.best_sq {
        return None;
    }
    path.visit(tolerance, |edge, span| nearest.visit(edge, span));
    nearest.hit
}

struct Nearest {
    query: Wide,
    best_sq: f64,
    hit: Option<PathHit>,
}

impl Nearest {
    fn new(query: Point, max_distance: f32) -> Option<Self> {
        (finite(query) && max_distance.is_finite() && max_distance >= 0.0).then(|| Self {
            query: wide(query),
            best_sq: f64::from(max_distance).powi(2),
            hit: None,
        })
    }

    fn visit(&mut self, edge: FlattenedEdge, span: Span) {
        match span {
            Span::Line => {
                let ends = edge.points.map(wide);
                let fraction = project(ends, self.query);
                self.consider(edge, self.chord_point(ends, fraction), fraction);
            }
            Span::Bezier(curve) => self.refine(edge, curve, [0.0, 1.0], 16),
            Span::Arc(arc) => {
                let delta = sub(self.query, arc.center);
                let angle = delta[1].atan2(delta[0]);
                let fraction =
                    ((angle - arc.start) * arc.sweep.signum()).rem_euclid(TAU) / arc.sweep.abs();
                let [start, end] = edge.t.map(f64::from);
                self.consider(edge, arc.point(start), 0.0);
                self.consider(edge, arc.point(end), 1.0);
                if (start..=end).contains(&fraction) {
                    self.consider(
                        edge,
                        arc.point(fraction),
                        (fraction - start) / (end - start),
                    );
                }
            }
        }
    }

    fn refine(&mut self, edge: FlattenedEdge, curve: Bezier, range: [f64; 2], depth: u8) {
        if curve.bounds().distance_sq(self.query) > self.best_sq {
            return;
        }
        let ends = curve.ends();
        let chord_fraction = project(ends, self.query);
        let chord_point = self.chord_point(ends, chord_fraction);
        let chord_distance = distance(self.query, chord_point);
        let error = curve.chord_error_sq().sqrt();
        if (chord_distance - error).max(0.0).powi(2) > self.best_sq {
            return;
        }
        if error == 0.0 {
            let parameter = curve.parameter_at_chord_fraction(chord_fraction);
            self.consider(edge, chord_point, interpolate(range, parameter));
            return;
        }
        let parameter = if depth == 0 || error <= 1e-7 {
            curve.parameter_at_chord_fraction(chord_fraction)
        } else {
            chord_fraction
        };
        self.consider(edge, ends[0], range[0]);
        self.consider(edge, ends[1], range[1]);
        self.consider(edge, curve.point(parameter), interpolate(range, parameter));
        if depth == 0 || error <= 1e-7 || self.best_sq == 0.0 {
            return;
        }
        let [left, right] = curve.split(0.5);
        let middle = range[0].midpoint(range[1]);
        if chord_fraction <= 0.5 {
            self.refine(edge, left, [range[0], middle], depth - 1);
            self.refine(edge, right, [middle, range[1]], depth - 1);
        } else {
            self.refine(edge, right, [middle, range[1]], depth - 1);
            self.refine(edge, left, [range[0], middle], depth - 1);
        }
    }

    fn chord_point(&self, ends: [Wide; 2], fraction: f64) -> Wide {
        if on_segment(ends, self.query) {
            self.query
        } else {
            lerp(ends[0], ends[1], fraction)
        }
    }

    fn consider(&mut self, edge: FlattenedEdge, point: Wide, parameter: f64) {
        let squared = distance_sq(point, self.query);
        if squared > self.best_sq || (squared == self.best_sq && self.hit.is_some()) {
            return;
        }
        self.best_sq = squared;
        let chord_fraction = project(edge.points.map(wide), point);
        self.hit = Some(PathHit {
            point: narrow(point),
            distance: squared.sqrt() as f32,
            t: interpolate(edge.t.map(f64::from), parameter) as f32,
            arc_length: interpolate(edge.arc_length, chord_fraction),
            subpath_index: edge.subpath_index,
            segment_index: edge.segment_index,
        });
    }
}

/// Samples the exact cubic at `t`, with arc length from the default flattening tolerance.
/// A constant curve has a zero tangent and normal. Non-finite controls return a zero sample.
pub fn sample_cubic_at_t(cubic: [Point; 4], t: f32) -> PathSample {
    let Some(curve) = Bezier::cubic(cubic) else {
        return empty_sample();
    };
    let parameter = fraction(t);
    let point = curve.point(parameter);
    let mut arc_length = 0.0;
    curve.flatten(tolerance_or_default(0.0), |leaf, range| {
        let ends = leaf.ends().map(|point| wide(narrow(point)));
        if range[0] < parameter {
            let ratio = if range[1] <= parameter {
                1.0
            } else {
                project(ends, point)
            };
            arc_length += distance(ends[0], ends[1]) * ratio;
        }
    });
    sample(curve, parameter, arc_length)
}

/// Maps a fraction of the flattened centerline length back to the exact cubic. Reducing
/// tolerance improves the length estimate. A flat cubic still uses its actual parameterization.
pub fn sample_cubic_at_arc_fraction(cubic: [Point; 4], amount: f32, tolerance: f32) -> PathSample {
    let Some(curve) = Bezier::cubic(cubic) else {
        return empty_sample();
    };
    let tolerance = tolerance_or_default(tolerance);
    let mut total = 0.0;
    let length = |leaf: Bezier| {
        let [start, end] = leaf.ends().map(|point| wide(narrow(point)));
        distance(start, end)
    };
    curve.flatten(tolerance, |leaf, _| total += length(leaf));
    let amount = fraction(amount);
    let target = total * amount;
    if amount == 0.0 || amount == 1.0 || total == 0.0 {
        return sample(curve, amount, target);
    }
    let mut arc = 0.0;
    let mut parameter = None;
    curve.flatten(tolerance, |leaf, range| {
        if parameter.is_some() {
            return;
        }
        let span_length = length(leaf);
        if span_length > 0.0 && arc + span_length >= target {
            let local =
                leaf.parameter_at_chord_fraction(((target - arc) / span_length).clamp(0.0, 1.0));
            parameter = Some(interpolate(range, local));
        }
        arc += span_length;
    });
    sample(curve, parameter.unwrap_or(1.0), target)
}

fn sample(curve: Bezier, parameter: f64, arc_length: f64) -> PathSample {
    let tangent = curve.tangent(parameter);
    PathSample {
        point: narrow(curve.point(parameter)),
        tangent: narrow(tangent),
        normal: narrow(normal(tangent)),
        t: parameter as f32,
        arc_length,
    }
}

fn empty_sample() -> PathSample {
    PathSample {
        point: [0.0; 2],
        tangent: [0.0; 2],
        normal: [0.0; 2],
        t: 0.0,
        arc_length: 0.0,
    }
}

fn fraction(value: f32) -> f64 {
    if value.is_nan() {
        0.0
    } else {
        f64::from(value.clamp(0.0, 1.0))
    }
}

fn interpolate([start, end]: [f64; 2], fraction: f64) -> f64 {
    start * (1.0 - fraction) + end * fraction
}
