use super::controller::RetainedCandidatePaths;
use super::*;
use crate::patch::events::StagedActions;

#[derive(Default)]
struct MountBatch {
    metrics: Option<crate::frame::SurfaceFrameInput>,
    drain_actions: bool,
    replacement: Option<(MountToken, Arc<CompiledModule>)>,
    allow_direct: bool,
}

impl PreparedApply {
    fn layout_only() -> Self {
        Self {
            replacement: None,
            container_sites: None,
            themes: None,
            spans: None,
            prior: None,
            derived: 0,
            notifications: FxHashMap::default(),
            closing_layers: SmallVec::new(),
            plan: ApplyPlan::Reconcile(PreparedReconcile {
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
            }),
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
    ) -> Result<crate::frame::PublishedBatch> {
        self.publish_mount_group(tree, mounts, None, true)
    }

    pub(crate) fn publish_mount_group<'mount>(
        &mut self,
        tree: &mut UiTree,
        mounts: impl IntoIterator<Item = &'mount mut MountedBlueprint>,
        metrics: Option<crate::frame::SurfaceFrameInput>,
        drain_actions: bool,
    ) -> Result<crate::frame::PublishedBatch> {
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
    ) -> Result<crate::frame::PublishedBatch> {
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
    ) -> Result<crate::frame::PublishedBatch> {
        let result = tree.defer_observer_invalidations(|tree| {
            self.publish_mount_batch_inner(tree, mounts, batch, controllers)
        });
        if result.is_ok() {
            tree.flush_observer_invalidations();
        }
        result
    }

