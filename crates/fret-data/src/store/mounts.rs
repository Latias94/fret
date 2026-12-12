//! Mount registration, owned paths, and subtree retirement.

use super::*;

pub(super) struct MountRuntime {
    pub(super) tree: TreeId,
    pub(super) root: NodeId,
    // A parent can remove this root while the child handle is absent.
    pub(super) tracked_nodes: SparseSecondaryMap<NodeId, bool>,
    pub(super) gpu: (NodeId, GpuAdmissionBudget),
    pub(super) input: Option<MountInput>,
    pub(super) namespace: MountId,
    pub(super) pooled: bool,
    pub(super) transactional_row_sources: FxHashSet<PathId>,
    pub(super) bundle_parent: Option<MountToken>,
    pub(super) bundle_action_prompts: FxHashMap<crate::ActionId, SmolStr>,
    pub(super) sources: MountSources,
    pub(super) owned_paths: FxHashSet<PathId>,
    pub(super) changes: MountChanges,
    pub(super) watched: FxHashSet<PathId>,
    pub(super) watched_rows: RowWatches,
    pub(super) projected: FxHashSet<PathId>,
    pub(super) next_projections: FxHashSet<PathId>,
    pub(super) schema: Option<Box<compat::MountSchema>>,
}

#[derive(Debug, Default)]
pub(crate) struct MountSources {
    pub(crate) definitions: Definitions,
    pub(crate) tokens: FxHashSet<PathId>,
    pub(crate) scoped_tokens: FxHashSet<PathId>,
}

#[derive(Debug, Default)]
pub(crate) struct Definitions {
    pub(crate) externs: Vec<PathId>,
    pub(crate) state: FxHashSet<PathId>,
    pub(crate) computed: FxHashSet<PathId>,
}

#[derive(Debug, Default)]
pub(crate) struct DroppedMounts {
    pending: AtomicBool,
    pub(super) queue: Mutex<Vec<(MountToken, Vec<NodeId>)>>,
}

impl DroppedMounts {
    pub(crate) fn push(&self, token: MountToken, nodes: impl Iterator<Item = NodeId>) {
        let nodes = nodes.collect();
        let mut queue = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
        queue.push((token, nodes));
        self.pending.store(true, Ordering::Release);
    }

    pub(super) fn pending_tokens(&self) -> FxHashSet<MountToken> {
        if !self.pending.load(Ordering::Acquire) {
            return FxHashSet::default();
        }
        self.queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .map(|(token, _)| *token)
            .collect()
    }

    fn take(&self) -> Vec<(MountToken, Vec<NodeId>)> {
        if !self.pending.load(Ordering::Acquire) {
            return Vec::new();
        }
        let mut queue = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
        self.pending.store(false, Ordering::Relaxed);
        mem::take(&mut *queue)
    }
}

impl DataStore {
    accessors! {
        pub(crate) fn mount_changes(&self, token: MountToken) -> Option<&MountChanges> = Some(&self.mounts.get(&token)?.changes);
        pub(crate) fn mount_namespace(&self, token: MountToken) -> Option<&MountId> =
            Some(&self.mounts.get(&token)?.namespace);
        pub(crate) fn mount_changes_mut(&mut self, token: MountToken) -> &mut MountChanges = &mut self.mounts.get_mut(&token).expect("active mount").changes;
        pub(crate) fn mount_sources_mut(&mut self, token: MountToken) -> &mut MountSources = &mut self.mounts.get_mut(&token).expect("active mount").sources;
        pub(crate) fn has_structural_reads(&self, token: MountToken) -> bool = self.mounts.get(&token)
            .is_some_and(|mount| !mount.watched.is_empty() || !mount.watched_rows.is_empty());
    }
}

impl DataStore {
    pub(crate) fn advance_frame(
        &mut self,
        tree: &mut UiTree,
        input: crate::frame::SurfaceFrameInput,
    ) {
        if let Some(clock) = input.clock() {
            input.catch_up_motion(tree);
            let _ = tree.tick_animations_domains_for_frame(clock.frame_epoch, 0.0, 0.0);
        } else if let Some(epoch) = input.frame_epoch() {
            let _ = tree.tick_animations_for_frame(epoch, input.delta_seconds);
        } else {
            let _ = tree.tick_animations(input.delta_seconds);
        }
        // A drained cue queue can accept pending markers at the existing time sample.
        self.advance_choreography(tree);
        self.bundle_choreography
            .advance(tree, &self.state.actions, self.privacy_generation);
    }

