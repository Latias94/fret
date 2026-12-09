use super::*;
use crate::omega::{OmegaBundle, OmegaLoadError, OmegaMountOptions};
use fret_loader::{EntryPortDesc, EntryPortKind, blake3_64};

impl MountedBlueprint {
    pub(super) fn mount_omega(
        &mut self,
        bundle: &OmegaBundle,
        initial: InitialMount,
        tree: &mut UiTree,
        store: &mut DataStore,
    ) -> Result<()> {
        let InitialMount { environment, input } = initial;
        let environment =
            environment.or_else(|| store.surface_environment(self.tree, self.surface));
        let mounted = tree.defer_observer_invalidations(|tree| {
            let mounted = with_options(&self.program, store, environment, |store, options| {
                store.with_event_action_checkpoint(|store| {
                    bundle
                        .mount(&self.template, tree, store, options)
                        .map_err(|error| self.omega_error(error).into())
                })
            })?;
            self.root = mounted.root();
            store.set_mount_root(self.token, self.root);
            if self.surface == NodeId::default() {
                self.surface = self.root;
                store.publish_mount_surface(self.tree, self.token, self.root);
                if let Some(environment) = environment {
                    store.set_surface_environment(tree, self.root, environment);
                }
            }
            if let Some((seat, roles)) = input {
                store.register_mount_input(tree, self.token, self.surface, seat, &roles);
            }
            tree.set_command_scope_owner(self.root, Arc::downgrade(&self.lifetime));
            self.track_omega_nodes(tree, store, &FxHashSet::default());
            self.omega = Some(mounted);
            Ok::<_, crate::sandbox::ValidationIssue>(())
        });
        tree.flush_observer_invalidations();
        mounted.map_err(Into::into)
    }

    pub(super) fn reload_omega(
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
            return Ok(());
        }

        let attached: FxHashSet<_> = std::iter::once(self.root)
            .chain(self.omega_nodes.iter().copied())
            .flat_map(|id| tree.children(id).iter().copied())
            .filter(|id| !self.omega_nodes.contains(id))
            .collect();
        let environment = store.surface_environment(self.tree, self.surface);
        let mount = self.omega.as_mut().expect("mounted Route Ω bundle");
        let bundle = replacement
            .omega
            .as_ref()
            .expect("admitted Route Ω replacement");
        tree.defer_observer_invalidations(|tree| {
            with_options(replacement, store, environment, |store, options| {
                mount.reload(bundle, &self.template, tree, store, options)
            })
        })
        .map_err(|error| self.omega_source_error(&replacement.source, error))?;
        self.omega_projection_error = None;
        self.prune_omega_nodes(tree, store);
        for &id in &self.omega_nodes {
            store.mount_changes_mut(self.token).changed(id);
        }
        self.track_omega_nodes(tree, store, &attached);
        Ok(())
    }

    fn track_omega_nodes(
        &mut self,
        tree: &UiTree,
        store: &mut DataStore,
        attached: &FxHashSet<NodeId>,
    ) {
        let mut pending = SmallVec::<[_; 16]>::from_slice(tree.children(self.root));
        while let Some(id) = pending.pop() {
            if attached.contains(&id) {
                continue;
            }
            if self.omega_nodes.insert(id) {
                store.track_mount_node(self.token, id, false);
                store
                    .mount_changes_mut(self.token)
                    .record(id, Change::Spawned);
            }
            pending.extend_from_slice(tree.children(id));
        }
    }

    fn prune_omega_nodes(&mut self, tree: &UiTree, store: &mut DataStore) {
        self.omega_nodes.retain(|&id| {
            if tree.kind(id).is_some() {
                return true;
            }
            store.untrack_mount_node(self.token, id);
            store.mount_changes_mut(self.token).remove(id, false);
            false
        });
    }

    /// Returns the most recent Route Ω projection failure, if any.
    pub fn omega_projection_error(&self) -> Option<&OmegaLoadError> {
        self.omega_projection_error.as_ref()
    }

    /// Returns the parameters, events, and outputs declared by this Route Ω entry.
    pub fn entry_ports(&self) -> &[EntryPortDesc] {
        self.omega.as_ref().map_or(&[], |mount| mount.entry_ports())
    }

    /// Looks up one Route Ω entry port by its authored name and direction.
    pub fn entry_port(&self, name: &str, kind: EntryPortKind) -> Option<EntryPortDesc> {
        let hash = blake3_64(name.as_bytes());
        self.entry_ports()
            .iter()
            .copied()
            .find(|port| port.port_name_hash == hash && port.port_kind == kind)
    }

    /// Reads the last projected value of a named Route Ω entry output.
    pub fn output(&self, name: &str) -> Option<&UiValue> {
        let port = self.entry_port(name, EntryPortKind::Out)?;
        self.omega.as_ref()?.output(port.port_id)
    }

    /// Returns the host action ID bound to the named Route Ω action.
    pub fn host_action(&self, name: &str) -> Option<ActionId> {
        let desc = self.program.action_descriptor(name)?;
        self.omega.as_ref()?.action(desc.action_id)
    }

    pub(super) fn refresh_omega(&mut self, tree: &mut UiTree, store: &mut DataStore) {
        if let Some(mount) = &mut self.omega {
            if let Some(environment) = store.surface_environment(self.tree, self.surface) {
                mount.set_surface_environment(environment);
            }
            self.omega_projection_error = mount.flush(tree, store).err();
            self.prune_omega_nodes(tree, store);
        }
    }

    pub(super) fn unmount_omega(&mut self, tree: &mut UiTree, store: &mut DataStore) -> MountDelta {
        let mount = self.omega.take().expect("mounted Route Ω bundle");
        let root = std::mem::take(&mut self.root);
        store.preserve_unmount_edits(tree, self.token);
        if tree.kind(root).is_some() {
            self.omega_projection_error = mount.unmount(tree, store).err();
        }
        for node in self.omega_nodes.drain() {
            store.mount_changes_mut(self.token).remove(node, false);
        }
        let delta = store
            .remove_mount(self.token)
            .map_or_else(MountDelta::default, |mut changes| changes.take_delta());
        if root == self.surface {
            store.remove_surface_environment(self.tree, root);
        }
        delta
    }

    pub(super) fn omega_error(&self, error: impl std::fmt::Display) -> crate::BlueprintError {
        self.omega_source_error(self.source(), error)
    }

    pub(super) fn omega_source_error(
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
    environment: Option<crate::SurfaceEnvironment>,
    run: impl FnOnce(&mut DataStore, OmegaMountOptions<'_>) -> T,
) -> T {
    let extern_paths: Vec<_> = store.omega_host_paths().map(|(path, _)| path).collect();
    let names = |tag| {
        program
            .source
            .declarations(tag)
            .filter_map(|node| node.name().ok())
            .collect::<Vec<_>>()
    };
    run(
        store,
        OmegaMountOptions {
            extern_paths: &extern_paths,
            actions: &names("action"),
            schema_names: &names("tokens"),
            tags: program.custom_tags(),
            environment,
            ..Default::default()
        },
    )
}
