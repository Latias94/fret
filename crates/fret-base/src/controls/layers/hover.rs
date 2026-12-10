use fret_core::{
    WakeReason,
    input::SafeCorridor,
    text::{TextLayoutCache, TextOverflow, WhiteSpace},
};

use crate::{
    hover::{HoverEntry, HoverTracker, TimedCorridor},
    runtime::timers::TimedControls,
};

use super::*;

pub(super) const WARM_GRACE: Duration = Duration::from_millis(400);

pub(super) const PATIENT_CLICK: Duration = Duration::from_millis(500);

const HOVER_JITTER: f32 = 5.0;

#[derive(Debug, Clone, Copy, Default)]
struct LayerHoverMeta {
    point: [f32; 2],
    origin: [f32; 2],
    follow_point: Option<[f32; 2]>,
    dwell: Option<Duration>,
    on_trigger: bool,
    on_content: bool,
    corridor: Option<TimedCorridor>,
    toward_trigger: bool,
}

impl LayerHoverMeta {
    fn holds(&self) -> bool {
        self.on_trigger || self.on_content || self.corridor.is_some()
    }
}

#[derive(Debug, Default)]
pub(super) struct Hover {
    pointers: HoverTracker<LayerHoverMeta>,
    pub(super) focus: Option<SeatStamp>,
    pub(super) suppressed_focus: Option<(SeatStamp, u64)>,
    pub(super) warm: Option<Duration>,
    pub(super) warm_open: bool,
    pub(super) waiting_for_group: bool,
    pub(super) patient_after: Option<Duration>,
    pub(super) automatic: bool,
    pub(super) suppressed: bool,
    pub(super) close_attempted: bool,
    pub(super) close_deadline: Option<Duration>,
    pub(super) unavailable_close: bool,
    // Clock rebasing can change the anchor before the next mutable tree update.
    pub(super) reposition_cursor: bool,
}

impl Hover {
    pub(super) fn interested(&self) -> bool {
        self.focus.is_some() || !self.pointers.is_empty()
    }

    fn follow_point(&self) -> Option<[f32; 2]> {
        self.pointers
            .iter()
            .filter_map(|entry| entry.metadata.follow_point)
            .last()
    }

    pub(super) fn clear_dwell(&mut self) {
        for entry in self.pointers.iter_mut() {
            entry.metadata.dwell = None;
        }
    }

    fn dwell(&self) -> Option<Duration> {
        self.pointers
            .iter()
            .filter_map(|entry| entry.metadata.dwell)
            .min()
    }

    pub(super) fn sample(&mut self, tree: &UiTree, surface: NodeId, now: Duration) {
        self.prune_focus(tree, surface);
        self.warm = self.warm.filter(|&deadline| deadline > now);
        self.retain_eligible_pointers(tree, surface, |entry| {
            let pointer = &mut entry.metadata;
            pointer.corridor.take_if(|corridor| !corridor.sample(now));
            pointer.holds()
        });
    }

    pub(super) fn clear_close_timing(&mut self) {
        self.close_deadline = None;
        self.warm = None;
        self.pointers.retain_mut(|entry| {
            entry.metadata.corridor = None;
            entry.metadata.holds()
        });
    }

    pub(super) fn lose_trigger(&mut self) {
        self.pointers = HoverTracker::default();
        self.focus = None;
        self.suppressed_focus = None;
        self.clear_close_timing();
        if self.automatic && !self.unavailable_close {
            self.unavailable_close = true;
            self.close_attempted = false;
        }
    }

    fn retain_eligible_pointers(
        &mut self,
        tree: &UiTree,
        surface: NodeId,
        mut retain: impl FnMut(&mut HoverEntry<LayerHoverMeta>) -> bool,
    ) -> bool {
        self.pointers.retain_mut(|entry| {
            entry.surface.node == surface && entry.is_eligible_in(tree) && retain(entry)
        })
    }

    fn prune_focus(&mut self, tree: &UiTree, surface: NodeId) -> bool {
        self.suppressed_focus = self
            .suppressed_focus
            .filter(|&(stamp, _)| tree.is_seat_stamp_live(stamp));
        self.focus
            .take_if(|stamp| !tree.is_seat_stamp_live(*stamp) || !tree.window_has_focus(surface))
            .is_some()
    }

    fn prune_stale_interest(&mut self, tree: &UiTree, surface: NodeId) -> bool {
        let focus_changed = self.prune_focus(tree, surface);
        let pointer_changed = self.retain_eligible_pointers(tree, surface, |_| true);
        focus_changed || pointer_changed
    }

