use fret_core::{
    ChangeSource, EditMode, InputEvent, NavDirection, NodeId, PointerId, SeatId, UiTree,
    behaviors::Interaction,
    input::{
        DispatchOptions, HitFilter, InputResponse, KeyCode, PointerButton, PointerCapture,
        PointerLockCursor,
    },
    semantics::{SemanticActionRequest, SemanticsActions, SemanticsFlags},
};
use fret_data::{DataStore, UiValue};

use super::BaseRuntime;
use crate::{
    ControlId, ControlKind, DraftPhase, EditKey, WriteIssue, WriteRejection,
    controls::{
        Behavior,
        drag_number::{committed_text, scalar},
    },
    registry::{CLOSE, DECREASE, HANDLE, INCREASE, INPUT},
    write::Scrub,
};

#[derive(Debug)]
pub struct ControlInput {
    pub target: NodeId,
    pub source: ChangeSource,
    pub seat: SeatId,
    pub event: ControlEvent,
}

/// Host-neutral operations for a routed control, including synthetic or accessibility input.
#[derive(Debug)]
pub enum ControlEvent {
    Activate,
    Begin,
    Preview(UiValue),
    Commit(UiValue),
    Cancel,
}

/// State Base needs from immediately before a host dispatches an input event.
#[derive(Debug, Clone, Copy)]
pub struct ControlInputSnapshot {
    focus: Option<NodeId>,
    composing: bool,
    capture: Option<PointerCapture>,
    scrub_release: Option<NodeId>,
    action_start: usize,
}

pub(super) struct RoutedInput<'a> {
    pub tree: &'a mut UiTree,
    pub store: &'a mut DataStore,
    pub surface: NodeId,
    pub event: &'a InputEvent,
    pub before: Option<NodeId>,
    pub target: Option<NodeId>,
    pub composing: bool,
    pub confirmed_field_edit: bool,
    pub capture_before: Option<PointerCapture>,
}

impl RoutedInput<'_> {
    pub fn key(&self) -> Option<KeyCode> {
        match self.event {
            InputEvent::KeyDown { stroke, .. } => Some(stroke.key.clone()),
            InputEvent::Navigate { direction, .. } => Some(KeyCode::Arrow(*direction)),
            _ => None,
        }
    }

    pub fn source(&self) -> ChangeSource {
        input_source(self.tree, self.event)
    }
}

fn input_source(tree: &UiTree, event: &InputEvent) -> ChangeSource {
    match event {
        InputEvent::TextCommit(_) | InputEvent::ImePreedit { .. } => ChangeSource::Keyboard,
        _ => event.pointer_id().map_or_else(
            || tree.active_input_device_for_seat(event.seat()).source(),
            PointerId::source,
        ),
    }
}

impl BaseRuntime {
    pub fn capture_input(&self, tree: &UiTree, event: &InputEvent) -> ControlInputSnapshot {
        let focus = tree.focused_for_seat(event.seat());
        ControlInputSnapshot {
            focus,
            action_start: tree.pending_actions().len(),
            composing: focus.is_some_and(|node| tree.marked_range_utf16(node).is_some()),
            capture: match *event {
                InputEvent::PointerDown { id, .. }
                | InputEvent::PointerUp { id, .. }
                | InputEvent::PointerMove { id, .. }
                | InputEvent::PointerCancel { id }
                | InputEvent::PointerLeave { id } => tree.pointer_capture(id),
                _ => None,
            },
            scrub_release: match *event {
                InputEvent::PointerUp {
                    id,
                    button: PointerButton::Primary,
                    ..
                } => self.captured_scrub(tree, id),
                _ => None,
            },
        }
    }

