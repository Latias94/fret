use super::{
    ApplyMode, MountedBlueprint, PreparedApply, ReloadPlan, Span, ThemeOverrides,
    presentation_spans,
};
#[cfg(feature = "source")]
use crate::BlueprintError;
use crate::DataStore;
use crate::patch::{
    CompiledModule, EnvironmentScope, MountOptions, ThemeStack, VirtualAdapters,
    row_pool::{InitialRowSeed, RowDefault, VirtualRowPoolError},
};
#[cfg(feature = "source")]
use crate::runtime::{
    BundleMountOptions,
    mount::{
        PreparedReload,
        row_pool::{PreparedRowMount, RowSeed, theme_hashes},
    },
};
use fret_core::{NodeId, UiTree};
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;
use smol_str::SmolStr;
use std::sync::Arc;

pub(in crate::patch) struct PreparedPoolSlot(PoolUpdate);

enum PoolUpdate {
    Source(Box<PreparedApply>),
    #[cfg(feature = "source")]
    Bundle {
        prepared: Option<Box<PreparedReload>>,
        environment: Option<crate::SurfaceEnvironment>,
    },
}

impl std::fmt::Debug for PreparedPoolSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreparedPoolSlot").finish_non_exhaustive()
    }
}

impl PreparedPoolSlot {
    pub(in crate::patch) fn closing_layers(&self) -> &[NodeId] {
        match &self.0 {
            PoolUpdate::Source(plan) => plan.closing_layers.as_slice(),
            #[cfg(feature = "source")]
            PoolUpdate::Bundle { .. } => &[],
        }
    }

    pub(in crate::patch) fn new_parent_overlays(
        &self,
        slot: &MountedBlueprint,
        tree: &UiTree,
        rebind: bool,
    ) -> usize {
        #[cfg(feature = "source")]
        if let PoolUpdate::Bundle {
            prepared: Some(prepared),
            ..
        } = &self.0
            && let Some(mount) = &slot.mounted_bundle
        {
            return prepared.new_row_parent_overlays(mount, tree, rebind);
        }
        #[cfg(not(feature = "source"))]
        let _ = (slot, tree, rebind);
        0
    }
}

pub(in crate::patch) struct PreparedNewPoolSlot(NewPoolPlan);

type PublishedRowFields = (Box<[crate::PathId]>, Box<[RowDefault]>);

enum NewPoolPlan {
    Source {
        plan: Box<PreparedApply>,
        fields: Box<[crate::PathId]>,
        defaults: Box<[RowDefault]>,
    },
    #[cfg(feature = "source")]
    Bundle(Box<PreparedRowMount>),
}

impl std::fmt::Debug for PreparedNewPoolSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreparedNewPoolSlot")
            .finish_non_exhaustive()
    }
}

impl PreparedNewPoolSlot {
    pub(in crate::patch) fn row_template(&self) -> RowTemplateCandidate<'_> {
        RowTemplateCandidate(match &self.0 {
            NewPoolPlan::Source { plan, .. } => RowTemplate::Source {
                roots: &plan.desired_tree().expect("initial row template").nodes.0,
                program: plan.replacement.as_deref().expect("initial row program"),
            },
            #[cfg(feature = "source")]
            NewPoolPlan::Bundle(mount) => RowTemplate::Bundle(mount),
        })
    }

    pub(in crate::patch) fn new_theme_scopes(&self) -> usize {
        match &self.0 {
            NewPoolPlan::Source { .. } => 0,
            #[cfg(feature = "source")]
            NewPoolPlan::Bundle(mount) => mount.theme_scopes(),
        }
    }

    pub(in crate::patch) fn new_parent_overlays(&self) -> usize {
        match &self.0 {
            NewPoolPlan::Source { .. } => 0,
            #[cfg(feature = "source")]
            NewPoolPlan::Bundle(mount) => mount.parent_overlays(),
        }
    }

    pub(in crate::patch) fn closing_layers(&self) -> &[NodeId] {
        match &self.0 {
            NewPoolPlan::Source { plan, .. } => plan.closing_layers.as_slice(),
            #[cfg(feature = "source")]
            NewPoolPlan::Bundle(_) => &[],
        }
    }
}

