use std::f64::consts::{FRAC_PI_2, TAU};
use std::ops::ControlFlow;

use super::super::geometry::{
    Bounds, Point, Wide, distance, distance_sq, finite, lerp, narrow, offset, on_segment, project,
    sub, unit, wide,
};

const MAX_BEZIER_DEPTH: u8 = 12;
const MAX_ARC_SEGMENTS: usize = 1024;

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Bezier(pub [Wide; 4]);

impl Bezier {
    pub fn cubic(points: [Point; 4]) -> Option<Self> {
        points
            .into_iter()
            .all(finite)
            .then(|| Self(points.map(wide)))
    }

    pub fn quad([start, control, end]: [Point; 3]) -> Self {
        let [start, control, end] = [start, control, end].map(wide);
        Self([
            start,
            lerp(start, control, 2.0 / 3.0),
            lerp(end, control, 2.0 / 3.0),
            end,
        ])
    }

    pub fn ends(self) -> [Wide; 2] {
        [self.0[0], self.0[3]]
    }

    pub fn bounds(self) -> Bounds {
        Bounds::points(self.0).expect("a cubic has four control points")
    }

    pub fn point(self, parameter: f64) -> Wide {
        self.split(parameter)[0].0[3]
    }

    pub fn tangent(self, parameter: f64) -> Wide {
        let [start, first, second, end] = self.0;
        let left = sub(first, start);
        let middle = sub(second, first);
        let right = sub(end, second);
        let before = lerp(left, middle, parameter);
        let after = lerp(middle, right, parameter);
        if let Some(direction) = unit(lerp(before, after, parameter)) {
            return direction;
        }
        let second_derivative = sub(after, before);
        unit(if parameter == 1.0 {
            second_derivative.map(|coord| -coord)
        } else {
            second_derivative
        })
        .or_else(|| unit(sub(sub(right, middle), sub(middle, left))))
        .unwrap_or([0.0; 2])
    }

    pub fn split(self, parameter: f64) -> [Self; 2] {
        let [start, first, second, end] = self.0;
        let left = lerp(start, first, parameter);
        let middle = lerp(first, second, parameter);
        let right = lerp(second, end, parameter);
        let inner_left = lerp(left, middle, parameter);
        let inner_right = lerp(middle, right, parameter);
        let split = lerp(inner_left, inner_right, parameter);
        [
            Self([start, left, inner_left, split]),
            Self([split, inner_right, right, end]),
        ]
    }

    pub fn chord_error_sq(self) -> f64 {
        let ends = self.ends();
        self.0[1..3]
            .iter()
            .map(|&control| {
                if on_segment(ends, control) {
                    0.0
                } else {
                    distance_sq(control, lerp(ends[0], ends[1], project(ends, control)))
                }
            })
            .fold(0.0, f64::max)
    }

    pub fn flatten(self, tolerance: f64, mut emit: impl FnMut(Self, [f64; 2])) {
        let _: ControlFlow<()> = self.try_flatten(tolerance, |leaf, range| {
            emit(leaf, range);
            ControlFlow::Continue(())
        });
    }

    pub fn try_flatten<Break>(
        self,
        tolerance: f64,
        mut emit: impl FnMut(Self, [f64; 2]) -> ControlFlow<Break>,
    ) -> ControlFlow<Break> {
        self.subdivide(tolerance, [0.0, 1.0], MAX_BEZIER_DEPTH, &mut emit)
    }

    fn subdivide<Break>(
        self,
        tolerance: f64,
        range: [f64; 2],
        depth: u8,
        emit: &mut impl FnMut(Self, [f64; 2]) -> ControlFlow<Break>,
    ) -> ControlFlow<Break> {
        let length = distance(self.0[0], self.0[3]);
        let polygon_length: f64 = self
            .0
            .windows(2)
            .map(|pair| distance(pair[0], pair[1]))
            .sum();
        if depth == 0
            || (polygon_length - length <= tolerance
                && self.chord_error_sq() <= tolerance * tolerance)
        {
            return emit(self, range);
        }
        let [left, right] = self.split(0.5);
        let middle = range[0].midpoint(range[1]);
        left.subdivide(tolerance, [range[0], middle], depth - 1, emit)?;
        right.subdivide(tolerance, [middle, range[1]], depth - 1, emit)
    }

    pub fn parameter_at_chord_fraction(self, fraction: f64) -> f64 {
        if !(0.0 < fraction && fraction < 1.0) {
            return fraction;
        }
        let ends = self.ends();
        let mut low: f64 = 0.0;
        let mut high: f64 = 1.0;
        for _ in 0..32 {
            let middle = low.midpoint(high);
            if project(ends, self.point(middle)) < fraction {
                low = middle;
            } else {
                high = middle;
            }
        }
        low.midpoint(high)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct CircleArc {
    pub center: Wide,
    pub radius: f64,
    pub start: f64,
    pub sweep: f64,
}

impl CircleArc {
    pub fn new(center: Point, radius: f32, start: f32, sweep: f32) -> Option<Self> {
        if !finite(center)
            || ![radius, start, sweep].into_iter().all(f32::is_finite)
            || radius <= 0.0
            || sweep == 0.0
        {
            return None;
        }
        let arc = Self {
            center: wide(center),
            radius: f64::from(radius),
            start: f64::from(start).rem_euclid(TAU),
            sweep: f64::from(sweep).clamp(-TAU, TAU),
        };
        let bounds = arc.bounds();
        (finite(narrow(bounds.min)) && finite(narrow(bounds.max))).then_some(arc)
    }

    pub fn point(self, fraction: f64) -> Wide {
        let angle = if fraction == 1.0 && self.sweep.abs() == TAU {
            self.start
        } else {
            self.start + self.sweep * fraction
        };
        let (sin, cos) = angle.sin_cos();
        offset(self.center, [cos, sin], self.radius)
    }

    pub fn bounds(self) -> Bounds {
        let start = self.point(0.0);
        let mut bounds = Bounds {
            min: start,
            max: start,
        };
        bounds.include(self.point(1.0));
        for (quarter, direction) in [[1.0, 0.0], [0.0, 1.0], [-1.0, 0.0], [0.0, -1.0]]
            .into_iter()
            .enumerate()
        {
            let angle = quarter as f64 * FRAC_PI_2;
            if ((angle - self.start) * self.sweep.signum()).rem_euclid(TAU) <= self.sweep.abs() {
                bounds.include(offset(self.center, direction, self.radius));
            }
        }
        bounds
    }

    pub fn flatten(self, tolerance: f64, mut emit: impl FnMut([Wide; 2], [f64; 2])) {
        let count = arc_steps(self.radius, self.sweep, tolerance);
        let mut previous = self.point(0.0);
        for index in 1..=count {
            let range = [
                (index - 1) as f64 / count as f64,
                index as f64 / count as f64,
            ];
            let end = self.point(range[1]);
            emit([previous, end], range);
            previous = end;
        }
    }
}

pub(in super::super) fn arc_steps(radius: f64, sweep: f64, tolerance: f64) -> usize {
    let half_sagitta = tolerance / (2.0 * radius);
    let step = (4.0 * half_sagitta.min(1.0).sqrt().asin()).min(FRAC_PI_2);
    (sweep.abs() / step)
        .ceil()
        .clamp(1.0, MAX_ARC_SEGMENTS as f64) as usize
}
