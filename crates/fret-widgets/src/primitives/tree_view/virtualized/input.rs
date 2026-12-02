use std::collections::HashSet;

use super::{ScrollAlign, VirtualTree, is_rtl};
use crate::primitives::{
    Control, Widgets,
    tree_view::{Outline, TreeDrop, key_list},
};
use fret_core::{
    ChangeSource, InputEvent, NavDirection, NodeId, SeatId, UiAction, UiTree,
    behaviors::{Interaction, RowKey, SelectionMode, SelectionModel, SelectionOp},
    input::{
        DispatchOptions, DragEffect, DragKindId, DragPayload, DropZone, KeyCode, KeyStroke,
        PointerButton, PointerId,
    },
};

#[derive(Debug, Default)]
pub(super) struct DragHover {
    point: Option<(PointerId, [f32; 2])>,
    last_tick: f64,
    closed_branch: Option<(RowKey, f64)>,
    needs_rehit: bool,
    custom_policy: bool,
}

impl DragHover {
    pub(super) fn rows_changed(&mut self) {
        self.needs_rehit |= self.point.is_some();
    }
}

#[derive(Clone, Copy)]
enum SelectRow {
    Replace,
    Toggle,
    Range { additive: bool },
}

impl Widgets {
    pub(in crate::primitives::tree_view) fn virtual_tree_key(
        &mut self,
        tree: &mut UiTree,
        surface: NodeId,
        root: NodeId,
        stroke: &KeyStroke,
        seat: SeatId,
    ) -> bool {
        use KeyCode::{Arrow, Character, Delete, End, Function, Home, PageDown, PageUp, Space};
        use NavDirection::{Down, Left, Right, Up};
        let Some(Control::Outline(outline)) = self.controls.get_mut(&root) else {
            return false;
        };
        let Some(list) = &mut outline.virtualized else {
            return false;
        };
        let Some(focus) = tree.focused_for_seat(seat) else {
            return false;
        };
        let Some(key) = list
            .row_for_node(tree, focus)
            .and_then(|row| tree.key(row))
            .map(RowKey::new)
        else {
            return false;
        };
        if tree.is_text_editing(focus)
            || !tree.can_interact_for_seat(surface, seat, focus, Interaction::Focus)
        {
            return false;
        }
        let Some(index) = list.model.visible_index(&key) else {
            return false;
        };
        let source = tree.active_input_device_for_seat(seat).source();
        let modifiers = stroke.modifiers;
        let platform = tree.shortcut_platform();
        let primary = platform.is_primary(modifiers) && !modifiers.alt;
        if stroke.primary_letter_for(platform, b'a') {
            if outline.selection.mode != SelectionMode::Multiple {
                return false;
            }
            let rows = list.model.visible();
            let changed = outline.selection.len() != rows.len()
                || rows.iter().any(|key| !outline.selection.contains(key));
            if let (Some(first), Some(last)) = (rows.first(), rows.last()) {
                outline
                    .selection
                    .select(first.clone(), &[], SelectionOp::Replace);
                outline
                    .selection
                    .extend_to(last.clone(), rows.iter().cloned());
                list.seats.entry(seat).or_default().anchor = Some(first.clone());
            }
            outline.publish_virtual_selection(tree, root, source, changed);
            return true;
        }
        if stroke.key == Space && (!modifiers.shortcut() || primary) {
            let op = selection_op(primary, modifiers.shift);
            let changed = list.select(&mut outline.selection, &key, seat, op, &key);
            outline.publish_virtual_selection(tree, root, source, changed);
            return true;
        }
        if modifiers.shortcut() {
            return false;
        }
        match stroke.key {
            Function(2) => {
                let Some(action) = outline.on_rename else {
                    return false;
                };
                tree.emit_trigger(root, action, Some(key.as_str().into()), source, seat);
                return true;
            }
            Delete => {
                let Some(action) = outline.on_delete else {
                    return false;
                };
                let payload = if outline.selection.is_empty() {
                    key_list(std::iter::once(&key))
                } else {
                    key_list(outline.selection.iter())
                };
                tree.emit_trigger(root, action, Some(payload), source, seat);
                return true;
            }
            _ => {}
        }
        let last = list.model.visible().len() - 1;
        let next = match &stroke.key {
            Arrow(direction @ (Left | Right)) => {
                let open = (*direction == Right) != is_rtl(tree, root);
                let children = list.model.children(Some(&key)).unwrap_or_default();
                let row = list.model.row(&key).expect("visible model row");
                if !children.is_empty() && row.expanded != open {
                    return self.change_virtual_expansion(
                        tree,
                        root,
                        key,
                        Some(open),
                        Some(source),
                    );
                }
                let next = if open {
                    children.first()
                } else {
                    row.parent.as_ref()
                };
                next.and_then(|key| list.model.visible_index(key))
            }
            Arrow(Up) => Some(index.saturating_sub(1)),
            Arrow(Down) => Some((index + 1).min(last)),
            Home => Some(0),
            End => Some(last),
            PageUp | PageDown => {
                let (_, page) = list.viewport_range(tree);
                let step = ((page / f64::from(list.options.row_height)).ceil() as usize).max(1);
                Some(if stroke.key == PageUp {
                    index.saturating_sub(step)
                } else {
                    index.saturating_add(step).min(last)
                })
            }
            Character(text) if text == "*" => {
                let parent = list.model.row(&key).and_then(|row| row.parent.as_deref());
                let siblings = list.model.children(parent).unwrap_or_default().to_vec();
                let opened = list.model.expand_many(siblings);
                if !opened.is_empty() {
                    outline.sync_virtual(tree, root, &mut self.targets);
                    outline.publish_expansion(
                        tree,
                        root,
                        opened.into_iter().map(|key| (key, true)),
                        source,
                    );
                }
                return true;
            }
            Character(text) if !text.is_empty() && text.chars().all(|ch| !ch.is_control()) => {
                let labels = list
                    .model
                    .visible()
                    .iter()
                    .enumerate()
                    .filter_map(|(index, key)| Some((index, list.model.row(key)?.label.as_str())));
                list.seats.entry(seat).or_default().typeahead.find(
                    text,
                    tree.input_time(),
                    Some(index),
                    labels,
                )
            }
            _ => return false,
        };
        if let Some(next) = next.filter(|&next| next != index) {
            let next = list.model.visible()[next].clone();
            let op = selection_op(
                false,
                modifiers.shift && !matches!(stroke.key, Character(_)),
            );
            if self.focus_tree_row(tree, surface, root, &next, seat)
                && let Some(Control::Outline(outline)) = self.controls.get_mut(&root)
                && let Some(list) = &mut outline.virtualized
            {
                let changed = list.select(&mut outline.selection, &next, seat, op, &key);
                outline.publish_virtual_selection(tree, root, source, changed);
            }
        }
        true
    }

