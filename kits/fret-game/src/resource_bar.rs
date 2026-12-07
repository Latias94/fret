//! Normalized resource layers advanced by the caller's frame delta.

use crate::{seconds, unit};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TrailDecay {
    /// Removes this fraction of the full bar per second.
    Linear { units_per_second: f32 },
    /// Halves the gap between the ghost and current fill after this many seconds.
    Exponential { half_life_secs: f32 },
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Trail {
    Settled,
    Holding(f64),
    Decaying,
}

#[derive(Debug, Clone)]
pub struct ResourceBar {
    current: f32,
    ghost_trail: f64,
    preview_delta: f32,
    shield: f32,
    hold_secs: f64,
    decay: TrailDecay,
    trail: Trail,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ResourceBarProjection {
    pub current: f32,
    pub ghost_trail: f32,
    /// The clamped endpoint if the previewed change is applied.
    pub preview: f32,
    /// An independent overlay fraction, including when the resource is already full.
    pub shield: f32,
}

impl ResourceBarProjection {
    /// Ordered endpoints of the preview fill. Compare `preview` with `current` for its sign.
    pub fn preview_span(self) -> [f32; 2] {
        [
            self.current.min(self.preview),
            self.current.max(self.preview),
        ]
    }
}

impl ResourceBar {
    /// `hold_secs` applies on each damage update. An invalid decay setting snaps after the hold.
    pub fn new(current: f32, hold_secs: f32, decay: TrailDecay) -> Self {
        let current = unit(current);
        Self {
            current,
            ghost_trail: f64::from(current),
            preview_delta: 0.0,
            shield: 0.0,
            hold_secs: f64::from(seconds(hold_secs)),
            decay,
            trail: Trail::Settled,
        }
    }

    pub fn set_current(&mut self, ratio: f32) {
        let next = unit(ratio);
        if next < self.current {
            self.trail = Trail::Holding(self.hold_secs);
        } else if next > self.current {
            self.ghost_trail = f64::from(next);
            self.trail = Trail::Settled;
        }
        self.current = next;
    }

    pub fn set_preview_delta(&mut self, delta: f32) {
        self.preview_delta = if delta.is_nan() {
            0.0
        } else {
            delta.clamp(-1.0, 1.0)
        };
    }

    pub fn set_shield(&mut self, ratio: f32) {
        self.shield = unit(ratio);
    }

    pub fn tick(&mut self, dt: f32) {
        let mut dt = f64::from(seconds(dt));
        match self.trail {
            Trail::Settled => return,
            Trail::Holding(remaining) if dt < remaining => {
                self.trail = Trail::Holding(remaining - dt);
                return;
            }
            Trail::Holding(remaining) => dt -= remaining,
            Trail::Decaying => {}
        }
        self.trail = Trail::Decaying;
        let current = f64::from(self.current);
        let gap = self.ghost_trail - current;
        let remaining = match self.decay {
            TrailDecay::Linear { units_per_second } if seconds(units_per_second) > 0.0 => {
                gap - f64::from(units_per_second) * dt
            }
            TrailDecay::Exponential { half_life_secs } if seconds(half_life_secs) > 0.0 => {
                gap * (-dt / f64::from(half_life_secs)).exp2()
            }
            _ => 0.0,
        };
        if remaining <= f64::from(f32::EPSILON) {
            self.ghost_trail = current;
            self.trail = Trail::Settled;
        } else {
            self.ghost_trail = (current + remaining).min(self.ghost_trail);
        }
    }

    pub fn project(&self) -> ResourceBarProjection {
        ResourceBarProjection {
            current: self.current,
            ghost_trail: self.ghost_trail as f32,
            preview: unit(self.current + self.preview_delta),
            shield: self.shield,
        }
    }
}
