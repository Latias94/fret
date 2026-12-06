use std::{collections::hash_map::Entry, time::Duration};

use crate::ControlId;
use fret_core::{
    FrameClockSample, NodeId, SurfaceWakeDemand, UiTree, WakeDemand, behaviors::MountTimer,
};
use fret_data::DataStore;
use rustc_hash::FxHashMap;

use super::BaseRuntime;

#[derive(Debug)]
enum Timer {
    Continuous {
        _reservation: Option<MountTimer>,
    },
    Toast {
        deadline: Option<Duration>,
        exiting: bool,
    },
}

#[derive(Debug, Default)]
struct DeadlineClock {
    now: Duration,
    input_sample: Duration,
    injected: bool,
}

/// A scheduled controller holds one timer slot until it leaves the active set.
#[derive(Debug, Default)]
pub(super) struct TimedControls {
    slots: FxHashMap<ControlId, Timer>,
    clock: DeadlineClock,
}

impl TimedControls {
    pub(super) fn insert(&mut self, tree: &UiTree, id: ControlId, owner: NodeId) -> bool {
        if let Entry::Vacant(entry) = self.slots.entry(id) {
            let Ok(reservation) = tree.reserve_mount_timer(owner) else {
                return false;
            };
            entry.insert(Timer::Continuous {
                _reservation: reservation,
            });
        }
        true
    }

    /// Each expiring toast carries its own reservation. The deck advances them in one step.
    pub(super) fn schedule_toast_deck(
        &mut self,
        id: ControlId,
        deadline: Option<Duration>,
        exiting: bool,
    ) {
        if deadline.is_some() || exiting {
            self.slots.insert(id, Timer::Toast { deadline, exiting });
        } else {
            self.remove(&id);
        }
    }

    pub(super) fn remove(&mut self, id: &ControlId) {
        self.slots.remove(id);
    }

    pub(super) fn retain(&mut self, mut keep: impl FnMut(&ControlId) -> bool) {
        self.slots.retain(|id, _| keep(id));
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = &ControlId> {
        self.slots.keys()
    }

    pub(super) fn toast_decks(&self) -> impl Iterator<Item = ControlId> + '_ {
        self.slots
            .iter()
            .filter_map(|(&id, timer)| matches!(timer, Timer::Toast { .. }).then_some(id))
    }

    pub(super) fn sampled_time(&self) -> Duration {
        self.clock.now
    }

    pub(super) fn now(&self, tree: &UiTree) -> Duration {
        if self.clock.injected {
            self.clock.now
        } else {
            self.clock.now.max(crate::Typeahead::input_time(tree))
        }
    }

    pub(super) fn advance_elapsed(&mut self, tree: &UiTree, elapsed: Duration) {
        if !self.clock.injected {
            let input = crate::Typeahead::input_time(tree);
            // Input time already includes the interval on hosts that advance it independently.
            self.clock.now = if input > self.clock.input_sample {
                self.clock.now.max(input)
            } else {
                self.clock.now.max(input).saturating_add(elapsed)
            };
            self.clock.input_sample = input;
        }
    }
}

impl BaseRuntime {
    pub(crate) fn needs_timed_frame(&self, tree: &UiTree, surface_root: NodeId) -> bool {
        if self.timed.clock.injected {
            self.surface_timer_wake_demand(tree, surface_root, 0).demand
                == WakeDemand::ContinuousFrame
        } else {
            // Elapsed-only callers rely on frame ticks to progress countdowns.
            self.surface_has_timed_controls(tree, surface_root)
        }
    }

    pub(super) fn advance_timer_clock(&mut self, tree: &mut UiTree, elapsed: Duration) {
        if !self.timed.clock.injected {
            self.pause_elapsed_toasts(tree);
            self.timed.advance_elapsed(tree, elapsed);
        }
        self.sync_paused_toasts(tree);
    }

    /// Supplies the current monotonic time before dispatching input or changing a toast timer.
    /// Use the same time domain for frame samples and subsequent input samples.
    pub fn sample_timer_time(&mut self, tree: &UiTree, monotonic_ns: u64) {
        if self.owner.is_some_and(|(owner, _)| owner != tree.id()) {
            return;
        }
        let time = Duration::from_nanos(monotonic_ns);
        if self.timed.clock.injected {
            self.timed.clock.now = self.timed.clock.now.max(time);
        } else {
            let old = self.timed.now(tree);
            self.timed.clock.now = time;
            self.timed.clock.injected = true;
            self.rebase_toast_deadlines(old, time);
        }
    }

    /// Advances controller motion and toast deadlines once per tree frame. Deadline-driven
    /// presenters use this with [`Self::surface_timer_wake_demand`].
    /// Supply input samples with [`Self::sample_timer_time`] between frames.
    pub fn advance_with_timer_clock(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        clock: FrameClockSample,
    ) {
        if self.owner.is_some() && !self.owns(tree, store)
            || !self.accept_frame_epoch(tree.id(), clock.frame_epoch)
        {
            return;
        }
        self.sample_timer_time(tree, clock.monotonic_ns);
        let elapsed = Duration::try_from_secs_f32(clock.dt_seconds).unwrap_or_default();
        self.advance(tree, store, self.frame.saturating_add(1), elapsed);
    }

    /// Reports controller wake demand for a surface, in the injected frame clock's clock domain.
    /// Elapsed-only presenters supply `monotonic_ns` for their current countdown snapshot.
    pub fn surface_timer_wake_demand(
        &self,
        tree: &UiTree,
        surface_root: NodeId,
        monotonic_ns: u64,
    ) -> SurfaceWakeDemand {
        let mut demand = WakeDemand::Parked;
        if self.owner.is_some_and(|(owner, _)| owner == tree.id()) {
            let now = self.timed.now(tree);
            for (&id, timer) in &self.timed.slots {
                let root = self.controls[id].root;
                if tree.kind(root).is_none()
                    || !tree.interaction_mount_live(root)
                    || tree.interaction_root(root) != surface_root
                {
                    continue;
                }
                match timer {
                    Timer::Continuous { .. } | Timer::Toast { exiting: true, .. } => {
                        demand = WakeDemand::ContinuousFrame;
                        break;
                    }
                    Timer::Toast { deadline, .. } => {
                        if let Some(deadline) = deadline {
                            let deadline = if self.timed.clock.injected {
                                *deadline
                            } else {
                                Duration::from_nanos(monotonic_ns)
                                    .saturating_add(deadline.saturating_sub(now))
                            };
                            let deadline_ns =
                                u64::try_from(deadline.as_nanos()).unwrap_or(u64::MAX);
                            if demand
                                .deadline_ns()
                                .is_none_or(|current| deadline_ns < current)
                            {
                                demand = WakeDemand::OneShotDeadline { deadline_ns };
                            }
                        }
                    }
                }
            }
        }
        SurfaceWakeDemand {
            surface_root,
            demand,
        }
    }
}
