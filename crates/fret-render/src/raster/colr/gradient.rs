use skrifa::color::{Brush, Color, ColorStop, Extend};
use smallvec::SmallVec;
use zeno::{Point, Transform, Vector};

use super::blend::Pixel;

pub(super) enum Paint {
    Solid(Pixel),
    Gradient(Gradient),
}

pub(super) struct Gradient {
    stops: SmallVec<[(f32, Pixel); 8]>,
    extend: Extend,
    geometry: Geometry,
}

enum Geometry {
    Linear {
        start: Point,
        direction: Vector,
    },
    Radial {
        start: Point,
        direction: Vector,
        r0: f32,
        dr: f32,
    },
    Sweep {
        center: Point,
        start: f32,
        end: f32,
    },
}

impl Paint {
    pub(super) fn new(brush: Brush<'_>, palette: &[Color]) -> Self {
        let color = |index, alpha: f32| {
            // Reserve the neutral foreground for the atlas's shared palette.
            let [r, g, b, a] = palette
                .get(usize::from(index))
                .map_or([128, 128, 128, 255], |color| {
                    [color.red, color.green, color.blue, color.alpha]
                })
                .map(|byte| f32::from(byte) / 255.0);
            let a = a * alpha.clamp(0.0, 1.0);
            [r * a, g * a, b * a, a]
        };
        let gradient = |geometry, stops: &[ColorStop], extend| {
            if let [stop] = stops {
                Self::Solid(color(stop.palette_index, stop.alpha))
            } else {
                Self::Gradient(Gradient {
                    geometry,
                    extend,
                    stops: stops
                        .iter()
                        .map(|stop| (stop.offset, color(stop.palette_index, stop.alpha)))
                        .collect(),
                })
            }
        };
        match brush {
            Brush::Solid {
                palette_index,
                alpha,
            } => Self::Solid(color(palette_index, alpha)),
            Brush::LinearGradient {
                p0,
                p1,
                color_stops,
                extend,
            } => {
                let start = Point::new(p0.x, p0.y);
                let direction = Point::new(p1.x, p1.y) - start;
                gradient(Geometry::Linear { start, direction }, color_stops, extend)
            }
            Brush::RadialGradient {
                c0,
                r0,
                c1,
                r1,
                color_stops,
                extend,
            } => {
                let start = Point::new(c0.x, c0.y);
                let direction = Point::new(c1.x, c1.y) - start;
                gradient(
                    Geometry::Radial {
                        start,
                        direction,
                        r0,
                        dr: r1 - r0,
                    },
                    color_stops,
                    extend,
                )
            }
            Brush::SweepGradient {
                c0,
                start_angle,
                end_angle,
                color_stops,
                extend,
            } => gradient(
                Geometry::Sweep {
                    center: Point::new(c0.x, c0.y),
                    start: start_angle,
                    end: end_angle,
                },
                color_stops,
                extend,
            ),
        }
    }

    pub(super) fn sampler(&self, transform: Transform) -> Option<impl Fn(Point) -> Pixel + '_> {
        let inverse = match self {
            Self::Solid(_) => Transform::IDENTITY,
            Self::Gradient(_) => {
                let linear = Transform {
                    x: 0.0,
                    y: 0.0,
                    ..transform
                }
                .invert()?;
                let translation = linear.transform_vector(Vector::new(-transform.x, -transform.y));
                linear.then_translate(translation.x, translation.y)
            }
        };
        Some(move |point| match self {
            Self::Solid(color) => *color,
            Self::Gradient(gradient) => gradient.sample(inverse.transform_point(point)),
        })
    }
}

impl Gradient {
    fn sample(&self, point: Point) -> Pixel {
        let t = match self.geometry {
            Geometry::Linear { start, direction } => {
                dot(point - start, direction) / dot(direction, direction)
            }
            Geometry::Radial {
                start,
                direction,
                r0,
                dr,
            } => radial(point - start, direction, r0, dr),
            Geometry::Sweep { center, start, end } => {
                let delta = point - center;
                let angle = (-delta.y).atan2(delta.x).to_degrees().rem_euclid(360.0);
                if start == end {
                    if angle < start { 0.0 } else { 1.0 }
                } else {
                    (angle - start) / (end - start)
                }
            }
        };
        self.color(t)
    }

    fn color(&self, t: f32) -> Pixel {
        if !t.is_finite() {
            return [0.0; 4];
        }
        let t = match self.extend {
            Extend::Repeat => t.rem_euclid(1.0),
            Extend::Reflect => 1.0 - (1.0 - t.rem_euclid(2.0)).abs(),
            _ => {
                if let Some(&(offset, color)) = self.stops.first()
                    && t <= offset
                {
                    return color;
                }
                if let Some(&(offset, color)) = self.stops.last()
                    && t >= offset
                {
                    return color;
                }
                t
            }
        };
        let upper = self.stops.partition_point(|&(offset, _)| offset <= t);
        match (
            upper.checked_sub(1).and_then(|i| self.stops.get(i)),
            self.stops.get(upper),
        ) {
            (Some(&(a, from)), Some(&(b, to))) => {
                let fraction = (t - a) / (b - a);
                std::array::from_fn(|i| from[i] + (to[i] - from[i]) * fraction)
            }
            (Some(&(_, color)), None) | (None, Some(&(_, color))) => color,
            (None, None) => [0.0; 4],
        }
    }
}

fn dot(a: Vector, b: Vector) -> f32 {
    a.x * b.x + a.y * b.y
}

fn radial(point: Vector, direction: Vector, r0: f32, dr: f32) -> f32 {
    let a = dot(direction, direction) - dr * dr;
    let b = dot(point, direction) + r0 * dr;
    let c = dot(point, point) - r0 * r0;
    let valid = |t: f32| t.is_finite() && r0 + t * dr > 0.0;
    if a == 0.0 {
        let t = c / (2.0 * b);
        return if valid(t) { t } else { f32::NAN };
    }
    let discriminant = b * b - a * c;
    if discriminant < 0.0 {
        return f32::NAN;
    }
    let root = discriminant.sqrt();
    let (one, two) = ((b + root) / a, (b - root) / a);
    [one.max(two), one.min(two)]
        .into_iter()
        .find(|&t| valid(t))
        .unwrap_or(f32::NAN)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pad_uses_the_outside_color_at_coincident_endpoint_stops() {
        let red = [1.0, 0.0, 0.0, 1.0];
        let blue = [0.0, 0.0, 1.0, 1.0];
        let green = [0.0, 1.0, 0.0, 1.0];
        let white = [1.0; 4];
        let gradient = Gradient {
            stops: [(0.0, red), (0.0, blue), (1.0, green), (1.0, white)]
                .into_iter()
                .collect(),
            extend: Extend::Pad,
            geometry: Geometry::Linear {
                start: Point::ZERO,
                direction: Vector::new(1.0, 0.0),
            },
        };
        assert_eq!(gradient.color(-0.5), red);
        assert_eq!(gradient.color(0.0), red);
        assert_eq!(gradient.color(0.5), [0.0, 0.5, 0.5, 1.0]);
        assert_eq!(gradient.color(1.0), white);
        assert_eq!(gradient.color(1.5), white);
    }
}
