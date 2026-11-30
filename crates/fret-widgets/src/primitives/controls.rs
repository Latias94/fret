use fret_core::EventKind;
use std::{collections::BTreeSet, iter::successors, sync::Arc};

use fret_core::behaviors::KeepLifecycle;
use fret_core::input::{CursorIcon, DragPayload, DropAllowed, KeyCode, Modifiers};
use fret_core::layout::{Display, FlexDirection, Overflow};
use fret_core::semantics::{
    SemanticActionRequest, SemanticsActions as SemanticAction, SemanticsRole,
};
use fret_core::{
    ChangeSource, CueTrigger, EditMode, EditPhase, InputEvent, InputResponse, NodeId, NodeKind,
    NodeStyle, PseudoState, SeatId, TreeError, UiTree, UiValue,
};
use smol_str::SmolStr;

use super::tree_view::visible_rows;
use super::{
    Control, NumberMode, NumberRange, Primitive, TabPage, TabSet, Tabs, Target, Toggle, WidgetKind,
    Widgets, column, emit, focus_label, roving, set_display, set_semantics, spawn,
};

impl Widgets {
    pub fn spawn(
        &mut self,
        tree: &mut UiTree,
        parent: Option<NodeId>,
        primitive: Primitive,
        mut style: NodeStyle,
    ) -> Result<NodeId, TreeError> {
        if !self.owns_tree(tree) {
            return Err(TreeError::ForeignTree);
        }
        use Primitive::*;
        let widget = match &primitive {
            Box => WidgetKind::Box,
            Text(_) => WidgetKind::Text,
            Sprite { .. } => WidgetKind::Sprite,
            Button { .. } => WidgetKind::Button,
            TextInput { .. } => WidgetKind::TextInput,
            ScrollView => WidgetKind::ScrollView,
            DragNumber(_) => WidgetKind::DragNumber,
            Toggle(_) => WidgetKind::Toggle,
            Dropdown(_) => WidgetKind::Dropdown,
            TreeView(_) => WidgetKind::TreeView,
            Tabs(_) => WidgetKind::Tabs,
            Viewport { .. } => WidgetKind::Viewport,
        };
        let kind = match &primitive {
            Text(text) | Button { label: text, .. } | TextInput { value: text, .. } => {
                NodeKind::Text(text.clone())
            }
            Sprite {
                texture,
                uv,
                nine_slice,
            } => NodeKind::Sprite {
                texture: *texture,
                uv: *uv,
                nine_slice: *nine_slice,
            },
            Viewport {
                texture,
                uv,
                interactive,
                ..
            } => NodeKind::Viewport {
                texture: *texture,
                uv: *uv,
                interactive: *interactive,
            },
            DragNumber(_) | Toggle(_) => NodeKind::Text(SmolStr::default()),
            _ => NodeKind::Box,
        };
        style.focusable |= matches!(
            primitive,
            Button { .. }
                | TextInput { .. }
                | DragNumber(_)
                | Toggle(_)
                | Dropdown(_)
                | Viewport {
                    interactive: true,
                    ..
                }
        );
        if matches!(primitive, ScrollView) {
            (style.overflow_x, style.overflow_y) = (Overflow::Scroll, Overflow::Scroll);
        }
        if matches!(primitive, TreeView(_) | Tabs(_)) {
            style.flex_direction = FlexDirection::Column;
        }
        let id = spawn(tree, parent, kind, style)?;
        self.tree_id = Some(tree.id());
        self.removals.get_or_insert_with(|| tree.removal_cursor());
        self.kinds.insert(id, widget);
        if let Err(error) = self.configure(tree, id, primitive) {
            let _ = self.remove(tree, id);
            return Err(error);
        }
        use SemanticsRole as Role;
        let role = match widget {
            WidgetKind::Button => Role::Button,
            WidgetKind::Dropdown => Role::ComboBox,
            WidgetKind::Toggle => Role::CheckBox,
            WidgetKind::TreeView => Role::Tree,
            WidgetKind::Tabs => Role::Tabs,
            WidgetKind::DragNumber => Role::SpinButton,
            _ => Role::Auto,
        };
        if role != Role::Auto {
            set_semantics(tree, id, role, None);
        }
        if let Some(Control::Menu(menu)) = self.controls.get(&id) {
            menu.show(tree, id);
        }
        self.update_number_semantics(tree, id);
        Ok(id)
    }

