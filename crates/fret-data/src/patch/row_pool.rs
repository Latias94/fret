use std::{
    fmt,
    hash::{BuildHasher, Hash},
    iter::successors,
    sync::Arc,
};

use fret_core::{
    NodeId, NodeKind, NodeStyle, OccupantEpoch, OccupantId, TreeError, TreeId, UiAction, UiTree,
    behaviors::{Layer, LayerKind, ScopeKind},
    input::SurfaceOrigin,
    layout::{Display, FlexDirection, RootSizing},
};
use rustc_hash::{FxBuildHasher, FxHashMap, FxHashSet};
use smallvec::SmallVec;
use smol_str::SmolStr;
use thiserror::Error;

use super::instances::{InstanceId, Instances};
use super::reconcile::pool::{
    PreparedNewPoolSlot, PreparedPoolSlot, RowTemplateCandidate, pool_reload_spans,
};
use super::virtual_adapter::{
    VirtualAdapterError, VirtualItemKey, VirtualOccupancy, VirtualRowLease, VirtualWindowItem,
};
use super::{CompiledModule, MountedBlueprint, PublicationStage, PublishBatchId, ThemeStack};
use crate::{
    BlueprintError, DataStore, MountId, PathId, UiValue,
    blueprint::{SourceSpan, invalid},
    expr::PathAccess,
    sandbox::Checked,
    store::{MountToken, StoreId, next_id},
};

/// A host-owned writable field or vector channel. The provider assigns each base path to a
/// single business key for its lifetime and uses a fresh path and generation when rebinding it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct VirtualFieldSource {
    pub(super) field: SmolStr,
    pub(super) target: PathAccess<PathId>,
    generation: u64,
    store: StoreId,
}

impl VirtualFieldSource {
    /// Creates a source descriptor for a writable field in a virtual row.
    pub fn new(
        store: &DataStore,
        field: impl Into<SmolStr>,
        target: PathAccess<PathId>,
        generation: u64,
    ) -> Result<Self, VirtualAdapterError> {
        let field = field.into();
        let source = Self {
            field,
            target,
            generation,
            store: store.id(),
        };
        let path = target.base;
        if generation == 0
            || !source
                .field
                .split('.')
                .all(crate::blueprint::namespace_segment)
            || store.row_source_path(path) != path
            || store.resolve_path(path).is_none()
            || !store.is_initialized(path)
            || source.value(store).is_none()
        {
            return Err(VirtualAdapterError::InvalidWriteSource);
        }
        Ok(source)
    }

    /// Returns the relative field path supplied by the adapter.
    pub fn field(&self) -> &str {
        &self.field
    }

    /// Returns the source provider generation.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Returns the writable path and optional channel projection.
    pub fn target(&self) -> PathAccess<PathId> {
        self.target
    }

    pub(in crate::patch) fn value(&self, store: &DataStore) -> Option<UiValue> {
        (self.store == store.id() && store.is_host_source(self.target.base)).then_some(())?;
        let base = store.public_value(self.target.base)?;
        self.target
            .channel
            .map_or_else(|| Some(base.clone()), |channel| channel.project(base))
    }

    fn matches_path(&self, store: &DataStore, path: PathId) -> bool {
        self.value(store).is_some()
            && match store.vector_projection(path) {
                Some((base, channel)) => {
                    base == self.target.base
                        && self
                            .target
                            .channel
                            .is_none_or(|expected| expected == channel)
                }
                None => path == self.target.base && self.target.channel.is_none(),
            }
    }
}

#[derive(Default)]
pub(super) struct VirtualWriteTargets {
    owners: FxHashMap<(StoreId, PathId), FieldOwner>,
}

struct FieldOwner {
    coordinate: (usize, Option<usize>),
    channels: u8,
}

impl VirtualWriteTargets {
    pub(super) fn admit(&mut self, item: &VirtualWindowItem) -> Result<(), VirtualAdapterError> {
        let mut names = FxHashSet::default();
        for field in &item.fields {
            let coordinate = (item.row, item.column);
            let owner = self
                .owners
                .entry((field.store, field.target.base))
                .or_insert(FieldOwner {
                    coordinate,
                    channels: 0,
                });
            let mask = field
                .target
                .channel
                .map_or(0b1111, |channel| 1 << channel.index());
            if owner.coordinate != coordinate
                || owner.channels & mask != 0
                || !names.insert(&field.field)
            {
                return Err(VirtualAdapterError::InvalidWriteSource);
            }
            owner.channels |= mask;
        }
        Ok(())
    }
}

/// Captures a deferred write's business key, live occupant, source generation, and path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VirtualWriteScope {
    lease: VirtualRowLease,
    key: VirtualItemKey,
    source: VirtualFieldSource,
    node: NodeId,
    binding_generation: u64,
    path: PathId,
}

/// A terminal drag action captured for deferred delivery against both endpoints.
#[derive(Debug)]
pub struct GuardedVirtualDrop {
    action: UiAction,
    source: VirtualDropEndpoint,
    target: VirtualDropEndpoint,
}

#[derive(Debug, PartialEq, Eq)]
struct VirtualDropEndpoint {
    identity: OccupantId,
    occupant: Option<VirtualRowLease>,
}

impl VirtualDropEndpoint {
    fn capture(
        (mount, tree): (&MountedBlueprint, &UiTree),
        surface: SurfaceOrigin,
        node: NodeId,
    ) -> Option<Self> {
        (tree.id() == surface.tree
            && tree.id() == mount.tree_id()
            && mount.is_live_node(node)
            && tree.kind(node).is_some()
            && tree.is_available(node)
            && tree.interaction_root(node) == surface.root)
            .then_some(())?;
        Some(Self {
            identity: tree.occupant_id(node)?,
            occupant: mount.virtual_row_lease_for_node(tree, node),
        })
    }
}

impl GuardedVirtualDrop {
    /// Captures a `DragEnd` from the input drain. Either endpoint may be in a virtual row.
    pub fn capture(
        action: UiAction,
        source_owner: (&MountedBlueprint, &UiTree),
        target_owner: (&MountedBlueprint, &UiTree),
    ) -> Option<Self> {
        let (source, target) = Self::endpoints(&action, source_owner, target_owner)?;
        (source.occupant.is_some() || target.occupant.is_some()).then_some(Self {
            action,
            source,
            target,
        })
    }

    /// Releases the action if both logical occupants still own their endpoints.
    pub fn into_valid_action(
        self,
        source_owner: (&MountedBlueprint, &UiTree),
        target_owner: (&MountedBlueprint, &UiTree),
    ) -> Option<UiAction> {
        let (source, target) = Self::endpoints(&self.action, source_owner, target_owner)?;
        (self.source == source && self.target == target).then_some(self.action)
    }

    fn endpoints(
        action: &UiAction,
        source_owner: (&MountedBlueprint, &UiTree),
        target_owner: (&MountedBlueprint, &UiTree),
    ) -> Option<(VirtualDropEndpoint, VirtualDropEndpoint)> {
        let UiAction::DragEnd {
            source,
            destination,
            surface,
            ..
        } = action
        else {
            return None;
        };
        let source = VirtualDropEndpoint::capture(source_owner, *surface, *source)?;
        let target =
            VirtualDropEndpoint::capture(target_owner, destination.surface, destination.target)?;
        destination
            .is_valid_in(target_owner.1)
            .then_some((source, target))
    }
}

impl VirtualWriteScope {
    /// Returns the stable key of the virtual item.
    pub fn key(&self) -> &VirtualItemKey {
        &self.key
    }

    /// Returns the adapter's declared field source.
    pub fn source(&self) -> &VirtualFieldSource {
        &self.source
    }

    /// Returns the lease identifying the current live occupant.
    pub fn lease(&self) -> VirtualRowLease {
        self.lease
    }

    /// Returns the path through which the row projects the field.
    pub fn path(&self) -> PathId {
        self.path
    }

    pub(super) fn matches_action(&self, store: &DataStore, action: &UiAction) -> bool {
        let UiAction::SetPath {
            source,
            path,
            channel,
            ..
        } = action
        else {
            return false;
        };
        if *source != self.node {
            return false;
        }
        match store.vector_projection(self.path) {
            Some((base, projected)) => {
                (*path == base && *channel == Some(projected))
                    || (*path == self.path && channel.is_none())
            }
            None => *path == self.path && channel.is_none(),
        }
    }
}

impl VirtualOccupancy {
    pub(super) fn write_scope(
        &self,
        store: &DataStore,
        node: NodeId,
        binding_generation: u64,
        path: PathId,
    ) -> Option<VirtualWriteScope> {
        let source = self
            .row
            .fields
            .iter()
            .find(|field| field.matches_path(store, path))?;
        Some(VirtualWriteScope {
            lease: self.lease,
            key: self.row.key.clone(),
            source: source.clone(),
            node,
            binding_generation,
            path,
        })
    }
}

/// Identifies a physical slot within a particular pool lifetime.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SlotId {
    pool: u64,
    index: usize,
}

/// The logical identity of a pooled row at the time an operation was captured.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SlotToken {
    /// Slot that owns the current row occupant.
    pub slot: SlotId,
    /// The owning tree's occupant epoch for this slot.
    pub generation: OccupantEpoch,
    tree: TreeId,
    root: NodeId,
}

impl SlotToken {
    /// Returns the generation-sensitive identity of the row's root node.
    pub fn occupant(self) -> OccupantId {
        OccupantId {
            tree: self.tree,
            node: self.root,
            epoch: self.generation,
        }
    }
}

/// An action and the identities of its pooled endpoints when first captured.
#[derive(Debug, Clone)]
pub struct GuardedRowAction {
    action: UiAction,
    tokens: SmallVec<[SlotToken; 2]>,
}

