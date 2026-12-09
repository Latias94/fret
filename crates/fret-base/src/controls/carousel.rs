use std::{
    sync::atomic::{AtomicUsize, Ordering},
    time::Duration,
};

use fret_core::{
    ChangeReason, ChangeSource, FocusMode, InputEvent, KeyCode, NavDirection, NodeId, OccupantId,
    PointerButton, PseudoState as P, SeatId, UiTree, WakeReason,
    behaviors::Interaction,
    input::{GestureId, PointerCapture, PointerLockCursor},
    semantics::{AriaCurrent, LiveRegion, Orientation, SemanticsRole as Role},
};
use fret_data::{
    DataStore, UiValue,
    schema::{PropSpec, PropType},
};

use crate::{
    BaseRuntime, ControlEvent, ControlId, ControlInput, ControlKind, ControlPartSpec,
    ControlPortSpec, ControlProjector, ControlSpec, ControlState, EditKey, EditOrigin,
    PartCardinality as Count, PartId, PortKind,
    controls::Behavior,
    projector::{Projection, activatable, activation},
    registry::{project, schema_parts, value_ports},
    runtime::{PointerContact, RoutedInput, duration_prop, orientation, roving_keys, rtl, within},
};

const SLIDE: PartId = PartId("slide");
const PREVIOUS: PartId = PartId("previous");
const NEXT: PartId = PartId("next");
const DOT: PartId = PartId("dot");
const PARTS: [ControlPartSpec; 4] = [
    ControlPartSpec::new(SLIDE.0, Count::ZeroOrMore),
    ControlPartSpec::new(PREVIOUS.0, Count::ZeroOrOne),
    ControlPartSpec::new(NEXT.0, Count::ZeroOrOne),
    ControlPartSpec::new(DOT.0, Count::ZeroOrMore),
];
const PAGE: ControlPortSpec = ControlPortSpec {
    name: "page",
    default_prop: Some("default-page"),
    ..ControlPortSpec::value(PortKind::Value)
};
const ROOT_ATTRS: &[&str] = &["data-orientation", "data-autoplay", "aria-roledescription"];
const SLIDE_ATTRS: &[&str] = &["data-active", "aria-roledescription"];
const BUTTON_ATTRS: &[&str] = &["data-active", "data-disabled"];

pub(crate) const SPEC: ControlSpec = ControlSpec {
    parts: &PARTS,
    schema_parts: &schema_parts(PARTS),
    ports: &value_ports(PAGE),
    properties: &[
        PAGE.value_properties()[0],
        PAGE.value_properties()[1],
        PropSpec::new("orientation", PropType::Enum(&["horizontal", "vertical"])),
        PropSpec::new("wrap", PropType::Bool),
        PropSpec::new("loop", PropType::Bool),
        PropSpec::new("slides-per-page", PropType::Scalar),
        PropSpec::new("autoplay", PropType::Scalar),
        PropSpec::new("swipe-threshold", PropType::Scalar),
    ],
    projections: &[
        project(None, Role::Group, P::empty(), ROOT_ATTRS),
        project(Some(SLIDE), Role::Group, P::empty(), SLIDE_ATTRS),
        project(Some(PREVIOUS), Role::Button, P::DISABLED, BUTTON_ATTRS),
        project(Some(NEXT), Role::Button, P::DISABLED, BUTTON_ATTRS),
        project(Some(DOT), Role::Button, P::DISABLED, BUTTON_ATTRS),
    ],
    visual_outputs: ROOT_ATTRS,
    ..ControlSpec::leaf("carousel", ControlKind::Carousel)
};

#[derive(Clone, Copy, Debug)]
enum Move {
    Previous,
    Next,
    Page(usize),
    Last,
}

#[derive(Clone, Copy, Debug)]
struct Swipe {
    contact: PointerContact,
    surface: NodeId,
    seat: SeatId,
    gesture: GestureId,
    pressed: OccupantId,
    origin: [f32; 2],
    claim: Option<fret_core::TransactionId>,
}

