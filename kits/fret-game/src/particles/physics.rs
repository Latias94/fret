use fret_render::Rect;

use super::{Particle, ParticleArrival, add, finite, scale, sub};
use crate::{seconds, unit_direction, valid_rect};

/// Fields are applied in slice order, in surface-local logical pixels and seconds.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ForceField {
    /// Constant acceleration in logical pixels per second squared.
    Gravity([f32; 2]),
    /// Exponential velocity decay rate per second.
    LinearDrag(f32),
    Vortex {
        center: [f32; 2],
        /// Positive values accelerate clockwise in Y-down coordinates.
        tangential_accel: f32,
        /// Positive values accelerate toward the center.
        radial_pull: f32,
        max_radius: f32,
    },
    /// Curl of a seeded, smoothed 2D value field. Frequency is in cells per logical pixel.
    Turbulence {
        frequency: f32,
        amplitude: f32,
        seed: u32,
    },
    /// Spring acceleration toward a point, with exponential velocity damping.
    Attractor {
        target: [f32; 2],
        strength: f32,
        damping: f32,
        arrival_radius: f32,
        kill_on_arrive: bool,
    },
    /// Spring acceleration toward the nearest point on a rectangle.
    AttractToRect {
        rect: Rect,
        strength: f32,
        damping: f32,
        arrival_radius: f32,
        kill_on_arrive: bool,
    },
}

#[derive(Debug, Clone, Copy)]
struct Attraction {
    rect: Rect,
    strength: f32,
    damping: f32,
    radius: f32,
    kill: bool,
}

impl ForceField {
    fn attraction(self) -> Option<Attraction> {
        let (rect, strength, damping, radius, kill) = match self {
            Self::Attractor {
                target: [x, y],
                strength,
                damping,
                arrival_radius,
                kill_on_arrive,
            } => (
                Rect::new(x, y, 0.0, 0.0),
                strength,
                damping,
                arrival_radius,
                kill_on_arrive,
            ),
            Self::AttractToRect {
                rect,
                strength,
                damping,
                arrival_radius,
                kill_on_arrive,
            } => (rect, strength, damping, arrival_radius, kill_on_arrive),
            _ => return None,
        };
        valid_rect(rect).then_some(Attraction {
            rect,
            strength: finite(strength),
            damping,
            radius: seconds(radius),
            kill,
        })
    }

    fn apply(self, particle: &mut Particle, dt: f32) {
        let acceleration = match self {
            Self::Gravity(accel) => accel.map(finite),
            Self::LinearDrag(rate) => {
                particle.velocity = damp(particle.velocity, rate, dt);
                return;
            }
            Self::Vortex {
                center,
                tangential_accel,
                radial_pull,
                max_radius,
            } => {
                let delta = sub(particle.position, center);
                let Some([x, y]) = unit_direction(delta) else {
                    return;
                };
                if delta[0].hypot(delta[1]) > seconds(max_radius) {
                    return;
                }
                add(
                    scale([-y, x], finite(tangential_accel)),
                    scale([x, y], -finite(radial_pull)),
                )
            }
            Self::Turbulence {
                frequency,
                amplitude,
                seed,
            } => scale(
                curl(particle.position, seconds(frequency), seed),
                finite(amplitude),
            ),
            field => {
                let Some(attraction) = field.attraction() else {
                    return;
                };
                let Rect {
                    x,
                    y,
                    width,
                    height,
                } = attraction.rect;
                let [px, py] = particle.position;
                let target = [px.clamp(x, x + width), py.clamp(y, y + height)];
                let pull = scale(sub(target, particle.position), attraction.strength * dt);
                particle.velocity = damp(add(particle.velocity, pull), attraction.damping, dt);
                return;
            }
        };
        particle.velocity = add(particle.velocity, scale(acceleration, dt));
    }
}