    fn configure(
        &mut self,
        tree: &mut UiTree,
        id: NodeId,
        primitive: Primitive,
    ) -> Result<(), TreeError> {
        if matches!(
            primitive,
            Primitive::Button { .. }
                | Primitive::DragNumber(_)
                | Primitive::Toggle(_)
                | Primitive::Dropdown(_)
        ) {
            tree.set_control_activation(id, true);
        }
        let control = match primitive {
            Primitive::Button { action, .. } => {
                if let Some(action) = action {
                    tree.set_click_action(id, Some(action));
                }
                tree.set_cursor(id, Some(CursorIcon::Pointer));
                return Ok(());
            }
            Primitive::TextInput { binding, .. } => {
                if let Some(binding) = binding {
                    tree.set_write_bindings(id, &[("value".into(), binding)]);
                }
                tree.set_cursor(id, Some(CursorIcon::Text));
                tree.set_text_input(id, Some(Default::default()));
                return Ok(());
            }
            Primitive::DragNumber(mut number) => {
                number.range = number.range.normalized();
                if number.value != UiValue::Null {
                    number.value = number
                        .coerce(&number.value)
                        .unwrap_or_else(|| number.range.zero());
                }
                tree.set_text(id, number.label())?;
                tree.set_cursor(id, Some(CursorIcon::Grab));
                Control::Number(number)
            }
            Primitive::Toggle(toggle) => {
                toggle.show(tree, id);
                tree.set_cursor(id, Some(CursorIcon::Pointer));
                Control::Toggle(toggle)
            }
            Primitive::Dropdown(config) => Control::Menu(self.mount_menu(tree, id, config)?),
            Primitive::TreeView(config) => Control::Outline(self.mount_outline(tree, id, config)?),
            Primitive::Tabs(config) => Control::Tabs(self.mount_tabs(tree, id, config)?),
            Primitive::Viewport { content_size, .. } => {
                tree.set_viewport_content_size(id, content_size);
                return Ok(());
            }
            _ => return Ok(()),
        };
        self.controls.insert(id, control);
        Ok(())
    }

    /// Removes a widget subtree and its retained control state.
    #[must_use]
    pub fn remove(&mut self, tree: &mut UiTree, id: NodeId) -> bool {
        if !self.owns_tree(tree) {
            return false;
        }
        self.suspend(tree, id);
        let removed = tree.remove_subtree(id);
        self.prune(tree);
        removed
    }

    /// Drops retired controller state and synchronizes popup semantics before publication.
    /// Call after direct `UiTree` focus or layer changes, before clearing frame dirtiness.
    pub fn prune(&mut self, tree: &mut UiTree) {
        if !self.owns_tree(tree) {
            return;
        }
        self.cancel_interrupted_number(tree);
        let Some(cursor) = &mut self.removals else {
            return;
        };
        let live = |id| tree.kind(id).is_some();
        let mut clear_feedback = Vec::new();
        match tree.drain_removals(cursor) {
            Ok(removed) => {
                let mut outlines = BTreeSet::new();
                for id in removed {
                    self.kinds.remove(&id);
                    self.controls.remove(&id);
                    self.number_drafts.remove(&id);
                    if let Some(label) = self
                        .number_feedback
                        .remove(&id)
                        .filter(|&label| live(label))
                    {
                        clear_feedback.push(label);
                    }
                    if let Some(Target::Row(branch)) = self.targets.remove(&id)
                        && live(branch.tree)
                    {
                        outlines.insert(branch.tree);
                    }
                }
                for id in outlines {
                    if let Some(Control::Outline(outline)) = self.controls.get_mut(&id) {
                        outline.rows.retain(|_, row| live(*row));
                    }
                }
            }
            Err(_) => {
                self.kinds.retain(|&id, _| live(id));
                self.targets.retain(|&id, _| live(id));
                self.number_drafts.retain(|&id, _| live(id));
                self.number_feedback.retain(|&id, label| {
                    let keep = live(id) && live(*label);
                    if !keep && live(*label) {
                        clear_feedback.push(*label);
                    }
                    keep
                });
                self.controls.retain(|&id, control| {
                    if !live(id) {
                        return false;
                    }
                    if let Control::Outline(outline) = control {
                        outline.rows.retain(|_, row| live(*row));
                    }
                    true
                });
            }
        }
        for label in clear_feedback {
            if matches!(tree.kind(label), Some(NodeKind::Text(_))) {
                let _ = tree.set_text(label, "");
            }
        }
        self.sync_dropdown_semantics(tree);
    }

