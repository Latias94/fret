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
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Branch {
    pub(super) tree: NodeId,
    pub(super) group: NodeId,
    pub(super) children: NodeId,
    pub(super) fold: NodeId,
}

#[derive(Debug)]
pub(super) struct Outline {
    pub(super) selection: SelectionModel,
    pub(super) rows: HashMap<RowKey, NodeId>,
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

    pub(super) fn toggle_row(
        &mut self,
        tree: &mut UiTree,
        row: NodeId,
        open: Option<bool>,
    ) -> bool {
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

fn fold_label(open: bool, expandable: bool) -> SmolStr {
    if !expandable {
        SmolStr::default()
    } else {
        if open { "▾" } else { "▸" }.into()
    }
}
