use super::*;

impl MountedBlueprint {
    pub(super) fn prepare_apply(
        &self,
        tree: &mut UiTree,
        store: &mut DataStore,
        replacement: Option<(Arc<CompiledModule>, &FxHashSet<SmolStr>)>,
        themes: Option<ThemeStack>,
        mode: ApplyMode<'_, '_>,
        flags: PrepareFlags<'_>,
    ) -> Checked<PreparedApply> {
        let PrepareFlags {
            presence: preflight_presence,
            controller_reconcile,
            previous_candidate,
        } = flags;
        self.ensure_root(tree)?;
        let reset_state = matches!(mode, ApplyMode::Reset);
        let (initial, initial_parent, pool) = match mode {
            ApplyMode::Mount(initial) => (Some(initial), None, None),
            ApplyMode::PoolMount(parent, seed) => {
                (Some(InitialMount::default()), parent, Some(seed))
            }
            _ => (None, None, None),
        };
        let current_program = Arc::clone(&self.program);
        let program = replacement
            .as_ref()
            .map_or(&current_program, |(program, _)| program);
        let container_sites = replacement
            .as_ref()
            .map(|_| admission::container_sites(program));
        let sites = container_sites.as_ref().unwrap_or(&self.container_sites);
        let interaction_limits = replacement
            .is_some()
            .then(|| program.sandbox.as_ref())
            .flatten()
            .map(|sandbox| {
                (
                    sandbox.policy.limits.max_overlays,
                    sandbox.policy.limits.max_timers,
                )
            });
        if let Some((overlays, timers)) = interaction_limits {
            tree.check_mount_interaction_limits(self.root, overlays, timers)
                .map_err(mount_limit_issue)?;
        }
        if replacement.is_some() && initial.is_none() {
            program.validate_input_roles(&self.template, |role| {
                store.has_input_role(self.token, role)
            })?;
        }
        let reload = match &replacement {
            Some((next, writes)) if writes.is_empty() => {
                plan_reload(&self.program.source, &next.source)
            }
            Some(_) => ReloadPlan::Structural,
            None => ReloadPlan::RuntimeUpdate,
        };
        #[cfg(feature = "hot-reload")]
        let prior = replacement.is_some().then(|| {
            self.nodes
                .iter()
                .filter(|(id, _)| self.is_live_node(*id))
                .map(|(id, node)| {
                    (
                        id,
                        (
                            self.program.type_tables.authored_span(node.span),
                            crate::patch::ReloadEvidence {
                                key: tree.key(id).map(SmolStr::new),
                                handle: node.style.handle.clone(),
                                instance: node.owner,
                                ordinal: node.identity.ordinal,
                            },
                        ),
                    )
                })
                .collect()
        });
        let namespace = &self.namespace;
        let next_themes = themes.as_deref().unwrap_or(&self.themes);
        let completed_deferred = self
            .deferred_presence
            .iter()
            .any(|&id| !tree.pseudo_state(id).contains(PseudoState::EXITING));
        let mut closing_layers = SmallVec::new();
        let prepared = store.prepare_owned_mount(self.token, |store, sources| {
            let style_rebuild = replacement.is_some()
                || program.sandbox.is_some()
                || store.has_structural_reads(self.token)
                || !sources.scoped_tokens.is_empty();
            if let Some(initial) = &initial {
                if let Some(environment) = initial.environment {
                    store.set_surface_environment(tree, self.surface, environment);
                }
                if let Some((seat, roles)) = &initial.input {
                    store.register_mount_input(tree, self.token, self.surface, *seat, roles);
                }
            }
            stage_projections(program, tree, store, self.token, self.surface);
            let initial_themes = initial.as_ref().and_then(|_| {
                self.next_theme_stack(program, store, self.theme_overrides.names(program))
            });
            let next_themes = initial_themes.as_deref().unwrap_or(next_themes);
            store.sync_mount_input(tree);
            store.sync_localizer();
            let tokens = (themes.is_some() || replacement.is_some())
                .then(|| program.install_tokens(next_themes, store, namespace, &sources.tokens))
                .transpose()?;
            let mut expansion = Expansion::new(
                program,
                store,
                namespace,
                next_themes,
                (self.tree, self.surface),
            );
            expansion.virtual_adapters = Some(&self.virtual_adapters);
            let no_writes = FxHashSet::default();
            let writes = if reset_state {
                expansion.state_defaults = StateDefaults::Reset;
                for path in self.instances.paths() {
                    if expansion.store.is_local_state(path) {
                        expansion.store.reset_source(path);
                    }
                }
                Some(&no_writes)
            } else if let Some((_, writes)) = &replacement {
                expansion.state_defaults = StateDefaults::Refresh;
                Some(*writes)
            } else {
                None
            };
            let definitions = writes
                .map(|writes| expansion.install(&sources.definitions, writes))
                .transpose()?;
            let mut derived = if preflight_presence {
                expansion.store.settle_on(None, Some(tree))?
            } else {
                expansion
                    .store
                    .settle(definitions.as_ref().map(|defs| &defs.computed))?
            };
            let structural = controller_reconcile
                || reset_state
                || replacement.is_some()
                || completed_deferred
                || self.virtual_dirty
                || expansion
                    .store
                    .mount_changes(self.token)
                    .is_some_and(|changes| changes.structural_dirty)
                || expansion.store.has_staged_structural_changes(self.token);
            let mut rebuild = structural
                || !preflight_presence && themes.is_none()
                || themes.is_some() && style_rebuild;
            if preflight_presence {
                let mut closing = SmallVec::new();
                let (part_updates, reversing) =
                    expansion
                        .store
                        .preflight_presence(tree, self.token, rebuild, &mut closing)?;
                closing_layers = self.closing_controller_layers(tree, expansion.store, &closing);
                rebuild |= reversing && !self.deferred_presence.is_empty();
                if !part_updates.is_empty() {
                    crate::patch::validation::validate_part_changes(
                        program,
                        tree,
                        &self.nodes,
                        &self.exit_paint,
                        &part_updates,
                    )?;
                }
            }
            let keymap = replacement
                .is_some()
                .then(|| program.build_keymap(expansion.store))
                .transpose()?;
            let mut retained = self.retained_gpu(tree);
            let desired = if rebuild {
                let template = program.template(&self.template, Span::default())?;
                let mut root = Scope::default();
                if program.sites.is_some() {
                    let instance = self.root_instance();
                    root.instance = Some(instance);
                    expansion.root_owner = root.instance;
                    expansion.instances.set_owner(instance, &self.template);
                    expansion.previous_instances = Some(&self.instances);
                    expansion.staged_instances = previous_candidate.map(|tree| &tree.instances);
                }
                let nodes =
                    DesiredForest(expansion.root_children(root, template, &self.template, pool)?);
                let roots = &nodes.0;
                admission::verify_expanded_container_axes(program, sites, roots)?;
                crate::patch::validation::validate_candidate_parts(program, roots)?;
                validate_visual_subscribers(program, roots)?;
                crate::patch::validation::validate_effect_ownership(
                    program,
                    expansion.store,
                    roots,
                )?;
                crate::patch::portal::validate_candidate(roots)?;
                self.preflight_virtual_owners(tree)?;
                let player = expansion.store.choreography.take(self.tree, self.token);
                let choreography = player.prepare(
                    tree,
                    &mut expansion,
                    self.root,
                    &self.nodes,
                    roots,
                    replacement.is_some(),
                );
                expansion
                    .store
                    .choreography
                    .put(self.tree, self.token, player);
                let choreography = choreography?;
                let may_retain = self
                    .nodes
                    .keys()
                    .any(|id| self.is_live_node(id) && tree.can_retain_exit(id))
                    || choreography
                        .as_ref()
                        .is_some_and(|plan| !plan.retiring_roots.is_empty());
                if may_retain {
                    retained = retained.combine(self.gpu_live, Span::default())?;
                }
                let mut retired_tokens: Vec<_> = sources
                    .scoped_tokens
                    .difference(&expansion.scoped_tokens)
                    .copied()
                    .collect();
                if let Some(staged) = previous_candidate {
                    let active_state: FxHashSet<_> = expansion.instances.paths().collect();
                    retired_tokens.extend(
                        staged
                            .scoped_tokens
                            .difference(&expansion.scoped_tokens)
                            .copied()
                            .chain(staged.instances.retired(&expansion.instances))
                            .chain(staged.retired_tokens.iter().copied())
                            .filter(|path| {
                                !active_state.contains(path)
                                    && !expansion.scoped_tokens.contains(path)
                            }),
                    );
                    retired_tokens.sort_unstable_by_key(|path| path.0);
                    retired_tokens.dedup();
                }
                derived += expansion.finish_theme_tokens(&retired_tokens)?;
                let (gpu, overlays) = admission::preflight_gpu(program, roots, retained)?;
                if let Some(sandbox) = &program.sandbox {
                    self.preflight_overlays(tree, sandbox.policy.limits.max_overlays, overlays)?;
                }
                let total = gpu.combine(retained, Span::default())?;
                admission::check_surface(program, total, tree, expansion.store, self.surface)?;
                expansion.store.stage_gpu_reservation(
                    self.token,
                    tree.interaction_root(self.surface),
                    total,
                );
                Some(Box::new(PreparedTree {
                    nodes,
                    watched: expansion.watched,
                    watched_rows: expansion.watched_rows,
                    has_links: expansion.has_links,
                    node_ref_epoch: expansion.node_ref_epoch,
                    instances: expansion.instances,
                    root_theme: expansion.root_theme,
                    retired_tokens,
                    scoped_tokens: expansion.scoped_tokens,
                    gpu,
                    choreography,
                }))
            } else {
                if expansion
                    .store
                    .mount_changes(self.token)
                    .is_some_and(|changes| changes.privacy_dirty)
                {
                    crate::patch::validation::validate_live_effect_ownership(
                        program,
                        expansion.store,
                        tree,
                        self.root,
                        &self.nodes,
                    )?;
                }
                let total = self.gpu_live.combine(retained, Span::default())?;
                admission::check_surface(program, total, tree, expansion.store, self.surface)?;
                expansion.store.stage_gpu_reservation(
                    self.token,
                    tree.interaction_root(self.surface),
                    total,
                );
                None
            };
            Ok((
                desired,
                derived,
                keymap,
                initial_themes,
                retained,
                definitions,
                tokens,
            ))
        });
        let (
            (desired, derived, keymap, initial_themes, retained, definitions, tokens),
            notifications,
        ) = prepared.map_err(|mut error| {
            error.span = program.type_tables.authored_span(error.span);
            if let crate::sandbox::ValidationKind::ControlAttachment(attachment) = &mut error.kind {
                attachment.span = program.type_tables.authored_span(attachment.span);
            }
            error
        })?;
        Ok(PreparedApply {
            #[cfg(feature = "source")]
            bundle: None,
            replacement: replacement.map(|(program, _)| program),
            container_sites,
            themes: initial_themes.or(themes),
            reload,
            #[cfg(feature = "hot-reload")]
            prior,
            derived,
            notifications,
            closing_layers,
            plan: PreparedReconcile {
                reset_state,
                initial: initial.is_some(),
                initial_parent,
                interaction_limits,
                preflight_presence,
                desired,
                keymap,
                retained,
                definitions,
                tokens,
            },
        })
    }
}

