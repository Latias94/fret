use super::*;

impl MountedBlueprint {
    pub(super) fn match_shifted_containers(
        &self,
        tree: &UiTree,
        old: &[NodeId],
        next: &[Desired],
    ) -> Vec<Option<usize>> {
        use crate::patch::Identity;

        type Witness = (Identity, SmolStr, Option<InstanceId>);
        fn record(
            entries: &mut FxHashMap<Witness, Option<usize>>,
            node: &MountedNode,
            owner: Option<InstanceId>,
            index: usize,
        ) {
            entries
                .entry((node.identity.clone(), node.tag.clone(), owner))
                .and_modify(|previous| {
                    if *previous != Some(index) {
                        *previous = None;
                    }
                })
                .or_insert(Some(index));
        }

        let mut before = FxHashMap::default();
        for (index, &id) in old.iter().enumerate() {
            if !self.nodes[id].transparent_reload_container() || self.exit_paint.contains(&id) {
                continue;
            }
            let owner = self.nodes[id].owner;
            let mut pending = SmallVec::<[NodeId; 8]>::from_slice(tree.children(id));
            while let Some(child) = pending.pop() {
                let Some(node) = self.nodes.get(child) else {
                    continue;
                };
                if node.owner != owner || self.exit_paint.contains(&child) {
                    continue;
                }
                if node.identity.ordinal.is_none() {
                    record(&mut before, node, owner, index);
                } else if node.transparent_reload_container() {
                    pending.extend_from_slice(tree.children(child));
                }
            }
        }

        let mut after = FxHashMap::default();
        for (index, item) in next.iter().enumerate() {
            if !item.node.transparent_reload_container() {
                continue;
            }
            let owner = item.node.owner;
            let mut pending = SmallVec::<[&Desired; 8]>::from_iter(&item.children);
            while let Some(child) = pending.pop() {
                if child.node.owner != owner {
                    continue;
                }
                if child.node.identity.ordinal.is_none() {
                    record(&mut after, &child.node, owner, index);
                } else if child.node.transparent_reload_container() {
                    pending.extend(&child.children);
                }
            }
        }

        let mut candidates = vec![None; next.len()];
        let mut reverse = vec![None; old.len()];
        let mut conflicts = FxHashSet::default();
        for (witness, next_index) in after {
            if let (Some(next_index), Some(Some(old_index))) = (next_index, before.get(&witness)) {
                let old_index = *old_index;
                let previous = candidates[next_index].replace(old_index);
                let following = reverse[old_index].replace(next_index);
                if previous.is_some_and(|other| other != old_index) {
                    conflicts.insert(next_index);
                }
                if let Some(other) = following.filter(|other| *other != next_index) {
                    conflicts.extend([other, next_index]);
                }
            }
        }
        for index in conflicts {
            candidates[index] = None;
        }
        candidates
    }

    pub(super) fn reconcile(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        parent: NodeId,
        (program, desired): (&Arc<CompiledModule>, Vec<Desired>),
        (ancestor_reset, virtual_subtree): (bool, bool),
        resets: &mut SessionResets,
    ) {
        let context = ReconcileContext {
            ancestor_reset,
            virtual_subtree,
            occupant_retired: false,
        };
        let Some(first) = self.begin_children(tree, store, parent, desired, context, resets) else {
            return;
        };
        let mut pending = Vec::new();
        let mut frame = first;
        loop {
            if let Some((index, item)) = frame.desired.next() {
                let (id, children, context) =
                    self.reconcile_child(tree, store, program, &mut frame, index, item, resets);
                frame.next.push(id);
                if let Some(children) = children
                    && let Some(child) =
                        self.begin_children(tree, store, id, children, context, resets)
                {
                    pending.push(frame);
                    frame = child;
                }
            } else {
                self.finish_children(tree, store, frame, resets);
                let Some(parent) = pending.pop() else {
                    break;
                };
                frame = parent;
            }
        }
    }

