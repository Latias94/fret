//! Atomic publication, rollback checkpoints, and staged writes.

use super::projections::refresh_row_indices;
use super::*;

#[derive(Debug, Default, Clone)]
pub(crate) struct StagedWrites(pub(super) FxHashMap<PathId, UiValue>);

impl StagedWrites {
    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(crate) fn get(&self, path: PathId) -> Option<&UiValue> {
        self.0.get(&path)
    }

    pub(crate) fn capture(&mut self, path: PathId, value: UiValue) {
        self.0.insert(path, value);
    }

    pub(crate) fn discard_captures(&mut self, paths: &[PathId]) {
        for path in paths {
            self.0.remove(path);
        }
    }
}
pub(super) type TouchedPaths = FxHashMap<PathId, (PathState, SavedValue)>;

pub(super) struct Journal {
    pub(super) mount: MountToken,
    paths: usize,
    temporary_cursor: u32,
    pub(super) added: SmallVec<[PathId; 4]>,
    actions: usize,
    pub(super) touched: TouchedPaths,
    pub(super) topology: Option<(Topology, RankedWork)>,
    pub(super) attributions: AttributionUndo,
    environment: Environment,
    pub(super) projected: FxHashSet<PathId>,
    pub(super) input_registered: bool,
    pub(super) surfaces: SmallVec<[(TreeId, NodeId); 1]>,
    pub(super) surface_updates: SmallVec<[((TreeId, NodeId), PublishedSurfaceEnvironment); 1]>,
    pub(super) local_edits: FxHashMap<LocalAddress, Option<LocalEdit>>,
    value_revision: u64,
    privacy_generation: u64,
    evaluation_faults: EvaluationFaultCounts,
}

pub(super) struct PublicationBatch {
    pub(super) id: PublishBatchId,
    pub(super) stage: PublicationStage,
    pub(super) new_mounts: FxHashSet<MountToken>,
    checkpoints: Vec<Journal>,
    pub(super) notifications: MountNotifications,
    pub(super) changed_at: FxHashMap<PathId, u64>,
    pub(super) revision: u64,
    pub(super) gpu: FxHashMap<MountToken, (NodeId, GpuAdmissionBudget)>,
    row_overlay_growth: FxHashMap<(TreeId, NodeId), usize>,
    pub(super) action_projections: FxHashSet<PathId>,
    pub(super) closing_layers: SmallVec<[NodeId; 4]>,
}

impl Default for PublicationBatch {
    fn default() -> Self {
        Self {
            id: PublishBatchId(0),
            stage: PublicationStage::PhaseAStaging,
            new_mounts: FxHashSet::default(),
            checkpoints: Vec::new(),
            notifications: FxHashMap::default(),
            changed_at: FxHashMap::default(),
            revision: 0,
            gpu: FxHashMap::default(),
            row_overlay_growth: FxHashMap::default(),
            action_projections: FxHashSet::default(),
            closing_layers: SmallVec::new(),
        }
    }
}

impl std::ops::Deref for Publication<'_> {
    type Target = DataStore;

    fn deref(&self) -> &Self::Target {
        self.0
    }
}

impl std::ops::DerefMut for Publication<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.0
    }
}

impl Drop for Publication<'_> {
    fn drop(&mut self) {
        self.0.discard_publication();
    }
}

struct MountSourceLease<'a> {
    store: &'a mut DataStore,
    mount: MountToken,
    sources: MountSources,
}

impl Drop for MountSourceLease<'_> {
    fn drop(&mut self) {
        *self.store.mount_sources_mut(self.mount) = mem::take(&mut self.sources);
    }
}

pub(crate) type MountNotifications = FxHashMap<PathId, (UiValue, bool)>;

pub(super) struct MountPublication {
    pub(super) owner: MountToken,
    pub(super) tree: TreeId,
    pub(super) notifications: MountNotifications,
}

impl DataStore {
    /// The current atomic publication guard, if any. An idle store can accept the next batch.
    pub fn publication_stage(&self) -> Option<(PublishBatchId, PublicationStage)> {
        self.batch.as_ref().map(|batch| (batch.id, batch.stage))
    }

