use std::{collections::HashMap, iter::successors};

use fret_core::behaviors::{Interaction, RowKey, SelectionMode, SelectionModel, SelectionOp};
use fret_core::input::{
    ControlKeys, CursorIcon, DragKindId, DragPayload, DropTarget, DropZone, KeyCode, KeyStroke,
};
use fret_core::layout::{Display, Overflow};
use fret_core::semantics::{SemanticsActions as SemanticAction, SemanticsFlags, SemanticsRole};
use fret_core::{
    NavDirection, NodeId, NodeKind, NodeStyle, PseudoState, SeatId, TreeError, UiAction, UiTree,
};
use smol_str::SmolStr;

use super::{
    Control, Target, Typeahead, Widgets, column, roving, set_display, set_expanded, set_semantics,
    spawn, text_child,
};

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
    indicators: [SmolStr; 2],
}

impl TreeView {
    pub fn new(items: Vec<TreeItem>, selection: SelectionMode) -> Self {
        Self {
            items,
            selection,
            drag_kind: None,
            indicators: ["▸".into(), "▾".into()],
        }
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
    pub children: NodeId,
    pub fold: NodeId,
    pub label: NodeId,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Branch {
    pub(super) tree: NodeId,
    pub(super) parts: TreeRowParts,
}

#[derive(Debug)]
pub(super) struct Outline {
    pub(super) selection: SelectionModel,
    pub(super) rows: HashMap<RowKey, NodeId>,
    indicators: [SmolStr; 2],
    typeahead: Typeahead,
}

impl Outline {
    pub(super) fn update_selection(
        &mut self,
        tree: &mut UiTree,
        update: impl FnOnce(&mut SelectionModel),
    ) {
        let prior: Vec<_> = self.selection.iter().cloned().collect();
        update(&mut self.selection);
        for key in prior.iter().chain(self.selection.iter()) {
            if let Some(&row) = self.rows.get(key) {
                tree.set_pseudo_state(row, PseudoState::SELECTED, self.selection.contains(key));
            }
        }
    }

    fn select_range(
        &mut self,
        tree: &mut UiTree,
        rows: &[NodeId],
        [from, to]: [NodeId; 2],
        all: bool,
    ) {
        let Some((from, to)) = tree.key(from).zip(tree.key(to)) else {
            return;
        };
        let (from, to) = (SmolStr::new(from), SmolStr::new(to));
        let order = row_keys(tree, rows.iter().copied());
        self.update_selection(tree, |selection| {
            if all || !selection.anchor().is_some_and(|key| order.contains(key)) {
                selection.select(from, &[], SelectionOp::Replace);
            }
            selection.select(to, &order, SelectionOp::Extend);
        });
    }
}

impl Widgets {
    pub(super) fn mount_outline(
        &mut self,
        tree: &mut UiTree,
        root: NodeId,
        config: TreeView,
    ) -> Result<Outline, TreeError> {
        let mut rows = HashMap::new();
        let mut order = Vec::new();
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
                NodeStyle::default().with(|style| {
                    style.focusable = true;
                }),
            )?;
            if rows.insert(item.key.clone(), row).is_some() {
                return Err(TreeError::InvalidChildOrder);
            }
            order.push(row);
            tree.node_mut(row)
                .and_then(|mut node| node.set_key(item.key))?;
            tree.set_control_activation(row, true);
            tree.node_mut(row)
                .and_then(|mut node| node.set_cursor(Some(CursorIcon::Pointer)))
                .unwrap_or_default();
            let expandable = !item.children.is_empty();
            let indicator = if expandable {
                config.indicators[usize::from(item.expanded)].clone()
            } else {
                SmolStr::default()
            };
            let fold = spawn(
                tree,
                Some(row),
                NodeKind::Text(indicator),
                NodeStyle::default(),
            )?;
            tree.set_control_activation(fold, expandable);
            set_semantics(tree, row, SemanticsRole::TreeItem, Some(item.label.clone()));
            if expandable {
                set_expanded(tree, row, item.expanded);
            }
            let label = text_child(tree, row, item.label)?;
            let children = spawn(
                tree,
                Some(group),
                NodeKind::Box,
                column().with(|style| {
                    style.display = if item.expanded {
                        Display::Flex
                    } else {
                        Display::None
                    };
                }),
            )?;
            self.targets.insert(
                row,
                Target::Row(Branch {
                    tree: root,
                    parts: TreeRowParts {
                        group,
                        children,
                        fold,
                        label,
                    },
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
        let mut keys = ControlKeys::HORIZONTAL
            | ControlKeys::VERTICAL
            | ControlKeys::EDGES
            | ControlKeys::PAGE
            | ControlKeys::TYPEAHEAD
            | ControlKeys::ASTERISK;
        keys.set(
            ControlKeys::SELECT_ALL,
            config.selection == SelectionMode::Multiple,
        );
        tree.set_control_keys(root, keys);
        roving(tree, root, &order, order.first().copied());
        Ok(Outline {
            selection: SelectionModel::new(config.selection),
            rows,
            indicators: config.indicators,
            typeahead: Typeahead::default(),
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

    pub fn tree_row_parts(&self, row: NodeId) -> Option<TreeRowParts> {
        match self.targets.get(&row)? {
            Target::Row(branch) => Some(branch.parts),
            _ => None,
        }
    }

    pub fn is_tree_row_expanded(&self, tree: &UiTree, row: NodeId) -> bool {
        self.owns_tree(tree)
            && self.tree_row_parts(row).is_some()
            && tree.semantic_flags(row).contains(SemanticsFlags::EXPANDED)
    }

    fn update_indicator(&self, tree: &mut UiTree, branch: Branch, open: bool) {
        let Some(Control::Outline(outline)) = self.controls.get(&branch.tree) else {
            return;
        };
        let _ = tree
            .node_mut(branch.parts.fold)
            .and_then(|mut node| node.set_text(outline.indicators[usize::from(open)].clone()));
    }

    pub(super) fn toggle_row(
        &mut self,
        tree: &mut UiTree,
        row: NodeId,
        open: Option<bool>,
    ) -> bool {
        let Some(Target::Row(branch)) = self.targets.get(&row).copied() else {
            return false;
        };
        if tree.children(branch.parts.children).is_empty() {
            return false;
        }
        let hidden = tree
            .style(branch.parts.children)
            .is_some_and(|style| style.display == Display::None);
        let open = open.unwrap_or(hidden);
        set_expanded(tree, row, open);
        if !open {
            self.suspend(tree, branch.parts.children);
        }
        set_display(
            tree,
            branch.parts.children,
            if open { Display::Flex } else { Display::None },
        );
        tree.set_control_activation(branch.parts.fold, true);
        self.update_indicator(tree, branch, open);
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
        let all = stroke.primary_letter(b'a');
        if stroke.modifiers.shortcut() && !all {
            return false;
        }
        let key = &stroke.key;
        if let Arrow(direction @ (Left | Right)) = key
            && !tree.children(branch.parts.children).is_empty()
        {
            let open = *direction == Right;
            if self.is_tree_row_expanded(tree, row) != open {
                return self.toggle_row(tree, row, Some(open));
            }
        }

        let eligible = |tree: &UiTree, id| {
            matches!(self.targets.get(&id), Some(Target::Row(branch)) if branch.tree == outline)
                && tree.can_interact_for_seat(root, seat, id, Interaction::Focus)
        };
        if matches!(key, Character(text) if text == "*") {
            if let Some(parent) = tree.parent(branch.parts.group) {
                let siblings: Vec<_> = child_rows(tree, parent)
                    .filter(|&(_, children)| !tree.children(children).is_empty())
                    .map(|(row, _)| row)
                    .filter(|&row| eligible(tree, row) && !self.is_tree_row_expanded(tree, row))
                    .collect();
                for sibling in siblings {
                    self.toggle_row(tree, sibling, Some(true));
                }
            }
            return true;
        }

        let Some(Control::Outline(state)) = self.controls.get_mut(&outline) else {
            return false;
        };
        let visible = || row_ids(tree, outline, true).filter(|&id| eligible(tree, id));
        if all {
            if state.selection.mode != SelectionMode::Multiple {
                return false;
            }
            let rows: Vec<_> = visible().collect();
            if let Some((&first, &last)) = rows.first().zip(rows.last()) {
                state.select_range(tree, &rows, [first, last], true);
            }
            return true;
        }

        let next = match key {
            Arrow(Left) => tree
                .parent(branch.parts.group)
                .filter(|&parent| parent != outline)
                .and_then(|children| tree.parent(children))
                .and_then(|group| tree.children(group).first().copied())
                .filter(|&parent| eligible(tree, parent)),
            Arrow(Right) => child_rows(tree, branch.parts.children)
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
                    let label = tree.authored_semantics(id)?.label.as_deref()?;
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
            {
                state.select_range(tree, &rows, [row, next], false);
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
        if source == target || from.tree != to.tree {
            return false;
        }
        let parent = match zone {
            DropZone::Inside => Some(to.parts.children),
            _ => tree.parent(to.parts.group),
        };
        let Some(parent) = parent else { return false };
        let previous = tree.parent(from.parts.group);
        if tree.append_child(parent, from.parts.group).is_err() {
            return false;
        }
        if *zone == DropZone::Inside {
            self.toggle_row(tree, *target, Some(true));
        } else {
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
                tree.node_mut(header)
                    .and_then(|mut node| node.set_semantics(Some(semantics)))
                    .unwrap_or_default();
            }
            tree.set_control_activation(branch.parts.fold, false);
            let _ = tree
                .node_mut(branch.parts.fold)
                .and_then(|mut node| node.set_text(SmolStr::default()));
        }
        if *zone != DropZone::Inside
            && let Some(group) = tree.parent(parent)
            && let Some(&header) = tree.children(group).first()
            && let Some(Target::Row(branch)) = self.targets.get(&header)
        {
            let open = tree
                .style(parent)
                .is_some_and(|style| style.display != Display::None);
            tree.set_control_activation(branch.parts.fold, true);
            self.update_indicator(tree, *branch, open);
            set_expanded(tree, header, open);
        }
        let order: Vec<_> = row_ids(tree, from.tree, false).collect();
        roving(tree, from.tree, &order, None);
        true
    }
}

pub(super) fn visible_rows(tree: &UiTree, root: NodeId) -> Vec<RowKey> {
    row_keys(tree, row_ids(tree, root, true))
}

fn row_keys(tree: &UiTree, rows: impl Iterator<Item = NodeId>) -> Vec<RowKey> {
    rows.filter_map(|row| tree.key(row).map(SmolStr::new))
        .collect()
}

fn child_rows(tree: &UiTree, parent: NodeId) -> impl Iterator<Item = (NodeId, NodeId)> + '_ {
    tree.children(parent).iter().filter_map(|&group| {
        let &[row, children] = tree.children(group) else {
            return None;
        };
        tree.key(row).is_some().then_some((row, children))
    })
}

fn row_ids(tree: &UiTree, root: NodeId, visible: bool) -> impl Iterator<Item = NodeId> + '_ {
    let available = |id| {
        !tree
            .semantic_flags(id)
            .intersects(SemanticsFlags::HIDDEN | SemanticsFlags::DISABLED)
    };
    let mut stack = vec![child_rows(tree, root)];
    std::iter::from_fn(move || {
        while let Some(siblings) = stack.last_mut() {
            let Some((row, children)) = siblings.next() else {
                stack.pop();
                continue;
            };
            if !tree.children(children).is_empty() && (!visible || available(children)) {
                stack.push(child_rows(tree, children));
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
