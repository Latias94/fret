mod admit;
mod cascade;
mod children;
mod controller;
mod lifecycle;
mod patch_apply;
pub(super) mod pool;
mod publication;
#[cfg(test)]
mod reconcile_tests;
mod refresh;

use super::admission::{self, GpuAdmissionBudget};
pub use cascade::{CascadeDeclarationTrace, CascadePropertyTrace};
use controller::resolve_row_template;
pub use controller::{
    ControllerAnchor, ControllerCandidate, ControllerProjections, MountAdmission, MountPublication,
    ResidentMountCandidate,
};

use std::sync::{Arc, OnceLock, Weak};

use fret_core::behaviors::LayerKind;
use fret_core::semantics::SemanticsNode;
use fret_core::{
    ActionId, ContextSlotValue, ContextTag, EventKind, NodeId, NodeKind, NodeStyle, PseudoState,
    SeatId, TreeId, UiTree, input::ControlKeys,
};
use rustc_hash::{FxHashMap, FxHashSet};
use slotmap::SparseSecondaryMap;
use smallvec::{SmallVec, smallvec};
use smol_str::{SmolStr, format_smolstr};

use super::configuration::{
    DragConfig, FocusConfig, LayerRequest, drag_property, focus_property, layer_property,
    patch_texture_resource_binding, sync_texture_resource,
};
use super::expand::{Expansion, Scope, StateDefaults};
use super::instances::{InstanceId, Instances};
use super::semantics::{self, LinkIndex, SemanticProperty};
use super::style::{self, find_prop, kind, patch_style_binding, selector_state};
use super::theme_scope::ThemeScope;
use super::virtual_adapter::{ViewportOwner, VirtualOccupancy};
use super::{
    CompiledModule, CustomTagSpec, Desired, MountDelta, MountOptions, MountOwnership, MountedNode,
    Property, PropertyValue, ThemeStack, VirtualAdapterError, VirtualAdapterSnapshot,
    VirtualAdapters, VirtualItemKey, VirtualKeyLease, VirtualRowLease, canonical_property,
};
use crate::asset::{ResourceStatus, binding_uri, texture_resolution};
use crate::blueprint::{
    BlueprintEntry as Entry, BlueprintNode, Parsed as Result, SourceSpan as Span, SpanCheck,
    UiBlueprint, invalid,
};
use crate::expr::NodeRefEpoch;
use crate::macros::{accessors, data_records};
use crate::sandbox::{Checked, Sandbox, ValidationIssue, ValidationKind};
use crate::schema::{context_slot_key, edge_targets};

#[derive(Debug, thiserror::Error)]
enum PatchError {
    #[error("mount node {0:?} no longer exists")]
    MissingNode(NodeId),
    #[error(transparent)]
    Tree(#[from] fret_core::TreeError),
}

fn mount_limit_issue(error: fret_core::TreeError) -> ValidationIssue {
    use crate::SandboxLimit;
    match error {
        fret_core::TreeError::MountOverlayLimit(max) => {
            SandboxLimit::Overlays.issue(max, Span::default())
        }
        fret_core::TreeError::MountTimerLimit(max) => {
            SandboxLimit::Timers.issue(max, Span::default())
        }
        error => PatchError::from(error).into(),
    }
}

impl From<PatchError> for ValidationIssue {
    fn from(error: PatchError) -> Self {
        Self {
            kind: match error {
                PatchError::MissingNode(_) => ValidationKind::MissingNode,
                PatchError::Tree(_) => ValidationKind::Blueprint,
            },
            span: Span::default(),
            message: error.to_string(),
        }
    }
}
use crate::store::{
    BindingExpr, DataStore, DroppedMounts, FlushStats, MountToken, RowWatches, StoreId,
    in_closing_layer, next_id,
};
use crate::value::{MountId, PathId, PathOrigin, UiValue};

fn refresh_node(
    tree: &mut UiTree,
    store: &mut DataStore,
    id: NodeId,
    node: &mut MountedNode,
    mount: (MountToken, &CompiledModule),
    initialize: bool,
    seeds: &mut [Option<UiValue>],
) {
    refresh_node_with_effects(
        tree,
        store,
        id,
        node,
        mount,
        (initialize, initialize, None),
        seeds,
    );
}

fn refresh_node_with_effects(
    tree: &mut UiTree,
    store: &mut DataStore,
    id: NodeId,
    node: &mut MountedNode,
    mount: (MountToken, &CompiledModule),
    (initialize, rebase, input_origin): (bool, bool, Option<(fret_core::ChangeSource, SeatId)>),
    seeds: &mut [Option<UiValue>],
) {
    let frozen = tree.is_exiting_subtree(id);
    let (source, event_seat) = input_origin.unwrap_or_else(|| tree.motion_origin());
    let routed = store.effect_seat(tree, mount.0, node.input_role.as_deref());
    let default_origin = input_origin.is_none()
        && (source, event_seat) == (fret_core::ChangeSource::Programmatic, SeatId::PRIMARY);
    let seat = if default_origin {
        routed.unwrap_or(event_seat)
    } else {
        event_seat
    };
    let origin = (source, seat);
    let mut previous_faults = SmallVec::<[_; 2]>::new();
    if !frozen {
        if let Some(effects) = &mut node.effects {
            previous_faults.extend(effects.invalid_staggers());
            if initialize && rebase {
                effects.cancel_restart_animations(tree, id);
            }
            if rebase || routed.is_none() && default_origin {
                effects.reset_restart_observations();
            }
        }
        node.sample_effects(tree, store, id, mount.0, rebase);
    }
    tree.with_cue_origin(origin, |tree| {
        if input_origin.is_some() {
            style::refresh_node_for_input(tree, store, id, node, mount, origin);
        } else {
            style::refresh_node(tree, store, id, node, mount, initialize, seeds);
        }
    });
    if !frozen {
        if let Some(effects) = &node.effects {
            let faults = effects
                .invalid_staggers()
                .filter(|fault| !previous_faults.contains(fault));
            store.record_animation_delay_faults(faults.count() as u64);
        }
        sync_texture_resource(tree, store, id, node, mount.0);
    }
}

data_records! {
    [PartialEq, Eq] enum Change { Spawned, Properties, Removed, }
    [PartialEq, Eq] enum SessionCompatibility { Preserve, Reset, ReplaceOccupant, }
    [Default] struct SessionResets {
        nodes: FxHashSet<NodeId>, focus: SmallVec<[(SeatId, NodeId); 1]>, reload: ReloadPlan,
        reversing: SmallVec<[NodeId; 4]>,
        #[cfg(feature = "hot-reload")]
        reasons: FxHashMap<NodeId, super::ReloadResetReason>,
        #[cfg(feature = "hot-reload")]
        changed_routes: FxHashSet<NodeId>,
        choreography: Option<super::choreography::Plan>,
    }
}

impl MountedNode {
    fn sample_effects(
        &mut self,
        tree: &UiTree,
        store: &mut DataStore,
        id: NodeId,
        mount: MountToken,
        rebase: bool,
    ) {
        let mut keys = SmallVec::<[_; 2]>::new();
        let mut winners = SmallVec::<[_; 2]>::new();
        let mut reads = SmallVec::<[_; 2]>::new();
        reads.extend(self.focus_request.as_deref().cloned());
        for (index, Property(_, value, _)) in self.rules.props.iter().enumerate().rev() {
            if self.rules.applies(index)
                && let PropertyValue::Declaration(_, effect) = value
                && let Some(key) = effect.playback_key()
                && !keys.contains(&key)
            {
                keys.push(key);
                winners.push(index);
                reads.extend(effect.inputs().cloned());
            }
        }
        drop(keys);
        store.replace_effect_bindings(tree, id, reads, (mount, self.max_string_bytes), rebase);
        let max_bytes = self.max_string_bytes.unwrap_or(usize::MAX);
        for index in winners {
            if let PropertyValue::Declaration(_, effect) = &mut self.rules.props[index].1 {
                effect.sample_inputs(tree, store, id, max_bytes);
            }
        }
    }

    fn transparent_reload_container(&self) -> bool {
        self.identity.ordinal.is_some()
            && self.tag == "box"
            && self.presence.is_none()
            && self.style.part.is_none()
            && !self.host_container
            && !self.button_container
    }

    accessors! {
        fn session_compatibility(&self, next: &Self, ancestor_reset: bool, positional: bool, stable_leaf: bool, resets: &SessionResets) -> SessionCompatibility = {
            use SessionCompatibility::*;
            if self.tag != next.tag || self.owner != next.owner || self.writes != next.writes || self.text_edit != next.text_edit {
                return ReplaceOccupant;
            }
            let same = if resets.reload.is_structural() {
                stable_leaf || !positional && next.identity.ordinal.is_none()
            } else {
                let span = resets.reload.compatible_spans().and_then(|spans| spans.get(&self.span)).copied().unwrap_or(self.span);
                self.identity == next.identity && span == next.span
            };
            if same && !ancestor_reset {
                Preserve
            } else {
                Reset
            }
        };
        pub(super) fn properties(&self) -> impl DoubleEndedIterator<Item = (usize, &Property)> = {
            let inline_start = self.rules.props.len();
            let active_start = inline_start + self.props.len();
            self.rules.props.iter().enumerate().filter(|(index, _)| self.rules.applies(*index))
                .chain(self.props.iter().enumerate().map(move |(index, prop)| (inline_start + index, prop)))
                .chain(self.active.iter().enumerate().map(move |(index, prop)| (active_start + index, prop)))
        };
        pub(super) fn asset_binding(&self, store: &DataStore, property: &str) -> Option<PathId> = {
            let prop = canonical_property(&self.tag, property);
            let (_, Property(_, PropertyValue::Bound(BindingExpr::Direct(path)), _)) =
                self.properties().rfind(|(_, Property(name, ..))| name == prop)?
            else { return None; };
            (store.origin(*path) == Some(PathOrigin::Asset)).then_some(*path)
        };
        fn sync_selector_states(&mut self, tree: &UiTree, id: NodeId, actual: PseudoState) -> bool = {
            self.sync_selector_states_with_seeds(tree, id, actual, &mut [])
        };
        fn sync_selector_states_with_seeds(&mut self, tree: &UiTree, id: NodeId, actual: PseudoState, seeds: &mut [Option<UiValue>]) -> bool = {
            if self.forced.as_deref().is_some_and(|(owner, _)| !owner.is_live_in(tree)) {
                self.forced = None;
            }
            self.style.pseudo = self.forced.as_deref().map_or(actual, |(_, state)| *state);
            self.rules.sync(&self.tag, &self.style, Some((tree, id)), seeds)
        };
    }
}

pub(super) type ActiveProps = SmallVec<[(SmolStr, UiValue); 2]>;

/// Controller policy for bindings inside a retained subtree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubtreeBindings {
    /// Follow the authored presence value when admitting input.
    FollowVisibility,
    /// Keep input active while the presence presentation changes.
    KeepActive,
    /// Suspend input independently of the current visual sample.
    Suspend,
}

