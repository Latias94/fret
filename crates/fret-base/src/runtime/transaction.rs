use fret_core::{
    ChangeSource, EditMode, EditPhase, NodeId, SeatId, TransactionId, UiAction, UiTree,
    input::CueTrigger,
};
use fret_data::{BlueprintError, DataStore, PathId, UiValue, patch::MountedBlueprint};
use smallvec::SmallVec;

use super::{BaseRuntime, ControlState};
use crate::{
    ControlId, ControlKind, DraftPhase, EditKey, LocalSlotId, PortDelta, PortMode, ValuePort,
    WriteIssue, WriteOutcome, WriteRejection,
    controls::Behavior,
    port::WriteRoute,
    registry::INPUT,
    write::{Draft, InFlightWrite},
};

/// Drives one control's retained value and its entries in the sparse write queue.
struct ControlledPort<'a> {
    id: ControlId,
    control: &'a mut ControlState,
    writes: &'a mut SmallVec<[InFlightWrite; 4]>,
}

enum Observation {
    Unchanged,
    External {
        value: UiValue,
        revision: u64,
    },
    Accepted {
        key: EditKey,
        value: UiValue,
        revision: u64,
    },
}

enum Submission {
    Accepted { value: UiValue, revision: u64 },
    Rejected(WriteRejection),
    Pending,
}