    pub(super) fn reconcile_interest(
        &mut self,
        tree: &UiTree,
        surface: NodeId,
        trigger: NodeId,
        content: NodeId,
        passthrough: bool,
    ) -> bool {
        let mut changed = self.prune_focus(tree, surface);
        let removed = self.retain_eligible_pointers(tree, surface, |entry| {
            if !tree.can_interact_for_seat(surface, entry.seat.seat, trigger, Interaction::Pointer)
            {
                return false;
            }
            let (device, id) = entry.contact;
            let pointer = &mut entry.metadata;
            let hit = tree.pointer_hit_in_for_device(surface, device, id);
            let on_trigger = hit.is_some_and(|hit| within(tree, hit, trigger));
            let on_content = hit.is_some_and(|hit| within(tree, hit, content))
                || passthrough
                    && pointer.on_content
                    && layer_live(tree, content)
                    && tree
                        .overlay_anchor_bounds(surface, content)
                        .is_some_and(|bounds| bounds.contains(pointer.point[0], pointer.point[1]));
            if pointer.on_trigger && !on_trigger || pointer.on_content && !on_content {
                changed = true;
                pointer.on_trigger = on_trigger;
                pointer.on_content = on_content;
                pointer.corridor = None;
                pointer.dwell = None;
                pointer.follow_point = None;
            }
            pointer.holds()
        });
        changed || removed
    }

    pub(super) fn update_pointer(
        &mut self,
        input: &RoutedInput<'_>,
        targets: (NodeId, NodeId),
        nearest: bool,
        passthrough: bool,
        open: bool,
        (now, delay, close_delay): (Duration, Duration, Duration),
    ) {
        let device = input.pointer_device;
        let (id, point) = match *input.event {
            InputEvent::PointerMove { id, point, .. } => (id, point),
            InputEvent::PointerLeave { id } | InputEvent::PointerCancel { id } => {
                self.pointers.remove((device, id));
                return;
            }
            InputEvent::WindowFocus(false) => {
                self.pointers.clear_surface(input.surface);
                return;
            }
            _ => return,
        };
        let contact = (device, id);
        if !input.tree.window_has_focus(input.surface)
            || !input.tree.pointer_hover_eligible_for_device(device, id)
        {
            self.pointers.remove(contact);
            return;
        }
        if !point.into_iter().all(f32::is_finite) {
            return;
        }
        let seat = input.tree.pointer_device_seat(device);
        let (trigger, content) = targets;
        let on_trigger = nearest
            && input
                .target
                .is_some_and(|hit| within(input.tree, hit, trigger))
            && input
                .tree
                .can_interact_for_seat(input.surface, seat, trigger, Interaction::Pointer);
        let on_content = open
            && (input
                .target
                .is_some_and(|hit| within(input.tree, hit, content))
                || passthrough
                    && input.tree.visual_bounds(content).is_some_and(|bounds| {
                        point[0] >= bounds.x
                            && point[0] <= bounds.x + bounds.width
                            && point[1] >= bounds.y
                            && point[1] <= bounds.y + bounds.height
                    }));
        let previous = self.pointers.get(contact).map(|entry| entry.metadata);
        if previous.is_some() {
            // Follow-cursor and dwell ties use the most recent contact sample.
            self.pointers.remove(contact);
        }
        let toward_trigger = previous.is_some_and(|pointer| {
            pointer.on_content || pointer.toward_trigger && !pointer.on_trigger
        });
        let corridor = if open && !on_trigger && !on_content {
            (|| {
                let anchor = input.tree.overlay_anchor_bounds(input.surface, trigger)?;
                let popup = input
                    .tree
                    .overlay_anchor_bounds(input.surface, content)
                    .or_else(|| {
                        (!close_delay.is_zero())
                            .then(|| input.tree.visual_bounds(content))
                            .flatten()
                    })?;
                let placed = input.tree.layer_placement(content)?.side;
                let in_bridge = in_hover_bridge(anchor, popup, placed, point);
                if self.close_deadline.is_some_and(|deadline| deadline > now)
                    && SafeCorridor::rect_poly_contains(anchor, popup, placed, point)
                {
                    return Some(TimedCorridor::new(SafeCorridor::new(point), now));
                }
                let pointer = previous?;
                let (bounds, side) = if toward_trigger {
                    (anchor, opposite(placed))
                } else {
                    (popup, placed)
                };
                let mut corridor = pointer.corridor.or_else(|| {
                    (pointer.on_trigger || pointer.on_content)
                        .then(|| TimedCorridor::new(SafeCorridor::new(pointer.point), now))
                })?;
                (corridor
                    .geometry_mut()
                    .advance(bounds, Some(side), pointer.point, point)
                    || corridor.geometry().is_active() && in_bridge)
                    .then_some(corridor)
            })()
        } else {
            None
        };
        let stable = previous.filter(|pointer| {
            pointer.on_trigger
                && (point[0] - pointer.origin[0]).hypot(point[1] - pointer.origin[1])
                    <= HOVER_JITTER
        });
        if on_trigger || on_content || corridor.is_some() {
            let dwell = if on_trigger && !open && !self.suppressed {
                stable.map_or(Some(now.saturating_add(delay)), |pointer| pointer.dwell)
            } else {
                None
            };
            self.pointers
                .upsert_entry(input.tree, input.surface, contact, || LayerHoverMeta {
                    point,
                    on_trigger,
                    on_content,
                    corridor,
                    toward_trigger,
                    dwell,
                    follow_point: if on_trigger {
                        Some(point)
                    } else {
                        previous.and_then(|pointer| pointer.follow_point)
                    },
                    origin: stable.map_or(point, |pointer| pointer.origin),
                });
        }
    }
}