    fn advance_choreography(&mut self, tree: &mut UiTree) {
        let tree_id = tree.id();
        let wakes = &mut self.choreography_wakes;
        let ran = self
            .choreography
            .advance(tree, &mut self.state.actions, self.privacy_generation);
        if !ran {
            wakes.retain(|&(owner, _), _| owner != tree_id);
            return;
        }
        // The choreography store reports whether anything ran. Reuse that time sample
        // to distinguish settled playbacks from mounts that still need a frame.
        for (&token, mount) in &self.mounts {
            if mount.tree != tree_id {
                continue;
            }
            let key = (tree_id, token);
            let surface = mount.gpu.0;
            let Some(owner) = tree.occupant_id(surface) else {
                wakes.remove(&key);
                continue;
            };
            let mut playback = self.choreography.take(tree_id, token);
            let pending = playback.advance(tree, &mut self.state.actions, self.privacy_generation);
            self.choreography.put(tree_id, token, playback);
            if !pending {
                wakes.remove(&key);
                continue;
            }
            let demand = WakeDemand::ContinuousFrame;
            if wakes
                .get(&key)
                .is_some_and(|(root, wake)| *root == surface && wake.update(demand, None))
            {
                continue;
            }
            if let Some(wake) = tree.register_scoped_wake(
                surface,
                owner,
                WakeReason::Custom("choreography"),
                demand,
                None,
            ) {
                wakes.insert(key, (surface, wake));
            }
        }
    }

    /// Releases a retired tree's mounts, subscriptions, and pending binding work.
    pub fn remove_tree(&mut self, tree: TreeId) {
        self.trees.remove(&tree);
        self.bundle_choreography.remove_tree(tree);
        self.material_paint_revisions.remove(&tree);
        self.choreography_wakes
            .retain(|(owner, _), _| *owner != tree);
        self.surface_removals.remove(&tree);
        self.gpu_surface_limits
            .retain(|(owner, _), _| *owner != tree);
        self.local_edits.retain(|_, edit| edit.owner.tree != tree);
        self.local_receipts.remove(&tree);
        self.deferred_frame_actions.remove(&tree);
        self.published_begins.retain(|&(owner, _), _| owner != tree);
        self.confirmation_decisions
            .retain(|(request, _)| request.event.source_occupant().tree != tree);
        for path in self
            .retiring_projections
            .remove(&tree)
            .into_iter()
            .flatten()
        {
            self.retire_projection(path);
        }
        let mounts: Vec<_> = self
            .mounts
            .iter()
            .filter_map(|(&token, mount)| (mount.tree == tree).then_some(token))
            .collect();
        for token in mounts {
            self.remove_mount(token);
        }
        let surfaces: SmallVec<[_; 4]> = self
            .surface_env
            .keys()
            .filter_map(|&(owner, surface)| (owner == tree).then_some(surface))
            .collect();
        for surface in surfaces {
            self.remove_surface_environment(tree, surface);
        }
        self.reap_dropped_mounts();
    }

    pub(crate) fn register_mount(
        &mut self,
        tree: TreeId,
        token: MountToken,
        namespace: &MountId,
    ) -> Option<Weak<DroppedMounts>> {
        self.reap_dropped_mounts();
        if self.mounts.values().any(|mount| {
            let other = &mount.namespace;
            namespace == other || namespace.contains(&other.0) || other.contains(&namespace.0)
        }) {
            return None;
        }
        self.mounts.insert(
            token,
            MountRuntime {
                tree,
                root: NodeId::default(),
                tracked_nodes: SparseSecondaryMap::new(),
                gpu: Default::default(),
                input: None,
                namespace: namespace.clone(),
                pooled: false,
                transactional_row_sources: FxHashSet::default(),
                bundle_parent: None,
                bundle_action_prompts: FxHashMap::default(),
                sources: MountSources::default(),
                owned_paths: FxHashSet::default(),
                changes: MountChanges::default(),
                watched: FxHashSet::default(),
                watched_rows: RowWatches::default(),
                projected: FxHashSet::default(),
                next_projections: FxHashSet::default(),
                schema: None,
            },
        );
        if let Some(batch) = &mut self.batch
            && batch.stage == PublicationStage::PhaseAStaging
        {
            batch.new_mounts.insert(token);
        }
        Some(Arc::downgrade(&self.dropped_mounts))
    }

    pub(crate) fn set_mount_root(&mut self, token: MountToken, root: NodeId) {
        let mount = self.mounts.get_mut(&token).expect("active mount");
        if mount.root != NodeId::default() {
            self.mount_roots.remove(&(mount.tree, mount.root));
        }
        mount.root = root;
        self.mount_roots.insert((mount.tree, root), token);
    }

