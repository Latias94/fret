use fret_core::{
    ChangeReason, ChangeSource, ControlledValue, CoreEditProposal, EditMode, EditPhase,
    EditSession, NodeId, TransactionId, TreeId, UiAction, UiTree,
    input::{CueTrigger, PointerCapture},
};
use fret_data::{
    BlueprintError, DataStore, PathId, UiValue, patch::MountedBlueprint, store::StoreId,
};
use slotmap::Key;
use smallvec::SmallVec;

use super::BaseRuntime;
use crate::{
    ControlId, ControlKind, ControlPortSpec, DraftPhase, EditKey, EditOrigin, EditProposal,
    LocalSlotId, MountedParts, PortDelta, PortKind, PortMode, ValuePort, WriteIssue, WriteOutcome,
    WriteRejection,
    controls::Behavior,
    port::WriteRoute,
    registry::INPUT,
    write::{Draft, InFlightWrite},
};

#[doc(hidden)]
#[derive(Debug)]
pub struct PortValueState {
    pub(crate) port: ValuePort,
    pub(crate) accepted: UiValue,
    pub(crate) draft: Option<Draft>,
    pub(crate) issue: Option<WriteIssue>,
    pub(super) observed: UiValue,
    pub(super) observed_revision: Option<u64>,
    pub(super) revision: u64,
    pub(super) source: ChangeSource,
    pub(super) reason: ChangeReason,
    pub(super) generation: u32,
    pub(super) initialized: bool,
    pub(super) secret: bool,
    local_edited: bool,
}

impl PortValueState {
    pub(super) fn new(id: ControlId) -> Self {
        Self {
            port: ValuePort::Local(LocalSlotId(id)),
            accepted: UiValue::Null,
            draft: None,
            issue: None,
            observed: UiValue::Null,
            observed_revision: None,
            revision: 0,
            source: ChangeSource::Programmatic,
            reason: ChangeReason::Programmatic,
            generation: 0,
            initialized: false,
            secret: false,
            local_edited: false,
        }
    }

    fn edit_key(&self) -> Option<EditKey> {
        self.draft.as_ref().map(|draft| draft.key)
    }

    pub(super) fn controlled_value(&self) -> ControlledValue<&UiValue> {
        let mut value = ControlledValue::new(&self.accepted, self.source);
        value.revision = self.revision;
        value.draft = self
            .draft
            .as_ref()
            .and_then(Draft::preview)
            .map(|draft| &draft.value);
        value
    }

    fn writable(&self) -> bool {
        !self.secret && self.port.writable()
    }

    fn newer_than(&self, revision: u64) -> bool {
        self.revision > revision || self.observed_revision.is_some_and(|seen| seen > revision)
    }

    fn publish(
        &mut self,
        value: UiValue,
        revision: u64,
        source: ChangeSource,
        reason: ChangeReason,
    ) -> UiValue {
        self.revision = revision;
        self.source = source;
        self.reason = reason;
        std::mem::replace(&mut self.accepted, value)
    }

    fn rebind(&mut self, port: ValuePort, reset: bool, secret: bool) {
        self.port = port;
        self.initialized = true;
        self.secret = secret;
        if reset {
            self.local_edited = false;
        }
    }

    fn superseding_observation(&self) -> Option<(UiValue, u64)> {
        let revision = self
            .observed_revision
            .filter(|&revision| revision > self.revision)?;
        Some((self.observed.clone(), revision))
    }
}

/// Drives one control's retained value and its entries in the sparse write queue.
struct PortTransaction<'a> {
    id: ControlId,
    root: NodeId,
    control: &'a mut PortValueState,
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