#[derive(Debug, Default)]
pub(super) struct Truncation {
    measured: Option<TruncationSample>,
}

#[derive(Debug, Clone, Copy)]
struct TruncationSample {
    trigger: OccupantId,
    revision: u64,
    overflows: Option<bool>,
}

impl Layers {
    pub(super) fn hover_kind(&self) -> bool {
        matches!(self.kind, ControlKind::Tooltip | ControlKind::HoverCard)
    }

    pub(super) fn cursor_follow_point(&self) -> Option<[f32; 2]> {
        self.follow_cursor
            .then(|| self.hover.follow_point())
            .flatten()
    }

    fn cursor_needs_projection(&self, tree: &UiTree, previous: Option<[f32; 2]>) -> bool {
        previous != self.cursor_follow_point() && self.presented(tree)
    }

    pub(in crate::runtime) fn rebase_deadlines(&mut self, old: Duration, now: Duration) {
        let hover = &mut self.hover;
        let rebase = |deadline: Duration| now.saturating_add(deadline.saturating_sub(old));
        hover.warm = hover.warm.filter(|&deadline| deadline > old).map(rebase);
        hover.patient_after = hover
            .patient_after
            .filter(|&deadline| deadline > old)
            .map(rebase);
        hover.close_deadline = hover.close_deadline.map(rebase);
        hover.pointers.retain_mut(|entry| {
            let pointer = &mut entry.metadata;
            pointer.dwell = pointer.dwell.map(rebase);
            pointer.corridor.take_if(|corridor| {
                corridor.rebase(old, now);
                !corridor.geometry().is_active()
            });
            pointer.holds()
        });
    }

    pub(super) fn schedule_hover(
        &self,
        timed: &mut TimedControls,
        tree: &UiTree,
        id: ControlId,
        owner: NodeId,
        now: Duration,
        draft_busy: bool,
    ) {
        let hover = &self.hover;
        let waiting_to_open =
            !self.requested_open && !draft_busy && !hover.suppressed && !hover.waiting_for_group;
        let deadline = [
            hover.reposition_cursor.then_some(now),
            self.hover_close_ready(tree, draft_busy)
                .then(|| hover.close_deadline.unwrap_or(now)),
            hover.dwell().filter(|_| waiting_to_open),
            hover.warm.filter(|&deadline| deadline > now),
        ]
        .into_iter()
        .flatten()
        .chain(
            hover
                .pointers
                .iter()
                .filter_map(|entry| entry.metadata.corridor.map(TimedCorridor::deadline)),
        )
        .min();
        if let Some(deadline) = deadline {
            timed.schedule_deadline(tree, id, owner, WakeReason::Tooltip, deadline);
        } else {
            timed.remove(&id);
        }
    }

    fn hover_close_ready(&self, tree: &UiTree, draft_busy: bool) -> bool {
        self.hover.automatic
            && self.requested_open
            && !draft_busy
            && !self.hover.close_attempted
            && !self.hover.interested()
            && self
                .content
                .is_some_and(|content| !tree.layers().active_descendant_lock(content))
            && (self.hover.unavailable_close
                || self.presented(tree)
                || self.truncation_allows_presentation(tree, self.trigger.map(|id| id.node))
                    == Some(false))
    }

    pub(super) fn reconcile_hover_close_deadline(
        &mut self,
        tree: &UiTree,
        now: Duration,
        draft_busy: bool,
    ) {
        if self.hover.interested() {
            self.hover.close_attempted = false;
        }
        if !self.hover.unavailable_close
            && !self.close_delay.is_zero()
            && self.hover_close_ready(tree, draft_busy)
        {
            self.hover
                .close_deadline
                .get_or_insert_with(|| now.saturating_add(self.close_delay));
        } else {
            self.hover.close_deadline = None;
        }
    }