impl Swipe {
    fn is_live(self, tree: &UiTree, root: NodeId) -> bool {
        self.pressed.is_live_in(tree)
            && tree.interaction_root(root) == self.surface
            && tree.pointer_device_seat(self.contact.0) == self.seat
            && tree.window_has_focus(self.surface)
            && tree.can_interact_for_seat(self.surface, self.seat, root, Interaction::Edit)
    }

    fn has_capture(self, tree: &UiTree, root: NodeId) -> bool {
        let (device, pointer) = self.contact;
        tree.pointer_capture_for_device(device, pointer)
            .is_some_and(|capture| capture.target == self.claim.map_or(self.pressed.node, |_| root))
            && if let Some(claim) = self.claim {
                tree.controller_capture_token_for_device(device, pointer) == Some(claim)
            } else {
                tree.pointer_gesture_for_device(
                    self.surface,
                    device,
                    pointer,
                    PointerButton::Primary,
                ) == Some(self.gesture)
            }
    }
}

#[derive(Debug)]
pub(crate) struct Carousel {
    orientation: Orientation,
    per_page: usize,
    looping: bool,
    autoplay: Duration,
    threshold: f32,
    deadline: Option<Duration>,
    swipe: Option<Swipe>,
    last_page: AtomicUsize,
}

impl Default for Carousel {
    fn default() -> Self {
        Self {
            orientation: Orientation::Horizontal,
            per_page: 1,
            looping: false,
            autoplay: Duration::ZERO,
            threshold: 36.0,
            deadline: None,
            swipe: None,
            last_page: AtomicUsize::new(usize::MAX),
        }
    }
}

impl Carousel {
    pub(crate) fn configure(&mut self, prop: impl Fn(&str) -> UiValue) {
        self.orientation = orientation(&prop("orientation"), Orientation::Horizontal);
        self.per_page = positive(&prop("slides-per-page"));
        self.looping = prop("wrap")
            .as_bool()
            .or_else(|| prop("loop").as_bool())
            .unwrap_or(false);
        let autoplay = duration_prop(&prop("autoplay"), 0);
        if autoplay != self.autoplay {
            self.deadline = None;
            self.autoplay = autoplay;
        }
        self.threshold = prop("swipe-threshold")
            .as_f64()
            .filter(|value| value.is_finite() && *value > 0.0)
            .map_or(36.0, |value| value as f32);
    }

    pub(crate) fn default_value(&self) -> UiValue {
        UiValue::I64(1)
    }

    pub(crate) fn accepts(&self, value: &UiValue) -> bool {
        *value == UiValue::Null || value.as_i64().is_some()
    }

    fn pages(&self, control: &ControlState) -> usize {
        control
            .parts
            .iter()
            .filter(|part| part.owner.part == SLIDE)
            .count()
            .div_ceil(self.per_page)
    }

    fn page(&self, control: &ControlState) -> usize {
        positive(control.accepted_value()).min(self.pages(control))
    }

    fn destination(&self, control: &ControlState, movement: Move) -> Option<usize> {
        let page = self.page(control);
        let last = self.pages(control);
        if last == 0 || !control.writable() {
            return None;
        }
        let next = match movement {
            Move::Previous if page > 1 => page - 1,
            Move::Previous if self.looping => last,
            Move::Next if page < last => page + 1,
            Move::Next if self.looping => 1,
            Move::Last => last,
            Move::Page(next) if (1..=last).contains(&next) => next,
            _ => return None,
        };
        (next != page).then_some(next)
    }

    fn activation(&self, control: &ControlState, target: NodeId) -> Option<Move> {
        let mut dots = 0;
        for part in &control.parts {
            let movement = match part.owner.part {
                PREVIOUS => Move::Previous,
                NEXT => Move::Next,
                DOT => {
                    dots += 1;
                    Move::Page(dots)
                }
                _ => continue,
            };
            if part.node == target {
                return Some(movement);
            }
        }
        None
    }

