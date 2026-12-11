//! Admission and publication of fixed-topology App rows.

use std::{collections::BTreeMap, fmt, iter::successors};

use fret_core::{
    Direction, NodeId, NodeKind, UiTree, semantics::SemanticsFlags, text::TextContent,
};
use fret_loader::{TAINT_PUBLIC, blake3_64};
use smallvec::SmallVec;
use smol_str::SmolStr;

use crate::{DataStore, PathId, UiValue, patch::VirtualRowPoolError, store::MountToken};

use super::{
    BundleError, BundleMountOptions, FretBundle, MountedBundle, PreparedReload, WriteTarget,
    events, mount_error, reload::theme_schemas, rom, tree_error, vm,
};

pub(crate) struct RowSeed<'a> {
    names: &'a [SmolStr],
    values: &'a [UiValue],
    fallback: Option<(usize, &'a UiValue)>,
    defaults: SmallVec<[(SmolStr, UiValue); 4]>,
    pub(crate) used_fallback: bool,
    pub(crate) rejection: Option<VirtualRowPoolError>,
}

impl<'a> RowSeed<'a> {
    pub(crate) fn new(
        names: &'a [SmolStr],
        values: &'a [UiValue],
        fallback: Option<(usize, &'a UiValue)>,
    ) -> Self {
        Self {
            names,
            values,
            fallback,
            defaults: SmallVec::new(),
            used_fallback: false,
            rejection: None,
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.names.is_empty()
    }

    pub(super) fn apply(
        &mut self,
        mount: &mut MountedBundle,
        instance: usize,
    ) -> Result<(), BundleError> {
        let mut writes = SmallVec::<[(bool, u16, &UiValue); 4]>::new();
        for (index, (name, value)) in self.names.iter().zip(self.values).enumerate() {
            let state = mount
                .row_field(instance, name)
                .and_then(|(global, slot, ty)| {
                    let values = if global {
                        &mount.globals
                    } else {
                        &mount.instances[instance].values
                    };
                    Some((global, slot, ty, values.get(&slot)?))
                });
            let Some((global, slot, ty, default)) = state else {
                return Err(self.reject(VirtualRowPoolError::UnknownField(name.clone())));
            };
            let value = if mount.accepts_row_value(ty, value) {
                value
            } else if let Some((field, alternate)) = self.fallback
                && field == index
                && mount.accepts_row_value(ty, alternate)
            {
                self.used_fallback = true;
                alternate
            } else {
                return Err(self.reject(VirtualRowPoolError::InvalidValue(name.clone())));
            };
            self.defaults.push((name.clone(), default.clone()));
            writes.push((global, slot, value));
        }
        for (global, slot, value) in writes {
            let values = if global {
                &mut mount.globals
            } else {
                &mut mount.instances[instance].values
            };
            values.insert(slot, value.clone());
        }
        Ok(())
    }

    fn reject(&mut self, error: VirtualRowPoolError) -> BundleError {
        self.rejection = Some(error);
        mount_error("E410", "invalid row field")
    }
}

pub(crate) struct PreparedRowMount {
    mount: MountedBundle,
    staging: UiTree,
    events: Option<events::PreparedEvents>,
    defaults: SmallVec<[(SmolStr, UiValue); 4]>,
}

#[derive(Clone, Copy, PartialEq)]
pub(super) struct RowProjection {
    privacy: u64,
    direction: Direction,
    reduced_motion: bool,
    environment: Option<crate::SurfaceEnvironment>,
}

impl RowProjection {
    fn capture(
        tree: &UiTree,
        store: &DataStore,
        environment: Option<crate::SurfaceEnvironment>,
    ) -> Self {
        Self {
            privacy: store.privacy_generation(),
            direction: tree.root_direction(),
            reduced_motion: tree.reduced_motion(),
            environment,
        }
    }
}

impl fmt::Debug for PreparedRowMount {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PreparedRowMount")
            .field("nodes", &self.mount.nodes.len())
            .finish_non_exhaustive()
    }
}

pub(crate) struct PublishedRowMount {
    pub(crate) mount: MountedBundle,
    pub(crate) fields: Box<[PathId]>,
    pub(crate) defaults: Box<[(PathId, UiValue)]>,
}

impl FretBundle {
    pub(crate) fn prepare_row_mount(
        &self,
        entry: &str,
        (tree, store, surface): (&UiTree, &mut DataStore, NodeId),
        options: BundleMountOptions<'_>,
        direction: Direction,
        seed: &mut RowSeed<'_>,
    ) -> Result<PreparedRowMount, BundleError> {
        let mut staging = UiTree::new();
        staging.set_root_language(direction, tree.root_locale().map(SmolStr::new));
        let mut mount = self.mount_candidate_with_state(
            entry,
            (&mut staging, store),
            options,
            None,
            Some(seed),
        )?;
        if mount.has_structure {
            return Err(seed.reject(VirtualRowPoolError::DynamicTemplate));
        }
        mount.sandbox_surface = Some(surface);
        mount.prepare_sandbox_gpu(
            None,
            tree,
            store,
            mount.sandbox_presentation_surface(tree),
            Default::default(),
        )?;
        let events = mount.prepare_events(tree, store)?;
        Ok(PreparedRowMount {
            mount,
            staging,
            events,
            defaults: std::mem::take(&mut seed.defaults),
        })
    }
}

impl PreparedRowMount {
    pub(crate) fn theme_scopes(&self) -> usize {
        self.mount
            .nodes
            .iter()
            .filter(|node| node.theme_scope.is_some())
            .count()
    }