    pub(super) fn truncation_allows_presentation(
        &self,
        tree: &UiTree,
        trigger: Option<NodeId>,
    ) -> Option<bool> {
        let Some(truncation) = &self.truncation else {
            return Some(true);
        };
        let Some(trigger) = trigger.and_then(|node| tree.occupant_id(node)) else {
            return Some(false);
        };
        truncation
            .measured
            .filter(|sample| {
                sample.trigger == trigger && sample.revision == tree.settled_layout_revision()
            })
            .map_or_else(
                || trigger_overflows(tree, trigger.node, None),
                |sample| sample.overflows,
            )
    }
}

impl BaseRuntime {
    pub(in crate::runtime) fn rebase_layer_control(
        &mut self,
        tree: &UiTree,
        id: ControlId,
        old: Duration,
        now: Duration,
    ) {
        let timed = self.timed.contains(&id);
        let Some(control) = self.controls.get_mut(id) else {
            return;
        };
        let draft_busy = hover_draft_busy(control);
        let Behavior::Layers(layers) = &mut control.behavior else {
            return;
        };
        if let Some(swipe) = &mut layers.swipe {
            swipe.rebase_sample(old, now);
        }
        if !layers.hover_kind() {
            return;
        }
        if !timed {
            layers.rebase_deadlines(old, now);
            return;
        }
        let cursor = layers.cursor_follow_point();
        layers
            .hover
            .prune_stale_interest(tree, layers.surface(tree, control.root));
        layers.rebase_deadlines(old, now);
        layers.hover.reposition_cursor |= layers.cursor_needs_projection(tree, cursor);
        layers.schedule_hover(&mut self.timed, tree, id, control.root, now, draft_busy);
    }

    pub(in crate::runtime) fn reconcile_pending_layer_hover(&mut self, tree: &mut UiTree) {
        let refresh_geometry =
            !self.anchored_overlays.is_empty() && tree.has_pending_pointer_hover();
        if !self.anchored_overlays.is_empty() {
            tree.reconcile_active_pointer_hover();
        }
        self.sync_layer_hover_interest(tree, None, refresh_geometry);
    }

    pub(super) fn sync_layer_hover_interest(
        &mut self,
        tree: &mut UiTree,
        surface: Option<NodeId>,
        refresh_geometry: bool,
    ) {
        let mut candidates: SmallVec<[ControlId; 8]> =
            self.anchored_overlays.iter().copied().collect();
        for (_, focused) in tree.focused_seats() {
            for ancestor in std::iter::successors(Some(focused), |&node| tree.parent(node)) {
                let owners = self
                    .part_owner(ancestor)
                    .filter(|owner| matches!(owner.part, TRIGGER | CONTENT))
                    .map(|owner| owner.control)
                    .into_iter()
                    .chain(self.part_decorators(ancestor).iter().copied());
                for id in owners {
                    if !candidates.contains(&id)
                        && self.controls.get(id).is_some_and(|control| {
                            matches!(&control.behavior, Behavior::Layers(layers) if layers.hover_kind())
                        })
                    {
                        candidates.push(id);
                    }
                }
            }
        }
        if candidates.is_empty() {
            return;
        }
        let mut repositions = SmallVec::<[ControlId; 4]>::new();
        for id in candidates {
            let group_ready = self.controls.get(id).is_some_and(|control| {
                matches!(&control.behavior, Behavior::Layers(layers)
                    if layers.hover.waiting_for_group
                        && self.tooltip_group_peers(tree, layers.surface(tree, control.root), id).is_empty())
            });
            let Some(control) = self.controls.get_mut(id) else {
                continue;
            };
            let parts = control.part(TRIGGER).zip(control.part(CONTENT));
            let draft_busy = hover_draft_busy(control);
            let Behavior::Layers(layers) = &mut control.behavior else {
                continue;
            };
            if !layers.hover_kind() {
                continue;
            }
            let owner = layers.surface(tree, control.root);
            if surface.is_some_and(|surface| surface != owner) {
                continue;
            }
            let presented = layers.presented(tree);
            let next_focus = parts.and_then(|(trigger, content)| {
                hover_focus(
                    tree,
                    owner,
                    trigger,
                    content,
                    layers.interactive && presented,
                    layers.hover.suppressed_focus,
                )
            });
            let focus_changed = layers.hover.focus != next_focus;
            if focus_changed {
                layers.hover.focus = next_focus;
            }
            if !(focus_changed
                || layers.hover.interested()
                || layers.hover.suppressed_focus.is_some()
                || refresh_geometry && layers.requested_open)
            {
                continue;
            }
            let cursor = layers.cursor_follow_point();
            let changed = if let Some((trigger, content)) = parts.filter(|_| refresh_geometry) {
                layers
                    .hover
                    .reconcile_interest(tree, owner, trigger, content, !layers.interactive)
            } else {
                // A seat can retire while hover is parked and the hit tests are current.
                layers.hover.prune_stale_interest(tree, owner)
            };
            let now = self.timed.now(tree);
            if !layers.close_delay.is_zero() {
                layers.reconcile_hover_close_deadline(tree, now, draft_busy);
            }
            if layers.cursor_needs_projection(tree, cursor) {
                repositions.push(id);
            } else if group_ready
                || focus_changed && (!layers.requested_open || layers.close_delay.is_zero())
            {
                self.timed
                    .schedule_deadline(tree, id, control.root, WakeReason::Tooltip, now);
            } else if focus_changed || changed || refresh_geometry && layers.requested_open {
                layers.schedule_hover(&mut self.timed, tree, id, control.root, now, draft_busy);
            }
        }
        for id in repositions {
            self.project(tree, id);
        }
    }

