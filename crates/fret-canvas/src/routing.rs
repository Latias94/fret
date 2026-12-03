//! Geometry helpers for edges whose endpoints and state are owned by the caller.

use super::geometry::{
    Point, Wide, distance, dot, finite, narrow, normal, offset, sub, unit, wide,
};
use super::path::{PathBuilder, VectorPath, cubic_tangent};

/// A clockwise triangle with its apex at `tip`. Direction need not be normalized.
pub fn arrowhead_polygon(
    tip: Point,
    direction: Point,
    length: f32,
    width: f32,
) -> Option<[Point; 3]> {
    if !finite(tip)
        || ![length, width]
            .into_iter()
            .all(|size| size.is_finite() && size > 0.0)
    {
        return None;
    }
    let direction = unit(wide(direction))?;
    let base = offset(wide(tip), direction, -f64::from(length));
    let side = normal(direction);
    let triangle = [
        tip,
        narrow(offset(base, side, f64::from(width) * 0.5)),
        narrow(offset(base, side, -f64::from(width) * 0.5)),
    ];
    let [tip, left, right] = triangle.map(wide);
    (triangle.into_iter().all(finite)
        && super::geometry::cross(sub(left, tip), sub(right, tip)) > 0.0)
        .then_some(triangle)
}

/// Both directions point out of their ports. The curve arrives against `end_dir`.
pub fn cubic_wire(
    start: Point,
    end: Point,
    start_dir: Point,
    end_dir: Point,
    curvature: f32,
) -> [Point; 4] {
    if !finite(start) || !finite(end) {
        return [if finite(start) { start } else { [0.0; 2] }; 4];
    }
    let [origin, target] = [start, end].map(wide);
    let delta = sub(target, origin);
    let fallback = unit(delta).unwrap_or([1.0, 0.0]);
    let first_dir = unit(wide(start_dir)).unwrap_or(fallback);
    let second_dir = unit(wide(end_dir)).unwrap_or(fallback.map(|coord| -coord));
    let curvature = nonnegative(curvature);
    let minimum = distance(origin, target) * 0.25;
    let handle = |point, direction, toward| {
        narrow(offset(
            point,
            direction,
            dot(toward, direction).max(minimum) * curvature,
        ))
    };
    let first = handle(origin, first_dir, delta);
    let second = handle(target, second_dir, sub(origin, target));
    [
        start,
        if finite(first) { first } else { start },
        if finite(second) { second } else { end },
        end,
    ]
}

/// Returns forward and reversed lanes, each offset by `amount` along its own normal.
pub fn offset_bidirectional_line(start: Point, end: Point, amount: f32) -> [[Point; 2]; 2] {
    let direction = unit(sub(wide(end), wide(start))).unwrap_or([0.0; 2]);
    let side = normal(direction);
    [
        [start, end].map(|point| shifted(point, side, amount)),
        [end, start].map(|point| shifted(point, side, -amount)),
    ]
}

/// Approximates parallel cubic lanes by shifting the controls along sampled normals.
/// The second cubic runs in reverse so its tangent points along the return transition.
pub fn offset_bidirectional_cubic(cubic: [Point; 4], amount: f32) -> [[Point; 4]; 2] {
    let normals =
        std::array::from_fn::<_, 4, _>(|index| normal(cubic_tangent(cubic, index as f64 / 3.0)));
    let forward = std::array::from_fn(|index| shifted(cubic[index], normals[index], amount));
    let reverse =
        std::array::from_fn(|index| shifted(cubic[3 - index], normals[3 - index], -amount));
    [forward, reverse]
}

/// A loop anchored at one port. Its apex lies `radius` units out along `normal`.
pub fn self_loop_cubic(anchor: Point, normal: Point, radius: f32) -> [Point; 4] {
    if !finite(anchor) {
        return [[0.0; 2]; 4];
    }
    let Some(direction) = unit(wide(normal)) else {
        return [anchor; 4];
    };
    let radius = nonnegative(radius);
    let center = offset(wide(anchor), direction, radius * 4.0 / 3.0);
    let side = super::geometry::normal(direction);
    let first = narrow(offset(center, side, radius));
    let second = narrow(offset(center, side, -radius));
    if finite(first) && finite(second) {
        [anchor, first, second, anchor]
    } else {
        [anchor; 4]
    }
}