    pub(crate) fn parent_overlays(&self) -> usize {
        if self.mount.sandbox.is_some() {
            return 0;
        }
        self.staging.layers().paint_order().count()
    }

    pub(crate) fn parts(&self) -> impl Iterator<Item = (usize, &str)> {
        self.mount
            .nodes
            .iter()
            .enumerate()
            .filter_map(|(index, node)| Some((index, node.part_name.as_deref()?)))
    }

    pub(crate) fn contains_part(&self, outer: usize, inner: usize) -> bool {
        successors(Some(inner), |&node| self.mount.nodes[node].parent).any(|node| node == outer)
    }

    pub(crate) fn is_unbound_text(&self, part: usize) -> bool {
        let node = &self.mount.nodes[part];
        matches!(
            self.staging.text_content(node.node),
            Some(TextContent::Plain(_))
        ) && !node.secret
            && !self
                .staging
                .semantic_flags(node.node)
                .contains(SemanticsFlags::SECRET)
            && !node.writebacks.iter().any(|(name, _)| name == "value")
    }

    pub(crate) fn publish(
        self,
        tree: &mut UiTree,
        store: &mut DataStore,
        (parent, token): (NodeId, MountToken),
        active: bool,
    ) -> Result<PublishedRowMount, BundleError> {
        let Self {
            mut mount,
            staging,
            events,
            defaults,
        } = self;
        mount.tree = tree.id();
        mount.root = tree.spawn(
            NodeKind::Box,
            staging.style(mount.root).ok_or(rom::INVALID)?,
        );
        let result = (|| {
            tree.append_child(parent, mount.root).map_err(tree_error)?;
            mount.install_sandbox_scope(tree)?;
            mount.publish_row_nodes(&staging, tree, store)?;
            if active {
                mount.update_choreography(tree, store, None)?;
            }
            mount.activate_events(tree, store, events, None, false);
            mount.bind_structure_reads(store);
            mount.bind_invalidation(tree, store);
            if active {
                mount.observe_focus_requests(tree, store);
            }
            mount.publish_motion_faults(store);
            let mut fields = Vec::with_capacity(defaults.len());
            let mut reset = mount.bind_row_scope(tree, store, token).into_vec();
            for (name, default) in defaults {
                let path = mount.state_path(None, &name).ok_or(rom::INVALID)?;
                let index = reset
                    .binary_search_by_key(&path.0, |(path, _)| path.0)
                    .map_err(|_| rom::INVALID)?;
                fields.push(path);
                reset[index].1 = default;
            }
            mount.publish_sandbox_gpu(None, store, mount.sandbox_presentation_surface(tree));
            mount.record_row_projection(tree, store);
            Ok((fields.into_boxed_slice(), reset.into_boxed_slice()))
        })();
        match result {
            Ok((fields, defaults)) => Ok(PublishedRowMount {
                mount,
                fields,
                defaults,
            }),
            Err(error) => {
                let _ = mount.unmount(tree, store);
                Err(error)
            }
        }
    }
}

impl MountedBundle {
    pub(crate) fn row_has_pending_projection(
        &self,
        tree: &UiTree,
        store: &DataStore,
        environment: Option<crate::SurfaceEnvironment>,
    ) -> bool {
        self.row_projection != Some(RowProjection::capture(tree, store, environment))
            || self
                .invalidation
                .as_ref()
                .is_none_or(|dirty| dirty.has_pending_values(store))
            || !self.portal_sites.is_empty()
            || !self.mods.is_empty()
            || !self.choreography.is_empty()
            || self.nodes.iter().any(|node| {
                tree.kind(node.node).is_none()
                    || !node.visual_sources.is_empty()
                    || node.motion.is_some()
                    || node.props.iter().any(|prop| {
                        self.bundle.string(prop.binding.name) == Some("@focus:request")
                            || prop.guards.iter().any(|guard| {
                                self.bundle.dag(guard.dag).is_some_and(|dag| {
                                    dag.sources().any(|source| {
                                        source.opcode == fret_loader::OP_LOAD_PSEUDO_STATE
                                    })
                                })
                            })
                    })
            })
    }