    /// Suspends popup and pointer routing and ends edits before hiding a subtree.
    pub fn suspend(&mut self, tree: &mut UiTree, root: NodeId) {
        if !self.owns_tree(tree) {
            return;
        }
        if let Some((node, _)) = self.number.as_ref()
            && successors(Some(*node), |&node| tree.parent(node)).any(|node| node == root)
        {
            self.cancel_number(tree, *node);
        }
        let drafts: Vec<_> = self
            .number_drafts
            .keys()
            .copied()
            .filter(|&id| successors(Some(id), |&node| tree.parent(node)).any(|node| node == root))
            .collect();
        for id in drafts {
            self.cancel_number(tree, id);
        }
        tree.suspend_input(root);
        self.sync_dropdown_semantics(tree);
    }

    pub fn kind(&self, id: NodeId) -> Option<WidgetKind> {
        self.kinds.get(&id).copied()
    }

    /// Updates a value from host state. Numeric drafts retain their text and surface conflicts.
    /// Call with `Null` for numbers whose host-owned values differ, including changed mixed values.
    #[must_use]
    pub fn set_value(&mut self, tree: &mut UiTree, id: NodeId, value: UiValue) -> bool {
        if !self.owns_tree(tree) {
            return false;
        }
        self.cancel_interrupted_number(tree);
        if self.kind(id) == Some(WidgetKind::DragNumber) {
            return self.set_number_value(tree, id, value);
        }
        if tree.is_text_editing(id) || tree.kind(id).is_none() {
            return false;
        }
        match self.controls.get_mut(&id) {
            Some(Control::Toggle(toggle)) => {
                let UiValue::Bool(value) = value else {
                    return false;
                };
                toggle.checked = value;
                toggle.show(tree, id);
                true
            }
            Some(Control::Menu(menu)) => {
                let selected = value
                    .as_str()
                    .and_then(|text| menu.config.options.iter().position(|option| option == text));
                if selected.is_none() && value != UiValue::Null {
                    return false;
                }
                menu.config.selected = selected;
                menu.show(tree, id);
                menu.sync_popup_semantics(tree, id);
                true
            }
            Some(Control::Tabs(_)) => match value {
                UiValue::I64(index) => {
                    usize::try_from(index).is_ok_and(|index| self.select_tab(tree, id, index))
                }
                _ => false,
            },
            _ => {
                self.kind(id) == Some(WidgetKind::TextInput)
                    && tree.apply_property(id, "value", &value)
            }
        }
    }

    #[must_use]
    pub fn dispatch_input(
        &mut self,
        tree: &mut UiTree,
        root: NodeId,
        event: InputEvent,
    ) -> InputResponse {
        self.dispatch_input_with_drop(tree, root, event, &|_, _, _, _, _| true)
    }

    #[must_use]
    pub fn dispatch_input_with_drop(
        &mut self,
        tree: &mut UiTree,
        root: NodeId,
        event: InputEvent,
        drop_allowed: &DropAllowed<'_>,
    ) -> InputResponse {
        use InputEvent::*;
        if !self.owns_tree(tree) {
            return InputResponse::default();
        }
        self.prune(tree);
        let seat = event.seat();
        let focus = tree.focused_for_seat(seat);
        let composing = focus.is_some_and(|id| tree.marked_range_utf16(id).is_some());
        let selection = if matches!(&event, KeyDown { stroke, .. } if stroke.key == KeyCode::Enter)
            && let Some(id) = focus
                .filter(|&id| matches!(self.number, Some((node, NumberMode::Type)) if node == id))
            && let Some(range) = tree.selected_range_utf16(id)
            && let Some(edit) = tree.text_edit(id)
        {
            let caret = edit.caret_utf16();
            Some([
                if caret == range.start {
                    range.end
                } else {
                    range.start
                },
                caret,
            ])
        } else {
            None
        };
        if let KeyDown { stroke, .. } | KeyUp { stroke } = &event {
            self.modifiers = stroke.modifiers;
        }
        if matches!(event, WindowFocus(false)) {
            self.modifiers = Modifiers::default();
        }
        let allowed =
            |tree: &UiTree, source: Option<NodeId>, target, payload: &DragPayload, zone| {
                let branch = source.and_then(|id| match self.targets.get(&id) {
                    Some(Target::Row(branch)) => Some(branch.parts.group),
                    _ => None,
                });
                !branch.is_some_and(|group| {
                    successors(Some(target), |&id| tree.parent(id)).any(|id| id == group)
                }) && drop_allowed(tree, source, target, payload, zone)
            };
        let mut response = tree.dispatch_input_with_drop(root, event.clone(), &allowed);
        let source = event_source(tree, &event);
        let activation = tree.input_activation();
        if seat == SeatId::PRIMARY {
            self.update_number(
                tree,
                &event,
                activation,
                composing,
                selection,
                &mut response,
            );
        }
        if let Some(id) =
            activation.filter(|id| !matches!(self.controls.get(id), Some(Control::Number(_))))
        {
            response.consumed |= self.activate(tree, root, id, source, seat);
        }
        if let Some(direction) = tree.input_navigation() {
            let focused = tree.focused_for_seat(seat);
            if let Some(id) = focus.filter(|id| Some(*id) == focused) {
                response.consumed |= self.fold_key(tree, id, direction);
            } else if let Some(&Target::Tab(tabs, index)) =
                focused.and_then(|id| self.targets.get(&id))
                && let Some(old) = focus.and_then(|id| self.targets.get(&id))
                && matches!(old, Target::Tab(group, _) if *group == tabs)
            {
                self.activate_tab(tree, tabs, index, source, seat);
            }
        }
        self.sync_dropdown_semantics(tree);
        response.pointer_lock = tree.take_pointer_lock_request().or(response.pointer_lock);
        response
    }

