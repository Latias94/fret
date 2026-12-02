use std::{
    collections::{HashMap, HashSet},
    iter::successors,
};

use fret_core::behaviors::{Interaction, RowKey, SelectionMode, SelectionModel, SelectionOp};
use fret_core::input::{
    ControlKeys, CursorIcon, DragKindId, DragPayload, DropTarget, DropZone, KeyCode, KeyStroke,
};
use fret_core::layout::{Display, Overflow};
use fret_core::semantics::{
    SemanticsActions as SemanticAction, SemanticsFlags, SemanticsNode, SemanticsRole,
};
use fret_core::{
    ActionId, ChangeSource, EditMode, EditPhase, NavDirection, NodeId, NodeKind, NodeStyle, PathId,
    PseudoState, SeatId, TreeError, UiAction, UiTree, UiValue,
};
use smol_str::SmolStr;

use super::{
    Control, Target, Typeahead, Widgets, column, emit, roving, set_display, spawn, text_child,
};

mod model;
mod virtualized;

pub use model::{TreeDrop, TreeModel, TreeModelError, TreeReparent, TreeRow};
pub use virtualized::{TreeRowStyle, TreeVirtualOptions};
use virtualized::{VirtualTree, VirtualTreeConfig};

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
    pub selection_path: Option<PathId>,
    pub expanded_path: Option<PathId>,
    pub on_select: Option<ActionId>,
    pub on_expand: Option<ActionId>,
    /// Receives the active model key on Enter or equivalent activation.
    pub on_activate: Option<ActionId>,
    /// Receives the active model key when the user requests rename.
    pub on_rename: Option<ActionId>,
    /// Receives the selected keys, or the active key when the selection is empty.
    pub on_delete: Option<ActionId>,
    /// Receives a [`TreeDrop`] payload addressed to model keys.
    pub on_drop: Option<ActionId>,
    indicators: [SmolStr; 2],
    virtualized: Option<Box<VirtualTreeConfig>>,
}

impl TreeView {
    pub fn new(items: Vec<TreeItem>, selection: SelectionMode) -> Self {
        Self {
            items,
            selection,
            drag_kind: None,
            selection_path: None,
            expanded_path: None,
            on_select: None,
            on_expand: None,
            on_activate: None,
            on_rename: None,
            on_delete: None,
            on_drop: None,
            indicators: ["▸".into(), "▾".into()],
            virtualized: None,
        }
    }

    /// Uses the flat model to realize only the rows near the current viewport.
    /// Give the outline or its enclosing scroll viewport a finite layout height.
    pub fn virtualized(model: TreeModel, selection: SelectionMode) -> Self {
        let mut config = Self::new(Vec::new(), selection);
        config.virtualized = Some(Box::new(VirtualTreeConfig {
            model,
            options: TreeVirtualOptions::default(),
            row_style: TreeRowStyle::default(),
        }));
        config
    }

    #[must_use]
    pub fn with_virtual_options(mut self, options: TreeVirtualOptions) -> Self {
        if let Some(config) = &mut self.virtualized {
            config.options = options;
        }
        self
    }

    #[must_use]
    pub fn with_row_style(mut self, style: TreeRowStyle) -> Self {
        if let Some(config) = &mut self.virtualized {
            config.row_style = style;
        }
        self
    }

    #[must_use]
    pub fn with_indicators(
        mut self,
        expanded: impl Into<SmolStr>,
        collapsed: impl Into<SmolStr>,
    ) -> Self {
        self.indicators = [collapsed.into(), expanded.into()];
        self
    }

    #[must_use]
    pub fn with_drag_kind(mut self, kind: DragKindId) -> Self {
        self.drag_kind = Some(kind);
        self
    }
}

/// Retained nodes that make up an outline row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TreeRowParts {
    pub group: NodeId,
    pub children: Option<NodeId>,
    pub fold: Option<NodeId>,
    pub label: Option<NodeId>,
}

#[derive(Debug)]
pub(super) struct AuthoredTreeRow {
    pub(super) key: RowKey,
    pub(super) row: NodeId,
    pub(super) parts: TreeRowParts,
    pub(super) expanded: bool,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Branch {
    pub(super) tree: NodeId,
    pub(super) parts: TreeRowParts,
    display: Display,
    requested_expanded: bool,
    expandable: bool,
}

#[derive(Debug)]
pub(super) struct Outline {
    pub(super) selection: SelectionModel,
    pub(super) rows: HashMap<RowKey, NodeId>,
    expanded: HashSet<RowKey>,
    authored: bool,
    drag_kind: Option<DragKindId>,
    selection_path: Option<PathId>,
    expanded_path: Option<PathId>,
    on_select: Option<ActionId>,
    on_expand: Option<ActionId>,
    on_activate: Option<ActionId>,
    on_rename: Option<ActionId>,
    on_delete: Option<ActionId>,
    on_drop: Option<ActionId>,
    indicators: [SmolStr; 2],
    typeahead: Typeahead,
    virtualized: Option<Box<VirtualTree>>,
}

impl Outline {
    fn new(config: &TreeView, authored: bool) -> Self {
        Self {
            selection: SelectionModel::new(config.selection),
            rows: HashMap::new(),
            expanded: HashSet::new(),
            authored,
            drag_kind: config.drag_kind,
            selection_path: config.selection_path,
            expanded_path: config.expanded_path,
            on_select: config.on_select,
            on_expand: config.on_expand,
            on_activate: config.on_activate,
            on_rename: config.on_rename,
            on_delete: config.on_delete,
            on_drop: config.on_drop,
            indicators: config.indicators.clone(),
            typeahead: Typeahead::default(),
            virtualized: None,
        }
    }

