use fret_core::TransactionId;
use rustc_hash::FxHashMap;

use super::{DataStore, PublicationStage};
use crate::patch::PublishBatchId;
use crate::value::PathId;

/// The kind of write that started a causal chain.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteSource {
    /// Write supplied by the host through the store.
    Host,
    /// Write to authored UI-local state.
    Local,
    /// Write drained from an external ingress queue.
    Ingress,
    /// Write performed by the reactive runtime.
    Runtime,
}

/// The most recent cause of a published change to a public store path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WriteAttribution {
    /// Source that last changed the value.
    pub source: WriteSource,
    /// The canonical source or runtime path that started the change.
    pub root: PathId,
    /// The publication that applied the original write, if any.
    pub epoch: Option<PublishBatchId>,
    /// The immediate input that dirtied a computed path or updated a projection.
    pub caused_by: Option<PathId>,
    /// The local edit transaction, when the write came from a routed edit.
    pub transaction: Option<TransactionId>,
    /// Store revision assigned to the write.
    pub revision: u64,
}

impl WriteAttribution {
    pub(super) fn new(
        source: WriteSource,
        root: PathId,
        epoch: Option<PublishBatchId>,
        transaction: Option<TransactionId>,
    ) -> Self {
        Self {
            source,
            root,
            epoch,
            caused_by: None,
            transaction,
            revision: 0,
        }
    }

    pub(super) fn through(self, path: PathId) -> Self {
        Self {
            caused_by: Some(path),
            ..self
        }
    }
}

type Stamped = (u64, WriteAttribution);

#[derive(Default, Clone, Copy)]
pub(super) struct PathAttribution {
    last: Option<Stamped>,
    pending: Option<Stamped>,
}

pub(super) type AttributionUndo = FxHashMap<PathId, Option<PathAttribution>>;

#[derive(Default)]
pub(super) struct Attributions(FxHashMap<PathId, PathAttribution>);

impl Attributions {
    pub(super) fn last(&self, path: PathId, generation: u64) -> Option<WriteAttribution> {
        unstamped(self.0.get(&path)?.last, generation)
    }

    pub(super) fn record(
        &mut self,
        path: PathId,
        cause: Stamped,
        undo: Option<&mut AttributionUndo>,
    ) {
        self.save(path, undo);
        self.0.entry(path).or_default().last = Some(cause);
    }

    pub(super) fn queue(
        &mut self,
        path: PathId,
        cause: Stamped,
        undo: Option<&mut AttributionUndo>,
    ) {
        self.save(path, undo);
        self.0.entry(path).or_default().pending = Some(cause);
    }

    pub(super) fn take_pending(
        &mut self,
        path: PathId,
        generation: u64,
        undo: Option<&mut AttributionUndo>,
    ) -> Option<WriteAttribution> {
        self.0.get(&path)?.pending?;
        self.save(path, undo);
        unstamped(self.0.get_mut(&path)?.pending.take(), generation)
    }

    pub(super) fn remove(&mut self, path: PathId) {
        self.0.remove(&path);
    }

    pub(super) fn rollback(&mut self, undo: AttributionUndo) {
        for (path, before) in undo {
            if let Some(before) = before {
                self.0.insert(path, before);
            } else {
                self.0.remove(&path);
            }
        }
    }

    fn save(&self, path: PathId, undo: Option<&mut AttributionUndo>) {
        if let Some(undo) = undo {
            undo.entry(path)
                .or_insert_with(|| self.0.get(&path).copied());
        }
    }
}

fn unstamped(cause: Option<Stamped>, generation: u64) -> Option<WriteAttribution> {
    let (at, cause) = cause?;
    (at == generation).then_some(cause)
}

impl DataStore {
    /// Enables causal recording for future changes. Disabling it releases retained history.
    /// Change this setting between publications.
    pub fn set_write_attribution_enabled(&mut self, enabled: bool) {
        if self.batch.is_some() || self.journal.is_some() {
            return;
        }
        if enabled {
            self.attributions.get_or_insert_with(Attributions::default);
        } else {
            self.attributions = None;
        }
    }

    /// Returns a path's latest published cause after the current privacy generation.
    /// A computed path with several changed inputs uses the last one in propagation order.
    pub fn write_attribution(&self, path: PathId) -> Option<WriteAttribution> {
        if self.journal.is_some()
            || self
                .publication_stage()
                .is_some_and(|(_, stage)| stage == PublicationStage::PhaseAStaging)
        {
            return None;
        }
        let cause = self
            .attributions
            .as_ref()?
            .last(path, self.privacy_generation)?;
        [Some(path), Some(cause.root), cause.caused_by]
            .into_iter()
            .flatten()
            .all(|id| !self.is_diagnostic_redacted(id))
            .then_some(cause)
    }
}
