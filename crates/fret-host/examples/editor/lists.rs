use std::{collections::HashMap, iter::successors, sync::Arc, time::Duration};

use fret_base::{BaseRuntime, ControlId, ControlInputSnapshot, TreeRow, TreeView, TreeViewSkin};
use fret_core::{
    InputEvent, InputResponse, KeyCode, Modifiers, NodeId, NodeKind, PointerButton, PseudoState,
    SeatId, UiAction, UiTree,
    behaviors::{RowKey, SelectionMode, SelectionModel, SelectionOp},
    input::{DragKindId, DropZone},
    layout::{LayoutDirection, Length},
    paint::{PaintOverlay, PaintOverlayContext},
    semantics::{ControlSemantics, SemanticActionRequest, SemanticsActions, SemanticsRole},
    text::{FontWeight, RichText, TextSpan},
};
use fret_data::{
    DataStore, PathId, UiValue,
    patch::{CompiledModule, EnvironmentScope, MountOptions, MountedBlueprint},
};
use fret_host::session::HostedSurface;
use fret_render::{Color, DrawList, Rect};

use super::model::{GROUP_SIZE, SceneObject};
use super::{Result, token_color};

const ROW_CAPACITY: usize = 160;
const INDENT: f32 = 12.0;
const TREE_DRAG: DragKindId = DragKindId(1_179_796_820);
const PARENTS: [Option<usize>; GROUP_SIZE] = [
    None,
    Some(0),
    Some(1),
    Some(2),
    Some(2),
    Some(1),
    Some(5),
    Some(5),
    Some(0),
    Some(8),
];

pub(super) struct Hierarchy {
    pub mount: MountedBlueprint,
    pub outline: NodeId,
    pub panel: NodeId,
    sticky: NodeId,
    query: PathId,
    control: ControlId,
    base: BaseRuntime,
    model: TreeModel,
    selection: SelectionModel<RowKey>,
    layers: HashMap<RowKey, u8>,
    locks: std::collections::HashSet<RowKey>,
    input: Option<ControlInputSnapshot>,
    pending_selection: Option<(RowKey, SelectionOp)>,
    tick: u64,
    view_geometry: Option<(Option<Rect>, [f32; 2])>,
    pub paint: GuidePaint,
}

impl Hierarchy {
    pub fn mount(
        ui: &mut HostedSurface,
        parent: NodeId,
        module: Arc<CompiledModule>,
        objects: &[SceneObject],
    ) -> Result<Self> {
        let query = ui.store.path("editor.outliner_query");
        let _ = ui.store.set(query, "".into());
        let mut mount = module.mount(
            &mut ui.tree,
            &mut ui.store,
            "EditorOutliner",
            MountOptions {
                environment: EnvironmentScope::Shared(ui.root),
                track_changes: true,
                ..MountOptions::default()
            },
        )?;
        ui.tree.node_mut(mount.root())?.edit_style(|style| {
            style.width = Length::Percent(100.0);
            style.height = Length::Percent(100.0);
            style.min_width = Length::Px(0.0);
            style.min_height = Length::Px(0.0);
        })?;
        let find = |key| {
            ui.tree
                .find_by_key(mount.root(), key)
                .ok_or("Outliner skin part missing")
        };
        let (outline, panel, sticky) = (find("outline")?, find("rows")?, find("outline-sticky")?);
        ui.tree.append_child(parent, mount.root())?;
        let mut base = BaseRuntime::default();
        base.attach(&mut ui.tree, &mut ui.store, &mut mount)?;
        let control = base.control(outline).ok_or("Outliner controller missing")?;
        base.set_tree_view_skin(
            &mut ui.tree,
            &mut ui.store,
            &mount,
            control,
            TreeViewSkin::new(module, "studio::WorkbenchOutlinerRow", ROW_CAPACITY)
                .with_overscan(2)
                .with_drag_kind(TREE_DRAG),
        )?;
        let model = TreeModel::new(objects.iter().map(|object| {
            let slot = object.id % GROUP_SIZE;
            let mut row = TreeRow::new(object.id.to_string(), object.name.as_str());
            row.parent = PARENTS[slot].map(|parent| (object.id - slot + parent).to_string().into());
            row.expanded = PARENTS.contains(&Some(slot));
            row
        }));
        let mut selection = SelectionModel::new(SelectionMode::Multiple);
        selection.select("0".into(), &[], SelectionOp::Replace);
        let mut hierarchy = Self {
            mount,
            outline,
            panel,
            sticky,
            query,
            control,
            base,
            model,
            selection,
            layers: HashMap::new(),
            locks: Default::default(),
            input: None,
            pending_selection: None,
            tick: 0,
            view_geometry: None,
            paint: GuidePaint::default(),
        };
        ui.tree.set_control_hidden(sticky, true);
        hierarchy.replace_rows(&mut ui.tree, &mut ui.store)?;
        Ok(hierarchy)
    }

