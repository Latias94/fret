use std::{
    collections::{HashMap, HashSet},
    iter::successors,
    ops::Range,
};

use fret_core::{
    NodeId, NodeKind, NodeStyle, PointerFilter, PseudoState, SeatId, TreeError, UiTree, UiValue,
    behaviors::{RowKey, SelectionMode, SelectionModel},
    input::{ControlKeys, CursorIcon, DragKindId, DragPayload, DragPreview, DropTarget, DropZones},
    layout::{
        AlignItems, Display, FlexDirection, JustifyContent, LayoutDirection, Length, Overflow,
        Position,
    },
    semantics::{SemanticsActions as A, SemanticsFlags as F, SemanticsNode, SemanticsRole},
    text::TextStyle,
};
use fret_render::{Icon, QuadDecoration};
use smol_str::SmolStr;

use super::{
    Branch, Control, Outline, Target, TreeModel, TreeRowParts, TreeView, Typeahead, Widgets,
    column, roving,
};
use crate::virtual_list::{
    NodePool, PoolChange, ScrollAlign, ScrollAnchor, SizeModel, VirtualAxis,
};

mod input;
use input::DragHover;

/// Uniform row geometry and overscan for a model-backed TreeView.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TreeVirtualOptions {
    pub row_height: f32,
    pub indentation: f32,
    pub overscan: usize,
    /// Optional enclosing native scroll viewport. By default the outline itself scrolls.
    pub viewport: Option<NodeId>,
}

impl Default for TreeVirtualOptions {
    fn default() -> Self {
        Self {
            row_height: 24.0,
            indentation: 16.0,
            overscan: 2,
            viewport: None,
        }
    }
}

/// Resolved styles for the resident parts of a model row.
#[derive(Debug, Clone, PartialEq)]
pub struct TreeRowStyle {
    pub row: NodeStyle,
    pub selected: Option<NodeStyle>,
    pub hovered: Option<NodeStyle>,
    pub selected_hovered: Option<NodeStyle>,
    /// Ring fields applied when the row has visible focus, including when selected.
    pub focus_ring: Option<QuadDecoration>,
    pub fold: NodeStyle,
    pub label: NodeStyle,
    pub label_text: Option<TextStyle>,
    pub glyph: NodeStyle,
    /// An optional right-pointing disclosure icon. The outline rotates it as the branch opens.
    pub chevron: Option<Icon>,
}

impl Default for TreeRowStyle {
    fn default() -> Self {
        Self {
            row: NodeStyle::default().with(|style| style.align_items = AlignItems::CENTER),
            selected: None,
            hovered: None,
            selected_hovered: None,
            focus_ring: None,
            fold: NodeStyle::default().with(|style| {
                style.width = Length::Px(18.0);
                style.height = Length::Percent(100.0);
                style.flex_shrink = 0.0;
                style.align_items = AlignItems::CENTER;
                style.justify_content = JustifyContent::CENTER;
            }),
            label: NodeStyle::default().with(|style| {
                style.width = Length::Px(0.0);
                style.flex_grow = 1.0;
            }),
            label_text: None,
            glyph: NodeStyle::default(),
            chevron: None,
        }
    }
}

impl TreeRowStyle {
    fn row(&self, state: PseudoState) -> &NodeStyle {
        let hovered = state.contains(PseudoState::HOVERED);
        if state.contains(PseudoState::SELECTED) {
            if hovered && let Some(style) = &self.selected_hovered {
                return style;
            }
            if let Some(style) = &self.selected {
                return style;
            }
        }
        if hovered {
            self.hovered.as_ref().unwrap_or(&self.row)
        } else {
            &self.row
        }
    }

    fn decoration(
        &self,
        state: PseudoState,
        base: Option<QuadDecoration>,
    ) -> Option<QuadDecoration> {
        let focused = state.contains(PseudoState::FOCUS_VISIBLE);
        if let Some(ring) = self.focus_ring.as_ref().filter(|_| focused) {
            Some(QuadDecoration {
                ring_width: ring.ring_width,
                ring_offset: ring.ring_offset,
                ring_color: ring.ring_color,
                ..base.unwrap_or_default()
            })
        } else {
            base
        }
    }
}

#[derive(Debug)]
pub(super) struct VirtualTreeConfig {
    pub(super) model: TreeModel,
    pub(super) options: TreeVirtualOptions,
    pub(super) row_style: TreeRowStyle,
}

/// A row slot belongs to a logical row, independently of its transient preorder index.
#[derive(Debug, PartialEq, Eq, Hash)]
struct RecycleKey(RowKey);

#[derive(Debug, Default)]
struct SeatState {
    active: Option<RowKey>,
    anchor: Option<RowKey>,
    typeahead: Typeahead,
}

