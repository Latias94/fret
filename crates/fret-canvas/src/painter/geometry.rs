use std::f64::consts::{FRAC_PI_2, TAU};

use fret_render::{Affine2d, Color, DrawCmd, DrawList, Rect};

use super::{Point, Stroke, solid_quad};
use crate::MAX_GRID_LINES;

const DEFAULT_TOLERANCE: f64 = 0.25;
const MAX_CUBIC_DEPTH: u8 = 12;
const MAX_ARC_SEGMENTS: usize = 1024;
const MAX_DASH_INTERVALS: usize = 8192;

#[derive(Debug, Clone, Copy)]
pub(super) struct Segment {
    pub corners: [Point; 4],
    pub color: Color,
    start: Point,
    end: Point,
    size: Point,
    direction: Point,
}

impl Segment {
    pub fn new(start: Point, end: Point, stroke: Stroke) -> Option<Self> {
        let [dx, dy] = difference(start, end);
        let length = dx.hypot(dy);
        if !length.is_finite() || length == 0.0 || length > f64::from(f32::MAX) {
            return None;
        }
        let direction = [dx / length, dy / length];
        let half_width = f64::from(stroke.width) * 0.5;
        let normal = [-direction[1] * half_width, direction[0] * half_width];
        let offset = |point: Point, sign: f64| {
            std::array::from_fn(|axis| (f64::from(point[axis]) + sign * normal[axis]) as f32)
        };
        let corners = [
            offset(start, -1.0),
            offset(end, -1.0),
            offset(end, 1.0),
            offset(start, 1.0),
        ];
        bounds(&corners)?;
        Some(Self {
            corners,
            color: stroke.color,
            start,
            end,
            size: [length as f32, stroke.width],
            direction: direction.map(|value| value as f32),
        })
    }

    pub fn emit(self, out: &mut DrawList) {
        if self.start[0] == self.end[0] || self.start[1] == self.end[1] {
            if let Some(bounds) = bounds(&self.corners) {
                solid_quad(out, bounds, self.color);
            }
            return;
        }
        let [cos, sin] = self.direction;
        let transform = Affine2d::from_cols([cos, sin], [-sin, cos], self.start);
        let local = Rect::new(0.0, -self.size[1] * 0.5, self.size[0], self.size[1]);
        if valid_rect(transform.bounds(local)) {
            out.push_transform(transform.matrix());
            solid_quad(out, local, self.color);
            out.push(DrawCmd::PopTransform);
        }
    }
}

pub(super) fn bounds(points: &[Point]) -> Option<Rect> {
    point_bounds(points.iter().copied())
}

pub(super) fn point_bounds(points: impl Iterator<Item = Point>) -> Option<Rect> {
    let mut min = [f32::INFINITY; 2];
    let mut max = [f32::NEG_INFINITY; 2];
    for point in points {
        for axis in 0..2 {
            if !point[axis].is_finite() {
                return None;
            }
            min[axis] = min[axis].min(point[axis]);
            max[axis] = max[axis].max(point[axis]);
        }
    }
    let extent = |axis: usize| {
        let span = max[axis] - min[axis];
        if min[axis] + span < max[axis] {
            span.next_up()
        } else {
            span
        }
    };
    let rect = Rect::new(min[0], min[1], extent(0), extent(1));
    valid_rect(rect).then_some(rect)
}

pub(super) fn valid_rect(rect: Rect) -> bool {
    rect.width > 0.0
        && rect.height > 0.0
        && [
            rect.x,
            rect.y,
            rect.width,
            rect.height,
            rect.x + rect.width,
            rect.y + rect.height,
        ]
        .into_iter()
        .all(f32::is_finite)
        && rect.x + rect.width > rect.x
        && rect.y + rect.height > rect.y
}

fn difference(from: Point, to: Point) -> [f64; 2] {
    std::array::from_fn(|axis| f64::from(to[axis]) - f64::from(from[axis]))
}

pub(super) fn turn(first: Point, second: Point, third: Point) -> f64 {
    let [ax, ay] = difference(first, second);
    let [bx, by] = difference(first, third);
    ax * by - ay * bx
}

fn tolerance_or_default(tolerance: f32) -> f64 {
    if tolerance.is_finite() && tolerance > 0.0 {
        f64::from(tolerance)
    } else {
        DEFAULT_TOLERANCE
    }
}

