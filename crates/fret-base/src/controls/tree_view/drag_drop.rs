use std::{sync::Mutex, time::Duration};

use fret_core::{
    TransferDropValidator,
    input::{DragPayload, DragPreview, DropTarget, DropZones, InputDeviceId, PointerSequenceKey},
};

use super::*;

const AUTO_EXPAND: Duration = Duration::from_millis(500);

fn tree_drop_value(keys: &[RowKey], target: &RowKey, zone: DropZone) -> UiValue {
    let zone = match zone {
        DropZone::Inside => "inside",
        DropZone::Before => "before",
        DropZone::After => "after",
    };
    UiValue::Object(Arc::new(
        [
            (
                "sources".into(),
                UiValue::List(keys.iter().map(RowKey::to_value).collect()),
            ),
            ("target".into(), target.to_value()),
            ("zone".into(), UiValue::from(zone)),
        ]
        .into(),
    ))
}

fn external_tree_drop_value(payload: &DragPayload, target: &RowKey, zone: DropZone) -> UiValue {
    let zone = match zone {
        DropZone::Inside => "inside",
        DropZone::Before => "before",
        DropZone::After => "after",
    };
    UiValue::Object(Arc::new(
        [
            ("external".into(), UiValue::Bool(true)),
            ("kind".into(), UiValue::U64(u64::from(payload.kind.0))),
            (
                "handles".into(),
                UiValue::List(payload.handles.iter().copied().map(UiValue::U64).collect()),
            ),
            (
                "text".into(),
                payload
                    .text
                    .as_ref()
                    .map_or(UiValue::Null, |text| UiValue::from(text.as_str())),
            ),
            ("target".into(), target.to_value()),
            ("zone".into(), UiValue::from(zone)),
        ]
        .into(),
    ))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct DropHover {
    target: SlotToken,
    pub(super) node: NodeId,
    pub(super) zone: DropZone,
}

impl DropHover {
    fn expand_key<'a>(
        self,
        model: &Model,
        by_node: &'a FxHashMap<NodeId, RowKey>,
    ) -> Option<&'a RowKey> {
        if self.zone != DropZone::Inside || !model.query.is_empty() {
            return None;
        }
        let key = by_node.get(&self.node)?;
        let entry = model.get(key)?;
        (!entry.row.expanded && !entry.children.is_empty()).then_some(key)
    }
}

#[derive(Debug)]
pub(super) struct RowDrag {
    surface: NodeId,
    contact: PointerContact,
    source: OccupantId,
    token: SlotToken,
    keys: SmallVec<[RowKey; 2]>,
    payload: DragPayload,
    validation: Arc<Mutex<Option<RowDropValidation>>>,
    transfer: Option<PointerSequenceKey>,
    pub(super) hover: Option<DropHover>,
    dwell: Duration,
}

impl RowDrag {
    pub(super) fn is_current(&self, tree: &UiTree, pool: &VirtualRowPool<RowKey>) -> bool {
        let (device, pointer) = self.contact;
        self.source.is_live_in(tree)
            && pool.accepts_slot_token_in(tree, self.token)
            && (self.transfer.is_some() && tree.drag_source_active(self.source.node)
                || tree
                    .pointer_capture_for_device(device, pointer)
                    .is_some_and(|capture| within(tree, capture.target, self.source.node)))
    }

    fn allows(&self, tree: &UiTree, target: NodeId, zone: DropZone) -> bool {
        validate_row_drop(&self.validation, tree, Some(self.source.node), target, zone)
    }
}

#[derive(Debug, Clone, Copy)]
struct DropRow {
    slot: OccupantId,
    item: OccupantId,
}

impl DropRow {
    fn is_eligible(self, tree: &UiTree, canvas: NodeId) -> bool {
        self.slot.is_live_in(tree)
            && self.item.is_live_in(tree)
            && tree.parent(self.slot.node) == Some(canvas)
            && within(tree, self.item.node, self.slot.node)
            && !tree
                .semantic_flags(self.item.node)
                .intersects(SemanticsFlags::HIDDEN | SemanticsFlags::DISABLED)
    }
}