data_records! { [Default] pub(crate) struct MountChanges {
    pub(crate) structural_dirty: bool,
    pub(crate) privacy_dirty: bool,
    fact_privacy_generation: u64,
    values: FxHashMap<NodeId, ActiveProps>, pending: FxHashMap<NodeId, Change>,
    semantics: FxHashMap<NodeId, SmallVec<[SemanticProperty; 2]>>,
    proposed_parts: FxHashMap<NodeId, UiValue>,
    parts_changed: FxHashSet<NodeId>, reordered: FxHashSet<NodeId>,
    dirty_parents: FxHashSet<NodeId>,
    sessions_reset: FxHashSet<NodeId>, track_changes: bool, configuration: FxHashMap<NodeId, bool>,
    motion_dirty: FxHashSet<NodeId>,
    selector_attrs: Arc<FxHashSet<SmolStr>>, rtl_rules: bool, live_binding_parts: Box<[&'static str]>,
    subtree_bindings: FxHashMap<NodeId, SubtreeBindings>,
    presence_changed: SmallVec<[NodeId; 4]>, presence: FxHashMap<NodeId, super::PresenceProperties>,
    material_layouts: FxHashMap<NodeId, crate::asset::material::MaterialLayoutDigest>,
    pub(crate) proved_containers: FxHashSet<NodeId>,
} }
impl MountChanges {
    pub(super) fn set_material_layout(
        &mut self,
        id: NodeId,
        layout: Option<&crate::asset::material::MaterialLayoutDigest>,
    ) {
        if let Some(layout) = layout {
            self.material_layouts.insert(id, layout.clone());
        } else {
            self.material_layouts.remove(&id);
            self.proved_containers.remove(&id);
        }
    }

    pub(crate) fn material_layout(
        &self,
        id: NodeId,
    ) -> Option<&crate::asset::material::MaterialLayoutDigest> {
        self.material_layouts.get(&id)
    }

    pub(super) fn set_presence(&mut self, id: NodeId, presence: Option<super::PresenceProperties>) {
        if let Some(presence) = presence {
            self.presence.insert(id, presence);
        } else {
            self.presence.remove(&id);
        }
    }
    pub(crate) fn presence_property(&self, id: NodeId) -> Option<&'static str> {
        Some(self.presence.get(&id)?.primary)
    }
    pub(crate) fn presence_default_property(&self, id: NodeId) -> Option<&'static str> {
        self.presence.get(&id)?.default
    }
    accessors! {
        pub(super) fn props(&self, id: NodeId) -> &[(SmolStr, UiValue)] = self.values.get(&id).map_or(&[], |props| props.as_slice());
        pub(crate) fn prop(&self, id: NodeId, name: &str) -> Option<&UiValue> = find_prop(self.props(id), name);
        pub(crate) fn drives_selector(&self, name: &str) -> bool = name.starts_with("@fact:") || self.selector_attrs.contains(name)
            || self.rtl_rules && name == "direction" || name == "part";
        pub(crate) fn keeps_bindings(&self, id: NodeId) -> bool =
            self.subtree_bindings.get(&id) == Some(&SubtreeBindings::KeepActive)
            || !self.live_binding_parts.is_empty() && self.prop(id, "part").and_then(UiValue::as_str)
                .is_some_and(|name| self.live_binding_parts.contains(&name));
        pub(crate) fn suspends_bindings(&self, id: NodeId) -> bool =
            self.subtree_bindings.get(&id) == Some(&SubtreeBindings::Suspend);
        pub(crate) fn changed(&mut self, id: NodeId) -> () = { self.record(id, Change::Properties); };
        fn part_changed(&mut self, id: NodeId) -> () = {
            if self.track_changes && self.pending.get(&id) != Some(&Change::Spawned) {
                self.parts_changed.insert(id);
            }
            self.changed(id);
        };
        fn record(&mut self, id: NodeId, change: Change) -> () = {
            if self.track_changes { self.pending.entry(id).or_insert(change); }
        };
    }
    pub(super) fn mark_semantics(&mut self, id: NodeId, field: SemanticProperty) {
        let pending = self.semantics.entry(id).or_default();
        if !pending.contains(&field) {
            pending.push(field);
        }
    }
    pub(super) fn queue_configuration(&mut self, id: NodeId) {
        self.queue_configuration_from(id, false);
    }
    pub(crate) fn queue_configuration_from(&mut self, id: NodeId, layout_feedback: bool) {
        self.configuration
            .entry(id)
            .and_modify(|pending| *pending &= layout_feedback)
            .or_insert(layout_feedback);
    }
    pub(crate) fn patch_style_binding(
        &self,
        tree: &mut UiTree,
        id: NodeId,
        prop: &str,
        value: &UiValue,
    ) -> Option<bool> {
        if let Some(changed) = patch_texture_resource_binding(tree, id, prop, value) {
            return Some(changed);
        }
        if prop == "value" && matches!(tree.kind(id), Some(NodeKind::RichText(_))) {
            return Some(super::rich_text::apply(tree, id, value));
        }
        patch_style_binding(tree, id, self.props(id), prop, value)
    }
    pub(crate) fn queue_motion(&mut self, id: NodeId, layout_feedback: bool) {
        self.motion_dirty.insert(id);
        self.queue_configuration_from(id, layout_feedback);
    }

    pub(super) fn replace(&mut self, id: NodeId, values: ActiveProps, effects_changed: bool) {
        self.changed(id);
        let old = self.props(id);
        if old != values.as_slice() || effects_changed {
            let has_layer =
                find_prop(old, "layer").is_some() || find_prop(&values, "layer").is_some();
            let configure = old.iter().chain(&values).any(|(name, _)| {
                (self.presence_property(id) == Some(name.as_str())
                    || self.configuration_property(name, has_layer))
                    && find_prop(old, name) != find_prop(&values, name)
            });
            let changed: SmallVec<[_; 2]> = old
                .iter()
                .chain(&values)
                .filter_map(|(name, _)| SemanticProperty::from_name(name))
                .filter(|field| find_prop(old, field.name()) != find_prop(&values, field.name()))
                .collect();
            for field in changed {
                self.mark_semantics(id, field);
            }
            if configure {
                self.queue_configuration(id);
            }
            self.values.insert(id, values);
        }
    }
    pub(crate) fn update_binding(
        &mut self,
        id: NodeId,
        prop: &str,
        value: &UiValue,
        layout_feedback: bool,
    ) {
        if prop == "part" {
            if self.prop(id, prop).is_some_and(|current| current != value) {
                self.proposed_parts.insert(id, value.clone());
                self.queue_configuration_from(id, layout_feedback);
            } else if self.proposed_parts.remove(&id).is_some() && !self.proposed_parts.is_empty() {
                self.queue_configuration_from(id, layout_feedback);
            }
            return;
        }
        self.publish_binding(id, prop, value, layout_feedback);
    }

    fn publish_binding(&mut self, id: NodeId, prop: &str, value: &UiValue, layout_feedback: bool) {
        let is_presence = self.presence_property(id) == Some(prop);
        if let Some((_, current)) = self
            .values
            .get_mut(&id)
            .and_then(|props| props.iter_mut().find(|(name, _)| name == prop))
            && current != value
        {
            current.clone_from(value);
            if is_presence {
                self.presence_changed.push(id);
            }
            if let Some(field) = SemanticProperty::from_name(prop) {
                self.mark_semantics(id, field);
            }
            if prop != "part"
                && (is_presence
                    || self.configuration_property(prop, self.prop(id, "layer").is_some()))
            {
                self.queue_configuration_from(id, layout_feedback);
            }
            self.changed(id);
        }
    }
    fn configuration_property(&self, prop: &str, has_layer: bool) -> bool {
        self.drives_selector(prop)
            || matches!(
                prop,
                "class"
                    | "@caller-class"
                    | "material"
                    | "tooltip"
                    | "key-context"
                    | "animation-delay"
            )
            || prop.starts_with("class:")
            || context_slot_key(prop).is_some()
            || drag_property(prop)
            || focus_property(prop)
            || layer_property(prop) && (prop == "layer" || has_layer)
    }
    accessors! {
        fn remove(&mut self, id: NodeId, host_container: bool) -> () = {
            self.values.remove(&id);
            self.presence.remove(&id);
            self.material_layouts.remove(&id);
            self.proposed_parts.remove(&id);
            self.parts_changed.remove(&id);
            self.reordered.remove(&id);
            self.dirty_parents.remove(&id);
            self.semantics.remove(&id);
            self.configuration.remove(&id);
            self.motion_dirty.remove(&id);
            self.subtree_bindings.remove(&id);
            if self.track_changes {
                self.sessions_reset.remove(&id);
                if self.pending.remove(&id) != Some(Change::Spawned) || host_container {
                    self.pending.insert(id, Change::Removed);
                }
            }
        };
    }
}

#[derive(Debug)]
enum ThemeOverrides {
    Entry(Box<[SmolStr]>),
    Linked(Box<[SmolStr]>),
}

impl ThemeOverrides {
    fn names<'a>(
        &'a self,
        program: &'a CompiledModule,
    ) -> impl Iterator<Item = &'a SmolStr> + Clone {
        let (names, entry) = match self {
            Self::Entry(names) => (names, true),
            Self::Linked(names) => (names, false),
        };
        names.iter().filter_map(move |name| {
            if entry {
                program.resolve_entry_theme(name)
            } else {
                Some(name)
            }
        })
    }
}

data_records! {
    /// The compiled source and retained node identities for one mounted template.
    ///
    /// Dropping the handle schedules store cleanup for the next flush, mount, or path update.
    /// Call [`Self::unmount`] to also remove the subtree from its owning tree.
    [] pub struct MountedBlueprint {
        tree: TreeId, store: StoreId, root: NodeId, surface: NodeId, template: SmolStr, namespace: MountId, program: Arc<CompiledModule>,
        nodes: SparseSecondaryMap<NodeId, MountedNode>, token: MountToken, themes: ThemeStack,
        theme_overrides: ThemeOverrides,
        links: Option<Box<LinkIndex>>, dropped_mounts: Weak<DroppedMounts>,
        layers: FxHashMap<NodeId, Option<LayerRequest>>, layer_surface: Option<NodeId>, rtl: bool, root_rtl: bool,
        focus_rules: FxHashMap<NodeId, FocusConfig>, drag_rules: FxHashMap<NodeId, DragConfig>,
        key_contexts: FxHashSet<NodeId>,
        instances: Instances,
        node_instances: SparseSecondaryMap<NodeId, InstanceId>,
        root_theme: ThemeScope,
        lifetime: Arc<()>,
        exiting: FxHashSet<NodeId>,
        retiring_layers: FxHashSet<NodeId>,
        exit_paint: FxHashSet<NodeId>,
        deferred_presence: FxHashSet<NodeId>,
        dormant_children: FxHashSet<NodeId>,
        virtual_adapters: VirtualAdapters,
        virtual_viewports: FxHashMap<NodeId, (NodeId, ViewportOwner)>,
        virtual_rows: FxHashMap<NodeId, VirtualOccupancy>,
        virtual_write_generations: SparseSecondaryMap<NodeId, u64>,
        virtual_dirty: bool,
        #[cfg(feature = "hot-reload")]
        reload_impact: Option<super::PatchImpactReport>,
        attachment_handles: FxHashMap<super::attachments::Handle, NodeId>,
        attachment_requests: Vec<(NodeId, super::attachments::Attachment)>,
        decorators: Vec<super::DecoratorAttachment>,
        portals: super::portal::Runtime,
        gpu_live: GpuAdmissionBudget,
        gpu_retained: GpuAdmissionBudget,
        schema_admission: Option<Arc<super::MountSchemaAdmission>>,
        retired: bool,
        container_sites: FxHashMap<Span, u8>,
    }
}