impl Particle {
    pub(super) fn advance(
        &mut self,
        dt: f32,
        fields: &[ForceField],
        update: &mut impl FnMut(&mut Particle, f32),
    ) -> (bool, Option<ParticleArrival>) {
        let lifetime = f64::from(seconds(self.lifetime));
        let remaining = lifetime - self.age;
        if remaining <= 0.0 {
            return (false, None);
        }
        let elapsed = f64::from(dt).min(remaining);
        self.age = if elapsed == remaining {
            lifetime
        } else {
            self.age + elapsed
        };
        if self.static_flash {
            return (self.age < lifetime, None);
        }
        let dt = elapsed as f32;

        let start = self.position;
        for field in fields {
            field.apply(self, dt);
        }
        update(self, dt);
        self.position = add(self.position, scale(self.velocity, dt));
        self.rotation_rad = super::rotation_after(self.rotation_rad, self.angular_velocity_rad, dt);
        if !self
            .position
            .into_iter()
            .chain(self.velocity)
            .all(f32::is_finite)
        {
            return (false, None);
        }

        let path = ArrivalPath::new(start, self.position);
        let mut first_hit: Option<(f64, Rect, f64)> = None;
        let mut kill = false;
        for attraction in fields.iter().filter_map(|field| field.attraction()) {
            if self.arrived && !attraction.kill {
                continue;
            }
            let radius = f64::from(attraction.radius);
            if let Some(hit) = path.contact(attraction.rect, radius) {
                if first_hit.is_none_or(|(best, _, _)| hit < best) {
                    first_hit = Some((hit, attraction.rect, radius));
                }
                kill |= attraction.kill;
            }
        }
        let receipt = first_hit
            .filter(|_| !self.arrived)
            .map(|(hit, rect, radius)| {
                self.arrived = true;
                ParticleArrival {
                    position: path.contact_point(rect, radius, hit),
                    user_data: self.user_data,
                }
            });
        (
            !kill && self.age < f64::from(seconds(self.lifetime)),
            receipt,
        )
    }
}

fn damp(velocity: [f32; 2], rate: f32, dt: f32) -> [f32; 2] {
    scale(velocity, (-seconds(rate) * dt).exp())
}

fn curl(position: [f32; 2], frequency: f32, seed: u32) -> [f32; 2] {
    let [x, y] = position.map(|value| f64::from(value) * f64::from(frequency));
    let [ix, iy] = [x.floor(), y.floor()].map(|value| value as i32 as u32);
    let [u, v] = [(x - x.floor()) as f32, (y - y.floor()) as f32];
    let a = noise(ix, iy, seed);
    let b = noise(ix.wrapping_add(1), iy, seed);
    let c = noise(ix, iy.wrapping_add(1), seed);
    let d = noise(ix.wrapping_add(1), iy.wrapping_add(1), seed);
    let sx = super::CurveEase::SmoothStep.apply(u);
    let sy = super::CurveEase::SmoothStep.apply(v);
    // Analytic derivatives of the interpolated scalar field, rotated by 90 degrees.
    [
        ((c - a) * (1.0 - sx) + (d - b) * sx) * (6.0 * v * (1.0 - v)),
        -((b - a) * (1.0 - sy) + (d - c) * sy) * (6.0 * u * (1.0 - u)),
    ]
}

fn noise(x: u32, y: u32, seed: u32) -> f32 {
    let mut word = seed ^ x.wrapping_mul(0x9e37_79b9) ^ y.wrapping_mul(0x85eb_ca6b);
    word = (word ^ (word >> 16)).wrapping_mul(0x7feb_352d);
    word = (word ^ (word >> 15)).wrapping_mul(0x846c_a68b);
    ((word ^ (word >> 16)) >> 8) as f32 * (2.0 / 16_777_215.0) - 1.0
}

/// Sweep the frame's motion segment to catch particles that cross a target in one step.
struct ArrivalPath {
    start: [f64; 2],
    delta: [f64; 2],
}

