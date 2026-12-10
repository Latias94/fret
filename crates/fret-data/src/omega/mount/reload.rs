//! Cold candidate admission and retained survivor reconciliation.

use std::collections::{BTreeMap, BTreeSet};

use super::{
    DataStore, MountedOmegaBundle, NodeId, OmegaBundle, OmegaLoadError, OmegaMountOptions, UiTree,
    WriteTarget, rom, tree_error,
};

struct ReloadPlan {
    // New-node ordinal to previous-node ordinal.
    previous: Vec<Option<usize>>,
    retiring_roots: Vec<NodeId>,
    retiring_scopes: BTreeSet<NodeId>,
    closing: Vec<RowExit>,
    reopening: BTreeMap<usize, NodeId>,
    reopened_roots: BTreeSet<NodeId>,
    same_schemas: bool,
    replacement: bool,
}

#[derive(Debug)]
pub(super) struct RowExit {
    root: NodeId,
    identity: u64,
    nodes: Vec<(u64, NodeId, bool)>,
}

impl MountedOmegaBundle {
    pub(super) fn refresh_structure(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
    ) -> Result<bool, OmegaLoadError> {
        self.row_exits.retain(|exit| {
            if tree.animation_running(exit.root) {
                true
            } else {
                retire_subtree(tree, store, exit.root);
                false
            }
        });
        if self
            .loop_revisions
            .iter()
            .all(|(&path, &revision)| store.revision(path) == revision)
            && self.virtual_revisions.iter().all(|(adapter, &revision)| {
                self.virtual_adapters
                    .get(adapter)
                    .map(super::adapter_revision)
                    == Some(revision)
            })
            && !self.nodes.iter().enumerate().any(|(index, node)| {
                tree.kind(node.node).is_none()
                    && std::iter::successors(Some(index), |&index| self.nodes[index].parent).all(
                        |index| {
                            super::style::gates_pass(
                                self,
                                &self.nodes[index].gates,
                                store,
                                tree,
                                index,
                            )
                        },
                    )
            })
        {
            return Ok(false);
        }
        let checkpoint = store.action_interner().checkpoint();
        let actions: Vec<_> = self
            .bus
            .actions
            .values()
            .filter_map(|&id| store.action_interner().resolve(id).map(str::to_owned))
            .collect();
        let fields: Vec<_> = self
            .record_fields
            .iter()
            .map(|(&ty, fields)| {
                (
                    ty,
                    fields
                        .iter()
                        .map(|field| field.as_str())
                        .collect::<Vec<_>>(),
                )
            })
            .collect();
        let options = OmegaMountOptions {
            extern_paths: &self
                .bus
                .externs
                .values()
                .map(|entry| entry.path)
                .collect::<Vec<_>>(),
            actions: &actions.iter().map(String::as_str).collect::<Vec<_>>(),
            tags: &self.tags,
            parameters: &self
                .entry
                .parameters
                .iter()
                .map(|(name, value)| (name.as_str(), value.clone()))
                .collect::<Vec<_>>(),
            record_fields: &fields
                .iter()
                .map(|(ty, fields)| (*ty, fields.as_slice()))
                .collect::<Vec<_>>(),
            package: self.entry.package_name.as_deref(),
            schema_names: &self
                .entry
                .schema_names
                .iter()
                .map(|name| name.as_str())
                .collect::<Vec<_>>(),
            environment: self.environment,
            input_roles: &self.input_roles,
            presentation_seat: self.presentation_seat,
            virtual_adapters: Some(&self.virtual_adapters),
            textures: &self
                .textures
                .iter()
                .map(|(&digest, &texture)| (digest, texture))
                .collect::<Vec<_>>(),
            profile: self.profile,
            capture_properties: self.capture_properties,
            ..Default::default()
        };
        let prepared = self
            .prepare_reload(&self.bundle, &self.entry.name, store, options, tree)
            .and_then(|(candidate, staging)| {
                let plan = self.plan_reload(&candidate, &staging, tree, store, false)?;
                Ok((candidate, staging, plan))
            });
        let (candidate, staging, plan) = match prepared {
            Ok(prepared) => prepared,
            Err(error) => {
                store.action_interner_mut().rollback(checkpoint);
                return Err(error);
            }
        };
        self.commit_reload(candidate, &staging, plan, tree, store)?;
        Ok(true)
    }