impl Drop for MountedBlueprint {
    fn drop(&mut self) {
        if (self.root != NodeId::default() || self.retired)
            && let Some(dropped) = self.dropped_mounts.upgrade()
        {
            dropped.push(self.token, self.nodes.keys());
        }
    }
}

type PresenceSettlement<'a> =
    dyn FnMut(&mut UiTree, &mut DataStore, &MountedBlueprint, &[NodeId]) + 'a;

#[derive(Default)]
struct InitialMount {
    environment: Option<crate::SurfaceEnvironment>,
    input: Option<(SeatId, Vec<(SmolStr, SeatId)>)>,
}

enum ApplyMode<'seed, 'values> {
    Update,
    Reset,
    Mount(InitialMount),
    PoolMount(
        Option<NodeId>,
        Option<bool>,
        &'seed mut super::row_pool::InitialRowSeed<'values>,
    ),
}

#[cfg(feature = "hot-reload")]
type ReloadEvidenceMap = FxHashMap<NodeId, (Span, super::ReloadEvidence)>;

struct PreparedApply {
    replacement: Option<Arc<CompiledModule>>,
    container_sites: Option<FxHashMap<Span, u8>>,
    themes: Option<ThemeStack>,
    reload: ReloadPlan,
    #[cfg(feature = "hot-reload")]
    prior: Option<ReloadEvidenceMap>,
    derived: usize,
    notifications: crate::store::MountNotifications,
    closing_layers: SmallVec<[NodeId; 4]>,
    plan: ApplyPlan,
}

#[derive(Debug, Default)]
enum ReloadPlan {
    #[default]
    RuntimeUpdate,
    Unchanged,
    Compatible(FxHashMap<Span, Span>),
    Structural,
}

impl ReloadPlan {
    fn is_structural(&self) -> bool {
        matches!(self, Self::Structural)
    }

    fn compatible_spans(&self) -> Option<&FxHashMap<Span, Span>> {
        match self {
            Self::Compatible(spans) => Some(spans),
            _ => None,
        }
    }
}

struct PreparedMount {
    result: Result<PreparedApply>,
    revision: u64,
    needs_recheck: bool,
    controller_inputs: FxHashSet<PathId>,
}

enum ApplyPlan {
    Styles(PreparedStyles),
    Reconcile(PreparedReconcile),
}

struct PreparedStyles {
    changed: Vec<(NodeId, super::NodeStyleState, super::StyleRules)>,
    tokens: FxHashSet<PathId>,
    scoped_tokens: FxHashSet<PathId>,
}

struct PreparedReconcile {
    reset_state: bool,
    initial: bool,
    initial_parent: Option<NodeId>,
    interaction_limits: Option<(usize, usize)>,
    preflight_presence: bool,
    desired: Option<Box<PreparedTree>>,
    keymap: Option<Vec<fret_core::input::KeyBinding>>,
    retained: GpuAdmissionBudget,
    definitions: Option<crate::store::Definitions>,
    tokens: Option<FxHashSet<PathId>>,
}

#[derive(Default)]
struct PrepareFlags<'a> {
    presence: bool,
    controller_reconcile: bool,
    previous_candidate: Option<&'a PreparedTree>,
}

struct PreparedTree {
    nodes: DesiredForest,
    watched: FxHashSet<PathId>,
    watched_rows: RowWatches,
    has_links: bool,
    node_ref_epoch: Option<NodeRefEpoch>,
    instances: Instances,
    root_theme: ThemeScope,
    retired_tokens: Vec<PathId>,
    scoped_tokens: FxHashSet<PathId>,
    gpu: GpuAdmissionBudget,
    choreography: Option<super::choreography::Plan>,
}

// Keep staged subtrees off the debug call stack on admission failure and retirement.
struct DesiredForest(Vec<Desired>);

impl Drop for DesiredForest {
    fn drop(&mut self) {
        let mut pending = std::mem::take(&mut self.0);
        while let Some(mut node) = pending.pop() {
            pending.append(&mut node.children);
        }
    }
}

#[derive(Clone, Copy)]
struct ReconcileContext {
    ancestor_reset: bool,
    virtual_subtree: bool,
    occupant_retired: bool,
}

type RecycleClass = ((SmolStr, SmolStr, u64, usize, bool), SmolStr);

struct ReconcileChildren {
    parent: NodeId,
    old: SmallVec<[NodeId; 16]>,
    held: SmallVec<[NodeId; 4]>,
    shifted: Option<Vec<Option<usize>>>,
    reserved: FxHashSet<usize>,
    prefix: usize,
    stable_leaves: FxHashSet<usize>,
    keys: FxHashMap<super::Identity, usize>,
    recycled: FxHashMap<RecycleClass, SmallVec<[usize; 4]>>,
    desired: std::iter::Enumerate<std::vec::IntoIter<Desired>>,
    next: SmallVec<[NodeId; 16]>,
    has_external: bool,
    context: ReconcileContext,
}

impl PreparedApply {
    fn desired_tree(&self) -> Option<&PreparedTree> {
        match &self.plan {
            ApplyPlan::Reconcile(plan) => plan.desired.as_deref(),
            ApplyPlan::Styles(_) => None,
        }
    }
}

impl PreparedApply {
    fn reads_for_admission(&self, path: PathId) -> bool {
        let ApplyPlan::Reconcile(plan) = &self.plan else {
            return false;
        };
        let Some(desired) = &plan.desired else {
            return false;
        };
        desired.watched.contains(&path) || desired.watched_rows.contains_key(&path)
    }
}

fn set_controller_output(store: &mut DataStore, path: PathId, value: &UiValue) -> bool {
    if store
        .public_value(path)
        .and_then(UiValue::as_object)
        .and_then(|fields| fields.get("value"))
        == Some(value)
    {
        return false;
    }
    store.set(
        path,
        UiValue::Object(Arc::new([("value".into(), value.clone())].into())),
    )
}

impl MountedBlueprint {
    /// Retires an attachment granted by the host, independently of any source reload.
    pub fn revoke_host_attachment(
        &self,
        tree: &mut UiTree,
        store: &mut DataStore,
        slot: NodeId,
        child: NodeId,
    ) -> Result<bool> {
        self.check_owner(tree, store)?;
        self.ensure_mounted(store)?;
        if !self.is_live_node(slot)
            || self.tag(slot) != Some("host_slot")
            || self.nodes.contains_key(child)
            || tree.parent(child) != Some(slot)
        {
            return Ok(false);
        }
        self.retire_virtual_children(tree, store, &[child]);
        Ok(tree.remove_subtree(child))
    }

    /// The last successful source reload's correspondence and session decisions.
    #[cfg(feature = "hot-reload")]
    pub fn reload_impact(&self) -> Option<&super::PatchImpactReport> {
        self.reload_impact.as_ref()
    }

    #[cfg(feature = "hot-reload")]
    fn publish_reload_impact(
        &mut self,
        previous: FxHashMap<NodeId, (Span, super::ReloadEvidence)>,
        resets: &FxHashMap<NodeId, super::ReloadResetReason>,
        changed_routes: &FxHashSet<NodeId>,
    ) {
        use super::{PatchImpactReport, ReloadDecision, ReloadResources, ReloadSurvivor};
        let mut entering: Vec<_> = self
            .live_nodes()
            .filter(|node| !previous.contains_key(node))
            .collect();
        entering.sort_unstable();
        let mut survivors: Vec<_> = previous
            .into_iter()
            .map(|(id, (site, evidence))| {
                let current = self.is_live_node(id).then_some(id);
                let decision = if current.is_none() {
                    ReloadDecision::Remove
                } else {
                    resets
                        .get(&id)
                        .copied()
                        .map_or(ReloadDecision::Preserve, ReloadDecision::Reset)
                };
                ReloadSurvivor {
                    previous: id,
                    current,
                    site,
                    current_site: current.and_then(|node| self.source_span(node)),
                    evidence,
                    decision,
                    resources: ReloadResources {
                        retained_state: decision,
                        editor: decision,
                        ime: decision,
                        focus: decision,
                        capture: decision,
                        host_children: decision,
                        presence: decision,
                        event_route: if decision == ReloadDecision::Preserve
                            && changed_routes.contains(&id)
                        {
                            ReloadDecision::Reset(super::ReloadResetReason::RouteChanged)
                        } else {
                            decision
                        },
                    },
                }
            })
            .collect();
        survivors.sort_unstable_by_key(|entry| entry.previous);
        self.reload_impact = Some(PatchImpactReport {
            survivors,
            entering,
        });
    }

    pub(super) fn bind_visuals(&mut self, tree: &mut UiTree) {
        if let Some(links) = &mut self.links {
            links.bind_visuals(tree);
        }
    }

    pub(super) fn unbind_visuals(&mut self, tree: &mut UiTree) {
        if let Some(links) = &mut self.links {
            links.unbind_visuals(tree);
        }
    }

    /// Overrides visibility-based binding delivery for a live subtree of this mount.
    pub fn set_subtree_bindings(
        &self,
        store: &mut DataStore,
        node: NodeId,
        policy: SubtreeBindings,
    ) -> bool {
        if !self.is_live_node(node) || self.ensure_mounted(store).is_err() {
            return false;
        }
        let policies = &mut store.mount_changes_mut(self.token).subtree_bindings;
        match policy {
            SubtreeBindings::FollowVisibility => policies.remove(&node).is_some(),
            _ => policies.insert(node, policy) != Some(policy),
        }
    }

    /// Schedules authored children to unmount or remount at the next flush. The owning part
    /// remains mounted so controllers can retain stable IDs and semantic relationships.
    pub fn set_children_mounted(
        &mut self,
        store: &mut DataStore,
        node: NodeId,
        mounted: bool,
    ) -> bool {
        if !self.is_live_node(node) || self.ensure_mounted(store).is_err() {
            return false;
        }
        let changed = if mounted {
            self.dormant_children.remove(&node)
        } else {
            self.dormant_children.insert(node)
        };
        if changed {
            store.mount_changes_mut(self.token).structural_dirty = true;
        }
        changed
    }

    /// Resolves a row template in the declaring file's namespace. Qualified names resolve directly.
    pub fn resolve_entry_template(&self, id: NodeId, name: &str) -> Option<&str> {
        resolve_row_template(&self.program, self.nodes.get(id)?, name)
    }