    /// Scrolls to a visible logical row, realizes it, and moves the given seat's focus.
    pub fn focus_tree_row(
        &mut self,
        tree: &mut UiTree,
        surface: NodeId,
        root: NodeId,
        key: &str,
        seat: SeatId,
    ) -> bool {
        if !self.owns_tree(tree)
            || !tree.can_interact_for_seat(surface, seat, root, Interaction::Pointer)
        {
            return false;
        }
        let Some(Control::Outline(outline)) = self.controls.get_mut(&root) else {
            return false;
        };
        let Some(list) = &mut outline.virtualized else {
            return false;
        };
        let Some(index) = list.model.visible_index(key) else {
            return false;
        };
        list.reveal(tree, index, ScrollAlign::Nearest);
        let requested = list.pending_scroll;
        outline.sync_virtual(tree, root, &mut self.targets);
        if let Some(&row) = outline.rows.get(key)
            && tree.navigate_focus_for_seat(surface, seat, row)
        {
            let list = outline.virtualized.as_mut().expect("virtual tree");
            // A recycled slot may still have its previous bounds until the next layout pass.
            list.pending_scroll = requested;
            list.viewport_range(tree);
            let state = list.seats.entry(seat).or_default();
            state.active = Some(RowKey::new(key));
            state.anchor.get_or_insert_with(|| RowKey::new(key));
            true
        } else {
            false
        }
    }

