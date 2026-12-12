use crate::{ControlProjector, projector::Projection, runtime::ControlState};

use super::*;

impl TreeView {
    pub(super) fn row_drop_zone(
        &self,
        tree: &UiTree,
        key: &RowKey,
        item: NodeId,
    ) -> Option<DropZone> {
        let rows = self.rows.as_ref()?;
        rows.drags
            .iter()
            .filter_map(|drag| drag.hover)
            .find(|hover| hover.node == item)
            .map(|hover| hover.zone)
            .or_else(|| {
                tree.active_transfer_drags().find_map(|transfer| {
                    let (node, zone) = transfer.over?;
                    (node == item && self.model.allows_drop_target(key, zone)).then_some(zone)
                })
            })
    }

    pub(super) fn sync_row_drop_zones(&mut self, tree: &mut UiTree, store: &mut DataStore) {
        let Some(rows) = &self.rows else {
            return;
        };
        if !rows.had_drop_zone
            && rows.drags.is_empty()
            && tree.active_transfer_drags().next().is_none()
        {
            return;
        }
        let mut updates: SmallVec<[(fret_data::PathId, &'static str); 4]> = SmallVec::new();
        let mut any_active = false;
        for (key, parts) in &rows.live {
            let zone = match self.row_drop_zone(tree, key, parts.item) {
                Some(DropZone::Inside) => {
                    any_active = true;
                    "inside"
                }
                Some(DropZone::Before) => {
                    any_active = true;
                    "before"
                }
                Some(DropZone::After) => {
                    any_active = true;
                    "after"
                }
                None => "",
            };
            if let Some(path) = rows
                .pool
                .row_mount(key)
                .and_then(|mount| mount.state_path(None, "drop_zone"))
            {
                updates.push((path, zone));
            }
        }
        let mut changed = false;
        for (path, zone) in updates {
            if store.get(path).and_then(UiValue::as_str) != Some(zone) {
                changed |= store.set(path, UiValue::from(zone));
            }
        }
        if let Some(rows) = &mut self.rows {
            rows.had_drop_zone = any_active;
            if changed {
                let _ = rows.pool.flush(tree, store);
            }
        }
    }

    fn focus_seat(&self, tree: &UiTree, root: NodeId) -> Option<SeatId> {
        if !tree.window_has_focus(tree.interaction_root(root)) {
            return None;
        }
        let owns_focus = |node| tree.interaction_mount_live(node) && within(tree, node, root);
        if let Some(stamp) = self.active_cursor_seat
            && tree.is_seat_stamp_live(stamp)
            && tree.focused_for_seat(stamp.seat).is_some_and(owns_focus)
        {
            return Some(stamp.seat);
        }
        // Prefer the primary seat, then fall back to a stable order for other focused seats.
        tree.focused_seats()
            .filter_map(|(seat, node)| owns_focus(node).then_some(seat))
            .min()
    }

    pub(crate) fn project(
        &self,
        projector: &ControlProjector,
        tree: &mut UiTree,
        control: &ControlState,
    ) {
        let focus_seat = self.focus_seat(tree, control.root);
        let active = self
            .active_entry(
                tree,
                &control.accepted,
                focus_seat.unwrap_or(SeatId::PRIMARY),
            )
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
        let tree_focused = focus_seat.is_some();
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
            self.focus_requests.cursors().filter_map(|(stamp, key)| {
                Some((stamp.seat, cursor(self.model.visible_ancestor(key)?)?))
            }),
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
            let drop_zone = self.row_drop_zone(tree, key, parts.item);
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
        let mut changed = SmallVec::<[ControlId; 2]>::new();
        for id in self.tree_views.iter().copied() {
            let control = &mut self.controls[id];
            let Behavior::TreeView(view) = &mut control.behavior else {
                continue;
            };
            let pruned = view.focus_requests.prune_cursors(tree);
            if pruned || view.projected_focus_seat != view.focus_seat(tree, control.root) {
                changed.push(id);
            }
        }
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
        view.focus_requests.prune_cursors(tree);
        view.projected_focus_seat = view.focus_seat(tree, control.root);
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