    /// Admits a replacement App image before reconciling its retained nodes.
    /// Compatible state slots and node identities survive the reload, and active
    /// Mods are re-admitted in their original order against the replacement.
    pub fn reload(
        &mut self,
        bundle: &OmegaBundle,
        entry: &str,
        tree: &mut UiTree,
        store: &mut DataStore,
        options: OmegaMountOptions<'_>,
    ) -> Result<(), OmegaLoadError> {
        self.check_owner(tree, store)?;
        let checkpoint = store.action_interner().checkpoint();
        let prepared = self
            .prepare_reload(bundle, entry, store, options, tree)
            .and_then(|(candidate, staging)| {
                let plan = self.plan_reload(&candidate, &staging, tree, store, true)?;
                Ok((candidate, staging, plan))
            });
        let (candidate, staging, plan) = match prepared {
            Ok(prepared) => prepared,
            Err(error) => {
                store.action_interner_mut().rollback(checkpoint);
                return Err(error);
            }
        };
        self.commit_reload(candidate, &staging, plan, tree, store)
    }

    fn prepare_reload(
        &self,
        bundle: &OmegaBundle,
        entry: &str,
        store: &mut DataStore,
        mut options: OmegaMountOptions<'_>,
        tree: &UiTree,
    ) -> Result<(Self, UiTree), OmegaLoadError> {
        options.parent = None;
        let mut staging = UiTree::new();
        let mut candidate =
            bundle.mount_candidate(entry, &mut staging, store, options, Some(&self.bus))?;
        self.restore_state(&mut candidate, store);
        let mut prior_ids = Vec::new();
        for layer in &self.mods {
            if !layer.active
                || tree.mod_runtime_state(layer.id) != Some(super::ModRuntimeState::Active)
            {
                continue;
            }
            if let Ok(admission) = candidate.mount_mod(&layer.archive, &mut staging, store)
                && let Some(id) = admission.id
            {
                prior_ids.push((id, layer.id));
            }
        }
        candidate.refresh(&mut staging, store)?;
        candidate.link_choreography(&mut staging, store)?;
        for (layer, (staged, prior)) in candidate.mods.iter_mut().zip(prior_ids) {
            if layer.id != staged {
                return Err(rom::INVALID.into());
            }
            layer.id = prior;
        }
        Ok((candidate, staging))
    }

    fn restore_state(&self, candidate: &mut Self, store: &DataStore) {
        let prior = unique_indices(self.instances.iter().map(|instance| instance.identity));
        for instance in &mut candidate.instances {
            let Some(&Some(index)) = prior.get(&instance.identity) else {
                continue;
            };
            let previous = &self.instances[index];
            for (&(owner, name, ty), &slot) in &candidate.rom.survivors {
                if owner != instance.owner {
                    continue;
                }
                if let Some(&old_slot) = self.rom.survivors.get(&(previous.owner, name, ty))
                    && compatible_slot(
                        self,
                        &candidate.bundle,
                        &candidate.rom,
                        previous.owner,
                        owner,
                        old_slot,
                        slot,
                    )
                    && let Some(value) = self
                        .event_state(store, index, old_slot)
                        .or_else(|| previous.values.get(&old_slot))
                {
                    instance.values.insert(slot, value.clone());
                }
            }
        }
        candidate.focus_observations = candidate
            .nodes
            .iter()
            .filter_map(|node| {
                self.focus_observations
                    .get(&node.node)
                    .map(|value| (node.node, value.clone()))
            })
            .collect();
        // A retired seat stays retired across an unrelated reload.
        for (&seat, &generation) in &self.seat_generations {
            if let Some(next) = candidate.seat_generations.get_mut(&seat) {
                *next = generation;
            }
        }
        for (&(owner, name, ty), &slot) in &candidate.rom.survivors {
            if !candidate.rom.globals.contains(&owner) {
                continue;
            }
            for old_owner in &self.rom.globals {
                if let Some(&old_slot) = self.rom.survivors.get(&(*old_owner, name, ty))
                    && compatible_slot(
                        self,
                        &candidate.bundle,
                        &candidate.rom,
                        *old_owner,
                        owner,
                        old_slot,
                        slot,
                    )
                    && let Some(value) = self.global_value(store, old_slot)
                {
                    candidate.globals.insert(slot, value.clone());
                    break;
                }
            }
        }
    }

