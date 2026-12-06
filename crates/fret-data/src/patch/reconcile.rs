mod cascade;
pub(super) mod pool;

use super::admission::{self, GpuAdmissionBudget};
pub use cascade::{CascadeDeclarationTrace, CascadePropertyTrace};

use std::sync::{Arc, OnceLock, Weak};

use fret_core::behaviors::LayerKind;
use fret_core::semantics::SemanticsNode;
use fret_core::{
    ActionId, ContextSlotValue, ContextTag, EventKind, NodeId, NodeKind, NodeStyle, PseudoState,
    SeatId, TreeId, UiTree,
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
    VirtualAdapters, VirtualRowLease, canonical_property,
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
    BindingExpr, DataStore, DroppedMounts, FlushStats, MountToken, StoreId, in_closing_layer,
    next_id,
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
    style::refresh_node(tree, store, id, node, mount, initialize, seeds);
    if !tree.is_exiting_subtree(id) {
        sync_texture_resource(tree, store, id, node, mount.0);
    }
}

data_records! {
    [PartialEq, Eq] enum Change { Spawned, Properties, Removed, }
    [PartialEq, Eq] enum SessionCompatibility { Preserve, Reset, }
    [Default] struct SessionResets {
        nodes: FxHashSet<NodeId>, focus: SmallVec<[(SeatId, NodeId); 1]>, reload: bool,
        style_spans: Option<FxHashMap<Span, Span>>, reversing: SmallVec<[NodeId; 4]>,
        reasons: FxHashMap<NodeId, super::ReloadResetReason>,
        changed_routes: FxHashSet<NodeId>,
        choreography: Option<super::choreography::Plan>,
    }
}

impl MountedNode {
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
            let same = if resets.reload {
                stable_leaf || !positional && next.identity.ordinal.is_none()
            } else {
                let span = resets.style_spans.as_ref().and_then(|spans| spans.get(&self.span)).copied().unwrap_or(self.span);
                self.identity == next.identity && span == next.span
            };
            if same && !ancestor_reset && self.tag == next.tag && self.owner == next.owner && self.writes == next.writes && self.text_edit == next.text_edit {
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
            self.style.pseudo = self.forced.unwrap_or(actual);
            self.rules.sync(&self.tag, &self.style, Some((tree, id)), seeds)
        };
    }
}

pub(super) type ActiveProps = SmallVec<[(SmolStr, UiValue); 2]>;

/// Controller policy for bindings inside a retained subtree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubtreeBindings {
    FollowVisibility,
    KeepActive,
    Suspend,
}

data_records! { [Default] pub(crate) struct MountChanges {
    pub(crate) structural_dirty: bool,
    fact_privacy_generation: u64,
    values: FxHashMap<NodeId, ActiveProps>, pending: FxHashMap<NodeId, Change>,
    semantics: FxHashMap<NodeId, SmallVec<[SemanticProperty; 2]>>,
    proposed_parts: FxHashMap<NodeId, UiValue>,
    parts_changed: FxHashSet<NodeId>, reordered: FxHashSet<NodeId>,
    dirty_parents: FxHashSet<NodeId>,
    sessions_reset: FxHashSet<NodeId>, track_changes: bool, configuration: FxHashMap<NodeId, bool>,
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

data_records! {
    /// The compiled source and retained node identities for one mounted template.
    ///
    /// Dropping the handle schedules store cleanup for the next flush, mount, or path update.
    /// Call [`Self::unmount`] to also remove the subtree from its owning tree.
    [] pub struct MountedBlueprint {
        tree: TreeId, store: StoreId, root: NodeId, surface: NodeId, template: SmolStr, namespace: MountId, program: Arc<CompiledModule>,
        nodes: SparseSecondaryMap<NodeId, MountedNode>, token: MountToken, themes: ThemeStack,
        theme_overrides: Box<[SmolStr]>,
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
        reload_impact: Option<super::PatchImpactReport>,
        attachment_handles: FxHashMap<super::attachments::Handle, NodeId>,
        attachment_requests: Vec<(NodeId, super::attachments::Attachment)>,
        decorators: Vec<super::DecoratorAttachment>,
        portals: super::portal::Runtime,
        gpu_live: GpuAdmissionBudget,
        gpu_retained: GpuAdmissionBudget,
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

type ReloadEvidenceMap = FxHashMap<NodeId, (Span, super::ReloadEvidence)>;

struct PreparedApply {
    replacement: Option<Arc<CompiledModule>>,
    container_sites: Option<FxHashMap<Span, u8>>,
    themes: Option<ThemeStack>,
    spans: Option<FxHashMap<Span, Span>>,
    prior: Option<ReloadEvidenceMap>,
    derived: usize,
    notifications: crate::store::MountNotifications,
    closing_layers: SmallVec<[NodeId; 4]>,
    plan: ApplyPlan,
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
    watched_rows: FxHashSet<PathId>,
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

/// Controller integration at the two sides of mount admission.
/// `stage` runs against journaled values. `commit` installs controller state after admission.
#[doc(hidden)]
pub trait MountPublication {
    fn pending(&self, _tree: &UiTree, _store: &DataStore, _mount: &MountedBlueprint) -> bool {
        false
    }

    fn stage(
        &mut self,
        _tree: &UiTree,
        _store: &mut DataStore,
        _mount: &MountedBlueprint,
        _settlements: &[crate::frame::EditSettlement],
    ) {
    }

    fn prepare(
        &mut self,
        _tree: &UiTree,
        _store: &mut DataStore,
        _mount: &MountedBlueprint,
        _candidate: ControllerCandidate<'_>,
        _edits: &mut ControllerProjections<'_>,
    ) {
    }

    fn has_resident_mounts(&self, _mount: &MountedBlueprint, _reloading: bool) -> bool {
        false
    }

    fn prepare_resident_mounts(
        &mut self,
        _tree: &mut UiTree,
        _store: &mut DataStore,
        _mount: &MountedBlueprint,
        _candidate: &ResidentMountCandidate<'_>,
    ) -> Result<SmallVec<[NodeId; 4]>> {
        Ok(SmallVec::new())
    }

    fn publish_resident_mounts(
        &mut self,
        _tree: &mut UiTree,
        _store: &mut DataStore,
        _mount: &MountedBlueprint,
    ) {
    }

    fn commit(
        &mut self,
        _tree: &mut UiTree,
        _store: &mut DataStore,
        _mount: &mut MountedBlueprint,
        _retirements: &[NodeId],
        _settlements: &[crate::frame::EditSettlement],
    ) {
    }
}

impl MountPublication for () {}

type RetainedCandidatePaths = FxHashMap<NodeId, SmallVec<[usize; 8]>>;

#[doc(hidden)]
#[derive(Debug)]
pub struct ResidentMountCandidate<'a> {
    mount: &'a MountedBlueprint,
    program: &'a Arc<CompiledModule>,
    candidate: Option<(&'a [Desired], RetainedCandidatePaths)>,
    reloading: bool,
}

impl ResidentMountCandidate<'_> {
    pub fn reloading(&self) -> bool {
        self.reloading
    }

    pub fn has_tree(&self) -> bool {
        self.candidate.is_some()
    }

    pub fn program(&self) -> &Arc<CompiledModule> {
        self.program
    }

    pub fn retains(&self, node: NodeId) -> bool {
        self.candidate.as_ref().map_or_else(
            || self.mount.is_live_node(node),
            |(_, paths)| paths.contains_key(&node),
        )
    }

    fn node(&self, id: NodeId) -> Option<&MountedNode> {
        match &self.candidate {
            Some((roots, paths)) => {
                let (&first, rest) = paths.get(&id)?.split_first()?;
                let desired = rest
                    .iter()
                    .fold(&roots[first], |node, &index| &node.children[index]);
                Some(&desired.node)
            }
            None => self.mount.nodes.get(id),
        }
    }

    pub fn property(&self, store: &mut DataStore, id: NodeId, name: &str) -> Option<UiValue> {
        let node = self.node(id)?;
        let (_, Property(_, value, _)) = node.properties().rfind(|(_, prop)| prop.0 == name)?;
        Some(value.evaluate(store, node.max_string_bytes))
    }

    pub fn resolve_entry_template(&self, id: NodeId, name: &str) -> Option<&str> {
        resolve_row_template(self.program, self.node(id)?, name)
    }

    pub fn row_themes(&self, id: NodeId, module: &CompiledModule) -> ThemeStack {
        self.node(id).map_or_else(ThemeStack::new, |node| {
            self.mount.row_themes_for_scope(&node.style.theme, module)
        })
    }

    pub fn controllers<'a>(
        &'a self,
        tree: &'a UiTree,
        tag: &'a str,
    ) -> impl Iterator<Item = ControllerCandidate<'a>> {
        let mut pending: SmallVec<[_; 16]> = self
            .candidate
            .iter()
            .flat_map(|(nodes, _)| {
                ControllerCandidate::siblings(
                    tree,
                    self.mount,
                    self.program,
                    nodes,
                    Some(self.mount.root()),
                    &[],
                )
                .rev()
            })
            .collect();
        std::iter::from_fn(move || {
            while let Some(node) = pending.pop() {
                let mounted = node.node.controller_children_mounted.unwrap_or_else(|| {
                    node.previous
                        .is_none_or(|id| !self.mount.dormant_children.contains(&id))
                });
                if mounted {
                    pending.extend(node.children(tree, self.mount).rev());
                }
                if node.tag() == tag {
                    return Some(node);
                }
            }
            None
        })
    }

    /// Resolves the retained root and the candidate's direction declarations before
    /// admitting a nested module with its own direction selectors.
    pub fn effective_rtl(
        &self,
        tree: &UiTree,
        store: &mut DataStore,
        node: &ControllerCandidate<'_>,
    ) -> bool {
        if self.program.rtl_rules {
            return node.node.node.style.rtl;
        }
        let fallback = store
            .locale_direction()
            .unwrap_or_else(|| tree.root_direction())
            .is_rtl();
        let mut rtl = style::inherited_rtl(tree, Some(self.mount.root()), fallback);
        if let Some((roots, _)) = &self.candidate {
            let mut siblings = *roots;
            for &index in &node.path {
                let desired = &siblings[index];
                let node = &desired.node;
                if let Some(Property(_, direction, _)) = node.rules.direction(&node.props) {
                    rtl = match direction.evaluate(store, node.max_string_bytes).as_str() {
                        Some("rtl") => true,
                        Some("ltr") => false,
                        _ => rtl,
                    };
                }
                siblings = &desired.children;
            }
        }
        rtl
    }
}

fn resolve_row_template<'a>(
    program: &'a CompiledModule,
    node: &MountedNode,
    name: &str,
) -> Option<&'a str> {
    let span = node
        .properties()
        .rfind(|(_, Property(property, ..))| property == "row-template")
        .and_then(|(_, Property(_, _, span))| *span)
        .unwrap_or(node.span);
    program.scoped_entry_template_name(span.file_id, name)
}

#[doc(hidden)]
#[derive(Debug)]
pub struct ControllerCandidate<'a> {
    node: &'a Desired,
    previous: Option<NodeId>,
    program: &'a CompiledModule,
    path: SmallVec<[usize; 8]>,
}

/// The live node assigned to a prepared controller or part in Phase B.
#[doc(hidden)]
#[derive(Clone, Debug, Default)]
pub struct ControllerAnchor(Arc<OnceLock<NodeId>>);

impl ControllerAnchor {
    pub fn node(&self) -> Option<NodeId> {
        self.0.get().copied()
    }
}

impl<'a> ControllerCandidate<'a> {
    fn siblings(
        tree: &'a UiTree,
        mount: &'a MountedBlueprint,
        program: &'a CompiledModule,
        nodes: &'a [Desired],
        parent: Option<NodeId>,
        path: &[usize],
    ) -> impl DoubleEndedIterator<Item = Self> + 'a {
        let siblings = parent.map_or(&[][..], |parent| tree.children(parent));
        let find_node = move |id| mount.nodes.get(id).filter(|_| mount.is_live_node(id));
        let by_identity: Option<FxHashMap<_, _>> =
            (nodes.len() > 16 && siblings.len() > 16).then(|| {
                siblings
                    .iter()
                    .filter_map(|&id| Some((&find_node(id)?.identity, id)))
                    .collect()
            });
        let parent_path = SmallVec::<[usize; 8]>::from_slice(path);
        nodes.iter().enumerate().map(move |(index, node)| {
            let matches = |old: &MountedNode| {
                let next = &node.node;
                if old.identity != next.identity || old.owner != next.owner {
                    return false;
                }
                if old.tag == next.tag {
                    return true;
                }
                // Traverse retained wrappers after a retag. Matching controller tags
                // also protects the state read through `previous()` during preparation.
                old.tag != "host_slot"
                    && (mount.program.custom_tag(&old.tag).is_none()
                        || program.custom_tag(&next.tag).is_none())
                    && (next.identity.key_kind != super::IdentityKeyKind::Derived
                        || old
                            .style
                            .selector_id
                            .as_ref()
                            .zip(next.style.selector_id.as_ref())
                            .is_none_or(|(old, next)| old == next))
            };
            let previous = if let Some(by_identity) = &by_identity {
                by_identity
                    .get(&node.node.identity)
                    .copied()
                    .filter(|&id| find_node(id).is_some_and(matches))
            } else {
                siblings
                    .iter()
                    .copied()
                    .find(|&id| find_node(id).is_some_and(matches))
            };
            let mut path = parent_path.clone();
            path.push(index);
            Self {
                node,
                previous,
                program,
                path,
            }
        })
    }

    pub fn tag(&self) -> &str {
        &self.node.node.tag
    }

    pub fn key(&self) -> Option<&str> {
        self.node.public_key.as_deref()
    }

    pub fn is_part(&self, part: &str) -> bool {
        self.node.node.style.part.as_deref() == Some(part)
    }

    /// Authored parts in presentation order, stopping at nested controller and host boundaries.
    pub fn owned_parts<'b>(
        &'b self,
        tree: &'a UiTree,
        mount: &'a MountedBlueprint,
    ) -> impl Iterator<Item = Self> + 'b {
        let mut pending: SmallVec<[_; 8]> = self.children(tree, mount).rev().collect();
        std::iter::from_fn(move || {
            while let Some(part) = pending.pop() {
                if part.tag() != "host_slot"
                    && !part
                        .program
                        .custom_tag(part.tag())
                        .is_some_and(|tag| tag.is_part_boundary())
                {
                    pending.extend(part.children(tree, mount).rev());
                }
                if part.node.node.style.part.is_some() {
                    return Some(part);
                }
            }
            None
        })
    }

    fn children(
        &self,
        tree: &'a UiTree,
        mount: &'a MountedBlueprint,
    ) -> impl DoubleEndedIterator<Item = Self> + 'a {
        Self::siblings(
            tree,
            mount,
            self.program,
            &self.node.children,
            self.previous,
            &self.path,
        )
    }

    pub fn span(&self) -> Span {
        self.node.node.span
    }

    pub fn previous(&self) -> Option<NodeId> {
        self.previous
    }

    pub fn anchor(&self) -> ControllerAnchor {
        self.node
            .publication_anchor
            .get_or_init(Default::default)
            .clone()
    }

    pub fn is_host_container(&self) -> bool {
        self.node.node.host_container
    }

    pub fn resolve_entry_template(&self, name: &str) -> Option<&str> {
        resolve_row_template(self.program, &self.node.node, name)
    }

    pub fn row_themes(&self, mount: &MountedBlueprint, module: &CompiledModule) -> ThemeStack {
        mount.row_themes_for_scope(&self.node.node.style.theme, module)
    }

    /// Returns the nearest scroll viewport and its candidate height on the path to a part.
    pub fn vertical_scroll_viewport(
        &self,
        part: &Self,
        tree: &'a UiTree,
        mount: &'a MountedBlueprint,
        store: &mut DataStore,
    ) -> Option<(Option<NodeId>, fret_core::layout::Length)> {
        let path = part.path.strip_prefix(self.path.as_slice())?;
        let mut current = Self {
            node: self.node,
            previous: self.previous,
            program: self.program,
            path: self.path.clone(),
        };
        let mut viewport = None;
        for index in path.iter().copied().map(Some).chain([None]) {
            let mut style = NodeStyle::default();
            style.overflow_y = style::default_overflow(self.program, current.tag())
                .map(|[_, vertical]| vertical)
                .unwrap_or_default();
            for (_, Property(key, value, _)) in current.node.node.properties() {
                if matches!(key.as_str(), "overflow" | "overflow-y" | "height") {
                    let value = value.evaluate(store, current.node.node.max_string_bytes);
                    style::apply_node_style_property(&mut style, key, &value);
                }
            }
            if style.overflow_y == fret_core::layout::Overflow::Scroll {
                viewport = Some((current.previous, style.height));
            }
            if let Some(index) = index {
                current = Self::siblings(
                    tree,
                    mount,
                    self.program,
                    &current.node.children,
                    current.previous,
                    &current.path,
                )
                .nth(index)?;
            }
        }
        viewport
    }

    pub fn has_output(&self, name: &str) -> bool {
        self.node
            .node
            .controller_outputs
            .iter()
            .any(|(key, _)| key == name)
    }

    pub fn write_binding(&self, name: &str) -> Option<fret_core::WriteBinding> {
        self.node
            .node
            .writes
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, write)| *write)
    }

    pub fn read_binding(&self, name: &str) -> Option<&BindingExpr> {
        match self
            .node
            .node
            .properties()
            .rfind(|(_, Property(key, ..))| key == name)?
            .1
        {
            Property(_, PropertyValue::Bound(binding), _) => Some(binding),
            _ => None,
        }
    }

    pub fn evaluated_properties(&self, store: &mut DataStore) -> SmallVec<[(&str, UiValue); 16]> {
        self.node
            .node
            .properties()
            .map(|(_, Property(key, value, _))| {
                (
                    key.as_str(),
                    value.evaluate(store, self.node.node.max_string_bytes),
                )
            })
            .collect()
    }

    pub fn property(&self, store: &mut DataStore, name: &str) -> Option<UiValue> {
        let (_, Property(_, value, _)) = self
            .node
            .node
            .properties()
            .rfind(|(_, Property(key, ..))| key == name)?;
        Some(value.evaluate(store, self.node.node.max_string_bytes))
    }
}

