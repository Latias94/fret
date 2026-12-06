use std::{hash::Hash, iter::successors, sync::Arc};

use fret_core::{
    NodeId, OccupantEpoch, OccupantId, TreeError, TreeId, UiAction, UiTree,
    input::SurfaceOrigin,
    layout::{Display, FlexDirection, RootSizing},
};
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;
use smol_str::SmolStr;
use thiserror::Error;

use super::virtual_adapter::{
    VirtualAdapterError, VirtualItemKey, VirtualOccupancy, VirtualRowLease, VirtualWindowItem,
};
use super::{CompiledModule, EnvironmentScope, MountOptions, MountedBlueprint, ThemeStack};
use crate::{
    BlueprintError, DataStore, PathId, UiValue,
    expr::PathAccess,
    store::{StoreId, next_id},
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

    pub fn field(&self) -> &str {
        &self.field
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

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
    pub fn key(&self) -> &VirtualItemKey {
        &self.key
    }

    pub fn source(&self) -> &VirtualFieldSource {
        &self.source
    }

    pub fn lease(&self) -> VirtualRowLease {
        self.lease
    }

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
    pub slot: SlotId,
    /// The owning tree's occupant epoch for this slot.
    pub generation: OccupantEpoch,
    tree: TreeId,
    root: NodeId,
}

impl SlotToken {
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
pub enum VirtualRowPoolError {
    #[error("row pool belongs to a different tree, store, or container")]
    ForeignOwner,
    #[error("a resident row mount was removed or detached")]
    Detached,
    #[error("row window exceeds the pool's capacity of {0}")]
    Capacity(usize),
    #[error("row window contains a duplicate key")]
    DuplicateKey,
    #[error("row window requires {0} values per row")]
    ValueCount(usize),
    #[error("`{0}` must name a writable local row field")]
    UnknownField(SmolStr),
    #[error("invalid value for row field `{0}`")]
    InvalidValue(SmolStr),
    #[error("a pooled row template must have a fixed structure")]
    DynamicTemplate,
    #[error(transparent)]
    Blueprint(#[from] BlueprintError),
    #[error(transparent)]
    Tree(#[from] TreeError),
}

#[derive(Debug)]
struct Slot<K> {
    mount: MountedBlueprint,
    current_key: Option<K>,
    epoch: OccupantEpoch,
    fields: Box<[PathId]>,
    defaults: Box<[(PathId, UiValue)]>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Owner {
    tree: TreeId,
    store: StoreId,
    container: NodeId,
}

/// Retains a bounded window of template mounts for one container and store.
/// Row data uses fixed local paths. Use property bindings to vary presentation without
/// changing the template's topology. Call [`Self::unmount`] before discarding the pool.
#[derive(Debug)]
pub struct VirtualRowPool<K> {
    id: u64,
    module: Arc<CompiledModule>,
    template: SmolStr,
    fields: Box<[SmolStr]>,
    capacity: usize,
    axis: FlexDirection,
    surface: Option<NodeId>,
    themes: ThemeStack,
    owner: Option<Owner>,
    slots: Vec<Slot<K>>,
    live: FxHashMap<K, usize>,
    roots: FxHashMap<NodeId, usize>,
}

impl<K: Clone + Eq + Hash> VirtualRowPool<K> {
    pub fn new(
        module: Arc<CompiledModule>,
        template: impl Into<SmolStr>,
        capacity: usize,
        fields: impl IntoIterator<Item = impl Into<SmolStr>>,
    ) -> Self {
        Self {
            id: next_id(),
            module,
            template: template.into(),
            fields: fields.into_iter().map(Into::into).collect(),
            capacity,
            axis: FlexDirection::Column,
            surface: None,
            themes: ThemeStack::new(),
            owner: None,
            slots: Vec::new(),
            live: FxHashMap::default(),
            roots: FxHashMap::default(),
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
        if self.themes != themes {
            for slot in &mut self.slots {
                slot.mount.set_themes(tree, store, themes.iter().cloned())?;
            }
            self.themes = themes;
        }
        Ok(())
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

    pub fn row_mount(&self, key: &K) -> Option<&MountedBlueprint> {
        Some(&self.slots[*self.live.get(key)?].mount)
    }

    /// Resolves one of the row fields supplied at construction.
    pub fn row_path(&self, key: &K, name: &str) -> Option<PathId> {
        let field = self.fields.iter().position(|field| field == name)?;
        Some(self.row_field_paths(key)?[field])
    }

    /// Returns a live row's field paths in the order passed to [`Self::new`].
    pub fn row_field_paths(&self, key: &K) -> Option<&[PathId]> {
        Some(&self.slots[*self.live.get(key)?].fields)
    }

    pub fn slot_token(&self, key: &K) -> Option<SlotToken> {
        Some(self.token(*self.live.get(key)?))
    }

    pub fn accepts_slot_token(&self, token: SlotToken) -> bool {
        token.slot.pool == self.id
            && self.slots.get(token.slot.index).is_some_and(|slot| {
                slot.current_key.is_some() && self.token(token.slot.index) == token
            })
    }

    /// Also checks liveness when the caller can borrow the owning tree.
    pub fn accepts_slot_token_in(&self, tree: &UiTree, token: SlotToken) -> bool {
        self.accepts_slot_token(token)
            && token.occupant().is_live_in(tree)
            && self
                .owner
                .is_some_and(|owner| tree.parent(token.root) == Some(owner.container))
    }

    /// Writes an owned row-local source if the slot still represents the captured row.
    /// Returns whether the value changed. Flush the pool to project the value into the tree.
    #[must_use]
    pub fn set_guarded(
        &self,
        store: &mut DataStore,
        token: SlotToken,
        path: PathId,
        value: UiValue,
    ) -> bool {
        self.owner.is_some_and(|owner| owner.store == store.id())
            && self.accepts_slot_token(token)
            && self.slots[token.slot.index].owns_path(store.row_source_path(path))
            && store.is_writable(path)
            && store.set(path, value)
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
                .all(|&token| self.accepts_slot_token_in(tree, token)))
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
        let owner = Owner {
            tree: tree.id(),
            store: store.id(),
            container,
        };
        if self.owner.is_some_and(|current| current != owner) {
            return Err(VirtualRowPoolError::ForeignOwner);
        }
        if tree.kind(container).is_none()
            || self
                .slots
                .iter()
                .any(|slot| tree.parent(slot.mount.root()) != Some(container))
        {
            return Err(VirtualRowPoolError::Detached);
        }
        for slot in &self.slots {
            slot.mount
                .ensure_mounted(store)
                .map_err(BlueprintError::from)?;
        }
        let mut window = SmallVec::<[_; 32]>::new();
        for (key, values) in rows {
            if window.len() == self.capacity {
                return Err(VirtualRowPoolError::Capacity(self.capacity));
            }
            if values.len() != self.fields.len() {
                return Err(VirtualRowPoolError::ValueCount(self.fields.len()));
            }
            window.push((key, values));
        }
        let wanted: FxHashSet<_> = window.iter().map(|(key, _)| key).collect();
        if wanted.len() != window.len() {
            return Err(VirtualRowPoolError::DuplicateKey);
        }
        self.owner = Some(owner);
        while self.slots.len() < window.len() {
            self.grow(tree, store, container)?;
        }

        let mut available = SmallVec::<[_; 32]>::new();
        let mut retiring = SmallVec::<[_; 32]>::new();
        for (index, slot) in self.slots.iter().enumerate() {
            if slot
                .current_key
                .as_ref()
                .is_none_or(|key| !wanted.contains(key))
            {
                available.push(index);
                if slot.current_key.is_some() {
                    retiring.push(index);
                }
            }
        }
        let mut available = available.into_iter();
        let mut assignments = SmallVec::<[_; 32]>::new();
        for (key, values) in &window {
            if let Some(&index) = self.live.get(key) {
                assignments.push((index, false));
                continue;
            }
            let index = available.next().ok_or(VirtualRowPoolError::Detached)?;
            for ((&path, value), name) in self.slots[index]
                .fields
                .iter()
                .zip(*values)
                .zip(&self.fields)
            {
                if !store.is_writable(path) || !store.can_set_value(path, value) {
                    return Err(VirtualRowPoolError::InvalidValue(name.clone()));
                }
            }
            assignments.push((index, true));
        }

        for &index in &retiring {
            self.slots[index].mount.unbind_visuals(tree);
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
                .ok_or(VirtualRowPoolError::Detached)?;
            if let Some(key) = slot.current_key.take() {
                self.live.remove(&key);
            }
            slot.mount.record_session_reset(store);
            slot.mount.queue_focus_configuration(store);
        }

        for ((key, values), &(index, rebind)) in window.into_iter().zip(&assignments) {
            if rebind {
                let slot = &mut self.slots[index];
                slot.write(store, values);
                set_visible(tree, slot.mount.root(), true)?;
                slot.mount.bind_visuals(tree);
                self.live.insert(key.clone(), index);
                slot.current_key = Some(key);
            }
        }
        let remaining = available.as_slice();
        for &index in remaining {
            let slot = &self.slots[index];
            slot.write(store, &[]);
            set_visible(tree, slot.mount.root(), false)?;
        }
        let mut ordered = assignments
            .iter()
            .map(|&(index, _)| index)
            .chain(remaining.iter().copied());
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
        tree.reorder_children(container, &order)?;
        self.flush(tree, store)
    }

    /// Projects pending data and semantic changes for the live window.
    pub fn flush(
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
        for slot in self
            .slots
            .iter_mut()
            .filter(|slot| slot.current_key.is_some())
        {
            slot.mount.flush(tree, store)?;
        }
        Ok(())
    }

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

    fn grow(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        container: NodeId,
    ) -> Result<(), VirtualRowPoolError> {
        let surface = self
            .surface
            .or_else(|| {
                successors(Some(container), |&id| tree.parent(id))
                    .find_map(|id| tree.layer_surface(id))
                    .or_else(|| successors(Some(container), |&id| tree.parent(id)).last())
            })
            .ok_or(VirtualRowPoolError::Detached)?;
        let mut mount = self.module.mount(
            tree,
            store,
            &self.template,
            MountOptions {
                environment: EnvironmentScope::Shared(surface),
                track_changes: true,
                ..MountOptions::default()
            },
        )?;
        let prepare = (|| {
            if !self.themes.is_empty() {
                mount.set_themes(tree, store, self.themes.iter().cloned())?;
            }
            let defaults = mount
                .pool_defaults(store)
                .ok_or(VirtualRowPoolError::DynamicTemplate)?;
            let fields: Box<[_]> = self
                .fields
                .iter()
                .map(|name| {
                    mount
                        .local_path(mount.root_instance(), name)
                        .or_else(|| store.find_path(&mount.namespace().qualify(name)))
                        .filter(|path| defaults.iter().any(|(owned, _)| owned == path))
                        .ok_or_else(|| VirtualRowPoolError::UnknownField(name.clone()))
                })
                .collect::<Result<_, _>>()?;
            let root = mount.root();
            tree.set_root_sizing(root, RootSizing::IntrinsicCrossFill { axis: self.axis })?;
            mount.unbind_visuals(tree);
            set_visible(tree, root, false)?;
            tree.append_child(container, root)?;
            Ok::<_, VirtualRowPoolError>((fields, defaults))
        })();
        match prepare {
            Ok((fields, defaults)) => {
                self.roots.insert(mount.root(), self.slots.len());
                self.slots.push(Slot {
                    mount,
                    fields,
                    defaults,
                    current_key: None,
                    epoch: OccupantEpoch::INITIAL,
                });
                Ok(())
            }
            Err(error) => {
                mount.unmount(tree, store);
                Err(error)
            }
        }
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
    use fret_core::{FrameDiagnosticRecord, FrameDiagnosticSink, FrameStage, NodeKind, NodeStyle};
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

    #[test]
    fn a_recycled_row_reinstalls_unchanged_focus_policies_for_the_new_occupant() {
        use fret_core::{ScopeKind, behaviors::NavTrap};

        let program = crate::parse_blueprint(
            r#"@fret(1)
            template Row {
                box {
                    focus-scope: "trap"
                    trap-pointer: true
                    nav-trap: "vertical"
                    button {}
                }
            }"#,
        )
        .unwrap()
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
        let program = crate::parse_blueprint("@fret(1)\ntemplate Row { text { value: \"row\"; } }")
            .unwrap()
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
}