    pub fn handle(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        surface: NodeId,
        input: ControlInput,
    ) -> Option<EditKey> {
        if !self.owns(tree, store) {
            return None;
        }
        let (id, target) = self.target(tree, input.target)?;
        let control = &self.controls[id];
        if matches!(input.event, ControlEvent::Cancel) {
            let key = control.edit_key().filter(|key| key.seat == input.seat)?;
            self.cancel(tree, id, false);
            self.project(tree, id);
            return Some(key);
        }
        if matches!(input.event, ControlEvent::Activate)
            && tree.can_interact_for_seat(surface, input.seat, target, Interaction::Activate)
            && !control
                .part(INPUT)
                .is_some_and(|node| tree.marked_range_utf16(node).is_some())
        {
            let seat = input.seat;
            let source = input.source;
            match control.behavior {
                Behavior::Tabs(_)
                    if self
                        .part_owner(target)
                        .is_some_and(|part| part.part == CLOSE) =>
                {
                    return self.request_tab_close(tree, surface, id, target, seat, source);
                }
                Behavior::DragNumber(ref number) => {
                    let steps = match self.part_owner(target)?.part {
                        DECREASE => -1.0,
                        INCREASE => 1.0,
                        _ => return None,
                    };
                    if control.draft.is_some() {
                        return None;
                    }
                    let value = number.step_value(&control.accepted, steps)?;
                    return self.handle(
                        tree,
                        store,
                        surface,
                        ControlInput {
                            event: ControlEvent::Commit(value),
                            ..input
                        },
                    );
                }
                Behavior::Choices(_) => {
                    return self.activate_choices(tree, store, surface, id, target, seat, source);
                }
                Behavior::Form(_) => {
                    return self.activate_form(tree, store, surface, id, target, seat, source);
                }
                Behavior::Collection(_) => {
                    return self
                        .activate_collection(tree, store, surface, id, target, seat, source);
                }
                Behavior::Disclosure(_) => {
                    return self
                        .activate_disclosure(tree, store, surface, id, target, seat, source);
                }
                Behavior::Menus(_) => {
                    return self.activate_menus(tree, store, surface, id, target, seat, source);
                }
                Behavior::Layers(_) => {
                    return self.activate_layers(tree, store, surface, id, target, seat, source);
                }
                Behavior::Feedback(_) => {
                    return self.activate_feedback(tree, store, surface, id, target, seat, source);
                }
                Behavior::TreeView(_) => {
                    return self.activate_tree_view(tree, store, surface, id, target, seat, source);
                }
                _ => {}
            }
        }
        control.spec.value_port()?;
        if !control.writable()
            || control.port.is_secret(store)
            || control.spec.kind == ControlKind::Field
                && (self.text_field_at(target) != Some(id)
                    || tree.semantic_flags(target).contains(SemanticsFlags::SECRET))
            || !tree.can_interact_for_seat(surface, input.seat, target, Interaction::Edit)
            || control
                .part(INPUT)
                .is_some_and(|node| tree.marked_range_utf16(node).is_some())
        {
            return None;
        }
        let (value, submit) = match input.event {
            ControlEvent::Activate => (
                Some(
                    control
                        .behavior
                        .activation(target, control.displayed_value())?,
                ),
                true,
            ),
            ControlEvent::Commit(value) => (Some(value), true),
            ControlEvent::Preview(value) => (Some(value), false),
            ControlEvent::Begin => (None, false),
            ControlEvent::Cancel => return None,
        };
        if value
            .as_ref()
            .is_some_and(|value| !control.behavior.accepts(value))
        {
            return None;
        }
        let key = self.begin(tree, id, target, surface, input.seat, input.source)?;
        if let Some(value) = value
            && let Some(draft) = self.controls[id].draft.as_mut()
        {
            draft.set_absolute(value);
        }
        if submit {
            self.submit(tree, store, id)
        } else {
            self.start_host_edit(tree, store, id, false);
            self.project(tree, id);
            Some(key)
        }
    }

    /// Routes input through the core before handling activation, roving focus and numeric edits.
    pub fn dispatch(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        surface: NodeId,
        event: impl Into<fret_core::input::InputSample>,
        options: DispatchOptions<'_>,
    ) -> InputResponse {
        let sample = event.into();
        let event = &sample.event;
        let snapshot = self.capture_input(tree, event);
        if sample.origin != fret_core::input::InputOrigin::TouchEmulated
            && let Some(response) =
                self.pre_dispatch(tree, store, surface, event, options, snapshot)
        {
            return response;
        }
        let mut response = tree.dispatch(surface, sample.clone(), options);
        self.route_input_with_hit_filter(
            tree,
            store,
            surface,
            event,
            snapshot,
            &mut response,
            options.hit_filter,
        );
        response
    }