    pub(crate) fn begin_publication(&mut self) -> Publication<'_> {
        assert!(self.batch.is_none(), "nested frame publication");
        self.reap_dropped_mounts();
        let mut batch = mem::take(&mut self.batch_buffer);
        batch.id = PublishBatchId(next_id());
        batch.stage = PublicationStage::PhaseAStaging;
        self.batch = Some(batch);
        Publication(self)
    }

    pub(crate) fn admit_row_overlay_growth(
        &mut self,
        mount: (TreeId, NodeId),
        growth: usize,
        check: impl FnOnce(usize) -> Result<(), fret_core::TreeError>,
    ) -> Result<(), fret_core::TreeError> {
        let batch = self.batch.as_mut().expect("staged frame publication");
        let total = batch
            .row_overlay_growth
            .get(&mount)
            .copied()
            .unwrap_or_default()
            .saturating_add(growth);
        check(total)?;
        batch.row_overlay_growth.insert(mount, total);
        Ok(())
    }

    pub(crate) fn start_atomic_publish(
        &mut self,
        closing_layers: impl IntoIterator<Item = NodeId>,
    ) {
        let batch = self.batch.as_mut().expect("staged frame publication");
        batch.stage = PublicationStage::PhaseBAtomicPublish;
        batch.closing_layers.extend(closing_layers);
        let mut checkpoints = mem::take(&mut batch.checkpoints);
        let mut notifications = mem::take(&mut batch.notifications);
        for checkpoint in checkpoints.drain(..) {
            self.commit_checkpoint(checkpoint);
        }
        for (path, (old, changed)) in notifications.drain() {
            self.notify(path, Some(&old), changed);
        }
        let batch = self.batch.as_mut().expect("publishing batch");
        batch.checkpoints = checkpoints;
        batch.notifications = notifications;
    }

    pub(crate) fn closing_layers(&self) -> &[NodeId] {
        self.batch
            .as_ref()
            .map_or(&[], |batch| &batch.closing_layers)
    }

    pub(crate) fn set_closing_layers(&mut self, layers: impl IntoIterator<Item = NodeId>) {
        let closing = &mut self
            .batch
            .as_mut()
            .expect("active publication")
            .closing_layers;
        closing.clear();
        closing.extend(layers);
    }

    pub(crate) fn finish_publication(&mut self, tree: &mut UiTree) -> PublishBatchId {
        self.finish_publication_for([tree])
    }

    pub(crate) fn finish_publication_for<'tree>(
        &mut self,
        trees: impl IntoIterator<Item = &'tree mut UiTree>,
    ) -> PublishBatchId {
        let mut batch = self.batch.take().expect("active frame publication");
        for mount in batch.new_mounts.drain() {
            self.remove_mount(mount);
        }
        if let Some(ingress) = &mut self.ingress {
            ingress.finish(true);
        }
        for tree in trees {
            tree.record_diagnostic(FrameDiagnosticRecord::PublicationBatch {
                batch_id: batch.id.0,
                committed: true,
                rejected_mounts: 0,
            });
        }
        let id = batch.id;
        self.recycle_batch(batch);
        id
    }

    pub(crate) fn reject_publication(&mut self, tree: &mut UiTree) {
        self.reject_publication_for([tree]);
    }

    pub(crate) fn reject_publication_for<'tree>(
        &mut self,
        trees: impl IntoIterator<Item = &'tree mut UiTree>,
    ) {
        let batch = self.discard_publication().expect("staged publication");
        for tree in trees {
            tree.record_diagnostic(FrameDiagnosticRecord::PublicationBatch {
                batch_id: batch.0,
                committed: false,
                rejected_mounts: 1,
            });
        }
    }

    fn discard_publication(&mut self) -> Option<PublishBatchId> {
        let mut batch = self.batch.take()?;
        self.publication = None;
        if let Some(journal) = self.journal.take() {
            self.rollback_checkpoint(journal);
        }
        for checkpoint in batch.checkpoints.drain(..).rev() {
            self.rollback_checkpoint(checkpoint);
        }
        for mount in batch.new_mounts.drain() {
            self.remove_mount(mount);
        }
        if let Some(ingress) = &mut self.ingress {
            ingress.finish(batch.stage == PublicationStage::PhaseBAtomicPublish);
        }
        let id = batch.id;
        self.recycle_batch(batch);
        Some(id)
    }

    fn recycle_batch(&mut self, mut batch: PublicationBatch) {
        batch.notifications.clear();
        batch.changed_at.clear();
        batch.gpu.clear();
        batch.row_overlay_growth.clear();
        batch.action_projections.clear();
        batch.closing_layers.clear();
        batch.revision = 0;
        self.batch_buffer = batch;
    }

    pub(crate) fn remember_local_receipts(
        &mut self,
        tree: &UiTree,
        settlements: &[crate::frame::EditSettlement],
    ) {
        if settlements.is_empty() {
            return;
        }
        let receipts = self.local_receipts.entry(tree.id()).or_default();
        receipts.retain(|receipt| receipt.occupant.is_live_in(tree));
        for &receipt in settlements
            .iter()
            .filter(|receipt| receipt.occupant.is_live_in(tree))
        {
            if let Some(previous) = receipts
                .iter_mut()
                .find(|previous| previous.occupant == receipt.occupant)
            {
                *previous = receipt;
            } else {
                receipts.push(receipt);
            }
        }
    }

    /// Claims a mounted local edit's receipt after the store publishes it.
    pub fn take_edit_settlement(
        &mut self,
        tree: TreeId,
        tx: TransactionId,
    ) -> Option<crate::frame::EditSettlement> {
        let outcomes = self.local_receipts.get_mut(&tree)?;
        let index = outcomes.iter().position(|outcome| outcome.tx == tx)?;
        Some(outcomes.swap_remove(index))
    }

    /// Reads the latest retained receipt for an edit, before its controller claims it.
    pub fn edit_settlement(
        &self,
        tree: TreeId,
        tx: TransactionId,
    ) -> Option<crate::frame::EditSettlement> {
        self.local_receipts
            .get(&tree)?
            .iter()
            .copied()
            .find(|receipt| receipt.tx == tx)
    }

    /// Reads one member's local receipt, including in edits shared by several controls.
    pub fn edit_settlement_for(
        &self,
        occupant: OccupantId,
        tx: TransactionId,
    ) -> Option<crate::frame::EditSettlement> {
        self.local_receipts
            .get(&occupant.tree)?
            .iter()
            .copied()
            .find(|receipt| receipt.tx == tx && receipt.occupant == occupant)
    }

    /// Claims one member's local receipt, including in edits shared by several controls.
    pub fn take_edit_settlement_for(
        &mut self,
        occupant: OccupantId,
        tx: TransactionId,
    ) -> Option<crate::frame::EditSettlement> {
        let receipts = self.local_receipts.get_mut(&occupant.tree)?;
        let index = receipts
            .iter()
            .position(|receipt| receipt.tx == tx && receipt.occupant == occupant)?;
        Some(receipts.swap_remove(index))
    }

    /// Whether the next publication has input, ingress writes, or receipts to release.
    pub fn has_pending_publication(&self, tree: &UiTree) -> bool {
        tree.has_input_output()
            || self.has_pending_ingress()
            || self.deferred_frame_actions.contains_key(&tree.id())
            || self
                .confirmation_decisions
                .iter()
                .any(|(request, _)| request.event.source_occupant().tree == tree.id())
            || self.published_begins.iter().any(|(&(owner, _), begins)| {
                owner == tree.id() && begins.iter().any(|begin| !begin.is_live(tree))
            })
    }

    pub(crate) fn staged_revision(&self) -> u64 {
        self.batch.as_ref().expect("staged publication").revision
    }

    pub(crate) fn restart_mount_admission(&mut self) {
        let batch = self.batch.as_mut().expect("staged publication");
        batch.gpu.clear();
        batch.row_overlay_growth.clear();
    }

    pub(crate) fn staged_paths_since(&self, revision: u64) -> impl Iterator<Item = PathId> + '_ {
        self.batch.iter().flat_map(move |batch| {
            batch
                .changed_at
                .iter()
                .filter_map(move |(&path, &at)| (at > revision).then_some(path))
        })
    }

    pub(crate) fn publish_mount<T>(
        &mut self,
        owner: MountToken,
        tree: TreeId,
        notifications: MountNotifications,
        publish: impl FnOnce(&mut Self) -> T,
    ) -> T {
        let outer = self.publication.take();
        self.publication = Some(MountPublication {
            owner,
            tree,
            notifications: FxHashMap::default(),
        });
        for (path, (old, changed)) in notifications {
            self.notify(path, Some(&old), changed);
        }
        let result = publish(self);
        if let Some(batch) = &mut self.batch {
            batch.new_mounts.remove(&owner);
        }
        let publication = self.publication.take().expect("active mount publication");
        self.publication = outer;
        for (path, (old, changed)) in publication.notifications {
            if self.publication.is_some() {
                self.notify(path, Some(&old), changed);
                continue;
            }
            let values = self.state.value_slots();
            self.trees.retain(|&id, subs| {
                if !subs.removed.is_live() {
                    return false;
                }
                if id == tree {
                    subs.subs
                        .changed_for(path, Some(&old), values, |token| token != owner);
                } else {
                    subs.subs.changed(path, Some(&old));
                }
                true
            });
            self.notify_watches(path, changed, |token| token != owner);
        }
        result
    }

    pub(crate) fn with_event_action_checkpoint<T>(
        &mut self,
        evaluate: impl FnOnce(&mut Self) -> Checked<T>,
    ) -> Checked<T> {
        let checkpoint = self.action_interner().checkpoint();
        let result = evaluate(self);
        if result.is_err() {
            self.action_interner_mut().rollback(checkpoint);
        }
        result
    }

    /// Stages a write before any live value changes. A direct whole-path write returns its
    /// canonical proposal for publication to the host.
    pub(crate) fn stage_bundle_secret_write(
        &self,
        staged: &mut StagedWrites,
        path: PathId,
        value: UiValue,
    ) -> Result<(), InspectionWriteError> {
        use InspectionWriteError::ReadOnly;
        let writable = self.slot(path).is_some_and(|slot| {
            matches!(slot.origin, Host | Local)
                && slot.computed.is_none()
                && slot.secret.is_some()
                && !slot
                    .extern_refs
                    .as_ref()
                    .is_some_and(|(contract, _)| contract.read_only)
        });
        if !writable {
            return Err(ReadOnly);
        }
        let value = self
            .prepare_write_value(path, Cow::Owned(value))?
            .into_owned();
        staged.0.insert(path, value);
        Ok(())
    }

    pub(crate) fn stage_event_write<'a>(
        &self,
        staged: &'a mut StagedWrites,
        target: PathAccess<PathId>,
        mut value: UiValue,
    ) -> Result<Option<&'a UiValue>, InspectionWriteError> {
        use InspectionWriteError::InvalidProjection;

        let path = target.base;
        if let Some(channel) = target.channel {
            value = channel
                .merge(
                    &self.staged_value(staged, path).ok_or(InvalidProjection)?,
                    &value,
                )
                .ok_or(InvalidProjection)?;
        }
        self.stage_value(staged, path, value, None)?;
        Ok(if target.channel.is_none() {
            staged.0.get(&path)
        } else {
            None
        })
    }

    pub(super) fn staged_value(&self, staged: &StagedWrites, path: PathId) -> Option<UiValue> {
        self.state
            .staged_projection(path, &staged.0)
            .or_else(|| self.public_value(path).cloned())
    }

    pub(super) fn stage_value(
        &self,
        staged: &mut StagedWrites,
        mut path: PathId,
        mut value: UiValue,
        mut inferred_kind: Option<ValueKind>,
    ) -> Result<(), InspectionWriteError> {
        use InspectionWriteError::{InvalidProjection, ReadOnly, TypeMismatch};

        loop {
            if !self.public_writable_slot(path) {
                return Err(ReadOnly);
            }
            if let Some(lens) = self.value_lenses.get(&path) {
                let current = self
                    .staged_value(staged, lens.base)
                    .ok_or(InvalidProjection)?;
                value =
                    ValueField::replace(&lens.fields, current, value).ok_or(InvalidProjection)?;
                path = lens.base;
                continue;
            }
            value = self
                .prepare_write_value(path, Cow::Owned(value))?
                .into_owned();
            if let Some(expected) = inferred_kind.take() {
                let actual = crate::expr::value_kind(&value);
                if actual != expected
                    && !(self.vector_projection(path).is_some()
                        && matches!(actual, ValueKind::I64 | ValueKind::U64))
                {
                    return Err(TypeMismatch { expected, actual });
                }
            }
            if let Some((base, channel)) = self.vector_projection(path) {
                let current = self.staged_value(staged, base).ok_or(InvalidProjection)?;
                value = channel.merge(&current, &value).ok_or(InvalidProjection)?;
                path = base;
                continue;
            }
            if let Some(projection) = self.state.projections.get(&path) {
                if projection.writes_key() {
                    return Err(ReadOnly);
                }
                let list = projection.list;
                let (index, mut rows) =
                    if let Some(value) = self.state.staged_projection(list, &staged.0) {
                        let UiValue::List(rows) = value else {
                            return Err(InvalidProjection);
                        };
                        let index = unique_row_index(&rows, &projection.key_field, &projection.key)
                            .ok_or(InvalidProjection)?;
                        (index, rows)
                    } else {
                        let index = self.state.row_index(projection).ok_or(InvalidProjection)?;
                        let Some(UiValue::List(rows)) = self.public_value(list) else {
                            return Err(InvalidProjection);
                        };
                        (index, Arc::clone(rows))
                    };
                if let Some(edited) = edit_row_field(&rows[index], &projection.field, value)? {
                    Arc::make_mut(&mut rows)[index] = edited;
                }
                value = UiValue::List(rows);
                path = list;
            } else {
                staged.0.insert(path, value);
                return Ok(());
            }
        }
    }

    pub(crate) fn publish_staged_writes(&mut self, staged: StagedWrites) -> bool {
        self.publish_staged_write_revisions(staged).is_some()
    }

    pub(crate) fn publish_staged_write_revisions(&mut self, staged: StagedWrites) -> Option<u64> {
        staged
            .0
            .into_iter()
            .filter_map(|(path, value)| {
                let index = self
                    .state
                    .interner
                    .index(path)
                    .expect("validated event path");
                let cause = self.source_write_attribution(path, None);
                self.publish_source(path, index, value, cause)
                    .then(|| self.state.paths[index].revision)
            })
            .max()
    }

    fn checkpoint(&mut self, mount: MountToken) -> Journal {
        let state = &self.state;
        Journal {
            mount,
            paths: state.paths.len(),
            temporary_cursor: state.interner.temporary_cursor(),
            added: SmallVec::new(),
            actions: state.actions.checkpoint(),
            environment: state.environment.clone(),
            touched: self.touched_path_buffers.pop().unwrap_or_default(),
            topology: None,
            attributions: FxHashMap::default(),
            projected: FxHashSet::default(),
            input_registered: false,
            surfaces: SmallVec::new(),
            surface_updates: SmallVec::new(),
            local_edits: FxHashMap::default(),
            value_revision: self.value_revision,
            privacy_generation: self.privacy_generation,
            evaluation_faults: self.evaluation_faults,
        }
    }

    /// Runs a group of local path edits in a savepoint of the enclosing publication.
    pub(crate) fn with_local_edit_checkpoint<T>(
        &mut self,
        edit: impl FnOnce(&mut Self) -> Result<T, SettlementOutcome>,
    ) -> Result<T, SettlementOutcome> {
        self.reap_dropped_mounts();
        let parent = self.journal.take();
        self.journal = Some(self.checkpoint(MountToken::default()));
        let result = edit(self);
        let mut checkpoint =
            mem::replace(&mut self.journal, parent).expect("local edit checkpoint");
        if result.is_err() {
            self.rollback_checkpoint(checkpoint);
        } else if let Some(parent) = &mut self.journal {
            for (path, before) in checkpoint.touched.drain() {
                if self
                    .state
                    .interner
                    .index(path)
                    .is_some_and(|index| index < parent.paths)
                    && !PathInterner::temporary_since(path, parent.temporary_cursor)
                {
                    parent.touched.entry(path).or_insert(before);
                }
            }
            for (address, before) in checkpoint.local_edits {
                parent.local_edits.entry(address).or_insert(before);
            }
            for (path, before) in checkpoint.attributions {
                parent.attributions.entry(path).or_insert(before);
            }
            self.recycle_touched_paths(checkpoint.touched);
        } else {
            for (path, (old, changed)) in self.checkpoint_notifications(&checkpoint) {
                self.notify(path, Some(&old), changed);
            }
            self.recycle_touched_paths(checkpoint.touched);
        }
        result
    }

    fn checkpoint_notifications(&self, journal: &Journal) -> MountNotifications {
        journal
            .touched
            .iter()
            .filter_map(|(&path, (before, old))| {
                self.state
                    .checkpoint_notification(path, before, old)
                    .map(|changed| (path, (old.value.clone(), changed)))
            })
            .collect()
    }

    fn finish_mount_preparation(&mut self, journal: Journal) -> MountNotifications {
        if let Some(batch) = &mut self.batch
            && batch.stage == PublicationStage::PhaseAStaging
        {
            let revision = batch.revision + 1;
            for (&path, (before, old)) in &journal.touched {
                if let Some(changed) = self.state.checkpoint_notification(path, before, old) {
                    batch.revision = revision;
                    batch.changed_at.insert(path, revision);
                    batch
                        .notifications
                        .entry(path)
                        .and_modify(|(_, changed_before)| *changed_before |= changed)
                        .or_insert_with(|| (old.value.clone(), changed));
                }
            }
            if !journal.added.is_empty()
                || !journal.touched.is_empty()
                || journal.input_registered
                || !journal.projected.is_empty()
                || !journal.surface_updates.is_empty()
                || !journal.local_edits.is_empty()
                || journal.actions != self.state.actions.checkpoint()
                || !journal.attributions.is_empty()
                || journal.evaluation_faults != self.evaluation_faults
                || journal.environment.locale_revision != self.state.environment.locale_revision
                || journal.topology.is_some()
            {
                batch.checkpoints.push(journal);
            } else {
                self.recycle_touched_paths(journal.touched);
            }
            FxHashMap::default()
        } else {
            let notifications = self.checkpoint_notifications(&journal);
            self.commit_checkpoint(journal);
            notifications
        }
    }

    fn recycle_touched_paths(&mut self, mut touched: TouchedPaths) {
        if touched.capacity() != 0 {
            touched.clear();
            self.touched_path_buffers.push(touched);
        }
    }

    fn commit_checkpoint(&mut self, journal: Journal) {
        self.recycle_touched_paths(journal.touched);
        let Some(mount) = self.mounts.get_mut(&journal.mount) else {
            return;
        };
        let surface_paths = journal
            .surfaces
            .iter()
            .flat_map(|key| self.surface_env[key].paths)
            .collect::<SmallVec<[_; 16]>>();
        mount
            .owned_paths
            .extend(journal.added.into_iter().filter(|&path| {
                PathInterner::temporary_since(path, journal.temporary_cursor)
                    && !self.state.projections.contains_key(&path)
                    && !self.state.channels.contains_key(&path)
                    && !surface_paths.contains(&path)
            }));
        mount.next_projections.extend(journal.projected);
    }

    fn rollback_checkpoint(&mut self, journal: Journal) {
        self.rollback_mount_schema(&journal);
        if journal.input_registered {
            self.mounts
                .get_mut(&journal.mount)
                .expect("active mount")
                .input = None;
        }
        for (key, before) in &journal.surface_updates {
            self.surface_env.insert(*key, *before);
        }
        for &(tree, surface) in &journal.surfaces {
            self.take_surface_environment(tree, surface);
        }
        for (&path, edit) in &journal.local_edits {
            if let Some(edit) = edit {
                self.local_edits.insert(path, edit.clone());
            } else {
                self.local_edits.remove(&path);
            }
        }
        self.value_revision = journal.value_revision;
        self.privacy_generation = journal.privacy_generation;
        self.evaluation_faults = journal.evaluation_faults;
        for &path in journal.touched.keys().chain(&journal.added) {
            self.bundle_changes.changed(path);
        }
        let touched = journal.rollback(&mut self.state, self.attributions.as_mut());
        self.recycle_touched_paths(touched);
    }
}

