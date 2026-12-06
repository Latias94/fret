use std::time::Duration;

use super::{
    ActiveInputDevice, CaptureIntercept, ChangeSource, CommitPolicy, CueTrigger, HitFilter,
    InputEvent, InputPath, InputResponse, KeyCode, KeyStroke, NavDirection, RoutingReason, SeatId,
};
use crate::EventKind;
use crate::{
    NodeId, UiTree,
    behaviors::{DismissReason, Interaction, LayerKind},
    semantics::SemanticsRole,
    tree::accessors,
};
use smallvec::SmallVec;

const IME_CONFIRM_HANDOFF: Duration = Duration::from_millis(120);

#[derive(Debug)]
struct EndingComposition {
    session: (NodeId, SeatId),
    editor: NodeId,
    identity: u64,
    focus_revision: u64,
    deadline: f64,
    allow_escape: bool,
}

#[derive(Debug, Default)]
pub(super) struct ImeOwnership {
    ending: SmallVec<[EndingComposition; 1]>,
    held: SmallVec<[(NodeId, SeatId, KeyStroke); 1]>,
    confirmed: SmallVec<[(NodeId, SeatId); 1]>,
}

impl ImeOwnership {
    pub(super) fn next_frame(&mut self, now: f64) {
        self.ending.retain_mut(|ending| {
            ending.allow_escape = false;
            now < ending.deadline
        });
    }

    fn forget_surface(&mut self, root: NodeId) {
        self.ending.retain(|ending| ending.session.0 != root);
        self.held.retain(|(surface, _, _)| *surface != root);
        self.confirmed.retain(|(surface, _)| *surface != root);
    }

    pub(super) fn remove_node(&mut self, node: NodeId) {
        self.forget_surface(node);
        self.ending.retain(|ending| ending.editor != node);
    }

    fn held_key(&self, root: NodeId, seat: SeatId, stroke: &KeyStroke) -> Option<usize> {
        self.held.iter().position(|(surface, owner, held)| {
            (*surface, *owner) == (root, seat)
                && match (held.physical_key, stroke.physical_key) {
                    (Some(held), Some(key)) => held == key,
                    _ => held.key == stroke.key,
                }
        })
    }
}

fn composition_key(stroke: &KeyStroke) -> bool {
    matches!(
        stroke.key,
        KeyCode::Enter | KeyCode::NumpadEnter | KeyCode::Escape
    ) && !stroke.modifiers.shortcut()
}

impl UiTree {
    /// Clears the pending confirm-key handoff after a native IME consumes its terminating key.
    /// Keys already held by an IME keep their repeat and release ownership.
    pub fn finish_ime_key_sequence(&mut self, root: NodeId) {
        self.input
            .ime
            .ending
            .retain(|ending| ending.session.0 != root);
    }

    fn ending_composition(&self, root: NodeId, seat: SeatId) -> Option<&EndingComposition> {
        let editor = self.shortcut_editor(root, seat)?;
        if !self.is_text_editing(editor) || !self.window_has_focus(root) {
            return None;
        }
        self.input.ime.ending.iter().find(|ending| {
            ending.session == (root, seat)
                && ending.editor == editor
                && ending.identity == self.semantics_id(editor)
                && ending.focus_revision == self.focus_revision_for_seat(seat)
                && self.input_time() < ending.deadline
        })
    }

    /// Reports whether an IME candidate owns this input before platform shortcuts run.
    pub fn ime_owns_input(&self, root: NodeId, event: &InputEvent) -> bool {
        let seat = event.seat();
        let composing = self
            .shortcut_editor(root, seat)
            .and_then(|id| self.selection_edit(id))
            .is_some_and(|edit| edit.composing());
        match event {
            InputEvent::KeyDown { stroke, repeat } => {
                *repeat && self.input.ime.held_key(root, seat, stroke).is_some()
                    || composing
                    || composition_key(stroke)
                        && self.ending_composition(root, seat).is_some_and(|ending| {
                            ending.allow_escape || stroke.key != KeyCode::Escape
                        })
            }
            InputEvent::KeyUp { stroke } => self.input.ime.held_key(root, seat, stroke).is_some(),
            InputEvent::Confirm { .. }
            | InputEvent::Navigate { .. }
            | InputEvent::Cancel { .. } => composing,
            _ => false,
        }
    }