    pub fn view(&self) -> &TreeView {
        self.base.tree_view(self.control).expect("mounted Outliner")
    }

    #[cfg(test)]
    pub fn row(&self, key: usize) -> Option<NodeId> {
        self.view().row_node(&key.to_string())
    }

    fn replace_rows(&mut self, tree: &mut UiTree, store: &mut DataStore) -> Result<()> {
        let mut rows = Vec::new();
        let mut pending: Vec<_> = self
            .model
            .children(None)
            .unwrap_or_default()
            .iter()
            .rev()
            .collect();
        while let Some(key) = pending.pop() {
            let row = self.model.row(key).expect("linked scene row");
            rows.push(TreeRow {
                key: key.clone(),
                label: row.label.clone(),
                parent: row.parent.clone(),
                expanded: self
                    .view()
                    .row(key)
                    .map_or(row.expanded, |previous| previous.expanded),
                disabled: false,
            });
            pending.extend(
                self.model
                    .children(Some(key))
                    .unwrap_or_default()
                    .iter()
                    .rev(),
            );
        }
        self.base
            .set_tree_view_rows(tree, store, self.control, rows)?;
        self.view_geometry = None;
        Ok(())
    }

    pub fn flush(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
    ) -> std::result::Result<(), fret_data::BlueprintError> {
        self.base.flush(tree, store, &mut self.mount)
    }

    pub fn prepare(
        &mut self,
        ui: &mut HostedSurface,
        objects: &[SceneObject],
        elapsed: Duration,
    ) -> Result<()> {
        self.tick += 1;
        self.base
            .advance(&mut ui.tree, &mut ui.store, self.tick, elapsed);
        self.sync(ui, objects)
    }

    pub fn sync(&mut self, ui: &mut HostedSurface, objects: &[SceneObject]) -> Result<()> {
        let geometry = (
            ui.tree.scroll_viewport_rect(self.panel),
            ui.tree.scroll_offset(self.panel),
        );
        if self.view_geometry != Some(geometry) {
            self.base
                .refresh_tree_view(&mut ui.tree, &mut ui.store, self.control)?;
            self.view_geometry = Some(geometry);
        }
        self.project(&mut ui.tree, &ui.store, objects)
    }

    pub fn before_input(&mut self, ui: &mut HostedSurface, event: &InputEvent) {
        self.input = Some(self.base.capture_input(&ui.tree, event));
        self.pending_selection = None;
        if let InputEvent::PointerDown {
            button: PointerButton::Primary,
            point,
            ..
        } = *event
            && let Some(hit) = ui.tree.hit_test(ui.root, point)
            && let Some(key) = self.main_row_key(&ui.tree, hit).cloned()
        {
            self.pending_selection = Some((key, selection_op(ui.tree.input_modifiers())));
        }
    }