    fn activate(
        &mut self,
        tree: &mut UiTree,
        root: NodeId,
        id: NodeId,
        source: ChangeSource,
        seat: SeatId,
    ) -> bool {
        match self.targets.get(&id).copied() {
            Some(Target::Option(owner, index)) => {
                let Some(Control::Menu(menu)) = self.controls.get_mut(&owner) else {
                    return false;
                };
                let changed = menu.config.selected.replace(index) != Some(index);
                menu.show(tree, owner);
                if tree.close_layer(menu.layer) {
                    control_cue(tree, owner, CueTrigger::Close, source, seat);
                }
                menu.sync_popup_semantics(tree, owner);
                emit(
                    tree,
                    owner,
                    menu.config.path,
                    EditMode::Absolute(UiValue::Str(Arc::from(
                        menu.config.options[index].as_str(),
                    ))),
                    EditPhase::Commit,
                    source,
                );
                if changed {
                    control_cue(tree, owner, CueTrigger::ValueChange, source, seat);
                }
                true
            }
            Some(Target::Tab(owner, index)) => self.activate_tab(tree, owner, index, source, seat),
            Some(Target::Fold(row)) => self.toggle_row(tree, row, None),
            Some(Target::Row(branch)) => {
                let Some(key) = tree.key(id).map(SmolStr::new) else {
                    return false;
                };
                let Some(Control::Outline(outline)) = self.controls.get_mut(&branch.tree) else {
                    return false;
                };
                let extend = seat == SeatId::PRIMARY && self.modifiers.shift;
                let order = if extend {
                    visible_rows(tree, branch.tree)
                } else {
                    Vec::new()
                };
                let prior: Vec<_> = outline.selection.iter().cloned().collect();
                outline.selection.select(
                    key,
                    &order,
                    if extend {
                        fret_core::behaviors::SelectionOp::Extend
                    } else if seat == SeatId::PRIMARY && self.modifiers.primary() {
                        fret_core::behaviors::SelectionOp::Toggle
                    } else {
                        fret_core::behaviors::SelectionOp::Replace
                    },
                );
                for key in prior.iter().chain(outline.selection.iter()) {
                    if let Some(&row) = outline.rows.get(key) {
                        tree.set_pseudo_state(
                            row,
                            PseudoState::SELECTED,
                            outline.selection.contains(key),
                        );
                    }
                }
                true
            }
            None => match self.controls.get_mut(&id) {
                Some(Control::Toggle(toggle)) => {
                    toggle.checked = !toggle.checked;
                    toggle.show(tree, id);
                    emit(
                        tree,
                        id,
                        toggle.path,
                        EditMode::Absolute(UiValue::Bool(toggle.checked)),
                        EditPhase::Commit,
                        source,
                    );
                    control_cue(tree, id, CueTrigger::ValueChange, source, seat);
                    true
                }
                Some(Control::Menu(menu)) => {
                    if !menu.open(tree, root, id, seat) {
                        return false;
                    }
                    menu.sync_popup_semantics(tree, id);
                    let trigger = if tree.layers().contains(menu.layer) {
                        CueTrigger::Open
                    } else {
                        CueTrigger::Close
                    };
                    control_cue(tree, id, trigger, source, seat);
                    true
                }
                _ => false,
            },
        }
    }

