use super::{
    Curve, Sample, TransitionSpec, mix,
    spring::{Epsilon, Oscillator},
};

#[derive(Debug, Clone, Copy)]
pub(super) struct MotionSample {
    pub position: Sample,
    pub velocity: Sample,
}

#[derive(Debug, Clone, Copy)]
enum AnalyticCurve {
    Timed {
        easing: Curve,
        reversing_start: Sample,
        shortening: f32,
        carried: bool,
    },
    Spring(Oscillator),
}

/// One segment on a caller-driven playhead. Both FLIP and property transitions
/// retain an exact starting pose and tangent, so sampling never integrates error.
#[derive(Debug, Clone, Copy)]
pub(super) struct CurveTrack {
    start: MotionSample,
    target: Sample,
    sample: MotionSample,
    elapsed: f64,
    end: f64,
    curve: AnalyticCurve,
}

impl CurveTrack {
    pub(super) fn new(
        spec: TransitionSpec,
        from: Sample,
        target: Sample,
        previous: Option<Self>,
        eps: Epsilon,
    ) -> Option<Self> {
        let from = from.map(super::finite);
        let target = target.map(super::finite);
        let incoming = previous.map(|track| track.sample.velocity.map(super::finite));
        let (curve, end, velocity) = match spec.curve {
            Curve::Spring { response, damping } => {
                let oscillator = Oscillator::new(response, damping)?;
                let velocity = incoming.unwrap_or_default();
                let end = (0..4)
                    .map(|axis| oscillator.end_time(from[axis], target[axis], velocity[axis], eps))
                    .fold(0.0, f64::max);
                if !end.is_finite() && damping > 0.0 {
                    return None;
                }
                (AnalyticCurve::Spring(oscillator), end, velocity)
            }
            mut easing => {
                let (end, reversing_start, shortening) =
                    proportional_tween(spec.duration, from, target, previous);
                if !end.is_finite() || end <= 0.0 {
                    return None;
                }
                let discrete = matches!(easing, Curve::Steps(..));
                let singular = !(0.0..=8.0).contains(&easing.slope_at(0.0).abs());
                let velocity = if discrete {
                    [0.0; 4]
                } else if let Some(velocity) = incoming {
                    if singular {
                        // A vertical tangent cannot be subtracted from the incoming
                        // velocity. Bridge with a finite Hermite segment whose extent
                        // is bounded by the displacement to the new target.
                        easing = Curve::Linear;
                        std::array::from_fn(|i| {
                            let limit =
                                3.0 * (f64::from(target[i]) - f64::from(from[i])).abs() / end;
                            f64::from(velocity[i]).clamp(-limit, limit) as f32
                        })
                    } else {
                        velocity
                    }
                } else {
                    let slope = f64::from(easing.slope_at(0.0)) / end;
                    std::array::from_fn(|i| {
                        ((f64::from(target[i]) - f64::from(from[i])) * slope) as f32
                    })
                };
                (
                    AnalyticCurve::Timed {
                        easing,
                        reversing_start,
                        shortening,
                        carried: incoming.is_some() && !discrete,
                    },
                    end,
                    velocity,
                )
            }
        };
        if end <= 0.0 || from == target && velocity == [0.0; 4] {
            return None;
        }
        let start = MotionSample {
            position: from,
            velocity: velocity.map(super::finite),
        };
        let sample = match curve {
            AnalyticCurve::Timed {
                easing: Curve::Steps(count, true),
                ..
            } => MotionSample {
                position: mix(from, target, Curve::Steps(count, true).sample(0.0)),
                ..start
            },
            _ => start,
        };
        Some(Self {
            start,
            target,
            sample,
            elapsed: 0.0,
            end,
            curve,
        })
    }

    pub(super) fn target(self) -> Sample {
        self.target
    }

    pub(super) fn start(self) -> MotionSample {
        self.start
    }

    pub(super) fn sample(self) -> MotionSample {
        self.sample
    }

