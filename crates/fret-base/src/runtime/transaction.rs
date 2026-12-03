use fret_core::{
    ChangeSource, EditMode, EditPhase, NodeId, SeatId, TransactionId, UiAction, UiTree,
    input::CueTrigger,
};
use fret_data::{DataStore, PathId, PathOrigin, UiValue, patch::MountedBlueprint};

use super::BaseRuntime;
use crate::{
    ControlId, DraftPhase, EditKey, PortDelta, ValuePort, WriteIssue, WriteOutcome, WriteRejection,
    controls::Behavior,
    registry::INPUT,
    write::{Draft, InFlightWrite},
};

impl BaseRuntime {
    fn transactional_path(&self, store: &DataStore, path: PathId) -> bool {
        store.origin(path) == Some(PathOrigin::Host)
            || self.transactional_row_source.is_some_and(|source| {
                let path = store.vector_projection(path).map_or(path, |(base, _)| base);
                store
                    .row_projection(path)
                    .is_some_and(|(list, ..)| list == source)
            })
    }

    pub(super) fn sync_port(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        mount: &MountedBlueprint,
        id: ControlId,
    ) {
        let control = &self.controls[id];
        let root = control.root;
        let Some(spec) = control.spec.value_port() else {
            return;
        };
        let next = ValuePort::resolve(mount, root, id, spec);
        let initial = !control.initialized;
        let changed = initial || control.port != next;
        if changed && !initial {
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
            self.cancel(tree, store, id, true);
        }
        let revision = next.revision(store);
        let secret = next.is_secret(store);
        if secret && !self.controls[id].secret {
            if !changed || initial {
                self.cancel(tree, store, id, true);
            }
            if let Some(input) = self.controls[id].part(INPUT) {
                let _ = tree.cancel_text_editing(input);
            }
        }
        let control = &mut self.controls[id];
        control.port = next;
        control.initialized = true;
        let privacy_changed = std::mem::replace(&mut control.secret, secret) != secret;
        let value = if secret {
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
        if !changed
            && !privacy_changed
            && control.observed == value
            && control.observed_revision == revision
        {
            return;
        }
        let previous = std::mem::replace(&mut control.observed, value.clone());
        control.observed_revision = revision;
        if changed || privacy_changed {
            self.publish_value(
                id,
                value,
                revision.unwrap_or_default(),
                ChangeSource::Programmatic,
            );
            return;
        }
        let readback = self
            .in_flight_writes
            .iter()
            .find(|write| {
                write.key.control == id
                    && write.expected == value
                    && write
                        .acknowledged_revision
                        .is_some_and(|expected| revision.is_none_or(|actual| actual == expected))
            })
            .map(|write| write.key);
        let mut superseded = false;
        self.in_flight_writes.retain(|write| {
            if write.key.control != id {
                return true;
            }
            let passed = write
                .acknowledged_revision
                .is_some_and(|expected| revision.is_some_and(|actual| actual >= expected));
            superseded |= passed;
            Some(write.key) != readback && !passed
        });
        if readback.is_some() || previous == value && (!superseded || control.accepted == value) {
            return;
        }
        let pending = control.edit_key().and_then(|key| {
            self.in_flight_writes
                .iter()
                .find(|write| write.key == key && write.acknowledged_revision.is_none())
        });
        let awaits_host_receipt =
            matches!(control.port, ValuePort::TwoWay { .. }) && pending.is_some();
        let revision = revision.unwrap_or_else(|| self.controls[id].revision.wrapping_add(1));
        if let Some(write) = pending.filter(|write| write.expected == value) {
            if !awaits_host_receipt {
                let (key, source) = (write.key, write.source);
                self.in_flight_writes.retain(|write| write.key != key);
                self.accept(tree, store, key, value, revision, source);
            }
            return;
        }
        if self.controls[id].draft.is_some() {
            if !awaits_host_receipt && self.controls[id].draft_phase() != Some(DraftPhase::Editing)
            {
                self.reopen_after_outcome(tree, id);
            }
            self.controls[id].issue = Some(WriteIssue::Conflict {
                current: value.clone(),
                revision,
            });
        }
        self.publish_value(id, value, revision, ChangeSource::Programmatic);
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
        let control = self.controls.get_mut(id)?;
        if let Some(draft) = &control.draft {
            return (draft.key.seat == seat && draft.phase == DraftPhase::Editing)
                .then_some(draft.key);
        }
        let key = EditKey {
            control: id,
            generation: control.generation,
            seat,
            tx: TransactionId::allocate().0,
        };
        let value = control.accepted.clone();
        let draft = Draft {
            key,
            target,
            surface: tree.surface_origin(surface),
            source,
            mode: EditMode::Absolute(value.clone()),
            value,
            phase: DraftPhase::Editing,
            text: None,
            scrub: None,
            host_begun: false,
        };
        control.draft = Some(draft);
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
        let ValuePort::TwoWay { write, .. } = self.controls[id].port else {
            return;
        };
        if !self.transactional_path(store, write.path) {
            return;
        }
        let control = &mut self.controls[id];
        let Some(draft) = &mut control.draft else {
            return;
        };
        if !draft.host_begun {
            draft.host_begun = true;
            let mode = if relative {
                EditMode::RelativeDelta(0.0)
            } else {
                EditMode::Absolute(control.accepted.clone())
            };
            tree.emit_action(path_action(
                store,
                control.root,
                write.path,
                draft,
                mode,
                EditPhase::Begin,
            ));
        }
    }

    pub(super) fn submit(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        id: ControlId,
    ) -> Option<EditKey> {
        let port = &self.controls.get(id)?.port;
        let writes_locally = matches!(port, ValuePort::TwoWay { write, .. }
            if port.writes_locally(store) && !self.transactional_path(store, write.path));
        let control = &mut self.controls[id];
        let draft = control.draft.as_mut()?;
        if draft.phase != DraftPhase::Editing
            || control.port.is_secret(store)
            || !control.behavior.accepts(&draft.value)
        {
            return None;
        }
        if let Some(input) = control.part(INPUT)
            && tree.marked_range_utf16(input).is_some()
        {
            return None;
        }
        let draft = control.draft.as_mut()?;
        let key = draft.key;
        let source = draft.source;
        let value = draft.value.clone();
        match control.port {
            ValuePort::Local(_) => {
                let revision = control.revision.wrapping_add(1);
                self.accept(tree, store, key, value, revision, source);
            }
            ValuePort::TwoWay { write, .. } if writes_locally => {
                if let Some(revision) = store.commit_local_value(write.path, value.clone()) {
                    self.accept_with_readback(tree, store, key, value, revision, source);
                } else {
                    control.issue = Some(WriteIssue::Rejected(WriteRejection {
                        code: "local-write".into(),
                        message: "The local path rejected this value".into(),
                    }));
                    self.finish_menu_write(tree, key, false);
                }
            }
            _ => {
                self.start_host_edit(tree, store, id, false);
                let control = &mut self.controls[id];
                let draft = control.draft.as_mut()?;
                let action = match control.port {
                    ValuePort::TwoWay { write, .. } if draft.host_begun => path_action(
                        store,
                        control.root,
                        write.path,
                        draft,
                        draft.mode.clone(),
                        EditPhase::Commit,
                    ),
                    ValuePort::Controlled {
                        request: Some(action),
                        ..
                    } => UiAction::Trigger {
                        source: control.root,
                        action,
                        payload: Some(value.clone()),
                        source_kind: source,
                        seat: key.seat,
                        surface: draft.surface,
                        tx: TransactionId(key.tx),
                        point: None,
                        command_context: None,
                    },
                    _ => return None,
                };
                draft.phase = DraftPhase::Settling;
                control.issue = None;
                tree.emit_action(action);
                self.in_flight_writes.push(InFlightWrite {
                    key,
                    source,
                    expected: value,
                    submitted_frame: self.frame,
                    acknowledged_revision: None,
                });
                tree.request_anim_frame(control.root);
            }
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
        let Some(control) = self.controls.get(key.control) else {
            return false;
        };
        if control.edit_key() != Some(key)
            || tree.kind(control.root).is_none()
            || control.port.is_secret(store)
        {
            return false;
        }
        let Some(index) = self
            .in_flight_writes
            .iter()
            .position(|write| write.key == key && write.acknowledged_revision.is_none())
        else {
            return false;
        };
        match outcome {
            WriteOutcome::Accepted {
                canonical,
                revision,
            } if control.behavior.accepts(&canonical) => {
                self.accept_with_readback(
                    tree,
                    store,
                    key,
                    canonical,
                    revision,
                    self.in_flight_writes[index].source,
                );
            }
            WriteOutcome::Rejected(rejection) => {
                self.in_flight_writes.remove(index);
                self.reopen_after_outcome(tree, key.control);
                self.controls[key.control].issue = Some(WriteIssue::Rejected(rejection));
            }
            WriteOutcome::Conflict { current, revision } if control.behavior.accepts(&current) => {
                self.in_flight_writes.remove(index);
                self.reopen_after_outcome(tree, key.control);
                self.controls[key.control].issue = Some(WriteIssue::Conflict {
                    current: current.clone(),
                    revision,
                });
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
            if write.acknowledged_revision.is_none()
                && frame > write.submitted_frame
                && let Some(draft) = self
                    .controls
                    .get_mut(write.key.control)
                    .and_then(|control| control.draft.as_mut())
                && draft.key == write.key
                && draft.phase == DraftPhase::Settling
            {
                draft.phase = DraftPhase::AwaitingReceipt;
                self.project(tree, write.key.control);
            }
        }
    }

    fn reopen_after_outcome(&mut self, tree: &mut UiTree, id: ControlId) {
        if let Some(draft) = self.controls[id].draft.as_mut() {
            let key = draft.key;
            self.in_flight_writes.retain(|write| write.key != key);
            draft.key.tx = TransactionId::allocate().0;
            draft.phase = DraftPhase::Editing;
            draft.host_begun = false;
            self.finish_menu_write(tree, key, false);
        }
    }

    fn accept_with_readback(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        key: EditKey,
        value: UiValue,
        revision: u64,
        source: ChangeSource,
    ) {
        self.in_flight_writes.retain(|write| write.key != key);
        let control = &self.controls[key.control];
        let earlier_readback = self
            .in_flight_writes
            .iter()
            .any(|write| write.key.control == key.control && write.acknowledged_revision.is_some());
        if control.observed != value
            || earlier_readback && control.observed_revision != Some(revision)
        {
            self.in_flight_writes.push(InFlightWrite {
                key,
                source,
                expected: value.clone(),
                submitted_frame: self.frame,
                acknowledged_revision: Some(revision),
            });
        }
        self.accept(tree, store, key, value, revision, source);
    }

    fn accept(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        key: EditKey,
        value: UiValue,
        revision: u64,
        source: ChangeSource,
    ) {
        let closed = value == UiValue::Bool(false);
        self.active_edits.remove(&key.control);
        let changed = self.publish_value(key.control, value, revision, source);
        let control = &mut self.controls[key.control];
        control.draft = None;
        control.issue = None;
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

    pub(super) fn cancel(
        &mut self,
        tree: &mut UiTree,
        store: &DataStore,
        id: ControlId,
        invalidate: bool,
    ) {
        self.cancel_range_drag(tree, id);
        let Some(control) = self.controls.get_mut(id) else {
            return;
        };
        if invalidate {
            control.generation = control.generation.wrapping_add(1);
            self.in_flight_writes
                .retain(|write| write.key.control != id);
        }
        let Some(draft) = control.draft.take() else {
            return;
        };
        self.active_edits.remove(&id);
        control.issue = None;
        self.in_flight_writes.retain(|write| write.key != draft.key);
        self.delta.cancelled.push(draft.key);
        if let Some(scrub) = &draft.scrub {
            self.scrubs.remove(&scrub.pointer);
            let _ = tree.release_pointer_capture(scrub.pointer, scrub.target);
        }
        if let Some(input) = control.part(INPUT) {
            let _ = tree.cancel_text_editing(input);
        }
        if let ValuePort::TwoWay { write, .. } = control.port
            && draft.host_begun
        {
            let mode = match draft.mode {
                EditMode::RelativeDelta(_) => EditMode::RelativeDelta(0.0),
                _ => EditMode::Absolute(UiValue::Null),
            };
            tree.emit_action(path_action(
                store,
                control.root,
                write.path,
                &draft,
                mode,
                EditPhase::Cancel,
            ));
        }
        self.finish_menu_write(tree, draft.key, false);
    }
}

fn path_action(
    store: &DataStore,
    source: NodeId,
    path: fret_data::PathId,
    draft: &Draft,
    mode: EditMode,
    phase: EditPhase,
) -> UiAction {
    let (path, channel) = store
        .vector_projection(path)
        .map_or((path, None), |(base, channel)| (base, Some(channel)));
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
