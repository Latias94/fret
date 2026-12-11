use super::controller::RetainedCandidatePaths;
use super::*;
use crate::frame::{EditSettlement, PublishedBatch};
use crate::patch::events::StagedActions;

#[derive(Default)]
struct MountBatch {
    metrics: Option<crate::frame::SurfaceFrameInput>,
    drain_actions: bool,
    replacement: Option<(MountToken, Arc<CompiledModule>)>,
    allow_direct: bool,
}

struct TreeMounts<'tree, 'mount> {
    tree: &'tree mut UiTree,
    mounts: SmallVec<[&'mount mut MountedBlueprint; 4]>,
    actions: StagedActions,
    plans: SmallVec<[Option<PreparedApply>; 4]>,
}

impl<'tree, 'mount> TreeMounts<'tree, 'mount> {
    fn new(
        tree: &'tree mut UiTree,
        mounts: impl IntoIterator<Item = &'mount mut MountedBlueprint>,
    ) -> Self {
        Self {
            tree,
            mounts: mounts.into_iter().collect(),
            actions: StagedActions::default(),
            plans: SmallVec::new(),
        }
    }
}

impl PreparedApply {
    pub(super) fn layout_only() -> Self {
        Self {
            #[cfg(feature = "source")]
            bundle: None,
            replacement: None,
            container_sites: None,
            themes: None,
            reload: ReloadPlan::RuntimeUpdate,
            #[cfg(feature = "hot-reload")]
            prior: None,
            derived: 0,
            notifications: FxHashMap::default(),
            closing_layers: SmallVec::new(),
            plan: PreparedReconcile {
                reset_state: false,
                initial: false,
                initial_parent: None,
                interaction_limits: None,
                preflight_presence: false,
                desired: None,
                keymap: None,
                retained: GpuAdmissionBudget::default(),
                definitions: None,
                tokens: None,
            },
        }
    }
}

impl DataStore {
    /// Routes writes through this mount's projections of `source` to the host.
    /// Register before attaching controllers that cache a write route for storeless input.
    /// The registration belongs to the live mount and is removed when the mount retires.
    pub fn register_transactional_row_source(
        &mut self,
        mount: &MountedBlueprint,
        source: PathId,
    ) -> bool {
        mount.check_store(self).is_ok() && self.register_mount_row_writer(mount.token, source)
    }

    /// Settles all the supplied mounts as one batch while keeping queued input for publication.
    pub fn flush_mounts<'mount>(
        &mut self,
        tree: &mut UiTree,
        mounts: impl IntoIterator<Item = &'mount mut MountedBlueprint>,
    ) -> Result<crate::patch::PublishBatchId> {
        self.publish_mount_group(tree, mounts, None, false)
            .map(|batch| batch.id)
    }