    /// Handles input that Base must consume before dispatch to the tree or other controllers.
    /// When this returns a response, skip dispatch and [`Self::route_input`] for the event.
    pub fn pre_dispatch(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        surface: NodeId,
        event: &InputEvent,
        options: DispatchOptions<'_>,
        snapshot: ControlInputSnapshot,
    ) -> Option<InputResponse> {
        if !self.owns(tree, store) {
            return None;
        }
        if matches!(
            event,
            InputEvent::TextCommit(_) | InputEvent::ImePreedit { .. }
        ) && let Some((id, node)) = snapshot.focus.and_then(|node| self.number_input(node))
            && self.controls[id].writable()
            && !self.controls[id].waiting_for_receipt()
            && !tree.is_text_editing(node)
        {
            tree.set_text_editing(node, true);
        }
        if let Some(response) = self.number_wheel(tree, store, surface, event, options) {
            return Some(response);
        }
        if snapshot.composing
            && let InputEvent::PointerDown { point, .. } = *event
            && let Some((id, _)) = tree
                .hit_test_with(surface, point, options.hit_filter)
                .and_then(|target| self.target(tree, target))
            && snapshot
                .focus
                .and_then(|node| self.number_input(node))
                .is_some_and(|(editor_id, _)| editor_id == id)
        {
            return Some(InputResponse {
                consumed: true,
                target: snapshot.focus,
                ..Default::default()
            });
        }
        None
    }

    /// Handles the result of an event already dispatched through the tree by a host.
    /// Call this once per event using the snapshot from [`Self::capture_input`].
    #[allow(clippy::too_many_arguments)]
    pub fn route_input(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        surface: NodeId,
        event: &InputEvent,
        snapshot: ControlInputSnapshot,
        response: &mut InputResponse,
    ) {
        self.route_input_with_hit_filter(tree, store, surface, event, snapshot, response, None);
    }