/// Checks the expanded links of a restricted candidate before publication.
pub(super) fn validate_visual_subscribers(
    program: &CompiledModule,
    roots: &[Desired],
) -> Checked<()> {
    if program.sandbox.is_none() {
        return Ok(());
    }

    // LinkIndex resolves a name only when it has one member in the same scope.
    let mut sources = FxHashMap::<_, Option<(&Desired, usize)>>::default();
    let mut targets = Vec::new();
    let mut levels = SmallVec::<[_; 16]>::new();
    levels.push(roots.iter());
    while let Some(level) = levels.last_mut() {
        let Some(candidate) = level.next() else {
            levels.pop();
            continue;
        };
        if let Some(name) = candidate.node.style.handle.as_deref() {
            sources
                .entry((candidate.link_scope, name))
                .and_modify(|source| *source = None)
                .or_insert(Some((candidate, 0)));
        }
        if let Some(link) = &candidate.visual {
            targets.push((candidate, link.source()));
        }
        if !candidate.children.is_empty() {
            levels.push(candidate.children.iter());
        }
    }

    for (target, name) in targets {
        let Some(Some((source, count))) = sources.get_mut(&(target.link_scope, name)) else {
            continue;
        };
        if std::ptr::eq(*source, target) {
            continue;
        }
        let span = target.node.span;
        *count = count
            .checked_add(1)
            .ok_or_else(|| invalid(span, "visual subscriber count overflow"))?;
        program.check_limit(crate::SandboxLimit::VisualSubscribers, *count, span)?;
    }
    Ok(())
}

