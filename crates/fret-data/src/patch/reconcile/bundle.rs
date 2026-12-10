use super::*;
use crate::runtime::{BundleError, BundleMountOptions, FretBundle, MountedBundle};
use fret_loader::{EntryPortDesc, EntryPortKind, blake3_64};

impl MountedBlueprint {
    pub(super) fn mount_bundle(
        &mut self,
        bundle: &FretBundle,
        initial: InitialMount,
        tree: &mut UiTree,
        store: &mut DataStore,
    ) -> Result<()> {
        let InitialMount { environment, input } = initial;
        let environment =
            environment.or_else(|| store.surface_environment(self.tree, self.surface));
        let roles = input
            .as_ref()
            .map_or(&[][..], |(_, roles)| roles.as_slice());
        let seat = input.as_ref().map_or(SeatId::PRIMARY, |(seat, _)| *seat);
        let capture_properties = store
            .mount_changes(self.token)
            .is_some_and(|changes| changes.track_changes);
        let mounted = tree.defer_observer_invalidations(|tree| {
            let mut mounted = with_options(
                &self.program,
                store,
                BundleMountOptions {
                    environment,
                    input_roles: roles,
                    presentation_seat: seat,
                    virtual_adapters: Some(&self.virtual_adapters),
                    capture_properties,
                    ..Default::default()
                },
                |store, options| {
                    store.with_event_action_checkpoint(|store| {
                        bundle
                            .mount(&self.template, tree, store, options)
                            .map_err(|error| {
                                self.bundle_runtime_error(self.source(), &error).into()
                            })
                    })
                },
            )?;
            self.root = mounted.root();
            store.set_mount_root(self.token, self.root);
            store.watch(self.token, mounted.structural_paths().collect());
            if self.surface == NodeId::default() {
                self.surface = self.root;
                store.publish_mount_surface(self.tree, self.token, self.root);
                if let Some(environment) = environment {
                    store.set_surface_environment(tree, self.root, environment);
                }
            }
            if let Some((seat, roles)) = &input {
                store.register_mount_input(tree, self.token, self.surface, *seat, roles);
            }
            mounted.bind_event_input(tree, store, self.token);
            mounted.changed_properties.clear();
            tree.set_command_scope_owner(self.root, Arc::downgrade(&self.lifetime));
            self.mounted_bundle = Some(mounted);
            self.track_bundle_nodes(store);
            Ok::<_, crate::sandbox::ValidationIssue>(())
        });
        tree.flush_observer_invalidations();
        mounted.map_err(Into::into)
    }

    pub(super) fn reload_bundle(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        replacement: &CompiledModule,
    ) -> Checked<()> {
        let same_image = self
            .program
            .source
            .compilation
            .as_ref()
            .zip(replacement.source.compilation.as_ref())
            .is_some_and(|(prior, next)| prior.bytes == next.bytes);
        if same_image {
            if let Some(mount) = &self.mounted_bundle {
                mount.retire_positional_drags(tree);
            }
            return Ok(());
        }

        let surface = store
            .mount_presentation_surface(self.token)
            .unwrap_or(self.surface);
        let environment = store.surface_environment(self.tree, surface);
        let roles = store.mount_input_roles(self.token);
        let seat = store.mount_presentation_seat(self.token);
        let capture_properties = store
            .mount_changes(self.token)
            .is_some_and(|changes| changes.track_changes);
        let mount = self.mounted_bundle.as_mut().expect("mounted bundle");
        let bundle = replacement
            .bundle
            .as_ref()
            .expect("admitted replacement bundle");
        tree.defer_observer_invalidations(|tree| {
            with_options(
                replacement,
                store,
                BundleMountOptions {
                    environment,
                    input_roles: &roles,
                    presentation_seat: seat,
                    virtual_adapters: Some(&self.virtual_adapters),
                    capture_properties,
                    ..Default::default()
                },
                |store, options| {
                    mount.reload(bundle, &self.template, tree, store, options)?;
                    mount.bind_event_input(tree, store, self.token);
                    Ok::<_, BundleError>(())
                },
            )
        })
        .map_err(|error| self.bundle_runtime_error(&replacement.source, &error))?;
        store.watch(
            self.token,
            self.mounted_bundle
                .as_ref()
                .into_iter()
                .flat_map(MountedBundle::structural_paths)
                .collect(),
        );
        self.bundle_projection_error = None;
        self.prune_bundle_nodes(tree, store);
        self.track_bundle_nodes(store);
        self.record_bundle_updates(store);
        Ok(())
    }

    fn track_bundle_nodes(&mut self, store: &mut DataStore) {
        if let Some(mount) = &self.mounted_bundle {
            for (id, host_slot) in mount.tracked_nodes() {
                if self.bundle_nodes.insert(id) {
                    store.track_mount_node(self.token, id, host_slot);
                    store
                        .mount_changes_mut(self.token)
                        .record(id, Change::Spawned);
                }
            }
        }
    }

    fn prune_bundle_nodes(&mut self, tree: &UiTree, store: &mut DataStore) {
        self.bundle_nodes.retain(|&id| {
            if tree.kind(id).is_some() {
                return true;
            }
            let host_container = store.untrack_mount_node(self.token, id);
            store
                .mount_changes_mut(self.token)
                .remove(id, host_container);
            false
        });
    }

    fn record_bundle_updates(&mut self, store: &mut DataStore) {
        let mount = self.mounted_bundle.as_mut().expect("mounted bundle");
        let changes = store.mount_changes_mut(self.token);
        for id in std::mem::take(&mut mount.changed_properties) {
            changes.changed(id);
        }
        for id in std::mem::take(&mut mount.reset_sessions) {
            if changes.track_changes && changes.pending.get(&id) != Some(&Change::Spawned) {
                changes.sessions_reset.insert(id);
            }
        }
    }

