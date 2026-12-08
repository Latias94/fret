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
        let (initial, initial_parent, inherited_rtl, pool) = match mode {
            ApplyMode::Mount(initial) => (Some(initial), None, None, None),
            ApplyMode::PoolMount(parent, rtl, seed) => {
                (Some(InitialMount::default()), parent, rtl, Some(seed))
            }
            _ => (None, None, None, None),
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
        let style_spans = replacement.as_ref().and_then(|(next, writes)| {
            writes
                .is_empty()
                .then(|| style_patch(&self.program.source, &next.source))
                .flatten()
        });
        let prior = replacement.is_some().then(|| {
            self.nodes
                .iter()
                .filter(|(id, _)| self.is_live_node(*id))
                .map(|(id, node)| {
                    (
                        id,
                        (
                            node.span,
                            crate::patch::ReloadEvidence {
                                key: tree.key(id).map(SmolStr::new),
                                handle: node.style.selector_id.clone(),
                                instance: node.owner,
                                ordinal: node.identity.ordinal,
                            },
                        ),
                    )
                })
                .collect()
        });
        if !self.nodes.is_empty()
            && program.sandbox.is_none()
            && self.program.sandbox.is_none()
            && !program.style_links()
            && !self.program.style_links()
            && program.choreography.is_empty()
            && self.program.choreography.is_empty()
            && !self.virtual_dirty
            && !store
                .mount_changes(self.token)
                .is_some_and(|changes| changes.structural_dirty)
        {
            let theme_only = themes.is_some()
                && replacement.is_none()
                && program.sites.is_none()
                && !store.has_structural_reads(self.token)
                && store.mount_sources_mut(self.token).scoped_tokens.is_empty();
            if !preflight_presence
                && program.rtl_rules == self.program.rtl_rules
                && sites.is_empty()
                && (style_spans.is_some() || theme_only)
                && !self.nodes.iter().any(|(id, node)| {
                    self.is_live_node(id)
                        && crate::patch::validation::has_private_geometry(program, store, node)
                })
            {
                return self.prepare_styles(
                    tree,
                    store,
                    replacement.map(|(program, _)| program),
                    themes,
                    style_spans,
                    prior,
                );
            }
        }
        let namespace = &self.namespace;
        let next_themes = themes.as_deref().unwrap_or(&self.themes);
        let names = self.themes.iter().chain(next_themes).map(SmolStr::as_str);
        let completed_deferred = self
            .deferred_presence
            .iter()
            .any(|&id| !tree.pseudo_state(id).contains(PseudoState::EXITING));
        let mut closing_layers = SmallVec::new();
        let prepared = store.prepare_owned_mount(self.token, |store, sources| {
            let style_rebuild = replacement.is_some()
                || program.sandbox.is_some()
                || store.has_structural_reads(self.token)
                || !sources.scoped_tokens.is_empty()
                || program.rules(names).next().is_some();
            if let Some(initial) = &initial {
                if let Some(environment) = initial.environment {
                    store.set_surface_environment(tree, self.surface, environment);
                }
                if let Some((seat, roles)) = &initial.input {
                    store.register_mount_input(tree, self.token, self.surface, *seat, roles);
                }
            }
            stage_projections(program, tree, store, self.token, self.surface);
            let initial_themes = initial
                .as_ref()
                .and_then(|_| self.next_theme_stack(program, store, &self.theme_overrides));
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
            if program.rtl_rules {
                let fallback = expansion
                    .store
                    .locale_direction()
                    .unwrap_or_else(|| tree.root_direction());
                let root = initial_parent
                    .or_else(|| (self.root != NodeId::default()).then_some(self.root));
                expansion.rtl = inherited_rtl
                    .unwrap_or_else(|| style::inherited_rtl(tree, root, fallback.is_rtl()));
            }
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
                let mut nodes =
                    DesiredForest(expansion.root_children(root, template, &self.template, pool)?);
                if program.choreography.uses_focus_requests() {
                    prepare_focus_requests(&mut expansion, &mut nodes.0)?;
                }
                let roots = &nodes.0;
                admission::verify_expanded_container_axes(program, sites, roots, next_themes)?;
                crate::patch::validation::validate_candidate_parts(program, roots)?;
                cascade::validate_visual_subscribers(
                    program,
                    roots,
                    semantics::VisualLink::source,
                )?;
                crate::patch::validation::validate_effect_ownership(
                    program,
                    expansion.store,
                    roots,
                    next_themes,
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
                let (gpu, overlays) =
                    admission::preflight_gpu(program, roots, next_themes, retained)?;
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
        ) = prepared?;
        Ok(PreparedApply {
            replacement: replacement.map(|(program, _)| program),
            container_sites,
            themes: initial_themes.or(themes),
            spans: style_spans,
            prior,
            derived,
            notifications,
            closing_layers,
            plan: ApplyPlan::Reconcile(PreparedReconcile {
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
            }),
        })
    }
}

fn prepare_focus_requests(expansion: &mut Expansion<'_>, roots: &mut [Desired]) -> Checked<()> {
    use crate::motion::{FOCUS_REQUEST, validate_impulse};

    let mut pending: SmallVec<[_; 8]> = roots.iter_mut().collect();
    while let Some(item) = pending.pop() {
        pending.extend(&mut item.children);
        let node = &mut item.node;
        for Property(name, property, span) in &mut node.props {
            if name != FOCUS_REQUEST {
                continue;
            }
            let span = span.unwrap_or(node.span);
            if let PropertyValue::Bound(binding) = property {
                span.ensure(
                    binding
                        .dependencies()
                        .all(|path| !expansion.store.is_diagnostic_redacted(path)),
                    "secret expression cannot control public topology or effects",
                )?;
                expansion.watched.extend(binding.dependencies());
                let limit = node.max_string_bytes.unwrap_or(usize::MAX);
                let value = expansion
                    .store
                    .evaluate_binding(binding, limit)
                    .map_err(|error| crate::store::eval_issue(error, limit, span))?;
                *property = PropertyValue::Literal(value);
            }
            if let PropertyValue::Literal(value) = property {
                validate_impulse(span, value)?;
            }
        }
    }
    Ok(())
}

impl MountedBlueprint {
    pub(super) fn prepare_styles(
        &self,
        tree: &UiTree,
        store: &mut DataStore,
        replacement: Option<Arc<CompiledModule>>,
        themes: Option<ThemeStack>,
        spans: Option<FxHashMap<Span, Span>>,
        prior: Option<ReloadEvidenceMap>,
    ) -> Checked<PreparedApply> {
        let program = replacement.as_ref().unwrap_or(&self.program);
        let next_themes = themes.as_deref().unwrap_or(&self.themes);
        let sources = std::mem::take(store.mount_sources_mut(self.token));
        let result = store.prepare_mount(self.token, |store| {
            stage_projections(program, tree, store, self.token, self.surface);
            store.sync_mount_input(tree);
            store.sync_localizer();
            let tokens =
                program.install_tokens(next_themes, store, &self.namespace, &sources.tokens)?;
            let mut derived = store.settle(None)?;
            let mut expansion = Expansion::new(
                program,
                store,
                &self.namespace,
                next_themes,
                (self.tree, self.surface),
            );
            let mut changed = Vec::new();
            for (id, node) in &self.nodes {
                if self.exit_paint.contains(&id) {
                    continue;
                }
                let mut next = node.style.clone();
                selector_state(
                    program,
                    expansion.store,
                    &node.props,
                    (node.max_string_bytes, Some((tree.id(), id))),
                    &mut next,
                );
                let mut rules = expansion.style_properties(
                    &node.tag,
                    node.span.file_id,
                    &next,
                    Some((tree, id)),
                )?;
                rules.keep_attached(&node.rules, &node.tag, &next, Some((tree, id)));
                {
                    crate::patch::validation::validate_private_geometry(
                        program,
                        expansion.store,
                        node,
                        rules.props.iter(),
                    )?;
                }
                if node.style != next
                    || node.rules != rules
                    || node
                        .rules
                        .props
                        .iter()
                        .map(|rule| rule.2)
                        .ne(rules.props.iter().map(|rule| rule.2))
                {
                    changed.push((id, next, rules));
                }
            }
            let part_changes = changed
                .iter()
                .filter_map(|(id, style, _)| {
                    (self.nodes[*id].style.part != style.part).then_some((*id, &style.part))
                })
                .map(|(id, part)| (id, part.clone()))
                .collect();
            crate::patch::validation::validate_part_changes(
                program,
                tree,
                &self.nodes,
                &self.exit_paint,
                &part_changes,
            )?;
            derived += expansion.finish_theme_tokens(&[])?;
            Ok((
                PreparedStyles {
                    changed,
                    tokens,
                    scoped_tokens: expansion.scoped_tokens,
                },
                derived,
            ))
        });
        *store.mount_sources_mut(self.token) = sources;
        let ((plan, derived), notifications) = result?;
        Ok(PreparedApply {
            replacement,
            container_sites: None,
            themes,
            spans,
            prior,
            derived,
            notifications,
            closing_layers: SmallVec::new(),
            plan: ApplyPlan::Styles(plan),
        })
    }
}

impl MountedBlueprint {
    /// The latest per-mount paint reservation for restricted content.
    pub fn gpu_admission_budget(&self) -> GpuAdmissionBudget {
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
