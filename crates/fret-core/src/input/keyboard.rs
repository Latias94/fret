use super::{
    ActionId, ActiveInputDevice, CaptureIntercept, ChangeSource, ContextTag, CueTrigger,
    InputEvent, InputPath, InputResponse, KeyBinding, KeyChord, KeyCode, KeyStroke, NavDirection,
    SeatId,
};
use crate::EventKind;
use crate::{
    NodeId, UiTree,
    behaviors::Interaction,
    tree::{accessors, records},
};

records! {
    #[derive(Default)]
    pub struct Keymap { bindings: Vec<KeyBinding>, pending: Option<KeyStroke> }
}

impl Keymap {
    pub fn bind(&mut self, binding: KeyBinding) {
        self.bindings.push(binding);
        self.pending = None;
    }
    accessors! { pub fn clear(&mut self) -> () = { self.bindings.clear(); self.pending = None; }; }
    fn resolve(
        &mut self,
        stroke: &KeyStroke,
        repeat: bool,
        editing: bool,
        depth: impl Fn(&ContextTag) -> Option<usize>,
        globals: bool,
    ) -> Option<Option<ActionId>> {
        let pending = if repeat { None } else { self.pending.take() };
        let typing = editing && !stroke.modifiers.shortcut();
        let candidates = self.bindings.iter().filter_map(|binding| {
            if repeat && !binding.repeat || typing && !binding.allow_in_text_input {
                return None;
            }
            let (followed, complete) = match &binding.chord {
                KeyChord::Sequence(first, next)
                    if pending
                        .as_ref()
                        .is_some_and(|pending| first.matches(pending))
                        && next.matches(stroke) =>
                {
                    (true, true)
                }
                KeyChord::Single(first) if first.matches(stroke) => (false, true),
                KeyChord::Sequence(first, _) if first.matches(stroke) && !repeat => (false, false),
                _ => return None,
            };
            let depth = binding
                .context
                .as_ref()
                .map_or_else(|| globals.then_some(0), &depth)?;
            Some((
                (followed, binding.layer, depth),
                complete.then_some(binding.action),
            ))
        });
        let (_, action) = candidates.max_by_key(|(score, _)| *score)?;
        if action.is_none() {
            self.pending = Some(stroke.clone());
        }
        Some(action)
    }
}

impl UiTree {
    accessors! {
        pub fn keymap(&self) -> &Keymap = &self.input.keymap;
        pub fn keymap_mut(&mut self) -> &mut Keymap = &mut self.input.keymap;
        /// Reports whether the surface needs first refusal on keyboard input.
        pub fn wants_keyboard(&self, root: NodeId) -> bool = [self.layer_input_scope(root),
            self.focused().filter(|&id| self.is_text_editing(id) || self.interactive_viewport(id)
                || self.routed_ancestors(root, id).any(|node| self.has_control_keys(node) || self.styles.flags[node].scrolls()))]
            .into_iter().flatten().any(|id| self.can_interact_in(root, id, Interaction::Restore));
        pub fn set_key_context(&mut self, id: NodeId, context: Option<ContextTag>) -> () = {
            if let Some(node) = self.input_node(id, context.is_some()) { node.context = context; }
            self.reset_key_chord();
        };
        pub(crate) fn reset_key_chord(&mut self) -> () = self.input.keymap.pending = None;
    }