impl DataStore {
    accessors! {
        pub(super) fn touch(&mut self, path: PathId) -> () = {
            if let Some(journal) = &mut self.journal { journal.save(&self.state, path); }
        };
        #[cfg(test)]
        pub(super) fn transaction<T>(&mut self, mount: MountToken, operation: impl FnOnce(&mut Self) -> Checked<T>) -> Checked<T> = {
            let (value, notifications) = self.prepare_mount(mount, operation)?;
            for (path, (old, changed)) in notifications {
                self.notify(path, Some(&old), changed);
            }
            Ok(value)
        };
        /// Borrows a mount's sources while its candidate reads and stages store values.
        pub(crate) fn prepare_owned_mount<T>(&mut self, mount: MountToken, operation: impl FnOnce(&mut Self, &MountSources) -> Checked<T>) -> Checked<(T, MountNotifications)> = {
            let sources = mem::take(self.mount_sources_mut(mount));
            let lease = MountSourceLease { store: self, mount, sources };
            lease.store.prepare_mount(mount, |store| operation(store, &lease.sources))
        };
        /// Stages edits without notifying binding or structural readers.
        pub(crate) fn prepare_mount<T>(&mut self, mount: MountToken, operation: impl FnOnce(&mut Self) -> Checked<T>) -> Checked<(T, MountNotifications)> = {
            self.reap_dropped_mounts();
            let resume = self.journal.take().map(|journal| {
                assert!(self.batch.as_ref().is_some_and(|batch| batch.stage == PublicationStage::PhaseAStaging));
                let owner = journal.mount;
                self.finish_mount_preparation(journal);
                owner
            });
            self.journal = Some(self.checkpoint(mount));
            let result = operation(self);
            let journal = self.journal.take().expect("active store transaction");
            let result = match result {
                Err(error) => {
                    self.rollback_checkpoint(journal);
                    Err(error)
                }
                Ok(value) => Ok((value, self.finish_mount_preparation(journal))),
            };
            self.journal = resume.map(|owner| self.checkpoint(owner));
            result
        };
        /// Compatibility wrapper for actions that do not require an additional mount candidate.
        /// Use [`Self::publish_frame`] to supply affected mounts and receive admission errors.
        pub fn drain_actions(&mut self, tree: &mut UiTree) -> Vec<UiAction> =
            {
                self.publish_frame(tree, []).map_or_else(|_| Vec::new(), |batch| batch.into_actions().collect())
            };
    }
}

