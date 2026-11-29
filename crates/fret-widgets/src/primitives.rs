//! Hostless retained primitives over Fret's input, focus, layers, and action queue.

use std::{collections::HashMap, iter::successors, sync::Arc};

use fret_core::{
    ActionId, ChangeSource, EditPhase, InputEvent, InputResponse, NavDirection, NodeId, NodeKind,
    NodeStyle, PathId, PointerButton, PointerEvents, PointerId, PseudoState, TreeError, UiAction,
    UiTree, UiValue, WriteBinding,
    behaviors::{
        FocusScope, KeepLifecycle, Layer, LayerKind, NavNeighbors, NavTarget, PlacementSide,
        RovingFocus, RowKey, SelectionMode, SelectionModel, compute_placement,
    },
    input::{
        CursorIcon, DragKindId, DragPayload, DropAllowed, DropTarget, DropZone, KeyCode, Modifiers,
        PointerCapture,
    },
    layout::{Display, EdgeInsets, FlexDirection, Length, Overflow, Position},
    semantics::{
        SemanticActionRequest, SemanticsActions as SemanticAction, SemanticsFlags, SemanticsNode,
        SemanticsNumeric, SemanticsRole,
    },
};
use fret_data::{DataStore, MountId, PathOrigin, expr::CompiledExpr};
use fret_render::{NineSliceInsets, TextureId, UvRect};
use smol_str::{SmolStr, format_smolstr};

/// The 12 canonical orthogonal widget primitives supported by Fret.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WidgetKind {
    Box,
    Text,
    Sprite,
    Button,
    TextInput,
    ScrollView,
    DragNumber,
    Toggle,
    Dropdown,
    TreeView,
    Tabs,
    Viewport,
}

impl WidgetKind {
    pub const ALL: [Self; 12] = [
        Self::Box,
        Self::Text,
        Self::Sprite,
        Self::Button,
        Self::TextInput,
        Self::ScrollView,
        Self::DragNumber,
        Self::Toggle,
        Self::Dropdown,
        Self::TreeView,
        Self::Tabs,
        Self::Viewport,
    ];
}

/// Data used to mount a primitive. Apply visual styles through `NodeStyle` and tokens.
#[derive(Debug)]
pub enum Primitive {
    Box,
    Text(SmolStr),
    Sprite {
        texture: TextureId,
        uv: UvRect,
        nine_slice: Option<NineSliceInsets>,
    },
    Button {
        label: SmolStr,
        action: Option<ActionId>,
    },
    TextInput {
        value: SmolStr,
        binding: Option<WriteBinding>,
    },
    ScrollView,
    DragNumber(DragNumber),
    Toggle {
        checked: bool,
        path: Option<PathId>,
    },
    Dropdown(Dropdown),
    TreeView(TreeView),
    Tabs(Tabs),
    Viewport {
        texture: TextureId,
        uv: UvRect,
        interactive: bool,
        content_size: Option<[f32; 2]>,
    },
}

#[derive(Debug, Clone, Copy)]
pub enum NumberRange {
    Integer { min: i64, max: i64 },
    Float { min: f64, max: f64 },
}

#[derive(Debug)]
pub struct DragNumber {
    pub value: UiValue,
    pub range: NumberRange,
    pub speed: f32,
    pub path: Option<PathId>,
}

#[derive(Debug)]
pub struct Dropdown {
    pub options: Vec<SmolStr>,
    pub selected: Option<usize>,
    pub path: Option<PathId>,
}

#[derive(Debug)]
pub struct TreeItem {
    pub key: RowKey,
    pub label: SmolStr,
    pub expanded: bool,
    pub children: Vec<TreeItem>,
}

#[derive(Debug)]
pub struct TreeView {
    pub items: Vec<TreeItem>,
    pub selection: SelectionMode,
    pub drag_kind: Option<DragKindId>,
}

#[derive(Debug)]
pub struct Tab {
    pub label: SmolStr,
    pub lifecycle: KeepLifecycle,
}

#[derive(Debug)]
pub struct Tabs {
    pub items: Vec<Tab>,
    pub selected: usize,
    pub path: Option<PathId>,
}

#[derive(Debug)]
struct Menu {
    config: Dropdown,
    label: NodeId,
    layer: NodeId,
    options: Vec<NodeId>,
}