    #[allow(clippy::too_many_arguments)]
    fn route_input_with_hit_filter(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        surface: NodeId,
        event: &InputEvent,
        snapshot: ControlInputSnapshot,
        response: &mut InputResponse,
        filter: Option<&HitFilter<'_>>,
    ) {
        if response.ime_owned || response.suppressed || !self.owns(tree, store) {
            return;
        }
        self.hover_switch_menu(tree, store, surface, event, filter);
        let seat = event.seat();
        let ControlInputSnapshot {
            focus: before,
            composing,
            capture: capture_before,
            scrub_release,
            action_start,
        } = snapshot;
        if matches!(event, InputEvent::PointerUp { .. }) {
            self.emit_tree_drop(tree, surface, seat, action_start);
        }
        let editor = before.and_then(|node| self.number_input(node));
        let source = input_source(tree, event);
        let confirm = matches!(event, InputEvent::KeyDown { stroke, repeat: false } if matches!(stroke.key, KeyCode::Enter | KeyCode::NumpadEnter) && !stroke.modifiers.shortcut());
        let escape = matches!(event, InputEvent::Cancel { .. })
            || matches!(event, InputEvent::KeyDown { stroke, repeat: false } if stroke.key == KeyCode::Escape && !stroke.modifiers.shortcut());
        let mut confirmed_field_edit = false;
        if let Some((id, node)) = editor {
            if !composing
                && escape
                && self.controls[id]
                    .edit_key()
                    .is_some_and(|key| key.seat == seat)
            {
                self.cancel(tree, id, false);
                self.project(tree, id);
                response.consumed = true;
            } else if !composing && confirm && seat == SeatId::PRIMARY {
                confirmed_field_edit = self.update_number_text(tree, store, surface, node, true);
                response.consumed |= confirmed_field_edit;
            } else if seat == SeatId::PRIMARY
                && tree.marked_range_utf16(node).is_none()
                && response.target == Some(node)
                && (matches!(event, InputEvent::TextCommit(_))
                    || (!composing
                        && matches!(event, InputEvent::KeyDown { .. })
                        && tree.is_text_editing(node)))
            {
                let _ = self.update_number_text(tree, store, surface, node, false);
            }
        }
        if let InputEvent::PointerUp {
            id,
            button: PointerButton::Primary,
            ..
        } = *event
        {
            response.consumed |= self.finish_scrub(
                tree,
                store,
                id,
                scrub_release.is_some_and(|target| response.target == Some(target)),
            );
        } else {
            response.consumed |= self.route_pointer(tree, store, surface, event, response.target);
        }
        let mut input = RoutedInput {
            tree,
            store,
            surface,
            event,
            before,
            target: response.target,
            composing,
            confirmed_field_edit,
            capture_before,
        };
        let text_edit = self.route_text_field(&mut input);
        input.confirmed_field_edit |= text_edit;
        let routed = text_edit
            | self.route_tabs_close(&mut input)
            | self.route_number_key(&mut input)
            | self.route_choices(&mut input)
            | self.route_form(&mut input)
            | self.route_range(&mut input)
            | self.route_collection(&mut input)
            | self.route_disclosure(&mut input)
            | self.route_menus(&mut input)
            | self.route_layers(&mut input)
            | self.route_feedback(&mut input)
            | self.route_tree_view(&mut input);
        let confirmed_field_edit = input.confirmed_field_edit;
        response.consumed |= routed;
        if let Some(target) = tree.input_control_key() {
            let key = match event {
                InputEvent::KeyDown { stroke, .. } => Some(stroke.key.clone()),
                InputEvent::Navigate { direction, .. } => Some(KeyCode::Arrow(*direction)),
                _ => None,
            };
            if let Some(key) = key
                && let Some((id, header)) = self.target(tree, target)
                && let Behavior::Tabs(tabs) = &self.controls[id].behavior
                && let Some(next) = tabs.navigate(tree, surface, seat, header, &key)
            {
                let automatic = tabs.automatic;
                if tree.set_focus_for_seat(surface, seat, next) {
                    if let Behavior::Tabs(tabs) = &mut self.controls[id].behavior {
                        tabs.roving = Some(next);
                    }
                    self.project(tree, id);
                    if automatic {
                        self.handle(
                            tree,
                            store,
                            surface,
                            ControlInput {
                                target: next,
                                source,
                                seat,
                                event: ControlEvent::Activate,
                            },
                        );
                    }
                }
                response.consumed = true;
            }
        }
        if !composing
            && !confirmed_field_edit
            && !routed
            && let Some(target) = tree.input_activation()
        {
            response.consumed |= self
                .handle(
                    tree,
                    store,
                    surface,
                    ControlInput {
                        target,
                        source,
                        seat,
                        event: ControlEvent::Activate,
                    },
                )
                .is_some();
        }
        let attempts: smallvec::SmallVec<[_; 4]> = tree.take_matching_dismiss_attempts(|attempt| {
            self.part_owner(attempt.root).is_some_and(|owner| {
                matches!(
                    self.controls[owner.control].behavior,
                    Behavior::Menus(_) | Behavior::Layers(_)
                )
            })
        });
        for attempt in attempts {
            response.consumed |= self.dismiss_attempt(tree, store, attempt);
        }
        self.settle_logical_focus(tree);
    }

    /// Whether a layer dismissal must be routed through its Base value port.
    pub fn manages_dismissal(&self, root: NodeId) -> bool {
        self.part_owner(root).is_some_and(|owner| {
            matches!(
                self.controls[owner.control].behavior,
                Behavior::Menus(_) | Behavior::Layers(_)
            )
        })
    }

    /// Processes a dismissal request dequeued by an embedding host.
    pub fn dismiss_attempt(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        attempt: fret_core::behaviors::DismissAttempt,
    ) -> bool {
        if !self.owns(tree, store) {
            return false;
        }
        let Some(owner) = self.part_owner(attempt.root) else {
            return false;
        };
        self.dismiss_menus(tree, store, owner.control, attempt)
            || self.dismiss_layers(tree, store, owner.control, attempt)
    }

