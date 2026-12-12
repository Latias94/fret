use std::time::Duration;

use crate::ControlId;
use fret_core::{
    FrameClockSample, NodeId, OccupantId, SurfaceWakeDemand, UiTree, WakeDemand, WakeReason,
    behaviors::{MountTimer, wake::ScopedWakeLease},
};
use fret_data::DataStore;
use rustc_hash::FxHashMap;

use super::BaseRuntime;

#[derive(Debug)]
struct Timer {
    owner: OccupantId,
    surface: NodeId,
    wake: ScopedWakeLease,
    reason: WakeReason,
    _reservation: Option<MountTimer>,
}

#[derive(Debug, Default)]
struct DeadlineClock {
    now: Duration,
    injected_at: Option<(Duration, Duration)>,
}

/// A scheduled controller holds one timer slot until it leaves the active set.
#[derive(Debug, Default)]
pub(super) struct TimedControls {
    slots: FxHashMap<ControlId, Timer>,
    clock: DeadlineClock,
}

impl TimedControls {
    pub(super) fn insert(&mut self, tree: &UiTree, id: ControlId, owner: NodeId) -> bool {
        self.schedule_motion(tree, id, owner, WakeReason::Controller)
    }

    pub(super) fn schedule_motion(
        &mut self,
        tree: &UiTree,
        id: ControlId,
        owner: NodeId,
        reason: WakeReason,
    ) -> bool {
        self.schedule(tree, id, owner, reason, WakeDemand::ContinuousFrame)
    }

    pub(super) fn schedule_deadline(
        &mut self,
        tree: &UiTree,
        id: ControlId,
        owner: NodeId,
        reason: WakeReason,
        deadline: Duration,
    ) -> bool {
        self.schedule(
            tree,
            id,
            owner,
            reason,
            WakeDemand::OneShotDeadline {
                deadline_ns: u64::try_from(deadline.as_nanos()).unwrap_or(u64::MAX),
            },
        )
    }

    /// Each expiring toast carries its own reservation. The deck advances them in one step.
    pub(super) fn schedule_toast_deck(
        &mut self,
        tree: &UiTree,
        id: ControlId,
        owner: NodeId,
        deadline: Option<Duration>,
        exiting: bool,
    ) {
        if exiting {
            self.schedule_motion(tree, id, owner, WakeReason::Toast);
        } else if let Some(deadline) = deadline {
            self.schedule_deadline(tree, id, owner, WakeReason::Toast, deadline);
        } else {
            self.remove(&id);
        }
    }

    fn schedule(
        &mut self,
        tree: &UiTree,
        id: ControlId,
        node: NodeId,
        reason: WakeReason,
        demand: WakeDemand,
    ) -> bool {
        let Some(owner) = tree.occupant_id(node) else {
            self.remove(&id);
            return false;
        };
        let surface = tree.interaction_root(node);
        let elapsed_sample = (self.clock.injected_at.is_none() && demand.deadline_ns().is_some())
            .then_some(self.clock.now);
        if let Some(timer) = self.slots.get(&id)
            && timer.owner == owner
            && timer.surface == surface
            && timer.reason == reason
            && timer.wake.update(demand, elapsed_sample)
        {
            return true;
        }
        self.remove(&id);
        let reservation = if reason == WakeReason::Toast {
            None
        } else if let Ok(reservation) = tree.reserve_mount_timer(node) {
            reservation
        } else {
            return false;
        };
        let Some(wake) = tree.register_scoped_wake(surface, owner, reason, demand, elapsed_sample)
        else {
            return false;
        };
        self.slots.insert(
            id,
            Timer {
                owner,
                surface,
                wake,
                reason,
                _reservation: reservation,
            },
        );
        true
    }

    pub(super) fn remove(&mut self, id: &ControlId) {
        self.slots.remove(id);
    }

    pub(super) fn contains(&self, id: &ControlId) -> bool {
        self.slots.contains_key(id)
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = &ControlId> {
        self.slots.keys()
    }

    pub(super) fn toast_decks(&self) -> impl Iterator<Item = ControlId> + '_ {
        self.slots
            .iter()
            .filter_map(|(&id, timer)| (timer.reason == WakeReason::Toast).then_some(id))
    }

    pub(super) fn sampled_time(&self) -> Duration {
        self.clock.now
    }

    pub(super) fn now(&self, tree: &UiTree) -> Duration {
        if self.clock.injected_at.is_some() {
            self.clock.now
        } else {
            self.clock.now.max(crate::Typeahead::input_time(tree))
        }
    }

    pub(super) fn advance_elapsed(&mut self, tree: &UiTree, elapsed: Duration) {
        if self.clock.injected_at.is_none() {
            self.clock.now = self
                .clock
                .now
                .saturating_add(elapsed)
                .max(crate::Typeahead::input_time(tree));
        }
    }

    fn hover_elapsed(&self, tree: &UiTree) -> Duration {
        self.clock.injected_at.map_or_else(
            || self.now(tree),
            |(host, elapsed)| elapsed.saturating_add(self.clock.now.saturating_sub(host)),
        )
    }
}