    fn publish_mount_batch_inner<'mount>(
        &mut self,
        tree: &mut UiTree,
        mounts: impl IntoIterator<Item = &'mount mut MountedBlueprint>,
        batch: MountBatch,
        controllers: &mut impl MountPublication,
    ) -> Result<crate::frame::PublishedBatch> {
        let mut mounts: SmallVec<[_; 4]> = mounts.into_iter().collect();
        if mounts.len() > 1 {
            mounts.sort_by_key(|mount| {
                std::iter::successors(tree.parent(mount.root()), |&node| tree.parent(node)).count()
            });
        }
        // External destruction revokes authority independently of candidate admission.
        for mount in &mut mounts {
            mount.retire_if_lost(tree, self);
        }
        if batch.drain_actions {
            tree.flush_drag_events();
        }
        self.retire_local_edit_occupants(tree);
        self.release_delivered_projections(tree);
        let mut store = self.begin_publication();
        if batch.allow_direct
            && !mounts.is_empty()
            && batch
                .metrics
                .is_none_or(|input| store.surface_metrics_unchanged(tree, input))
            && mounts
                .iter()
                .all(|mount| mount.can_flush_layout_directly(tree, &store))
            && store.can_publish_layout_directly(tree, None, true)
        {
            store.start_atomic_publish([]);
            let actions = store.stage_frame_actions(tree, !batch.drain_actions);
            store.hold_staged_action_projections(
                tree,
                actions.actions.iter().map(|item| &item.action),
            );
            tree.consume_published_input(actions.consumed.0, actions.consumed.1);
            store.sync_tree_language(tree);
            for mount in &mut mounts {
                mount.flush_changes(tree, &mut store, 0);
            }
            store.flush(tree);
            if batch.metrics.is_none() && store.settle_focus_requests(tree, None) {
                for mount in &mut mounts {
                    mount.refresh_selectors(tree, &mut store);
                }
            }
            let id = store.finish_publication(tree);
            drop(store);
            return Ok(self.deliver_mount_batch(tree, id, batch.drain_actions, actions));
        }
        let staged = store.prepare_mount(MountToken::default(), |store| {
            if let Some(input) = batch.metrics {
                input.publish_metrics(tree, store);
            }
            store.stage_ingress();
            let actions = store.stage_frame_actions(tree, !batch.drain_actions);
            store.settle_on(None, Some(tree))?;
            Ok(actions)
        });
        let (prepared, mut actions) = match staged.and_then(|(actions, _)| {
            let mut prepared =
                store.prepare_mounts(tree, &mounts, &batch, &actions.settlements, controllers)?;
            for (mount, plan) in mounts.iter().zip(&mut prepared) {
                if let Some(plan) = plan {
                    let resident =
                        controllers.has_resident_mounts(mount, plan.replacement.is_some());
                    let admission = controllers.admission(mount);
                    if !resident && admission.is_none() {
                        continue;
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
                    };
                    if let Some(admission) = admission {
                        store.prepare_mount(MountToken::default(), |store| {
                            admission
                                .prepare(tree, store, mount, &candidate)
                                .map_err(Into::into)
                        })?;
                    }
                    if resident {
                        let closing = controllers
                            .prepare_resident_mounts(tree, &mut store, mount, &candidate)?;
                        plan.closing_layers.extend(closing);
                    }
                }
            }
            store.check_affected_mounts(tree, |owner| {
                mounts.iter().any(|mount| mount.token == owner)
            })?;
            store.validate_gpu_reservations()?;
            Ok((prepared, actions))
        }) {
            Ok(staged) => staged,
            Err(error) => {
                store.reject_publication(tree);
                return Err(error.into());
            }
        };
        store.start_atomic_publish(
            prepared
                .iter()
                .flatten()
                .flat_map(|plan| plan.closing_layers.iter().copied()),
        );
        store.hold_staged_action_projections(tree, actions.actions.iter().map(|item| &item.action));
        tree.consume_published_input(actions.consumed.0, actions.consumed.1);
        let mut changed_presence = SmallVec::<[_; 4]>::new();
        for (mount, plan) in mounts.iter_mut().zip(prepared) {
            let mut presence = SmallVec::new();
            if let Some(plan) = plan
                && !mount.retire_if_lost(tree, &mut store)
            {
                (_, presence) = mount.publish_apply(tree, &mut store, plan);
                mount.reap_frame_exits(tree, &mut store, false);
                controllers.publish_resident_mounts(tree, &mut store, mount);
            }
            changed_presence.push(presence);
        }
        actions.retire_settlements(tree);
        for (mount, presence) in mounts.iter_mut().zip(changed_presence) {
            controllers.commit(tree, &mut store, mount, &presence, &actions.settlements);
        }
        for mount in &mut mounts {
            if !mount.retired && store.mount_changes(mount.token).is_some() {
                mount.flush_changes(tree, &mut store, 0);
            }
        }
        store.flush(tree);
        if batch.metrics.is_none() && store.settle_focus_requests(tree, None) {
            for mount in &mut mounts {
                if !mount.retired && store.mount_changes(mount.token).is_some() {
                    mount.refresh_selectors(tree, &mut store);
                }
            }
        }
        let id = store.finish_publication(tree);
        drop(store);
        Ok(self.deliver_mount_batch(tree, id, batch.drain_actions, actions))
    }

    fn deliver_mount_batch(
        &mut self,
        tree: &mut UiTree,
        id: crate::patch::PublishBatchId,
        drain_actions: bool,
        mut actions: StagedActions,
    ) -> crate::frame::PublishedBatch {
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
        crate::frame::PublishedBatch {
            id,
            actions,
            confirmations,
            settlements,
        }
    }

    fn prepare_mounts(
        &mut self,
        tree: &mut UiTree,
        mounts: &[&mut MountedBlueprint],
        batch: &MountBatch,
        settlements: &[crate::frame::EditSettlement],
        controllers: &mut impl MountPublication,
    ) -> Checked<SmallVec<[Option<PreparedApply>; 4]>> {
        let mut plans = SmallVec::<[Option<PreparedMount>; 4]>::with_capacity(mounts.len());
        for mount in mounts {
            mount.check_owner(tree, self)?;
            let plan = self.mount_changes(mount.token).is_some().then(|| {
                self.prepare_frame_mount(tree, mount, batch, settlements, controllers, None)
            });
            plans.push(plan);
        }
        // An expansion can update another mount's inputs. Settle only ranked work and
        // rebuild candidates affected by a newly staged source or controller projection.
        for _ in 0..mounts.len().saturating_add(32) {
            self.prepare_mount(MountToken::default(), |store| {
                store.settle_on(None, Some(tree))
            })?;
            let mut changed = false;
            for (mount, plan) in mounts.iter().zip(&mut plans) {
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
                        settlements,
                        controllers,
                        plan.result
                            .as_ref()
                            .ok()
                            .and_then(PreparedApply::desired_tree),
                    );
                    changed = true;
                }
            }
            if !changed {
                return plans
                    .into_iter()
                    .map(|plan| plan.map(|plan| plan.result.map_err(Into::into)).transpose())
                    .collect();
            }
        }
        Err(invalid(Span::default(), "mount admission inputs do not settle").into())
    }

    fn prepare_frame_mount(
        &mut self,
        tree: &mut UiTree,
        mount: &MountedBlueprint,
        batch: &MountBatch,
        settlements: &[crate::frame::EditSettlement],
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
        let applied = if batch.replacement.is_none()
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
            && let ApplyPlan::Reconcile(plan) = &mut prepared.plan
            && let Some(desired) = &mut plan.desired
        {
            let mut outputs = SmallVec::new();
            let mut overrides = FxHashMap::default();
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
                if !candidate.node.node.controller_outputs.is_empty()
                    || force_reconcile
                    || program.is_some()
                    || candidate.program.custom_tag(candidate.tag()).is_some()
                {
                    let path = candidate.path.clone();
                    let node = candidate.node;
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
                            node,
                            path: &path,
                            outputs: &mut outputs,
                            overrides: &mut overrides,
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
                .node
                .controller_children_mounted
                .unwrap_or_else(|| !mount.dormant_children.contains(&node))
            {
                pending.extend(candidate.children(tree, mount));
            }
        }
    }
    retained
}