#[derive(Debug)]
pub(super) struct VirtualTree {
    pub(super) model: TreeModel,
    content: NodeId,
    viewport: NodeId,
    options: TreeVirtualOptions,
    row_style: TreeRowStyle,
    axis: VirtualAxis,
    pool: NodePool<RecycleKey>,
    window: Range<usize>,
    pins: Vec<usize>,
    pin_candidates: Vec<usize>,
    revision: Option<u64>,
    membership_revision: Option<u64>,
    #[cfg(test)]
    key_retention_passes: usize,
    config_changed: bool,
    rtl: bool,
    authored_model: Option<UiValue>,
    activate_on_click: bool,
    seats: HashMap<SeatId, SeatState>,
    focus_ring_rows: Vec<NodeId>,
    hovered_rows: Vec<NodeId>,
    renaming: Option<RowKey>,
    pending_scroll: Option<f64>,
    handle_by_key: HashMap<RowKey, u64>,
    key_by_handle: HashMap<u64, RowKey>,
    next_handle: u64,
    drag: DragHover,
}

impl Widgets {
    pub(super) fn mount_virtual_tree(
        &mut self,
        tree: &mut UiTree,
        root: NodeId,
        config: TreeView,
        virtualized: VirtualTreeConfig,
    ) -> Result<Outline, TreeError> {
        let (viewport, axis) =
            virtualized.geometry(tree, root, virtualized.model.visible().len())?;
        if root == viewport {
            tree.node_mut(viewport)?.edit_style(|style| {
                style.overflow_y = Overflow::Scroll;
                style.clip_children = true;
                style.flex_direction = FlexDirection::Column;
            })?;
        }
        let content = tree.spawn_child(
            root,
            NodeKind::Box,
            column().with(|style| {
                style.width = Length::Percent(100.0);
                style.flex_shrink = 0.0;
                style.pointer_filter = PointerFilter::IgnoreSelf;
            }),
        )?;
        let mut outline = Outline::new(&config, false);
        outline.virtualized = Some(Box::new(VirtualTree {
            model: virtualized.model,
            content,
            viewport,
            options: virtualized.options,
            row_style: virtualized.row_style,
            axis,
            pool: NodePool::default(),
            window: 0..0,
            pins: Vec::new(),
            pin_candidates: Vec::new(),
            revision: None,
            membership_revision: None,
            #[cfg(test)]
            key_retention_passes: 0,
            config_changed: true,
            rtl: is_rtl(tree, root),
            authored_model: None,
            activate_on_click: false,
            seats: HashMap::new(),
            focus_ring_rows: Vec::new(),
            hovered_rows: Vec::new(),
            renaming: None,
            pending_scroll: None,
            handle_by_key: HashMap::new(),
            key_by_handle: HashMap::new(),
            next_handle: 0,
            drag: DragHover::default(),
        }));
        set_virtual_root(tree, root, &outline);
        outline.sync_virtual(tree, root, &mut self.targets);
        self.virtual_trees.insert(root);
        Ok(outline)
    }

    pub(in crate::primitives) fn attach_virtual_tree(
        &mut self,
        tree: &mut UiTree,
        root: NodeId,
        mut config: TreeView,
        value: UiValue,
        activate_on_click: bool,
    ) -> Result<(), TreeError> {
        if !self.owns_tree(tree) {
            return Err(TreeError::ForeignTree);
        }
        let mut virtualized = *config
            .virtualized
            .take()
            .ok_or(TreeError::InvalidChildOrder)?;
        let previous = self
            .virtual_outline(root)
            .and_then(|outline| outline.virtualized.as_ref());
        let unchanged = previous
            .and_then(|list| list.authored_model.as_ref())
            .is_some_and(|previous| match (previous, &value) {
                (UiValue::List(previous), UiValue::List(next)) => {
                    std::sync::Arc::ptr_eq(previous, next)
                }
                (UiValue::Null, UiValue::Null) => true,
                _ => false,
            });
        let count = if let Some(list) = previous.filter(|_| unchanged) {
            list.model.visible().len()
        } else {
            virtualized.model =
                TreeModel::from_value_with_state(&value, previous.map(|list| &list.model))
                    .map_err(|_| TreeError::InvalidChildOrder)?;
            virtualized.model.visible().len()
        };
        let (viewport, axis) = virtualized.geometry(tree, root, count)?;
        let mut outline = if let Some(Control::Outline(mut old)) = self.controls.remove(&root) {
            if let Some(list) = &mut old.virtualized {
                list.viewport = viewport;
                list.axis = axis;
                if !unchanged {
                    list.model = virtualized.model;
                    list.revision = None;
                }
                list.config_changed |= list.options != virtualized.options
                    || list.row_style != virtualized.row_style
                    || old.drag_kind != config.drag_kind
                    || old.indicators != config.indicators;
                list.options = virtualized.options;
                list.row_style = virtualized.row_style;
                if root == viewport {
                    tree.node_mut(viewport)?.edit_style(|style| {
                        style.overflow_y = Overflow::Scroll;
                        style.clip_children = true;
                        style.flex_direction = FlexDirection::Column;
                    })?;
                }
                let mut outline = Outline::new(&config, true);
                outline.virtualized = old.virtualized;
                outline.rows = old.rows;
                outline.selection = old.selection;
                if outline.selection.mode != config.selection {
                    outline.retain_selection(config.selection);
                }
                outline
            } else {
                for row in old.rows.into_values() {
                    unregister(&mut self.targets, row);
                }
                let mut outline = self.mount_virtual_tree(tree, root, config, virtualized)?;
                outline.authored = true;
                outline
            }
        } else {
            let mut outline = self.mount_virtual_tree(tree, root, config, virtualized)?;
            outline.authored = true;
            outline
        };
        if let Some(list) = &mut outline.virtualized {
            list.authored_model = Some(value);
            list.activate_on_click = activate_on_click;
        }
        set_virtual_root(tree, root, &outline);
        outline.sync_virtual(tree, root, &mut self.targets);
        self.controls.insert(root, Control::Outline(outline));
        Ok(())
    }