    fn plan_reload(
        &self,
        candidate: &Self,
        staging: &UiTree,
        tree: &mut UiTree,
        store: &DataStore,
        replacement: bool,
    ) -> Result<ReloadPlan, OmegaLoadError> {
        let old_indices = unique_indices(self.nodes.iter().map(|node| node.identity));
        let new_indices = unique_indices(candidate.nodes.iter().map(|node| node.identity));
        let same_schemas = theme_schemas(self) == theme_schemas(candidate);
        let mut previous = Vec::with_capacity(candidate.nodes.len());
        let mut retained = BTreeSet::new();
        let mut retiring_scopes = BTreeSet::new();
        let mut reopening = BTreeMap::new();
        let mut reopened_roots = BTreeSet::new();
        let mut retired_exit_nodes = Vec::new();
        for exit in &self.row_exits {
            if !replacement && new_indices.get(&exit.identity).is_some_and(Option::is_some) {
                reopened_roots.insert(exit.root);
                for &(identity, id, owned_scope) in &exit.nodes {
                    if let Some(&Some(index)) = new_indices.get(&identity) {
                        reopening.insert(index, id);
                        retained.insert(id);
                        if owned_scope {
                            retiring_scopes.insert(id);
                        }
                    } else {
                        retired_exit_nodes.push(id);
                    }
                }
            } else if replacement {
                retired_exit_nodes.push(exit.root);
            }
        }
        let mut scopes = 0;
        for (next, node) in candidate.nodes.iter().enumerate() {
            let kind = staging.kind(node.node).ok_or(rom::INVALID)?;
            let prior = old_indices
                .get(&node.identity)
                .copied()
                .flatten()
                .filter(|_| new_indices.get(&node.identity).is_some_and(Option::is_some))
                .filter(|&index| {
                    let old = &self.nodes[index];
                    (!tree.is_exiting_snapshot(old.node)
                        || self.holds_choreography_exit(store, old.node))
                        && old.tag == node.tag
                        && old.secret == node.secret
                        && tree.kind(old.node).is_some_and(|live| {
                            matches!(node.tag.as_str(), "image" | "icon")
                                || std::mem::discriminant(live) == std::mem::discriminant(kind)
                        })
                });
            let retained_scope = prior.filter(|&index| self.nodes[index].theme_scope.is_some());
            let keep_scope = retained_scope.is_some() && node.theme_scope.is_some() && same_schemas;
            if let Some(index) = prior {
                reopening.remove(&next);
                retained.insert(self.nodes[index].node);
                if retained_scope.is_some() && !keep_scope {
                    retiring_scopes.insert(self.nodes[index].node);
                }
            }
            if node.theme_scope.is_some() && !keep_scope {
                scopes += 1;
            }
            previous.push(prior);
        }

        let mut retiring = BTreeSet::new();
        let mut retiring_roots = Vec::new();
        let mut pending = Vec::new();
        let mut closing = Vec::new();
        let mut frozen = BTreeSet::new();
        let indices_by_id: BTreeMap<_, _> =
            self.nodes.iter().map(|node| (node.node, node)).collect();
        for id in self
            .nodes
            .iter()
            .map(|node| node.node)
            .chain(retired_exit_nodes)
        {
            if retained.contains(&id)
                || retiring.contains(&id)
                || frozen.contains(&id)
                || tree.kind(id).is_none()
            {
                continue;
            }
            if !replacement
                && let Some(old) = indices_by_id.get(&id)
                && old.keyed_row
                && old.visible
                && tree.can_retain_exit(id)
                && tree.bounds(id).is_some()
            {
                let mut branch = vec![id];
                let mut cursor = 0;
                while let Some(&node) = branch.get(cursor) {
                    branch.extend_from_slice(tree.children(node));
                    cursor += 1;
                }
                if branch.iter().all(|node| !retained.contains(node)) {
                    let nodes = branch
                        .iter()
                        .filter_map(|node| indices_by_id.get(node))
                        .map(|node| (node.identity, node.node, node.theme_scope.is_some()))
                        .collect();
                    frozen.extend(branch);
                    closing.push(RowExit {
                        root: id,
                        identity: old.identity,
                        nodes,
                    });
                    continue;
                }
            }
            retiring_roots.push(id);
            pending.push(id);
            while let Some(id) = pending.pop() {
                if !retained.contains(&id) && retiring.insert(id) {
                    pending.extend_from_slice(tree.children(id));
                }
            }
        }
        if scopes != 0
            && !tree.reserve_theme_scope_replacement(scopes, |id| {
                retiring.contains(&id) || retiring_scopes.contains(&id)
            })
        {
            return Err(rom::QUOTA.into());
        }
        Ok(ReloadPlan {
            previous,
            retiring_roots,
            retiring_scopes,
            closing,
            reopening,
            reopened_roots,
            same_schemas,
            replacement,
        })
    }

