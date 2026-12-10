//! Cold candidate admission and retained survivor reconciliation.

use std::collections::{BTreeMap, BTreeSet};

use super::{
    BundleError, BundleMountOptions, DataStore, FretBundle, MountedBundle, NodeId, UiTree,
    VirtualAdapters, WriteTarget, rom, tree_error,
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
    reset: bool,
    reset_sessions: BTreeSet<NodeId>,
}

pub(crate) struct PreparedReload {
    candidate: MountedBundle,
    staging: UiTree,
    plan: ReloadPlan,
    events: Option<super::events::PreparedEvents>,
}

#[cfg(feature = "hot-reload")]
impl PreparedReload {
    pub(crate) fn impact(
        &self,
        old: &MountedBundle,
        old_span: impl Fn((u16, u32)) -> Option<crate::SourceSpan>,
        new_span: impl Fn((u16, u32)) -> Option<crate::SourceSpan>,
    ) -> crate::patch::PatchImpactReport {
        use crate::patch::{
            PatchImpactReport, ReloadDecision, ReloadResetReason, ReloadResources, ReloadSurvivor,
        };

        let mut next_by_old = vec![None; old.nodes.len()];
        for (next, &prior) in self.plan.previous.iter().enumerate() {
            if let Some(prior) = prior {
                next_by_old[prior] = Some((next, &self.candidate.nodes[next]));
            }
        }
        let route_reset = ReloadDecision::Reset(ReloadResetReason::RouteChanged);
        let old_events: BTreeSet<_> = old.event_sites.iter().map(|site| site.node).collect();
        let mut survivors: Vec<_> = old
            .nodes
            .iter()
            .zip(next_by_old)
            .enumerate()
            .map(|(index, (node, next))| {
                let instance = &old.instances[node.instance];
                let retained = next.map_or(ReloadDecision::Remove, |_| ReloadDecision::Preserve);
                let decision = if self.plan.reset_sessions.contains(&node.node) {
                    route_reset
                } else {
                    retained
                };
                let event_route = next
                    .filter(|(index_next, next)| {
                        old_events.contains(&index)
                            || self
                                .events
                                .as_ref()
                                .is_some_and(|events| events.has_route(*index_next))
                            || !old.same_writebacks(&self.candidate, node, next)
                    })
                    .map_or(decision, |_| route_reset);
                ReloadSurvivor {
                    previous: node.node,
                    current: next.map(|_| node.node),
                    site: old_span((instance.owner, node.record)).unwrap_or_default(),
                    current_site: next.and_then(|(_, next)| {
                        new_span((self.candidate.instances[next.instance].owner, next.record))
                    }),
                    evidence: old.node_reload_evidence(node),
                    decision,
                    resources: ReloadResources {
                        retained_state: retained,
                        editor: decision,
                        ime: decision,
                        focus: decision,
                        capture: decision,
                        host_children: retained,
                        presence: retained,
                        event_route,
                    },
                }
            })
            .collect();
        survivors.sort_unstable_by_key(|entry| entry.previous);
        PatchImpactReport {
            survivors,
            entering: Vec::new(),
        }
    }
}

#[cfg(feature = "hot-reload")]
impl MountedBundle {
    pub(crate) fn reload_evidence(
        &self,
    ) -> impl Iterator<Item = (NodeId, crate::patch::ReloadEvidence)> {
        self.nodes
            .iter()
            .map(|node| (node.node, self.node_reload_evidence(node)))
    }

    fn node_reload_evidence(&self, node: &super::Retained) -> crate::patch::ReloadEvidence {
        let instance = &self.instances[node.instance];
        let handle = self.rom.owners[&instance.owner]
            .records
            .get(node.record as usize)
            .and_then(|record| self.bundle.string(record.handle));
        crate::patch::ReloadEvidence {
            key: None,
            handle: handle.map(Into::into),
            instance: Some(crate::patch::InstanceId(instance.identity)),
            ordinal: handle.is_none().then_some(node.record as usize),
        }
    }
}