    pub(in crate::primitives) fn remove_virtual_tree(
        &mut self,
        tree: &mut UiTree,
        root: NodeId,
        outline: &mut Outline,
    ) {
        if let Some(list) = outline.virtualized.take() {
            let viewport = list.viewport;
            for row in outline.rows.drain().map(|(_, row)| row) {
                unregister(&mut self.targets, row);
            }
            let _ = tree.remove_subtree(list.content);
            if viewport == root {
                let _ = tree.node_mut(root).and_then(|mut node| {
                    node.edit_style(|style| {
                        style.overflow_y = Overflow::Visible;
                        style.clip_children = false;
                    })
                });
            }
            self.virtual_trees.remove(&root);
        }
    }

    /// Returns the logical model of a model-backed outline.
    pub fn tree_model(&self, root: NodeId) -> Option<&TreeModel> {
        Some(&self.virtual_outline(root)?.virtualized.as_ref()?.model)
    }

    /// Updates a model in place and reconciles the resident rows before the next layout.
    pub fn edit_tree_model<T>(
        &mut self,
        tree: &mut UiTree,
        root: NodeId,
        edit: impl FnOnce(&mut TreeModel) -> T,
    ) -> Option<T> {
        if !self.owns_tree(tree) || tree.kind(root).is_none() {
            return None;
        }
        let Control::Outline(outline) = self.controls.get_mut(&root)? else {
            return None;
        };
        let list = outline.virtualized.as_mut()?;
        let result = edit(&mut list.model);
        outline.sync_virtual(tree, root, &mut self.targets);
        Some(result)
    }

    pub(super) fn set_virtual_expanded_keys(
        &mut self,
        tree: &mut UiTree,
        root: NodeId,
        keys: &HashSet<&str>,
    ) -> bool {
        let Some(Control::Outline(outline)) = self.controls.get_mut(&root) else {
            return false;
        };
        let Some(list) = &mut outline.virtualized else {
            return false;
        };
        list.model.set_expanded_keys(keys);
        outline.sync_virtual(tree, root, &mut self.targets);
        true
    }

    /// Returns the last active model key for the given seat, including offscreen rows.
    pub fn tree_active_key(&self, root: NodeId, seat: SeatId) -> Option<&RowKey> {
        self.virtual_outline(root)?
            .virtualized
            .as_ref()?
            .seats
            .get(&seat)?
            .active
            .as_ref()
    }

    /// Keeps one active rename row resident until the application clears the pin.
    pub fn set_tree_rename_row(
        &mut self,
        tree: &mut UiTree,
        root: NodeId,
        key: Option<&str>,
    ) -> bool {
        if !self.owns_tree(tree) {
            return false;
        }
        let Some(Control::Outline(outline)) = self.controls.get_mut(&root) else {
            return false;
        };
        let Some(list) = &mut outline.virtualized else {
            return false;
        };
        if key.is_some_and(|key| list.model.visible_index(key).is_none()) {
            return false;
        }
        list.renaming = key.map(RowKey::new);
        outline.sync_virtual(tree, root, &mut self.targets);
        true
    }

    fn virtual_outline(&self, root: NodeId) -> Option<&Outline> {
        let Control::Outline(outline) = self.controls.get(&root)? else {
            return None;
        };
        outline.virtualized.as_ref()?;
        Some(outline)
    }
}

impl VirtualTreeConfig {
    fn geometry(
        &self,
        tree: &UiTree,
        root: NodeId,
        count: usize,
    ) -> Result<(NodeId, VirtualAxis), TreeError> {
        tree.kind(root).ok_or(TreeError::MissingNode)?;
        let viewport = self.options.viewport.unwrap_or(root);
        if viewport != root
            && !(successors(tree.parent(root), |&id| tree.parent(id)).any(|id| id == viewport)
                && tree
                    .style(viewport)
                    .is_some_and(|style| matches!(style.overflow_y, Overflow::Scroll)))
        {
            return Err(TreeError::InvalidGeometry);
        }
        let height = self.options.row_height;
        let axis = VirtualAxis::new(count, 1, SizeModel::Uniform(f64::from(height)))
            .filter(|axis| axis.total_size() <= f64::from(f32::MAX))
            .ok_or(TreeError::InvalidGeometry)?;
        if !self.options.indentation.is_finite() || self.options.indentation < 0.0 {
            return Err(TreeError::InvalidGeometry);
        }
        Ok((viewport, axis))
    }
}