    pub fn dispatch_semantic(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        surface: NodeId,
        seat: SeatId,
        request: SemanticActionRequest,
    ) -> Option<EditKey> {
        let target = request.target;
        if request.semantics_id != tree.semantics_id(target)
            || !tree.semantic_action_allowed(surface, target, request.action)
        {
            return None;
        }
        if matches!(
            request.action,
            SemanticsActions::EXPAND | SemanticsActions::COLLAPSE
        ) && let Some((id, _)) = self.target(tree, target)
            && matches!(self.controls[id].behavior, Behavior::TreeView(_))
        {
            return self.semantic_tree_view(tree, store, surface, seat, request);
        }
        let event = match request.action {
            SemanticsActions::ACTIVATE | SemanticsActions::EXPAND | SemanticsActions::COLLAPSE => {
                ControlEvent::Activate
            }
            SemanticsActions::SET_VALUE
            | SemanticsActions::INCREMENT
            | SemanticsActions::DECREMENT => {
                let (id, _) = self.target(tree, target)?;
                let control = &self.controls[id];
                match &control.behavior {
                    Behavior::DragNumber(number) if self.number_input(target).is_some() => {
                        let current = number.numeric(&control.accepted);
                        ControlEvent::Commit(
                            number.value(current.action_value(request.action, request.numeric)?),
                        )
                    }
                    Behavior::Range(_) => {
                        return self.semantic_range(tree, store, surface, seat, request);
                    }
                    _ => return None,
                }
            }
            _ => return None,
        };
        self.handle(
            tree,
            store,
            surface,
            ControlInput {
                target,
                source: ChangeSource::Programmatic,
                seat,
                event,
            },
        )
    }

    pub(super) fn target(&self, tree: &UiTree, node: NodeId) -> Option<(ControlId, NodeId)> {
        std::iter::successors(Some(node), |&node| tree.parent(node)).find_map(|node| {
            self.control(node)
                .or_else(|| self.part_owner(node).map(|owner| owner.control))
                .map(|id| (id, node))
        })
    }

    fn number_input(&self, node: NodeId) -> Option<(ControlId, NodeId)> {
        let owner = self.part_owner(node)?;
        (owner.part == INPUT
            && matches!(
                self.controls[owner.control].behavior,
                Behavior::DragNumber(_)
            ))
        .then_some((owner.control, node))
    }

    fn update_number_text(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        surface: NodeId,
        node: NodeId,
        submit: bool,
    ) -> bool {
        let Some((id, _)) = self.number_input(node) else {
            return false;
        };
        let control = &self.controls[id];
        let Behavior::DragNumber(number) = &control.behavior else {
            return false;
        };
        if !control.writable()
            || !number.valid()
            || control.port.is_secret(store)
            || tree.marked_range_utf16(node).is_some()
            || !tree.can_interact_for_seat(surface, SeatId::PRIMARY, node, Interaction::Edit)
            || control.draft.is_some() && control.draft_phase() != Some(DraftPhase::Editing)
        {
            return false;
        }
        let Some(text) = committed_text(tree, node, control.draft.as_ref()) else {
            return false;
        };
        if control.draft.is_none() && text == number.label(&control.accepted) {
            return false;
        }
        let value = number.parse(&text);
        if self
            .begin(
                tree,
                id,
                node,
                surface,
                SeatId::PRIMARY,
                ChangeSource::Keyboard,
            )
            .is_none()
        {
            return false;
        }
        let control = &mut self.controls[id];
        let Some(draft) = control.draft.as_mut() else {
            return false;
        };
        let valid = value.is_some();
        if let Some(value) = value {
            draft.set_absolute(value);
            if matches!(&control.issue, Some(WriteIssue::Rejected(rejection)) if rejection.code == "invalid-number")
            {
                control.issue = None;
            }
        } else {
            control.issue = Some(WriteIssue::Rejected(WriteRejection {
                code: "invalid-number".into(),
                message: "Enter a finite number".into(),
            }));
        }
        draft.text = Some(text);
        self.start_host_edit(tree, store, id, false);
        if submit && valid {
            self.submit(tree, store, id);
        } else {
            self.project(tree, id);
        }
        true
    }