#[derive(Debug)]
struct RowDropValidation {
    source: OccupantId,
    canvas: NodeId,
    members: SmallVec<[DropRow; 2]>,
    targets: FxHashMap<NodeId, (DropRow, bool, bool)>,
}

fn validate_row_drop(
    validation: &Mutex<Option<RowDropValidation>>,
    tree: &UiTree,
    source: Option<NodeId>,
    target: NodeId,
    zone: DropZone,
) -> bool {
    let validation = validation.lock().unwrap_or_else(|error| error.into_inner());
    let Some(validation) = validation.as_ref().filter(|validation| {
        source == Some(validation.source.node) && validation.source.is_live_in(tree)
    }) else {
        return false;
    };
    validation
        .targets
        .get(&target)
        .is_some_and(|&(row, inside, sibling)| {
            (match zone {
                DropZone::Inside => inside,
                DropZone::Before | DropZone::After => sibling,
            }) && row.is_eligible(tree, validation.canvas)
                && validation
                    .members
                    .iter()
                    .all(|row| row.is_eligible(tree, validation.canvas))
        })
}

#[derive(Clone, Copy)]
pub(super) struct TreeDragSample<'a> {
    surface: NodeId,
    device: InputDeviceId,
    event: &'a InputEvent,
}

impl TreeDragSample<'_> {
    fn matches(self, drag: &RowDrag) -> bool {
        self.surface == drag.surface
            && self
                .event
                .pointer_id()
                .is_none_or(|pointer| (self.device, pointer) == drag.contact)
    }
}

impl Rows {
    pub(super) fn register_drag_rows(&mut self, tree: &mut UiTree, model: &Model) {
        if let Some(kind) = self.drag_kind {
            let previous = std::mem::take(&mut self.draggable);
            for (key, parts) in &self.live {
                if model.get(key).is_some_and(|entry| !entry.row.disabled)
                    && let Some(token) = self.pool.slot_token(key)
                {
                    if previous.get(&parts.item) != Some(&token) {
                        let mut payload = DragPayload::new(kind, tree.semantics_id(parts.item));
                        payload.text = key.as_str().map(Into::into);
                        tree.set_drag_source(parts.item, Some(payload));
                        let _ = tree
                            .set_drag_preview(parts.item, Some(DragPreview::subtree(parts.item)));
                    }
                    self.draggable.insert(parts.item, token);
                }
            }
            for node in previous
                .into_keys()
                .filter(|node| !self.draggable.contains_key(node))
            {
                tree.set_drag_source(node, None);
                tree.set_drop_target(node, None);
            }
        }
        self.register_drop_targets(tree, model);
    }

    pub(super) fn register_drop_targets(&self, tree: &mut UiTree, model: &Model) {
        if self.drag_kind.is_none() && self.external_drop_kinds.is_empty() {
            return;
        }
        let mut targets = FxHashSet::default();
        if self.drag_kind.is_some() {
            for drag in &self.drags {
                let validation = self.drop_validation(tree, model, drag);
                if let Some(validation) = &validation {
                    targets.extend(validation.targets.keys().copied());
                }
                *drag
                    .validation
                    .lock()
                    .unwrap_or_else(|error| error.into_inner()) = validation;
            }
        }
        for (key, parts) in &self.live {
            let mut accepts = SmallVec::<[DragKindId; 2]>::new();
            if let Some(kind) = self.drag_kind
                && targets.contains(&parts.item)
            {
                accepts.push(kind);
            }
            if !self.external_drop_kinds.is_empty()
                && model.allows_drop_target(key, DropZone::Inside)
            {
                for &kind in &self.external_drop_kinds {
                    if !accepts.contains(&kind) {
                        accepts.push(kind);
                    }
                }
            }
            let target = (!accepts.is_empty()).then_some(DropTarget {
                accepts,
                zones: DropZones::VerticalInset,
                allow_ui_descendant: false,
            });
            tree.set_drop_target(parts.item, target);
        }
        if model.locked_rows.is_empty() {
            return;
        }
        let rejected: SmallVec<[_; 2]> = tree
            .active_transfer_drags()
            .filter_map(|transfer| {
                let (node, zone) = transfer.over?;
                let key = self.by_node.get(&node)?;
                let allows = self
                    .drags
                    .iter()
                    .find(|drag| drag.transfer == Some(transfer.key))
                    .map_or_else(
                        || model.allows_drop_target(key, zone),
                        |drag| drag.allows(tree, node, zone),
                    );
                (!allows).then_some((transfer.surface, transfer.key))
            })
            .collect();
        for (surface, key) in rejected {
            tree.leave_transfer_drag(surface, key);
        }
    }