    pub(in crate::primitives::tree_view) fn activate_virtual_row(
        &mut self,
        tree: &mut UiTree,
        root: NodeId,
        key: RowKey,
        source: ChangeSource,
        multi: bool,
        extend: bool,
    ) -> bool {
        let Some(Control::Outline(outline)) = self.controls.get_mut(&root) else {
            return false;
        };
        let Some(list) = &mut outline.virtualized else {
            return false;
        };
        let seat = tree.event_seat();
        let activate = list.activate_on_click
            || matches!(
                source,
                ChangeSource::Keyboard
                    | ChangeSource::Gamepad
                    | ChangeSource::Programmatic
                    | ChangeSource::Agent
            );
        let changed = list.select(
            &mut outline.selection,
            &key,
            seat,
            selection_op(multi, extend),
            &key,
        );
        outline.publish_virtual_selection(tree, root, source, changed);
        if activate && let Some(action) = outline.on_activate {
            tree.emit_trigger(root, action, Some(key.as_str().into()), source, seat);
        }
        true
    }

    pub(in crate::primitives::tree_view) fn change_virtual_expansion(
        &mut self,
        tree: &mut UiTree,
        root: NodeId,
        key: RowKey,
        open: Option<bool>,
        source: Option<ChangeSource>,
    ) -> bool {
        let Some(Control::Outline(outline)) = self.controls.get_mut(&root) else {
            return false;
        };
        let Some(list) = &mut outline.virtualized else {
            return false;
        };
        let Some(open) = list.set_branch_expanded(&key, open) else {
            return false;
        };
        outline.sync_virtual(tree, root, &mut self.targets);
        if let Some(source) = source {
            outline.publish_expansion(tree, root, [(key, open)], source);
        }
        true
    }

    pub(in crate::primitives) fn tree_drop_allowed(
        &self,
        tree: &UiTree,
        source: Option<NodeId>,
        target: NodeId,
        payload: &DragPayload,
        zone: DropZone,
    ) -> bool {
        if let Some(branch) = self.row_branch(target)
            && self.virtual_trees.contains(&branch.tree)
        {
            return source
                .and_then(|source| self.virtual_drop_target(tree, source, target, payload, zone))
                .is_some();
        }
        let Some(group) = source
            .and_then(|id| self.row_branch(id))
            .map(|branch| branch.parts.group)
        else {
            return true;
        };
        !std::iter::successors(Some(target), |&id| tree.parent(id)).any(|id| id == group)
    }