impl ArrivalPath {
    fn new(start: [f32; 2], end: [f32; 2]) -> Self {
        let start = start.map(f64::from);
        let [x, y] = end.map(f64::from);
        Self {
            start,
            delta: [x - start[0], y - start[1]],
        }
    }

    fn point_f64(&self, t: f64) -> [f64; 2] {
        std::array::from_fn(|axis| self.start[axis] + self.delta[axis] * t)
    }

    fn contact_point(&self, rect: Rect, radius: f64, t: f64) -> [f32; 2] {
        let raw = self.point_f64(t);
        if is_inside_arrival_region(raw, rect, radius) {
            return [raw[0] as f32, raw[1] as f32];
        }
        let refined = self
            .line_entry_point(raw, rect, radius)
            .unwrap_or_else(|| project_onto_arrival_region(raw, rect, radius));
        clamp_f32_into_arrival_region(refined, rect, radius)
    }

    fn line_entry_point(&self, origin: [f64; 2], rect: Rect, radius: f64) -> Option<[f64; 2]> {
        let len = self.delta[0].hypot(self.delta[1]);
        if !len.is_finite() || len == 0.0 {
            return None;
        }
        let dir = [self.delta[0] / len, self.delta[1] / len];
        let [left, top, width, height] = [rect.x, rect.y, rect.width, rect.height].map(f64::from);
        let enter = if width == 0.0 && height == 0.0 {
            line_circle_entry(origin, dir, [left, top], radius)
        } else {
            let [right, bottom] = [left + width, top + height];
            let horizontal =
                line_box_entry(origin, dir, [left - radius, top], [right + radius, bottom]);
            if radius == 0.0 {
                horizontal
            } else {
                [
                    horizontal,
                    line_box_entry(origin, dir, [left, top - radius], [right, bottom + radius]),
                    line_circle_entry(origin, dir, [left, top], radius),
                    line_circle_entry(origin, dir, [right, top], radius),
                    line_circle_entry(origin, dir, [right, bottom], radius),
                    line_circle_entry(origin, dir, [left, bottom], radius),
                ]
                .into_iter()
                .flatten()
                .reduce(f64::min)
            }
        }?;
        Some([origin[0] + dir[0] * enter, origin[1] + dir[1] * enter])
    }

    fn contact(&self, rect: Rect, radius: f64) -> Option<f64> {
        let [left, top, width, height] = [rect.x, rect.y, rect.width, rect.height].map(f64::from);
        if width == 0.0 && height == 0.0 {
            return self.circle_contact([left, top], radius);
        }
        let [right, bottom] = [left + width, top + height];
        let horizontal = self.box_contact([left - radius, top], [right + radius, bottom]);
        if radius == 0.0 {
            return horizontal;
        }
        // The Euclidean arrival region is the union of two strips and four corner discs.
        [
            horizontal,
            self.box_contact([left, top - radius], [right, bottom + radius]),
            self.circle_contact([left, top], radius),
            self.circle_contact([right, top], radius),
            self.circle_contact([right, bottom], radius),
            self.circle_contact([left, bottom], radius),
        ]
        .into_iter()
        .flatten()
        .reduce(f64::min)
    }

    fn box_contact(&self, min: [f64; 2], max: [f64; 2]) -> Option<f64> {
        let (mut enter, mut leave) = (0.0_f64, 1.0_f64);
        for axis in 0..2 {
            let start = self.start[axis];
            let delta = self.delta[axis];
            if delta == 0.0 {
                if start < min[axis] || start > max[axis] {
                    return None;
                }
            } else {
                let a = (min[axis] - start) / delta;
                let b = (max[axis] - start) / delta;
                enter = enter.max(a.min(b));
                leave = leave.min(a.max(b));
            }
        }
        (enter <= leave).then_some(enter)
    }

