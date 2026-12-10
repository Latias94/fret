use crate::{ControlProjector, projector::Projection, runtime::ControlState};

use super::*;

impl TreeView {
    fn focus_within(tree: &UiTree, root: NodeId) -> bool {
        tree.window_has_focus(tree.interaction_root(root))
            && (tree
                .pseudo_state(root)
                .intersects(PseudoState::FOCUSED | PseudoState::FOCUS_WITHIN)
                || tree
                    .focused_seats()
                    .any(|(_, node)| tree.interaction_mount_live(node) && within(tree, node, root)))
    }

    pub(crate) fn project(
        &self,
        projector: &ControlProjector,
        tree: &mut UiTree,
        control: &ControlState,
    ) {
        let active = self
            .active_entry(&control.accepted, SeatId::PRIMARY)
            .map(|entry| &entry.key);
        let editing = self.rename.as_ref().map(|rename| &rename.key);
        let mut root = Projection {
            pseudo: control.projected_state(),
            ..Default::default()
        };
        root.semantics.multiselectable = self.multiple;
        root.semantics.active_descendant = active.and_then(|key| self.row_node_by_key(key));
        projector.project(tree, control.spec, control.root, None, root);
        let Some(rows) = &self.rows else {
            return;
        };
        let tree_focused = Self::focus_within(tree, control.root);
        let cursor = |entry: &Entry| {
            Some(LogicalFocusRow {
                key: entry.row.key.clone(),
                index: entry.visible?.index,
                parent: entry.row.parent.clone(),
            })
        };
        tree.set_logical_focus_cursors(
            control.root,
            self.default_active_entry(&control.accepted)
                .and_then(cursor),
            self.focus_requests
                .cursors()
                .filter_map(|(seat, key)| Some((seat, cursor(self.model.visible_ancestor(key)?)?))),
        );
        for (key, parts) in &rows.live {
            let Some(info) = self.row_info_by_key(key) else {
                continue;
            };
            let entry = &self.model.entries[self.model.visible[info.index]];
            let branch = !entry.children.is_empty();
            let eligible = self.topology(tree).focusable(key);
            let expandable = branch && self.model.query.is_empty() && eligible;
            let mut pseudo = PseudoState::empty();
            pseudo.set(PseudoState::SELECTED, self.selection.contains(key));
            pseudo.set(PseudoState::OPEN, info.expanded);
            pseudo.set(PseudoState::DISABLED, info.row.disabled);
            let state = if info.expanded {
                "expanded"
            } else if branch {
                "collapsed"
            } else {
                "leaf"
            };
            let mut row = Projection {
                pseudo,
                state: Some(state),
                active: active == Some(key),
                ..Default::default()
            };
            row.attr("data-depth", info.depth.to_string());
            if tree_focused {
                row.attr("data-tree-focused", "true");
            }
            if editing == Some(key) {
                row.attr("data-editing", "true");
            }
            let drop_zone = rows
                .drags
                .iter()
                .filter_map(|drag| drag.hover)
                .find(|hover| hover.node == parts.item)
                .map(|hover| hover.zone)
                .or_else(|| {
                    tree.active_transfer_drags().find_map(|transfer| {
                        let (node, zone) = transfer.over?;
                        (node == parts.item).then_some(zone)
                    })
                });
            if let Some(zone) = drop_zone {
                row.attr(
                    "data-drop-zone",
                    match zone {
                        DropZone::Inside => "inside",
                        DropZone::Before => "before",
                        DropZone::After => "after",
                    },
                );
            }
            row.semantics.level = Some(info.depth);
            row.semantics.position_in_set = Some(info.position_in_set);
            row.semantics.size_of_set = Some(info.size_of_set);
            row.semantics.label = Some(info.row.label.clone());
            row.semantics
                .actions
                .set(SemanticsActions::ACTIVATE, control.writable() && eligible);
            row.semantics
                .actions
                .set(SemanticsActions::EXPAND, expandable && !info.expanded);
            row.semantics
                .actions
                .set(SemanticsActions::COLLAPSE, expandable && info.expanded);
            let spec = if branch { control.spec } else { &TREE_LEAF };
            projector.project(tree, spec, parts.item, Some(ITEM), row);
            if let Some(trigger) = parts.trigger {
                let mut disclosure = Projection {
                    pseudo,
                    state: Some(state),
                    ..Default::default()
                };
                disclosure
                    .semantics
                    .actions
                    .set(SemanticsActions::ACTIVATE, expandable);
                projector.project(tree, control.spec, trigger, Some(TRIGGER), disclosure);
                tree.set_control_hidden(trigger, !branch);
            }
            if let Some(editor) = parts.input {
                projector.project(
                    tree,
                    control.spec,
                    editor,
                    Some(INPUT),
                    Projection::default(),
                );
                tree.set_control_hidden(editor, editing != Some(key));
            }
            if let Some(toggle) = parts.toggle {
                let mut projection = Projection::default();
                let surface = rows.host.surface;
                projection.semantics.actions.set(
                    SemanticsActions::ACTIVATE,
                    control.actions.contains_key(&("toggle", control.root))
                        && self
                            .toggle_target(tree, surface, SeatId::PRIMARY, key)
                            .is_some(),
                );
                projector.project(tree, control.spec, toggle, Some(TOGGLE), projection);
            }
        }
    }
}

impl BaseRuntime {
    pub(in crate::runtime) fn sync_tree_view_focus(&mut self, tree: &mut UiTree) {
        let changed: smallvec::SmallVec<[ControlId; 2]> = self
            .tree_views
            .iter()
            .copied()
            .filter(|&id| {
                let Some(row) = self
                    .tree_view(id)
                    .and_then(|view| view.rows.as_ref())
                    .and_then(|rows| rows.live.values().next())
                else {
                    return false;
                };
                (tree.state_attr(row.item, "data-tree-focused") == Some("true"))
                    != TreeView::focus_within(tree, self.controls[id].root)
            })
            .collect();
        for id in changed {
            self.project(tree, id);
        }
    }

    pub(in crate::runtime) fn sync_tree_view(&mut self, tree: &mut UiTree, id: ControlId) {
        let control = &mut self.controls[id];
        let Behavior::TreeView(view) = &mut control.behavior else {
            return;
        };
        view.sync_selection(&control.value_state.accepted);
        let mut keys = NAV_KEYS;
        keys.set(
            ControlKeys::DELETE,
            control.actions.contains_key(&("delete", control.root)),
        );
        activation(tree, control.root, FocusMode::All, keys);
        if let Some(rows) = &mut view.rows {
            if !view.swipe_toggle {
                rows.retire_swipe(tree);
            }
            for parts in rows.live.values() {
                activation(tree, parts.item, FocusMode::Accessibility, NAV_KEYS);
                if let Some(trigger) = parts.trigger {
                    activation(tree, trigger, FocusMode::None, ControlKeys::empty());
                }
                if let Some(toggle) = parts.toggle {
                    activation(tree, toggle, FocusMode::None, ControlKeys::empty());
                }
            }
        }
        self.sync_tree_spring_loads(tree, id);
    }
}