    pub(crate) fn project(
        &self,
        projector: &ControlProjector,
        tree: &mut UiTree,
        control: &ControlState,
    ) {
        let page = self.page(control);
        let pages = self.pages(control);
        let rotating = self.deadline.is_some();
        let mut root = Projection::default();
        root.attr("aria-roledescription", "carousel");
        root.attr("data-autoplay", if rotating { "running" } else { "paused" });
        root.semantics.orientation = Some(self.orientation);
        projector.project(tree, &SPEC, control.root, None, root);
        let keys = if control.writable() {
            roving_keys(self.orientation)
        } else {
            fret_core::input::ControlKeys::empty()
        };
        tree.set_control_keys(control.root, keys);
        let mut slide = 0;
        let mut dot = 0;
        let mut dot_fallback = None;
        let mut nav_fallback = None;
        let mut hidden_focus_seats: smallvec::SmallVec<[fret_core::SeatId; 2]> =
            smallvec::SmallVec::new();
        let mut disabled_nav_seats: smallvec::SmallVec<[fret_core::SeatId; 2]> =
            smallvec::SmallVec::new();
        for part in &control.parts {
            let node = part.node;
            let part = part.owner.part;
            let mut projection = Projection::default();
            match part {
                SLIDE => {
                    let active = slide / self.per_page + 1 == page;
                    slide += 1;
                    if !active {
                        for (seat, focused) in tree.focused_seats() {
                            if crate::runtime::within(tree, focused, node)
                                && !hidden_focus_seats.contains(&seat)
                            {
                                hidden_focus_seats.push(seat);
                            }
                        }
                    }
                    tree.set_control_hidden(node, !active);
                    projection.active = active;
                    projection.attr("aria-roledescription", "slide");
                    projection.semantics.position_in_set = Some(slide);
                    if tree
                        .authored_semantics(node)
                        .and_then(|s| s.label.as_ref())
                        .is_none()
                    {
                        projection.semantics.label = Some(format!("Slide {slide}").into());
                    }
                }
                PREVIOUS | NEXT | DOT => {
                    let movement = match part {
                        PREVIOUS => Move::Previous,
                        NEXT => Move::Next,
                        _ => {
                            dot += 1;
                            Move::Page(dot)
                        }
                    };
                    let current = part == DOT && page == dot;
                    let enabled = current && control.writable()
                        || self.destination(control, movement).is_some();
                    let hidden = part == DOT && dot > pages;
                    if hidden {
                        for (seat, focused) in tree.focused_seats() {
                            if crate::runtime::within(tree, focused, node)
                                && !hidden_focus_seats.contains(&seat)
                            {
                                hidden_focus_seats.push(seat);
                            }
                        }
                    } else if !enabled && matches!(part, PREVIOUS | NEXT) {
                        for (seat, focused) in tree.focused_seats() {
                            if crate::runtime::within(tree, focused, node)
                                && !disabled_nav_seats.contains(&seat)
                            {
                                disabled_nav_seats.push(seat);
                            }
                        }
                    }
                    tree.set_control_hidden(node, hidden);
                    activation(tree, node, FocusMode::All, keys);
                    projection.pseudo.set(P::DISABLED, !enabled);
                    if current {
                        let mut properties = fret_core::semantics::SemanticsProperties::default();
                        properties.current = Some(AriaCurrent::Page);
                        projection.semantics.properties = Some(std::sync::Arc::new(properties));
                        dot_fallback = Some(node);
                    } else if enabled && !hidden && matches!(part, PREVIOUS | NEXT) {
                        nav_fallback = Some(node);
                    }
                    projection.active = current;
                    projection.semantics.actions = activatable(enabled && !current);
                }
                _ => continue,
            }
            projector.project(tree, &SPEC, node, Some(part), projection);
        }
        if !hidden_focus_seats.is_empty()
            && let Some(target) = dot_fallback.or(nav_fallback).or(Some(control.root))
        {
            let surface = tree.interaction_root(control.root);
            for seat in hidden_focus_seats {
                let _ = tree.set_focus_for_seat(surface, seat, target);
            }
        }
        if !disabled_nav_seats.is_empty()
            && let Some(target) = nav_fallback.or(dot_fallback)
        {
            let surface = tree.interaction_root(control.root);
            for seat in disabled_nav_seats {
                let _ = tree.set_focus_for_seat(surface, seat, target);
            }
        }
        let old_page = self.last_page.swap(page, Ordering::Relaxed);
        if old_page != usize::MAX && old_page != page && page > 0 && !rotating {
            tree.announce(
                tree.interaction_root(control.root),
                format!("Page {page} of {pages}"),
                LiveRegion::Polite,
            );
        }
    }

