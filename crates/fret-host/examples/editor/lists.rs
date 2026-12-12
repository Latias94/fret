use std::{
    collections::{HashMap, HashSet},
    iter::successors,
    sync::Arc,
    time::Duration,
};

use fret_base::{
    BaseRuntime, ControlEvent, ControlId, ControlInput, ControlInputSnapshot, RowKey, TreeRow,
    TreeView,
};
use fret_core::{
    ChangeSource, InputEvent, InputResponse, KeyCode, NavDirection, NodeId, NodeKind, PseudoState,
    SeatId, UiAction, UiTree,
    input::DropZone,
    layout::{LayoutDirection, Length},
    paint::{PaintOverlay, PaintOverlayContext},
    semantics::SemanticActionRequest,
    text::{FontWeight, RichText, TextSpan},
};
use fret_data::{
    DataStore, PathId, UiValue,
    patch::{CompiledModule, EnvironmentScope, MountOptions, MountedBlueprint},
};
use fret_host::session::HostedSurface;
use fret_render::{Color, DrawList, Rect};

use super::model::{GROUP_SIZE, SceneObject};
use super::{Result, output_color};

const INDENT: f32 = 12.0;
const DROP_ACTION: &str = "editor.outliner_drop";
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
    selection_path: PathId,
    control: ControlId,
    base: BaseRuntime,
    model: TreeModel,
    layers: HashMap<RowKey, u8>,
    locks: HashSet<RowKey>,
    input: Option<ControlInputSnapshot>,
    pending_keyboard_follow: Option<(Option<RowKey>, SeatId)>,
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
        let selection_path = ui.store.path("editor.outliner_selection");
        let _ = ui
            .store
            .set(selection_path, UiValue::List(Default::default()));
        let mount = module.mount(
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
        base.attach(&mut ui.tree, &mut ui.store, &mount)?;
        let control = base.control(outline).ok_or("Outliner controller missing")?;
        let model = TreeModel::new(objects.iter().map(|object| {
            let slot = object.id % GROUP_SIZE;
            let mut row = TreeRow::new_typed(RowKey::Uint(object.id as u64), object.name.as_str());
            row.parent =
                PARENTS[slot].map(|parent| RowKey::Uint((object.id - slot + parent) as u64));
            row.expanded = PARENTS.contains(&Some(slot));
            row
        }));
        let mut hierarchy = Self {
            mount,
            outline,
            panel,
            sticky,
            query,
            selection_path,
            control,
            base,
            model,
            layers: HashMap::new(),
            locks: Default::default(),
            input: None,
            pending_keyboard_follow: None,
            tick: 0,
            view_geometry: None,
            paint: GuidePaint::default(),
        };
        ui.tree.set_control_hidden(sticky, true);
        hierarchy.replace_rows(&mut ui.tree, &mut ui.store)?;
        let selection = hierarchy.model.row(&RowKey::Uint(0)).map(|_| 0u64.into());
        let _ = ui.store.set(
            selection_path,
            UiValue::List(selection.into_iter().collect()),
        );
        hierarchy.flush(&mut ui.tree, &mut ui.store)?;
        Ok(hierarchy)
    }

    pub fn view(&self) -> &TreeView {
        self.base.tree_view(self.control).expect("mounted Outliner")
    }

    #[cfg(test)]
    pub fn row(&self, key: usize) -> Option<NodeId> {
        self.view().row_node_by_key(&RowKey::Uint(key as u64))
    }

    pub fn row_part(&self, key: &RowKey, name: &str) -> Option<NodeId> {
        let mount = self.view().row_mount(&key.focus_key())?;
        mount
            .live_nodes()
            .find(|&node| mount.part(node) == Some(name))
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
            let mut row = row.clone();
            if let Some(previous) = self.view().row(&key.focus_key()) {
                row.expanded = previous.expanded;
            }
            rows.push(row);
            pending.extend(
                self.model
                    .children(Some(key))
                    .unwrap_or_default()
                    .iter()
                    .rev(),
            );
        }
        self.base
            .set_tree_view_rows_by_key(tree, store, self.control, rows)?;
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

    pub fn controller_mount(&mut self) -> (&mut MountedBlueprint, &mut BaseRuntime) {
        (&mut self.mount, &mut self.base)
    }

    pub fn controls(&mut self) -> &mut BaseRuntime {
        &mut self.base
    }

    pub fn prepare(&mut self, ui: &mut HostedSurface, elapsed: Duration) -> Result<()> {
        self.tick += 1;
        self.base
            .advance(&mut ui.tree, &mut ui.store, self.tick, elapsed);
        self.sync(ui)
    }

    fn sync(&mut self, ui: &mut HostedSurface) -> Result<()> {
        let geometry = (
            ui.tree.scroll_viewport_rect(self.panel),
            ui.tree.scroll_offset(self.panel),
        );
        let revealing = ui.tree.focused_seats().any(|(seat, node)| {
            node == self.outline && self.view().pending_focus_row_key(seat).is_some()
        });
        if self.view_geometry != Some(geometry) || revealing {
            self.base
                .refresh_tree_view(&mut ui.tree, &mut ui.store, self.control)?;
            self.view_geometry = Some(geometry);
        }
        Ok(())
    }

    pub fn before_input(&mut self, ui: &mut HostedSurface, event: &InputEvent) {
        self.input = Some(self.base.capture_input(&ui.tree, event));
    }

    /// Lets base controls see the native dispatch result, including focus and IME changes.
    pub fn input(
        &mut self,
        ui: &mut HostedSurface,
        event: &InputEvent,
        response: &mut InputResponse,
    ) {
        let Some(state) = self.input.take() else {
            return;
        };
        let previous = self.active_key(&ui.tree).cloned();
        let accessory_click = matches!((event, response.target),
            (InputEvent::PointerDown { .. } | InputEvent::PointerUp { .. }, Some(target))
                if accessory(&ui.tree, target));
        let drop_release = matches!(event, InputEvent::PointerUp { .. })
            && ui.tree.pending_actions().iter().any(|action| {
                matches!(action, UiAction::DragDrop { target, .. } if self.view().row_typed_key(*target).is_some())
            });
        if !accessory_click || drop_release {
            self.base
                .route_input(&mut ui.tree, &mut ui.store, ui.root, event, state, response);
        }
        let InputEvent::KeyDown { stroke, .. } = event else {
            return;
        };
        // TreeView submits range selection when its focus request resolves.
        let extends_range = stroke.modifiers.shift
            && matches!(
                stroke.key,
                KeyCode::Arrow(NavDirection::Up | NavDirection::Down)
                    | KeyCode::Home
                    | KeyCode::End
                    | KeyCode::PageUp
                    | KeyCode::PageDown
            );
        if !stroke.modifiers.alt
            && !stroke.modifiers.shortcut()
            && !extends_range
            && matches!(
                stroke.key,
                KeyCode::Home
                    | KeyCode::End
                    | KeyCode::PageUp
                    | KeyCode::PageDown
                    | KeyCode::Arrow(_)
            )
            && ui
                .tree
                .focused_for_seat(event.explicit_seat().unwrap_or(fret_core::SeatId::PRIMARY))
                == Some(self.outline)
            && self
                .base
                .state(self.control)
                .is_some_and(|state| state.edit_key().is_none())
        {
            let seat = event.explicit_seat().unwrap_or(fret_core::SeatId::PRIMARY);
            if let Some(current) = self.active_key(&ui.tree)
                && Some(current) != previous.as_ref()
                && let Some(target) = self.view().row_node_by_key(current)
            {
                self.pending_keyboard_follow = None;
                self.base.handle(
                    &mut ui.tree,
                    &mut ui.store,
                    ui.root,
                    ControlInput {
                        target,
                        source: ChangeSource::Keyboard,
                        seat,
                        event: ControlEvent::Activate,
                    },
                );
            } else {
                // Async offscreen reveals (such as Left jumping to a scrolled-out parent)
                // settle after layout/scroll; commit selection once the target row mounts.
                self.pending_keyboard_follow = Some((previous, seat));
            }
        } else {
            self.pending_keyboard_follow = None;
        }
    }

    pub fn sync_settled_navigation(&mut self, ui: &mut HostedSurface) {
        let Some((previous, seat)) = self.pending_keyboard_follow.clone() else {
            return;
        };
        if ui.tree.focused_for_seat(seat) != Some(self.outline)
            || !self
                .base
                .state(self.control)
                .is_some_and(|state| state.edit_key().is_none())
        {
            self.pending_keyboard_follow = None;
            return;
        }
        if let Some(current) = self.active_key(&ui.tree)
            && Some(current) != previous.as_ref()
            && let Some(target) = self.view().row_node_by_key(current)
        {
            self.pending_keyboard_follow = None;
            self.base.handle(
                &mut ui.tree,
                &mut ui.store,
                ui.root,
                ControlInput {
                    target,
                    source: ChangeSource::Keyboard,
                    seat,
                    event: ControlEvent::Activate,
                },
            );
        }
    }

    pub fn selection_since(&self, previous: Option<&UiValue>) -> Option<(UiValue, Vec<usize>)> {
        let accepted = self.base.state(self.control)?.accepted_value();
        (Some(accepted) != previous).then(|| (accepted.clone(), Self::selection_ids(accepted)))
    }

    fn selection_ids(selection: &UiValue) -> Vec<usize> {
        let mut ids: Vec<_> = selection
            .as_list()
            .unwrap_or_default()
            .iter()
            .filter_map(UiValue::as_u64)
            .filter_map(|key| usize::try_from(key).ok())
            .collect();
        ids.sort_unstable();
        ids
    }

    pub fn semantic(
        &mut self,
        ui: &mut HostedSurface,
        request: SemanticActionRequest,
    ) -> Option<Vec<usize>> {
        self.base.dispatch_semantic(
            &mut ui.tree,
            &mut ui.store,
            ui.root,
            SeatId::PRIMARY,
            request,
        )?;
        Some(Self::selection_ids(
            self.base.state(self.control)?.accepted_value(),
        ))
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
            .row_typed_key(tree.semantic_node(self.outline)?.active_descendant?)
    }

    pub fn active_id(&self, tree: &UiTree) -> Option<usize> {
        object_index(self.active_key(tree)?)
    }

    pub fn start_rename(&mut self, ui: &mut HostedSurface, key: &RowKey) {
        self.base.rename_tree_row_by_key(
            &mut ui.tree,
            &mut ui.store,
            ui.root,
            self.control,
            key,
            SeatId::PRIMARY,
        );
    }

    pub fn rename(&mut self, ui: &mut HostedSurface, key: &RowKey, label: &str) -> Result<bool> {
        let changed = !label.is_empty() && self.model.set_label(key, label);
        if changed {
            self.replace_rows(&mut ui.tree, &mut ui.store)?;
        }
        Ok(changed)
    }

    pub fn delete(&mut self, ui: &mut HostedSurface, keys: &[UiValue]) -> Result<Vec<RowKey>> {
        let removed = self
            .model
            .remove_many(keys.iter().filter_map(RowKey::from_value));
        self.replace_rows(&mut ui.tree, &mut ui.store)?;
        let _ = ui
            .store
            .set(self.selection_path, UiValue::List(Default::default()));
        self.flush(&mut ui.tree, &mut ui.store)?;
        Ok(removed)
    }

    pub fn drop(
        &mut self,
        ui: &mut HostedSurface,
        action: &UiAction,
    ) -> Result<Option<TreeReparent>> {
        let UiAction::Trigger {
            source,
            action,
            payload: Some(payload),
            surface,
            ..
        } = action
        else {
            return Ok(None);
        };
        if *source != self.outline
            || *surface != ui.surface_origin()
            || ui.store.action_interner().resolve(*action) != Some(DROP_ACTION)
        {
            return Ok(None);
        }
        let Some(payload) = payload.as_object() else {
            return Ok(None);
        };
        let (Some(sources), Some(target), Some(zone)) = (
            payload.get("sources").and_then(UiValue::as_list),
            payload.get("target").and_then(RowKey::from_value),
            payload.get("zone").and_then(UiValue::as_str),
        ) else {
            return Ok(None);
        };
        let zone = match zone {
            "before" => DropZone::Before,
            "after" => DropZone::After,
            "inside" => DropZone::Inside,
            _ => return Ok(None),
        };
        let Some(sources) = sources
            .iter()
            .map(RowKey::from_value)
            .collect::<Option<Vec<_>>>()
        else {
            return Ok(None);
        };
        let Some(edit) = self
            .model
            .plan_reparent(&sources, &target, zone, &self.locks)
        else {
            return Ok(None);
        };
        self.replay(ui, &edit, true)?;
        Ok(Some(edit))
    }

    pub fn replay(
        &mut self,
        ui: &mut HostedSurface,
        edit: &TreeReparent,
        redo: bool,
    ) -> Result<()> {
        self.model.replay(edit, redo)?;
        if let Err(error) = self.replace_rows(&mut ui.tree, &mut ui.store) {
            self.model.replay(edit, !redo)?;
            return Err(error);
        }
        Ok(())
    }

    pub fn toggle_lock(&mut self, key: &RowKey) {
        if !self.locks.remove(key) {
            self.locks.insert(key.clone());
        }
    }

    pub fn next_layer(&mut self, key: RowKey) -> u8 {
        let layer = self.layers.entry(key).or_default();
        *layer = (*layer + 1) % 4;
        *layer + 1
    }

    pub fn project(&mut self, tree: &mut UiTree, objects: &[SceneObject]) -> Result<()> {
        let ink = output_color(&self.mount, "match_color")?;
        self.paint.color = output_color(&self.mount, "guide_color")?;
        self.paint.rtl = tree
            .style(self.outline)
            .is_some_and(|style| style.direction == LayoutDirection::Rtl);
        self.paint.rows.clear();
        let _ = self
            .base
            .set_tree_view_locked_rows(tree, self.control, self.locks.iter().cloned());
        let view = self.base.tree_view(self.control).expect("mounted Outliner");
        for (address, item) in view.mounted_rows() {
            let Some(key) = view.row_typed_key(item) else {
                continue;
            };
            let Some(info) = view.row_info_by_key(key) else {
                continue;
            };
            if info.depth > 0
                && let Some(slot) = tree.find_by_key(item, "indent-guides")
                && let Some(guides) = view.indent_guides(address)
            {
                self.paint.rows.insert(slot, (info.depth, guides));
            }
            let Some(object) = object_index(key).and_then(|id| objects.get(id)) else {
                continue;
            };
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
            if let Some(node) = self.row_part(key, "label") {
                let editing = tree.state_attr(item, "data-editing") == Some("true");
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
                }
            }
        }
        if let Some(sticky) = view.sticky_parent() {
            tree.node_mut(self.sticky)?
                .set_text(sticky.label.as_str())?;
            let top = Length::Px(sticky.offset as f32);
            let start = Length::Px(6.0 + INDENT * sticky.depth as f32);
            if tree.style(self.sticky).is_some_and(|style| {
                style.inset.top != top || style.padding.start != start || style.opacity != 1.0
            }) {
                tree.node_mut(self.sticky)?.edit_style(|style| {
                    style.inset.top = top;
                    style.padding.start = start;
                    style.opacity = 1.0;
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

#[derive(Default)]
pub(super) struct GuidePaint {
    rows: HashMap<NodeId, (usize, fret_base::IndentGuides)>,
    color: Color,
    rtl: bool,
}

impl PaintOverlay for GuidePaint {
    fn bounds(&self, node: NodeId, bounds: Rect) -> Option<Rect> {
        (bounds.width >= 1.0 && self.rows.contains_key(&node)).then_some(bounds)
    }

    fn paint(&mut self, _tree: &UiTree, context: PaintOverlayContext, out: &mut DrawList) {
        let (depth, guides) = &self.rows[&context.node];
        let bounds = context.bounds;
        let step = bounds.width / *depth as f32;
        for guide in &guides.spans {
            let from_start = (step * (guide.depth as f32 + 0.5)).clamp(0.0, bounds.width - 1.0);
            let x = if self.rtl {
                bounds.x + bounds.width - from_start - 1.0
            } else {
                bounds.x + from_start
            };
            out.push_quad(
                Rect::new(
                    x,
                    bounds.y + bounds.height * guide.span.start,
                    1.0,
                    bounds.height * (guide.span.end - guide.span.start),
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
struct RowMove {
    key: RowKey,
    from: Placement,
    to: Placement,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct TreeReparent {
    moves: Vec<RowMove>,
}

struct TreeModel {
    rows: HashMap<RowKey, TreeRow<RowKey>>,
    children: HashMap<Option<RowKey>, Vec<RowKey>>,
}

impl TreeModel {
    fn new(rows: impl IntoIterator<Item = TreeRow<RowKey>>) -> Self {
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

    fn row(&self, key: &RowKey) -> Option<&TreeRow<RowKey>> {
        self.rows.get(key)
    }

    fn children(&self, parent: Option<&RowKey>) -> Option<&[RowKey]> {
        self.children.get(&parent.cloned()).map(Vec::as_slice)
    }

    fn set_label(&mut self, key: &RowKey, label: &str) -> bool {
        let Some(row) = self.rows.get_mut(key) else {
            return false;
        };
        if row.label == label {
            return false;
        }
        row.label = label.into();
        true
    }

    fn remove_many(&mut self, keys: impl IntoIterator<Item = RowKey>) -> Vec<RowKey> {
        let mut removed = Vec::new();
        for key in keys {
            let Some(row) = self.rows.get(&key) else {
                continue;
            };
            self.children
                .get_mut(&row.parent)
                .unwrap()
                .retain(|child| child != &key);
            let mut pending = vec![key];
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

    fn placement(&self, key: &RowKey) -> Option<Placement> {
        let parent = self.rows.get(key)?.parent.clone();
        let index = self
            .children
            .get(&parent)?
            .iter()
            .position(|sibling| sibling == key)?;
        Some(Placement { parent, index })
    }

    fn ancestors<'a>(&'a self, key: &RowKey) -> impl Iterator<Item = &'a RowKey> {
        successors(
            self.row(key).and_then(|row| row.parent.as_ref()),
            |&parent| self.row(parent).and_then(|row| row.parent.as_ref()),
        )
    }

    fn plan_reparent(
        &self,
        sources: &[RowKey],
        target: &RowKey,
        zone: DropZone,
        locks: &HashSet<RowKey>,
    ) -> Option<TreeReparent> {
        let sources: HashSet<_> = sources.iter().collect();
        if sources.contains(target)
            || locks.contains(target)
            || self.row(target)?.disabled
            || self
                .ancestors(target)
                .any(|parent| sources.contains(parent))
        {
            return None;
        }
        let mut to = match zone {
            DropZone::Inside => Placement {
                parent: Some(target.clone()),
                index: self.children(Some(target)).map_or(0, <[RowKey]>::len),
            },
            DropZone::Before | DropZone::After => self.placement(target)?,
        };
        to.index += usize::from(zone == DropZone::After);
        if to.parent.as_ref().is_some_and(|key| locks.contains(key)) {
            return None;
        }
        let mut roots = Vec::new();
        for &key in &sources {
            if self.row(key)?.disabled || locks.contains(key) {
                return None;
            }
            if !self.ancestors(key).any(|parent| sources.contains(parent)) {
                let from = self.placement(key)?;
                let mut order = vec![from.index];
                for parent in self.ancestors(key) {
                    order.push(self.placement(parent)?.index);
                }
                order.reverse();
                roots.push((order, key.clone(), from));
            }
        }
        roots.sort_unstable_by(|left, right| left.0.cmp(&right.0));
        to.index -= roots
            .iter()
            .filter(|(_, _, from)| from.parent == to.parent && from.index < to.index)
            .count();
        let moves: Vec<_> = roots
            .into_iter()
            .enumerate()
            .map(|(offset, (_, key, from))| RowMove {
                key,
                from,
                to: Placement {
                    parent: to.parent.clone(),
                    index: to.index + offset,
                },
            })
            .collect();
        moves
            .iter()
            .any(|entry| entry.from != entry.to)
            .then_some(TreeReparent { moves })
    }

    fn replay(&mut self, edit: &TreeReparent, redo: bool) -> Result<()> {
        const CHANGED: &str = "Scene hierarchy changed since the move";
        let keys: HashSet<_> = edit.moves.iter().map(|entry| &entry.key).collect();
        let mut children = HashMap::new();
        let mut placements = Vec::with_capacity(edit.moves.len());
        for entry in &edit.moves {
            let (from, to) = if redo {
                (&entry.from, &entry.to)
            } else {
                (&entry.to, &entry.from)
            };
            if self.placement(&entry.key).as_ref() != Some(from)
                || to.parent.as_ref().is_some_and(|parent| {
                    self.row(parent).is_none()
                        || keys.contains(parent)
                        || self
                            .ancestors(parent)
                            .any(|ancestor| keys.contains(ancestor))
                })
            {
                return Err(CHANGED.into());
            }
            for parent in [&from.parent, &to.parent] {
                children
                    .entry(parent.clone())
                    .or_insert_with(|| self.children.get(parent).cloned().unwrap_or_default());
            }
            placements.push((&entry.key, to));
        }
        for siblings in children.values_mut() {
            siblings.retain(|key| !keys.contains(key));
        }
        placements.sort_unstable_by_key(|(_, to)| to.index);
        for (key, to) in &placements {
            let siblings = children.get_mut(&to.parent).expect("staged siblings");
            if to.index > siblings.len() {
                return Err(CHANGED.into());
            }
            siblings.insert(to.index, (*key).clone());
        }
        self.children.extend(children);
        for (key, to) in placements {
            self.rows
                .get_mut(key)
                .expect("validated row")
                .parent
                .clone_from(&to.parent);
        }
        Ok(())
    }
}

pub(super) fn object_index(key: &RowKey) -> Option<usize> {
    match key {
        RowKey::Uint(id) => usize::try_from(*id).ok(),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outliner_reparents_top_level_sources_in_tree_order_and_replays_as_one_edit() -> Result<()> {
        let mut model = TreeModel::new(
            [
                ("root", None),
                ("a", Some("root")),
                ("a-child", Some("a")),
                ("b", Some("root")),
                ("destination", None),
                ("existing", Some("destination")),
            ]
            .map(|(key, parent)| {
                let mut row = TreeRow::new_typed(key, key);
                row.parent = parent.map(RowKey::from);
                row
            }),
        );
        let sources = ["b", "a-child", "a"].map(RowKey::from);
        let locks = HashSet::new();
        for zone in [DropZone::Before, DropZone::Inside, DropZone::After] {
            assert!(
                model
                    .plan_reparent(&["a".into(), "b".into()], &"a-child".into(), zone, &locks)
                    .is_none()
            );
        }
        assert!(
            model
                .plan_reparent(
                    &sources,
                    &"destination".into(),
                    DropZone::Inside,
                    &HashSet::from(["b".into()])
                )
                .is_none()
        );
        let edit = model
            .plan_reparent(&sources, &"destination".into(), DropZone::Inside, &locks)
            .ok_or("Batch move rejected")?;
        model.replay(&edit, true)?;
        assert_eq!(
            model.children(Some(&"destination".into())),
            Some(["existing".into(), "a".into(), "b".into()].as_slice())
        );
        assert_eq!(
            model.row(&"a-child".into()).unwrap().parent,
            Some("a".into())
        );
        assert!(
            model
                .plan_reparent(&sources, &"existing".into(), DropZone::After, &locks)
                .is_none()
        );
        model.replay(&edit, false)?;
        assert_eq!(
            model.children(Some(&"root".into())),
            Some(["a".into(), "b".into()].as_slice())
        );

        model.remove_many(["b".into()]);
        assert!(model.replay(&edit, true).is_err());
        assert_eq!(model.row(&"a".into()).unwrap().parent, Some("root".into()));
        Ok(())
    }
}