impl MountedBlueprint {
    /// The latest per-mount paint reservation for restricted content.
    pub fn gpu_admission_budget(&self) -> GpuAdmissionBudget {
        #[cfg(feature = "source")]
        if let Some(mount) = &self.mounted_bundle {
            return mount.sandbox_gpu_budget();
        }
        // Both parts have been checked together before publication.
        self.gpu_live
            .combine(self.gpu_retained, Span::default())
            .expect("admitted paint reservation")
    }

    pub(super) fn has_retained_paint(&self, tree: &UiTree) -> bool {
        !self.exit_paint.is_empty()
            || !self.retiring_layers.is_empty()
            || !self.deferred_presence.is_empty()
            || tree.layers().paint_order().any(|layer| {
                self.nodes.contains_key(layer.root)
                    && tree.pseudo_state(layer.root).contains(PseudoState::EXITING)
            })
    }

    pub(super) fn retained_gpu(&self, tree: &UiTree) -> GpuAdmissionBudget {
        if self.has_retained_paint(tree) {
            self.gpu_retained
        } else {
            GpuAdmissionBudget::default()
        }
    }

    fn preflight_overlays(&self, tree: &UiTree, limit: usize, candidate: usize) -> Checked<()> {
        if candidate == 0 || self.root == NodeId::default() {
            return Ok(());
        }
        // Credit active authored slots against candidate demand. The core limit
        // check accounts for all other reservations by their recorded mount.
        let authored = if self.program.sandbox.is_some() {
            tree.layers()
                .paint_order()
                .filter(|layer| {
                    let root = layer.root;
                    self.is_live_node(root)
                        && tree.same_interaction_mount(root, self.root)
                        && !tree.pseudo_state(root).contains(PseudoState::EXITING)
                        && (matches!(self.layers.get(&root), Some(Some(LayerRequest::Open(..))))
                            || self.portals.is_portal(root))
                })
                .count()
        } else {
            0
        };
        let extra = candidate.saturating_sub(authored);
        let over_limit = || crate::SandboxLimit::Overlays.issue(limit, Span::default());
        let headroom = limit.checked_sub(extra).ok_or_else(over_limit)?;
        tree.check_mount_interaction_limits(self.root, headroom, usize::MAX)
            .map_err(|_| over_limit())
    }

    fn preflight_virtual_owners(&self, tree: &UiTree) -> Result<()> {
        let span = Span::default();
        for (&viewport, (parent, owner)) in &self.virtual_viewports {
            span.ensure(
                tree.parent(viewport) == Some(*parent),
                "virtual viewport is detached from its owner",
            )?;
            if !owner.is_adapter() {
                span.ensure(
                    tree.children(viewport)
                        .iter()
                        .all(|node| self.nodes.contains_key(*node)),
                    "host rows attached to an authored viewport",
                )?;
            }
        }
        for (&row, occupancy) in &self.virtual_rows {
            span.ensure(
                tree.parent(row) == Some(occupancy.parent),
                "virtual row is detached from its owner",
            )?;
            let mut pending = SmallVec::<[NodeId; 16]>::from_slice(tree.children(row));
            while let Some(node) = pending.pop() {
                span.ensure(
                    self.nodes.contains_key(node),
                    "virtual row contains a host child without a reset contract",
                )?;
                pending.extend_from_slice(tree.children(node));
            }
        }
        Ok(())
    }
}