/// Routes an orthogonal edge with quadratic corners. Directions are snapped to their dominant
/// axes, point out of the ports, and have straight leads of at least `offset` where possible.
pub fn smooth_step_path(
    start: Point,
    end: Point,
    start_dir: Point,
    end_dir: Point,
    corner_radius: f32,
    offset_length: f32,
) -> VectorPath {
    let mut path = PathBuilder::new();
    if !finite(start) || !finite(end) {
        return path.build();
    }
    let [start, end] = [start, end].map(wide);
    let delta = sub(end, start);
    let (axis, start_sign) = cardinal(start_dir, delta);
    let (end_axis, end_sign) = cardinal(end_dir, sub(start, end));
    let cross_axis = 1 - axis;
    let lead = nonnegative(offset_length).max(0.001);
    let mut from = start;
    from[axis] += start_sign * lead;
    let mut to = end;
    to[end_axis] += end_sign * lead;
    let corner = |primary, secondary| {
        let mut point = [0.0; 2];
        point[axis] = primary;
        point[cross_axis] = secondary;
        point
    };
    let mut waypoints = Vec::with_capacity(8);
    waypoints.extend([start, from]);
    if axis != end_axis {
        if (to[axis] - from[axis]) * start_sign >= 0.0
            && (from[cross_axis] - to[cross_axis]) * end_sign >= 0.0
        {
            waypoints.push(corner(to[axis], from[cross_axis]));
        } else {
            waypoints.push(corner(from[axis], to[cross_axis]));
        }
    } else if start_sign == end_sign && from[cross_axis] != to[cross_axis] {
        let track = (from[axis] * start_sign).max(to[axis] * start_sign) * start_sign;
        waypoints.extend([
            corner(track, from[cross_axis]),
            corner(track, to[cross_axis]),
        ]);
    } else if start_sign != end_sign && (to[axis] - from[axis]) * start_sign >= 0.0 {
        let track = from[axis].midpoint(to[axis]);
        waypoints.extend([
            corner(track, from[cross_axis]),
            corner(track, to[cross_axis]),
        ]);
    } else if from != to {
        let detour = from[cross_axis].max(to[cross_axis]) + lead;
        waypoints.extend([corner(from[axis], detour), corner(to[axis], detour)]);
    } else if start != end {
        let detour = from[cross_axis] + lead;
        let far = to[axis] + end_sign * lead;
        waypoints.extend([
            corner(from[axis], detour),
            corner(far, detour),
            corner(far, to[cross_axis]),
        ]);
        to[axis] = far;
    } else {
        return path.build();
    }
    waypoints.extend([to, end]);
    waypoints.dedup();
    if !waypoints.iter().copied().map(narrow).all(finite) {
        return path.build();
    }

    let radius = nonnegative(corner_radius);
    let mut cursor = narrow(start);
    path.move_to(cursor);
    for corners in waypoints.windows(3) {
        let [previous, joint, next] = [corners[0], corners[1], corners[2]];
        let incoming = sub(previous, joint);
        let outgoing = sub(next, joint);
        if dot(incoming, outgoing) != 0.0 || radius == 0.0 {
            let point = narrow(joint);
            if cursor != point {
                path.line_to(point);
            }
            cursor = point;
            continue;
        }
        let cut = radius.min(distance(previous, joint).min(distance(joint, next)) * 0.5);
        if let Some((incoming, outgoing)) = unit(incoming).zip(unit(outgoing)) {
            let before = narrow(offset(joint, incoming, cut));
            let after = narrow(offset(joint, outgoing, cut));
            if cursor != before {
                path.line_to(before);
            }
            path.quad_to(narrow(joint), after);
            cursor = after;
        }
    }
    if cursor != narrow(end) {
        path.line_to(narrow(end));
    }
    path.build()
}

fn cardinal(direction: Point, fallback: Wide) -> (usize, f64) {
    let direction = unit(wide(direction)).unwrap_or(fallback);
    let axis = usize::from(direction[1].abs() > direction[0].abs());
    (axis, direction[axis].signum())
}

fn nonnegative(value: f32) -> f64 {
    if value.is_finite() {
        f64::from(value.max(0.0))
    } else {
        0.0
    }
}

fn shifted(point: Point, direction: Wide, amount: f32) -> Point {
    if !finite(point) {
        return [0.0; 2];
    }
    let shifted = narrow(offset(wide(point), direction, f64::from(amount)));
    if finite(shifted) { shifted } else { point }
}