    fn drop_validation(
        &self,
        tree: &UiTree,
        model: &Model,
        drag: &RowDrag,
    ) -> Option<RowDropValidation> {
        let row = |key| {
            Some(DropRow {
                slot: self.pool.slot_token(key)?.occupant(),
                item: tree.occupant_id(self.bound_parts(tree, key)?.item)?,
            })
        };
        let mut members = SmallVec::new();
        for key in &drag.keys {
            model.focus_index(key)?;
            if model.locked_rows.contains(key) {
                return None;
            }
            if self.live.contains_key(key) {
                members.push(row(key)?);
            }
        }
        let targets = self
            .live
            .keys()
            .filter_map(|key| {
                model.focus_index(key)?;
                let row = row(key)?;
                let allowed = |zone| drag.keys.iter().all(|from| model.can_drop(from, key, zone));
                let (inside, sibling) = (allowed(DropZone::Inside), allowed(DropZone::Before));
                (inside || sibling).then_some((row.item.node, (row, inside, sibling)))
            })
            .collect();
        Some(RowDropValidation {
            source: drag.source,
            canvas: self.canvas,
            members,
            targets,
        })
    }

    fn drag_for_payload(
        &self,
        tree: &UiTree,
        node: NodeId,
        payload: &DragPayload,
    ) -> Option<&RowDrag> {
        let source = tree.occupant_id(node)?;
        self.drags.iter().find(|drag| {
            drag.source == source
                && payload.transfer_identity().is_none_or(|transfer| {
                    (transfer.key.device, transfer.key.pointer) == drag.contact
                        && drag.transfer.is_none_or(|key| key == transfer.key)
                })
                && drag.payload.kind == payload.kind
                && drag.payload.text == payload.text
                && drag.payload.handles == payload.handles
        })
    }

    pub(super) fn hover_is_current(&self, tree: &UiTree, drag: &RowDrag, hover: DropHover) -> bool {
        tree.active_transfer_drags().any(|transfer| {
            Some(transfer.key) == drag.transfer && transfer.over == Some((hover.node, hover.zone))
        }) && self.by_node.get(&hover.node).is_some_and(|key| {
            self.pool.slot_token(key) == Some(hover.target)
                && drag.allows(tree, hover.node, hover.zone)
        })
    }

    fn drop_hover(&self, tree: &UiTree, drag: &RowDrag) -> Option<DropHover> {
        let (node, zone) = tree
            .active_transfer_drags()
            .find(|transfer| Some(transfer.key) == drag.transfer)?
            .over?;
        let key = self.by_node.get(&node)?;
        let target = self.pool.slot_token(key)?;
        drag.allows(tree, node, zone)
            .then_some(DropHover { target, node, zone })
    }

    fn attach_drop_validator(tree: &mut UiTree, drag: &mut RowDrag) {
        if drag.transfer.is_some() {
            return;
        }
        let key = tree
            .active_transfer_drags()
            .find(|transfer| {
                let handoff = transfer.session.handoff();
                transfer.surface == drag.surface
                    && (handoff.device, handoff.pointer) == drag.contact
                    && handoff.source == drag.source
            })
            .map(|transfer| transfer.key);
        if let Some(key) = key {
            let validation = Arc::clone(&drag.validation);
            let validator: Arc<TransferDropValidator> =
                Arc::new(move |tree, source, target, _, zone| {
                    validate_row_drop(&validation, tree, source, target, zone)
                });
            if tree.set_transfer_drop_validator(key, Some(validator)) {
                drag.transfer = Some(key);
            }
        }
    }