impl Outline {
    fn sync_virtual(
        &mut self,
        tree: &mut UiTree,
        root: NodeId,
        targets: &mut HashMap<NodeId, Target>,
    ) -> bool {
        let Some(list) = &mut self.virtualized else {
            return false;
        };
        if tree.kind(list.content).is_none() {
            return false;
        }
        let membership_changed = list.membership_revision != Some(list.model.membership_revision);
        let model_changed = membership_changed || list.revision != Some(list.model.revision);
        if membership_changed {
            list.retain_keys(&mut self.selection);
            list.membership_revision = Some(list.model.membership_revision);
        }
        if model_changed && list.axis.item_count() != list.model.visible().len() {
            list.axis = VirtualAxis::new(
                list.model.visible().len(),
                1,
                SizeModel::Uniform(f64::from(list.options.row_height)),
            )
            .expect("validated uniform row height");
        }
        let mut pinned = std::mem::take(&mut list.pin_candidates);
        pinned.clear();
        let mut restore_focus = Vec::new();
        for (seat, focus) in tree.focused_seats() {
            let Some(key) = list.row_for_node(tree, focus).and_then(|row| tree.key(row)) else {
                continue;
            };
            if let Some(index) = list.model.visible_index(key) {
                pinned.push(index);
                let state = list.seats.entry(seat).or_default();
                if state.active.as_deref() != Some(key) {
                    state.active = Some(RowKey::new(key));
                }
                state.anchor.get_or_insert_with(|| RowKey::new(key));
            } else if let Some(key) = list
                .model
                .ancestors(key)
                .skip(1)
                .find(|key| list.model.visible_index(key).is_some())
                .or_else(|| list.model.visible().first())
            {
                pinned.extend(list.model.visible_index(key));
                restore_focus.push((seat, key.clone()));
            }
        }
        pinned.extend(
            list.renaming
                .as_deref()
                .and_then(|key| list.model.visible_index(key)),
        );
        let mut missing = false;
        let tracks_hover =
            list.row_style.hovered.is_some() || list.row_style.selected_hovered.is_some();
        if !tracks_hover {
            list.hovered_rows.clear();
        }
        for (key, &row) in &self.rows {
            if tree.kind(row).is_none() {
                missing = true;
                continue;
            }
            if tracks_hover {
                list.sync_row_hover(tree, key, row);
            }
            if tree.drag_source_active(row) || tree.marked_range_utf16(row).is_some()
                || targets.get(&row).is_some_and(|target| {
                    matches!(target, Target::Row(branch) if branch.parts.label.is_some_and(|id| tree.marked_range_utf16(id).is_some()))
                })
            {
                pinned.extend(list.model.visible_index(key));
            }
        }
        pinned.sort_unstable();
        pinned.dedup();
        let (offset, page) = list.viewport_range(tree);
        let frame = list.axis.begin_frame(offset, page, ScrollAnchor::Start);
        let plan = list.axis.plan(&frame, list.options.overscan, &[], &pinned);
        list.pin_candidates = pinned;
        let config_changed = std::mem::take(&mut list.config_changed);
        let rtl = is_rtl(tree, root);
        let direction_changed = std::mem::replace(&mut list.rtl, rtl) != rtl;
        if !model_changed
            && !config_changed
            && !direction_changed
            && !missing
            && self.rows.len() == list.pool.len()
            && list.window == plan.window
            && list.pins == plan.pinned_indices
        {
            list.sync_focus_rings(tree);
            return false;
        }
        let _ = tree.node_mut(list.content).and_then(|mut node| {
            node.edit_style(|style| {
                style.height = Length::Px(list.axis.total_size().min(f64::from(f32::MAX)) as f32);
            })
        });

        let keys = plan
            .indices()
            .map(|index| RecycleKey(list.model.visible()[index].clone()));
        let mut bound = HashSet::new();
        let hovered_rows = &mut list.hovered_rows;
        list.pool.reconcile(tree, keys, |tree, event| match event {
            PoolChange::Bind {
                key,
                node,
                previous,
            } => {
                if let Some(previous) = previous {
                    hovered_rows.retain(|&hovered| hovered != node);
                    self.rows.remove(&previous.0);
                    if let Some(Target::Row(branch)) = targets.get(&node) {
                        reset_parts(tree, node, branch.parts);
                    }
                } else {
                    let _ = tree.append_child(list.content, node);
                }
                self.rows.insert(key.0.clone(), node);
                let _ = tree
                    .node_mut(node)
                    .and_then(|mut node| node.set_key(key.0.clone()));
                tree.set_command_entity(node, Some(key.0.as_str().into()));
                bound.insert(node);
            }
            PoolChange::Remove { key, node } => {
                hovered_rows.retain(|&hovered| hovered != node);
                self.rows.remove(&key.0);
                unregister(targets, node);
            }
        });
        let mut indices: Vec<_> = plan.indices().collect();
        indices.sort_unstable();
        let mut order = Vec::with_capacity(indices.len());
        for index in indices {
            let key = &list.model.visible()[index];
            let row = self.rows[key];
            let initial = bound.contains(&row);
            if initial || model_changed || config_changed || direction_changed {
                let parts = ensure_parts(
                    tree,
                    root,
                    row,
                    targets,
                    &list.row_style,
                    initial,
                    config_changed,
                );
                let selected = self.selection.contains(key);
                let expandable = list.present(tree, parts, index, selected, &self.indicators, rtl);
                if let Some(Target::Row(branch)) = targets.get_mut(&row) {
                    branch.expandable = expandable;
                }
                let accepts_children = list
                    .model
                    .row(key)
                    .is_some_and(|item| item.accepts_children);
                if initial || config_changed {
                    list.register_drag_source(tree, row, self.drag_kind);
                }
                tree.set_drop_target(
                    row,
                    self.drag_kind.map(|kind| DropTarget {
                        zones: if accepts_children {
                            DropZones::VerticalInset
                        } else {
                            DropZones::VerticalSplit
                        },
                        allow_ui_descendant: true,
                        ..DropTarget::new(kind)
                    }),
                );
            }
            order.push(row);
        }
        if tree.children(list.content) != order {
            let _ = tree.reorder_children(list.content, &order);
        }
        let initial = list
            .seats
            .get(&SeatId::PRIMARY)
            .and_then(|seat| seat.active.as_ref())
            .and_then(|key| self.rows.get(key))
            .copied()
            .or_else(|| {
                list.model
                    .visible()
                    .get(plan.visible.start)
                    .and_then(|key| self.rows.get(key))
                    .copied()
            });
        roving(tree, root, &order, initial);
        for (seat, key) in restore_focus {
            if let Some(&row) = self.rows.get(&key)
                && tree.navigate_focus_for_seat(tree.interaction_root(root), seat, row)
            {
                list.seats.entry(seat).or_default().active = Some(key);
            }
        }
        list.sync_focus_rings(tree);
        list.window = plan.window;
        list.pins = plan.pinned_indices;
        list.revision = Some(list.model.revision);
        list.drag.rows_changed();
        true
    }

