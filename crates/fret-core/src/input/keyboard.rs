use std::time::Duration;

use super::{
    ActiveInputDevice, CaptureIntercept, ChangeSource, CommitPolicy, CueTrigger, HitFilter,
    InputEvent, InputPath, InputResponse, KeyCode, KeyStroke, NavDirection, RoutingReason, SeatId,
};
use crate::EventKind;
use crate::{
    InputRoutePolicy, NodeId, OccupantId, RoutingVerdict, UiTree,
    behaviors::{DismissReason, Interaction, LayerKind},
    semantics::SemanticsRole,
    text::ImeCommitStamp,
    tree::accessors,
};
use smallvec::SmallVec;

const IME_CONFIRM_HANDOFF: Duration = Duration::from_millis(120);

#[derive(Debug)]
struct EndingComposition {
    session: (NodeId, SeatId),
    editor: OccupantId,
    focus_revision: u64,
    deadline: f64,
    allow_escape: bool,
}

#[derive(Debug, Default)]
pub(super) struct ImeOwnership {
    // Retain the origin until the queued commit arrives, even if focus or the range is retired.
    dispatched: SmallVec<[(NodeId, ImeCommitStamp); 1]>,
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
        self.ending.retain(|ending| ending.editor.node != node);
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
    pub(crate) fn finish_dispatched_composition(&mut self, editor: NodeId) {
        self.clear_dispatched_composition_for_seat(self.event_seat(), editor);
    }

    pub(crate) fn clear_dispatched_composition_for_seat(&mut self, seat: SeatId, editor: NodeId) {
        self.input
            .ime
            .dispatched
            .retain(|(_, stamp)| stamp.editor() != editor || stamp.seat() != seat);
    }

    /// Clears the pending confirm-key handoff after a native IME consumes its terminating key.
    /// Keys already held by an IME keep their repeat and release ownership.
    pub fn finish_ime_key_sequence(&mut self, root: NodeId) {
        self.input
            .ime
            .ending
            .retain(|ending| ending.session.0 != root);
    }

    pub(super) fn finish_ime_key_sequence_for_seat(&mut self, root: NodeId, seat: SeatId) {
        self.input
            .ime
            .ending
            .retain(|ending| ending.session != (root, seat));
    }

    pub(super) fn retire_ime_seat(&mut self, seat: SeatId) {
        self.input
            .ime
            .dispatched
            .retain(|(_, stamp)| stamp.seat() != seat);
        self.input
            .ime
            .ending
            .retain(|ending| ending.session.1 != seat);
        self.input.ime.held.retain(|(_, owner, _)| *owner != seat);
        self.input.ime.confirmed.retain(|(_, owner)| *owner != seat);
        self.input
            .dismiss_keys
            .retain(|(_, owner, _)| *owner != seat);
    }

    fn ending_composition(&self, root: NodeId, seat: SeatId) -> Option<&EndingComposition> {
        let editor = self.focused_text_editor(root, seat)?;
        if !self.is_text_editing(editor) || !self.window_has_focus(root) {
            return None;
        }
        self.input.ime.ending.iter().find(|ending| {
            ending.session == (root, seat)
                && ending.editor.node == editor
                && ending.editor.is_live_in(self)
                && ending.focus_revision == self.focus_revision_for_seat(seat)
                && self.input_time() < ending.deadline
        })
    }

    /// Reports whether an IME candidate owns this input before platform shortcuts run.
    pub fn ime_owns_input(&self, root: NodeId, event: &InputEvent) -> bool {
        let seat = event.explicit_seat().unwrap_or_else(|| self.event_seat());
        self.ime_owns_input_for_seat(root, seat, event)
    }

    fn ime_owns_input_for_seat(&self, root: NodeId, seat: SeatId, event: &InputEvent) -> bool {
        let editor = self.focused_text_editor(root, seat);
        let composing = editor
            .and_then(|id| self.selection_edit(id))
            .is_some_and(|edit| edit.composing());
        let active_round = editor.is_some_and(|id| self.text_commit_is_ime(id));
        match event {
            InputEvent::KeyDown { stroke, repeat } => {
                *repeat && self.input.ime.held_key(root, seat, stroke).is_some()
                    || composing
                    || composition_key(stroke) && stroke.key == KeyCode::Escape && active_round
                    || composition_key(stroke)
                        && self.ending_composition(root, seat).is_some_and(|ending| {
                            ending.allow_escape || stroke.key != KeyCode::Escape
                        })
            }
            InputEvent::KeyUp { stroke } => self.input.ime.held_key(root, seat, stroke).is_some(),
            InputEvent::Confirm { .. } | InputEvent::Navigate { .. } => composing,
            InputEvent::Cancel { .. } => active_round,
            _ => false,
        }
    }

