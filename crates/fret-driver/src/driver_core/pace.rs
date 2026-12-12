//! Phase-locked presentation polling using caller-supplied monotonic timestamps.

use std::time::Duration;

/// The shell's next pacing action, in its monotonic clock domain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaceAction {
    /// Park until the given deadline or an earlier platform event.
    WaitUntil(Duration),
    /// Render a paced frame or a frame released by the compositor callback.
    Frame,
    /// Render from the timer while a Wayland (or equivalent) frame callback is missing.
    TimerFrame,
}

#[derive(Debug, Clone, Copy)]
enum State {
    Grid(Duration),
    Callback(Duration),
    Timer(Duration),
}

/// Maintains a VSync grid without drifting on late wakes or missing callbacks.
/// All timestamps are durations since the same caller-owned monotonic epoch.
#[derive(Debug, Clone, Copy)]
pub struct PollPace {
    refresh_period: Duration,
    phase: Duration,
    last_vsync: Option<Duration>,
    last_frame: Option<Duration>,
    consumed_edge: Option<u128>,
    state: State,
}

impl Default for PollPace {
    fn default() -> Self {
        Self::new(Self::DEFAULT_REFRESH_PERIOD)
    }
}

impl PollPace {
    pub const DEFAULT_REFRESH_PERIOD: Duration = Duration::from_nanos(16_666_667);
    pub const JUDDER_GUARD: Duration = Duration::from_micros(500);

    /// Starts with an immediately due frame and the supplied refresh period.
    /// Zero refresh duration uses the 60 Hz default.
    pub fn new(refresh_period: Duration) -> Self {
        Self {
            refresh_period: if refresh_period.is_zero() {
                Self::DEFAULT_REFRESH_PERIOD
            } else {
                refresh_period
            },
            phase: Duration::ZERO,
            last_vsync: None,
            last_frame: None,
            consumed_edge: None,
            state: State::Grid(Duration::ZERO),
        }
    }

    pub fn refresh_period(&self) -> Duration {
        self.refresh_period
    }

    /// Adopts a new output refresh period. An unknown (zero) period does not disturb the grid.
    pub fn set_refresh_period(&mut self, period: Duration, now: Duration) {
        if period.is_zero() || period == self.refresh_period {
            return;
        }
        self.refresh_period = period;
        self.anchor(self.last_vsync.unwrap_or(now));
        let next = self.next_wake_deadline(now);
        self.state = match self.state {
            State::Grid(deadline) if deadline > now => State::Grid(next),
            State::Timer(_) => State::Timer(next),
            state => state,
        };
    }

    /// Arms a two-refresh timeout. Repeated requests cannot postpone the timeout or
    /// stop an active timer fallback. An actual callback restores normal pacing.
    pub fn await_frame_callback(&mut self, now: Duration) {
        if matches!(self.state, State::Grid(_)) {
            self.state = State::Callback(now);
        }
    }

    /// Releases the pending frame and tracks compositor phase. Ignore stale timestamps
    /// and do not re-anchor for jitter within the guard band.
    pub fn frame_callback(&mut self, timestamp: Duration) {
        if self.last_vsync.is_some_and(|last| timestamp <= last) {
            return;
        }
        let period = self.refresh_period.as_nanos();
        let offset = timestamp.abs_diff(self.phase).as_nanos() % period;
        if offset.min(period - offset) > self.guard().as_nanos() {
            self.anchor(timestamp);
        } else if self.last_vsync.is_none() && timestamp >= self.phase {
            let phase = if offset <= self.guard().as_nanos() {
                timestamp - nanos(offset)
            } else {
                timestamp.saturating_add(nanos(period - offset))
            };
            self.anchor(phase);
        }
        self.last_vsync = Some(timestamp);
        let consumed = self
            .edge(timestamp)
            .zip(self.consumed_edge)
            .is_some_and(|(edge, last)| edge <= last);
        let wake = match self.last_frame {
            Some(last) if consumed || timestamp <= last.saturating_add(self.guard()) => {
                if matches!(self.state, State::Callback(_)) {
                    return;
                }
                self.deadline_after_frame(last)
            }
            _ => timestamp,
        };
        self.state = State::Grid(wake);
    }