#[derive(Debug)]
pub(super) struct RowExit {
    root: NodeId,
    identity: u64,
    nodes: Vec<(u64, NodeId, bool)>,
}

pub(super) struct PriorState<'a> {
    mount: &'a MountedBundle,
    instances: BTreeMap<u64, Option<usize>>,
}

impl<'a> PriorState<'a> {
    pub(super) fn new(mount: &'a MountedBundle) -> Self {
        Self {
            mount,
            instances: unique_indices(mount.instances.iter().map(|instance| instance.identity)),
        }
    }

    fn slot(&self, next: &MountedBundle, owner: u16, slot: u16, old_owner: u16) -> Option<u16> {
        let (&(_, name, ty), _) = next
            .rom
            .survivors
            .iter()
            .find(|&(&(id, ..), &value)| id == owner && value == slot)?;
        let &old_slot = self.mount.rom.survivors.get(&(old_owner, name, ty))?;
        compatible_slot(
            self.mount,
            &next.bundle,
            &next.rom,
            old_owner,
            owner,
            old_slot,
            slot,
        )
        .then_some(old_slot)
    }

    pub(super) fn component_slot(
        &self,
        next: &MountedBundle,
        index: usize,
        slot: u16,
    ) -> Option<(usize, u16)> {
        let instance = &next.instances[index];
        let index = (*self.instances.get(&instance.identity)?)?;
        let previous = &self.mount.instances[index];
        Some((
            index,
            self.slot(next, instance.owner, slot, previous.owner)?,
        ))
    }

    pub(super) fn component_value<'s>(
        &'s self,
        next: &MountedBundle,
        store: &'s DataStore,
        index: usize,
        slot: u16,
    ) -> Option<&'s super::UiValue> {
        let (index, slot) = self.component_slot(next, index, slot)?;
        self.mount
            .event_state(store, index, slot)
            .or_else(|| self.mount.instances[index].values.get(&slot))
    }

    pub(super) fn backing_slot(
        &self,
        next: &MountedBundle,
        index: usize,
        slot: u16,
    ) -> Option<(usize, u16)> {
        let instance = &next.instances[index];
        let prior = (*self.instances.get(&instance.identity)?)?;
        let previous = &self.mount.instances[prior];
        let old_slot = compatible_backing(self.mount, previous.owner, next, instance.owner, slot)?;
        previous.channels.get(&old_slot).filter(|channel| {
            channel.target
                == WriteTarget::Backing {
                    instance: prior,
                    slot: old_slot,
                }
        })?;
        Some((prior, old_slot))
    }

    pub(super) fn backing_value<'s>(
        &'s self,
        next: &MountedBundle,
        store: &'s DataStore,
        index: usize,
        slot: u16,
    ) -> Option<&'s super::UiValue> {
        let (prior, slot) = self.backing_slot(next, index, slot)?;
        self.mount
            .backing_value(store, prior, slot)
            .or_else(|| self.mount.instances[prior].parameters.get(&slot))
    }

    pub(super) fn global_slot(&self, next: &MountedBundle, owner: u16, slot: u16) -> Option<u16> {
        self.mount
            .rom
            .globals
            .iter()
            .find_map(|&old| self.slot(next, owner, slot, old))
    }

    pub(super) fn seed_globals(&self, next: &mut MountedBundle, store: &DataStore) {
        for (&(owner, ..), &slot) in &next.rom.survivors {
            if next.rom.globals.contains(&owner)
                && let Some(value) = self
                    .global_slot(next, owner, slot)
                    .and_then(|slot| self.mount.global_value(store, slot))
            {
                next.globals.insert(slot, value.clone());
            }
        }
    }

    pub(super) fn mount(&self) -> &MountedBundle {
        self.mount
    }
}