    pub(super) fn sync_selected_rows(&self, tree: &mut UiTree) {
        for (key, &row) in &self.rows {
            let selected = self.selection.contains(key);
            if selected != tree.pseudo_state(row).contains(PseudoState::SELECTED) {
                tree.set_pseudo_state(row, PseudoState::SELECTED, selected);
                if let Some(list) = &self.virtualized
                    && (list.row_style.selected.is_some()
                        || list.row_style.selected_hovered.is_some())
                    && let Some(index) = list.model.visible_index(key)
                {
                    list.style_row(tree, row, index);
                }
            }
        }
    }
}

impl VirtualTree {
    fn retain_keys(&mut self, selection: &mut SelectionModel) {
        #[cfg(test)]
        {
            self.key_retention_passes += 1;
        }
        let model = &self.model;
        selection.retain(|key| model.row(key).is_some());
        self.seats.values_mut().for_each(|state| {
            if state
                .active
                .as_ref()
                .is_some_and(|key| model.row(key).is_none())
            {
                state.active = None;
            }
            if state
                .anchor
                .as_ref()
                .is_some_and(|key| model.row(key).is_none())
            {
                state.anchor = None;
            }
        });
        if self
            .renaming
            .as_ref()
            .is_some_and(|key| model.row(key).is_none())
        {
            self.renaming = None;
        }
        self.handle_by_key.retain(|key, handle| {
            let live = model.row(key).is_some();
            if !live {
                self.key_by_handle.remove(handle);
            }
            live
        });
    }

    fn row_for_node(&self, tree: &UiTree, node: NodeId) -> Option<NodeId> {
        successors(Some(node), |&id| tree.parent(id))
            .find(|&node| tree.parent(node) == Some(self.content))
    }

    fn viewport_range(&mut self, tree: &mut UiTree) -> (f64, f64) {
        let viewport = self.viewport;
        let measured = tree.scroll_viewport_rect(viewport);
        let page = measured.filter(|rect| rect.height > 0.0).map_or_else(
            || match tree.style(viewport).map(|style| style.height) {
                Some(Length::Px(height)) if height.is_finite() => height.max(0.0),
                _ => self.options.row_height,
            },
            |rect| rect.height,
        );
        let origin = tree
            .bounds(self.content)
            .zip(tree.bounds(viewport))
            .map_or(0.0, |(content, view)| {
                f64::from(content.y - view.y - measured.map_or(0.0, |rect| rect.y))
            });
        let mut native = tree.scroll_offset(viewport);
        let mut offset = f64::from(native[1]) - origin;
        if let Some(requested) = self.pending_scroll {
            offset = requested.clamp(0.0, (self.axis.total_size() - f64::from(page)).max(0.0));
            let desired = (offset + origin).max(0.0) as f32;
            if native[1] != desired {
                native[1] = desired;
                let _ = tree.set_scroll_offset(viewport, native);
            }
            if tree.scroll_offset(viewport)[1] == desired {
                self.pending_scroll = None;
            }
        }
        (offset.max(0.0), f64::from(page))
    }