    fn key(&self, tree: &UiTree, node: NodeId, key: KeyCode) -> Option<Move> {
        use NavDirection::{Down, Left, Right, Up};
        match (self.orientation, key) {
            (_, KeyCode::Home) => Some(Move::Page(1)),
            (_, KeyCode::End) => Some(Move::Last),
            (Orientation::Horizontal, KeyCode::Arrow(dir @ (Left | Right))) => {
                Some(if (dir == Right) ^ rtl(tree, node) {
                    Move::Next
                } else {
                    Move::Previous
                })
            }
            (Orientation::Vertical, KeyCode::Arrow(Down)) => Some(Move::Next),
            (Orientation::Vertical, KeyCode::Arrow(Up)) => Some(Move::Previous),
            _ => None,
        }
    }

    pub(super) fn activate(
        runtime: &mut BaseRuntime,
        tree: &mut UiTree,
        store: &mut DataStore,
        id: ControlId,
        origin: EditOrigin,
    ) -> Option<EditKey> {
        let control = &runtime.controls[id];
        let Behavior::Carousel(carousel) = &control.behavior else {
            return None;
        };
        if !tree.can_interact_for_seat(
            origin.surface,
            origin.seat,
            origin.target,
            Interaction::Activate,
        ) {
            return None;
        }
        let movement = carousel.activation(control, origin.target)?;
        Self::commit(
            runtime,
            tree,
            store,
            id,
            origin,
            movement,
            ChangeReason::TriggerToggle,
        )
    }

    fn commit(
        runtime: &mut BaseRuntime,
        tree: &mut UiTree,
        store: &mut DataStore,
        id: ControlId,
        origin: EditOrigin,
        movement: Move,
        reason: ChangeReason,
    ) -> Option<EditKey> {
        let Behavior::Carousel(carousel) = &runtime.controls[id].behavior else {
            return None;
        };
        let next = carousel.destination(&runtime.controls[id], movement)?;
        if let Behavior::Carousel(carousel) = &mut runtime.controls[id].behavior {
            carousel.deadline = None;
        }
        runtime.handle_with_reason(
            tree,
            store,
            origin.surface,
            ControlInput {
                target: origin.target,
                seat: origin.seat,
                source: origin.source,
                event: ControlEvent::Commit(UiValue::I64(i64::try_from(next).ok()?)),
            },
            reason,
        )
    }

    pub(super) fn route(
        runtime: &mut BaseRuntime,
        id: ControlId,
        input: &mut RoutedInput<'_>,
    ) -> bool {
        let control = &mut runtime.controls[id];
        let root = control.root;
        let viewport = input.target.and_then(|target| {
            control
                .parts
                .iter()
                .find(|part| part.owner.part == SLIDE && within(input.tree, target, part.node))
                .map(|part| part.node)
        });
        let writable = control.writable();
        let Behavior::Carousel(carousel) = &mut control.behavior else {
            return false;
        };
        let horizontal = carousel.orientation == Orientation::Horizontal;
        let mut consumed = false;
        let movement = if let Some(key) = input.key()
            && writable
            && input.tree.can_interact_for_seat(
                input.surface,
                input.event.seat(),
                root,
                Interaction::Edit,
            )
            && input.tree.input_control_key().is_some()
            && !input.composing
            && !input.cleanup_only
        {
            carousel
                .key(input.tree, root, key)
                .map(|movement| (movement, ChangeReason::StepKey))
        } else if writable {
            let (swipe, handled) = carousel.route_swipe(input, root, viewport, horizontal);
            consumed |= handled;
            swipe.map(|distance| {
                let next = (distance < 0.0) ^ (horizontal && rtl(input.tree, root));
                (
                    if next { Move::Next } else { Move::Previous },
                    ChangeReason::Drag,
                )
            })
        } else {
            carousel.cancel_swipe(input.tree, root);
            None
        };
        if carousel.swipe.is_some() {
            runtime.autoplay_carousels.insert(id);
        }
        if let Some((movement, reason)) = movement {
            let origin = EditOrigin {
                target: root,
                surface: input.surface,
                seat: input.seat,
                source: input.source(),
            };
            Self::commit(
                runtime,
                input.tree,
                input.store,
                id,
                origin,
                movement,
                reason,
            );
            consumed = true;
        }
        consumed
    }

