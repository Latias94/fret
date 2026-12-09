use fret_core::{
    WakeReason,
    input::SafeCorridor,
    text::{TextLayoutCache, TextOverflow, WhiteSpace},
};

use crate::runtime::{PointerContact, timers::TimedControls};

use super::*;

pub(super) const WARM_GRACE: Duration = Duration::from_millis(400);

pub(super) const PATIENT_CLICK: Duration = Duration::from_millis(500);

const HOVER_JITTER: f32 = 5.0;

#[derive(Debug, Clone, Copy)]
struct HoverPointer {
    contact: PointerContact,
    point: [f32; 2],
    origin: [f32; 2],
    follow_point: Option<[f32; 2]>,
    dwell: Option<Duration>,
    on_trigger: bool,
    on_content: bool,
    corridor: Option<HoverCorridor>,
    toward_trigger: bool,
}

impl HoverPointer {
    fn holds(self) -> bool {
        self.on_trigger || self.on_content || self.corridor.is_some()
    }
}

#[derive(Debug, Clone, Copy)]
struct HoverCorridor {
    geometry: SafeCorridor,
    sampled_at: Duration,
}

impl HoverCorridor {
    fn sample(&mut self, now: Duration) -> bool {
        self.geometry
            .tick(now.saturating_sub(self.sampled_at).as_secs_f32());
        self.sampled_at = now;
        self.geometry.is_active()
    }

    fn deadline(self) -> Duration {
        self.sampled_at
            .saturating_add(Duration::from_secs_f32(self.geometry.remaining_seconds()))
    }
}

#[derive(Debug, Default)]
pub(super) struct Hover {
    pointers: SmallVec<[HoverPointer; 2]>,
    pub(super) focus: Option<SeatId>,
    pub(super) suppressed_focus: Option<(SeatId, u64)>,
    pub(super) warm: Option<Duration>,
    pub(super) warm_open: bool,
    pub(super) patient_after: Option<Duration>,
    pub(super) automatic: bool,
    pub(super) suppressed: bool,
    pub(super) close_attempted: bool,
}

impl Hover {
    pub(super) fn interested(&self) -> bool {
        self.focus.is_some() || !self.pointers.is_empty()
    }

    pub(super) fn follow_point(&self) -> Option<[f32; 2]> {
        self.pointers
            .iter()
            .rev()
            .find_map(|pointer| pointer.follow_point)
    }

    pub(super) fn clear_dwell(&mut self) {
        for pointer in &mut self.pointers {
            pointer.dwell = None;
        }
    }

    fn dwell(&self) -> Option<Duration> {
        self.pointers
            .iter()
            .filter_map(|pointer| pointer.dwell)
            .min()
    }

    pub(super) fn sample(&mut self, now: Duration) {
        self.warm = self.warm.filter(|&deadline| deadline > now);
        self.pointers.retain_mut(|pointer| {
            if let Some(mut corridor) = pointer.corridor {
                pointer.corridor = corridor.sample(now).then_some(corridor);
            }
            pointer.holds()
        });
    }

    fn rebase(&mut self, previous: Duration, now: Duration) {
        self.sample(previous);
        let rebase = |deadline: Duration| now.saturating_add(deadline.saturating_sub(previous));
        self.warm = self.warm.map(rebase);
        for pointer in &mut self.pointers {
            pointer.dwell = pointer.dwell.map(rebase);
            if let Some(corridor) = &mut pointer.corridor {
                corridor.sampled_at = now;
            }
        }
    }