    accessors! {
        /// Returns the retained root of this mount.
        pub fn root(&self) -> NodeId = self.root;
        /// Returns the surface root supplying presentation and input preferences.
        pub fn presenting_surface(&self) -> NodeId = self.surface;
        /// Returns the stateful instance in scope at an authored node, including projected slots.
        pub fn instance(&self, node: NodeId) -> Option<InstanceId> = self.node_instances.get(node).copied();
        /// The root template's local-state handle.
        pub fn root_instance(&self) -> InstanceId = InstanceId(self.token.0);
        /// Resolves a local declaration while the instance is live.
        pub fn local_path(&self, instance: InstanceId, name: &str) -> Option<PathId> =
            self.instances.get(instance, name).map(|(_, path)| path);
        /// Resolves a module-level state or computed path in an authored node's source file.
        pub fn module_local_path(&self, store: &DataStore, node: NodeId, name: &str) -> Option<PathId> = {
            self.ensure_mounted(store).ok()?;
            if !self.is_live_node(node) { return None; }
            let file = self.source_span(node)?.file_id;
            let name = self.program.source.local_name(file, name, |key| self.program.local.contains(key))?;
            store.find_path(&self.namespace.qualify(&name))
        };
        /// Resolves a local declaration only for an instance owned by `template`.
        pub fn local_path_for(&self, template: &str, instance: InstanceId, name: &str) -> Option<PathId> = {
            (self.instances.owner(instance)? == template).then_some(())?;
            self.local_path(instance, name)
        };
        /// Reads local state only for an instance owned by the named template.
        pub fn get_local_for<'a>(&self, store: &'a DataStore, template: &str, instance: InstanceId, name: &str) -> Option<&'a UiValue> = {
            self.ensure_mounted(store).ok()?;
            store.get(self.local_path_for(template, instance, name)?)
        };
        /// Writes local state only for an instance owned by the named template.
        #[must_use]
        pub fn set_local_for(&self, store: &mut DataStore, template: &str, instance: InstanceId, name: &str, value: UiValue) -> bool =
            self.ensure_mounted(store).is_ok()
                && self.local_path_for(template, instance, name).is_some_and(|path| store.set(path, value));
        /// Reads a live instance's local state from the owning store.
        pub fn get_local<'a>(&self, store: &'a DataStore, instance: InstanceId, name: &str) -> Option<&'a UiValue> = {
            self.check_store(store).ok()?;
            store.mount_changes(self.token)?;
            store.get(self.local_path(instance, name)?)
        };
        /// Writes local state to a live instance in the owning store.
        #[must_use]
        pub fn set_local(&self, store: &mut DataStore, instance: InstanceId, name: &str, value: UiValue) -> bool =
            self.check_store(store).is_ok() && store.mount_changes(self.token).is_some()
                && self.local_path(instance, name).is_some_and(|path| store.set(path, value));
        /// Returns the identity of the tree that owns the mount.
        pub fn tree_id(&self) -> TreeId = self.tree;
        /// Reports whether this mount records controller deltas in the supplied store.
        pub fn tracks_changes(&self, store: &DataStore) -> bool =
            self.store == store.id() && store.mount_changes(self.token).is_some_and(|changes| changes.track_changes);
        /// Enumerates live authored nodes for initial attachment. Animation exits are excluded.
        pub fn live_nodes(&self) -> impl Iterator<Item = NodeId> + '_ =
            self.nodes.keys().filter(|id| !self.exit_paint.contains(id));
        /// Reports whether the node is owned by the mount and has not entered exit paint.
        pub fn is_live_node(&self, id: NodeId) -> bool =
            self.nodes.contains_key(id) && !self.exit_paint.contains(&id);
        pub(crate) fn surface_token_path(&self, store: &DataStore, name: &str) -> Option<PathId> = {
            self.ensure_mounted(store).ok()?;
            store.surface_environment_path(self.tree, self.surface, name)
        };
        pub(crate) fn design_token_path(&self, store: &DataStore, node: NodeId, name: &str, fallback: Option<&str>) -> Option<PathId> = {
            self.ensure_mounted(store).ok()?;
            let scope = if node == self.root { &self.root_theme } else { &self.nodes.get(node)?.style.theme };
            let primary = scope.find_path(store, &self.namespace, name);
            if primary.is_some_and(|path| store.get(path).is_some_and(|value| *value != UiValue::Null)) { return primary; }
            fallback.and_then(|name| scope.find_path(store, &self.namespace, name)).or(primary)
        };
        pub(crate) fn source(&self) -> &Arc<UiBlueprint> = self.program.authored_source.as_ref().unwrap_or(&self.program.source);
        /// Returns the shared compiled module currently mounted.
        pub fn module(&self) -> &Arc<CompiledModule> = &self.program;
        /// The prefix for this mount's local declarations and design tokens.
        pub fn namespace(&self) -> &MountId = &self.namespace;
        pub(crate) fn sandbox(&self) -> Option<&Sandbox> = self.program.sandbox.as_ref();
        /// Resolves the authored provenance of a mounted node.
        pub fn source_span(&self, id: NodeId) -> Option<Span> =
            Some(self.program.type_tables.authored_span(self.nodes.get(id)?.span));
        /// Returns the active decorator attachments resolved by the mount.
        pub fn decorator_attachments(&self) -> &[super::DecoratorAttachment] = &self.decorators;
        /// Provides or clears the host-registered domain hit named by a portal opener.
        pub fn set_portal_domain_hit(&mut self, name: impl Into<SmolStr>, hit: Option<fret_core::behaviors::DomainHit>) -> () = self.portals.set_domain_hit(name.into(), hit);
        /// Whether this node has a lexical subscriber path for the controller output.
        pub fn has_controller_output(&self, id: NodeId, name: &str) -> bool =
            self.controller_output_path(id, name).is_some();
        /// Returns the authored tag of a mounted node.
        pub fn tag(&self, id: NodeId) -> Option<&str> = Some(self.nodes.get(id)?.tag.as_str());
        /// Resolves the write contract after template arguments and keyed row paths are projected.
        pub fn write_binding(&self, id: NodeId, property: &str) -> Option<fret_core::WriteBinding> = {
            let node = self.nodes.get(id)?;
            let property = canonical_property(&node.tag, property);
            node.writes.iter().find_map(|(name, binding)| (name == property).then_some(*binding))
        };
        /// The winning reactive declaration, independent of its evaluated value.
        pub fn read_binding(&self, id: NodeId, property: &str) -> Option<&BindingExpr> = {
            let node = self.nodes.get(id)?;
            let property = canonical_property(&node.tag, property);
            match node.properties().rfind(|(_, Property(name, ..))| name == property)?.1 {
                Property(_, PropertyValue::Bound(binding), _) => Some(binding),
                _ => None,
            }
        };
        /// Resolves the live deferred route used by input dispatch.
        pub fn event_route(&self, tree: &UiTree, id: NodeId, event: &EventKind) -> Option<super::EventRoute> = {
            if self.tree_id() != tree.id() || !self.is_live_node(id) {
                return None;
            }
            tree.authored_handler(id, event).map(super::EventRoute::Authored)
        };
        /// A request route must have a deliverable operation in the expanded handler.
        pub fn request_route(&self, tree: &UiTree, store: &DataStore, id: NodeId, event: &EventKind) -> Option<super::EventRoute> = {
            if !store.has_deliverable_event(tree, id, event) { return None; }
            self.event_route(tree, id, event)
        };
        /// Returns this element's currently authored component part.
        pub fn part(&self, id: NodeId) -> Option<&str> = self.nodes.get(id)?.style.part.as_deref();
        /// Finds a declared host slot by its literal key. Repeated keys resolve in slot order.
        pub fn host_slot(&self, key: &str) -> Option<NodeId> = self.nodes.iter().find_map(|(node, mounted)|
            (mounted.tag == "host_slot" && mounted.identity.key == key).then_some(node));
        /// Reports whether a mounted node admits host-owned children.
        pub fn is_host_container(&self, id: NodeId) -> bool = self.nodes.get(id).is_some_and(|node| node.host_container);
        /// Reports undeclared Rust attachments in node and sibling order on demand.
        pub fn check_ownership(&self, tree: &UiTree) -> impl Iterator<Item = MountOwnership> =
            std::iter::once(self.root).chain(self.nodes.keys())
                .filter(move |&id| self.tree == tree.id() && !self.is_host_container(id))
                .flat_map(move |parent| tree.children(parent).iter().copied().filter_map(move |child|
                    (!self.nodes.contains_key(child)).then_some(MountOwnership { parent, child })));
        fn check_store(&self, store: &DataStore) -> Result<()> =
            Span::default().ensure(self.store == store.id(), "mount belongs to a different DataStore");
        fn check_owner(&self, tree: &UiTree, store: &DataStore) -> Result<()> = {
            Span::default().ensure(self.tree == tree.id(), "mount belongs to a different UI tree")?;
            self.check_store(store)
        };
        /// Returns the authored value after the latest binding flush.
        pub fn active_prop(&self, store: &DataStore, id: NodeId, prop: &str) -> Option<UiValue> = {
            self.check_store(store).ok()?;
            let prop = canonical_property(self.tag(id)?, prop);
            let changes = store.mount_changes(self.token)?;
            changes.prop(id, prop).or_else(|| match prop {
                "row-gap" | "column-gap" => changes.prop(id, "gap"),
                _ => None,
            }).cloned()
        };
        /// Returns the canonical asset URI for the winning declaration, if it has an asset binding.
        pub fn asset_uri<'a>(&self, store: &'a DataStore, id: NodeId, property: &str) -> Option<&'a str> = {
            self.ensure_mounted(store).ok()?;
            let path = self.nodes.get(id)?.asset_binding(store, property)?;
            binding_uri(store.resolve_path(path)?)
        };
        /// Returns the last published status of a declared texture, even while the node is hidden.
        pub fn resource_status(&self, store: &DataStore, id: NodeId) -> Option<ResourceStatus> = {
            self.ensure_mounted(store).ok()?;
            let path = self.nodes.get(id)?.asset_binding(store, "texture")?;
            Some(texture_resolution(store.public_value(path)).status())
        };
        /// Returns applicable motion or cue declarations in ascending cascade order.
        pub fn style_declarations(&self, id: NodeId, name: &str) -> impl Iterator<Item = &[Entry]> =
            self.nodes.get(id).into_iter().flat_map(MountedNode::properties).filter_map(move |(_, Property(prop, value, _))| match value {
                PropertyValue::Declaration(entries, _) if prop == name => Some(entries.as_ref()),
                _ => None,
            });
        /// Returns the source of the last applicable authored declaration.
        pub fn property_source(&self, id: NodeId, property: &str) -> Option<Span> = {
            let node = self.nodes.get(id)?;
            let property = canonical_property(&node.tag, property);
            node.properties().rev().find_map(|(_, Property(name, _, span))| {
                let applies = name == property
                    || name == "gap" && matches!(property, "row-gap" | "column-gap")
                    || edge_targets(name).is_some_and(|(_, mut sides)| sides.any(|(_, side, _)| side == property));
                applies.then_some(*span).flatten()
            })
        };
        /// Returns the host's confirmation prompt for a sandboxed action.
        pub fn action_confirmation(&self, store: &DataStore, action: ActionId) -> Option<&str> =
            { self.check_store(store).ok()?; store.mount_changes(self.token)?; self.sandbox()?.confirmation(store.action_interner().resolve(action)?) };
        /// Drains the coalesced changes recorded with [`MountOptions::track_changes`].
        /// Returns an empty delta when tracking is disabled or the mount is not active in `store`.
        pub fn take_delta(&self, store: &mut DataStore) -> MountDelta = {
            let mut delta = MountDelta::default();
            self.take_delta_into(store, &mut delta);
            delta
        };
        /// Drains the mount changes into reusable buffers, replacing their previous contents.
        pub fn take_delta_into(&self, store: &mut DataStore, delta: &mut MountDelta) -> () = {
            delta.clear();
            if self.check_store(store).is_ok() && store.mount_changes(self.token).is_some() {
                store.mount_changes_mut(self.token).drain_delta(delta);
            } else if self.store == store.id() && let Some(retired) = store.take_retired_delta(self.token) {
                *delta = retired;
            }
        };
    }
}

impl MountChanges {
    fn take_delta(&mut self) -> MountDelta {
        let mut delta = MountDelta::default();
        self.drain_delta(&mut delta);
        delta
    }