    pub(super) fn update_selection(
        &mut self,
        tree: &mut UiTree,
        update: impl FnOnce(&mut SelectionModel),
    ) -> bool {
        let prior: Vec<_> = self.selection.iter().cloned().collect();
        update(&mut self.selection);
        let changed = prior.len() != self.selection.len()
            || prior.iter().any(|key| !self.selection.contains(key));
        for key in prior.iter().chain(self.selection.iter()) {
            if let Some(&row) = self.rows.get(key) {
                tree.set_pseudo_state(row, PseudoState::SELECTED, self.selection.contains(key));
            }
        }
        changed
    }

    fn retain_selection(&mut self, mode: SelectionMode) {
        if self.selection.mode == mode
            && self.selection.iter().all(|key| self.contains_key(key))
            && self
                .selection
                .anchor()
                .is_none_or(|key| self.contains_key(key))
        {
            return;
        }
        let anchor = self.selection.anchor();
        let mut selected: Vec<_> = self
            .selection
            .iter()
            .filter(|&key| self.contains_key(key))
            .cloned()
            .collect();
        selected.sort_unstable();
        if let Some(index) =
            anchor.and_then(|key| selected.iter().position(|selected| selected == key))
        {
            let anchor = selected.remove(index);
            selected.push(anchor);
        }
        self.selection = SelectionModel::new(mode);
        for key in selected {
            self.selection.select(key, &[], SelectionOp::Toggle);
        }
    }

    fn publish_selection(&self, tree: &mut UiTree, root: NodeId, source_kind: ChangeSource) {
        if self.selection_path.is_none() && self.on_select.is_none() {
            return;
        }
        let value = key_list(self.selection.iter().filter(|&key| self.contains_key(key)));
        emit(
            tree,
            root,
            self.selection_path,
            EditMode::Absolute(value.clone()),
            EditPhase::Commit,
            source_kind,
        );
        if let Some(action) = self.on_select {
            tree.emit_trigger(root, action, Some(value), source_kind, tree.event_seat());
        }
    }

    fn contains_key(&self, key: &str) -> bool {
        self.virtualized.as_ref().map_or_else(
            || self.rows.contains_key(key),
            |list| list.model.row(key).is_some(),
        )
    }

    fn publish_expansion(
        &self,
        tree: &mut UiTree,
        root: NodeId,
        changes: impl IntoIterator<Item = (RowKey, bool)>,
        source_kind: ChangeSource,
    ) {
        if let Some(path) = self.expanded_path {
            let value = if let Some(list) = &self.virtualized {
                key_list(list.model.expanded())
            } else {
                key_list(
                    self.expanded
                        .iter()
                        .filter(|key| self.rows.contains_key(*key)),
                )
            };
            emit(
                tree,
                root,
                Some(path),
                EditMode::Absolute(value),
                EditPhase::Commit,
                source_kind,
            );
        }
        if let Some(action) = self.on_expand {
            for (key, open) in changes {
                let payload = UiValue::Object(std::sync::Arc::new(
                    [
                        ("key".into(), UiValue::Str(key.as_str().into())),
                        ("expanded".into(), UiValue::Bool(open)),
                    ]
                    .into(),
                ));
                tree.emit_trigger(root, action, Some(payload), source_kind, tree.event_seat());
            }
        }
    }

    fn select_range(
        &mut self,
        tree: &mut UiTree,
        rows: &[NodeId],
        [from, to]: [NodeId; 2],
        all: bool,
    ) -> bool {
        let Some((from, to)) = tree.key(from).zip(tree.key(to)) else {
            return false;
        };
        let (from, to) = (SmolStr::new(from), SmolStr::new(to));
        let order = row_keys(tree, rows.iter().copied());
        self.update_selection(tree, |selection| {
            if all || !selection.anchor().is_some_and(|key| order.contains(key)) {
                selection.select(from, &[], SelectionOp::Replace);
            }
            selection.select(to, &order, SelectionOp::Extend);
        })
    }
}

impl Widgets {
    pub(super) fn mount_outline(
        &mut self,
        tree: &mut UiTree,
        root: NodeId,
        mut config: TreeView,
    ) -> Result<Outline, TreeError> {
        if let Some(virtualized) = config.virtualized.take() {
            return self.mount_virtual_tree(tree, root, config, *virtualized);
        }
        validate_items(&config.items)?;
        let mut outline = Outline::new(&config, false);
        self.update_outline_items(tree, root, &mut outline, config.items)?;
        Ok(outline)
    }

    /// Reconciles Rust-owned rows by key and retains their parts, focus, and selection.
    pub fn set_tree_items(
        &mut self,
        tree: &mut UiTree,
        root: NodeId,
        items: Vec<TreeItem>,
    ) -> Result<(), TreeError> {
        if !self.owns_tree(tree) {
            return Err(TreeError::ForeignTree);
        }
        tree.kind(root).ok_or(TreeError::MissingNode)?;
        validate_items(&items)?;
        if !matches!(self.controls.get(&root), Some(Control::Outline(outline)) if !outline.authored && outline.virtualized.is_none())
        {
            return Err(TreeError::InvalidChildOrder);
        }
        let Some(Control::Outline(mut outline)) = self.controls.remove(&root) else {
            return Err(TreeError::MissingNode);
        };
        let result = self.update_outline_items(tree, root, &mut outline, items);
        self.controls.insert(root, Control::Outline(outline));
        result
    }