/// The expanded, fixed row structure before publication to the live tree.
#[doc(hidden)]
#[derive(Debug)]
pub struct RowTemplateCandidate<'a>(RowTemplate<'a>);

#[derive(Debug)]
enum RowTemplate<'a> {
    Source {
        roots: &'a [crate::patch::Desired],
        program: &'a CompiledModule,
    },
    #[cfg(feature = "source")]
    Bundle(&'a PreparedRowMount),
}

#[doc(hidden)]
#[derive(Debug)]
pub struct RowTemplatePart<'a>(RowPart<'a>);

#[derive(Debug)]
enum RowPart<'a> {
    Source {
        node: &'a crate::patch::MountedNode,
        program: &'a CompiledModule,
        path: SmallVec<[usize; 8]>,
    },
    #[cfg(feature = "source")]
    Bundle {
        mount: &'a PreparedRowMount,
        index: usize,
        name: &'a str,
    },
}

impl RowTemplateCandidate<'_> {
    pub fn parts(&self) -> impl Iterator<Item = RowTemplatePart<'_>> {
        let source = match &self.0 {
            RowTemplate::Source { roots, program } => Some((*roots, *program)),
            #[cfg(feature = "source")]
            RowTemplate::Bundle(_) => None,
        };
        let mut pending: SmallVec<[_; 8]> = source
            .iter()
            .flat_map(|(roots, _)| roots.iter().enumerate().rev())
            .map(|(index, node)| (smallvec::smallvec![index], node))
            .collect();
        let parts =
            std::iter::from_fn(move || {
                let (_, program) = source?;
                while let Some((path, desired)) = pending.pop() {
                    pending.extend(desired.children.iter().enumerate().rev().map(
                        |(index, node)| {
                            let mut path = path.clone();
                            path.push(index);
                            (path, node)
                        },
                    ));
                    if desired.node.style.part.is_some() {
                        return Some(RowTemplatePart(RowPart::Source {
                            node: &desired.node,
                            program,
                            path,
                        }));
                    }
                }
                None
            });
        #[cfg(feature = "source")]
        let parts = parts.chain(
            match self.0 {
                RowTemplate::Source { .. } => None,
                RowTemplate::Bundle(mount) => Some(mount),
            }
            .into_iter()
            .flat_map(|mount| {
                mount.parts().map(move |(index, name)| {
                    RowTemplatePart(RowPart::Bundle { mount, index, name })
                })
            }),
        );
        parts
    }
}

impl RowTemplatePart<'_> {
    pub fn name(&self) -> &str {
        match &self.0 {
            RowPart::Source { node, .. } => node.style.part.as_deref().expect("authored part"),
            #[cfg(feature = "source")]
            RowPart::Bundle { name, .. } => name,
        }
    }

    pub fn is_within(&self, parent: &Self) -> bool {
        match (&self.0, &parent.0) {
            (RowPart::Source { path, .. }, RowPart::Source { path: parent, .. }) => {
                path.starts_with(parent)
            }
            #[cfg(feature = "source")]
            (
                RowPart::Bundle { mount, index, .. },
                RowPart::Bundle {
                    mount: outer,
                    index: parent,
                    ..
                },
            ) => std::ptr::eq(*mount, *outer) && mount.contains_part(*parent, *index),
            #[cfg(feature = "source")]
            _ => false,
        }
    }

    pub fn is_unbound_text(&self, store: &mut DataStore) -> bool {
        let (node, program) = match &self.0 {
            RowPart::Source { node, program, .. } => (*node, *program),
            #[cfg(feature = "source")]
            RowPart::Bundle { mount, index, .. } => return mount.is_unbound_text(*index),
        };
        let spec = program.custom_tag(&node.tag);
        let kind = spec.and_then(|spec| spec.default_kind).map_or_else(
            || super::kind(&node.tag, node.button_container),
            |make| make(),
        );
        matches!(kind, fret_core::NodeKind::Text(_))
            && !node.writes.iter().any(|(name, _)| name == "value")
            && !node
                .properties()
                .rfind(|(_, property)| property.0 == "secret")
                .and_then(|(_, property)| {
                    property.1.evaluate(store, node.max_string_bytes).as_bool()
                })
                .unwrap_or_else(|| {
                    spec.and_then(|spec| spec.default_semantics)
                        .is_some_and(|make| {
                            make()
                                .flags
                                .contains(fret_core::semantics::SemanticsFlags::SECRET)
                        })
                })
    }
}