#[derive(Debug, Error)]
/// A virtual row pool could not admit an operation.
#[non_exhaustive]
pub enum VirtualRowPoolError {
    #[error("row pool belongs to a different tree, store, or container")]
    /// The tree or store differs from the one that owns this pool.
    ForeignOwner,
    #[error("a resident row mount was removed or detached")]
    /// The pool or its attachment point has been removed.
    Detached,
    #[error("row window exceeds the pool's capacity of {0}")]
    /// The requested window exceeds the pool capacity.
    Capacity(usize),
    #[error("row window contains a duplicate key")]
    /// The requested window repeats a row key.
    DuplicateKey,
    #[error("row window requires {0} values per row")]
    /// The number of supplied values differs from the row schema.
    ValueCount(usize),
    #[error("`{0}` must name a writable local row field")]
    /// The adapter named a field outside the row schema.
    UnknownField(SmolStr),
    #[error("invalid value for row field `{0}`")]
    /// An adapter value violates the declared field kind.
    InvalidValue(SmolStr),
    #[error("a pooled row template must have a fixed structure")]
    /// The template can change its retained topology at runtime.
    DynamicTemplate,
    #[error("the module change cannot preserve the resident row templates")]
    /// The replacement template does not fit the retained row structure.
    IncompatibleTemplate,
    #[error("a row pool reload must be prepared during publication staging")]
    /// The requested operation is invalid at the current publication stage.
    PublicationStage,
    #[error(transparent)]
    /// The compiled row blueprint failed validation or mounting.
    Blueprint(#[from] BlueprintError),
    #[error(transparent)]
    /// The retained tree could not apply the row change.
    Tree(#[from] TreeError),
}

#[derive(Debug)]
struct Slot<K> {
    mount: MountedBlueprint,
    current_key: Option<K>,
    template: usize,
    epoch: OccupantEpoch,
    fields: Box<[PathId]>,
    defaults: Box<[RowDefault]>,
}

pub(super) type RowDefault = (PathId, UiValue);

pub(super) struct InitialRowSeed<'values> {
    pub(super) names: &'values [SmolStr],
    pub(super) values: &'values [UiValue],
    pub(super) fields: Vec<PathId>,
    pub(super) before: SmallVec<[RowDefault; 4]>,
    pub(super) error: Option<VirtualRowPoolError>,
    pub(super) fallback: Option<(usize, &'values UiValue)>,
    pub(super) used_fallback: bool,
}

impl<'values> InitialRowSeed<'values> {
    fn new(names: &'values [SmolStr], values: &'values [UiValue]) -> Self {
        Self {
            names,
            values,
            fields: Vec::with_capacity(names.len()),
            before: SmallVec::new(),
            error: None,
            fallback: None,
            used_fallback: false,
        }
    }

    pub(super) fn stage(
        &mut self,
        store: &mut DataStore,
        instances: &Instances,
        root: Option<InstanceId>,
        namespace: &MountId,
    ) -> Checked<()> {
        let mut values = SmallVec::<[&UiValue; 4]>::new();
        for (index, (name, value)) in self.names.iter().zip(self.values).enumerate() {
            let default = root
                .and_then(|root| instances.get(root, name).map(|(_, path)| path))
                .or_else(|| store.find_path(&namespace.qualify(name)))
                .filter(|&path| store.is_local_state(path) && store.is_writable(path))
                .and_then(|path| Some((path, store.public_value(path)?.clone())));
            let Some((path, default)) = default else {
                return Err(self.fail(VirtualRowPoolError::UnknownField(name.clone())));
            };
            let value = if store.can_set_value(path, value) {
                value
            } else if let Some((field, alternate)) = self.fallback
                && field == index
                && store.can_set_value(path, alternate)
            {
                self.used_fallback = true;
                alternate
            } else {
                return Err(self.fail(VirtualRowPoolError::InvalidValue(name.clone())));
            };
            self.fields.push(path);
            self.before.push((path, default));
            values.push(value);
        }
        for (&path, value) in self.fields.iter().zip(values) {
            let _ = store.set(path, value.clone());
        }
        Ok(())
    }

    fn fail(&mut self, error: VirtualRowPoolError) -> crate::ValidationIssue {
        let issue = invalid(SourceSpan::default(), error.to_string()).into();
        self.error = Some(error);
        issue
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Owner {
    tree: TreeId,
    store: StoreId,
    container: NodeId,
}

/// A fixed-topology template and its independent resident slot budget.
#[derive(Debug)]
pub struct RowPoolTemplate {
    name: SmolStr,
    capacity: usize,
    fields: Box<[SmolStr]>,
}

impl RowPoolTemplate {
    /// Creates a row pool restricted to the supplied slot capacity and schema.
    pub fn new(
        template: impl Into<SmolStr>,
        capacity: usize,
        fields: impl IntoIterator<Item = impl Into<SmolStr>>,
    ) -> Self {
        Self {
            name: template.into(),
            capacity,
            fields: fields.into_iter().map(Into::into).collect(),
        }
    }
}

#[derive(Debug, Default)]
struct WindowPartition {
    count: usize,
    free: SmallVec<[usize; 32]>,
}

#[derive(Debug, Default)]
struct WindowScratch {
    partitions: SmallVec<[WindowPartition; 1]>,
    retained: SmallVec<[bool; 32]>,
    seen: FxHashMap<u64, usize>,
    assignments: SmallVec<[WindowAssignment; 32]>,
}

#[derive(Debug)]
struct WindowAssignment {
    slot: usize,
    rebind: bool,
    values_changed: bool,
}

struct WindowRow<'values, K> {
    key: K,
    template: usize,
    values: &'values [UiValue],
    survivor: Option<usize>,
    same_hash: Option<usize>,
}

/// Retains a bounded window of template mounts for one container and store.
/// Row data uses fixed local paths. Use property bindings to vary presentation without
/// changing the template's topology. Call [`Self::unmount`] before discarding the pool.
#[derive(Debug)]
pub struct VirtualRowPool<K> {
    id: u64,
    module: Arc<CompiledModule>,
    templates: SmallVec<[RowPoolTemplate; 1]>,
    template_indices: FxHashMap<SmolStr, usize>,
    capacity: usize,
    axis: FlexDirection,
    surface: Option<NodeId>,
    themes: ThemeStack,
    owner: Option<Owner>,
    slots: Vec<Slot<K>>,
    live: FxHashMap<K, usize>,
    roots: FxHashMap<NodeId, usize>,
    window_scratch: WindowScratch,
    flush_plans: Vec<(usize, PreparedPoolSlot)>,
}

#[derive(Debug)]
struct NewPoolSlot<K> {
    key: Option<K>,
    template: usize,
    mount: MountedBlueprint,
    plan: PreparedNewPoolSlot,
}

#[derive(Debug)]
enum SlotChange<K> {
    Existing {
        key: K,
        index: usize,
        rebind: bool,
        plan: PreparedPoolSlot,
    },
    New(Box<NewPoolSlot<K>>),
}

/// A window update staged in the same publication as its owner.
#[doc(hidden)]
#[derive(Debug)]
pub struct PreparedRowWindow<K> {
    owner: Owner,
    batch: PublishBatchId,
    pool: u64,
    changes: SmallVec<[SlotChange<K>; 8]>,
    retiring: SmallVec<[usize; 32]>,
    parked: SmallVec<[usize; 32]>,
}

impl<K> PreparedRowWindow<K> {
    pub fn closing_layers(&self) -> impl Iterator<Item = NodeId> + '_ {
        self.changes
            .iter()
            .flat_map(|change| match change {
                SlotChange::Existing { plan, .. } => plan.closing_layers(),
                SlotChange::New(slot) => slot.plan.closing_layers(),
            })
            .copied()
    }

    pub fn new_templates(&self) -> impl Iterator<Item = RowTemplateCandidate<'_>> {
        self.changes.iter().filter_map(|change| match change {
            SlotChange::New(slot) => Some(slot.plan.row_template()),
            SlotChange::Existing { .. } => None,
        })
    }
}

/// A fresh window admitted with its parent. The Core container is bound in Phase B.
#[doc(hidden)]
#[derive(Debug)]
pub struct PreparedRowPoolMount<K> {
    owner: (TreeId, StoreId),
    batch: PublishBatchId,
    pool: u64,
    themes: ThemeStack,
    slots: Vec<NewPoolSlot<K>>,
    used_fallback: bool,
}

impl<K> PreparedRowPoolMount<K> {
    pub fn used_fallback(&self) -> bool {
        self.used_fallback
    }
}

/// Resident row candidates staged for one parent publication batch.
#[doc(hidden)]
pub struct PreparedRowPoolReload {
    batch: PublishBatchId,
    pool: u64,
    tree: TreeId,
    module: Arc<CompiledModule>,
    themes: ThemeStack,
    slots: Vec<Option<PreparedPoolSlot>>,
}

impl fmt::Debug for PreparedRowPoolReload {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PreparedRowPoolReload")
            .field("batch", &self.batch)
            .field("pool", &self.pool)
            .field("slots", &self.slots.len())
            .finish_non_exhaustive()
    }
}

impl PreparedRowPoolReload {
    pub fn closing_layers(&self) -> impl Iterator<Item = NodeId> + '_ {
        self.slots
            .iter()
            .flatten()
            .flat_map(PreparedPoolSlot::closing_layers)
            .copied()
    }
}

impl<K: Clone + Eq + Hash> VirtualRowPool<K> {
    /// Creates a persistent row pool under a retained parent.
    pub fn new(
        module: Arc<CompiledModule>,
        template: impl Into<SmolStr>,
        capacity: usize,
        fields: impl IntoIterator<Item = impl Into<SmolStr>>,
    ) -> Self {
        Self::with_templates(
            module,
            smallvec::smallvec![RowPoolTemplate::new(template, capacity, fields)],
            FxHashMap::default(),
            capacity,
        )
    }

    /// Registers templates from one compiled module, each with its own physical slots.
    /// Template names also serve as partition keys. The first template is the default
    /// for callers using the single-template window methods.
    pub fn new_heterogeneous(
        module: Arc<CompiledModule>,
        templates: impl IntoIterator<Item = RowPoolTemplate>,
    ) -> Result<Self, VirtualRowPoolError> {
        let templates: SmallVec<[_; 1]> = templates.into_iter().collect();
        if templates.is_empty() {
            return Err(VirtualRowPoolError::IncompatibleTemplate);
        }
        let mut indices = FxHashMap::default();
        let mut capacity = 0usize;
        for (index, template) in templates.iter().enumerate() {
            if indices.insert(template.name.clone(), index).is_some() {
                return Err(BlueprintError::new(
                    SourceSpan::default(),
                    format!(
                        "row template `{}` is already registered in this pool",
                        template.name
                    ),
                )
                .into());
            }
            capacity = capacity
                .checked_add(template.capacity)
                .ok_or(VirtualRowPoolError::Capacity(usize::MAX))?;
        }
        Ok(Self::with_templates(module, templates, indices, capacity))
    }

    fn with_templates(
        module: Arc<CompiledModule>,
        templates: SmallVec<[RowPoolTemplate; 1]>,
        template_indices: FxHashMap<SmolStr, usize>,
        capacity: usize,
    ) -> Self {
        Self {
            id: next_id(),
            module,
            templates,
            template_indices,
            capacity,
            axis: FlexDirection::Column,
            surface: None,
            themes: ThemeStack::new(),
            owner: None,
            slots: Vec::new(),
            live: FxHashMap::default(),
            roots: FxHashMap::default(),
            window_scratch: WindowScratch::default(),
            flush_plans: Vec::new(),
        }
    }

    /// Sets the main axis for roots created when the pool grows.
    pub fn with_axis(mut self, axis: FlexDirection) -> Self {
        self.axis = axis;
        self
    }

    /// Reads this surface's environment for every slot, including mounts made before attachment.
    pub fn with_presenting_surface(mut self, surface: NodeId) -> Self {
        self.surface = Some(surface);
        self
    }

    /// Applies the parent's named theme overrides to resident and future slots.
    pub fn inherit_themes(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        parent: &MountedBlueprint,
        container: NodeId,
    ) -> Result<(), VirtualRowPoolError> {
        if parent.tree_id() != tree.id()
            || !parent.is_live_node(container)
            || self
                .owner
                .is_some_and(|owner| owner.tree != tree.id() || owner.store != store.id())
        {
            return Err(VirtualRowPoolError::ForeignOwner);
        }
        let themes = parent.row_theme_overrides(container, &self.module);
        if self.has_theme_overrides(store, &themes) {
            return Ok(());
        }
        if self.slots.is_empty() {
            self.themes = themes;
            return Ok(());
        }
        self.reload_with_themes(tree, store, Arc::clone(&self.module), themes)
    }