    pub(in crate::runtime) fn sync_tooltip_truncation(
        &mut self,
        tree: &mut UiTree,
        mut text: Option<&mut TextLayoutCache>,
    ) {
        let revision = tree.settled_layout_revision();
        let mut pending = SmallVec::<[_; 4]>::new();
        for &id in &self.anchored_overlays {
            let control = &self.controls[id];
            let Behavior::Layers(layers) = &control.behavior else {
                continue;
            };
            let Some(truncation) = &layers.truncation else {
                continue;
            };
            let Some(trigger) = control
                .part(TRIGGER)
                .and_then(|node| tree.occupant_id(node))
            else {
                continue;
            };
            if truncation.measured.is_none_or(|sample| {
                sample.revision != revision
                    || sample.trigger != trigger
                    || (sample.overflows.is_none() && text.is_some())
            }) {
                pending.push((id, trigger));
            }
        }
        for (id, trigger) in pending {
            // Projecting an earlier tooltip can publish new placement metrics.
            let revision = tree.settled_layout_revision();
            let control = &mut self.controls[id];
            let Behavior::Layers(layers) = &mut control.behavior else {
                continue;
            };
            let Some(truncation) = &mut layers.truncation else {
                continue;
            };
            let overflows = trigger_overflows(tree, trigger.node, text.as_deref_mut());
            let previous = truncation.measured.replace(TruncationSample {
                trigger,
                revision,
                overflows,
            });
            let Some(overflows) = overflows else { continue };
            let changed = previous.is_none_or(|sample| {
                sample.trigger != trigger || sample.overflows != Some(overflows)
            });
            let waiting = if layers.requested_open {
                !layers.presented(tree)
            } else {
                layers.hover.interested() && layers.hover.dwell().is_none()
            };
            if !(changed || overflows && waiting) {
                continue;
            }
            self.project(tree, id);
            let control = &mut self.controls[id];
            let draft_busy = hover_draft_busy(control);
            let (Some(trigger), Some(content)) = (control.part(TRIGGER), control.part(CONTENT))
            else {
                continue;
            };
            let Behavior::Layers(layers) = &mut control.behavior else {
                continue;
            };
            if layers.requested_open || !overflows {
                continue;
            }
            let surface = layers.surface(tree, control.root);
            let hover = &mut layers.hover;
            hover.reconcile_interest(tree, surface, trigger, content, !layers.interactive);
            let now = self.timed.now(tree);
            for entry in hover.pointers.iter_mut() {
                let pointer = &mut entry.metadata;
                if pointer.on_trigger && pointer.dwell.is_none() {
                    pointer.dwell = Some(now.saturating_add(layers.delay));
                }
            }
            if hover.focus.is_some() && !hover.suppressed && !hover.automatic {
                self.timed
                    .schedule_deadline(tree, id, control.root, WakeReason::Tooltip, now);
            } else {
                layers.schedule_hover(&mut self.timed, tree, id, control.root, now, draft_busy);
            }
        }
    }

    pub(super) fn nearest_tooltip(&self, tree: &UiTree, target: NodeId) -> Option<ControlId> {
        std::iter::successors(Some(target), |&node| tree.parent(node)).find_map(|node| {
            self.part_owner(node)
                .filter(|owner| owner.part == TRIGGER)
                .map(|owner| owner.control)
                .into_iter()
                .chain(self.part_decorators(node).iter().copied())
                .find(|&id| self.controls[id].spec.kind == ControlKind::Tooltip)
        })
    }

