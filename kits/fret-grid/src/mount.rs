use std::collections::HashMap;

use fret_base::{
    ControlProjector, ControlledPort, DraftPhase, EditKey, EditOrigin, EditProposal, MountedParts,
    PortMode, WriteOutcome,
};
use fret_core::{
    ChangeReason, ChangeSource, EditPhase, InputEvent, InputResponse, NodeId, RemovalCursor,
    SeatId, SeatSelectionCursor, SeatStamp, TransactionId, TreeId, UiAction, UiTree, UiValue,
    layout::Length,
    semantics::{SemanticActionRequest, SemanticsRole},
};
use fret_data::{
    DataStore,
    patch::{CustomPropSpec, CustomTagSpec, MountDelta, MountedBlueprint},
    schema::{ControlPortSpec, PortKind, PortPhase, PropSpec, PropType},
    value::ValueKind,
};

use crate::{Grid, GridError, GridLayout, GridOptions, PoolChange, RowKey, ScrollAnchor};

const SELECTION: ControlPortSpec = ControlPortSpec {
    phase: PortPhase::Value,
    name: "selection",
    kind: PortKind::Value,
    default_prop: None,
    request_action: Some("select"),
};

/// Compile with this spec for the `data_grid` skin tag and enable `MountOptions::track_changes`.
pub const DATA_GRID_TAG: CustomTagSpec = CustomTagSpec::new(
    "data_grid",
    &[
        prop("tile_width", ValueKind::Length),
        prop("tile_height", ValueKind::Length),
        prop("header_height", ValueKind::Length),
        prop("row_heights", ValueKind::List),
        prop("column_widths", ValueKind::List),
        prop("overscan", ValueKind::I64),
        prop("sticky_headers", ValueKind::Bool),
        prop("anchor_end", ValueKind::Bool),
        prop("multiple", ValueKind::Bool),
    ],
)
.with_properties(&[PropSpec::new("selection", PropType::Any)])
.with_control_metadata(&[SELECTION], &[])
.with_value_events(&[("select", "Value?")]);

const fn prop(name: &'static str, kind: ValueKind) -> CustomPropSpec {
    CustomPropSpec {
        name,
        kind,
        required: false,
    }
}

/// Owns the runtime grids for one tree.
#[derive(Debug, Default)]
pub struct GridMounts {
    entries: HashMap<NodeId, Entry>,
    removals: Option<(TreeId, RemovalCursor)>,
}

#[derive(Debug)]
struct Entry {
    grid: Grid,
    authored_layout: GridLayout,
    authored_options: GridOptions,
    multiple: bool,
    list_port: bool,
    parts: MountedParts,
    selection: ControlledPort,
    pending: Option<PendingSelection>,
    queued: Option<SelectionIntent>,
}

#[derive(Debug)]
struct PendingSelection {
    key: EditKey,
    value: UiValue,
    cursor: SeatSelectionCursor<RowKey>,
}

#[derive(Debug)]
struct SelectionIntent {
    origin: EditOrigin,
    seat: SeatStamp,
    reason: ChangeReason,
    value: UiValue,
    cursor: SeatSelectionCursor<RowKey>,
}

impl Entry {
    fn edit_selection(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        seat: SeatId,
        source: ChangeSource,
        reason: ChangeReason,
        edit: impl FnOnce(&mut Grid, &mut UiTree) -> bool,
    ) -> bool {
        let node = self.parts.root();
        if !self.parts.owns(tree, node) {
            return false;
        }
        let bound = self.selection.port().mode() != PortMode::Local;
        let previous = bound.then(|| {
            self.grid
                .selected()
                .cursor(seat)
                .cloned()
                .unwrap_or_default()
        });
        self.grid.reset_selection_intent();
        let handled = edit(&mut self.grid, tree);
        if let Some(previous) = previous.filter(|_| {
            handled
                && self.grid.selection_intended()
                && (self.grid.selection_changed()
                    || self.pending.is_some()
                    || self.queued.is_some())
        }) {
            let cursor = self
                .grid
                .selected()
                .cursor(seat)
                .cloned()
                .unwrap_or_default();
            self.grid.set_selection_anchor(seat, previous);
            let value = self.grid.selection_value();
            // A single-selection grid can still be bound to a list-valued port.
            // A change in interaction mode must preserve the binding's value shape.
            let value = if self.list_port && !self.multiple {
                UiValue::List(
                    (value != UiValue::Null)
                        .then_some(value)
                        .into_iter()
                        .collect(),
                )
            } else {
                value
            };
            self.queued = Some(SelectionIntent {
                origin: EditOrigin {
                    target: node,
                    surface: tree.interaction_root(node),
                    seat,
                    source,
                },
                seat: tree.seat_stamp(seat),
                reason,
                value,
                cursor,
            });
            self.read_selection(tree);
        } else if handled {
            self.grid.publish_selection(tree, node);
        }
        self.flush_selection_intent(tree, store);
        handled
    }