    fn drain_delta(&mut self, delta: &mut MountDelta) {
        delta.sessions_reset.extend(self.sessions_reset.drain());
        delta.parts_changed.extend(self.parts_changed.drain());
        delta.reordered.extend(self.reordered.drain());
        delta.dirty_parents.extend(self.dirty_parents.drain());
        for (id, change) in self.pending.drain() {
            match change {
                Change::Spawned => &mut delta.spawned,
                Change::Properties => &mut delta.props_changed,
                Change::Removed => &mut delta.removed,
            }
            .push(id);
        }
        for ids in [
            &mut delta.spawned,
            &mut delta.props_changed,
            &mut delta.removed,
            &mut delta.sessions_reset,
            &mut delta.parts_changed,
            &mut delta.reordered,
            &mut delta.dirty_parents,
        ] {
            ids.sort_unstable();
        }
    }
}

impl MountedBlueprint {
    fn controller_output_path(&self, id: NodeId, name: &str) -> Option<PathId> {
        self.is_live_node(id).then_some(())?;
        self.nodes
            .get(id)?
            .controller_outputs
            .iter()
            .find_map(|(key, path)| (key == name).then_some(*path))
    }

    /// Publishes an accepted, public value from the controller that owns this live node.
    /// Consumers observe the new value when the store and mount next settle.
    pub fn publish_controller_output(
        &self,
        store: &mut DataStore,
        id: NodeId,
        name: &str,
        value: &UiValue,
    ) -> bool {
        if self.ensure_mounted(store).is_err() {
            return false;
        }
        let Some(path) = self.controller_output_path(id, name) else {
            return false;
        };
        set_controller_output(store, path, value)
    }

    #[doc(hidden)]
    pub fn pending_binding_nodes(
        &self,
        tree: &UiTree,
        store: &DataStore,
        include: impl FnMut(NodeId, &str) -> bool,
    ) -> SmallVec<[NodeId; 16]> {
        store.pending_binding_nodes(tree, self.token, include)
    }

    #[doc(hidden)]
    pub fn evaluate_controller_property(
        &self,
        store: &mut DataStore,
        id: NodeId,
        property: &str,
    ) -> Option<UiValue> {
        let node = self.nodes.get(id)?;
        let (_, Property(_, value, _)) = node
            .properties()
            .rfind(|(_, Property(key, ..))| key == property)?;
        Some(value.evaluate(store, node.max_string_bytes))
    }

    /// Publishes a controller sample after checking the descriptor's linked value type.
    pub fn publish_typed_controller_output(
        &self,
        store: &mut DataStore,
        id: NodeId,
        name: &str,
        value: &UiValue,
    ) -> bool {
        self.nodes.get(id).is_some_and(|node| {
            self.program
                .type_tables
                .accepts_controller_output(node.span, name, value)
        }) && self.publish_controller_output(store, id, name, value)
    }
    pub(super) fn pool_defaults(&self, store: &mut DataStore) -> Option<Box<[(PathId, UiValue)]>> {
        store.pool_defaults(self.token)
    }

    pub(super) fn record_session_reset(&self, store: &mut DataStore) {
        let changes = store.mount_changes_mut(self.token);
        if changes.track_changes {
            changes.sessions_reset.extend(self.live_nodes());
        }
    }

    pub(super) fn queue_focus_configuration(&self, store: &mut DataStore) {
        let changes = store.mount_changes_mut(self.token);
        for &node in self.focus_rules.keys() {
            changes.queue_configuration(node);
        }
    }

    /// Cancels this mount's authored edits and reinitializes document and instance state
    /// from the current declarations. Tracked mounts report resets to attached controllers.
    pub fn hard_reset_state(&mut self, tree: &mut UiTree, store: &mut DataStore) -> Result<()> {
        self.check_owner(tree, store)?;
        self.ensure_mounted(store)?;
        self.apply(tree, store, None, None, ApplyMode::Reset, None)
            .map(|_| ())
            .map_err(|error| self.source().attach_error_source(error.into()))
    }

    pub(crate) fn ensure_mounted(&self, store: &DataStore) -> Checked<()> {
        self.check_store(store)?;
        if store.mount_changes(self.token).is_none() {
            return Err(ValidationIssue {
                kind: ValidationKind::Unmounted,
                span: Span::default(),
                message: "blueprint has been unmounted".into(),
            });
        }
        Ok(())
    }
    /// Selects the seat whose device prompts this mount presents.
    pub fn set_presentation_seat(
        &self,
        tree: &UiTree,
        store: &mut DataStore,
        seat: SeatId,
    ) -> Result<()> {
        self.check_owner(tree, store)?;
        self.ensure_mounted(store)?;
        self.ensure_root(tree)?;
        store.register_mount_input(tree, self.token, self.surface, seat, &[]);
        store.set_mount_input_seat(tree, self.token, seat);
        Ok(())
    }

    /// Returns the effective authored seat role for a live node in this mount.
    pub fn input_seat_role(&self, node: NodeId) -> Option<&str> {
        if node == self.root {
            self.program.template_input_role(&self.template)
        } else {
            self.is_live_node(node).then_some(())?;
            self.nodes.get(node)?.input_role.as_deref()
        }
    }

    /// Resolves a live node's role through the mount's current host bindings.
    /// Unannotated nodes use the mount's presentation seat.
    pub fn input_seat(&self, tree: &UiTree, store: &DataStore, node: NodeId) -> Option<SeatId> {
        self.check_owner(tree, store).ok()?;
        self.ensure_mounted(store).ok()?;
        (tree.kind(node).is_some() && (node == self.root || self.is_live_node(node)))
            .then_some(())?;
        match self.input_seat_role(node) {
            Some(role) => store.mount_input_role_seat(self.token, role),
            None => Some(store.mount_presentation_seat(self.token)),
        }
    }

    /// Resolves the live seat for an authored scope boundary.
    pub fn input_scope_seat(
        &self,
        tree: &UiTree,
        store: &DataStore,
        node: NodeId,
    ) -> Option<SeatId> {
        self.check_owner(tree, store).ok()?;
        self.ensure_mounted(store).ok()?;
        tree.kind(node)?;
        store.live_mount_input_role_seat(tree, self.token, self.input_seat_role(node)?)
    }

    /// Rebinds a declared input role to a seat for this mounted instance.
    pub fn set_input_role(
        &self,
        tree: &UiTree,
        store: &mut DataStore,
        role: &str,
        seat: SeatId,
    ) -> Result<()> {
        self.check_owner(tree, store)?;
        self.ensure_mounted(store)?;
        self.ensure_root(tree)?;
        if !store.set_mount_input_role(tree, self.token, role, seat) {
            return Err(invalid(
                Span::default(),
                format!("unknown input seat role `{role}`"),
            ));
        }
        Ok(())
    }

    /// Rebinds this retained mount's input and motion preferences to a live presenting root.
    pub fn set_presentation_surface(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        surface: NodeId,
    ) -> Result<FlushStats> {
        self.check_owner(tree, store)?;
        self.ensure_mounted(store)?;
        self.ensure_root(tree)?;
        tree.kind(surface)
            .ok_or_else(|| ValidationIssue::from(PatchError::MissingNode(surface)))?;
        store.register_mount_input(tree, self.token, self.surface, SeatId::PRIMARY, &[]);
        store.set_mount_input_surface(tree, self.token, surface);
        self.flush(tree, store)
    }