#[derive(Debug, Clone, Copy)]
struct Branch {
    tree: NodeId,
    group: NodeId,
    children: NodeId,
    fold: NodeId,
}

#[derive(Debug)]
struct Outline {
    selection: SelectionModel,
    rows: HashMap<RowKey, NodeId>,
}

#[derive(Debug)]
struct TabPage {
    header: NodeId,
    panel: Option<NodeId>,
    lifecycle: KeepLifecycle,
    display: Display,
}

#[derive(Debug)]
struct TabSet {
    pages: Vec<TabPage>,
    selected: Option<usize>,
    parking: NodeId,
    path: Option<PathId>,
}

#[derive(Debug)]
enum Control {
    Number(DragNumber),
    Toggle { checked: bool, path: Option<PathId> },
    Menu(Menu),
    Outline(Outline),
    Tabs(TabSet),
}

#[derive(Debug, Clone, Copy)]
enum Target {
    Option(NodeId, usize),
    Tab(NodeId, usize),
    Row(Branch),
    Fold(NodeId),
}

#[derive(Debug)]
enum NumberMode {
    Press {
        pointer: PointerId,
        delta: [f64; 2],
    },
    Scrub {
        pointer: PointerId,
        base: UiValue,
        delta: f64,
    },
    Type {
        base: UiValue,
    },
}