impl ControlledPort<'_> {
    fn begin(
        &mut self,
        tree: &UiTree,
        target: NodeId,
        surface: NodeId,
        seat: SeatId,
        source: ChangeSource,
    ) -> Option<EditKey> {
        if let Some(draft) = &self.control.draft {
            return (draft.key.seat == seat && draft.phase == DraftPhase::Editing)
                .then_some(draft.key);
        }
        let key = EditKey {
            control: self.id,
            generation: self.control.generation,
            seat,
            tx: TransactionId::allocate().0,
        };
        let value = self.control.accepted.clone();
        self.control.draft = Some(Draft {
            key,
            target,
            control_identity: tree.semantics_id(self.control.root),
            target_identity: tree.semantics_id(target),
            surface: tree.surface_origin(surface),
            source,
            mode: EditMode::Absolute(value.clone()),
            value,
            phase: DraftPhase::Editing,
            text: None,
            scrub: None,
            host_target: None,
        });
        Some(key)
    }

    fn emit_begin(&mut self, tree: &mut UiTree, store: &DataStore, path: PathId, relative: bool) {
        let Some(draft) = self.control.draft.as_mut() else {
            return;
        };
        if draft.host_target.is_some() || draft.phase != DraftPhase::Editing {
            return;
        }
        let target = store
            .vector_projection(path)
            .map_or((path, None), |(path, channel)| (path, Some(channel)));
        draft.host_target = Some(target);
        let mode = if relative {
            EditMode::RelativeDelta(0.0)
        } else {
            EditMode::Absolute(self.control.accepted.clone())
        };
        tree.emit_action(path_action(
            self.control.root,
            target,
            draft,
            mode,
            EditPhase::Begin,
        ));
    }

    fn submit(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        route: WriteRoute,
        frame: u64,
    ) -> Option<(EditKey, Submission)> {
        let draft = self.control.draft.as_ref()?;
        if draft.phase != DraftPhase::Editing
            || !draft.matches_nodes(tree, self.control.root)
            || !self.control.writable()
            || self.control.port.is_secret(store)
            || !self.control.behavior.accepts(&draft.value)
            || self
                .control
                .part(INPUT)
                .is_some_and(|node| tree.marked_range_utf16(node).is_some())
        {
            return None;
        }
        let key = draft.key;
        let value = draft.value.clone();
        let action = match route {
            WriteRoute::Local => {
                let revision = self.control.revision.wrapping_add(1);
                return Some((key, Submission::Accepted { value, revision }));
            }
            WriteRoute::LocalPath(path) => {
                let result = store.commit_local_value(path, value.clone()).map_or_else(
                    || {
                        Submission::Rejected(WriteRejection {
                            code: "local-write".into(),
                            message: "The local path rejected this value".into(),
                        })
                    },
                    |revision| Submission::Accepted { value, revision },
                );
                return Some((key, result));
            }
            WriteRoute::HostPath(path) => {
                self.emit_begin(tree, store, path, false);
                let draft = self.control.draft.as_ref()?;
                path_action(
                    self.control.root,
                    draft.host_target?,
                    draft,
                    draft.mode.clone(),
                    EditPhase::Commit,
                )
            }
            WriteRoute::Request(action) => UiAction::Trigger {
                source: self.control.root,
                action,
                payload: Some(value.clone()),
                source_kind: draft.source,
                seat: key.seat,
                surface: draft.surface,
                tx: TransactionId(key.tx),
                point: None,
                command_context: None,
            },
        };
        self.control.draft.as_mut()?.phase = DraftPhase::Settling;
        self.control.issue = None;
        self.writes.push(InFlightWrite {
            key,
            expected: value,
            submitted_frame: frame,
            acknowledged_revision: None,
        });
        tree.emit_action(action);
        tree.request_anim_frame(self.control.root);
        Some((key, Submission::Pending))
    }

    fn observe(&mut self, value: UiValue, revision: Option<u64>, reset: bool) -> Observation {
        let control = &mut *self.control;
        if !reset && control.observed == value && control.observed_revision == revision {
            return Observation::Unchanged;
        }
        let previous = std::mem::replace(&mut control.observed, value.clone());
        control.observed_revision = revision;
        if reset {
            return Observation::External {
                value,
                revision: revision.unwrap_or_default(),
            };
        }

        let already_accepted = control.accepted == value;
        let mut echo = false;
        let mut superseded = false;
        self.writes.retain(|write| {
            let Some(acknowledged) = write
                .acknowledged_revision
                .filter(|_| write.key.control == self.id)
            else {
                return true;
            };
            let matches = write.expected == value
                && (already_accepted || revision.is_none_or(|actual| actual == acknowledged));
            let passed = revision.is_some_and(|actual| actual >= acknowledged);
            echo |= matches;
            superseded |= passed;
            !matches && !passed
        });
        if echo || already_accepted || previous == value && !superseded {
            return Observation::Unchanged;
        }

        let revision = revision.unwrap_or_else(|| control.revision.wrapping_add(1));
        if let Some(key) = control.edit_key() {
            let matching_proposal = self.writes.iter().any(|write| {
                write.key == key && write.acknowledged_revision.is_none() && write.expected == value
            });
            if matching_proposal {
                // A request port can be acknowledged by its matching readback. A host binding
                // uses a typed receipt so a store write alone cannot complete the transaction.
                return if control.port.mode() == PortMode::Controlled {
                    Observation::Accepted {
                        key,
                        value,
                        revision,
                    }
                } else {
                    Observation::Unchanged
                };
            }
            control.issue = Some(WriteIssue::Conflict {
                current: value.clone(),
                revision,
            });
        }
        Observation::External { value, revision }
    }

    fn pending(&self, tree: &UiTree, key: EditKey) -> bool {
        self.control.draft.as_ref().is_some_and(|draft| {
            draft.key == key
                && draft.phase != DraftPhase::Editing
                && draft.matches_nodes(tree, self.control.root)
        }) && self
            .writes
            .iter()
            .any(|write| write.key == key && write.acknowledged_revision.is_none())
    }

    fn accept(
        &mut self,
        tree: &UiTree,
        key: EditKey,
        value: &UiValue,
        revision: u64,
        readback: bool,
    ) -> Option<ChangeSource> {
        let draft = self
            .control
            .draft
            .take_if(|draft| draft.key == key && draft.matches_nodes(tree, self.control.root))?;
        self.writes.retain(|write| write.key != key);
        self.control.issue = None;
        if readback {
            let earlier_readback = self
                .writes
                .iter()
                .any(|write| write.key.control == self.id && write.acknowledged_revision.is_some());
            if self.control.observed != *value
                || earlier_readback && self.control.observed_revision != Some(revision)
            {
                self.writes.push(InFlightWrite {
                    key,
                    expected: value.clone(),
                    submitted_frame: 0,
                    acknowledged_revision: Some(revision),
                });
            }
        }
        Some(draft.source)
    }

    fn reject(&mut self, key: EditKey, issue: WriteIssue) {
        self.writes.retain(|write| write.key != key);
        if let Some(draft) = self.control.draft.as_mut()
            && draft.phase != DraftPhase::Editing
        {
            draft.reopen();
        }
        self.control.issue = Some(issue);
    }

    fn cancel(&mut self, invalidate: bool) -> Option<Draft> {
        if invalidate {
            self.control.generation = self.control.generation.wrapping_add(1);
            self.writes.retain(|write| write.key.control != self.id);
        }
        let draft = self.control.draft.take()?;
        self.control.issue = None;
        self.writes.retain(|write| write.key != draft.key);
        Some(draft)
    }
}