impl MountedBundle {
    pub(super) fn reap_row_exits(&mut self, tree: &mut UiTree, store: &mut DataStore) {
        self.row_exits.retain(|exit| {
            if tree.animation_running(exit.root) {
                true
            } else {
                retire_subtree(tree, store, exit.root);
                false
            }
        });
    }

    pub(crate) fn prepare_structure(
        &self,
        tree: &mut UiTree,
        store: &mut DataStore,
        adapters: Option<&VirtualAdapters>,
        environment: Option<crate::SurfaceEnvironment>,
        reset: bool,
    ) -> Result<Option<Box<PreparedReload>>, BundleError> {
        let adapters = adapters.unwrap_or(&self.virtual_adapters);
        if !reset
            && self
                .loop_revisions
                .iter()
                .all(|(&path, &revision)| store.revision(path) == revision)
            && self.virtual_revisions.iter().all(|(adapter, &revision)| {
                adapters.get(adapter).map(super::adapter_revision) == revision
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
            return Ok(None);
        }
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
        let options = BundleMountOptions {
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
            environment: environment.or(self.environment),
            input_roles: &self.input_roles,
            presentation_seat: self.presentation_seat,
            virtual_adapters: Some(adapters),
            textures: &self
                .textures
                .iter()
                .map(|(&digest, &texture)| (digest, texture))
                .collect::<Vec<_>>(),
            materials: &self
                .bus
                .material_bindings
                .values()
                .cloned()
                .collect::<Vec<_>>(),
            profile: self.profile,
            capture_properties: self.capture_properties,
            ..Default::default()
        };
        self.prepare_reconciliation(
            &self.bundle,
            &self.entry.name,
            tree,
            store,
            options,
            false,
            reset,
        )
        .map(Some)
    }

    /// Admits a replacement App image before reconciling its retained nodes.
    /// Compatible state slots and node identities survive the reload, and active
    /// Mods are re-admitted in their original order against the replacement.
    pub fn reload(
        &mut self,
        bundle: &FretBundle,
        entry: &str,
        tree: &mut UiTree,
        store: &mut DataStore,
        options: BundleMountOptions<'_>,
    ) -> Result<(), BundleError> {
        let prepared = self.prepare_replacement(bundle, entry, tree, store, options)?;
        self.publish_reconciliation(*prepared, tree, store)
    }

    pub(crate) fn prepare_replacement(
        &self,
        bundle: &FretBundle,
        entry: &str,
        tree: &mut UiTree,
        store: &mut DataStore,
        options: BundleMountOptions<'_>,
    ) -> Result<Box<PreparedReload>, BundleError> {
        self.prepare_reconciliation(bundle, entry, tree, store, options, true, false)
    }

    #[allow(clippy::too_many_arguments)]
    fn prepare_reconciliation(
        &self,
        bundle: &FretBundle,
        entry: &str,
        tree: &mut UiTree,
        store: &mut DataStore,
        options: BundleMountOptions<'_>,
        replacement: bool,
        reset: bool,
    ) -> Result<Box<PreparedReload>, BundleError> {
        self.check_owner(tree, store)?;
        let checkpoint = store.action_interner().checkpoint();
        let prepared = self
            .prepare_reload(bundle, entry, store, options, tree, reset)
            .and_then(|(candidate, staging)| {
                let mut plan = self.plan_reload(&candidate, &staging, tree, store, replacement)?;
                plan.reset = reset;
                let events = candidate.prepare_events(tree, store)?;
                Ok(Box::new(PreparedReload {
                    candidate,
                    staging,
                    plan,
                    events,
                }))
            });
        if prepared.is_err() {
            store.action_interner_mut().rollback(checkpoint);
        }
        prepared
    }

    pub(super) fn publish_reconciliation(
        &mut self,
        prepared: PreparedReload,
        tree: &mut UiTree,
        store: &mut DataStore,
    ) -> Result<(), BundleError> {
        self.commit_reload(prepared, tree, store)
    }

    fn prepare_reload(
        &self,
        bundle: &FretBundle,
        entry: &str,
        store: &mut DataStore,
        mut options: BundleMountOptions<'_>,
        tree: &UiTree,
        reset: bool,
    ) -> Result<(Self, UiTree), BundleError> {
        options.parent = None;
        let mut staging = UiTree::new();
        let mut candidate = bundle.mount_candidate(
            entry,
            &mut staging,
            store,
            options,
            (!reset).then_some(self),
        )?;
        for (&seat, &generation) in &self.seat_generations {
            if let Some(next) = candidate.seat_generations.get_mut(&seat) {
                *next = generation;
            }
        }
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

    fn plan_reload(
        &self,
        candidate: &Self,
        staging: &UiTree,
        tree: &mut UiTree,
        store: &DataStore,
        replacement: bool,
    ) -> Result<ReloadPlan, BundleError> {
        let mut reset_sessions = BTreeSet::new();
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
            if !replacement
                && tree.animation_running(exit.root)
                && new_indices.get(&exit.identity).is_some_and(Option::is_some)
            {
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
                            let live = if old.material {
                                &old.defaults.kind
                            } else {
                                live
                            };
                            let kind = if node.material {
                                &node.defaults.kind
                            } else {
                                kind
                            };
                            matches!(node.tag.as_str(), "image" | "icon")
                                || std::mem::discriminant(live) == std::mem::discriminant(kind)
                        })
                });
            let retained_scope = prior.filter(|&index| self.nodes[index].theme_scope.is_some());
            let keep_scope = retained_scope.is_some() && node.theme_scope.is_some() && same_schemas;
            if let Some(index) = prior {
                reopening.remove(&next);
                let old = &self.nodes[index];
                retained.insert(old.node);
                if let Some(edit) = tree.text_edit(old.node)
                    && (!self.same_writebacks(candidate, old, node)
                        || edit.config()
                            != staging
                                .text_edit(node.node)
                                .and_then(fret_core::text::TextEditState::config))
                {
                    reset_sessions.insert(old.node);
                }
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
            reset: false,
            reset_sessions,
        })
    }

    fn commit_reload(
        &mut self,
        PreparedReload {
            mut candidate,
            staging,
            plan,
            events,
        }: PreparedReload,
        tree: &mut UiTree,
        store: &mut DataStore,
    ) -> Result<(), BundleError> {
        let mut ids = BTreeMap::new();
        candidate.root = self.root;
        candidate.tree = self.tree;
        candidate.lifetime = self.lifetime.clone();
        let schema_mask = theme_schemas(&candidate);
        self.release_preview_paint(tree);
        let reset_sessions = plan.reset_sessions;
        if plan.reset {
            for node in &self.nodes {
                tree.reset_interactive_state(node.node);
            }
        }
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
                if !plan.reset
                    && !reset_sessions.contains(&old.node)
                    && old.input_role == node.input_role
                    && let Some(observation) = self.focus_observations.remove(&old.node)
                {
                    candidate.focus_observations.insert(node.node, observation);
                }
                #[cfg(feature = "source")]
                if old.part_name != node.part_name || old.part != node.part {
                    candidate.changed_parts.insert(node.node);
                }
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
            // Reopening reuses the snapshot's kind, even when the staged
            // material no longer resolves. Clear that projection during publish.
            node.material = matches!(node.defaults.kind, super::NodeKind::Box)
                && matches!(tree.kind(node.node), Some(super::NodeKind::Custom { .. }));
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
        candidate.control_properties = std::mem::take(&mut self.control_properties);
        candidate.control_properties.retain(|id, properties| {
            for property in properties {
                property.active = false;
            }
            managed.contains(id)
        });
        candidate.properties.retain(|id, _| managed.contains(id));
        candidate.inspected_node = self
            .inspected_node
            .filter(|id| managed.contains(&id.node) && id.is_live_in(tree));
        candidate.pseudo_previews = std::mem::take(&mut self.pseudo_previews);
        candidate
            .pseudo_previews
            .retain(|id, (occupant, _)| managed.contains(id) && occupant.is_live_in(tree));
        candidate.portal_seats = std::mem::take(&mut self.portal_seats);
        candidate.portal_seats.retain(|id, _| managed.contains(id));
        candidate.retired_portals = std::mem::take(&mut self.retired_portals);
        candidate.retired_portals.retain(|id| managed.contains(id));
        #[cfg(feature = "source")]
        candidate.changed_properties.clear();
        self.clear_event_routes(tree, store);
        let previous = std::mem::replace(self, candidate);
        self.refresh_values(tree, store)?;
        self.update_choreography(tree, store, true)?;
        self.publish_nodes(tree, store)?;
        self.install_shortcuts(tree, store)?;
        self.install_layout_scopes(tree, store)?;
        self.activate_events(tree, store, events, Some(&previous), plan.reset);
        previous.retire_events(store);
        self.bind_structure_reads(store);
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
        if plan.reset {
            self.reset_sessions
                .extend(self.nodes.iter().map(|node| node.node));
        } else {
            self.reset_sessions.extend(reset_sessions);
        }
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
        let left = self.instances.get(old_instance);
        let right = next.instances.get(new_instance);
        let same_instance = left
            .zip(right)
            .filter(|(left, right)| left.identity == right.identity);
        match old {
            WriteTarget::State { .. } => {
                self.rom
                    .survivors
                    .iter()
                    .any(|(&(owner, name, ty), &slot)| {
                        let global = self.rom.globals.contains(&owner);
                        (global || same_instance.is_some_and(|(left, _)| owner == left.owner))
                            && slot == old_slot
                            && next
                                .rom
                                .survivors
                                .iter()
                                .any(|(&(callee, key, tag), &target)| {
                                    (if global {
                                        next.rom.globals.contains(&callee)
                                    } else {
                                        right.is_some_and(|right| callee == right.owner)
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
            WriteTarget::Backing { .. } => same_instance.is_some_and(|(left, right)| {
                compatible_backing(self, left.owner, next, right.owner, new_slot) == Some(old_slot)
            }),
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

fn compatible_backing(
    old: &MountedBundle,
    old_owner: u16,
    new: &MountedBundle,
    new_owner: u16,
    new_slot: u16,
) -> Option<u16> {
    let (_, name, default, mode) =
        super::build::parameters(&new.bundle, new.rom.owners.get(&new_owner)?)
            .ok()?
            .into_iter()
            .find(|&(slot, ..)| slot == new_slot)?;
    let (slot, _, previous, old_mode) =
        super::build::parameters(&old.bundle, old.rom.owners.get(&old_owner)?)
            .ok()?
            .into_iter()
            .find(|&(_, old_name, ..)| old_name == name)?;
    let old_ty = old.bundle.dag(previous?.dag)?.result_ty;
    let new_ty = new.bundle.dag(default?.dag)?.result_ty;
    (mode != 0 && mode == old_mode && same_type(&old.bundle, old_ty, &new.bundle, new_ty))
        .then_some(slot)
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

fn theme_schemas(mount: &MountedBundle) -> [u64; 4] {
    let mut mask = [0; 4];
    for theme in mount.pools.themes.values() {
        let schema = usize::from(theme.schema);
        mask[schema / 64] |= 1 << (schema % 64);
    }
    mask
}

fn compatible_slot(
    prior: &MountedBundle,
    next: &FretBundle,
    rom: &rom::Templates,
    old_owner: u16,
    owner: u16,
    old_slot: u16,
    slot: u16,
) -> bool {
    let slot_type = |bundle: &FretBundle, owner: &rom::Owner, slot| {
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

fn same_type(old: &FretBundle, old_ty: u16, new: &FretBundle, new_ty: u16) -> bool {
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
