use std::collections::HashMap;

use fret_core::behaviors::{NavNeighbors, NavTarget, RowKey, SelectionMode, SelectionModel};
use fret_core::input::{CursorIcon, DragKindId, DragPayload, DropTarget, DropZone};
use fret_core::layout::Display;
use fret_core::semantics::{SemanticsActions as SemanticAction, SemanticsFlags, SemanticsRole};
use fret_core::{NavDirection, NodeId, NodeKind, NodeStyle, TreeError, UiAction, UiTree};
use smol_str::SmolStr;

use super::{
    Control, Target, Widgets, column, set_display, set_expanded, set_semantics, spawn, text_child,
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
}

impl Widgets {
    pub(super) fn mount_outline(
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
                NodeStyle::default().with(|style| {
                    style.focusable = true;
                }),
            )?;
            if rows.insert(item.key.clone(), row).is_some() {
                return Err(TreeError::InvalidChildOrder);
            }
            tree.set_key(row, item.key)?;
            tree.set_control_activation(row, true);
            tree.set_cursor(row, Some(CursorIcon::Pointer));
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
            tree.set_nav_neighbors(
                row,
                Some(NavNeighbors {
                    left: NavTarget::Block,
                    right: NavTarget::Block,
                    ..Default::default()
                }),
            );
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
        Ok(Outline {
            selection: SelectionModel::new(config.selection),
            rows,
            indicators: config.indicators,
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
        let _ = tree.set_text(
            branch.parts.fold,
            outline.indicators[usize::from(open)].clone(),
        );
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

    pub(super) fn fold_key(
        &mut self,
        tree: &mut UiTree,
        row: NodeId,
        direction: NavDirection,
    ) -> bool {
        match direction {
            NavDirection::Left => self.toggle_row(tree, row, Some(false)),
            NavDirection::Right => self.toggle_row(tree, row, Some(true)),
            _ => false,
        }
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
                tree.set_semantics(header, Some(semantics));
            }
            tree.set_control_activation(branch.parts.fold, false);
            let _ = tree.set_text(branch.parts.fold, SmolStr::default());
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
        true
    }
}

pub(super) fn visible_rows(tree: &UiTree, root: NodeId) -> Vec<RowKey> {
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