/// Adaptive De Casteljau subdivision with a maximum of 4096 segments.
/// Invalid control points return an empty path. Invalid tolerance uses 0.25 logical pixels.
pub fn flatten_cubic(points: [Point; 4], tolerance: f32) -> Vec<Point> {
    if !points.iter().flatten().all(|value| value.is_finite()) {
        return Vec::new();
    }
    let mut path = vec![points[0]];
    subdivide(
        points.map(|point| point.map(f64::from)),
        tolerance_or_default(tolerance).powi(2),
        0,
        &mut path,
    );
    path
}

fn subdivide(points: [[f64; 2]; 4], tolerance_squared: f64, depth: u8, path: &mut Vec<Point>) {
    let [start, first, second, end] = points;
    if depth == MAX_CUBIC_DEPTH
        || [first, second]
            .into_iter()
            .all(|point| distance_squared(start, end, point) <= tolerance_squared)
    {
        let end = end.map(|value| value as f32);
        if path.last() != Some(&end) {
            path.push(end);
        }
        return;
    }
    let midpoint = |left: [f64; 2], right: [f64; 2]| {
        std::array::from_fn(|axis| left[axis].midpoint(right[axis]))
    };
    let left = midpoint(start, first);
    let middle = midpoint(first, second);
    let right = midpoint(second, end);
    let inner_left = midpoint(left, middle);
    let inner_right = midpoint(middle, right);
    let split = midpoint(inner_left, inner_right);
    subdivide(
        [start, left, inner_left, split],
        tolerance_squared,
        depth + 1,
        path,
    );
    subdivide(
        [split, inner_right, right, end],
        tolerance_squared,
        depth + 1,
        path,
    );
}

fn distance_squared(start: [f64; 2], end: [f64; 2], point: [f64; 2]) -> f64 {
    let [dx, dy] = [end[0] - start[0], end[1] - start[1]];
    let [px, py] = [point[0] - start[0], point[1] - start[1]];
    let length_squared = dx * dx + dy * dy;
    let projection = if length_squared == 0.0 {
        0.0
    } else {
        ((dx * px + dy * py) / length_squared).clamp(0.0, 1.0)
    };
    (px - dx * projection).powi(2) + (py - dy * projection).powi(2)
}

/// Approximates a circular arc with chord error controlled by `tolerance`, up to 1024 segments.
/// Angles are radians, positive clockwise in surface space. Sweep is capped to one revolution.
pub fn flatten_arc(
    center: Point,
    radius: f32,
    start_angle: f32,
    sweep_angle: f32,
    tolerance: f32,
) -> Vec<Point> {
    if !center
        .into_iter()
        .chain([radius, start_angle, sweep_angle])
        .all(f32::is_finite)
        || radius <= 0.0
        || sweep_angle == 0.0
    {
        return Vec::new();
    }
    let start = f64::from(start_angle).rem_euclid(TAU);
    let sweep = f64::from(sweep_angle).clamp(-TAU, TAU);
    let count = arc_steps(radius, sweep, tolerance);
    let mut path = Vec::with_capacity(count + 1);
    for index in 0..=count {
        let angle = if index == count && sweep.abs() == TAU {
            start
        } else {
            start + sweep * index as f64 / count as f64
        };
        let point = circle_point(center, radius, angle);
        if !point.into_iter().all(f32::is_finite) {
            return Vec::new();
        }
        if path.last() != Some(&point) {
            path.push(point);
        }
    }
    path
}

pub(super) fn circle_point(center: Point, radius: f32, angle: f64) -> Point {
    let (sin, cos) = angle.sin_cos();
    std::array::from_fn(|axis| {
        (f64::from(center[axis]) + f64::from(radius) * [cos, sin][axis]) as f32
    })
}

pub(super) fn arc_steps(radius: f32, sweep: f64, tolerance: f32) -> usize {
    let half_sagitta = tolerance_or_default(tolerance) / (2.0 * f64::from(radius));
    let step = (4.0 * half_sagitta.min(1.0).sqrt().asin()).min(FRAC_PI_2);
    (sweep.abs() / step)
        .ceil()
        .clamp(1.0, MAX_ARC_SEGMENTS as f64) as usize
}