    fn virtual_drop_target<'tree>(
        &self,
        tree: &'tree UiTree,
        source: NodeId,
        target: NodeId,
        payload: &DragPayload,
        zone: DropZone,
    ) -> Option<(NodeId, &Outline, &'tree str)> {
        let root = self.row_branch(target)?.tree;
        if self.row_branch(source)?.tree != root || !self.owns_tree(tree) {
            return None;
        }
        let outline = self.virtual_outline(root)?;
        let list = outline.virtualized.as_ref()?;
        let target = tree.key(target)?;
        (outline.drag_kind == Some(payload.kind)
            && list.drop_allowed(tree.key(source)?, target, payload, zone))
        .then_some((root, outline, target))
    }

    pub(in crate::primitives) fn virtual_tree_after_input(
        &mut self,
        tree: &mut UiTree,
        event: &InputEvent,
        action_start: usize,
        options: DispatchOptions<'_>,
    ) {
        if self.virtual_trees.is_empty() {
            return;
        }
        if let InputEvent::PointerDown {
            id,
            button: PointerButton::Primary,
            ..
        } = *event
            && let Some(capture) = tree.pointer_capture(id)
            && let Some(branch) = self.row_branch(capture.target)
            && let Some(Control::Outline(outline)) = self.controls.get_mut(&branch.tree)
            && let Some(kind) = outline.drag_kind
            && let Some(list) = &mut outline.virtualized
            && let Some(key) = tree.key(capture.target)
        {
            let payload = list.drag_payload(kind, key, &outline.selection);
            tree.set_drag_source(capture.target, Some(payload));
        }
        if let InputEvent::PointerMove { id, point, .. } = *event
            && tree.drag_session().is_some_and(|drag| drag.pointer() == id)
        {
            for &root in &self.virtual_trees {
                if let Some(Control::Outline(outline)) = self.controls.get_mut(&root)
                    && let Some(list) = &mut outline.virtualized
                    && outline
                        .rows
                        .values()
                        .any(|&row| tree.drag_source_active(row))
                {
                    if list.drag.point.is_none() {
                        list.drag.last_tick = tree.input_time();
                    }
                    list.drag.point = Some((id, point));
                    list.drag.custom_policy =
                        options.hit_filter.is_some() || options.drop_allowed.is_some();
                    list.drag.needs_rehit = false;
                    outline.update_tree_drag_hover(tree, root);
                }
            }
        } else if let InputEvent::PointerLeave { id } | InputEvent::PointerCancel { id } = *event {
            for &root in &self.virtual_trees {
                if let Some(Control::Outline(outline)) = self.controls.get_mut(&root)
                    && let Some(list) = &mut outline.virtualized
                    && list.drag.point.is_some_and(|point| point.0 == id)
                {
                    list.drag = DragHover::default();
                }
            }
        }
        // Resolve the row key while the drop recipient still owns the slot used by core input.
        let drop = tree
            .pending_actions()
            .get(action_start..)
            .unwrap_or_default()
            .iter()
            .find_map(|action| {
                let UiAction::DragDrop {
                    source: Some(source),
                    target,
                    payload,
                    zone,
                    source_kind,
                    ..
                } = action
                else {
                    return None;
                };
                let (root, outline, target) =
                    self.virtual_drop_target(tree, *source, *target, payload, *zone)?;
                let action = outline.on_drop?;
                let list = outline.virtualized.as_ref()?;
                Some((
                    root,
                    action,
                    TreeDrop {
                        sources: list.drop_sources(payload)?,
                        target: target.into(),
                        zone: *zone,
                    },
                    *source_kind,
                ))
            });
        if let Some((root, action, drop, source)) = drop {
            tree.emit_trigger(
                root,
                action,
                Some(drop.into_value()),
                source,
                tree.event_seat(),
            );
        }
        self.prepare_virtual_trees(tree);
    }

    pub(crate) fn prepare_virtual_trees(&mut self, tree: &mut UiTree) {
        self.update_virtual_trees(tree, None);
    }

    pub(crate) fn sync_virtual_trees(
        &mut self,
        tree: &mut UiTree,
        options: DispatchOptions<'_>,
    ) -> bool {
        self.update_virtual_trees(tree, Some(options))
    }

    fn update_virtual_trees(
        &mut self,
        tree: &mut UiTree,
        options: Option<DispatchOptions<'_>>,
    ) -> bool {
        let mut layout_changed = false;
        let mut hover = None;
        for &root in &self.virtual_trees {
            let Some(Control::Outline(outline)) = self.controls.get_mut(&root) else {
                continue;
            };
            let scrolled = outline.scroll_tree_drag(tree, root);
            let rows_changed = outline.sync_virtual(tree, root, &mut self.targets);
            layout_changed |= rows_changed;
            let Some(list) = &mut outline.virtualized else {
                continue;
            };
            if let Some((pointer, point)) = list.drag.point {
                list.drag.needs_rehit |= scrolled || rows_changed;
                if rows_changed {
                    tree.request_anim_frame(root);
                } else if options.is_some() {
                    hover = Some((
                        root,
                        pointer,
                        point,
                        std::mem::take(&mut list.drag.needs_rehit),
                        list.drag.custom_policy,
                    ));
                }
            }
        }
        if let Some((root, pointer, point, needs_rehit, custom_policy)) = hover
            && let Some(options) = options
        {
            let has_policy = options.hit_filter.is_some() || options.drop_allowed.is_some();
            if needs_rehit || has_policy {
                // Each callback is borrowed for a pick. An embedding host can supply
                // the current policies for layout-driven re-picks as well as pointer events.
                let allowed = |tree: &UiTree, source, target, payload: &DragPayload, zone| {
                    (!custom_policy || has_policy)
                        && self.tree_drop_allowed(tree, source, target, payload, zone)
                        && options
                            .drop_allowed
                            .is_none_or(|allow| allow(tree, source, target, payload, zone))
                };
                tree.reconcile_drag_over(
                    tree.interaction_root(root),
                    pointer,
                    point,
                    DispatchOptions {
                        drop_allowed: Some(&allowed),
                        ..options
                    },
                );
            }
            if let Some(Control::Outline(outline)) = self.controls.get_mut(&root)
                && outline.update_tree_drag_hover(tree, root)
            {
                layout_changed |= outline.sync_virtual(tree, root, &mut self.targets);
            }
        }
        layout_changed
    }
}