pub(in crate::patch) fn pool_reload_spans(
    previous: &CompiledModule,
    next: &CompiledModule,
) -> Option<FxHashMap<Span, Span>> {
    if previous.sandbox.as_ref().map(|sandbox| &sandbox.namespace)
        != next.sandbox.as_ref().map(|sandbox| &sandbox.namespace)
    {
        return None;
    }
    if previous.source == next.source {
        Some(FxHashMap::default())
    } else {
        presentation_spans(&previous.source, &next.source, |node, entry| {
            entry.name.as_deref().is_some_and(|property| {
                let property = crate::schema::canonical_property(&node.tag, property);
                matches!(
                    crate::patch::style::property_group(property),
                    "paint" | "typography" | "compositing"
                ) && (crate::schema::BUILTIN_TAGS
                    .iter()
                    .any(|tag| tag.tag == node.tag)
                    || next.custom_tag(&node.tag).is_some())
            })
        })
    }
}

impl MountedBlueprint {
    pub(in crate::patch) fn flush_pool_projections(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
    ) {
        #[cfg(feature = "source")]
        if let Some(mount) = &mut self.mounted_bundle {
            let environment = store.surface_environment(self.tree, self.surface);
            self.bundle_projection_error = mount.update_row(tree, store, None, environment).err();
            self.record_bundle_updates(store);
            return;
        }
        if store.mount_changes(self.token).is_some_and(|changes| {
            !changes.configuration.is_empty() || !changes.semantics.is_empty()
        }) {
            self.flush_changes(tree, store, 0);
        }
    }

    pub(in crate::patch) fn stage_pool_retirement(&self, tree: &UiTree, store: &mut DataStore) {
        #[cfg(feature = "source")]
        if let Some(mount) = &self.mounted_bundle {
            mount.stage_row_retirement(tree, store);
            return;
        }
        store.stage_gpu_reservation(
            self.token,
            tree.interaction_root(self.surface),
            Default::default(),
        );
    }

    pub(in crate::patch) fn init_pool_slot(
        tree: &UiTree,
        store: &mut DataStore,
        program: Arc<CompiledModule>,
        template: &str,
        surface: NodeId,
        themes: &ThemeStack,
    ) -> Result<Self, VirtualRowPoolError> {
        let (mut mount, _) = super::init_compiled_mount(
            tree,
            store,
            Arc::clone(&program),
            template,
            MountOptions {
                environment: EnvironmentScope::Shared(surface),
                track_changes: true,
                ..MountOptions::default()
            },
            VirtualAdapters::default(),
            true,
        )
        .map_err(|error| program.source.attach_error_source(error.into()))?;
        mount.theme_overrides = ThemeOverrides::Linked(themes.iter().cloned().collect());
        Ok(mount)
    }