    #[doc(hidden)]
    pub fn has_theme_overrides(&self, store: &DataStore, themes: &[SmolStr]) -> bool {
        self.themes.as_slice() == themes
            && self.slots.first().is_none_or(|slot| {
                slot.mount
                    .next_theme_stack(&self.module, store, themes)
                    .is_none()
            })
    }

    /// Counts mounted slots, including parked slots that are hidden and ready to reuse.
    pub fn resident_slots(&self) -> usize {
        self.slots.len()
    }

    /// Iterates resident mounts in physical slot order. Parked slots have no key.
    pub fn slots(&self) -> impl Iterator<Item = (Option<&K>, &MountedBlueprint)> + '_ {
        self.slots
            .iter()
            .map(|slot| (slot.current_key.as_ref(), &slot.mount))
    }

    /// Returns the live blueprint mount currently serving the key.
    pub fn row_mount(&self, key: &K) -> Option<&MountedBlueprint> {
        Some(&self.slots[*self.live.get(key)?].mount)
    }

    /// Resolves one of the row fields supplied at construction.
    pub fn row_path(&self, key: &K, name: &str) -> Option<PathId> {
        let slot = &self.slots[*self.live.get(key)?];
        let field = self.templates[slot.template]
            .fields
            .iter()
            .position(|field| field == name)?;
        Some(slot.fields[field])
    }

    /// Returns a live row's field paths in its template's registration order.
    pub fn row_field_paths(&self, key: &K) -> Option<&[PathId]> {
        Some(&self.slots[*self.live.get(key)?].fields)
    }

    /// Reports whether a value fits the resident template's field domain.
    #[doc(hidden)]
    pub fn accepts_field_value(&self, store: &DataStore, index: usize, value: &UiValue) -> bool {
        self.slots
            .iter()
            .find(|slot| slot.template == 0)
            .and_then(|slot| Some((slot, *slot.fields.get(index)?)))
            .is_none_or(|(slot, path)| {
                slot.mount
                    .accepts_pool_field(store, path, &self.templates[0].fields[index], value)
            })
    }

    /// Returns a token for the active slot currently serving the key.
    pub fn slot_token(&self, key: &K) -> Option<SlotToken> {
        Some(self.token(*self.live.get(key)?))
    }

    /// Reports whether the token still identifies a live slot assignment.
    pub fn accepts_slot_token(&self, token: SlotToken) -> bool {
        token.slot.pool == self.id
            && self.slots.get(token.slot.index).is_some_and(|slot| {
                slot.current_key.is_some() && self.token(token.slot.index) == token
            })
    }

    /// Checks the live occupant, its attachment to the pool, and its presenting surface.
    pub fn accepts_slot_token_in(&self, tree: &UiTree, token: SlotToken) -> bool {
        self.accepts_slot_token(token)
            && self
                .owner
                .is_some_and(|owner| self.slot_is_attached(tree, token, owner.container))
    }

    /// Writes an owned row-local source if the slot still represents the captured row.
    /// Returns whether the value changed. Flush the pool to project the value into the tree.
    #[must_use]
    pub fn set_guarded(
        &self,
        tree: &UiTree,
        store: &mut DataStore,
        token: SlotToken,
        path: PathId,
        value: UiValue,
    ) -> bool {
        self.guarded_slot(tree, store, token).is_some_and(|slot| {
            slot.owns_path(store.row_source_path(path))
                && slot.mount.accepts_pool_write(store, path, &value)
        }) && store.set(path, value)
    }

    /// Refreshes only the configured model fields of a captured row. Other locals,
    /// its retained nodes, and its occupant are unchanged. Flush to project the values.
    pub fn refresh_guarded(
        &self,
        tree: &UiTree,
        store: &mut DataStore,
        token: SlotToken,
        values: &[UiValue],
    ) -> Result<bool, VirtualRowPoolError> {
        let Some(slot) = self.guarded_slot(tree, store, token) else {
            return Ok(false);
        };
        self.validate_values(store, slot, values)?;
        Ok(write_fields(store, &slot.fields, values))
    }

    /// Stamp an action when capturing it for deferred delivery. A drag between rows in
    /// this pool stamps both endpoints. The action must involve at least one live row.
    pub fn guard_action(
        &self,
        tree: &UiTree,
        store: &DataStore,
        action: UiAction,
    ) -> Option<GuardedRowAction> {
        let owner = self.owner?;
        if owner.tree != tree.id() || owner.store != store.id() {
            return None;
        }
        let local = action.surface().tree == tree.id();
        if !local
            && !matches!(&action, UiAction::DragEnd { destination, .. } if destination.surface.tree == tree.id())
        {
            return None;
        }
        let mut tokens = SmallVec::<[SlotToken; 2]>::new();
        let mut endpoints = SmallVec::<[NodeId; 4]>::new();
        match &action {
            UiAction::Trigger {
                source,
                command_context,
                ..
            } => {
                endpoints.push(*source);
                for context in successors(command_context.as_deref(), |context| context.opener()) {
                    endpoints.push(context.target());
                    endpoints.extend(context.focus());
                }
            }
            UiAction::SetPath { source, path, .. } => {
                let path = store.row_source_path(*path);
                if let Some(index) = self.slots.iter().position(|slot| slot.owns_path(path)) {
                    self.slots[index].current_key.as_ref()?;
                    tokens.push(self.token(index));
                }
                endpoints.push(*source);
            }
            UiAction::DragCancel { source, .. } => endpoints.push(*source),
            UiAction::DragDrop { source, target, .. } => {
                endpoints.extend(*source);
                endpoints.push(*target);
            }
            UiAction::DragEnd {
                source,
                destination,
                ..
            } => {
                if local {
                    endpoints.push(*source);
                }
                if destination.surface.tree == tree.id() {
                    if !destination.is_valid_in(tree) {
                        return None;
                    }
                    endpoints.push(destination.target);
                }
            }
            UiAction::ExternalFileDrop { target, .. } => endpoints.push(*target),
            _ => return None,
        }
        for endpoint in endpoints {
            let Some(index) = successors(Some(endpoint), |&node| tree.parent(node))
                .find_map(|node| self.roots.get(&node).copied())
            else {
                continue;
            };
            self.slots[index].current_key.as_ref()?;
            let token = self.token(index);
            if !tokens.contains(&token) {
                tokens.push(token);
            }
        }
        (!tokens.is_empty()
            && tokens
                .iter()
                .all(|&token| self.guarded_slot(tree, store, token).is_some()))
        .then_some(GuardedRowAction { action, tokens })
    }

    /// Releases a deferred action for routing after checking every captured slot identity.
    pub fn validate_action(&self, tree: &UiTree, guarded: GuardedRowAction) -> Option<UiAction> {
        let owner = self.owner?;
        if owner.tree != tree.id()
            || guarded
                .tokens
                .iter()
                .any(|&token| !self.accepts_slot_token_in(tree, token))
        {
            return None;
        }
        match &guarded.action {
            UiAction::Trigger {
                command_context: Some(context),
                ..
            } if !context.is_valid_in(tree) => None,
            UiAction::DragEnd { destination, .. }
                if destination.surface.tree == tree.id() && !destination.is_valid_in(tree) =>
            {
                None
            }
            _ => Some(guarded.action),
        }
    }

    /// Assigns the requested keys in display order. Surviving keys keep their local state.
    /// Each new key gets the template defaults plus the supplied fields, in constructor order.
    /// Stage the whole window before publishing any writes or flushing mounted bindings.
    pub fn reconcile<'values>(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        container: NodeId,
        rows: impl IntoIterator<Item = (K, &'values [UiValue])>,
    ) -> Result<(), VirtualRowPoolError> {
        self.reconcile_window(
            tree,
            store,
            container,
            rows.into_iter().map(|(key, values)| (key, None, values)),
            false,
        )
    }

    /// Publishes a window and refreshes the configured model fields of surviving rows.
    /// Surviving rows keep their occupant and all other local state.
    pub fn reconcile_authoritative<'values>(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        container: NodeId,
        rows: impl IntoIterator<Item = (K, &'values [UiValue])>,
    ) -> Result<(), VirtualRowPoolError> {
        self.reconcile_window(
            tree,
            store,
            container,
            rows.into_iter().map(|(key, values)| (key, None, values)),
            true,
        )
    }

    /// Publishes rows in display order, selecting a registered template for each key.
    /// A key may occur only once, regardless of template. Changing its template retires
    /// the old occupant and initializes the key from the destination template's defaults.
    pub fn reconcile_templated<'values>(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        container: NodeId,
        rows: impl IntoIterator<Item = (K, &'values str, &'values [UiValue])>,
    ) -> Result<(), VirtualRowPoolError> {
        self.reconcile_window(
            tree,
            store,
            container,
            rows.into_iter()
                .map(|(key, template, values)| (key, Some(template), values)),
            false,
        )
    }

    /// Like [`Self::reconcile_templated`], also refreshes model fields of surviving rows.
    pub fn reconcile_templated_authoritative<'values>(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        container: NodeId,
        rows: impl IntoIterator<Item = (K, &'values str, &'values [UiValue])>,
    ) -> Result<(), VirtualRowPoolError> {
        self.reconcile_window(
            tree,
            store,
            container,
            rows.into_iter()
                .map(|(key, template, values)| (key, Some(template), values)),
            true,
        )
    }

    fn reconcile_window<'values>(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        container: NodeId,
        rows: impl IntoIterator<Item = (K, Option<&'values str>, &'values [UiValue])>,
        authoritative: bool,
    ) -> Result<(), VirtualRowPoolError> {
        let mut store = store.begin_publication();
        let mut scratch = std::mem::take(&mut self.window_scratch);
        let staged = self.prepare_window_inner(
            (tree, &mut store),
            container,
            rows,
            authoritative,
            &mut scratch,
        );
        self.window_scratch = scratch;
        let staged = staged.and_then(|prepared| {
            store
                .validate_gpu_reservations()
                .map_err(BlueprintError::from)?;
            Ok(prepared)
        });
        let prepared = match staged {
            Ok(prepared) => prepared,
            Err(error) => {
                store.reject_publication(tree);
                return Err(error);
            }
        };
        store.start_atomic_publish(prepared.closing_layers());
        if let Err(error) = self.publish_window_inner(tree, &mut store, prepared) {
            store.reject_publication(tree);
            return Err(error);
        }
        store.settle_focus_requests(tree, Some(tree.interaction_root(container)));
        store.finish_publication(tree);
        drop(store);
        tree.flush_observer_invalidations();
        Ok(())
    }

    /// Prepares an update without consuming the resident pool or opening a nested publication.
    #[doc(hidden)]
    pub fn prepare_window<'values>(
        &self,
        tree: &mut UiTree,
        store: &mut DataStore,
        container: NodeId,
        rows: impl IntoIterator<Item = (K, &'values [UiValue])>,
        authoritative: bool,
    ) -> Result<PreparedRowWindow<K>, VirtualRowPoolError> {
        self.prepare_window_inner(
            (tree, store),
            container,
            rows.into_iter().map(|(key, values)| (key, None, values)),
            authoritative,
            &mut WindowScratch::default(),
        )
    }

    fn prepare_window_inner<'values>(
        &self,
        (tree, store): (&mut UiTree, &mut DataStore),
        container: NodeId,
        rows: impl IntoIterator<Item = (K, Option<&'values str>, &'values [UiValue])>,
        authoritative: bool,
        scratch: &mut WindowScratch,
    ) -> Result<PreparedRowWindow<K>, VirtualRowPoolError> {
        let Some((batch, PublicationStage::PhaseAStaging)) = store.publication_stage() else {
            return Err(VirtualRowPoolError::PublicationStage);
        };
        let owner = Owner {
            tree: tree.id(),
            store: store.id(),
            container,
        };
        self.check_owner(tree, store, owner)?;
        let resident = self.slots.len();
        scratch.retained.clear();
        scratch.retained.resize(resident, false);
        scratch.seen.clear();
        scratch.assignments.clear();
        scratch
            .partitions
            .resize_with(self.templates.len(), Default::default);
        for partition in &mut scratch.partitions {
            partition.count = 0;
            partition.free.clear();
        }

        let mut window = SmallVec::<[WindowRow<'_, K>; 32]>::new();
        for (key, name, values) in rows {
            if window.len() == self.capacity {
                return Err(VirtualRowPoolError::Capacity(self.capacity));
            }
            let template = match name {
                Some(name) if self.templates[0].name != name => {
                    *self.template_indices.get(name).ok_or_else(|| {
                        BlueprintError::new(
                            SourceSpan::default(),
                            format!("row template `{name}` is not registered in this pool"),
                        )
                    })?
                }
                _ => 0,
            };
            let spec = &self.templates[template];
            let partition = &mut scratch.partitions[template];
            if partition.count == spec.capacity {
                return Err(VirtualRowPoolError::Capacity(spec.capacity));
            }
            if values.len() != spec.fields.len() {
                return Err(VirtualRowPoolError::ValueCount(spec.fields.len()));
            }
            let same_hash = scratch
                .seen
                .insert(FxBuildHasher.hash_one(&key), window.len());
            if successors(same_hash, |&index| window[index].same_hash)
                .any(|index| window[index].key == key)
            {
                return Err(VirtualRowPoolError::DuplicateKey);
            }
            let survivor = self
                .live
                .get(&key)
                .copied()
                .filter(|&index| self.slots[index].template == template);
            if let Some(index) = survivor {
                scratch.retained[index] = true;
            }
            partition.count += 1;
            window.push(WindowRow {
                key,
                template,
                values,
                survivor,
                same_hash,
            });
        }

        let mut retiring = SmallVec::<[_; 32]>::new();
        for (index, slot) in self.slots.iter().enumerate().rev() {
            if !scratch.retained[index] {
                scratch.partitions[slot.template].free.push(index);
                if slot.current_key.is_some() {
                    retiring.push(index);
                }
            }
        }
        retiring.reverse();
        let mut next_slot = resident;
        for row in &window {
            let index = row.survivor.unwrap_or_else(|| {
                scratch.partitions[row.template]
                    .free
                    .pop()
                    .unwrap_or_else(|| {
                        let fresh = next_slot;
                        next_slot += 1;
                        fresh
                    })
            });
            if index < resident {
                self.validate_values(store, &self.slots[index], row.values)?;
                scratch.retained[index] = true;
            }
            scratch.assignments.push(WindowAssignment {
                slot: index,
                rebind: row.survivor.is_none(),
                values_changed: false,
            });
        }
        let parked: SmallVec<[usize; 32]> = scratch
            .retained
            .iter()
            .enumerate()
            .filter_map(|(index, &assigned)| (!assigned).then_some(index))
            .collect();
        store
            .prepare_mount(MountToken::default(), |store| {
                for (assignment, row) in scratch.assignments.iter_mut().zip(&window) {
                    if let Some(slot) = self.slots.get(assignment.slot) {
                        if assignment.rebind {
                            slot.write(store, row.values);
                        } else if authoritative {
                            assignment.values_changed =
                                write_fields(store, &slot.fields, row.values);
                        }
                    }
                }
                for &index in &parked {
                    self.slots[index].write(store, &[]);
                }
                Ok(())
            })
            .map_err(BlueprintError::from)?;
        let mut changes = SmallVec::with_capacity(window.len());
        let mut scopes = 0;
        let mut overlays = 0usize;
        for (assignment, row) in scratch.assignments.iter().zip(window) {
            let WindowAssignment {
                slot: index,
                rebind,
                values_changed,
            } = *assignment;
            let WindowRow {
                key,
                template,
                values,
                ..
            } = row;
            let change = if index < resident {
                let slot = &self.slots[index];
                let plan = slot.mount.prepare_pool_update(
                    tree,
                    store,
                    (slot.current_key.is_none(), rebind || values_changed),
                )?;
                overlays =
                    overlays.saturating_add(plan.new_parent_overlays(&slot.mount, tree, rebind));
                SlotChange::Existing {
                    key,
                    index,
                    rebind,
                    plan,
                }
            } else {
                let spec = &self.templates[template];
                let surface = self
                    .surface
                    .unwrap_or_else(|| presenting_surface(tree, container));
                let mount = MountedBlueprint::init_pool_slot(
                    tree,
                    store,
                    Arc::clone(&self.module),
                    &spec.name,
                    surface,
                    &self.themes,
                )?;
                let mut seed = InitialRowSeed::new(&spec.fields, values);
                let plan =
                    mount.prepare_pool_slot(tree, store, (Some(container), None), &mut seed)?;
                scopes += plan.new_theme_scopes();
                overlays = overlays.saturating_add(plan.new_parent_overlays());
                SlotChange::New(Box::new(NewPoolSlot {
                    key: Some(key),
                    template,
                    mount,
                    plan,
                }))
            };
            changes.push(change);
        }
        preflight_row_overlays(
            tree,
            store,
            container,
            overlays,
            retiring.iter().map(|&index| self.slots[index].mount.root()),
        )?;
        reserve_row_themes(tree, scopes)?;
        Ok(PreparedRowWindow {
            owner,
            batch,
            pool: self.id,
            changes,
            retiring,
            parked,
        })
    }

    /// Installs a resident window in the publication that staged it.
    #[doc(hidden)]
    pub fn publish_window(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        prepared: PreparedRowWindow<K>,
    ) {
        self.publish_window_inner(tree, store, prepared)
            .expect("admitted row window");
    }

    fn publish_window_inner(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        prepared: PreparedRowWindow<K>,
    ) -> Result<(), VirtualRowPoolError> {
        let PreparedRowWindow {
            owner,
            batch,
            pool,
            changes,
            retiring,
            parked,
        } = prepared;
        assert_eq!(
            store.publication_stage(),
            Some((batch, PublicationStage::PhaseBAtomicPublish))
        );
        assert_eq!(
            (tree.id(), store.id(), self.id),
            (owner.tree, owner.store, pool)
        );
        let container = owner.container;
        self.owner = Some(owner);
        for &index in &retiring {
            self.slots[index].mount.suspend_pool_slot(tree, store);
        }
        tree.reset_interactive_subtrees(
            retiring.iter().map(|&index| self.slots[index].mount.root()),
        );
        store.retire_pooled_edits(
            tree,
            retiring
                .iter()
                .flat_map(|&index| self.slots[index].defaults.iter().map(|(path, _)| *path)),
        );
        for index in retiring {
            let slot = &mut self.slots[index];
            let root = slot.mount.root();
            slot.epoch = tree
                .retire_occupant(root)
                .expect("validated resident pool root");
            if let Some(key) = slot.current_key.take() {
                self.live.remove(&key);
            }
            slot.mount.record_session_reset(store);
            slot.mount.queue_focus_configuration(store);
        }

        let mut ordered = SmallVec::<[usize; 32]>::new();
        for change in changes {
            match change {
                SlotChange::New(slot) => {
                    ordered.push(self.publish_new_slot(tree, store, container, *slot)?)
                }
                SlotChange::Existing {
                    key,
                    index,
                    rebind,
                    plan,
                } => {
                    let slot = &mut self.slots[index];
                    if rebind {
                        set_visible(tree, slot.mount.root(), true)
                            .expect("validated resident pool root");
                        slot.mount.rebase_pool_effects(tree, store);
                    }
                    slot.mount.publish_pool_slot(tree, store, plan)?;
                    if rebind {
                        slot.mount.bind_visuals(tree);
                        self.live.insert(key.clone(), index);
                        slot.current_key = Some(key);
                    }
                    ordered.push(index);
                }
            }
        }
        for &index in &parked {
            let slot = &self.slots[index];
            set_visible(tree, slot.mount.root(), false).expect("validated resident pool root");
        }
        let mut ordered = ordered.into_iter().chain(parked);
        let order: SmallVec<[_; 32]> = tree
            .children(container)
            .iter()
            .map(|&child| {
                if self.roots.contains_key(&child) {
                    ordered
                        .next()
                        .map_or(child, |index| self.slots[index].mount.root())
                } else {
                    child
                }
            })
            .collect();
        tree.reorder_children(container, &order)
            .expect("pool order is a permutation of the live children");
        Ok(())
    }

    /// Stages the initial slots for a new pool in the current parent publication.
    /// A row with no key is prebuilt and parked. The optional alternate value is
    /// used only when a supplied field cannot be stored in the declared field domain.
    #[doc(hidden)]
    pub fn prepare_initial_window<'values>(
        &self,
        tree: &mut UiTree,
        store: &mut DataStore,
        (themes, rtl): (ThemeStack, bool),
        rows: impl IntoIterator<
            Item = (
                Option<K>,
                &'values [UiValue],
                Option<(usize, &'values UiValue)>,
            ),
        >,
        mut validate: impl FnMut(&mut DataStore, RowTemplateCandidate<'_>) -> Result<(), BlueprintError>,
    ) -> Result<PreparedRowPoolMount<K>, VirtualRowPoolError> {
        let Some((batch, PublicationStage::PhaseAStaging)) = store.publication_stage() else {
            return Err(VirtualRowPoolError::PublicationStage);
        };
        let surface = self
            .surface
            .filter(|&surface| tree.kind(surface).is_some())
            .ok_or(VirtualRowPoolError::Detached)?;
        if self.owner.is_some() || !self.slots.is_empty() {
            return Err(VirtualRowPoolError::ForeignOwner);
        }
        let mut prepared = PreparedRowPoolMount {
            owner: (tree.id(), store.id()),
            batch,
            pool: self.id,
            themes,
            slots: Vec::new(),
            used_fallback: false,
        };
        let mut keys = FxHashSet::default();
        let mut scopes = 0;
        let template = &self.templates[0];
        for (key, values, fallback) in rows {
            if prepared.slots.len() == template.capacity {
                return Err(VirtualRowPoolError::Capacity(template.capacity));
            }
            if key.as_ref().is_some_and(|key| !keys.insert(key.clone())) {
                return Err(VirtualRowPoolError::DuplicateKey);
            }
            if values.len() != template.fields.len() {
                return Err(VirtualRowPoolError::ValueCount(template.fields.len()));
            }
            let mount = MountedBlueprint::init_pool_slot(
                tree,
                store,
                Arc::clone(&self.module),
                &template.name,
                surface,
                &prepared.themes,
            )?;
            let mut seed = InitialRowSeed::new(&template.fields, values);
            seed.fallback = fallback;
            let plan = mount.prepare_pool_slot(tree, store, (None, Some(rtl)), &mut seed)?;
            validate(store, plan.row_template())?;
            prepared.used_fallback |= seed.used_fallback;
            scopes += plan.new_theme_scopes();
            prepared.slots.push(NewPoolSlot {
                key,
                template: 0,
                mount,
                plan,
            });
        }
        reserve_row_themes(tree, scopes)?;
        Ok(prepared)
    }

    /// Credits resident slots that will be removed by the admitted parent change.
    #[doc(hidden)]
    pub fn stage_retirement(&self, tree: &UiTree, store: &mut DataStore) {
        for slot in &self.slots {
            slot.mount.stage_pool_retirement(tree, store);
        }
    }

    /// Installs a fresh window as part of the publication that admitted it.
    #[doc(hidden)]
    pub fn publish_initial_window(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        container: NodeId,
        prepared: PreparedRowPoolMount<K>,
    ) {
        assert_eq!(prepared.owner, (tree.id(), store.id()));
        assert_eq!(prepared.pool, self.id);
        assert_eq!(
            store.publication_stage(),
            Some((prepared.batch, PublicationStage::PhaseBAtomicPublish))
        );
        self.owner = Some(Owner {
            tree: tree.id(),
            store: store.id(),
            container,
        });
        self.themes = prepared.themes;
        for slot in prepared.slots {
            self.publish_new_slot(tree, store, container, slot)
                .expect("admitted initial row");
        }
    }

    fn publish_new_slot(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        container: NodeId,
        slot: NewPoolSlot<K>,
    ) -> Result<usize, VirtualRowPoolError> {
        let NewPoolSlot {
            key,
            template,
            mut mount,
            plan,
        } = slot;
        let (fields, defaults) =
            mount.publish_new_pool_slot(tree, store, (container, key.is_some()), plan)?;
        let root = mount.root();
        tree.set_root_sizing(root, RootSizing::IntrinsicCrossFill { axis: self.axis })
            .expect("fresh pool root");
        let index = self.slots.len();
        self.roots.insert(root, index);
        if let Some(key) = &key {
            mount.bind_visuals(tree);
            self.live.insert(key.clone(), index);
        } else {
            mount.suspend_pool_slot(tree, store);
            set_visible(tree, root, false).expect("fresh pool root");
        }
        self.slots.push(Slot {
            mount,
            fields,
            defaults,
            current_key: key,
            template,
            epoch: tree.occupant_epoch(root).expect("fresh pool occupant"),
        });
        Ok(index)
    }

    /// Updates resident mounts for a compatible module without recycling any keys.
    /// Incompatible modules require a new pool.
    pub fn reload_module(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        module: Arc<CompiledModule>,
    ) -> Result<(), VirtualRowPoolError> {
        if Arc::ptr_eq(&module, &self.module) {
            return self
                .owner
                .map_or(Ok(()), |owner| self.check_owner(tree, store, owner));
        }
        self.reload_with_themes(tree, store, module, self.themes.clone())
    }

    fn reload_with_themes(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        module: Arc<CompiledModule>,
        themes: ThemeStack,
    ) -> Result<(), VirtualRowPoolError> {
        let mut store = store.begin_publication();
        let prepared = self
            .prepare_module_reload_with_themes(tree, &mut store, module, themes)
            .and_then(|prepared| prepared.ok_or(VirtualRowPoolError::IncompatibleTemplate))
            .and_then(|prepared| {
                store
                    .validate_gpu_reservations()
                    .map_err(BlueprintError::from)?;
                Ok(prepared)
            });
        let prepared = match prepared {
            Ok(prepared) => prepared,
            Err(error) => {
                store.reject_publication(tree);
                return Err(error);
            }
        };
        store.start_atomic_publish(prepared.closing_layers());
        if let Err(error) = self.publish_module_reload_inner(tree, &mut store, prepared) {
            store.reject_publication(tree);
            return Err(error);
        }
        store.finish_publication(tree);
        drop(store);
        tree.flush_observer_invalidations();
        Ok(())
    }

    /// Stages resident row candidates and inherited themes in the active parent publication.
    /// Returns `None` for a source change found incompatible before staging. An error
    /// rejects the parent publication, which may already contain journaled row changes.
    #[doc(hidden)]
    pub fn prepare_module_reload(
        &self,
        tree: &mut UiTree,
        store: &mut DataStore,
        module: Arc<CompiledModule>,
    ) -> Result<Option<PreparedRowPoolReload>, VirtualRowPoolError> {
        self.prepare_module_reload_with_themes(tree, store, module, self.themes.clone())
    }

    #[doc(hidden)]
    pub fn prepare_module_reload_with_themes(
        &self,
        tree: &mut UiTree,
        store: &mut DataStore,
        module: Arc<CompiledModule>,
        themes: ThemeStack,
    ) -> Result<Option<PreparedRowPoolReload>, VirtualRowPoolError> {
        let Some((batch, PublicationStage::PhaseAStaging)) = store.publication_stage() else {
            return Err(VirtualRowPoolError::PublicationStage);
        };
        if let Some(owner) = self.owner {
            self.check_owner(tree, store, owner)?;
        }
        let slots = if Arc::ptr_eq(&module, &self.module) {
            if self.has_theme_overrides(store, &themes) {
                Vec::new()
            } else {
                self.slots
                    .iter()
                    .map(|slot| slot.mount.prepare_pool_themes(tree, store, &themes))
                    .collect::<Result<_, _>>()?
            }
        } else {
            let Some(spans) = pool_reload_spans(&self.module, &module) else {
                return Ok(None);
            };
            self.slots
                .iter()
                .map(|slot| {
                    slot.mount
                        .prepare_pool_reload(tree, store, &module, &spans, &themes)
                        .map(Some)
                })
                .collect::<Result<_, _>>()?
        };
        Ok(Some(PreparedRowPoolReload {
            batch,
            pool: self.id,
            tree: tree.id(),
            module,
            themes,
            slots,
        }))
    }

    /// Stages dirty resident bindings even when the pool's source and window stay stable.
    #[doc(hidden)]
    pub fn prepare_resident_flush(
        &self,
        tree: &mut UiTree,
        store: &mut DataStore,
    ) -> Result<Option<PreparedRowPoolReload>, VirtualRowPoolError> {
        let Some((batch, PublicationStage::PhaseAStaging)) = store.publication_stage() else {
            return Err(VirtualRowPoolError::PublicationStage);
        };
        let dirty: SmallVec<[usize; 8]> = self
            .slots
            .iter()
            .enumerate()
            .filter_map(|(index, slot)| {
                (slot.current_key.is_some() && slot.mount.pool_has_pending_projection(tree, store))
                    .then_some(index)
            })
            .collect();
        if dirty.is_empty() {
            return Ok(None);
        }
        if let Some(owner) = self.owner {
            self.check_owner(tree, store, owner)?;
        }
        let mut slots: Vec<_> = (0..self.slots.len()).map(|_| None).collect();
        for index in dirty {
            slots[index] = Some(self.slots[index].mount.prepare_pool_update(
                tree,
                store,
                (false, false),
            )?);
        }
        Ok(Some(PreparedRowPoolReload {
            batch,
            pool: self.id,
            tree: tree.id(),
            module: Arc::clone(&self.module),
            themes: self.themes.clone(),
            slots,
        }))
    }

    /// Installs a plan in Phase B of the same publication that staged it.
    #[doc(hidden)]
    pub fn publish_module_reload(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        prepared: PreparedRowPoolReload,
    ) {
        self.publish_module_reload_inner(tree, store, prepared)
            .expect("admitted row pool reload");
    }

    fn publish_module_reload_inner(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        prepared: PreparedRowPoolReload,
    ) -> Result<(), VirtualRowPoolError> {
        assert_eq!(prepared.pool, self.id, "prepared row pool");
        assert_eq!(prepared.tree, tree.id(), "prepared row tree");
        assert_eq!(
            store.publication_stage(),
            Some((prepared.batch, PublicationStage::PhaseBAtomicPublish)),
            "prepared row pool publication"
        );
        for (slot, plan) in self.slots.iter_mut().zip(prepared.slots) {
            slot.mount.publish_pool_themes(
                tree,
                store,
                (&prepared.module, &prepared.themes),
                plan,
            )?;
            if slot.current_key.is_none() {
                slot.mount.suspend_pool_slot(tree, store);
            }
        }
        self.module = prepared.module;
        self.themes = prepared.themes;
        Ok(())
    }

    /// Applies retained configuration changes produced by controllers during Phase B.
    #[doc(hidden)]
    pub fn flush_admitted_selectors(&mut self, tree: &mut UiTree, store: &mut DataStore) {
        for slot in &mut self.slots {
            if slot.current_key.is_some() && slot.mount.pool_has_pending_projection(tree, store) {
                slot.mount.flush_pool_projections(tree, store);
            }
        }
    }

    fn check_owner(
        &self,
        tree: &UiTree,
        store: &DataStore,
        owner: Owner,
    ) -> Result<(), VirtualRowPoolError> {
        if owner.tree != tree.id()
            || owner.store != store.id()
            || self.owner.is_some_and(|current| current != owner)
        {
            return Err(VirtualRowPoolError::ForeignOwner);
        }
        if tree.kind(owner.container).is_none()
            || (0..self.slots.len())
                .any(|index| !self.slot_is_attached(tree, self.token(index), owner.container))
        {
            return Err(VirtualRowPoolError::Detached);
        }
        for slot in &self.slots {
            slot.mount
                .ensure_mounted(store)
                .map_err(BlueprintError::from)?;
        }
        Ok(())
    }

    fn validate_values(
        &self,
        store: &DataStore,
        slot: &Slot<K>,
        values: &[UiValue],
    ) -> Result<(), VirtualRowPoolError> {
        let paths = &slot.fields;
        if values.len() != paths.len() {
            return Err(VirtualRowPoolError::ValueCount(paths.len()));
        }
        let fields = &self.templates[slot.template].fields;
        for ((&path, value), name) in paths.iter().zip(values).zip(fields) {
            if !slot.mount.accepts_pool_field(store, path, name, value) {
                return Err(VirtualRowPoolError::InvalidValue(name.clone()));
            }
        }
        Ok(())
    }

    /// Projects pending data and semantic changes for the live window as one publication.
    pub fn flush(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
    ) -> Result<(), VirtualRowPoolError> {
        if let Some(owner) = self.owner {
            self.check_owner(tree, store, owner)?;
        }
        if self.live.is_empty() {
            return Ok(());
        }
        let mut store = store.begin_publication();
        self.flush_plans.clear();
        let prepared = self
            .slots
            .iter()
            .enumerate()
            .filter(|(_, slot)| slot.current_key.is_some())
            .try_for_each(|(index, slot)| {
                if !slot.mount.pool_needs_frame_projection(tree, &store) {
                    return Ok(());
                }
                let plan = slot
                    .mount
                    .prepare_pool_update(tree, &mut store, (false, false))?;
                self.flush_plans.push((index, plan));
                Ok::<_, VirtualRowPoolError>(())
            })
            .and_then(|()| {
                store
                    .validate_gpu_reservations()
                    .map_err(|error| BlueprintError::from(error).into())
            });
        if let Err(error) = prepared {
            self.flush_plans.clear();
            store.reject_publication(tree);
            return Err(error);
        }
        let plans = self.flush_plans.drain(..);
        store.start_atomic_publish(
            plans
                .as_slice()
                .iter()
                .flat_map(|(_, plan)| plan.closing_layers())
                .copied(),
        );
        for (index, plan) in plans {
            if let Err(error) = self.slots[index]
                .mount
                .publish_pool_slot(tree, &mut store, plan)
            {
                store.reject_publication(tree);
                return Err(error);
            }
        }
        if let Some(owner) = self.owner {
            store.settle_focus_requests(tree, Some(tree.interaction_root(owner.container)));
        }
        store.finish_publication(tree);
        drop(store);
        tree.flush_observer_invalidations();
        Ok(())
    }

    /// Removes retained rows and releases the paths owned by this pool.
    pub fn unmount(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
    ) -> Result<(), VirtualRowPoolError> {
        if self
            .owner
            .is_some_and(|owner| owner.tree != tree.id() || owner.store != store.id())
        {
            return Err(VirtualRowPoolError::ForeignOwner);
        }
        for mut slot in self.slots.drain(..) {
            slot.mount.unmount(tree, store);
        }
        self.owner = None;
        self.roots.clear();
        self.live.clear();
        self.id = next_id();
        Ok(())
    }

    fn token(&self, index: usize) -> SlotToken {
        let slot = &self.slots[index];
        SlotToken {
            slot: SlotId {
                pool: self.id,
                index,
            },
            generation: slot.epoch,
            tree: slot.mount.tree_id(),
            root: slot.mount.root(),
        }
    }

    fn slot_is_attached(&self, tree: &UiTree, token: SlotToken, container: NodeId) -> bool {
        token.occupant().is_live_in(tree)
            && tree.parent(token.root) == Some(container)
            && tree
                .kind(self.slots[token.slot.index].mount.presenting_surface())
                .is_some()
    }

    fn guarded_slot(&self, tree: &UiTree, store: &DataStore, token: SlotToken) -> Option<&Slot<K>> {
        if !self.accepts_slot_token_in(tree, token) {
            return None;
        }
        let slot = &self.slots[token.slot.index];
        slot.mount.ensure_mounted(store).ok()?;
        Some(slot)
    }
}

fn reserve_row_themes(tree: &mut UiTree, count: usize) -> Result<(), VirtualRowPoolError> {
    if count != 0 && !tree.reserve_theme_scope_replacement(count, |_| false) {
        return Err(invalid(SourceSpan::default(), "row theme scope capacity exceeded").into());
    }
    Ok(())
}

fn preflight_row_overlays(
    tree: &mut UiTree,
    store: &mut DataStore,
    container: NodeId,
    demand: usize,
    retiring: impl Iterator<Item = NodeId> + Clone,
) -> Result<(), VirtualRowPoolError> {
    if demand == 0 {
        return Ok(());
    }
    let mut lineage = successors(Some(container), |&node| tree.parent(node));
    let scopes = tree.scope_tree();
    let mount = lineage
        .clone()
        .find(|&node| scopes.scope_for(node, ScopeKind::Mount).is_some())
        .or_else(|| {
            let routed_root = lineage.find(|&node| tree.layers().is_layer_root(node))?;
            scopes.presentation_scope(routed_root)?.mount_scope
        });
    let Some(mount) = mount else {
        return Ok(());
    };
    if !tree.interaction_mount_live(container) {
        return Err(TreeError::MountRetired.into());
    }
    let released = tree
        .layers()
        .paint_order()
        .filter(|layer| {
            tree.scope_tree()
                .presentation_scope(layer.root)
                .and_then(|scope| scope.mount_scope)
                == Some(mount)
                && retiring.clone().any(|root| {
                    successors(Some(layer.root), |&node| tree.parent(node)).any(|node| node == root)
                })
        })
        .count();
    let growth = demand.saturating_sub(released);
    if growth != 0 {
        store.admit_row_overlay_growth((tree.id(), mount), growth, |total| {
            tree.defer_observer_invalidations(|tree| {
                probe_row_overlay_quota(tree, container, total)
            })
        })?;
    }
    Ok(())
}

fn probe_row_overlay_quota(
    tree: &mut UiTree,
    container: NodeId,
    demand: usize,
) -> Result<(), TreeError> {
    let surface = tree.interaction_root(container);
    let mut reserved = SmallVec::<[NodeId; 4]>::new();
    let result = (|| {
        for _ in 0..demand {
            let probe = tree.spawn_child(
                container,
                NodeKind::Box,
                NodeStyle::default().with(|style| {
                    style.display_mode = fret_core::layout::DisplayMode::None;
                    style.pointer_filter = fret_core::PointerFilter::IgnoreTree;
                }),
            )?;
            reserved.push(probe);
            tree.open_layer(
                surface,
                Layer::new(probe, LayerKind::Persistent).with(|layer| {
                    layer.occlude = false;
                }),
            )?;
        }
        Ok(())
    })();
    for probe in reserved.into_iter().rev() {
        let _ = tree.remove_subtree(probe);
    }
    result
}

fn presenting_surface(tree: &UiTree, container: NodeId) -> NodeId {
    let mut surface = container;
    for node in successors(Some(container), |&id| tree.parent(id)) {
        if let Some(root) = tree.layer_surface(node) {
            return root;
        }
        surface = node;
    }
    surface
}

fn write_fields(store: &mut DataStore, fields: &[PathId], values: &[UiValue]) -> bool {
    let mut changed = false;
    for (&path, value) in fields.iter().zip(values) {
        changed |= store.set(path, value.clone());
    }
    changed
}

impl<K> Slot<K> {
    fn owns_path(&self, path: PathId) -> bool {
        self.defaults
            .binary_search_by_key(&path.0, |(owned, _)| owned.0)
            .is_ok()
    }

    fn write(&self, store: &mut DataStore, values: &[UiValue]) {
        for (path, default) in &self.defaults {
            let value = self
                .fields
                .iter()
                .zip(values)
                .rev()
                .find_map(|(field, value)| (field == path).then_some(value));
            if let Some(value) = value {
                let _ = store.set(*path, value.clone());
            } else {
                store.restore_pooled_default(*path, default.clone());
            }
        }
    }
}

fn set_visible(tree: &mut UiTree, root: NodeId, visible: bool) -> Result<(), TreeError> {
    tree.node_mut(root)?.edit_style(|style| {
        style.display = if visible {
            Display::Flex
        } else {
            Display::None
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::patch::test_support::{BlueprintFixture, annotation, node, prop, state, template};
    use crate::{DataSnapshot, PathOrigin};
    use fret_core::{
        ActionId, ChangeReason, ChangeSource, CoreEditProposal, EditMode, EditPhase, EventKind,
        FrameDiagnosticRecord, FrameDiagnosticSink, FrameStage, NodeKind, NodeStyle, SeatId,
        TransactionId, WriterAuthority,
    };
    use std::sync::Mutex;

    #[derive(Default)]
    struct Diagnostics(Mutex<Vec<FrameDiagnosticRecord>>);

    impl FrameDiagnosticSink for Diagnostics {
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

    #[cfg(feature = "source")]
    #[test]
    fn staged_windows_share_the_parent_overlay_quota() {
        let module = crate::parse_blueprint(
            r#"@fret(1)
component Row() {
    col {
        frame &panel @portal_host(modal: .local, space: .local, clip: .panel)
        text("layer") @portal(to: &panel)
    }
}
"#,
        )
        .unwrap()
        .compile(&[])
        .unwrap();
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let parent = tree.spawn(NodeKind::Box, NodeStyle::default());
        let [first, second] = std::array::from_fn(|_| {
            tree.spawn_child(parent, NodeKind::Box, NodeStyle::default())
                .unwrap()
        });
        let lifetime = Arc::new(());
        tree.set_mount_interaction_limits(parent, Arc::downgrade(&lifetime), 1, 0)
            .unwrap();
        let first_pool = VirtualRowPool::new(Arc::clone(&module), "Row", 1, [] as [&str; 0]);
        let mut second_pool = VirtualRowPool::new(module, "Row", 1, [] as [&str; 0]);
        let mut publication = store.begin_publication();
        let plan = first_pool
            .prepare_window(&mut tree, &mut publication, first, [(1, &[][..])], false)
            .unwrap();
        assert!(matches!(
            second_pool.prepare_window(&mut tree, &mut publication, second, [(2, &[][..])], false),
            Err(VirtualRowPoolError::Tree(TreeError::MountOverlayLimit(1)))
        ));
        drop(plan);
        publication.reject_publication(&mut tree);
        drop(publication);
        assert_eq!(tree.len(), 3);
        assert!(tree.layers().paint_order().next().is_none());
        second_pool
            .reconcile(&mut tree, &mut store, second, [(2, &[][..])])
            .unwrap();
        assert_eq!(tree.layers().paint_order().count(), 1);
    }

    #[test]
    fn invalid_window_cannot_grow_the_pool_or_claim_ownership() {
        let fixture = BlueprintFixture::default();
        let row = template(
            "Row",
            [
                state("name", "string", "default"),
                node("text", [fixture.read("value", "name")], []),
            ],
        );
        let program = fixture.finish([row]).compile(&[]).unwrap();
        let mut pool = VirtualRowPool::new(program, "Row", 2, ["name"]);
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let first = tree.spawn(NodeKind::Box, NodeStyle::default());
        let second = tree.spawn(NodeKind::Box, NodeStyle::default());
        let valid = ["one".into()];
        let invalid = [UiValue::I64(2)];

        assert!(matches!(
            pool.reconcile(
                &mut tree,
                &mut store,
                first,
                [(1, valid.as_slice()), (2, invalid.as_slice())],
            ),
            Err(VirtualRowPoolError::InvalidValue(field)) if field == "name"
        ));
        assert_eq!(tree.len(), 2);
        assert_eq!(pool.resident_slots(), 0);
        assert!(tree.children(first).is_empty());
        pool.reconcile(&mut tree, &mut store, second, [(1, valid.as_slice())])
            .unwrap();

        let token = pool.slot_token(&1).unwrap();
        let path = pool.row_path(&1, "name").unwrap();
        assert!(matches!(
            pool.reconcile(
                &mut tree,
                &mut store,
                second,
                [(2, valid.as_slice()), (3, invalid.as_slice())],
            ),
            Err(VirtualRowPoolError::InvalidValue(_))
        ));
        assert_eq!(pool.resident_slots(), 1);
        assert_eq!(tree.children(second), [token.occupant().node]);
        assert!(pool.accepts_slot_token_in(&tree, token));
        assert_eq!(store.get(path), Some(&valid[0]));
    }

    #[test]
    fn authoritative_refresh_keeps_the_occupant_and_other_locals() {
        use fret_core::InputEvent;

        let fixture = BlueprintFixture::default();
        let row = template(
            "Row",
            [
                state("title", "string", ""),
                state("count", "int", 0),
                state("draft", "string", ""),
                node("text", [fixture.read("value", "title")], []),
                node(
                    "text_input",
                    [annotation(
                        fixture.write("bind:value", "draft", fixture.path("draft")),
                        "enter",
                    )],
                    [],
                ),
            ],
        );
        let program = fixture.finish([row]).compile(&[]).unwrap();
        let mut pool = VirtualRowPool::new(program, "Row", 1, ["title", "count"]);
        let mut store = DataStore::new();
        let mut tree = UiTree::new();
        let container = tree.spawn(NodeKind::Box, NodeStyle::default());
        pool.reconcile(
            &mut tree,
            &mut store,
            container,
            [(1, &["old".into(), 1.into()][..])],
        )
        .unwrap();
        let token = pool.slot_token(&1).unwrap();
        let root = token.occupant().node;
        let [label, editor]: [_; 2] = tree.children(root).try_into().unwrap();
        let draft = pool
            .row_mount(&1)
            .unwrap()
            .write_binding(editor, "value")
            .unwrap()
            .path;
        assert!(pool.set_guarded(&tree, &mut store, token, draft, "draft".into()));
        pool.flush(&mut tree, &mut store).unwrap();
        tree.set_focus(Some(editor));
        let _ = tree.dispatch(
            container,
            InputEvent::TextCommit(" local".into()),
            Default::default(),
        );
        assert_eq!(tree.text_edit(editor).unwrap().draft(), "draft local");

        assert!(matches!(
            pool.refresh_guarded(&tree, &mut store, token, &["invalid".into(), false.into()]),
            Err(VirtualRowPoolError::InvalidValue(field)) if field == "count"
        ));
        assert_eq!(
            store.get(pool.row_path(&1, "title").unwrap()),
            Some(&"old".into())
        );
        assert!(
            pool.refresh_guarded(&tree, &mut store, token, &["new".into(), 2.into()])
                .unwrap()
        );
        pool.reconcile_authoritative(
            &mut tree,
            &mut store,
            container,
            [(1, &["newest".into(), 3.into()][..])],
        )
        .unwrap();
        assert_eq!(store.get(draft), Some(&"draft".into()));
        assert_eq!(tree.text_edit(editor).unwrap().draft(), "draft local");
        assert_eq!(tree.focused(), Some(editor));
        assert_eq!(tree.kind(label), Some(&NodeKind::Text("newest".into())));
        assert_eq!(pool.slot_token(&1), Some(token));
        assert!(pool.accepts_slot_token_in(&tree, token));

        tree.detach_subtree(root).unwrap();
        assert!(!pool.set_guarded(&tree, &mut store, token, draft, "detached".into()));
        tree.append_child(container, root).unwrap();
        tree.retire_occupant(root).unwrap();
        assert!(!pool.set_guarded(&tree, &mut store, token, draft, "retired".into()));
        assert!(
            !pool
                .refresh_guarded(&tree, &mut store, token, &["stale".into(), 4.into()])
                .unwrap()
        );
        assert_eq!(store.get(draft), Some(&"draft".into()));
        assert_eq!(
            store.get(pool.row_path(&1, "title").unwrap()),
            Some(&"newest".into())
        );
    }

    #[test]
    fn guarded_operations_reject_a_removed_presenting_surface() {
        let fixture = BlueprintFixture::default();
        let row = template(
            "Row",
            [
                state("title", "string", ""),
                node("text", [fixture.read("value", "title")], []),
            ],
        );
        let program = fixture.finish([row]).compile(&[]).unwrap();
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let surface = tree.spawn(NodeKind::Box, NodeStyle::default());
        let container = tree.spawn(NodeKind::Box, NodeStyle::default());
        tree.append_child(surface, container).unwrap();
        let mut pool =
            VirtualRowPool::new(program, "Row", 1, ["title"]).with_presenting_surface(surface);
        pool.reconcile(&mut tree, &mut store, container, [(1, &["old".into()][..])])
            .unwrap();
        let token = pool.slot_token(&1).unwrap();
        let path = pool.row_path(&1, "title").unwrap();
        assert!(pool.accepts_slot_token_in(&tree, token));

        tree.detach_subtree(container).unwrap();
        assert!(tree.remove_subtree(surface));
        assert!(token.occupant().is_live_in(&tree));
        assert_eq!(tree.parent(token.root), Some(container));
        assert!(!pool.accepts_slot_token_in(&tree, token));
        assert!(!pool.set_guarded(&tree, &mut store, token, path, "late write".into()));
        assert!(
            !pool
                .refresh_guarded(&tree, &mut store, token, &["late refresh".into()])
                .unwrap()
        );
        assert_eq!(store.get(path), Some(&"old".into()));
    }

    #[test]
    fn presentation_reload_updates_resident_slots_and_preserves_row_credentials() {
        let compile = |opacity: f64, extra_node: bool| {
            let fixture = BlueprintFixture::default();
            let mut children = vec![
                state("title", "string", ""),
                node(
                    "text",
                    [prop("opacity", opacity), fixture.read("value", "title")],
                    [],
                ),
            ];
            if extra_node {
                children.insert(0, node("button", [], []));
            }
            fixture
                .finish([template("Row", children)])
                .compile(&[])
                .unwrap()
        };
        let mut pool = VirtualRowPool::new(compile(0.5, false), "Row", 2, ["title"]);
        let mut store = DataStore::new();
        let mut tree = UiTree::new();
        let container = tree.spawn(NodeKind::Box, NodeStyle::default());
        pool.reconcile(
            &mut tree,
            &mut store,
            container,
            [(1, &["one".into()][..]), (2, &["two".into()][..])],
        )
        .unwrap();
        let tokens = [pool.slot_token(&1).unwrap(), pool.slot_token(&2).unwrap()];
        let paths = [
            pool.row_path(&1, "title").unwrap(),
            pool.row_path(&2, "title").unwrap(),
        ];
        let labels = tokens.map(|token| tree.children(token.occupant().node)[0]);

        pool.reload_module(&mut tree, &mut store, compile(0.25, false))
            .unwrap();
        let incompatible = compile(0.75, true);
        assert!(matches!(
            pool.reload_module(&mut tree, &mut store, incompatible),
            Err(VirtualRowPoolError::IncompatibleTemplate)
        ));
        for (index, ((token, path), label)) in tokens.into_iter().zip(paths).zip(labels).enumerate()
        {
            let key = index + 1;
            assert_eq!(pool.slot_token(&key), Some(token));
            assert!(pool.accepts_slot_token_in(&tree, token));
            assert_eq!(pool.row_path(&key, "title"), Some(path));
            assert_eq!(tree.children(token.occupant().node), [label]);
            assert_eq!(tree.style(label).unwrap().opacity, 0.25);
        }
    }

    #[test]
    fn a_recycled_row_reinstalls_unchanged_focus_policies_for_the_new_occupant() {
        use fret_core::{ScopeKind, behaviors::NavTrap};

        let program = BlueprintFixture::default()
            .finish([template(
                "Row",
                [node(
                    "box",
                    [
                        prop("focus-scope", "trap"),
                        prop("trap-pointer", true),
                        prop("nav-trap", "vertical"),
                    ],
                    [node("button", [], [])],
                )],
            )])
            .compile(&[])
            .unwrap();
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let container = tree.spawn(NodeKind::Box, NodeStyle::default());
        let mut pool = VirtualRowPool::new(program, "Row", 1, std::iter::empty::<&str>());
        let mut previous = None;
        for key in [Some("A"), None, Some("B"), Some("A")] {
            pool.reconcile(
                &mut tree,
                &mut store,
                container,
                key.map(|key| (key, [].as_slice())),
            )
            .unwrap();
            if let Some((_, old_scope)) = previous {
                assert!(tree.scope_record(old_scope).is_none());
            }
            let Some(key) = key else { continue };
            let token = pool.slot_token(&key).unwrap();
            let row = tree.children(token.root)[0];
            let button = tree.children(row)[0];
            let scope = tree
                .scope_tree()
                .scope_for(row, ScopeKind::FocusScope)
                .unwrap();
            let record = tree.scope_record(scope).unwrap();
            if let Some((slot, old_scope)) = previous {
                assert_eq!(row, slot);
                assert_ne!(scope, old_scope);
            }
            assert_eq!(record.occupant, tree.occupant_epoch(row).unwrap());
            assert_eq!(tree.navigation_scope(button), row);
            assert!(record.active);
            assert!(record.policy.traps_tab);
            assert!(record.policy.pointer);
            assert_eq!(record.policy.dir_nav, NavTrap::VERTICAL);
            previous = Some((row, scope));
        }
    }

    #[test]
    fn recycled_slot_rotates_its_occupant_and_semantic_identity_once() {
        let program = BlueprintFixture::default()
            .finish([template("Row", [node("text", [prop("value", "row")], [])])])
            .compile(&[])
            .unwrap();
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let diagnostics = Arc::new(Diagnostics::default());
        tree.set_diagnostic_sink(Some(diagnostics.clone()));
        let container = tree.spawn(NodeKind::Box, NodeStyle::default());
        let mut pool = VirtualRowPool::new(program, "Row", 1, std::iter::empty::<&str>());
        let mut tokens = Vec::new();
        let mut identities = Vec::new();
        for key in ["A", "B", "A"] {
            pool.reconcile(&mut tree, &mut store, container, [(key, [].as_slice())])
                .unwrap();
            let token = pool.slot_token(&key).unwrap();
            assert!(pool.accepts_slot_token_in(&tree, token));
            for &previous in &tokens {
                assert!(!pool.accepts_slot_token_in(&tree, previous));
                assert!(previous.generation < token.generation);
            }
            tokens.push(token);
            identities.push(tree.semantics_id(token.root));
        }
        assert!(
            tokens
                .iter()
                .all(|token| token.slot == tokens[0].slot && token.root == tokens[0].root)
        );
        assert_eq!(identities.into_iter().collect::<FxHashSet<_>>().len(), 3);
        tree.flush_diagnostics(1, FrameStage::Publication);
        let records = diagnostics.0.lock().unwrap();
        let rotations: Vec<_> = records
            .iter()
            .filter_map(|record| match *record {
                FrameDiagnosticRecord::OccupantRetired {
                    node,
                    old_epoch,
                    new_epoch,
                } if node == tokens[0].root => Some((old_epoch, new_epoch)),
                _ => None,
            })
            .collect();
        assert_eq!(
            rotations,
            [
                (tokens[0].generation, tokens[1].generation),
                (tokens[1].generation, tokens[2].generation)
            ]
        );
        drop(records);
        pool.unmount(&mut tree, &mut store).unwrap();
        assert!(!pool.accepts_slot_token(tokens[2]));
    }

    fn row_template(field: &str, kind: &str, default: UiValue) -> Arc<CompiledModule> {
        BlueprintFixture::default()
            .finish([template(
                "Row",
                [
                    state(field, kind, default),
                    node("box", [prop("key", "row")], []),
                ],
            )])
            .compile(&[])
            .unwrap()
    }

    #[test]
    fn row_pool_preserves_survivors_and_revokes_deferred_work_when_reusing_a_slot() {
        let fixture = BlueprintFixture::default();
        let draft = fixture.write("bind:value", "draft", fixture.path("draft"));
        let module = fixture
            .finish([template(
                "Row",
                [
                    state("label", "string", ""),
                    state("draft", "string", "initial"),
                    node("text_input", [draft], []),
                ],
            )])
            .compile(&[])
            .unwrap();
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let container = tree.spawn(NodeKind::Box, Default::default());
        let mut pool = VirtualRowPool::new(module, "Row", 2, ["label"]);
        let [alpha, bravo, charlie] =
            ["Alpha", "Bravo", "Charlie"].map(|label| [UiValue::from(label)]);
        pool.reconcile(
            &mut tree,
            &mut store,
            container,
            [(1, &alpha[..]), (2, &bravo[..])],
        )
        .unwrap();
        let first = pool.row_mount(&1).unwrap();
        let first_root = first.root();
        let first_node = tree.children(first_root)[0];
        let first_label = pool.row_path(&1, "label").unwrap();
        let draft = first.write_binding(first_node, "value").unwrap().path;
        let second_root = pool.row_mount(&2).unwrap().root();
        let first_token = pool.slot_token(&1).unwrap();
        let second_token = pool.slot_token(&2).unwrap();
        assert!(pool.set_guarded(&tree, &mut store, first_token, draft, "Edited".into()));
        assert_eq!(store.get(draft), Some(&"Edited".into()));

        tree.emit_path_edit(
            first_node,
            first_label,
            EditMode::Absolute("Late".into()),
            EditPhase::Commit,
            ChangeSource::Programmatic,
        );
        let edit = tree.drain_actions().next().unwrap();
        let deferred = pool.guard_action(&tree, &store, edit.clone()).unwrap();
        assert!(
            pool.validate_action(&tree, pool.guard_action(&tree, &store, edit).unwrap())
                .is_some()
        );

        let bad_label = [UiValue::Bool(false)];
        assert!(matches!(
            pool.reconcile_authoritative(
                &mut tree,
                &mut store,
                container,
                [(2, &charlie[..]), (1, &bad_label[..])]
            ),
            Err(VirtualRowPoolError::InvalidValue(_))
        ));
        assert_eq!(tree.children(container), [first_root, second_root]);
        assert_eq!(
            store.get(pool.row_path(&2, "label").unwrap()),
            Some(&bravo[0])
        );
        assert_eq!(store.get(draft), Some(&"Edited".into()));
        assert!(pool.accepts_slot_token_in(&tree, first_token));

        pool.reconcile_authoritative(
            &mut tree,
            &mut store,
            container,
            [(2, &bravo[..]), (1, &charlie[..])],
        )
        .unwrap();
        assert_eq!(tree.children(container), [second_root, first_root]);
        assert_eq!(store.get(first_label), Some(&charlie[0]));
        assert_eq!(store.get(draft), Some(&"Edited".into()));
        assert!(pool.accepts_slot_token_in(&tree, first_token));

        let occupant = tree.occupant_id(first_node).unwrap();
        let host_path = store.path("host.value");
        assert!(store.set(host_path, 4.0.into()));
        let tx = TransactionId::allocate();
        let surface = tree.surface_origin(container);
        let queue = |tree: &mut UiTree, tx, phase, delta, began_session| {
            let mut proposal = CoreEditProposal::relative(
                tx,
                phase,
                delta,
                ChangeReason::Drag,
                SeatId::PRIMARY,
                surface,
            )
            .with_occupant(occupant);
            proposal.writer = Some(WriterAuthority::HostPath(host_path));
            assert!(tree.queue_path_proposal(
                occupant,
                host_path,
                None,
                ChangeSource::Mouse,
                proposal,
                began_session,
            ));
        };
        queue(&mut tree, tx, EditPhase::Begin, 0.0, false);
        let published = store.publish_frame(&mut tree, []).unwrap();
        let [begin] = published.actions.as_slice() else {
            panic!("expected one Begin: {published:?}");
        };
        assert_eq!(begin.edit_phase(), Some(EditPhase::Begin));
        assert_eq!(begin.occupant, Some(occupant));
        assert_eq!(begin.writer, Some(WriterAuthority::HostPath(host_path)));

        queue(&mut tree, tx, EditPhase::Commit, 1.0, true);
        queue(
            &mut tree,
            TransactionId::allocate(),
            EditPhase::Commit,
            2.0,
            false,
        );
        tree.set_click_action(first_node, Some(ActionId(1)));
        assert!(tree.trigger(first_node, &EventKind::Click, ChangeSource::Mouse));
        assert_eq!(tree.pending_actions().len(), 3);

        pool.reconcile(
            &mut tree,
            &mut store,
            container,
            [(2, &bravo[..]), (3, &alpha[..])],
        )
        .unwrap();
        let published = store.publish_frame(&mut tree, []).unwrap();
        let [cancel] = published.actions.as_slice() else {
            panic!("expected one Cancel: {published:?}");
        };
        assert!(matches!(cancel.action,
            UiAction::SetPath { source, path, tx: actual, phase: EditPhase::Cancel, mode: EditMode::RelativeDelta(delta), .. }
            if (source, path, actual, delta) == (first_node, host_path, tx, 0.0)
        ));
        assert_eq!(cancel.occupant, Some(occupant));
        assert_eq!(cancel.writer, Some(WriterAuthority::HostPath(host_path)));
        assert!(cancel.is_deliverable_in(&tree));
        assert!(!occupant.is_live_in(&tree));
        assert_eq!(store.get(host_path), Some(&4.0.into()));
        assert!(
            store
                .publish_frame(&mut tree, [])
                .unwrap()
                .actions
                .is_empty()
        );
        assert_eq!(pool.resident_slots(), 2);
        assert_eq!(pool.row_mount(&3).unwrap().root(), first_root);
        assert_eq!(tree.children(first_root), [first_node]);
        assert_eq!(pool.row_path(&3, "label"), Some(first_label));
        assert_eq!(store.get(first_label), Some(&alpha[0]));
        assert_eq!(store.get(draft), Some(&"initial".into()));
        assert!(pool.accepts_slot_token_in(&tree, second_token));
        assert!(!pool.accepts_slot_token_in(&tree, first_token));
        assert!(!pool.set_guarded(&tree, &mut store, first_token, first_label, "Late".into()));
        assert!(pool.validate_action(&tree, deferred).is_none());
        let recycled = pool.slot_token(&3).unwrap();
        pool.reconcile(&mut tree, &mut store, container, [(2, &bravo[..])])
            .unwrap();
        assert!(!pool.accepts_slot_token_in(&tree, recycled));
        assert_eq!(pool.resident_slots(), 2);
        pool.unmount(&mut tree, &mut store).unwrap();
        assert!(tree.children(container).is_empty());
    }

    #[test]
    fn pooled_row_recycling_revokes_the_old_occupant() {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let root = tree.spawn(NodeKind::Box, NodeStyle::default());
        let module = row_template("selected", "bool", false.into());
        let mut pool = VirtualRowPool::new(module, "Row", 1, ["selected"]);
        pool.reconcile(&mut tree, &mut store, root, [("old", &[true.into()][..])])
            .unwrap();
        let old = pool.slot_token(&"old").unwrap();
        let path = pool.row_path(&"old", "selected").unwrap();
        assert_eq!(store.get(path), Some(&true.into()));
        pool.reconcile(&mut tree, &mut store, root, [("new", &[false.into()][..])])
            .unwrap();
        let new = pool.slot_token(&"new").unwrap();
        assert_eq!(old.occupant().node, new.occupant().node);
        assert!(!pool.accepts_slot_token_in(&tree, old));
        assert!(pool.accepts_slot_token_in(&tree, new));
        assert_eq!(pool.row_path(&"new", "selected"), Some(path));
        assert_eq!(store.get(path), Some(&false.into()));
        pool.reconcile(&mut tree, &mut store, root, std::iter::empty())
            .unwrap();
        assert!(!pool.accepts_slot_token_in(&tree, new));
    }

    #[test]
    fn invalid_first_row_leaves_no_resident_slot() {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let root = tree.spawn(NodeKind::Box, NodeStyle::default());
        let mut pool = VirtualRowPool::new(
            row_template("selected", "bool", true.into()),
            "Row",
            1,
            ["selected"],
        );
        assert!(matches!(
            pool.reconcile(&mut tree, &mut store, root, [("bad", &["invalid".into()][..])]),
            Err(VirtualRowPoolError::InvalidValue(field)) if field == "selected"
        ));
        assert_eq!(pool.resident_slots(), 0);
        assert!(tree.children(root).is_empty());
        pool.reconcile(
            &mut tree,
            &mut store,
            root,
            [("valid", &[false.into()][..])],
        )
        .unwrap();
        let path = pool.row_path(&"valid", "selected").unwrap();
        assert_eq!(store.get(path), Some(&false.into()));
    }

    #[test]
    fn recycled_row_sources_are_excluded_from_capture_and_hydration() {
        let module = row_template("title", "string", "".into());
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let root = tree.spawn(NodeKind::Box, NodeStyle::default());
        let mut pool = VirtualRowPool::new(module, "Row", 1, ["title"]);
        pool.reconcile(
            &mut tree,
            &mut store,
            root,
            [("first", &["old row".into()][..])],
        )
        .unwrap();
        let path = pool.row_path(&"first", "title").unwrap();
        assert_eq!(store.get(path), Some(&"old row".into()));
        let captured = store.snapshot();
        let mut incoming = DataStore::new();
        let saved = incoming.path_with_origin(store.resolve_path(path).unwrap(), PathOrigin::Local);
        assert!(incoming.set(saved, "saved under the same name".into()));

        pool.reconcile(
            &mut tree,
            &mut store,
            root,
            [("second", &["new row".into()][..])],
        )
        .unwrap();
        assert_eq!(pool.row_path(&"second", "title"), Some(path));
        assert_eq!(store.hydrate(&incoming.snapshot()), 0);
        assert_eq!(store.get(path), Some(&"new row".into()));
        assert_eq!(captured, DataSnapshot::default());
    }
}
