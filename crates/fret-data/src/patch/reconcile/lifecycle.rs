use super::*;

impl MountedBlueprint {
    pub(super) fn flush_retained(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        settle: &mut PresenceSettlement<'_>,
        report_missing_root: bool,
    ) -> Result<FlushStats> {
        self.check_owner(tree, store)?;
        if store.mount_changes(self.token).is_none() {
            self.retire_if_lost(tree, store);
            return Ok(FlushStats::default());
        }
        if let Err(error) = self.ensure_root(tree) {
            self.retire_if_lost(tree, store);
            return if report_missing_root {
                Err(error.into())
            } else {
                Ok(FlushStats::default())
            };
        }
        #[cfg(feature = "source")]
        if self.omega.is_some() {
            let stats = tree.defer_observer_invalidations(|tree| {
                let derived = store.evaluate_derived(tree);
                let stats = self.flush_changes(tree, store, derived);
                self.refresh_omega(tree, store);
                store.settle_focus_requests(tree, Some(tree.interaction_root(self.root)));
                stats
            });
            tree.flush_observer_invalidations();
            return self
                .omega_projection_error()
                .map_or(Ok(stats), |error| Err(self.omega_error(error)));
        }
        let themes = self.next_theme_stack(
            &self.program,
            store,
            self.theme_overrides.names(&self.program),
        );
        let stats = self.apply(tree, store, None, themes, ApplyMode::Update, Some(settle))?;
        self.reap_frame_exits(tree, store, true);
        store.settle_focus_requests(tree, Some(tree.interaction_root(self.root)));
        Ok(stats)
    }

    pub(super) fn reap_frame_exits(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        advance_choreography: bool,
    ) {
        if store.choreography.contains(self.tree, self.token) {
            let mut choreography = store.choreography.take(self.tree, self.token);
            if advance_choreography {
                let privacy_generation = store.privacy_generation();
                choreography.advance(tree, store.action_interner_mut(), privacy_generation);
            }
            for id in choreography.take_released() {
                self.forget_node(tree, store, id);
            }
            store.choreography.put(self.tree, self.token, choreography);
        }
        self.reap_exits(tree, store);
    }

    /// Releases declarations and subscriptions when the tree has lost this mount's root.
    /// The final tracked delta is available through [`Self::take_delta`].
    pub(crate) fn retire_if_lost(&mut self, tree: &mut UiTree, store: &mut DataStore) -> bool {
        if self.root == NodeId::default()
            || self.check_owner(tree, store).is_err()
            || self.ensure_root(tree).is_ok()
        {
            return false;
        }
        if store.mount_changes(self.token).is_none() {
            self.retire_handle(tree);
            self.retired = true;
            return true;
        }
        let delta = self.unmount(tree, store);
        self.retired = true;
        store.record_retired_delta(self.token, delta);
        true
    }

    pub(super) fn retire_handle(&mut self, tree: &mut UiTree) {
        #[cfg(feature = "source")]
        {
            self.omega = None;
            self.omega_nodes.clear();
            self.omega_projection_error = None;
        }
        self.decorators.clear();
        let root = std::mem::take(&mut self.root);
        tree.uninstall_keymap(root);
        self.links = None;
        self.instances = Instances::default();
        self.node_instances.clear();
        self.root_theme = ThemeScope::default();
        self.key_contexts.clear();
        let owner = Arc::downgrade(&self.lifetime);
        self.lifetime = Arc::default();
        for (id, previous) in self.drag_rules.drain() {
            DragConfig::default().apply(tree, id, &previous, owner.clone());
        }
        self.nodes.clear();
        self.layers.clear();
        self.retiring_layers.clear();
        self.focus_rules.clear();
        self.exiting.clear();
        self.exit_paint.clear();
        self.deferred_presence.clear();
    }

    pub(super) fn retire_removed_child(
        tree: &UiTree,
        store: &mut DataStore,
        root: NodeId,
        token: MountToken,
    ) {
        debug_assert!(tree.kind(root).is_none());
        let nodes = store.take_tracked_mount_nodes(token);
        let changes = store.mount_changes_mut(token);
        for (node, host_container) in nodes {
            changes.remove(node, host_container);
        }
        store.preserve_unmount_edits(tree, token);
        let mut changes = store.remove_mount(token).expect("registered mount root");
        store.record_retired_delta(token, changes.take_delta());
        store.remove_surface_environment(tree.id(), root);
    }

    pub(super) fn refresh_retired_layers(&mut self, tree: &UiTree, store: &mut DataStore) {
        self.retiring_layers.retain(|&id| {
            if !tree.layers().contains(id) {
                return false;
            }
            if !tree.pseudo_state(id).contains(PseudoState::EXITING) {
                store.mount_changes_mut(self.token).queue_configuration(id);
                return false;
            }
            true
        });
        self.deferred_presence
            .retain(|&id| tree.pseudo_state(id).contains(PseudoState::EXITING));
    }

