use fret_core::{
    ChangeSource, EditMode, InputEvent, NodeId, PointerId, SeatId, UiTree,
    behaviors::Interaction,
    input::{DispatchOptions, InputResponse, KeyCode, PointerButton, PointerCapture},
    semantics::{SemanticActionRequest, SemanticsActions},
};
use fret_data::{DataStore, UiValue};

use super::BaseRuntime;
use crate::{
    ControlId, DraftPhase, EditKey, WriteIssue, WriteRejection,
    controls::{
        Behavior,
        drag_number::{self, committed_text, scalar},
    },
    registry::{HANDLE, INPUT},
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

impl BaseRuntime {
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
            self.cancel(tree, store, id, false);
            self.project(tree, id);
            return Some(key);
        }
        if !control.writable()
            || control.port.is_secret(store)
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
            draft.mode = EditMode::Absolute(value.clone());
            draft.value = value;
            draft.text = None;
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
        event: InputEvent,
        options: DispatchOptions<'_>,
    ) -> InputResponse {
        if !self.owns(tree, store) {
            return tree.dispatch(surface, event, options);
        }
        let seat = event.seat();
        let before = tree.focused_for_seat(seat);
        let editor = before.and_then(|node| self.number_input(node));
        let composing = editor.is_some_and(|(_, node)| tree.marked_range_utf16(node).is_some());
        if composing
            && let InputEvent::PointerDown { point, .. } = event
            && let Some((id, _)) = tree
                .hit_test_with(surface, point, options.hit_filter)
                .and_then(|target| self.target(tree, target))
            && editor.is_some_and(|(editor_id, _)| editor_id == id)
        {
            return InputResponse {
                consumed: true,
                target: before,
                ..Default::default()
            };
        }
        let scrub_release = match event {
            InputEvent::PointerUp {
                id,
                button: PointerButton::Primary,
                ..
            } => self.captured_scrub(tree, id),
            _ => None,
        };
        let mut response = tree.dispatch(surface, event.clone(), options);
        let source = tree.active_input_device_for_seat(seat).source();
        let confirm = matches!(&event, InputEvent::KeyDown { stroke, repeat: false } if matches!(stroke.key, KeyCode::Enter | KeyCode::NumpadEnter) && !stroke.modifiers.shortcut());
        let escape = matches!(&event, InputEvent::Cancel { .. })
            || matches!(&event, InputEvent::KeyDown { stroke, repeat: false } if stroke.key == KeyCode::Escape && !stroke.modifiers.shortcut());
        if let Some((id, node)) = editor {
            if !composing
                && escape
                && self.controls[id]
                    .edit_key()
                    .is_some_and(|key| key.seat == seat)
            {
                self.cancel(tree, store, id, false);
                self.project(tree, id);
                response.consumed = true;
            } else if !composing && confirm && seat == SeatId::PRIMARY {
                response.consumed |= self.update_number_text(tree, store, surface, node, true);
            } else if seat == SeatId::PRIMARY
                && tree.marked_range_utf16(node).is_none()
                && response.target == Some(node)
                && (matches!(&event, InputEvent::TextCommit(_))
                    || (!composing
                        && matches!(&event, InputEvent::KeyDown { .. })
                        && tree.is_text_editing(node)))
            {
                let _ = self.update_number_text(tree, store, surface, node, false);
            }
        }
        if let InputEvent::PointerUp {
            id,
            button: PointerButton::Primary,
            ..
        } = event
        {
            response.consumed |= self.finish_scrub(
                tree,
                store,
                id,
                scrub_release.is_some_and(|target| response.target == Some(target)),
            );
        } else {
            response.consumed |= self.route_pointer(tree, store, surface, &event, response.target);
        }
        if let Some(target) = tree.input_control_key() {
            let key = match &event {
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
                if tree.set_focus_for_seat(surface, seat, next) && automatic {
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
                response.consumed = true;
            }
        }
        if !composing && let Some(target) = tree.input_activation() {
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
        response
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
        let event = match request.action {
            SemanticsActions::ACTIVATE => ControlEvent::Activate,
            SemanticsActions::SET_VALUE
            | SemanticsActions::INCREMENT
            | SemanticsActions::DECREMENT => {
                let (id, _) = self.number_input(target)?;
                let Behavior::DragNumber(number) = self.controls[id].behavior else {
                    return None;
                };
                let current = number.numeric(&self.controls[id].accepted);
                ControlEvent::Commit(
                    number.value(current.action_value(request.action, request.numeric)?),
                )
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

    fn target(&self, tree: &UiTree, node: NodeId) -> Option<(ControlId, NodeId)> {
        std::iter::successors(Some(node), |&node| tree.parent(node)).find_map(|node| {
            self.part_owner(node)
                .map(|owner| owner.control)
                .or_else(|| self.control(node))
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
        let Behavior::DragNumber(number) = control.behavior else {
            return false;
        };
        if !control.writable()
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
        if !submit && control.draft.is_none() && text == drag_number::label(&control.accepted) {
            return false;
        }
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
        draft.text = Some(text.clone());
        let value = number.parse(&text);
        if let Some(value) = value.clone() {
            draft.mode = EditMode::Absolute(value.clone());
            draft.value = value;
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
        self.start_host_edit(tree, store, id, false);
        if submit && value.is_some() {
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
                let Behavior::DragNumber(number) = control.behavior else {
                    return false;
                };
                let baseline = number.numeric(&control.accepted).value;
                if !tree.capture_controller_edit_pointer(PointerCapture {
                    id: pointer,
                    button: PointerButton::Primary,
                    target,
                    pointer_lock: false,
                    cancel_on_escape: true,
                }) {
                    return false;
                }
                let source = pointer.source();
                self.begin(tree, id, target, surface, SeatId::PRIMARY, source);
                if let Some(draft) = self.controls[id].draft.as_mut() {
                    draft.scrub = Some(Scrub {
                        pointer,
                        target,
                        baseline,
                        travel: 0.0,
                    });
                    draft.mode = EditMode::RelativeDelta(0.0);
                }
                self.scrubs.insert(pointer, id);
                self.start_host_edit(tree, store, id, true);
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
                let Behavior::DragNumber(number) = control.behavior else {
                    return false;
                };
                let Some(draft) = &mut control.draft else {
                    return false;
                };
                let Some(scrub) = &mut draft.scrub else {
                    return false;
                };
                let travel = scrub.travel + f64::from(delta[0]) * number.speed;
                if travel.is_finite() {
                    scrub.travel = travel;
                    draft.value = number.value(scrub.baseline + travel);
                    draft.mode = EditMode::RelativeDelta(
                        scalar(&draft.value).unwrap_or(scrub.baseline) - scrub.baseline,
                    );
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
            self.cancel(tree, store, id, false);
            self.project(tree, id);
        }
        true
    }
}