    fn route_ime_ownership(&mut self, root: NodeId, event: &InputEvent) -> Option<InputResponse> {
        let seat = self.event_seat();
        let target = self.focused_text_editor(root, seat);
        let composing = target
            .and_then(|id| self.selection_edit(id))
            .is_some_and(|edit| edit.composing());
        let owned = self.ime_owns_input_for_seat(root, seat, event);
        let session = (root, seat);
        let ending = target
            .filter(|&id| match event {
                InputEvent::TextCommit(_) => self.text_commit_is_ime(id),
                InputEvent::ImePreedit { text, .. } => text.is_empty() && composing,
                _ => false,
            })
            .and_then(|editor| self.occupant_id(editor))
            .map(|editor| EndingComposition {
                session,
                editor,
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
        if (matches!(event, InputEvent::Cancel { .. })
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

    pub(super) fn shortcuts_accept_input(&self, root: NodeId, seat: SeatId) -> bool {
        self.is_available(root)
            && self.window_has_focus(root)
            && !self
                .input
                .captures
                .iter()
                .any(|capture| (capture.surface, capture.seat.seat) == (root, seat))
            && !self
                .active_transfer_drags()
                .any(|transfer| (transfer.surface, transfer.session.seat()) == (root, seat))
            && !self
                .focused_text_editor(root, seat)
                .and_then(|id| self.selection_edit(id))
                .is_some_and(|edit| edit.composing())
    }

    pub(super) fn shortcut_is_editing(&self, root: NodeId, seat: SeatId) -> bool {
        self.focused_text_editor(root, seat).is_some()
    }

    accessors! {
        /// Reports whether the surface needs first refusal on keyboard input.
        pub fn wants_keyboard(&self, root: NodeId) -> bool = self.pending_key_chords().any(|pending| pending.surface == root)
            || [self.layer_input_scope_for(root, self.focused()),
            self.focused().filter(|&id| self.is_text_editing(id) || self.interactive_viewport(id)
                || self.is_text_input(id) && self.selection_edit(id).is_some()
                || self.routed_ancestors(root, id).any(|node| self.has_control_keys(node) || self.styles.flags[node].scrolls()))]
            .into_iter().flatten().any(|id| self.can_interact_in(root, id, Interaction::Restore));
    }

    pub(crate) fn clear_dismiss_key(&mut self, root: NodeId) {
        self.input.dismiss_keys.retain(|key| key.0 != root);
        self.clear_space_press_where(|_, surface, _, _| surface == root);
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
        let seat = self.event_seat();
        let Some(index) = self
            .input
            .dismiss_keys
            .iter()
            .position(|&(surface, owner, key)| {
                (surface, owner) == (root, seat)
                    && match (key, stroke.physical_key) {
                        (Some(held), Some(received)) => held == received,
                        _ => stroke.key == KeyCode::Escape,
                    }
            })
        else {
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
        self.register_surface_scope(root);
        let (verdict, response) = self.route_keyboard::<TRACE>(root, event, path, hit_filter);
        if TRACE && let Some(control) = self.input.control_key {
            self.trace_handler(control);
        }
        response.with_verdict(verdict)
    }

    /// The most recent dispatch outcome. Prefer the event's own [`InputResponse::verdict`].
    pub fn last_routing_verdict(&self) -> Option<RoutingVerdict> {
        self.input
            .keymap
            .last_routing_verdict
            .map(|(_, _, verdict)| verdict)
    }

    /// The most recent dispatch outcome if it belongs to this surface and seat.
    pub fn last_routing_verdict_for(
        &self,
        surface: NodeId,
        seat: SeatId,
    ) -> Option<RoutingVerdict> {
        let (root, owner, verdict) = self.input.keymap.last_routing_verdict?;
        ((root, owner) == (surface, seat)).then_some(verdict)
    }

    fn route_keyboard<const TRACE: bool>(
        &mut self,
        root: NodeId,
        event: InputEvent,
        path: &mut InputPath,
        hit_filter: Option<&HitFilter<'_>>,
    ) -> (RoutingVerdict, InputResponse) {
        use InputEvent::*;
        use KeyCode::{Arrow, Enter, Escape, Modifier, Space, Tab};
        use RoutingVerdict::*;
        let seat = self.event_seat();
        let primary = seat == SeatId::PRIMARY;
        let event = match event {
            GamepadButton {
                button,
                pressed,
                repeat,
                ..
            } => {
                if !button.is_gamepad() {
                    return (CleanupOnly, InputResponse::default());
                }
                let stroke = KeyStroke::logical(button, crate::Modifiers::default());
                if pressed {
                    KeyDown { stroke, repeat }
                } else {
                    KeyUp { stroke }
                }
            }
            other => other,
        };
        match &event {
            Navigate { direction, .. } => self.note_nav_direction(root, seat, *direction),
            KeyDown { stroke, .. } => match stroke.key {
                Arrow(direction) => self.note_nav_direction(root, seat, direction),
                Escape => {
                    self.cancel_nav_continuation(root, seat);
                }
                _ => {}
            },
            Cancel { .. } => {
                self.cancel_nav_continuation(root, seat);
            }
            _ => {}
        }
        let available = self.is_available(root);
        let window_focused = self.window_has_focus(root);
        let composition = if matches!(event, TextCommit(_)) {
            match super::take_by(&mut self.input.ime.dispatched, |(_, stamp)| {
                stamp.seat() == seat
            }) {
                Some((surface, stamp))
                    if surface == root
                        && window_focused
                        && self.focused_text_editor(root, seat) == Some(stamp.editor())
                        && self.capture_ime_commit_for_seat(root, seat, stamp.editor())
                            == Some(stamp) =>
                {
                    Some(stamp)
                }
                Some(_) => {
                    let scope = self.focus_trap(root, seat);
                    if let Some(scope) = scope {
                        let target = self.focused_for_seat(seat).filter(|&id| {
                            self.can_interact_for_seat(root, seat, id, Interaction::Focus)
                        });
                        if TRACE {
                            self.trace_decision(RoutingReason::ModalTrap, Some(scope), target);
                        }
                        return (
                            ControlDefault,
                            InputResponse {
                                consumed: true,
                                target,
                                ..Default::default()
                            },
                        );
                    }
                    return (CleanupOnly, InputResponse::default());
                }
                None => None,
            }
        } else {
            None
        };
        if matches!(
            event,
            KeyDown { .. } | KeyUp { .. } | Confirm { .. } | Navigate { .. }
        ) && !(available && window_focused)
        {
            if TRACE {
                self.trace_hit_path(root, self.focused_for_seat(seat));
                self.trace_decision(RoutingReason::WindowInactive, Some(root), None);
            }
            let mut released = false;
            if let KeyUp { stroke } = &event {
                released = self.release_control_space(root, seat, stroke).is_some();
                released |= self.owns_dismiss_key(root, &event);
                if let Some(index) = self.input.ime.held_key(root, seat, stroke) {
                    self.input.ime.held.swap_remove(index);
                    released = true;
                }
            }
            self.cancel_key_chord_for_mount(root, seat, None);
            return (CleanupOnly, InputResponse::routed(None, released));
        }
        if let KeyDown { stroke, .. } | KeyUp { stroke } = &event
            && !stroke.key.is_gamepad()
            && seat == SeatId::PRIMARY
        {
            self.set_input_modifiers(stroke.modifiers);
        }
        let released_space = match &event {
            KeyUp { stroke } => self.release_control_space(root, seat, stroke),
            KeyDown { stroke, .. } if stroke.key == Escape && !stroke.modifiers.shortcut() => {
                self.clear_space_press_where(|_, surface, press_seat, _| {
                    surface == root && press_seat.seat == seat
                });
                None
            }
            Cancel { .. } => {
                self.clear_space_press_where(|_, surface, press_seat, _| {
                    surface == root && press_seat.seat == seat
                });
                None
            }
            _ => None,
        };
        if let Some(response) = self.route_ime_ownership(root, &event) {
            if TRACE {
                self.trace_hit_path(root, response.target.or(self.focused_for_seat(seat)));
                self.trace_decision(RoutingReason::ImePreedit, response.target, response.target);
            }
            return (Ime, response);
        }
        if self.owns_dismiss_key(root, &event) {
            if TRACE {
                self.trace_hit_path(root, self.focused_for_seat(seat));
            }
            return (CleanupOnly, InputResponse::routed(None, true));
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
                        .focused_text_editor(root, seat)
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
        let scope = self.focus_trap(root, seat);
        let allowed = |id| self.can_interact_for_seat(root, seat, id, Interaction::Focus);
        let target = self.focused_for_seat(seat).filter(|&id| allowed(id));
        let route_policy = self.focused_input_route_policy(root, seat);
        if !route_policy.allows_ui()
            && scope.is_none()
            && matches!(
                event,
                KeyDown { .. } | KeyUp { .. } | Navigate { .. } | Confirm { .. } | Cancel { .. }
            )
            && available
            && window_focused
        {
            if TRACE {
                self.trace_hit_path(root, target);
            }
            self.cancel_key_chord_for_mount(root, seat, None);
            return if released_space.is_some() {
                (CleanupOnly, InputResponse::routed(target, true))
            } else {
                (PassToEngine, InputResponse::default())
            };
        }
        let source = self.active_input_device_for_seat(seat).source();
        if let Some(id) = target.or(scope).or(Some(root)).filter(|&id| allowed(id)) {
            self.route(root, id, path);
        }
        if TRACE {
            self.trace_path(path);
        }
        if let Some(id) = target
            && !self.is_text_editing(id)
            && available
            && window_focused
            && route_policy.allows_ui()
            && self.is_text_input(id)
            && self.can_interact_for_seat(root, seat, id, Interaction::Edit)
            && self.current_text_edit(id).is_some_and(|edit| match &event {
                ImePreedit { text, .. } => !text.is_empty() && edit.accepts_preedit(),
                TextCommit(text) => !text.is_empty() && edit.accepts_direct_commit(),
                KeyDown { stroke, .. } => {
                    !stroke.modifiers.shortcut()
                        && matches!(
                            stroke.key,
                            KeyCode::Character(_)
                                | KeyCode::Backspace
                                | KeyCode::Delete
                                | KeyCode::Space
                        )
                        || stroke.primary_letter_for(self.shortcut_platform(), b'v')
                }
                _ => false,
            })
        {
            let _ = self.begin_text_for_seat(root, seat, id);
        }
        let editor = target
            .filter(|&id| self.visible_text_seat(root, id) == Some(seat))
            .and_then(|id| self.selection_edit(id));
        let composing = editor.is_some_and(|edit| edit.composing());
        let selectable = target.filter(|_| editor.is_some());
        let editing = selectable.filter(|&id| self.is_text_editing(id));
        if route_policy.allows_ui()
            && !composing
            && matches!(event, KeyDown { .. } | KeyUp { .. })
            && let Some(intercepted) = self.capture_route(path, CaptureIntercept::KEY, source)
        {
            if TRACE {
                self.trace_decision(RoutingReason::Capture, Some(intercepted), Some(intercepted));
            }
            if matches!(event, KeyDown { .. }) {
                self.cancel_key_chord_for_mount(root, seat, None);
            }
            return (Capture, InputResponse::routed(Some(intercepted), true));
        }
        let cancel = matches!(event, Cancel { .. })
            || matches!(&event,
            KeyDown { stroke, repeat: false } if stroke.key == Escape && !stroke.modifiers.shortcut());
        let activate = |tree: &mut Self, allow_menu_opener: bool| {
            let mut opener_path = InputPath::new();
            let (id, path) = if let Some(id) = target {
                (id, path.as_slice())
            } else {
                let Some(opener) = scope
                    .filter(|_| allow_menu_opener && tree.focused_for_seat(seat).is_none())
                    .filter(|&scope| {
                        tree.layers().layer(scope).is_some_and(|layer| {
                            layer.kind == LayerKind::Menu && layer.toggle_opener
                        })
                    })
                    .and_then(|scope| tree.layer_logical_opener(scope))
                    .map(|opener| opener.node)
                    .filter(|&id| {
                        tree.can_interact_for_seat(root, seat, id, Interaction::Activate)
                    })
                else {
                    return false;
                };
                tree.route(root, opener, &mut opener_path);
                (opener, opener_path.as_slice())
            };
            let point = tree.center(id);
            let handled = tree.activate(root, path, source, seat, point, None)
                | path
                    .iter()
                    .any(|&id| tree.emit_cue(id, CueTrigger::Confirm, source, seat, point));
            if TRACE
                && handled
                && let Some(owner) = tree.input.activation
            {
                tree.trace_handler(owner);
            }
            handled
        };
        let ime_input = matches!(event, ImePreedit { .. })
            || matches!(event, TextCommit(_))
                && editing.is_some_and(|id| self.text_commit_is_ime(id));
        let rejected_ime_text = ime_input && matches!(&event, TextCommit(text) if text.is_empty());
        let cleanup = matches!(event, WindowFocus(_)) || released_space == Some(None);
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
                self.focus_text_sessions_for_window(root)
            }
            ImePreedit {
                text,
                selection_utf16,
            } if window_focused || text.is_empty() && composing => editing.is_some_and(|id| {
                let changed = self.preedit_text(root, id, &text, selection_utf16);
                if changed {
                    if let Some(stamp) = self.capture_ime_commit_for_seat(root, seat, id) {
                        self.input
                            .ime
                            .dispatched
                            .retain(|(_, previous)| previous.seat() != seat);
                        self.input.ime.dispatched.push((root, stamp));
                    }
                    self.cancel_key_chord_for_mount(root, seat, None);
                }
                changed
            }),
            TextCommit(text) if window_focused || composing => {
                let accepted = if let Some(stamp) = composition {
                    self.commit_ime_text(root, stamp, &text, ChangeSource::Keyboard)
                } else {
                    editing
                        .is_some_and(|id| self.commit_text(root, id, &text, ChangeSource::Keyboard))
                };
                if accepted {
                    self.cancel_key_chord_for_mount(root, seat, None);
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
                        && (self.is_within(editor, layer.root)
                            || layer
                                .anchor
                                .is_some_and(|anchor| self.is_within(editor, anchor)))
                });
                let mount = target
                    .or(scope)
                    .and_then(|node| self.mount_scope(node))
                    .filter(|_| self.active_modal(root).is_none());
                let chord_cancelled =
                    available && self.cancel_key_chord_for_mount(root, seat, mount);
                let interrupted = chord_cancelled
                    || (if let Some(mount) = mount {
                        self.cancel_mount_pointers(root, mount, seat)
                    } else {
                        self.cancel_seat_pointers(root, seat)
                    })
                    || !editor_overlay
                        && editing.is_some_and(|id| self.cancel_text_draft(root, id, source));
                let dismiss = dismiss.filter(|_| !interrupted);
                if !interrupted {
                    let closes_menu = dismiss.is_some_and(|layer| layer.kind == LayerKind::Menu);
                    if let Some(tooltip) = menu_tooltip.filter(|_| closes_menu) {
                        self.dismiss_layer(tooltip, DismissReason::Escape, source, seat);
                    }
                    let tooltip_closed =
                        primary && self.dismiss_visible_tooltip(root, target.or(scope));
                    if protected_child || tooltip_closed && !closes_menu {
                        return (ControlDefault, InputResponse::routed(target, true));
                    }
                }
                if let Some(layer) = dismiss.filter(|layer| layer.needs_dismiss_receipt()) {
                    let consumed = self.dismiss_layer(layer, DismissReason::Escape, source, seat);
                    if consumed && let KeyDown { ref stroke, .. } = event {
                        let key = (root, seat, stroke.physical_key);
                        if !self.input.dismiss_keys.contains(&key) {
                            self.input.dismiss_keys.push(key);
                        }
                    }
                    return (ControlDefault, InputResponse::routed(target, consumed));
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
                    || self.bubble::<TRACE>(path, &EventKind::Cancel, source, None)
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
                let consumed = activate(self, false);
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
                    return (ControlDefault, response);
                }
                let owns_text_key = selectable.filter(|&id| {
                    editing.is_some()
                        || self.is_text_input(id)
                        || stroke.primary_letter_for(self.shortcut_platform(), b'a')
                });
                if editing.is_some() && self.claim_control_key(path, &stroke, true, true) {
                    self.cancel_key_chord_for_mount(root, seat, None);
                    return (ControlDefault, InputResponse::routed(target, true));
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
                    self.cancel_key_chord_for_mount(root, seat, None);
                    return (
                        ControlDefault,
                        InputResponse::routed(self.focused_for_seat(seat), true),
                    );
                }
                if editing.is_some_and(|id| self.edit_history_key(root, id, &stroke)) {
                    self.cancel_key_chord_for_mount(root, seat, None);
                    return (ControlDefault, InputResponse::routed(target, true));
                }
                if owns_text_key.is_some_and(|id| self.edit_text_key(root, id, &stroke)) {
                    self.cancel_key_chord_for_mount(root, seat, None);
                    self.bubble::<TRACE>(path, &EventKind::KeyDown, source, None);
                    return (ControlDefault, InputResponse::routed(target, true));
                }
                if stroke.opens_context_menu()
                    && let Some(menu) = path.iter().copied().find(|&id| {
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
                    if TRACE {
                        self.trace_handler(menu);
                    }
                    self.cancel_key_chord_for_mount(root, seat, None);
                    return (ControlDefault, InputResponse::routed(target, true));
                }
                if let Some(verdict) = path.first().copied().and_then(|source| {
                    self.dispatch_keymap::<TRACE>(root, target, source, &stroke, repeat, hit_filter)
                }) {
                    self.input.keymap_claimed = true;
                    return (verdict, InputResponse::routed(target, true));
                }
                if editing.is_none()
                    && (target.is_some() && self.claim_control_key(path, &stroke, true, false)
                        || stroke.modifiers.shift
                            && matches!(stroke.key, Arrow(_) | KeyCode::Home | KeyCode::End)
                            && owns_text_key.is_none()
                            && selectable.is_some_and(|id| self.edit_text_key(root, id, &stroke))
                        || matches!(
                            stroke.key,
                            KeyCode::Home | KeyCode::End | KeyCode::PageUp | KeyCode::PageDown
                        ) && self.scroll_key::<TRACE>(path, &stroke))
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
                                self.tab_focus_for_seat(root, seat, stroke.modifiers.shift)
                            }
                        }
                        (Arrow(_), true, None)
                            if target.is_some_and(|id| self.interactive_viewport(id)) =>
                        {
                            self.bubble::<TRACE>(path, &EventKind::KeyDown, source, None)
                        }
                        (Arrow(dir), true, None) => {
                            self.navigate_input(root, seat, *dir, false)
                                || owns_text_key.is_none()
                                    && selectable
                                        .is_some_and(|id| self.edit_text_key(root, id, &stroke))
                                || !stroke.modifiers.shift
                                    && self.scroll_key::<TRACE>(path, &stroke)
                        }
                        (Space, true, None) if !repeat => {
                            activate(self, false) || self.scroll_key::<TRACE>(path, &stroke)
                        }
                        (Enter | KeyCode::NumpadEnter | KeyCode::GamepadSouth, true, None)
                            if !repeat =>
                        {
                            activate(self, !stroke.key.is_gamepad())
                        }
                        _ => {
                            let handled =
                                self.bubble::<TRACE>(path, &EventKind::KeyDown, source, None)
                                    | (owns_text_key.is_none()
                                        && selectable.is_some_and(|id| {
                                            self.edit_text_key(root, id, &stroke)
                                        }));
                            accepts_text =
                                editing.is_some_and(|id| self.is_text_editing(id)) && !handled;
                            if accepts_text && let Some(id) = editing {
                                self.resume_text_ime(root, id);
                                if !self.text_commit_is_ime(id) {
                                    self.input
                                        .ime
                                        .dispatched
                                        .retain(|(_, stamp)| stamp.seat() != seat);
                                }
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
            KeyUp { stroke } => self.bubble::<TRACE>(
                path,
                &EventKind::KeyUp,
                if stroke.key.is_gamepad() {
                    ChangeSource::Gamepad
                } else {
                    ChangeSource::Keyboard
                },
                None,
            ),
            _ => false,
        };
        if TRACE
            && !consumed
            && let Some(scope) = scope
        {
            self.trace_decision(RoutingReason::ModalTrap, Some(scope), path.first().copied());
        }
        let consumed = consumed || scope.is_some();
        let verdict = if cleanup || !(available && window_focused) {
            CleanupOnly
        } else if ime_input {
            if editing.is_some() { Ime } else { CleanupOnly }
        } else if consumed || (!path.is_empty() && route_policy != InputRoutePolicy::EngineOnly) {
            ControlDefault
        } else if route_policy == InputRoutePolicy::UiOnly {
            CleanupOnly
        } else {
            PassToEngine
        };
        (
            verdict,
            InputResponse {
                consumed: consumed
                    || route_policy == InputRoutePolicy::UiOnly && available && window_focused,
                accepts_text,
                ime_owned: rejected_ime_text && consumed,
                target: self
                    .focused_for_seat(seat)
                    .filter(|&id| self.can_interact_for_seat(root, seat, id, Interaction::Focus)),
                ..Default::default()
            },
        )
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

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    };

    use super::*;
    use crate::{
        ActionId, CommandAvailability, CommandDescriptor, FocusMode, FrameDiagnosticRecord,
        FrameDiagnosticSink, FrameStage, KeyBinding, KeyChord, NodeKind, NodeStyle,
        ShortcutPlatform, TreeId,
        input::{CaptureRule, ControlKeys},
    };

    #[derive(Default)]
    struct VerdictLog(Mutex<Vec<FrameDiagnosticRecord>>);

    impl FrameDiagnosticSink for VerdictLog {
        fn on_stage_boundary(
            &self,
            _: TreeId,
            _: u64,
            _: FrameStage,
            records: &[FrameDiagnosticRecord],
        ) {
            self.0.lock().unwrap().extend_from_slice(records);
        }
    }

    fn key_down(stroke: KeyStroke) -> InputEvent {
        InputEvent::KeyDown {
            stroke,
            repeat: false,
        }
    }

    #[test]
    fn each_keyboard_event_publishes_one_verdict_from_its_winning_owner() {
        use RoutingVerdict::*;

        let mut tree = UiTree::new();
        let root = tree.spawn(NodeKind::Box, NodeStyle::default());
        let style = || NodeStyle::default().with(|style| style.focus_mode = FocusMode::All);
        let target = tree.spawn_child(root, NodeKind::Box, style()).unwrap();
        let editor = tree
            .spawn_child(root, NodeKind::Text("text".into()), style())
            .unwrap();
        assert!(tree.set_focus_in(root, target));
        let log = Arc::new(VerdictLog::default());
        tree.set_diagnostic_sink(Some(log.clone()));
        let send = |tree: &mut UiTree, event: InputEvent, verdict| {
            let response = tree.dispatch(root, event, Default::default());
            assert_eq!(response.verdict, verdict);
            assert_eq!(tree.last_routing_verdict(), Some(verdict));
            assert_eq!(
                tree.last_routing_verdict_for(root, SeatId::PRIMARY),
                Some(verdict)
            );
            assert_eq!(tree.last_routing_verdict_for(root, SeatId(1)), None);
            tree.flush_diagnostics(1, FrameStage::InputArbitration);
            assert_eq!(
                std::mem::take(&mut *log.0.lock().unwrap()),
                [FrameDiagnosticRecord::RoutingVerdict {
                    surface_root: root,
                    seat: SeatId::PRIMARY,
                    verdict
                }]
            );
            response
        };

        let f2 = KeyStroke::logical(KeyCode::Function(2), Default::default());
        assert!(!send(&mut tree, key_down(f2.clone()), ControlDefault).consumed);
        tree.set_control_keys(target, ControlKeys::F2);
        assert!(send(&mut tree, key_down(f2.clone()), ControlDefault).consumed);
        assert_eq!(tree.input_control_key(), Some(target));
        tree.set_capture_rules(
            root,
            &[CaptureRule {
                events: CaptureIntercept::KEY,
                action: None,
                stop: true,
            }],
        );
        assert_eq!(send(&mut tree, key_down(f2), Capture).target, Some(root));
        tree.set_capture_rules(root, &[]);

        let platform = ShortcutPlatform::Control;
        tree.set_shortcut_platform(platform);
        let close =
            KeyStroke::logical(KeyCode::Character("w".into()), platform.primary_modifiers());
        let command = ActionId(1);
        tree.commands_mut()
            .register(CommandDescriptor::new(command, "Test command"));
        let live = Arc::new(AtomicBool::new(true));
        let authorized = Arc::clone(&live);
        tree.commands_mut().set_context_validator(move |_, _| {
            authorized
                .load(Ordering::Relaxed)
                .then_some(())
                .ok_or_else(|| "retired".into())
        });
        let chord = KeyChord::new([close.clone().into(), close.clone().into()]).unwrap();
        tree.keymap_mut().bind(KeyBinding::new(chord, command));
        assert!(send(&mut tree, key_down(close.clone()), ChordPrefix).consumed);
        assert!(tree.input_keymap_claimed());
        assert_eq!(tree.input_control_key(), None);
        assert!(tree.pending_actions().is_empty());

        live.store(false, Ordering::Relaxed);
        assert!(send(&mut tree, key_down(close.clone()), Command).consumed);
        assert!(tree.input_keymap_claimed());
        assert!(tree.pending_key_chord().is_none());
        assert!(tree.pending_actions().is_empty());
        live.store(true, Ordering::Relaxed);

        tree.keymap_mut().clear();
        tree.commands_mut().register(
            CommandDescriptor::new(command, "Disabled command").with_enablement(|_, _, _| false),
        );
        tree.keymap_mut()
            .bind(KeyBinding::new(KeyChord::single(close.clone()), command));
        assert!(send(&mut tree, key_down(close.clone()), Command).consumed);
        assert!(tree.input_keymap_claimed());
        assert_eq!(tree.input_control_key(), None);
        assert!(matches!(
            tree.input.shortcut_availability,
            Some(CommandAvailability::Disabled { .. })
        ));
        assert!(tree.pending_actions().is_empty());

        assert!(tree.set_focus_in(root, editor));
        tree.set_text_editing(editor, true);
        let preedit = InputEvent::ImePreedit {
            text: "あ".into(),
            selection_utf16: None,
        };
        assert!(send(&mut tree, preedit, Ime).consumed);
        let enter = KeyStroke::logical(KeyCode::Enter, Default::default());
        assert!(send(&mut tree, key_down(enter), Ime).ime_owned);
        send(&mut tree, InputEvent::WindowFocus(false), CleanupOnly);
        assert!(!send(&mut tree, key_down(close), CleanupOnly).consumed);
    }

    #[test]
    fn active_stack_policy_controls_keyboard_handoff() {
        let mut tree = UiTree::new();
        let root = tree.spawn(NodeKind::Box, NodeStyle::default());
        let stack = tree
            .spawn_child(root, NodeKind::Box, NodeStyle::default())
            .unwrap();
        let target = tree
            .spawn_child(
                stack,
                NodeKind::Box,
                NodeStyle::default().with(|style| style.focus_mode = FocusMode::All),
            )
            .unwrap();
        tree.set_control_keys(target, ControlKeys::F2);
        assert!(tree.set_focus_in(root, target));
        for (policy, key, expected, consumed) in [
            (
                InputRoutePolicy::UiOnly,
                3,
                RoutingVerdict::ControlDefault,
                true,
            ),
            (
                InputRoutePolicy::UiThenEngine,
                3,
                RoutingVerdict::ControlDefault,
                false,
            ),
            (
                InputRoutePolicy::UiThenEngine,
                2,
                RoutingVerdict::ControlDefault,
                true,
            ),
            (
                InputRoutePolicy::EngineOnly,
                2,
                RoutingVerdict::PassToEngine,
                false,
            ),
        ] {
            tree.set_active_stack_scope(stack, Some(policy)).unwrap();
            let event = key_down(KeyStroke::logical(
                KeyCode::Function(key),
                Default::default(),
            ));
            assert_eq!(
                tree.dispatch(root, event, Default::default()).consumed,
                consumed
            );
            assert_eq!(tree.last_routing_verdict(), Some(expected));
        }
    }
}