    fn update_drags(
        &mut self,
        tree: &mut UiTree,
        model: &Model,
        sample: Option<TreeDragSample<'_>>,
    ) -> bool {
        let count = self.drags.len();
        let mut changed = false;
        for index in (0..count).rev() {
            let drag = &mut self.drags[index];
            Self::attach_drop_validator(tree, drag);
            let sample = sample.filter(|sample| sample.matches(drag));
            if !drag.is_current(tree, &self.pool)
                || sample.is_some_and(|sample| {
                    matches!(
                        sample.event,
                        InputEvent::PointerUp {
                            button: PointerButton::Primary,
                            ..
                        } | InputEvent::PointerCancel { .. }
                    )
                })
            {
                let drag = self.drags.remove(index);
                changed |= drag.hover.is_some();
                let source = drag.source.node;
                if drag.payload.handles.len() > 1
                    && self.draggable.get(&source) == Some(&drag.token)
                    && !tree.drag_source_active(source)
                    && !self.drags.iter().any(|other| other.source == drag.source)
                {
                    let mut payload =
                        DragPayload::new(drag.payload.kind, tree.semantics_id(source));
                    payload.text = drag.payload.text;
                    tree.set_drag_source(source, Some(payload));
                }
                continue;
            }
            let candidate = self.drop_hover(tree, &self.drags[index]);
            let drag = &mut self.drags[index];
            if drag.hover != candidate {
                drag.hover = candidate;
                drag.dwell = Duration::ZERO;
                changed = true;
            }
        }
        if count != self.drags.len() {
            self.register_drop_targets(tree, model);
        }
        changed
    }
}

impl BaseRuntime {
    /// Replaces this TreeView's host-owned drop locks by logical key. An empty set clears them.
    /// Locked rows remain selectable and navigable. Drops cannot move locked sources or use
    /// a locked target or destination parent. Locks persist across logical model updates.
    /// For external transfers, compose [`Self::tree_view_allows_drop`] into the receiving
    /// surface's drop filter to apply the same zone policy during Core hit testing.
    pub fn set_tree_view_locked_rows(
        &mut self,
        tree: &mut UiTree,
        id: ControlId,
        keys: impl IntoIterator<Item = RowKey>,
    ) -> Result<(), TreeViewError> {
        if self.owner.is_none_or(|owner| owner.0 != tree.id()) {
            return Err(TreeViewError::Unavailable);
        }
        let view = self.tree_view_mut(id).ok_or(TreeViewError::Unavailable)?;
        let locked_rows = keys.into_iter().collect();
        if view.model.locked_rows != locked_rows {
            view.model.locked_rows = locked_rows;
            if let Some(rows) = &view.rows {
                rows.register_drop_targets(tree, &view.model);
            }
            self.update_tree_hover(tree, id, None);
            self.project(tree, id);
        }
        Ok(())
    }