    fn route_ime_ownership(&mut self, root: NodeId, event: &InputEvent) -> Option<InputResponse> {
        let seat = event.seat();
        let target = self.shortcut_editor(root, seat);
        let composing = target
            .and_then(|id| self.selection_edit(id))
            .is_some_and(|edit| edit.composing());
        let owned = self.ime_owns_input(root, event);
        let session = (root, seat);
        let ending = target
            .filter(|&id| match event {
                InputEvent::TextCommit(_) => self.text_commit_is_ime(id),
                InputEvent::ImePreedit { text, .. } => text.is_empty() && composing,
                _ => false,
            })
            .map(|editor| EndingComposition {
                session,
                editor,
                identity: self.semantics_id(editor),
                focus_revision: self.focus_revision_for_seat(seat),
                deadline: self.input_time() + IME_CONFIRM_HANDOFF.as_secs_f64(),
                allow_escape: composing
                    || self
                        .ending_composition(root, seat)
                        .is_some_and(|ending| ending.allow_escape),
            });
        let ime = &mut self.input.ime;
        match event {
            InputEvent::ImePreedit { text, .. } if !text.is_empty() => {
                ime.ending.retain(|ending| ending.session != session);
                if !composing {
                    ime.confirmed.retain(|key| *key != session);
                }
            }
            InputEvent::TextCommit(_) | InputEvent::ImePreedit { .. } => {
                if let Some(ending) = ending
                    && !ime.confirmed.contains(&session)
                {
                    ime.ending.retain(|pending| pending.session != session);
                    ime.ending.push(ending);
                }
            }
            InputEvent::KeyDown { stroke, repeat } => {
                let held = ime.held_key(root, seat, stroke);
                if !repeat || held.is_none() {
                    ime.ending.retain(|ending| ending.session != session);
                }
                if !repeat && let Some(index) = held {
                    ime.held.swap_remove(index);
                }
                if owned && composition_key(stroke) && ime.held_key(root, seat, stroke).is_none() {
                    ime.held.push((root, seat, stroke.clone()));
                    if !ime.confirmed.contains(&session) {
                        ime.confirmed.push(session);
                    }
                }
            }
            InputEvent::KeyUp { stroke } => {
                if let Some(index) = ime.held_key(root, seat, stroke) {
                    ime.held.swap_remove(index);
                }
            }
            InputEvent::WindowFocus(false) => ime.forget_surface(root),
            _ => {}
        }
        if !owned {
            return None;
        }
        if composing
            && (matches!(event, InputEvent::Cancel { .. })
                || matches!(event, InputEvent::KeyDown { stroke, repeat: false } if composition_key(stroke) && stroke.key == KeyCode::Escape))
            && let Some(id) = target
        {
            let _ = self.cancel_preedit(root, id);
        }
        Some(InputResponse {
            ime_owned: true,
            ..InputResponse::routed(target, true)
        })
    }

    pub(super) fn global_shortcuts_allowed(&self, root: NodeId, target: Option<NodeId>) -> bool {
        !self.interactive_layers(root).any(|layer| {
            self.layer_matches_mount(layer, target)
                && (layer.block_shortcuts || layer.kind == LayerKind::Modal)
        })
    }

    fn shortcut_editor(&self, root: NodeId, seat: SeatId) -> Option<NodeId> {
        self.focused_for_seat(seat).filter(|&id| {
            seat == SeatId::PRIMARY
                && self.can_interact_for_seat(root, seat, id, Interaction::Focus)
        })
    }

    pub(super) fn shortcuts_accept_input(&self, root: NodeId, seat: SeatId) -> bool {
        self.is_available(root)
            && self.window_has_focus(root)
            && !self
                .input
                .captures
                .iter()
                .any(|capture| capture.surface == root)
            && self.drag_surface() != Some(root)
            && !self
                .shortcut_editor(root, seat)
                .and_then(|id| self.selection_edit(id))
                .is_some_and(|edit| edit.composing())
    }

    pub(super) fn shortcut_is_editing(&self, root: NodeId, seat: SeatId) -> bool {
        self.shortcut_editor(root, seat)
            .is_some_and(|id| self.is_text_editing(id))
    }

    accessors! {
        /// Reports whether the surface needs first refusal on keyboard input.
        pub fn wants_keyboard(&self, root: NodeId) -> bool = self.pending_key_chord().is_some_and(|pending| pending.surface == root)
            || [self.layer_input_scope_for(root, self.focused()),
            self.focused().filter(|&id| self.is_text_editing(id) || self.interactive_viewport(id)
                || self.is_text_input(id) && self.selection_edit(id).is_some()
                || self.routed_ancestors(root, id).any(|node| self.has_control_keys(node) || self.styles.flags[node].scrolls()))]
            .into_iter().flatten().any(|id| self.can_interact_in(root, id, Interaction::Restore));
    }