    fn update_outline_items(
        &mut self,
        tree: &mut UiTree,
        root: NodeId,
        outline: &mut Outline,
        items: Vec<TreeItem>,
    ) -> Result<(), TreeError> {
        let mut previous = std::mem::take(&mut outline.rows);
        let mut stale = HashSet::new();
        let mut expanded = std::mem::take(&mut outline.expanded);
        let mut rows = Vec::new();
        let mut groups: Vec<(NodeId, Vec<NodeId>)> = Vec::new();
        let mut work = vec![(root, items.into_iter(), Vec::new())];
        while let Some((parent, items, siblings)) = work.last_mut() {
            let Some(item) = items.next() else {
                if let Some((parent, _, siblings)) = work.pop() {
                    groups.push((parent, siblings));
                }
                continue;
            };
            let parent = *parent;
            let prior = previous
                .remove(&item.key)
                .and_then(|row| self.row_branch(row).map(|branch| (row, branch)));
            let (row, mut branch) = match prior {
                Some((row, branch)) if native_branch_live(tree, row, branch) => (row, branch),
                other => {
                    if let Some((_, branch)) = other {
                        stale.insert(branch.parts.group);
                    }
                    let result = spawn_row(tree, root, item.key.clone(), item.label.clone())?;
                    self.register_tree_drag(tree, result.0, outline.drag_kind);
                    result
                }
            };
            let group = branch.parts.group;
            let previous_expanded = expanded.remove(&item.key);
            let open = match prior {
                Some((old_row, old))
                    if old_row == row
                        && old.expandable
                        && item.expanded == old.requested_expanded =>
                {
                    previous_expanded
                }
                _ => item.expanded,
            };
            branch.requested_expanded = item.expanded;
            let expandable = !item.children.is_empty();
            if let Some(label) = branch.parts.label {
                tree.node_mut(label)?.set_text(item.label.clone())?;
            }
            let children = branch.parts.children.ok_or(TreeError::MissingNode)?;
            if expandable
                && open
                && tree
                    .style(children)
                    .is_some_and(|style| style.display == Display::None)
            {
                branch.display = display_when_open(tree, Some(children), Some(branch.display));
                set_display(tree, children, branch.display);
            }
            tree.append_child(parent, group)?;
            rows.push((
                row,
                branch,
                RowPresentation {
                    key: item.key,
                    label: Some(item.label),
                    expandable,
                    open,
                },
            ));
            siblings.push(group);
            if expandable {
                work.push((children, item.children.into_iter(), Vec::new()));
                groups.push((children, Vec::new()));
            }
        }
        stale.extend(
            previous
                .into_values()
                .filter_map(|row| self.row_branch(row).map(|branch| branch.parts.group)),
        );
        let stale_roots: Vec<_> = stale
            .iter()
            .copied()
            .filter(|&group| {
                !successors(tree.parent(group), |&parent| tree.parent(parent))
                    .any(|parent| stale.contains(&parent))
            })
            .collect();
        for group in stale_roots {
            let _ = self.remove(tree, group);
        }
        for (parent, mut siblings) in groups {
            let owned: HashSet<_> = siblings.iter().copied().collect();
            siblings.extend(
                tree.children(parent)
                    .iter()
                    .copied()
                    .filter(|id| !owned.contains(id)),
            );
            if tree.children(parent) != siblings {
                tree.reorder_children(parent, &siblings)?;
            }
        }
        let mut order = Vec::with_capacity(rows.len());
        for (row, branch, presentation) in rows {
            self.attach_row(tree, row, branch, outline, presentation)?;
            order.push(row);
        }
        outline.retain_selection(outline.selection.mode);
        sync_outline(tree, root, outline, &order);
        Ok(())
    }

    pub(super) fn attach_tree_view(
        &mut self,
        tree: &mut UiTree,
        root: NodeId,
        parts: Vec<AuthoredTreeRow>,
        config: TreeView,
    ) -> Result<(), TreeError> {
        if !self.owns_tree(tree) {
            return Err(TreeError::ForeignTree);
        }
        validate_parts(tree, root, &parts)?;
        let mut outline = Outline::new(&config, true);
        let mut previous = HashMap::new();
        let mut expanded = HashSet::new();
        if let Some(Control::Outline(mut old)) = self.controls.remove(&root) {
            self.remove_virtual_tree(tree, root, &mut old);
            outline.selection = old.selection;
            outline.typeahead = old.typeahead;
            expanded = old.expanded;
            for (key, row) in old.rows {
                if let Some(Target::Row(branch)) = self.targets.remove(&row) {
                    if let Some(fold) = branch.parts.fold {
                        self.targets.remove(&fold);
                    }
                    previous.insert(key, (row, branch));
                }
            }
        }
        let parents: HashSet<_> = parts
            .iter()
            .filter_map(|part| tree.parent(part.parts.group))
            .collect();
        let mut order = Vec::with_capacity(parts.len());
        for part in parts {
            let prior = previous
                .remove(&part.key)
                .filter(|(row, _)| *row == part.row);
            let old_branch = prior.map(|(_, branch)| branch);
            let display = display_when_open(
                tree,
                part.parts.children,
                old_branch
                    .filter(|branch| branch.parts.children == part.parts.children)
                    .map(|branch| branch.display),
            );
            let branch = Branch {
                tree: root,
                parts: part.parts,
                display,
                requested_expanded: part.expanded,
                expandable: false,
            };
            let open = if old_branch
                .is_some_and(|old| old.expandable && old.requested_expanded == part.expanded)
            {
                expanded.contains(&part.key)
            } else {
                part.expanded
            };
            let expandable = part
                .parts
                .children
                .is_some_and(|children| parents.contains(&children));
            self.attach_row(
                tree,
                part.row,
                branch,
                &mut outline,
                RowPresentation {
                    key: part.key,
                    label: None,
                    expandable,
                    open,
                },
            )?;
            order.push(part.row);
        }
        outline.retain_selection(config.selection);
        sync_outline(tree, root, &outline, &order);
        self.controls.insert(root, Control::Outline(outline));
        Ok(())
    }

