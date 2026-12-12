use super::*;
use crate::blueprint::{SourceSnapshot, source_compile};
use crate::runtime::{
    BundleError, BundleMountOptions, FretBundle,
    mount::{BundleReconcile, PreparedBundleUpdate},
};
use fret_compiler::{CompileOptions, MemoryPackageFs, compile_package};
use fret_loader::{EntryPortDesc, EntryPortKind, NominalTypeKind, blake3_64};
use std::collections::BTreeMap;

impl UiBlueprint {
    /// Compiles a v1 App and its package dependencies from host-supplied files.
    /// Retains module source spans for the mounted inspector.
    pub fn from_package_files(
        package_root: &str,
        files: impl IntoIterator<Item = (String, Vec<u8>)>,
    ) -> Result<Self> {
        let mut fs = MemoryPackageFs::new();
        let mut blueprint = Self::default();
        let mut sources = BTreeMap::new();
        for (path, bytes) in files {
            if path.ends_with(".fret")
                && let Ok(source) = std::str::from_utf8(&bytes)
            {
                let file_id = blueprint.source_snapshots.len() as u32;
                let snapshot = Arc::new(SourceSnapshot::for_package_path(&path, source));
                sources.insert(path.clone(), file_id);
                blueprint.source_snapshots.push(snapshot);
            }
            fs.insert_bytes(path, bytes);
        }
        let output = compile_package(&fs, package_root, None, &CompileOptions::default());
        let mut compilation = source_compile::finish_compilation(output, |path| {
            let file = *sources.get(path)?;
            Some((file, blueprint.source_snapshots.get(file as usize)?))
        })?;
        for (index, snapshot) in blueprint.source_snapshots.iter().enumerate() {
            blueprint
                .declarations
                .extend(source_compile::source_metadata(
                    snapshot,
                    index as u32,
                    Default::default(),
                )?);
        }
        compilation.declarations = blueprint.declarations.as_slice().into();
        blueprint.compilation = Some(Arc::new(compilation));
        Ok(blueprint)
    }
}

impl CompiledModule {
    /// Returns the verified v1 image associated with a source-backed module.
    pub fn fretb_bytes(&self) -> Option<&[u8]> {
        Some(&self.source.compilation.as_ref()?.bytes)
    }

    /// Resolves public host keys, read-only flags, and exact types from the verified App bus.
    pub fn public_bundle_externs(&self) -> Result<Vec<(&str, bool, u16)>> {
        let Some(bundle) = self.bundle() else {
            return Ok(Vec::new());
        };
        let names: BTreeMap<_, _> = self
            .source
            .declarations("extern")
            .filter_map(|node| node.name().ok())
            .map(|name| (blake3_64(name.as_bytes()), name))
            .collect();
        let externs = bundle
            .public_extern_types()
            .map_err(|error| invalid(Span::default(), error.to_string()))?;
        Ok(externs
            .into_iter()
            .filter_map(|(record, ty)| {
                let name = *names.get(&record.key_hash)?;
                Some((
                    name,
                    record.flags & fret_loader::EXTERN_FLAG_READONLY != 0,
                    ty,
                ))
            })
            .collect())
    }

    /// Returns the bundle-local type of a named action payload.
    pub fn bundle_action_type(&self, name: &str) -> Option<u16> {
        self.source
            .compilation
            .as_ref()?
            .host_types
            .actions
            .get(name)
            .copied()
    }

    /// Looks up the public, source-linked shape of a host bus type.
    pub fn bundle_host_type(&self, ty: u16) -> Option<HostTypeView<'_>> {
        use fret_loader::*;

        if self.bundle()?.taint(ty)? != TAINT_PUBLIC {
            return None;
        }
        let base = ty & !NULLABLE_TYPE_BIT;
        let scalar = match base {
            TY_BOOL_ID => Some(crate::ValueKind::Bool),
            TY_INT_ID => Some(crate::ValueKind::I64),
            TY_U64_ID => Some(crate::ValueKind::U64),
            TY_NUMBER_ID | TY_RATIO_ID | TY_RATIO_SCALE_ID | TY_ANGLE_ID | TY_DURATION_ID => {
                Some(crate::ValueKind::F64)
            }
            TY_STRING_ID => Some(crate::ValueKind::Str),
            _ => None,
        };
        Some(HostTypeView {
            nonnull: (ty != base).then_some(base),
            scalar,
            nominal: self
                .source
                .compilation
                .as_ref()?
                .host_types
                .nominal
                .get(&base),
        })
    }
}