    /// The first grid wake strictly after `now`, 500 µs ahead of the VSync edge.
    /// At unusually short refresh periods the guard is at most half a refresh.
    pub fn next_wake_deadline(&self, now: Duration) -> Duration {
        let guard = self.guard();
        if now < self.phase {
            let first = self.phase.saturating_sub(guard);
            return if now < first {
                first
            } else {
                self.phase.saturating_add(self.refresh_period - guard)
            };
        }
        let period = self.refresh_period.as_nanos();
        let offset = ((now - self.phase).as_nanos() + guard.as_nanos()) % period;
        let until = period - offset;
        now.saturating_add(nanos(until))
    }

    /// Returns one due frame at most, skipping missed grid edges instead of replaying them.
    pub fn poll(&mut self, now: Duration) -> PaceAction {
        let (deadline, timer) = match self.state {
            State::Grid(deadline) => (deadline, false),
            State::Callback(start) => (
                start.saturating_add(self.refresh_period.saturating_mul(2)),
                true,
            ),
            State::Timer(deadline) => (deadline, true),
        };
        if now < deadline || self.last_frame.is_some_and(|last| last >= now) {
            return PaceAction::WaitUntil(deadline);
        }
        self.last_frame = Some(now);
        self.consumed_edge = self.edge(now);
        let next = self.deadline_after_frame(now);
        if timer {
            self.state = State::Timer(next);
            PaceAction::TimerFrame
        } else {
            self.state = State::Grid(next);
            PaceAction::Frame
        }
    }

    fn guard(&self) -> Duration {
        Self::JUDDER_GUARD.min(self.refresh_period / 2)
    }

    fn edge(&self, timestamp: Duration) -> Option<u128> {
        (timestamp.as_nanos() + self.guard().as_nanos())
            .checked_sub(self.phase.as_nanos())
            .map(|elapsed| elapsed / self.refresh_period.as_nanos())
    }

    fn anchor(&mut self, phase: Duration) {
        self.phase = phase;
        self.consumed_edge = self.last_frame.and_then(|timestamp| self.edge(timestamp));
    }

    fn deadline_after_frame(&self, timestamp: Duration) -> Duration {
        self.next_wake_deadline(timestamp.saturating_add(self.guard()))
    }
}

fn nanos(value: u128) -> Duration {
    Duration::new(
        (value / 1_000_000_000) as u64,
        (value % 1_000_000_000) as u32,
    )
}

#[cfg(test)]
mod tests {
    use super::{PaceAction::*, *};

    fn us(micros: u64) -> Duration {
        Duration::from_micros(micros)
    }

    #[test]
    fn guard_and_grid_survive_late_wakes_without_drift() {
        let mut pace = PollPace::new(us(10_000));
        assert_eq!(pace.poll(us(0)), Frame);
        assert_eq!(pace.poll(us(9_499)), WaitUntil(us(9_500)));
        assert_eq!(pace.poll(us(9_500)), Frame);
        assert_eq!(pace.poll(us(9_500)), WaitUntil(us(19_500)));
        assert_eq!(pace.poll(us(37_200)), Frame);
        assert_eq!(pace.poll(us(37_201)), WaitUntil(us(39_500)));
        for frame in 4..1000 {
            let wake = frame * 10_000 - 500;
            assert_eq!(pace.poll(us(wake - 1)), WaitUntil(us(wake)));
            assert_eq!(pace.poll(us(wake + 117)), Frame);
        }
    }

    #[test]
    fn missing_callback_escapes_once_then_ticks_and_recovers() {
        let mut pace = PollPace::new(us(10_000));
        pace.frame_callback(us(1_000));
        assert_eq!(pace.poll(us(1_000)), Frame);
        pace.await_frame_callback(us(1_100));
        pace.await_frame_callback(us(15_000));
        assert_eq!(pace.poll(us(21_099)), WaitUntil(us(21_100)));
        assert_eq!(pace.poll(us(21_100)), TimerFrame);
        pace.await_frame_callback(us(21_200));
        assert_eq!(pace.poll(us(30_499)), WaitUntil(us(30_500)));
        assert_eq!(pace.poll(us(30_500)), TimerFrame);
        pace.frame_callback(us(31_000));
        assert_eq!(pace.poll(us(31_000)), WaitUntil(us(40_500)));
        pace.await_frame_callback(us(31_100));
        pace.frame_callback(us(41_210));
        assert_eq!(pace.poll(us(41_210)), Frame);
        assert_eq!(pace.poll(us(41_211)), WaitUntil(us(50_500)));
    }

