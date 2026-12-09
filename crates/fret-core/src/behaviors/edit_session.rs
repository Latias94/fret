//! Hostless values, edit lifecycles, and transaction delivery contracts.

use std::hash::Hash;

use rustc_hash::FxHashSet;
use smallvec::SmallVec;

use crate::{
    ChangeReason, ChangeSource, EditMode, EditPhase, OccupantId, PathId, SeatId, SurfaceOrigin,
    TransactionId, UiValue, value::VectorChannel,
};

/// Authoritative value and the local draft currently shown by a control.
#[derive(Debug, Clone, PartialEq)]
pub struct ControlledValue<V> {
    /// Latest canonical value accepted from the model.
    pub accepted: V,
    /// Monotonic model revision associated with the accepted value.
    pub revision: u64,
    /// Provenance of the accepted value, independent of the draft.
    pub source: ChangeSource,
    /// Local value shown while editing or awaiting settlement.
    pub draft: Option<V>,
    last_commit: Option<ValueCommit>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ValueCommit {
    tx: TransactionId,
    pending: bool,
    owns_draft: bool,
}

impl<V> ControlledValue<V> {
    /// Initializes an accepted value at revision zero without an active draft.
    pub fn new(accepted: V, source: ChangeSource) -> Self {
        Self {
            accepted,
            revision: 0,
            source,
            draft: None,
            last_commit: None,
        }
    }

    /// Observes authoritative state without disturbing text or other local drafts.
    /// Observations older than the current accepted revision are ignored.
    pub fn observe_external(&mut self, value: V, revision: u64, source: ChangeSource) -> bool {
        if revision < self.revision {
            return false;
        }
        self.accepted = value;
        self.revision = revision;
        self.source = source;
        true
    }

    /// Stages a local draft and makes it independent of any commit already in flight.
    pub fn stage_draft(&mut self, draft: V) {
        self.draft = Some(draft);
        if let Some(commit) = &mut self.last_commit {
            commit.owns_draft = false;
        }
    }

    /// Borrows the accepted value and draft while preserving their settlement metadata.
    pub fn as_ref(&self) -> ControlledValue<&V> {
        ControlledValue {
            accepted: &self.accepted,
            revision: self.revision,
            source: self.source,
            draft: self.draft.as_ref(),
            last_commit: self.last_commit,
        }
    }

    /// Reports whether the matching transaction still has an unconsumed receipt.
    pub fn awaits_receipt(&self, tx: TransactionId) -> bool {
        self.last_commit
            .is_some_and(|commit| commit.pending && commit.tx == tx)
    }

    /// Starts a commit using a fresh, increasing [`TransactionId::allocate`] ID.
    /// One commit can be in flight. A draft staged afterwards survives its receipt.
    pub fn begin_commit(&mut self, tx: TransactionId, draft: V) -> bool {
        if self
            .last_commit
            .is_some_and(|commit| commit.pending || tx.0 <= commit.tx.0)
        {
            return false;
        }
        self.draft = Some(draft);
        self.last_commit = Some(ValueCommit {
            tx,
            pending: true,
            owns_draft: true,
        });
        true
    }

    /// Consumes the matching receipt once. A more recent external observation wins
    /// over older canonical data, and a newer local draft stays visible.
    pub fn settle_accepted(
        &mut self,
        tx: TransactionId,
        canonical: V,
        revision: u64,
        source: ChangeSource,
    ) -> bool {
        let settled = self.finish_commit(tx);
        if settled {
            self.observe_external(canonical, revision, source);
        }
        settled
    }

    /// Consumes the matching accepted receipt and releases its draft. This lets
    /// controllers publish the accepted value alongside their change notification.
    pub fn finish_commit(&mut self, tx: TransactionId) -> bool {
        let Some(commit) = self.settle(tx) else {
            return false;
        };
        if commit.owns_draft {
            self.draft = None;
        }
        true
    }

    /// Releases the failed commit so the displayed draft can be retried with a fresh ID.
    pub fn settle_rejected(&mut self, tx: TransactionId) -> bool {
        self.settle(tx).is_some()
    }