impl Outline {
    fn publish_virtual_selection(
        &self,
        tree: &mut UiTree,
        root: NodeId,
        source: ChangeSource,
        changed: bool,
    ) {
        if changed {
            self.sync_selected_rows(tree);
            self.publish_selection(tree, root, source);
        }
    }

    fn scroll_tree_drag(&mut self, tree: &mut UiTree, root: NodeId) -> bool {
        let Some(list) = &mut self.virtualized else {
            return false;
        };
        let Some((pointer, point)) = list.drag.point else {
            return false;
        };
        if !tree.drag_session().is_some_and(|drag| {
            drag.pointer() == pointer && drag.payload().effect == DragEffect::Move && drag.is_live()
        }) {
            list.drag = DragHover::default();
            return false;
        }
        let now = tree.input_time();
        let elapsed = (now - list.drag.last_tick).clamp(0.0, 0.05);
        list.drag.last_tick = now;
        let viewport = list.viewport;
        let edge = edge_speed(tree, viewport, point);
        let before = tree.scroll_offset(viewport);
        let limit = tree.scroll_limit(viewport)[1];
        let moving = (edge < 0.0 && before[1] > 0.0) || (edge > 0.0 && before[1] < limit);
        if moving {
            tree.request_anim_frame(root);
        }
        moving
            && elapsed > 0.0
            && tree.set_scroll_offset(viewport, [before[0], before[1] + edge * elapsed as f32])
    }

    fn update_tree_drag_hover(&mut self, tree: &mut UiTree, root: NodeId) -> bool {
        let Some(list) = &mut self.virtualized else {
            return false;
        };
        let Some((pointer, _)) = list.drag.point else {
            return false;
        };
        if !tree.drag_session().is_some_and(|drag| {
            drag.pointer() == pointer && drag.payload().effect == DragEffect::Move && drag.is_live()
        }) {
            list.drag.closed_branch = None;
            return false;
        }
        let now = tree.input_time();
        let closed_branch = tree.drag_over().and_then(|(row, zone)| {
            if zone != DropZone::Inside || tree.parent(row) != Some(list.content) {
                return None;
            }
            let key = tree.key(row)?;
            (list.model.row(key).is_some_and(|row| !row.expanded)
                && list
                    .model
                    .children(Some(key))
                    .is_some_and(|children| !children.is_empty()))
            .then_some(key)
        });
        let mut opened = None;
        match (closed_branch, &list.drag.closed_branch) {
            (Some(key), Some((prior, since))) if key == prior => {
                if now - since >= 0.5
                    && let Some(true) = list.set_branch_expanded(key, Some(true))
                {
                    opened = Some(RowKey::new(key));
                    list.drag.closed_branch = None;
                }
            }
            (Some(key), _) => list.drag.closed_branch = Some((RowKey::new(key), now)),
            (None, _) => list.drag.closed_branch = None,
        }
        if list.drag.closed_branch.is_some() {
            tree.request_anim_frame(root);
        }
        if let Some(key) = opened {
            self.publish_expansion(tree, root, [(key, true)], pointer.source());
            true
        } else {
            false
        }
    }
}