    /// Publishes queued edits and all affected mounts before releasing host actions.
    pub fn publish_frame<'mount>(
        &mut self,
        tree: &mut UiTree,
        mounts: impl IntoIterator<Item = &'mount mut MountedBlueprint>,
    ) -> Result<PublishedBatch> {
        self.publish_mount_group(tree, mounts, None, true)
    }

    /// Publishes queued edits and ingress for several trees sharing this store.
    /// Supply the affected mounts with their owning trees. If any candidate is
    /// rejected, every tree keeps its queued input and ingress can be retried.
    /// On success, each tree's actions and receipts appear in input order, with
    /// a shared publication ID. An empty input leaves pending ingress queued.
    pub fn publish_frames<'tree, 'mount, Mounts>(
        &mut self,
        groups: impl IntoIterator<Item = (&'tree mut UiTree, Mounts)>,
    ) -> Result<Vec<PublishedBatch>>
    where
        Mounts: IntoIterator<Item = &'mount mut MountedBlueprint>,
    {
        let mut groups: SmallVec<[_; 1]> = groups
            .into_iter()
            .map(|(tree, mounts)| TreeMounts::new(tree, mounts))
            .collect();
        self.publish_mount_batches(
            &mut groups,
            &MountBatch {
                drain_actions: true,
                allow_direct: true,
                ..Default::default()
            },
            &mut (),
        )
        .map(SmallVec::into_vec)
    }

    pub(crate) fn publish_mount_group<'mount>(
        &mut self,
        tree: &mut UiTree,
        mounts: impl IntoIterator<Item = &'mount mut MountedBlueprint>,
        metrics: Option<crate::frame::SurfaceFrameInput>,
        drain_actions: bool,
    ) -> Result<PublishedBatch> {
        self.publish_mount_batch(
            tree,
            mounts,
            MountBatch {
                metrics,
                drain_actions,
                allow_direct: true,
                ..Default::default()
            },
            &mut (),
        )
    }

    #[doc(hidden)]
    pub fn publish_mounts_with<'mount>(
        &mut self,
        tree: &mut UiTree,
        mounts: impl IntoIterator<Item = &'mount mut MountedBlueprint>,
        metrics: Option<crate::frame::SurfaceFrameInput>,
        drain_actions: bool,
        controllers: &mut impl MountPublication,
    ) -> Result<PublishedBatch> {
        self.publish_mount_batch(
            tree,
            mounts,
            MountBatch {
                metrics,
                drain_actions,
                ..Default::default()
            },
            controllers,
        )
    }

    #[doc(hidden)]
    #[cfg(feature = "hot-reload")]
    pub fn reload_mount_with(
        &mut self,
        tree: &mut UiTree,
        mount: &mut MountedBlueprint,
        blueprint: UiBlueprint,
        controllers: &mut impl MountPublication,
    ) -> Result<()> {
        self.reload_mount_group_with(tree, mount, blueprint, [], controllers)
    }

    /// Reloads one source and admits any supplied peer mounts in the same publication.
    #[cfg(feature = "hot-reload")]
    pub fn reload_mount_group_with<'mount>(
        &mut self,
        tree: &mut UiTree,
        mount: &'mount mut MountedBlueprint,
        blueprint: UiBlueprint,
        peers: impl IntoIterator<Item = &'mount mut MountedBlueprint>,
        controllers: &mut impl MountPublication,
    ) -> Result<()> {
        mount.check_owner(tree, self)?;
        mount.retire_if_lost(tree, self);
        mount.ensure_mounted(self)?;
        let source = Arc::new(blueprint);
        let program = mount
            .compile_patch(self, &source, None)
            .map_err(|error| source.attach_error_source(error.into()))?;
        let batch = MountBatch {
            replacement: Some((mount.token, program)),
            ..Default::default()
        };
        self.publish_mount_batch(
            tree,
            std::iter::once(mount).chain(peers),
            batch,
            controllers,
        )
        .map(|_| ())
        .map_err(|error| source.attach_error_source(error))
    }

    fn publish_mount_batch<'mount>(
        &mut self,
        tree: &mut UiTree,
        mounts: impl IntoIterator<Item = &'mount mut MountedBlueprint>,
        batch: MountBatch,
        controllers: &mut impl MountPublication,
    ) -> Result<PublishedBatch> {
        self.publish_mount_batches(&mut [TreeMounts::new(tree, mounts)], &batch, controllers)
            .map(|mut published| published.pop().expect("one tree published"))
    }

    fn publish_mount_batches(
        &mut self,
        groups: &mut [TreeMounts<'_, '_>],
        batch: &MountBatch,
        controllers: &mut impl MountPublication,
    ) -> Result<SmallVec<[PublishedBatch; 1]>> {
        if groups.is_empty() {
            return Ok(SmallVec::new());
        }
        for TreeMounts { tree, mounts, .. } in &mut *groups {
            if mounts.len() > 1 {
                mounts.sort_by_key(|mount| {
                    std::iter::successors(tree.parent(mount.root()), |&node| tree.parent(node))
                        .count()
                });
            }
            tree.defer_observer_invalidations(|tree| {
                // External destruction revokes authority independently of admission.
                for mount in mounts {
                    mount.retire_if_lost(tree, self);
                }
                if batch.drain_actions {
                    tree.flush_drag_events();
                }
                self.retire_local_edit_occupants(tree);
                self.release_delivered_projections(tree);
            });
        }
        let mut store = self.begin_publication();
        let direct = batch.allow_direct
            && matches!(&*groups, [TreeMounts { tree, mounts, .. }]
                if !mounts.is_empty()
                    && batch.metrics.is_none_or(|input| store.surface_metrics_unchanged(tree, input))
                    && mounts.iter().all(|mount| mount.can_flush_layout_directly(tree, &store))
                    && store.can_publish_layout_directly(tree, None, true));
        if !direct && let Err(error) = store.prepare_mount_batches(groups, batch, controllers) {
            store.reject_publication_for(groups.iter_mut().map(|group| &mut *group.tree));
            return Err(error.into());
        }
        store.start_atomic_publish([]);
        for group in &mut *groups {
            if direct {
                group.actions = store.stage_frame_actions(group.tree, !batch.drain_actions);
            }
            store.hold_staged_action_projections(
                group.tree,
                group.actions.actions.iter().map(|item| &item.action),
            );
        }
        let mut projection = Ok(());
        for TreeMounts {
            tree,
            mounts,
            actions,
            plans,
        } in &mut *groups
        {
            tree.defer_observer_invalidations(|tree| {
                tree.consume_published_input(actions.consumed.0, actions.consumed.1);
                if direct {
                    store.sync_tree_language(tree);
                } else {
                    let result =
                        store.publish_tree_mounts(tree, mounts, actions, plans, controllers);
                    projection = std::mem::replace(&mut projection, Ok(())).and(result);
                }
                for mount in &mut *mounts {
                    if !mount.retired && store.mount_changes(mount.token).is_some() {
                        mount.flush_changes(tree, &mut store, 0);
                    }
                }
                store.flush(tree);
                if batch.metrics.is_none() {
                    store.settle_focus_requests(tree, None);
                }
            });
        }
        let id = store.finish_publication_for(groups.iter_mut().map(|group| &mut *group.tree));
        drop(store);
        let published = groups
            .iter_mut()
            .map(|group| {
                let actions = std::mem::take(&mut group.actions);
                group.tree.defer_observer_invalidations(|tree| {
                    self.deliver_mount_batch(tree, id, batch.drain_actions, actions)
                })
            })
            .collect();
        for group in groups {
            group.tree.flush_observer_invalidations();
        }
        projection.map(|()| published).map_err(Into::into)
    }

    fn publish_tree_mounts(
        &mut self,
        tree: &mut UiTree,
        mounts: &mut [&mut MountedBlueprint],
        actions: &mut StagedActions,
        plans: &mut SmallVec<[Option<PreparedApply>; 4]>,
        controllers: &mut impl MountPublication,
    ) -> Checked<()> {
        // Closing layers use tree-local NodeIds.
        self.set_closing_layers(
            plans
                .iter()
                .flatten()
                .flat_map(|plan| plan.closing_layers.iter().copied()),
        );
        let mut changed_presence = SmallVec::<[_; 4]>::new();
        for (mount, plan) in mounts.iter_mut().zip(plans.drain(..)) {
            let mut presence = SmallVec::new();
            if let Some(plan) = plan
                && self.mount_changes(mount.token).is_some()
                && !mount.retire_if_lost(tree, self)
            {
                #[cfg(feature = "source")]
                if mount.mounted_bundle.is_some() {
                    self.sync_tree_language(tree);
                    mount.publish_bundle_update(tree, self, plan.replacement, plan.bundle)?;
                    controllers.publish_resident_mounts(tree, self, mount);
                    changed_presence.push(presence);
                    continue;
                }
                (_, presence) = mount.publish_apply(tree, self, plan);
                mount.reap_frame_exits(tree, self, false);
                controllers.publish_resident_mounts(tree, self, mount);
            }
            changed_presence.push(presence);
        }
        actions.retire_settlements(tree);
        for (mount, presence) in mounts.iter_mut().zip(changed_presence) {
            mount.retire_if_lost(tree, self);
            controllers.commit(tree, self, mount, &presence, &actions.settlements);
        }
        Ok(())
    }

    fn deliver_mount_batch(
        &mut self,
        tree: &mut UiTree,
        id: crate::patch::PublishBatchId,
        drain_actions: bool,
        mut actions: StagedActions,
    ) -> PublishedBatch {
        self.retire_local_edit_occupants(tree);
        let (actions, confirmations, settlements) = if drain_actions {
            if let Some(mut deferred) = self.deferred_frame_actions.remove(&tree.id()) {
                deferred.append(actions);
                actions = deferred;
            }
            self.finish_frame_actions(tree, actions)
        } else {
            actions.retire_settlements(tree);
            let settlements = actions.settlements.clone();
            if actions.has_output() {
                self.deferred_frame_actions
                    .entry(tree.id())
                    .or_default()
                    .append(actions);
            }
            (Vec::new(), Vec::new(), settlements)
        };
        self.remember_local_receipts(tree, &settlements);
        PublishedBatch {
            id,
            actions,
            confirmations,
            settlements,
        }
    }

    fn prepare_mount_batches(
        &mut self,
        groups: &mut [TreeMounts<'_, '_>],
        batch: &MountBatch,
        controllers: &mut impl MountPublication,
    ) -> Checked<()> {
        self.prepare_mount(MountToken::default(), |store| {
            if let Some(input) = batch.metrics {
                input.publish_metrics(groups[0].tree, store);
            }
            store.stage_ingress();
            for group in &mut *groups {
                group.actions = store.stage_frame_actions(group.tree, !batch.drain_actions);
            }
            store.settle_on(None, single_tree(groups))
        })?;

        let mount_count: usize = groups.iter().map(|group| group.mounts.len()).sum();
        for _ in 0..mount_count.saturating_add(32) {
            let revision = self.staged_revision();
            let result = self.prepare_mount_admissions(groups, batch, controllers, mount_count);
            if revision == self.staged_revision() {
                return result.and_then(|()| self.validate_gpu_reservations());
            }
            self.restart_mount_admission();
        }
        Err(invalid(
            Span::default(),
            "resident mount admission inputs do not settle",
        )
        .into())
    }

    fn prepare_mount_admissions(
        &mut self,
        groups: &mut [TreeMounts<'_, '_>],
        batch: &MountBatch,
        controllers: &mut impl MountPublication,
        mount_count: usize,
    ) -> Checked<()> {
        let mut candidates = SmallVec::<[_; 4]>::with_capacity(mount_count);
        for TreeMounts {
            tree,
            mounts,
            actions,
            ..
        } in &mut *groups
        {
            tree.defer_observer_invalidations(|tree| -> Checked<()> {
                for mount in mounts {
                    mount.check_owner(tree, self)?;
                    candidates.push(self.mount_changes(mount.token).is_some().then(|| {
                        self.prepare_frame_mount(
                            tree,
                            mount,
                            batch,
                            &actions.settlements,
                            controllers,
                            None,
                        )
                    }));
                }
                Ok(())
            })?;
        }
        self.settle_mount_candidates(groups, batch, controllers, &mut candidates)?;
        let mut candidates = candidates.into_iter();
        for group in &mut *groups {
            group.plans = candidates
                .by_ref()
                .take(group.mounts.len())
                .map(|candidate| {
                    candidate
                        .map(|plan| plan.result.map_err(Into::into))
                        .transpose()
                })
                .collect::<Checked<_>>()?;
        }

        for TreeMounts {
            tree,
            mounts,
            plans,
            ..
        } in &mut *groups
        {
            tree.defer_observer_invalidations(|tree| {
                for (mount, plan) in mounts.iter().zip(plans.iter_mut()) {
                    if let Some(plan) = plan {
                        #[cfg(feature = "source")]
                        if mount.mounted_bundle.is_some() {
                            self.prepare_bundle_frame(tree, mount, plan, controllers)?;
                        }
                        self.admit_frame_mount(tree, mount, plan, controllers)?;
                    }
                }
                Ok::<_, crate::sandbox::ValidationIssue>(())
            })?;
        }
        self.check_affected_mounts(
            |id| {
                groups
                    .iter()
                    .find(|group| group.tree.id() == id)
                    .map(|group| &*group.tree)
            },
            |owner| {
                groups
                    .iter()
                    .any(|group| group.mounts.iter().any(|mount| mount.token == owner))
            },
        )
    }

    fn settle_mount_candidates(
        &mut self,
        groups: &mut [TreeMounts<'_, '_>],
        batch: &MountBatch,
        controllers: &mut impl MountPublication,
        candidates: &mut [Option<PreparedMount>],
    ) -> Checked<()> {
        // An expansion can update another mount's inputs. Settle only ranked work and
        // rebuild candidates affected by a newly staged source or controller projection.
        for _ in 0..candidates.len().saturating_add(32) {
            self.prepare_mount(MountToken::default(), |store| {
                store.settle_on(None, single_tree(groups))
            })?;
            let mut changed = false;
            let mut candidates = candidates.iter_mut();
            for TreeMounts {
                tree,
                mounts,
                actions,
                ..
            } in &mut *groups
            {
                tree.defer_observer_invalidations(|tree| {
                    for (mount, plan) in mounts.iter().zip(candidates.by_ref()) {
                        if let Some(plan) = plan
                            && (plan.needs_recheck
                                || self.staged_paths_since(plan.revision).any(|path| {
                                    plan.result.as_ref().map_or(true, |prepared| {
                                        self.mount_reads_for_admission(tree.id(), mount.token, path)
                                            || prepared.reads_for_admission(path)
                                            || plan.controller_inputs.contains(&path)
                                    })
                                }))
                        {
                            *plan = self.prepare_frame_mount(
                                tree,
                                mount,
                                batch,
                                &actions.settlements,
                                controllers,
                                plan.result
                                    .as_ref()
                                    .ok()
                                    .and_then(PreparedApply::desired_tree),
                            );
                            changed = true;
                        }
                    }
                });
            }
            if !changed {
                return Ok(());
            }
        }
        Err(invalid(Span::default(), "mount admission inputs do not settle").into())
    }

    fn admit_frame_mount(
        &mut self,
        tree: &mut UiTree,
        mount: &MountedBlueprint,
        plan: &mut PreparedApply,
        controllers: &mut impl MountPublication,
    ) -> Checked<()> {
        let resident = controllers.has_resident_mounts(mount, plan.replacement.is_some());
        let admission = controllers.admission(mount);
        if !resident && admission.is_none() {
            return Ok(());
        }
        let program = plan.replacement.as_ref().unwrap_or(&mount.program);
        let candidate = ResidentMountCandidate {
            mount,
            program,
            reloading: plan.replacement.is_some(),
            candidate: plan.desired_tree().map(|desired| {
                let roots = desired.nodes.0.as_slice();
                (roots, retained_candidate_paths(tree, mount, program, roots))
            }),
            #[cfg(feature = "source")]
            bundle: mount.mounted_bundle.as_ref().and_then(|current| {
                plan.bundle
                    .as_ref()
                    .and_then(|bundle| bundle.structure())
                    .map(|structure| structure.controller_view(current))
            }),
        };
        if let Some(admission) = admission {
            self.prepare_mount(MountToken::default(), |store| {
                admission
                    .prepare(tree, store, mount, &candidate)
                    .map_err(Into::into)
            })?;
        }
        if resident {
            let (closing, _) = self.prepare_mount(MountToken::default(), |store| {
                controllers
                    .prepare_resident_mounts(tree, store, mount, &candidate)
                    .map_err(Into::into)
            })?;
            plan.closing_layers.extend(closing);
        }
        Ok(())
    }

    #[cfg(feature = "source")]
    fn prepare_bundle_frame(
        &mut self,
        tree: &mut UiTree,
        mount: &MountedBlueprint,
        plan: &mut PreparedApply,
        controllers: &mut impl MountPublication,
    ) -> Checked<()> {
        use crate::runtime::mount::BundleReconcile;
        let current = mount.mounted_bundle.as_ref().expect("bundle mount");
        let program = plan.replacement.as_ref().unwrap_or(&mount.program);
        let force = controllers.pending(tree, self, mount)
            || self
                .mount_changes(mount.token)
                .is_some_and(|changes| changes.structural_dirty)
            || plan.replacement.is_some()
                && (controllers.has_resident_mounts(mount, true)
                    || controllers.admission(mount).is_some());
        let mut dormant = None;
        for _ in 0..96 {
            let (mut prepared, _) = self.prepare_mount(mount.token, |store| {
                let retained_output =
                    |node, name: &str| controllers.retained_output(mount, node, name);
                mount.prepare_bundle_update(
                    tree,
                    store,
                    plan.replacement.as_deref(),
                    BundleReconcile {
                        force: force || dormant.is_some(),
                        dormant_children: dormant.as_ref(),
                        retained_output: Some(&retained_output),
                        defer_admission: true,
                        ..Default::default()
                    },
                )
            })?;
            if let Some(crate::runtime::mount::PreparedBundleUpdate::Structure(structure)) =
                &mut prepared
            {
                let next =
                    structure.prepare_controllers(current, Some(program), |candidate, edits| {
                        controllers.prepare(tree, self, mount, candidate, edits);
                    });
                if let Some(next) = next {
                    dormant = Some(next);
                    continue;
                }
                self.prepare_mount(mount.token, |store| {
                    current
                        .admit_reconciliation(tree, store, structure)
                        .map_err(|error| mount.bundle_runtime_issue(&program.source, &error))
                })?;
                plan.closing_layers
                    .extend_from_slice(structure.closing_layers());
            } else {
                current.collect_closing_layers(tree, self, &mut plan.closing_layers);
            }
            plan.bundle = prepared;
            return Ok(());
        }
        Err(invalid(Span::default(), "controller panel mounts do not settle").into())
    }

    fn prepare_frame_mount(
        &mut self,
        tree: &mut UiTree,
        mount: &MountedBlueprint,
        batch: &MountBatch,
        settlements: &[EditSettlement],
        controllers: &mut impl MountPublication,
        previous_candidate: Option<&PreparedTree>,
    ) -> PreparedMount {
        let program = batch
            .replacement
            .as_ref()
            .filter(|(token, _)| *token == mount.token)
            .map(|(_, program)| program);
        let active_program = program.unwrap_or(&mount.program);
        let themes = mount.next_theme_stack(
            active_program,
            self,
            mount.theme_overrides.names(active_program),
        );
        let writes = FxHashSet::default();
        let force_reconcile = controllers.pending(tree, self, mount);
        let revision = self.staged_revision();
        #[cfg(feature = "source")]
        let is_bundle_mount = mount.mounted_bundle.is_some();
        #[cfg(not(feature = "source"))]
        let is_bundle_mount = false;
        let applied = if is_bundle_mount {
            let mut plan = PreparedApply::layout_only();
            plan.replacement = program.cloned();
            Ok(plan)
        } else if batch.replacement.is_none()
            && !force_reconcile
            && themes.is_none()
            && mount.can_flush_layout_directly(tree, self)
            && self.can_publish_layout_directly(tree, Some(mount.token), false)
        {
            // Controllers still stage outputs, validate admission, and commit in the
            // enclosing batch. The retained mount has no journaled changes of its own.
            Ok(PreparedApply::layout_only())
        } else {
            mount.prepare_apply(
                tree,
                self,
                program.map(|program| (Arc::clone(program), &writes)),
                themes,
                ApplyMode::Update,
                PrepareFlags {
                    presence: true,
                    controller_reconcile: force_reconcile,
                    previous_candidate,
                },
            )
        };
        let mut result = applied.map_err(|error| {
            program
                .map_or_else(|| mount.source(), |program| &program.source)
                .attach_error_source(error.into())
        });
        let output_revision = self.staged_revision();
        let mut controller_inputs = FxHashSet::default();
        if let Ok(prepared) = &mut result
            && let Some(desired) = &mut prepared.plan.desired
        {
            let mut outputs = SmallVec::new();
            let mut overrides = FxHashMap::default();
            #[cfg(feature = "source")]
            let mut bundle_overrides = FxHashMap::default();
            let mut pending: SmallVec<[_; 16]> = ControllerCandidate::siblings(
                tree,
                mount,
                program.unwrap_or(&mount.program),
                &desired.nodes.0,
                Some(mount.root),
                &[],
            )
            .rev()
            .collect();
            while let Some(candidate) = pending.pop() {
                pending.extend(candidate.children(tree, mount).rev());
                let node = candidate.desired().expect("expanded candidate");
                if !node.node.controller_outputs.is_empty()
                    || force_reconcile
                    || program.is_some()
                    || candidate
                        .source_program()
                        .custom_tag(candidate.tag())
                        .is_some()
                {
                    let path = candidate.path.clone();
                    let site = candidate.site;
                    controller_inputs.extend(
                        node.node
                            .properties()
                            .flat_map(|(_, Property(_, value, _))| {
                                if let PropertyValue::Bound(binding) = value {
                                    Some(binding.dependencies())
                                } else {
                                    None
                                }
                            })
                            .flatten(),
                    );
                    controllers.prepare(
                        tree,
                        self,
                        mount,
                        candidate,
                        &mut ControllerProjections {
                            site,
                            path: &path,
                            outputs: &mut outputs,
                            overrides: &mut overrides,
                            #[cfg(feature = "source")]
                            bundle_overrides: &mut bundle_overrides,
                        },
                    );
                }
            }
            drop(pending);
            for (path, dormant) in overrides {
                let mut children = &mut desired.nodes.0;
                for (index, &child) in path.iter().enumerate() {
                    let node = &mut children[child];
                    if index + 1 == path.len() {
                        node.controller_children_mounted = Some(!dormant);
                    }
                    children = &mut node.children;
                }
            }
            if !outputs.is_empty() {
                let output_stage = self.prepare_mount(MountToken::default(), |store| {
                    for (path, value) in outputs {
                        set_controller_output(store, path, &value);
                    }
                    Ok(())
                });
                debug_assert!(output_stage.is_ok());
            }
        } else if result.is_ok() {
            let output_stage = self.prepare_mount(MountToken::default(), |store| {
                controllers.stage(tree, store, mount, settlements);
                Ok(())
            });
            debug_assert!(output_stage.is_ok());
        }
        let needs_recheck = self.staged_revision() != output_revision;
        PreparedMount {
            result,
            revision,
            needs_recheck,
            controller_inputs,
        }
    }
}

fn single_tree<'a>(groups: &'a [TreeMounts<'_, '_>]) -> Option<&'a UiTree> {
    match groups {
        [group] => Some(group.tree),
        _ => None,
    }
}

fn retained_candidate_paths(
    tree: &UiTree,
    mount: &MountedBlueprint,
    program: &CompiledModule,
    roots: &[Desired],
) -> RetainedCandidatePaths {
    let mut retained = FxHashMap::default();
    let mut pending: SmallVec<[_; 16]> =
        ControllerCandidate::siblings(tree, mount, program, roots, Some(mount.root), &[]).collect();
    while let Some(candidate) = pending.pop() {
        if let Some(node) = candidate.previous() {
            retained.insert(node, candidate.path.clone());
            if candidate
                .desired()
                .expect("expanded candidate")
                .controller_children_mounted
                .unwrap_or_else(|| !mount.dormant_children.contains(&node))
            {
                pending.extend(candidate.children(tree, mount));
            }
        }
    }
    retained
}