    fn flush_selection_intent(&mut self, tree: &mut UiTree, store: &mut DataStore) -> bool {
        if self.selection.edit_key().is_some() {
            return false;
        }
        let Some(SelectionIntent {
            origin,
            seat,
            reason,
            value,
            cursor,
        }) = self.queued.take()
        else {
            return false;
        };
        if !self.parts.owns(tree, origin.target) || !tree.is_seat_stamp_live(seat) {
            return false;
        }
        if self.grid.selection_matches(&value) {
            self.grid
                .settle_selection_cursor(tree, origin.seat, cursor, &value);
            self.grid.publish_selection(tree, self.parts.root());
            return false;
        }
        let Some(key) = self.selection.commit_once(
            tree,
            store,
            &self.parts,
            origin,
            EditProposal::absolute(value.clone(), EditPhase::Commit, reason),
        ) else {
            return false;
        };
        self.pending = Some(PendingSelection { key, value, cursor });
        self.read_selection(tree);
        true
    }

    fn sync_selection(
        &mut self,
        tree: &mut UiTree,
        store: &DataStore,
        mounted: &MountedBlueprint,
        delta: &MountDelta,
    ) {
        let projector = ControlProjector::with_channel(tree, "fret.grid");
        let previous_port = self.queued.is_some().then(|| self.selection.port().clone());
        let rebound = self.parts.sync(tree, mounted, delta, &projector);
        if !self.selection.sync(tree, store, mounted, &self.parts) {
            return;
        }
        if rebound || previous_port.is_some_and(|previous| previous != *self.selection.port()) {
            self.queued = None;
        }
        let bound = self.selection.port().mode() != PortMode::Local;
        self.grid.configure_selection(self.multiple, bound);
        if bound {
            self.read_selection(tree);
        } else {
            self.pending = None;
            self.queued = None;
            self.grid.publish_selection(tree, self.parts.root());
        }
    }

    fn read_selection(&mut self, tree: &mut UiTree) {
        let rejected = self.selection.issue().is_some()
            && (self.selection.port().mode() == PortMode::Controlled
                || self.selection.draft_phase() == Some(DraftPhase::Editing));
        if rejected {
            self.pending = None;
            self.selection.cancel(tree, ChangeReason::External, true);
        }
        let value = self.selection.view().accepted;
        self.grid.read_selection(value);
        if let Some(pending) = self
            .pending
            .take_if(|pending| self.selection.edit_key() != Some(pending.key))
        {
            self.grid.settle_selection_cursor(
                tree,
                pending.key.seat,
                pending.cursor,
                &pending.value,
            );
        }
        self.grid.publish_selection(tree, self.parts.root());
    }
}

impl GridMounts {
    pub fn get(&self, node: NodeId) -> Option<&Grid> {
        self.entries.get(&node).map(|entry| &entry.grid)
    }

    pub fn get_mut(&mut self, node: NodeId) -> Option<&mut Grid> {
        self.entries.get_mut(&node).map(|entry| &mut entry.grid)
    }

    /// Routes grid input after Core dispatch. An omitted selection is local. A one-way
    /// selection proposes a `select` request with the proposed key or list.
    /// A two-way selection uses only its write route.
    pub fn handle_selection_input(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        node: NodeId,
        event: &InputEvent,
        response: &mut InputResponse,
    ) -> bool {
        let Some(entry) = self.entries.get_mut(&node) else {
            return false;
        };
        let reason = match event {
            InputEvent::KeyDown { .. } | InputEvent::Navigate { .. } => ChangeReason::StepKey,
            _ => ChangeReason::TriggerToggle,
        };
        let source = tree.active_input_device_for_seat(response.seat).source();
        entry.edit_selection(tree, store, response.seat, source, reason, |grid, tree| {
            grid.route_selection_input(tree, event, response)
        })
    }

    /// Routes a live pooled item's native activation through the mounted selection port.
    pub fn handle_selection_action(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        surface: NodeId,
        node: NodeId,
        request: SemanticActionRequest,
    ) -> bool {
        self.entries.get_mut(&node).is_some_and(|entry| {
            entry.edit_selection(
                tree,
                store,
                SeatId::PRIMARY,
                ChangeSource::Programmatic,
                ChangeReason::TriggerToggle,
                |grid, tree| grid.route_selection_action(tree, surface, request),
            )
        })
    }