    /// Returns the most recent bundle projection failure, if any.
    pub fn bundle_projection_error(&self) -> Option<&BundleError> {
        self.bundle_projection_error.as_ref()
    }

    /// Returns the parameters, events, and outputs declared by the mounted entry component.
    pub fn entry_ports(&self) -> &[EntryPortDesc] {
        self.mounted_bundle
            .as_ref()
            .map_or(&[], |mount| mount.entry_ports())
    }

    /// Looks up an entry port by its authored name and direction.
    pub fn entry_port(&self, name: &str, kind: EntryPortKind) -> Option<EntryPortDesc> {
        let hash = blake3_64(name.as_bytes());
        self.entry_ports()
            .iter()
            .copied()
            .find(|port| port.port_name_hash == hash && port.port_kind == kind)
    }

    /// Reads the last projected value of a named entry output.
    pub fn output(&self, name: &str) -> Option<&UiValue> {
        let port = self.entry_port(name, EntryPortKind::Out)?;
        self.mounted_bundle.as_ref()?.output(port.port_id)
    }

    /// Returns the host action ID bound to the named action.
    pub fn host_action(&self, name: &str) -> Option<ActionId> {
        let desc = self.program.action_descriptor(name)?;
        self.mounted_bundle.as_ref()?.action(desc.action_id)
    }

    pub(super) fn refresh_bundle(&mut self, tree: &mut UiTree, store: &mut DataStore) {
        if let Some(mount) = &mut self.mounted_bundle {
            let generation = mount.structure_generation();
            if self.virtual_dirty {
                mount.update_virtual_adapters(&self.virtual_adapters);
                self.virtual_dirty = false;
            }
            mount.update_input_seats(
                tree,
                store.mount_presentation_seat_stamp(self.token),
                store.mount_input_role_stamps(self.token),
            );
            let surface = store
                .mount_presentation_surface(self.token)
                .unwrap_or(self.surface);
            if let Some(environment) = store.surface_environment(self.tree, surface) {
                mount.set_surface_environment(environment);
            }
            self.bundle_projection_error = mount.flush(tree, store).err();
            let changed = generation != mount.structure_generation();
            if changed {
                mount.bind_event_input(tree, store, self.token);
                store.watch(self.token, mount.structural_paths().collect());
            }
            self.prune_bundle_nodes(tree, store);
            if changed {
                self.track_bundle_nodes(store);
            }
            self.record_bundle_updates(store);
        }
    }

    pub(super) fn unmount_bundle(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
    ) -> MountDelta {
        let mount = self.mounted_bundle.take().expect("mounted bundle");
        let root = std::mem::take(&mut self.root);
        store.preserve_unmount_edits(tree, self.token);
        if tree.kind(root).is_some() {
            self.bundle_projection_error = mount.unmount(tree, store).err();
        }
        for node in self.bundle_nodes.drain() {
            let host_container = store.untrack_mount_node(self.token, node);
            store
                .mount_changes_mut(self.token)
                .remove(node, host_container);
        }
        let delta = store
            .remove_mount(self.token)
            .map_or_else(MountDelta::default, |mut changes| changes.take_delta());
        if root == self.surface {
            store.remove_surface_environment(self.tree, root);
        }
        delta
    }

    pub(super) fn bundle_error(&self, error: impl std::fmt::Display) -> crate::BlueprintError {
        self.bundle_source_error(self.source(), error)
    }

    fn bundle_runtime_error(
        &self,
        source: &UiBlueprint,
        error: &BundleError,
    ) -> crate::BlueprintError {
        if let BundleError::ControlProperty { site, .. } = error
            && let Some(span) = source
                .compilation
                .as_ref()
                .and_then(|compilation| compilation.node_sources.get(*site))
        {
            return source.attach_error_source(invalid(span, error.to_string()));
        }
        self.bundle_source_error(source, error)
    }

    pub(super) fn bundle_source_error(
        &self,
        source: &UiBlueprint,
        error: impl std::fmt::Display,
    ) -> crate::BlueprintError {
        let span = source
            .declarations("component")
            .find(|node| node.name().ok() == Some(self.template.as_str()))
            .map_or(Span::default(), |node| node.span);
        source.attach_error_source(invalid(span, error.to_string()))
    }
}

fn with_options<T>(
    program: &CompiledModule,
    store: &mut DataStore,
    options: BundleMountOptions<'_>,
    run: impl FnOnce(&mut DataStore, BundleMountOptions<'_>) -> T,
) -> T {
    let names = |tag| {
        program
            .source
            .declarations(tag)
            .filter_map(|node| node.name().ok())
            .collect::<Vec<_>>()
    };
    let extern_paths: Vec<_> = names("extern")
        .into_iter()
        .filter_map(|name| store.find_path(name))
        .collect();
    let fields: Vec<_> = program
        .source
        .compilation
        .as_ref()
        .into_iter()
        .flat_map(|compiled| &compiled.host_types.nominal)
        .filter(|(_, ty)| ty.kind == fret_loader::NominalTypeKind::Struct)
        .map(|(&id, ty)| {
            (
                id,
                ty.members
                    .iter()
                    .map(|(name, _)| name.as_str())
                    .collect::<Vec<_>>(),
            )
        })
        .collect();
    let record_fields: Vec<_> = fields
        .iter()
        .map(|(id, fields)| (*id, fields.as_slice()))
        .collect();
    run(
        store,
        BundleMountOptions {
            extern_paths: &extern_paths,
            actions: &names("action"),
            schema_names: &names("tokens"),
            tags: program.custom_tags(),
            record_fields: &record_fields,
            ..options
        },
    )
}