    pub(in crate::runtime) fn settle_unavailable_hover(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        id: ControlId,
    ) {
        let control = &self.controls[id];
        if let Behavior::Layers(layers) = &control.behavior
            && layers.hover.unavailable_close
            && layers.hover_close_ready(tree, hover_draft_busy(control))
        {
            self.drive_hover(tree, store, id, layers.surface(tree, control.root));
        }
    }

    pub(super) fn drive_hover(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        id: ControlId,
        surface: NodeId,
    ) {
        let now = self.timed.now(tree);
        let control = &self.controls[id];
        let Behavior::Layers(layers) = &control.behavior else {
            return;
        };
        let root = control.root;
        let sibling_blocked = control.spec.kind == ControlKind::Tooltip
            && control
                .decorator_anchor
                .is_some_and(|anchor| self.anchor_has_open_popover(tree, anchor));
        let focus = layers.hover.focus.filter(|stamp| {
            layers.kind != ControlKind::Tooltip
                || tree
                    .focused_for_seat(stamp.seat)
                    .is_some_and(|node| self.nearest_tooltip(tree, node) == Some(id))
        });
        let interested = layers.hover.interested()
            || control
                .part(CONTENT)
                .is_some_and(|content| tree.layers().active_descendant_lock(content));
        let warming = layers.hover.warm.is_some_and(|deadline| deadline > now) || self.timed.iter().copied().chain(
            tree.layers().paint_order_in(surface).filter_map(|layer| self.part_owner(layer.root).map(|owner| owner.control)),
        ).any(|other| {
            let other = &self.controls[other];
            matches!(&other.behavior, Behavior::Layers(peer) if peer.kind == layers.kind
                && (peer.presented(tree) || peer.hover.warm.is_some_and(|deadline| deadline > now)) && peer.warm_group == layers.warm_group)
                && tree.interaction_root(other.root) == surface
                && tree.same_interaction_mount(control.root, other.root)
        });
        let target = control.part(TRIGGER);
        let content = control.part(CONTENT);
        let pointer = layers
            .hover
            .pointers
            .iter()
            .filter(|entry| {
                let pointer = &entry.metadata;
                pointer.on_trigger
                    && (warming || pointer.dwell.is_some_and(|deadline| deadline <= now))
            })
            .last();
        let warm_open = layers.kind == ControlKind::Tooltip
            && focus.is_none()
            && warming
            && pointer
                .and_then(|entry| entry.metadata.dwell)
                .is_some_and(|deadline| deadline > now);
        let ready = focus.is_some() || pointer.is_some();
        let permitted = layers.truncation_allows_presentation(tree, target) == Some(true);
        let draft_busy = hover_draft_busy(control);
        let request_open = interested
            && ready
            && permitted
            && !sibling_blocked
            && !layers.hover.suppressed
            && !layers.hover.automatic
            && !layers.requested_open
            && !draft_busy;
        let (seat, source) = if let Some(stamp) = focus {
            let seat = stamp.seat;
            (seat, tree.active_input_device_for_seat(seat).source())
        } else if let Some(pointer) = pointer {
            (pointer.seat.seat, pointer.contact.1.source())
        } else {
            let seat = layers
                .opening_seat
                .filter(|&stamp| tree.is_seat_stamp_live(stamp))
                .map_or(SeatId::PRIMARY, |stamp| stamp.seat);
            (seat, ChangeSource::Programmatic)
        };
        let reason = ChangeReason::Programmatic;
        if request_open && layers.kind == ControlKind::Tooltip {
            let peers = self.tooltip_group_peers(tree, surface, id);
            for peer in peers {
                self.handoff_tooltip(tree, store, peer, (surface, seat, source), now);
            }
            if !self.tooltip_group_peers(tree, surface, id).is_empty() {
                if let Behavior::Layers(layers) = &mut self.controls[id].behavior {
                    layers.hover.waiting_for_group = true;
                }
                self.project(tree, id);
                return;
            }
        }
        let Behavior::Layers(layers) = &mut self.controls[id].behavior else {
            return;
        };
        layers.hover.waiting_for_group = false;
        for entry in layers.hover.pointers.iter_mut() {
            let pointer = &mut entry.metadata;
            pointer.dwell = pointer.dwell.filter(|&deadline| deadline > now);
        }
        if !interested {
            layers.hover.clear_dwell();
            layers.hover.suppressed = false;
            if !layers.requested_open && !draft_busy {
                layers.hover.automatic = false;
            }
        }
        layers.reconcile_hover_close_deadline(tree, now, draft_busy);
        let can_close = layers.hover_close_ready(tree, draft_busy)
            && layers
                .hover
                .close_deadline
                .is_none_or(|deadline| deadline <= now);
        let close_unavailable = layers.hover.unavailable_close;
        if let Some(target) = target.or(close_unavailable.then_some(root)) {
            if request_open {
                layers.hover.automatic = true;
                layers.hover.warm_open = warm_open;
                let opening = self.write_layer(
                    tree,
                    store,
                    LayerWrite {
                        id,
                        target,
                        surface,
                        seat,
                        source,
                        open: true,
                        dismiss: None,
                        reason,
                        allow_unavailable: false,
                    },
                );
                if opening.is_none()
                    && let Behavior::Layers(layers) = &mut self.controls[id].behavior
                {
                    layers.hover.automatic = false;
                    layers.hover.warm_open = false;
                }
            } else if can_close && let Some(content) = content {
                layers.hover.close_attempted = true;
                if !close_unavailable
                    && let Some(intent) = DismissIntent::new(
                        tree,
                        EditOrigin {
                            target: content,
                            surface,
                            seat,
                            source,
                        },
                        reason,
                    )
                {
                    self.request_layer_close(tree, store, id, target, intent);
                } else if !permitted || layers.hover.unavailable_close {
                    self.write_layer(
                        tree,
                        store,
                        LayerWrite {
                            id,
                            target,
                            surface,
                            seat,
                            source,
                            open: false,
                            dismiss: None,
                            reason,
                            allow_unavailable: close_unavailable,
                        },
                    );
                }
            }
        }
        self.project(tree, id);
    }