    /// Commits a content-space marquee through the mounted selection port.
    pub fn select_marquee(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        node: NodeId,
        start: [f64; 2],
        end: [f64; 2],
        additive: bool,
    ) -> bool {
        let seat = SeatId::PRIMARY;
        let source = tree.active_input_device_for_seat(seat).source();
        self.entries.get_mut(&node).is_some_and(|entry| {
            entry.edit_selection(
                tree,
                store,
                seat,
                source,
                ChangeReason::TriggerToggle,
                |grid, tree| grid.commit_marquee(Some(tree), seat, start, end, additive),
            )
        })
    }

    /// Looks up the pending selection proposal behind a dispatched request or host write.
    pub fn selection_edit_key(&self, action: &UiAction) -> Option<EditKey> {
        let (node, seat, tx) = match *action {
            UiAction::SetPath {
                source, seat, tx, ..
            }
            | UiAction::Trigger {
                source, seat, tx, ..
            } => (source, seat, tx),
            _ => return None,
        };
        let key = self.entries.get(&node)?.pending.as_ref()?.key;
        (key.seat == seat && TransactionId(key.tx) == tx).then_some(key)
    }

    /// Settles a selection using the host's canonical readback or rejection.
    /// Call [`Self::flush_selection_intent`] with the live store to submit any queued selection.
    pub fn acknowledge_selection_write(
        &mut self,
        tree: &mut UiTree,
        node: NodeId,
        key: EditKey,
        outcome: WriteOutcome,
    ) -> bool {
        let Some(entry) = self.entries.get_mut(&node) else {
            return false;
        };
        let Some(pending) = entry.pending.as_ref().filter(|pending| pending.key == key) else {
            return false;
        };
        if matches!(&outcome,
            WriteOutcome::Accepted { canonical: value, .. }
                | WriteOutcome::Conflict { current: value, .. }
                if !entry.grid.valid_selection_value(value, matches!(pending.value, UiValue::List(_)))
        ) {
            return false;
        }
        let accepted = matches!(outcome, WriteOutcome::Accepted { .. });
        if !entry.selection.acknowledge_write(tree, key, outcome) {
            return false;
        }
        if !accepted {
            entry.pending = None;
            entry
                .selection
                .cancel(tree, ChangeReason::Programmatic, true);
        }
        entry.read_selection(tree);
        true
    }

    /// Settles a host receipt and immediately submits any newer selection intent.
    pub fn acknowledge_selection_write_with_store(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        node: NodeId,
        key: EditKey,
        outcome: WriteOutcome,
    ) -> bool {
        if !self.acknowledge_selection_write(tree, node, key, outcome) {
            return false;
        }
        self.flush_selection_intent(tree, store, node);
        true
    }

    /// Submits the latest queued selection once an in-flight receipt has settled.
    /// Use this after the read-only [`Self::apply_delta`] or a host receipt.
    pub fn flush_selection_intent(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        node: NodeId,
    ) -> bool {
        self.entries
            .get_mut(&node)
            .is_some_and(|entry| entry.flush_selection_intent(tree, store))
    }

    /// Applies a source `DragEnd` between grid roots. Pass the same root for a local reorder.
    pub fn apply_drop(
        &mut self,
        tree: &UiTree,
        origin: NodeId,
        destination: NodeId,
        action: &UiAction,
    ) -> Result<bool, GridError> {
        if origin == destination {
            return self
                .get_mut(destination)
                .map_or(Ok(false), |grid| grid.apply_drop(tree, action, None));
        }
        let [Some(origin), Some(destination)] =
            self.entries.get_disjoint_mut([&origin, &destination])
        else {
            return Ok(false);
        };
        destination
            .grid
            .apply_drop(tree, action, Some(&mut origin.grid))
    }

