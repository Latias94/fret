use fret_core::EventKind;
use std::{collections::BTreeSet, iter::successors};

use fret_core::input::{CursorIcon, DragPayload, DropAllowed, DropZone, KeyCode, KeyStroke};
use fret_core::layout::{FlexDirection, Overflow};
use fret_core::semantics::{
    SemanticActionRequest, SemanticsActions as SemanticAction, SemanticsRole,
};
use fret_core::{
    ChangeSource, CueTrigger, DispatchOptions, EditMode, EditPhase, InputEvent, InputResponse,
    NodeId, NodeKind, NodeStyle, PointerId, PseudoState, SeatId, TreeError, UiTree, UiValue,
};
use smol_str::SmolStr;

use super::store::{SLOTS, ValueSlot};
use super::{
    Control, NumberMode, Primitive, RangeControl, Target, Toggle, WidgetKind, Widgets, emit,
    number::{NUMBER_KEYS, set_scrub_cursor},
    set_semantics, spawn,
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
            Button { .. } => WidgetKind::Button,
            TextInput { .. } => WidgetKind::TextInput,
            ScrollView => WidgetKind::ScrollView,
            DragNumber(_) => WidgetKind::DragNumber,
            Toggle(_) => WidgetKind::Toggle,
            Dropdown(_) => WidgetKind::Dropdown,
            TreeView(_) => WidgetKind::TreeView,
            Tabs(_) => WidgetKind::Tabs,
            Viewport { .. } => WidgetKind::Viewport,
            Slider(_) => WidgetKind::Slider,
            SplitPane(_) => WidgetKind::SplitPane,
            ScrollBar(_) => WidgetKind::ScrollBar,
        };
        let kind = match &primitive {
            Button { label: text, .. } | TextInput { value: text, .. } => {
                NodeKind::Text(text.clone())
            }
            Viewport {
                texture,
                uv,
                interactive,
                ..
            } => NodeKind::viewport(*texture, *uv, *interactive),
            DragNumber(_) | Toggle(_) => NodeKind::Text(SmolStr::default()),
            _ => NodeKind::Box,
        };
        if style.focus_mode == fret_core::FocusMode::None
            && matches!(
                primitive,
                Button { .. }
                    | TextInput { .. }
                    | DragNumber(_)
                    | Toggle(_)
                    | Dropdown(_)
                    | ScrollView
                    | Viewport {
                        interactive: true,
                        ..
                    }
            )
        {
            style.focus_mode = fret_core::FocusMode::All;
        }
        if matches!(primitive, ScrollView) && !style.scrolls() {
            style.overflow_y = Overflow::Scroll;
        }
        if matches!(primitive, TreeView(_) | Tabs(_)) {
            style.flex_direction = FlexDirection::Column;
        }
        let id = spawn(tree, parent, kind, style)?;
        let path = primitive.value_path();
        if let Primitive::TreeView(config) = &primitive {
            self.track_slot(id, ValueSlot::Selection, config.selection_path);
            self.track_slot(id, ValueSlot::Expanded, config.expanded_path);
        }
        self.tree_id = Some(tree.id());
        self.removals.get_or_insert_with(|| tree.removal_cursor());
        self.kinds.insert(id, widget);
        if let Err(error) = self.configure(tree, id, primitive) {
            let _ = self.remove(tree, id);
            return Err(error);
        }
        self.track_value(id, path);
        use SemanticsRole as Role;
        let role = match widget {
            WidgetKind::Button => Role::Button,
            WidgetKind::Toggle => Role::CheckBox,
            WidgetKind::TreeView => Role::Tree,
            WidgetKind::DragNumber => Role::SpinButton,
            _ => Role::Auto,
        };
        if role != Role::Auto {
            set_semantics(tree, id, role, None);
        }
        self.update_number_semantics(tree, id);
        Ok(id)
    }

    pub(super) fn configure(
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
                tree.node_mut(id)
                    .and_then(|mut node| node.set_cursor(Some(CursorIcon::Pointer)))
                    .unwrap_or_default();
                return Ok(());
            }
            Primitive::TextInput { binding, .. } => {
                if let Some(binding) = binding {
                    tree.set_write_bindings(id, &[("value".into(), binding)]);
                }
                tree.node_mut(id)
                    .and_then(|mut node| node.set_cursor(Some(CursorIcon::Text)))
                    .unwrap_or_default();
                tree.set_text_input(id, Some(Default::default()));
                return Ok(());
            }
            Primitive::DragNumber(mut number) => {
                tree.set_touch_drag(id, true);
                tree.set_control_keys(id, NUMBER_KEYS);
                number.range = number.range.normalized();
                if number.value != UiValue::Null {
                    number.value = number
                        .coerce(&number.value)
                        .unwrap_or_else(|| number.range.zero());
                }
                let mut node = tree.node_mut(id)?;
                node.set_text(number.label())?;
                node.edit_style(|style| style.overflow_x = Overflow::Clip)?;
                set_scrub_cursor(tree, id);
                Control::Number(number, Default::default())
            }
            Primitive::Toggle(toggle) => {
                toggle.show(tree, id, false);
                tree.node_mut(id)
                    .and_then(|mut node| node.set_cursor(Some(CursorIcon::Pointer)))
                    .unwrap_or_default();
                Control::Toggle(toggle)
            }
            Primitive::Slider(config) => Control::Range(RangeControl::slider(tree, id, *config)?),
            Primitive::SplitPane(config) => {
                Control::Range(RangeControl::split_pane(tree, id, *config)?)
            }
            Primitive::ScrollBar(config) => {
                Control::Range(RangeControl::scroll_bar(tree, id, *config)?)
            }
            Primitive::Dropdown(config) => Control::Menu(self.mount_menu(tree, id, config)?),
            Primitive::TreeView(config) => Control::Outline(self.mount_outline(tree, id, config)?),
            Primitive::Tabs(config) => Control::Tabs(self.mount_tabs(tree, id, config)?),
            Primitive::Viewport { content_size, .. } => {
                tree.node_mut(id)
                    .and_then(|mut node| node.set_viewport_content_size(content_size))
                    .unwrap_or_default();
                return Ok(());
            }
            _ => return Ok(()),
        };
        if matches!(control, Control::Range(_)) {
            self.ranges.insert(id);
        }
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
        self.cancel_interrupted_ranges(tree);
        let Some(cursor) = &mut self.removals else {
            return;
        };
        let live = |id| tree.kind(id).is_some();
        let mut clear_feedback = Vec::new();
        match tree.drain_removals(cursor) {
            Ok(removed) => {
                let mut outlines = BTreeSet::new();
                for id in removed {
                    self.authored.forget(id);
                    self.kinds.remove(&id);
                    self.controls.remove(&id);
                    self.ranges.remove(&id);
                    self.virtual_trees.remove(&id);
                    self.number_drafts.remove(&id);
                    for slot in SLOTS {
                        self.store_values.remove(&(id, slot));
                    }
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
                self.authored.reconcile_removals(tree);
                self.kinds.retain(|&id, _| live(id));
                self.targets.retain(|&id, _| live(id));
                self.ranges.retain(|&id| live(id));
                self.virtual_trees.retain(|&id| live(id));
                self.store_values.retain(|&(id, _), _| live(id));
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
                let _ = tree.node_mut(label).and_then(|mut node| node.set_text(""));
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
            self.cancel_number(tree, *node, ChangeSource::Programmatic);
        }
        let drafts: Vec<_> = self
            .number_drafts
            .keys()
            .copied()
            .filter(|&id| successors(Some(id), |&node| tree.parent(node)).any(|node| node == root))
            .collect();
        for id in drafts {
            self.cancel_number(tree, id, ChangeSource::Programmatic);
        }
        tree.suspend_input(root);
        self.cancel_interrupted_ranges(tree);
        self.sync_dropdown_semantics(tree);
    }

    /// Ends native gestures while keeping typed edits on the logical surface.
    pub fn suspend_for_window_transfer(&mut self, tree: &mut UiTree, root: NodeId) {
        tree.suspend_input_for_window_transfer(root);
        if self.owns_tree(tree) {
            self.cancel_interrupted_number(tree);
            self.cancel_interrupted_ranges(tree);
            self.sync_dropdown_semantics(tree);
        }
    }

    pub fn kind(&self, id: NodeId) -> Option<WidgetKind> {
        self.kinds.get(&id).copied()
    }

    /// Synchronizes derived control geometry after layout. A `true` result means
    /// virtual row slots changed and the caller should lay them out before input or paint.
    pub fn sync_layout(&mut self, tree: &mut UiTree) -> bool {
        self.sync_layout_with_options(tree, DispatchOptions::default())
    }

    /// Synchronizes layout with the host's current pointer policies for stationary drag picking.
    pub fn sync_layout_with_options(
        &mut self,
        tree: &mut UiTree,
        options: DispatchOptions<'_>,
    ) -> bool {
        if !self.owns_tree(tree) {
            return false;
        }
        let layout_changed = self.sync_virtual_trees(tree, options);
        if !layout_changed {
            let allowed = self.drop_policy(options);
            tree.reconcile_scrolled_drag_over(DispatchOptions {
                drop_allowed: (!self.drag_has_external_drop_policy
                    || options.drop_allowed.is_some())
                .then_some(&allowed as &DropAllowed<'_>),
                ..options
            });
        }
        self.sync_menu_layout(tree);
        for id in &self.ranges {
            if let Some(Control::Range(control)) = self.controls.get(id) {
                control.sync_layout(tree, *id);
            }
        }
        layout_changed
    }

    pub(super) fn drop_policy<'a>(
        &'a self,
        options: DispatchOptions<'a>,
    ) -> impl Fn(&UiTree, Option<NodeId>, NodeId, &DragPayload, DropZone) -> bool + 'a {
        move |tree, source, target, payload, zone| {
            self.tree_drop_allowed(tree, source, target, payload, zone)
                && options
                    .drop_allowed
                    .is_none_or(|allowed| allowed(tree, source, target, payload, zone))
        }
    }

    fn range_owner(&self, tree: &UiTree, target: NodeId) -> Option<NodeId> {
        if self.ranges.is_empty() {
            return None;
        }
        successors(Some(target), |&node| {
            (!tree.layers().is_layer_root(node))
                .then(|| tree.parent(node))
                .flatten()
        })
        .find(|node| self.ranges.contains(node))
    }

    fn cancel_interrupted_ranges(&mut self, tree: &mut UiTree) {
        self.range_drags.retain(|id| {
            let Some(Control::Range(control)) = self.controls.get_mut(id) else {
                return false;
            };
            control.cancel_if_capture_lost(tree, *id);
            control.is_dragging()
        });
    }

    /// Updates a value from host state. Numeric drafts retain their text and surface conflicts.
    /// Call with `Null` for numbers whose host-owned values differ, including changed mixed values.
    #[must_use]
    pub fn set_value(&mut self, tree: &mut UiTree, id: NodeId, value: UiValue) -> bool {
        if !self.owns_tree(tree) {
            return false;
        }
        self.cancel_interrupted_number(tree);
        self.apply_value(tree, id, value)
    }

    pub(super) fn apply_value(&mut self, tree: &mut UiTree, id: NodeId, value: UiValue) -> bool {
        if self.kind(id) == Some(WidgetKind::DragNumber) {
            return self.set_number_value(tree, id, value);
        }
        if tree.is_text_editing(id) || tree.kind(id).is_none() {
            return false;
        }
        let widget = self.kind(id);
        match self.controls.get_mut(&id) {
            Some(Control::Toggle(toggle)) => {
                match value {
                    UiValue::Bool(value) => toggle.checked = value,
                    UiValue::Null => toggle.checked = false,
                    _ => return false,
                }
                toggle.show(tree, id, value == UiValue::Null);
                true
            }
            Some(Control::Menu(menu)) => {
                tree.set_pseudo_state(id, PseudoState::INDETERMINATE, value == UiValue::Null);
                menu.set_value(tree, id, &value) || value == UiValue::Null
            }
            Some(Control::Range(control)) => control.sync_value(tree, id, &value),
            Some(Control::Tabs(_)) => self.set_tabs_value(tree, id, &value),
            _ if widget == Some(WidgetKind::TextInput) => {
                tree.set_pseudo_state(id, PseudoState::INDETERMINATE, value == UiValue::Null);
                let _ = tree
                    .node_mut(id)
                    .is_ok_and(|mut node| node.apply_property("value", &value));
                true
            }
            _ => false,
        }
    }

    #[must_use]
    pub fn dispatch(
        &mut self,
        tree: &mut UiTree,
        root: NodeId,
        event: InputEvent,
        options: DispatchOptions<'_>,
    ) -> InputResponse {
        tree.with_input_origin(root, event.seat(), |tree| {
            self.dispatch_controls(tree, root, event, options)
        })
    }

    fn dispatch_controls(
        &mut self,
        tree: &mut UiTree,
        root: NodeId,
        event: InputEvent,
        options: DispatchOptions<'_>,
    ) -> InputResponse {
        use InputEvent::*;
        if !self.owns_tree(tree) {
            return InputResponse::default();
        }
        let action_start = tree.pending_actions().len();
        self.prune(tree);
        if matches!(
            event,
            PointerDown { .. } | PointerMove { .. } | PointerUp { .. }
        ) || event.scroll_delta().is_some()
        {
            for id in &self.ranges {
                if let Some(Control::Range(control)) = self.controls.get(id) {
                    control.refresh_linked_scrollbar(tree, *id);
                }
            }
        }
        let seat = event.seat();
        let focus = tree.focused_for_seat(seat);
        if (is_cancel(&event) || matches!(event, WindowFocus(false)))
            && let Some(Control::Number(_, interaction)) =
                focus.and_then(|id| self.controls.get_mut(&id))
        {
            interaction.fine_step = None;
        }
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
        let captured = match event {
            PointerDown { id, .. }
            | PointerUp { id, .. }
            | PointerMove { id, .. }
            | PointerCancel { id } => tree.pointer_capture(id).map(|capture| capture.target),
            _ => None,
        };
        let mut response = {
            let allowed = self.drop_policy(options);
            tree.dispatch(
                root,
                event.clone(),
                DispatchOptions {
                    drop_allowed: Some(&allowed),
                    ..options
                },
            )
        };
        if let Some(drag) = tree.drag_session() {
            if matches!(event, PointerMove { id, .. } if id == drag.pointer()) {
                self.drag_has_external_drop_policy = options.drop_allowed.is_some();
            }
        } else {
            self.drag_has_external_drop_policy = false;
        }
        let source = event_source(tree, &event);
        let activation = tree.input_activation();
        if seat == SeatId::PRIMARY
            && (!matches!(event, KeyDown { .. } | KeyUp { .. }) || tree.window_has_focus(root))
        {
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
            activation.filter(|id| !matches!(self.controls.get(id), Some(Control::Number(..))))
        {
            response.consumed |= self.activate(tree, root, id, source, seat);
        }
        if let PointerMove { id, point, .. } = event
            && !matches!(id, PointerId::Touch(_))
            && captured.is_none()
            && tree.drag_session().is_none()
        {
            self.menu_bar_hover(tree, root, point, options.hit_filter, source, seat);
            if let Some(target) = response.target {
                self.menu_hover(tree, root, target, source, seat);
            }
        }
        if let Some(id) = tree.input_control_key() {
            match &event {
                KeyDown { stroke, .. } => {
                    response.consumed |= self.control_key(tree, root, id, stroke, seat)
                }
                Navigate { direction, .. } => {
                    let stroke = KeyStroke::logical(KeyCode::Arrow(*direction), Default::default());
                    response.consumed |= self.control_key(tree, root, id, &stroke, seat);
                }
                _ => {}
            }
            response.target = tree.focused_for_seat(seat);
        }
        let pointer = matches!(
            &event,
            PointerDown { .. } | PointerMove { .. } | PointerUp { .. } | PointerCancel { .. }
        );
        let target = tree
            .input_control_key()
            .or_else(|| pointer.then_some(captured.or(response.target)).flatten());
        if let Some(target) = target
            && let Some(owner) = self.range_owner(tree, target)
            && let Some(Control::Range(control)) = self.controls.get_mut(&owner)
        {
            let captured_before = captured == Some(control.focus_target(owner));
            control.input(tree, root, owner, &event, captured_before, &mut response);
            if control.is_dragging() {
                self.range_drags.insert(owner);
            } else {
                self.range_drags.remove(&owner);
            }
        }
        self.cancel_interrupted_ranges(tree);
        self.sync_dropdown_semantics(tree);
        self.sync_modal_semantics(tree);
        self.virtual_tree_after_input(tree, &event, action_start, options);
        response.pointer_lock = tree.take_pointer_lock_request().or(response.pointer_lock);
        self.invalidate_store_edits(tree, action_start);
        response
    }

    fn control_key(
        &mut self,
        tree: &mut UiTree,
        root: NodeId,
        id: NodeId,
        stroke: &KeyStroke,
        seat: SeatId,
    ) -> bool {
        match self.controls.get(&id) {
            Some(Control::Number(..)) => self.number_key(tree, root, id, stroke, seat),
            Some(Control::Outline(_)) => self.outline_key(tree, root, id, stroke, seat),
            Some(Control::Range(_)) => false,
            _ if matches!(self.targets.get(&id), Some(Target::Tab(..))) => {
                self.tabs_key(tree, root, id, stroke, seat)
            }
            _ => self.menu_key(tree, root, id, stroke, seat),
        }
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
            Some(Target::NumberStep(owner, increment)) => {
                self.step_number(tree, root, owner, increment, source, seat)
            }
            Some(Target::NumberHandle(_)) => false,
            Some(Target::MenuTrigger(owner)) => {
                self.activate_menu_trigger(tree, root, owner, source, seat)
            }
            Some(Target::Option(owner, _)) => {
                self.activate_menu_item(tree, root, id, owner, source, seat)
            }
            Some(Target::Tab(owner, index)) => self.activate_tab(tree, owner, index, source, seat),
            Some(Target::TabClose(owner, index)) => {
                self.request_tab_close_at(tree, owner, index, source, seat)
            }
            Some(Target::ModalOpen(owner) | Target::ModalClose(owner)) => {
                self.toggle_modal(tree, root, owner, id, source, seat)
            }
            Some(Target::Fold(row)) => self.toggle_row_from(tree, row, None, source),
            Some(Target::Row(_)) => {
                let modifiers = tree.input_modifiers();
                self.activate_tree_row(
                    tree,
                    id,
                    source,
                    seat == SeatId::PRIMARY && tree.shortcut_platform().is_primary(modifiers),
                    seat == SeatId::PRIMARY && modifiers.shift,
                )
            }
            None => match self.controls.get_mut(&id) {
                Some(Control::Toggle(toggle)) => {
                    if !tree.can_interact_for_seat(
                        root,
                        seat,
                        id,
                        fret_core::behaviors::Interaction::Edit,
                    ) {
                        return false;
                    }
                    let controlled = self.authored.controlled_toggles.contains(&id);
                    if controlled && toggle.path.is_none() {
                        return false;
                    }
                    let checked = !toggle.checked;
                    if !controlled {
                        toggle.checked = checked;
                        toggle.show(tree, id, false);
                    }
                    emit(
                        tree,
                        id,
                        toggle.path,
                        EditMode::Absolute(UiValue::Bool(checked)),
                        EditPhase::Commit,
                        source,
                    );
                    control_cue(tree, id, CueTrigger::ValueChange, source, seat);
                    true
                }
                Some(Control::Menu(_)) => self.activate_menu_trigger(tree, root, id, source, seat),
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
        if !self.owns_tree(tree) || tree.semantics_id(request.target) != request.semantics_id {
            return false;
        }
        let action_start = tree.pending_actions().len();
        let handled = self.perform_semantic_action(tree, root, request);
        self.invalidate_store_edits(tree, action_start);
        handled
    }

    fn perform_semantic_action(
        &mut self,
        tree: &mut UiTree,
        root: NodeId,
        request: SemanticActionRequest,
    ) -> bool {
        let SemanticActionRequest {
            target: id,
            action,
            numeric,
            ..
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
                ) || self.set_menu_expanded(tree, root, id, expand, source, SeatId::PRIMARY)
                    || self.toggle_row_from(tree, id, Some(expand), source)
            }
            SemanticAction::INCREMENT | SemanticAction::DECREMENT | SemanticAction::SET_VALUE => {
                if let Some(owner) = self.range_owner(tree, id)
                    && let Some(Control::Range(control)) = self.controls.get_mut(&owner)
                    && control.focus_target(owner) == id
                {
                    return control.can_edit(tree, root, owner, SeatId::PRIMARY)
                        && control.semantic_value(tree, owner, action, numeric);
                }
                if matches!(self.number, Some((node, _)) if node == id)
                    || self.number_drafts.contains_key(&id)
                {
                    return false;
                }
                let Some(Control::Number(number, interaction)) = self.controls.get_mut(&id) else {
                    return numeric.is_some_and(|value| {
                        tree.edit_semantic_value(root, id, action, UiValue::F64(value))
                    });
                };
                if !matches!(tree.kind(id), Some(NodeKind::Text(_))) || tree.is_text_editing(id) {
                    return false;
                }
                interaction.fine_step = None;
                let next = match action {
                    SemanticAction::INCREMENT => number.step_value(1.0),
                    SemanticAction::DECREMENT => number.step_value(-1.0),
                    _ => {
                        let Some(value) =
                            numeric.and_then(|value| number.coerce(&UiValue::F64(value)))
                        else {
                            return false;
                        };
                        value
                    }
                };
                if next == number.value {
                    return false;
                }
                number.value = next;
                number.show(tree, id, interaction.fill);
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
}

pub(super) fn event_source(tree: &UiTree, event: &InputEvent) -> ChangeSource {
    match event {
        InputEvent::PointerDown { id, .. }
        | InputEvent::PointerUp { id, .. }
        | InputEvent::PointerMove { id, .. }
        | InputEvent::PointerCancel { id }
        | InputEvent::Wheel { id, .. }
        | InputEvent::TrackpadScroll { id, .. } => id.source(),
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
    matches!(event, InputEvent::Cancel { .. })
        || matches!(event, InputEvent::KeyDown { stroke, repeat: false }
            if stroke.key == KeyCode::Escape && !stroke.modifiers.shortcut())
}

impl Toggle {
    fn show(&self, tree: &mut UiTree, id: NodeId, mixed: bool) {
        tree.set_check_state(id, (!mixed).then_some(self.checked));
        if let Some(indicators) = &self.indicators {
            let _ = tree
                .node_mut(id)
                .and_then(|mut node| node.set_text(indicators[usize::from(self.checked)].clone()));
        }
    }
}