type HostMembers = [(String, Option<u16>)];

/// Source names and public ABI shape of a type used by a preview host.
#[derive(Debug)]
pub struct HostTypeView<'a> {
    /// The underlying type ID when the input admits null.
    pub nonnull: Option<u16>,
    /// Storage kind for the scalar types supported by the host editor.
    pub scalar: Option<crate::ValueKind>,
    nominal: Option<&'a fret_compiler::HostType>,
}

impl HostTypeView<'_> {
    /// Returns the authored nominal type name, if non-empty.
    pub fn name(&self) -> Option<&str> {
        let name = self.nominal?.name.as_str();
        (!name.is_empty()).then_some(name)
    }

    /// Returns the enum name and cases in ABI tag order.
    pub fn cases(&self) -> Option<(&str, &HostMembers)> {
        let ty = self.nominal.filter(|ty| ty.kind == NominalTypeKind::Enum)?;
        Some((&ty.name, &ty.members))
    }

    /// Returns the backing `List<T>` type ID when this nominal type is a `VirtualAdapter<T>`.
    pub fn virtual_adapter_list(&self) -> Option<u16> {
        let ty = self.nominal.filter(|ty| {
            ty.kind == NominalTypeKind::Struct
                && ty.name == "VirtualAdapter"
                && ty.members.len() == 2
                && ty.members.iter().all(|(name, _)| name.is_empty())
        })?;
        ty.members.first()?.1
    }

    /// Returns the fields and whether they form an anonymous named payload.
    pub fn fields(&self) -> Option<(&HostMembers, bool)> {
        if self.virtual_adapter_list().is_some() {
            return None;
        }
        let ty = self
            .nominal
            .filter(|ty| ty.kind == NominalTypeKind::Struct)?;
        Some((&ty.members, ty.name.is_empty()))
    }

    /// Returns the homogeneous element type of a list.
    pub fn element(&self) -> Option<u16> {
        let ty = self.nominal.filter(|ty| ty.kind == NominalTypeKind::List)?;
        ty.members.first()?.1
    }
}

impl MountedBlueprint {
    pub(super) fn bundle_instance(&self, node: NodeId) -> Option<InstanceId> {
        self.is_live_node(node).then_some(())?;
        self.mounted_bundle
            .as_ref()?
            .instance_id(self.root_instance(), node)
    }

    pub(super) fn bundle_instance_state(
        &self,
        instance: InstanceId,
        template: Option<&str>,
        name: &str,
    ) -> Option<PathId> {
        self.mounted_bundle.as_ref()?.instance_state_path(
            self.root_instance(),
            instance,
            template,
            name,
        )
    }

    pub(super) fn bundle_module_state(&self, name: &str) -> Option<PathId> {
        self.mounted_bundle.as_ref()?.global_state_path(name)
    }

    /// Resolves the verified cue asset and optional haptic configured on a headless control.
    pub fn authored_cue(
        &self,
        store: &DataStore,
        node: NodeId,
    ) -> Option<fret_core::input::CueSpec> {
        use fret_core::input::{CueSpec, HapticKind};

        let mount = self.mounted_bundle.as_ref()?;
        let asset = mount.active_property(store, node, "cue_asset")?.as_u64()?;
        let cue = self.program.bundle()?.cue_id(u32::try_from(asset).ok()?)?;
        let haptic = mount.active_property(store, node, "cue_haptic");
        let haptic = [
            ("light", HapticKind::Light),
            ("medium", HapticKind::Medium),
            ("heavy", HapticKind::Heavy),
            ("selection", HapticKind::Selection),
            ("success", HapticKind::Success),
            ("warning", HapticKind::Warning),
            ("error", HapticKind::Error),
        ]
        .into_iter()
        .find_map(|(name, kind)| {
            let value = haptic?;
            (value.as_str() == Some(name) || value.as_u64() == Some(blake3_64(name.as_bytes())))
                .then_some(kind)
        })
        .unwrap_or_default();
        Some(CueSpec {
            cue,
            haptic,
            param: None,
        })
    }