    fn route_swipe(
        &mut self,
        input: &mut RoutedInput<'_>,
        root: NodeId,
        viewport: Option<NodeId>,
        horizontal: bool,
    ) -> (Option<f32>, bool) {
        let tree = &mut *input.tree;
        let device = input.pointer_device;
        let axis = usize::from(!horizontal);
        if let Some(swipe) = self.swipe {
            let owns_event = swipe.surface == input.surface && swipe.seat == input.seat;
            let live = swipe.is_live(tree, root);
            if owns_event
                && let InputEvent::PointerUp {
                    id,
                    point,
                    button: PointerButton::Primary,
                } = *input.event
                && swipe.contact == (device, id)
            {
                self.swipe = None;
                let delta = point[axis] - swipe.origin[axis];
                let held = live
                    && !input.cleanup_only
                    && swipe.claim.is_some()
                    && input.capture_token_before == swipe.claim
                    && input
                        .capture_before
                        .is_some_and(|capture| capture.target == root);
                return (
                    (held && delta.is_finite() && delta.abs() >= self.threshold).then_some(delta),
                    held,
                );
            }
            if !live || !swipe.has_capture(tree, root) {
                self.cancel_swipe(tree, root);
            } else if owns_event
                && let InputEvent::PointerMove { id, point, .. } = *input.event
                && swipe.contact == (device, id)
            {
                if swipe.claim.is_some() {
                    return (None, true);
                }
                let along = (point[axis] - swipe.origin[axis]).abs();
                let across = (point[1 - axis] - swipe.origin[1 - axis]).abs();
                let slop = tree.gesture_slop(id);
                if across > slop && across > along {
                    self.swipe = None;
                } else if along > slop
                    && along >= across
                    && tree.capture_controller_edit_pointer_for_device(
                        device,
                        PointerCapture {
                            id,
                            target: root,
                            button: PointerButton::Primary,
                            pointer_lock: false,
                            cancel_on_escape: true,
                        },
                        PointerLockCursor::Visible,
                    )
                {
                    let claim = tree.controller_capture_token_for_device(device, id);
                    self.swipe = Some(Swipe { claim, ..swipe });
                    return (None, true);
                }
            }
        }
        if self.swipe.is_none()
            && !input.cleanup_only
            && viewport.is_some()
            && let InputEvent::PointerDown {
                id,
                point,
                button: PointerButton::Primary,
            } = *input.event
            && point.into_iter().all(f32::is_finite)
            && let Some(target) = input
                .target
                .filter(|target| !tree.swipe_press_reserved(*target, root))
            && let Some(pressed) = tree.occupant_id(target)
            && let Some(gesture) =
                tree.pointer_gesture_for_device(input.surface, device, id, PointerButton::Primary)
        {
            self.swipe = Some(Swipe {
                contact: (device, id),
                surface: input.surface,
                seat: input.seat,
                gesture,
                pressed,
                origin: point,
                claim: None,
            });
        }
        (None, false)
    }

    fn cancel_swipe(&mut self, tree: &mut UiTree, root: NodeId) {
        if let Some(swipe) = self.swipe.take()
            && let Some(claim) = swipe.claim
        {
            let (device, pointer) = swipe.contact;
            if tree.controller_capture_token_for_device(device, pointer) == Some(claim) {
                let _ = tree.release_pointer_capture_for_device(device, pointer, root);
            }
        }
    }