    /// Reads the settled presence value for a node in this mount.
    pub fn presence_value<'a>(&self, store: &'a DataStore, id: NodeId) -> Option<&'a UiValue> {
        let changes = store.mount_changes(self.token)?;
        changes.prop(id, changes.presence_property(id)?)
    }

    /// Settles bindings and structural changes owned by this mount.
    pub fn flush(&mut self, tree: &mut UiTree, store: &mut DataStore) -> Result<FlushStats> {
        store.reap_dropped_mounts();
        if self.can_flush_layout_directly(tree, store)
            && store.can_publish_layout_directly(tree, Some(self.token), false)
        {
            let mut publication = store.begin_publication();
            publication.start_atomic_publish([]);
            let stats = tree.defer_observer_invalidations(|tree| {
                publication.sync_tree_language(tree);
                let stats = self.flush_changes(tree, &mut publication, 0);
                if publication.settle_focus_requests(tree, Some(tree.interaction_root(self.root))) {
                    self.refresh_selectors(tree, &mut publication);
                }
                publication.finish_publication(tree);
                stats
            });
            tree.flush_observer_invalidations();
            return Ok(stats);
        }
        self.flush_retained(tree, store, &mut |_, _, _, _| {}, true)
    }

    fn can_flush_layout_directly(&self, tree: &UiTree, store: &DataStore) -> bool {
        self.program.sandbox.is_none()
            && !self.program.has_compositing
            && self.program.choreography.is_empty()
            && self.gpu_admission_budget() == GpuAdmissionBudget::default()
            && self.exiting.is_empty()
            && self.retiring_layers.is_empty()
            && self.deferred_presence.is_empty()
            && !self.virtual_dirty
            && !self.retired
            && self.check_owner(tree, store).is_ok()
            && self.ensure_root(tree).is_ok()
            && !store.has_staged_structural_changes(self.token)
            && tree.layers().paint_order().next().is_none()
            && self
                .next_theme_stack(
                    &self.program,
                    store,
                    self.theme_overrides.names(&self.program),
                )
                .is_none()
            && store.mount_changes(self.token).is_some_and(|changes| {
                !changes.structural_dirty
                    && !changes.privacy_dirty
                    && changes.configuration.is_empty()
                    && changes.semantics.is_empty()
                    && changes.proposed_parts.is_empty()
                    && changes.motion_dirty.is_empty()
                    && changes.presence_changed.is_empty()
            })
    }

    /// Reports the compatibility fallbacks selected when this mount was admitted.
    pub fn schema_compat_warnings(&self) -> &[super::SchemaCompatWarning] {
        self.schema_admission
            .as_ref()
            .map_or(&[], |admission| &admission.warnings)
    }

    /// Stages an adapter revision for the next reconcile.
    pub fn set_virtual_adapter(
        &mut self,
        id: impl Into<SmolStr>,
        snapshot: impl Into<VirtualAdapterSnapshot>,
    ) -> std::result::Result<(), VirtualAdapterError> {
        self.virtual_adapters.insert(id, snapshot)?;
        self.virtual_dirty = true;
        Ok(())
    }

    /// Captures a provider key for a later persisted pin or reveal request.
    pub fn lease_virtual_key(
        &mut self,
        adapter: &str,
        key: VirtualItemKey,
    ) -> std::result::Result<Option<VirtualKeyLease>, VirtualAdapterError> {
        self.virtual_adapters.lease_key(adapter, key)
    }

    /// Resolves a captured request against the latest staged revision of its provider.
    pub fn resolve_virtual_key_lease(
        &self,
        adapter: &str,
        lease: &VirtualKeyLease,
    ) -> std::result::Result<Option<(usize, Option<usize>)>, VirtualAdapterError> {
        self.virtual_adapters.resolve_key_lease(adapter, lease)
    }

    /// Stages detachment. An active site must select another owner before this can publish.
    pub fn remove_virtual_adapter(&mut self, id: &str) -> bool {
        let changed = self.virtual_adapters.remove(id);
        self.virtual_dirty |= changed;
        changed
    }

    /// Returns the snapshot last published for an active host viewport.
    pub fn virtual_viewport_snapshot(&self, viewport: NodeId) -> Option<&VirtualAdapterSnapshot> {
        self.is_live_node(viewport).then_some(())?;
        self.virtual_viewports.get(&viewport)?.1.snapshot.as_ref()
    }

    /// Captures the logical occupant of an authored virtual row before a deferred operation.
    pub fn virtual_row_lease(&self, tree: &UiTree, root: NodeId) -> Option<VirtualRowLease> {
        let occupancy = self.virtual_rows.get(&root)?;
        (tree.id() == self.tree
            && tree.parent(root) == Some(occupancy.parent)
            && self.is_live_node(root)
            && occupancy.lease.occupant().is_live_in(tree))
        .then_some(occupancy.lease)
    }

    /// Checks the captured occupant immediately before routing a deferred operation.
    pub fn accepts_virtual_row_lease(&self, tree: &UiTree, lease: VirtualRowLease) -> bool {
        self.virtual_row_lease(tree, lease.occupant().node) == Some(lease)
    }

    /// Captures the current occupant owning an endpoint, such as an editor or drop target.
    pub fn virtual_row_lease_for_node(
        &self,
        tree: &UiTree,
        node: NodeId,
    ) -> Option<VirtualRowLease> {
        (tree.id() == self.tree && self.is_live_node(node)).then_some(())?;
        let root = std::iter::successors(Some(node), |&node| tree.parent(node))
            .find(|node| self.virtual_rows.contains_key(node))?;
        self.virtual_row_lease(tree, root)
    }

    /// Returns the published partition of a mounted cell root.
    pub fn virtual_cell_region(&self, tree: &UiTree, root: NodeId) -> Option<super::VirtualRegion> {
        self.virtual_row_lease(tree, root)?;
        self.virtual_rows.get(&root)?.row.region
    }

    /// Returns the business key of the current occupant of a retained row or cell root.
    pub fn virtual_item_key(&self, tree: &UiTree, root: NodeId) -> Option<&super::VirtualItemKey> {
        self.virtual_row_lease(tree, root)?;
        Some(&self.virtual_rows.get(&root)?.row.key)
    }

    /// Captures a key only if the row belongs to this provider generation.
    pub fn lease_virtual_row_key(
        &mut self,
        tree: &UiTree,
        root: NodeId,
        adapter: &str,
        generation: u64,
    ) -> std::result::Result<Option<VirtualKeyLease>, VirtualAdapterError> {
        if self.virtual_row_lease(tree, root).is_none() {
            return Ok(None);
        }
        let row = &self.virtual_rows[&root].row;
        if row.adapter != adapter
            || row.generation != generation
            || self
                .virtual_adapters
                .get(adapter)
                .is_none_or(|snapshot| snapshot.generation() != generation)
        {
            return Ok(None);
        }
        self.lease_virtual_key(adapter, row.key.clone())
    }

    /// Stamps a deferred write from a live source inside a virtual row or cell.
    pub fn virtual_write_scope(
        &self,
        tree: &UiTree,
        store: &DataStore,
        source: NodeId,
        path: PathId,
    ) -> Option<super::VirtualWriteScope> {
        if store.id() != self.store
            || tree.id() != self.tree
            || !self.is_live_node(source)
            || !self
                .nodes
                .get(source)?
                .writes
                .iter()
                .any(|(_, binding)| binding.path == path)
        {
            return None;
        }
        let lease = self.virtual_row_lease_for_node(tree, source)?;
        self.virtual_rows.get(&lease.occupant().node)?.write_scope(
            store,
            source,
            *self.virtual_write_generations.get(source)?,
            path,
        )
    }

    /// Checks that a virtual writer still belongs to the live projected scope.
    pub fn accepts_virtual_write_scope(
        &self,
        tree: &UiTree,
        store: &DataStore,
        source: NodeId,
        scope: &super::VirtualWriteScope,
    ) -> bool {
        self.virtual_write_scope(tree, store, source, scope.path())
            .as_ref()
            == Some(scope)
    }

    /// Captures a host write when draining it, before the source can be rebound.
    /// Accepts either a raw tree action or a canonical action returned by `DataStore`.
    pub fn virtual_write_scope_for_action(
        &self,
        tree: &UiTree,
        store: &DataStore,
        action: &fret_core::UiAction,
    ) -> Option<super::VirtualWriteScope> {
        (action.surface().tree == self.tree).then_some(())?;
        let fret_core::UiAction::SetPath { source, .. } = action else {
            return None;
        };
        self.nodes
            .get(*source)?
            .writes
            .iter()
            .find_map(|(_, binding)| {
                self.virtual_write_scope(tree, store, *source, binding.path)
                    .filter(|scope| scope.matches_action(store, action))
            })
    }

    /// Checks a captured action before handing it to the host for deferred application.
    pub fn accepts_virtual_write_action(
        &self,
        tree: &UiTree,
        store: &DataStore,
        action: &fret_core::UiAction,
        scope: &super::VirtualWriteScope,
    ) -> bool {
        self.virtual_write_scope_for_action(tree, store, action)
            .as_ref()
            == Some(scope)
    }

    /// Delivers changed presence ports while preserving a closing layer's paint.
    /// If the root was lost, retires the mount and makes its final changes available via
    /// [`Self::take_delta`].
    pub fn flush_with_presence(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        mut settle: impl FnMut(&mut UiTree, &mut DataStore, &Self, &[NodeId]),
    ) -> Result<FlushStats> {
        self.flush_retained(tree, store, &mut settle, false)
    }

    accessors! {
        /// Previews a cascade state while preserving the tree's actual input state.
        #[must_use]
        pub fn force_pseudo(&mut self, tree: &mut UiTree, store: &mut DataStore,
            id: NodeId, forced: Option<PseudoState>) -> bool = {
            if self.check_owner(tree, store).is_err() || store.mount_changes(self.token).is_none() { return false; }
            let Some(owner) = tree.occupant_id(id) else { return false };
            let Some(node) = self.nodes.get_mut(id) else { return false };
            if let Some(state) = forced {
                **node.forced.get_or_insert_with(|| Box::new((owner, state))) = (owner, state);
            } else {
                node.forced = None;
            }
            if node.sync_selector_states(tree, id, tree.pseudo_state(id)) {
                refresh_node(tree, store, id, node, (self.token, &self.program), false, &mut []);
                self.refresh_semantics(tree, store);
            }
            true
        };
        /// Applies entry-visible theme names in order. Subtree theme overrides retain precedence.
        pub fn set_themes(&mut self, tree: &mut UiTree, store: &mut DataStore,
            names: impl IntoIterator<Item = SmolStr>) -> Result<()> = {
            self.check_owner(tree, store)?;
            self.ensure_mounted(store)?;
            let names: Box<[_]> = names.into_iter().collect();
            for name in &names {
                if self.program.resolve_entry_theme(name).is_none() {
                    return Err(invalid(Span::default(), format!("unknown theme `{name}`")));
                }
            }
            let overrides = ThemeOverrides::Entry(names);
            if let Some(themes) = self.next_theme_stack(&self.program, store, overrides.names(&self.program)) {
                self.apply(tree, store, None, Some(themes), ApplyMode::Update, None)?;
            }
            self.theme_overrides = overrides;
            Ok(())
        };
        /// Updates the top cascade tier. Clearing a property reveals its underlying value.
        #[must_use]
        pub fn set_transition_value(&mut self, tree: &mut UiTree, store: &mut DataStore,
            id: NodeId, property: &str, value: Option<UiValue>) -> bool = {
            if self.check_owner(tree, store).is_err() || store.mount_changes(self.token).is_none() || tree.kind(id).is_none() { return false; }
            let Some(node) = self.nodes.get_mut(id) else { return false };
            let prop = canonical_property(&node.tag, property);
            if prop == "visual-from" || prop == "material" && self.program.type_tables.material_layout(&node.tag).is_some() { return false; }
            if self.program.sandbox.is_some()
                && value.as_ref().is_some_and(|value| !admission::override_fits(prop, value))
            { return false; }
            let position = node.active.iter().position(|Property(name, ..)| name == prop);
            match (position, value.map(PropertyValue::Literal)) {
                (Some(i), Some(value)) if node.active[i].1 != value => node.active[i].1 = value,
                (None, Some(value)) => node.active.push(Property(prop.into(), value, None)),
                (Some(i), None) => { node.active.remove(i); }
                _ => return false,
            }
            refresh_node(tree, store, id, node, (self.token, &self.program), false, &mut []);
            self.refresh_semantics(tree, store);
            true
        };
        /// Removes the mount from its owning tree and returns its final delta.
        /// With tracking disabled, the mount is still removed but the delta is empty.
        /// A different owner or a retired mount also yields an empty delta.
        pub fn unmount(&mut self, tree: &mut UiTree, store: &mut DataStore) -> MountDelta = {
            self.decorators.clear();
            if self.check_owner(tree, store).is_err() || store.mount_changes(self.token).is_none() { return MountDelta::default(); }
            let root = std::mem::take(&mut self.root);
            tree.uninstall_keymap(root);
            self.links = None;
            self.instances = Instances::default();
            self.node_instances.clear();
            self.root_theme = ThemeScope::default();
            self.key_contexts.clear();
            let owner = Arc::downgrade(&self.lifetime);
            self.lifetime = Arc::default();
            for (id, previous) in self.drag_rules.drain() {
                DragConfig::default().apply(tree, id, &previous, owner.clone());
            }
            self.remove(tree, store, root);
            store.preserve_unmount_edits(tree, self.token);
            for (id, node) in self.nodes.drain() {
                store.mount_changes_mut(self.token).remove(id, node.host_container);
                store.unsubscribe_node(tree.id(), id);
                self.focus_rules.remove(&id);
            }
            let delta = store.remove_mount(self.token).map_or_else(MountDelta::default, |mut changes| changes.take_delta());
            if root == self.surface { store.remove_surface_environment(self.tree, root); }
            delta
        };
    }
}

accessors! {
    /// Mounts a template with local values and tokens scoped to `namespace`.
    /// Enable delta tracking via [`MountOptions::track_changes`] on [`CompiledModule::mount`].
    #[cfg(feature = "source")]
    pub fn mount_blueprint(tree: &mut UiTree, store: &mut DataStore, blueprint: UiBlueprint,
        template: &str, namespace: Option<MountId>) -> Result<MountedBlueprint> =
        mount_blueprint_with_tags(tree, store, blueprint, template, namespace, &[]);
    /// Mounts a template and validates registered third-party tags on mount and source reload.
    /// For delta tracking, compile with `custom_tags` and enable [`MountOptions::track_changes`]
    /// on [`CompiledModule::mount`].
    #[cfg(feature = "source")]
    pub fn mount_blueprint_with_tags(tree: &mut UiTree, store: &mut DataStore, blueprint: UiBlueprint,
        template: &str, namespace: Option<MountId>, custom_tags: &[CustomTagSpec]) -> Result<MountedBlueprint> = {
        let source = Arc::new(blueprint);
        mount_internal(tree, store, Arc::clone(&source), template, MountOptions { namespace, ..Default::default() }, custom_tags, None)
            .map_err(|error| source.attach_error_source(error.into()))
    };
    /// Applies a validated source change in place, preserving surviving node identities.
    #[cfg(feature = "hot-reload")]
    pub fn patch_blueprint(tree: &mut UiTree, store: &mut DataStore, mounted: &mut MountedBlueprint,
        blueprint: UiBlueprint) -> Result<()> = store.reload_mount_with(tree, mounted, blueprint, &mut ());
}