    /// Lets base controls see the native dispatch result, including focus and IME changes.
    pub fn input(
        &mut self,
        ui: &mut HostedSurface,
        event: &InputEvent,
        response: &mut InputResponse,
    ) -> Option<Vec<usize>> {
        let state = self.input.take()?;
        let previous = self.active_key(&ui.tree).cloned();
        if !matches!((event, response.target), (InputEvent::PointerDown { .. } | InputEvent::PointerUp { .. }, Some(target)) if accessory(&ui.tree, target))
        {
            self.base
                .route_input(&mut ui.tree, &mut ui.store, ui.root, event, state, response);
        }
        let modifiers = ui.tree.input_modifiers();
        let selection = match event {
            InputEvent::PointerDown { .. } => self.pending_selection.take(),
            InputEvent::KeyDown { stroke, .. } if ui.tree.focused() == Some(self.outline) => {
                let current = self.active_key(&ui.tree)?;
                match stroke.key {
                    KeyCode::Home | KeyCode::End | KeyCode::Arrow(_)
                        if Some(current) != previous.as_ref() =>
                    {
                        Some((current.clone(), selection_op(modifiers)))
                    }
                    KeyCode::Enter | KeyCode::Space
                        if ui.tree.input_activation() == Some(self.outline) =>
                    {
                        Some((current.clone(), selection_op(modifiers)))
                    }
                    KeyCode::Delete if !modifiers.shortcut() && !self.selection.is_empty() => {
                        let action = ui.store.action_interner_mut().intern("editor.delete");
                        ui.tree.emit_action(UiAction::Trigger {
                            source: self.outline,
                            action,
                            payload: Some(UiValue::List(
                                self.selection
                                    .iter()
                                    .map(|key| key.as_str().into())
                                    .collect(),
                            )),
                            source_kind: fret_core::ChangeSource::Keyboard,
                            seat: event.seat(),
                            surface: ui.surface_origin(),
                            tx: fret_core::TransactionId::allocate(),
                            point: None,
                            command_context: None,
                        });
                        response.consumed = true;
                        None
                    }
                    _ => None,
                }
            }
            _ => None,
        };
        selection.map(|(key, op)| self.select(key, op))
    }

    fn select(&mut self, key: RowKey, op: SelectionOp) -> Vec<usize> {
        let range = if op == SelectionOp::Extend {
            self.selection.anchor().and_then(|anchor| {
                let (a, b) = (
                    self.view().row_info(anchor)?.index,
                    self.view().row_info(&key)?.index,
                );
                Some(
                    self.view()
                        .visible_keys()
                        .skip(a.min(b))
                        .take(a.abs_diff(b) + 1)
                        .cloned()
                        .collect::<Vec<_>>(),
                )
            })
        } else {
            None
        };
        if let Some(range) = range {
            self.selection.extend_to(key, range);
        } else {
            self.selection.select(key, &[], op);
        }
        let mut ids: Vec<_> = self
            .selection
            .iter()
            .filter_map(|key| key.parse().ok())
            .collect();
        ids.sort_unstable();
        ids
    }

    pub fn semantic(
        &mut self,
        ui: &mut HostedSurface,
        request: SemanticActionRequest,
    ) -> Option<Vec<usize>> {
        let key = self.view().row_key(request.target).cloned();
        self.base.dispatch_semantic(
            &mut ui.tree,
            &mut ui.store,
            ui.root,
            SeatId::PRIMARY,
            request,
        )?;
        Some(
            if let Some(key) = key.filter(|_| request.action == SemanticsActions::ACTIVATE) {
                self.select(key, SelectionOp::Replace)
            } else {
                self.selection
                    .iter()
                    .filter_map(|key| key.parse().ok())
                    .collect()
            },
        )
    }

    pub fn set_query(&mut self, ui: &mut HostedSurface, path: PathId) -> Result<()> {
        if path == self.query {
            let query = ui
                .store
                .get(self.query)
                .and_then(UiValue::as_str)
                .unwrap_or_default()
                .to_owned();
            self.base
                .set_tree_view_filter(&mut ui.tree, &mut ui.store, self.control, &query)?;
        }
        Ok(())
    }