    #[must_use]
    pub fn run_semantic_action(
        &mut self,
        tree: &mut UiTree,
        root: NodeId,
        request: SemanticActionRequest,
    ) -> bool {
        if !self.owns_tree(tree) {
            return false;
        }
        let SemanticActionRequest {
            target: id,
            action,
            numeric,
        } = request;
        self.cancel_interrupted_number(tree);
        if !tree.semantic_action_allowed(root, id, action) {
            return false;
        }
        let source = ChangeSource::Programmatic;
        match action {
            SemanticAction::ACTIVATE => {
                let triggered = tree.activate_semantic(root, id);
                let activated = self.activate(tree, root, id, source, SeatId::PRIMARY);
                self.sync_dropdown_semantics(tree);
                activated || triggered
            }
            SemanticAction::EXPAND | SemanticAction::COLLAPSE => {
                let expand = action == SemanticAction::EXPAND;
                tree.trigger(
                    id,
                    if expand {
                        &EventKind::Expand
                    } else {
                        &EventKind::Collapse
                    },
                    source,
                ) || self.toggle_row(tree, id, Some(expand))
            }
            SemanticAction::INCREMENT | SemanticAction::DECREMENT | SemanticAction::SET_VALUE => {
                if matches!(self.number, Some((node, NumberMode::Scrub { .. })) if node == id)
                    || self.number_drafts.contains_key(&id)
                {
                    return false;
                }
                let Some(Control::Number(number)) = self.controls.get_mut(&id) else {
                    return numeric.is_some_and(|value| {
                        tree.edit_semantic_value(root, id, action, UiValue::F64(value))
                    });
                };
                let next = match action {
                    SemanticAction::INCREMENT => number.scrub_value(&number.value, 1.0),
                    SemanticAction::DECREMENT => number.scrub_value(&number.value, -1.0),
                    _ => {
                        let Some(value) = numeric.filter(|v| v.is_finite()) else {
                            return false;
                        };
                        match number.range {
                            NumberRange::Integer { min, max } => {
                                UiValue::I64((value.round() as i64).clamp(min, max))
                            }
                            NumberRange::Float { min, max } => UiValue::F64(value.clamp(min, max)),
                        }
                    }
                };
                if next == number.value || tree.is_text_editing(id) {
                    return false;
                }
                number.value = next;
                number.show(tree, id);
                emit(
                    tree,
                    id,
                    number.path,
                    EditMode::Absolute(number.value.clone()),
                    EditPhase::Commit,
                    source,
                );
                control_cue(tree, id, CueTrigger::ValueChange, source, SeatId::PRIMARY);
                true
            }
            _ => false,
        }
    }

