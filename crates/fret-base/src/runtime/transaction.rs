use fret_core::{
    ChangeReason, ChangeSource, ControlledValue, CoreEditProposal, EditMode, EditPhase,
    EditSession, NodeId, TransactionId, TreeId, UiAction, UiTree,
    input::{CueTrigger, PointerCapture},
};
use fret_data::{
    BlueprintError, DataStore, PathId, UiValue, WriterAuthority,
    frame::{EditSettlement, SettlementOutcome},
    patch::MountedBlueprint,
    store::StoreId,
};
use slotmap::Key;
use smallvec::SmallVec;

use super::{
    BaseRuntime, ControlMount,
    menus::{RadioEdit, RadioEditState, RadioGroupEdit},
};
use crate::{
    ControlId, ControlKind, ControlPortSpec, DraftPhase, EditKey, EditOrigin, EditProposal,
    LocalSlotId, MountedParts, PortDelta, PortKind, PortMode, ValuePort, WriteIssue, WriteOutcome,
    WriteRejection,
    controls::Behavior,
    port::WriteRoute,
    registry::INPUT,
    write::{Draft, DraftMode},
};

#[doc(hidden)]
#[derive(Debug)]
pub struct PortValueState {
    pub(crate) port: ValuePort,
    value: ControlledValue<UiValue>,
    pub(crate) draft: Option<Draft>,
    pub(crate) issue: Option<WriteIssue>,
    pub(super) observed: UiValue,
    pub(super) observed_revision: Option<u64>,
    pub(super) reason: ChangeReason,
    pub(super) generation: u32,
    pub(super) initialized: bool,
    pub(super) secret: bool,
    pub(super) local_edited: bool,
    readbacks: SmallVec<[(UiValue, u64); 1]>,
}

impl PortValueState {
    pub(super) fn new(id: ControlId) -> Self {
        Self {
            port: ValuePort::Local(LocalSlotId(id)),
            value: ControlledValue::new(UiValue::Null, ChangeSource::Programmatic),
            draft: None,
            issue: None,
            observed: UiValue::Null,
            observed_revision: None,
            reason: ChangeReason::Programmatic,
            generation: 0,
            initialized: false,
            secret: false,
            local_edited: false,
            readbacks: SmallVec::new(),
        }
    }

    fn edit_key(&self) -> Option<EditKey> {
        self.draft.as_ref().map(|draft| draft.key)
    }

    pub(super) fn controlled_value(&self) -> ControlledValue<&UiValue> {
        let mut value = self.value.as_ref();
        if self.draft.as_ref().and_then(Draft::preview).is_none() {
            value.draft = None;
        }
        value
    }

    pub(crate) fn logical_draft(&self) -> Option<&UiValue> {
        self.value.draft.as_ref()
    }

    fn published_readback(
        &self,
        store: &DataStore,
        mount: &MountedBlueprint,
        root: NodeId,
        revision: u64,
    ) -> (UiValue, u64) {
        if let Some(prop) = self.draft.as_ref().and_then(|draft| draft.readback_prop) {
            // A request receipt can include writes to several paths. Keep a direct
            // readback in its own revision domain for subsequent observations.
            let revision = self
                .port
                .revision(store)
                .unwrap_or(revision.max(self.revision));
            return (
                mount.active_prop(store, root, prop).unwrap_or_default(),
                revision,
            );
        }
        let value = self
            .port
            .read_path()
            .and_then(|path| store.public_value(path))
            .or_else(|| self.logical_draft())
            .cloned()
            .unwrap_or_default();
        (value, revision)
    }

    pub(crate) fn set_draft_proposal(&mut self, proposal: &EditProposal) {
        if let Some(draft) = &mut self.draft {
            draft.mode = DraftMode::from(proposal.mode());
            draft.text = None;
            self.value.stage_draft(proposal.value.clone());
        }
    }

    fn mark_submitted(&mut self, frame: u64) -> Option<EditKey> {
        let draft = self.draft.as_mut()?;
        if !self
            .value
            .begin_commit(TransactionId(draft.key.tx), self.value.draft.clone()?)
        {
            return None;
        }
        draft.phase = DraftPhase::Settling;
        draft.submitted_frame = frame;
        self.issue = None;
        Some(draft.key)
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

    fn conflict_update(&self, current: UiValue, revision: u64) -> Option<(UiValue, u64)> {
        if self.newer_than(revision) {
            self.superseding_observation()
        } else {
            Some((current, revision))
        }
    }

    fn conflict_issue(&self) -> WriteIssue {
        WriteIssue::Conflict {
            current: self.accepted.clone(),
            revision: self.revision,
        }
    }
}

impl std::ops::Deref for PortValueState {
    type Target = ControlledValue<UiValue>;

    fn deref(&self) -> &Self::Target {
        &self.value
    }
}

impl std::ops::DerefMut for PortValueState {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.value
    }
}

/// Drives one control's retained value and its settlement.
struct PortTransaction<'a> {
    id: ControlId,
    root: NodeId,
    property: Option<&'static str>,
    control: &'a mut PortValueState,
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
    Pending,
}

#[derive(Debug)]
pub(super) struct PendingScrubGroup {
    members: SmallVec<[ScrubGroupMember; 4]>,
}

#[derive(Debug)]
struct ScrubGroupMember {
    key: EditKey,
    state: ScrubGroupSettlement,
}