    pub fn active_key<'a>(&'a self, tree: &UiTree) -> Option<&'a RowKey> {
        self.view()
            .row_key(tree.semantic_node(self.outline)?.active_descendant?)
    }

    fn main_row_key<'a>(&'a self, tree: &UiTree, hit: NodeId) -> Option<&'a RowKey> {
        if accessory(tree, hit)
            || tree.key(hit) == Some("outline-fold")
            || tree.key(hit) == Some("outline-rename")
        {
            return None;
        }
        successors(Some(hit), |node| tree.parent(*node)).find_map(|node| self.view().row_key(node))
    }

    pub fn start_rename(&mut self, ui: &mut HostedSurface, key: &str) {
        self.base.rename_tree_row(
            &mut ui.tree,
            &mut ui.store,
            ui.root,
            self.control,
            key,
            SeatId::PRIMARY,
        );
    }

    pub fn rename(&mut self, ui: &mut HostedSurface, key: &str, label: &str) -> Result<bool> {
        let changed = !label.is_empty() && self.model.set_label(key, label);
        if changed {
            self.replace_rows(&mut ui.tree, &mut ui.store)?;
        }
        Ok(changed)
    }

    pub fn delete(&mut self, ui: &mut HostedSurface, keys: &[UiValue]) -> Result<Vec<RowKey>> {
        let removed = self
            .model
            .remove_many(keys.iter().filter_map(UiValue::as_str));
        self.selection.clear();
        self.replace_rows(&mut ui.tree, &mut ui.store)?;
        Ok(removed)
    }

    pub fn drop(
        &mut self,
        ui: &mut HostedSurface,
        action: &UiAction,
    ) -> Result<Option<TreeReparent>> {
        let UiAction::DragDrop {
            source: Some(source),
            target,
            payload,
            zone,
            ..
        } = action
        else {
            return Ok(None);
        };
        if payload.kind != TREE_DRAG
            || !self
                .base
                .tree_view_allows_drop(&ui.tree, Some(*source), *target, payload, *zone)
        {
            return Ok(None);
        }
        let view = self.base.tree_view(self.control).expect("mounted Outliner");
        let (Some(from), Some(to)) = (view.row_key(*source), view.row_key(*target)) else {
            return Ok(None);
        };
        if self.locks.contains(from) || self.locks.contains(to) {
            return Ok(None);
        }
        let Some(edit) = self.model.reparent(from, to, *zone) else {
            return Ok(None);
        };
        self.replace_rows(&mut ui.tree, &mut ui.store)?;
        Ok(Some(edit))
    }

    pub fn replay(
        &mut self,
        ui: &mut HostedSurface,
        edit: &TreeReparent,
        redo: bool,
    ) -> Result<()> {
        self.model.replay(edit, redo)?;
        self.replace_rows(&mut ui.tree, &mut ui.store)
    }

    pub fn toggle_lock(&mut self, key: &str) {
        if !self.locks.remove(key) {
            self.locks.insert(key.into());
        }
    }

    pub fn next_layer(&mut self, key: &str) -> u8 {
        let layer = self.layers.entry(key.into()).or_default();
        *layer = (*layer + 1) % 4;
        *layer + 1
    }

    fn project(
        &mut self,
        tree: &mut UiTree,
        store: &DataStore,
        objects: &[SceneObject],
    ) -> Result<()> {
        let ink = token_color(store, &self.mount, "$studio::accent.primary")?;
        let guide_ink = token_color(store, &self.mount, "$studio::border.subtle")?;
        let focus = tree.focused();
        let rtl = tree
            .style(self.outline)
            .is_some_and(|style| style.direction == LayoutDirection::Rtl);
        let mut lines = HashMap::new();
        for (key, item) in self.view().mounted_rows() {
            let Some(info) = self.view().row_info(key) else {
                continue;
            };
            let Some(object) = key.parse::<usize>().ok().and_then(|id| objects.get(id)) else {
                continue;
            };
            if let Some(glyph) = tree.find_by_key(item, "outline-disclosure-glyph") {
                let channel = tree.intern_state_attr_channel("editor.outliner");
                let expanded = tree
                    .find_by_key(item, "outline-fold")
                    .is_some_and(|fold| tree.state_attr(fold, "data-state") == Some("expanded"));
                tree.set_state_attr(glyph, channel, "data-expanded", expanded.then_some("true"));
            }
            let padding = Length::Px(4.0 + INDENT * info.depth.min(8) as f32);
            if tree
                .style(item)
                .is_some_and(|style| style.padding.start != padding)
            {
                tree.node_mut(item)?
                    .edit_style(|style| style.padding.start = padding)?;
            }
            let selected = self.selection.contains(key);
            // Keep the controller's expansion and activation semantics when projecting app selection.
            let owned = PseudoState::SELECTED | PseudoState::OPEN | PseudoState::DISABLED;
            let mut state = tree.pseudo_state(item) & owned;
            state.set(PseudoState::SELECTED, selected);
            let actions = tree
                .semantic_node(item)
                .map_or(SemanticsActions::empty(), |entry| entry.actions);
            tree.set_control_semantics(
                item,
                Some(ControlSemantics {
                    role: SemanticsRole::TreeItem,
                    owned,
                    state,
                    actions,
                    label: Some(info.row.label.clone()),
                    level: Some(info.depth),
                    size_of_set: Some(info.size_of_set),
                    position_in_set: Some(info.position_in_set),
                    ..Default::default()
                }),
            );
            let bits = [
                !object.visible,
                self.locks.contains(key),
                self.layers.contains_key(key),
            ];
            for (id, checked) in ["outline-eye", "outline-lock", "outline-layer"]
                .into_iter()
                .zip(bits)
            {
                if let Some(button) = tree.find_by_key(item, id) {
                    tree.set_pseudo_state(button, PseudoState::CHECKED, checked);
                }
            }
            if let Some(node) = tree.find_by_key(item, "outline-label") {
                let editing = tree.find_by_key(item, "outline-rename") == focus;
                tree.set_control_hidden(node, editing);
                if let Some(matched) = info.matched {
                    let rich = RichText {
                        text: info.row.label.clone(),
                        spans: matched
                            .byte_ranges
                            .iter()
                            .cloned()
                            .map(|range| TextSpan {
                                range,
                                color: Some(ink),
                                weight: Some(FontWeight::SEMI_BOLD),
                                ..Default::default()
                            })
                            .collect(),
                        inline_boxes: Vec::new(),
                    };
                    if !matches!(tree.kind(node), Some(NodeKind::RichText(old)) if **old == rich) {
                        tree.node_mut(node)?
                            .set_kind(NodeKind::RichText(Arc::new(rich)))?;
                    }
                } else if matches!(tree.kind(node), Some(NodeKind::RichText(_))) {
                    tree.node_mut(node)?.set_text(info.row.label.as_str())?;
                }
            }
            if let Some(guides) = self.view().indent_guides(key) {
                lines.insert(item, guides);
            }
        }
        self.paint = GuidePaint {
            lines,
            color: guide_ink,
            rtl,
        };
        if let Some(sticky) = self.view().sticky_parent() {
            tree.node_mut(self.sticky)?
                .set_text(sticky.label.as_str())?;
            let top = Length::Px(sticky.offset as f32);
            let start = Length::Px(6.0 + INDENT * sticky.depth.min(8) as f32);
            if tree
                .style(self.sticky)
                .is_some_and(|style| style.inset.top != top || style.padding.start != start)
            {
                tree.node_mut(self.sticky)?.edit_style(|style| {
                    style.inset.top = top;
                    style.padding.start = start;
                })?;
            }
            tree.set_control_hidden(self.sticky, false);
        } else {
            tree.set_control_hidden(self.sticky, true);
        }
        Ok(())
    }
}