impl BaseRuntime {
    fn controlled_port(&mut self, id: ControlId) -> Option<ControlledPort<'_>> {
        Some(ControlledPort {
            id,
            control: self.controls.get_mut(id)?,
            writes: &mut self.in_flight_writes,
        })
    }

    pub(super) fn sync_port(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        mount: &MountedBlueprint,
        id: ControlId,
    ) {
        let Some(spec) = self.controls[id].spec.value_port() else {
            return;
        };
        let editor_changed = self.configure_text_field(tree, mount, id);
        let control = &self.controls[id];
        let root = control.root;
        let unbound_field =
            control.spec.kind == ControlKind::Field && self.text_field_input(id).is_none();
        if unbound_field && !editor_changed {
            return;
        }
        let next = if unbound_field {
            ValuePort::Local(LocalSlotId(id))
        } else {
            ValuePort::resolve(mount, root, id, spec)
        };
        let initial = !control.initialized;
        let port_changed = control.port != next;
        let changed = initial || port_changed || editor_changed;
        if port_changed && !initial {
            let previous = &control.port;
            let delta = if previous.mode() == next.mode() {
                PortDelta::PathChanged {
                    control: id,
                    port: spec.name,
                    previous: previous.clone(),
                    current: next.clone(),
                }
            } else {
                PortDelta::ModeChanged {
                    control: id,
                    port: spec.name,
                    previous: previous.mode(),
                    current: next.mode(),
                }
            };
            self.delta.ports.push(delta);
        }
        if changed && !initial {
            self.cancel(tree, id, true);
        }
        let revision = next.revision(store);
        let secret = next.is_secret(store);
        if secret && !self.controls[id].secret {
            if !changed || initial {
                self.cancel(tree, id, true);
            }
            if let Some(input) = self.controls[id].part(INPUT) {
                let _ = tree.cancel_text_editing(input);
            }
        }
        let control = &mut self.controls[id];
        control.port = next;
        control.initialized = true;
        let privacy_changed = std::mem::replace(&mut control.secret, secret) != secret;
        let value = if secret || unbound_field {
            UiValue::Null
        } else if matches!(control.port, ValuePort::Local(_)) {
            if !changed {
                return;
            }
            spec.default_prop
                .and_then(|name| mount.active_prop(store, root, name))
                .unwrap_or_else(|| control.behavior.default_value())
        } else if control.port.writes_locally(store) {
            control
                .port
                .read_path()
                .and_then(|path| store.public_value(path))
                .cloned()
                .unwrap_or_default()
        } else {
            mount
                .active_prop(store, root, spec.name)
                .unwrap_or_default()
        };
        match self.controlled_port(id).expect("attached control").observe(
            value,
            revision,
            changed || privacy_changed,
        ) {
            Observation::Unchanged => {}
            Observation::External { value, revision } => {
                self.publish_value(id, value, revision, ChangeSource::Programmatic);
            }
            Observation::Accepted {
                key,
                value,
                revision,
            } => {
                self.accept(tree, store, key, value, revision, false);
            }
        }
    }

    pub(super) fn begin(
        &mut self,
        tree: &UiTree,
        id: ControlId,
        target: NodeId,
        surface: NodeId,
        seat: SeatId,
        source: ChangeSource,
    ) -> Option<EditKey> {
        let key = self
            .controlled_port(id)?
            .begin(tree, target, surface, seat, source)?;
        self.active_edits.insert(id);
        Some(key)
    }

    pub(super) fn start_host_edit(
        &mut self,
        tree: &mut UiTree,
        store: &DataStore,
        id: ControlId,
        relative: bool,
    ) {
        if let Some(WriteRoute::HostPath(path)) = self.controls[id]
            .port
            .write_route(store, self.transactional_row_source)
            && let Some(mut port) = self.controlled_port(id)
        {
            port.emit_begin(tree, store, path, relative);
        }
    }

    pub(super) fn submit(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        id: ControlId,
    ) -> Option<EditKey> {
        let route = self
            .controls
            .get(id)?
            .port
            .write_route(store, self.transactional_row_source)?;
        let frame = self.frame;
        let (key, submission) = self
            .controlled_port(id)?
            .submit(tree, store, route, frame)?;
        match submission {
            Submission::Accepted { value, revision } => {
                self.accept(
                    tree,
                    store,
                    key,
                    value,
                    revision,
                    matches!(route, WriteRoute::LocalPath(_)),
                );
            }
            Submission::Rejected(rejection) => {
                self.reject(tree, key, WriteIssue::Rejected(rejection))
            }
            Submission::Pending => {}
        }
        self.project(tree, id);
        Some(key)
    }

    /// Looks up the typed receipt key of a controller action before it is acknowledged.
    pub fn edit_key_for_action(&self, action: &UiAction) -> Option<EditKey> {
        let (node, seat, tx) = match *action {
            UiAction::SetPath {
                source, seat, tx, ..
            }
            | UiAction::Trigger {
                source, seat, tx, ..
            } => (source, seat, tx),
            _ => return None,
        };
        let key = self.state(self.control(node)?)?.edit_key()?;
        (key.seat == seat && key.tx == tx.0).then_some(key)
    }

    /// Applies a single host receipt. Stale generations, retired nodes, and duplicate keys are ignored.
    /// The host owns the store value for external paths and may publish its readback separately.
    pub fn acknowledge_write(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        key: EditKey,
        outcome: WriteOutcome,
    ) -> bool {
        if !self.owns(tree, store) {
            return false;
        }
        let Some(port) = self.controlled_port(key.control) else {
            return false;
        };
        if port.control.port.is_secret(store) || !port.pending(tree, key) {
            return false;
        }
        match outcome {
            WriteOutcome::Accepted {
                canonical,
                revision,
            } if port.control.behavior.accepts(&canonical) => {
                self.accept(tree, store, key, canonical, revision, true);
            }
            WriteOutcome::Rejected(rejection) => {
                self.reject(tree, key, WriteIssue::Rejected(rejection))
            }
            WriteOutcome::Conflict { current, revision }
                if port.control.behavior.accepts(&current) =>
            {
                self.reject(
                    tree,
                    key,
                    WriteIssue::Conflict {
                        current: current.clone(),
                        revision,
                    },
                );
                self.publish_value(key.control, current, revision, ChangeSource::Programmatic);
            }
            _ => return false,
        }
        self.project(tree, key.control);
        true
    }

    /// Advances draft settlement using the presenter's monotonically increasing frame number.
    /// The presenter reconciles store receipts before advancing to the next frame.
    pub fn tick(&mut self, tree: &mut UiTree, frame: u64) {
        if self.owner.is_none_or(|owner| owner.0 != tree.id()) || frame <= self.frame {
            return;
        }
        self.frame = frame;
        for index in 0..self.in_flight_writes.len() {
            let write = &self.in_flight_writes[index];
            if let Some(draft) = self
                .controls
                .get_mut(write.key.control)
                .and_then(|control| control.draft.as_mut())
                && write.advance(draft, frame)
            {
                self.project(tree, write.key.control);
            }
        }
    }

    fn reject(&mut self, tree: &mut UiTree, key: EditKey, issue: WriteIssue) {
        if let Some(mut port) = self.controlled_port(key.control) {
            port.reject(key, issue);
            self.finish_menu_write(tree, key, false);
        }
    }

    fn accept(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        key: EditKey,
        value: UiValue,
        revision: u64,
        readback: bool,
    ) {
        let Some(source) = self
            .controlled_port(key.control)
            .and_then(|mut port| port.accept(tree, key, &value, revision, readback))
        else {
            return;
        };
        let closed = value == UiValue::Bool(false);
        self.active_edits.remove(&key.control);
        let changed = self.publish_value(key.control, value, revision, source);
        let control = &self.controls[key.control];
        if let Some(input) = control.part(INPUT) {
            let _ = tree.cancel_text_editing(input);
        }
        if changed {
            let root = control.root;
            let selection =
                matches!(control.behavior, Behavior::TreeView(_)).then(|| control.accepted.clone());
            let _ = tree.emit_cue(
                control.root,
                CueTrigger::ValueChange,
                source,
                key.seat,
                [0.0; 2],
            );
            if let Some(selection) = selection {
                self.emit_control_action(
                    tree,
                    key.control,
                    root,
                    tree.interaction_root(root),
                    key.seat,
                    source,
                    "select",
                    Some(selection),
                );
            }
        }
        self.collection_accepted(tree, key);
        self.menu_value_accepted(tree, key, source);
        if let Some(switch) = self.finish_menu_write(tree, key, closed) {
            self.project(tree, key.control);
            self.finish_menu_switch(tree, store, switch, true);
        }
    }

    pub(super) fn publish_value(
        &mut self,
        id: ControlId,
        value: UiValue,
        revision: u64,
        source: ChangeSource,
    ) -> bool {
        let control = &mut self.controls[id];
        control.revision = revision;
        control.source = source;
        if control.accepted == value {
            return false;
        }
        let previous = std::mem::replace(&mut control.accepted, value.clone());
        if let Some(spec) = control.spec.value_port() {
            self.delta.ports.push(PortDelta::ValueChanged {
                control: id,
                port: spec.name,
                previous,
                current: value,
                revision,
                source,
            });
        }
        true
    }

    /// Cancels edits and restores authored state and local value ports for this mount.
    /// Deliver the mount's delta through the usual reconciliation path before presenting it.
    pub fn hard_reset_mount_state(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        mount: &mut MountedBlueprint,
    ) -> Result<(), BlueprintError> {
        let attached = self.owns(tree, store) && mount.tracks_changes(store);
        if attached {
            self.cancel_mount_edits(tree, mount);
        }
        mount.hard_reset_state(tree, store)?;
        if !attached {
            return Ok(());
        }
        let Some(controls) = self.mount_controls.get(&mount.root_instance()) else {
            return Ok(());
        };
        let mut local: SmallVec<[_; 8]> = controls
            .ids
            .iter()
            .copied()
            .filter(|&id| {
                let control = &self.controls[id];
                control.spec.value_port().is_some()
                    && control.port.mode() == PortMode::Local
                    && mount.is_live_node(control.root)
            })
            .collect();
        local.sort_unstable();
        for id in local {
            self.controls[id].initialized = false;
            self.sync_port(tree, store, mount, id);
            self.project(tree, id);
        }
        Ok(())
    }

    /// Cancels controller edits and invalidates pending receipts before resetting this mount.
    pub fn cancel_mount_edits(&mut self, tree: &mut UiTree, mount: &MountedBlueprint) {
        if self.owner.is_none_or(|owner| owner.0 != tree.id()) || mount.tree_id() != tree.id() {
            return;
        }
        let Some(controls) = self.mount_controls.get(&mount.root_instance()) else {
            return;
        };
        let focused_input = tree.focused().filter(|&node| {
            self.part_owner(node)
                .is_some_and(|owner| owner.part == INPUT && controls.ids.contains(&owner.control))
        });
        let tree_views: SmallVec<[_; 4]> = self
            .pooled_trees
            .intersection(&controls.ids)
            .copied()
            .collect();
        let mut affected: SmallVec<[_; 8]> = self
            .active_edits
            .intersection(&controls.ids)
            .copied()
            .collect();
        affected.extend(self.in_flight_writes.iter().filter_map(|write| {
            controls
                .ids
                .contains(&write.key.control)
                .then_some(write.key.control)
        }));
        affected.extend(
            self.range_drags
                .values()
                .copied()
                .filter(|id| controls.ids.contains(id)),
        );
        affected.sort_unstable();
        affected.dedup();
        if !affected.is_empty() {
            tree.retain_actions(|action| {
                matches!(
                    action,
                    UiAction::SetPath {
                        phase: EditPhase::Cancel,
                        ..
                    }
                ) || self
                    .edit_key_for_action(action)
                    .is_none_or(|key| affected.binary_search(&key.control).is_err())
            });
        }
        for id in affected {
            self.cancel(tree, id, true);
            self.project(tree, id);
        }
        for id in tree_views {
            self.cancel_tree_rename(tree, id, true);
            self.project(tree, id);
        }
        // Preedit can already be active before a controller draft is created.
        if let Some(input) = focused_input {
            let _ = tree.cancel_text_editing(input);
        }
    }

    pub(super) fn cancel(&mut self, tree: &mut UiTree, id: ControlId, invalidate: bool) {
        self.cancel_range_drag(tree, id);
        let Some(draft) = self
            .controlled_port(id)
            .and_then(|mut port| port.cancel(invalidate))
        else {
            return;
        };
        self.active_edits.remove(&id);
        let control = &self.controls[id];
        self.delta.cancelled.push(draft.key);
        if let Some(scrub) = &draft.scrub {
            self.scrubs.remove(&scrub.pointer);
            let _ = tree.release_pointer_capture(scrub.pointer, scrub.target);
        }
        if let Some(input) = control.part(INPUT) {
            let _ = tree.cancel_text_editing(input);
        }
        if let Some(target) = draft.host_target {
            let mode = match draft.mode {
                EditMode::RelativeDelta(_) => EditMode::RelativeDelta(0.0),
                _ => EditMode::Absolute(UiValue::Null),
            };
            tree.emit_action(path_action(
                control.root,
                target,
                &draft,
                mode,
                EditPhase::Cancel,
            ));
        }
        self.finish_menu_write(tree, draft.key, false);
    }
}

fn path_action(
    source: NodeId,
    (path, channel): (PathId, Option<fret_data::expr::VectorChannel>),
    draft: &Draft,
    mode: EditMode,
    phase: EditPhase,
) -> UiAction {
    UiAction::SetPath {
        source,
        path,
        channel,
        mode,
        phase,
        source_kind: draft.source,
        seat: draft.key.seat,
        surface: draft.surface,
        tx: TransactionId(draft.key.tx),
    }
}
