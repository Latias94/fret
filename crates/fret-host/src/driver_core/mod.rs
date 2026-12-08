//! Session state and scheduling over normalized input, publication and monotonic time.

mod clock;
mod effects;
mod input;
mod motion;
mod pointer;
mod publication;
mod scroll;

pub(crate) use clock::{SurfaceClock, sequential_frame_clock};
pub(crate) use effects::redraw_after_input;
pub use effects::{PlatformEffect, PlatformEffects};
pub(crate) use input::{DriverInput, InputTarget, dispatch_input};
pub(crate) use motion::MouseMotion;
#[cfg(test)]
pub(crate) use motion::MouseMotionBatch;
pub(crate) use pointer::{NativePress, PhysicalPress, PlatformDevice, PointerSequences};
#[cfg(test)]
pub(crate) use publication::edit_transaction;
pub(crate) use publication::{EditInterrupt, EditLeases, admit_publication};
#[cfg(target_os = "windows")]
pub(crate) use scroll::FractionalWheelTail;
#[cfg(test)]
pub(crate) use scroll::TrackpadStream;
#[cfg(any(target_os = "windows", test))]
pub(crate) use scroll::WheelOverlay;
pub(crate) use scroll::{MOMENTUM_HANDOFF_WINDOW, NativeScroll, ScrollMotion, TrackpadHandoff};

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use crate::{HostWindowId, SurfaceId};

/// Presentation cadence for a logical surface.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum PresentGear {
    /// Present on invalidation and park between events and due deadlines.
    #[default]
    ReactiveDemand,
    /// Request the next presentation while a visible slot or simulation is active.
    ContinuousSim,
}

/// One sample of both clock domains. Real time is sampled on demand by the shell.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DriverClockSample {
    pub real: Instant,
    /// Time to advance the UI simulation for this frame. Real deadlines use `real`.
    pub sim_delta: Duration,
}

/// A presentation receipt containing only timing and numeric host counters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlackboxFrame {
    pub since_start: Duration,
    pub window: HostWindowId,
    pub surface: SurfaceId,
    pub input_events: u32,
    pub pointer_samples: u32,
}

#[derive(Debug, Default)]
struct Blackbox {
    start: Option<Instant>,
    events: u32,
    pointer_samples: u32,
    frames: VecDeque<BlackboxFrame>,
}

impl Blackbox {
    const FRAME_CAPACITY: usize = 300;
    const AGE: Duration = Duration::from_secs(5);

    fn prune(&mut self, real: Instant) {
        let cutoff = self.start.map_or(Duration::ZERO, |start| {
            real.saturating_duration_since(start)
                .saturating_sub(Self::AGE)
        });
        while self
            .frames
            .front()
            .is_some_and(|frame| frame.since_start < cutoff)
        {
            self.frames.pop_front();
        }
    }

    fn presented(&mut self, real: Instant, window: HostWindowId, surface: SurfaceId) {
        self.prune(real);
        if self.frames.len() == Self::FRAME_CAPACITY {
            self.frames.pop_front();
        }
        let start = *self.start.get_or_insert(real);
        self.frames.push_back(BlackboxFrame {
            since_start: real.saturating_duration_since(start),
            window,
            surface,
            input_events: std::mem::take(&mut self.events),
            pointer_samples: std::mem::take(&mut self.pointer_samples),
        });
    }
}

/// Input coalescing, presentation cadence and opt-in diagnostic receipts for a session.
#[derive(Debug, Default)]
pub struct HostSessionDriver {
    pub(crate) mouse_motion: motion::MouseMotionBatch,
    gear: PresentGear,
    surface_gears: HashMap<SurfaceId, PresentGear>,
    blackbox: Option<Box<Blackbox>>,
}

impl HostSessionDriver {
    pub fn set_present_gear(&mut self, gear: PresentGear) {
        self.gear = gear;
    }

    pub fn set_surface_gear(&mut self, surface: SurfaceId, gear: PresentGear) {
        self.surface_gears.insert(surface, gear);
    }

    pub fn present_gear(&self, surface: SurfaceId) -> PresentGear {
        self.surface_gears
            .get(&surface)
            .copied()
            .unwrap_or(self.gear)
    }

    pub fn continues(&self, surface: SurfaceId, active_slot: bool, active_sim: bool) -> bool {
        self.present_gear(surface) == PresentGear::ContinuousSim && (active_slot || active_sim)
    }

    pub fn enable_blackbox(&mut self) {
        self.blackbox.get_or_insert_with(Box::default);
    }

    /// Exports the presentation history still within its time and frame budget.
    /// The recorder accepts counters only, so text, actions, and file data cannot enter it.
    pub fn blackbox(&mut self, real: Instant) -> impl Iterator<Item = &BlackboxFrame> {
        if let Some(tape) = &mut self.blackbox {
            tape.prune(real);
        }
        self.blackbox.iter().flat_map(|tape| tape.frames.iter())
    }

    pub(crate) fn note_input(&mut self) {
        if let Some(tape) = &mut self.blackbox {
            tape.events = tape.events.saturating_add(1);
        }
    }

    pub(crate) fn note_pointer_samples(&mut self, samples: u32) {
        if let Some(tape) = &mut self.blackbox {
            tape.pointer_samples = tape.pointer_samples.saturating_add(samples);
        }
    }

    pub(crate) fn note_presented(
        &mut self,
        real: Instant,
        window: HostWindowId,
        surface: SurfaceId,
    ) {
        if let Some(tape) = &mut self.blackbox {
            tape.presented(real, window, surface);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn continuous_gear_only_advances_active_surfaces() {
        let mut driver = HostSessionDriver::default();
        let live = SurfaceId(2);
        let idle = SurfaceId(3);
        assert!(!driver.continues(live, true, true));
        driver.set_present_gear(PresentGear::ContinuousSim);
        assert!(driver.continues(live, true, false));
        assert!(driver.continues(live, false, true));
        assert!(!driver.continues(idle, false, false));
        driver.set_surface_gear(idle, PresentGear::ReactiveDemand);
        assert!(!driver.continues(idle, true, true));
    }

    #[test]
    fn blackbox_retains_the_last_five_seconds_and_at_most_300_frames() {
        let mut driver = HostSessionDriver::default();
        let now = Instant::now();
        driver.enable_blackbox();
        for frame in 0..330 {
            driver.note_input();
            driver.note_pointer_samples(133);
            driver.note_presented(
                now + Duration::from_millis(frame * 10),
                HostWindowId::PRIMARY,
                SurfaceId::ROOT,
            );
        }
        let frames: Vec<_> = driver.blackbox(now + Duration::from_millis(3290)).collect();
        assert_eq!(frames.len(), 300);
        assert_eq!(frames[0].since_start, Duration::from_millis(300));
        assert_eq!(frames[299].input_events, 1);
        assert_eq!(frames[299].pointer_samples, 133);
        assert_eq!(
            driver.blackbox(now + Duration::from_millis(8000)).count(),
            30
        );
        assert_eq!(
            driver.blackbox(now + Duration::from_millis(8291)).count(),
            0
        );
    }
}
