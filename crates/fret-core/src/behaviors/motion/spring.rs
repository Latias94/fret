/// One damped harmonic oscillator. Velocity is expressed in units per second.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpringState {
    /// Current sampled position.
    pub pos: f32,
    /// Current signed velocity in position units per second.
    pub vel: f32,
    /// Equilibrium position used on the next time step.
    pub target: f32,
}

impl SpringState {
    /// Creates an oscillator with zero initial velocity and the supplied equilibrium.
    pub const fn new(pos: f32, target: f32) -> Self {
        Self {
            pos,
            vel: 0.0,
            target,
        }
    }

    /// Evolves the oscillator by `seconds`. `response` is the undamped period in seconds.
    pub fn advance(&mut self, seconds: f32, response: f32, damping: f32) {
        if !seconds.is_finite() || seconds <= 0.0 {
            return;
        }
        let Some(spring) = Oscillator::new(response, damping) else {
            *self = Self::new(self.target, self.target);
            return;
        };
        (self.pos, self.vel) = spring.position(self.pos, self.target, self.vel, f64::from(seconds));
    }

    pub(crate) fn settled(self) -> bool {
        (self.pos - self.target).abs() <= Epsilon::VALUE.position as f32
            && self.vel.abs() <= Epsilon::VALUE.velocity as f32
    }

    pub(crate) fn critical_offset(
        frequency: f64,
        offset: f64,
        velocity: f64,
        time: f64,
    ) -> (f64, f64) {
        Oscillator {
            frequency,
            damping: 1.0,
        }
        .offset(offset, velocity, time)
    }
}

/// Position and velocity envelopes in the units of the property being animated.
#[derive(Debug, Clone, Copy)]
pub(super) struct Epsilon {
    position: f64,
    velocity: f64,
}

impl Epsilon {
    pub(super) fn position_only(position: f64) -> Self {
        Self {
            position,
            velocity: f64::INFINITY,
        }
    }

    pub(super) const PIXELS: Self = Self {
        position: 1.0 / 256.0,
        velocity: 0.04,
    };
    pub(super) const COLOR: Self = Self {
        position: 1.0 / 4096.0,
        velocity: 0.0025,
    };
    pub(super) const TRANSFORM: Self = Self {
        position: 0.00001,
        velocity: 0.0001,
    };
    pub(super) const VALUE: Self = Self {
        position: 0.0001,
        velocity: 0.001,
    };
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Oscillator {
    frequency: f64,
    damping: f64,
}

impl Oscillator {
    pub(super) fn new(response: f32, damping: f32) -> Option<Self> {
        (response.is_finite() && response > 0.0 && damping.is_finite() && damping >= 0.0).then(
            || Self {
                frequency: std::f64::consts::TAU / f64::from(response).max(0.0001),
                damping: f64::from(damping),
            },
        )
    }

    pub(super) fn position(
        self,
        from: f32,
        target: f32,
        velocity: f32,
        elapsed: f64,
    ) -> (f32, f32) {
        let (offset, velocity) = self.offset(
            f64::from(from) - f64::from(target),
            f64::from(velocity),
            elapsed,
        );
        let position = (f64::from(target) + offset) as f32;
        let velocity = velocity as f32;
        if position.is_finite() && velocity.is_finite() {
            (position, velocity)
        } else {
            (target, 0.0)
        }
    }

    fn offset(self, offset: f64, velocity: f64, elapsed: f64) -> (f64, f64) {
        if elapsed == 0.0 {
            return (offset, velocity);
        }
        let time = elapsed * self.frequency;
        let v = velocity / self.frequency;
        let z = self.damping;
        let (offset, v) = if z < 1.0 {
            let rate = (1.0 - z * z).sqrt();
            let (sin, cos) = (rate * time).sin_cos();
            let decay = (-z * time).exp();
            (
                (offset * cos + (v + z * offset) * sin / rate) * decay,
                (v * cos - (offset + z * v) * sin / rate) * decay,
            )
        } else if z == 1.0 {
            let slope = v + offset;
            let decay = (-time).exp();
            ((offset + slope * time) * decay, (v - slope * time) * decay)
        } else {
            let (slow, fast, a, b) = self.roots(offset, v);
            let a = a * (slow * time).exp();
            let b = b * (fast * time).exp();
            (a + b, slow * a + fast * b)
        };
        (offset, v * self.frequency)
    }