    pub(super) fn settle_presence(
        &self,
        tree: &mut UiTree,
        store: &mut DataStore,
    ) -> (FlushStats, SmallVec<[NodeId; 4]>, SmallVec<[NodeId; 4]>) {
        let stats = store.flush_presence_bindings(tree, self.token);
        let mut changed = std::mem::take(&mut store.mount_changes_mut(self.token).presence_changed);
        let mut reversing = SmallVec::new();
        if !changed.is_empty() {
            changed.sort_unstable();
            changed.dedup();
            for &id in &changed {
                if (self.portals.is_portal(id) || self.layers.contains_key(&id))
                    && self
                        .presence_value(store, id)
                        .and_then(|value| value.as_bool())
                        == Some(false)
                    && tree.layers().contains(id)
                {
                    let _ = tree.retire_layer(id);
                }
            }
            changed.retain(|id| {
                let id = *id;
                if tree.pseudo_state(id).contains(PseudoState::EXITING)
                    && self.presence_value(store, id).and_then(UiValue::as_bool) == Some(true)
                {
                    reversing.push(id);
                    false
                } else {
                    true
                }
            });
        }
        (stats, reversing, changed)
    }

    pub(super) fn closing_controller_layers(
        &self,
        tree: &UiTree,
        store: &DataStore,
        closing: &[NodeId],
    ) -> SmallVec<[NodeId; 4]> {
        if closing.is_empty() {
            return SmallVec::new();
        }
        // Preserve a controller layer's content through publication. The controller still
        // decides how to close it when it receives the published presence value.
        tree.layers()
            .paint_order()
            .filter_map(|layer| {
                let root = layer.root;
                if !self.is_live_node(root) || !tree.can_retain_exit(root) {
                    return None;
                }
                let part = self.part(root)?;
                for ancestor in std::iter::successors(tree.parent(root), |&node| tree.parent(node))
                {
                    let node = self.nodes.get(ancestor)?;
                    if node.tag == "host_slot" || !self.is_live_node(ancestor) {
                        return None;
                    }
                    if let Some(tag) = self
                        .program
                        .custom_tag(&node.tag)
                        .filter(crate::patch::CustomTagSpec::is_part_boundary)
                    {
                        return (closing.contains(&ancestor)
                            && self
                                .presence_value(store, ancestor)
                                .and_then(UiValue::as_bool)
                                == Some(true)
                            && tag.parts().iter().any(|spec| spec.name == part))
                        .then_some(root);
                    }
                }
                None
            })
            .collect()
    }

    pub(in crate::patch) fn row_theme_overrides(
        &self,
        container: NodeId,
        module: &CompiledModule,
    ) -> ThemeStack {
        self.row_themes_for_scope(&self.nodes[container].style.theme, module)
    }

    pub(super) fn row_themes_for_scope(
        &self,
        scope: &ThemeScope,
        module: &CompiledModule,
    ) -> ThemeStack {
        let mut scoped: ThemeStack = scope.names().map(SmolStr::new).collect();
        scoped.reverse();
        self.theme_overrides
            .names(module)
            .cloned()
            .chain(scoped)
            .filter(|name| module.themes.contains_key(name))
            .collect()
    }

    pub(in crate::patch) fn next_theme_stack<'a>(
        &self,
        program: &'a CompiledModule,
        store: &DataStore,
        overrides: impl IntoIterator<Item = &'a SmolStr, IntoIter: Clone>,
    ) -> Option<ThemeStack> {
        let next = program
            .system_themes(store, (self.tree, self.surface))
            .into_iter()
            .flatten()
            .chain(overrides);
        self.themes
            .iter()
            .ne(next.clone())
            .then(|| next.cloned().collect())
    }

    pub(super) fn ensure_root(&self, tree: &UiTree) -> Checked<()> {
        for id in [self.root, self.surface] {
            if id != NodeId::default() && tree.kind(id).is_none() {
                return Err(PatchError::MissingNode(id).into());
            }
        }
        Ok(())
    }

    fn reap_exits(&mut self, tree: &mut UiTree, store: &mut DataStore) {
        let finished: SmallVec<[_; 4]> = self
            .exiting
            .iter()
            .copied()
            .filter(|&id| !tree.animation_running(id))
            .collect();
        for id in finished {
            self.remove_completed_exit(tree, store, id);
        }
    }

    pub(super) fn remove_completed_exit(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        id: NodeId,
    ) {
        let key = (tree.id(), id);
        let completion = tree
            .finish_branch_exit(id)
            .filter(|&epoch| tree.has_transition_completion(id, epoch))
            .and_then(|epoch| {
                let mut routes = store.events.remove(&key)?;
                routes.retain_for_completion(epoch);
                Some(routes)
            });
        self.remove(tree, store, id);
        if let Some(routes) = completion {
            store.events.insert(key, routes);
        }
    }

    pub(super) fn flush_changes(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        derived: usize,
    ) -> FlushStats {
        if let Some(links) = &mut self.links {
            links.queue_removals(tree, store.mount_changes_mut(self.token));
        }
        let (_, revealed_by_semantics) = self.refresh_semantics(tree, store);
        let (mut stats, mut revealed) = store.flush_bindings(tree, derived, Some(self.token));
        revealed |= revealed_by_semantics;
        let mut opened_popovers = SmallVec::new();
        loop {
            let configured = self.refresh_configuration(tree, store, &mut opened_popovers);
            let (patched, semantics_revealed) = self.refresh_semantics(tree, store);
            stats.bindings_patched += patched;
            if !(configured || revealed || semantics_revealed) {
                if opened_popovers.is_empty() {
                    break;
                }
                for root in opened_popovers.drain(..) {
                    tree.settle_popover_autofocus(root);
                }
                break;
            }
            let evaluated = store.evaluate_derived(tree);
            let (catch_up, next) = store.flush_bindings(tree, evaluated, Some(self.token));
            stats.accumulate(catch_up);
            revealed = next;
        }
        stats
    }
}