    fn settle(&mut self, tx: TransactionId) -> Option<ValueCommit> {
        let commit = self
            .last_commit
            .as_mut()
            .filter(|commit| commit.pending && commit.tx == tx)?;
        commit.pending = false;
        Some(*commit)
    }

    /// Discards the local draft and retires its outstanding receipt.
    pub fn cancel_draft(&mut self) {
        self.draft = None;
        if let Some(commit) = &mut self.last_commit {
            commit.pending = false;
        }
    }

    /// Returns the visible draft when present, otherwise the accepted value.
    pub fn displayed(&self) -> &V {
        self.draft.as_ref().unwrap_or(&self.accepted)
    }
}

/// A gesture's immutable Begin baseline and latest cumulative draft.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum EditSession<Baseline, Draft> {
    #[default]
    /// No gesture has started.
    Idle,
    /// A transaction is holding its original baseline and current draft.
    Active {
        /// Serial shared by each phase of the active interaction.
        tx: TransactionId,
        /// Authoritative value captured when the transaction began.
        baseline: Baseline,
        /// Most recent local proposal, cumulative for relative editing.
        draft: Draft,
        /// Most recent active phase, either Begin or Live.
        phase: EditPhase,
    },
    /// Keeps the last retired transaction ID without retaining either value.
    Finished {
        /// Last finalized transaction, used to reject older or duplicate begins.
        tx: TransactionId,
    },
}

impl<Baseline, Draft> EditSession<Baseline, Draft> {
    /// Starts a session using a fresh, increasing [`TransactionId::allocate`] ID.
    pub fn begin(&mut self, tx: TransactionId, baseline: Baseline, initial_draft: Draft) -> bool {
        match self {
            Self::Active { .. } => return false,
            Self::Finished { tx: previous } if tx.0 <= previous.0 => return false,
            _ => {}
        }
        *self = Self::Active {
            tx,
            baseline,
            draft: initial_draft,
            phase: EditPhase::Begin,
        };
        true
    }

    /// Replaces the current draft. A relative draft is cumulative from Begin.
    pub fn update_live(&mut self, tx: TransactionId, draft: Draft) -> bool {
        if let Self::Active {
            tx: active,
            draft: current,
            phase,
            ..
        } = self
            && *active == tx
        {
            *current = draft;
            *phase = EditPhase::Live;
            true
        } else {
            false
        }
    }

    /// Freezes and transfers the Begin baseline and final draft to the caller once.
    pub fn commit(&mut self, tx: TransactionId) -> Option<(Baseline, Draft)> {
        if self.active_tx() != Some(tx) {
            return None;
        }
        match std::mem::replace(self, Self::Finished { tx }) {
            Self::Active {
                baseline, draft, ..
            } => Some((baseline, draft)),
            _ => None,
        }
    }

    /// Ends the session once and transfers its Begin baseline for rollback.
    pub fn cancel(&mut self, tx: TransactionId) -> Option<Baseline> {
        self.commit(tx).map(|(baseline, _)| baseline)
    }

    /// Reports whether a gesture currently owns the draft.
    pub fn is_active(&self) -> bool {
        self.active_tx().is_some()
    }

    /// Returns the active transaction ID, when a gesture is open.
    pub fn active_tx(&self) -> Option<TransactionId> {
        match self {
            Self::Active { tx, .. } => Some(*tx),
            _ => None,
        }
    }

    /// Returns the live phase of the active gesture.
    pub fn phase(&self) -> Option<EditPhase> {
        match self {
            Self::Active { phase, .. } => Some(*phase),
            _ => None,
        }
    }

    /// Borrows the immutable value captured at Begin.
    pub fn baseline(&self) -> Option<&Baseline> {
        match self {
            Self::Active { baseline, .. } => Some(baseline),
            _ => None,
        }
    }

    /// Borrows the current local proposal.
    pub fn draft(&self) -> Option<&Draft> {
        match self {
            Self::Active { draft, .. } => Some(draft),
            _ => None,
        }
    }
}

