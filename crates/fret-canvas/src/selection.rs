//! Marquee and even-odd lasso selection in caller-owned data coordinates.

use std::ops::ControlFlow;

use fret_render::Rect;

use super::geometry::{Bounds, Point, Wide, cross, finite, lerp, on_segment, project, sub, wide};
use super::path::visit_cubic;

/// Rule for accepting a rectangular item inside the selection shape.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionMatch {
    /// The selection must enclose the entire item.
    Contains,
    /// Any overlap or boundary contact qualifies.
    Intersects,
}

/// Rectangular selection with inclusive edges.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SelectionRect {
    bounds: Bounds,
    mode: SelectionMatch,
}

impl SelectionRect {
    /// Creates a selection from a finite rectangle with nonnegative extents.
    pub fn new(rect: Rect, mode: SelectionMatch) -> Option<Self> {
        Some(Self {
            bounds: Bounds::from_rect(rect)?,
            mode,
        })
    }

    /// Creates a selection from either drag direction between two finite points.
    pub fn from_corners(start: Point, end: Point, mode: SelectionMatch) -> Option<Self> {
        if !finite(start) || !finite(end) {
            return None;
        }
        Some(Self {
            bounds: Bounds::points([start, end].map(wide))?,
            mode,
        })
    }

    /// Tests an item's rectangle against this selection's match rule.
    pub fn matches_rect(&self, rect: Rect) -> bool {
        Bounds::from_rect(rect).is_some_and(|target| match self.mode {
            SelectionMatch::Contains => {
                self.bounds.contains(target.min) && self.bounds.contains(target.max)
            }
            SelectionMatch::Intersects => self.bounds.overlaps(target),
        })
    }

    /// Checks whether a polyline touches or enters the selection, including its closing edge.
    pub fn intersects_polyline(&self, points: &[Point], closed: bool) -> bool {
        polyline_intersects(points, closed, |edge| self.bounds.clip_line(edge).is_some())
    }

    /// Checks for intersection using the cubic's chords at the given tolerance.
    pub fn intersects_cubic(&self, cubic: [Point; 4], tolerance: f32) -> bool {
        cubic_intersects(cubic, tolerance, |edge| {
            self.bounds.clip_line(edge).is_some()
        })
    }
}

/// A closed polygon with even-odd fill and inclusive boundary points.
#[derive(Debug, Clone, PartialEq)]
pub struct SelectionLasso {
    points: Vec<Wide>,
    bounds: Bounds,
    mode: SelectionMatch,
}

impl SelectionLasso {
    /// Closes a lasso from at least three finite vertices after removing consecutive duplicates.
    pub fn new(points: impl IntoIterator<Item = Point>, mode: SelectionMatch) -> Option<Self> {
        let mut points: Vec<_> = points.into_iter().map(wide).collect();
        if !points.iter().flatten().all(|coord| coord.is_finite()) {
            return None;
        }
        points.dedup();
        if points.first() == points.last() {
            points.pop();
        }
        if points.len() < 3 {
            return None;
        }
        let bounds = Bounds::points(points.iter().copied())?;
        Some(Self {
            points,
            bounds,
            mode,
        })
    }

    /// Tests whether a point lies inside the lasso or on its boundary.
    pub fn contains_point(&self, point: Point) -> bool {
        finite(point) && self.contains(wide(point))
    }

    /// Tests the rectangle against the lasso's even-odd region and match rule.
    pub fn matches_rect(&self, rect: Rect) -> bool {
        let Some(bounds) = Bounds::from_rect(rect).filter(|&rect| self.bounds.overlaps(rect))
        else {
            return false;
        };
        let corners = [
            bounds.min,
            [bounds.max[0], bounds.min[1]],
            bounds.max,
            [bounds.min[0], bounds.max[1]],
        ];
        match self.mode {
            SelectionMatch::Contains => {
                if !corners.into_iter().all(|point| self.contains(point)) {
                    return false;
                }
                if (0..2).any(|axis| bounds.min[axis] == bounds.max[axis]) {
                    return self.contains_line([bounds.min, bounds.max]);
                }
                let center = lerp(bounds.min, bounds.max, 0.5);
                self.contains_with_boundary(center, false)
                    && !self.edges().any(|edge| {
                        bounds.clip_line(edge).is_some_and(|[start, end]| {
                            let interior = lerp(edge[0], edge[1], start.midpoint(end));
                            start < end
                                && (0..2).all(|axis| {
                                    bounds.min[axis] < interior[axis]
                                        && interior[axis] < bounds.max[axis]
                                })
                                && self.changes_fill(edge, [start, end])
                        })
                    })
            }
            SelectionMatch::Intersects => {
                corners.into_iter().any(|point| self.contains(point))
                    || self.edges().any(|edge| bounds.clip_line(edge).is_some())
            }
        }
    }

