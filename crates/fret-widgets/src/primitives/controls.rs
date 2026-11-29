use std::iter::successors;
use std::sync::Arc;

use fret_core::behaviors::KeepLifecycle;
use fret_core::input::{CursorIcon, DragPayload, DropAllowed, KeyCode, Modifiers};
use fret_core::layout::{Display, FlexDirection, Overflow};
use fret_core::semantics::{
    SemanticActionRequest, SemanticsActions as SemanticAction, SemanticsRole,
};
use fret_core::{
    ChangeSource, EditPhase, InputEvent, InputResponse, NodeId, NodeKind, NodeStyle, PseudoState,
    TreeError, UiTree, UiValue,
};
use fret_data::expr::CompiledExpr;
use fret_data::{DataStore, MountId, PathOrigin};
use smol_str::SmolStr;

use super::tree_view::visible_rows;
use super::{
    Control, NumberMode, NumberRange, Primitive, TabPage, TabSet, Tabs, Target, WidgetKind,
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
        use Primitive::*;
        let widget = match &primitive {
            Box => WidgetKind::Box,
            Text(_) => WidgetKind::Text,
            Sprite { .. } => WidgetKind::Sprite,
            Button { .. } => WidgetKind::Button,
            TextInput { .. } => WidgetKind::TextInput,
            ScrollView => WidgetKind::ScrollView,
            DragNumber(_) => WidgetKind::DragNumber,
            Toggle { .. } => WidgetKind::Toggle,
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
            DragNumber(_) | Toggle { .. } => NodeKind::Text(SmolStr::default()),
            _ => NodeKind::Box,
        };
        style.focusable |= matches!(
            primitive,
            Button { .. }
                | TextInput { .. }
                | DragNumber(_)
                | Toggle { .. }
                | Dropdown(_)
                | Viewport {
                    interactive: true,
                    ..
                }
        );
        if matches!(primitive, ScrollView) {
            style.overflow = Overflow::Scroll;
        }
        if matches!(primitive, TreeView(_) | Tabs(_)) {
            style.flex_direction = FlexDirection::Column;
        }
        let id = spawn(tree, parent, kind, style)?;
        self.kinds.insert(id, widget);
        if let Err(error) = self.configure(tree, id, primitive) {
            self.remove(tree, id);
            return Err(error);
        }
        use SemanticsRole as Role;
        let role = match widget {
            WidgetKind::Button | WidgetKind::Dropdown => Role::Button,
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
                | Primitive::Toggle { .. }
                | Primitive::Dropdown(_)
        ) {
            tree.set_control_activation(id, true);
        }
        let control = match primitive {
            Primitive::Button { action, .. } => {
                if let Some(action) = action {
                    tree.set_click_action(id, action);
                }
                tree.set_cursor(id, CursorIcon::Pointer);
                return Ok(());
            }
            Primitive::TextInput { binding, .. } => {
                if let Some(binding) = binding {
                    tree.set_write_bindings(id, &[("value".into(), binding)]);
                }
                tree.set_cursor(id, CursorIcon::Text);
                tree.set_text_input(id, true);
                return Ok(());
            }
            Primitive::DragNumber(mut number) => {
                number.range = number.range.normalized();
                number.value = number
                    .coerce(&number.value)
                    .unwrap_or_else(|| number.range.zero());
                tree.set_text(id, number.label())?;
                tree.set_cursor(id, CursorIcon::Grab);
                Control::Number(number)
            }
            Primitive::Toggle { checked, path } => {
                show_toggle(tree, id, checked);
                tree.set_cursor(id, CursorIcon::Pointer);
                Control::Toggle { checked, path }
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
    pub fn remove(&mut self, tree: &mut UiTree, id: NodeId) -> bool {
        self.suspend(tree, id);
        let mut nodes = vec![id];
        while let Some(node) = nodes.pop() {
            nodes.extend_from_slice(tree.children(node));
            self.kinds.remove(&node);
            self.controls.remove(&node);
            self.targets.remove(&node);
        }
        tree.remove_subtree(id)
    }

    /// Drops controller state for nodes retired outside the widget registry.
    pub fn prune(&mut self, tree: &mut UiTree) {
        let live = |id, tree: &UiTree| tree.kind(id).is_some();
        self.cancel_interrupted_number(tree);
        self.kinds.retain(|&id, _| live(id, tree));
        self.controls.retain(|&id, _| live(id, tree));
        self.targets.retain(|&id, _| live(id, tree));
    }

    /// Suspends popup and pointer routing and ends edits before hiding a subtree.
    pub fn suspend(&mut self, tree: &mut UiTree, root: NodeId) {
        if let Some((node, _)) = self.number.as_ref()
            && successors(Some(*node), |&node| tree.parent(node)).any(|node| node == root)
        {
            self.cancel_number(tree, *node);
        }
        tree.suspend_input(root);
    }

    pub fn kind(&self, id: NodeId) -> Option<WidgetKind> {
        self.kinds.get(&id).copied()
    }

    /// Binds the widget subtree to the canonical theme paths. Call when mounting a themed subtree.
    /// These are the style bindings for these nodes. Values continue to update via `DataStore::flush`.
    pub fn bind_theme(
        &self,
        tree: &UiTree,
        store: &mut DataStore,
        root: NodeId,
        namespace: Option<&MountId>,
    ) {
        let mut nodes = vec![(root, false)];
        while let Some((id, popup)) = nodes.pop() {
            for &child in tree.children(id) {
                let popup = self.dropdown_layer(id) == Some(child);
                nodes.push((child, popup));
            }
            let surface = match (self.kind(id), self.targets.get(&id)) {
                (
                    Some(
                        WidgetKind::TextInput
                        | WidgetKind::DragNumber
                        | WidgetKind::Dropdown
                        | WidgetKind::Toggle,
                    ),
                    _,
                ) => Some("$surface.input"),
                (Some(WidgetKind::ScrollView | WidgetKind::Viewport), _) => Some("$surface.base"),
                (Some(WidgetKind::Button), _) | (_, Some(Target::Option(..) | Target::Tab(..))) => {
                    Some("$surface.raised")
                }
                _ => popup.then_some("$surface.overlay"),
            };
            let text = tree.kind(id).and_then(NodeKind::text_content).is_some();
            let mut tokens = Vec::new();
            if text {
                tokens.extend([
                    ("text-color", "$text.primary"),
                    ("font-family", "$font.ui"),
                    ("font-size", "$font.size-md"),
                ]);
            }
            if let Some(surface) = surface {
                tokens.extend([
                    ("background", surface),
                    ("border-color", "$border.default"),
                    ("radius", "$radius.sm"),
                ]);
            }
            if !tokens.is_empty() {
                let bindings: Vec<_> = tokens
                    .into_iter()
                    .map(|(prop, token)| {
                        let scoped = namespace.map(|scope| scope.qualify(token));
                        let path = store.path_with_origin(
                            scoped.as_deref().unwrap_or(token),
                            PathOrigin::Token,
                        );
                        (prop.into(), Arc::new(CompiledExpr::Direct(path)), None)
                    })
                    .collect();
                store.replace_bindings(tree, id, bindings);
            }
        }
    }

    /// Updates an idle value from host state. Interactive edits keep their own draft.
    pub fn set_value(&mut self, tree: &mut UiTree, id: NodeId, value: UiValue) -> bool {
        self.cancel_interrupted_number(tree);
        if self
            .number
            .as_ref()
            .is_some_and(|(node, mode)| *node == id && !matches!(mode, NumberMode::Press { .. }))
            || tree.is_text_editing(id)
            || tree.kind(id).is_none()
        {
            return false;
        }
        match self.controls.get_mut(&id) {
            Some(Control::Number(number)) if matches!(tree.kind(id), Some(NodeKind::Text(_))) => {
                let Some(value) = number.coerce(&value) else {
                    return false;
                };
                number.value = value;
                number.semantics(tree, id);
                tree.set_text(id, number.label()).is_ok()
            }
            Some(Control::Toggle { checked, .. }) => {
                let UiValue::Bool(value) = value else {
                    return false;
                };
                *checked = value;
                show_toggle(tree, id, value);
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

    pub fn dispatch_input(
        &mut self,
        tree: &mut UiTree,
        root: NodeId,
        event: InputEvent,
    ) -> InputResponse {
        self.dispatch_input_with_drop(tree, root, event, &|_, _, _, _, _| true)
    }

    pub fn dispatch_input_with_drop(
        &mut self,
        tree: &mut UiTree,
        root: NodeId,
        event: InputEvent,
        drop_allowed: &DropAllowed<'_>,
    ) -> InputResponse {
        use InputEvent::*;
        self.cancel_interrupted_number(tree);
        let focus = tree.focused();
        let composing = focus.is_some_and(|id| tree.marked_range_utf16(id).is_some());
        if let KeyDown { stroke, .. } | KeyUp { stroke } = &event {
            self.modifiers = stroke.modifiers;
        }
        if matches!(event, WindowFocus(false)) {
            self.modifiers = Modifiers::default();
        }
        let allowed =
            |tree: &UiTree, source: Option<NodeId>, target, payload: &DragPayload, zone| {
                let branch = source.and_then(|id| match self.targets.get(&id) {
                    Some(Target::Row(branch)) => Some(branch.group),
                    _ => None,
                });
                !branch.is_some_and(|group| {
                    successors(Some(target), |&id| tree.parent(id)).any(|id| id == group)
                }) && drop_allowed(tree, source, target, payload, zone)
            };
        let mut response = tree.dispatch_input_with_drop(root, event.clone(), &allowed);
        let source = event_source(tree, &event);
        let activation = tree.input_activation();
        self.update_number(
            tree,
            &event,
            response.target,
            activation,
            composing,
            &mut response,
        );
        if let Some(id) =
            activation.filter(|id| !matches!(self.controls.get(id), Some(Control::Number(_))))
        {
            response.consumed |= self.activate(tree, root, id, source);
        }
        if let Some(direction) = tree.input_navigation() {
            if let Some(id) = focus.filter(|id| Some(*id) == tree.focused()) {
                response.consumed |= self.fold_key(tree, id, direction);
            } else if let Some(&Target::Tab(tabs, index)) =
                tree.focused().and_then(|id| self.targets.get(&id))
                && let Some(old) = focus.and_then(|id| self.targets.get(&id))
                && matches!(old, Target::Tab(group, _) if *group == tabs)
            {
                self.activate_tab(tree, tabs, index, source);
            }
        }
        response.pointer_lock = tree.take_pointer_lock_request().or(response.pointer_lock);
        response
    }

    fn activate(
        &mut self,
        tree: &mut UiTree,
        root: NodeId,
        id: NodeId,
        source: ChangeSource,
    ) -> bool {
        match self.targets.get(&id).copied() {
            Some(Target::Option(owner, index)) => {
                let Some(Control::Menu(menu)) = self.controls.get_mut(&owner) else {
                    return false;
                };
                menu.config.selected = Some(index);
                menu.show(tree, owner);
                tree.close_layer(menu.layer);
                emit(
                    tree,
                    owner,
                    menu.config.path,
                    UiValue::Str(Arc::from(menu.config.options[index].as_str())),
                    EditPhase::Commit,
                    source,
                );
                true
            }
            Some(Target::Tab(owner, index)) => self.activate_tab(tree, owner, index, source),
            Some(Target::Fold(row)) => self.toggle_row(tree, row, None),
            Some(Target::Row(branch)) => {
                let Some(key) = tree.key(id).map(SmolStr::new) else {
                    return false;
                };
                let Some(Control::Outline(outline)) = self.controls.get_mut(&branch.tree) else {
                    return false;
                };
                let extend = self.modifiers.shift;
                let order = if extend {
                    visible_rows(tree, branch.tree)
                } else {
                    Vec::new()
                };
                let prior: Vec<_> = outline.selection.iter().cloned().collect();
                outline.selection.select(
                    key,
                    &order,
                    extend,
                    self.modifiers.ctrl || self.modifiers.meta,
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
                Some(Control::Toggle { checked, path }) => {
                    *checked = !*checked;
                    show_toggle(tree, id, *checked);
                    emit(
                        tree,
                        id,
                        *path,
                        UiValue::Bool(*checked),
                        EditPhase::Commit,
                        source,
                    );
                    true
                }
                Some(Control::Menu(menu)) => menu.open(tree, root, id),
                _ => false,
            },
        }
    }

    pub fn run_semantic_action(
        &mut self,
        tree: &mut UiTree,
        root: NodeId,
        request: SemanticActionRequest,
    ) -> bool {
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
                self.activate(tree, root, id, source) || triggered
            }
            SemanticAction::EXPAND | SemanticAction::COLLAPSE => {
                let expand = action == SemanticAction::EXPAND;
                tree.trigger(id, if expand { "expand" } else { "collapse" }, source)
                    || self.toggle_row(tree, id, Some(expand))
            }
            SemanticAction::INCREMENT | SemanticAction::DECREMENT | SemanticAction::SET_VALUE => {
                if matches!(self.number, Some((node, NumberMode::Scrub { .. })) if node == id) {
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
                let _ = tree.set_text(id, number.label());
                number.semantics(tree, id);
                emit(
                    tree,
                    id,
                    number.path,
                    number.value.clone(),
                    EditPhase::Commit,
                    source,
                );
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
            NodeStyle {
                display: Display::None,
                ..Default::default()
            },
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
                    NodeStyle {
                        display: if active { Display::Flex } else { Display::None },
                        ..column()
                    },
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
                self.remove(tree, panel);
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
    ) -> bool {
        if self.select_tab(tree, root, index)
            && let Some(Control::Tabs(tabs)) = self.controls.get(&root)
        {
            emit(
                tree,
                root,
                tabs.path,
                UiValue::I64(index as i64),
                EditPhase::Commit,
                source,
            );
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
        _ => tree.active_input_device().source(),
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

fn show_toggle(tree: &mut UiTree, id: NodeId, checked: bool) {
    tree.set_pseudo_state(id, PseudoState::CHECKED, checked);
    let _ = tree.set_text(id, if checked { "✓" } else { "□" });
}