    #[test]
    fn late_wake_and_delayed_callback_cannot_schedule_a_second_frame_within_the_guard() {
        let mut pace = PollPace::new(us(10_000));
        assert_eq!(pace.poll(us(19_499)), Frame);
        assert_eq!(pace.poll(us(19_500)), WaitUntil(us(29_500)));
        assert_eq!(pace.poll(us(29_500)), Frame);

        pace.await_frame_callback(us(30_000));
        assert_eq!(pace.poll(us(50_000)), TimerFrame);
        pace.frame_callback(us(39_000));
        assert_eq!(pace.poll(us(50_100)), WaitUntil(us(58_500)));
        assert_eq!(pace.poll(us(58_500)), Frame);
    }

    #[test]
    fn jitter_stale_events_and_refresh_switches_have_explicit_phase_rules() {
        let mut pace = PollPace::new(us(10_000));
        pace.frame_callback(us(1_000));
        pace.frame_callback(us(11_500));
        assert_eq!(pace.next_wake_deadline(us(11_500)), us(20_500));
        pace.frame_callback(us(10_000));
        assert_eq!(pace.poll(us(11_499)), WaitUntil(us(11_500)));
        assert_eq!(pace.poll(us(11_500)), Frame);
        pace.frame_callback(us(21_501));
        assert_eq!(pace.poll(us(21_501)), Frame);
        assert_eq!(pace.next_wake_deadline(us(21_501)), us(31_001));
        pace.set_refresh_period(us(8_000), us(22_000));
        pace.set_refresh_period(Duration::ZERO, us(22_000));
        assert_eq!(pace.refresh_period(), us(8_000));
        assert_eq!(pace.poll(us(22_000)), WaitUntil(us(29_001)));
    }

    #[test]
    fn handles_zero_period_tiny_period_and_clock_saturation() {
        assert_eq!(
            PollPace::new(Duration::ZERO).refresh_period(),
            PollPace::DEFAULT_REFRESH_PERIOD
        );
        let mut pace = PollPace::new(us(2));
        assert_eq!(pace.next_wake_deadline(Duration::ZERO), us(1));
        pace.frame_callback(us(8));
        assert_eq!(pace.next_wake_deadline(us(2)), us(7));
        assert_eq!(pace.next_wake_deadline(us(7)), us(9));
        assert_eq!(pace.poll(Duration::MAX), Frame);
        assert_eq!(pace.poll(Duration::MAX), WaitUntil(Duration::MAX));
    }

    #[test]
    fn early_and_late_callbacks_for_the_same_edge_do_not_release_two_frames() {
        let mut pace = PollPace::new(us(10_000));
        pace.frame_callback(us(9_600));
        assert_eq!(pace.poll(us(9_600)), Frame);
        pace.await_frame_callback(us(9_700));
        pace.frame_callback(us(10_400));
        assert_eq!(pace.poll(us(10_400)), WaitUntil(us(29_700)));
        pace.frame_callback(us(20_400));
        assert_eq!(pace.poll(us(20_400)), Frame);
    }

    #[test]
    fn callback_timeout_tracks_the_current_refresh_period_from_the_original_start() {
        let mut pace = PollPace::new(us(10_000));
        assert_eq!(pace.poll(us(0)), Frame);
        pace.await_frame_callback(us(1_000));
        pace.set_refresh_period(us(20_000), us(8_000));
        assert_eq!(pace.poll(us(21_000)), WaitUntil(us(41_000)));
        pace.set_refresh_period(us(8_000), us(21_500));
        assert_eq!(pace.poll(us(21_500)), TimerFrame);
    }
}