    fn attach_row(
        &mut self,
        tree: &mut UiTree,
        row: NodeId,
        mut branch: Branch,
        outline: &mut Outline,
        presentation: RowPresentation,
    ) -> Result<(), TreeError> {
        let RowPresentation {
            key,
            label,
            expandable,
            open,
        } = presentation;
        tree.node_mut(row)?.set_key(key.clone())?;
        if tree
            .style(row)
            .is_some_and(|style| style.focus_mode == fret_core::FocusMode::None)
        {
            tree.node_mut(row)?
                .edit_style(|style| style.focus_mode = fret_core::FocusMode::All)?;
        }
        tree.set_control_activation(row, true);
        let mut semantics = tree
            .authored_semantics(row)
            .cloned()
            .unwrap_or_else(|| SemanticsNode::new(SemanticsRole::TreeItem));
        semantics.role = SemanticsRole::TreeItem;
        semantics.actions.insert(SemanticAction::ACTIVATE);
        if !outline.authored {
            semantics.label = label;
        } else if semantics.label.is_none() && semantics.labelled_by.is_none() {
            semantics.labelled_by = branch.parts.label;
        }
        tree.node_mut(row)?.set_semantics(Some(semantics))?;
        if let Some(fold) = branch.parts.fold {
            self.targets.insert(fold, Target::Fold(row));
        }
        let open = expandable && open;
        apply_row_expansion(
            tree,
            row,
            &mut branch,
            expandable,
            open,
            (!outline.authored).then_some(&outline.indicators),
        );
        if open {
            outline.expanded.insert(key.clone());
        }
        outline.rows.insert(key, row);
        self.targets.insert(row, Target::Row(branch));
        Ok(())
    }

    fn register_tree_drag(
        &mut self,
        tree: &mut UiTree,
        row: NodeId,
        drag_kind: Option<DragKindId>,
    ) {
        let payload = drag_kind.map(|kind| {
            let handle = self.next_drag_handle;
            self.next_drag_handle = self.next_drag_handle.wrapping_add(1);
            let mut payload = DragPayload::new(kind, handle);
            payload.text = tree.key(row).map(SmolStr::new);
            payload
        });
        tree.set_drag_source(row, payload);
        tree.set_drop_target(
            row,
            drag_kind.map(|kind| DropTarget {
                accepts: [kind].into_iter().collect(),
                zones: fret_core::input::DropZones::Vertical,
                allow_ui_descendant: false,
            }),
        );
    }