    pub(super) fn dispatch_keys(
        &mut self,
        root: NodeId,
        event: InputEvent,
        path: &mut InputPath,
    ) -> InputResponse {
        use InputEvent::*;
        use KeyCode::{Arrow, Enter, Escape, Modifier, Space, Tab};
        let seat = event.seat();
        let primary = seat == SeatId::PRIMARY;
        let available = self.is_available(root);
        let window_focused = self.window_has_focus(root);
        if matches!(event, KeyDown { .. } | KeyUp { .. }) && !(available && window_focused) {
            return InputResponse::default();
        }
        if let KeyDown { stroke, .. } | KeyUp { stroke } = &event {
            self.set_input_modifiers(stroke.modifiers);
        }
        let device = match &event {
            Navigate { device, .. } | Confirm { device, .. } | Cancel { device, .. } => {
                Some(*device)
            }
            KeyDown { stroke, .. } if stroke.key != Modifier => Some(ActiveInputDevice::Keyboard),
            ImePreedit { .. } | TextCommit(_) => Some(ActiveInputDevice::Keyboard),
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
        let shortcuts = !self
            .interactive_layers(root)
            .any(|layer| layer.block_shortcuts);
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
            return InputResponse::routed(Some(intercepted), true);
        }
        let cancel = matches!(event, Cancel { .. })
            || matches!(&event,
            KeyDown { stroke, repeat: false } if stroke.key == Escape && !stroke.modifiers.shortcut());
        let activate = |tree: &mut Self| {
            target.is_some_and(|id| tree.activate(root, path, source, seat, tree.center(id)))
        };
        let mut accepts_text = false;
        let consumed = match event {
            WindowFocus(false) => {
                if let Some(id) = editing {
                    self.blur_editor_ime(root, id);
                } else if let Some(id) = selectable {
                    self.blur_text(id, source);
                }
                if target.is_some() || self.focus_surface(seat) == Some(root) {
                    self.reset_key_chord();
                }
                self.change_window_focus(root, false);
                editing.is_some()
                    | (self.drag_surface() == Some(root) && self.end_drag(true).is_some())
                    | self.clear_pointers(root, false)
                    | self.cancel_surface_scroll(root)
                    | self.leave_external_files(root).consumed
                    | self.dismiss_blurred_layers(root, source)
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
                    self.reset_key_chord();
                }
                changed
            }),
            TextCommit(text) if window_focused || composing => {
                editing.is_some_and(|id| self.commit_text(root, id, &text, source))
            }
            _ if cancel => {
                primary
                    && ((self.drag_surface() == Some(root) && self.end_drag(true).is_some())
                        || available && self.input.keymap.pending.take().is_some()
                        || editing
                            .filter(|_| composing)
                            .is_some_and(|id| self.cancel_preedit(root, id))
                        || self.clear_pointers(root, true)
                        || editing.is_some_and(|id| self.finish_text(id, None, source)))
                    || self
                        .top_interactive_overlay(root)
                        .filter(|layer| {
                            layer.dismiss_on_escape
                                && (primary
                                    || scope == Some(layer.root)
                                    || target.is_some_and(|id| self.is_within(id, layer.root)))
                        })
                        .is_some_and(|layer| self.dismiss_layer(layer, source, seat, false))
                    || self.bubble(path, &EventKind::Cancel, source)
                    || (target.is_some_and(|id| self.interactive_viewport(id))
                        && self.focus_in(root, seat, None, crate::behaviors::FocusCause::Navigated))
            }
            KeyDown { .. } | KeyUp { .. } | Confirm { .. } | Navigate { .. } if composing => true,
            _ if path.is_empty() => false,
            Confirm { .. } => activate(self),
            Navigate { direction, .. } => {
                target.is_some()
                    && editing.is_none()
                    && self.claim_control_key(
                        path,
                        &KeyStroke::logical(Arrow(direction), Default::default()),
                        false,
                    )
                    || self.navigate_input(root, seat, direction, editing.is_some())
            }
            KeyDown { stroke, repeat } if stroke.key != Modifier => {
                if editing.is_some_and(|id| self.edit_history_key(root, id, &stroke)) {
                    return InputResponse::routed(target, true);
                }
                let input = &mut self.input;
                let depth = |tag: &ContextTag| {
                    path.iter()
                        .position(|&id| {
                            input.nodes.get(id).and_then(|n| n.context.as_ref()) == Some(tag)
                        })
                        .map(|i| path.len() - i)
                };
                let action =
                    input
                        .keymap
                        .resolve(&stroke, repeat, editing.is_some(), depth, shortcuts);
                if let Some(action) = action {
                    if let Some((action, source)) = action.zip(path.first().copied())
                        && self.kind(source).is_some()
                    {
                        self.trigger_id(source, action, ChangeSource::Keyboard);
                    }
                    true
                } else if editing.is_none()
                    && (target.is_some() && self.claim_control_key(path, &stroke, true)
                        || self.scroll_key(path, &stroke))
                {
                    true
                } else {
                    let plain = !stroke.modifiers.shortcut();
                    match (&stroke.key, plain, editing) {
                        (Tab, true, _) => self.tab_focus(root, stroke.modifiers.shift),
                        (Arrow(_) | KeyCode::Home | KeyCode::End, _, None)
                            if stroke.modifiers.shift
                                && selectable
                                    .is_some_and(|id| self.edit_text_key(root, id, &stroke)) =>
                        {
                            true
                        }
                        (Arrow(_), true, None)
                            if target.is_some_and(|id| self.interactive_viewport(id)) =>
                        {
                            self.bubble(path, &EventKind::KeyDown, source)
                        }
                        (Arrow(dir), true, None) => {
                            self.navigate_input(root, seat, *dir, false)
                                || selectable
                                    .is_some_and(|id| self.edit_text_key(root, id, &stroke))
                        }
                        (Enter | Space, true, None) if !repeat => activate(self),
                        _ => {
                            let handled = self.bubble(path, &EventKind::KeyDown, source)
                                | selectable
                                    .is_some_and(|id| self.edit_text_key(root, id, &stroke));
                            accepts_text =
                                editing.is_some_and(|id| self.is_text_editing(id)) && !handled;
                            handled || editing.is_some() && plain
                        }
                    }
                }
            }
            KeyUp { .. } => self.bubble(path, &EventKind::KeyUp, ChangeSource::Keyboard),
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
    fn navigate_input(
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
