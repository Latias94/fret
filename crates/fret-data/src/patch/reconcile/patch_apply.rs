use super::*;
use crate::expr::PatternCase;

impl MountedBlueprint {
    pub(in crate::patch) fn match_branch_key(
        arm_key: Option<&str>,
        path: &[(&PatternCase, Option<crate::schema::TypeId>)],
        graph: &crate::lowering::types::TypeGraph,
    ) -> SmolStr {
        use std::fmt::Write as _;

        fn discriminant(
            out: &mut String,
            case: &PatternCase,
            ty: Option<crate::schema::TypeId>,
            graph: &crate::lowering::types::TypeGraph,
        ) {
            if matches!(
                case,
                PatternCase::Variant { .. }
                    | PatternCase::VariantValue { .. }
                    | PatternCase::VariantFields { .. }
            ) && let Some(ty) = ty
            {
                let _ = write!(out, "t{:?}:", graph.stable_type_name(graph.nonnull(ty)));
            }
            match case {
                PatternCase::Wildcard => out.push('_'),
                PatternCase::Scalar(value) => match crate::ValueKey::selector_key(value) {
                    Ok(key) => {
                        let _ = write!(out, "k{key:?}");
                    }
                    Err(_) => {
                        let _ = write!(out, "s{value:?}");
                    }
                },
                PatternCase::Variant { name, payload } => {
                    let _ = write!(out, "v{name:?}");
                    if *payload {
                        out.push_str("(_)");
                    }
                }
                PatternCase::VariantValue { name, value } => {
                    let _ = write!(out, "v{name:?}(");
                    discriminant(
                        out,
                        value,
                        ty.and_then(|ty| graph.case(ty, name).flatten()),
                        graph,
                    );
                    out.push(')');
                }
                PatternCase::VariantFields { name, fields } => {
                    let _ = write!(out, "v{name:?}{{");
                    for (field, case) in fields.iter() {
                        let _ = write!(out, "{field:?}=");
                        let field_ty = ty
                            .and_then(|ty| graph.case(ty, name).flatten())
                            .and_then(|payload| graph.member_type(payload, field));
                        discriminant(out, case, field_ty, graph);
                        out.push(',');
                    }
                    out.push('}');
                }
                PatternCase::Product(cases) => {
                    for case in cases.iter() {
                        discriminant(out, case, None, graph);
                        out.push(',');
                    }
                }
            }
        }

        let mut key = format!("case:{arm_key:?}:[");
        for &(case, ty) in path {
            discriminant(&mut key, case, ty, graph);
            key.push(',');
        }
        key.push(']');
        key.into()
    }
}

impl MountedBlueprint {
    pub(super) fn apply(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        replacement: Option<(Arc<CompiledModule>, &FxHashSet<SmolStr>)>,
        themes: Option<ThemeStack>,
        mode: ApplyMode<'_, '_>,
        presence: Option<&mut PresenceSettlement<'_>>,
    ) -> Checked<FlushStats> {
        let mut publication = store.begin_publication();
        let prepared = self
            .prepare_apply(
                tree,
                &mut publication,
                replacement,
                themes,
                mode,
                PrepareFlags {
                    presence: presence.is_some(),
                    ..Default::default()
                },
            )
            .and_then(|prepared| {
                publication.validate_gpu_reservations()?;
                Ok(prepared)
            });
        let prepared = match prepared {
            Ok(prepared) => prepared,
            Err(error) => {
                publication.reject_publication(tree);
                return Err(error);
            }
        };
        publication.start_atomic_publish(prepared.closing_layers.iter().copied());
        let (stats, changed) = self.publish_apply(tree, &mut publication, prepared);
        publication.finish_publication(tree);
        drop(publication);
        if let Some(settle) = presence
            && !changed.is_empty()
        {
            settle(tree, store, self, &changed);
        }
        tree.flush_observer_invalidations();
        Ok(stats)
    }
}