    fn row_branch(&self, row: NodeId) -> Option<Branch> {
        match self.targets.get(&row)? {
            Target::Row(branch) => Some(*branch),
            _ => None,
        }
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

    pub fn tree_row_parts(&self, row: NodeId) -> Option<TreeRowParts> {
        Some(self.row_branch(row)?.parts)
    }

    pub fn is_tree_row_expanded(&self, tree: &UiTree, row: NodeId) -> bool {
        self.owns_tree(tree)
            && self.tree_row_parts(row).is_some()
            && tree.semantic_flags(row).contains(SemanticsFlags::EXPANDED)
    }

    pub(super) fn activate_tree_row(
        &mut self,
        tree: &mut UiTree,
        row: NodeId,
        source: ChangeSource,
        multi: bool,
        extend: bool,
    ) -> bool {
        let Some(branch) = self.row_branch(row) else {
            return false;
        };
        let Some(key) = tree.key(row).map(SmolStr::new) else {
            return false;
        };
        if self.virtual_trees.contains(&branch.tree) {
            return self.activate_virtual_row(tree, branch.tree, key, source, multi, extend);
        }
        let Some(Control::Outline(outline)) = self.controls.get_mut(&branch.tree) else {
            return false;
        };
        let mode = if extend {
            SelectionOp::Extend
        } else if multi {
            SelectionOp::Toggle
        } else {
            SelectionOp::Replace
        };
        let order = if extend && outline.selection.mode == SelectionMode::Multiple {
            row_keys(tree, row_ids(tree, branch.tree, &self.targets, true))
        } else {
            Vec::new()
        };
        if outline.update_selection(tree, |selection| selection.select(key, &order, mode)) {
            outline.publish_selection(tree, branch.tree, source);
        }
        true
    }

    /// Applies a host-owned list of selected keys without emitting a selection action.
    pub fn set_tree_selection_value(
        &mut self,
        tree: &mut UiTree,
        root: NodeId,
        value: &UiValue,
    ) -> bool {
        if !self.owns_tree(tree) {
            return false;
        }
        let Some(keys) = value_keys(value) else {
            return false;
        };
        let Some(Control::Outline(outline)) = self.controls.get_mut(&root) else {
            return false;
        };
        let mut seen = HashSet::new();
        let keys: Vec<_> = keys
            .into_iter()
            .filter(|key| outline.contains_key(key) && seen.insert(*key))
            .take(if outline.selection.mode == SelectionMode::Single {
                1
            } else {
                usize::MAX
            })
            .collect();
        if keys.len() != outline.selection.len()
            || keys.iter().any(|key| !outline.selection.contains(*key))
        {
            outline.selection.clear();
            for key in keys {
                outline
                    .selection
                    .select(SmolStr::new(key), &[], SelectionOp::Toggle);
            }
            outline.sync_selected_rows(tree);
        }
        true
    }

    /// Applies a host-owned list of expanded keys without emitting an expansion action.
    /// A model-backed outline keeps its model's expansion state when the value is null.
    pub fn set_tree_expanded_value(
        &mut self,
        tree: &mut UiTree,
        root: NodeId,
        value: &UiValue,
    ) -> bool {
        if !self.owns_tree(tree) {
            return false;
        }
        if *value == UiValue::Null && self.virtual_trees.contains(&root) {
            return true;
        }
        let Some(keys) = value_keys(value) else {
            return false;
        };
        let Some(Control::Outline(outline)) = self.controls.get(&root) else {
            return false;
        };
        let keys: HashSet<_> = keys.into_iter().collect();
        if self.virtual_trees.contains(&root) {
            return self.set_virtual_expanded_keys(tree, root, &keys);
        }
        let closing: Vec<_> = outline
            .expanded
            .iter()
            .filter(|key| !keys.contains(key.as_str()))
            .filter_map(|key| outline.rows.get(key).copied())
            .collect();
        let opening: Vec<_> = keys
            .into_iter()
            .filter(|&key| !outline.expanded.contains(key))
            .filter_map(|key| outline.rows.get(key).copied())
            .collect();
        for row in closing {
            self.change_row_expansion(tree, row, Some(false), None);
        }
        for row in opening {
            self.change_row_expansion(tree, row, Some(true), None);
        }
        true
    }

    pub(super) fn toggle_row_from(
        &mut self,
        tree: &mut UiTree,
        row: NodeId,
        open: Option<bool>,
        source: ChangeSource,
    ) -> bool {
        self.change_row_expansion(tree, row, open, Some(source))
    }

    fn change_row_expansion(
        &mut self,
        tree: &mut UiTree,
        row: NodeId,
        open: Option<bool>,
        source: Option<ChangeSource>,
    ) -> bool {
        let Some(mut branch) = self.row_branch(row).filter(|branch| branch.expandable) else {
            return false;
        };
        let Some(key) = tree.key(row).map(SmolStr::new) else {
            return false;
        };
        if self.virtual_trees.contains(&branch.tree) {
            return self.change_virtual_expansion(tree, branch.tree, key, open, source);
        }
        let Some(Control::Outline(outline)) = self.controls.get(&branch.tree) else {
            return false;
        };
        let was_open = outline.expanded.contains(&key);
        let open = open.unwrap_or(!was_open);
        if open == was_open {
            return false;
        }
        if !open && let Some(children) = branch.parts.children {
            self.suspend(tree, children);
        }
        let Some(Control::Outline(outline)) = self.controls.get_mut(&branch.tree) else {
            return false;
        };
        apply_row_expansion(
            tree,
            row,
            &mut branch,
            true,
            open,
            (!outline.authored).then_some(&outline.indicators),
        );
        self.targets.insert(row, Target::Row(branch));
        if open {
            outline.expanded.insert(key.clone());
        } else {
            outline.expanded.remove(&key);
        }
        if let Some(source) = source {
            outline.publish_expansion(tree, branch.tree, [(key, open)], source);
        }
        true
    }

    /// Handles a key claimed by this outline for the focused seat.
    #[must_use]
    pub fn outline_key(
        &mut self,
        tree: &mut UiTree,
        root: NodeId,
        outline: NodeId,
        stroke: &KeyStroke,
        seat: SeatId,
    ) -> bool {
        use KeyCode::{Arrow, Character, End, Home, PageDown, PageUp};
        use NavDirection::{Down, Left, Right, Up};

        if !self.owns_tree(tree) || !tree.window_has_focus(root) {
            return false;
        }
        if self.virtual_trees.contains(&outline) {
            return self.virtual_tree_key(tree, root, outline, stroke, seat);
        }
        let Some(row) = tree.focused_for_seat(seat) else {
            return false;
        };
        let Some(Target::Row(branch)) = self.targets.get(&row).copied() else {
            return false;
        };
        if branch.tree != outline
            || !tree.can_interact_for_seat(root, seat, row, Interaction::Focus)
            || !successors(Some(row), |&node| tree.parent(node)).any(|id| id == outline)
        {
            return false;
        }
        let all = stroke.primary_letter_for(tree.shortcut_platform(), b'a');
        if stroke.modifiers.shortcut() && !all {
            return false;
        }
        let key = &stroke.key;
        let source = tree.active_input_device_for_seat(seat).source();
        if let Arrow(direction @ (Left | Right)) = key
            && branch.expandable
        {
            let open = *direction == Right;
            if self.is_tree_row_expanded(tree, row) != open {
                return self.toggle_row_from(tree, row, Some(open), source);
            }
        }

        let eligible = |tree: &UiTree, id| {
            matches!(self.targets.get(&id), Some(Target::Row(branch)) if branch.tree == outline)
                && tree.can_interact_for_seat(root, seat, id, Interaction::Focus)
        };
        if matches!(key, Character(text) if text == "*") {
            if let Some(parent) = tree.parent(branch.parts.group) {
                let siblings: Vec<_> = child_rows(tree, parent, outline, &self.targets)
                    .filter(|&(_, branch)| branch.expandable)
                    .map(|(row, _)| row)
                    .filter(|&row| eligible(tree, row) && !self.is_tree_row_expanded(tree, row))
                    .collect();
                for sibling in siblings {
                    self.toggle_row_from(tree, sibling, Some(true), source);
                }
            }
            return true;
        }

        let Some(Control::Outline(state)) = self.controls.get_mut(&outline) else {
            return false;
        };
        let visible =
            || row_ids(tree, outline, &self.targets, true).filter(|&id| eligible(tree, id));
        if all {
            if state.selection.mode != SelectionMode::Multiple {
                return false;
            }
            let rows: Vec<_> = visible().collect();
            if let Some((&first, &last)) = rows.first().zip(rows.last())
                && state.select_range(tree, &rows, [first, last], true)
            {
                state.publish_selection(tree, outline, source);
            }
            return true;
        }

        let next = match key {
            Arrow(Left) => tree
                .parent(branch.parts.group)
                .filter(|&parent| parent != outline)
                .and_then(|children| tree.parent(children))
                .and_then(|group| {
                    row_in_group(tree, group, outline, &self.targets).map(|(row, _)| row)
                })
                .filter(|&parent| eligible(tree, parent)),
            Arrow(Right) => branch
                .parts
                .children
                .into_iter()
                .flat_map(|children| child_rows(tree, children, outline, &self.targets))
                .map(|(child, _)| child)
                .find(|&child| eligible(tree, child)),
            Arrow(Up) => visible().take_while(|&id| id != row).last(),
            Arrow(Down) => visible().skip_while(|&id| id != row).nth(1),
            Home => visible().next(),
            End => visible().last(),
            PageUp | PageDown => {
                let rows: Vec<_> = visible().collect();
                rows.iter()
                    .position(|&id| id == row)
                    .and_then(|index| page_row(tree, root, &rows, index, *key == PageUp))
            }
            Character(text) if !text.is_empty() && text.chars().all(|ch| !ch.is_control()) => {
                let rows: Vec<_> = visible().collect();
                let labels = rows.iter().enumerate().filter_map(|(index, &id)| {
                    let semantics = tree.authored_semantics(id)?;
                    let label = semantics.label.as_deref().or_else(|| {
                        let Target::Row(branch) = self.targets.get(&id)? else {
                            return None;
                        };
                        let label = branch.parts.label?;
                        match tree.kind(label)? {
                            NodeKind::Text(text) => Some(text.as_str()),
                            _ => None,
                        }
                    })?;
                    Some((index, label))
                });
                let index = rows.iter().position(|&id| id == row);
                state
                    .typeahead
                    .find(text, tree.input_time(), index, labels)
                    .and_then(|index| rows.get(index).copied())
            }
            _ => return false,
        };
        if let Some(next) = next.filter(|&id| id != row) {
            let extend = stroke.modifiers.shift
                && !matches!(key, Character(_))
                && state.selection.mode == SelectionMode::Multiple;
            let range = extend.then(|| visible().collect::<Vec<_>>());
            if tree.navigate_focus_for_seat(root, seat, next)
                && let Some(rows) = range
                && state.select_range(tree, &rows, [row, next], false)
            {
                state.publish_selection(tree, outline, source);
            }
        }
        true
    }

    /// Applies an accepted local TreeView drop after the host validates the move.
    #[must_use]
    pub fn apply_tree_drop(&mut self, tree: &mut UiTree, action: &UiAction) -> bool {
        if !self.owns_tree(tree) {
            return false;
        }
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
        if source == target
            || from.tree != to.tree
            || !matches!(self.controls.get(&from.tree), Some(Control::Outline(outline)) if !outline.authored && outline.virtualized.is_none())
        {
            return false;
        }
        let parent = match zone {
            DropZone::Inside => to.parts.children,
            _ => tree.parent(to.parts.group),
        };
        let Some(parent) = parent else { return false };
        let previous = tree.parent(from.parts.group);
        if tree.append_child(parent, from.parts.group).is_err() {
            return false;
        }
        if *zone != DropZone::Inside {
            let siblings: Vec<_> = tree
                .children(parent)
                .iter()
                .filter(|&&child| child != from.parts.group)
                .copied()
                .collect();
            let mut order = Vec::with_capacity(siblings.len() + 1);
            for sibling in siblings {
                if sibling == to.parts.group && *zone == DropZone::Before {
                    order.push(from.parts.group);
                }
                order.push(sibling);
                if sibling == to.parts.group && *zone == DropZone::After {
                    order.push(from.parts.group);
                }
            }
            let _ = tree.reorder_children(parent, &order);
        }
        for container in [previous.filter(|&old| old != parent), Some(parent)]
            .into_iter()
            .flatten()
        {
            let Some((row, mut branch)) = tree
                .parent(container)
                .and_then(|group| row_in_group(tree, group, from.tree, &self.targets))
                .filter(|(_, branch)| branch.parts.children == Some(container))
            else {
                continue;
            };
            let Some(key) = tree.key(row).map(SmolStr::new) else {
                continue;
            };
            let Some(Control::Outline(outline)) = self.controls.get_mut(&from.tree) else {
                return false;
            };
            let expandable = !tree.children(container).is_empty();
            let open = expandable
                && (outline.expanded.contains(&key)
                    || container == parent && *zone == DropZone::Inside);
            apply_row_expansion(
                tree,
                row,
                &mut branch,
                expandable,
                open,
                Some(&outline.indicators),
            );
            if open {
                outline.expanded.insert(key);
            } else {
                outline.expanded.remove(&key);
            }
            self.targets.insert(row, Target::Row(branch));
        }
        let order: Vec<_> = row_ids(tree, from.tree, &self.targets, false).collect();
        roving(tree, from.tree, &order, None);
        true
    }
}

struct RowPresentation {
    key: RowKey,
    label: Option<SmolStr>,
    expandable: bool,
    open: bool,
}

fn validate_items(items: &[TreeItem]) -> Result<(), TreeError> {
    let mut keys = HashSet::new();
    let mut pending: Vec<_> = items.iter().collect();
    while let Some(item) = pending.pop() {
        if !keys.insert(item.key.as_str()) {
            return Err(TreeError::InvalidChildOrder);
        }
        pending.extend(&item.children);
    }
    Ok(())
}

fn validate_parts(tree: &UiTree, root: NodeId, parts: &[AuthoredTreeRow]) -> Result<(), TreeError> {
    tree.kind(root).ok_or(TreeError::MissingNode)?;
    let containers: HashSet<_> = parts
        .iter()
        .filter_map(|part| part.parts.children)
        .chain([root])
        .collect();
    let mut keys = HashSet::new();
    let mut claimed = HashSet::new();
    for part in parts {
        let TreeRowParts {
            group,
            children,
            fold,
            label,
        } = part.parts;
        let valid = keys.insert(part.key.as_str())
            && group != root
            && tree
                .parent(group)
                .is_some_and(|parent| containers.contains(&parent))
            && (part.row == group || tree.parent(part.row) == Some(group))
            && children.is_none_or(|children| tree.parent(children) == Some(group))
            && [fold, label].into_iter().flatten().all(|id| {
                successors(tree.parent(id), |&node| tree.parent(node))
                    .take_while(|&node| Some(node) != children)
                    .any(|node| node == part.row)
            })
            && [
                Some(group),
                (part.row != group).then_some(part.row),
                children,
                fold,
                label,
            ]
            .into_iter()
            .flatten()
            .all(|id| claimed.insert(id));
        if !valid {
            return Err(TreeError::InvalidChildOrder);
        }
    }
    Ok(())
}

fn spawn_row(
    tree: &mut UiTree,
    root: NodeId,
    key: RowKey,
    label: SmolStr,
) -> Result<(NodeId, Branch), TreeError> {
    let group = spawn(tree, None, NodeKind::Box, column())?;
    let row = spawn(
        tree,
        Some(group),
        NodeKind::Box,
        NodeStyle::default().with(|style| style.focus_mode = fret_core::FocusMode::All),
    )?;
    tree.node_mut(row)?.set_key(key)?;
    tree.node_mut(row)?.set_cursor(Some(CursorIcon::Pointer))?;
    let fold = spawn(
        tree,
        Some(row),
        NodeKind::Text(SmolStr::default()),
        NodeStyle::default(),
    )?;
    let label = text_child(tree, row, label)?;
    let children = spawn(
        tree,
        Some(group),
        NodeKind::Box,
        column().with(|style| style.display = Display::None),
    )?;
    Ok((
        row,
        Branch {
            tree: root,
            parts: TreeRowParts {
                group,
                children: Some(children),
                fold: Some(fold),
                label: Some(label),
            },
            display: Display::Flex,
            requested_expanded: false,
            expandable: false,
        },
    ))
}

fn native_branch_live(tree: &UiTree, row: NodeId, branch: Branch) -> bool {
    tree.parent(row) == Some(branch.parts.group)
        && branch
            .parts
            .children
            .is_some_and(|children| tree.parent(children) == Some(branch.parts.group))
        && branch
            .parts
            .fold
            .is_some_and(|fold| tree.parent(fold) == Some(row))
        && branch.parts.label.is_some_and(|label| {
            tree.parent(label) == Some(row) && matches!(tree.kind(label), Some(NodeKind::Text(_)))
        })
}

fn display_when_open(
    tree: &UiTree,
    children: Option<NodeId>,
    previous: Option<Display>,
) -> Display {
    children
        .and_then(|id| tree.style(id))
        .map(|style| style.display)
        .filter(|display| *display != Display::None)
        .or(previous)
        .unwrap_or(Display::Flex)
}

fn apply_row_expansion(
    tree: &mut UiTree,
    row: NodeId,
    branch: &mut Branch,
    expandable: bool,
    open: bool,
    indicators: Option<&[SmolStr; 2]>,
) {
    branch.expandable = expandable;
    if let Some(children) = branch.parts.children {
        branch.display = display_when_open(tree, Some(children), Some(branch.display));
        let display = if open { branch.display } else { Display::None };
        if tree
            .style(children)
            .is_some_and(|style| style.display != display)
        {
            set_display(tree, children, display);
        }
    }
    if let Some(mut semantics) = tree.authored_semantics(row).cloned() {
        semantics.flags.set(SemanticsFlags::EXPANDED, open);
        semantics
            .flags
            .set(SemanticsFlags::COLLAPSED, expandable && !open);
        semantics
            .actions
            .set(SemanticAction::EXPAND, expandable && !open);
        semantics
            .actions
            .set(SemanticAction::COLLAPSE, expandable && open);
        let _ = tree
            .node_mut(row)
            .and_then(|mut node| node.set_semantics(Some(semantics)));
    }
    if let Some(fold) = branch.parts.fold {
        tree.set_control_activation(fold, expandable);
        if let Some(indicators) = indicators {
            let text = if expandable {
                indicators[usize::from(open)].clone()
            } else {
                SmolStr::default()
            };
            let _ = tree.node_mut(fold).and_then(|mut node| node.set_text(text));
        } else if let Some(style) = tree.style(fold)
            && style.focus_mode == fret_core::FocusMode::All
        {
            let mut semantics = tree
                .authored_semantics(fold)
                .cloned()
                .unwrap_or_else(|| SemanticsNode::new(SemanticsRole::Button));
            semantics.actions.set(SemanticAction::ACTIVATE, expandable);
            let _ = tree
                .node_mut(fold)
                .and_then(|mut node| node.set_semantics(Some(semantics)));
        }
    }
}

fn sync_outline(tree: &mut UiTree, root: NodeId, outline: &Outline, order: &[NodeId]) {
    let mut semantics = tree
        .authored_semantics(root)
        .cloned()
        .unwrap_or_else(|| SemanticsNode::new(SemanticsRole::Tree));
    semantics.role = SemanticsRole::Tree;
    let _ = tree
        .node_mut(root)
        .and_then(|mut node| node.set_semantics(Some(semantics)));
    let mut keys = ControlKeys::HORIZONTAL
        | ControlKeys::VERTICAL
        | ControlKeys::EDGES
        | ControlKeys::PAGE
        | ControlKeys::TYPEAHEAD
        | ControlKeys::ASTERISK;
    keys.set(
        ControlKeys::SELECT_ALL,
        outline.selection.mode == SelectionMode::Multiple,
    );
    tree.set_control_keys(root, keys);
    for (key, &row) in &outline.rows {
        tree.set_pseudo_state(row, PseudoState::SELECTED, outline.selection.contains(key));
    }
    let initial = outline
        .selection
        .anchor()
        .and_then(|key| outline.rows.get(key))
        .copied()
        .or_else(|| order.first().copied());
    roving(tree, root, order, initial);
}

fn key_list<'a>(keys: impl Iterator<Item = &'a RowKey>) -> UiValue {
    let mut keys: Vec<_> = keys.map(SmolStr::as_str).collect();
    keys.sort_unstable();
    UiValue::List(
        keys.into_iter()
            .map(|key| UiValue::Str(key.into()))
            .collect(),
    )
}

fn value_keys(value: &UiValue) -> Option<Vec<&str>> {
    match value {
        UiValue::Null => Some(Vec::new()),
        UiValue::List(keys) => keys.iter().map(UiValue::as_str).collect(),
        _ => None,
    }
}

fn row_keys(tree: &UiTree, rows: impl Iterator<Item = NodeId>) -> Vec<RowKey> {
    rows.filter_map(|row| tree.key(row).map(SmolStr::new))
        .collect()
}

fn row_in_group(
    tree: &UiTree,
    group: NodeId,
    root: NodeId,
    targets: &HashMap<NodeId, Target>,
) -> Option<(NodeId, Branch)> {
    std::iter::once(group)
        .chain(tree.children(group).iter().copied())
        .find_map(|row| match targets.get(&row) {
            Some(Target::Row(branch)) if branch.tree == root && branch.parts.group == group => {
                Some((row, *branch))
            }
            _ => None,
        })
}

fn child_rows<'a>(
    tree: &'a UiTree,
    parent: NodeId,
    root: NodeId,
    targets: &'a HashMap<NodeId, Target>,
) -> impl Iterator<Item = (NodeId, Branch)> + 'a {
    tree.children(parent)
        .iter()
        .filter_map(move |&group| row_in_group(tree, group, root, targets))
}

