use super::{
    ApplyMode, MountedBlueprint, PreparedApply, ReloadPlan, Span, ThemeOverrides,
    presentation_spans,
};
use crate::DataStore;
use crate::patch::{
    CompiledModule, EnvironmentScope, MountOptions, ThemeStack, VirtualAdapters,
    row_pool::{InitialRowSeed, RowDefault, VirtualRowPoolError},
};
use fret_core::{NodeId, UiTree};
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;
use smol_str::SmolStr;
use std::sync::Arc;

pub(in crate::patch) struct PreparedPoolSlot(PreparedApply);

impl std::fmt::Debug for PreparedPoolSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreparedPoolSlot").finish_non_exhaustive()
    }
}

impl PreparedPoolSlot {
    pub(in crate::patch) fn closing_layers(&self) -> impl Iterator<Item = NodeId> + '_ {
        self.0.closing_layers.iter().copied()
    }

    pub(in crate::patch) fn attach_to(&mut self, parent: NodeId) {
        let super::ApplyPlan::Reconcile(plan) = &mut self.0.plan else {
            unreachable!("initial row slot must reconcile children");
        };
        plan.initial_parent = Some(parent);
    }

    pub(in crate::patch) fn row_template(&self) -> RowTemplateCandidate<'_> {
        let roots = &self.0.desired_tree().expect("initial row template").nodes.0;
        RowTemplateCandidate {
            roots,
            program: self.0.replacement.as_deref().expect("initial row program"),
        }
    }
}

/// The expanded, fixed row structure before any Core nodes are created.
#[doc(hidden)]
#[derive(Debug)]
pub struct RowTemplateCandidate<'a> {
    roots: &'a [crate::patch::Desired],
    program: &'a CompiledModule,
}

#[doc(hidden)]
#[derive(Debug)]
pub struct RowTemplatePart<'a> {
    node: &'a crate::patch::MountedNode,
    program: &'a CompiledModule,
    path: SmallVec<[usize; 8]>,
}

impl RowTemplateCandidate<'_> {
    pub fn parts(&self) -> impl Iterator<Item = RowTemplatePart<'_>> {
        let mut pending: SmallVec<[_; 8]> = self
            .roots
            .iter()
            .enumerate()
            .rev()
            .map(|(index, node)| (smallvec::smallvec![index], node))
            .collect();
        std::iter::from_fn(move || {
            while let Some((path, desired)) = pending.pop() {
                pending.extend(
                    desired
                        .children
                        .iter()
                        .enumerate()
                        .rev()
                        .map(|(index, node)| {
                            let mut path = path.clone();
                            path.push(index);
                            (path, node)
                        }),
                );
                if desired.node.style.part.is_some() {
                    return Some(RowTemplatePart {
                        node: &desired.node,
                        program: self.program,
                        path,
                    });
                }
            }
            None
        })
    }
}