#[derive(Debug)]
enum ScrubGroupSettlement {
    Deferred(WriteRoute),
    Pending,
    Applied {
        value: UiValue,
        revision: u64,
        readback: bool,
    },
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
        tx: Option<TransactionId>,
    ) -> Option<EditKey> {
        if let Some(draft) = &self.control.draft {
            return (draft.key.seat == seat
                && draft.phase == DraftPhase::Editing
                && tx.is_none_or(|tx| draft.key.tx == tx.0)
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
            tx: tx.unwrap_or_else(TransactionId::allocate).0,
        };
        let value = self.control.accepted.clone();
        let mut session = EditSession::Idle;
        session.begin(TransactionId(key.tx), value.clone(), ());
        self.control.value.stage_draft(value);
        self.control.draft = Some(Draft {
            key,
            seat_stamp: tree.seat_stamp(seat),
            target,
            control_occupant,
            target_occupant,
            target_identity: tree.semantics_id(target),
            surface: tree.surface_origin(surface),
            surface_occupant,
            source,
            reason,
            intent: crate::write::EditIntent::Interaction,
            mode: DraftMode::Absolute,
            phase: DraftPhase::Editing,
            text: None,
            scrub: None,
            host_target: None,
            writer: None,
            address_revision: None,
            readback_prop: match self.control.port {
                ValuePort::AuthoredControlled { .. } => self.property,
                _ => None,
            },
            submitted_frame: 0,
            authored_begin: false,
            session,
        });
        Some(key)
    }

    fn start_writer(&mut self, tree: &mut UiTree, store: &DataStore, route: WriteRoute) -> bool {
        let Some(draft) = self.control.draft.as_mut() else {
            return false;
        };
        if draft.phase != DraftPhase::Editing {
            return false;
        }
        match route {
            WriteRoute::Local => true,
            WriteRoute::LocalPath(path) | WriteRoute::HostPath(path) => {
                if draft.host_target.is_some() {
                    return true;
                }
                let target = store
                    .vector_projection(path)
                    .map_or((path, None), |(path, channel)| (path, Some(channel)));
                let sent =
                    queue_path_edit(tree, target, draft, draft.begin_mode(), EditPhase::Begin);
                draft.host_target = sent.then_some(target);
                sent
            }
            WriteRoute::AuthoredRequest { .. } => {
                if draft.authored_begin {
                    return true;
                }
                let Some(value) = &self.control.value.draft else {
                    return false;
                };
                draft.authored_begin = dispatch_request_phase(
                    tree,
                    route,
                    draft,
                    value,
                    EditPhase::Begin,
                    draft.begin_mode(),
                );
                draft.authored_begin
            }
        }
    }

    fn pin_writer(&mut self, tree: &UiTree, store: &DataStore) -> Option<WriteRoute> {
        if !self.control.initialized
            || !self.control.writable()
            || self.control.port.is_secret(store)
        {
            return None;
        }
        let draft = self.control.draft.as_mut()?;
        if !draft.matches_nodes(tree, self.root) {
            return None;
        }
        let writer = draft
            .writer
            .unwrap_or_else(|| self.control.port.writer_authority(store));
        let route = self.control.port.route_for(writer)?;
        if draft.writer.is_none() {
            draft.writer = Some(writer);
            if let WriterAuthority::MountedLocalPath(path) = writer {
                draft.address_revision = store.revision(path);
            }
        }
        Some(route)
    }

    fn submit(
        &mut self,
        tree: &mut UiTree,
        store: &DataStore,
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
        let value = self.control.logical_draft()?.clone();
        if matches!(route, WriteRoute::Local) {
            self.control.local_edited = true;
            let revision = self.control.revision.wrapping_add(1);
            return Some((key, Submission::Accepted { value, revision }));
        }
        let needs_begin = draft.mode != DraftMode::Absolute
            || matches!(route, WriteRoute::LocalPath(_) | WriteRoute::HostPath(_));
        if needs_begin && !self.start_writer(tree, store, route) {
            return None;
        }
        let draft = self.control.draft.as_ref()?;
        if !dispatch_write_phase(tree, route, draft, &value, EditPhase::Commit) {
            return None;
        }
        self.control.mark_submitted(frame)?;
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
        control.readbacks.retain(|(expected, acknowledged)| {
            let matches =
                *expected == value && revision.is_none_or(|actual| actual == *acknowledged);
            let passed = revision.is_some_and(|actual| actual >= *acknowledged);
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
            let matching_proposal = control.value.awaits_receipt(TransactionId(key.tx))
                && control.value.draft.as_ref() == Some(&value);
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
        } else if matches!(control.issue, Some(WriteIssue::Conflict { .. })) {
            control.issue = None;
        }
        Observation::External { value, revision }
    }

    fn pending(&self, tree: &UiTree, key: EditKey) -> bool {
        self.control.draft.as_ref().is_some_and(|draft| {
            draft.key == key
                && draft.phase != DraftPhase::Editing
                && draft.matches_nodes(tree, self.root)
        }) && self.control.value.awaits_receipt(TransactionId(key.tx))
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
        self.control.issue = None;
        let current = !self.control.newer_than(revision);
        if !self.control.value.finish_commit(TransactionId(key.tx)) {
            self.control.value.cancel_draft();
        }
        if readback && current {
            if self.control.observed_revision.is_none() {
                self.control.readbacks.clear();
            }
            if self.control.observed != *value
                || !self.control.readbacks.is_empty()
                    && self.control.observed_revision != Some(revision)
            {
                self.control.readbacks.push((value.clone(), revision));
            }
        }
        Some((draft.source, draft.reason, current))
    }

    fn reject(&mut self, key: EditKey, issue: WriteIssue) {
        self.control.value.settle_rejected(TransactionId(key.tx));
        let accepted = self.control.accepted.clone();
        if let Some(draft) = self.control.draft.as_mut().filter(|draft| draft.key == key)
            && draft.phase != DraftPhase::Editing
        {
            draft.reopen(accepted);
        }
        self.control.issue = Some(issue);
    }

    fn cancel(&mut self, invalidate: bool) -> Option<Draft> {
        if invalidate {
            self.control.generation = self.control.generation.wrapping_add(1);
            self.control.readbacks.clear();
        }
        self.control.value.cancel_draft();
        let draft = self.control.draft.take()?;
        self.control.issue = None;
        Some(draft)
    }

    fn cancel_action(
        &mut self,
        tree: &mut UiTree,
        invalidate: bool,
        reason: ChangeReason,
    ) -> Option<Draft> {
        let value = self.control.value.draft.clone();
        let mut draft = self.cancel(invalidate)?;
        draft.reason = reason;
        self.control.reason = reason;
        draft.session.cancel(TransactionId(draft.key.tx));
        tree.cancel_authored_transaction(self.root, TransactionId(draft.key.tx));
        let mut retracted_commit = false;
        let mut queued_cancel = false;
        tree.retain_actions(|action| match action {
            UiAction::SetPath {
                source,
                seat,
                tx,
                phase,
                ..
            } => {
                let owned = (*source, *seat, tx.0) == (self.root, draft.key.seat, draft.key.tx);
                retracted_commit |= owned && *phase == EditPhase::Commit;
                queued_cancel |= owned && *phase == EditPhase::Cancel;
                *phase == EditPhase::Cancel || !owned
            }
            UiAction::Trigger {
                source, seat, tx, ..
            } => (*source, *seat, tx.0) != (self.root, draft.key.seat, draft.key.tx),
            _ => true,
        });
        // A pending receipt can be abandoned after the host has received the Commit.
        // A Commit still in the queue is replaced by a Cancel.
        if let Some(target) = draft.host_target
            && !queued_cancel
            && (draft.phase == DraftPhase::Editing || retracted_commit)
        {
            let mode = draft.mode.baseline(|| UiValue::Null);
            queue_path_edit(tree, target, &draft, mode, EditPhase::Cancel);
        }
        if draft.authored_begin
            && let (Some(route), Some(value)) = (
                draft
                    .writer
                    .and_then(|writer| self.control.port.route_for(writer)),
                value,
            )
        {
            let mode = draft.mode.baseline(|| value.clone());
            dispatch_request_phase(tree, route, &draft, &value, EditPhase::Cancel, mode);
        }
        Some(draft)
    }

    fn preview(&mut self, tree: &mut UiTree, proposal: EditProposal) -> Option<EditKey> {
        let draft = self.control.draft.as_mut()?;
        if draft.phase != DraftPhase::Editing || !draft.matches_nodes(tree, self.root) {
            return None;
        }
        draft.mode = DraftMode::from(proposal.mode());
        draft.reason = proposal.reason;
        draft.text = None;
        if proposal.phase == EditPhase::Live {
            draft.session.update_live(TransactionId(draft.key.tx), ());
            if (draft.host_target.is_some() || draft.authored_begin)
                && let Some(route) = draft
                    .writer
                    .and_then(|writer| self.control.port.route_for(writer))
            {
                dispatch_write_phase(tree, route, draft, &proposal.value, EditPhase::Live);
            }
        }
        let key = draft.key;
        self.control.value.stage_draft(proposal.value);
        Some(key)
    }
}

/// The built-in primary value protocol for an independently mounted controller.
///
/// Synchronize [`MountedParts`] and then call [`Self::sync`] after mount changes or
/// store flushes. A transition can inspect [`Self::view`] and submit a proposal
/// through this port. Keep the returned edit key when the host will settle the write.
#[derive(Debug)]
pub struct ControlledPort {
    id: ControlId,
    root: NodeId,
    spec: ControlPortSpec,
    fallback: UiValue,
    state: PortValueState,
    capture: Option<(EditKey, PointerCapture, TransactionId)>,
    parts_generation: u32,
    frame: u64,
    owner: Option<(TreeId, StoreId)>,
}

impl ControlledPort {
    /// Creates a port for a custom root. Call [`Self::sync`] before admitting edits.
    ///
    /// The fallback supplies the initial local value when the mount provides no default.
    pub fn new(root: NodeId, spec: ControlPortSpec, fallback: UiValue) -> Self {
        let id = ControlId::from(root.data());
        Self {
            id,
            root,
            spec,
            fallback,
            state: PortValueState::new(id),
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
            property: Some(self.spec.name),
            control: &mut self.state,
        }
    }

    /// Returns the value source and write route resolved on the last sync.
    pub fn port(&self) -> &ValuePort {
        &self.state.port
    }
    /// Returns the revision of the current accepted value.
    pub fn revision(&self) -> u64 {
        self.state.revision
    }
    /// Returns the key of the active or submitted edit for later phases and receipts.
    pub fn edit_key(&self) -> Option<EditKey> {
        self.state.edit_key()
    }
    /// Returns a retained rejection or conflict for the controller to project.
    pub fn issue(&self) -> Option<&WriteIssue> {
        self.state.issue.as_ref()
    }
    /// Returns the current edit phase, including while waiting for a receipt.
    pub fn draft_phase(&self) -> Option<DraftPhase> {
        Some(self.state.draft.as_ref()?.phase)
    }

    /// Supplies the accepted value, visible preview, and write eligibility to a transition.
    pub fn view(&self) -> crate::ControlReadView<'_> {
        crate::ControlReadView {
            accepted: &self.state.accepted,
            displayed: self
                .state
                .controlled_value()
                .draft
                .unwrap_or(&self.state.accepted),
            writable: self.state.initialized && self.state.writable(),
        }
    }

    /// Borrows the accepted value and any draft still visible in this frame.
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
        let port = ValuePort::resolve_live(tree, store, mount, self.root, self.id, self.spec);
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
        let value = authored_read(
            &port,
            ControlMount::Source(mount),
            store,
            self.root,
            self.spec,
            fallback,
        );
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
        if let Some(draft) = self.state.draft.as_ref()
            && let Some(receipt) =
                store.edit_settlement_for(draft.control_occupant, TransactionId(draft.key.tx))
        {
            let key = draft.key;
            match receipt.outcome {
                SettlementOutcome::Applied { revision } => {
                    let (value, revision) = self
                        .state
                        .published_readback(store, mount, self.root, revision);
                    self.accept(tree, key, value, revision, false);
                }
                SettlementOutcome::Rejected | SettlementOutcome::Superseded => {
                    self.transaction().reject(key, publication_rejection());
                }
                SettlementOutcome::Retired => {
                    self.cancel(tree, ChangeReason::CaptureLost, true);
                }
            }
        }
        true
    }

    /// Admits a Begin proposal, captures the accepted baseline, and pins its writer.
    ///
    /// Use the returned key with [`Self::live`], [`Self::capture`], or [`Self::commit`].
    /// An ineligible origin, stale binding, or unavailable writer returns `None`.
    pub fn begin(
        &mut self,
        tree: &mut UiTree,
        store: &DataStore,
        parts: &MountedParts,
        origin: EditOrigin,
        proposal: EditProposal,
    ) -> Option<EditKey> {
        if proposal.phase != EditPhase::Begin {
            return None;
        }
        let key = self.prepare_edit(tree, store, parts, origin, &proposal)?;
        let mut transaction = self.transaction();
        if transaction.preview(tree, proposal).is_some()
            && let Some(route) = transaction.pin_writer(tree, store)
            && transaction.start_writer(tree, store, route)
        {
            return Some(key);
        }
        self.cancel(tree, ChangeReason::Programmatic, false);
        None
    }

    fn prepare_edit(
        &mut self,
        tree: &mut UiTree,
        store: &DataStore,
        parts: &MountedParts,
        origin: EditOrigin,
        proposal: &EditProposal,
    ) -> Option<EditKey> {
        if self.owner != Some((tree.id(), store.id())) {
            return None;
        }
        self.cancel_lost_capture(tree);
        if self.state.draft.is_some()
            || parts.root() != self.root
            || parts.binding_generation() != self.parts_generation
            || !parts.owns(tree, origin.target)
            || !self.accepts_proposal(proposal)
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
        self.transaction()
            .begin(tree, origin, proposal.reason, None)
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

    /// Applies a Live proposal for the same edit and forwards it to the writer when routed.
    ///
    /// Returns `None` if the proposal or edit key is no longer admissible.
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

    /// Submits a Commit proposal for the given edit key before releasing its capture.
    ///
    /// Local writes can settle immediately. For a pending host write, use the returned
    /// key to deliver the receipt through [`Self::acknowledge_write`].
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
        let frame = self.frame;
        let mut transaction = self.transaction();
        let route = transaction.pin_writer(tree, store)?;
        transaction.preview(tree, proposal)?;
        let (key, submission) = transaction.submit(tree, store, route, frame)?;
        self.release_capture(tree);
        match submission {
            Submission::Accepted { value, revision } => {
                self.accept(tree, key, value, revision, false);
            }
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
        proposal: EditProposal,
    ) -> Option<EditKey> {
        if proposal.phase != EditPhase::Commit {
            return None;
        }
        let key = self.prepare_edit(tree, store, parts, origin, &proposal)?;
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
            && (matches!(proposal.mode(), EditMode::Absolute(_))
                || matches!(self.spec.kind, PortKind::Number | PortKind::Scalar))
    }

    /// Advances the frame number. Returns whether a submitted preview retired in this frame.
    pub fn tick(&mut self, frame: u64) -> bool {
        if frame <= self.frame {
            return false;
        }
        self.frame = frame;
        let Some(draft) = self.state.draft.as_mut() else {
            return false;
        };
        draft.advance(frame)
    }

    /// Cancels an edit after its active capture has been lost.
    ///
    /// Pass the token from [`Self::capture`]. A stale token or one that is still held is ignored.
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

    /// Releases capture and cancels any tracked edit, returning its retired key.
    ///
    /// Use `invalidate` when retiring the binding to also rotate its generation and
    /// discard readbacks for it.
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

    /// Retires the attachment, cancels its edit, and releases ownership of the tree and store.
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
                if let Some((current, revision)) = self.state.conflict_update(current, revision) {
                    self.state.publish(
                        current,
                        revision,
                        ChangeSource::Programmatic,
                        ChangeReason::External,
                    );
                }
                let issue = self.state.conflict_issue();
                self.transaction().reject(key, issue);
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
    mount: ControlMount<'_>,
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
    pub(super) fn mark_submitted(&mut self, tree: &mut UiTree, id: ControlId) -> Option<EditKey> {
        let control = self.controls.get_mut(id)?;
        let key = control.value_state.mark_submitted(self.frame)?;
        tree.request_anim_frame(control.root);
        Some(key)
    }

    pub(super) fn settle_published_edits(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        mount: &MountedBlueprint,
        settlements: &[EditSettlement],
    ) {
        let cached: SmallVec<[_; 4]> = self
            .active_edits
            .iter()
            .filter_map(|&id| {
                let control = &self.controls[id];
                let draft = control.draft.as_ref()?;
                let tx = TransactionId(draft.key.tx);
                if control.mount_instance != Some(mount.root_instance())
                    || !control.waiting_for_receipt()
                    || !control.value_state.awaits_receipt(tx)
                {
                    return None;
                }
                store.take_edit_settlement_for(draft.control_occupant, tx)
            })
            .collect();
        for EditSettlement {
            tx,
            occupant,
            outcome,
        } in settlements.iter().copied().chain(cached)
        {
            if self.settle_collection_open_request(tree, occupant, tx, outcome) {
                continue;
            }
            let Some(id) = self.mount_control(mount.root_instance(), occupant.node) else {
                if mount.is_live_node(occupant.node) {
                    self.settle_native_text_commit(tree, occupant, tx, outcome);
                }
                continue;
            };
            let control = &self.controls[id];
            let Some(draft) = control.draft.as_ref().filter(|draft| {
                draft.key.tx == tx.0
                    && draft.control_occupant == occupant
                    && control.waiting_for_receipt()
                    && control.value_state.awaits_receipt(tx)
            }) else {
                continue;
            };
            let key = draft.key;
            if !draft.matches_nodes(tree, occupant.node) {
                self.settle_range_focus(tree, key, SettlementOutcome::Retired);
                self.settle_choice_activation(tree, store, key, SettlementOutcome::Retired);
                self.cancel_edit(tree, id, true, ChangeReason::CaptureLost);
                continue;
            }
            if self.settle_scrub_group_publication(tree, store, mount, key, outcome)
                || self.settle_menu_radio_publication(tree, store, mount, key, outcome)
            {
                continue;
            }
            match outcome {
                SettlementOutcome::Applied { revision } => {
                    let control = &self.controls[id];
                    let (value, revision) = control.value_state.published_readback(
                        store,
                        mount,
                        control.root,
                        revision,
                    );
                    self.accept(tree, store, key, value, revision, false);
                }
                SettlementOutcome::Rejected | SettlementOutcome::Superseded => {
                    self.reject(tree, key, publication_rejection());
                    self.mark_field_submit_receipt(key, outcome);
                    self.settle_range_focus(tree, key, outcome);
                    self.settle_tab_activation(tree, store, key, outcome);
                    self.settle_choice_activation(tree, store, key, outcome);
                    self.resume_pin_edit(tree, store, key);
                }
                SettlementOutcome::Retired => {
                    self.settle_range_focus(tree, key, outcome);
                    self.settle_choice_activation(tree, store, key, outcome);
                    self.cancel_edit(tree, id, true, ChangeReason::CaptureLost);
                }
            }
            self.project(tree, id);
        }
    }

    fn controlled_port(&mut self, id: ControlId) -> Option<PortTransaction<'_>> {
        let control = self.controls.get_mut(id)?;
        Some(PortTransaction {
            id,
            root: control.root,
            property: control.spec.value_port().map(|port| port.name),
            control: &mut control.value_state,
        })
    }

    pub(super) fn sync_port(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        mount: ControlMount<'_>,
        id: ControlId,
        session_reset: bool,
        same_module: bool,
    ) {
        let Some(spec) = self.controls[id].spec.value_port() else {
            return;
        };
        let editor_changed = self.configure_text_field(tree, store, mount, id);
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
            ValuePort::resolve_live_mount(tree, store, mount, root, id, spec)
        };
        let initial = !control.initialized;
        let port_changed = control.port != next;
        // Structural publication can renew the handler generation while the original
        // request is already with the host. Keep its receipt tied to the live occupants.
        let keeps_receipt = port_changed
            && same_module
            && !editor_changed
            && !session_reset
            && matches!(
                (&control.port, &next),
                (
                    ValuePort::AuthoredControlled { read, request, .. },
                    ValuePort::AuthoredControlled { read: next_read, request: next_request, .. },
                ) if read == next_read && request == next_request
            )
            && control.draft.as_ref().is_some_and(|draft| {
                control.awaits_receipt(TransactionId(draft.key.tx))
                    && draft.matches_nodes(tree, root)
                    && !tree
                        .queued_authored_input()
                        .0
                        .iter()
                        .any(|(_, request)| request.tx.0 == draft.key.tx)
            });
        let rebound = port_changed && !keeps_receipt;
        let changed = initial || rebound || editor_changed || session_reset;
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
        if (rebound || editor_changed) && !initial && !session_reset {
            self.cancel(tree, id, true);
        }
        let revision = next.revision(store);
        let secret = next.is_secret(store) || self.pin_input_has_private_editor(id);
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
        let value = if unbound_field || secret {
            Some(UiValue::Null)
        } else {
            let fallback = (changed || !control.value_state.local_edited)
                .then(|| control.behavior.default_value());
            authored_read(&next, mount, store, root, spec, fallback)
        };
        control.value_state.rebind(next, changed, secret);
        let Some(value) = value else {
            self.normalize_edited_pin_input(id);
            return;
        };
        // An unset or invalid external value does not replace a switch's accepted state.
        let value = if control.spec.kind == ControlKind::Switch && !control.accepts_value(&value) {
            if !initial {
                return;
            }
            control.behavior.default_value()
        } else {
            value
        };
        let value = self.normalize_pin_input_value(id, value);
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
                if self.has_pending_menu_radio_edit(key) {
                    self.settle_menu_radio_receipt(
                        tree,
                        store,
                        key,
                        WriteOutcome::Accepted {
                            canonical: value,
                            revision,
                        },
                        false,
                    );
                } else if self.scrub_group_pending(key) {
                    self.settle_scrub_group_receipt(
                        tree,
                        store,
                        key,
                        WriteOutcome::Accepted {
                            canonical: value,
                            revision,
                        },
                        false,
                    );
                } else {
                    self.accept(tree, store, key, value, revision, false);
                }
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
        self.begin_edit_in(tree, id, origin, reason, None)
    }

    pub(super) fn begin_edit_in(
        &mut self,
        tree: &mut UiTree,
        id: ControlId,
        origin: EditOrigin,
        reason: ChangeReason,
        tx: Option<TransactionId>,
    ) -> Option<EditKey> {
        self.retire_stale_edit(tree, id);
        let key = self.controlled_port(id)?.begin(tree, origin, reason, tx)?;
        self.active_edits.insert(id);
        Some(key)
    }

    pub(super) fn retire_stale_edit(&mut self, tree: &mut UiTree, id: ControlId) {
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
        self.reconcile_number_step_holds(tree);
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
        let mut numbers: SmallVec<[_; 4]> = self
            .active_edits
            .iter()
            .copied()
            .filter(|&id| {
                self.controls.get(id).is_some_and(|control| {
                    control.spec.kind == ControlKind::DragNumber
                        && control.draft.as_ref().is_some_and(|draft| {
                            (draft.scrub.is_some() || draft.text.is_some())
                                && draft.phase == DraftPhase::Editing
                        })
                })
            })
            .collect();
        for &id in self.scrubs.values() {
            if !numbers.contains(&id) {
                numbers.push(id);
            }
        }
        for id in numbers {
            self.sync_number_edit(tree, id);
        }
    }

    pub(super) fn start_host_edit(&mut self, tree: &mut UiTree, store: &DataStore, id: ControlId) {
        if let Some(route) = self.pin_writer(tree, store, id)
            && let Some(mut port) = self.controlled_port(id)
        {
            port.start_writer(tree, store, route);
        }
    }

    pub(super) fn submit_menu_radio_group(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        winner: EditKey,
        loser: EditKey,
    ) -> Option<EditKey> {
        let routes = [
            self.pin_writer(tree, store, loser.control)?,
            self.pin_writer(tree, store, winner.control)?,
        ];
        // Local slots stay staged until their peer settles. Bound paths can share the
        // publication transaction or the host transaction. Authored handlers settle
        // their effects independently, so a group can use at most one with a local slot.
        let compatible = match routes {
            [WriteRoute::Local, _] | [_, WriteRoute::Local] => true,
            [WriteRoute::LocalPath(a), WriteRoute::LocalPath(b)]
            | [WriteRoute::HostPath(a), WriteRoute::HostPath(b)] => a != b,
            _ => false,
        };
        if !compatible {
            return None;
        }
        let mut group = RadioGroupEdit {
            members: [loser, winner].map(|key| RadioEdit {
                key,
                state: RadioEditState::Pending,
            }),
        };
        for (member, route) in group.members.iter_mut().zip(routes) {
            let Some(state) = self.submit_menu_radio_member(tree, store, member.key, route) else {
                self.cancel_radio_group_edit(tree, group);
                return None;
            };
            member.state = state;
        }
        self.advance_menu_radio_group(tree, store, group)
            .then_some(winner)
    }

    fn submit_menu_radio_member(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        key: EditKey,
        route: WriteRoute,
    ) -> Option<RadioEditState> {
        if matches!(route, WriteRoute::Local) {
            // A local slot participates in the same receipt barrier as its peer.
            let revision = self.controls[key.control].revision.wrapping_add(1);
            self.mark_submitted(tree, key.control)?;
            return Some(RadioEditState::Applied {
                revision,
                readback: false,
            });
        }
        let frame = self.frame;
        let (submitted, outcome) = self
            .controlled_port(key.control)?
            .submit(tree, store, route, frame)?;
        debug_assert_eq!(submitted, key);
        debug_assert!(matches!(outcome, Submission::Pending));
        Some(RadioEditState::Pending)
    }

    fn settle_menu_radio_publication(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        mount: &MountedBlueprint,
        key: EditKey,
        outcome: SettlementOutcome,
    ) -> bool {
        if !self.has_pending_menu_radio_edit(key) {
            return false;
        }
        let outcome = match outcome {
            SettlementOutcome::Applied { revision } => {
                let control = &self.controls[key.control];
                let (canonical, revision) =
                    control
                        .value_state
                        .published_readback(store, mount, control.root, revision);
                WriteOutcome::Accepted {
                    canonical,
                    revision,
                }
            }
            SettlementOutcome::Retired
            | SettlementOutcome::Rejected
            | SettlementOutcome::Superseded => {
                if let Some(group) = self.take_radio_group_edit(key) {
                    self.cancel_radio_group_edit(tree, group);
                }
                if outcome != SettlementOutcome::Retired {
                    self.controls[key.control].issue = Some(publication_rejection());
                    self.project(tree, key.control);
                }
                return true;
            }
        };
        self.settle_menu_radio_receipt(tree, store, key, outcome, false);
        true
    }

    /// Buffers the two terminal receipts until the original opening can publish one selection.
    pub(super) fn settle_menu_radio_receipt(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        key: EditKey,
        outcome: WriteOutcome,
        readback: bool,
    ) -> Option<bool> {
        let mut group = self.take_radio_group_edit(key)?;
        let index = usize::from(group.members[1].key == key);
        let canonical_is_bool = match &outcome {
            WriteOutcome::Accepted { canonical, .. } => canonical.as_bool().is_some(),
            WriteOutcome::Conflict { current, .. } => current.as_bool().is_some(),
            WriteOutcome::Rejected(_) => true,
        };
        if !matches!(group.members[index].state, RadioEditState::Pending) || !canonical_is_bool {
            self.menu_radio_group_mut(key.control)?.pending = Some(group);
            return Some(false);
        }
        if !self.controlled_port(key.control)?.pending(tree, key) {
            self.cancel_radio_group_edit(tree, group);
            return Some(false);
        }
        let issue = match outcome {
            WriteOutcome::Accepted {
                canonical: UiValue::Bool(checked),
                revision,
            } if checked == (index == 1) => {
                group.members[index].state = RadioEditState::Applied { revision, readback };
                self.advance_menu_radio_group(tree, store, group);
                return Some(true);
            }
            WriteOutcome::Accepted {
                canonical: current,
                revision,
            }
            | WriteOutcome::Conflict { current, revision } => {
                WriteIssue::Conflict { current, revision }
            }
            WriteOutcome::Rejected(rejection) => WriteIssue::Rejected(rejection),
        };
        self.cancel_radio_group_edit(tree, group);
        if let WriteIssue::Conflict { current, revision } = &issue
            && !self.controls[key.control].value_state.newer_than(*revision)
        {
            self.publish_value_with_reason(
                key.control,
                current.clone(),
                *revision,
                ChangeSource::Programmatic,
                ChangeReason::External,
            );
            self.sync_menu_radio(tree, store, key.control, false);
        }
        self.controls[key.control].issue = Some(issue);
        self.project(tree, key.control);
        Some(true)
    }

    fn advance_menu_radio_group(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        group: RadioGroupEdit,
    ) -> bool {
        let [loser, winner] = group.members.map(|member| member.key);
        for RadioEdit { key, state } in group.members {
            let current = self.controls.get(key.control).is_some_and(|control| {
                control.draft.as_ref().is_some_and(|draft| {
                    draft.key == key && draft.matches_nodes(tree, control.root)
                }) && match state {
                    RadioEditState::Applied { revision, .. } => {
                        !control.value_state.newer_than(revision)
                    }
                    RadioEditState::Pending => true,
                }
            });
            if !current {
                self.cancel_radio_group_edit(tree, group);
                return false;
            }
        }
        if group
            .members
            .iter()
            .any(|member| matches!(member.state, RadioEditState::Pending))
        {
            if let Some(radio_group) = self.menu_radio_group_mut(winner.control) {
                radio_group.pending = Some(group);
                return true;
            }
            self.cancel_radio_group_edit(tree, group);
            return false;
        }

        for (key, checked) in [(loser, false), (winner, true)] {
            let member = &group.members[usize::from(checked)];
            let RadioEditState::Applied { revision, readback } = member.state else {
                unreachable!("all radio writes settled");
            };
            let control = &mut self.controls[key.control];
            if control
                .draft
                .as_ref()
                .is_some_and(|draft| draft.writer == Some(WriterAuthority::LocalSlot))
            {
                control.value_state.local_edited = true;
            }
            self.accept(tree, store, key, UiValue::Bool(checked), revision, readback);
            self.project(tree, key.control);
        }
        true
    }

    fn pin_writer(
        &mut self,
        tree: &UiTree,
        store: &DataStore,
        id: ControlId,
    ) -> Option<WriteRoute> {
        if !self.owns(tree, store) {
            return None;
        }
        self.controlled_port(id)?.pin_writer(tree, store)
    }

    pub(super) fn preview_edit(
        &mut self,
        tree: &mut UiTree,
        id: ControlId,
        proposal: EditProposal,
    ) -> Option<EditKey> {
        self.controlled_port(id)?.preview(tree, proposal)
    }

    fn submit_route(
        &mut self,
        tree: &UiTree,
        store: &DataStore,
        id: ControlId,
    ) -> Option<WriteRoute> {
        let control = self.controls.get(id)?;
        if !control.accepts_edit(control.draft_value()?)
            || control
                .part(INPUT)
                .is_some_and(|node| tree.marked_range_utf16(node).is_some())
        {
            return None;
        }
        self.pin_writer(tree, store, id)
    }

    pub(super) fn submit(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        id: ControlId,
    ) -> Option<EditKey> {
        let route = self.submit_route(tree, store, id)?;
        let frame = self.frame;
        let (key, submission) = self
            .controlled_port(id)?
            .submit(tree, store, route, frame)?;
        match submission {
            Submission::Accepted { value, revision } => {
                self.accept(tree, store, key, value, revision, false);
            }
            Submission::Pending => {}
        }
        self.project(tree, id);
        Some(key)
    }

    pub(super) fn submit_scrub_group(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        ids: &[ControlId],
    ) -> bool {
        if let [id] = *ids {
            return self.submit(tree, store, id).is_some();
        }
        let Some(members) = ids
            .iter()
            .map(|&id| {
                Some(ScrubGroupMember {
                    key: self.controls.get(id)?.edit_key()?,
                    state: ScrubGroupSettlement::Deferred(self.submit_route(tree, store, id)?),
                })
            })
            .collect::<Option<SmallVec<_>>>()
        else {
            return false;
        };
        self.advance_scrub_settlement(tree, store, PendingScrubGroup { members })
    }

    fn advance_scrub_settlement(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        mut group: PendingScrubGroup,
    ) -> bool {
        use ScrubGroupSettlement::{Applied, Deferred, Pending};

        // All host proposals use one transaction ID. The local publication spine
        // settles mounted paths atomically and host sinks settle external targets.
        let host = group.members.iter().any(|member| {
            matches!(
                member.state,
                Deferred(WriteRoute::HostPath(_) | WriteRoute::AuthoredRequest { .. })
            )
        });
        if !group.members.iter().all(|member| {
            self.controls
                .get(member.key.control)
                .is_some_and(|control| {
                    control.writable()
                        && control.draft.as_ref().is_some_and(|draft| {
                            draft.key == member.key
                                && draft.matches_nodes(tree, control.root)
                                && match member.state {
                                    Applied { revision, .. } => {
                                        !control.value_state.newer_than(revision)
                                    }
                                    Deferred(WriteRoute::LocalPath(path)) => {
                                        draft.address_revision == store.revision(path)
                                    }
                                    _ => true,
                                }
                        })
                })
        }) {
            self.cancel_pending_scrub_group(tree, group, None, ChangeReason::CaptureLost);
            return false;
        }
        // Host-bound members settle before writing any mounted local peers.
        let wait_for_host = host
            || group
                .members
                .iter()
                .any(|member| matches!(member.state, Pending));
        for member in &mut group.members {
            let Deferred(route) = member.state else {
                continue;
            };
            if wait_for_host && matches!(route, WriteRoute::LocalPath(_)) {
                continue;
            }
            let id = member.key.control;
            if matches!(route, WriteRoute::Local) {
                let control = &self.controls[id];
                let value = control.draft_value().cloned().unwrap_or_default();
                let revision = control.revision.wrapping_add(1);
                if self.mark_submitted(tree, id).is_none() {
                    self.cancel_pending_scrub_group(tree, group, None, ChangeReason::CaptureLost);
                    return false;
                }
                member.state = Applied {
                    value,
                    revision,
                    readback: false,
                };
            } else {
                let frame = self.frame;
                if self
                    .controlled_port(id)
                    .and_then(|mut port| port.submit(tree, store, route, frame))
                    .is_none()
                {
                    self.cancel_pending_scrub_group(tree, group, None, ChangeReason::CaptureLost);
                    return false;
                }
                member.state = Pending;
            }
        }
        if group
            .members
            .iter()
            .any(|member| matches!(member.state, Pending))
        {
            self.pending_scrub_groups
                .insert(TransactionId(group.members[0].key.tx), group);
            return true;
        }
        for member in group.members {
            let Applied {
                value,
                revision,
                readback,
            } = member.state
            else {
                unreachable!("a ready scrub group has all terminal receipts");
            };
            let key = member.key;
            let control = &mut self.controls[key.control];
            if control.port.mode() == PortMode::Local {
                control.value_state.local_edited = true;
            }
            self.accept(tree, store, key, value, revision, readback);
            self.project(tree, key.control);
        }
        true
    }

    fn scrub_group_pending(&self, key: EditKey) -> bool {
        self.pending_scrub_groups
            .get(&TransactionId(key.tx))
            .is_some_and(|group| group.members.iter().any(|member| member.key == key))
    }

    fn settle_scrub_group_publication(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        mount: &MountedBlueprint,
        key: EditKey,
        outcome: SettlementOutcome,
    ) -> bool {
        if !self.scrub_group_pending(key) {
            return false;
        }
        let SettlementOutcome::Applied { revision } = outcome else {
            self.cancel_edit(tree, key.control, true, ChangeReason::CaptureLost);
            if outcome != SettlementOutcome::Retired {
                self.controls[key.control].issue = Some(publication_rejection());
            }
            self.project(tree, key.control);
            return true;
        };
        let control = &self.controls[key.control];
        let (canonical, revision) =
            control
                .value_state
                .published_readback(store, mount, control.root, revision);
        self.settle_scrub_group_receipt(
            tree,
            store,
            key,
            WriteOutcome::Accepted {
                canonical,
                revision,
            },
            false,
        );
        true
    }

    fn settle_scrub_group_receipt(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        key: EditKey,
        outcome: WriteOutcome,
        readback: bool,
    ) -> Option<bool> {
        if !self.scrub_group_pending(key) {
            return None;
        }
        if !self
            .controlled_port(key.control)
            .is_some_and(|port| !port.control.port.is_secret(store) && port.pending(tree, key))
        {
            let group = self.pending_scrub_groups.remove(&TransactionId(key.tx))?;
            self.cancel_pending_scrub_group(tree, group, None, ChangeReason::CaptureLost);
            return Some(false);
        }
        let control = &self.controls[key.control];
        let state = match outcome {
            WriteOutcome::Accepted {
                canonical,
                revision,
            } if control.accepts_value(&canonical) => Ok(ScrubGroupSettlement::Applied {
                value: canonical,
                revision,
                readback,
            }),
            WriteOutcome::Conflict { current, revision } if control.accepts_value(&current) => {
                Err(WriteIssue::Conflict { current, revision })
            }
            WriteOutcome::Rejected(rejection) => Err(WriteIssue::Rejected(rejection)),
            _ => return Some(false),
        };
        let tx = TransactionId(key.tx);
        let mut group = self.pending_scrub_groups.remove(&tx)?;
        let member = group.members.iter_mut().find(|member| member.key == key)?;
        if !matches!(member.state, ScrubGroupSettlement::Pending) {
            self.pending_scrub_groups.insert(tx, group);
            return Some(false);
        }
        match state {
            Ok(state) => {
                member.state = state;
                self.advance_scrub_settlement(tree, store, group);
            }
            Err(issue) => {
                self.cancel_pending_scrub_group(tree, group, None, ChangeReason::Drag);
                if let WriteIssue::Conflict { current, revision } = &issue
                    && !self.controls[key.control].value_state.newer_than(*revision)
                {
                    self.publish_value_with_reason(
                        key.control,
                        current.clone(),
                        *revision,
                        ChangeSource::Programmatic,
                        ChangeReason::External,
                    );
                }
                self.controls[key.control].issue = Some(issue);
                self.project(tree, key.control);
            }
        }
        Some(true)
    }

    fn cancel_pending_scrub_group(
        &mut self,
        tree: &mut UiTree,
        group: PendingScrubGroup,
        except: Option<EditKey>,
        reason: ChangeReason,
    ) {
        for member in group.members {
            let key = member.key;
            if Some(key) != except
                && self
                    .controls
                    .get(key.control)
                    .and_then(crate::ControlState::edit_key)
                    == Some(key)
            {
                self.cancel_edit(tree, key.control, false, reason);
                self.project(tree, key.control);
            }
        }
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
            _ => (EditPhase::Commit, draft.edit_mode(control.draft_value()?)),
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
        if self.scrub_group_pending(key) {
            return self
                .settle_scrub_group_receipt(tree, store, key, outcome, true)
                .unwrap_or(false);
        }
        if let Some(settled) =
            self.settle_menu_radio_receipt(tree, store, key, outcome.clone(), true)
        {
            return settled;
        }
        let Some(port) = self.controlled_port(key.control) else {
            return false;
        };
        if port.control.port.is_secret(store) || !port.pending(tree, key) {
            return false;
        }
        let outcome = match outcome {
            WriteOutcome::Accepted {
                canonical,
                revision,
            } if self.controls[key.control].accepts_value(&canonical) => {
                self.accept(tree, store, key, canonical, revision, true);
                None
            }
            WriteOutcome::Rejected(rejection) => {
                self.reject(tree, key, WriteIssue::Rejected(rejection));
                Some(SettlementOutcome::Rejected)
            }
            WriteOutcome::Conflict { current, revision }
                if self.controls[key.control].accepts_value(&current) =>
            {
                if let Some((current, revision)) = self.controls[key.control]
                    .value_state
                    .conflict_update(current, revision)
                {
                    self.publish_value_with_reason(
                        key.control,
                        current,
                        revision,
                        ChangeSource::Programmatic,
                        ChangeReason::External,
                    );
                }
                let issue = self.controls[key.control].value_state.conflict_issue();
                self.reject(tree, key, issue);
                Some(SettlementOutcome::Superseded)
            }
            _ => return false,
        };
        if let Some(outcome) = outcome {
            self.mark_field_submit_receipt(key, outcome);
            self.settle_range_focus(tree, key, outcome);
            self.settle_tab_activation(tree, store, key, outcome);
            self.settle_choice_activation(tree, store, key, outcome);
            self.resume_pin_edit(tree, store, key);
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
        let mut updated = SmallVec::<[ControlId; 4]>::new();
        for &id in &self.active_edits {
            if self
                .controls
                .get_mut(id)
                .and_then(|control| control.draft.as_mut())
                .is_some_and(|draft| draft.advance(frame))
            {
                updated.push(id);
            }
        }
        for id in updated {
            self.project(tree, id);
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
        let pin = self.controls[key.control].spec.kind == ControlKind::PinInput;
        let was_complete = pin && self.pin_input_is_complete(key.control);
        let reset = self.controls[key.control]
            .draft
            .as_ref()
            .is_some_and(|draft| draft.intent == crate::write::EditIntent::FormReset);
        let Some((source, reason, current)) = self
            .controlled_port(key.control)
            .and_then(|mut port| port.accept(tree, key, &value, revision, readback))
        else {
            return;
        };
        self.active_edits.remove(&key.control);
        if self.controls[key.control].value_state.readbacks.is_empty() {
            self.controls_with_readbacks.remove(&key.control);
        } else {
            self.controls_with_readbacks.insert(key.control);
        }
        let outcome = if current {
            SettlementOutcome::Applied { revision }
        } else {
            SettlementOutcome::Superseded
        };
        self.mark_field_submit_receipt(key, outcome);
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
        if !pin
            && !self
                .collection(key.control)
                .is_some_and(|collection| collection.preserves_editor_on_accept(tree, key))
            && let Some(input) = control.part(INPUT)
        {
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
            if pin && changed && !was_complete && !reset {
                self.emit_pin_input_complete(tree, key, source);
            }
            self.collection_accepted(tree, key);
            self.menu_value_accepted(tree, store, key);
        }
        if let Some(switch) = self.finish_menu_write(tree, key, closed) {
            self.project(tree, key.control);
            self.finish_menu_switch(tree, store, switch, true);
        }
        self.settle_range_focus(tree, key, outcome);
        self.settle_tab_activation(tree, store, key, outcome);
        self.settle_choice_activation(tree, store, key, outcome);
        self.resume_pin_edit(tree, store, key);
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
            self.sync_port(tree, store, ControlMount::Source(mount), id, false, true);
            self.project(tree, id);
        }
        Ok(())
    }

    /// Cancels controller edits and invalidates pending receipts before resetting this mount.
    pub fn cancel_mount_edits(&mut self, tree: &mut UiTree, mount: &MountedBlueprint) {
        if self.owner.is_none_or(|owner| owner.0 != tree.id()) || mount.tree_id() != tree.id() {
            return;
        }
        self.release_mount_tab_close_widths(tree, mount);
        let Some(controls) = self.mount_controls.get(&mount.root_instance()) else {
            return;
        };
        let focused_input = tree.focused().filter(|&node| {
            self.part_owner(node)
                .is_some_and(|owner| owner.part == INPUT && controls.ids.contains(&owner.control))
        });
        let tree_views: SmallVec<[_; 4]> = self
            .tree_views
            .intersection(&controls.ids)
            .copied()
            .collect();
        let mut affected: SmallVec<[_; 8]> = self
            .active_edits
            .intersection(&controls.ids)
            .copied()
            .collect();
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
        self.stop_number_step_hold(tree, id);
        self.cancel_scrub_group_for(tree, id, reason);
        if let Some(key) = self
            .controls
            .get(id)
            .and_then(crate::ControlState::edit_key)
            && self.scrub_group_pending(key)
            && let Some(group) = self.pending_scrub_groups.remove(&TransactionId(key.tx))
        {
            self.cancel_pending_scrub_group(tree, group, Some(key), reason);
        }
        self.cancel_range_drag(tree, id);
        self.clear_tab_activation(id);
        self.clear_choice_activation(id);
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
            self.scrubs
                .remove(&(scrub.press.device, scrub.press.pointer));
            scrub.press.cancel(tree);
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
        draft.host_target.is_some(),
    )
}