#[doc(hidden)]
#[derive(Debug)]
pub struct ControllerProjections<'a> {
    node: &'a Desired,
    outputs: &'a mut SmallVec<[(PathId, UiValue); 4]>,
    overrides: &'a mut FxHashMap<SmallVec<[usize; 8]>, bool>,
    path: &'a [usize],
}

impl ControllerProjections<'_> {
    pub fn value(&mut self, name: &str, value: UiValue) {
        if let Some((_, path)) = self
            .node
            .node
            .controller_outputs
            .iter()
            .find(|(key, _)| key == name)
        {
            self.outputs.push((*path, value));
        }
    }

    pub fn children_mounted(&mut self, mounted: bool) {
        self.overrides
            .insert(SmallVec::from_slice(self.path), !mounted);
    }

    /// Releases a previous owner's override unless the current owner staged a decision.
    pub fn children_mounted_if_unset(&mut self, mounted: bool) {
        self.overrides
            .entry(SmallVec::from_slice(self.path))
            .or_insert(!mounted);
    }

    pub fn children_mounted_for(&mut self, candidate: &ControllerCandidate<'_>, mounted: bool) {
        self.overrides.insert(candidate.path.clone(), !mounted);
    }
}

#[derive(Default)]
struct MountBatch {
    metrics: Option<crate::frame::SurfaceFrameInput>,
    drain_actions: bool,
    replacement: Option<(MountToken, Arc<CompiledModule>)>,
}

impl DataStore {
    /// Routes writes through this mount's projections of `source` to the host.
    /// Register before attaching controllers that cache a write route for storeless input.
    /// The registration belongs to the live mount and is removed when the mount retires.
    pub fn register_transactional_row_source(
        &mut self,
        mount: &MountedBlueprint,
        source: PathId,
    ) -> bool {
        mount.check_store(self).is_ok() && self.register_mount_row_writer(mount.token, source)
    }

    /// Settles all the supplied mounts as one batch while keeping queued input for publication.
    pub fn flush_mounts<'mount>(
        &mut self,
        tree: &mut UiTree,
        mounts: impl IntoIterator<Item = &'mount mut MountedBlueprint>,
    ) -> Result<super::PublishBatchId> {
        self.publish_mount_group(tree, mounts, None, false)
            .map(|batch| batch.id)
    }

    /// Publishes queued edits and all affected mounts before releasing host actions.
    pub fn publish_frame<'mount>(
        &mut self,
        tree: &mut UiTree,
        mounts: impl IntoIterator<Item = &'mount mut MountedBlueprint>,
    ) -> Result<crate::frame::PublishedBatch> {
        self.publish_mount_group(tree, mounts, None, true)
    }

    pub(crate) fn publish_mount_group<'mount>(
        &mut self,
        tree: &mut UiTree,
        mounts: impl IntoIterator<Item = &'mount mut MountedBlueprint>,
        metrics: Option<crate::frame::SurfaceFrameInput>,
        drain_actions: bool,
    ) -> Result<crate::frame::PublishedBatch> {
        self.publish_mounts_with(tree, mounts, metrics, drain_actions, &mut ())
    }

    #[doc(hidden)]
    pub fn publish_mounts_with<'mount>(
        &mut self,
        tree: &mut UiTree,
        mounts: impl IntoIterator<Item = &'mount mut MountedBlueprint>,
        metrics: Option<crate::frame::SurfaceFrameInput>,
        drain_actions: bool,
        controllers: &mut impl MountPublication,
    ) -> Result<crate::frame::PublishedBatch> {
        self.publish_mount_batch(
            tree,
            mounts,
            MountBatch {
                metrics,
                drain_actions,
                ..Default::default()
            },
            controllers,
        )
    }

    #[doc(hidden)]
    pub fn reload_mount_with(
        &mut self,
        tree: &mut UiTree,
        mount: &mut MountedBlueprint,
        blueprint: UiBlueprint,
        controllers: &mut impl MountPublication,
    ) -> Result<()> {
        mount.check_owner(tree, self)?;
        mount.retire_if_lost(tree, self);
        mount.ensure_mounted(self)?;
        let source = Arc::new(blueprint);
        let program = mount
            .compile_patch(self, &source, None)
            .map_err(|error| source.attach_error_source(error.into()))?;
        let batch = MountBatch {
            replacement: Some((mount.token, program)),
            ..Default::default()
        };
        self.publish_mount_batch(tree, [mount], batch, controllers)
            .map(|_| ())
            .map_err(|error| source.attach_error_source(error))
    }

    fn publish_mount_batch<'mount>(
        &mut self,
        tree: &mut UiTree,
        mounts: impl IntoIterator<Item = &'mount mut MountedBlueprint>,
        batch: MountBatch,
        controllers: &mut impl MountPublication,
    ) -> Result<crate::frame::PublishedBatch> {
        let result = tree.defer_observer_invalidations(|tree| {
            self.publish_mount_batch_inner(tree, mounts, batch, controllers)
        });
        if result.is_ok() {
            tree.flush_observer_invalidations();
        }
        result
    }

    fn publish_mount_batch_inner<'mount>(
        &mut self,
        tree: &mut UiTree,
        mounts: impl IntoIterator<Item = &'mount mut MountedBlueprint>,
        batch: MountBatch,
        controllers: &mut impl MountPublication,
    ) -> Result<crate::frame::PublishedBatch> {
        let mut mounts: SmallVec<[_; 4]> = mounts.into_iter().collect();
        if mounts.len() > 1 {
            mounts.sort_by_key(|mount| {
                std::iter::successors(tree.parent(mount.root()), |&node| tree.parent(node)).count()
            });
        }
        // External destruction revokes authority independently of candidate admission.
        for mount in &mut mounts {
            mount.retire_if_lost(tree, self);
        }
        if batch.drain_actions {
            tree.flush_drag_events();
        }
        self.retire_local_edit_occupants(tree);
        self.release_delivered_projections(tree);
        let mut store = self.begin_publication();
        let staged = store.prepare_mount(MountToken::default(), |store| {
            if let Some(input) = batch.metrics {
                input.publish_metrics(tree, store);
            }
            let actions = store.stage_frame_actions(tree, !batch.drain_actions);
            store.settle_on(None, Some(tree))?;
            Ok(actions)
        });
        let (prepared, mut actions) = match staged.and_then(|(actions, _)| {
            let mut prepared =
                store.prepare_mounts(tree, &mounts, &batch, &actions.settlements, controllers)?;
            for (mount, plan) in mounts.iter().zip(&mut prepared) {
                if let Some(plan) = plan
                    && controllers.has_resident_mounts(mount, plan.replacement.is_some())
                {
                    let program = plan.replacement.as_ref().unwrap_or(&mount.program);
                    let candidate = ResidentMountCandidate {
                        mount,
                        program,
                        reloading: plan.replacement.is_some(),
                        candidate: plan.desired_tree().map(|desired| {
                            let roots = desired.nodes.0.as_slice();
                            (roots, retained_candidate_paths(tree, mount, program, roots))
                        }),
                    };
                    let closing =
                        controllers.prepare_resident_mounts(tree, &mut store, mount, &candidate)?;
                    plan.closing_layers.extend(closing);
                }
            }
            store.validate_gpu_reservations()?;
            Ok((prepared, actions))
        }) {
            Ok(staged) => staged,
            Err(error) => {
                store.reject_publication(tree);
                return Err(error.into());
            }
        };
        store.start_atomic_publish(
            prepared
                .iter()
                .flatten()
                .flat_map(|plan| plan.closing_layers.iter().copied()),
        );
        store.hold_staged_action_projections(tree, actions.actions.iter().map(|item| &item.action));
        if batch.drain_actions {
            tree.take_authored_events();
            tree.drain_actions().count();
        } else {
            clear_mounted_local_proposals(tree);
        }
        let mut changed_presence = SmallVec::<[_; 4]>::new();
        for (mount, plan) in mounts.iter_mut().zip(prepared) {
            let mut presence = SmallVec::new();
            if let Some(plan) = plan
                && !mount.retire_if_lost(tree, &mut store)
            {
                (_, presence) = mount.publish_apply(tree, &mut store, plan);
                mount.reap_frame_exits(tree, &mut store, false);
                controllers.publish_resident_mounts(tree, &mut store, mount);
            }
            changed_presence.push(presence);
        }
        actions.retire_settlements(tree);
        for (mount, presence) in mounts.iter_mut().zip(changed_presence) {
            controllers.commit(tree, &mut store, mount, &presence, &actions.settlements);
        }
        for mount in &mut mounts {
            if !mount.retired && store.mount_changes(mount.token).is_some() {
                mount.flush_changes(tree, &mut store, 0);
            }
        }
        store.flush(tree);
        let id = store.finish_publication(tree);
        drop(store);
        self.retire_local_edit_occupants(tree);
        let (actions, confirmations, settlements) = if batch.drain_actions {
            self.finish_frame_actions(tree, actions)
        } else {
            actions.retire_settlements(tree);
            (Vec::new(), Vec::new(), actions.settlements)
        };
        self.remember_local_receipts(tree, &settlements);
        Ok(crate::frame::PublishedBatch {
            id,
            actions,
            confirmations,
            settlements,
        })
    }

    fn prepare_mounts(
        &mut self,
        tree: &mut UiTree,
        mounts: &[&mut MountedBlueprint],
        batch: &MountBatch,
        settlements: &[crate::frame::EditSettlement],
        controllers: &mut impl MountPublication,
    ) -> Checked<SmallVec<[Option<PreparedApply>; 4]>> {
        let mut plans = SmallVec::<[Option<PreparedMount>; 4]>::with_capacity(mounts.len());
        for mount in mounts {
            mount.check_owner(tree, self)?;
            let plan = self.mount_changes(mount.token).is_some().then(|| {
                self.prepare_frame_mount(tree, mount, batch, settlements, controllers, None)
            });
            plans.push(plan);
        }
        // An expansion can update another mount's inputs. Settle only ranked work and
        // rebuild candidates affected by a newly staged source or controller projection.
        for _ in 0..mounts.len().saturating_add(32) {
            self.prepare_mount(MountToken::default(), |store| {
                store.settle_on(None, Some(tree))
            })?;
            let mut changed = false;
            for (mount, plan) in mounts.iter().zip(&mut plans) {
                if let Some(plan) = plan
                    && (plan.needs_recheck
                        || self.staged_paths_since(plan.revision).any(|path| {
                            plan.result.as_ref().map_or(true, |prepared| {
                                self.mount_reads_for_admission(tree.id(), mount.token, path)
                                    || prepared.reads_for_admission(path)
                                    || plan.controller_inputs.contains(&path)
                            })
                        }))
                {
                    *plan = self.prepare_frame_mount(
                        tree,
                        mount,
                        batch,
                        settlements,
                        controllers,
                        plan.result
                            .as_ref()
                            .ok()
                            .and_then(PreparedApply::desired_tree),
                    );
                    changed = true;
                }
            }
            if !changed {
                return plans
                    .into_iter()
                    .map(|plan| plan.map(|plan| plan.result.map_err(Into::into)).transpose())
                    .collect();
            }
        }
        Err(invalid(Span::default(), "mount admission inputs do not settle").into())
    }

    fn prepare_frame_mount(
        &mut self,
        tree: &mut UiTree,
        mount: &MountedBlueprint,
        batch: &MountBatch,
        settlements: &[crate::frame::EditSettlement],
        controllers: &mut impl MountPublication,
        previous_candidate: Option<&PreparedTree>,
    ) -> PreparedMount {
        let program = batch
            .replacement
            .as_ref()
            .filter(|(token, _)| *token == mount.token)
            .map(|(_, program)| program);
        let themes = mount.next_theme_stack(
            program.unwrap_or(&mount.program),
            self,
            &mount.theme_overrides,
        );
        let writes = FxHashSet::default();
        let force_reconcile = controllers.pending(tree, self, mount);
        let revision = self.staged_revision();
        let mut result = mount
            .prepare_apply(
                tree,
                self,
                program.map(|program| (Arc::clone(program), &writes)),
                themes,
                ApplyMode::Update,
                PrepareFlags {
                    presence: true,
                    controller_reconcile: force_reconcile,
                    previous_candidate,
                },
            )
            .map_err(|error| {
                program
                    .map_or_else(|| mount.source(), |program| &program.source)
                    .attach_error_source(error.into())
            });
        let output_revision = self.staged_revision();
        let mut controller_inputs = FxHashSet::default();
        if let Ok(prepared) = &mut result
            && let ApplyPlan::Reconcile(plan) = &mut prepared.plan
            && let Some(desired) = &mut plan.desired
        {
            let mut outputs = SmallVec::new();
            let mut overrides = FxHashMap::default();
            let mut pending: SmallVec<[_; 16]> = ControllerCandidate::siblings(
                tree,
                mount,
                program.unwrap_or(&mount.program),
                &desired.nodes.0,
                Some(mount.root),
                &[],
            )
            .rev()
            .collect();
            while let Some(candidate) = pending.pop() {
                pending.extend(candidate.children(tree, mount).rev());
                if !candidate.node.node.controller_outputs.is_empty()
                    || force_reconcile
                    || program.is_some()
                    || candidate.program.custom_tag(candidate.tag()).is_some()
                {
                    let path = candidate.path.clone();
                    let node = candidate.node;
                    controller_inputs.extend(
                        node.node
                            .properties()
                            .flat_map(|(_, Property(_, value, _))| {
                                if let PropertyValue::Bound(binding) = value {
                                    Some(binding.dependencies())
                                } else {
                                    None
                                }
                            })
                            .flatten(),
                    );
                    controllers.prepare(
                        tree,
                        self,
                        mount,
                        candidate,
                        &mut ControllerProjections {
                            node,
                            path: &path,
                            outputs: &mut outputs,
                            overrides: &mut overrides,
                        },
                    );
                }
            }
            drop(pending);
            for (path, dormant) in overrides {
                let mut children = &mut desired.nodes.0;
                for (index, &child) in path.iter().enumerate() {
                    let node = &mut children[child];
                    if index + 1 == path.len() {
                        node.controller_children_mounted = Some(!dormant);
                    }
                    children = &mut node.children;
                }
            }
            if !outputs.is_empty() {
                let output_stage = self.prepare_mount(MountToken::default(), |store| {
                    for (path, value) in outputs {
                        set_controller_output(store, path, &value);
                    }
                    Ok(())
                });
                debug_assert!(output_stage.is_ok());
            }
        } else if result.is_ok() {
            let output_stage = self.prepare_mount(MountToken::default(), |store| {
                controllers.stage(tree, store, mount, settlements);
                Ok(())
            });
            debug_assert!(output_stage.is_ok());
        }
        let needs_recheck = self.staged_revision() != output_revision;
        PreparedMount {
            result,
            revision,
            needs_recheck,
            controller_inputs,
        }
    }
}

fn clear_mounted_local_proposals(tree: &mut UiTree) {
    let removals = tree
        .queued_authored_input()
        .1
        .iter()
        .filter(|stamp| DataStore::is_mounted_local_proposal(stamp))
        .map(|stamp| stamp.offset)
        .collect::<SmallVec<[_; 4]>>();
    if removals.is_empty() {
        return;
    }
    let mut offsets = removals.into_iter().peekable();
    let mut offset = 0;
    tree.retain_actions(|_| {
        let keep = offsets.next_if_eq(&offset).is_none();
        offset += 1;
        keep
    });
}

impl PreparedApply {
    fn desired_tree(&self) -> Option<&PreparedTree> {
        match &self.plan {
            ApplyPlan::Reconcile(plan) => plan.desired.as_deref(),
            ApplyPlan::Styles(_) => None,
        }
    }
}

fn retained_candidate_paths(
    tree: &UiTree,
    mount: &MountedBlueprint,
    program: &CompiledModule,
    roots: &[Desired],
) -> RetainedCandidatePaths {
    let mut retained = FxHashMap::default();
    let mut pending: SmallVec<[_; 16]> =
        ControllerCandidate::siblings(tree, mount, program, roots, Some(mount.root), &[]).collect();
    while let Some(candidate) = pending.pop() {
        if let Some(node) = candidate.previous() {
            retained.insert(node, candidate.path.clone());
            if candidate
                .node
                .controller_children_mounted
                .unwrap_or_else(|| !mount.dormant_children.contains(&node))
            {
                pending.extend(candidate.children(tree, mount));
            }
        }
    }
    retained
}