    fn tooltip_group_peers(
        &self,
        tree: &UiTree,
        surface: NodeId,
        id: ControlId,
    ) -> SmallVec<[ControlId; 4]> {
        let control = &self.controls[id];
        let Behavior::Layers(layers) = &control.behavior else {
            return SmallVec::new();
        };
        if layers.warm_group.is_empty() {
            return SmallVec::new();
        }
        let same_group = |peer| {
            let other = &self.controls[peer];
            peer != id
                && tree.same_interaction_mount(control.root, other.root)
                && matches!(&other.behavior, Behavior::Layers(other)
                    if other.kind == ControlKind::Tooltip
                        && other.warm_group == layers.warm_group)
        };
        let mut peers = SmallVec::new();
        for peer in tree
            .layers()
            .paint_order_in(surface)
            .filter(|layer| {
                layer.kind == LayerKind::Tooltip
                    && (layer_live(tree, layer.root)
                        || tree.pseudo_state(layer.root).contains(P::EXITING)
                            && tree.animation_running(layer.root))
            })
            .filter_map(|layer| self.part_owner(layer.root).map(|owner| owner.control))
        {
            if same_group(peer) && !peers.contains(&peer) {
                peers.push(peer);
            }
        }
        for &peer in &self.active_edits {
            let peer_control = &self.controls[peer];
            if matches!(&peer_control.behavior, Behavior::Layers(other)
                if other.hover.automatic && !other.requested_open
                    && other.surface(tree, peer_control.root) == surface
                    && hover_draft_busy(peer_control))
                && same_group(peer)
                && !peers.contains(&peer)
            {
                peers.push(peer);
            }
        }
        peers
    }

    fn handoff_tooltip(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        id: ControlId,
        (surface, seat, source): (NodeId, SeatId, ChangeSource),
        now: Duration,
    ) {
        let control = &mut self.controls[id];
        let Some((trigger, content)) = control.part(TRIGGER).zip(control.part(CONTENT)) else {
            return;
        };
        let Behavior::Layers(layers) = &mut control.behavior else {
            return;
        };
        if !layers.hover.automatic || !layers.presented(tree) || layers.hover.close_attempted {
            return;
        }
        let reason = ChangeReason::Programmatic;
        if let Some(intent) = DismissIntent::new(
            tree,
            EditOrigin {
                target: content,
                surface,
                seat,
                source,
            },
            reason,
        ) {
            layers.hover.close_attempted = true;
            self.request_layer_close(tree, store, id, trigger, intent);
            if let Behavior::Layers(layers) = &mut self.controls[id].behavior {
                layers.hover.warm = Some(now.saturating_add(WARM_GRACE));
            }
            self.project(tree, id);
        }
    }
}

pub(super) fn hover_draft_busy(control: &ControlState) -> bool {
    control
        .draft_phase()
        .is_some_and(|phase| phase != crate::DraftPhase::Editing)
}

