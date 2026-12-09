//! Cold candidate admission and retained survivor reconciliation.

use std::collections::{BTreeMap, BTreeSet};

use super::{
    DataStore, MountedOmegaBundle, NodeId, OmegaBundle, OmegaLoadError, OmegaMountOptions, UiTree,
    rom, tree_error,
};

impl MountedOmegaBundle {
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
        let prepared = self.prepare_reload(bundle, entry, store, options, tree);
        let (candidate, staging) = match prepared {
            Ok(prepared) => prepared,
            Err(error) => {
                store.action_interner_mut().rollback(checkpoint);
                return Err(error);
            }
        };
        self.commit_reload(candidate, &staging, tree, store)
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
        let mut candidate = bundle.mount(entry, &mut staging, store, options)?;
        self.restore_state(&mut candidate);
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
        for (layer, (staged, prior)) in candidate.mods.iter_mut().zip(prior_ids) {
            if layer.id != staged {
                return Err(rom::INVALID.into());
            }
            layer.id = prior;
        }
        Ok((candidate, staging))
    }

    fn restore_state(&self, candidate: &mut Self) {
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
                    && let Some(value) = previous.values.get(&old_slot)
                {
                    instance.values.insert(slot, value.clone());
                }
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
                    && let Some(value) = self.globals.get(&old_slot)
                {
                    candidate.globals.insert(slot, value.clone());
                    break;
                }
            }
        }
    }

    fn commit_reload(
        &mut self,
        mut candidate: Self,
        staging: &UiTree,
        tree: &mut UiTree,
        store: &DataStore,
    ) -> Result<(), OmegaLoadError> {
        let old_indices = unique_indices(self.nodes.iter().map(|node| node.identity));
        let new_indices = unique_indices(candidate.nodes.iter().map(|node| node.identity));
        let same_schemas = theme_schemas(self) == theme_schemas(&candidate);
        let mut retained = BTreeMap::new();
        let mut ids = BTreeMap::new();
        candidate.root = self.root;
        candidate.tree = self.tree;
        let schema_mask = theme_schemas(&candidate);

        for node in &mut candidate.nodes {
            let staged_node = node.node;
            let kind = staging.kind(staged_node).ok_or(rom::INVALID)?;
            let previous = old_indices
                .get(&node.identity)
                .copied()
                .flatten()
                .filter(|_| new_indices.get(&node.identity).is_some_and(Option::is_some))
                .filter(|&index| {
                    let old = &self.nodes[index];
                    !tree.is_exiting_snapshot(old.node)
                        && old.tag == node.tag
                        && old.secret == node.secret
                        && old.theme_scope.is_some() == node.theme_scope.is_some()
                        && (node.theme_scope.is_none() || same_schemas)
                        && tree.kind(old.node).is_some_and(|old| {
                            std::mem::discriminant(old) == std::mem::discriminant(kind)
                        })
                });
            if let Some(index) = previous {
                let old = &self.nodes[index];
                node.node = old.node;
                node.theme_scope = old.theme_scope;
                node.themes.clone_from(&old.themes);
                node.theme_context = old.theme_context;
                retained.insert(old.node, index);
                if tree.portal_host(old.node).is_some() {
                    tree.unregister_layer(old.node);
                }
                tree.set_container_query_scope(old.node, None)
                    .map_err(tree_error)?;
            } else {
                node.node = tree.spawn(kind.clone(), node.base.clone());
            }
            tree.node_mut(node.node)
                .map_err(tree_error)?
                .set_semantics(node.semantics.clone())
                .map_err(tree_error)?;
            tree.set_write_bindings(node.node, &node.writebacks);
            ids.insert(staged_node, node.node);
        }

        let mut order: BTreeMap<NodeId, Vec<NodeId>> = BTreeMap::new();
        for index in 0..candidate.nodes.len() {
            let parent = candidate.nodes[index]
                .parent
                .map_or(candidate.root, |index| candidate.nodes[index].node);
            let node = &mut candidate.nodes[index];
            tree.append_child(parent, node.node).map_err(tree_error)?;
            order.entry(parent).or_default().push(node.node);
            if node.theme_scope.is_some() && !retained.contains_key(&node.node) {
                node.theme_scope = Some(
                    tree.mount_theme_scope(node.node, super::ThemeContextId(0), schema_mask)
                        .ok_or(rom::QUOTA)?,
                );
                node.themes.clear();
                node.theme_context = 0;
            }
        }
        for old in &self.nodes {
            if !retained.contains_key(&old.node) {
                let _ = tree.remove_subtree(old.node);
            }
        }
        let managed: BTreeSet<_> = ids.values().copied().collect();
        for (parent, mut children) in order {
            children.extend(
                tree.children(parent)
                    .iter()
                    .copied()
                    .filter(|id| !managed.contains(id)),
            );
            tree.reorder_children(parent, &children)
                .map_err(tree_error)?;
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
        for node in &mut candidate.nodes {
            let old = retained
                .get(&node.node)
                .map(|&index| &mut self.nodes[index]);
            node.exiting = false;
            node.visible = old.as_ref().is_some_and(|old| old.visible);
            node.transform = old.as_ref().is_some_and(|old| old.transform);
            node.gradient = old.as_ref().is_some_and(|old| old.gradient);
            node.motion = old.and_then(|old| old.motion.take());
        }
        *self = candidate;
        self.refresh(tree, store)?;
        self.install_layout_scopes(tree, store)
    }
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