    fn commit_reload(
        &mut self,
        mut candidate: Self,
        staging: &UiTree,
        plan: ReloadPlan,
        tree: &mut UiTree,
        store: &mut DataStore,
    ) -> Result<(), OmegaLoadError> {
        let mut ids = BTreeMap::new();
        candidate.root = self.root;
        candidate.tree = self.tree;
        candidate.lifetime = self.lifetime.clone();
        let schema_mask = theme_schemas(&candidate);
        let reset_sessions: BTreeSet<_> = plan
            .previous
            .iter()
            .enumerate()
            .filter_map(|(next, &prior)| {
                let prior = prior?;
                let old = &self.nodes[prior];
                let new = &candidate.nodes[next];
                (tree.text_edit(old.node).is_some()
                    && (!self.same_writebacks(&candidate, old, new)
                        || tree
                            .text_edit(old.node)
                            .and_then(fret_core::text::TextEditState::config)
                            != staging
                                .text_edit(new.node)
                                .and_then(fret_core::text::TextEditState::config)))
                .then_some(old.node)
            })
            .collect::<BTreeSet<_>>();
        let reset_focus: Vec<_> = tree
            .focused_seats()
            .filter(|(_, id)| reset_sessions.contains(id))
            .collect();
        for &(seat, id) in &reset_focus {
            let _ = tree.cancel_text_editing(id);
            tree.clear_focus_for_seat(seat);
        }
        for &id in &reset_sessions {
            tree.reset_interactive_state(id);
            tree.retire_occupant(id).ok_or(rom::INVALID)?;
        }
        if plan.replacement {
            self.retire_positional_drags(tree);
            let owner = std::sync::Arc::downgrade(&self.lifetime);
            for (&node, config) in &self.drag {
                config.renew_source(tree, node, owner.clone());
            }
        }

        for &root in &plan.reopened_roots {
            tree.cancel_exit(root);
        }
        for (index, (node, &prior)) in candidate.nodes.iter_mut().zip(&plan.previous).enumerate() {
            let staged_node = node.node;
            if let Some(index) = prior {
                let old = &self.nodes[index];
                node.node = old.node;
                if node.theme_scope.is_some() && old.theme_scope.is_some() && plan.same_schemas {
                    node.theme_scope = old.theme_scope;
                    node.themes.clone_from(&old.themes);
                    node.theme_context = old.theme_context;
                }
                if tree.portal_host(old.node).is_some() {
                    tree.unregister_layer(old.node);
                }
                tree.set_container_query_scope(old.node, None)
                    .map_err(tree_error)?;
            } else if let Some(&id) = plan.reopening.get(&index) {
                node.node = id;
            } else {
                let kind = staging.kind(staged_node).ok_or(rom::INVALID)?;
                node.node = tree.spawn(kind.clone(), node.defaults.style.clone());
                if let Some(key) = &node.host_slot {
                    tree.node_mut(node.node)
                        .map_err(tree_error)?
                        .set_key(key.clone())
                        .map_err(tree_error)?;
                }
                if node.defaults.semantics.is_some() {
                    tree.node_mut(node.node)
                        .map_err(tree_error)?
                        .set_semantics(node.defaults.semantics.clone())
                        .map_err(tree_error)?;
                }
            }
            ids.insert(staged_node, node.node);
        }

        let mut order: BTreeMap<NodeId, Vec<NodeId>> = BTreeMap::new();
        for index in 0..candidate.nodes.len() {
            let parent = candidate.nodes[index]
                .parent
                .map_or(candidate.root, |index| candidate.nodes[index].node);
            let node = &mut candidate.nodes[index];
            if tree.parent(node.node) != Some(parent) {
                tree.append_child(parent, node.node).map_err(tree_error)?;
            }
            order.entry(parent).or_default().push(node.node);
        }
        // Reparenting rescues retained children of obsolete containers. Retire the
        // old scopes before using the slots reserved for their replacements.
        for old in plan.retiring_roots {
            retire_subtree(tree, store, old);
        }
        candidate.row_exits = std::mem::take(&mut self.row_exits);
        candidate.row_exits.retain(|exit| {
            !plan.reopened_roots.contains(&exit.root) && tree.kind(exit.root).is_some()
        });
        for exit in plan.closing {
            if tree.start_branch_exit(exit.root) {
                candidate.row_exits.push(exit);
            } else {
                retire_subtree(tree, store, exit.root);
            }
        }
        for id in &plan.retiring_scopes {
            tree.unmount_theme_scope(*id);
        }
        for (node, &prior) in candidate.nodes.iter_mut().zip(&plan.previous) {
            let keep = prior
                .is_some_and(|index| plan.same_schemas && self.nodes[index].theme_scope.is_some());
            if node.theme_scope.is_some() && !keep {
                node.theme_scope = Some(
                    tree.mount_theme_scope(node.node, super::ThemeContextId(0), schema_mask)
                        .ok_or(rom::QUOTA)?,
                );
                node.themes.clear();
                node.theme_context = 0;
            }
        }
        let managed: BTreeSet<_> = ids.values().copied().collect();
        let containers: BTreeSet<_> = candidate
            .nodes
            .iter()
            .filter(|node| node.host_container)
            .map(|node| node.node)
            .collect();
        for (parent, children) in order {
            let current = tree.children(parent);
            let mut next = Vec::with_capacity(current.len());
            if containers.contains(&parent) {
                let mut authored = children.into_iter();
                for &id in current {
                    if managed.contains(&id) {
                        next.extend(authored.next());
                    } else {
                        next.push(id);
                    }
                }
                next.extend(authored);
            } else {
                next.extend(children);
                next.extend(current.iter().copied().filter(|id| !managed.contains(id)));
            }
            tree.reorder_children(parent, &next).map_err(tree_error)?;
        }
        for instance in &mut candidate.instances {
            instance.handles.retain(|_, node| {
                if let Some(&live) = ids.get(node) {
                    *node = live;
                    true
                } else {
                    false
                }
            });
        }
        for layer in &self.mods {
            if !candidate.mods.iter().any(|next| next.id == layer.id) {
                tree.rollback_mod_runtime(layer.id);
            }
        }
        // Staging validated the candidate but its playheads belong to a different tree.
        // Rebuild cached tracks with the newly bound action grants and token scopes.
        candidate.motion_generation = self.motion_generation.wrapping_add(1);
        candidate.structure_generation = self.structure_generation.wrapping_add(1);
        for (index, (node, prior)) in candidate.nodes.iter_mut().zip(plan.previous).enumerate() {
            let old = prior.map(|index| &mut self.nodes[index]);
            node.exiting = false;
            node.visible =
                old.as_ref().is_some_and(|old| old.visible) || plan.reopening.contains_key(&index);
            node.transform = old.as_ref().is_some_and(|old| old.transform);
            node.gradient = old.as_ref().is_some_and(|old| old.gradient);
            node.motion = old.and_then(|old| old.motion.take());
        }
        candidate.drag = std::mem::take(&mut self.drag);
        candidate.drag.retain(|id, config| {
            if managed.contains(id) {
                true
            } else {
                crate::patch::configuration::DragConfig::default().apply(
                    tree,
                    *id,
                    config,
                    std::sync::Arc::downgrade(&self.lifetime),
                );
                false
            }
        });
        candidate.properties = std::mem::take(&mut self.properties);
        candidate.properties.retain(|id, _| managed.contains(id));
        candidate.portal_seats = std::mem::take(&mut self.portal_seats);
        candidate.portal_seats.retain(|id, _| managed.contains(id));
        candidate.retired_portals = std::mem::take(&mut self.retired_portals);
        candidate.retired_portals.retain(|id| managed.contains(id));
        #[cfg(feature = "source")]
        candidate.changed_properties.clear();
        self.deactivate_events(tree, store);
        *self = candidate;
        self.refresh_values(tree, store)?;
        self.update_choreography(tree, store, true)?;
        self.publish_nodes(tree, store)?;
        self.install_shortcuts(tree, store)?;
        self.install_layout_scopes(tree, store)?;
        self.activate_events(tree, store)?;
        let remaining_positional: BTreeSet<_> = self
            .nodes
            .iter()
            .filter(|node| node.positional && !node.keyed_row)
            .map(|node| node.node)
            .collect();
        for (seat, id) in reset_focus {
            tree.recover_reset_focus(seat, id, |target| {
                reset_sessions.contains(&target)
                    || plan.replacement && remaining_positional.contains(&target)
            });
        }
        #[cfg(feature = "source")]
        self.reset_sessions.extend(reset_sessions);
        self.observe_focus_requests(tree, store);
        self.publish_motion_faults(store);
        Ok(())
    }