impl MountedBlueprint {
    pub(super) fn publish_apply(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        prepared: PreparedApply,
    ) -> (FlushStats, SmallVec<[NodeId; 4]>) {
        let PreparedApply {
            replacement,
            container_sites,
            themes,
            reload,
            #[cfg(feature = "hot-reload")]
            prior,
            derived,
            notifications,
            closing_layers: _,
            plan,
        } = prepared;
        if let Some(sites) = container_sites {
            self.container_sites = sites;
        }
        store.publish_mount(self.token, self.tree, notifications, |store| {
            let plan = match plan {
                ApplyPlan::Reconcile(plan) => plan,
                ApplyPlan::Styles(plan) => {
                    self.publish_styles(
                        tree,
                        store,
                        replacement,
                        themes,
                        reload.compatible_spans(),
                        plan,
                    );
                    let stats = self.flush_changes(tree, store, derived);
                    #[cfg(feature = "hot-reload")]
                    if let Some(prior) = prior {
                        self.publish_reload_impact(
                            prior,
                            &FxHashMap::default(),
                            &FxHashSet::default(),
                        );
                    }
                    return (stats, SmallVec::new());
                }
            };
            let PreparedReconcile {
                reset_state,
                initial,
                initial_parent,
                interaction_limits,
                preflight_presence,
                desired,
                keymap,
                retained,
                definitions,
                tokens,
            } = plan;
            if reset_state {
                for id in self.live_nodes().chain(std::iter::once(self.root)) {
                    tree.cancel_node_edits(id);
                }
                store.cancel_mount_edits(tree, |id| id == self.root || self.nodes.contains_key(id));
                self.record_session_reset(store);
            }
            if initial {
                self.root = tree.spawn(
                    NodeKind::Box,
                    NodeStyle::default().with(|style| {
                        style.pointer_filter = fret_core::PointerFilter::IgnoreSelf;
                    }),
                );
                store.set_mount_root(self.token, self.root);
                if let Some(parent) = initial_parent {
                    tree.append_child(parent, self.root)
                        .expect("validated pool parent and fresh mount root");
                }
                if self.surface == NodeId::default() {
                    self.surface = self.root;
                    store.publish_mount_surface(self.tree, self.token, self.root);
                }
                tree.set_command_scope_owner(self.root, Arc::downgrade(&self.lifetime));
            }
            if let Some((overlays, timers)) = interaction_limits {
                tree.set_mount_interaction_limits(
                    self.root,
                    Arc::downgrade(&self.lifetime),
                    overlays,
                    timers,
                )
                .expect("prepared mount interaction limits");
            }
            self.refresh_retired_layers(tree, store);
            let (mut presence_stats, reversing, mut changed) = if preflight_presence {
                self.settle_presence(tree, store)
            } else {
                Default::default()
            };
            changed.extend_from_slice(&reversing);
            if let Some(themes) = themes {
                self.themes = themes;
            }
            store.sync_tree_language(tree);
            let sources = store.mount_sources_mut(self.token);
            if let Some(definitions) = definitions {
                sources.definitions = definitions;
            }
            if let Some(tokens) = tokens {
                sources.tokens = tokens;
            }
            let Some(desired) = desired else {
                store.mount_changes_mut(self.token).privacy_dirty = false;
                presence_stats.accumulate(self.flush_changes(tree, store, derived));
                self.gpu_retained = retained;
                store.publish_gpu_reservation(
                    self.token,
                    tree.interaction_root(self.surface),
                    self.gpu_admission_budget(),
                );
                return (presence_stats, changed);
            };
            let PreparedTree {
                mut nodes,
                watched,
                watched_rows,
                has_links,
                node_ref_epoch,
                instances,
                root_theme,
                retired_tokens,
                scoped_tokens,
                gpu,
                choreography,
            } = *desired;
            sources.scoped_tokens = scoped_tokens;
            store.watch(self.token, watched);
            store.watch_rows(self.token, watched_rows);
            let changes = store.mount_changes_mut(self.token);
            changes.structural_dirty = false;
            changes.privacy_dirty = false;
            changes.proposed_parts.clear();
            let program = replacement.as_ref().unwrap_or(&self.program);
            changes.selector_attrs = Arc::clone(&program.selector_attrs);
            changes.rtl_rules = program.rtl_rules;
            changes
                .configuration
                .extend(self.layers.keys().map(|&id| (id, false)));
            self.nodes.retain(|id, node| {
                if tree.kind(id).is_some() {
                    return true;
                }
                store
                    .mount_changes_mut(self.token)
                    .remove(id, node.host_container);
                store.untrack_mount_node(self.token, id);
                store.unsubscribe_node(tree.id(), id);
                store.events.remove(&(tree.id(), id));
                if let Some(links) = &mut self.links {
                    links.unregister(tree, id);
                }
                self.drag_rules.remove(&id);
                self.key_contexts.remove(&id);
                self.node_instances.remove(id);
                self.exit_paint.remove(&id);
                self.dormant_children.remove(&id);
                self.virtual_viewports.remove(&id);
                self.virtual_rows.remove(&id);
                self.virtual_write_generations.remove(id);
                false
            });
            let mut resets = SessionResets {
                reload,
                reversing: reversing.clone(),
                choreography,
                ..Default::default()
            };
            if has_links {
                self.links.get_or_insert_with(Box::default);
            }
            if let Some(links) = &mut self.links {
                links.begin_rebuild(node_ref_epoch, store.mount_changes_mut(self.token));
            }
            let candidate = replacement.as_ref().unwrap_or(&self.program).clone();
            self.attachment_handles.clear();
            self.attachment_requests.clear();
            self.portals.begin_rebuild();
            self.reconcile(
                tree,
                store,
                self.root,
                (&candidate, std::mem::take(&mut nodes.0)),
                (false, false),
                &mut resets,
            );
            let previous_decorators = std::mem::take(&mut self.decorators);
            self.decorators
                .extend(self.attachment_requests.drain(..).filter_map(
                    |(decorator, attachment)| {
                        Some(crate::patch::DecoratorAttachment {
                            decorator,
                            primary: *self.attachment_handles.get(&attachment.target)?,
                            route: attachment.route,
                        })
                    },
                ));
            if self.decorators != previous_decorators {
                let changes = store.mount_changes_mut(self.token);
                for edge in &self.decorators {
                    changes.changed(edge.decorator);
                }
                for edge in previous_decorators {
                    if self.is_live_node(edge.decorator) {
                        changes.changed(edge.decorator);
                    }
                }
            } else {
                self.decorators = previous_decorators;
            }
            self.attachment_handles.clear();
            self.virtual_dirty = false;
            if let Some(keymap) = keymap {
                tree.install_owned_keymap(self.root, keymap, Arc::downgrade(&self.lifetime));
            }
            for path in retired_tokens {
                store.retire_instance_path(self.token, path);
            }
            for path in self.instances.retired(&instances) {
                store.retire_instance_path(self.token, path);
            }
            self.instances = instances;
            self.root_theme = root_theme;
            store.finish_rows(tree, self.token);
            if let Some(links) = &mut self.links {
                links.finish(tree, store.mount_changes_mut(self.token));
            }
            if let Some(program) = replacement {
                self.program = program;
            }
            presence_stats.accumulate(self.flush_changes(tree, store, derived));
            let structural_reload = resets.reload.is_structural();
            for (seat, id) in resets.focus {
                tree.recover_reset_focus(seat, id, |id| {
                    resets.nodes.contains(&id)
                        || structural_reload
                            && self
                                .nodes
                                .get(id)
                                .is_some_and(|node| node.identity.ordinal.is_some())
                });
            }
            let changes = store.mount_changes_mut(self.token);
            if changes.track_changes {
                for &id in &resets.nodes {
                    if changes.pending.get(&id) != Some(&Change::Spawned) {
                        changes.sessions_reset.insert(id);
                    }
                }
            }
            #[cfg(feature = "hot-reload")]
            if let Some(prior) = prior {
                self.publish_reload_impact(prior, &resets.reasons, &resets.changed_routes);
            }
            self.refresh_selectors(tree, store);
            if let Some(plan) = resets.choreography {
                let mut choreography = store.choreography.take(self.tree, self.token);
                let privacy_generation = store.privacy_generation();
                choreography.commit(
                    tree,
                    store.action_interner_mut(),
                    (self.root, privacy_generation),
                    plan,
                );
                for id in choreography.take_released() {
                    self.forget_node(tree, store, id);
                }
                store.choreography.put(self.tree, self.token, choreography);
            }
            self.gpu_live = gpu;
            self.gpu_retained = if self.has_retained_paint(tree) {
                retained
            } else {
                GpuAdmissionBudget::default()
            };
            store.publish_gpu_reservation(
                self.token,
                tree.interaction_root(self.surface),
                self.gpu_admission_budget(),
            );
            (presence_stats, changed)
        })
    }
}

