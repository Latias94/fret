//! Charge recharge, global cooldown, and hotbar selection on caller-supplied time.

use std::num::NonZeroU16;

use crate::{seconds, unit};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CooldownFill {
    Radial,
    Linear,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CooldownProjection {
    pub fill: CooldownFill,
    /// Progress toward the next charge, with `1.0` when all charges are available.
    pub recharge_progress: f32,
    /// Progress through the global cooldown, with `1.0` when it is idle.
    pub gcd_progress: f32,
    pub charges: u16,
    pub max_charges: NonZeroU16,
    pub ready: bool,
    /// Strength from `1.0` at the transition to ready down to `0.0` at the end of the pulse.
    pub ready_pulse: f32,
    pub selected: bool,
}

/// A fully charged slot at creation. Spent charges recharge one at a time.
#[derive(Debug)]
pub struct CooldownSlot {
    fill: CooldownFill,
    max_charges: NonZeroU16,
    charges: u16,
    recharge_seconds: f64,
    recharge_remaining: f64,
    pulse_seconds: f64,
    pulse_remaining: f64,
}

impl CooldownSlot {
    pub fn new(
        fill: CooldownFill,
        max_charges: NonZeroU16,
        recharge_seconds: f32,
        ready_pulse_seconds: f32,
    ) -> Self {
        Self {
            fill,
            max_charges,
            charges: max_charges.get(),
            recharge_seconds: f64::from(seconds(recharge_seconds)),
            recharge_remaining: 0.0,
            pulse_seconds: f64::from(seconds(ready_pulse_seconds)),
            pulse_remaining: 0.0,
        }
    }

    /// Spends an available charge. A zero recharge duration restores the charge immediately.
    pub fn try_use(&mut self) -> bool {
        if self.charges == 0 {
            return false;
        }
        if self.recharge_seconds > 0.0 {
            if self.charges == self.max_charges.get() {
                self.recharge_remaining = self.recharge_seconds;
            }
            self.charges -= 1;
            if self.charges == 0 {
                self.pulse_remaining = 0.0;
            }
        }
        true
    }

    pub fn tick(&mut self, dt: f32) {
        self.advance_with_gcd(f64::from(seconds(dt)), 0.0);
    }

    pub fn project(&self) -> CooldownProjection {
        self.project_with_gcd(0.0, 0.0, false)
    }

    fn advance_with_gcd(&mut self, dt: f64, gcd_remaining: f64) {
        let until_charge = if self.charges == 0 {
            self.recharge_remaining
        } else {
            0.0
        };
        let until_ready = until_charge.max(gcd_remaining);
        self.recharge(dt);
        self.pulse_remaining = if until_ready == 0.0 {
            (self.pulse_remaining - dt).max(0.0)
        } else if dt >= until_ready {
            (self.pulse_seconds - (dt - until_ready)).max(0.0)
        } else {
            0.0
        };
    }

    fn recharge(&mut self, dt: f64) {
        let max = self.max_charges.get();
        if self.charges == max {
            return;
        }
        if dt < self.recharge_remaining {
            self.recharge_remaining -= dt;
            return;
        }
        let elapsed = dt - self.recharge_remaining;
        let restored = (1.0 + (elapsed / self.recharge_seconds).floor()) as u16;
        self.charges = self.charges.saturating_add(restored).min(max);
        self.recharge_remaining = if self.charges == max {
            0.0
        } else {
            self.recharge_seconds - elapsed % self.recharge_seconds
        };
    }

    fn project_with_gcd(
        &self,
        gcd_remaining: f64,
        gcd_seconds: f64,
        selected: bool,
    ) -> CooldownProjection {
        let ready = self.charges > 0 && gcd_remaining == 0.0;
        CooldownProjection {
            fill: self.fill,
            recharge_progress: progress(self.recharge_remaining, self.recharge_seconds),
            gcd_progress: progress(gcd_remaining, gcd_seconds),
            charges: self.charges,
            max_charges: self.max_charges,
            ready,
            ready_pulse: if ready && self.pulse_seconds > 0.0 {
                unit((self.pulse_remaining / self.pulse_seconds) as f32)
            } else {
                0.0
            },
            selected,
        }
    }
}

/// Slots with a shared global cooldown that begins when any slot successfully spends a charge.
#[derive(Debug)]
pub struct Hotbar {
    slots: Vec<CooldownSlot>,
    selected: Option<usize>,
    gcd_seconds: f64,
    gcd_remaining: f64,
}

impl Hotbar {
    pub fn new(slots: Vec<CooldownSlot>, gcd_seconds: f32) -> Self {
        Self {
            slots,
            selected: None,
            gcd_seconds: f64::from(seconds(gcd_seconds)),
            gcd_remaining: 0.0,
        }
    }

    pub fn selected(&self) -> Option<usize> {
        self.selected
    }

    /// Sets or clears the selection. Returns `false` for an out-of-bounds slot.
    pub fn select(&mut self, index: Option<usize>) -> bool {
        if index.is_some_and(|index| index >= self.slots.len()) {
            return false;
        }
        self.selected = index;
        true
    }

    pub fn try_use(&mut self, index: usize) -> bool {
        if self.gcd_remaining > 0.0 || !self.slots.get_mut(index).is_some_and(CooldownSlot::try_use)
        {
            return false;
        }
        self.gcd_remaining = self.gcd_seconds;
        true
    }

    pub fn tick(&mut self, dt: f32) {
        let dt = f64::from(seconds(dt));
        for slot in &mut self.slots {
            slot.advance_with_gcd(dt, self.gcd_remaining);
        }
        self.gcd_remaining = (self.gcd_remaining - dt).max(0.0);
    }

    pub fn project(&self, index: usize) -> Option<CooldownProjection> {
        self.slots.get(index).map(|slot| {
            slot.project_with_gcd(
                self.gcd_remaining,
                self.gcd_seconds,
                self.selected == Some(index),
            )
        })
    }
}

fn progress(remaining: f64, duration: f64) -> f32 {
    if remaining == 0.0 {
        1.0
    } else {
        unit((1.0 - remaining / duration) as f32)
    }
}