accessors! {
    #[cfg(feature = "source")]
    pub(crate) fn mount_internal(tree: &mut UiTree, store: &mut DataStore, source: Arc<UiBlueprint>,
        template: &str, mut options: MountOptions, custom_tags: &[CustomTagSpec], sandbox: Option<Sandbox>) -> Checked<MountedBlueprint> = {
        if let Some(sandbox) = &sandbox { sandbox.validate_source(&source, custom_tags, Some(template), None)?; }
        let program = Arc::new(CompiledModule::lower(source, custom_tags, sandbox, Some(template))?);
        admission::verify_container_axes(&program, &program.source)?;
        if let Some(sandbox) = &program.sandbox { sandbox.validate_module(&program, store, template)?; }
        let virtual_adapters = options.virtual_adapters.take().unwrap_or_default();
        mount_compiled(tree, store, program, template, options, virtual_adapters, None)
    };
    fn mount_compiled(tree: &mut UiTree, store: &mut DataStore, program: Arc<CompiledModule>,
        template: &str, options: MountOptions, virtual_adapters: VirtualAdapters,
        schema: Option<Arc<super::MountSchemaAdmission>>) -> Checked<MountedBlueprint> = {
        let (mut mounted, initial) = init_compiled_mount(tree, store, Arc::clone(&program), template, options, virtual_adapters)?;
        if let Some(schema) = schema {
            store.install_mount_schema(mounted.token, &schema);
            mounted.schema_admission = Some(schema);
        }
        if let Err(error) = mounted.apply(tree, store, Some((program, &FxHashSet::default())), None, ApplyMode::Mount(initial), None) {
            store.remove_mount(mounted.token);
            return Err(error);
        }
        Ok(mounted)
    };
    fn init_compiled_mount(tree: &UiTree, store: &mut DataStore, program: Arc<CompiledModule>,
        template: &str, options: MountOptions, virtual_adapters: VirtualAdapters) -> Checked<(MountedBlueprint, InitialMount)> = {
        if program.portable_expressions && let Some(sandbox) = &program.sandbox {
            Span::default().ensure(options.namespace.as_ref() == Some(&sandbox.namespace), "compiled IR mount namespace does not match its grant")?;
            sandbox.validate_module(&program, store, template)?;
        }
        if !program.is_entry_template(template) {
            return Err(invalid(Span::default(), format!("unknown template `{template}`")).into());
        }
        program.check_entry_context(template)?;
        let mut roles = FxHashSet::default();
        for (role, _) in &options.input_roles {
            if role.is_empty() || role.contains('.') || !roles.insert(role.as_str()) {
                return Err(invalid(Span::default(), "invalid or duplicate input seat role").into());
            }
        }
        program.validate_input_roles(template, |role| roles.contains(role))?;
        if let super::EnvironmentScope::Shared(surface) = options.environment {
            tree.kind(surface).ok_or(PatchError::MissingNode(surface))?;
        }
        let owner = next_id();
        let token = MountToken(owner);
        let namespace = options.namespace.unwrap_or_else(|| MountId(format_smolstr!("fret.mount.{owner}")));
        let dropped_mounts = store.register_mount(tree.id(), token, &namespace)
            .ok_or_else(|| invalid(Span::default(), "mount namespace is already in use"))?;
        let changes = store.mount_changes_mut(token);
        changes.track_changes = options.track_changes;
        changes.live_binding_parts = program.custom_tags.iter().flat_map(|tag| tag.parts())
            .filter_map(|part| part.live_bindings.then_some(part.name)).collect();
        let (surface, environment) = match options.environment {
            super::EnvironmentScope::Surface => (NodeId::default(), None),
            super::EnvironmentScope::Shared(surface) => (surface, None),
            super::EnvironmentScope::Initial(environment) => (NodeId::default(), Some(environment)),
        };
        let initial = InitialMount {
            environment,
            input: (options.presentation_seat != SeatId::PRIMARY || !options.input_roles.is_empty())
                .then_some((options.presentation_seat, options.input_roles)),
        };
        let mounted = MountedBlueprint {
            tree: tree.id(), store: store.id(), root: NodeId::default(), surface, template: template.into(), namespace,
            program: Arc::clone(&program),
            nodes: SparseSecondaryMap::new(), token, themes: ThemeStack::new(),
            theme_overrides: ThemeOverrides::Entry(Box::default()), links: None, dropped_mounts,
            layers: FxHashMap::default(), layer_surface: None, rtl: tree.root_direction().is_rtl(), root_rtl: tree.root_direction().is_rtl(), exiting: FxHashSet::default(), retiring_layers: FxHashSet::default(), exit_paint: FxHashSet::default(), deferred_presence: FxHashSet::default(), focus_rules: FxHashMap::default(), drag_rules: FxHashMap::default(),
            instances: Instances::default(), node_instances: SparseSecondaryMap::new(),
            root_theme: ThemeScope::default(),
            key_contexts: FxHashSet::default(),
            dormant_children: FxHashSet::default(),
            virtual_adapters,
            virtual_viewports: FxHashMap::default(),
            virtual_rows: FxHashMap::default(),
            virtual_write_generations: SparseSecondaryMap::new(),
            virtual_dirty: false,
            #[cfg(feature = "hot-reload")]
            reload_impact: None,
            attachment_handles: FxHashMap::default(),
            attachment_requests: Vec::new(),
            decorators: Vec::new(),
            portals: super::portal::Runtime::default(),
            gpu_live: GpuAdmissionBudget::default(),
            gpu_retained: GpuAdmissionBudget::default(),
            schema_admission: None,
            lifetime: Arc::new(()),
            retired: false,
            container_sites: FxHashMap::default(),
        };
        Ok((mounted, initial))
    };
    #[cfg(feature = "source")]
    pub(crate) fn patch_draft(tree: &mut UiTree, store: &mut DataStore, mounted: &mut MountedBlueprint,
        source: Arc<UiBlueprint>, sandbox: Option<Sandbox>, writes: &FxHashSet<SmolStr>) -> Checked<()> = {
        mounted.check_owner(tree, store)?;
        mounted.retire_if_lost(tree, store);
        mounted.ensure_mounted(store)?;
        let program = mounted.compile_patch(store, &source, sandbox)?;
        let themes = mounted.next_theme_stack(&program, store, mounted.theme_overrides.names(&program));
        mounted.apply(tree, store, Some((program, writes)), themes, ApplyMode::Update, None).map(|_| ())
    };
}

#[cfg(feature = "source")]
impl MountedBlueprint {
    fn compile_patch(
        &self,
        store: &DataStore,
        source: &Arc<UiBlueprint>,
        sandbox: Option<Sandbox>,
    ) -> Checked<Arc<CompiledModule>> {
        let sandbox = sandbox.or_else(|| self.sandbox().cloned());
        let tags = &self.program.custom_tags;
        if let Some(sandbox) = &sandbox {
            sandbox.validate_source(source, tags, Some(&self.template), None)?;
        }
        let program =
            CompiledModule::lower(Arc::clone(source), tags, sandbox, Some(&self.template))?;
        if let Some(current) = &self.schema_admission {
            let next = program.admit_schema(store, current.pins.clone(), current.schema.clone())?;
            Span::default().ensure(
                next.reads == current.reads,
                "reload changes mount specialization; mount again with the updated host contract",
            )?;
        }
        admission::verify_container_axes(&program, &program.source)?;
        program.check_entry_context(&self.template)?;
        if let Some(sandbox) = &program.sandbox {
            sandbox.validate_module(&program, store, &self.template)?;
        }
        Ok(Arc::new(program))
    }
}

#[cfg(not(feature = "source"))]
pub(super) mod source_disabled {
    use super::*;

    pub(crate) fn mount_internal(
        _: &mut UiTree,
        _: &mut DataStore,
        _: Arc<UiBlueprint>,
        _: &str,
        _: MountOptions,
        _: &[CustomTagSpec],
        _: Option<Sandbox>,
    ) -> Checked<MountedBlueprint> {
        Err(invalid(
            Span::default(),
            "Fret source compilation requires the `source` feature",
        )
        .into())
    }

    pub(crate) fn patch_draft(
        _: &mut UiTree,
        _: &mut DataStore,
        _: &mut MountedBlueprint,
        _: Arc<UiBlueprint>,
        _: Option<Sandbox>,
        _: &FxHashSet<SmolStr>,
    ) -> Checked<()> {
        Err(invalid(
            Span::default(),
            "Fret source compilation requires the `source` feature",
        )
        .into())
    }
}

fn stage_projections(
    program: &CompiledModule,
    tree: &UiTree,
    store: &mut DataStore,
    token: MountToken,
    surface: NodeId,
) {
    if program.symbols.entries().any(|(_, _, name)| {
        name == crate::value::INPUT_DEVICE_PATH
            || name == crate::value::REDUCED_MOTION_PATH
            || name.starts_with("$input.")
    }) {
        store.register_mount_input(tree, token, surface, SeatId::PRIMARY, &[]);
    }
    if program.uses_surface_environment() {
        store.register_surface_environment(tree, surface);
    }
}

fn seed_tag_semantics(
    tree: &mut UiTree,
    id: NodeId,
    program: &CompiledModule,
    node: &MountedNode,
    previous: Option<&MountedNode>,
    changes: &mut MountChanges,
) {
    if let Some(previous) = previous {
        if previous.tag == node.tag {
            return;
        }
        // The replaced controller can no longer clear projections using its old occupant.
        tree.set_control_semantics(id, None);
        tree.set_control_focus_mode(id, None);
        tree.set_control_keys(id, ControlKeys::empty());
    }
    let defaults = program.tag_semantics(&node.tag);
    // A custom controller can have published semantics even without tag defaults.
    if defaults.is_none() && previous.is_none() {
        return;
    }
    let mut semantics = defaults.map_or_else(SemanticsNode::default, |make| make());
    semantics.source_span = Some(node.span);
    tree.node_mut(id)
        .and_then(|mut node| node.set_semantics(Some(semantics)))
        .expect("reconciled node is live");
    for field in SemanticProperty::ALL {
        if changes.prop(id, field.name()).is_some() {
            changes.mark_semantics(id, field);
        }
    }
}