    fn reveal(&mut self, tree: &mut UiTree, index: usize, align: ScrollAlign) {
        let (offset, page) = self.viewport_range(tree);
        self.pending_scroll = Some(
            self.axis
                .scroll_to_index(index, align, offset, page)
                .unwrap_or(offset),
        );
    }

    fn sync_row_hover(&mut self, tree: &mut UiTree, key: &RowKey, row: NodeId) {
        let hovered = tree.pseudo_state(row).contains(PseudoState::HOVERED);
        let previous = self.hovered_rows.iter().position(|&node| node == row);
        if hovered == previous.is_some() {
            return;
        }
        if let Some(previous) = previous {
            self.hovered_rows.swap_remove(previous);
        } else {
            self.hovered_rows.push(row);
        }
        if let Some(index) = self.model.visible_index(key) {
            self.style_row(tree, row, index);
        }
    }

    fn style_row(&self, tree: &mut UiTree, row: NodeId, index: usize) {
        let state = tree.pseudo_state(row);
        let mut style = self.row_style.row(state).clone();
        style.decoration = self.row_style.decoration(state, style.decoration);
        style.position = Position::Absolute;
        style.inset.top = Length::Px(self.axis.prefix(index) as f32);
        style.inset.bottom = Length::Auto;
        style.inset.start = Length::Px(0.0);
        style.inset.end = Length::Auto;
        style.inset.left = None;
        style.inset.right = None;
        style.width = Length::Percent(100.0);
        style.height = Length::Px(self.options.row_height);
        style.focus_mode = fret_core::FocusMode::All;
        style.cursor.get_or_insert(CursorIcon::Pointer);
        let _ = tree
            .node_mut(row)
            .and_then(|mut node| node.set_style(style));
    }

    fn sync_focus_rings(&mut self, tree: &mut UiTree) {
        if self.row_style.focus_ring.is_none() {
            self.focus_ring_rows.clear();
            return;
        }
        let update = |tree: &mut UiTree, row| {
            let state = tree.pseudo_state(row);
            let decoration = self.row_style.row(state).decoration.clone();
            let decoration = self.row_style.decoration(state, decoration);
            let _ = tree
                .node_mut(row)
                .and_then(|mut node| node.edit_style(|style| style.decoration = decoration));
        };
        self.focus_ring_rows.retain(|&row| {
            if tree.parent(row) != Some(self.content) {
                return false;
            }
            let focused = tree.pseudo_state(row).contains(PseudoState::FOCUS_VISIBLE);
            if !focused {
                update(tree, row);
            }
            focused
        });
        let prior_count = self.focus_ring_rows.len();
        for (_, row) in tree.focused_seats() {
            if tree.parent(row) == Some(self.content)
                && tree.pseudo_state(row).contains(PseudoState::FOCUS_VISIBLE)
                && !self.focus_ring_rows.contains(&row)
            {
                self.focus_ring_rows.push(row);
            }
        }
        for &row in &self.focus_ring_rows[prior_count..] {
            update(tree, row);
        }
    }

    fn present(
        &self,
        tree: &mut UiTree,
        parts: TreeRowParts,
        index: usize,
        selected: bool,
        indicators: &[SmolStr; 2],
        rtl: bool,
    ) -> bool {
        let row = parts.group;
        let key = &self.model.visible()[index];
        let item = self.model.row(key).expect("visible tree row");
        let depth = self.model.level(key).expect("visible tree level");
        let (sibling, size) = self.model.position(key).expect("visible tree sibling");
        let expandable = self
            .model
            .children(Some(key))
            .is_some_and(|children| !children.is_empty());
        let open = expandable && item.expanded;
        tree.set_pseudo_state(row, PseudoState::SELECTED, selected);
        self.style_row(tree, row, index);
        tree.set_control_activation(row, true);
        tree.set_pseudo_state(row, PseudoState::OPEN, open);
        let _ = tree.node_mut(row).and_then(|mut node| {
            node.set_semantics(Some(SemanticsNode::new(SemanticsRole::TreeItem).with(
                |sem| {
                    sem.label = Some(item.label.clone());
                    sem.level = Some(depth);
                    sem.position_in_set = Some(sibling + 1);
                    sem.size_of_set = Some(size);
                    sem.flags.set(F::EXPANDED, open);
                    sem.flags.set(F::COLLAPSED, expandable && !open);
                    sem.actions = A::ACTIVATE;
                    sem.actions.set(A::EXPAND, expandable && !open);
                    sem.actions.set(A::COLLAPSE, open);
                },
            )))
        });
        if let Some(label) = parts.label
            && !tree.is_text_editing(label)
        {
            let _ = tree
                .node_mut(label)
                .and_then(|mut node| node.set_text(item.label.clone()));
        }
        if let Some(fold) = parts.fold {
            let mut style = self.row_style.fold.clone();
            style.focus_mode = fret_core::FocusMode::None;
            let margin = match style.margin.start {
                Length::Px(px) => px,
                _ => 0.0,
            };
            style.margin.start = Length::Px(margin + depth as f32 * self.options.indentation);
            if !expandable {
                style.pointer_filter = PointerFilter::IgnoreTree;
            }
            let _ = tree
                .node_mut(fold)
                .and_then(|mut node| node.set_style(style));
            tree.set_control_activation(fold, expandable);
            tree.set_pseudo_state(fold, PseudoState::OPEN, open);
            if let Some(&glyph) = tree.children(fold).first() {
                if self.row_style.chevron.is_some() {
                    let rotation = if open {
                        std::f64::consts::FRAC_PI_2
                    } else if rtl {
                        std::f64::consts::PI
                    } else {
                        0.0
                    };
                    let _ = tree.node_mut(glyph).and_then(|mut node| {
                        node.edit_style(|style| {
                            style.display = if expandable {
                                self.row_style.glyph.display
                            } else {
                                Display::None
                            };
                        })
                    });
                    let _ = tree.node_mut(glyph).is_ok_and(|mut node| {
                        node.apply_property("rotation", &UiValue::F64(rotation))
                    });
                } else {
                    let text = match (expandable, open, rtl, indicators[0].as_str()) {
                        (false, _, _, _) => SmolStr::default(),
                        (true, false, true, "▸") => "◂".into(),
                        _ => indicators[usize::from(open)].clone(),
                    };
                    let _ = tree
                        .node_mut(glyph)
                        .and_then(|mut node| node.set_text(text));
                }
            }
        }
        expandable
    }