    fn route_pointer(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        surface: NodeId,
        event: &InputEvent,
        target: Option<NodeId>,
    ) -> bool {
        match *event {
            InputEvent::PointerDown {
                id: pointer,
                button: PointerButton::Primary,
                ..
            } => {
                let Some((id, target)) = target.and_then(|target| self.target(tree, target)) else {
                    return false;
                };
                let control = &self.controls[id];
                if control.part(HANDLE) != Some(target)
                    || control.draft.is_some()
                    || !control.writable()
                    || control.port.is_secret(store)
                    || !tree.can_interact_for_seat(
                        surface,
                        SeatId::PRIMARY,
                        target,
                        Interaction::Edit,
                    )
                    || control
                        .part(INPUT)
                        .is_some_and(|input| tree.marked_range_utf16(input).is_some())
                {
                    return false;
                }
                let Behavior::DragNumber(number) = &control.behavior else {
                    return false;
                };
                let Some(baseline) = number.scrub_baseline(&control.accepted) else {
                    return false;
                };
                if !tree.capture_controller_edit_pointer_with_cursor(
                    PointerCapture {
                        id: pointer,
                        button: PointerButton::Primary,
                        target,
                        pointer_lock: pointer == PointerId::Mouse,
                        cancel_on_escape: true,
                    },
                    if number.hide_scrub_cursor {
                        PointerLockCursor::Hidden
                    } else {
                        PointerLockCursor::Visible
                    },
                ) {
                    return false;
                }
                let source = pointer.source();
                let relative = number.relative();
                self.begin(tree, id, target, surface, SeatId::PRIMARY, source);
                if let Some(draft) = self.controls[id].draft.as_mut() {
                    draft.scrub = Some(Scrub {
                        pointer,
                        target,
                        baseline,
                        travel: 0.0,
                    });
                    if relative {
                        draft.mode = EditMode::RelativeDelta(0.0);
                    }
                }
                self.scrubs.insert(pointer, id);
                self.start_host_edit(tree, store, id, relative);
                self.project(tree, id);
                true
            }
            InputEvent::PointerMove {
                id: pointer, delta, ..
            } => {
                if self.captured_scrub(tree, pointer).is_none() {
                    return self.finish_scrub(tree, store, pointer, false);
                }
                let Some(&id) = self.scrubs.get(&pointer) else {
                    return false;
                };
                let control = &mut self.controls[id];
                let Behavior::DragNumber(number) = &control.behavior else {
                    return false;
                };
                let Some(draft) = &mut control.draft else {
                    return false;
                };
                let Some(scrub) = &mut draft.scrub else {
                    return false;
                };
                let modifiers = tree.input_modifiers();
                let travel =
                    scrub.travel + number.scrub_delta(f64::from(delta[0]), modifiers.shift);
                if let Some(value) = number.scrub_value(scrub.baseline, travel, modifiers.ctrl) {
                    scrub.travel = travel;
                    if number.relative() {
                        draft.mode = EditMode::RelativeDelta(
                            scalar(&value).unwrap_or(scrub.baseline) - scrub.baseline,
                        );
                        draft.value = value;
                    } else {
                        draft.set_absolute(value);
                    }
                    self.project(tree, id);
                }
                true
            }
            InputEvent::PointerCancel { id } => self.finish_scrub(tree, store, id, false),
            _ => {
                let mut lost = smallvec::SmallVec::<[PointerId; 2]>::new();
                lost.extend(
                    self.scrubs
                        .keys()
                        .copied()
                        .filter(|&id| tree.pointer_capture(id).is_none()),
                );
                for pointer in lost {
                    self.finish_scrub(tree, store, pointer, false);
                }
                false
            }
        }
    }