    pub(super) fn apply_bundle(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        replacement: Option<Arc<CompiledModule>>,
        reset: bool,
    ) -> Checked<FlushStats> {
        self.ensure_root(tree)?;
        let mut publication = store.begin_publication();
        let prepared = publication.prepare_mount(self.token, |store| {
            let derived = store.settle_on(None, Some(tree))?;
            let bundle = self.prepare_bundle_update(
                tree,
                store,
                replacement.as_deref(),
                BundleReconcile {
                    reset,
                    force: store
                        .mount_changes(self.token)
                        .is_some_and(|changes| changes.structural_dirty),
                    ..Default::default()
                },
            )?;
            Ok((bundle, derived))
        });
        let prepared = prepared.and_then(|plan| {
            publication.validate_gpu_reservations()?;
            Ok(plan)
        });
        let ((prepared, derived), _) = match prepared {
            Ok(prepared) => prepared,
            Err(error) => {
                publication.reject_publication(tree);
                return Err(error);
            }
        };
        publication.start_atomic_publish([]);
        let result = tree.defer_observer_invalidations(|tree| {
            publication.sync_tree_language(tree);
            if reset {
                publication.cancel_mount_edits(tree, |node| self.bundle_nodes.contains(&node));
            }
            let stats = self.flush_changes(tree, &mut publication, derived);
            let result = self.publish_bundle_update(tree, &mut publication, replacement, prepared);
            publication.settle_focus_requests(tree, Some(tree.interaction_root(self.root)));
            result.map(|()| stats)
        });
        publication.finish_publication(tree);
        tree.flush_observer_invalidations();
        result
    }