    fn circle_contact(&self, center: [f64; 2], radius: f64) -> Option<f64> {
        let [x, y] = [self.start[0] - center[0], self.start[1] - center[1]];
        let offset = x * x + y * y - radius * radius;
        if offset <= 0.0 {
            return Some(0.0);
        }
        let [dx, dy] = self.delta;
        let dot = x * dx + y * dy;
        let cross = x * dy - y * dx;
        let discriminant = (dx * dx + dy * dy) * radius * radius - cross * cross;
        if dot >= 0.0 || discriminant < 0.0 {
            return None;
        }
        let enter = offset / (-dot + discriminant.sqrt());
        (enter <= 1.0).then_some(enter)
    }
}

fn line_box_entry(origin: [f64; 2], dir: [f64; 2], min: [f64; 2], max: [f64; 2]) -> Option<f64> {
    let (mut enter, mut leave) = (f64::NEG_INFINITY, f64::INFINITY);
    for axis in 0..2 {
        if dir[axis] == 0.0 {
            if origin[axis] < min[axis] || origin[axis] > max[axis] {
                return None;
            }
        } else {
            let a = (min[axis] - origin[axis]) / dir[axis];
            let b = (max[axis] - origin[axis]) / dir[axis];
            enter = enter.max(a.min(b));
            leave = leave.min(a.max(b));
        }
    }
    (enter <= leave && enter.is_finite()).then_some(enter)
}

fn line_circle_entry(
    origin: [f64; 2],
    dir: [f64; 2],
    center: [f64; 2],
    radius: f64,
) -> Option<f64> {
    let [ox, oy] = [origin[0] - center[0], origin[1] - center[1]];
    let proj = ox * dir[0] + oy * dir[1];
    let cross = ox * dir[1] - oy * dir[0];
    let discriminant = radius * radius - cross * cross;
    if discriminant < 0.0 {
        return None;
    }
    let enter = -proj - discriminant.sqrt();
    enter.is_finite().then_some(enter)
}

fn nearest_point_in_rect(point: [f64; 2], rect: Rect) -> [f64; 2] {
    let [left, top, width, height] = [rect.x, rect.y, rect.width, rect.height].map(f64::from);
    [
        point[0].clamp(left, left + width),
        point[1].clamp(top, top + height),
    ]
}

fn is_inside_arrival_region(point: [f64; 2], rect: Rect, radius: f64) -> bool {
    if !point[0].is_finite() || !point[1].is_finite() {
        return false;
    }
    let nearest = nearest_point_in_rect(point, rect);
    (point[0] - nearest[0]).hypot(point[1] - nearest[1]) <= radius
}

fn project_onto_arrival_region(point: [f64; 2], rect: Rect, radius: f64) -> [f64; 2] {
    let nearest = nearest_point_in_rect(point, rect);
    if !point[0].is_finite() || !point[1].is_finite() {
        return nearest;
    }
    let dx = point[0] - nearest[0];
    let dy = point[1] - nearest[1];
    let dist = dx.hypot(dy);
    if dist <= radius || dist == 0.0 {
        point
    } else {
        let scale = radius / dist;
        [nearest[0] + dx * scale, nearest[1] + dy * scale]
    }
}

fn clamp_f32_into_arrival_region(point: [f64; 2], rect: Rect, radius: f64) -> [f32; 2] {
    let inside = project_onto_arrival_region(point, rect, radius);
    let nearest = nearest_point_in_rect(inside, rect);
    let mut out = [inside[0] as f32, inside[1] as f32];
    for _ in 0..2 {
        if is_inside_arrival_region(out.map(f64::from), rect, radius) {
            break;
        }
        for axis in 0..2 {
            let target = nearest[axis] as f32;
            if f64::from(out[axis]) > nearest[axis] {
                out[axis] = out[axis].next_down().max(target);
            } else if f64::from(out[axis]) < nearest[axis] {
                out[axis] = out[axis].next_up().min(target);
            }
        }
    }
    out
}