    pub(crate) fn retain_published_mount(&mut self, token: MountToken) {
        if let Some(batch) = &mut self.batch {
            batch.new_mounts.remove(&token);
        }
    }

    pub(crate) fn mount_at_root(&self, tree: TreeId, root: NodeId) -> Option<MountToken> {
        self.mount_roots.get(&(tree, root)).copied()
    }

    pub(crate) fn track_mount_node(
        &mut self,
        token: MountToken,
        node: NodeId,
        host_container: bool,
    ) {
        self.mounts
            .get_mut(&token)
            .expect("active mount")
            .tracked_nodes
            .insert(node, host_container);
    }

    pub(crate) fn allocate_bundle_state(&mut self, token: MountToken, value: UiValue) -> PathId {
        self.allocate_bundle_sample_slot(token, Some(value))
    }

    pub(crate) fn allocate_bundle_secret_state(
        &mut self,
        token: MountToken,
        value: UiValue,
    ) -> PathId {
        let (path, index) = self.state.interner.insert_anonymous();
        self.init_path_slot(
            path,
            index,
            PathState {
                origin: Local,
                initialized: true,
                secret: Some(value),
                ..Default::default()
            },
            UiValue::Null,
        );
        self.mounts
            .get_mut(&token)
            .expect("active event scope")
            .owned_paths
            .insert(path);
        path
    }

    pub(crate) fn allocate_bundle_sample_slot(
        &mut self,
        token: MountToken,
        value: Option<UiValue>,
    ) -> PathId {
        let (path, index) = self.state.interner.insert_anonymous();
        self.init_path_slot(
            path,
            index,
            PathState {
                origin: Local,
                initialized: value.is_some(),
                ..Default::default()
            },
            value.unwrap_or_default(),
        );
        self.mounts
            .get_mut(&token)
            .expect("active event scope")
            .owned_paths
            .insert(path);
        path
    }

    pub(crate) fn set_bundle_sample_slot(&mut self, path: PathId, value: Option<UiValue>) -> bool {
        let Some(index) = self.state.interner.index(path) else {
            return false;
        };
        let initialized = value.is_some();
        let presence_changed = self.state.paths[index].initialized != initialized;
        if presence_changed {
            self.touch(path);
            let slot = &mut self.state.paths[index];
            slot.initialized = initialized;
            slot.input_generation = slot.input_generation.wrapping_add(1);
        }
        let changed = self.write(path, value.unwrap_or_default());
        if presence_changed && !changed {
            self.value_changed(path, None, None);
        }
        presence_changed || changed
    }

    pub(crate) fn transfer_bundle_state(
        &mut self,
        old: MountToken,
        new: MountToken,
        path: PathId,
    ) -> bool {
        if !self
            .mounts
            .get_mut(&old)
            .is_some_and(|mount| mount.owned_paths.remove(&path))
        {
            return false;
        }
        self.mounts
            .get_mut(&new)
            .expect("active event scope")
            .owned_paths
            .insert(path);
        if let Some(lens) = self.value_lenses.get_mut(&path) {
            lens.owner = Some(new);
            if let Some((base, channel, owner)) = self.state.channels.get_mut(&path) {
                let readers = self
                    .state
                    .channel_readers
                    .get_mut(base)
                    .expect("live channel");
                readers.remove(&(*channel, *owner));
                readers.insert((*channel, new), path);
                *owner = new;
            }
        }
        true
    }

    #[cfg(feature = "source")]
    pub(crate) fn link_bundle_mount(&mut self, token: MountToken, parent: MountToken) {
        if let Some(mount) = self.mounts.get_mut(&token) {
            mount.bundle_parent = Some(parent);
        }
    }

    pub(crate) fn preserve_bundle_edit_paths(&mut self, tree: &UiTree, token: MountToken) {
        let pending = self.queued_projections(tree);
        let Some(mount) = self.mounts.get_mut(&token) else {
            return;
        };
        let retired: SmallVec<[_; 4]> = pending
            .into_iter()
            .filter(|path| mount.owned_paths.remove(path))
            .collect();
        for path in retired {
            if let Some(lens) = self.value_lenses.get_mut(&path) {
                lens.owner = None;
            }
            self.hold_projection(tree.id(), path);
        }
    }

    pub(crate) fn set_bundle_action_confirmations(
        &mut self,
        token: MountToken,
        prompts: &FxHashMap<crate::ActionId, SmolStr>,
    ) {
        if let Some(mount) = self.mounts.get_mut(&token) {
            mount.bundle_action_prompts.clone_from(prompts);
        }
    }