/// The port or data location addressed by a proposal before host target resolution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EditAddress {
    /// A named control port held by a live occupant.
    Port {
        /// The occupant that owns the control port.
        owner: OccupantId,
        /// Static port name in the controller's descriptor.
        port: &'static str,
    },
    /// A path in the resolving store, optionally addressing one component of its value.
    Path {
        /// Resolved path in the owner's data store.
        path: PathId,
        /// Optional component of a vector-valued path.
        channel: Option<VectorChannel>,
    },
}

/// Phase and origin shared by proposals from headless controllers and editors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriterAuthority {
    /// The controller applies the edit to its own local state.
    LocalSlot,
    /// The mounted runtime owns the authoritative path.
    MountedLocalPath(PathId),
    /// The projection used by the control and the row source arbitrated by the host.
    ProjectedHostPath {
        /// Instance-local path driving the controller's projection.
        local: PathId,
        /// Host-owned path holding the authoritative row value.
        host: PathId,
    },
    /// The host arbitrates edits to this path directly.
    HostPath(PathId),
    /// The control sends a request through an authored port and awaits settlement.
    ControlledRequest,
    /// The edit target has no writable authority.
    ReadOnly,
}

#[derive(Debug, Clone, PartialEq)]
/// Proposed change from a headless controller or editor, before host settlement.
pub struct CoreEditProposal {
    /// Serial used to correlate all phases and the eventual receipt.
    pub tx: TransactionId,
    /// Whether the proposal opens, updates, commits, or cancels the transaction.
    pub phase: EditPhase,
    /// Replacement value or cumulative change from the Begin baseline.
    pub mode: EditMode,
    /// Interaction cause preserved when delivering the resulting `SetPath`.
    pub reason: ChangeReason,
    /// Seat that owns the editing interaction.
    pub seat: SeatId,
    /// Presenting surface from which the proposal originated.
    pub surface: SurfaceOrigin,
    /// Captured writer occupancy for validating delayed delivery.
    pub occupant: Option<OccupantId>,
    /// Route selected to arbitrate or apply the proposal.
    pub writer: Option<WriterAuthority>,
    /// Version of the mounted local address captured when the controller began editing.
    pub address_revision: Option<u64>,
    /// Mounted property supplying the canonical readback for an authored request.
    pub readback_prop: Option<&'static str>,
}

impl CoreEditProposal {
    /// Creates an unstamped proposal with explicit transaction, edit cause, and input origin.
    pub fn new(
        tx: TransactionId,
        phase: EditPhase,
        mode: EditMode,
        reason: ChangeReason,
        seat: SeatId,
        surface: SurfaceOrigin,
    ) -> Self {
        Self {
            tx,
            phase,
            mode,
            reason,
            seat,
            surface,
            occupant: None,
            writer: None,
            address_revision: None,
            readback_prop: None,
        }
    }

    /// Proposes replacing the value directly for the supplied phase.
    pub fn absolute(
        tx: TransactionId,
        phase: EditPhase,
        value: UiValue,
        reason: ChangeReason,
        seat: SeatId,
        surface: SurfaceOrigin,
    ) -> Self {
        Self::new(tx, phase, EditMode::Absolute(value), reason, seat, surface)
    }

    /// Proposes a cumulative delta from the value captured at Begin.
    pub fn relative(
        tx: TransactionId,
        phase: EditPhase,
        delta: f64,
        reason: ChangeReason,
        seat: SeatId,
        surface: SurfaceOrigin,
    ) -> Self {
        Self::new(
            tx,
            phase,
            EditMode::RelativeDelta(delta),
            reason,
            seat,
            surface,
        )
    }

    /// Attaches a writer credential so queued delivery can validate its occupancy.
    pub fn with_occupant(mut self, occupant: OccupantId) -> Self {
        self.occupant = Some(occupant);
        self
    }

    /// Reports whether this phase commits or cancels the transaction.
    pub fn is_terminal(&self) -> bool {
        matches!(self.phase, EditPhase::Commit | EditPhase::Cancel)
    }

    /// Returns the cumulative numeric delta when the proposal is relative.
    pub fn relative_delta(&self) -> Option<f64> {
        match self.mode {
            EditMode::RelativeDelta(delta) => Some(delta),
            _ => None,
        }
    }