    pub(crate) fn retire_positional_drags(&self, tree: &mut UiTree) {
        for node in &self.nodes {
            if node.positional
                && !node.keyed_row
                && tree.drag_source_active(node.node)
                && let Some(occupant) = tree.occupant_id(node.node)
            {
                tree.cancel_gestures_for_occupant(occupant);
            }
        }
    }

    fn same_writebacks(&self, next: &Self, old: &super::Retained, new: &super::Retained) -> bool {
        old.writebacks.len() == new.writebacks.len()
            && old.writebacks.iter().all(|(name, old)| {
                new.writebacks.iter().any(|(other, new)| {
                    name == other
                        && old.commit == new.commit
                        && old.fields == new.fields
                        && self.same_write_target(old.target, next, new.target)
                })
            })
    }

    fn same_write_target(&self, old: WriteTarget, next: &Self, new: WriteTarget) -> bool {
        let (old_instance, old_slot, new_instance, new_slot) = match (old, new) {
            (WriteTarget::Extern(old), WriteTarget::Extern(new)) => return old == new,
            (
                WriteTarget::State {
                    instance: left,
                    slot: a,
                },
                WriteTarget::State {
                    instance: right,
                    slot: b,
                },
            )
            | (
                WriteTarget::Backing {
                    instance: left,
                    slot: a,
                },
                WriteTarget::Backing {
                    instance: right,
                    slot: b,
                },
            ) => (left, a, right, b),
            _ => return false,
        };
        let left = &self.instances[old_instance];
        let right = &next.instances[new_instance];
        match old {
            WriteTarget::State { .. } => {
                self.rom
                    .survivors
                    .iter()
                    .any(|(&(owner, name, ty), &slot)| {
                        let global = self.rom.globals.contains(&owner);
                        (global || owner == left.owner && left.identity == right.identity)
                            && slot == old_slot
                            && next
                                .rom
                                .survivors
                                .iter()
                                .any(|(&(callee, key, tag), &target)| {
                                    (if global {
                                        next.rom.globals.contains(&callee)
                                    } else {
                                        callee == right.owner
                                    }) && (name, ty, new_slot) == (key, tag, target)
                                        && compatible_slot(
                                            self,
                                            &next.bundle,
                                            &next.rom,
                                            owner,
                                            callee,
                                            slot,
                                            target,
                                        )
                                })
                    })
            }
            WriteTarget::Backing { .. } => {
                left.identity == right.identity
                    && parameter_name(self, left.owner, old_slot)
                        .zip(parameter_name(next, right.owner, new_slot))
                        .is_some_and(|(old, new)| old == new)
            }
            WriteTarget::Extern(_) => false,
        }
    }
}