    /// Requests a sibling move using the same logical keys and cycle policy as a pointer drop.
    /// Hosts can bind this intent to gamepad commands without changing directional navigation.
    #[allow(clippy::too_many_arguments)]
    pub fn reorder_tree_item(
        &self,
        tree: &mut UiTree,
        surface: NodeId,
        id: ControlId,
        seat: SeatId,
        direction: NavDirection,
        source: ChangeSource,
    ) -> bool {
        let Some(control) = self.state(id) else {
            return false;
        };
        let Some(view) = self.tree_view(id) else {
            return false;
        };
        if view.rename.is_some()
            || !view.model.query.is_empty()
            || tree.focus_surface(seat) != Some(surface)
            || !tree
                .focused_for_seat(seat)
                .is_some_and(|node| within(tree, node, control.root))
            || !tree.can_interact_for_seat(surface, seat, control.root, Interaction::Activate)
        {
            return false;
        }
        let Some(entry) = view.navigation_entry(tree, control.root, &control.accepted, seat) else {
            return false;
        };
        let keys = view.topology(tree).drag_keys(&entry.key, &view.selection);
        let siblings = entry.parent.map_or(&view.model.roots, |parent| {
            &view.model.entries[parent].children
        });
        let Some(position) = siblings
            .iter()
            .position(|&index| view.model.entries[index].key == entry.key)
        else {
            return false;
        };
        let target = match direction {
            NavDirection::Up => siblings[..position]
                .iter()
                .rev()
                .find_map(|&index| {
                    let entry = &view.model.entries[index];
                    (!entry.row.disabled && !keys.contains(&entry.key)).then_some(&entry.key)
                })
                .map(|target| (target, DropZone::Before)),
            NavDirection::Down => siblings[position + 1..]
                .iter()
                .find_map(|&index| {
                    let entry = &view.model.entries[index];
                    (!entry.row.disabled && !keys.contains(&entry.key)).then_some(&entry.key)
                })
                .map(|target| (target, DropZone::After)),
            _ => None,
        };
        let Some((target, zone)) = target else {
            return false;
        };
        if keys.is_empty()
            || !keys
                .iter()
                .all(|key| view.model.can_drop(key, target, zone))
        {
            return false;
        }
        self.emit_control_action(
            tree,
            id,
            crate::EditOrigin {
                target: control.root,
                surface,
                seat,
                source,
            },
            "drop",
            Some(tree_drop_value(&keys, target, zone)),
        )
        .is_some()
    }

    /// Applies the receiving TreeView's logical cycle and host lock policies to a drop.
    pub fn tree_view_allows_drop(
        &self,
        tree: &UiTree,
        source: Option<NodeId>,
        target: NodeId,
        payload: &DragPayload,
        zone: DropZone,
    ) -> bool {
        let tree_owner = |node| {
            let owner = self.part_owner(node).filter(|owner| owner.part == ITEM)?;
            let view = self.tree_view(owner.control)?;
            (view.rows.as_ref()?.drag_kind == Some(payload.kind)).then_some(owner.control)
        };
        let external_target_owner = |node| {
            let owner = self.part_owner(node).filter(|owner| owner.part == ITEM)?;
            let view = self.tree_view(owner.control)?;
            let rows = view.rows.as_ref()?;
            rows.external_drop_kinds
                .contains(&payload.kind)
                .then_some((owner.control, view))
        };
        let from_view = source.and_then(tree_owner);
        let to_view = tree_owner(target);
        if let Some((source, id)) = source.zip(to_view).filter(|(_, id)| from_view == Some(*id)) {
            let Some(view) = self.tree_view(id) else {
                return false;
            };
            let Some(drag) = view
                .rows
                .as_ref()
                .and_then(|rows| rows.drag_for_payload(tree, source, payload))
            else {
                return false;
            };
            return drag.allows(tree, target, zone);
        }
        if let Some((ext_id, view)) = external_target_owner(target) {
            // Allow external transfer drops (including cross-tree drops when accepted as external).
            if from_view != Some(ext_id) {
                return view
                    .row_typed_key(target)
                    .is_some_and(|key| view.model.allows_drop_target(key, zone));
            }
        }
        from_view.is_none() && to_view.is_none()
    }

    pub(in crate::runtime) fn emit_tree_drop(
        &self,
        tree: &mut UiTree,
        surface: NodeId,
        seat: SeatId,
        action_start: usize,
    ) {
        let Some(action) = tree
            .pending_actions()
            .iter()
            .skip(action_start)
            .find(|action| matches!(action, UiAction::DragDrop { .. }))
        else {
            return;
        };
        let UiAction::DragDrop {
            source,
            target,
            payload,
            zone,
            source_kind,
            ..
        } = action
        else {
            return;
        };
        let source_kind = *source_kind;
        let drop = (|| {
            let owner = self
                .part_owner(*target)
                .filter(|owner| owner.part == ITEM)?;
            let id = owner.control;
            let control = self.state(id)?;
            let view = self.tree_view(id)?;
            if !control.actions.contains_key(&("drop", control.root)) {
                return None;
            }
            let rows = view.rows.as_ref()?;
            let key = view.row_typed_key(*target)?;
            if let Some(source) = *source
                && let Some(drag) = rows.drag_for_payload(tree, source, payload)
            {
                if !drag.allows(tree, *target, *zone) {
                    return None;
                }
                return Some((id, control.root, tree_drop_value(&drag.keys, key, *zone)));
            }
            if rows.external_drop_kinds.contains(&payload.kind)
                && view.model.allows_drop_target(key, *zone)
            {
                return Some((
                    id,
                    control.root,
                    external_tree_drop_value(payload, key, *zone),
                ));
            }
            None
        })();
        if let Some((id, root, value)) = drop {
            self.emit_control_action(
                tree,
                id,
                crate::EditOrigin {
                    target: root,
                    surface,
                    seat,
                    source: source_kind,
                },
                "drop",
                Some(value),
            );
        }
    }