    pub(in crate::patch) fn prepare_pool_slot(
        &self,
        tree: &mut UiTree,
        store: &mut DataStore,
        (container, inherited_rtl): (Option<NodeId>, Option<bool>),
        seed: &mut InitialRowSeed<'_>,
    ) -> Result<PreparedNewPoolSlot, VirtualRowPoolError> {
        #[cfg(feature = "source")]
        if let Some(bundle) = self.program.bundle() {
            let inherited_row_themes = theme_hashes(self.theme_overrides.names(&self.program));
            let rtl = inherited_rtl.unwrap_or_else(|| {
                container.map_or_else(
                    || tree.root_direction().is_rtl(),
                    |node| fret_core::layout::logical_axis::is_rtl(tree, node),
                )
            });
            let direction = if rtl {
                fret_core::Direction::Rtl
            } else {
                fret_core::Direction::Ltr
            };
            let options = BundleMountOptions {
                capture_properties: true,
                environment: store.surface_environment(self.tree, self.surface),
                inherited_row_themes: &inherited_row_themes,
                ..Default::default()
            };
            let mut row = RowSeed::new(seed.names, seed.values, seed.fallback);
            let prepared = store.prepare_mount(self.token, |store| {
                let mount =
                    super::bundle::with_options(&self.program, store, options, |store, options| {
                        bundle.prepare_row_mount(
                            &self.template,
                            (tree, store, self.surface),
                            options,
                            direction,
                            &mut row,
                        )
                    })
                    .map_err(|error| self.bundle_error(error))?;
                Ok(mount)
            });
            let (prepared, _) = prepared.map_err(|error| {
                row.rejection
                    .take()
                    .unwrap_or_else(|| VirtualRowPoolError::Blueprint(error.into()))
            })?;
            seed.used_fallback = row.used_fallback;
            return Ok(PreparedNewPoolSlot(NewPoolPlan::Bundle(Box::new(prepared))));
        }
        #[cfg(not(feature = "source"))]
        let _ = inherited_rtl;
        let plan = self.prepare_apply(
            tree,
            store,
            Some((Arc::clone(&self.program), &FxHashSet::default())),
            None,
            ApplyMode::PoolMount(container, seed),
            super::PrepareFlags::default(),
        );
        let plan = match plan {
            Ok(plan) => plan,
            Err(error) => {
                return Err(seed
                    .error
                    .take()
                    .unwrap_or_else(|| self.source().attach_error_source(error.into()).into()));
            }
        };
        let (desired, definitions) = plan
            .plan
            .desired
            .as_ref()
            .zip(plan.plan.definitions.as_ref())
            .filter(|(tree, _)| tree.watched.is_empty() && tree.watched_rows.is_empty())
            .ok_or(VirtualRowPoolError::DynamicTemplate)?;
        let mut defaults = definitions
            .state
            .iter()
            .copied()
            .chain(desired.instances.paths())
            .filter(|&path| store.is_local_state(path) && store.is_writable(path))
            .filter_map(|path| {
                let value = seed
                    .before
                    .iter()
                    .find_map(|(field, value)| (*field == path).then_some(value))
                    .or_else(|| store.public_value(path))?;
                Some((path, value.clone()))
            })
            .collect::<Vec<_>>();
        defaults.sort_unstable_by_key(|(path, _)| path.0);
        defaults.dedup_by_key(|(path, _)| *path);
        Ok(PreparedNewPoolSlot(NewPoolPlan::Source {
            plan: Box::new(plan),
            fields: std::mem::take(&mut seed.fields).into_boxed_slice(),
            defaults: defaults.into_boxed_slice(),
        }))
    }

    pub(in crate::patch) fn prepare_pool_update(
        &self,
        tree: &mut UiTree,
        store: &mut DataStore,
        (was_parked, admit_projection): (bool, bool),
    ) -> Result<PreparedPoolSlot, VirtualRowPoolError> {
        #[cfg(feature = "source")]
        if self.mounted_bundle.is_some() {
            return self.prepare_bundle_pool_update(
                (tree, store),
                &self.program,
                self.theme_overrides.names(&self.program),
                admit_projection,
            );
        }
        #[cfg(not(feature = "source"))]
        let _ = admit_projection;
        let themes = self.next_theme_stack(
            &self.program,
            store,
            self.theme_overrides.names(&self.program),
        );
        let plan = self
            .prepare_apply(
                tree,
                store,
                None,
                themes,
                ApplyMode::Update,
                super::PrepareFlags {
                    presence: !was_parked,
                    controller_reconcile: was_parked,
                    ..Default::default()
                },
            )
            .map_err(|error| self.source().attach_error_source(error.into()))?;
        if let Some(desired) = &plan.plan.desired
            && (!desired.watched.is_empty() || !desired.watched_rows.is_empty())
        {
            return Err(VirtualRowPoolError::DynamicTemplate);
        }
        Ok(PreparedPoolSlot(PoolUpdate::Source(Box::new(plan))))
    }