    pub(super) fn reconcile_pointers(
        &mut self,
        tree: &UiTree,
        surface: NodeId,
        trigger: NodeId,
        content: NodeId,
        passthrough: bool,
    ) -> bool {
        if !tree.window_has_focus(surface) {
            let changed = !self.pointers.is_empty();
            self.pointers.clear();
            return changed;
        }
        let previous_count = self.pointers.len();
        let mut changed = false;
        self.pointers.retain_mut(|pointer| {
            let (device, id) = pointer.contact;
            let seat = tree.pointer_device_seat(device);
            if !tree.pointer_hover_eligible_for_device(device, id)
                || !tree.can_interact_for_seat(surface, seat, trigger, Interaction::Pointer)
            {
                return false;
            }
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
        changed || self.pointers.len() != previous_count
    }

    pub(super) fn update_pointer(
        &mut self,
        input: &RoutedInput<'_>,
        targets: (NodeId, NodeId),
        nearest: bool,
        passthrough: bool,
        open: bool,
        (now, delay): (Duration, Duration),
    ) {
        let device = input.pointer_device;
        let (id, point) = match *input.event {
            InputEvent::PointerMove { id, point, .. } => (id, point),
            InputEvent::PointerLeave { id } | InputEvent::PointerCancel { id } => {
                self.pointers
                    .retain(|pointer| pointer.contact != (device, id));
                return;
            }
            InputEvent::WindowFocus(false) => {
                self.pointers.clear();
                return;
            }
            _ => return,
        };
        let contact = (device, id);
        if !input.tree.pointer_hover_eligible_for_device(device, id) {
            self.pointers.retain(|pointer| pointer.contact != contact);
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
        let previous = self
            .pointers
            .iter()
            .position(|pointer| pointer.contact == contact)
            .map(|index| self.pointers.remove(index));
        let toward_trigger = previous.is_some_and(|pointer| {
            pointer.on_content || pointer.toward_trigger && !pointer.on_trigger
        });
        let corridor = if open && !on_trigger && !on_content {
            previous.and_then(|pointer| {
                let anchor = input.tree.overlay_anchor_bounds(input.surface, trigger)?;
                let popup = input.tree.overlay_anchor_bounds(input.surface, content)?;
                let placed = input.tree.layer_placement(content)?.side;
                let (bounds, side) = if toward_trigger {
                    (anchor, opposite(placed))
                } else {
                    (popup, placed)
                };
                let mut corridor = pointer.corridor.or_else(|| {
                    (pointer.on_trigger || pointer.on_content).then(|| HoverCorridor {
                        geometry: SafeCorridor::new(pointer.point),
                        sampled_at: now,
                    })
                })?;
                (corridor
                    .geometry
                    .advance(bounds, Some(side), pointer.point, point)
                    || corridor.geometry.is_active()
                        && in_hover_bridge(anchor, popup, placed, point))
                .then_some(corridor)
            })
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
            self.pointers.push(HoverPointer {
                contact,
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
        let waiting_to_open = !self.requested_open && !draft_busy && !hover.suppressed;
        let deadline = [
            self.hover_close_ready(tree, draft_busy).then_some(now),
            hover.dwell().filter(|_| waiting_to_open),
            hover.warm.filter(|&deadline| deadline > now),
        ]
        .into_iter()
        .flatten()
        .chain(
            hover
                .pointers
                .iter()
                .filter_map(|pointer| pointer.corridor.map(HoverCorridor::deadline)),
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
            && (self.presented(tree)
                || self.truncation_allows_presentation(tree, self.trigger.map(|id| id.node))
                    == Some(false))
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
    pub(in crate::runtime) fn rebase_layer_deadlines(
        &mut self,
        tree: &UiTree,
        previous: Duration,
        now: Duration,
    ) {
        for &id in &self.anchored_overlays {
            if let Some(control) = self.controls.get_mut(id)
                && let Behavior::Layers(layers) = &mut control.behavior
            {
                layers.hover.patient_after = layers
                    .hover
                    .patient_after
                    .filter(|&deadline| deadline > previous)
                    .map(|deadline| now.saturating_add(deadline - previous));
            }
        }
        let active: SmallVec<[_; 4]> = self.timed.iter().copied().collect();
        for id in active {
            let control = &mut self.controls[id];
            let draft_busy = hover_draft_busy(control);
            if let Behavior::Layers(layers) = &mut control.behavior
                && layers.hover_kind()
            {
                layers.hover.rebase(previous, now);
                layers.schedule_hover(&mut self.timed, tree, id, control.root, now, draft_busy);
            }
        }
    }

    pub(in crate::runtime) fn reconcile_pending_layer_hover(&mut self, tree: &mut UiTree) {
        if !self.anchored_overlays.is_empty() && tree.has_pending_pointer_hover() {
            tree.reconcile_active_pointer_hover();
            self.sync_layer_hover_pointers(tree, None);
        }
    }

    pub(super) fn sync_layer_hover_pointers(&mut self, tree: &UiTree, surface: Option<NodeId>) {
        for &id in &self.anchored_overlays {
            let Some(control) = self.controls.get_mut(id) else {
                continue;
            };
            let (Some(trigger), Some(content)) = (control.part(TRIGGER), control.part(CONTENT))
            else {
                continue;
            };
            let draft_busy = hover_draft_busy(control);
            let Behavior::Layers(layers) = &mut control.behavior else {
                continue;
            };
            let owner = layers.surface(tree, control.root);
            if surface.is_none_or(|surface| surface == owner) && layers.hover_kind() {
                let changed = layers.hover.reconcile_pointers(
                    tree,
                    owner,
                    trigger,
                    content,
                    !layers.interactive,
                );
                if changed || layers.requested_open {
                    let now = self.timed.now(tree);
                    layers.schedule_hover(&mut self.timed, tree, id, control.root, now, draft_busy);
                }
            }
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
            hover.reconcile_pointers(tree, surface, trigger, content, !layers.interactive);
            let now = self.timed.now(tree);
            for pointer in &mut hover.pointers {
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
        let sibling_blocked = control.spec.kind == ControlKind::Tooltip
            && control
                .decorator_anchor
                .is_some_and(|anchor| self.anchor_has_open_popover(tree, anchor));
        let focus = layers.hover.focus.filter(|&seat| {
            layers.kind != ControlKind::Tooltip
                || tree
                    .focused_for_seat(seat)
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
        let pointer = layers.hover.pointers.iter().rev().find(|pointer| {
            pointer.on_trigger && (warming || pointer.dwell.is_some_and(|deadline| deadline <= now))
        });
        let warm_open = layers.kind == ControlKind::Tooltip
            && focus.is_none()
            && warming
            && pointer
                .and_then(|pointer| pointer.dwell)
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
        let can_close = layers.hover_close_ready(tree, draft_busy);
        let (seat, source) = if let Some(seat) = focus {
            (seat, tree.active_input_device_for_seat(seat).source())
        } else if let Some(pointer) = pointer {
            let (device, pointer) = pointer.contact;
            (tree.pointer_device_seat(device), pointer.source())
        } else {
            let seat = layers
                .opening_seat
                .filter(|&stamp| tree.is_seat_stamp_live(stamp))
                .map_or(SeatId::PRIMARY, |stamp| stamp.seat);
            (seat, ChangeSource::Programmatic)
        };
        let Behavior::Layers(layers) = &mut self.controls[id].behavior else {
            return;
        };
        for pointer in &mut layers.hover.pointers {
            pointer.dwell = pointer.dwell.filter(|&deadline| deadline > now);
        }
        if !interested {
            layers.hover.clear_dwell();
            layers.hover.suppressed = false;
            if !layers.requested_open && !draft_busy {
                layers.hover.automatic = false;
            }
        } else {
            layers.hover.close_attempted = false;
        }
        let reason = ChangeReason::Programmatic;
        if let Some(target) = target {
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
                    self.request_layer_close(tree, store, id, target, intent);
                } else if !permitted {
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
                        },
                    );
                }
            }
        }
        self.project(tree, id);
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
    suppressed_focus: Option<(SeatId, u64)>,
) -> Option<SeatId> {
    if !tree.window_has_focus(surface) {
        return None;
    }
    tree.focused_seats().find_map(|(seat, node)| {
        (tree.focus_visible_for_seat(seat)
            && within(tree, node, trigger)
            && tree.focus_cause_for_seat(seat) != Some(fret_core::behaviors::FocusCause::Restored)
            && suppressed_focus != Some((seat, tree.focus_revision_for_seat(seat)))
            || interactive && within(tree, node, content))
        .then_some(seat)
        .filter(|&seat| tree.can_interact_for_seat(surface, seat, node, Interaction::Focus))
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