impl MountedBlueprint {
    fn publish_styles(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        replacement: Option<Arc<CompiledModule>>,
        themes: Option<ThemeStack>,
        spans: Option<&FxHashMap<Span, Span>>,
        plan: PreparedStyles,
    ) {
        let sources = store.mount_sources_mut(self.token);
        sources.tokens = plan.tokens;
        sources.scoped_tokens.extend(plan.scoped_tokens);
        if let Some(program) = replacement {
            let changes = store.mount_changes_mut(self.token);
            changes.selector_attrs = Arc::clone(&program.selector_attrs);
            changes.rtl_rules = program.rtl_rules;
            self.program = program;
        }
        if let Some(themes) = themes {
            self.themes = themes;
        }
        store.sync_tree_language(tree);
        if let Some(spans) = spans.filter(|spans| !spans.is_empty()) {
            for (id, node) in &mut self.nodes {
                if let Some(&span) = spans.get(&node.span) {
                    node.span = span;
                    if (tree.authored_semantics(id).is_some())
                        && let Ok(mut node) = tree.node_mut(id)
                    {
                        node.set_source_span(self.program.type_tables.authored_span(span));
                    }
                }
                for property in &mut node.props {
                    if let Some(span) = property.2.as_ref().and_then(|span| spans.get(span)) {
                        property.2 = Some(*span);
                    }
                    if let PropertyValue::Declaration(entries, _) = &mut property.1
                        && entries.iter().any(|entry| spans.contains_key(&entry.span))
                    {
                        *entries = entries
                            .iter()
                            .cloned()
                            .map(|mut entry| {
                                entry.span = spans.get(&entry.span).copied().unwrap_or(entry.span);
                                entry
                            })
                            .collect();
                    }
                }
            }
        }
        for (id, state, rules) in plan.changed {
            let node = &mut self.nodes[id];
            let changed = node.rules != rules;
            if node.style.part != state.part {
                let changes = store.mount_changes_mut(self.token);
                changes.part_changed(id);
                changes.proposed_parts.remove(&id);
                changes.publish_binding(
                    id,
                    "part",
                    &state.part.as_deref().map_or(UiValue::Null, UiValue::from),
                    false,
                );
            }
            node.style = state;
            node.rules = rules;
            if changed {
                refresh_node(
                    tree,
                    store,
                    id,
                    node,
                    (self.token, &self.program),
                    false,
                    &mut [],
                );
            }
        }
    }
}
