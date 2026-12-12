//! Presentation failure policy, independent of GPU and event-loop APIs.

use std::time::Duration;

/// Normalized result of a surface acquisition attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SurfaceAcquireOutcome {
    Ok,
    Suboptimal,
    Timeout,
    Occluded,
    Outdated,
    SurfaceLost,
    DeviceLost,
    OutOfMemory,
}

/// Next action for the shell. The shell owns the timer and native resources.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackoffAction {
    Present,
    /// Present the acquired texture before reconfiguring the surface.
    PresentAndReconfigureImmediate,
    /// Present now and schedule reconfiguration without delaying further presents.
    PresentThenRetryReconfigureAfter(Duration),
    ReconfigureImmediate,
    RetryAfter(Duration),
    RecreateSurface,
    RecreateDevice,
    SuspendUntilVisible,
}

/// Allows one immediate reconfiguration between healthy frames, then backs off on retries.
#[derive(Debug, Clone, Copy)]
pub struct SurfaceBackoff {
    next_delay: Duration,
    tried_reconfigure: bool,
}

impl Default for SurfaceBackoff {
    fn default() -> Self {
        Self {
            next_delay: Self::MIN_RETRY,
            tried_reconfigure: false,
        }
    }
}

impl SurfaceBackoff {
    pub const MIN_RETRY: Duration = Duration::from_millis(4);
    pub const MAX_RETRY: Duration = Duration::from_millis(250);

    /// Resets the policy after replacing the swapchain or device.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Advances the retry policy. A delayed surface reconfiguration must not suppress
    /// presentation of an acquired texture or postpone an already scheduled retry.
    pub fn advance(&mut self, outcome: SurfaceAcquireOutcome) -> BackoffAction {
        match outcome {
            SurfaceAcquireOutcome::Ok => {
                self.reset();
                BackoffAction::Present
            }
            SurfaceAcquireOutcome::Occluded => BackoffAction::SuspendUntilVisible,
            SurfaceAcquireOutcome::SurfaceLost => BackoffAction::RecreateSurface,
            SurfaceAcquireOutcome::DeviceLost | SurfaceAcquireOutcome::OutOfMemory => {
                BackoffAction::RecreateDevice
            }
            SurfaceAcquireOutcome::Suboptimal if !self.tried_reconfigure => {
                self.tried_reconfigure = true;
                BackoffAction::PresentAndReconfigureImmediate
            }
            SurfaceAcquireOutcome::Suboptimal => {
                BackoffAction::PresentThenRetryReconfigureAfter(self.retry_delay())
            }
            SurfaceAcquireOutcome::Outdated if !self.tried_reconfigure => {
                self.tried_reconfigure = true;
                BackoffAction::ReconfigureImmediate
            }
            SurfaceAcquireOutcome::Timeout | SurfaceAcquireOutcome::Outdated => {
                BackoffAction::RetryAfter(self.retry_delay())
            }
        }
    }

    fn retry_delay(&mut self) -> Duration {
        let delay = self.next_delay;
        self.next_delay = delay.saturating_mul(2).min(Self::MAX_RETRY);
        delay
    }
}

#[cfg(test)]
mod tests {
    use super::{BackoffAction::*, SurfaceAcquireOutcome as Outcome, *};

    #[test]
    fn one_immediate_reconfigure_then_exponential_delays_until_healthy() {
        let mut policy = SurfaceBackoff::default();
        assert_eq!(
            policy.advance(Outcome::Timeout),
            RetryAfter(Duration::from_millis(4))
        );
        assert_eq!(policy.advance(Outcome::Outdated), ReconfigureImmediate);
        for millis in [8, 16, 32, 64, 128, 250, 250, 250] {
            assert_eq!(
                policy.advance(Outcome::Outdated),
                RetryAfter(Duration::from_millis(millis))
            );
        }
        assert_eq!(policy.advance(Outcome::Ok), Present);
        assert_eq!(policy.advance(Outcome::Outdated), ReconfigureImmediate);
        assert_eq!(
            policy.advance(Outcome::Outdated),
            RetryAfter(Duration::from_millis(4))
        );
    }

    #[test]
    fn occlusion_parks_and_terminal_errors_request_recreation() {
        let mut policy = SurfaceBackoff::default();
        assert_eq!(policy.advance(Outcome::Occluded), SuspendUntilVisible);
        assert_eq!(policy.advance(Outcome::OutOfMemory), RecreateDevice);
        assert_eq!(policy.advance(Outcome::SurfaceLost), RecreateSurface);
        assert_eq!(policy.advance(Outcome::DeviceLost), RecreateDevice);
        policy.reset();
        assert_eq!(
            policy.advance(Outcome::Timeout),
            RetryAfter(SurfaceBackoff::MIN_RETRY)
        );
    }

    #[test]
    fn every_suboptimal_acquisition_presents_even_at_the_backoff_ceiling() {
        let mut policy = SurfaceBackoff::default();
        assert_eq!(
            policy.advance(Outcome::Suboptimal),
            PresentAndReconfigureImmediate
        );
        for millis in [4, 8, 16, 32, 64, 128, 250, 250, 250] {
            assert_eq!(
                policy.advance(Outcome::Suboptimal),
                PresentThenRetryReconfigureAfter(Duration::from_millis(millis))
            );
        }
        assert_eq!(policy.advance(Outcome::Ok), Present);
        assert_eq!(
            policy.advance(Outcome::Suboptimal),
            PresentAndReconfigureImmediate
        );
    }
}