impl PortTransaction<'_> {
    fn begin(
        &mut self,
        tree: &UiTree,
        EditOrigin {
            target,
            surface,
            seat,
            source,
        }: EditOrigin,
        reason: ChangeReason,
    ) -> Option<EditKey> {
        if let Some(draft) = &self.control.draft {
            return (draft.key.seat == seat
                && draft.phase == DraftPhase::Editing
                && draft.matches_nodes(tree, self.root))
            .then_some(draft.key);
        }
        let control_occupant = tree.occupant_id(self.root)?;
        let target_occupant = tree.occupant_id(target)?;
        let surface_occupant = tree.occupant_id(surface)?;
        let key = EditKey {
            control: self.id,
            generation: self.control.generation,
            seat,
            tx: TransactionId::allocate().0,
        };
        let value = self.control.accepted.clone();
        let mut session = EditSession::Idle;
        session.begin(TransactionId(key.tx), value.clone(), ());
        self.control.draft = Some(Draft {
            key,
            target,
            control_occupant,
            target_occupant,
            target_identity: tree.semantics_id(target),
            surface: tree.surface_origin(surface),
            surface_occupant,
            source,
            reason,
            mode: EditMode::Absolute(value.clone()),
            value,
            phase: DraftPhase::Editing,
            text: None,
            scrub: None,
            host_target: None,
            writer: None,
            session,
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
        let mode = if relative {
            EditMode::RelativeDelta(0.0)
        } else {
            EditMode::Absolute(draft.session.baseline().cloned().unwrap_or_default())
        };
        if queue_path_edit(tree, target, draft, mode, EditPhase::Begin) {
            draft.host_target = Some(target);
        }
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
            || !draft.matches_nodes(tree, self.root)
            || !self.control.writable()
            || self.control.port.is_secret(store)
        {
            return None;
        }
        let key = draft.key;
        let value = draft.value.clone();
        let submitted = match route {
            WriteRoute::Local => {
                self.control.local_edited = true;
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
                let relative = matches!(draft.mode, EditMode::RelativeDelta(_));
                self.emit_begin(tree, store, path, relative);
                let draft = self.control.draft.as_ref()?;
                queue_path_edit(
                    tree,
                    draft.host_target?,
                    draft,
                    draft.mode.clone(),
                    EditPhase::Commit,
                )
            }
            WriteRoute::Request(_) | WriteRoute::AuthoredRequest { .. } => {
                let proposal = draft.proposal(tree, EditPhase::Commit, draft.mode.clone());
                route.dispatch_proposal(
                    tree,
                    self.root,
                    fret_core::input::AuthoredEventInput {
                        payload: Some(value.clone()),
                        source_kind: draft.source,
                        seat: key.seat,
                        surface: draft.surface,
                        tx: TransactionId(key.tx),
                        point: None,
                        command_context: None,
                    },
                    proposal,
                )
            }
        };
        if !submitted {
            return None;
        }
        self.control.draft.as_mut()?.phase = DraftPhase::Settling;
        self.control.issue = None;
        self.writes.push(InFlightWrite {
            key,
            expected: value,
            submitted_frame: frame,
            acknowledged_revision: None,
        });
        tree.request_anim_frame(self.root);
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
            let matches =
                write.expected == value && revision.is_none_or(|actual| actual == acknowledged);
            let passed = revision.is_some_and(|actual| actual >= acknowledged);
            echo |= matches;
            superseded |= passed;
            !matches && !passed
        });
        if revision.is_some_and(|actual| actual < control.revision)
            || echo && already_accepted && revision.is_none_or(|actual| actual <= control.revision)
            || already_accepted && revision.is_none_or(|actual| actual <= control.revision)
            || previous == value
                && !superseded
                && revision.is_none_or(|actual| actual <= control.revision)
        {
            return Observation::Unchanged;
        }

        let revision = revision.unwrap_or_else(|| control.revision.wrapping_add(1));
        if already_accepted {
            return Observation::External { value, revision };
        }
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
                && draft.matches_nodes(tree, self.root)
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
    ) -> Option<(ChangeSource, ChangeReason, bool)> {
        let mut draft = self
            .control
            .draft
            .take_if(|draft| draft.key == key && draft.matches_nodes(tree, self.root))?;
        draft.session.commit(TransactionId(key.tx));
        self.writes.retain(|write| write.key != key);
        self.control.issue = None;
        let current = !self.control.newer_than(revision);
        if readback && current {
            if self.control.observed_revision.is_none() {
                self.writes.retain(|write| {
                    write.key.control != self.id || write.acknowledged_revision.is_none()
                });
            }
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
        Some((draft.source, draft.reason, current))
    }

    fn reject(&mut self, key: EditKey, issue: WriteIssue) {
        self.writes.retain(|write| write.key != key);
        if let Some(draft) = self.control.draft.as_mut()
            && draft.phase != DraftPhase::Editing
        {
            draft.reopen(self.control.accepted.clone());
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

    fn cancel_action(
        &mut self,
        tree: &mut UiTree,
        invalidate: bool,
        reason: ChangeReason,
    ) -> Option<Draft> {
        let mut draft = self.cancel(invalidate)?;
        draft.reason = reason;
        self.control.reason = reason;
        draft.session.cancel(TransactionId(draft.key.tx));
        tree.cancel_authored_transaction(self.root, TransactionId(draft.key.tx));
        tree.retain_actions(|action| match action {
            UiAction::SetPath {
                source,
                seat,
                tx,
                phase,
                ..
            } => {
                *phase == EditPhase::Cancel
                    || (*source, *seat, tx.0) != (self.root, draft.key.seat, draft.key.tx)
            }
            UiAction::Trigger {
                source, seat, tx, ..
            } => (*source, *seat, tx.0) != (self.root, draft.key.seat, draft.key.tx),
            _ => true,
        });
        if let Some(target) = draft.host_target {
            let mode = match draft.mode {
                EditMode::RelativeDelta(_) => EditMode::RelativeDelta(0.0),
                _ => EditMode::Absolute(UiValue::Null),
            };
            queue_path_edit(tree, target, &draft, mode, EditPhase::Cancel);
        }
        Some(draft)
    }

    fn preview(&mut self, tree: &mut UiTree, proposal: EditProposal) -> Option<EditKey> {
        let draft = self.control.draft.as_mut()?;
        if draft.phase != DraftPhase::Editing || !draft.matches_nodes(tree, self.root) {
            return None;
        }
        draft.value = proposal.value;
        draft.mode = proposal.mode;
        draft.reason = proposal.reason;
        draft.text = None;
        if proposal.phase == EditPhase::Live {
            draft.session.update_live(TransactionId(draft.key.tx), ());
            if let Some(target) = draft.host_target {
                queue_path_edit(tree, target, draft, draft.mode.clone(), EditPhase::Live);
            }
        }
        Some(draft.key)
    }
}

/// The built-in primary value protocol for an independently mounted controller.
#[derive(Debug)]
pub struct ControlledPort {
    id: ControlId,
    root: NodeId,
    spec: ControlPortSpec,
    fallback: UiValue,
    state: PortValueState,
    writes: SmallVec<[InFlightWrite; 4]>,
    capture: Option<(EditKey, PointerCapture, TransactionId)>,
    parts_generation: u32,
    frame: u64,
    owner: Option<(TreeId, StoreId)>,
}

impl ControlledPort {
    pub fn new(root: NodeId, spec: ControlPortSpec, fallback: UiValue) -> Self {
        let id = ControlId::from(root.data());
        Self {
            id,
            root,
            spec,
            fallback,
            state: PortValueState::new(id),
            writes: SmallVec::new(),
            capture: None,
            parts_generation: 0,
            frame: 0,
            owner: None,
        }
    }

    fn transaction(&mut self) -> PortTransaction<'_> {
        PortTransaction {
            id: self.id,
            root: self.root,
            control: &mut self.state,
            writes: &mut self.writes,
        }
    }

    pub fn port(&self) -> &ValuePort {
        &self.state.port
    }
    pub fn revision(&self) -> u64 {
        self.state.revision
    }
    pub fn edit_key(&self) -> Option<EditKey> {
        self.state.edit_key()
    }
    pub fn issue(&self) -> Option<&WriteIssue> {
        self.state.issue.as_ref()
    }
    pub fn draft_phase(&self) -> Option<DraftPhase> {
        Some(self.state.draft.as_ref()?.phase)
    }

    pub fn view(&self) -> crate::ControlReadView<'_> {
        crate::ControlReadView {
            accepted: &self.state.accepted,
            displayed: self
                .state
                .draft
                .as_ref()
                .and_then(Draft::preview)
                .map_or(&self.state.accepted, |draft| &draft.value),
            writable: self.state.initialized && self.state.writable(),
        }
    }

    pub fn controlled_value(&self) -> ControlledValue<&UiValue> {
        self.state.controlled_value()
    }

    /// Returns the immutable Begin value for this pending edit.
    pub fn edit_baseline(&self, key: EditKey) -> Option<&UiValue> {
        self.state
            .draft
            .as_ref()
            .filter(|draft| draft.key == key)?
            .session
            .baseline()
    }

    fn owns_tree(&self, tree: &UiTree) -> bool {
        self.owner.is_some_and(|(owner, _)| owner == tree.id())
    }

    /// Resolve the winning binding and observe its current value after a mount update or store flush.
    /// Synchronize the mounted parts before calling this method.
    #[must_use]
    pub fn sync(
        &mut self,
        tree: &mut UiTree,
        store: &DataStore,
        mount: &MountedBlueprint,
        parts: &MountedParts,
    ) -> bool {
        let owner = (tree.id(), store.id());
        if mount.tree_id() != tree.id()
            || !mount.is_live_node(self.root)
            || !mount.tracks_changes(store)
            || parts.root() != self.root
            || !parts.owns(tree, self.root)
            || self.owner.is_some_and(|current| current != owner)
        {
            if self.owner == Some(owner)
                && mount.tree_id() == tree.id()
                && !mount.is_live_node(self.root)
            {
                self.unmount(tree);
            }
            return false;
        }
        self.owner = Some(owner);
        let port = ValuePort::resolve_live(tree, mount, self.root, self.id, self.spec);
        let secret = port.is_secret(store);
        let changed = self.parts_generation != parts.binding_generation()
            || !self.state.initialized
            || port != self.state.port
            || secret != self.state.secret;
        if changed && self.state.initialized {
            self.cancel(tree, ChangeReason::Programmatic, true);
        } else {
            self.cancel_lost_capture(tree);
        }
        self.parts_generation = parts.binding_generation();
        let fallback = (changed || !self.state.local_edited).then(|| self.fallback.clone());
        let value = authored_read(&port, mount, store, self.root, self.spec, fallback);
        let revision = port.revision(store);
        self.state.rebind(port, changed, secret);
        let Some(value) = value else {
            return true;
        };
        match self.transaction().observe(value, revision, changed) {
            Observation::Unchanged => {}
            Observation::External { value, revision } => {
                let reason = if changed {
                    ChangeReason::Programmatic
                } else {
                    ChangeReason::External
                };
                self.state
                    .publish(value, revision, ChangeSource::Programmatic, reason);
            }
            Observation::Accepted {
                key,
                value,
                revision,
            } => {
                self.accept(tree, key, value, revision, false);
            }
        }
        true
    }

    pub fn begin(
        &mut self,
        tree: &mut UiTree,
        store: &DataStore,
        parts: &MountedParts,
        origin: EditOrigin,
        proposal: EditProposal,
    ) -> Option<EditKey> {
        if self.owner != Some((tree.id(), store.id())) {
            return None;
        }
        self.cancel_lost_capture(tree);
        if proposal.phase != EditPhase::Begin
            || self.state.draft.is_some()
            || parts.root() != self.root
            || parts.binding_generation() != self.parts_generation
            || !parts.owns(tree, origin.target)
            || !self.accepts_proposal(&proposal)
            || !self.view().writable
            || !tree.can_interact_for_seat(
                origin.surface,
                origin.seat,
                origin.target,
                fret_core::behaviors::Interaction::Edit,
            )
            || self.state.port.is_secret(store)
        {
            return None;
        }
        let authority = self.state.port.writer_authority(store, None);
        let route = self.state.port.route_for(authority)?;
        let mut transaction = self.transaction();
        let key = transaction.begin(tree, origin, proposal.reason)?;
        transaction.control.draft.as_mut()?.writer = Some(authority);
        let relative = matches!(proposal.mode, EditMode::RelativeDelta(_));
        if let WriteRoute::HostPath(path) = route {
            transaction.emit_begin(tree, store, path, relative);
        }
        transaction.preview(tree, proposal)?;
        Some(key)
    }

    /// Acquire a controller-owned capture for this edit and return its unique token.
    pub fn capture(
        &mut self,
        tree: &mut UiTree,
        key: EditKey,
        capture: PointerCapture,
    ) -> Option<TransactionId> {
        if !self.owns_tree(tree)
            || self.state.draft.as_ref().is_none_or(|draft| {
                draft.key != key
                    || draft.target != capture.target
                    || draft.phase != DraftPhase::Editing
                    || !draft.matches_nodes(tree, self.root)
            })
            || self.capture.is_some()
            || tree.controller_capture_token(capture.id).is_some()
            || !tree.capture_controller_edit_pointer(capture)
        {
            return None;
        }
        let token = tree.controller_capture_token(capture.id)?;
        self.capture = Some((key, capture, token));
        Some(token)
    }

    pub fn live(
        &mut self,
        tree: &mut UiTree,
        key: EditKey,
        proposal: EditProposal,
    ) -> Option<EditKey> {
        if !self.owns_tree(tree)
            || self.edit_key() != Some(key)
            || proposal.phase != EditPhase::Live
            || !self.accepts_proposal(&proposal)
            || self.cancel_lost_capture(tree)
        {
            return None;
        }
        self.transaction().preview(tree, proposal)
    }

    pub fn commit(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        key: EditKey,
        proposal: EditProposal,
    ) -> Option<EditKey> {
        if self.owner != Some((tree.id(), store.id()))
            || proposal.phase != EditPhase::Commit
            || self.edit_key() != Some(key)
            || !self.accepts_proposal(&proposal)
            || self.cancel_lost_capture(tree)
        {
            return None;
        }
        let route = self
            .state
            .port
            .route_for(self.state.draft.as_ref()?.writer?)?;
        let frame = self.frame;
        let mut transaction = self.transaction();
        transaction.preview(tree, proposal)?;
        let (key, submission) = transaction.submit(tree, store, route, frame)?;
        self.release_capture(tree);
        match submission {
            Submission::Accepted { value, revision } => {
                self.accept(
                    tree,
                    key,
                    value,
                    revision,
                    matches!(route, WriteRoute::LocalPath(_)),
                );
            }
            Submission::Rejected(rejection) => self
                .transaction()
                .reject(key, WriteIssue::Rejected(rejection)),
            Submission::Pending => {}
        }
        Some(key)
    }

    /// Submit an edit without a pre-existing gesture. A successful commit releases capture
    /// after submitting the proposal, so the terminal write precedes release.
    pub fn commit_once(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        parts: &MountedParts,
        origin: EditOrigin,
        mut proposal: EditProposal,
    ) -> Option<EditKey> {
        if proposal.phase != EditPhase::Commit {
            return None;
        }
        proposal.phase = EditPhase::Begin;
        let key = self.begin(tree, store, parts, origin, proposal.clone())?;
        proposal.phase = EditPhase::Commit;
        let submitted = self.commit(tree, store, key, proposal);
        if submitted.is_none() {
            self.cancel(tree, ChangeReason::Programmatic, false);
        }
        submitted
    }

    fn accepts_value(&self, value: &UiValue) -> bool {
        match self.spec.kind {
            PortKind::Bool => value.as_bool().is_some(),
            PortKind::Number => value.as_f64().is_some_and(f64::is_finite),
            PortKind::Scalar => {
                value.as_f64().is_some_and(f64::is_finite) || value.as_str().is_some()
            }
            PortKind::String => value.as_str().is_some(),
            PortKind::Value => true,
            PortKind::Action => false,
        }
    }

    fn accepts_proposal(&self, proposal: &EditProposal) -> bool {
        self.accepts_value(proposal.value())
            && (!matches!(proposal.mode(), EditMode::RelativeDelta(_))
                || matches!(self.spec.kind, PortKind::Number | PortKind::Scalar))
    }

    pub fn tick(&mut self, frame: u64) -> bool {
        if frame <= self.frame {
            return false;
        }
        self.frame = frame;
        let Some(draft) = self.state.draft.as_mut() else {
            return false;
        };
        self.writes.iter().any(|write| write.advance(draft, frame))
    }

    pub fn capture_lost(
        &mut self,
        tree: &mut UiTree,
        token: TransactionId,
        reason: ChangeReason,
    ) -> Option<EditKey> {
        let (key, capture, active) = self.capture?;
        if token != active
            || self.edit_key() != Some(key)
            || tree.controller_capture_token(capture.id) == Some(token)
        {
            return None;
        }
        self.cancel(tree, reason, false)
    }

    fn cancel_lost_capture(&mut self, tree: &mut UiTree) -> bool {
        if self
            .state
            .draft
            .as_ref()
            .is_some_and(|draft| !draft.matches_nodes(tree, self.root))
        {
            return self.cancel(tree, ChangeReason::CaptureLost, true).is_some();
        }
        if let Some((_, capture, token)) = self.capture
            && tree.controller_capture_token(capture.id) != Some(token)
        {
            return self
                .capture_lost(tree, token, ChangeReason::CaptureLost)
                .is_some();
        }
        false
    }

    fn release_capture(&mut self, tree: &mut UiTree) {
        if let Some((_, capture, token)) = self.capture.take()
            && tree.controller_capture_token(capture.id) == Some(token)
        {
            let _ = tree.release_pointer_capture(capture.id, capture.target);
        }
    }

    pub fn cancel(
        &mut self,
        tree: &mut UiTree,
        reason: ChangeReason,
        invalidate: bool,
    ) -> Option<EditKey> {
        if !self.owns_tree(tree) {
            return None;
        }
        self.release_capture(tree);
        self.transaction()
            .cancel_action(tree, invalidate, reason)
            .map(|draft| draft.key)
    }

    pub fn unmount(&mut self, tree: &mut UiTree) {
        if !self.owns_tree(tree) {
            return;
        }
        self.cancel(tree, ChangeReason::Programmatic, true);
        self.state.initialized = false;
        self.state.issue = None;
        self.owner = None;
    }

    /// A receipt for an older revision still retires its matching transaction.
    pub fn acknowledge_write(
        &mut self,
        tree: &UiTree,
        key: EditKey,
        outcome: WriteOutcome,
    ) -> bool {
        if !self.owns_tree(tree) || !self.transaction().pending(tree, key) {
            return false;
        }
        match outcome {
            WriteOutcome::Accepted {
                canonical,
                revision,
            } if self.accepts_value(&canonical) => {
                self.accept(tree, key, canonical, revision, true)
            }
            WriteOutcome::Rejected(rejection) => self
                .transaction()
                .reject(key, WriteIssue::Rejected(rejection)),
            WriteOutcome::Conflict { current, revision } if self.accepts_value(&current) => {
                let (current, revision) = if self.state.newer_than(revision) {
                    (self.state.accepted.clone(), self.state.revision)
                } else {
                    self.state.publish(
                        current.clone(),
                        revision,
                        ChangeSource::Programmatic,
                        ChangeReason::External,
                    );
                    (current, revision)
                };
                self.transaction()
                    .reject(key, WriteIssue::Conflict { current, revision });
            }
            _ => return false,
        }
        true
    }

    fn accept(
        &mut self,
        tree: &UiTree,
        key: EditKey,
        value: UiValue,
        revision: u64,
        readback: bool,
    ) {
        match self
            .transaction()
            .accept(tree, key, &value, revision, readback)
        {
            Some((source, reason, true)) => {
                self.state.publish(value, revision, source, reason);
            }
            Some((_, _, false)) => {
                if let Some((value, revision)) = self.state.superseding_observation() {
                    self.state.publish(
                        value,
                        revision,
                        ChangeSource::Programmatic,
                        ChangeReason::External,
                    );
                }
            }
            None => {}
        }
    }
}