impl VirtualTree {
    fn select(
        &mut self,
        selection: &mut SelectionModel,
        key: &RowKey,
        seat: SeatId,
        op: SelectRow,
        from: &RowKey,
    ) -> bool {
        let state = self.seats.entry(seat).or_default();
        state.active = Some(key.clone());
        if selection.mode == SelectionMode::Multiple {
            match op {
                SelectRow::Toggle => {
                    selection.select(key.clone(), &[], SelectionOp::Toggle);
                    state.anchor = Some(key.clone());
                    return true;
                }
                SelectRow::Range { additive } => {
                    let anchor = state
                        .anchor
                        .as_ref()
                        .filter(|key| self.model.visible_index(key).is_some())
                        .unwrap_or(from);
                    if let Some((a, b)) = self
                        .model
                        .visible_index(anchor)
                        .zip(self.model.visible_index(key))
                    {
                        let range = &self.model.visible()[a.min(b)..=a.max(b)];
                        if additive {
                            if state.anchor.as_ref() != Some(anchor) {
                                state.anchor = Some(anchor.clone());
                            }
                            let mut changed = false;
                            for row in range {
                                if !selection.contains(row) {
                                    selection.select(row.clone(), &[], SelectionOp::Toggle);
                                    changed = true;
                                }
                            }
                            return changed;
                        }
                        let changed = selection.len() != range.len()
                            || range.iter().any(|key| !selection.contains(key));
                        if selection.anchor().is_none() {
                            selection.select(anchor.clone(), &[], SelectionOp::Replace);
                        }
                        selection.extend_to(key.clone(), range.iter().cloned());
                        state.anchor = Some(anchor.clone());
                        return changed;
                    }
                }
                SelectRow::Replace => {}
            }
        }
        let changed = selection.len() != 1 || !selection.contains(key);
        if changed || selection.anchor() != Some(key) {
            selection.select(key.clone(), &[], SelectionOp::Replace);
        }
        state.anchor = Some(key.clone());
        changed
    }

    fn set_branch_expanded(&mut self, key: &str, open: Option<bool>) -> Option<bool> {
        if self.model.children(Some(key))?.is_empty() {
            return None;
        }
        let open = open.unwrap_or(!self.model.row(key)?.expanded);
        self.model.set_expanded(key, open).then_some(open)
    }

    fn drag_payload(
        &mut self,
        kind: DragKindId,
        source: &str,
        selection: &SelectionModel,
    ) -> DragPayload {
        let handle = self.handle(source);
        let mut payload = if selection.contains(source) && selection.len() > 1 {
            let mut payload =
                DragPayload::with_handles(kind, selection.iter().map(|key| self.handle(key)));
            payload.handles.sort_unstable();
            payload
        } else {
            DragPayload::new(kind, handle)
        };
        payload.text = self.model.row(source).map(|row| row.label.clone());
        payload
    }

    fn drop_allowed(
        &self,
        source: &str,
        target: &str,
        payload: &DragPayload,
        zone: DropZone,
    ) -> bool {
        payload.effect == DragEffect::Move
            && self
                .handle_by_key
                .get(source)
                .is_some_and(|handle| payload.handles.binary_search(handle).is_ok())
            && self
                .model
                .row(target)
                .is_some_and(|row| zone != DropZone::Inside || row.accepts_children)
            && !self.model.ancestors(target).any(|key| {
                self.handle_by_key
                    .get(key)
                    .is_some_and(|handle| payload.handles.binary_search(handle).is_ok())
            })
    }

    fn drop_sources(&self, payload: &DragPayload) -> Option<Vec<RowKey>> {
        if let [handle] = payload.handles.as_slice() {
            return Some(vec![self.key_by_handle.get(handle)?.clone()]);
        }
        let selected = payload
            .handles
            .iter()
            .map(|handle| self.key_by_handle.get(handle))
            .collect::<Option<HashSet<_>>>()?;
        Some(
            self.model
                .preorder(|_| true)
                .filter(|&key| selected.contains(key))
                .take(selected.len())
                .cloned()
                .collect(),
        )
    }
}

fn selection_op(multi: bool, extend: bool) -> SelectRow {
    if extend {
        SelectRow::Range { additive: multi }
    } else if multi {
        SelectRow::Toggle
    } else {
        SelectRow::Replace
    }
}

fn edge_speed(tree: &UiTree, viewport: NodeId, point: [f32; 2]) -> f32 {
    let Some(rect) = tree.scroll_viewport_rect(viewport) else {
        return 0.0;
    };
    let Some([x, y]) = tree
        .world_affine(viewport)
        .and_then(|affine| affine.inverse(1e-6))
        .map(|inverse| inverse.point(point))
    else {
        return 0.0;
    };
    if !rect.contains(x, y) || rect.height <= 0.0 {
        return 0.0;
    }
    let edge = (rect.height * 0.25).min(28.0);
    let y = y - rect.y;
    let fraction = if y < edge {
        y / edge - 1.0
    } else if y > rect.height - edge {
        1.0 - (rect.height - y) / edge
    } else {
        0.0
    };
    fraction * 720.0
}