    fn record_row_projection(&mut self, tree: &UiTree, store: &DataStore) {
        self.row_projection = Some(RowProjection::capture(tree, store, self.environment));
    }
    pub(crate) fn stage_row_retirement(&self, tree: &UiTree, store: &mut DataStore) {
        if let Some(lease) = &self.sandbox_gpu_lease {
            store.stage_gpu_reservation(
                lease.token,
                self.sandbox_presentation_surface(tree),
                Default::default(),
            );
        }
    }

    fn publish_row_nodes(
        &mut self,
        staging: &UiTree,
        tree: &mut UiTree,
        store: &DataStore,
    ) -> Result<(), BundleError> {
        let mut ids = BTreeMap::new();
        let schemas = theme_schemas(self);
        for index in 0..self.nodes.len() {
            let parent = self.nodes[index]
                .parent
                .map_or(self.root, |index| self.nodes[index].node);
            let node = &mut self.nodes[index];
            let staged = node.node;
            node.node = tree.spawn(node.defaults.kind.clone(), node.defaults.style.clone());
            tree.append_child(parent, node.node).map_err(tree_error)?;
            if let Some(key) = staging.key(staged) {
                tree.node_mut(node.node)
                    .map_err(tree_error)?
                    .set_key(key)
                    .map_err(tree_error)?;
            }
            if node.defaults.semantics.is_some() {
                tree.node_mut(node.node)
                    .map_err(tree_error)?
                    .set_semantics(node.defaults.semantics.clone())
                    .map_err(tree_error)?;
            }
            if node.theme_scope.is_some() {
                node.theme_scope = Some(
                    tree.mount_theme_scope(node.node, super::ThemeContextId(0), schemas)
                        .ok_or(rom::QUOTA)?,
                );
                node.themes.clear();
                node.theme_context = 0;
            }
            node.visible = false;
            node.exiting = false;
            node.transform = false;
            node.gradient = false;
            node.material = false;
            node.text_reveal_mask = 0;
            node.media_mask = 0;
            node.motion = None;
            ids.insert(staged, node.node);
        }
        for instance in &mut self.instances {
            for id in instance.handles.values_mut() {
                *id = *ids.get(id).ok_or(rom::INVALID)?;
            }
        }
        self.drag.clear();
        self.properties.clear();
        self.computed_styles.clear();
        self.control_properties.clear();
        self.portal_seats.clear();
        self.clear_control_nodes();
        self.reindex_nodes();
        self.refresh(tree, store)?;
        self.install_shortcuts(tree, store)?;
        self.link_choreography(tree, store)?;
        self.install_layout_scopes(tree, store, None)
    }

    pub(crate) fn row_theme_names(&self, container: NodeId) -> SmallVec<[SmolStr; 4]> {
        let nearest = self.node_index(container);
        let mut scopes: SmallVec<[_; 4]> =
            successors(nearest, |&index| self.nodes[index].theme_parent).collect();
        scopes.reverse();
        self.inherited_row_themes
            .iter()
            .copied()
            .chain(
                scopes
                    .into_iter()
                    .flat_map(|index| self.nodes[index].themes.iter().copied()),
            )
            .filter_map(|name| self.pools.themes.get(&name))
            .filter_map(|theme| self.bundle.string(theme.name))
            .map(SmolStr::new)
            .collect()
    }

    fn row_states(&self, owner: u16) -> impl Iterator<Item = (&str, u16, u16)> + '_ {
        self.rom
            .owners
            .get(&owner)
            .into_iter()
            .flat_map(|owner| {
                owner
                    .records
                    .iter()
                    .filter(|record| record.tag == rom::STATE)
                    .flat_map(move |record| {
                        owner
                            .refs(record)
                            .map(move |binding| (owner, record, binding))
                    })
            })
            .filter_map(|(owner, record, binding)| {
                let ty = owner.state_type(&self.bundle, record, binding)?;
                if self.bundle.taint(ty) != Some(TAINT_PUBLIC) {
                    return None;
                }
                Some((self.bundle.string(binding.name)?, binding.slot?, ty))
            })
    }

    fn row_field(&self, instance: usize, name: &str) -> Option<(bool, u16, u16)> {
        let frame = self.instances.get(instance)?;
        self.row_states(frame.owner)
            .map(|(field, slot, ty)| (false, field, slot, ty))
            .chain(self.rom.globals.iter().flat_map(|&owner| {
                self.row_states(owner)
                    .map(|(field, slot, ty)| (true, field, slot, ty))
            }))
            .find_map(|(global, field, slot, ty)| (field == name).then_some((global, slot, ty)))
    }