fn dispatch_write_phase(
    tree: &mut UiTree,
    route: WriteRoute,
    draft: &Draft,
    value: &UiValue,
    phase: EditPhase,
) -> bool {
    let mode = draft.edit_mode(value);
    match route {
        WriteRoute::HostPath(_) | WriteRoute::LocalPath(_) => draft
            .host_target
            .is_some_and(|target| queue_path_edit(tree, target, draft, mode, phase)),
        WriteRoute::AuthoredRequest { .. } => {
            dispatch_request_phase(tree, route, draft, value, phase, mode)
        }
        WriteRoute::Local => false,
    }
}

fn dispatch_request_phase(
    tree: &mut UiTree,
    route: WriteRoute,
    draft: &Draft,
    value: &UiValue,
    phase: EditPhase,
    mode: EditMode,
) -> bool {
    route.dispatch_proposal(
        tree,
        draft.control_occupant.node,
        fret_core::input::AuthoredEventInput {
            payload: Some(value.clone()),
            source_kind: draft.source,
            seat: draft.key.seat,
            surface: draft.surface,
            tx: TransactionId(draft.key.tx),
            point: None,
            command_context: None,
        },
        draft.proposal(tree, phase, mode),
    )
}

fn publication_rejection() -> WriteIssue {
    WriteIssue::Rejected(WriteRejection {
        code: "publication-write".into(),
        message: "The write did not settle in this publication".into(),
    })
}