    pub(crate) fn bundle_action_confirmations(
        &self,
        token: MountToken,
        actions: &[UiAction],
    ) -> SmallVec<[(crate::ActionId, SmolStr); 2]> {
        let Some(mount) = self.mounts.get(&token) else {
            return SmallVec::new();
        };
        actions
            .iter()
            .filter_map(|action| {
                let UiAction::Trigger { action, .. } = action else {
                    return None;
                };
                Some((*action, mount.bundle_action_prompts.get(action)?.clone()))
            })
            .collect()
    }

    pub(crate) fn untrack_mount_node(&mut self, token: MountToken, node: NodeId) -> bool {
        self.mounts
            .get_mut(&token)
            .expect("active mount")
            .tracked_nodes
            .remove(node)
            .unwrap_or(false)
    }

    pub(crate) fn take_tracked_mount_nodes(
        &mut self,
        token: MountToken,
    ) -> SparseSecondaryMap<NodeId, bool> {
        mem::take(
            &mut self
                .mounts
                .get_mut(&token)
                .expect("active mount")
                .tracked_nodes,
        )
    }

    pub(crate) fn retire_instance_path(&mut self, token: MountToken, path: PathId) {
        if self
            .mounts
            .get_mut(&token)
            .is_some_and(|mount| mount.owned_paths.remove(&path))
        {
            self.retire_local_path(path);
            self.reset_source(path);
            self.remove_path_slot(path);
        }
    }

    pub(crate) fn remove_mount(&mut self, token: MountToken) -> Option<MountChanges> {
        self.watch(token, FxHashSet::default());
        self.watch_rows(token, RowWatches::default());
        let mount = self.mounts.remove(&token)?;
        self.mount_roots.remove(&(mount.tree, mount.root));
        self.choreography.remove(mount.tree, token);
        self.choreography_wakes.remove(&(mount.tree, token));
        self.events.retain(|_, events| events.mount != token);
        if let Some(tree) = self.trees.get_mut(&mount.tree) {
            tree.subs.work.remove(&token);
        }
        let MountSources {
            definitions,
            tokens,
            scoped_tokens,
        } = mount.sources;
        let Definitions {
            externs,
            state,
            mut computed,
        } = definitions;
        computed.extend(
            mount
                .owned_paths
                .iter()
                .copied()
                .filter(|&path| self.slot(path).is_some_and(|slot| slot.computed.is_some())),
        );
        let _ = self.replace_computed_internal(computed.into_iter().map(|path| (path, None)));
        for path in state.into_iter().chain(tokens).chain(scoped_tokens) {
            self.retire_local_path(path);
            self.reset_source(path);
        }
        for path in externs {
            self.release_extern(path);
        }
        for &path in mount.projected.union(&mount.next_projections) {
            self.retire_projection(path);
        }
        for path in mount.owned_paths {
            self.retire_local_path(path);
            self.reset_source(path);
            self.remove_path_slot(path);
        }
        Some(mount.changes)
    }

    pub(crate) fn record_retired_delta(
        &mut self,
        token: MountToken,
        delta: crate::patch::MountDelta,
    ) {
        if delta != crate::patch::MountDelta::default() {
            self.retired_deltas.insert(token, delta);
        }
    }

    pub(crate) fn retire_removed_mount(&mut self, tree: &UiTree, root: NodeId, token: MountToken) {
        debug_assert!(tree.kind(root).is_none());
        let nodes = self.take_tracked_mount_nodes(token);
        let changes = self.mount_changes_mut(token);
        for (node, host_container) in nodes {
            changes.remove(node, host_container);
        }
        self.preserve_unmount_edits(tree, token);
        let mut changes = self.remove_mount(token).expect("registered mount root");
        self.record_retired_delta(token, changes.take_delta());
        self.remove_surface_environment(tree.id(), root);
    }

    pub(crate) fn take_retired_delta(
        &mut self,
        token: MountToken,
    ) -> Option<crate::patch::MountDelta> {
        self.retired_deltas.remove(&token)
    }

    pub(crate) fn reap_dropped_mounts(&mut self) {
        if self.journal.is_some() || self.batch.is_some() {
            return;
        }
        for (token, nodes) in self.dropped_mounts.take() {
            self.retired_deltas.remove(&token);
            let Some(mount) = self.mounts.get(&token) else {
                continue;
            };
            let tree = mount.tree;
            if let Some(bindings) = self.trees.get_mut(&tree) {
                for node in nodes {
                    if bindings
                        .nodes
                        .get(node)
                        .is_some_and(|links| links.owner == token)
                    {
                        bindings.unsubscribe(node);
                    }
                }
                if bindings.nodes.is_empty() {
                    self.trees.remove(&tree);
                }
            }
            self.remove_mount(token);
        }
    }
}