    pub(crate) fn clear_dismiss_key(&mut self, root: NodeId) {
        self.input.dismiss_keys.retain(|key| key.0 != root);
        self.clear_space_press_where(|_, surface, _| surface == root);
    }

    fn owns_dismiss_key(&mut self, root: NodeId, event: &InputEvent) -> bool {
        let (stroke, release) = match event {
            InputEvent::KeyDown {
                stroke,
                repeat: true,
            } => (stroke, false),
            InputEvent::KeyUp { stroke } => (stroke, true),
            _ => return false,
        };
        let Some(index) = self.input.dismiss_keys.iter().position(|&(surface, key)| {
            surface == root
                && match (key, stroke.physical_key) {
                    (Some(held), Some(received)) => held == received,
                    _ => stroke.key == KeyCode::Escape,
                }
        }) else {
            return false;
        };
        if release {
            self.input.dismiss_keys.swap_remove(index);
        }
        true
    }

    pub(super) fn dispatch_keys<const TRACE: bool>(
        &mut self,
        root: NodeId,
        event: InputEvent,
        path: &mut InputPath,
        hit_filter: Option<&HitFilter<'_>>,
    ) -> InputResponse {
        use InputEvent::*;
        use KeyCode::{Arrow, Enter, Escape, Modifier, Space, Tab};
        let seat = event.seat();
        let primary = seat == SeatId::PRIMARY;
        let available = self.is_available(root);
        let window_focused = self.window_has_focus(root);
        if TRACE {
            self.trace_hit_path(root, self.focused_for_seat(seat));
        }
        if matches!(event, KeyDown { .. } | KeyUp { .. }) && !(available && window_focused) {
            if TRACE {
                self.trace_decision(RoutingReason::WindowInactive, Some(root), None);
            }
            return InputResponse::default();
        }
        if let KeyDown { stroke, .. } | KeyUp { stroke } = &event {
            self.set_input_modifiers(stroke.modifiers);
        }
        let released_space = match &event {
            KeyUp { stroke } => self.release_control_space(root, stroke),
            KeyDown { stroke, .. } if stroke.key == Escape && !stroke.modifiers.shortcut() => {
                self.clear_space_press_where(|_, surface, _| surface == root);
                None
            }
            _ => None,
        };
        if let Some(response) = self.route_ime_ownership(root, &event) {
            if TRACE {
                self.trace_decision(RoutingReason::ImePreedit, response.target, response.target);
            }
            return response;
        }
        if self.owns_dismiss_key(root, &event) {
            return InputResponse::routed(None, true);
        }
        let device = match &event {
            Navigate { device, .. } | Confirm { device, .. } | Cancel { device, .. } => {
                Some(*device)
            }
            KeyDown { stroke, .. } if stroke.key.is_gamepad() => Some(ActiveInputDevice::Gamepad),
            KeyDown { stroke, .. } if !stroke.key.is_modifier() => {
                Some(ActiveInputDevice::Keyboard)
            }
            TextCommit(_)
                if self.ending_composition(root, seat).is_none()
                    && !self
                        .shortcut_editor(root, seat)
                        .and_then(|id| self.selection_edit(id))
                        .is_some_and(|edit| edit.composing()) =>
            {
                Some(ActiveInputDevice::Keyboard)
            }
            _ => None,
        };
        if let Some(device) = device.filter(|_| available && window_focused) {
            self.switch_device(seat, device);
        }
        let source = self.active_input_device_for_seat(seat).source();
        let scope = self.focus_trap(root, seat);
        let allowed = |id| self.can_interact_for_seat(root, seat, id, Interaction::Focus);
        let target = self.focused_for_seat(seat).filter(|&id| allowed(id));
        if let Some(id) = target.or(scope).or(Some(root)).filter(|&id| allowed(id)) {
            self.route(root, id, path);
        }
        if TRACE
            && target.is_none()
            && let Some(scope) = scope
        {
            self.trace_decision(RoutingReason::ModalTrap, Some(scope), path.first().copied());
        }
        let editor = target
            .filter(|_| primary)
            .and_then(|id| self.selection_edit(id));
        let composing = editor.is_some_and(|edit| edit.composing());
        let selectable = target.filter(|_| editor.is_some());
        let editing = selectable.filter(|&id| self.is_text_editing(id));
        if !composing
            && matches!(event, KeyDown { .. } | KeyUp { .. })
            && let Some(intercepted) = self.capture_route(path, CaptureIntercept::KEY, source)
        {
            if TRACE {
                self.trace_decision(RoutingReason::Capture, Some(intercepted), Some(intercepted));
            }
            if matches!(event, KeyDown { .. }) {
                self.cancel_key_chord(root);
            }
            return InputResponse::routed(Some(intercepted), true);
        }
        let cancel = matches!(event, Cancel { .. })
            || matches!(&event,
            KeyDown { stroke, repeat: false } if stroke.key == Escape && !stroke.modifiers.shortcut());
        let activate = |tree: &mut Self| {
            target.is_some_and(|id| {
                let point = tree.center(id);
                tree.activate(root, path, source, seat, point)
                    | path
                        .iter()
                        .any(|&id| tree.emit_cue(id, CueTrigger::Confirm, source, seat, point))
            })
        };
        let mut accepts_text = false;
        let consumed = match event {
            WindowFocus(false) => {
                self.on_lifecycle_transition(crate::lifecycle::Transition::WindowBlurred {
                    root,
                    source,
                })
            }
            WindowFocus(true) => {
                self.change_window_focus(root, true);
                target.is_some_and(|id| self.focus_text(root, id))
            }
            ImePreedit {
                text,
                selection_utf16,
            } if window_focused || text.is_empty() && composing => editing.is_some_and(|id| {
                let changed = self.preedit_text(root, id, &text, selection_utf16);
                if changed {
                    self.cancel_key_chord(root);
                }
                changed
            }),
            TextCommit(text) if window_focused || composing => {
                let accepted = editing
                    .is_some_and(|id| self.commit_text(root, id, &text, ChangeSource::Keyboard));
                if accepted {
                    self.cancel_key_chord(root);
                }
                accepted
            }
            _ if cancel => {
                let (overlay, menu_tooltip) = self.escape_dismissal_layers(root, target.or(scope));
                let protected_child = overlay.is_some_and(|layer| {
                    layer.kind.is_popover()
                        && !layer.dismiss_on_escape
                        && layer.parent_layer.is_some()
                });
                let overlay = match overlay {
                    Some(layer)
                        if layer.kind.is_popover()
                            && !layer.dismiss_on_escape
                            && !protected_child =>
                    {
                        target
                            .or(scope)
                            .and_then(|node| self.active_modal_for(root, node))
                            .or_else(|| self.active_modal(root))
                    }
                    overlay => overlay,
                };
                let dismiss = overlay.filter(|layer| {
                    layer.dismiss_on_escape
                        && (primary
                            || scope == Some(layer.root)
                            || target.is_some_and(|id| self.is_within(id, layer.root)))
                });
                let editor_overlay = editing.zip(dismiss).is_some_and(|(editor, layer)| {
                    self.has_edit_control_keys(editor)
                        && layer.needs_dismiss_receipt()
                        && (self.is_within(editor, layer.root) || layer.anchor == Some(editor))
                });
                let mount = target
                    .or(scope)
                    .and_then(|node| self.mount_scope(node))
                    .filter(|_| self.active_modal(root).is_none());
                let interrupted = primary
                    && ((self.drag_surface() == Some(root)
                        && self.drag_session().is_some_and(|drag| {
                            mount.is_none_or(|mount| self.mount_scope(drag.source()) == Some(mount))
                        })
                        && self.cancel_drag())
                        || available && self.cancel_key_chord_for_mount(root, mount)
                        || if let Some(mount) = mount {
                            self.cancel_mount_pointers(root, mount)
                        } else {
                            self.clear_pointers(root, true)
                        }
                        || !editor_overlay
                            && editing.is_some_and(|id| self.cancel_text_draft(id, source)));
                let dismiss = dismiss.filter(|_| !interrupted);
                if !interrupted {
                    let closes_menu = dismiss.is_some_and(|layer| layer.kind == LayerKind::Menu);
                    if let Some(tooltip) = menu_tooltip.filter(|_| closes_menu) {
                        self.dismiss_layer(tooltip, DismissReason::Escape, source, seat);
                    }
                    let tooltip_closed =
                        primary && self.dismiss_visible_tooltip(root, target.or(scope));
                    if protected_child || tooltip_closed && !closes_menu {
                        return InputResponse::routed(target, true);
                    }
                }
                if let Some(layer) = dismiss.filter(|layer| layer.needs_dismiss_receipt()) {
                    let consumed = self.dismiss_layer(layer, DismissReason::Escape, source, seat);
                    if consumed && let KeyDown { ref stroke, .. } = event {
                        let key = (root, stroke.physical_key);
                        if !self.input.dismiss_keys.contains(&key) {
                            self.input.dismiss_keys.push(key);
                        }
                    }
                    return InputResponse::routed(target, consumed);
                }
                let disengaged = self.gamepad_engaged_for_seat(seat);
                self.set_gamepad_engaged_for_seat(seat, false);
                let cue = target.is_some_and(|id| {
                    self.emit_cue(id, CueTrigger::Cancel, source, seat, self.center(id))
                });
                interrupted
                    || dismiss.is_some_and(|layer| {
                        self.dismiss_layer(layer, DismissReason::Escape, source, seat)
                    })
                    || self.bubble(path, &EventKind::Cancel, source)
                    || editing.is_some_and(|id| {
                        self.write_binding(id, "value")
                            .is_none_or(|binding| binding.commit != CommitPolicy::Change)
                            && self.finish_text(id, None, source, super::ChangeReason::Escape)
                    })
                    || (target.is_some_and(|id| self.interactive_viewport(id))
                        && self.focus_in(root, seat, None, crate::behaviors::FocusCause::Navigated))
                    || cue
                    || disengaged
            }
            KeyDown { .. } | KeyUp { .. } | Confirm { .. } | Navigate { .. } if composing => true,
            _ if path.is_empty() => false,
            Confirm { device, .. } => {
                if let Some(id) = target {
                    self.dismiss_tooltip_on_activation(root, id);
                }
                let consumed = activate(self);
                if consumed && device == ActiveInputDevice::Gamepad {
                    self.set_gamepad_engaged_for_seat(seat, true);
                }
                consumed
            }
            Navigate { direction, .. } => {
                target.is_some()
                    && self.claim_control_key(
                        path,
                        &KeyStroke::logical(Arrow(direction), Default::default()),
                        false,
                        editing.is_some(),
                    )
                    || self.navigate_input(root, seat, direction, editing.is_some())
            }
            KeyDown { stroke, repeat } if stroke.key != Modifier => {
                if let Some(id) = selectable
                    && let Some(response) = self.clipboard_key(root, id, &stroke, repeat)
                {
                    return response;
                }
                let owns_text_key = selectable.filter(|&id| {
                    editing.is_some()
                        || self.is_text_input(id)
                        || stroke.primary_letter_for(self.shortcut_platform(), b'a')
                });
                if editing.is_some() && self.claim_control_key(path, &stroke, true, true) {
                    self.reset_key_chord();
                    return InputResponse::routed(target, true);
                }
                // A combobox's single-line search hands vertical arrows to its results.
                if let Arrow(direction @ (NavDirection::Up | NavDirection::Down)) = stroke.key
                    && stroke.modifiers.without_locks() == Default::default()
                    && let Some(from) = owns_text_key.filter(|&id| {
                        self.text_edit(id)
                            .and_then(|edit| edit.config())
                            .is_some_and(|config| !config.multiline)
                    })
                    && let Some(popup) = scope.filter(|&id| {
                        self.layers().layer(id).is_some_and(|layer| {
                            layer.kind == LayerKind::Popover
                                && layer
                                    .anchor
                                    .and_then(|id| self.authored_semantics(id))
                                    .is_some_and(|sem| sem.role == SemanticsRole::ComboBox)
                        })
                    })
                    && self.focus_list_option(root, seat, popup, from, direction)
                {
                    self.input.navigation = Some(direction);
                    self.reset_key_chord();
                    return InputResponse::routed(self.focused_for_seat(seat), true);
                }
                if editing.is_some_and(|id| self.edit_history_key(root, id, &stroke)) {
                    self.reset_key_chord();
                    return InputResponse::routed(target, true);
                }
                if owns_text_key.is_some_and(|id| self.edit_text_key(root, id, &stroke)) {
                    self.reset_key_chord();
                    self.bubble(path, &EventKind::KeyDown, source);
                    return InputResponse::routed(target, true);
                }
                if stroke.opens_context_menu()
                    && path.iter().any(|&id| {
                        self.has_node_event(id, &EventKind::ContextMenu)
                            && (repeat
                                || self
                                    .context_menu_anchor(root, target.unwrap_or(id))
                                    .is_some_and(|point| {
                                        self.trigger_context_menu_for_target(
                                            id,
                                            target.unwrap_or(id),
                                            source,
                                            Some(point),
                                        )
                                    }))
                    })
                {
                    self.reset_key_chord();
                    return InputResponse::routed(target, true);
                }
                self.input.keymap_claimed = path.first().copied().is_some_and(|source| {
                    self.dispatch_keymap(root, target, source, &stroke, repeat, hit_filter)
                });
                if self.input.keymap_claimed
                    || editing.is_none()
                        && (target.is_some() && self.claim_control_key(path, &stroke, true, false)
                            || stroke.modifiers.shift
                                && matches!(stroke.key, Arrow(_) | KeyCode::Home | KeyCode::End)
                                && owns_text_key.is_none()
                                && selectable
                                    .is_some_and(|id| self.edit_text_key(root, id, &stroke))
                            || matches!(
                                stroke.key,
                                KeyCode::Home | KeyCode::End | KeyCode::PageUp | KeyCode::PageDown
                            ) && self.scroll_key(path, &stroke))
                {
                    true
                } else {
                    let plain = !stroke.modifiers.shortcut();
                    match (&stroke.key, plain, editing) {
                        (Tab, true, _) => {
                            if let Some(menu) = self
                                .top_interactive_overlay_for(root, target.or(scope))
                                .filter(|menu| {
                                    menu.kind == LayerKind::Menu
                                        && menu.managed_dismissal
                                        && target
                                            .is_none_or(|node| self.layer_contains_hit(*menu, node))
                                })
                            {
                                self.input.control_key = Some(menu.root);
                                true
                            } else {
                                self.tab_focus(root, stroke.modifiers.shift)
                            }
                        }
                        (Arrow(_), true, None)
                            if target.is_some_and(|id| self.interactive_viewport(id)) =>
                        {
                            self.bubble(path, &EventKind::KeyDown, source)
                        }
                        (Arrow(dir), true, None) => {
                            self.navigate_input(root, seat, *dir, false)
                                || owns_text_key.is_none()
                                    && selectable
                                        .is_some_and(|id| self.edit_text_key(root, id, &stroke))
                                || !stroke.modifiers.shift && self.scroll_key(path, &stroke)
                        }
                        (Space, true, None) if !repeat => {
                            activate(self) || self.scroll_key(path, &stroke)
                        }
                        (Enter | KeyCode::NumpadEnter | KeyCode::GamepadSouth, true, None)
                            if !repeat =>
                        {
                            activate(self)
                        }
                        _ => {
                            let handled = self.bubble(path, &EventKind::KeyDown, source)
                                | (owns_text_key.is_none()
                                    && selectable
                                        .is_some_and(|id| self.edit_text_key(root, id, &stroke)));
                            accepts_text =
                                editing.is_some_and(|id| self.is_text_editing(id)) && !handled;
                            if accepts_text && let Some(id) = editing {
                                self.resume_text_ime(root, id);
                            }
                            handled || editing.is_some() && plain
                        }
                    }
                }
            }
            KeyUp { .. } if released_space.is_some() => {
                self.input.control_key = released_space.flatten();
                true
            }
            KeyUp { stroke } => self.bubble(
                path,
                &EventKind::KeyUp,
                if stroke.key.is_gamepad() {
                    ChangeSource::Gamepad
                } else {
                    ChangeSource::Keyboard
                },
            ),
            _ => false,
        };
        InputResponse {
            consumed: consumed || scope.is_some(),
            accepts_text,
            target: self
                .focused_for_seat(seat)
                .filter(|&id| self.can_interact_for_seat(root, seat, id, Interaction::Focus)),
            ..Default::default()
        }
    }
    pub(super) fn navigate_input(
        &mut self,
        root: NodeId,
        seat: SeatId,
        direction: NavDirection,
        editing: bool,
    ) -> bool {
        let focused = self.focused_for_seat(seat);
        if focused.is_some_and(|id| {
            self.interactive_viewport(id)
                && self.can_interact_for_seat(root, seat, id, Interaction::Focus)
        }) {
            return false;
        }
        self.input.navigation = Some(direction);
        if editing {
            return true;
        }
        let navigated = self.spatial_focus(root, seat, direction);
        if let Some(id) = focused.filter(|&id| {
            self.focused_for_seat(seat) == Some(id)
                && self.can_interact_for_seat(root, seat, id, Interaction::Focus)
        }) {
            let source = self.active_input_device_for_seat(seat).source();
            let _ = self.emit_cue(id, CueTrigger::Boundary, source, seat, self.center(id));
        }
        navigated
    }
}
