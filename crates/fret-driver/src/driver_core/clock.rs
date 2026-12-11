use crate::driver_core::Instant;

use std::time::Duration;

use fret_core::FrameClockSample;

use super::DriverClockSample;

#[derive(Debug)]
pub struct SurfaceClock(Instant);

impl SurfaceClock {
    pub fn new(epoch: Instant) -> Self {
        Self(epoch)
    }

    pub fn elapsed(&self, real: Instant) -> Duration {
        real.saturating_duration_since(self.0)
    }

    pub fn instant_at(&self, elapsed: Duration) -> Option<Instant> {
        self.0.checked_add(elapsed)
    }

    pub fn nanoseconds(&self, real: Instant) -> u64 {
        u64::try_from(self.elapsed(real).as_nanos()).unwrap_or(u64::MAX)
    }

    pub fn frame(&self, sample: DriverClockSample, frame_epoch: u64) -> FrameClockSample {
        FrameClockSample {
            frame_epoch,
            dt_seconds: sample.sim_delta.as_secs_f32(),
            monotonic_ns: self.nanoseconds(sample.real),
        }
    }
}

pub fn sequential_frame_clock(previous: &mut Option<Instant>, real: Instant) -> DriverClockSample {
    let elapsed = previous
        .replace(real)
        .map_or(Duration::ZERO, |then| real.saturating_duration_since(then));
    // SurfaceClock carries the uncut monotonic sample separately to retained Real tracks.
    let sim_delta = elapsed.min(Duration::from_millis(100));
    DriverClockSample { real, sim_delta }
}

#[test]
fn sim_steps_remain_bounded_after_a_long_real_pause() {
    let start = Instant::now();
    let mut previous = Some(start);
    let clock = SurfaceClock::new(start);
    let real = start + Duration::from_secs(30);
    let frame = clock.frame(sequential_frame_clock(&mut previous, real), 12);
    assert_eq!(frame.monotonic_ns, 30_000_000_000);
    assert_eq!(frame.dt_seconds, 0.1);
    assert_eq!(frame.frame_epoch, 12);
}

#[test]
fn idle_driver_wakeup_advances_existing_real_tracks_to_the_deadline() {
    use fret_core::{ClockDomain, NodeKind, UiTree, WakeDemand, behaviors::Animation};

    let start = Instant::now();
    let mut previous = None;
    let clock = SurfaceClock::new(start);
    let mut tree = UiTree::new();
    let real = tree.spawn(NodeKind::Box, Default::default());
    let sim = tree.spawn(NodeKind::Box, Default::default());
    tree.set_motion_clock_domain(sim, ClockDomain::Sim);
    let frame = clock.frame(sequential_frame_clock(&mut previous, start), 1);
    tree.catch_up_frame_clock(frame);
    for node in [real, sim] {
        tree.set_animation(
            node,
            Some(Animation {
                delay: 0.5,
                ..Default::default()
            }),
        );
    }
    let _ = tree.tick_animations_domains_for_frame(1, 0.0, 0.0);
    assert_eq!(
        tree.surface_wake_demand(real, 0).demand,
        WakeDemand::OneShotDeadline {
            deadline_ns: 500_000_000
        }
    );
    let frame = clock.frame(
        sequential_frame_clock(&mut previous, start + Duration::from_millis(500)),
        2,
    );
    tree.catch_up_frame_clock(frame);
    assert_eq!(tree.motion_time(), Duration::from_millis(500));
    assert_eq!(tree.motion_time_in(ClockDomain::Sim).as_secs_f32(), 0.1);
    assert!(tree.tick_animations_domains_for_frame(2, 0.0, 0.0));
    assert_eq!(tree.motion_time(), Duration::from_millis(500));
}