impl BaseRuntime {
    pub(super) fn advance_spring_loads(&mut self, tree: &mut UiTree, store: &mut DataStore) {
        while !self.spring_loads.is_empty()
            && let Some(event) = tree.take_spring_load_matching(|event| {
                self.spring_loads.contains_key(&event.target.node)
            })
        {
            let id = self.spring_loads[&event.target.node];
            match self.controls.get(id).map(|control| &control.behavior) {
                Some(crate::controls::Behavior::TreeView(_)) => {
                    self.spring_expand_tree_row(tree, store, id, event);
                }
                _ => self.spring_open_layer(tree, store, id, event),
            }
        }
    }

    pub(super) fn advance_leaf(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        id: ControlId,
        elapsed: Duration,
    ) {
        match self.controls[id].behavior {
            crate::controls::Behavior::Carousel(_) => {
                super::carousel::Carousel::advance(self, tree, store, id, elapsed)
            }
            crate::controls::Behavior::Typewriter(_) => {
                super::typewriter::Typewriter::advance(self, tree, id)
            }
            _ => {}
        }
    }

    pub(super) fn advance_timer_clock(&mut self, tree: &mut UiTree, elapsed: Duration) {
        if self.timed.clock.injected_at.is_none() {
            self.pause_elapsed_toasts(tree);
            self.timed.advance_elapsed(tree, elapsed);
        }
        self.sample_floating_hover_time(tree);
        tree.tick_safe_corridors();
        self.sync_paused_toasts(tree);
    }

    pub(super) fn sample_floating_hover_time(&self, tree: &mut UiTree) {
        tree.sample_floating_hover_time(self.timed.hover_elapsed(tree));
    }

    /// Supplies the current monotonic time before dispatching input or changing a toast timer.
    /// Use the same time domain for frame samples and subsequent input samples.
    pub fn sample_timer_time(&mut self, tree: &UiTree, monotonic_ns: u64) {
        if self.owner.is_some_and(|(owner, _)| owner != tree.id()) {
            return;
        }
        let time = Duration::from_nanos(monotonic_ns);
        if self.timed.clock.injected_at.is_some() {
            // Direct focus and availability changes made between samples belong to the
            // preceding input sample. Settle them before advancing past any deadline.
            self.sample_toast_timer_transitions(tree, self.timed.clock.now);
            self.timed.clock.now = self.timed.clock.now.max(time);
        } else {
            let old = self.timed.now(tree);
            self.sample_toast_timer_transitions(tree, old);
            self.timed.clock.now = time;
            self.timed.clock.injected_at = Some((time, old));
            self.rebase_all_control_deadlines(tree, old, time);
        }
    }

    /// Exhaustively rebases every controller that holds absolute deadlines when transitioning
    /// from elapsed time to an injected monotonic clock.
    fn rebase_all_control_deadlines(&mut self, tree: &UiTree, old: Duration, now: Duration) {
        let mut candidates = smallvec::SmallVec::<[ControlId; 8]>::new();
        for id in self
            .timed
            .iter()
            .copied()
            .chain(self.anchored_overlays.iter().copied())
            .chain(self.autoplay_carousels.iter().copied())
        {
            if !candidates.contains(&id) {
                candidates.push(id);
            }
        }
        for id in candidates {
            let Some(control) = self.controls.get(id) else {
                continue;
            };
            match &control.behavior {
                crate::controls::Behavior::Toggle
                | crate::controls::Behavior::Tabs(_)
                | crate::controls::Behavior::Choices(_)
                | crate::controls::Behavior::Form(_)
                | crate::controls::Behavior::Range(_)
                | crate::controls::Behavior::Collection(_)
                | crate::controls::Behavior::Disclosure(_)
                | crate::controls::Behavior::TreeView(_)
                | crate::controls::Behavior::SlotTransfer(_)
                | crate::controls::Behavior::InputCapture(_) => {}
                crate::controls::Behavior::DragNumber(_) => {
                    self.rebase_number_step_hold(tree, id, old, now);
                }
                crate::controls::Behavior::Typewriter(_) => {
                    self.rebase_typewriter_control(tree, id, old, now);
                }
                crate::controls::Behavior::Feedback(_) => {
                    self.rebase_toast_control(tree, id, old, now);
                }
                crate::controls::Behavior::Layers(_) => {
                    self.rebase_layer_control(tree, id, old, now);
                }
                crate::controls::Behavior::Menus(_) => {
                    self.rebase_menu_control(tree, id, old, now);
                }
                crate::controls::Behavior::Carousel(_) => {
                    if let crate::controls::Behavior::Carousel(carousel) =
                        &mut self.controls[id].behavior
                    {
                        carousel.rebase_deadlines(old, now);
                    }
                }
            }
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
            if let Some(deadline_ns) = tree.safe_corridor_wake(surface_root, monotonic_ns) {
                demand = WakeDemand::OneShotDeadline { deadline_ns };
            }
            for timer in self
                .timed
                .slots
                .values()
                .filter(|timer| timer.surface == surface_root)
            {
                demand = demand.combine(timer.wake.demand(tree, surface_root, monotonic_ns));
                if demand == WakeDemand::ContinuousFrame {
                    break;
                }
            }
        }
        SurfaceWakeDemand {
            surface_root,
            demand,
        }
    }
}