fn authored_read(
    port: &ValuePort,
    mount: &MountedBlueprint,
    store: &DataStore,
    root: NodeId,
    spec: ControlPortSpec,
    fallback: Option<UiValue>,
) -> Option<UiValue> {
    if port.is_secret(store) {
        Some(UiValue::Null)
    } else if matches!(port, ValuePort::Local(_)) {
        let fallback = fallback?;
        Some(
            spec.default_prop
                .and_then(|name| mount.active_prop(store, root, name))
                .unwrap_or(fallback),
        )
    } else if port.writes_locally(store)
        && let Some(path) = port.read_path()
    {
        Some(store.public_value(path).cloned().unwrap_or_default())
    } else {
        Some(
            mount
                .active_prop(store, root, spec.name)
                .unwrap_or_default(),
        )
    }
}

impl BaseRuntime {
    fn controlled_port(&mut self, id: ControlId) -> Option<PortTransaction<'_>> {
        let control = self.controls.get_mut(id)?;
        Some(PortTransaction {
            id,
            root: control.root,
            control: &mut control.value_state,
            writes: &mut self.in_flight_writes,
        })
    }

    pub(super) fn sync_port(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        mount: &MountedBlueprint,
        id: ControlId,
        session_reset: bool,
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
            ValuePort::resolve_live(tree, mount, root, id, spec)
        };
        let initial = !control.initialized;
        let port_changed = control.port != next;
        let changed = initial || port_changed || editor_changed || session_reset;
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
        if (port_changed || editor_changed) && !initial && !session_reset {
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
        let privacy_changed = control.secret != secret;
        let value = if unbound_field {
            Some(UiValue::Null)
        } else {
            let fallback = (changed || !control.value_state.local_edited)
                .then(|| control.behavior.default_value());
            authored_read(&next, mount, store, root, spec, fallback)
        };
        control.value_state.rebind(next, changed, secret);
        let Some(value) = value else {
            return;
        };
        match self.controlled_port(id).expect("attached control").observe(
            value,
            revision,
            changed || privacy_changed,
        ) {
            Observation::Unchanged => {}
            Observation::External { value, revision } => {
                self.publish_value_with_reason(
                    id,
                    value,
                    revision,
                    ChangeSource::Programmatic,
                    if initial || changed {
                        ChangeReason::Programmatic
                    } else {
                        ChangeReason::External
                    },
                );
            }
            Observation::Accepted {
                key,
                value,
                revision,
            } => {
                self.accept(tree, store, key, value, revision, false);
                self.settle_tab_activation(tree, store, key);
            }
        }
    }

    pub(super) fn begin_edit(
        &mut self,
        tree: &mut UiTree,
        id: ControlId,
        origin: EditOrigin,
        reason: ChangeReason,
    ) -> Option<EditKey> {
        self.retire_stale_edit(tree, id);
        let key = self.controlled_port(id)?.begin(tree, origin, reason)?;
        self.active_edits.insert(id);
        Some(key)
    }

    fn retire_stale_edit(&mut self, tree: &mut UiTree, id: ControlId) {
        if self.controls.get(id).is_some_and(|control| {
            control
                .draft
                .as_ref()
                .is_some_and(|draft| !draft.matches_nodes(tree, control.root))
        }) {
            self.cancel_edit(tree, id, true, ChangeReason::CaptureLost);
            self.project(tree, id);
        }
    }

    pub(crate) fn retire_stale_edits(&mut self, tree: &mut UiTree) {
        let retired: SmallVec<[_; 4]> = self
            .active_edits
            .iter()
            .copied()
            .filter(|&id| {
                let control = &self.controls[id];
                control
                    .draft
                    .as_ref()
                    .is_some_and(|draft| !draft.matches_nodes(tree, control.root))
            })
            .collect();
        for id in retired {
            self.retire_stale_edit(tree, id);
        }
    }

    pub(super) fn start_host_edit(
        &mut self,
        tree: &mut UiTree,
        store: &DataStore,
        id: ControlId,
        relative: bool,
    ) {
        if let Some(WriteRoute::HostPath(path)) = self.pin_writer(tree, store, id)
            && let Some(mut port) = self.controlled_port(id)
        {
            port.emit_begin(tree, store, path, relative);
        }
    }

    fn pin_writer(
        &mut self,
        tree: &UiTree,
        store: &DataStore,
        id: ControlId,
    ) -> Option<WriteRoute> {
        let draft = self.controls.get(id)?.draft.as_ref()?;
        let authority = self.resolve_writer_authority(tree, store, draft.control_occupant);
        let control = &mut self.controls[id];
        let route = control.port.route_for(authority)?;
        control.draft.as_mut()?.writer = Some(authority);
        Some(route)
    }

    pub(super) fn preview_edit(
        &mut self,
        tree: &mut UiTree,
        id: ControlId,
        proposal: EditProposal,
    ) -> Option<EditKey> {
        self.controlled_port(id)?.preview(tree, proposal)
    }

    pub(super) fn submit(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        id: ControlId,
    ) -> Option<EditKey> {
        let control = self.controls.get(id)?;
        if !control.accepts_edit(&control.draft.as_ref()?.value)
            || control
                .part(INPUT)
                .is_some_and(|node| tree.marked_range_utf16(node).is_some())
        {
            return None;
        }
        let route = self.pin_writer(tree, store, id)?;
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

    /// Returns the original edit mode for a controller request awaiting its receipt.
    pub fn submitted_edit_mode(&self, action: &UiAction) -> Option<&EditMode> {
        let key = self.edit_key_for_action(action)?;
        let draft = self.controls.get(key.control)?.draft.as_ref()?;
        (draft.phase != DraftPhase::Editing).then_some(&draft.mode)
    }

    /// Returns the admitted proposal behind a pending controller action.
    pub fn proposal_for_action(
        &self,
        tree: &UiTree,
        action: &UiAction,
    ) -> Option<CoreEditProposal> {
        let key = self.edit_key_for_action(action)?;
        let control = self.controls.get(key.control)?;
        let draft = control.draft.as_ref()?;
        if !draft.matches_nodes(tree, control.root) {
            return None;
        }
        let (phase, mode) = match action {
            UiAction::SetPath { phase, mode, .. } => (*phase, mode.clone()),
            _ => (EditPhase::Commit, draft.mode.clone()),
        };
        Some(draft.proposal(tree, phase, mode))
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
            } if self.controls[key.control].accepts_value(&canonical) => {
                self.accept(tree, store, key, canonical, revision, true);
            }
            WriteOutcome::Rejected(rejection) => {
                self.reject(tree, key, WriteIssue::Rejected(rejection))
            }
            WriteOutcome::Conflict { current, revision }
                if self.controls[key.control].accepts_value(&current) =>
            {
                let fresh = !self.controls[key.control].value_state.newer_than(revision);
                let control = &self.controls[key.control];
                let (current, revision) = if fresh {
                    (current, revision)
                } else {
                    (control.accepted.clone(), control.revision)
                };
                self.reject(
                    tree,
                    key,
                    WriteIssue::Conflict {
                        current: current.clone(),
                        revision,
                    },
                );
                if fresh {
                    self.publish_value_with_reason(
                        key.control,
                        current,
                        revision,
                        ChangeSource::Programmatic,
                        ChangeReason::External,
                    );
                }
            }
            _ => return false,
        }
        self.settle_tab_activation(tree, store, key);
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
        let Some((source, reason, current)) = self
            .controlled_port(key.control)
            .and_then(|mut port| port.accept(tree, key, &value, revision, readback))
        else {
            return;
        };
        self.active_edits.remove(&key.control);
        self.mark_field_submit_receipt(key, current);
        let changed = if current {
            self.publish_value_with_reason(key.control, value, revision, source, reason)
        } else {
            if let Some((value, revision)) = self.controls[key.control]
                .value_state
                .superseding_observation()
            {
                self.publish_value_with_reason(
                    key.control,
                    value,
                    revision,
                    ChangeSource::Programmatic,
                    ChangeReason::External,
                );
            }
            false
        };
        let control = &self.controls[key.control];
        let closed = control.accepted == UiValue::Bool(false);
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
                    crate::EditOrigin {
                        target: root,
                        surface: tree.interaction_root(root),
                        seat: key.seat,
                        source,
                    },
                    "select",
                    Some(selection),
                );
            }
        }
        if current {
            self.collection_accepted(tree, key);
            self.menu_value_accepted(tree, store, key);
        }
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
        self.publish_value_with_reason(id, value, revision, source, ChangeReason::Programmatic)
    }

    pub(super) fn publish_value_with_reason(
        &mut self,
        id: ControlId,
        value: UiValue,
        revision: u64,
        source: ChangeSource,
        reason: ChangeReason,
    ) -> bool {
        let previous =
            self.controls[id]
                .value_state
                .publish(value.clone(), revision, source, reason);
        if previous == value {
            return false;
        }
        self.queue_value_output(id);
        let control = &self.controls[id];
        if let Some(spec) = control.spec.value_port() {
            self.delta.ports.push(PortDelta::ValueChanged {
                control: id,
                port: spec.name,
                previous,
                current: value,
                revision,
                source,
                reason,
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
            self.sync_port(tree, store, mount, id, false);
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
        affected.extend(
            controls
                .ids
                .iter()
                .copied()
                .filter(|&id| self.controls[id].spec.kind == ControlKind::Field),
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
        self.cancel_edit(tree, id, invalidate, ChangeReason::Programmatic);
    }

    pub(super) fn cancel_edit(
        &mut self,
        tree: &mut UiTree,
        id: ControlId,
        invalidate: bool,
        reason: ChangeReason,
    ) {
        self.cancel_range_drag(tree, id);
        self.clear_tab_activation(id);
        if invalidate
            || self
                .controls
                .get(id)
                .is_some_and(|control| control.draft.is_some())
        {
            self.invalidate_field_validation(id);
            if let Some(field) = self
                .field_at(tree, self.controls[id].root)
                .filter(|&field| field != id)
            {
                self.invalidate_field_validation(field);
            }
        }
        let Some(draft) = self
            .controlled_port(id)
            .and_then(|mut port| port.cancel_action(tree, invalidate, reason))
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
        self.finish_menu_write(tree, draft.key, false);
    }
}

fn queue_path_edit(
    tree: &mut UiTree,
    (path, channel): (PathId, Option<fret_data::expr::VectorChannel>),
    draft: &Draft,
    mode: EditMode,
    phase: EditPhase,
) -> bool {
    let proposal = draft.proposal(tree, phase, mode);
    tree.queue_path_proposal(
        draft.control_occupant,
        path,
        channel,
        draft.source,
        proposal,
    )
}