    pub(in crate::runtime) fn sync_tree_spring_loads(&mut self, tree: &mut UiTree, id: ControlId) {
        let Some(control) = self.controls.get_mut(id) else {
            return;
        };
        let Behavior::TreeView(view) = &mut control.behavior else {
            return;
        };
        let Some(rows) = &mut view.rows else {
            return;
        };
        let mut desired = FxHashMap::default();
        if view.model.query.is_empty() {
            for (key, parts) in &rows.live {
                if let Some(entry) = view.model.get(key)
                    && !entry.row.expanded
                    && view.model.allows_drop_target(key, DropZone::Inside)
                    && !entry.children.is_empty()
                    && let Some(token) = rows.pool.slot_token(key)
                {
                    desired.insert(parts.item, token);
                }
            }
        }
        for (&node, &old_token) in &rows.spring_targets {
            if desired.get(&node) != Some(&old_token) {
                self.spring_loads.remove(&node);
                tree.set_spring_load(node, None);
            }
        }
        for (&node, &token) in &desired {
            if rows.spring_targets.get(&node) != Some(&token) {
                self.spring_loads.insert(node, id);
                tree.set_spring_load(node, Some(fret_core::SpringLoad { dwell: AUTO_EXPAND }));
            }
        }
        rows.spring_targets = desired;
    }

    pub(in crate::runtime) fn spring_expand_tree_row(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        id: ControlId,
        event: fret_core::SpringLoadEvent,
    ) {
        if !event.target.is_live_in(tree) {
            return;
        }
        let target_node = event.target.node;
        let over_zone = tree
            .active_transfer_drags()
            .find(|transfer| transfer.session.identity() == event.drag_id)
            .and_then(|transfer| transfer.over);
        if let Some((node, zone)) = over_zone
            && (node != target_node || zone != DropZone::Inside)
        {
            return;
        }
        let key = self.tree_view(id).and_then(|view| {
            if !view.model.query.is_empty()
                || (!view.model.locked_rows.is_empty() && over_zone.is_none())
            {
                return None;
            }
            let rows = view.rows.as_ref()?;
            let key = rows.by_node.get(&target_node)?;
            let entry = view.model.get(key)?;
            (!entry.row.expanded
                && !entry.children.is_empty()
                && view.model.allows_drop_target(key, DropZone::Inside))
            .then(|| key.clone())
        });
        if let Some(key) = key {
            let _ = self.set_tree_row_expanded_by_key(tree, store, id, &key, true);
        }
    }

    pub(super) fn route_tree_hover(&mut self, input: &mut RoutedInput<'_>) {
        let sample = TreeDragSample {
            surface: input.surface,
            device: input.pointer_device,
            event: input.event,
        };
        let affected: SmallVec<[_; 2]> = self
            .tree_views
            .iter()
            .copied()
            .filter(|&id| {
                self.tree_view(id)
                    .and_then(|view| view.rows.as_ref())
                    .is_some_and(|rows| rows.drags.iter().any(|drag| sample.matches(drag)))
            })
            .collect();
        for id in affected {
            if self.update_tree_hover(input.tree, id, Some(sample)) {
                self.project(input.tree, id);
                if let Some(view) = self.tree_view_mut(id) {
                    view.sync_row_drop_zones(input.tree, input.store);
                }
            }
        }
    }