    /// Borrows the replacement value when the proposal is absolute.
    pub fn absolute_value(&self) -> Option<&UiValue> {
        match &self.mode {
            EditMode::Absolute(value) => Some(value),
            _ => None,
        }
    }
}

/// A host-resolved address and its value at Begin. Relative modes use this value
/// as the origin even after any number of Live proposals.
#[derive(Debug, Clone, PartialEq)]
pub struct TransactionEntry<Addr, Val> {
    /// Canonical address to resolve within the host transaction.
    pub address: Addr,
    /// Value expected in the authoritative model before staging this operation.
    pub expected_baseline: Val,
    /// Replacement value or relative change to resolve against the baseline.
    pub mode: EditMode,
    /// Lifecycle phase the host should apply to this target.
    pub phase: EditPhase,
}

#[derive(Debug, Clone, PartialEq)]
/// Collection of resolved edit targets to prepare and publish atomically.
pub struct TransactionBatch<Addr, Val> {
    /// Proposal transaction shared by all target entries.
    pub tx: TransactionId,
    /// Seat that originated the edit.
    pub seat: SeatId,
    /// Presenting surface that originated the edit.
    pub surface: SurfaceOrigin,
    /// Interaction cause carried from the proposal.
    pub reason: ChangeReason,
    /// Targets in settlement order. Each canonical address may occur once.
    pub entries: SmallVec<[TransactionEntry<Addr, Val>; 2]>,
}

impl<Addr, Val> TransactionBatch<Addr, Val> {
    /// Wraps resolved targets with the originating proposal's transaction metadata.
    pub fn new(
        proposal: &CoreEditProposal,
        entries: impl IntoIterator<Item = TransactionEntry<Addr, Val>>,
    ) -> Self {
        Self {
            tx: proposal.tx,
            seat: proposal.seat,
            surface: proposal.surface,
            reason: proposal.reason,
            entries: entries.into_iter().collect(),
        }
    }
}