impl RowTemplatePart<'_> {
    pub fn name(&self) -> &str {
        self.node.style.part.as_deref().expect("authored part")
    }

    pub fn is_within(&self, parent: &Self) -> bool {
        self.path.starts_with(&parent.path)
    }

    pub fn is_unbound_text(&self, store: &mut DataStore) -> bool {
        let node = self.node;
        let spec = self.program.custom_tag(&node.tag);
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
    pub(in crate::patch) fn has_pending_pool_selectors(&self, tree: &UiTree) -> bool {
        tree.has_pending_selector_changes(|node| self.nodes.contains_key(*node))
    }

    pub(in crate::patch) fn flush_admitted_pool_selectors(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
    ) {
        if self.has_pending_pool_selectors(tree) {
            self.flush_changes(tree, store, 0);
        }
    }

    pub(in crate::patch) fn stage_pool_retirement(&self, tree: &UiTree, store: &mut DataStore) {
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
        )
        .map_err(|error| program.source.attach_error_source(error.into()))?;
        mount.theme_overrides = ThemeOverrides::Linked(themes.iter().cloned().collect());
        Ok(mount)
    }

    pub(in crate::patch) fn prepare_pool_slot(
        &self,
        tree: &mut UiTree,
        store: &mut DataStore,
        container: Option<NodeId>,
        inherited_rtl: Option<bool>,
        seed: &mut InitialRowSeed<'_>,
    ) -> Result<(PreparedPoolSlot, Box<[RowDefault]>), VirtualRowPoolError> {
        let plan = self.prepare_apply(
            tree,
            store,
            Some((Arc::clone(&self.program), &FxHashSet::default())),
            None,
            ApplyMode::PoolMount(container, inherited_rtl, seed),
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
        let (desired, definitions) = match &plan.plan {
            super::ApplyPlan::Reconcile(plan) => {
                plan.desired.as_ref().zip(plan.definitions.as_ref())
            }
            super::ApplyPlan::Styles(_) => None,
        }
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
        Ok((PreparedPoolSlot(plan), defaults.into_boxed_slice()))
    }

    pub(in crate::patch) fn prepare_pool_update(
        &self,
        tree: &mut UiTree,
        store: &mut DataStore,
        rebind: bool,
    ) -> Result<PreparedPoolSlot, VirtualRowPoolError> {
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
                    presence: !rebind,
                    controller_reconcile: rebind,
                    ..Default::default()
                },
            )
            .map_err(|error| self.source().attach_error_source(error.into()))?;
        if let super::ApplyPlan::Reconcile(plan) = &plan.plan
            && let Some(desired) = &plan.desired
            && (!desired.watched.is_empty() || !desired.watched_rows.is_empty())
        {
            return Err(VirtualRowPoolError::DynamicTemplate);
        }
        Ok(PreparedPoolSlot(plan))
    }

    pub(in crate::patch) fn prepare_pool_themes(
        &self,
        tree: &mut UiTree,
        store: &mut DataStore,
        overrides: &[SmolStr],
    ) -> Result<Option<PreparedPoolSlot>, VirtualRowPoolError> {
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
                Ok(PreparedPoolSlot(plan))
            })
            .transpose()
    }

    pub(in crate::patch) fn publish_pool_themes(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        overrides: &[SmolStr],
        prepared: Option<PreparedPoolSlot>,
    ) {
        if let Some(plan) = prepared {
            self.publish_pool_slot(tree, store, plan);
        }
        if !matches!(&self.theme_overrides, ThemeOverrides::Linked(current) if current.as_ref() == overrides)
        {
            self.theme_overrides = ThemeOverrides::Linked(overrides.into());
        }
    }

    pub(in crate::patch) fn prepare_pool_reload(
        &self,
        tree: &mut UiTree,
        store: &mut DataStore,
        program: &Arc<CompiledModule>,
        spans: &FxHashMap<Span, Span>,
        overrides: &[SmolStr],
    ) -> Result<PreparedPoolSlot, VirtualRowPoolError> {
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
        Ok(PreparedPoolSlot(plan))
    }

    fn check_pool_compatibility(
        &self,
        tree: &UiTree,
        plan: &PreparedApply,
    ) -> Result<(), VirtualRowPoolError> {
        let compatible = match &plan.plan {
            super::ApplyPlan::Styles(plan) => plan
                .changed
                .iter()
                .all(|(id, state, _)| self.nodes[*id].style.part == state.part),
            super::ApplyPlan::Reconcile(plan) => plan.desired.as_ref().is_none_or(|desired| {
                desired.watched.is_empty()
                    && desired.watched_rows.is_empty()
                    && self.instances.retired(&desired.instances).next().is_none()
                    && self.compatible_pool_children(tree, &desired.nodes.0)
            }),
        };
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
    ) {
        let initial = self.root == NodeId::default();
        self.publish_apply(tree, store, plan.0);
        if initial {
            let _ = self.pool_defaults(store);
        }
        self.reap_frame_exits(tree, store, true);
    }

    pub(in crate::patch) fn rebase_pool_effects(&mut self, store: &mut DataStore) {
        for (id, node) in &mut self.nodes {
            if store.rebase_effect_bindings(self.tree, id) {
                if let Some(effects) = &mut node.effects {
                    effects.reset_restart_observations();
                }
                store.mount_changes_mut(self.token).queue_motion(id, false);
            }
        }
    }
}
