use std::num::NonZeroU64;

use crate::{
    OccupantId,
    behaviors::{MotionProperty, SpringState},
    value::update,
};

/// Paint policy for a changing layout box.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum FlipMode {
    /// Redraws box bounds and translates children without stretching them.
    #[default]
    Redraw,
    /// Affine-scales the entire subtree, including its contents and decoration.
    Scale,
}

/// Selects the host-supplied clock for motion playback.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ClockDomain {
    /// Advances from elapsed real time supplied by the host.
    #[default]
    Real,
    /// Advances from the host's simulation time, which may pause or step independently.
    Sim,
}

impl ClockDomain {
    pub(crate) const fn index(self) -> usize {
        match self {
            Self::Real => 0,
            Self::Sim => 1,
        }
    }
}

/// An exclusive caller-sampled channel owned by a particular retained occupant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MotionSampleLease {
    pub(crate) owner: OccupantId,
    pub(crate) property: MotionProperty,
    pub(crate) serial: NonZeroU64,
}

impl MotionSampleLease {
    /// Returns the generation-stamped occupant that owns the leased channel.
    pub fn occupant(self) -> OccupantId {
        self.owner
    }
}

/// A scalar spring for values sampled before display formatting, such as HUD counters.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ValueSmoother {
    spring: SpringState,
    response: f32,
}

impl ValueSmoother {
    /// Creates a critically damped smoother. `response` is the undamped period in seconds.
    /// Non-finite initial values use zero. Invalid periods snap on the next positive step.
    pub fn new(initial: f32, response: f32) -> Self {
        let initial = if initial.is_finite() { initial } else { 0.0 };
        Self {
            spring: SpringState::new(initial, initial),
            response,
        }
    }

    /// Returns the current smoothed value for display.
    pub fn value(&self) -> f32 {
        self.spring.pos
    }

    /// Returns the current rate of change in value units per second.
    pub fn velocity(&self) -> f32 {
        self.spring.vel
    }

    /// Reports whether another positive time step can move the value toward rest.
    pub fn is_active(&self) -> bool {
        self.spring.pos != self.spring.target || self.spring.vel != 0.0
    }

    /// Sets a finite target while preserving the current value and velocity.
    pub fn retarget(&mut self, target: f32) -> bool {
        target.is_finite() && update(&mut self.spring.target, target)
    }

    /// Advances by caller-supplied seconds and returns the current value.
    pub fn advance(&mut self, seconds: f32) -> f32 {
        if seconds.is_finite() && seconds > 0.0 && self.is_active() {
            self.spring.advance(seconds, self.response, 1.0);
            if self.spring.settled() {
                self.spring = SpringState::new(self.spring.target, self.spring.target);
            }
        }
        self.value()
    }
}