impl<Addr: Eq + Hash + Clone, Val: PartialEq> TransactionBatch<Addr, Val> {
    /// Prepares a batch against authoritative values within the host transaction.
    /// `read` returns the current value for each address. `resolve` stages a candidate
    /// using its captured baseline and mode and returns `None` to reject it. Publish
    /// the resulting values together, while the baseline checks are still valid.
    pub fn prepare(
        &self,
        mut read: impl FnMut(&Addr) -> Option<Val>,
        resolve: impl FnMut(&TransactionEntry<Addr, Val>) -> Option<Val>,
    ) -> Result<SmallVec<[Val; 2]>, TransactionReceipt<Addr, Val>> {
        let mut seen = FxHashSet::default();
        let current: SmallVec<[_; 2]> = self
            .entries
            .iter()
            .map(|entry| {
                let duplicate = !seen.insert(&entry.address);
                let value = read(&entry.address);
                let status = if value.as_ref() != Some(&entry.expected_baseline) {
                    TransactionTargetStatus::Conflict
                } else if duplicate {
                    TransactionTargetStatus::Rejected
                } else {
                    TransactionTargetStatus::Accepted
                };
                (value, status)
            })
            .collect();
        if current
            .iter()
            .all(|(_, status)| *status == TransactionTargetStatus::Accepted)
            && let Some(values) = self.entries.iter().map(resolve).collect()
        {
            return Ok(values);
        }
        Err(TransactionReceipt {
            tx: self.tx,
            targets: self
                .entries
                .iter()
                .zip(current)
                .map(|(entry, (canonical, status))| TransactionTargetReceipt {
                    address: entry.address.clone(),
                    canonical,
                    status: match status {
                        TransactionTargetStatus::Conflict => status,
                        _ => TransactionTargetStatus::Rejected,
                    },
                })
                .collect(),
            undo_recorded: false,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Per-address outcome reported during atomic settlement.
pub enum TransactionTargetStatus {
    /// The target edit was accepted.
    Accepted,
    /// The target or another member of its atomic batch was rejected.
    Rejected,
    /// The authoritative value differed from the expected baseline or the target disappeared.
    Conflict,
}

#[derive(Debug, Clone, PartialEq)]
/// Outcome and authoritative value associated with one resolved address.
pub struct TransactionTargetReceipt<Addr, Val> {
    /// Address this receipt refers to.
    pub address: Addr,
    /// The authoritative value after settlement, if the address is still live.
    pub canonical: Option<Val>,
    /// Settlement outcome for the target.
    pub status: TransactionTargetStatus,
}

#[derive(Debug, Clone, PartialEq)]
/// Canonical receipt for an atomic transaction attempt.
pub struct TransactionReceipt<Addr, Val> {
    /// Transaction ID used to match the receipt to the originating proposal.
    pub tx: TransactionId,
    /// Outcomes in the submitted entry order.
    pub targets: SmallVec<[TransactionTargetReceipt<Addr, Val>; 2]>,
    /// Whether the host recorded an undo entry for the settled batch.
    pub undo_recorded: bool,
}

/// Settles a host-owned batch after the runtime releases its publication guard.
pub trait TransactionSink<Batch> {
    /// Successful settlement returned by the host.
    type Receipt;
    /// Failure or conflict returned by the host.
    type Rejection;

    /// Applies the batch atomically and returns the host's canonical receipt.
    /// Conflicts and rejections leave the document and Undo history intact. Hosts
    /// settle each terminal transaction once, including when delivery is retried.
    fn apply(&mut self, batch: Batch) -> Result<Self::Receipt, Self::Rejection>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{NodeKind, NodeStyle, UiTree};

    #[test]
    fn focused_raw_drafts_survive_external_observation_and_rejected_commits() {
        for raw in ["-", "0.", "0.0"] {
            let mut value = ControlledValue::new("12", ChangeSource::Programmatic);
            value.stage_draft(raw);
            assert!(value.observe_external("31", 1, ChangeSource::Agent));
            assert_eq!((value.accepted, *value.displayed()), ("31", raw));
            let first = TransactionId(1);
            let retry = TransactionId(2);
            assert!(value.begin_commit(first, raw));
            assert!(!value.begin_commit(retry, "other commit"));
            assert!(value.observe_external("32", 2, ChangeSource::Agent));
            assert_eq!(*value.displayed(), raw);
            assert!(value.settle_rejected(first));
            let rejected = value.clone();
            assert!(!value.settle_rejected(first));
            assert!(!value.settle_accepted(first, "stale", 10, ChangeSource::Mouse));
            assert!(!value.begin_commit(first, "replayed"));
            assert_eq!(value, rejected);
            assert!(value.begin_commit(retry, raw));
            assert!(value.settle_accepted(retry, "0", 3, ChangeSource::Keyboard));
            assert_eq!(
                (*value.displayed(), value.revision, value.source),
                ("0", 3, ChangeSource::Keyboard)
            );
            assert!(value.draft.is_none());
            let accepted = value.clone();
            assert!(!value.settle_rejected(retry));
            assert!(!value.settle_accepted(retry, "replayed", 10, ChangeSource::Mouse));
            assert!(!value.begin_commit(first, raw));
            assert_eq!(value, accepted);
        }
    }

    #[test]
    fn a_late_receipt_retires_only_its_commit() {
        for stage_newer in [false, true] {
            let mut value = ControlledValue::new("10", ChangeSource::Programmatic);
            assert!(value.begin_commit(TransactionId(1), "0."));
            if stage_newer {
                value.stage_draft("-");
            }
            assert!(value.observe_external("40", 4, ChangeSource::Agent));
            assert!(!value.observe_external("30", 3, ChangeSource::Programmatic));
            assert!(value.settle_accepted(TransactionId(1), "0", 2, ChangeSource::Keyboard));
            assert_eq!(value.accepted, "40");
            assert_eq!(value.source, ChangeSource::Agent);
            assert_eq!(*value.displayed(), if stage_newer { "-" } else { "40" });
            assert!(value.begin_commit(TransactionId(2), "0.0"));
            value.cancel_draft();
            assert!(!value.settle_accepted(TransactionId(2), "0", 5, ChangeSource::Keyboard));
            assert_eq!(*value.displayed(), "40");
        }
    }

    #[test]
    fn a_session_needs_no_default_or_clone_for_its_values() {
        struct Baseline(u32);
        struct Draft(u32);

        let mut session = EditSession::<Baseline, Draft>::default();
        let tx = TransactionId(1);
        assert!(session.begin(tx, Baseline(10), Draft(0)));
        assert!(session.update_live(tx, Draft(5)));
        let (baseline, draft) = session.commit(tx).unwrap();
        assert_eq!((baseline.0, draft.0), (10, 5));
        assert!(session.cancel(tx).is_none());
    }

    #[test]
    fn all_short_edit_session_traces_settle_each_begin_at_most_once() {
        // Every five-command history over two IDs and all four lifecycle operations.
        for mut trace in 0..8u32.pow(5) {
            let mut session = EditSession::default();
            let mut starts = Vec::new();
            let mut terminals = Vec::new();
            let mut active = None;
            for step in 0..5 {
                let tx = TransactionId(u64::from(trace % 2));
                let op = trace / 2 % 4;
                trace /= 8;
                let matching = active.filter(|&(current, _, _, _)| current == tx);
                match op {
                    0 => {
                        let start = active.is_none()
                            && starts
                                .last()
                                .is_none_or(|last: &TransactionId| last.0 < tx.0);
                        assert_eq!(session.begin(tx, 10 + step, 0), start);
                        if start {
                            starts.push(tx);
                            active = Some((tx, 10 + step, 0, EditPhase::Begin));
                        }
                    }
                    1 => {
                        assert_eq!(session.update_live(tx, step + 1), matching.is_some());
                        if let Some((_, baseline, _, _)) = matching {
                            active = Some((tx, baseline, step + 1, EditPhase::Live));
                        }
                    }
                    2 => assert_eq!(
                        session.commit(tx),
                        matching.map(|(_, baseline, draft, _)| (baseline, draft))
                    ),
                    _ => assert_eq!(
                        session.cancel(tx),
                        matching.map(|(_, baseline, _, _)| baseline)
                    ),
                }
                if op >= 2 && matching.is_some() {
                    assert!(!terminals.contains(&tx));
                    terminals.push(tx);
                    active = None;
                }
                assert_eq!(session.is_active(), active.is_some());
                assert_eq!(session.active_tx(), active.map(|(tx, _, _, _)| tx));
                assert_eq!(
                    session.baseline().copied(),
                    active.map(|(_, baseline, _, _)| baseline)
                );
                assert_eq!(
                    session.draft().copied(),
                    active.map(|(_, _, draft, _)| draft)
                );
                assert_eq!(session.phase(), active.map(|(_, _, _, phase)| phase));
            }
            if let Some((tx, baseline, _, _)) = active {
                assert_eq!(session.cancel(tx), Some(baseline));
                terminals.push(tx);
                assert!(session.commit(tx).is_none());
            }
            assert_eq!(starts, terminals);
        }
    }

    #[derive(Debug)]
    struct NumericDocument {
        values: [f64; 2],
        preview: Option<[f64; 2]>,
        undo: Vec<[f64; 2]>,
        edit: EditSession<[f64; 2], [f64; 2]>,
        receipt: Option<TransactionReceipt<usize, f64>>,
        reject_second: bool,
        staged_targets: usize,
    }

    impl TransactionSink<TransactionBatch<usize, f64>> for NumericDocument {
        type Receipt = TransactionReceipt<usize, f64>;
        type Rejection = ();

        fn apply(
            &mut self,
            batch: TransactionBatch<usize, f64>,
        ) -> Result<Self::Receipt, Self::Rejection> {
            let phase = batch.entries[0].phase;
            let terminal = matches!(phase, EditPhase::Commit | EditPhase::Cancel);
            let baseline = match phase {
                EditPhase::Begin => self
                    .edit
                    .begin(batch.tx, self.values, self.values)
                    .then_some(self.values),
                EditPhase::Live => self
                    .edit
                    .baseline()
                    .copied()
                    .filter(|_| self.edit.active_tx() == Some(batch.tx)),
                EditPhase::Commit => self.edit.commit(batch.tx).map(|(baseline, _)| baseline),
                EditPhase::Cancel => self.edit.cancel(batch.tx),
            };
            let Some(baseline) = baseline else {
                return self
                    .receipt
                    .as_ref()
                    .filter(|receipt| receipt.tx == batch.tx)
                    .map(|receipt| TransactionReceipt {
                        undo_recorded: false,
                        ..receipt.clone()
                    })
                    .ok_or(());
            };
            for entry in &batch.entries {
                assert_eq!(entry.expected_baseline, baseline[entry.address]);
            }
            let mut staged = self.values;
            self.staged_targets = 0;
            let prepared = batch.prepare(
                |&address| self.values.get(address).copied(),
                |entry| {
                    if phase == EditPhase::Commit && self.reject_second && entry.address == 1 {
                        return None;
                    }
                    let proposed = match entry.mode {
                        EditMode::RelativeDelta(delta) => entry.expected_baseline + delta,
                        EditMode::Absolute(UiValue::F64(value)) => value,
                        _ => return None,
                    };
                    staged[entry.address] = proposed;
                    self.staged_targets += 1;
                    Some(proposed)
                },
            );
            self.preview = None;
            let receipt = match prepared {
                Ok(preview) => {
                    let undo_recorded = phase == EditPhase::Commit && staged != self.values;
                    if undo_recorded {
                        self.undo.push(std::mem::replace(&mut self.values, staged));
                    }
                    if phase == EditPhase::Live {
                        assert!(self.edit.update_live(batch.tx, staged));
                        self.preview = Some(staged);
                    }
                    TransactionReceipt {
                        tx: batch.tx,
                        targets: batch
                            .entries
                            .iter()
                            .zip(preview)
                            .map(|(entry, canonical)| TransactionTargetReceipt {
                                address: entry.address,
                                canonical: Some(canonical),
                                status: TransactionTargetStatus::Accepted,
                            })
                            .collect(),
                        undo_recorded,
                    }
                }
                Err(rejected) => rejected,
            };
            if terminal {
                self.receipt = Some(receipt.clone());
            }
            Ok(receipt)
        }
    }

    #[test]
    fn multi_target_scrub_commits_once_or_discards_all_provisional_writes() {
        let mut tree = UiTree::new();
        let node = tree.spawn(NodeKind::Box, NodeStyle::default());
        let tx = TransactionId(1);
        let batch = |phase, baselines: [f64; 2], delta| {
            let origin = CoreEditProposal::relative(
                tx,
                phase,
                delta,
                ChangeReason::Drag,
                SeatId(4),
                tree.surface_origin(node),
            )
            .with_occupant(tree.occupant_id(node).unwrap());
            assert_eq!(origin.relative_delta(), Some(delta));
            assert_eq!(
                origin.is_terminal(),
                matches!(phase, EditPhase::Commit | EditPhase::Cancel)
            );
            TransactionBatch::new(
                &origin,
                baselines
                    .into_iter()
                    .enumerate()
                    .map(|(address, expected_baseline)| TransactionEntry {
                        address,
                        expected_baseline,
                        mode: origin.mode.clone(),
                        phase: origin.phase,
                    }),
            )
        };

        for (phase, external, reject_second, expected, expected_undo) in [
            (EditPhase::Commit, None, false, [15.0, 35.0], 1),
            (EditPhase::Commit, Some(40.0), false, [10.0, 40.0], 0),
            (EditPhase::Commit, None, true, [10.0, 30.0], 0),
            (EditPhase::Cancel, None, false, [10.0, 30.0], 0),
        ] {
            let mut document = NumericDocument {
                values: [10.0, 30.0],
                preview: None,
                undo: Vec::new(),
                edit: EditSession::default(),
                receipt: None,
                reject_second,
                staged_targets: 0,
            };
            let mut session = EditSession::default();
            assert!(session.begin(tx, document.values, 0.0));
            let begin = batch(
                EditPhase::Begin,
                *session.baseline().unwrap(),
                *session.draft().unwrap(),
            );
            assert!(!begin.entries.spilled());
            assert!(!document.apply(begin).unwrap().undo_recorded);
            for (delta, expected_preview) in [(2.0, [12.0, 32.0]), (5.0, [15.0, 35.0])] {
                assert!(session.update_live(tx, delta));
                let live = batch(
                    EditPhase::Live,
                    *session.baseline().unwrap(),
                    *session.draft().unwrap(),
                );
                assert!(!document.apply(live).unwrap().undo_recorded);
                assert_eq!(document.preview, Some(expected_preview));
                assert_eq!(document.values, [10.0, 30.0]);
            }
            if let Some(external) = external {
                document.values[1] = external;
            }
            let (baseline, delta) = if phase == EditPhase::Commit {
                session.commit(tx).unwrap()
            } else {
                (session.cancel(tx).unwrap(), 0.0)
            };
            let terminal = batch(phase, baseline, delta);
            assert_eq!(
                (
                    terminal.tx,
                    terminal.seat,
                    terminal.surface,
                    terminal.reason
                ),
                (tx, SeatId(4), tree.surface_origin(node), ChangeReason::Drag)
            );
            let receipt = document.apply(terminal.clone()).unwrap();
            assert_eq!(receipt.tx, tx);
            assert_eq!(document.values, expected);
            assert_eq!(document.preview, None);
            assert_eq!(document.undo.len(), expected_undo);
            assert_eq!(receipt.undo_recorded, expected_undo == 1);
            for target in &receipt.targets {
                assert_eq!(target.canonical, Some(expected[target.address]));
                let status = match (external.is_some(), reject_second, target.address) {
                    (true, _, 1) => TransactionTargetStatus::Conflict,
                    (true, _, _) | (_, true, _) => TransactionTargetStatus::Rejected,
                    _ => TransactionTargetStatus::Accepted,
                };
                assert_eq!(target.status, status);
            }
            if reject_second {
                assert_eq!(document.staged_targets, 1);
            }
            if external.is_some() {
                assert_eq!(document.staged_targets, 0);
            }
            if expected_undo == 1 {
                assert_eq!(document.undo, [[10.0, 30.0]]);
            }
            assert!(!document.apply(terminal).unwrap().undo_recorded);
            assert_eq!(document.undo.len(), expected_undo);
            assert!(session.commit(tx).is_none());
        }
    }

    #[test]
    fn batch_preflight_checks_addresses_and_supports_mixed_modes() {
        let mut tree = UiTree::new();
        let node = tree.spawn(NodeKind::Box, NodeStyle::default());
        let proposal = CoreEditProposal::absolute(
            TransactionId(1),
            EditPhase::Commit,
            UiValue::F64(17.0),
            ChangeReason::Typing,
            SeatId::PRIMARY,
            tree.surface_origin(node),
        );
        assert_eq!(proposal.absolute_value(), Some(&UiValue::F64(17.0)));
        assert_eq!(proposal.relative_delta(), None);
        let mut batch = TransactionBatch::new(
            &proposal,
            [
                TransactionEntry {
                    address: 0,
                    expected_baseline: 10.0,
                    mode: proposal.mode.clone(),
                    phase: proposal.phase,
                },
                TransactionEntry {
                    address: 1,
                    expected_baseline: 10.0,
                    mode: EditMode::RelativeDelta(2.0),
                    phase: proposal.phase,
                },
            ],
        );
        let values = batch
            .prepare(
                |_| Some(10.0),
                |entry| match entry.mode {
                    EditMode::Absolute(UiValue::F64(value)) => Some(value),
                    EditMode::RelativeDelta(delta) => Some(entry.expected_baseline + delta),
                    _ => None,
                },
            )
            .unwrap();
        assert_eq!(values.as_slice(), [17.0, 12.0]);
        batch.entries[1].address = 0;
        let rejection = batch
            .prepare(
                |_| Some(10.0),
                |_| panic!("a duplicate address must fail preflight"),
            )
            .unwrap_err();
        assert!(
            rejection
                .targets
                .iter()
                .all(|target| target.status == TransactionTargetStatus::Rejected)
        );
        let unavailable = batch
            .prepare(
                |_| None,
                |_| panic!("a missing address must fail preflight"),
            )
            .unwrap_err();
        assert!(
            unavailable
                .targets
                .iter()
                .all(|target| target.status == TransactionTargetStatus::Conflict
                    && target.canonical.is_none())
        );
    }
}