    pub(in crate::patch) fn prepare_pool_themes(
        &self,
        tree: &mut UiTree,
        store: &mut DataStore,
        overrides: &[SmolStr],
    ) -> Result<Option<PreparedPoolSlot>, VirtualRowPoolError> {
        #[cfg(feature = "source")]
        if self.mounted_bundle.is_some() {
            return self
                .prepare_bundle_pool_update((tree, store), &self.program, overrides, true)
                .map(Some);
        }
        self.next_theme_stack(&self.program, store, overrides)
            .map(|themes| {
                let plan = self
                    .prepare_apply(
                        tree,
                        store,
                        None,
                        Some(themes),
                        ApplyMode::Update,
                        super::PrepareFlags::default(),
                    )
                    .map_err(|error| self.source().attach_error_source(error.into()))?;
                self.check_pool_compatibility(tree, &plan)?;
                Ok(PreparedPoolSlot(PoolUpdate::Source(Box::new(plan))))
            })
            .transpose()
    }

    pub(in crate::patch) fn publish_pool_themes(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        (program, overrides): (&Arc<CompiledModule>, &[SmolStr]),
        prepared: Option<PreparedPoolSlot>,
    ) -> Result<(), VirtualRowPoolError> {
        if let Some(plan) = prepared {
            self.publish_pool_slot(tree, store, plan)?;
        }
        #[cfg(feature = "source")]
        if self.mounted_bundle.is_some() {
            self.program = Arc::clone(program);
        }
        #[cfg(not(feature = "source"))]
        let _ = program;
        if !matches!(&self.theme_overrides, ThemeOverrides::Linked(current) if current.as_ref() == overrides)
        {
            self.theme_overrides = ThemeOverrides::Linked(overrides.into());
        }
        Ok(())
    }

    pub(in crate::patch) fn prepare_pool_reload(
        &self,
        tree: &mut UiTree,
        store: &mut DataStore,
        program: &Arc<CompiledModule>,
        spans: &FxHashMap<Span, Span>,
        overrides: &[SmolStr],
    ) -> Result<PreparedPoolSlot, VirtualRowPoolError> {
        #[cfg(feature = "source")]
        if self.mounted_bundle.is_some() {
            return self.prepare_bundle_pool_update((tree, store), program, overrides, true);
        }
        let themes = self.next_theme_stack(program, store, overrides);
        let mut plan = self
            .prepare_apply(
                tree,
                store,
                Some((Arc::clone(program), &FxHashSet::default())),
                themes,
                ApplyMode::Update,
                super::PrepareFlags::default(),
            )
            .map_err(|error| program.source.attach_error_source(error.into()))?;
        self.check_pool_compatibility(tree, &plan)?;
        if plan.reload.compatible_spans().is_none() {
            plan.reload = ReloadPlan::Compatible(spans.clone());
        }
        Ok(PreparedPoolSlot(PoolUpdate::Source(Box::new(plan))))
    }