    fn handle(&mut self, key: &str) -> u64 {
        if let Some(&handle) = self.handle_by_key.get(key) {
            return handle;
        }
        let handle = self.next_handle;
        self.next_handle += 1;
        let key = RowKey::new(key);
        self.handle_by_key.insert(key.clone(), handle);
        self.key_by_handle.insert(handle, key);
        handle
    }

    fn register_drag_source(&mut self, tree: &mut UiTree, row: NodeId, kind: Option<DragKindId>) {
        let payload = kind.and_then(|kind| {
            let key = tree.key(row)?;
            let mut payload = DragPayload::new(kind, self.handle(key));
            payload.text = self.model.row(key).map(|item| item.label.clone());
            Some(payload)
        });
        tree.set_drag_source(row, payload);
        if kind.is_some() {
            let _ = tree.set_drag_preview(row, Some(DragPreview::subtree(row)));
        }
    }
}

fn set_virtual_root(tree: &mut UiTree, root: NodeId, outline: &Outline) {
    let mut semantics = tree.authored_semantics(root).cloned().unwrap_or_default();
    semantics.role = SemanticsRole::Tree;
    let _ = tree
        .node_mut(root)
        .and_then(|mut node| node.set_semantics(Some(semantics)));
    let mut keys = ControlKeys::HORIZONTAL
        | ControlKeys::VERTICAL
        | ControlKeys::EDGES
        | ControlKeys::PAGE
        | ControlKeys::TYPEAHEAD
        | ControlKeys::ASTERISK
        | ControlKeys::SPACE;
    keys.set(
        ControlKeys::SELECT_ALL | ControlKeys::PRIMARY_SPACE,
        outline.selection.mode == SelectionMode::Multiple,
    );
    keys.set(ControlKeys::F2, outline.on_rename.is_some());
    keys.set(ControlKeys::DELETE, outline.on_delete.is_some());
    tree.set_control_keys(root, keys);
}

fn ensure_parts(
    tree: &mut UiTree,
    root: NodeId,
    row: NodeId,
    targets: &mut HashMap<NodeId, Target>,
    styles: &TreeRowStyle,
    rebound: bool,
    restyle: bool,
) -> TreeRowParts {
    let mut branch = match targets.get(&row) {
        Some(Target::Row(branch)) => *branch,
        _ => Branch {
            tree: root,
            parts: TreeRowParts {
                group: row,
                children: None,
                fold: None,
                label: None,
            },
            display: Display::Flex,
            requested_expanded: false,
            expandable: false,
        },
    };
    let label_style = || {
        styles
            .label
            .clone()
            .with(|style| style.pointer_filter = PointerFilter::IgnoreTree)
    };
    let fold = branch
        .parts
        .fold
        .filter(|&id| tree.parent(id) == Some(row))
        .or_else(|| {
            tree.spawn_child(row, NodeKind::Box, styles.fold.clone())
                .ok()
        });
    let existing_label = branch
        .parts
        .label
        .filter(|&id| tree.parent(id) == Some(row));
    let label = existing_label.or_else(|| {
        tree.spawn_child(row, NodeKind::Text(SmolStr::default()), label_style())
            .ok()
    });
    if let Some(fold) = fold {
        let old_glyph = tree.children(fold).first().copied();
        if restyle || old_glyph.is_none() {
            if let Some(glyph) = old_glyph {
                let _ = tree.remove_subtree(glyph);
            }
            let kind = styles.chevron.as_ref().map_or_else(
                || NodeKind::Text(SmolStr::default()),
                |icon| NodeKind::Icon(icon.clone()),
            );
            let glyph = styles
                .glyph
                .clone()
                .with(|style| style.pointer_filter = PointerFilter::IgnoreTree);
            let _ = tree.spawn_child(fold, kind, glyph);
        }
        targets.insert(fold, Target::Fold(row));
    }
    if (rebound || restyle || existing_label.is_none())
        && let Some(label) = label
        && !tree.is_text_editing(label)
    {
        let _ = tree.node_mut(label).and_then(|mut node| {
            if existing_label.is_some() {
                node.set_style(label_style())?;
            }
            node.set_text_style(styles.label_text.clone())
        });
    }
    branch.parts.fold = fold;
    branch.parts.label = label;
    targets.insert(row, Target::Row(branch));
    branch.parts
}

