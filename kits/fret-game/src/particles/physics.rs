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
        let mut first_hit = None;
        let mut kill = false;
        for attraction in fields.iter().filter_map(|field| field.attraction()) {
            if self.arrived && !attraction.kill {
                continue;
            }
            if let Some(hit) = path.contact(attraction.rect, f64::from(attraction.radius)) {
                first_hit = Some(first_hit.map_or(hit, |first: f64| first.min(hit)));
                kill |= attraction.kill;
            }
        }
        let receipt = first_hit.filter(|_| !self.arrived).map(|hit| {
            self.arrived = true;
            ParticleArrival {
                position: path.point(hit),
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

    fn point(&self, t: f64) -> [f32; 2] {
        std::array::from_fn(|axis| (self.start[axis] + self.delta[axis] * t) as f32)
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