#[cfg(feature = "source")]
impl UiBlueprint {
    /// Compiles against runtime registrations whose exported descriptors match the authoring catalog.
    pub fn compile_with_descriptor_catalog(
        self,
        catalog: &crate::schema::DescriptorCatalog,
        registrations: &[(&'static str, CustomTagSpec)],
    ) -> Result<Arc<CompiledModule>> {
        let mut tags = Vec::with_capacity(registrations.len());
        let mut ids = FxHashSet::default();
        for (package, tag) in registrations {
            if !ids.insert((*package, tag.tag)) {
                return Err(crate::BlueprintError::new(
                    Span::default(),
                    format!("duplicate runtime tag {package}::{}", tag.tag),
                ));
            }
            catalog
                .validate_runtime(tag, package)
                .map_err(|error| crate::BlueprintError::new(Span::default(), error.to_string()))?;
            tags.push(tag.qualify(package));
        }
        self.compile(&tags)
    }

    /// Compiles this blueprint against the supplied extension tags.
    pub fn compile(self, custom_tags: &[CustomTagSpec]) -> Result<Arc<CompiledModule>> {
        let source = Arc::new(self);
        CompiledModule::lower(Arc::clone(&source), custom_tags, None, None)
            .and_then(|program| {
                admission::verify_container_axes(&program, &program.source)?;
                Ok(Arc::new(program))
            })
            .map_err(|error| source.attach_error_source(error.into()))
    }
}

impl CompiledModule {
    pub(super) fn template_input_role(&self, template: &str) -> Option<&str> {
        let index = self.templates.get(template)?.index()?;
        self.source.declarations[index].text("@input-seat")
    }

    fn validate_input_roles(
        &self,
        template: &str,
        mut has_role: impl FnMut(&str) -> bool,
    ) -> Result<()> {
        let manifest = self.reachable_manifest(template)?;
        for entry in manifest.input_roles {
            if !has_role(&entry.name) {
                return Err(invalid(
                    entry.span,
                    format!("unknown input seat role `{}`", entry.name),
                ));
            }
        }
        for entry in manifest.read_paths {
            if let Some((role, _)) = entry
                .name
                .strip_prefix("$input.")
                .and_then(|name| name.split_once('.'))
                && !has_role(role)
            {
                return Err(invalid(
                    entry.span,
                    format!("unknown input seat role `{role}`"),
                ));
            }
        }
        Ok(())
    }

    /// Returns host tag contracts linked into this module.
    pub fn custom_tags(&self) -> &[CustomTagSpec] {
        &self.custom_tags
    }

    /// Linked types used to admit and lower this module.
    pub fn type_graph(&self) -> &crate::schema::TypeGraph {
        &self.type_tables
    }

    /// Pins the descriptors available to this compiled module and its injected registries.
    pub fn engine_schema_manifest(
        &self,
        engine_contract: u32,
        pins: crate::schema::EngineRegistryPins,
    ) -> std::result::Result<crate::schema::EngineSchemaManifest, crate::schema::DescriptorError>
    {
        use crate::schema::{BUILTIN_TAGS, DescriptorCatalog, EngineSchemaManifest};

        let mut catalog = DescriptorCatalog::default();
        for tag in BUILTIN_TAGS.iter().chain(&self.custom_tags) {
            let descriptor = tag.authoring_descriptor().unwrap_or_else(|| {
                tag.descriptor(tag.package.unwrap_or("fret"), engine_contract, tag.tag)
            });
            catalog.register(descriptor)?;
        }
        EngineSchemaManifest::from_catalog(engine_contract, &catalog, pins)
    }

    fn tag_semantics(&self, tag: &str) -> Option<fn() -> SemanticsNode> {
        self.custom_tag(tag)?.default_semantics
    }

    /// Describes the dependencies reachable from one compiled entry template.
    pub fn manifest(&self, template: &str) -> Result<crate::blueprint::BlueprintManifest> {
        self.reachable_manifest(template)
    }

    /// Authored declarations and pinned source projections for this module.
    pub fn documents(&self) -> &UiBlueprint {
        self.authored_source.as_deref().unwrap_or(&self.source)
    }

    /// Mounts this module with independent local state and optional delta tracking.
    pub fn mount(
        self: &Arc<Self>,
        tree: &mut UiTree,
        store: &mut DataStore,
        template: &str,
        mut options: MountOptions,
    ) -> Result<MountedBlueprint> {
        let adapters = options.virtual_adapters.take().unwrap_or_default();
        self.mount_with_virtual_adapters(tree, store, template, options, adapters)
    }

    /// Mounts with the host snapshots needed by active virtual owners.
    pub fn mount_with_virtual_adapters(
        self: &Arc<Self>,
        tree: &mut UiTree,
        store: &mut DataStore,
        template: &str,
        options: MountOptions,
        adapters: VirtualAdapters,
    ) -> Result<MountedBlueprint> {
        mount_compiled(tree, store, self.clone(), template, options, adapters, None)
            .map_err(|error| self.source.attach_error_source(error.into()))
    }

    /// Mounts with optional read-only constants and patch-day wire negotiation.
    pub fn mount_with_admission(
        self: &Arc<Self>,
        tree: &mut UiTree,
        store: &mut DataStore,
        template: &str,
        options: super::MountAdmissionOptions,
    ) -> Result<MountedBlueprint> {
        let super::MountAdmissionOptions {
            mut mount,
            pinned_constants,
            schema_compat,
        } = options;
        let result = (|| {
            let schema = if pinned_constants.is_some() || schema_compat.is_some() {
                Some(Arc::new(self.admit_schema(
                    store,
                    pinned_constants,
                    schema_compat,
                )?))
            } else {
                None
            };
            let adapters = mount.virtual_adapters.take().unwrap_or_default();
            mount_compiled(
                tree,
                store,
                Arc::clone(self),
                template,
                mount,
                adapters,
                schema,
            )
        })();
        result.map_err(|error| self.source.attach_error_source(error.into()))
    }

    fn admit_schema(
        &self,
        store: &DataStore,
        pins: Option<Arc<super::PinnedConstants>>,
        schema: Option<Arc<super::SchemaCompatPolicy>>,
    ) -> Checked<super::MountSchemaAdmission> {
        use super::{AdmittedRead, CompatDefault, SchemaCompatFallback, SchemaCompatWarning};
        use crate::{PathPrivacy, ValueKind, value::value_is_finite};
        let mut reads = std::collections::BTreeMap::new();
        let mut warnings = Vec::new();
        if let Some(policy) = &schema {
            for declaration in self.source.declarations("action") {
                let name = declaration.name()?;
                declaration.span.ensure(
                    self.action_signatures.get(name) == policy.host.action_signatures.get(name),
                    "host action is missing or has an incompatible signature",
                )?;
            }
        }
        let mut externs: Vec<_> = self.externs.iter().collect();
        externs.sort_unstable_by_key(|(path, _)| *path);
        for (path, (contract, span)) in externs {
            let private = || {
                contract.secret
                    || store.find_path(path).is_some_and(|id| {
                        store.privacy(id) == Some(PathPrivacy::Secret)
                            || store.is_diagnostic_redacted(id)
                    })
            };
            let check_value =
                |value: &UiValue| value_is_finite(value) && contract.accepts_value(value);
            if let Some(policy) = &schema {
                let live = policy.host.externs.get(path);
                if let Some((live, _)) = live {
                    span.ensure(live == contract, "incompatible host extern contract")?;
                }
                if live.is_none() || policy.deprecated.contains(path) {
                    span.ensure(
                        contract.read_only && !private(),
                        "only public read-only externs can use a compatibility fallback",
                    )?;
                    let unboxed = !contract.nullable
                        && matches!(
                            contract.kind,
                            ValueKind::F64 | ValueKind::I64 | ValueKind::Bool | ValueKind::Color
                        );
                    let (read, fallback) = match policy.defaults.get(path) {
                        Some(CompatDefault::Value(value))
                            if check_value(value)
                                && (!unboxed || contract.kind == ValueKind::from(value)) =>
                        {
                            (
                                AdmittedRead::Default(value.clone()),
                                SchemaCompatFallback::Value,
                            )
                        }
                        Some(CompatDefault::Fault(fault)) if unboxed => (
                            AdmittedRead::Fault(*fault, contract.kind),
                            SchemaCompatFallback::Fault(*fault),
                        ),
                        None if contract.nullable => (
                            AdmittedRead::Default(UiValue::Null),
                            SchemaCompatFallback::Null,
                        ),
                        _ => {
                            return Err(invalid(
                                *span,
                                format!(
                                    "missing or incompatible compatibility default for `{path}`"
                                ),
                            )
                            .into());
                        }
                    };
                    reads.insert(path.clone(), read);
                    warnings.push(SchemaCompatWarning {
                        path: path.clone(),
                        span: self.type_tables.authored_span(*span),
                        fallback,
                    });
                    continue;
                }
            }
            if let Some(value) = pins.as_ref().and_then(|pins| pins.0.get(path)) {
                span.ensure(
                    contract.read_only && !private() && check_value(value),
                    "pinned value requires a public read-only extern of the same type",
                )?;
                reads.insert(path.clone(), AdmittedRead::Pinned(value.clone()));
            }
        }
        Ok(super::MountSchemaAdmission {
            #[cfg(feature = "source")]
            pins,
            #[cfg(feature = "source")]
            schema,
            reads,
            warnings,
        })
    }
}

fn plan_reload(old: &UiBlueprint, new: &UiBlueprint) -> ReloadPlan {
    match presentation_spans(old, new, |_, _| false) {
        Some(_) if old.declarations == new.declarations => ReloadPlan::Unchanged,
        Some(spans) => ReloadPlan::Compatible(spans),
        None => ReloadPlan::Structural,
    }
}

fn presentation_spans(
    old: &UiBlueprint,
    new: &UiBlueprint,
    is_presentation: impl Fn(&BlueprintNode, &crate::blueprint::BlueprintEntry) -> bool,
) -> Option<FxHashMap<Span, Span>> {
    if old
        .dependencies
        .iter()
        .map(|dep| (&dep.uri, &dep.namespace, dep.file_id))
        .ne(new
            .dependencies
            .iter()
            .map(|dep| (&dep.uri, &dep.namespace, dep.file_id)))
    {
        return None;
    }
    let mut previous = old.declarations.iter().filter(|node| !stylesheet(node));
    let mut next = new.declarations.iter().filter(|node| !stylesheet(node));
    let mut spans = FxHashMap::default();
    loop {
        match (previous.next(), next.next()) {
            (Some(old), Some(new)) if remap_spans(old, new, &mut spans, &is_presentation) => {}
            (None, None) => break,
            _ => return None,
        }
    }
    Some(spans)
}

fn stylesheet(node: &BlueprintNode) -> bool {
    matches!(node.tag.as_str(), "style" | "layer")
}

fn remap_spans(
    old: &BlueprintNode,
    new: &BlueprintNode,
    spans: &mut FxHashMap<Span, Span>,
    is_presentation: &impl Fn(&BlueprintNode, &crate::blueprint::BlueprintEntry) -> bool,
) -> bool {
    fn record(spans: &mut FxHashMap<Span, Span>, old: Span, new: Span) -> bool {
        old.file_id == new.file_id
            && (old == new || spans.insert(old, new).is_none_or(|old| old == new))
    }
    let mut pending: SmallVec<[_; 16]> = smallvec![(old, new)];
    while let Some((old, new)) = pending.pop() {
        let old_entries = old
            .entries
            .iter()
            .filter(|entry| !is_presentation(old, entry));
        let new_entries = new
            .entries
            .iter()
            .filter(|entry| !is_presentation(new, entry));
        let old_children = old
            .children
            .iter()
            .filter(|node| old.tag != "theme" || !stylesheet(node));
        let new_children = new
            .children
            .iter()
            .filter(|node| new.tag != "theme" || !stylesheet(node));
        if old.tag != new.tag
            || old.exported != new.exported
            || old_entries.clone().count() != new_entries.clone().count()
            || old_children.clone().count() != new_children.clone().count()
            || !record(spans, old.span, new.span)
            || !old_entries.zip(new_entries).all(|(old, new)| {
                old.name == new.name
                    && old.annotation == new.annotation
                    && old.value == new.value
                    && record(spans, old.span, new.span)
            })
        {
            return false;
        }
        pending.extend(old_children.rev().zip(new_children.rev()));
    }
    true
}
