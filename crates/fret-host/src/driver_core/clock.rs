use std::time::{Duration, Instant};

use fret_core::FrameClockSample;

use super::DriverClockSample;

#[derive(Debug)]
pub(crate) struct SurfaceClock(Instant);

impl SurfaceClock {
    pub(crate) fn new(epoch: Instant) -> Self {
        Self(epoch)
    }

    pub(crate) fn elapsed(&self, real: Instant) -> Duration {
        real.saturating_duration_since(self.0)
    }

    pub(crate) fn instant_at(&self, elapsed: Duration) -> Option<Instant> {
        self.0.checked_add(elapsed)
    }

    pub(crate) fn nanoseconds(&self, real: Instant) -> u64 {
        u64::try_from(self.elapsed(real).as_nanos()).unwrap_or(u64::MAX)
    }

    pub(crate) fn frame(&self, sample: DriverClockSample, frame_epoch: u64) -> FrameClockSample {
        FrameClockSample {
            frame_epoch,
            dt_seconds: sample.sim_delta.as_secs_f32(),
            monotonic_ns: self.nanoseconds(sample.real),
        }
    }
}

pub(crate) fn sequential_frame_clock(
    previous: &mut Option<Instant>,
    real: Instant,
) -> DriverClockSample {
    let sim_delta = previous.replace(real).map_or(Duration::ZERO, |then| {
        real.saturating_duration_since(then)
            .min(Duration::from_millis(100))
    });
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