/// Widget state for one `UiTree`. Dispatch through this registry for interactive primitives.
#[derive(Debug, Default)]
pub struct Widgets {
    kinds: HashMap<NodeId, WidgetKind>,
    controls: HashMap<NodeId, Control>,
    targets: HashMap<NodeId, Target>,
    number: Option<(NodeId, NumberMode)>,
    modifiers: Modifiers,
    next_drag_handle: u64,
}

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

    fn cancel_number(&mut self, tree: &mut UiTree, id: NodeId) {
        if self.number.as_ref().is_some_and(|(node, _)| *node == id) {
            let Some((_, mode)) = self.number.take() else {
                return;
            };
            let base = match mode {
                NumberMode::Press { .. } => return,
                NumberMode::Scrub { base, .. } | NumberMode::Type { base } => base,
            };
            if let Some(Control::Number(number)) = self.controls.get_mut(&id) {
                if matches!(tree.kind(id), Some(NodeKind::Text(_))) {
                    finish_number(tree, id, number, None, base, ChangeSource::Programmatic);
                } else {
                    number.value = base;
                    emit(
                        tree,
                        id,
                        number.path,
                        number.value.clone(),
                        EditPhase::Cancel,
                        ChangeSource::Programmatic,
                    );
                }
            }
        }
    }

    fn cancel_interrupted_number(&mut self, tree: &mut UiTree) {
        if let Some((id, mode)) = self.number.as_ref() {
            let captured = |pointer| {
                tree.pointer_capture(pointer)
                    .is_some_and(|capture| capture.target == *id)
            };
            if !matches!(tree.kind(*id), Some(NodeKind::Text(_))) {
                tree.suspend_input(*id);
                self.cancel_number(tree, *id);
            } else if matches!(mode, NumberMode::Press { pointer, .. } | NumberMode::Scrub { pointer, .. } if !captured(*pointer))
            {
                self.cancel_number(tree, *id);
            }
        }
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

    fn update_number_semantics(&self, tree: &mut UiTree, id: NodeId) {
        if let Some(Control::Number(number)) = self.controls.get(&id) {
            number.semantics(tree, id);
        }
    }

    fn mount_menu(
        &mut self,
        tree: &mut UiTree,
        id: NodeId,
        mut config: Dropdown,
    ) -> Result<Menu, TreeError> {
        config.selected = config
            .selected
            .filter(|&index| index < config.options.len());
        let label = text_child(tree, id, SmolStr::default())?;
        tree.set_cursor(id, CursorIcon::Pointer);
        let layer = spawn(
            tree,
            Some(id),
            NodeKind::Box,
            NodeStyle {
                display: Display::None,
                position: Position::Absolute,
                overflow: Overflow::Scroll,
                ..column()
            },
        )?;
        let mut options = Vec::with_capacity(config.options.len());
        for (index, text) in config.options.iter().enumerate() {
            let option = focus_label(tree, layer, text.clone())?;
            set_semantics(tree, option, SemanticsRole::Option, Some(text.clone()));
            self.targets.insert(option, Target::Option(id, index));
            options.push(option);
        }
        roving(tree, layer, &options, true);
        Ok(Menu {
            config,
            label,
            layer,
            options,
        })
    }

    pub fn dropdown_layer(&self, id: NodeId) -> Option<NodeId> {
        match self.controls.get(&id)? {
            Control::Menu(menu) => Some(menu.layer),
            _ => None,
        }
    }

    fn mount_outline(
        &mut self,
        tree: &mut UiTree,
        root: NodeId,
        config: TreeView,
    ) -> Result<Outline, TreeError> {
        let mut rows = HashMap::new();
        let mut work = vec![(root, config.items.into_iter())];
        while let Some((parent, items)) = work.last_mut() {
            let Some(item) = items.next() else {
                work.pop();
                continue;
            };
            let group = spawn(tree, Some(*parent), NodeKind::Box, column())?;
            let row = spawn(
                tree,
                Some(group),
                NodeKind::Box,
                NodeStyle {
                    focusable: true,
                    ..Default::default()
                },
            )?;
            if rows.insert(item.key.clone(), row).is_some() {
                return Err(TreeError::InvalidChildOrder);
            }
            tree.set_key(row, item.key)?;
            tree.set_control_activation(row, true);
            tree.set_cursor(row, CursorIcon::Pointer);
            let fold = spawn(
                tree,
                Some(row),
                NodeKind::Text(fold_label(item.expanded, !item.children.is_empty())),
                NodeStyle::default(),
            )?;
            tree.set_control_activation(fold, !item.children.is_empty());
            set_semantics(tree, row, SemanticsRole::TreeItem, Some(item.label.clone()));
            if !item.children.is_empty() {
                set_expanded(tree, row, item.expanded);
            }
            text_child(tree, row, item.label)?;
            let children = spawn(
                tree,
                Some(group),
                NodeKind::Box,
                NodeStyle {
                    display: if item.expanded {
                        Display::Flex
                    } else {
                        Display::None
                    },
                    ..column()
                },
            )?;
            tree.set_nav_neighbors(
                row,
                NavNeighbors {
                    left: NavTarget::Block,
                    right: NavTarget::Block,
                    ..Default::default()
                },
            );
            self.targets.insert(
                row,
                Target::Row(Branch {
                    tree: root,
                    group,
                    children,
                    fold,
                }),
            );
            self.targets.insert(fold, Target::Fold(row));
            if let Some(kind) = config.drag_kind {
                tree.set_drag_source(
                    row,
                    Some(DragPayload {
                        kind,
                        handle: self.next_drag_handle,
                        text: tree.key(row).map(SmolStr::new),
                    }),
                );
                self.next_drag_handle = self.next_drag_handle.wrapping_add(1);
                tree.set_drop_target(
                    row,
                    Some(DropTarget {
                        accepts: [kind].into_iter().collect(),
                        vertical_zones: true,
                    }),
                );
            }
            work.push((children, item.children.into_iter()));
        }
        Ok(Outline {
            selection: SelectionModel::new(config.selection),
            rows,
        })
    }

    pub fn tree_row(&self, root: NodeId, key: &str) -> Option<NodeId> {
        match self.controls.get(&root)? {
            Control::Outline(outline) => outline.rows.get(key).copied(),
            _ => None,
        }
    }

    pub fn tree_selection(&self, root: NodeId) -> Option<&SelectionModel> {
        match self.controls.get(&root)? {
            Control::Outline(outline) => Some(&outline.selection),
            _ => None,
        }
    }

    fn toggle_row(&mut self, tree: &mut UiTree, row: NodeId, open: Option<bool>) -> bool {
        let Some(Target::Row(branch)) = self.targets.get(&row).copied() else {
            return false;
        };
        if tree.children(branch.children).is_empty() {
            return false;
        }
        let hidden = tree
            .style(branch.children)
            .is_some_and(|style| style.display == Display::None);
        let open = open.unwrap_or(hidden);
        set_expanded(tree, row, open);
        if !open {
            self.suspend(tree, branch.children);
        }
        set_display(
            tree,
            branch.children,
            if open { Display::Flex } else { Display::None },
        );
        tree.set_control_activation(branch.fold, true);
        let _ = tree.set_text(branch.fold, fold_label(open, true));
        true
    }

    fn fold_key(&mut self, tree: &mut UiTree, row: NodeId, direction: NavDirection) -> bool {
        match direction {
            NavDirection::Left => self.toggle_row(tree, row, Some(false)),
            NavDirection::Right => self.toggle_row(tree, row, Some(true)),
            _ => false,
        }
    }

    /// Applies an accepted local TreeView drop after the host validates the move.
    pub fn apply_tree_drop(&mut self, tree: &mut UiTree, action: &UiAction) -> bool {
        let UiAction::DragDrop {
            source: Some(source),
            target,
            zone,
            ..
        } = action
        else {
            return false;
        };
        let get_branch = |id| match self.targets.get(id).copied()? {
            Target::Row(row) => Some(row),
            _ => None,
        };
        let Some((from, to)) = get_branch(source).zip(get_branch(target)) else {
            return false;
        };
        if source == target || from.tree != to.tree {
            return false;
        }
        let parent = match zone {
            DropZone::Inside => Some(to.children),
            _ => tree.parent(to.group),
        };
        let Some(parent) = parent else { return false };
        let previous = tree.parent(from.group);
        if tree.append_child(parent, from.group).is_err() {
            return false;
        }
        if *zone == DropZone::Inside {
            self.toggle_row(tree, *target, Some(true));
        } else {
            let siblings: Vec<_> = tree
                .children(parent)
                .iter()
                .filter(|&&child| child != from.group)
                .copied()
                .collect();
            let mut order = Vec::with_capacity(siblings.len() + 1);
            for sibling in siblings {
                if sibling == to.group && *zone == DropZone::Before {
                    order.push(from.group);
                }
                order.push(sibling);
                if sibling == to.group && *zone == DropZone::After {
                    order.push(from.group);
                }
            }
            let _ = tree.reorder_children(parent, &order);
        }
        if let Some(previous) =
            previous.filter(|&old| old != parent && tree.children(old).is_empty())
            && let Some(group) = tree.parent(previous)
            && let Some(&header) = tree.children(group).first()
            && let Some(Target::Row(branch)) = self.targets.get(&header)
        {
            if let Some(mut semantics) = tree.authored_semantics(header).cloned() {
                semantics.flags.remove(SemanticsFlags::EXPANDED);
                semantics
                    .actions
                    .remove(SemanticAction::EXPAND | SemanticAction::COLLAPSE);
                tree.set_semantics(header, Some(semantics));
            }
            tree.set_control_activation(branch.fold, false);
            let _ = tree.set_text(branch.fold, SmolStr::default());
        }
        if *zone != DropZone::Inside
            && let Some(group) = tree.parent(parent)
            && let Some(&header) = tree.children(group).first()
            && let Some(Target::Row(branch)) = self.targets.get(&header)
        {
            let open = tree
                .style(parent)
                .is_some_and(|style| style.display != Display::None);
            tree.set_control_activation(branch.fold, true);
            let _ = tree.set_text(branch.fold, fold_label(open, true));
            set_expanded(tree, header, open);
        }
        true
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

    fn update_number(
        &mut self,
        tree: &mut UiTree,
        event: &InputEvent,
        target: Option<NodeId>,
        activation: Option<NodeId>,
        composing: bool,
        response: &mut InputResponse,
    ) {
        use InputEvent::*;
        let source = event_source(tree, event);
        let mut finished = None;
        if let Some((id, mode)) = self.number.take()
            && let Some(Control::Number(number)) = self.controls.get_mut(&id)
        {
            let next = match mode {
                NumberMode::Press { pointer, mut delta } => {
                    let capture = tree.pointer_capture(pointer);
                    if matches!(event, PointerUp { id, button: PointerButton::Primary, .. } if *id == pointer)
                    {
                        if activation == Some(id) {
                            response.consumed = true;
                            Some(start_number_typing(tree, id, number, source))
                        } else {
                            None
                        }
                    } else if !capture.is_some_and(|capture| capture.target == id) {
                        None
                    } else if let PointerMove {
                        id: moving,
                        delta: step,
                        ..
                    } = event
                        && *moving == pointer
                    {
                        for (acc, step) in delta.iter_mut().zip(step) {
                            if step.is_finite() {
                                *acc += f64::from(*step);
                            }
                        }
                        let locked = delta[0].hypot(delta[1]) >= 4.0
                            && tree.capture_pointer(PointerCapture {
                                id: pointer,
                                button: PointerButton::Primary,
                                target: id,
                                pointer_lock: pointer == PointerId::Mouse,
                                cancel_on_escape: true,
                            });
                        if locked {
                            let base = number.value.clone();
                            emit(
                                tree,
                                id,
                                number.path,
                                base.clone(),
                                EditPhase::Begin,
                                source,
                            );
                            let value = number.scrub_value(&base, delta[0]);
                            number_live(tree, id, number, value, source);
                            tree.set_cursor(id, CursorIcon::Grabbing);
                            response.cursor = CursorIcon::Grabbing;
                            Some(NumberMode::Scrub {
                                pointer,
                                base,
                                delta: delta[0],
                            })
                        } else {
                            Some(NumberMode::Press { pointer, delta })
                        }
                    } else {
                        Some(NumberMode::Press { pointer, delta })
                    }
                }
                NumberMode::Scrub {
                    pointer,
                    base,
                    mut delta,
                } => {
                    let release = matches!(event, PointerUp { id, button: PointerButton::Primary, .. } if *id == pointer)
                        && target == Some(id);
                    if release
                        || !tree
                            .pointer_capture(pointer)
                            .is_some_and(|capture| capture.target == id)
                    {
                        finish_number(
                            tree,
                            id,
                            number,
                            if release {
                                Some(number.value.clone())
                            } else {
                                None
                            },
                            base,
                            pointer.source(),
                        );
                        if target == Some(id) {
                            response.cursor = CursorIcon::Grab;
                        }
                        None
                    } else {
                        if let PointerMove {
                            id: moving,
                            delta: [dx, _],
                            ..
                        } = event
                            && *moving == pointer
                            && dx.is_finite()
                        {
                            delta += f64::from(*dx);
                            let value = number.scrub_value(&base, delta);
                            number_live(tree, id, number, value, pointer.source());
                        }
                        Some(NumberMode::Scrub {
                            pointer,
                            base,
                            delta,
                        })
                    }
                }
                NumberMode::Type { base } => {
                    let in_edit = tree.is_text_editing(id);
                    let confirm = matches!(event, Confirm { .. }) && activation == Some(id);
                    if !composing
                        && in_edit
                        && response.target == Some(id)
                        && let Navigate {
                            direction: direction @ (NavDirection::Left | NavDirection::Right),
                            ..
                        } = event
                    {
                        let value = number.scrub_value(
                            &number.value,
                            if *direction == NavDirection::Left {
                                -1.0
                            } else {
                                1.0
                            },
                        );
                        if value != number.value {
                            tree.set_text_editing(id, false);
                            number_live(tree, id, number, value, source);
                            tree.set_text_editing(id, true);
                        }
                        response.consumed = true;
                    }
                    if !in_edit || (confirm && !composing) {
                        let escaped =
                            is_cancel(event) && !composing || matches!(event, WindowFocus(false));
                        let value = (!escaped)
                            .then(|| match tree.kind(id) {
                                Some(NodeKind::Text(text)) => number.parse(text),
                                _ => None,
                            })
                            .flatten();
                        finish_number(tree, id, number, value, base, source);
                        None
                    } else {
                        if tree.marked_range_utf16(id).is_none()
                            && let Some(edit) = tree.text_edit(id)
                            && let Some(value) = number.parse(edit.draft())
                            && number.value != value
                        {
                            number.value = value.clone();
                            number.semantics(tree, id);
                            emit(tree, id, number.path, value, EditPhase::Live, source);
                        }
                        Some(NumberMode::Type { base })
                    }
                }
            };
            self.number = next.map(|mode| (id, mode));
            if self.number.is_some() {
                return;
            }
            finished = Some(id);
        }
        if let PointerDown {
            id: pointer,
            button: PointerButton::Primary,
            ..
        } = event
            && let Some(id) = target
            && matches!(self.controls.get(&id), Some(Control::Number(_)))
            && matches!(tree.kind(id), Some(NodeKind::Text(_)))
            && tree
                .pointer_capture(*pointer)
                .is_some_and(|capture| capture.target == id)
        {
            self.number = Some((
                id,
                NumberMode::Press {
                    pointer: *pointer,
                    delta: [0.0; 2],
                },
            ));
        } else if let Some(id) = activation.filter(|&id| Some(id) != finished)
            && let Some(Control::Number(number)) = self.controls.get(&id)
            && matches!(tree.kind(id), Some(NodeKind::Text(_)))
        {
            self.number = Some((id, start_number_typing(tree, id, number, source)));
            response.consumed = true;
        }
    }
}

impl Menu {
    fn show(&self, tree: &mut UiTree, id: NodeId) {
        let text = self
            .config
            .selected
            .and_then(|index| self.config.options.get(index))
            .cloned()
            .unwrap_or_default();
        let _ = tree.set_text(self.label, text.clone());
        if let Some(mut node) = tree.authored_semantics(id).cloned() {
            node.value = Some(text);
            tree.set_semantics(id, Some(node));
        }
        for (index, &option) in self.options.iter().enumerate() {
            tree.set_pseudo_state(
                option,
                PseudoState::SELECTED,
                Some(index) == self.config.selected,
            );
        }
    }

    fn open(&self, tree: &mut UiTree, root: NodeId, id: NodeId) -> bool {
        if tree.layers().contains(self.layer) {
            return tree.close_layer(self.layer);
        }
        let Some(anchor) = tree.visual_bounds(id) else {
            return false;
        };
        let viewport = tree.bounds(root).unwrap_or_default();
        if self.options.is_empty() || viewport.width <= 0.0 || viewport.height <= 0.0 {
            return false;
        }
        let row_height = anchor.height.max(1.0);
        let size = [
            anchor.width.min(viewport.width),
            (row_height * self.options.len() as f32).min(viewport.height),
        ];
        let (place, _) = compute_placement(anchor, size, viewport, PlacementSide::Below, 0.0);
        let origin = tree.bounds(id).unwrap_or_default();
        let border = tree.style(id).map_or(0.0, |style| style.border_width);
        let Some(mut style) = tree.style(self.layer).cloned() else {
            return false;
        };
        style.display = Display::Flex;
        style.width = Length::Px(place.width);
        style.height = Length::Px(place.height);
        style.inset = EdgeInsets {
            left: Some(Length::Px(place.x - origin.x - border)),
            top: Length::Px(place.y - origin.y - border),
            ..Default::default()
        };
        let _ = tree.set_style(self.layer, style);
        for &option in &self.options {
            if let Some(mut style) = tree.style(option).cloned() {
                style.height = Length::Px(row_height);
                style.flex_shrink = 0.0;
                let _ = tree.set_style(option, style);
            }
        }
        if tree
            .open_layer(Layer {
                root: self.layer,
                kind: LayerKind::Menu,
                anchor: Some(id),
                light_dismiss: true,
                block_shortcuts: true,
                hide_on_close: true,
            })
            .is_err()
        {
            return false;
        }
        let first = RovingFocus::step(&self.options, None, false, true);
        tree.set_focus(
            self.config
                .selected
                .map(|index| self.options[index])
                .or(first),
        );
        true
    }
}

impl NumberRange {
    fn normalized(self) -> Self {
        match self {
            Self::Integer { min, max } => Self::Integer {
                min: min.min(max),
                max: min.max(max),
            },
            Self::Float { min, max } => {
                let min = if min.is_nan() {
                    f64::MIN
                } else {
                    min.clamp(f64::MIN, f64::MAX)
                };
                let max = if max.is_nan() {
                    f64::MAX
                } else {
                    max.clamp(f64::MIN, f64::MAX)
                };
                Self::Float {
                    min: min.min(max),
                    max: min.max(max),
                }
            }
        }
    }

    fn zero(self) -> UiValue {
        match self {
            Self::Integer { min, max } => UiValue::I64(0.clamp(min, max)),
            Self::Float { min, max } => UiValue::F64(0.0_f64.clamp(min, max)),
        }
    }
}

impl DragNumber {
    fn semantics(&self, tree: &mut UiTree, id: NodeId) {
        let (value, min, max) = match (self.range, &self.value) {
            (NumberRange::Integer { min, max }, UiValue::I64(value)) => {
                (*value as f64, min as f64, max as f64)
            }
            (NumberRange::Float { min, max }, UiValue::F64(value)) => (*value, min, max),
            _ => return,
        };
        let step = self.speed.abs() as f64;
        let mut node = tree.authored_semantics(id).cloned().unwrap_or_default();
        node.actions |=
            SemanticAction::SET_VALUE | SemanticAction::INCREMENT | SemanticAction::DECREMENT;
        node.numeric = Some(SemanticsNumeric {
            value,
            min,
            max,
            step,
        });
        tree.set_semantics(id, Some(node));
    }
    fn coerce(&self, value: &UiValue) -> Option<UiValue> {
        use NumberRange::{Float, Integer};
        Some(match (self.range, value) {
            (Integer { min, max }, UiValue::I64(value)) => UiValue::I64((*value).clamp(min, max)),
            (Integer { min, max }, UiValue::F64(value)) if value.is_finite() => {
                UiValue::I64((value.round() as i64).clamp(min, max))
            }
            (Float { min, max }, UiValue::I64(value)) => {
                UiValue::F64((*value as f64).clamp(min, max))
            }
            (Float { min, max }, UiValue::F64(value)) if value.is_finite() => {
                UiValue::F64((*value).clamp(min, max))
            }
            _ => return None,
        })
    }

    fn parse(&self, text: &str) -> Option<UiValue> {
        let text = text.trim();
        let value = match self.range {
            NumberRange::Integer { .. } => UiValue::I64(text.parse().ok()?),
            NumberRange::Float { .. } => UiValue::F64(text.parse().ok()?),
        };
        self.coerce(&value)
    }

    fn label(&self) -> SmolStr {
        match self.value {
            UiValue::I64(value) => format_smolstr!("{value}"),
            UiValue::F64(value) => format_smolstr!("{value}"),
            _ => SmolStr::default(),
        }
    }

    fn scrub_value(&self, base: &UiValue, delta: f64) -> UiValue {
        let increment = delta
            * f64::from(if self.speed.is_finite() {
                self.speed
            } else {
                0.0
            });
        match (self.range, base) {
            (NumberRange::Integer { min, max }, UiValue::I64(base)) => UiValue::I64(
                base.saturating_add(increment.round() as i64)
                    .clamp(min, max),
            ),
            (NumberRange::Float { min, max }, UiValue::F64(base)) => {
                UiValue::F64((base + increment).clamp(min, max))
            }
            _ => self.range.zero(),
        }
    }
}

fn start_number_typing(
    tree: &mut UiTree,
    id: NodeId,
    number: &DragNumber,
    source: ChangeSource,
) -> NumberMode {
    tree.set_text_editing(id, true);
    let units = number.label().encode_utf16().count();
    tree.set_text_selection_utf16(id, [0, units]);
    tree.set_cursor(id, CursorIcon::Text);
    let base = number.value.clone();
    emit(
        tree,
        id,
        number.path,
        base.clone(),
        EditPhase::Begin,
        source,
    );
    NumberMode::Type { base }
}

fn number_live(
    tree: &mut UiTree,
    id: NodeId,
    number: &mut DragNumber,
    value: UiValue,
    source: ChangeSource,
) {
    if number.value != value {
        number.value = value.clone();
        number.semantics(tree, id);
        let _ = tree.set_text(id, number.label());
        emit(tree, id, number.path, value, EditPhase::Live, source);
    }
}

fn finish_number(
    tree: &mut UiTree,
    id: NodeId,
    number: &mut DragNumber,
    value: Option<UiValue>,
    base: UiValue,
    source: ChangeSource,
) {
    tree.set_text_editing(id, false);
    let phase = if value.is_some() {
        EditPhase::Commit
    } else {
        EditPhase::Cancel
    };
    number.value = value.unwrap_or(base);
    number.semantics(tree, id);
    let _ = tree.set_text(id, number.label());
    tree.set_cursor(id, CursorIcon::Grab);
    emit(tree, id, number.path, number.value.clone(), phase, source);
}

fn event_source(tree: &UiTree, event: &InputEvent) -> ChangeSource {
    match event {
        InputEvent::PointerDown { id, .. }
        | InputEvent::PointerUp { id, .. }
        | InputEvent::PointerMove { id, .. }
        | InputEvent::PointerCancel { id }
        | InputEvent::Wheel { id, .. } => id.source(),
        _ => tree.active_input_device().source(),
    }
}

fn is_cancel(event: &InputEvent) -> bool {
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

fn visible_rows(tree: &UiTree, root: NodeId) -> Vec<RowKey> {
    let mut keys = Vec::new();
    let mut groups: Vec<_> = tree.children(root).iter().rev().copied().collect();
    while let Some(group) = groups.pop() {
        if let [row, children] = tree.children(group) {
            if let Some(key) = tree.key(*row) {
                keys.push(key.into());
            }
            if tree
                .style(*children)
                .is_some_and(|style| style.display != Display::None)
            {
                groups.extend(tree.children(*children).iter().rev().copied());
            }
        }
    }
    keys
}

fn roving(tree: &mut UiTree, root: NodeId, order: &[NodeId], vertical: bool) {
    tree.set_focus_scope(
        root,
        FocusScope {
            tab_order: order.to_vec(),
            remember_last: true,
            ..Default::default()
        },
    );
    for (index, &id) in order.iter().enumerate() {
        let target = |backwards| {
            RovingFocus::step_index(order.len(), Some(index), backwards, true)
                .filter(|&neighbor| neighbor != index)
                .map_or(NavTarget::Block, |neighbor| {
                    NavTarget::Node(order[neighbor])
                })
        };
        let (before, after) = (target(true), target(false));
        let links = if vertical {
            NavNeighbors {
                up: before,
                down: after,
                ..Default::default()
            }
        } else {
            NavNeighbors {
                left: before,
                right: after,
                ..Default::default()
            }
        };
        tree.set_nav_neighbors(id, links);
    }
}

fn emit(
    tree: &mut UiTree,
    source: NodeId,
    path: Option<PathId>,
    value: UiValue,
    phase: EditPhase,
    source_kind: ChangeSource,
) {
    if let Some(path) = path {
        tree.emit_action(UiAction::SetPath {
            source,
            path,
            value,
            phase,
            source_kind,
        });
    }
}

fn spawn(
    tree: &mut UiTree,
    parent: Option<NodeId>,
    kind: NodeKind,
    style: NodeStyle,
) -> Result<NodeId, TreeError> {
    if parent.is_some_and(|id| tree.kind(id).is_none()) {
        return Err(TreeError::MissingNode);
    }
    let id = tree.spawn(kind, style);
    if let Some(parent) = parent {
        tree.append_child(parent, id)?;
    }
    Ok(id)
}

fn text_child(tree: &mut UiTree, parent: NodeId, label: SmolStr) -> Result<NodeId, TreeError> {
    spawn(
        tree,
        Some(parent),
        NodeKind::Text(label),
        NodeStyle {
            pointer_events: PointerEvents::None,
            ..Default::default()
        },
    )
}

fn focus_label(tree: &mut UiTree, parent: NodeId, label: SmolStr) -> Result<NodeId, TreeError> {
    let node = spawn(
        tree,
        Some(parent),
        NodeKind::Text(label),
        NodeStyle {
            focusable: true,
            ..Default::default()
        },
    )?;
    tree.set_control_activation(node, true);
    tree.set_cursor(node, CursorIcon::Pointer);
    Ok(node)
}

fn column() -> NodeStyle {
    NodeStyle {
        flex_direction: FlexDirection::Column,
        ..Default::default()
    }
}

fn set_display(tree: &mut UiTree, id: NodeId, display: Display) {
    if let Some(mut style) = tree.style(id).cloned() {
        style.display = display;
        let _ = tree.set_style(id, style);
    }
}

fn set_semantics(tree: &mut UiTree, id: NodeId, role: SemanticsRole, label: Option<SmolStr>) {
    let actions = match role {
        SemanticsRole::Button
        | SemanticsRole::CheckBox
        | SemanticsRole::TreeItem
        | SemanticsRole::Tab
        | SemanticsRole::Option => SemanticAction::ACTIVATE,
        _ => SemanticAction::empty(),
    };
    tree.set_semantics(
        id,
        Some(SemanticsNode {
            role,
            label,
            actions,
            ..Default::default()
        }),
    );
}

fn set_expanded(tree: &mut UiTree, id: NodeId, expanded: bool) {
    if let Some(mut node) = tree.authored_semantics(id).cloned() {
        node.flags.set(SemanticsFlags::EXPANDED, expanded);
        node.actions.set(SemanticAction::EXPAND, !expanded);
        node.actions.set(SemanticAction::COLLAPSE, expanded);
        tree.set_semantics(id, Some(node));
    }
}

fn show_toggle(tree: &mut UiTree, id: NodeId, checked: bool) {
    tree.set_pseudo_state(id, PseudoState::CHECKED, checked);
    let _ = tree.set_text(id, if checked { "✓" } else { "□" });
}

fn fold_label(open: bool, expandable: bool) -> SmolStr {
    if !expandable {
        SmolStr::default()
    } else {
        if open { "▾" } else { "▸" }.into()
    }
}