    fn mount_tabs(
        &mut self,
        tree: &mut UiTree,
        root: NodeId,
        config: Tabs,
    ) -> Result<TabSet, TreeError> {
        let strip = spawn(tree, Some(root), NodeKind::Box, NodeStyle::default())?;
        let parking = spawn(
            tree,
            Some(root),
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.display = Display::None;
            }),
        )?;
        let selected =
            (!config.items.is_empty()).then(|| config.selected.min(config.items.len() - 1));
        let mut tabs = TabSet {
            pages: Vec::with_capacity(config.items.len()),
            selected,
            parking,
            path: config.path,
        };
        for (index, tab) in config.items.into_iter().enumerate() {
            let header = focus_label(tree, strip, tab.label)?;
            set_semantics(tree, header, SemanticsRole::Tab, None);
            self.targets.insert(header, Target::Tab(root, index));
            let active = selected == Some(index);
            tree.set_pseudo_state(header, PseudoState::SELECTED, active);
            let panel = if active || tab.lifecycle != KeepLifecycle::Destroy {
                let parent = if !active && tab.lifecycle == KeepLifecycle::Release {
                    parking
                } else {
                    root
                };
                Some(spawn(
                    tree,
                    Some(parent),
                    NodeKind::Box,
                    column().with(|style| {
                        style.display = if active { Display::Flex } else { Display::None };
                    }),
                )?)
            } else {
                None
            };
            tabs.pages.push(TabPage {
                header,
                panel,
                lifecycle: tab.lifecycle,
                display: Display::Flex,
            });
        }
        let order: Vec<_> = tabs.pages.iter().map(|page| page.header).collect();
        roving(tree, strip, &order, false);
        Ok(tabs)
    }

    pub fn tab_panel(&self, root: NodeId, index: usize) -> Option<NodeId> {
        match self.controls.get(&root)? {
            Control::Tabs(tabs) => tabs.pages.get(index)?.panel,
            _ => None,
        }
    }

    pub fn selected_tab(&self, root: NodeId) -> Option<usize> {
        match self.controls.get(&root)? {
            Control::Tabs(tabs) => tabs.selected,
            _ => None,
        }
    }

    fn select_tab(&mut self, tree: &mut UiTree, root: NodeId, index: usize) -> bool {
        let Some(Control::Tabs(tabs)) = self.controls.get_mut(&root) else {
            return false;
        };
        if index >= tabs.pages.len() || tabs.selected == Some(index) {
            return false;
        }
        if tree.kind(root).is_none() {
            return false;
        }
        let page = &mut tabs.pages[index];
        let panel = page
            .panel
            .filter(|&panel| tree.kind(panel).is_some())
            .unwrap_or_else(|| tree.spawn(NodeKind::Box, column()));
        if tree.append_child(root, panel).is_err() {
            return false;
        }
        page.panel = Some(panel);
        set_display(tree, panel, page.display);
        tree.set_pseudo_state(page.header, PseudoState::SELECTED, true);
        let parking = tabs.parking;
        let mut retired = None;
        if let Some(old) = tabs.selected.replace(index) {
            let old = &mut tabs.pages[old];
            tree.set_pseudo_state(old.header, PseudoState::SELECTED, false);
            if let Some(panel) = old.panel {
                if let Some(style) = tree.style(panel) {
                    old.display = style.display;
                }
                retired = Some((panel, old.lifecycle));
                if old.lifecycle == KeepLifecycle::Destroy {
                    old.display = Display::Flex;
                    old.panel = None;
                }
            }
        }
        if let Some((panel, lifecycle)) = retired {
            if lifecycle == KeepLifecycle::Destroy {
                let _ = self.remove(tree, panel);
            } else {
                self.suspend(tree, panel);
                set_display(tree, panel, Display::None);
                if lifecycle == KeepLifecycle::Release {
                    let _ = tree.append_child(parking, panel);
                }
            }
        }
        true
    }

    fn activate_tab(
        &mut self,
        tree: &mut UiTree,
        root: NodeId,
        index: usize,
        source: ChangeSource,
        seat: SeatId,
    ) -> bool {
        if self.select_tab(tree, root, index)
            && let Some(Control::Tabs(tabs)) = self.controls.get(&root)
        {
            emit(
                tree,
                root,
                tabs.path,
                EditMode::Absolute(UiValue::I64(index as i64)),
                EditPhase::Commit,
                source,
            );
            control_cue(tree, root, CueTrigger::ValueChange, source, seat);
        }
        true
    }
}

pub(super) fn event_source(tree: &UiTree, event: &InputEvent) -> ChangeSource {
    match event {
        InputEvent::PointerDown { id, .. }
        | InputEvent::PointerUp { id, .. }
        | InputEvent::PointerMove { id, .. }
        | InputEvent::PointerCancel { id }
        | InputEvent::Wheel { id, .. } => id.source(),
        _ => tree.active_input_device_for_seat(event.seat()).source(),
    }
}

pub(super) fn control_cue(
    tree: &mut UiTree,
    node: NodeId,
    trigger: CueTrigger,
    source: ChangeSource,
    seat: SeatId,
) {
    if let Some(bounds) = tree.visual_bounds(node) {
        let point = [
            bounds.x + bounds.width * 0.5,
            bounds.y + bounds.height * 0.5,
        ];
        let _ = tree.emit_cue(node, trigger, source, seat, point);
    }
}

pub(super) fn is_cancel(event: &InputEvent) -> bool {
    matches!(
        event,
        InputEvent::Cancel { .. }
            | InputEvent::KeyDown {
                stroke: fret_core::input::KeyStroke {
                    key: KeyCode::Escape,
                    ..
                },
                repeat: false
            }
    )
}

impl Toggle {
    fn show(&self, tree: &mut UiTree, id: NodeId) {
        tree.set_pseudo_state(id, PseudoState::CHECKED, self.checked);
        let _ = tree.set_text(id, self.indicators[usize::from(self.checked)].clone());
    }
}