    pub(super) fn scalar_tail_below(self, ceiling: f64) -> bool {
        let [start, target, velocity, current] = [
            self.start.position[0],
            self.target[0],
            self.start.velocity[0],
            self.sample.position[0],
        ]
        .map(f64::from);
        if target.max(current) >= ceiling {
            return false;
        }
        match self.curve {
            AnalyticCurve::Spring(spring) => {
                let eps = Epsilon::position_only(ceiling - target);
                self.elapsed > spring.end_time(start as f32, target as f32, velocity as f32, eps)
            }
            AnalyticCurve::Timed {
                easing, carried, ..
            } if easing.monotone() => {
                let t = self.elapsed / self.end;
                let base = start + (target - start) * f64::from(easing.sample(t as f32));
                let carry = if carried {
                    velocity * self.end - (target - start) * f64::from(easing.slope_at(0.0))
                } else {
                    0.0
                };
                let peak = t.max(1.0 / 3.0);
                base.max(target) + carry.max(0.0) * peak * (1.0 - peak).powi(2) < ceiling
            }
            AnalyticCurve::Timed { .. } => false,
        }
    }

    pub(super) fn advance(&mut self, dt: f32) -> bool {
        self.elapsed += f64::from(dt);
        if self.elapsed >= self.end {
            self.sample = MotionSample {
                position: self.target,
                velocity: [0.0; 4],
            };
            return false;
        }
        if dt == 0.0 {
            return true;
        }
        let from = self.start.position;
        let velocity = self.start.velocity;
        self.sample = match self.curve {
            AnalyticCurve::Spring(spring) => {
                let axes = std::array::from_fn::<_, 4, _>(|i| {
                    spring.position(from[i], self.target[i], velocity[i], self.elapsed)
                });
                MotionSample {
                    position: axes.map(|axis| axis.0),
                    velocity: axes.map(|axis| axis.1),
                }
            }
            AnalyticCurve::Timed {
                easing, carried, ..
            } => {
                let t = (self.elapsed / self.end) as f32;
                let base = mix(from, self.target, easing.sample(t));
                if matches!(easing, Curve::Steps(..)) {
                    self.sample = MotionSample {
                        position: base,
                        velocity: [0.0; 4],
                    };
                    return true;
                }
                let t = f64::from(t);
                let blend = t * (1.0 - t).powi(2);
                let derivative = (1.0 - t) * (1.0 - 3.0 * t);
                let initial_slope = f64::from(easing.slope_at(0.0));
                let slope = f64::from(easing.slope_at(t as f32));
                let axes = std::array::from_fn::<_, 4, _>(|i| {
                    let span = f64::from(self.target[i]) - f64::from(from[i]);
                    // Add the Hermite tangent correction to the authored easing.
                    let carry = if carried {
                        f64::from(velocity[i]) * self.end - span * initial_slope
                    } else {
                        0.0
                    };
                    let position = (f64::from(base[i]) + blend * carry) as f32;
                    let velocity = ((span * slope + derivative * carry) / self.end) as f32;
                    (
                        if position.is_finite() {
                            position
                        } else {
                            self.target[i]
                        },
                        super::finite(velocity),
                    )
                });
                MotionSample {
                    position: axes.map(|axis| axis.0),
                    velocity: axes.map(|axis| axis.1),
                }
            }
        };
        true
    }
}