fn reset_parts(tree: &mut UiTree, row: NodeId, parts: TreeRowParts) {
    let extra: Vec<_> = tree
        .children(row)
        .iter()
        .copied()
        .filter(|&node| Some(node) != parts.label && Some(node) != parts.fold)
        .collect();
    for node in extra {
        let _ = tree.remove_subtree(node);
    }
    for part in [parts.label, parts.fold].into_iter().flatten() {
        tree.set_text_input(part, None);
        tree.set_event_actions(part, &[]);
        tree.set_write_bindings(part, &[]);
        let _ = tree
            .node_mut(part)
            .and_then(|mut node| node.set_semantics(None));
    }
}

fn unregister(targets: &mut HashMap<NodeId, Target>, row: NodeId) {
    if let Some(Target::Row(branch)) = targets.remove(&row)
        && let Some(fold) = branch.parts.fold
    {
        targets.remove(&fold);
    }
}

fn is_rtl(tree: &UiTree, node: NodeId) -> bool {
    successors(Some(node), |&id| {
        tree.layer_surface(id).or_else(|| tree.parent(id))
    })
    .find_map(|id| {
        tree.style(id)
            .map(|style| style.direction)
            .filter(|&direction| direction != LayoutDirection::Inherit)
    })
    .map_or_else(
        || tree.root_direction().is_rtl(),
        |direction| direction == LayoutDirection::Rtl,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::primitives::{Primitive, TreeRow};
    use fret_core::behaviors::SelectionOp;

    #[test]
    fn rename_and_noop_skip_membership_scans_for_10000_selected_rows() {
        const ROWS: usize = 10_000;
        let keys: Vec<_> = (0..ROWS)
            .map(|index| RowKey::new(format!("row-{index}")))
            .collect();
        let model = TreeModel::new(
            keys.iter()
                .map(|key| TreeRow::new(key.clone(), key.clone())),
        )
        .unwrap();
        let mut tree = UiTree::new();
        let mut widgets = Widgets::default();
        let root = widgets
            .spawn(
                &mut tree,
                None,
                Primitive::TreeView(TreeView::virtualized(model, SelectionMode::Multiple)),
                NodeStyle::default(),
            )
            .unwrap();
        let Control::Outline(outline) = widgets.controls.get_mut(&root).unwrap() else {
            panic!("expected an outline");
        };
        outline
            .selection
            .select(keys[0].clone(), &[], SelectionOp::Replace);
        outline
            .selection
            .extend_to(keys[ROWS - 1].clone(), keys.iter().cloned());
        let list = outline.virtualized.as_mut().unwrap();
        for key in &keys {
            list.handle(key);
        }
        let scans = list.key_retention_passes;
        let model_state = |widgets: &Widgets| {
            let outline = widgets.virtual_outline(root).unwrap();
            let list = outline.virtualized.as_ref().unwrap();
            (
                list.key_retention_passes,
                outline.selection.len(),
                list.handle_by_key.len(),
            )
        };
        assert_eq!(widgets.edit_tree_model(&mut tree, root, |_| ()), Some(()));
        assert_eq!(model_state(&widgets), (scans, ROWS, ROWS));
        assert_eq!(
            widgets.edit_tree_model(&mut tree, root, |model| model.set_label("row-0", "Renamed")),
            Some(true)
        );
        let row = widgets.tree_row(root, "row-0").unwrap();
        assert_eq!(
            tree.semantic_node(row).unwrap().label.as_deref(),
            Some("Renamed")
        );
        assert_eq!(model_state(&widgets), (scans, ROWS, ROWS));

        assert_eq!(
            widgets.edit_tree_model(&mut tree, root, |model| model.remove_subtree("row-0")),
            Some(true)
        );
        assert_eq!(model_state(&widgets), (scans + 1, ROWS - 1, ROWS - 1));
        widgets
            .edit_tree_model(&mut tree, root, |model| *model = TreeModel::default())
            .unwrap();
        assert_eq!(model_state(&widgets), (scans + 2, 0, 0));
    }
}
