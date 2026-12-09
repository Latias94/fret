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
        if !response.is_finite() || response <= 0.0 || !damping.is_finite() || damping < 0.0 {
            self.pos = self.target;
            self.vel = 0.0;
            return;
        }

        let frequency = std::f64::consts::TAU / f64::from(response).max(0.0001);
        let time = f64::from(seconds) * frequency;
        let damping = f64::from(damping);
        let displacement = f64::from(self.pos) - f64::from(self.target);
        let velocity = f64::from(self.vel) / frequency;
        let (displacement, velocity) = if (damping - 1.0).abs() < 1e-4 {
            let slope = velocity + displacement;
            let decay = (-time).exp();
            (
                (displacement + slope * time) * decay,
                (velocity - slope * time) * decay,
            )
        } else if damping < 1.0 {
            let frequency = (1.0 - damping * damping).sqrt();
            let (sin, cos) = (frequency * time).sin_cos();
            let decay = (-damping * time).exp();
            let slope = (velocity + damping * displacement) / frequency;
            (
                (displacement * cos + slope * sin) * decay,
                (velocity * cos - (displacement + damping * velocity) * sin / frequency) * decay,
            )
        } else {
            let fast = -(damping + (damping * damping - 1.0).sqrt());
            let slow = fast.recip();
            let slow_part = (velocity - fast * displacement) / (slow - fast);
            let fast_part = (displacement - slow_part) * (fast * time).exp();
            let slow_part = slow_part * (slow * time).exp();
            (slow_part + fast_part, slow * slow_part + fast * fast_part)
        };

        let pos = (f64::from(self.target) + displacement) as f32;
        let vel = (velocity * frequency) as f32;
        if pos.is_finite() && vel.is_finite() {
            self.pos = pos;
            self.vel = vel;
        } else {
            self.pos = self.target;
            self.vel = 0.0;
        }
    }

    pub(crate) fn settled(self) -> bool {
        (self.pos - self.target).abs() <= 0.0001 && self.vel.abs() <= 0.001
    }
}

#[cfg(test)]
mod tests {
    use crate::ValueSmoother;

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