    pub(super) fn mount_bundle(
        &mut self,
        bundle: &FretBundle,
        initial: InitialMount,
        tree: &mut UiTree,
        store: &mut DataStore,
    ) -> Checked<()> {
        let InitialMount {
            environment,
            input,
            materials,
        } = initial;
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
                    materials: &materials,
                    capture_properties,
                    ..Default::default()
                },
                |store, options| {
                    store.with_event_action_checkpoint(|store| {
                        bundle
                            .mount_on_surface(
                                &self.template,
                                tree,
                                store,
                                options,
                                (self.surface != NodeId::default()).then_some(self.surface),
                            )
                            .map_err(|error| self.bundle_runtime_issue(self.source(), &error))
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
        mounted
    }

    pub(super) fn prepare_bundle_update(
        &self,
        tree: &mut UiTree,
        store: &mut DataStore,
        replacement: Option<&CompiledModule>,
        reconcile: BundleReconcile<'_>,
    ) -> Checked<Option<PreparedBundleUpdate>> {
        let surface = store
            .mount_presentation_surface(self.token)
            .unwrap_or(self.surface);
        let environment = store.surface_environment(self.tree, surface);
        let mount = self.mounted_bundle.as_ref().expect("mounted bundle");
        let replacement = replacement.filter(|replacement| {
            self.program.sandbox != replacement.sandbox
                || self
                    .program
                    .source
                    .compilation
                    .as_ref()
                    .zip(replacement.source.compilation.as_ref())
                    .is_none_or(|(prior, next)| prior.bytes != next.bytes)
        });
        if let Some(replacement) = replacement {
            if let Some(sandbox) = &replacement.sandbox {
                sandbox.validate_module(replacement, store, &self.template)?;
            }
            let roles = store.mount_input_roles(self.token);
            let materials: Vec<_> = mount.material_bindings().cloned().collect();
            let bundle = replacement
                .bundle
                .as_ref()
                .expect("admitted replacement bundle");
            with_options(
                replacement,
                store,
                BundleMountOptions {
                    environment,
                    input_roles: &roles,
                    presentation_seat: store.mount_presentation_seat(self.token),
                    virtual_adapters: Some(&self.virtual_adapters),
                    materials: &materials,
                    capture_properties: store
                        .mount_changes(self.token)
                        .is_some_and(|changes| changes.track_changes),
                    ..Default::default()
                },
                |store, options| {
                    mount.prepare_replacement(
                        bundle,
                        &self.template,
                        tree,
                        store,
                        options,
                        reconcile,
                    )
                },
            )
            .map(Some)
            .map_err(|error| self.bundle_runtime_issue(&replacement.source, &error))
        } else {
            let prepared = mount
                .prepare_bundle_structure(
                    tree,
                    store,
                    self.virtual_dirty.then_some(&self.virtual_adapters),
                    environment,
                    reconcile,
                )
                .map_err(|error| self.bundle_runtime_issue(self.source(), &error))?;
            if prepared.is_none() {
                mount
                    .admit_sandbox_surface(tree, store, surface, environment)
                    .map_err(|error| self.bundle_runtime_issue(self.source(), &error))?;
            }
            Ok(prepared)
        }
    }

    pub(super) fn track_bundle_nodes(&mut self, store: &mut DataStore) {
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

    fn prune_bundle_nodes(&mut self, store: &mut DataStore) {
        let live: FxHashSet<_> = self
            .mounted_bundle
            .iter()
            .flat_map(|mount| mount.tracked_nodes().map(|(node, _)| node))
            .collect();
        self.bundle_nodes.retain(|&id| {
            if live.contains(&id) {
                return true;
            }
            let host_container = store.untrack_mount_node(self.token, id);
            store
                .mount_changes_mut(self.token)
                .remove(id, host_container);
            false
        });
    }

    pub(super) fn record_bundle_updates(&mut self, store: &mut DataStore) {
        let mount = self.mounted_bundle.as_mut().expect("mounted bundle");
        let changes = store.mount_changes_mut(self.token);
        for id in mount.changed_properties.drain() {
            changes.changed(id);
        }
        for id in std::mem::take(&mut mount.changed_parts) {
            if changes.track_changes && changes.pending.get(&id) != Some(&Change::Spawned) {
                changes.parts_changed.insert(id);
            }
        }
        for id in std::mem::take(&mut mount.reset_sessions) {
            if changes.track_changes && changes.pending.get(&id) != Some(&Change::Spawned) {
                changes.sessions_reset.insert(id);
            }
        }
    }

    /// Publishes bindings resumed when a controller reactivates a panel or reverses an exit.
    #[doc(hidden)]
    pub fn publish_resumed_bindings(&mut self, tree: &mut UiTree, store: &mut DataStore) -> bool {
        let Some(mount) = &mut self.mounted_bundle else {
            return false;
        };
        if !mount.has_resumed_exit_bindings(tree)
            && !mount.has_pending_selector_changes(tree)
            && !store
                .mount_changes(self.token)
                .is_some_and(|changes| !changes.resumed_bindings.is_empty())
        {
            return false;
        }
        self.bundle_projection_error = mount.flush_projection(tree, store).err();
        self.record_bundle_updates(store);
        true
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

    pub(super) fn publish_bundle_update(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        replacement: Option<Arc<CompiledModule>>,
        prepared: Option<PreparedBundleUpdate>,
    ) -> Checked<()> {
        #[cfg(feature = "hot-reload")]
        let impact = replacement
            .as_ref()
            .zip(prepared.as_ref().and_then(PreparedBundleUpdate::structure))
            .map(|(next, prepared)| {
                prepared.impact(
                    self.mounted_bundle.as_ref().expect("mounted bundle"),
                    |key| {
                        self.program
                            .source
                            .compilation
                            .as_ref()?
                            .node_sources
                            .get(key)
                    },
                    |key| next.source.compilation.as_ref()?.node_sources.get(key),
                )
            });
        #[cfg(feature = "hot-reload")]
        let unchanged = (replacement.is_some()
            && prepared
                .as_ref()
                .and_then(PreparedBundleUpdate::structure)
                .is_none())
        .then(|| {
            self.mounted_bundle
                .as_ref()
                .expect("mounted bundle")
                .reload_evidence()
                .map(|(node, evidence)| {
                    (node, (self.source_span(node).unwrap_or_default(), evidence))
                })
                .collect()
        });
        let mount = self.mounted_bundle.as_mut().expect("mounted bundle");
        let generation = mount.structure_generation();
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
        if replacement.is_some() && prepared.is_none() {
            mount.retire_positional_drags(tree);
        }
        self.bundle_projection_error = match prepared {
            Some(PreparedBundleUpdate::Structure(plan)) => {
                mount.flush_admitted(tree, store, Some(*plan))
            }
            Some(PreparedBundleUpdate::Presentation(plan)) => {
                mount.publish_presentation_reload(plan, tree, store)
            }
            Some(PreparedBundleUpdate::Window(plan)) => {
                mount.publish_virtual_update(tree, store, *plan)
            }
            None => mount.flush_admitted(tree, store, None),
        }
        .err();
        if let Some(error) = &self.bundle_projection_error {
            let source = replacement
                .as_ref()
                .map_or_else(|| self.source(), |program| &program.source);
            return Err(self.bundle_runtime_issue(source, error));
        }
        self.virtual_dirty = false;
        store.mount_changes_mut(self.token).structural_dirty = false;
        mount.publish_sandbox_surface(store, tree, surface);
        if let Some(program) = replacement {
            self.program = program;
        }
        let changed = generation != mount.structure_generation();
        if changed {
            mount.bind_event_input(tree, store, self.token);
            store.watch(self.token, mount.structural_paths().collect());
        }
        if changed {
            self.prune_bundle_nodes(store);
            self.track_bundle_nodes(store);
        }
        self.record_bundle_updates(store);
        #[cfg(feature = "hot-reload")]
        if let Some(mut impact) = impact {
            let retained: FxHashSet<_> = impact
                .survivors
                .iter()
                .filter_map(|entry| entry.current)
                .collect();
            impact
                .entering
                .extend(self.live_nodes().filter(|id| !retained.contains(id)));
            impact.entering.sort_unstable();
            self.reload_impact = Some(impact);
        } else if let Some(unchanged) = unchanged {
            self.publish_reload_impact(unchanged, &FxHashMap::default(), &FxHashSet::default());
        }
        Ok(())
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
        if let BundleError::ControlPart(error) = error {
            return source.attach_error_source((*error).into());
        }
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

    pub(super) fn bundle_runtime_issue(
        &self,
        source: &UiBlueprint,
        error: &BundleError,
    ) -> ValidationIssue {
        match error {
            BundleError::Sandbox(issue) => issue.clone(),
            _ => self.bundle_runtime_error(source, error).into(),
        }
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

pub(super) fn with_options<T>(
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
    let bus = program.bundle().and_then(|bundle| bundle.host_bus());
    let mut extern_paths = Vec::new();
    for name in names("extern") {
        if let Some(path) = store.find_path(name) {
            extern_paths.push(path);
            continue;
        }
        let Some(bus) = bus else {
            continue;
        };
        let hash = fret_loader::blake3_64(name.as_bytes());
        let Some(descriptor) = (0..bus.header.extern_count as usize)
            .find_map(|index| bus.extern_slot(index).filter(|desc| desc.key_hash == hash))
        else {
            continue;
        };
        let is_secret = descriptor.flags
            & (fret_loader::EXTERN_FLAG_IS_OUTER_SECRET | fret_loader::EXTERN_FLAG_CONTAINS_SECRET)
            != 0;
        if is_secret {
            continue;
        }
        let read_only = descriptor.flags & fret_loader::EXTERN_FLAG_READONLY != 0;
        if let Some(sandbox) = program.sandbox.as_ref()
            && sandbox
                .access(
                    store,
                    name,
                    crate::PathOrigin::Host,
                    !read_only,
                    crate::SourceSpan::default(),
                )
                .is_err()
        {
            continue;
        }
        extern_paths.push(store.path(name));
    }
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
    let icons = if options.icons.is_empty() {
        program
            .source
            .compilation
            .as_ref()
            .map_or(&[][..], |compiled| compiled.icons.as_ref())
    } else {
        options.icons
    };
    run(
        store,
        BundleMountOptions {
            extern_paths: &extern_paths,
            actions: &names("action"),
            schema_names: &names("tokens"),
            tags: program.custom_tags(),
            record_fields: &record_fields,
            icons,
            sandbox: program
                .sandbox
                .as_ref()
                .map(|sandbox| sandbox.policy.as_ref()),
            namespace: program.sandbox.as_ref().map(|sandbox| &sandbox.namespace),
            ..options
        },
    )
}