    fn roots(self, x: f64, v: f64) -> (f64, f64, f64, f64) {
        let z = self.damping;
        let fast = -(z + (z * z - 1.0).sqrt());
        let slow = fast.recip();
        let a = (v - fast * x) / (slow - fast);
        (slow, fast, a, x - a)
    }

    // Find the first time both monotone envelopes stay within tolerance. A crossing
    // of the target by an underdamped spring is insufficient to retire it.
    pub(super) fn end_time(self, from: f32, to: f32, velocity: f32, eps: Epsilon) -> f64 {
        if ![from, to, velocity].into_iter().all(f32::is_finite) {
            return f64::INFINITY;
        }
        let x = f64::from(from) - f64::from(to);
        let v = f64::from(velocity) / self.frequency;
        let speed = eps.velocity / self.frequency;
        let z = self.damping;
        let end = if z < 1.0 {
            let rate = (1.0 - z * z).sqrt();
            let position = x.hypot((v + z * x) / rate);
            let velocity = v.hypot((x + z * v) / rate);
            let ratio = (position / eps.position).max(velocity / speed);
            if ratio <= 1.0 { 0.0 } else { ratio.ln() / z }
        } else if z == 1.0 {
            let slope = (v + x).abs();
            settle_time(|t| {
                let decay = (-t).exp();
                let tail = t.max(1.0);
                let linear = slope * tail * (-tail).exp();
                x.abs() * decay + linear <= eps.position && v.abs() * decay + linear <= speed
            })
        } else {
            let (slow, fast, a, b) = self.roots(x, v);
            settle_time(|t| {
                let a = a.abs() * (slow * t).exp();
                let b = b.abs() * (fast * t).exp();
                a + b <= eps.position && -slow * a - fast * b <= speed
            })
        };
        end / self.frequency
    }
}

fn settle_time(within: impl Fn(f64) -> bool) -> f64 {
    if within(0.0) {
        return 0.0;
    }
    let (mut lower, mut upper) = (0.0_f64, 1.0_f64);
    // Even the slow root for f32::MAX damping fits in this range. If no
    // envelope can be proved, callers must not use this as a settled time.
    for _ in 0..144 {
        if within(upper) {
            for _ in 0..24 {
                let middle = lower.midpoint(upper);
                if within(middle) {
                    upper = middle;
                } else {
                    lower = middle;
                }
            }
            return upper;
        }
        lower = upper;
        upper *= 2.0;
    }
    f64::INFINITY
}

#[cfg(test)]
mod tests {
    use crate::ValueSmoother;

    #[test]
    fn an_unprovable_envelope_has_a_bounded_search() {
        let probes = std::cell::Cell::new(0);
        let time = super::settle_time(|_| {
            probes.set(probes.get() + 1);
            false
        });
        assert_eq!(time, f64::INFINITY);
        assert_eq!(probes.get(), 145);
    }

    #[test]
    fn smoother_retargets_without_discarding_momentum() {
        let mut smoother = ValueSmoother::new(0.0, 1.0);
        assert!(smoother.retarget(100.0));
        let value = smoother.advance(0.125);
        let velocity = smoother.velocity();
        assert!(value > 0.0 && velocity > 0.0);

        assert!(smoother.retarget(-25.0));
        assert!(!smoother.retarget(f32::NAN));
        assert_eq!(smoother.advance(0.0), value);
        assert_eq!(smoother.velocity(), velocity);
        assert!(smoother.advance(0.001) > value);
        assert_eq!(smoother.advance(4.0), -25.0);
        assert_eq!(smoother.velocity(), 0.0);
        assert!(!smoother.is_active());
    }

    #[test]
    fn smoother_retargets_without_allocating() {
        let mut smoother = ValueSmoother::new(20.0, 0.2);
        let allocations = allocation_counter::measure(|| {
            for _ in 0..256 {
                for target in [50.0, -15.0] {
                    assert!(smoother.retarget(target));
                    std::hint::black_box(smoother.advance(1.0 / 240.0));
                }
            }
        });
        assert_eq!(allocations.bytes_total, 0);
    }
}