    fn captured_scrub(&self, tree: &UiTree, pointer: PointerId) -> Option<NodeId> {
        let &id = self.scrubs.get(&pointer)?;
        let target = self
            .controls
            .get(id)?
            .draft
            .as_ref()?
            .scrub
            .as_ref()?
            .target;
        let owner = self.part_owner(target)?;
        let capture = tree.pointer_capture(pointer)?;
        (owner.control == id
            && owner.part == HANDLE
            && capture.target == target
            && capture.button == PointerButton::Primary
            && tree.kind(target).is_some())
        .then_some(target)
    }

    fn route_number_key(&mut self, input: &mut RoutedInput<'_>) -> bool {
        let InputEvent::KeyDown { stroke, .. } = input.event else {
            return false;
        };
        if input.composing || stroke.modifiers.ctrl || stroke.modifiers.meta {
            return false;
        }
        let Some((id, target)) = input
            .tree
            .input_control_key()
            .and_then(|node| self.number_input(node))
        else {
            return false;
        };
        let control = &self.controls[id];
        let Behavior::DragNumber(number) = &control.behavior else {
            return false;
        };
        if control.draft.is_some() {
            return false;
        }
        let fine = if stroke.modifiers.shift || stroke.modifiers.alt {
            0.1
        } else {
            1.0
        };
        let value = match stroke.key {
            KeyCode::Arrow(NavDirection::Up) => number.step_value(&control.accepted, fine),
            KeyCode::Arrow(NavDirection::Down) => number.step_value(&control.accepted, -fine),
            KeyCode::PageUp => number.step_value(&control.accepted, 10.0),
            KeyCode::PageDown => number.step_value(&control.accepted, -10.0),
            KeyCode::Home => number.endpoint(false),
            KeyCode::End => number.endpoint(true),
            _ => return false,
        };
        value.is_some_and(|value| {
            self.handle(
                input.tree,
                input.store,
                input.surface,
                ControlInput {
                    target,
                    source: input.source(),
                    seat: input.event.seat(),
                    event: ControlEvent::Commit(value),
                },
            )
            .is_some()
        })
    }

    fn number_wheel(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        surface: NodeId,
        event: &InputEvent,
        options: DispatchOptions<'_>,
    ) -> Option<InputResponse> {
        let (point, modifiers, pointer) = match *event {
            InputEvent::Wheel {
                point,
                modifiers,
                id,
                ..
            }
            | InputEvent::TrackpadScroll {
                point,
                modifiers,
                id,
                ..
            } => (point, modifiers, id),
            _ => return None,
        };
        let [_, vertical] = event.scroll_delta()?;
        if vertical == 0.0 {
            return None;
        }
        let raw_target = tree.hit_test_with(surface, point, options.hit_filter)?;
        let (id, target) = self.target(tree, raw_target)?;
        let control = &self.controls[id];
        let Behavior::DragNumber(number) = &control.behavior else {
            return None;
        };
        let input = control.part(INPUT)?;
        if (tree.focused() != Some(input) && !(modifiers.shortcut() || modifiers.shift))
            || control.draft_phase().is_some()
            || !tree.can_interact_in(surface, target, Interaction::Pointer)
            || tree.wheel_dismissal_pending(surface, pointer, point, options.hit_filter)
        {
            return None;
        }
        let value = number.wheel_value(
            &control.accepted,
            -f64::from(vertical.signum()),
            modifiers.shift,
            modifiers.ctrl,
        )?;
        self.handle(
            tree,
            store,
            surface,
            ControlInput {
                target,
                source: pointer.source(),
                seat: SeatId::PRIMARY,
                event: ControlEvent::Commit(value),
            },
        )?;
        Some(InputResponse {
            target: Some(raw_target),
            consumed: true,
            ..Default::default()
        })
    }

    fn finish_scrub(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        pointer: PointerId,
        submit: bool,
    ) -> bool {
        let Some(id) = self.scrubs.remove(&pointer) else {
            return false;
        };
        if let Some(draft) = self.controls[id].draft.as_mut()
            && let Some(scrub) = draft.scrub.take()
        {
            let _ = tree.release_pointer_capture(pointer, scrub.target);
        }
        if submit && !self.controls[id].port.is_secret(store) {
            self.submit(tree, store, id);
        } else {
            self.cancel(tree, id, false);
            self.project(tree, id);
        }
        true
    }
}