fn retire_subtree(tree: &mut UiTree, store: &mut DataStore, root: NodeId) {
    let mut pending = vec![root];
    let mut mounts = Vec::new();
    while let Some(node) = pending.pop() {
        if let Some(token) = store.mount_at_root(tree.id(), node) {
            mounts.push((node, token));
        }
        pending.extend_from_slice(tree.children(node));
    }
    let _ = tree.remove_subtree(root);
    for (root, token) in mounts {
        store.retire_removed_mount(tree, root, token);
    }
}

fn parameter_name(mount: &MountedOmegaBundle, owner: u16, slot: u16) -> Option<&str> {
    let owner = mount.rom.owners.get(&owner)?;
    let (_, parameter) = owner
        .children(0)
        .filter(|(_, item)| item.tag == rom::COMPONENT_PARAMS)
        .flat_map(|(params, _)| owner.children(params))
        .find(|(_, item)| item.tag == rom::PARAM && owner.payload(item) == [u32::from(slot)])?;
    mount.bundle.string(parameter.symbol)
}

fn unique_indices(values: impl Iterator<Item = u64>) -> BTreeMap<u64, Option<usize>> {
    let mut index = BTreeMap::new();
    for (ordinal, value) in values.enumerate() {
        index
            .entry(value)
            .and_modify(|prior| *prior = None)
            .or_insert(Some(ordinal));
    }
    index
}