    pub(super) fn arm_tree_drag(
        &mut self,
        tree: &mut UiTree,
        id: ControlId,
        node: NodeId,
        surface: NodeId,
        contact: PointerContact,
    ) {
        let (device, pointer) = contact;
        if !tree
            .pointer_capture_for_device(device, pointer)
            .is_some_and(|capture| within(tree, capture.target, node))
        {
            return;
        }
        let control = &mut self.controls[id];
        let Behavior::TreeView(view) = &mut control.behavior else {
            return;
        };
        let topology = view.topology(tree);
        let Some(rows) = &view.rows else {
            return;
        };
        let (Some(&token), Some(kind), Some(key), Some(source)) = (
            rows.draggable.get(&node),
            rows.drag_kind,
            rows.by_node.get(&node),
            tree.occupant_id(node),
        ) else {
            return;
        };
        if rows
            .drags
            .iter()
            .any(|drag| drag.contact == contact && drag.is_current(tree, &rows.pool))
        {
            return;
        }
        let (keys, payload) =
            if let Some(drag) = rows.drags.iter().find(|drag| drag.source == source) {
                (drag.keys.clone(), drag.payload.clone())
            } else {
                let keys = if tree.drag_source_active(node) {
                    std::iter::once(key.clone()).collect()
                } else {
                    topology.drag_keys(key, &view.selection)
                };
                if keys.is_empty() {
                    return;
                }
                let mut payload = if keys.len() > 1 {
                    DragPayload::with_handles(
                        kind,
                        keys.iter().map(|key| view.model.indices[key] as u64),
                    )
                } else {
                    DragPayload::new(kind, tree.semantics_id(node))
                };
                payload.text = key.as_str().map(Into::into);
                if payload.handles.len() > 1 {
                    tree.set_drag_source(node, Some(payload.clone()));
                }
                (keys, payload)
            };
        let Some(rows) = &mut view.rows else {
            return;
        };
        rows.drags.push(RowDrag {
            surface,
            contact,
            source,
            token,
            keys,
            payload,
            validation: Arc::new(Mutex::new(None)),
            transfer: None,
            hover: None,
            dwell: Duration::ZERO,
        });
        rows.register_drop_targets(tree, &view.model);
        Rows::attach_drop_validator(tree, rows.drags.last_mut().expect("armed row drag"));
    }

    pub(super) fn update_tree_hover(
        &mut self,
        tree: &mut UiTree,
        id: ControlId,
        sample: Option<TreeDragSample<'_>>,
    ) -> bool {
        let Some(view) = self.tree_view_mut(id) else {
            return false;
        };
        let Some(rows) = &mut view.rows else {
            return false;
        };
        let changed = rows.update_drags(tree, &view.model, sample);
        let expanding = rows.drags.iter().any(|drag| {
            drag.hover
                .and_then(|hover| hover.expand_key(&view.model, &rows.by_node))
                .is_some()
        });
        if expanding {
            let root = self.controls[id].root;
            if self.timed.insert(tree, id, root) && changed {
                tree.request_anim_frame(root);
            }
        } else {
            self.timed.remove(&id);
        }
        changed
    }

    pub(in crate::runtime) fn advance_tree_view(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        id: ControlId,
        elapsed: Duration,
    ) {
        if self.update_tree_hover(tree, id, None) {
            self.project(tree, id);
            if let Some(view) = self.tree_view_mut(id) {
                view.sync_row_drop_zones(tree, store);
            }
        }
        let Some(view) = self.tree_view_mut(id) else {
            return;
        };
        let Some(rows) = &mut view.rows else { return };
        let expanded: SmallVec<[_; 2]> = rows
            .drags
            .iter_mut()
            .filter_map(|drag| {
                let key = drag.hover?.expand_key(&view.model, &rows.by_node)?;
                drag.dwell = drag.dwell.saturating_add(elapsed);
                if drag.dwell < AUTO_EXPAND {
                    return None;
                }
                drag.dwell = Duration::ZERO;
                Some(key.clone())
            })
            .collect();
        for key in expanded {
            let _ = self.set_tree_row_expanded_by_key(tree, store, id, &key, true);
        }
    }
}