    /// Tests for contact with the polyline, including the closing edge when requested.
    pub fn intersects_polyline(&self, points: &[Point], closed: bool) -> bool {
        polyline_intersects(points, closed, |edge| self.intersects_line(edge))
    }

    /// Tests the cubic's flattened chords for contact with the lasso.
    pub fn intersects_cubic(&self, cubic: [Point; 4], tolerance: f32) -> bool {
        cubic_intersects(cubic, tolerance, |edge| self.intersects_line(edge))
    }

    fn edges(&self) -> impl Iterator<Item = [Wide; 2]> + '_ {
        self.points
            .iter()
            .copied()
            .zip(self.points.iter().copied().cycle().skip(1))
            .map(|(start, end)| [start, end])
    }

    fn contains(&self, point: Wide) -> bool {
        self.contains_with_boundary(point, true)
    }

    fn contains_with_boundary(&self, point: Wide, inclusive: bool) -> bool {
        if !self.bounds.contains(point) {
            return false;
        }
        let mut inside = false;
        for [start, end] in self.edges() {
            let side = cross(sub(end, start), sub(point, start));
            if inclusive && side == 0.0 && on_segment([start, end], point) {
                return true;
            }
            if (start[1] > point[1]) != (end[1] > point[1])
                && side != 0.0
                && (side > 0.0) == (end[1] > start[1])
            {
                inside = !inside;
            }
        }
        inside
    }

    fn changes_fill(&self, [start, end]: [Wide; 2], [enter, exit]: [f64; 2]) -> bool {
        let along = sub(end, start);
        let axis = usize::from(along[1].abs() > along[0].abs());
        let mut events = Vec::new();
        for [from, to] in self.edges() {
            if cross(along, sub(from, start)) != 0.0 || cross(along, sub(to, start)) != 0.0 {
                continue;
            }
            let [first, second] = [from, to].map(|point| (point[axis] - start[axis]) / along[axis]);
            let left = first.min(second).max(enter);
            let right = first.max(second).min(exit);
            if left < right {
                events.extend([left, right]);
            }
        }
        events.sort_unstable_by(f64::total_cmp);
        events
            .as_chunks::<2>()
            .0
            .iter()
            .any(|[left, right]| left < right)
    }

    fn intersects_line(&self, edge: [Wide; 2]) -> bool {
        self.bounds.clip_line(edge).is_some()
            && (edge.into_iter().any(|point| self.contains(point))
                || self
                    .edges()
                    .any(|boundary| intersection_range(edge, boundary).is_some()))
    }

    fn contains_line(&self, edge: [Wide; 2]) -> bool {
        if edge[0] == edge[1] {
            return self.contains(edge[0]);
        }
        let mut knots = vec![0.0, 1.0];
        knots.extend(
            self.edges()
                .filter_map(|boundary| intersection_range(edge, boundary))
                .flatten(),
        );
        knots.sort_unstable_by(f64::total_cmp);
        knots
            .windows(2)
            .all(|pair| self.contains(lerp(edge[0], edge[1], pair[0].midpoint(pair[1]))))
    }
}

fn polyline_intersects(
    points: &[Point],
    closed: bool,
    mut intersects: impl FnMut([Wide; 2]) -> bool,
) -> bool {
    if let [point] = points {
        return finite(*point) && intersects([wide(*point); 2]);
    }
    let closing = points
        .first()
        .zip(points.last())
        .filter(|_| closed)
        .map(|(start, end)| [*end, *start]);
    points
        .windows(2)
        .map(|pair| [pair[0], pair[1]])
        .chain(closing)
        .any(|edge| edge.into_iter().all(finite) && intersects(edge.map(wide)))
}

fn cubic_intersects(
    cubic: [Point; 4],
    tolerance: f32,
    mut intersects: impl FnMut([Wide; 2]) -> bool,
) -> bool {
    visit_cubic(cubic, tolerance, |edge| {
        if intersects(edge) {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    })
    .is_break()
}

fn intersection_range([start, end]: [Wide; 2], [from, to]: [Wide; 2]) -> Option<[f64; 2]> {
    let along = sub(end, start);
    let other = sub(to, from);
    let delta = sub(from, start);
    let determinant = cross(along, other);
    if determinant == 0.0 {
        if start == end {
            return Bounds {
                min: start,
                max: start,
            }
            .clip_line([from, to]);
        }
        let side = cross(delta, along);
        let overlap = Bounds::points([from, to])?.overlaps(Bounds::points([start, end])?);
        if side != 0.0 || !overlap {
            return None;
        }
        let first = project([start, end], from);
        let second = project([start, end], to);
        return Some([first.min(second), first.max(second)]);
    }
    let parameter = cross(delta, other) / determinant;
    let opposite = cross(delta, along) / determinant;
    ((0.0..=1.0).contains(&parameter) && (0.0..=1.0).contains(&opposite)).then_some([parameter; 2])
}