fn trigger_overflows(
    tree: &UiTree,
    trigger: NodeId,
    text: Option<&mut TextLayoutCache>,
) -> Option<bool> {
    const EPSILON: f32 = 0.01;
    let oversize = |node| {
        tree.content_bounds(node).is_some_and(|bounds| {
            let [_, _, width, height] = tree.layout_metrics(node);
            width > bounds.width + EPSILON || height > bounds.height + EPSILON
        }) || tree
            .scroll_limit(node)
            .iter()
            .any(|limit| limit.abs() > EPSILON)
    };
    if oversize(trigger) {
        return Some(true);
    }
    let mut pending = SmallVec::<[NodeId; 8]>::from_slice(&[trigger]);
    let label = loop {
        let Some(node) = pending.pop() else {
            return Some(false);
        };
        if !tree.eligibility(node).is_painted() {
            continue;
        }
        if tree
            .kind(node)
            .and_then(|kind| kind.text_content())
            .is_some()
        {
            break node;
        }
        pending.extend(tree.children(node).iter().rev().copied());
    };
    if label != trigger && oversize(label) {
        return Some(true);
    }
    let (Some(bounds), Some(style)) = (tree.content_bounds(label), tree.text_style(label)) else {
        return Some(false);
    };
    let text = text?;
    let line_limit = style.max_lines.filter(|_| tree.text_edit(label).is_none());
    let mut constrained_line = false;
    for (index, (range, line)) in text.semantic_lines(tree, label).enumerate() {
        if line_limit.is_some_and(|limit| index >= limit.get() as usize)
            || line.width > bounds.width + EPSILON
        {
            return Some(true);
        }
        constrained_line |= !range.is_empty() && line.width + EPSILON >= bounds.width;
    }
    // Bounded line boxes report the available width. Use actual run advances when
    // alignment or elision can conceal overflow in that width.
    let needs_advances = style.text_overflow != TextOverflow::Clip
        || !style.wrap
        || matches!(style.white_space, WhiteSpace::NoWrap | WhiteSpace::Pre);
    Some(
        constrained_line
            && needs_advances
            && text.semantic_runs(tree, label).is_some_and(|runs| {
                runs.chunk_by(|left, right| left.line == right.line)
                    .any(|line| {
                        let (left, right) = line.iter().fold(
                            (f32::INFINITY, f32::NEG_INFINITY),
                            |(left, right), run| {
                                (
                                    left.min(run.bounds.x),
                                    right.max(run.bounds.x + run.bounds.width),
                                )
                            },
                        );
                        right - left > bounds.width + EPSILON
                    })
            }),
    )
}

pub(super) fn hover_focus(
    tree: &UiTree,
    surface: NodeId,
    trigger: NodeId,
    content: NodeId,
    interactive: bool,
    suppressed_focus: Option<(SeatStamp, u64)>,
) -> Option<SeatStamp> {
    if !tree.window_has_focus(surface) {
        return None;
    }
    tree.focused_seats().find_map(|(seat, node)| {
        let stamp = tree.seat_stamp(seat);
        ((tree.focus_visible_for_seat(seat)
            || tree.focus_cause_for_seat(seat)
                == Some(fret_core::behaviors::FocusCause::Accessibility))
            && within(tree, node, trigger)
            && tree.focus_cause_for_seat(seat) != Some(fret_core::behaviors::FocusCause::Restored)
            && suppressed_focus != Some((stamp, tree.focus_revision_for_seat(seat)))
            || interactive && within(tree, node, content))
        .then_some(stamp)
        .filter(|_| tree.can_interact_for_seat(surface, seat, node, Interaction::Focus))
    })
}

pub(super) fn opposite(side: PlacementSide) -> PlacementSide {
    match side {
        PlacementSide::Above => PlacementSide::Below,
        PlacementSide::Below => PlacementSide::Above,
        PlacementSide::Left => PlacementSide::Right,
        PlacementSide::Right => PlacementSide::Left,
    }
}

fn in_hover_bridge(
    anchor: fret_render::Rect,
    popup: fret_render::Rect,
    side: PlacementSide,
    point: [f32; 2],
) -> bool {
    let (on_axis, cross) = match side {
        PlacementSide::Above => (
            popup.y + popup.height..=anchor.y,
            anchor.x.min(popup.x)..=(anchor.x + anchor.width).max(popup.x + popup.width),
        ),
        PlacementSide::Below => (
            anchor.y + anchor.height..=popup.y,
            anchor.x.min(popup.x)..=(anchor.x + anchor.width).max(popup.x + popup.width),
        ),
        PlacementSide::Left => (
            popup.x + popup.width..=anchor.x,
            anchor.y.min(popup.y)..=(anchor.y + anchor.height).max(popup.y + popup.height),
        ),
        PlacementSide::Right => (
            anchor.x + anchor.width..=popup.x,
            anchor.y.min(popup.y)..=(anchor.y + anchor.height).max(popup.y + popup.height),
        ),
    };
    let axis = usize::from(matches!(side, PlacementSide::Above | PlacementSide::Below));
    on_axis.contains(&point[axis]) && cross.contains(&point[1 - axis])
}