fn row_ids<'a>(
    tree: &'a UiTree,
    root: NodeId,
    targets: &'a HashMap<NodeId, Target>,
    visible: bool,
) -> impl Iterator<Item = NodeId> + 'a {
    let available = |id| {
        !tree
            .semantic_flags(id)
            .intersects(SemanticsFlags::HIDDEN | SemanticsFlags::DISABLED)
    };
    let mut stack = vec![child_rows(tree, root, root, targets)];
    std::iter::from_fn(move || {
        while let Some(siblings) = stack.last_mut() {
            let Some((row, branch)) = siblings.next() else {
                stack.pop();
                continue;
            };
            if let Some(children) = branch.parts.children
                && !tree.children(children).is_empty()
                && (!visible || available(children))
            {
                stack.push(child_rows(tree, children, root, targets));
            }
            if !visible || available(row) {
                return Some(row);
            }
        }
        None
    })
}

fn page_row(
    tree: &UiTree,
    root: NodeId,
    rows: &[NodeId],
    index: usize,
    backwards: bool,
) -> Option<NodeId> {
    let row = rows[index];
    let boundary = |id| id == root || tree.layers().is_layer_root(id);
    let viewport = successors(tree.parent(row), |&id| {
        (!boundary(id)).then(|| tree.parent(id)).flatten()
    })
    .find(|&id| {
        boundary(id)
            || tree
                .style(id)
                .is_some_and(|style| style.clip_children || style.overflow_y != Overflow::Visible)
    })?;
    let page = tree.bounds(viewport)?.height;
    let origin = tree.bounds(row)?.y;
    let reaches_page = |id| {
        tree.bounds(id).is_some_and(|bounds| {
            if backwards {
                origin - bounds.y >= page
            } else {
                bounds.y - origin >= page
            }
        })
    };
    if backwards {
        let before = &rows[..index];
        before
            .iter()
            .rev()
            .copied()
            .find(|&id| reaches_page(id))
            .or_else(|| before.first().copied())
    } else {
        let after = &rows[index + 1..];
        after
            .iter()
            .copied()
            .find(|&id| reaches_page(id))
            .or_else(|| after.last().copied())
    }
}