fn theme_schemas(mount: &MountedOmegaBundle) -> [u64; 4] {
    let mut mask = [0; 4];
    for theme in mount.pools.themes.values() {
        let schema = usize::from(theme.schema);
        mask[schema / 64] |= 1 << (schema % 64);
    }
    mask
}

fn compatible_slot(
    prior: &MountedOmegaBundle,
    next: &OmegaBundle,
    rom: &rom::Templates,
    old_owner: u16,
    owner: u16,
    old_slot: u16,
    slot: u16,
) -> bool {
    let slot_type = |bundle: &OmegaBundle, owner: &rom::Owner, slot| {
        owner
            .records
            .iter()
            .filter(|record| record.tag == rom::STATE)
            .flat_map(|record| owner.refs(record))
            .find(|binding| binding.slot == Some(slot))
            .and_then(|binding| bundle.dag(binding.dag).map(|dag| dag.result_ty))
    };
    let Some(old) = prior
        .rom
        .owners
        .get(&old_owner)
        .and_then(|owner| slot_type(&prior.bundle, owner, old_slot))
    else {
        return false;
    };
    let Some(new) = rom
        .owners
        .get(&owner)
        .and_then(|owner| slot_type(next, owner, slot))
    else {
        return false;
    };
    same_type(&prior.bundle, old, next, new)
}

fn same_type(old: &OmegaBundle, old_ty: u16, new: &OmegaBundle, new_ty: u16) -> bool {
    use fret_loader::{FIRST_NOMINAL_TYPE_ID, NULLABLE_TYPE_BIT};
    let mut checked = BTreeSet::new();
    let mut pending = vec![(old_ty, new_ty)];
    while let Some((left, right)) = pending.pop() {
        if !checked.insert((left, right)) {
            continue;
        }
        let left_base = left & !NULLABLE_TYPE_BIT;
        let right_base = right & !NULLABLE_TYPE_BIT;
        if (left ^ right) & NULLABLE_TYPE_BIT != 0 || old.taint(left) != new.taint(right) {
            return false;
        }
        if left_base < FIRST_NOMINAL_TYPE_ID || right_base < FIRST_NOMINAL_TYPE_ID {
            if left != right {
                return false;
            }
            continue;
        }
        if old.nominal_kind(left) != new.nominal_kind(right)
            || old.child_count(left) != new.child_count(right)
        {
            return false;
        }
        for field in 0..old.child_count(left).unwrap_or_default() {
            match (old.child_type(left, field), new.child_type(right, field)) {
                (Some(left), Some(right)) => pending.push((left, right)),
                (None, None) => (),
                _ => return false,
            }
        }
    }
    true
}