    fn accepts_row_value(&self, ty: u16, value: &UiValue) -> bool {
        vm::accepts_ui(
            &self.bundle,
            &events::RecordFields(&self.record_fields),
            ty,
            value,
        )
    }

    pub(crate) fn accepts_row_field(&self, name: &str, value: &UiValue) -> bool {
        self.row_field(0, name)
            .is_some_and(|(_, _, ty)| self.accepts_row_value(ty, value))
    }

    pub(crate) fn accepts_row_write(&self, path: PathId, value: &UiValue) -> bool {
        self.instances
            .iter()
            .enumerate()
            .filter(|(index, instance)| *index == instance.state_scope)
            .flat_map(|(instance, frame)| {
                self.row_states(frame.owner)
                    .map(move |(_, slot, ty)| (WriteTarget::State { instance, slot }, ty))
            })
            .chain(self.rom.globals.iter().flat_map(|&owner| {
                self.row_states(owner)
                    .map(|(_, slot, ty)| (WriteTarget::State { instance: 0, slot }, ty))
            }))
            .find_map(|(target, ty)| {
                (self.diagnostic_target_path(target) == Some(path)).then_some(ty)
            })
            .is_none_or(|ty| self.accepts_row_value(ty, value))
    }

    pub(crate) fn row_root_locals(&self) -> impl Iterator<Item = (&str, PathId)> {
        self.instances
            .first()
            .into_iter()
            .flat_map(|instance| self.row_states(instance.owner))
            .filter_map(|(name, slot, _)| {
                let path = self.diagnostic_target_path(WriteTarget::State { instance: 0, slot })?;
                Some((name, path))
            })
    }

    pub(crate) fn bind_row_scope(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        token: MountToken,
    ) -> Box<[(PathId, UiValue)]> {
        self.bind_event_input(tree, store, token);
        self.event_scope
            .as_ref()
            .and_then(|scope| store.pool_defaults(scope.token()))
            .unwrap_or_default()
    }

    pub(crate) fn prepare_row_reload(
        &self,
        bundle: &FretBundle,
        entry: &str,
        (tree, store): (&mut UiTree, &mut DataStore),
        options: BundleMountOptions<'_>,
        replacement: bool,
    ) -> Result<Box<PreparedReload>, BundleError> {
        self.prepare_reconciliation(
            bundle,
            entry,
            (tree, store),
            options,
            super::BundleReconcile {
                replacement,
                ..Default::default()
            },
        )
    }

    pub(crate) fn row_reload_compatible(&self, prepared: &PreparedReload) -> bool {
        let candidate = prepared.candidate();
        !candidate.has_structure
            && prepared.retains_all_nodes(self.nodes.len())
            && self.nodes.iter().zip(&candidate.nodes).all(|(old, new)| {
                old.identity == new.identity
                    && old.parent == new.parent
                    && old.part_name == new.part_name
                    && old.self_part == new.self_part
                    && old.host_slot == new.host_slot
            })
    }

    pub(crate) fn suspend_row(&mut self, tree: &mut UiTree, store: &mut DataStore) {
        self.row_projection = None;
        self.clear_event_routes(tree, store);
        tree.uninstall_keymap(self.root);
        for node in &self.nodes {
            tree.set_write_bindings(node.node, &[]);
            store.cancel_focus_request(self.tree, node.node);
        }
        for &index in &self.portal_sites {
            let _ = tree.close_layer(self.nodes[index].node);
        }
        self.focus_observations.clear();
        self.portal_seats.clear();
        self.retired_portals.clear();
        self.forget_choreography(store);
    }

    pub(crate) fn rebase_row_effects(&mut self, tree: &mut UiTree) {
        let owner = std::sync::Arc::downgrade(&self.lifetime);
        for (&node, config) in &self.drag {
            config.renew_source(tree, node, owner.clone());
        }
    }

    pub(crate) fn update_row(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        prepared: Option<Box<PreparedReload>>,
        environment: Option<crate::SurfaceEnvironment>,
    ) -> Result<(), BundleError> {
        self.environment = environment;
        if let Some(prepared) = prepared {
            self.publish_reconciliation(*prepared, tree, store)?;
        } else {
            self.refresh_dirty(tree, store)?;
            self.refresh_portals(tree, store)?;
            self.observe_focus_requests(tree, store);
            self.publish_motion_faults(store);
        }
        self.record_row_projection(tree, store);
        Ok(())
    }
}

pub(crate) fn theme_hashes(
    themes: impl IntoIterator<Item = impl AsRef<str>>,
) -> SmallVec<[u64; 4]> {
    themes
        .into_iter()
        .map(|name| blake3_64(name.as_ref().as_bytes()))
        .collect()
}