fn accessory(tree: &UiTree, node: NodeId) -> bool {
    successors(Some(node), |node| tree.parent(*node))
        .take_while(|&node| tree.key(node) != Some("outline-row"))
        .any(|node| {
            matches!(
                tree.key(node),
                Some("outline-eye" | "outline-lock" | "outline-layer")
            )
        })
}

fn selection_op(modifiers: Modifiers) -> SelectionOp {
    if modifiers.shift {
        SelectionOp::Extend
    } else if modifiers.ctrl || modifiers.meta {
        SelectionOp::Toggle
    } else {
        SelectionOp::Replace
    }
}

#[derive(Default)]
pub(super) struct GuidePaint {
    lines: HashMap<NodeId, fret_base::IndentGuides>,
    color: Color,
    rtl: bool,
}

impl PaintOverlay for GuidePaint {
    fn bounds(&self, node: NodeId, bounds: Rect) -> Option<Rect> {
        self.lines
            .get(&node)
            .filter(|guides| !guides.spans.is_empty())
            .map(|_| bounds)
    }

    fn paint(&mut self, _tree: &UiTree, context: PaintOverlayContext, out: &mut DrawList) {
        for guide in &self.lines[&context.node].spans {
            let from_start = 12.0 + INDENT * guide.depth.min(7) as f32;
            let b = context.bounds;
            let x = if self.rtl {
                b.x + b.width - from_start - 1.0
            } else {
                b.x + from_start
            };
            out.push_quad(
                Rect::new(
                    x,
                    b.y + b.height * guide.span.start,
                    1.0,
                    b.height * (guide.span.end - guide.span.start),
                ),
                self.color,
                Default::default(),
                context.opacity,
                Default::default(),
            );
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Placement {
    parent: Option<RowKey>,
    index: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct TreeReparent {
    key: RowKey,
    from: Placement,
    to: Placement,
}

struct TreeModel {
    rows: HashMap<RowKey, TreeRow>,
    children: HashMap<Option<RowKey>, Vec<RowKey>>,
}

impl TreeModel {
    fn new(rows: impl IntoIterator<Item = TreeRow>) -> Self {
        let mut model = Self {
            rows: HashMap::new(),
            children: HashMap::new(),
        };
        for row in rows {
            model
                .children
                .entry(row.parent.clone())
                .or_default()
                .push(row.key.clone());
            model.rows.insert(row.key.clone(), row);
        }
        model
    }

    fn row(&self, key: &str) -> Option<&TreeRow> {
        self.rows.get(key)
    }

    fn children(&self, parent: Option<&str>) -> Option<&[RowKey]> {
        self.children
            .get(&parent.map(RowKey::from))
            .map(Vec::as_slice)
    }

    fn set_label(&mut self, key: &str, label: &str) -> bool {
        let Some(row) = self.rows.get_mut(key) else {
            return false;
        };
        if row.label == label {
            return false;
        }
        row.label = label.into();
        true
    }

    fn remove_many<'a>(&mut self, keys: impl IntoIterator<Item = &'a str>) -> Vec<RowKey> {
        let mut removed = Vec::new();
        for key in keys {
            let Some(row) = self.rows.get(key) else {
                continue;
            };
            self.children
                .get_mut(&row.parent)
                .unwrap()
                .retain(|child| child != key);
            let mut pending = vec![RowKey::from(key)];
            while let Some(key) = pending.pop() {
                self.rows.remove(&key);
                if let Some(children) = self.children.remove(&Some(key.clone())) {
                    pending.extend(children.into_iter().rev());
                }
                removed.push(key);
            }
        }
        removed
    }

    fn placement(&self, key: &str) -> Option<Placement> {
        let parent = self.rows.get(key)?.parent.clone();
        let index = self
            .children
            .get(&parent)?
            .iter()
            .position(|sibling| sibling == key)?;
        Some(Placement { parent, index })
    }

    fn reparent(&mut self, key: &RowKey, target: &RowKey, zone: DropZone) -> Option<TreeReparent> {
        if key == target {
            return None;
        }
        let from = self.placement(key)?;
        let mut to = match zone {
            DropZone::Inside => Placement {
                parent: Some(target.clone()),
                index: self.children(Some(target)).map_or(0, <[RowKey]>::len),
            },
            DropZone::Before => self.placement(target)?,
            DropZone::After => {
                let mut placement = self.placement(target)?;
                placement.index += 1;
                placement
            }
        };
        if from.parent == to.parent && from.index < to.index {
            to.index -= 1;
        }
        if from == to {
            return None;
        }
        let edit = TreeReparent {
            key: key.clone(),
            from,
            to,
        };
        self.replay(&edit, true).ok()?;
        Some(edit)
    }

    fn replay(&mut self, edit: &TreeReparent, redo: bool) -> Result<()> {
        let (from, to) = if redo {
            (&edit.from, &edit.to)
        } else {
            (&edit.to, &edit.from)
        };
        let ancestor = |key: &RowKey| self.row(key).and_then(|row| row.parent.clone());
        let len = self.children.get(&to.parent).map_or(0, Vec::len);
        if self.placement(&edit.key).as_ref() != Some(from)
            || to
                .parent
                .as_ref()
                .is_some_and(|parent| !self.rows.contains_key(parent))
            || successors(to.parent.clone(), ancestor).any(|parent| parent == edit.key)
            || to.index > len - usize::from(from.parent == to.parent)
        {
            return Err("Scene hierarchy changed since the move".into());
        }
        self.children
            .get_mut(&from.parent)
            .unwrap()
            .remove(from.index);
        self.children
            .entry(to.parent.clone())
            .or_default()
            .insert(to.index, edit.key.clone());
        self.rows
            .get_mut(&edit.key)
            .unwrap()
            .parent
            .clone_from(&to.parent);
        Ok(())
    }
}