pub(super) fn dashed(
    points: &[Point],
    dash: f32,
    gap: f32,
    phase: f32,
    mut emit: impl FnMut(Point, Point),
) {
    if ![dash, gap, phase].into_iter().all(f32::is_finite) || dash <= 0.0 || gap < 0.0 {
        return;
    }
    if gap == 0.0 {
        for pair in points.windows(2) {
            emit(pair[0], pair[1]);
        }
        return;
    }
    let dash = f64::from(dash);
    let period = dash + f64::from(gap);
    let mut position = f64::from(phase).rem_euclid(period);
    let mut intervals = 0;
    for pair in points.windows(2) {
        let [dx, dy] = difference(pair[0], pair[1]);
        let length = dx.hypot(dy);
        if !length.is_finite() || length == 0.0 {
            continue;
        }
        let point_at = |distance: f64| {
            if distance == length {
                return pair[1];
            }
            let fraction = distance / length;
            [
                (f64::from(pair[0][0]) + fraction * dx) as f32,
                (f64::from(pair[0][1]) + fraction * dy) as f32,
            ]
        };
        let mut cursor = 0.0;
        while cursor < length {
            let on = position < dash;
            let remaining = (if on { dash } else { period }) - position;
            let available = length - cursor;
            let next = (cursor + remaining).min(length);
            if intervals >= MAX_DASH_INTERVALS || next <= cursor {
                return;
            }
            if on {
                emit(point_at(cursor), point_at(next));
            }
            intervals += 1;
            cursor = next;
            position = if remaining > available {
                (position + available).min((if on { dash } else { period }).next_down())
            } else if on && dash < period {
                dash
            } else {
                0.0
            };
        }
    }
}

pub(super) fn grid_axis(
    min: f32,
    max: f32,
    origin: f32,
    spacing: f32,
    major_every: u32,
    mut emit: impl FnMut(f32, bool),
) {
    if !origin.is_finite() || !spacing.is_finite() || spacing <= 0.0 {
        return;
    }
    let [min, max, origin, spacing] = [min, max, origin, spacing].map(f64::from);
    let limit = MAX_GRID_LINES / 2;
    let min_stride = (max - min) / spacing / (limit - 1) as f64;
    let stride = if min_stride <= 1.0 {
        1.0
    } else {
        let major = f64::from(major_every.max(1));
        (min_stride / major).ceil() * major
    };
    let step = spacing * stride;
    let first = ((min - origin) / step).ceil();
    let mut last = None;
    for offset in 0..limit {
        let index = first + offset as f64;
        let value = index.mul_add(step, origin);
        if value > max {
            break;
        }
        let tick = value as f32;
        if value >= min && last != Some(tick) {
            let major =
                major_every > 0 && (index * stride).rem_euclid(f64::from(major_every)) == 0.0;
            emit(tick, major);
            last = Some(tick);
        }
    }
}

pub(super) fn polygon_outline(points: &[Point]) -> Vec<Point> {
    if bounds(points).is_none() {
        return Vec::new();
    }
    let mut polygon = points.to_vec();
    polygon.dedup();
    if polygon.first() == polygon.last() {
        polygon.pop();
    }
    let mut index = 0;
    while polygon.len() >= 3 && index < polygon.len() {
        let (prev, next) = neighbors(index, polygon.len());
        let previous = polygon[prev];
        let current = polygon[index];
        let next = polygon[next];
        let between = (0..2).all(|axis| {
            current[axis] >= previous[axis].min(next[axis])
                && current[axis] <= previous[axis].max(next[axis])
        });
        if between && turn(previous, current, next) == 0.0 {
            polygon.remove(index);
            index = index.saturating_sub(1);
        } else {
            index += 1;
        }
    }
    polygon
}

pub(super) fn polygon_triangles(points: &[Point]) -> Vec<[Point; 3]> {
    let mut polygon = polygon_outline(points);
    if polygon.len() < 3 {
        return Vec::new();
    }
    let area: f64 = polygon[1..]
        .windows(2)
        .map(|edge| turn(polygon[0], edge[0], edge[1]))
        .sum();
    if area == 0.0 {
        return Vec::new();
    }
    if area < 0.0 {
        polygon.reverse();
    }

    let mut triangles = Vec::with_capacity(polygon.len() - 2);
    while polygon.len() > 3 {
        let ear = (0..polygon.len()).find_map(|index| {
            let (prev, next) = neighbors(index, polygon.len());
            let [first, second, third] = [polygon[prev], polygon[index], polygon[next]];
            let occupied = |(other, &point): (usize, &Point)| {
                other != prev
                    && other != index
                    && other != next
                    && turn(first, second, point) >= 0.0
                    && turn(second, third, point) >= 0.0
                    && turn(third, first, point) >= 0.0
            };
            (turn(first, second, third) > 0.0 && !polygon.iter().enumerate().any(occupied))
                .then_some((index, [first, second, third]))
        });
        let Some((index, triangle)) = ear else {
            return Vec::new();
        };
        triangles.push(triangle);
        polygon.remove(index);
    }
    triangles.push([polygon[0], polygon[1], polygon[2]]);
    triangles
}

fn neighbors(index: usize, len: usize) -> (usize, usize) {
    (
        if index == 0 { len - 1 } else { index - 1 },
        (index + 1) % len,
    )
}