    fn begin_children(
        &self,
        tree: &UiTree,
        store: &DataStore,
        parent: NodeId,
        desired: Vec<Desired>,
        context: ReconcileContext,
        resets: &SessionResets,
    ) -> Option<ReconcileChildren> {
        let ancestor_reset = context.ancestor_reset;
        debug_assert!(tree.kind(parent).is_some());
        let children = tree.children(parent);
        if children.is_empty() && desired.is_empty() {
            return None;
        }
        let mut old: SmallVec<[NodeId; 16]> = children
            .iter()
            .copied()
            .filter(|id| self.nodes.contains_key(*id))
            .collect();
        let has_external = old.len() != children.len();
        let mut held = SmallVec::<[NodeId; 4]>::new();
        old.retain(|&mut id| {
            let retiring = store.choreography.holds(self.tree, self.token, id);
            if retiring {
                held.push(id);
            }
            !retiring
        });
        let shifted = (resets.reload.is_structural() && !ancestor_reset)
            .then(|| self.match_shifted_containers(tree, &old, &desired));
        let reserved: FxHashSet<_> = shifted.iter().flatten().flatten().copied().collect();
        let prefix = old
            .iter()
            .zip(&desired)
            .take_while(|(id, item)| self.nodes[**id].identity == item.node.identity)
            .count();
        let stable_leaves: FxHashSet<_> = if resets.reload.is_structural() && !ancestor_reset {
            let mut before = FxHashMap::default();
            let mut after = FxHashMap::default();
            for identity in old.iter().map(|id| &self.nodes[*id].identity) {
                if identity.ordinal.is_some() {
                    *before
                        .entry((&identity.group, &identity.key))
                        .or_insert(0usize) += 1;
                }
            }
            for identity in desired.iter().map(|item| &item.node.identity) {
                if identity.ordinal.is_some() {
                    *after
                        .entry((&identity.group, &identity.key))
                        .or_insert(0usize) += 1;
                }
            }
            old.iter()
                .zip(&desired)
                .enumerate()
                .filter_map(|(index, (&id, item))| {
                    let identity = &item.node.identity;
                    let key = (&identity.group, &identity.key);
                    (identity.ordinal.is_some()
                        && item.children.is_empty()
                        && !item.positional
                        && tree.children(id).is_empty()
                        && !tree.drag_source_active(id)
                        && self.nodes[id].identity == *identity
                        && before.get(&key) == Some(&1)
                        && after.get(&key) == Some(&1))
                    .then_some(index)
                })
                .collect()
        } else {
            FxHashSet::default()
        };
        let keys: FxHashMap<_, _> = old
            .iter()
            .enumerate()
            .skip(prefix)
            .map(|(index, &id)| (self.nodes[id].identity.clone(), index))
            .collect();
        let mut recycled = FxHashMap::<_, SmallVec<[usize; 4]>>::default();
        if !self.virtual_rows.is_empty() && old.iter().any(|id| self.virtual_rows.contains_key(id))
        {
            let wanted: FxHashSet<_> = desired
                .iter()
                .filter_map(|item| item.virtual_row.as_deref())
                .collect();
            for (index, &id) in old.iter().enumerate().rev() {
                if let Some(occupancy) = self.virtual_rows.get(&id)
                    && occupancy.row.reusable
                    && !wanted.contains(occupancy.row.as_ref())
                {
                    recycled
                        .entry((occupancy.row.slot_class(), self.nodes[id].tag.clone()))
                        .or_default()
                        .push(index);
                }
            }
        }
        Some(ReconcileChildren {
            parent,
            old,
            held,
            shifted,
            reserved,
            prefix,
            stable_leaves,
            keys,
            recycled,
            next: SmallVec::with_capacity(desired.len()),
            desired: desired.into_iter().enumerate(),
            has_external,
            context,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn reconcile_child(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        program: &Arc<CompiledModule>,
        frame: &mut ReconcileChildren,
        index: usize,
        mut item: Desired,
        resets: &mut SessionResets,
    ) -> (NodeId, Option<Vec<Desired>>, ReconcileContext) {
        let ReconcileChildren {
            parent,
            old,
            shifted,
            reserved,
            prefix,
            stable_leaves,
            keys,
            recycled,
            context,
            ..
        } = frame;
        let (parent, prefix) = (*parent, *prefix);
        let ReconcileContext {
            ancestor_reset,
            virtual_subtree,
            ..
        } = *context;
        let mut node = item.node;
        let witnessed_container = shifted.as_ref().and_then(|shifted| shifted[index]);
        let mut previous = witnessed_container
            .or_else(|| {
                (index < prefix)
                    .then_some(index)
                    .or_else(|| keys.remove(&node.identity))
                    .filter(|old_index| !reserved.contains(old_index))
            })
            .filter(|&i| {
                self.nodes.get(old[i]).is_some_and(|old| {
                    (old.tag != "host_slot" || node.tag == "host_slot")
                        && (!resets.reload.is_structural()
                            || node.identity.key_kind != crate::patch::IdentityKeyKind::Derived
                            || old
                                .style
                                .selector_id
                                .as_ref()
                                .zip(node.style.selector_id.as_ref())
                                .is_none_or(|(previous, current)| previous == current))
                })
            });
        let mut recycled_slot = false;
        if previous.is_none()
            && let Some(row) = &item.virtual_row
            && row.reusable
            && let Some(slots) = recycled.get_mut(&(row.slot_class(), node.tag.clone()))
        {
            while let Some(slot) = slots.pop() {
                if old[slot] != NodeId::default() {
                    previous = Some(slot);
                    break;
                }
            }
            recycled_slot = previous.is_some();
        }
        let spawned = previous.is_none();
        let mut reset = false;
        let mut container_shift = false;
        let mut occupant_retired = context.occupant_retired;
        let id = if let Some(index) = previous {
            let id = std::mem::take(&mut old[index]);
            if store.closing_layers().contains(&id) {
                self.deferred_presence.insert(id);
                drop(DesiredForest(item.children));
                return (id, None, *context);
            }
            let resumed = self.exiting.remove(&id);
            if resumed {
                tree.cancel_exit(id);
            }
            let prior_occupant = self.virtual_rows.get(&id).map(|old| old.row.as_ref());
            let had_occupant = prior_occupant.is_some();
            let next_occupant = item.virtual_row.as_deref();
            let row_rebound = recycled_slot || prior_occupant != next_occupant;
            let row_source_changed = prior_occupant
                .zip(next_occupant)
                .is_some_and(|(old, row)| old.fields != row.fields);
            if row_rebound || row_source_changed {
                self.retire_virtual_children(tree, store, &[id]);
            }
            if row_rebound && let Some(key) = item.public_key.as_ref() {
                tree.node_mut(id)
                    .and_then(|mut node| node.set_key(key.clone()))
                    .expect("recycled child is live");
            }
            let compatibility = self.nodes[id].session_compatibility(
                &node,
                ancestor_reset,
                item.positional,
                stable_leaves.contains(&index),
                resets,
            );
            reset = row_source_changed
                || row_rebound
                || compatibility != SessionCompatibility::Preserve
                || resumed;
            if reset {
                if resets.reload.is_structural() {
                    let old = &self.nodes[id];
                    let owner_unproved = old.identity.ordinal.is_some()
                        && !item.children.is_empty()
                        && witnessed_container.is_none();
                    let owner_boundary = ancestor_reset
                        || row_rebound
                        || old.tag != node.tag
                        || old.owner != node.owner
                        || owner_unproved;
                    let route_changed =
                        old.writes != node.writes || old.text_edit != node.text_edit || resumed;
                    container_shift = !owner_boundary && !route_changed;
                    #[cfg(feature = "hot-reload")]
                    {
                        use crate::patch::ReloadResetReason;
                        let reason = if owner_boundary {
                            ReloadResetReason::OwnerBoundaryReset
                        } else if route_changed {
                            ReloadResetReason::RouteChanged
                        } else {
                            ReloadResetReason::ContainerShift
                        };
                        resets.reasons.insert(id, reason);
                    }
                }
                let focused: SmallVec<[_; 1]> = tree
                    .focused_seats()
                    .filter(|&(_, focus)| focus == id)
                    .collect();
                if !focused.is_empty() {
                    let _ = tree.cancel_text_editing(id);
                    for (seat, id) in focused {
                        tree.clear_focus_for_seat(seat);
                        resets.focus.push((seat, id));
                    }
                }
                tree.reset_interactive_state(id);
                tree.cancel_path_edits(id);
                if !occupant_retired
                    && (row_rebound
                        || row_source_changed
                        || had_occupant
                        || compatibility == SessionCompatibility::ReplaceOccupant
                        || self.nodes[id].text_edit.is_some()
                        || node.text_edit.is_some())
                {
                    tree.retire_occupant(id);
                    occupant_retired = true;
                }
                resets.nodes.insert(id);
            } else if matches!(resets.reload, ReloadPlan::Unchanged)
                && node.identity.ordinal.is_some()
                && tree.drag_source_active(id)
                && let Some(occupant) = tree.occupant_id(id)
            {
                // A positional source can hold a drag lease in another tree.
                tree.cancel_gestures_for_occupant(occupant);
            }
            id
        } else {
            let id = tree.spawn(kind(&node.tag, node.button_container), NodeStyle::default());
            store
                .mount_changes_mut(self.token)
                .record(id, Change::Spawned);
            tree.append_child(parent, id)
                .expect("fresh child and live parent");
            if let Some(key) = item.public_key.as_ref() {
                tree.node_mut(id)
                    .and_then(|mut node| node.set_key(key.clone()))
                    .expect("spawned child is live");
            }
            id
        };
        if let Some(anchor) = item.publication_anchor.take() {
            let _ = anchor.0.set(id);
        }
        if self.portals.register(id, item.portal_endpoint.take()) {
            store
                .mount_changes_mut(self.token)
                .configuration
                .insert(id, false);
        }
        if let Some(row) = item.virtual_row.take() {
            let lease = VirtualRowLease(
                tree.occupant_id(id)
                    .expect("reconciled virtual row is live"),
            );
            self.virtual_rows
                .insert(id, VirtualOccupancy { parent, row, lease });
        } else if !self.virtual_rows.is_empty() {
            self.virtual_rows.remove(&id);
        }
        let previous_owner = self.virtual_viewports.get(&id).map(|(_, owner)| owner);
        let replaced_owner = previous_owner != item.virtual_viewport.as_ref();
        if let Some(owner) = item.virtual_viewport.take() {
            self.virtual_viewports.insert(id, (parent, owner));
        } else if !self.virtual_viewports.is_empty() {
            self.virtual_viewports.remove(&id);
        }
        if replaced_owner && !spawned {
            let roots = SmallVec::<[NodeId; 8]>::from_slice(tree.children(id));
            self.retire_virtual_children(tree, store, &roots);
            for root in roots {
                self.remove(tree, store, root);
            }
            resets.nodes.insert(id);
            container_shift = false;
            #[cfg(feature = "hot-reload")]
            if resets.reload.is_structural() {
                resets
                    .reasons
                    .insert(id, crate::patch::ReloadResetReason::OwnerBoundaryReset);
            }
        }
        if let Some((plan, site)) = resets
            .choreography
            .as_mut()
            .zip(item.choreography_site.as_ref())
        {
            plan.bind(site, id);
        }
        let was_exiting = self.exit_paint.remove(&id);
        if was_exiting {
            store.mount_changes_mut(self.token).part_changed(id);
        }
        if spawned && node.rules.watches(PseudoState::STARTING) {
            tree.mark_starting(id);
        }
        if let Some(instance) = item.instance {
            self.node_instances.insert(id, instance);
        } else if !self.node_instances.is_empty() {
            self.node_instances.remove(id);
        }
        node.style.pseudo = tree.pseudo_state(id);
        if let Some(endpoint) = item.attachment_endpoint.take() {
            self.attachment_handles
                .extend(endpoint.handles.into_iter().map(|handle| (handle, id)));
            self.attachment_requests
                .extend(endpoint.attachment.map(|attachment| (id, attachment)));
        }
        let virtual_subtree = virtual_subtree || self.virtual_rows.contains_key(&id);
        if virtual_subtree && !node.writes.is_empty() {
            if reset || !self.virtual_write_generations.contains_key(id) {
                self.virtual_write_generations.insert(id, next_id());
            }
        } else {
            self.virtual_write_generations.remove(id);
        }
        let old = self.nodes.insert(id, node);
        let node = &mut self.nodes[id];
        if old
            .as_ref()
            .is_none_or(|old| old.host_container != node.host_container)
            && store.mount_changes_mut(self.token).track_changes
        {
            store.track_mount_node(self.token, id, node.host_container);
        }
        if let Some(links) = &mut self.links {
            links.register(
                tree,
                item.link_scope,
                id,
                node.style.selector_id.as_ref(),
                item.has_links,
                item.visual,
            );
        }
        let writes_changed = reset
            || old
                .as_ref()
                .map_or(!node.writes.is_empty(), |old| old.writes != node.writes);
        seed_tag_semantics(
            tree,
            id,
            program,
            node,
            old.as_ref(),
            store.mount_changes_mut(self.token),
        );
        let authored_route_changed = store.install_events(
            tree,
            id,
            (self.token, &self.lifetime),
            program,
            item.handlers.take(),
            if reset {
                crate::patch::events::RouteInstall::Reset
            } else if resets.reload.compatible_spans().is_some() {
                crate::patch::events::RouteInstall::Restyle
            } else {
                crate::patch::events::RouteInstall::Update
            },
        );
        if authored_route_changed {
            if resets.reload.is_structural() && old.is_some() {
                #[cfg(feature = "hot-reload")]
                resets.changed_routes.insert(id);
                if let Some(drag) = self.drag_rules.get(&id) {
                    drag.renew_source(tree, id, Arc::downgrade(&self.lifetime));
                }
            }
            store.mount_changes_mut(self.token).changed(id);
        }
        let changed = old.is_none_or(|old| {
            node.effects = old.effects;
            if !reset {
                node.active = old.active;
                node.forced = old.forced;
            }
            node.sync_selector_states_with_seeds(tree, id, tree.pseudo_state(id), &mut item.seeds);
            let retagged = old.tag != node.tag;
            if retagged || old.style.part != node.style.part {
                store.mount_changes_mut(self.token).part_changed(id);
            }
            if old.controller_outputs != node.controller_outputs
                || old.input_role != node.input_role
            {
                store.mount_changes_mut(self.token).changed(id);
            }
            reset
                || was_exiting
                || retagged
                || old.host_container != node.host_container
                || replaced_owner
                || old.button_container != node.button_container
                || old.presence != node.presence
                || old.text_selectable != node.text_selectable
                || old.focus_request != node.focus_request
                || old.props != node.props
                || old.rules != node.rules
                || old.style.pseudo != node.style.pseudo
                || old.max_string_bytes != node.max_string_bytes
        });
        if spawned {
            node.sync_selector_states_with_seeds(tree, id, tree.pseudo_state(id), &mut item.seeds);
        }
        if changed {
            let seeds = &mut item.seeds;
            let initialize = spawned || reset && !was_exiting;
            refresh_node_with_effects(
                tree,
                store,
                id,
                node,
                (self.token, program),
                (initialize, initialize || was_exiting, None),
                seeds,
            );
        }
        if node.tag == "button"
            && tree
                .authored_semantics(id)
                .is_none_or(|node| node.role == fret_core::semantics::SemanticsRole::Auto)
        {
            let mut semantics = tree.authored_semantics(id).cloned().unwrap_or_default();
            semantics.role = fret_core::semantics::SemanticsRole::Button;
            tree.node_mut(id)
                .and_then(|mut node| node.set_semantics(Some(semantics)))
                .expect("reconciled button is live");
        }
        if self.layers.contains_key(&id)
            || self.drag_rules.contains_key(&id)
            || occupant_retired && self.focus_rules.contains_key(&id)
            || store
                .mount_changes(self.token)
                .and_then(|c| c.prop(id, "layer"))
                .is_some()
        {
            store.mount_changes_mut(self.token).queue_configuration(id);
        }
        if (tree.authored_semantics(id).is_some())
            && let Ok(mut target) = tree.node_mut(id)
        {
            target.set_source_span(program.type_tables.authored_span(node.span));
        }
        if writes_changed {
            tree.set_write_bindings(id, &node.writes);
        }
        if self.container_sites.contains_key(&node.span) {
            store
                .mount_changes_mut(self.token)
                .proved_containers
                .insert(id);
        } else if !self.container_sites.is_empty() || resets.reload.is_structural() {
            store
                .mount_changes_mut(self.token)
                .proved_containers
                .remove(&id);
        }
        let mut children = item.children;
        if let Some(mounted) = item.controller_children_mounted {
            if mounted {
                self.dormant_children.remove(&id);
            } else {
                self.dormant_children.insert(id);
            }
        }
        if self.dormant_children.contains(&id) {
            let mounted: SmallVec<[NodeId; 8]> = tree
                .children(id)
                .iter()
                .copied()
                .filter(|child| self.nodes.contains_key(*child))
                .collect();
            for child in mounted {
                self.remove(tree, store, child);
            }
            drop(DesiredForest(std::mem::take(&mut children)));
        }
        let children = if tree.layers().contains(id)
            && tree.pseudo_state(id).contains(PseudoState::EXITING)
            && !resets.reversing.contains(&id)
        {
            self.deferred_presence.insert(id);
            drop(DesiredForest(children));
            None
        } else {
            Some(children)
        };
        (
            id,
            children,
            ReconcileContext {
                ancestor_reset: reset && !container_shift,
                virtual_subtree,
                occupant_retired,
            },
        )
    }

    fn finish_children(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        frame: ReconcileChildren,
        resets: &mut SessionResets,
    ) {
        let ReconcileChildren {
            old,
            mut next,
            held,
            has_external,
            parent,
            context,
            ..
        } = frame;
        let virtual_subtree = context.virtual_subtree;
        let membership_changed =
            old.len() != next.len() || old.iter().any(|id| *id != NodeId::default());
        for id in old.into_iter().filter(|id| *id != NodeId::default()) {
            if virtual_subtree
                || self.virtual_rows.contains_key(&id)
                || self.virtual_viewports.contains_key(&id)
            {
                self.retire_virtual_children(tree, store, &[id]);
                self.remove(tree, store, id);
            } else if resets
                .choreography
                .as_ref()
                .is_some_and(|plan| plan.retiring_roots.contains(&id))
            {
                crate::patch::choreography::freeze(tree, id);
                self.retire_exit_subtree(tree, store, id, true);
                next.push(id);
            } else if self.exiting.contains(&id) {
                next.push(id);
            } else if tree.start_branch_exit(id) {
                self.exiting.insert(id);
                self.retire_exit_subtree(tree, store, id, false);
                next.push(id);
            } else {
                self.remove_completed_exit(tree, store, id);
            }
        }
        next.extend(held);
        if has_external {
            let authored = |id| self.nodes.contains_key(id);
            let children = tree.children(parent).iter().copied();
            if self.is_host_container(parent) {
                let mut merged = SmallVec::<[NodeId; 16]>::new();
                let mut updated = next.into_iter();
                for id in children {
                    if authored(id) {
                        merged.extend(updated.next());
                    } else {
                        merged.push(id);
                    }
                }
                merged.extend(updated);
                next = merged;
            } else {
                next.extend(children.filter(|&id| !authored(id)));
            }
        }
        let reordered = tree.children(parent) != next.as_slice();
        if (membership_changed || reordered) && !self.focus_rules.is_empty() {
            let scope = tree.navigation_scope(parent);
            if self
                .focus_rules
                .get(&scope)
                .is_some_and(FocusConfig::is_roving)
            {
                store
                    .mount_changes_mut(self.token)
                    .queue_configuration(scope);
            }
        }
        if reordered {
            if self.nodes.contains_key(parent) {
                let changes = store.mount_changes_mut(self.token);
                changes.changed(parent);
                if changes.track_changes {
                    changes.reordered.insert(parent);
                }
            }
            tree.reorder_children(parent, &next)
                .expect("reconcile orders existing children exactly once");
        }
    }

    pub(super) fn retire_virtual_children(
        &self,
        tree: &mut UiTree,
        store: &mut DataStore,
        roots: &[NodeId],
    ) {
        if roots.is_empty() {
            return;
        }
        tree.reset_interactive_subtrees(roots.iter().copied());
        let mut retiring = FxHashSet::default();
        let mut pending = SmallVec::<[NodeId; 16]>::from_slice(roots);
        while let Some(id) = pending.pop() {
            if retiring.insert(id) {
                pending.extend_from_slice(tree.children(id));
            }
        }
        store.cancel_mount_edits(tree, |id| retiring.contains(&id));
    }

    pub(super) fn retire_exit_subtree(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        root: NodeId,
        choreographed: bool,
    ) {
        let mut pending: SmallVec<[NodeId; 16]> = smallvec![root];
        while let Some(id) = pending.pop() {
            pending.extend_from_slice(tree.children(id));
            let Some(node) = self.nodes.get_mut(id) else {
                continue;
            };
            if !choreographed
                && id == root
                && node.sync_selector_states(tree, id, tree.pseudo_state(id))
            {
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
            self.exit_paint.insert(id);
            if let Some(links) = &mut self.links {
                links.unregister(tree, id);
            }
            tree.cancel_path_edits(id);
            if let Some(previous) = self.drag_rules.remove(&id) {
                DragConfig::default().apply(tree, id, &previous, Arc::downgrade(&self.lifetime));
            }
            self.node_instances.remove(id);
            if self.key_contexts.remove(&id) {
                tree.set_owned_key_context(id, None, Arc::downgrade(&self.lifetime));
            }
            let changes = store.mount_changes_mut(self.token);
            changes.part_changed(id);
            changes.configuration.remove(&id);
            changes.proposed_parts.remove(&id);
            changes.semantics.remove(&id);
            store.unsubscribe_node(tree.id(), id);
            if !choreographed && id == root {
                store.retain_exit_handlers(tree, id, &self.lifetime);
            } else {
                store.retire_node_events(tree, id);
            }
            tree.set_write_bindings(id, &[]);
        }
        if !choreographed {
            tree.finish_exit_transition(root);
        }
    }

    pub(super) fn remove(&mut self, tree: &mut UiTree, store: &mut DataStore, root: NodeId) {
        if let Some(parent) = tree.parent(root).filter(|&id| self.is_live_node(id)) {
            let changes = store.mount_changes_mut(self.token);
            if changes.track_changes {
                changes.dirty_parents.insert(parent);
            }
        }
        let mut nodes: SmallVec<[NodeId; 16]> = smallvec![root];
        let mut lost_mounts = SmallVec::<[_; 4]>::new();
        while let Some(id) = nodes.pop() {
            nodes.extend_from_slice(tree.children(id));
            if let Some(token) = store
                .mount_at_root(tree.id(), id)
                .filter(|&token| token != self.token)
            {
                lost_mounts.push((id, token));
            }
            self.forget_node_state(tree, store, id);
        }
        let _ = tree.remove_subtree(root);
        for (root, token) in lost_mounts {
            Self::retire_removed_child(tree, store, root, token);
        }
    }

    /// Forgets a node already removed by choreography.
    pub(super) fn forget_node(&mut self, tree: &mut UiTree, store: &mut DataStore, id: NodeId) {
        self.forget_node_state(tree, store, id);
        if let Some(token) = store
            .mount_at_root(tree.id(), id)
            .filter(|&token| token != self.token)
        {
            Self::retire_removed_child(tree, store, id, token);
        }
    }

    fn forget_node_state(&mut self, tree: &mut UiTree, store: &mut DataStore, id: NodeId) {
        self.layers.remove(&id);
        self.retiring_layers.remove(&id);
        self.drag_rules.remove(&id);
        self.focus_rules.remove(&id);
        self.key_contexts.remove(&id);
        self.exiting.remove(&id);
        self.exit_paint.remove(&id);
        self.deferred_presence.remove(&id);
        self.dormant_children.remove(&id);
        self.virtual_viewports.remove(&id);
        self.virtual_rows.remove(&id);
        self.virtual_write_generations.remove(id);
        self.node_instances.remove(id);
        if let Some(links) = &mut self.links {
            links.unregister(tree, id);
        }
        if let Some(node) = self.nodes.remove(id) {
            store
                .mount_changes_mut(self.token)
                .remove(id, node.host_container);
            store.untrack_mount_node(self.token, id);
        }
        store.unsubscribe_node(tree.id(), id);
        store.events.remove(&(tree.id(), id));
    }
}