impl Journal {
    fn rollback(
        mut self,
        state: &mut StoreState,
        attributions: Option<&mut Attributions>,
    ) -> TouchedPaths {
        for path in self.added.into_iter().rev() {
            let index = state.interner.index(path).expect("new path");
            state.forget_projection(path);
            state.interner.remove(path, index < self.paths);
            if index < self.paths {
                state.paths[index] = PathState::default();
                state.values.replace(index, Null);
            }
        }
        state.paths.truncate(self.paths);
        state.values.truncate(self.paths);
        state.interner.truncate(self.paths - 1);
        state.actions.rollback(self.actions);
        if let Some((topology, work)) = self.topology {
            state.topology = topology;
            state.derived_work = work;
        }
        let mut restore_rows = SmallVec::<[_; 4]>::new();
        for (path, (slot, value)) in self.touched.drain() {
            let index = state.interner.index(path).expect("existing path");
            if slot.computed.is_some() {
                state
                    .derived_work
                    .set(slot.rank_index as usize, slot.queued);
            }
            state.paths[index] = slot;
            state.values.restore(index, value);
            if state.rows.contains_key(&path) {
                restore_rows.push(path);
            }
        }
        for path in restore_rows {
            let slot = state.interner.index(path).expect("live row list");
            let rows = state.values[slot].as_list().unwrap_or_default();
            for (field, fields) in state.rows.get_mut(&path).into_iter().flatten() {
                refresh_row_indices(rows, field, fields);
            }
        }
        if let Some(attributions) = attributions {
            attributions.rollback(self.attributions);
        }
        state.environment = self.environment;
        self.touched
    }

    pub(super) fn save(&mut self, state: &StoreState, path: PathId) {
        let index = state.interner.index(path).expect("touched path");
        if index < self.paths && !PathInterner::temporary_since(path, self.temporary_cursor) {
            self.touched
                .entry(path)
                .or_insert_with(|| (state.paths[index].clone(), state.values.save(index)));
        }
    }
}

impl StoreState {
    fn checkpoint_notification(
        &self,
        path: PathId,
        before: &PathState,
        old: &SavedValue,
    ) -> Option<bool> {
        let current = self
            .interner
            .index(path)
            .and_then(|index| self.paths.get(index));
        let changed = !self.value_equals(path, &old.value)
            || current.is_some_and(|slot| slot.fault != before.fault);
        (changed || current.is_some_and(|slot| slot.input_generation != before.input_generation))
            .then_some(changed)
    }
}
