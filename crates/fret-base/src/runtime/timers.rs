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
        remaining: Option<Duration>,
        exiting: bool,
    },
}

#[derive(Debug, Clone, Copy)]
pub(super) struct DeadlineClock {
    frame: u64,
    now_ns: u64,
    pub(super) elapsed: Duration,
}

/// A scheduled controller holds one timer slot until it leaves the active set.
#[derive(Debug, Default)]
pub(super) struct TimedControls {
    slots: FxHashMap<ControlId, Timer>,
    clock: Option<DeadlineClock>,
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
        remaining: Option<Duration>,
        exiting: bool,
    ) {
        if remaining.is_some() || exiting {
            self.slots.insert(id, Timer::Toast { remaining, exiting });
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

    pub(super) fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    pub(super) fn clock_for_frame(&self, frame: u64) -> Option<DeadlineClock> {
        self.clock.filter(|clock| clock.frame == frame)
    }
}

impl BaseRuntime {
    /// Advances controller motion and toast deadlines once per tree frame. Deadline-driven
    /// presenters use this with [`Self::surface_timer_wake_demand`].
    /// The first sample establishes the deadline clock. Between samples, enqueue and resume
    /// use the last sampled time.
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
        let frame = self.frame.saturating_add(1);
        let elapsed = Duration::try_from_secs_f32(clock.dt_seconds).unwrap_or_default();
        let previous = self.timed.clock_for_frame(self.frame);
        let now_ns = clock
            .monotonic_ns
            .max(previous.map_or(0, |clock| clock.now_ns));
        self.timed.clock = Some(DeadlineClock {
            frame,
            now_ns,
            elapsed: previous.map_or(Duration::ZERO, |clock| {
                Duration::from_nanos(now_ns - clock.now_ns)
            }),
        });
        self.advance(tree, store, frame, elapsed);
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
            let now = self
                .timed
                .clock_for_frame(self.frame)
                .map_or(monotonic_ns, |clock| clock.now_ns);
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
                    Timer::Toast { remaining, .. } => {
                        if let Some(remaining) = remaining {
                            let delay_ns = u64::try_from(remaining.as_nanos()).unwrap_or(u64::MAX);
                            let deadline_ns = now.saturating_add(delay_ns);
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