    /// Applies a shared delta after a mount, patch, or binding flush. Pass `None` for the
    /// final delta from `unmount`. Invalid runtime props leave the previous grid in effect.
    /// `on_remove` receives each retired slot before deletion if it is still in the tree.
    /// Use [`Self::apply_delta_with_store`] to also submit intents unblocked by a settlement.
    pub fn apply_delta(
        &mut self,
        tree: &mut UiTree,
        store: &DataStore,
        mounted: Option<&MountedBlueprint>,
        delta: &MountDelta,
        mut on_remove: impl FnMut(&UiTree, NodeId),
    ) -> Vec<(NodeId, GridError)> {
        if self
            .removals
            .as_ref()
            .is_some_and(|(owner, _)| *owner != tree.id())
        {
            return Vec::new();
        }
        for &node in &delta.removed {
            self.remove(tree, node, &mut on_remove);
        }
        self.prune(tree, &mut on_remove);
        tree.reset_interactive_subtrees(
            delta
                .sessions_reset
                .iter()
                .filter_map(|&node| self.get(node))
                .flat_map(Grid::slot_nodes),
        );
        for &node in &delta.sessions_reset {
            if let Some(entry) = self.entries.get_mut(&node) {
                entry.grid.reset_sessions(tree);
                entry
                    .selection
                    .cancel(tree, ChangeReason::Programmatic, true);
                entry.pending = None;
                entry.queued = None;
            }
        }
        let mut errors = Vec::new();
        let Some(mounted) = mounted else {
            return errors;
        };
        for &node in delta.spawned.iter().chain(&delta.props_changed) {
            if tree.kind(node).is_none() {
                continue;
            }
            if mounted.tag(node) == Some(DATA_GRID_TAG.tag) {
                if let Err(error) = self.update(tree, store, mounted, delta, node) {
                    errors.push((node, error));
                }
            } else {
                if let Some(grid) = self.get_mut(node)
                    && mounted
                        .active_prop(store, node, "role")
                        .is_some_and(|value| {
                            value.as_str().and_then(SemanticsRole::from_name)
                                == Some(SemanticsRole::ListBox)
                        })
                {
                    grid.preserve_collection_role(node);
                }
                self.remove(tree, node, &mut on_remove);
            }
        }
        for &node in &delta.sessions_reset {
            if let Some(entry) = self.entries.get_mut(&node)
                && !delta.spawned.contains(&node)
                && !delta.props_changed.contains(&node)
            {
                entry.sync_selection(tree, store, mounted, delta);
            }
        }
        for (&node, entry) in &mut self.entries {
            if entry.pending.is_some()
                && !delta.spawned.contains(&node)
                && !delta.props_changed.contains(&node)
                && !delta.sessions_reset.contains(&node)
                && mounted.tag(node) == Some(DATA_GRID_TAG.tag)
            {
                entry.sync_selection(tree, store, mounted, delta);
            }
        }
        errors
    }

    /// Observes store settlements and submits the latest intent for each available selection port.
    pub fn apply_delta_with_store(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        mounted: Option<&MountedBlueprint>,
        delta: &MountDelta,
        on_remove: impl FnMut(&UiTree, NodeId),
    ) -> Vec<(NodeId, GridError)> {
        let errors = self.apply_delta(tree, store, mounted, delta, on_remove);
        if mounted.is_some() {
            for entry in self.entries.values_mut() {
                entry.flush_selection_intent(tree, store);
            }
        }
        errors
    }

    /// Discards grids whose roots were removed directly from the tree, even without a mount delta.
    pub fn prune(&mut self, tree: &mut UiTree, mut on_remove: impl FnMut(&UiTree, NodeId)) {
        let Some((owner, cursor)) = &mut self.removals else {
            return;
        };
        if *owner != tree.id() {
            return;
        }
        let removed: Vec<_> = match tree.drain_removals(cursor) {
            Ok(removed) => removed
                .filter(|root| self.entries.contains_key(root))
                .collect(),
            Err(_) => self
                .entries
                .keys()
                .copied()
                .filter(|&root| tree.kind(root).is_none())
                .collect(),
        };
        for root in removed {
            self.remove(tree, root, &mut on_remove);
        }
    }

    fn update(
        &mut self,
        tree: &mut UiTree,
        store: &DataStore,
        mounted: &MountedBlueprint,
        delta: &MountDelta,
        node: NodeId,
    ) -> Result<(), GridError> {
        let (layout, options, multiple) = read_props(store, mounted, node)?;
        let list_port = multiple
            || matches!(
                mounted.active_prop(store, node, SELECTION.name),
                Some(UiValue::List(_))
            );
        if let Some(entry) = self.entries.get_mut(&node) {
            let previous_options = entry.grid.options();
            let mut runtime_options = previous_options;
            if entry.authored_options.overscan != options.overscan {
                runtime_options.overscan = options.overscan;
            }
            if entry.authored_options.sticky_headers != options.sticky_headers {
                runtime_options.sticky_headers = options.sticky_headers;
            }
            if entry.authored_options.anchors[1] != options.anchors[1] {
                runtime_options.anchors[1] = options.anchors[1];
            }
            entry.grid.set_options(runtime_options);
            if let Err(error) = entry
                .grid
                .update_authored_layout(&entry.authored_layout, &layout)
            {
                entry.grid.set_options(previous_options);
                return Err(error);
            }
            if entry.authored_layout != layout || entry.authored_options != options {
                entry.grid.invalidate_content();
            }
            entry.authored_layout = layout;
            entry.authored_options = options;
            if entry.multiple != multiple || entry.list_port != list_port {
                entry
                    .selection
                    .cancel(tree, ChangeReason::Programmatic, true);
                entry.pending = None;
                entry.queued = None;
            }
            entry.list_port = list_port;
            entry.multiple = multiple;
            entry.sync_selection(tree, store, mounted, delta);
        } else {
            let mut grid = Grid::new(layout.clone())?;
            grid.set_options(options);
            let mut entry = Entry {
                grid,
                authored_layout: layout,
                authored_options: options,
                multiple,
                list_port,
                parts: MountedParts::new(tree, mounted, node, &DATA_GRID_TAG),
                selection: ControlledPort::new(node, SELECTION, UiValue::Null),
                pending: None,
                queued: None,
            };
            entry.sync_selection(tree, store, mounted, delta);
            self.removals
                .get_or_insert_with(|| (tree.id(), tree.removal_cursor()));
            self.entries.insert(node, entry);
        }
        Ok(())
    }