impl PreparedApply {
    fn reads_for_admission(&self, path: PathId) -> bool {
        let ApplyPlan::Reconcile(plan) = &self.plan else {
            return false;
        };
        let Some(desired) = &plan.desired else {
            return false;
        };
        desired.watched.contains(&path) || desired.watched_rows.contains(&path)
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
    pub fn reload_impact(&self) -> Option<&super::PatchImpactReport> {
        self.reload_impact.as_ref()
    }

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
                    current_site: current.map(|node| self.nodes[node].span),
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
        pub fn root(&self) -> NodeId = self.root;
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
        pub fn get_local_for<'a>(&self, store: &'a DataStore, template: &str, instance: InstanceId, name: &str) -> Option<&'a UiValue> = {
            self.ensure_mounted(store).ok()?;
            store.get(self.local_path_for(template, instance, name)?)
        };
        #[must_use]
        pub fn set_local_for(&self, store: &mut DataStore, template: &str, instance: InstanceId, name: &str, value: UiValue) -> bool =
            self.ensure_mounted(store).is_ok()
                && self.local_path_for(template, instance, name).is_some_and(|path| store.set(path, value));
        pub fn get_local<'a>(&self, store: &'a DataStore, instance: InstanceId, name: &str) -> Option<&'a UiValue> = {
            self.check_store(store).ok()?;
            store.mount_changes(self.token)?;
            store.get(self.local_path(instance, name)?)
        };
        #[must_use]
        pub fn set_local(&self, store: &mut DataStore, instance: InstanceId, name: &str, value: UiValue) -> bool =
            self.check_store(store).is_ok() && store.mount_changes(self.token).is_some()
                && self.local_path(instance, name).is_some_and(|path| store.set(path, value));
        pub fn tree_id(&self) -> TreeId = self.tree;
        pub fn tracks_changes(&self, store: &DataStore) -> bool =
            self.store == store.id() && store.mount_changes(self.token).is_some_and(|changes| changes.track_changes);
        /// Enumerates live authored nodes for initial attachment. Animation exits are excluded.
        pub fn live_nodes(&self) -> impl Iterator<Item = NodeId> + '_ =
            self.nodes.keys().filter(|id| !self.exit_paint.contains(id));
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
        pub fn module(&self) -> &Arc<CompiledModule> = &self.program;
        /// The prefix for this mount's local declarations and design tokens.
        pub fn namespace(&self) -> &MountId = &self.namespace;
        pub(crate) fn sandbox(&self) -> Option<&Sandbox> = self.program.sandbox.as_ref();
        pub fn source_span(&self, id: NodeId) -> Option<Span> = Some(self.nodes.get(id)?.span);
        pub fn decorator_attachments(&self) -> &[super::DecoratorAttachment] = &self.decorators;
        /// Provides or clears the host-registered domain hit named by a portal opener.
        pub fn set_portal_domain_hit(&mut self, name: impl Into<SmolStr>, hit: Option<fret_core::behaviors::DomainHit>) -> () = self.portals.set_domain_hit(name.into(), hit);
        /// Whether this node has a lexical subscriber path for the controller output.
        pub fn has_controller_output(&self, id: NodeId, name: &str) -> bool =
            self.controller_output_path(id, name).is_some();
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
        /// Finds an explicitly declared host slot by ID. Repeated IDs resolve in slot order.
        pub fn host_slot(&self, id: &str) -> Option<NodeId> = self.nodes.iter().find_map(|(node, mounted)|
            (mounted.tag == "host_slot" && mounted.identity.key == id).then_some(node));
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

    pub fn presence_value<'a>(&self, store: &'a DataStore, id: NodeId) -> Option<&'a UiValue> {
        let changes = store.mount_changes(self.token)?;
        changes.prop(id, changes.presence_property(id)?)
    }

    pub fn flush(&mut self, tree: &mut UiTree, store: &mut DataStore) -> Result<FlushStats> {
        self.flush_retained(tree, store, &mut |_, _, _, _| {}, true)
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

    fn flush_retained(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        settle: &mut PresenceSettlement<'_>,
        report_missing_root: bool,
    ) -> Result<FlushStats> {
        self.check_owner(tree, store)?;
        if store.mount_changes(self.token).is_none() {
            return Ok(FlushStats::default());
        }
        if let Err(error) = self.ensure_root(tree) {
            self.retire_if_lost(tree, store);
            return if report_missing_root {
                Err(error.into())
            } else {
                Ok(FlushStats::default())
            };
        }
        let themes = self.next_theme_stack(&self.program, store, &self.theme_overrides);
        let stats = self.apply(tree, store, None, themes, ApplyMode::Update, Some(settle))?;
        self.reap_frame_exits(tree, store, true);
        Ok(stats)
    }

    fn reap_frame_exits(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        advance_choreography: bool,
    ) {
        if store.choreography.contains(self.tree, self.token) {
            let mut choreography = store.choreography.take(self.tree, self.token);
            if advance_choreography {
                let privacy_generation = store.privacy_generation();
                choreography.advance(tree, store.action_interner_mut(), privacy_generation);
            }
            for id in choreography.take_released() {
                self.forget_node(tree, store, id);
            }
            store.choreography.put(self.tree, self.token, choreography);
        }
        self.reap_exits(tree, store);
    }

    /// Releases declarations and subscriptions when the tree has lost this mount's root.
    /// The final tracked delta is available through [`Self::take_delta`].
    pub(crate) fn retire_if_lost(&mut self, tree: &mut UiTree, store: &mut DataStore) -> bool {
        if self.root == NodeId::default()
            || self.check_owner(tree, store).is_err()
            || store.mount_changes(self.token).is_none()
            || self.ensure_root(tree).is_ok()
        {
            return false;
        }
        let delta = self.unmount(tree, store);
        self.retired = true;
        store.record_retired_delta(self.token, delta);
        true
    }

    fn refresh_retired_layers(&mut self, tree: &UiTree, store: &mut DataStore) {
        self.retiring_layers.retain(|&id| {
            if !tree.layers().contains(id) {
                return false;
            }
            if !tree.pseudo_state(id).contains(PseudoState::EXITING) {
                store.mount_changes_mut(self.token).queue_configuration(id);
                return false;
            }
            true
        });
        self.deferred_presence
            .retain(|&id| tree.pseudo_state(id).contains(PseudoState::EXITING));
    }

    fn settle_presence(
        &self,
        tree: &mut UiTree,
        store: &mut DataStore,
    ) -> (FlushStats, SmallVec<[NodeId; 4]>, SmallVec<[NodeId; 4]>) {
        let stats = store.flush_presence_bindings(tree, self.token);
        let mut changed = std::mem::take(&mut store.mount_changes_mut(self.token).presence_changed);
        let mut reversing = SmallVec::new();
        if !changed.is_empty() {
            changed.sort_unstable();
            changed.dedup();
            for &id in &changed {
                if (self.portals.is_portal(id) || self.layers.contains_key(&id))
                    && self
                        .presence_value(store, id)
                        .and_then(|value| value.as_bool())
                        == Some(false)
                    && tree.layers().contains(id)
                {
                    let _ = tree.retire_layer(id);
                }
            }
            changed.retain(|id| {
                let id = *id;
                if tree.pseudo_state(id).contains(PseudoState::EXITING)
                    && self.presence_value(store, id).and_then(UiValue::as_bool) == Some(true)
                {
                    reversing.push(id);
                    false
                } else {
                    true
                }
            });
        }
        (stats, reversing, changed)
    }

    fn closing_controller_layers(
        &self,
        tree: &UiTree,
        store: &DataStore,
        closing: &[NodeId],
    ) -> SmallVec<[NodeId; 4]> {
        if closing.is_empty() {
            return SmallVec::new();
        }
        // Preserve a controller layer's content through publication. The controller still
        // decides how to close it when it receives the published presence value.
        tree.layers()
            .paint_order()
            .filter_map(|layer| {
                let root = layer.root;
                if !self.is_live_node(root) || !tree.can_retain_exit(root) {
                    return None;
                }
                let part = self.part(root)?;
                for ancestor in std::iter::successors(tree.parent(root), |&node| tree.parent(node))
                {
                    let node = self.nodes.get(ancestor)?;
                    if node.tag == "host_slot" || !self.is_live_node(ancestor) {
                        return None;
                    }
                    if let Some(tag) = self
                        .program
                        .custom_tag(&node.tag)
                        .filter(super::CustomTagSpec::is_part_boundary)
                    {
                        return (closing.contains(&ancestor)
                            && self
                                .presence_value(store, ancestor)
                                .and_then(UiValue::as_bool)
                                == Some(true)
                            && tag.parts().iter().any(|spec| spec.name == part))
                        .then_some(root);
                    }
                }
                None
            })
            .collect()
    }

    pub(super) fn row_theme_overrides(
        &self,
        container: NodeId,
        module: &CompiledModule,
    ) -> ThemeStack {
        self.row_themes_for_scope(&self.nodes[container].style.theme, module)
    }

    fn row_themes_for_scope(&self, scope: &ThemeScope, module: &CompiledModule) -> ThemeStack {
        let mut scoped: ThemeStack = scope.names().map(SmolStr::new).collect();
        scoped.reverse();
        self.theme_overrides
            .iter()
            .cloned()
            .chain(scoped)
            .filter(|name| module.themes.contains_key(name))
            .collect()
    }

    pub(super) fn next_theme_stack(
        &self,
        program: &CompiledModule,
        store: &DataStore,
        overrides: &[SmolStr],
    ) -> Option<ThemeStack> {
        let next = program
            .system_themes(store, (self.tree, self.surface))
            .into_iter()
            .flatten()
            .chain(overrides);
        self.themes
            .iter()
            .ne(next.clone())
            .then(|| next.cloned().collect())
    }

    fn ensure_root(&self, tree: &UiTree) -> Checked<()> {
        for id in [self.root, self.surface] {
            if id != NodeId::default() && tree.kind(id).is_none() {
                return Err(PatchError::MissingNode(id).into());
            }
        }
        Ok(())
    }

    fn reap_exits(&mut self, tree: &mut UiTree, store: &mut DataStore) {
        let finished: SmallVec<[_; 4]> = self
            .exiting
            .iter()
            .copied()
            .filter(|&id| !tree.animation_running(id))
            .collect();
        for id in finished {
            self.remove_completed_exit(tree, store, id);
        }
    }

    fn remove_completed_exit(&mut self, tree: &mut UiTree, store: &mut DataStore, id: NodeId) {
        let key = (tree.id(), id);
        let completion = tree
            .finish_branch_exit(id)
            .filter(|&epoch| tree.has_transition_completion(id, epoch))
            .and_then(|epoch| {
                let mut routes = store.events.remove(&key)?;
                routes.retain_for_completion(epoch);
                Some(routes)
            });
        self.remove(tree, store, id);
        if let Some(routes) = completion {
            store.events.insert(key, routes);
        }
    }

    fn flush_changes(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        derived: usize,
    ) -> FlushStats {
        if let Some(links) = &mut self.links {
            links.queue_removals(tree, store.mount_changes_mut(self.token));
        }
        let (_, revealed_by_semantics) = self.refresh_semantics(tree, store);
        let revealed_by_selectors = self.refresh_selectors(tree, store);
        let (mut stats, mut revealed) = store.flush_bindings(tree, derived, Some(self.token));
        revealed |= revealed_by_semantics || revealed_by_selectors;
        let mut opened_popovers = SmallVec::new();
        loop {
            let configured = self.refresh_configuration(tree, store, &mut opened_popovers);
            let (patched, semantics_revealed) = self.refresh_semantics(tree, store);
            stats.bindings_patched += patched;
            if !(configured
                || revealed
                || semantics_revealed
                || self.refresh_selectors(tree, store))
            {
                if opened_popovers.is_empty() {
                    break;
                }
                for root in opened_popovers.drain(..) {
                    tree.settle_popover_autofocus(root);
                }
                if !self.refresh_selectors(tree, store) {
                    break;
                }
            }
            let evaluated = store.evaluate_derived(tree);
            let (catch_up, next) = store.flush_bindings(tree, evaluated, Some(self.token));
            stats.accumulate(catch_up);
            revealed = next;
        }
        stats
    }

    fn refresh_configuration(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        opened_popovers: &mut SmallVec<[NodeId; 1]>,
    ) -> bool {
        let privacy_generation = store.privacy_generation();
        let changes = store.mount_changes_mut(self.token);
        let mut pending = std::mem::take(&mut changes.configuration);
        if changes.fact_privacy_generation != privacy_generation {
            changes.fact_privacy_generation = privacy_generation;
            for (id, node) in &self.nodes {
                if node
                    .props
                    .iter()
                    .any(|property| property.0.starts_with("@fact:"))
                {
                    pending.insert(id, false);
                }
            }
        }
        let mut directions = FxHashMap::default();
        if self.program.rtl_rules {
            let root_rtl = tree.root_direction().is_rtl();
            let locale_changed = std::mem::replace(&mut self.root_rtl, root_rtl) != root_rtl;
            let rtl = style::inherited_rtl(tree, Some(self.root), root_rtl);
            let layout_roots = locale_changed
                .then(|| tree.layout_roots())
                .into_iter()
                .flatten();
            directions = style::direction_changes(
                tree,
                &self.nodes,
                self.root,
                (self.rtl, rtl),
                pending.keys().copied().chain(layout_roots),
            );
            self.rtl = rtl;
            for &id in directions.keys() {
                pending.entry(id).or_insert(false);
            }
        }
        let mut layer_changes = SmallVec::<[NodeId; 4]>::new();
        let mut focus_changes = SmallVec::<[NodeId; 4]>::new();
        let mut scope_changed = false;
        let mut revealed = false;
        let changes = store.mount_changes_mut(self.token);
        let mut parts = FxHashMap::default();
        if !pending.is_empty() && !changes.proposed_parts.is_empty() {
            let proposed = changes
                .proposed_parts
                .iter()
                .map(|(&id, value)| (id, value.as_str().map(SmolStr::new)))
                .collect();
            if super::validation::validate_part_changes(
                &self.program,
                tree,
                &self.nodes,
                &self.exit_paint,
                &proposed,
            )
            .is_ok()
            {
                parts = std::mem::take(&mut changes.proposed_parts);
                for &id in parts.keys() {
                    pending.entry(id).or_insert(false);
                }
            }
        }
        for (id, layout_feedback) in pending.drain() {
            if tree.kind(id).is_none() || self.exit_paint.contains(&id) {
                continue;
            }
            if in_closing_layer(tree, id, store.closing_layers()) {
                let changes = store.mount_changes_mut(self.token);
                if let Some(value) = parts.remove(&id) {
                    changes.proposed_parts.insert(id, value);
                }
                changes.queue_configuration_from(id, layout_feedback);
                continue;
            }
            let Some(node) = self.nodes.get_mut(id) else {
                continue;
            };
            let mut state = node.style.clone();
            state.rtl = directions.get(&id).copied().unwrap_or(state.rtl);
            selector_state(
                &self.program,
                store,
                &node.props,
                (node.max_string_bytes, Some((tree.id(), id))),
                &mut state,
            );
            if store
                .mount_changes(self.token)
                .is_some_and(|changes| changes.proposed_parts.contains_key(&id))
            {
                state.part.clone_from(&node.style.part);
                state.attrs.retain(|(name, _)| name != "part");
                state.attrs.extend(
                    node.style
                        .attrs
                        .iter()
                        .filter(|(name, _)| name == "part")
                        .cloned(),
                );
            }
            if node.style != state {
                let rules = store.transaction(self.token, |store| {
                    let mut expansion = Expansion::new(
                        &self.program,
                        store,
                        &self.namespace,
                        &self.themes,
                        (self.tree, self.surface),
                    );
                    let mut rules = expansion.style_properties(
                        &node.tag,
                        node.span.file_id,
                        &state,
                        Some((tree, id)),
                    )?;
                    rules.keep_attached(&node.rules, &node.tag, &state, Some((tree, id)));
                    expansion.finish_theme_tokens(&[])?;
                    expansion
                        .store
                        .mount_sources_mut(self.token)
                        .scoped_tokens
                        .extend(expansion.scoped_tokens);
                    Ok(rules)
                });
                if let Ok(rules) = rules {
                    node.style = state;
                    if node.rules != rules {
                        node.rules = rules;
                        let hidden = !tree.eligibility(id).is_painted();
                        let direction = self
                            .program
                            .rtl_rules
                            .then(|| style::direction_override(tree, id));
                        let refresh = |tree: &mut UiTree| {
                            refresh_node(
                                tree,
                                store,
                                id,
                                node,
                                (self.token, &self.program),
                                false,
                                &mut [],
                            );
                        };
                        if layout_feedback {
                            tree.with_layout_feedback(refresh);
                        } else {
                            let mut refresh = refresh;
                            refresh(tree);
                        }
                        revealed |= hidden && tree.eligibility(id).is_painted();
                        revealed |= direction
                            .is_some_and(|before| before != style::direction_override(tree, id));
                    }
                }
            }
            if let Some(value) = parts.remove(&id) {
                let changes = store.mount_changes_mut(self.token);
                if node.style.part.as_deref() == value.as_str() {
                    changes.publish_binding(id, "part", &value, layout_feedback);
                    changes.part_changed(id);
                } else {
                    changes.proposed_parts.insert(id, value);
                }
            }
            let changes = store.mount_changes(self.token).expect("live mount");
            let _ =
                tree.set_tooltip_text(id, changes.prop(id, "tooltip").and_then(UiValue::as_str));
            let values = changes.props(id);
            if !tree.pseudo_state(id).contains(PseudoState::EXITING)
                && let Some(effects) = &mut node.effects
                && effects.set_stagger(find_prop(values, "animation-delay"))
            {
                effects.play_animations(
                    tree,
                    id,
                    None,
                    style::should_defer_animation(tree, id, values),
                    (fret_core::ChangeSource::Programmatic, SeatId::PRIMARY),
                );
            }
            if values.iter().any(|(name, _)| drag_property(name)) {
                let next = DragConfig::read(tree, id, values, self.links.as_deref());
                let previous = self.drag_rules.entry(id).or_default();
                next.apply(tree, id, previous, Arc::downgrade(&self.lifetime));
                *previous = next;
            } else if let Some(previous) = self.drag_rules.remove(&id) {
                DragConfig::default().apply(tree, id, &previous, Arc::downgrade(&self.lifetime));
            }
            if let Some(context) = find_prop(values, "key-context").and_then(UiValue::as_str) {
                tree.set_owned_key_context(
                    id,
                    Some(ContextTag(context.into())),
                    Arc::downgrade(&self.lifetime),
                );
                self.key_contexts.insert(id);
            } else if self.key_contexts.remove(&id) {
                tree.set_owned_key_context(id, None, Arc::downgrade(&self.lifetime));
            }
            tree.set_owned_command_context_slots(
                id,
                values.iter().filter_map(|(name, value)| {
                    let key = context_slot_key(name)?;
                    let masked = Some(key.strip_prefix("@mask:")).flatten();
                    let value = if masked.is_some() {
                        ContextSlotValue::Mask
                    } else {
                        ContextSlotValue::Value(value.clone())
                    };
                    Some((masked.unwrap_or(key).into(), value))
                }),
                Arc::downgrade(&self.lifetime),
            );
            let previous = self.focus_rules.get(&id);
            if previous.is_some() || values.iter().any(|(name, _)| focus_property(name)) {
                focus_changes.push(id);
                scope_changed |= FocusConfig::apply_scope(tree, id, values, previous);
            }
            if self.portals.is_portal(id)
                || self.layers.contains_key(&id)
                || store
                    .mount_changes(self.token)
                    .and_then(|c| c.prop(id, "layer"))
                    .is_some()
            {
                layer_changes.push(id);
            }
        }
        store
            .mount_changes_mut(self.token)
            .configuration
            .extend(pending);
        if scope_changed {
            focus_changes.extend(self.focus_rules.keys().copied());
            focus_changes.sort_unstable();
            focus_changes.dedup();
        }
        for id in focus_changes {
            let changes = store.mount_changes(self.token).expect("live mount");
            let values = changes.props(id);
            if values.iter().any(|(name, _)| focus_property(name)) {
                let config = FocusConfig::read(tree, id, values, self.links.as_deref());
                let previous = self.focus_rules.entry(id).or_default();
                config.apply(tree, id, previous);
                *previous = config;
            } else if let Some(previous) = self.focus_rules.remove(&id) {
                FocusConfig::default().apply(tree, id, &previous);
            }
        }
        if self.layers.is_empty() && layer_changes.is_empty() && self.portals.is_empty() {
            return revealed;
        }
        let surface = tree.interaction_root(self.root);
        if self.layer_surface.replace(surface) != Some(surface) {
            layer_changes.extend(self.layers.keys().copied());
        }
        layer_changes.sort_unstable();
        layer_changes.dedup();
        revealed |= self.portals.release_removed(tree, &self.exit_paint);
        for id in layer_changes {
            let parent = tree.layout_parent(id);
            revealed |= self.refresh_layer(tree, store, surface, id, opened_popovers);
            if self.program.rtl_rules && parent != tree.layout_parent(id) {
                store.mount_changes_mut(self.token).queue_configuration(id);
                revealed = true;
            }
        }
        revealed |= self.portals.sync(
            tree,
            surface,
            self.root,
            store.mount_presentation_seat(self.token),
        );
        revealed
    }

    fn refresh_layer(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        surface: NodeId,
        id: NodeId,
        opened_popovers: &mut SmallVec<[NodeId; 1]>,
    ) -> bool {
        let values = store
            .mount_changes(self.token)
            .and_then(|changes| changes.values.get(&id));
        if self.portals.is_portal(id) {
            if self.layers.remove(&id).is_some() {
                self.retiring_layers.remove(&id);
                tree.unregister_layer(id);
            }
            if let Some(values) = values {
                let presence = store
                    .mount_changes(self.token)
                    .and_then(|changes| changes.presence_property(id));
                self.portals.configure(tree, surface, id, values, presence);
            }
            return false;
        }
        let request = values.and_then(|values| {
            LayerRequest::read(
                tree,
                surface,
                id,
                values,
                self.links.as_deref(),
                store
                    .mount_changes(self.token)
                    .and_then(|changes| changes.presence_property(id)),
            )
        });
        if request.is_none() {
            self.retiring_layers.remove(&id);
            if self.layers.remove(&id).is_some() {
                tree.unregister_layer(id);
            }
            return false;
        }
        if self.layers.get(&id) == Some(&request) {
            if request == Some(LayerRequest::Parked)
                && !tree.pseudo_state(id).contains(PseudoState::EXITING)
            {
                let _ = tree.close_layer(id);
            }
            return false;
        }
        let was_exiting = tree.pseudo_state(id).contains(PseudoState::EXITING);
        if !was_exiting && let Some(LayerRequest::Open(surface, layer)) = request {
            match tree.update_open_layer(surface, layer) {
                Ok(true) => {
                    self.layers.insert(id, request);
                    return false;
                }
                Err(_) => return false,
                Ok(false) => {}
            }
        }
        if request == Some(LayerRequest::Parked) && tree.retire_layer(id) {
            if tree.pseudo_state(id).contains(PseudoState::EXITING) {
                self.retiring_layers.insert(id);
            }
            self.layers.insert(id, request);
            return false;
        }
        self.retiring_layers.remove(&id);
        if !was_exiting || !matches!(request, Some(LayerRequest::Open(..))) {
            let _ = tree.close_layer(id);
        }
        match request {
            Some(LayerRequest::Open(surface, layer)) => {
                let opener = values
                    .and_then(|values| find_prop(values, "placement"))
                    .and_then(UiValue::as_str)
                    .filter(|placement| *placement == "context-menu")
                    .and(layer.anchor)
                    .and_then(|anchor| tree.context_menu_command_context(surface, anchor));
                let opened = match opener {
                    Some(opener) => tree.open_layer_with_command_context(surface, layer, opener),
                    None => tree.open_layer(surface, layer),
                };
                if opened.is_ok() {
                    let node = &mut self.nodes[id];
                    if !was_exiting
                        && !tree.pseudo_state(id).contains(PseudoState::STARTING)
                        && node.rules.watches(PseudoState::STARTING)
                    {
                        tree.mark_starting(id);
                        if node.sync_selector_states(tree, id, tree.pseudo_state(id)) {
                            refresh_node(
                                tree,
                                store,
                                id,
                                node,
                                (self.token, &self.program),
                                true,
                                &mut [],
                            );
                        }
                    }
                    if matches!(layer.kind, LayerKind::Popover | LayerKind::HoverCard) {
                        opened_popovers.push(id);
                    }
                } else {
                    let _ = tree.park_layer(id);
                    if matches!(opened, Err(fret_core::TreeError::MountOverlayLimit(_))) {
                        self.layers.insert(id, Some(LayerRequest::Parked));
                        return false;
                    }
                }
            }
            Some(LayerRequest::Parked) => {
                let _ = tree.park_layer(id);
            }
            None => {}
        }
        self.layers.insert(id, request);
        tree.layers().contains(id)
    }

    fn refresh_semantics(&mut self, tree: &mut UiTree, store: &mut DataStore) -> (usize, bool) {
        let changes = store.mount_changes_mut(self.token);
        if changes.semantics.is_empty() {
            return (0, false);
        }
        let mut pending = std::mem::take(&mut changes.semantics);
        let mut patched = 0;
        let mut revealed = false;
        for (id, fields) in pending.drain() {
            let was_hidden =
                fields.contains(&SemanticProperty::Hidden) && !tree.eligibility(id).is_painted();
            patched += self.apply_semantics(tree, id, &fields, changes);
            revealed |= was_hidden && tree.eligibility(id).is_painted();
        }
        changes.semantics = pending;
        (patched, revealed)
    }

    fn apply_semantics(
        &mut self,
        tree: &mut UiTree,
        id: NodeId,
        fields: &[SemanticProperty],
        changes: &MountChanges,
    ) -> usize {
        let defaults = self
            .nodes
            .get(id)
            .and_then(|node| self.program.tag_semantics(&node.tag));
        if let Some(links) = &mut self.links {
            links.track_relations(tree, id, fields, changes);
        }
        semantics::apply(tree, id, fields, changes, self.links.as_deref(), defaults)
    }

    fn refresh_selectors(&mut self, tree: &mut UiTree, store: &mut DataStore) -> bool {
        let mut revealed = false;
        let changed: SmallVec<[_; 8]> = tree
            .drain_pseudo_changes(|id| self.nodes.contains_key(*id))
            .collect();
        for (id, transitions) in changed {
            if self.exit_paint.contains(&id) {
                continue;
            }
            let was_hidden = !tree.eligibility(id).is_painted();
            let direction = self
                .program
                .rtl_rules
                .then(|| style::direction_override(tree, id));
            for change in transitions {
                if self.nodes[id].sync_selector_states(tree, id, change.state) {
                    tree.with_cue_origin(change.origin, |tree| {
                        style::refresh_node_for_input(
                            tree,
                            store,
                            id,
                            &mut self.nodes[id],
                            (self.token, &self.program),
                            change.origin,
                        );
                        if !tree.is_exiting_subtree(id) {
                            sync_texture_resource(tree, store, id, &self.nodes[id], self.token);
                        }
                        let changes = store.mount_changes_mut(self.token);
                        if let Some(fields) = changes.semantics.remove(&id) {
                            self.apply_semantics(tree, id, &fields, changes);
                        }
                    });
                }
            }
            let node = &mut self.nodes[id];
            if node.sync_selector_states(tree, id, tree.pseudo_state(id)) {
                refresh_node(
                    tree,
                    store,
                    id,
                    node,
                    (self.token, &self.program),
                    false,
                    &mut [],
                );
            }
            tree.finish_exit_transition(id);
            revealed |= was_hidden && tree.eligibility(id).is_painted();
            revealed |=
                direction.is_some_and(|before| before != style::direction_override(tree, id));
        }
        let attrs: SmallVec<[_; 8]> = tree
            .drain_state_attr_changes(|id| self.nodes.contains_key(*id))
            .collect();
        for id in attrs {
            let node = &mut self.nodes[id];
            if !self.exit_paint.contains(&id)
                && node.sync_selector_states(tree, id, tree.pseudo_state(id))
            {
                let was_hidden = !tree.eligibility(id).is_painted();
                let direction = self
                    .program
                    .rtl_rules
                    .then(|| style::direction_override(tree, id));
                refresh_node(
                    tree,
                    store,
                    id,
                    node,
                    (self.token, &self.program),
                    false,
                    &mut [],
                );
                revealed |= was_hidden && tree.eligibility(id).is_painted();
                revealed |=
                    direction.is_some_and(|before| before != style::direction_override(tree, id));
            }
        }
        let (_, semantics_revealed) = self.refresh_semantics(tree, store);
        revealed || semantics_revealed
    }
    accessors! {
        /// Previews a cascade state while preserving the tree's actual input state.
        #[must_use]
        pub fn force_pseudo(&mut self, tree: &mut UiTree, store: &mut DataStore,
            id: NodeId, forced: Option<PseudoState>) -> bool = {
            if self.check_owner(tree, store).is_err() || store.mount_changes(self.token).is_none() || tree.kind(id).is_none() { return false; }
            let Some(node) = self.nodes.get_mut(id) else { return false };
            node.forced = forced;
            if node.sync_selector_states(tree, id, tree.pseudo_state(id)) {
                refresh_node(tree, store, id, node, (self.token, &self.program), false, &mut []);
                self.refresh_semantics(tree, store);
            }
            true
        };
        /// Applies theme layers in order. Subtree theme overrides retain precedence.
        pub fn set_themes(&mut self, tree: &mut UiTree, store: &mut DataStore,
            names: impl IntoIterator<Item = SmolStr>) -> Result<()> = {
            self.check_owner(tree, store)?;
            self.ensure_mounted(store)?;
            let overrides: Box<[_]> = names.into_iter().collect();
            if let Some(themes) = self.next_theme_stack(&self.program, store, &overrides) {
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

    fn apply(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        replacement: Option<(Arc<CompiledModule>, &FxHashSet<SmolStr>)>,
        themes: Option<ThemeStack>,
        mode: ApplyMode<'_, '_>,
        presence: Option<&mut PresenceSettlement<'_>>,
    ) -> Checked<FlushStats> {
        let mut publication = store.begin_publication();
        let prepared = self
            .prepare_apply(
                tree,
                &mut publication,
                replacement,
                themes,
                mode,
                PrepareFlags {
                    presence: presence.is_some(),
                    ..Default::default()
                },
            )
            .and_then(|prepared| {
                publication.validate_gpu_reservations()?;
                Ok(prepared)
            });
        let prepared = match prepared {
            Ok(prepared) => prepared,
            Err(error) => {
                publication.reject_publication(tree);
                return Err(error);
            }
        };
        publication.start_atomic_publish(prepared.closing_layers.iter().copied());
        let (stats, changed) = self.publish_apply(tree, &mut publication, prepared);
        publication.finish_publication(tree);
        drop(publication);
        if let Some(settle) = presence
            && !changed.is_empty()
        {
            settle(tree, store, self, &changed);
        }
        tree.flush_observer_invalidations();
        Ok(stats)
    }

    fn prepare_apply(
        &self,
        tree: &mut UiTree,
        store: &mut DataStore,
        replacement: Option<(Arc<CompiledModule>, &FxHashSet<SmolStr>)>,
        themes: Option<ThemeStack>,
        mode: ApplyMode<'_, '_>,
        flags: PrepareFlags<'_>,
    ) -> Checked<PreparedApply> {
        let PrepareFlags {
            presence: preflight_presence,
            controller_reconcile,
            previous_candidate,
        } = flags;
        self.ensure_root(tree)?;
        let reset_state = matches!(mode, ApplyMode::Reset);
        let (initial, initial_parent, inherited_rtl, pool) = match mode {
            ApplyMode::Mount(initial) => (Some(initial), None, None, None),
            ApplyMode::PoolMount(parent, rtl, seed) => {
                (Some(InitialMount::default()), parent, rtl, Some(seed))
            }
            _ => (None, None, None, None),
        };
        let current_program = Arc::clone(&self.program);
        let program = replacement
            .as_ref()
            .map_or(&current_program, |(program, _)| program);
        let container_sites = replacement
            .as_ref()
            .map(|_| admission::container_sites(program));
        let sites = container_sites.as_ref().unwrap_or(&self.container_sites);
        let interaction_limits = replacement
            .is_some()
            .then(|| program.sandbox.as_ref())
            .flatten()
            .map(|sandbox| {
                (
                    sandbox.policy.limits.max_overlays,
                    sandbox.policy.limits.max_timers,
                )
            });
        if let Some((overlays, timers)) = interaction_limits {
            tree.check_mount_interaction_limits(self.root, overlays, timers)
                .map_err(mount_limit_issue)?;
        }
        if replacement.is_some() && initial.is_none() {
            program.validate_input_roles(&self.template, |role| {
                store.has_input_role(self.token, role)
            })?;
        }
        let style_spans = replacement.as_ref().and_then(|(next, writes)| {
            writes
                .is_empty()
                .then(|| style_patch(&self.program.source, &next.source))
                .flatten()
        });
        let prior = replacement.is_some().then(|| {
            self.nodes
                .iter()
                .filter(|(id, _)| self.is_live_node(*id))
                .map(|(id, node)| {
                    (
                        id,
                        (
                            node.span,
                            super::ReloadEvidence {
                                key: tree.key(id).map(SmolStr::new),
                                handle: node.style.selector_id.clone(),
                                instance: node.owner,
                                ordinal: node.identity.ordinal,
                            },
                        ),
                    )
                })
                .collect()
        });
        if !self.nodes.is_empty()
            && program.sandbox.is_none()
            && self.program.sandbox.is_none()
            && !program.style_links()
            && !self.program.style_links()
            && program.choreography.is_empty()
            && self.program.choreography.is_empty()
            && !self.virtual_dirty
            && !store
                .mount_changes(self.token)
                .is_some_and(|changes| changes.structural_dirty)
        {
            let theme_only = themes.is_some()
                && replacement.is_none()
                && program.sites.is_none()
                && !store.has_structural_reads(self.token)
                && store.mount_sources_mut(self.token).scoped_tokens.is_empty();
            if !preflight_presence
                && program.rtl_rules == self.program.rtl_rules
                && sites.is_empty()
                && (style_spans.is_some() || theme_only)
            {
                return self.prepare_styles(
                    tree,
                    store,
                    replacement.map(|(program, _)| program),
                    themes,
                    style_spans,
                    prior,
                );
            }
        }
        let namespace = &self.namespace;
        let next_themes = themes.as_deref().unwrap_or(&self.themes);
        let names = self.themes.iter().chain(next_themes).map(SmolStr::as_str);
        let completed_deferred = self
            .deferred_presence
            .iter()
            .any(|&id| !tree.pseudo_state(id).contains(PseudoState::EXITING));
        let mut closing_layers = SmallVec::new();
        let prepared = store.prepare_owned_mount(self.token, |store, sources| {
            let style_rebuild = replacement.is_some()
                || program.sandbox.is_some()
                || store.has_structural_reads(self.token)
                || !sources.scoped_tokens.is_empty()
                || program.rules(names).next().is_some();
            if let Some(initial) = &initial {
                if let Some(environment) = initial.environment {
                    store.set_surface_environment(tree, self.surface, environment);
                }
                if let Some((seat, roles)) = &initial.input {
                    store.register_mount_input(tree, self.token, self.surface, *seat, roles);
                }
            }
            stage_projections(program, tree, store, self.token, self.surface);
            let initial_themes = initial
                .as_ref()
                .and_then(|_| self.next_theme_stack(program, store, &self.theme_overrides));
            let next_themes = initial_themes.as_deref().unwrap_or(next_themes);
            store.sync_mount_input(tree);
            store.sync_localizer();
            let tokens = (themes.is_some() || replacement.is_some())
                .then(|| program.install_tokens(next_themes, store, namespace, &sources.tokens))
                .transpose()?;
            let mut expansion = Expansion::new(
                program,
                store,
                namespace,
                next_themes,
                (self.tree, self.surface),
            );
            expansion.virtual_adapters = Some(&self.virtual_adapters);
            if program.rtl_rules {
                let fallback = expansion
                    .store
                    .locale_direction()
                    .unwrap_or_else(|| tree.root_direction());
                let root = initial_parent
                    .or_else(|| (self.root != NodeId::default()).then_some(self.root));
                expansion.rtl = inherited_rtl
                    .unwrap_or_else(|| style::inherited_rtl(tree, root, fallback.is_rtl()));
            }
            let no_writes = FxHashSet::default();
            let writes = if reset_state {
                expansion.state_defaults = StateDefaults::Reset;
                for path in self.instances.paths() {
                    if expansion.store.is_local_state(path) {
                        expansion.store.reset_source(path);
                    }
                }
                Some(&no_writes)
            } else if let Some((_, writes)) = &replacement {
                expansion.state_defaults = StateDefaults::Refresh;
                Some(*writes)
            } else {
                None
            };
            let definitions = writes
                .map(|writes| expansion.install(&sources.definitions, writes))
                .transpose()?;
            let mut derived = if preflight_presence {
                expansion.store.settle_on(None, Some(tree))?
            } else {
                expansion
                    .store
                    .settle(definitions.as_ref().map(|defs| &defs.computed))?
            };
            let structural = controller_reconcile
                || reset_state
                || replacement.is_some()
                || completed_deferred
                || self.virtual_dirty
                || expansion
                    .store
                    .mount_changes(self.token)
                    .is_some_and(|changes| changes.structural_dirty)
                || expansion.store.has_staged_structural_changes(self.token);
            let mut rebuild = structural
                || !preflight_presence && themes.is_none()
                || themes.is_some() && style_rebuild;
            if preflight_presence {
                let mut closing = SmallVec::new();
                let (part_updates, reversing) =
                    expansion
                        .store
                        .preflight_presence(tree, self.token, rebuild, &mut closing)?;
                closing_layers = self.closing_controller_layers(tree, expansion.store, &closing);
                rebuild |= reversing && !self.deferred_presence.is_empty();
                if !part_updates.is_empty() {
                    super::validation::validate_part_changes(
                        program,
                        tree,
                        &self.nodes,
                        &self.exit_paint,
                        &part_updates,
                    )?;
                }
            }
            let keymap = replacement
                .is_some()
                .then(|| program.build_keymap(expansion.store))
                .transpose()?;
            let mut retained = self.retained_gpu(tree);
            let desired = if rebuild {
                let template = program.template(&self.template, Span::default())?;
                let mut root = Scope::default();
                if program.sites.is_some() {
                    let instance = self.root_instance();
                    root.instance = Some(instance);
                    expansion.root_owner = root.instance;
                    expansion.instances.set_owner(instance, &self.template);
                    expansion.previous_instances = Some(&self.instances);
                    expansion.staged_instances = previous_candidate.map(|tree| &tree.instances);
                }
                let nodes =
                    DesiredForest(expansion.root_children(root, template, &self.template, pool)?);
                let roots = &nodes.0;
                admission::verify_expanded_container_axes(program, sites, roots, next_themes)?;
                super::validation::validate_candidate_parts(program, roots)?;
                cascade::validate_visual_subscribers(
                    program,
                    roots,
                    semantics::VisualLink::source,
                )?;
                super::validation::validate_effect_ownership(program, expansion.store, roots)?;
                super::portal::validate_candidate(roots)?;
                self.preflight_virtual_owners(tree)?;
                let player = expansion.store.choreography.take(self.tree, self.token);
                let choreography = player.prepare(
                    tree,
                    &mut expansion,
                    self.root,
                    &self.nodes,
                    roots,
                    replacement.is_some(),
                );
                expansion
                    .store
                    .choreography
                    .put(self.tree, self.token, player);
                let choreography = choreography?;
                let may_retain = self
                    .nodes
                    .keys()
                    .any(|id| self.is_live_node(id) && tree.can_retain_exit(id))
                    || choreography
                        .as_ref()
                        .is_some_and(|plan| !plan.retiring_roots.is_empty());
                if may_retain {
                    retained = retained.combine(self.gpu_live, Span::default())?;
                }
                let mut retired_tokens: Vec<_> = sources
                    .scoped_tokens
                    .difference(&expansion.scoped_tokens)
                    .copied()
                    .collect();
                if let Some(staged) = previous_candidate {
                    let active_state: FxHashSet<_> = expansion.instances.paths().collect();
                    retired_tokens.extend(
                        staged
                            .scoped_tokens
                            .difference(&expansion.scoped_tokens)
                            .copied()
                            .chain(staged.instances.retired(&expansion.instances))
                            .chain(staged.retired_tokens.iter().copied())
                            .filter(|path| {
                                !active_state.contains(path)
                                    && !expansion.scoped_tokens.contains(path)
                            }),
                    );
                    retired_tokens.sort_unstable_by_key(|path| path.0);
                    retired_tokens.dedup();
                }
                derived += expansion.finish_theme_tokens(&retired_tokens)?;
                let (gpu, overlays) =
                    admission::preflight_gpu(program, roots, next_themes, retained)?;
                if let Some(sandbox) = &program.sandbox {
                    self.preflight_overlays(tree, sandbox.policy.limits.max_overlays, overlays)?;
                }
                let total = gpu.combine(retained, Span::default())?;
                admission::check_surface(program, total, tree, expansion.store, self.surface)?;
                expansion.store.stage_gpu_reservation(
                    self.token,
                    tree.interaction_root(self.surface),
                    total,
                );
                Some(Box::new(PreparedTree {
                    nodes,
                    watched: expansion.watched,
                    watched_rows: expansion.watched_rows,
                    has_links: expansion.has_links,
                    node_ref_epoch: expansion.node_ref_epoch,
                    instances: expansion.instances,
                    root_theme: expansion.root_theme,
                    retired_tokens,
                    scoped_tokens: expansion.scoped_tokens,
                    gpu,
                    choreography,
                }))
            } else {
                let total = self.gpu_live.combine(retained, Span::default())?;
                admission::check_surface(program, total, tree, expansion.store, self.surface)?;
                expansion.store.stage_gpu_reservation(
                    self.token,
                    tree.interaction_root(self.surface),
                    total,
                );
                None
            };
            Ok((
                desired,
                derived,
                keymap,
                initial_themes,
                retained,
                definitions,
                tokens,
            ))
        });
        let (
            (desired, derived, keymap, initial_themes, retained, definitions, tokens),
            notifications,
        ) = prepared?;
        Ok(PreparedApply {
            replacement: replacement.map(|(program, _)| program),
            container_sites,
            themes: initial_themes.or(themes),
            spans: style_spans,
            prior,
            derived,
            notifications,
            closing_layers,
            plan: ApplyPlan::Reconcile(PreparedReconcile {
                reset_state,
                initial: initial.is_some(),
                initial_parent,
                interaction_limits,
                preflight_presence,
                desired,
                keymap,
                retained,
                definitions,
                tokens,
            }),
        })
    }

    fn publish_apply(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        prepared: PreparedApply,
    ) -> (FlushStats, SmallVec<[NodeId; 4]>) {
        let PreparedApply {
            replacement,
            container_sites,
            themes,
            spans: style_spans,
            prior,
            derived,
            notifications,
            closing_layers: _,
            plan,
        } = prepared;
        if let Some(sites) = container_sites {
            self.container_sites = sites;
        }
        store.publish_mount(self.token, self.tree, notifications, |store| {
            let plan = match plan {
                ApplyPlan::Reconcile(plan) => plan,
                ApplyPlan::Styles(plan) => {
                    let stats = self.publish_styles(
                        tree,
                        store,
                        replacement,
                        themes,
                        style_spans,
                        plan,
                        derived,
                    );
                    if let Some(prior) = prior {
                        self.publish_reload_impact(
                            prior,
                            &FxHashMap::default(),
                            &FxHashSet::default(),
                        );
                    }
                    return (stats, SmallVec::new());
                }
            };
            let PreparedReconcile {
                reset_state,
                initial,
                initial_parent,
                interaction_limits,
                preflight_presence,
                desired,
                keymap,
                retained,
                definitions,
                tokens,
            } = plan;
            if reset_state {
                for id in self.live_nodes().chain(std::iter::once(self.root)) {
                    tree.cancel_node_edits(id);
                }
                store.cancel_mount_edits(tree, |id| id == self.root || self.nodes.contains_key(id));
                self.record_session_reset(store);
            }
            if initial {
                self.root = tree.spawn(
                    NodeKind::Box,
                    NodeStyle::default().with(|style| {
                        style.pointer_filter = fret_core::PointerFilter::IgnoreSelf;
                    }),
                );
                if let Some(parent) = initial_parent {
                    tree.append_child(parent, self.root)
                        .expect("validated pool parent and fresh mount root");
                }
                if self.surface == NodeId::default() {
                    self.surface = self.root;
                    store.publish_mount_surface(self.tree, self.token, self.root);
                }
                tree.set_command_scope_owner(self.root, Arc::downgrade(&self.lifetime));
            }
            if let Some((overlays, timers)) = interaction_limits {
                tree.set_mount_interaction_limits(
                    self.root,
                    Arc::downgrade(&self.lifetime),
                    overlays,
                    timers,
                )
                .expect("prepared mount interaction limits");
            }
            self.refresh_retired_layers(tree, store);
            let (mut presence_stats, reversing, mut changed) = if preflight_presence {
                self.settle_presence(tree, store)
            } else {
                Default::default()
            };
            changed.extend_from_slice(&reversing);
            if let Some(themes) = themes {
                self.themes = themes;
            }
            store.sync_tree_language(tree);
            let sources = store.mount_sources_mut(self.token);
            if let Some(definitions) = definitions {
                sources.definitions = definitions;
            }
            if let Some(tokens) = tokens {
                sources.tokens = tokens;
            }
            let Some(desired) = desired else {
                presence_stats.accumulate(self.flush_changes(tree, store, derived));
                self.gpu_retained = retained;
                store.publish_gpu_reservation(
                    self.token,
                    tree.interaction_root(self.surface),
                    self.gpu_admission_budget(),
                );
                return (presence_stats, changed);
            };
            let PreparedTree {
                mut nodes,
                watched,
                watched_rows,
                has_links,
                node_ref_epoch,
                instances,
                root_theme,
                retired_tokens,
                scoped_tokens,
                gpu,
                choreography,
            } = *desired;
            sources.scoped_tokens = scoped_tokens;
            store.watch(self.token, watched);
            store.watch_rows(self.token, watched_rows);
            let changes = store.mount_changes_mut(self.token);
            changes.structural_dirty = false;
            changes.proposed_parts.clear();
            let program = replacement.as_ref().unwrap_or(&self.program);
            changes.selector_attrs = Arc::clone(&program.selector_attrs);
            changes.rtl_rules = program.rtl_rules;
            changes
                .configuration
                .extend(self.layers.keys().map(|&id| (id, false)));
            self.nodes.retain(|id, node| {
                if tree.kind(id).is_some() {
                    return true;
                }
                store
                    .mount_changes_mut(self.token)
                    .remove(id, node.host_container);
                store.unsubscribe_node(tree.id(), id);
                store.events.remove(&(tree.id(), id));
                if let Some(links) = &mut self.links {
                    links.unregister(tree, id);
                }
                self.drag_rules.remove(&id);
                self.key_contexts.remove(&id);
                self.node_instances.remove(id);
                self.exit_paint.remove(&id);
                self.dormant_children.remove(&id);
                self.virtual_viewports.remove(&id);
                self.virtual_rows.remove(&id);
                self.virtual_write_generations.remove(id);
                false
            });
            let mut resets = SessionResets {
                reload: replacement.is_some() && style_spans.is_none(),
                style_spans,
                reversing: reversing.clone(),
                choreography,
                ..Default::default()
            };
            if has_links {
                self.links.get_or_insert_with(Box::default);
            }
            if let Some(links) = &mut self.links {
                links.begin_rebuild(node_ref_epoch, store.mount_changes_mut(self.token));
            }
            let candidate = replacement.as_ref().unwrap_or(&self.program).clone();
            self.attachment_handles.clear();
            self.attachment_requests.clear();
            self.portals.begin_rebuild();
            self.reconcile(
                tree,
                store,
                self.root,
                (&candidate, std::mem::take(&mut nodes.0)),
                (false, false),
                &mut resets,
            );
            let previous_decorators = std::mem::take(&mut self.decorators);
            self.decorators
                .extend(self.attachment_requests.drain(..).filter_map(
                    |(decorator, attachment)| {
                        Some(super::DecoratorAttachment {
                            decorator,
                            primary: *self.attachment_handles.get(&attachment.target)?,
                            route: attachment.route,
                        })
                    },
                ));
            if self.decorators != previous_decorators {
                let changes = store.mount_changes_mut(self.token);
                for edge in &self.decorators {
                    changes.changed(edge.decorator);
                }
                for edge in previous_decorators {
                    if self.is_live_node(edge.decorator) {
                        changes.changed(edge.decorator);
                    }
                }
            } else {
                self.decorators = previous_decorators;
            }
            self.attachment_handles.clear();
            self.virtual_dirty = false;
            if let Some(keymap) = keymap {
                tree.install_owned_keymap(self.root, keymap, Arc::downgrade(&self.lifetime));
            }
            for path in retired_tokens {
                store.retire_instance_path(self.token, path);
            }
            for path in self.instances.retired(&instances) {
                store.retire_instance_path(self.token, path);
            }
            self.instances = instances;
            self.root_theme = root_theme;
            store.finish_rows(tree, self.token);
            if let Some(links) = &mut self.links {
                links.finish(tree, store.mount_changes_mut(self.token));
            }
            if let Some(program) = replacement {
                self.program = program;
            }
            presence_stats.accumulate(self.flush_changes(tree, store, derived));
            for (seat, id) in resets.focus {
                tree.recover_reset_focus(seat, id, |id| {
                    resets.nodes.contains(&id)
                        || resets.reload
                            && self
                                .nodes
                                .get(id)
                                .is_some_and(|node| node.identity.ordinal.is_some())
                });
            }
            let changes = store.mount_changes_mut(self.token);
            if changes.track_changes {
                for &id in &resets.nodes {
                    if changes.pending.get(&id) != Some(&Change::Spawned) {
                        changes.sessions_reset.insert(id);
                    }
                }
            }
            if let Some(prior) = prior {
                self.publish_reload_impact(prior, &resets.reasons, &resets.changed_routes);
            }
            self.refresh_selectors(tree, store);
            if let Some(plan) = resets.choreography {
                let mut choreography = store.choreography.take(self.tree, self.token);
                let privacy_generation = store.privacy_generation();
                choreography.commit(
                    tree,
                    store.action_interner_mut(),
                    (self.root, privacy_generation),
                    plan,
                );
                for id in choreography.take_released() {
                    self.forget_node(tree, store, id);
                }
                store.choreography.put(self.tree, self.token, choreography);
            }
            self.gpu_live = gpu;
            self.gpu_retained = if self.has_retained_paint(tree) {
                retained
            } else {
                GpuAdmissionBudget::default()
            };
            store.publish_gpu_reservation(
                self.token,
                tree.interaction_root(self.surface),
                self.gpu_admission_budget(),
            );
            (presence_stats, changed)
        })
    }

    fn prepare_styles(
        &self,
        tree: &UiTree,
        store: &mut DataStore,
        replacement: Option<Arc<CompiledModule>>,
        themes: Option<ThemeStack>,
        spans: Option<FxHashMap<Span, Span>>,
        prior: Option<ReloadEvidenceMap>,
    ) -> Checked<PreparedApply> {
        let program = replacement.as_ref().unwrap_or(&self.program);
        let next_themes = themes.as_deref().unwrap_or(&self.themes);
        let sources = std::mem::take(store.mount_sources_mut(self.token));
        let result = store.prepare_mount(self.token, |store| {
            stage_projections(program, tree, store, self.token, self.surface);
            store.sync_mount_input(tree);
            store.sync_localizer();
            let tokens =
                program.install_tokens(next_themes, store, &self.namespace, &sources.tokens)?;
            let mut derived = store.settle(None)?;
            let mut expansion = Expansion::new(
                program,
                store,
                &self.namespace,
                next_themes,
                (self.tree, self.surface),
            );
            let mut changed = Vec::new();
            for (id, node) in &self.nodes {
                if self.exit_paint.contains(&id) {
                    continue;
                }
                let mut next = node.style.clone();
                selector_state(
                    program,
                    expansion.store,
                    &node.props,
                    (node.max_string_bytes, Some((tree.id(), id))),
                    &mut next,
                );
                let mut rules = expansion.style_properties(
                    &node.tag,
                    node.span.file_id,
                    &next,
                    Some((tree, id)),
                )?;
                rules.keep_attached(&node.rules, &node.tag, &next, Some((tree, id)));
                {
                    super::validation::validate_private_geometry(
                        program,
                        expansion.store,
                        node,
                        rules.props.iter(),
                    )?;
                }
                if node.style != next
                    || node.rules != rules
                    || node
                        .rules
                        .props
                        .iter()
                        .map(|rule| rule.2)
                        .ne(rules.props.iter().map(|rule| rule.2))
                {
                    changed.push((id, next, rules));
                }
            }
            let part_changes = changed
                .iter()
                .filter_map(|(id, style, _)| {
                    (self.nodes[*id].style.part != style.part).then_some((*id, &style.part))
                })
                .map(|(id, part)| (id, part.clone()))
                .collect();
            super::validation::validate_part_changes(
                program,
                tree,
                &self.nodes,
                &self.exit_paint,
                &part_changes,
            )?;
            derived += expansion.finish_theme_tokens(&[])?;
            Ok((
                PreparedStyles {
                    changed,
                    tokens,
                    scoped_tokens: expansion.scoped_tokens,
                },
                derived,
            ))
        });
        *store.mount_sources_mut(self.token) = sources;
        let ((plan, derived), notifications) = result?;
        Ok(PreparedApply {
            replacement,
            container_sites: None,
            themes,
            spans,
            prior,
            derived,
            notifications,
            closing_layers: SmallVec::new(),
            plan: ApplyPlan::Styles(plan),
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn publish_styles(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        replacement: Option<Arc<CompiledModule>>,
        themes: Option<ThemeStack>,
        spans: Option<FxHashMap<Span, Span>>,
        plan: PreparedStyles,
        derived: usize,
    ) -> FlushStats {
        let sources = store.mount_sources_mut(self.token);
        sources.tokens = plan.tokens;
        sources.scoped_tokens.extend(plan.scoped_tokens);
        if let Some(program) = replacement {
            let changes = store.mount_changes_mut(self.token);
            changes.selector_attrs = Arc::clone(&program.selector_attrs);
            changes.rtl_rules = program.rtl_rules;
            self.program = program;
        }
        if let Some(themes) = themes {
            self.themes = themes;
        }
        store.sync_tree_language(tree);
        if let Some(spans) = spans.as_ref() {
            for (id, node) in &mut self.nodes {
                if let Some(&span) = spans.get(&node.span) {
                    node.span = span;
                    if (tree.authored_semantics(id).is_some())
                        && let Ok(mut node) = tree.node_mut(id)
                    {
                        node.set_source_span(span);
                    }
                }
                for property in &mut node.props {
                    if let Some(span) = property.2.as_ref().and_then(|span| spans.get(span)) {
                        property.2 = Some(*span);
                    }
                    if let PropertyValue::Declaration(entries, _) = &mut property.1
                        && entries.iter().any(|entry| spans.contains_key(&entry.span))
                    {
                        *entries = entries
                            .iter()
                            .cloned()
                            .map(|mut entry| {
                                entry.span = spans.get(&entry.span).copied().unwrap_or(entry.span);
                                entry
                            })
                            .collect();
                    }
                }
            }
        }
        for (id, state, rules) in plan.changed {
            let node = &mut self.nodes[id];
            let changed = node.rules != rules;
            if node.style.part != state.part {
                let changes = store.mount_changes_mut(self.token);
                changes.part_changed(id);
                changes.proposed_parts.remove(&id);
                changes.publish_binding(
                    id,
                    "part",
                    &state.part.as_deref().map_or(UiValue::Null, UiValue::from),
                    false,
                );
            }
            node.style = state;
            node.rules = rules;
            if changed {
                refresh_node(
                    tree,
                    store,
                    id,
                    node,
                    (self.token, &self.program),
                    false,
                    &mut [],
                );
            }
        }
        self.flush_changes(tree, store, derived)
    }

    /// The latest per-mount paint reservation for restricted content.
    pub fn gpu_admission_budget(&self) -> GpuAdmissionBudget {
        // Both parts have been checked together before publication.
        self.gpu_live
            .combine(self.gpu_retained, Span::default())
            .expect("admitted paint reservation")
    }

    fn has_retained_paint(&self, tree: &UiTree) -> bool {
        !self.exit_paint.is_empty()
            || !self.retiring_layers.is_empty()
            || !self.deferred_presence.is_empty()
            || tree.layers().paint_order().any(|layer| {
                self.nodes.contains_key(layer.root)
                    && tree.pseudo_state(layer.root).contains(PseudoState::EXITING)
            })
    }

    fn retained_gpu(&self, tree: &UiTree) -> GpuAdmissionBudget {
        if self.has_retained_paint(tree) {
            self.gpu_retained
        } else {
            GpuAdmissionBudget::default()
        }
    }

    fn preflight_overlays(&self, tree: &UiTree, limit: usize, candidate: usize) -> Checked<()> {
        if candidate == 0 || self.root == NodeId::default() {
            return Ok(());
        }
        // Credit active authored slots against candidate demand. The core limit
        // check accounts for all other reservations by their recorded mount.
        let authored = if self.program.sandbox.is_some() {
            tree.layers()
                .paint_order()
                .filter(|layer| {
                    let root = layer.root;
                    self.is_live_node(root)
                        && tree.same_interaction_mount(root, self.root)
                        && !tree.pseudo_state(root).contains(PseudoState::EXITING)
                        && (matches!(self.layers.get(&root), Some(Some(LayerRequest::Open(..))))
                            || self.portals.is_portal(root))
                })
                .count()
        } else {
            0
        };
        let extra = candidate.saturating_sub(authored);
        let over_limit = || crate::SandboxLimit::Overlays.issue(limit, Span::default());
        let headroom = limit.checked_sub(extra).ok_or_else(over_limit)?;
        tree.check_mount_interaction_limits(self.root, headroom, usize::MAX)
            .map_err(|_| over_limit())
    }

    fn preflight_virtual_owners(&self, tree: &UiTree) -> Result<()> {
        let span = Span::default();
        for (&viewport, (parent, owner)) in &self.virtual_viewports {
            span.ensure(
                tree.parent(viewport) == Some(*parent),
                "virtual viewport is detached from its owner",
            )?;
            if !owner.is_adapter() {
                span.ensure(
                    tree.children(viewport)
                        .iter()
                        .all(|node| self.nodes.contains_key(*node)),
                    "host rows attached to an authored viewport",
                )?;
            }
        }
        for (&row, occupancy) in &self.virtual_rows {
            span.ensure(
                tree.parent(row) == Some(occupancy.parent),
                "virtual row is detached from its owner",
            )?;
            let mut pending = SmallVec::<[NodeId; 16]>::from_slice(tree.children(row));
            while let Some(node) = pending.pop() {
                span.ensure(
                    self.nodes.contains_key(node),
                    "virtual row contains a host child without a reset contract",
                )?;
                pending.extend_from_slice(tree.children(node));
            }
        }
        Ok(())
    }

    fn match_shifted_containers(
        &self,
        tree: &UiTree,
        old: &[NodeId],
        next: &[Desired],
    ) -> Vec<Option<usize>> {
        use super::Identity;

        type Witness = (Identity, SmolStr, Option<InstanceId>);
        fn record(
            entries: &mut FxHashMap<Witness, Option<usize>>,
            node: &MountedNode,
            owner: Option<InstanceId>,
            index: usize,
        ) {
            entries
                .entry((node.identity.clone(), node.tag.clone(), owner))
                .and_modify(|previous| {
                    if *previous != Some(index) {
                        *previous = None;
                    }
                })
                .or_insert(Some(index));
        }

        let mut before = FxHashMap::default();
        for (index, &id) in old.iter().enumerate() {
            if !self.nodes[id].transparent_reload_container() || self.exit_paint.contains(&id) {
                continue;
            }
            let owner = self.nodes[id].owner;
            let mut pending = SmallVec::<[NodeId; 8]>::from_slice(tree.children(id));
            while let Some(child) = pending.pop() {
                let Some(node) = self.nodes.get(child) else {
                    continue;
                };
                if node.owner != owner || self.exit_paint.contains(&child) {
                    continue;
                }
                if node.identity.ordinal.is_none() {
                    record(&mut before, node, owner, index);
                } else if node.transparent_reload_container() {
                    pending.extend_from_slice(tree.children(child));
                }
            }
        }

        let mut after = FxHashMap::default();
        for (index, item) in next.iter().enumerate() {
            if !item.node.transparent_reload_container() {
                continue;
            }
            let owner = item.node.owner;
            let mut pending = SmallVec::<[&Desired; 8]>::from_iter(&item.children);
            while let Some(child) = pending.pop() {
                if child.node.owner != owner {
                    continue;
                }
                if child.node.identity.ordinal.is_none() {
                    record(&mut after, &child.node, owner, index);
                } else if child.node.transparent_reload_container() {
                    pending.extend(&child.children);
                }
            }
        }

        let mut candidates = vec![None; next.len()];
        let mut reverse = vec![None; old.len()];
        let mut conflicts = FxHashSet::default();
        for (witness, next_index) in after {
            if let (Some(next_index), Some(Some(old_index))) = (next_index, before.get(&witness)) {
                let old_index = *old_index;
                let previous = candidates[next_index].replace(old_index);
                let following = reverse[old_index].replace(next_index);
                if previous.is_some_and(|other| other != old_index) {
                    conflicts.insert(next_index);
                }
                if let Some(other) = following.filter(|other| *other != next_index) {
                    conflicts.extend([other, next_index]);
                }
            }
        }
        for index in conflicts {
            candidates[index] = None;
        }
        candidates
    }

    fn reconcile(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        parent: NodeId,
        (program, desired): (&Arc<CompiledModule>, Vec<Desired>),
        (ancestor_reset, virtual_subtree): (bool, bool),
        resets: &mut SessionResets,
    ) {
        let context = ReconcileContext {
            ancestor_reset,
            virtual_subtree,
            occupant_retired: false,
        };
        let Some(first) = self.begin_children(tree, store, parent, desired, context, resets) else {
            return;
        };
        let mut pending = Vec::new();
        let mut frame = first;
        loop {
            if let Some((index, item)) = frame.desired.next() {
                let (id, children, context) =
                    self.reconcile_child(tree, store, program, &mut frame, index, item, resets);
                frame.next.push(id);
                if let Some(children) = children
                    && let Some(child) =
                        self.begin_children(tree, store, id, children, context, resets)
                {
                    pending.push(frame);
                    frame = child;
                }
            } else {
                self.finish_children(tree, store, frame, resets);
                let Some(parent) = pending.pop() else {
                    break;
                };
                frame = parent;
            }
        }
    }

    fn begin_children(
        &self,
        tree: &UiTree,
        store: &DataStore,
        parent: NodeId,
        desired: Vec<Desired>,
        context: ReconcileContext,
        resets: &SessionResets,
    ) -> Option<ReconcileChildren> {
        let ancestor_reset = context.ancestor_reset;
        debug_assert!(tree.kind(parent).is_some());
        let children = tree.children(parent);
        if children.is_empty() && desired.is_empty() {
            return None;
        }
        let mut old: SmallVec<[NodeId; 16]> = children
            .iter()
            .copied()
            .filter(|id| self.nodes.contains_key(*id))
            .collect();
        let has_external = old.len() != children.len();
        let mut held = SmallVec::<[NodeId; 4]>::new();
        old.retain(|&mut id| {
            let retiring = store.choreography.holds(self.tree, self.token, id);
            if retiring {
                held.push(id);
            }
            !retiring
        });
        let shifted = (resets.reload && !ancestor_reset)
            .then(|| self.match_shifted_containers(tree, &old, &desired));
        let reserved: FxHashSet<_> = shifted.iter().flatten().flatten().copied().collect();
        let prefix = old
            .iter()
            .zip(&desired)
            .take_while(|(id, item)| self.nodes[**id].identity == item.node.identity)
            .count();
        let stable_leaves: FxHashSet<_> = if resets.reload && !ancestor_reset {
            let mut before = FxHashMap::default();
            let mut after = FxHashMap::default();
            for identity in old.iter().map(|id| &self.nodes[*id].identity) {
                if identity.ordinal.is_some() {
                    *before
                        .entry((&identity.group, &identity.key))
                        .or_insert(0usize) += 1;
                }
            }
            for identity in desired.iter().map(|item| &item.node.identity) {
                if identity.ordinal.is_some() {
                    *after
                        .entry((&identity.group, &identity.key))
                        .or_insert(0usize) += 1;
                }
            }
            old.iter()
                .zip(&desired)
                .enumerate()
                .filter_map(|(index, (&id, item))| {
                    let identity = &item.node.identity;
                    let key = (&identity.group, &identity.key);
                    (identity.ordinal.is_some()
                        && item.children.is_empty()
                        && !item.positional
                        && tree.children(id).is_empty()
                        && !tree.drag_source_active(id)
                        && self.nodes[id].identity == *identity
                        && before.get(&key) == Some(&1)
                        && after.get(&key) == Some(&1))
                    .then_some(index)
                })
                .collect()
        } else {
            FxHashSet::default()
        };
        let keys: FxHashMap<_, _> = old
            .iter()
            .enumerate()
            .skip(prefix)
            .map(|(index, &id)| (self.nodes[id].identity.clone(), index))
            .collect();
        let mut recycled = FxHashMap::<_, SmallVec<[usize; 4]>>::default();
        if !self.virtual_rows.is_empty() && old.iter().any(|id| self.virtual_rows.contains_key(id))
        {
            let wanted: FxHashSet<_> = desired
                .iter()
                .filter_map(|item| item.virtual_row.as_deref())
                .collect();
            for (index, &id) in old.iter().enumerate().rev() {
                if let Some(occupancy) = self.virtual_rows.get(&id)
                    && occupancy.row.reusable
                    && !wanted.contains(occupancy.row.as_ref())
                {
                    recycled
                        .entry((occupancy.row.slot_class(), self.nodes[id].tag.clone()))
                        .or_default()
                        .push(index);
                }
            }
        }
        Some(ReconcileChildren {
            parent,
            old,
            held,
            shifted,
            reserved,
            prefix,
            stable_leaves,
            keys,
            recycled,
            next: SmallVec::with_capacity(desired.len()),
            desired: desired.into_iter().enumerate(),
            has_external,
            context,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn reconcile_child(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        program: &Arc<CompiledModule>,
        frame: &mut ReconcileChildren,
        index: usize,
        mut item: Desired,
        resets: &mut SessionResets,
    ) -> (NodeId, Option<Vec<Desired>>, ReconcileContext) {
        let ReconcileChildren {
            parent,
            old,
            shifted,
            reserved,
            prefix,
            stable_leaves,
            keys,
            recycled,
            context,
            ..
        } = frame;
        let (parent, prefix) = (*parent, *prefix);
        let ReconcileContext {
            ancestor_reset,
            virtual_subtree,
            ..
        } = *context;
        let mut node = item.node;
        let witnessed_container = shifted.as_ref().and_then(|shifted| shifted[index]);
        let mut previous = witnessed_container
            .or_else(|| {
                (index < prefix)
                    .then_some(index)
                    .or_else(|| keys.remove(&node.identity))
                    .filter(|old_index| !reserved.contains(old_index))
            })
            .filter(|&i| {
                self.nodes.get(old[i]).is_some_and(|old| {
                    (old.tag != "host_slot" || node.tag == "host_slot")
                        && (!resets.reload
                            || node.identity.key_kind != super::IdentityKeyKind::Derived
                            || old
                                .style
                                .selector_id
                                .as_ref()
                                .zip(node.style.selector_id.as_ref())
                                .is_none_or(|(previous, current)| previous == current))
                })
            });
        let mut recycled_slot = false;
        if previous.is_none()
            && let Some(row) = &item.virtual_row
            && row.reusable
            && let Some(slots) = recycled.get_mut(&(row.slot_class(), node.tag.clone()))
        {
            while let Some(slot) = slots.pop() {
                if old[slot] != NodeId::default() {
                    previous = Some(slot);
                    break;
                }
            }
            recycled_slot = previous.is_some();
        }
        let spawned = previous.is_none();
        let mut reset = false;
        let mut occupant_retired = context.occupant_retired;
        let id = if let Some(index) = previous {
            let id = std::mem::take(&mut old[index]);
            if store.closing_layers().contains(&id) {
                self.deferred_presence.insert(id);
                drop(DesiredForest(item.children));
                return (id, None, *context);
            }
            let resumed = self.exiting.remove(&id);
            if resumed {
                tree.cancel_exit(id);
            }
            let prior_occupant = self.virtual_rows.get(&id).map(|old| old.row.as_ref());
            let had_occupant = prior_occupant.is_some();
            let next_occupant = item.virtual_row.as_deref();
            let row_rebound = recycled_slot || prior_occupant != next_occupant;
            let row_source_changed = prior_occupant
                .zip(next_occupant)
                .is_some_and(|(old, row)| old.fields != row.fields);
            if row_rebound || row_source_changed {
                self.retire_virtual_children(tree, store, &[id]);
            }
            if row_rebound && let Some(key) = item.public_key.as_ref() {
                tree.node_mut(id)
                    .and_then(|mut node| node.set_key(key.clone()))
                    .expect("recycled child is live");
            }
            reset = row_source_changed
                || row_rebound
                || self.nodes[id].session_compatibility(
                    &node,
                    ancestor_reset,
                    item.positional,
                    stable_leaves.contains(&index),
                    resets,
                ) == SessionCompatibility::Reset
                || resumed;
            if reset {
                if resets.reload {
                    let old = &self.nodes[id];
                    let owner_unproved = old.identity.ordinal.is_some()
                        && !item.children.is_empty()
                        && witnessed_container.is_none();
                    let reason = if ancestor_reset
                        || row_rebound
                        || old.tag != node.tag
                        || old.owner != node.owner
                        || owner_unproved
                    {
                        super::ReloadResetReason::OwnerBoundaryReset
                    } else if old.writes != node.writes
                        || old.text_edit != node.text_edit
                        || resumed
                    {
                        super::ReloadResetReason::RouteChanged
                    } else {
                        super::ReloadResetReason::ContainerShift
                    };
                    resets.reasons.insert(id, reason);
                }
                let focused: SmallVec<[_; 1]> = tree
                    .focused_seats()
                    .filter(|&(_, focus)| focus == id)
                    .collect();
                if !focused.is_empty() {
                    let _ = tree.cancel_text_editing(id);
                    for (seat, id) in focused {
                        tree.clear_focus_for_seat(seat);
                        resets.focus.push((seat, id));
                    }
                }
                tree.reset_interactive_state(id);
                tree.cancel_path_edits(id);
                if !occupant_retired
                    && (row_rebound
                        || row_source_changed
                        || had_occupant
                        || self.nodes[id].text_edit.is_some()
                        || node.text_edit.is_some())
                {
                    tree.retire_occupant(id);
                    occupant_retired = true;
                }
                resets.nodes.insert(id);
            }
            id
        } else {
            let id = tree.spawn(kind(&node.tag, node.button_container), NodeStyle::default());
            store
                .mount_changes_mut(self.token)
                .record(id, Change::Spawned);
            tree.append_child(parent, id)
                .expect("fresh child and live parent");
            if let Some(key) = item.public_key.as_ref() {
                tree.node_mut(id)
                    .and_then(|mut node| node.set_key(key.clone()))
                    .expect("spawned child is live");
            }
            id
        };
        if let Some(anchor) = item.publication_anchor.take() {
            let _ = anchor.0.set(id);
        }
        if self.portals.register(id, item.portal_endpoint.take()) {
            store
                .mount_changes_mut(self.token)
                .configuration
                .insert(id, false);
        }
        if let Some(row) = item.virtual_row.take() {
            let lease = VirtualRowLease(
                tree.occupant_id(id)
                    .expect("reconciled virtual row is live"),
            );
            self.virtual_rows
                .insert(id, VirtualOccupancy { parent, row, lease });
        } else if !self.virtual_rows.is_empty() {
            self.virtual_rows.remove(&id);
        }
        let previous_owner = self.virtual_viewports.get(&id).map(|(_, owner)| owner);
        let replaced_owner = previous_owner != item.virtual_viewport.as_ref();
        if let Some(owner) = item.virtual_viewport.take() {
            self.virtual_viewports.insert(id, (parent, owner));
        } else if !self.virtual_viewports.is_empty() {
            self.virtual_viewports.remove(&id);
        }
        if replaced_owner && !spawned {
            let roots = SmallVec::<[NodeId; 8]>::from_slice(tree.children(id));
            self.retire_virtual_children(tree, store, &roots);
            for root in roots {
                self.remove(tree, store, root);
            }
            resets.nodes.insert(id);
            if resets.reload {
                resets
                    .reasons
                    .insert(id, super::ReloadResetReason::OwnerBoundaryReset);
            }
        }
        if let Some((plan, site)) = resets
            .choreography
            .as_mut()
            .zip(item.choreography_site.as_ref())
        {
            plan.bind(site, id);
        }
        let was_exiting = self.exit_paint.remove(&id);
        if was_exiting {
            store.mount_changes_mut(self.token).part_changed(id);
        }
        if spawned && node.rules.watches(PseudoState::STARTING) {
            tree.mark_starting(id);
        }
        if let Some(instance) = item.instance {
            self.node_instances.insert(id, instance);
        } else if !self.node_instances.is_empty() {
            self.node_instances.remove(id);
        }
        node.style.pseudo = tree.pseudo_state(id);
        if let Some(endpoint) = item.attachment_endpoint.take() {
            self.attachment_handles
                .extend(endpoint.handles.into_iter().map(|handle| (handle, id)));
            self.attachment_requests
                .extend(endpoint.attachment.map(|attachment| (id, attachment)));
        }
        let virtual_subtree = virtual_subtree || self.virtual_rows.contains_key(&id);
        if virtual_subtree && !node.writes.is_empty() {
            if reset || !self.virtual_write_generations.contains_key(id) {
                self.virtual_write_generations.insert(id, next_id());
            }
        } else {
            self.virtual_write_generations.remove(id);
        }
        let old = self.nodes.insert(id, node);
        let node = &mut self.nodes[id];
        if let Some(links) = &mut self.links {
            links.register(
                tree,
                item.link_scope,
                id,
                node.style.selector_id.as_ref(),
                item.has_links,
                item.visual,
            );
        }
        let writes_changed = reset
            || old
                .as_ref()
                .map_or(!node.writes.is_empty(), |old| old.writes != node.writes);
        seed_tag_semantics(
            tree,
            id,
            program,
            node,
            old.as_ref(),
            store.mount_changes_mut(self.token),
        );
        let authored_route_changed = store.install_events(
            tree,
            id,
            (self.token, &self.lifetime),
            program,
            item.handlers.take(),
            if reset {
                super::events::RouteInstall::Reset
            } else if resets.style_spans.is_some() {
                super::events::RouteInstall::Restyle
            } else {
                super::events::RouteInstall::Update
            },
        );
        if authored_route_changed {
            if resets.reload && old.is_some() {
                resets.changed_routes.insert(id);
                if let Some(drag) = self.drag_rules.get(&id) {
                    drag.renew_source(tree, id, Arc::downgrade(&self.lifetime));
                }
            }
            store.mount_changes_mut(self.token).changed(id);
        }
        let changed = old.is_none_or(|old| {
            node.effects = old.effects;
            if !reset {
                node.active = old.active;
                node.forced = old.forced;
            }
            node.sync_selector_states_with_seeds(tree, id, tree.pseudo_state(id), &mut item.seeds);
            let retagged = old.tag != node.tag;
            if retagged || old.style.part != node.style.part {
                store.mount_changes_mut(self.token).part_changed(id);
            }
            if old.controller_outputs != node.controller_outputs {
                store.mount_changes_mut(self.token).changed(id);
            }
            reset
                || retagged
                || old.host_container != node.host_container
                || replaced_owner
                || old.button_container != node.button_container
                || old.presence != node.presence
                || old.text_selectable != node.text_selectable
                || old.props != node.props
                || old.rules != node.rules
                || old.style.pseudo != node.style.pseudo
                || old.max_string_bytes != node.max_string_bytes
        });
        if spawned {
            node.sync_selector_states_with_seeds(tree, id, tree.pseudo_state(id), &mut item.seeds);
        }
        if changed {
            let seeds = &mut item.seeds;
            refresh_node(
                tree,
                store,
                id,
                node,
                (self.token, program),
                spawned || reset && !was_exiting,
                seeds,
            );
        }
        if node.tag == "button"
            && tree
                .authored_semantics(id)
                .is_none_or(|node| node.role == fret_core::semantics::SemanticsRole::Auto)
        {
            let mut semantics = tree.authored_semantics(id).cloned().unwrap_or_default();
            semantics.role = fret_core::semantics::SemanticsRole::Button;
            tree.node_mut(id)
                .and_then(|mut node| node.set_semantics(Some(semantics)))
                .expect("reconciled button is live");
        }
        if self.layers.contains_key(&id)
            || self.drag_rules.contains_key(&id)
            || occupant_retired && self.focus_rules.contains_key(&id)
            || store
                .mount_changes(self.token)
                .and_then(|c| c.prop(id, "layer"))
                .is_some()
        {
            store.mount_changes_mut(self.token).queue_configuration(id);
        }
        if (tree.authored_semantics(id).is_some())
            && let Ok(mut target) = tree.node_mut(id)
        {
            target.set_source_span(node.span);
        }
        if writes_changed {
            tree.set_write_bindings(id, &node.writes);
        }
        if self.container_sites.contains_key(&node.span) {
            store
                .mount_changes_mut(self.token)
                .proved_containers
                .insert(id);
        } else if !self.container_sites.is_empty() || resets.reload {
            store
                .mount_changes_mut(self.token)
                .proved_containers
                .remove(&id);
        }
        let mut children = item.children;
        if let Some(mounted) = item.controller_children_mounted {
            if mounted {
                self.dormant_children.remove(&id);
            } else {
                self.dormant_children.insert(id);
            }
        }
        if self.dormant_children.contains(&id) {
            let mounted: SmallVec<[NodeId; 8]> = tree
                .children(id)
                .iter()
                .copied()
                .filter(|child| self.nodes.contains_key(*child))
                .collect();
            for child in mounted {
                self.remove(tree, store, child);
            }
            drop(DesiredForest(std::mem::take(&mut children)));
        }
        let children = if tree.layers().contains(id)
            && tree.pseudo_state(id).contains(PseudoState::EXITING)
            && !resets.reversing.contains(&id)
        {
            self.deferred_presence.insert(id);
            drop(DesiredForest(children));
            None
        } else {
            Some(children)
        };
        (
            id,
            children,
            ReconcileContext {
                ancestor_reset: reset
                    && resets.reasons.get(&id) != Some(&super::ReloadResetReason::ContainerShift),
                virtual_subtree,
                occupant_retired,
            },
        )
    }

    fn finish_children(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        frame: ReconcileChildren,
        resets: &mut SessionResets,
    ) {
        let ReconcileChildren {
            old,
            mut next,
            held,
            has_external,
            parent,
            context,
            ..
        } = frame;
        let virtual_subtree = context.virtual_subtree;
        for id in old.into_iter().filter(|id| *id != NodeId::default()) {
            if virtual_subtree
                || self.virtual_rows.contains_key(&id)
                || self.virtual_viewports.contains_key(&id)
            {
                self.retire_virtual_children(tree, store, &[id]);
                self.remove(tree, store, id);
            } else if resets
                .choreography
                .as_ref()
                .is_some_and(|plan| plan.retiring_roots.contains(&id))
            {
                super::choreography::freeze(tree, id);
                self.retire_exit_subtree(tree, store, id, true);
                next.push(id);
            } else if self.exiting.contains(&id) {
                next.push(id);
            } else if tree.start_branch_exit(id) {
                self.exiting.insert(id);
                self.retire_exit_subtree(tree, store, id, false);
                next.push(id);
            } else {
                self.remove_completed_exit(tree, store, id);
            }
        }
        next.extend(held);
        if has_external {
            let authored = |id| self.nodes.contains_key(id);
            let children = tree.children(parent).iter().copied();
            if self.is_host_container(parent) {
                let mut merged = SmallVec::<[NodeId; 16]>::new();
                let mut updated = next.into_iter();
                for id in children {
                    if authored(id) {
                        merged.extend(updated.next());
                    } else {
                        merged.push(id);
                    }
                }
                merged.extend(updated);
                next = merged;
            } else {
                next.extend(children.filter(|&id| !authored(id)));
            }
        }
        if tree.children(parent) != next.as_slice() {
            if self.nodes.contains_key(parent) {
                let changes = store.mount_changes_mut(self.token);
                changes.changed(parent);
                if changes.track_changes {
                    changes.reordered.insert(parent);
                }
            }
            tree.reorder_children(parent, &next)
                .expect("reconcile orders existing children exactly once");
        }
    }

    fn retire_virtual_children(&self, tree: &mut UiTree, store: &mut DataStore, roots: &[NodeId]) {
        if roots.is_empty() {
            return;
        }
        tree.reset_interactive_subtrees(roots.iter().copied());
        let mut retiring = FxHashSet::default();
        let mut pending = SmallVec::<[NodeId; 16]>::from_slice(roots);
        while let Some(id) = pending.pop() {
            if retiring.insert(id) {
                pending.extend_from_slice(tree.children(id));
            }
        }
        store.cancel_mount_edits(tree, |id| retiring.contains(&id));
    }

    fn retire_exit_subtree(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        root: NodeId,
        choreographed: bool,
    ) {
        let mut pending: SmallVec<[NodeId; 16]> = smallvec![root];
        while let Some(id) = pending.pop() {
            pending.extend_from_slice(tree.children(id));
            let Some(node) = self.nodes.get_mut(id) else {
                continue;
            };
            if !choreographed
                && id == root
                && node.sync_selector_states(tree, id, tree.pseudo_state(id))
            {
                refresh_node(
                    tree,
                    store,
                    id,
                    node,
                    (self.token, &self.program),
                    false,
                    &mut [],
                );
            }
            self.exit_paint.insert(id);
            if let Some(links) = &mut self.links {
                links.unregister(tree, id);
            }
            tree.cancel_path_edits(id);
            if let Some(previous) = self.drag_rules.remove(&id) {
                DragConfig::default().apply(tree, id, &previous, Arc::downgrade(&self.lifetime));
            }
            self.node_instances.remove(id);
            if self.key_contexts.remove(&id) {
                tree.set_owned_key_context(id, None, Arc::downgrade(&self.lifetime));
            }
            let changes = store.mount_changes_mut(self.token);
            changes.part_changed(id);
            changes.configuration.remove(&id);
            changes.proposed_parts.remove(&id);
            changes.semantics.remove(&id);
            store.unsubscribe_node(tree.id(), id);
            if !choreographed && id == root {
                store.retain_exit_handlers(tree, id, &self.lifetime);
            } else {
                store.retire_node_events(tree, id);
            }
            tree.set_write_bindings(id, &[]);
        }
        if !choreographed {
            tree.finish_exit_transition(root);
        }
    }

    fn remove(&mut self, tree: &mut UiTree, store: &mut DataStore, root: NodeId) {
        if let Some(parent) = tree.parent(root).filter(|&id| self.is_live_node(id)) {
            let changes = store.mount_changes_mut(self.token);
            if changes.track_changes {
                changes.dirty_parents.insert(parent);
            }
        }
        let mut nodes: SmallVec<[NodeId; 16]> = smallvec![root];
        while let Some(id) = nodes.pop() {
            nodes.extend_from_slice(tree.children(id));
            self.forget_node(tree, store, id);
        }
        let _ = tree.remove_subtree(root);
    }

    fn forget_node(&mut self, tree: &mut UiTree, store: &mut DataStore, id: NodeId) {
        self.layers.remove(&id);
        self.retiring_layers.remove(&id);
        self.drag_rules.remove(&id);
        self.focus_rules.remove(&id);
        self.key_contexts.remove(&id);
        self.exiting.remove(&id);
        self.exit_paint.remove(&id);
        self.deferred_presence.remove(&id);
        self.dormant_children.remove(&id);
        self.virtual_viewports.remove(&id);
        self.virtual_rows.remove(&id);
        self.virtual_write_generations.remove(id);
        self.node_instances.remove(id);
        if let Some(links) = &mut self.links {
            links.unregister(tree, id);
        }
        if let Some(node) = self.nodes.remove(id) {
            store
                .mount_changes_mut(self.token)
                .remove(id, node.host_container);
            store.unsubscribe_node(tree.id(), id);
            store.events.remove(&(tree.id(), id));
        }
    }
}

accessors! {
    /// Mounts a template with local values and tokens scoped to `namespace`.
    /// Enable delta tracking via [`MountOptions::track_changes`] on [`CompiledModule::mount`].
    pub fn mount_blueprint(tree: &mut UiTree, store: &mut DataStore, blueprint: UiBlueprint,
        template: &str, namespace: Option<MountId>) -> Result<MountedBlueprint> =
        mount_blueprint_with_tags(tree, store, blueprint, template, namespace, &[]);
    /// Mounts a template and validates registered third-party tags on mount and source reload.
    /// For delta tracking, compile with `custom_tags` and enable [`MountOptions::track_changes`]
    /// on [`CompiledModule::mount`].
    pub fn mount_blueprint_with_tags(tree: &mut UiTree, store: &mut DataStore, blueprint: UiBlueprint,
        template: &str, namespace: Option<MountId>, custom_tags: &[CustomTagSpec]) -> Result<MountedBlueprint> = {
        let source = Arc::new(blueprint);
        mount_internal(tree, store, Arc::clone(&source), template, MountOptions { namespace, ..Default::default() }, custom_tags, None)
            .map_err(|error| source.attach_error_source(error.into()))
    };
    /// Applies a validated source change in place, preserving surviving node identities.
    pub fn patch_blueprint(tree: &mut UiTree, store: &mut DataStore, mounted: &mut MountedBlueprint,
        blueprint: UiBlueprint) -> Result<()> = store.reload_mount_with(tree, mounted, blueprint, &mut ());
}

accessors! {
    pub(crate) fn mount_internal(tree: &mut UiTree, store: &mut DataStore, source: Arc<UiBlueprint>,
        template: &str, options: MountOptions, custom_tags: &[CustomTagSpec], sandbox: Option<Sandbox>) -> Checked<MountedBlueprint> = {
        if let Some(sandbox) = &sandbox { sandbox.validate_source(&source, custom_tags, None)?; }
        let program = Arc::new(CompiledModule::lower(source, custom_tags, sandbox)?);
        admission::verify_container_axes(&program, &program.source)?;
        if let Some(sandbox) = &program.sandbox { sandbox.validate_module(&program, store, template)?; }
        mount_compiled(tree, store, program, template, options, VirtualAdapters::default())
    };
    fn mount_compiled(tree: &mut UiTree, store: &mut DataStore, program: Arc<CompiledModule>,
        template: &str, options: MountOptions, virtual_adapters: VirtualAdapters) -> Checked<MountedBlueprint> = {
        let (mut mounted, initial) = init_compiled_mount(tree, store, Arc::clone(&program), template, options, virtual_adapters)?;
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
            nodes: SparseSecondaryMap::new(), token, themes: ThemeStack::new(), theme_overrides: Box::default(), links: None, dropped_mounts,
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
            reload_impact: None,
            attachment_handles: FxHashMap::default(),
            attachment_requests: Vec::new(),
            decorators: Vec::new(),
            portals: super::portal::Runtime::default(),
            gpu_live: GpuAdmissionBudget::default(),
            gpu_retained: GpuAdmissionBudget::default(),
            lifetime: Arc::new(()),
            retired: false,
            container_sites: FxHashMap::default(),
        };
        Ok((mounted, initial))
    };
    pub(crate) fn patch_draft(tree: &mut UiTree, store: &mut DataStore, mounted: &mut MountedBlueprint,
        source: Arc<UiBlueprint>, sandbox: Option<Sandbox>, writes: &FxHashSet<SmolStr>) -> Checked<()> = {
        mounted.check_owner(tree, store)?;
        mounted.retire_if_lost(tree, store);
        mounted.ensure_mounted(store)?;
        let program = mounted.compile_patch(store, &source, sandbox)?;
        let themes = mounted.next_theme_stack(&program, store, &mounted.theme_overrides);
        mounted.apply(tree, store, Some((program, writes)), themes, ApplyMode::Update, None).map(|_| ())
    };
}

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
            sandbox.validate_source(source, tags, None)?;
        }
        let program = CompiledModule::lower(Arc::clone(source), tags, sandbox)?;
        admission::verify_container_axes(&program, &program.source)?;
        program.check_entry_context(&self.template)?;
        if let Some(sandbox) = &program.sandbox {
            sandbox.validate_module(&program, store, &self.template)?;
        }
        Ok(Arc::new(program))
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
    if previous.is_some_and(|previous| previous.tag == node.tag) {
        return;
    }
    let defaults = program.tag_semantics(&node.tag);
    if defaults.is_none()
        && previous
            .and_then(|old| program.tag_semantics(&old.tag))
            .is_none()
    {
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

    pub fn compile(self, custom_tags: &[CustomTagSpec]) -> Result<Arc<CompiledModule>> {
        let source = Arc::new(self);
        CompiledModule::lower(Arc::clone(&source), custom_tags, None)
            .and_then(|program| {
                admission::verify_container_axes(&program, &program.source)?;
                Ok(Arc::new(program))
            })
            .map_err(|error| source.attach_error_source(error.into()))
    }
}

impl CompiledModule {
    fn validate_input_roles(
        &self,
        template: &str,
        mut has_role: impl FnMut(&str) -> bool,
    ) -> Result<()> {
        for entry in self.reachable_manifest(template)?.read_paths {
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
        options: MountOptions,
    ) -> Result<MountedBlueprint> {
        self.mount_with_virtual_adapters(tree, store, template, options, VirtualAdapters::default())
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
        mount_compiled(tree, store, self.clone(), template, options, adapters)
            .map_err(|error| self.source.attach_error_source(error.into()))
    }
}

fn style_patch(old: &UiBlueprint, new: &UiBlueprint) -> Option<FxHashMap<Span, Span>> {
    presentation_spans(old, new, |_, _| false)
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
    (old.declarations != new.declarations).then_some(spans)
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse_blueprint;
    use fret_core::{ChangeSource, EditMode, UiAction};

    fn tracked(source: &str, tree: &mut UiTree, store: &mut DataStore) -> MountedBlueprint {
        parse_blueprint(source)
            .unwrap()
            .compile(&[])
            .unwrap()
            .mount(
                tree,
                store,
                "Main",
                MountOptions {
                    track_changes: true,
                    ..Default::default()
                },
            )
            .unwrap()
    }

    #[test]
    fn diamond_publication_is_atomic_in_both_mount_orders() {
        use crate::frame::PublishedBatch;
        use fret_core::{FrameDiagnosticRecord, FrameDiagnosticSink, FrameStage};
        use std::sync::Mutex;

        #[derive(Default)]
        struct Observer(Mutex<Vec<FrameDiagnosticRecord>>);
        impl FrameDiagnosticSink for Observer {
            fn on_stage_boundary(
                &self,
                _: TreeId,
                _: u64,
                _: FrameStage,
                records: &[FrameDiagnosticRecord],
            ) {
                self.0.lock().unwrap().extend_from_slice(records);
            }
        }

        for reverse in [false, true] {
            let mut tree = UiTree::new();
            let mut store = DataStore::new();
            let host = store.path("external");
            let rows = store.path("rows");
            assert!(store.set(host, 0_i64.into()));
            assert!(store.set(rows, vec![1_i64.into(), 1_i64.into()].into()));
            let mut source = tracked(
                r#"@fret(1)
                state count: Int = 0
                extern external: Int
                template Main {
                    button { key: "step"; value: count; on click => { set count = count + 1; emit write_intent(external, count); } }
                    if (count >= 2) { text { key: "staged"; value: "added"; } }
                }"#,
                &mut tree,
                &mut store,
            );
            let button = tree.find_by_key(source.root(), "step").unwrap();
            let count = source.module_local_path(&store, button, "count").unwrap();
            let [left, right, sum] = ["left", "right", "sum"].map(|name| store.path(name));
            let compile = |text, inputs: &[(&str, PathId)]| {
                crate::expr::CompiledExpr::compile_expr(text, |path| {
                    inputs
                        .iter()
                        .find_map(|&(name, id)| (name == path).then_some(id))
                        .unwrap()
                })
                .unwrap()
            };
            store
                .replace_computed([
                    (
                        sum,
                        Some(compile("left + right", &[("left", left), ("right", right)])),
                    ),
                    (right, Some(compile("count * 4", &[("count", count)]))),
                    (left, Some(compile("count + 2", &[("count", count)]))),
                ])
                .unwrap();
            let mut a = tracked(
                "@fret(1)\ntemplate Main { text { key: \"left\"; value: left; } }",
                &mut tree,
                &mut store,
            );
            let mut b = tracked(
                "@fret(1)\ntemplate Main { text { key: \"right\"; value: right; } }",
                &mut tree,
                &mut store,
            );
            let mut consumer = tracked(
                r#"@fret(1)
                template Main {
                    text { key: "sum"; value: sum; }
                    if (sum >= 12) { for row in (rows) key (row.self) { text { value: row; } } }
                }"#,
                &mut tree,
                &mut store,
            );
            let observer = Arc::new(Observer::default());
            tree.set_diagnostic_sink(Some(observer.clone()));
            for mount in [&source, &a, &b, &consumer] {
                mount.take_delta(&mut store);
            }
            let mut publish = |tree: &mut UiTree, store: &mut DataStore| {
                let mut mounts = [&mut source, &mut a, &mut b, &mut consumer];
                if reverse {
                    mounts.reverse();
                }
                store.publish_frame(tree, mounts)
            };
            let mut host_calls = 0;
            let mut undo = Vec::new();
            let mut deliver =
                |batch: PublishedBatch, tree: &mut UiTree, store: &mut DataStore, reenter| {
                    assert_eq!(
                        batch.stage(),
                        super::super::PublicationStage::PostPublishHostEffects
                    );
                    assert_eq!(store.publication_stage(), None);
                    for action in batch.into_actions() {
                        let UiAction::SetPath {
                            path,
                            mode: EditMode::Absolute(value),
                            tx,
                            ..
                        } = action
                        else {
                            panic!("expected host write intent")
                        };
                        assert_eq!(path, host);
                        undo.push(tx);
                        host_calls += 1;
                        assert!(store.set(path, value));
                    }
                    if reenter {
                        assert!(tree.trigger(button, &EventKind::Click, ChangeSource::Mouse));
                    }
                };
            assert!(tree.trigger(button, &EventKind::Click, ChangeSource::Mouse));
            let batch = publish(&mut tree, &mut store).unwrap();
            let first = batch.id;
            assert_eq!(
                [left, right, sum].map(|path| store.get(path).unwrap().as_i64().unwrap()),
                [3, 4, 7]
            );
            assert_eq!(store.get(host), Some(&UiValue::I64(0)));
            deliver(batch, &mut tree, &mut store, true);

            let revision = store.value_revision();
            let rejected = publish(&mut tree, &mut store).unwrap_err();
            assert!(
                rejected.to_string().contains("duplicate row key"),
                "{rejected}"
            );
            assert_eq!(store.publication_stage(), None);
            assert_eq!(store.value_revision(), revision);
            assert_eq!(store.get(count), Some(&UiValue::I64(1)));
            assert_eq!(store.get(sum), Some(&UiValue::I64(7)));
            assert_eq!(store.get(host), Some(&UiValue::I64(1)));
            assert_eq!(tree.kind(button), Some(&NodeKind::Text("1".into())));
            assert!(tree.pending_actions().is_empty());

            assert!(store.set(rows, vec![1_i64.into(), 2_i64.into()].into()));
            let next = publish(&mut tree, &mut store).unwrap();
            assert_ne!(first, next.id);
            assert_eq!(store.get(sum), Some(&UiValue::I64(12)));
            deliver(next, &mut tree, &mut store, false);
            assert_eq!((host_calls, undo.len()), (2, 2));
            let added = tree.find_by_key(source.root(), "staged").unwrap();
            assert!(source.take_delta(&mut store).spawned.contains(&added));
            let sum_node = tree.find_by_key(consumer.root(), "sum").unwrap();
            assert_eq!(tree.kind(sum_node), Some(&NodeKind::Text("12".into())));
            tree.flush_diagnostics(1, FrameStage::Publication);
            let records = observer.0.lock().unwrap();
            assert!(matches!(
                records.as_slice(),
                [
                    FrameDiagnosticRecord::PublicationBatch {
                        committed: true,
                        rejected_mounts: 0,
                        ..
                    },
                    FrameDiagnosticRecord::PublicationBatch {
                        committed: false,
                        rejected_mounts: 1,
                        ..
                    },
                    FrameDiagnosticRecord::PublicationBatch {
                        committed: true,
                        rejected_mounts: 0,
                        ..
                    },
                ]
            ));
        }
    }

    #[test]
    fn panicking_observer_leaves_the_committed_batch_reusable() {
        use fret_core::{
            DirtyFlags,
            observe::{CoreFrameStats, InvalidationCause, UiObserver},
        };
        use std::panic::{AssertUnwindSafe, catch_unwind};

        struct Observer;
        impl UiObserver for Observer {
            fn on_frame(&self, _: CoreFrameStats) {}
            fn on_invalidation(&self, _: NodeId, _: DirtyFlags, _: InvalidationCause) {
                panic!("observer panic");
            }
        }

        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let show = store.path("show");
        assert!(store.set(show, false.into()));
        let mut mount = tracked(
            "@fret(1)\ntemplate Main { if (show) { box { key: \"child\" } } }",
            &mut tree,
            &mut store,
        );
        tree.set_observer(Some(Arc::new(Observer)));
        assert!(store.set(show, true.into()));
        assert!(
            catch_unwind(AssertUnwindSafe(
                || store.publish_frame(&mut tree, [&mut mount])
            ))
            .is_err()
        );
        assert_eq!(store.publication_stage(), None);
        assert!(tree.find_by_key(mount.root(), "child").is_some());
        tree.set_observer(None);
        assert!(store.set(show, false.into()));
        store.flush_mounts(&mut tree, [&mut mount]).unwrap();
        assert!(tree.find_by_key(mount.root(), "child").is_none());
    }

    #[test]
    fn panicking_localizer_rolls_back_the_prepare_journal_and_preserves_the_input() {
        use crate::i18n::{L10nRequest, Localizer};
        use std::panic::{AssertUnwindSafe, catch_unwind};

        struct PanickingLocalizer;

        impl Localizer for PanickingLocalizer {
            fn revision(&self) -> u64 {
                panic!("localizer panic");
            }

            fn locale(&self) -> &str {
                "en"
            }

            fn direction(&self) -> fret_core::layout::Direction {
                fret_core::layout::Direction::Ltr
            }

            fn format(&self, _: &L10nRequest<'_>, _: &mut String) -> bool {
                false
            }
        }

        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let mut mount = tracked(
            r#"@fret(1)
            state count: Int = 0
            template Main { box { key: "button"; on click => set count = count + 1 } }"#,
            &mut tree,
            &mut store,
        );
        let button = tree.find_by_key(mount.root(), "button").unwrap();
        let count = mount.module_local_path(&store, button, "count").unwrap();
        assert!(tree.trigger(
            button,
            &fret_core::EventKind::Click,
            fret_core::ChangeSource::Mouse
        ));
        let revision = store.value_revision();
        store.set_localizer(Some(Box::new(PanickingLocalizer)));

        assert!(
            catch_unwind(AssertUnwindSafe(
                || store.publish_frame(&mut tree, [&mut mount])
            ))
            .is_err()
        );
        assert_eq!(store.publication_stage(), None);
        assert_eq!(store.value_revision(), revision);
        assert_eq!(store.get(count), Some(&UiValue::I64(0)));

        store.set_localizer(None);
        store.publish_frame(&mut tree, [&mut mount]).unwrap();
        assert_eq!(store.get(count), Some(&UiValue::I64(1)));
        mount.unmount(&mut tree, &mut store);
        assert_eq!(store.get(count), None);
    }

    #[test]
    fn an_externally_removed_root_retires_only_its_mount() {
        for presence_flush in [false, true] {
            let mut tree = UiTree::new();
            let mut store = DataStore::new();
            let input = store.path("input");
            assert!(store.set(input, 1_i64.into()));
            let mut lost = tracked(
                r#"@fret(1)
                state saved: String = "draft"
                template Main { text_input { key: "editor"; value <=> saved; } }
                "#,
                &mut tree,
                &mut store,
            );
            let mut sibling = tracked(
                "@fret(1)\ntemplate Main { text { key: \"alive\"; value: input; } }",
                &mut tree,
                &mut store,
            );
            let editor = tree.find_by_key(lost.root(), "editor").unwrap();
            let alive = tree.find_by_key(sibling.root(), "alive").unwrap();
            let path = lost.write_binding(editor, "value").unwrap().path;
            lost.take_delta(&mut store);
            assert!(tree.remove_subtree(lost.root()));
            assert!(store.set(input, 2_i64.into()));
            if presence_flush {
                lost.flush_with_presence(&mut tree, &mut store, |_, _, _, _| {
                    panic!("a retired mount has no presence changes")
                })
                .unwrap();
                assert_eq!(lost.root(), NodeId::default());
            }
            store
                .flush_mounts(&mut tree, [&mut lost, &mut sibling])
                .unwrap();
            assert!(lost.ensure_mounted(&store).is_err());
            assert_eq!(store.get(path), None);
            assert!(lost.take_delta(&mut store).removed.contains(&editor));
            assert_eq!(tree.kind(alive), Some(&NodeKind::Text("2".into())));
            assert!(store.set(input, 3_i64.into()));
            store.flush_mounts(&mut tree, [&mut sibling]).unwrap();
            assert_eq!(tree.kind(alive), Some(&NodeKind::Text("3".into())));
        }
    }

    #[test]
    fn closing_controller_layer_keeps_its_paint_through_the_post_publish_callback() {
        use crate::schema::{ControlPortSpec, PartSpec, PortKind, PortPhase, PropSpec, PropType};
        use fret_core::behaviors::{Layer, LayerKind};

        const DIALOG: super::super::CustomTagSpec = super::super::CustomTagSpec::new("dialog", &[])
            .with_properties(&[PropSpec::new("open", PropType::Bool)])
            .with_parts(&[PartSpec::required("content")])
            .with_control_metadata(
                &[ControlPortSpec {
                    name: "open",
                    kind: PortKind::Bool,
                    phase: PortPhase::Presence,
                    default_prop: None,
                    request_action: None,
                }],
                &[],
            );
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let shown = store.path("shown");
        let payload = store.path("payload");
        assert!(store.set(shown, true.into()));
        assert!(store.set(payload, "before".into()));
        let mut mount = parse_blueprint(
            r#"@fret(1)
            template Main {
                dialog { key: "dialog"; open: shown;
                    box @part(content) { key: "panel";
                        text { key: "message"; value: payload; }
                        if (shown) { text { key: "detail"; value: "Detail"; } }
                    }
                }
            }"#,
        )
        .unwrap()
        .compile(&[DIALOG])
        .unwrap()
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
        let dialog = tree.find_by_key(mount.root(), "dialog").unwrap();
        let panel = tree.find_by_key(dialog, "panel").unwrap();
        let message = tree.find_by_key(panel, "message").unwrap();
        let detail = tree.find_by_key(panel, "detail").unwrap();
        tree.open_layer(mount.root(), Layer::new(panel, LayerKind::Modal))
            .unwrap();
        tree.set_exit_transition(panel, true);
        assert!(store.set(shown, false.into()));
        assert!(store.set(payload, "".into()));
        let mut called = false;
        mount
            .flush_with_presence(&mut tree, &mut store, |tree, store, mount, changed| {
                called = true;
                assert_eq!(store.publication_stage(), None);
                assert_eq!(changed, [dialog]);
                assert_eq!(mount.presence_value(store, dialog), Some(&false.into()));
                assert_eq!(tree.kind(message), Some(&NodeKind::Text("before".into())));
                assert_eq!(tree.parent(detail), Some(panel));
                assert!(tree.retire_layer(panel));
            })
            .unwrap();
        assert!(called);
        assert!(tree.pseudo_state(panel).contains(PseudoState::EXITING));
    }

    #[test]
    fn deep_mount_reload_rollback_and_drop_fit_a_debug_thread() {
        std::thread::Builder::new()
            .stack_size(2 * 1024 * 1024)
            .spawn(|| {
                let depth = 60;
                let source = format!(
                    "@fret(1)\ntemplate Main {{ {} text {{ key: \"deep\"; value: \"old\"; }} {} }}",
                    "box {\n".repeat(depth),
                    "}\n".repeat(depth)
                );
                let mut tree = UiTree::new();
                let mut store = DataStore::new();
                let mut mount = tracked(&source, &mut tree, &mut store);
                let leaf = tree.find_by_key(mount.root(), "deep").unwrap();
                mount.take_delta(&mut store);
                let reloaded = source.replace("\"old\"", "\"new\"");
                patch_blueprint(
                    &mut tree,
                    &mut store,
                    &mut mount,
                    parse_blueprint(&reloaded).unwrap(),
                )
                .unwrap();
                assert_eq!(tree.kind(leaf), Some(&NodeKind::Text("new".into())));

                let rows = store.path("rows");
                assert!(store.set(rows, vec![1_i64.into(), 1_i64.into()].into()));
                let mut rejected = reloaded;
                let end = rejected.rfind('}').unwrap();
                rejected.insert_str(
                    end,
                    "for row in (rows) key (row.self) { text { value: row; } }\n",
                );
                assert!(
                    patch_blueprint(
                        &mut tree,
                        &mut store,
                        &mut mount,
                        parse_blueprint(&rejected).unwrap()
                    )
                    .is_err()
                );
                assert_eq!(tree.kind(leaf), Some(&NodeKind::Text("new".into())));
                assert!(mount.unmount(&mut tree, &mut store).removed.contains(&leaf));
                assert!(tree.kind(leaf).is_none());
                drop(mount);
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn structural_rebuilds_reuse_the_link_index_without_retiring_nodes() {
        let source = parse_blueprint(
            r##"
            @fret(1)

            template Main {
                if (epoch >= 0) {
                    text &caption {
                        value: "Caption"
                    }
                    button &target {
                        labelled-by: "#caption"
                    }
                }
            }
        "##,
        )
        .unwrap();
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let epoch = store.key::<i64>("epoch");
        assert!(store.set_typed(epoch, 0));
        let mut mount = source
            .compile(&[])
            .unwrap()
            .mount(
                &mut tree,
                &mut store,
                "Main",
                MountOptions {
                    track_changes: true,
                    ..Default::default()
                },
            )
            .unwrap();
        let [caption, target]: [NodeId; 2] = tree.children(mount.root()).try_into().unwrap();
        assert!(mount.links.is_some());
        let subscribers = tree.removal_subscriber_slots();
        assert!(subscribers > 0);
        mount.take_delta(&mut store);
        for next in 1..=512 {
            assert!(store.set_typed(epoch, next));
            assert!(store.mount_changes(mount.token).unwrap().structural_dirty);
            mount.flush(&mut tree, &mut store).unwrap();
            assert_eq!(tree.removal_subscriber_slots(), subscribers);
            assert_eq!(tree.children(mount.root()), [caption, target]);
            assert_eq!(
                tree.authored_semantics(target).unwrap().labelled_by,
                Some(caption)
            );
            let delta = mount.take_delta(&mut store);
            assert!(delta.spawned.is_empty() && delta.removed.is_empty());
        }
    }

    #[test]
    fn forwarded_lexical_semantic_refs_follow_target_scope_and_lifetime() {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let show_hint = store.key::<bool>("show_hint");
        assert!(store.set_typed(show_hint, true));
        let mut mount = tracked(
            r##"
            @fret(1)

            extern readonly show_hint: Bool

            template Editor {
                param hint_ref: NodeRef? = null
                box &receiver {
                    text &hint { value: "Local hint" }
                    text_input &entry {
                        described-by: hint_ref
                        labelled-by: "#hint"
                    }
                }
            }
            template Field {
                param show: Bool
                box &field {
                    if (show) @key("hint-branch") {
                        text &hint { value: "Field hint" }
                    }
                    slot control(hint_ref: &hint)
                }
            }
            template ProjectedField {
                param show: Bool
                Field(show: show) {
                    slot control(hint_ref) {
                        Editor(hint_ref: hint_ref)
                    }
                }
            }
            template Main {
                ProjectedField &first(show: show_hint)
                ProjectedField &second(show: true)
            }
            "##,
            &mut tree,
            &mut store,
        );
        let [first, second]: [_; 2] = tree.children(mount.root()).try_into().unwrap();
        let [first_hint, first_receiver]: [_; 2] = tree.children(first).try_into().unwrap();
        let [second_hint, second_receiver]: [_; 2] = tree.children(second).try_into().unwrap();
        let [first_local, first_entry]: [_; 2] = tree.children(first_receiver).try_into().unwrap();
        let [second_local, second_entry]: [_; 2] =
            tree.children(second_receiver).try_into().unwrap();
        let assert_relations = |tree: &UiTree, first, second| {
            for (entry, local, target) in [
                (first_entry, first_local, first),
                (second_entry, second_local, second),
            ] {
                let semantics = tree.authored_semantics(entry).unwrap();
                assert_eq!(semantics.described_by, target);
                assert_eq!(semantics.labelled_by, Some(local));
            }
        };
        assert_relations(&tree, Some(first_hint), Some(second_hint));

        assert!(tree.retire_occupant(first_hint).is_some());
        mount.flush(&mut tree, &mut store).unwrap();
        assert_eq!(tree.children(first), [first_hint, first_receiver]);
        assert_relations(&tree, None, Some(second_hint));

        assert!(store.set_typed(show_hint, false));
        mount.flush(&mut tree, &mut store).unwrap();
        assert_eq!(tree.children(first), [first_receiver]);
        assert_relations(&tree, None, Some(second_hint));

        assert!(store.set_typed(show_hint, true));
        mount.flush(&mut tree, &mut store).unwrap();
        let [replacement, retained_receiver]: [_; 2] = tree.children(first).try_into().unwrap();
        assert_ne!(replacement, first_hint);
        assert_eq!(retained_receiver, first_receiver);
        assert_relations(&tree, Some(replacement), Some(second_hint));

        assert!(tree.remove_subtree(second_hint));
        mount.flush(&mut tree, &mut store).unwrap();
        assert_relations(&tree, Some(replacement), None);
    }
}