    pub(super) fn cancel_swipes_for_seat(runtime: &mut BaseRuntime, input: &mut RoutedInput<'_>) {
        let InputEvent::Cancel { seat, .. } = *input.event else {
            return;
        };
        for &id in &runtime.autoplay_carousels {
            let control = &mut runtime.controls[id];
            if let Behavior::Carousel(carousel) = &mut control.behavior
                && carousel
                    .swipe
                    .is_some_and(|swipe| (swipe.surface, swipe.seat) == (input.surface, seat))
            {
                carousel.cancel_swipe(input.tree, control.root);
            }
        }
    }

    pub(super) fn sync_timer(runtime: &mut BaseRuntime, tree: &UiTree, id: ControlId) -> bool {
        let control = &runtime.controls[id];
        let root = control.root;
        let surface = tree.interaction_root(root);
        let Behavior::Carousel(carousel) = &control.behavior else {
            return false;
        };
        let running = !carousel.autoplay.is_zero()
            && !tree.reduced_motion()
            && carousel.swipe.is_none()
            && !control.waiting_for_receipt()
            && tree.window_has_focus(surface)
            && !tree
                .pseudo_state(root)
                .intersects(P::HOVERED | P::FOCUS_WITHIN)
            && tree.can_interact_in(surface, root, Interaction::Edit)
            && carousel.destination(control, Move::Next).is_some();
        let now = runtime.timed.now(tree);
        let Behavior::Carousel(carousel) = &mut runtime.controls[id].behavior else {
            return false;
        };
        let before = carousel.deadline.is_some();
        if running {
            let deadline = *carousel
                .deadline
                .get_or_insert_with(|| now.saturating_add(carousel.autoplay));
            if !runtime
                .timed
                .schedule_deadline(tree, id, root, WakeReason::Controller, deadline)
            {
                carousel.deadline = None;
            }
        } else {
            carousel.deadline = None;
            runtime.timed.remove(&id);
        }
        before != carousel.deadline.is_some()
    }

    pub(super) fn refresh_timers(runtime: &mut BaseRuntime, tree: &mut UiTree) {
        let ids: smallvec::SmallVec<[_; 4]> = runtime.autoplay_carousels.iter().copied().collect();
        for id in ids {
            let control = &mut runtime.controls[id];
            if let Behavior::Carousel(carousel) = &mut control.behavior {
                let root = control.root;
                if carousel.swipe.is_some_and(|swipe| {
                    !swipe.is_live(tree, root) || !swipe.has_capture(tree, root)
                }) {
                    carousel.cancel_swipe(tree, root);
                }
                if !carousel.autoplay() {
                    runtime.autoplay_carousels.remove(&id);
                }
            }
            if Self::sync_timer(runtime, tree, id) {
                runtime.project(tree, id);
            }
        }
    }

    pub(super) fn autoplay(&self) -> bool {
        // The timer refresh also reconciles swipes when an event has no carousel target.
        !self.autoplay.is_zero() || self.swipe.is_some()
    }

    pub(super) fn rebase(&mut self, old: Duration, now: Duration) {
        self.deadline = self
            .deadline
            .map(|deadline| now.saturating_add(deadline.saturating_sub(old)));
    }

    pub(crate) fn advance(
        runtime: &mut BaseRuntime,
        tree: &mut UiTree,
        store: &mut DataStore,
        id: ControlId,
        _elapsed: Duration,
    ) {
        let control = &runtime.controls[id];
        let Behavior::Carousel(carousel) = &control.behavior else {
            return;
        };
        if !carousel
            .deadline
            .is_some_and(|deadline| deadline <= runtime.timed.now(tree))
        {
            return;
        }
        let root = control.root;
        let origin = EditOrigin {
            target: root,
            surface: tree.interaction_root(root),
            seat: SeatId::PRIMARY,
            source: ChangeSource::Programmatic,
        };
        Self::commit(
            runtime,
            tree,
            store,
            id,
            origin,
            Move::Next,
            ChangeReason::Programmatic,
        );
        Self::sync_timer(runtime, tree, id);
    }
}

fn positive(value: &UiValue) -> usize {
    value
        .as_i64()
        .and_then(|value| usize::try_from(value).ok())
        .unwrap_or(1)
        .max(1)
}