    #[cfg(feature = "source")]
    fn prepare_bundle_pool_update(
        &self,
        (tree, store): (&mut UiTree, &mut DataStore),
        program: &CompiledModule,
        overrides: impl IntoIterator<Item = impl AsRef<str>>,
        admit_projection: bool,
    ) -> Result<PreparedPoolSlot, VirtualRowPoolError> {
        let mount = self
            .mounted_bundle
            .as_ref()
            .ok_or(VirtualRowPoolError::Detached)?;
        let environment = store.surface_environment(self.tree, self.surface);
        let prepared = if admit_projection {
            let bundle = program
                .bundle()
                .ok_or(VirtualRowPoolError::IncompatibleTemplate)?;
            let inherited_row_themes = theme_hashes(overrides);
            let options = BundleMountOptions {
                environment,
                inherited_row_themes: &inherited_row_themes,
                capture_properties: true,
                ..Default::default()
            };
            let replacement = !std::ptr::eq(program, &*self.program);
            let (prepared, _) = store
                .prepare_mount(self.token, |store| {
                    super::bundle::with_options(program, store, options, |store, options| {
                        mount.prepare_row_reload(
                            bundle,
                            &self.template,
                            (tree, store),
                            options,
                            replacement,
                        )
                    })
                    .map_err(|error| self.bundle_source_error(&program.source, error).into())
                })
                .map_err(BlueprintError::from)?;
            if !mount.row_reload_compatible(&prepared) {
                return Err(VirtualRowPoolError::IncompatibleTemplate);
            }
            Some(prepared)
        } else {
            None
        };
        Ok(PreparedPoolSlot(PoolUpdate::Bundle {
            prepared,
            environment,
        }))
    }

    fn check_pool_compatibility(
        &self,
        tree: &UiTree,
        plan: &PreparedApply,
    ) -> Result<(), VirtualRowPoolError> {
        let compatible = plan.plan.desired.as_ref().is_none_or(|desired| {
            desired.watched.is_empty()
                && desired.watched_rows.is_empty()
                && self.instances.retired(&desired.instances).next().is_none()
                && self.compatible_pool_children(tree, &desired.nodes.0)
        });
        compatible
            .then_some(())
            .ok_or(VirtualRowPoolError::IncompatibleTemplate)
    }

    fn compatible_pool_children(&self, tree: &UiTree, desired: &[crate::patch::Desired]) -> bool {
        let mut pending = SmallVec::<[(NodeId, &[crate::patch::Desired]); 16]>::new();
        pending.push((self.root, desired));
        while let Some((parent, desired)) = pending.pop() {
            let children = tree
                .children(parent)
                .iter()
                .filter(|&node| self.nodes.contains_key(*node));
            if children.clone().count() != desired.len() {
                return false;
            }
            for (&id, next) in children.zip(desired) {
                let old = &self.nodes[id];
                let next_node = &next.node;
                if old.identity != next_node.identity
                    || old.tag != next_node.tag
                    || old.owner != next_node.owner
                    || old.writes != next_node.writes
                    || old.text_edit != next_node.text_edit
                    || old.style.part != next_node.style.part
                {
                    return false;
                }
                pending.push((id, &next.children));
            }
        }
        true
    }

    pub(in crate::patch) fn publish_pool_slot(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        plan: PreparedPoolSlot,
    ) -> Result<(), VirtualRowPoolError> {
        match plan.0 {
            PoolUpdate::Source(plan) => {
                self.publish_apply(tree, store, *plan);
                self.reap_frame_exits(tree, store, true);
            }
            #[cfg(feature = "source")]
            PoolUpdate::Bundle {
                prepared,
                environment,
            } => {
                let mount = self.mounted_bundle.as_mut().expect("admitted native row");
                let prepared_reload = prepared.is_some();
                self.bundle_projection_error =
                    mount.update_row(tree, store, prepared, environment).err();
                if self.bundle_projection_error.is_none() && prepared_reload {
                    mount.bind_row_scope(tree, store, self.token);
                }
                self.record_bundle_updates(store);
                if let Some(error) = &self.bundle_projection_error {
                    return Err(self.bundle_error(error).into());
                }
            }
        }
        Ok(())
    }