fn proportional_tween(
    duration: f32,
    from: Sample,
    target: Sample,
    previous: Option<CurveTrack>,
) -> (f64, Sample, f32) {
    if let Some(previous) = previous
        && let AnalyticCurve::Timed {
            easing,
            reversing_start,
            shortening,
            ..
        } = previous.curve
        && target == reversing_start
    {
        let progress = easing.sample((previous.elapsed / previous.end) as f32);
        let factor = (progress * shortening + (1.0 - shortening)).abs().min(1.0);
        return (
            f64::from(duration) * f64::from(factor),
            previous.target,
            factor,
        );
    }
    (f64::from(duration), from, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_vertical_initial_tangent_has_a_bounded_retarget() {
        let spec = TransitionSpec {
            duration: 1.0,
            curve: Curve::Linear,
        };
        let mut first = CurveTrack::new(spec, [0.0; 4], [10.0; 4], None, Epsilon::PIXELS).unwrap();
        assert!(first.advance(0.5));
        let mut next = CurveTrack::new(
            TransitionSpec {
                curve: Curve::CubicBezier(0.0, 1.0, 0.5, 1.0),
                ..spec
            },
            first.sample().position,
            [15.0; 4],
            Some(first),
            Epsilon::PIXELS,
        )
        .unwrap();
        assert_eq!(next.sample().position, [5.0; 4]);
        assert_eq!(next.sample().velocity, first.sample().velocity);
        for _ in 0..9 {
            assert!(next.advance(0.1));
            assert!((5.0..=15.0).contains(&next.sample().position[0]));
        }
    }

    #[test]
    fn steps_hold_discrete_samples_after_retarget_and_jump_at_zero() {
        let spec = TransitionSpec {
            duration: 1.0,
            curve: Curve::Linear,
        };
        let mut first = CurveTrack::new(spec, [0.0; 4], [10.0; 4], None, Epsilon::PIXELS).unwrap();
        assert!(first.advance(0.5));
        let mut hold = CurveTrack::new(
            TransitionSpec {
                curve: Curve::Steps(1, false),
                ..spec
            },
            first.sample().position,
            [15.0; 4],
            Some(first),
            Epsilon::PIXELS,
        )
        .unwrap();
        assert!(hold.advance(0.1));
        assert_eq!(hold.sample().position, [5.0; 4]);
        assert_eq!(hold.sample().velocity, [0.0; 4]);
        let mut jump = CurveTrack::new(
            TransitionSpec {
                curve: Curve::Steps(2, true),
                ..spec
            },
            [0.0; 4],
            [10.0; 4],
            None,
            Epsilon::PIXELS,
        )
        .unwrap();
        assert!(jump.advance(0.0));
        assert_eq!(jump.sample().position, [5.0; 4]);
        assert!(jump.advance(0.5));
        assert_eq!(jump.sample().position, [10.0; 4]);
    }

    #[test]
    fn springs_are_partition_independent_and_land_on_the_exact_endpoint() {
        for damping in [0.35, 0.99999, 1.0, 1.00001, 2.0] {
            let curve = Curve::Spring {
                response: 0.5,
                damping,
            };
            let spec = TransitionSpec {
                duration: 0.25,
                curve,
            };
            let mut single =
                CurveTrack::new(spec, [20.0; 4], [2.0; 4], None, Epsilon::PIXELS).unwrap();
            let mut split = single;
            assert!(single.advance(0.125));
            for _ in 0..8 {
                assert!(split.advance(0.015625));
            }
            assert_eq!(single.sample().position, split.sample().position);
            assert_eq!(single.sample().velocity, split.sample().velocity);
            assert!(!single.advance(10.0));
            assert_eq!(single.sample().position, [2.0; 4]);
            assert_eq!(single.sample().velocity, [0.0; 4]);
        }
    }

    #[test]
    fn reversing_tweens_shorten_repeated_reversals_and_keep_the_tangent() {
        let spec = TransitionSpec {
            duration: 1.0,
            curve: Curve::Linear,
        };
        let mut outbound =
            CurveTrack::new(spec, [0.0; 4], [100.0; 4], None, Epsilon::PIXELS).unwrap();
        assert!(outbound.advance(0.25));
        let at = outbound.sample();
        let mut reverse =
            CurveTrack::new(spec, at.position, [0.0; 4], Some(outbound), Epsilon::PIXELS).unwrap();
        assert_eq!(reverse.end, 0.25);
        assert_eq!(reverse.sample().velocity, at.velocity);
        assert!(reverse.advance(0.125));
        let again = CurveTrack::new(
            spec,
            reverse.sample().position,
            [100.0; 4],
            Some(reverse),
            Epsilon::PIXELS,
        )
        .unwrap();
        assert_eq!(again.end, 0.875);
        assert!(!reverse.advance(0.125));
        assert_eq!(reverse.sample().position, [0.0; 4]);
    }
}