    fn remove(
        &mut self,
        tree: &mut UiTree,
        node: NodeId,
        on_remove: &mut impl FnMut(&UiTree, NodeId),
    ) {
        if let Some(mut entry) = self.entries.remove(&node) {
            entry.selection.unmount(tree);
            detach(tree, &mut entry.grid, on_remove);
            if self.entries.is_empty() {
                self.removals = None;
            }
        }
    }
}

fn detach(tree: &mut UiTree, grid: &mut Grid, on_remove: &mut impl FnMut(&UiTree, NodeId)) {
    grid.detach_nodes(tree, |tree, change| {
        if let PoolChange::Remove { node, .. } = change {
            on_remove(tree, node);
        }
    });
}

fn read_props(
    store: &DataStore,
    mounted: &MountedBlueprint,
    node: NodeId,
) -> Result<(GridLayout, GridOptions, bool), GridError> {
    let read = |name| mounted.active_prop(store, node, name);
    let tile_size = |name| {
        positive_size(&read(name).ok_or(GridError::InvalidProp(name))?)
            .ok_or(GridError::InvalidProp(name))
    };
    let bands = |name| read(name).filter(|value| *value != UiValue::Null);
    let layout = match (bands("row_heights"), bands("column_widths")) {
        (None, None) => {
            let tile_height = tile_size("tile_height")?;
            GridLayout::Responsive {
                tile_width: tile_size("tile_width")?,
                tile_height,
                header_height: read("header_height").map_or(Ok(tile_height), |value| {
                    positive_size(&value).ok_or(GridError::InvalidProp("header_height"))
                })?,
            }
        }
        (rows, columns) => GridLayout::Matrix {
            row_heights: size_list(rows, "row_heights")?,
            column_widths: size_list(columns, "column_widths")?,
        },
    };
    let bool_prop = |name, default| match read(name) {
        None => Ok(default),
        Some(UiValue::Bool(value)) => Ok(value),
        _ => Err(GridError::InvalidProp(name)),
    };
    let mut options = GridOptions::default();
    options.overscan = match read("overscan") {
        Some(UiValue::I64(value)) => {
            usize::try_from(value).map_err(|_| GridError::InvalidProp("overscan"))?
        }
        Some(UiValue::U64(value)) => {
            usize::try_from(value).map_err(|_| GridError::InvalidProp("overscan"))?
        }
        None => options.overscan,
        _ => return Err(GridError::InvalidProp("overscan")),
    };
    options.sticky_headers = bool_prop("sticky_headers", options.sticky_headers)?;
    if bool_prop("anchor_end", false)? {
        options.anchors[1] = ScrollAnchor::End;
    }
    Ok((layout, options, bool_prop("multiple", false)?))
}

fn size_list(value: Option<UiValue>, name: &'static str) -> Result<Vec<f64>, GridError> {
    let Some(UiValue::List(sizes)) = value else {
        return Err(GridError::InvalidProp(name));
    };
    sizes
        .iter()
        .map(|size| positive_size(size).ok_or(GridError::InvalidProp(name)))
        .collect()
}

fn positive_size(value: &UiValue) -> Option<f64> {
    let size = match value {
        UiValue::I64(size) => *size as f64,
        UiValue::U64(size) => *size as f64,
        UiValue::F64(size) => *size,
        UiValue::Length(Length::Px(size)) => f64::from(*size),
        _ => return None,
    };
    (size > 0.0 && size.is_finite()).then_some(size)
}