    pub(in crate::patch) fn publish_new_pool_slot(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        (parent, active): (NodeId, bool),
        plan: PreparedNewPoolSlot,
    ) -> Result<PublishedRowFields, VirtualRowPoolError> {
        #[cfg(not(feature = "source"))]
        let _ = active;
        match plan.0 {
            NewPoolPlan::Source {
                mut plan,
                fields,
                defaults,
            } => {
                plan.plan.initial_parent = Some(parent);
                self.publish_apply(tree, store, *plan);
                let _ = self.pool_defaults(store);
                self.reap_frame_exits(tree, store, true);
                Ok((fields, defaults))
            }
            #[cfg(feature = "source")]
            NewPoolPlan::Bundle(prepared) => {
                let published = prepared
                    .publish(tree, store, (parent, self.token), active)
                    .map_err(|error| self.bundle_error(error))?;
                self.root = published.mount.root();
                let root_instance = self.root_instance();
                self.instances.set_owner(root_instance, &self.template);
                for (name, path) in published.mount.row_root_locals() {
                    self.instances
                        .insert(root_instance, name.into(), None, path);
                }
                store.set_mount_root(self.token, self.root);
                store.retain_published_mount(self.token);
                self.mounted_bundle = Some(published.mount);
                self.track_bundle_nodes(store);
                self.record_bundle_updates(store);
                Ok((published.fields, published.defaults))
            }
        }
    }

    pub(in crate::patch) fn accepts_pool_field(
        &self,
        store: &DataStore,
        path: crate::PathId,
        name: &str,
        value: &crate::UiValue,
    ) -> bool {
        #[cfg(feature = "source")]
        if let Some(mount) = &self.mounted_bundle
            && !mount.accepts_row_field(name, value)
        {
            return false;
        }
        #[cfg(not(feature = "source"))]
        let _ = name;
        store.is_writable(path) && store.can_set_value(path, value)
    }

    pub(in crate::patch) fn accepts_pool_write(
        &self,
        store: &DataStore,
        path: crate::PathId,
        value: &crate::UiValue,
    ) -> bool {
        #[cfg(feature = "source")]
        if let Some(mount) = &self.mounted_bundle
            && !mount.accepts_row_write(path, value)
        {
            return false;
        }
        store.is_writable(path) && store.can_set_value(path, value)
    }

    pub(in crate::patch) fn suspend_pool_slot(&mut self, tree: &mut UiTree, store: &mut DataStore) {
        self.unbind_visuals(tree);
        #[cfg(feature = "source")]
        if let Some(mount) = &mut self.mounted_bundle {
            mount.suspend_row(tree, store);
        }
        #[cfg(not(feature = "source"))]
        let _ = store;
    }

    pub(in crate::patch) fn pool_has_pending_projection(
        &self,
        tree: &UiTree,
        store: &DataStore,
    ) -> bool {
        #[cfg(feature = "source")]
        if let Some(mount) = &self.mounted_bundle {
            return mount.row_has_pending_projection(
                tree,
                store,
                store.surface_environment(self.tree, self.surface),
            );
        }
        let mut pending = false;
        self.visit_pending_binding_nodes(tree, store, |_, _| true, |_| pending = true);
        pending
    }

    pub(in crate::patch) fn pool_needs_frame_projection(
        &self,
        tree: &UiTree,
        store: &DataStore,
    ) -> bool {
        #[cfg(feature = "source")]
        if self.mounted_bundle.is_some() && self.program.sandbox.is_none() {
            return self.pool_has_pending_projection(tree, store);
        }
        #[cfg(not(feature = "source"))]
        let _ = (tree, store);
        true
    }

    pub(in crate::patch) fn rebase_pool_effects(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
    ) {
        #[cfg(feature = "source")]
        if let Some(mount) = &mut self.mounted_bundle {
            mount.rebase_row_effects(tree);
            return;
        }
        #[cfg(not(feature = "source"))]
        let _ = tree;
        for id in self.nodes.keys() {
            store.rebase_effect_bindings(self.tree, id);
        }
    }
}
