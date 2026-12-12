//! Fine-grained reactive [`DataStore`] (`ADR-0006`).

mod attribution;
pub(crate) mod bundle_changes;
mod columns;
mod compat;
mod computed;
mod diagnostics;
mod direct;
mod edits;
mod eval;
mod format;
mod gpu;
mod ingress;
mod inputs;
mod journal;
mod mounts;
mod projections;
mod snapshot;
mod subscriptions;
mod types;

#[cfg(test)]
mod tests;

pub use attribution::{WriteAttribution, WriteSource};
pub(crate) use columns::ValueColumns;
pub use diagnostics::{BindingSubscriber, InspectedValue, InspectionWriteError, PathInspection};
pub use ingress::StoreIngressQueue;
pub use snapshot::DataSnapshot;

pub use eval::EvaluationFaultCounts;
pub use subscriptions::{BindingExpr, FlushStats};
pub use types::{StoreError, StoreId};

pub(crate) use eval::{Computed, StagedEvalError, eval_issue};
pub(crate) use journal::{MountNotifications, StagedWrites};
pub(crate) use mounts::{Definitions, DroppedMounts, MountSources};
pub(crate) use projections::{RowWatches, ValueField};
pub(crate) use subscriptions::{BindingEffect, EffectRead, in_closing_layer};
pub(crate) use types::{Extern, LocalKind, MountToken, PathState, next_id};

use edits::{LocalAddress, LocalEdit};
use eval::{ParkedReaders, Topology};
use inputs::{Environment, MountInput, PublishedSurfaceEnvironment, SurfaceRemovals};
use journal::{Journal, MountPublication, PublicationBatch, TouchedPaths};
use mounts::MountRuntime;
use projections::{
    ProjectionUpdates, RowKeyFields, RowLists, RowProjection, ValueLens, edit_row_field,
};
use subscriptions::{Binding, BindingId, Forced, TreeSubscriptions};
use types::decode_extern;

use attribution::{AttributionUndo, Attributions};
use columns::SavedValue;
use computed::{DependentList, RankedWork};
use format::BufferedFormat;
use ingress::Ingress;

use crate::{
    SourceSpan,
    asset::material::{
        MaterialGeneration, MaterialLayoutDigest, MaterialRegistry, MaterialRegistryError,
        MaterialResolution,
    },
    environment::{NAMES as SURFACE_ENV_NAMES, SurfaceEnvironment},
    expr::{
        CompiledExpr as Expr, EvalError, EvalFault, EvalScratch, NodeMetrics, PathAccess,
        VectorChannel,
    },
    frame::{ConfirmationRequest, PublishedAction, SettlementOutcome},
    i18n::Localizer,
    macros::{accessors, data_records},
    patch::{
        GpuAdmissionBudget, MountChanges, PublicationStage, PublishBatchId,
        events::RegisteredEvents, valid_compositing_binding,
    },
    sandbox::{Checked, GpuAdmissionLimits, SandboxLimit, ValidationIssue},
    value::{
        INPUT_DEVICE_PATH, MountId, PathId, PathInterner, PathKey, PathOrigin,
        PathOrigin::{Asset, Host, Local, Token},
        PathPrivacy, REDUCED_MOTION_PATH, UiValue, UiValueCodec, ValueKey, ValueKind, ValueSlots,
        borrow_stored_scalar, borrow_stored_text, computed_values_equal, is_asset_path,
        is_system_token, replace_row_field, row_field, row_key, token_path, unique_row_index,
        value_at, value_is_finite, values_equal,
    },
};
use UiValue::{Bool, I64, Null, Str};
use fret_core::{
    ActionInterner, CoreEditProposal, EditMode, EditPhase, FrameDiagnosticRecord,
    MaterialPaintLease, NodeId, NodeKind, OccupantId, PseudoState, RemovalCursor, SeatId,
    TransactionId, TreeId, UiAction, UiTree, WakeDemand, WakeReason, WriterAuthority,
    behaviors::{OpeningId, PlacementStatus, wake::ScopedWakeLease},
    input::{AuthoredInputRoute, InputRoleBinding},
    layout::Direction,
};
use fret_render::MaterialId;
use rustc_hash::{FxHashMap, FxHashSet};
use slotmap::{SlotMap, SparseSecondaryMap, new_key_type};
use smallvec::SmallVec;
use smol_str::SmolStr;
use std::{
    borrow::Cow,
    collections::{BTreeMap, hash_map::Entry},
    fmt,
    iter::successors,
    mem,
    sync::{
        Arc, Mutex, PoisonError, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};
use thiserror::Error;
#[derive(Default)]
struct StoreState {
    interner: PathInterner,
    actions: ActionInterner,
    values: ValueColumns,
    paths: Vec<PathState>,
    topology: Topology,
    derived_work: RankedWork,
    localizer: Option<Box<dyn Localizer>>,
    environment: Environment,
    projections: FxHashMap<PathId, RowProjection>,
    rows: FxHashMap<PathId, RowLists>,
    channels: FxHashMap<PathId, (PathId, VectorChannel, MountToken)>,
    channel_readers: FxHashMap<PathId, FxHashMap<(VectorChannel, MountToken), PathId>>,
}

/// Host authorization to disclose one derived attribute for a live secret field.
/// Keeping or dropping this credential is the host's publication decision.
#[derive(Debug)]
pub struct SecretFieldAttrGrant {
    editor: OccupantId,
    path: PathId,
    target: OccupantId,
    store: StoreId,
    privacy_generation: u64,
    attribute: SmolStr,
}

pub(crate) struct Publication<'a>(&'a mut DataStore);

/// Dense, interned values and their reactive graph.
pub struct DataStore {
    id: StoreId,
    value_revision: u64,
    pub(crate) bundle_changes: bundle_changes::BundleChanges,
    privacy_generation: u64,
    evaluation_faults: EvaluationFaultCounts,
    materials: MaterialRegistry,
    material_sources: FxHashMap<PathId, (u64, MaterialGeneration)>,
    material_paint_revisions: FxHashMap<TreeId, u64>,
    gpu_device_limits: Option<GpuAdmissionLimits>,
    gpu_surface_limits: FxHashMap<(TreeId, NodeId), GpuAdmissionLimits>,
    state: StoreState,
    trees: FxHashMap<TreeId, TreeSubscriptions>,
    surface_env: BTreeMap<(TreeId, NodeId), PublishedSurfaceEnvironment>,
    surface_removals: FxHashMap<TreeId, SurfaceRemovals>,
    local_edits: FxHashMap<LocalAddress, LocalEdit>,
    value_lenses: FxHashMap<PathId, ValueLens>,
    nested_vector_readers: FxHashMap<PathId, SmallVec<[PathId; 2]>>,
    pub(crate) published_begins: FxHashMap<(TreeId, TransactionId), SmallVec<[PublishedAction; 2]>>,
    pub(crate) confirmation_decisions: Vec<(ConfirmationRequest, bool)>,
    pub(crate) deferred_frame_actions: FxHashMap<TreeId, crate::patch::events::StagedActions>,
    local_receipts: FxHashMap<TreeId, SmallVec<[crate::frame::EditSettlement; 4]>>,
    retiring_projections: FxHashMap<TreeId, FxHashSet<PathId>>,
    pub(crate) events: FxHashMap<(TreeId, NodeId), RegisteredEvents>,
    scratch: EvalScratch,
    formatted: String,
    parked_readers: ParkedReaders,
    projection_work: ProjectionUpdates,
    ingress: Option<Ingress>,
    attributions: Option<Attributions>,
    journal: Option<Journal>,
    touched_path_buffers: Vec<TouchedPaths>,
    publication: Option<MountPublication>,
    batch: Option<PublicationBatch>,
    batch_buffer: PublicationBatch,
    choreography_wakes: FxHashMap<(TreeId, MountToken), (NodeId, ScopedWakeLease)>,
    retired_deltas: FxHashMap<MountToken, crate::patch::MountDelta>,
    mounts: FxHashMap<MountToken, MountRuntime>,
    mount_roots: FxHashMap<(TreeId, NodeId), MountToken>,
    watches: FxHashMap<PathId, FxHashSet<MountToken>>,
    row_watches: FxHashMap<PathId, FxHashMap<MountToken, RowKeyFields>>,
    dropped_mounts: Arc<DroppedMounts>,
    pub(crate) choreography: crate::patch::choreography::Store,
    pub(crate) bundle_choreography: crate::runtime::mount::choreography::Store,
}
impl Default for DataStore {
    accessors! {
        fn default() -> Self = Self {
            id: StoreId(next_id()), value_revision: 0, privacy_generation: 0, evaluation_faults: EvaluationFaultCounts::default(), trees: FxHashMap::default(), surface_env: BTreeMap::new(), surface_removals: FxHashMap::default(), scratch: EvalScratch::default(),
            formatted: String::new(), parked_readers: ParkedReaders::default(), projection_work: SmallVec::new(), ingress: None, attributions: None, bundle_changes: Default::default(),
            journal: None, publication: None, batch: None, choreography_wakes: FxHashMap::default(), retired_deltas: FxHashMap::default(), mounts: FxHashMap::default(), mount_roots: FxHashMap::default(), watches: FxHashMap::default(),
            row_watches: FxHashMap::default(), dropped_mounts: Arc::default(), local_edits: FxHashMap::default(), value_lenses: FxHashMap::default(), nested_vector_readers: FxHashMap::default(),
            retiring_projections: FxHashMap::default(), events: FxHashMap::default(),
            touched_path_buffers: Vec::new(), batch_buffer: PublicationBatch::default(),
            published_begins: FxHashMap::default(), confirmation_decisions: Vec::new(),
            deferred_frame_actions: FxHashMap::default(),
            local_receipts: FxHashMap::default(),
            choreography: Default::default(),
            bundle_choreography: Default::default(),
            materials: Default::default(), material_sources: FxHashMap::default(), material_paint_revisions: FxHashMap::default(),
            gpu_device_limits: None, gpu_surface_limits: FxHashMap::default(),
            state: StoreState {
                values: ValueColumns::with_locale(), environment: Environment { locale_revision: Some(None), ..Environment::default() },
                paths: vec![PathState { origin: Token, initialized: true, ..PathState::default() }],
                ..StoreState::default()
            },
        };
    }
}
impl fmt::Debug for DataStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DataStore")
            .field("id", &self.id)
            .field("value_revision", &self.value_revision)
            .finish_non_exhaustive()
    }
}

impl DataStore {
    pub(crate) fn authorize_field_attr(
        &self,
        editor: OccupantId,
        path: PathId,
        target: OccupantId,
        attribute: &str,
    ) -> SecretFieldAttrGrant {
        SecretFieldAttrGrant {
            editor,
            path,
            target,
            store: self.id,
            privacy_generation: self.privacy_generation,
            attribute: attribute.into(),
        }
    }

    /// Gates derived field state before it is exposed to controls or public semantics.
    pub fn allows_derived_field_attr(
        &self,
        tree: &UiTree,
        (editor, path): (NodeId, Option<PathId>),
        target: NodeId,
        attribute: &str,
        authorization: Option<&SecretFieldAttrGrant>,
    ) -> bool {
        if tree.kind(editor).is_none() || tree.kind(target).is_none() {
            return false;
        }
        let private = path.is_some_and(|path| self.is_diagnostic_redacted(path))
            || tree
                .semantic_flags(editor)
                .contains(fret_core::semantics::SemanticsFlags::SECRET);
        !private
            || authorization.is_some_and(|grant| {
                grant.store == self.id
                    && grant.privacy_generation == self.privacy_generation
                    && Some(grant.path) == path
                    && self.privacy(grant.path) == Some(PathPrivacy::Secret)
                    && grant.editor.node == editor
                    && grant.editor.is_live_in(tree)
                    && grant.target.node == target
                    && grant.target.is_live_in(tree)
                    && grant.attribute == attribute
            })
    }

    /// Returns the retained material registration table.
    pub fn material_registry(&self) -> &MaterialRegistry {
        &self.materials
    }

    /// Returns mutable access to the retained material registration table.
    pub fn material_registry_mut(&mut self) -> &mut MaterialRegistry {
        &mut self.materials
    }

    pub(crate) fn sync_material_paint(&mut self, tree: &mut UiTree) {
        let revision = self.materials.revision();
        if revision == 0 {
            return;
        }
        let seen = self.material_paint_revisions.entry(tree.id()).or_default();
        if *seen != revision {
            tree.invalidate_revoked_material_paint();
            *seen = revision;
        }
    }

    /// Publishes a host registration to a source, including when the renderer reuses its ID.
    /// Publish zero with [`Self::set`] to return the source to pending.
    pub fn set_registered_material(
        &mut self,
        path: PathId,
        id: MaterialId,
        generation: MaterialGeneration,
    ) -> Result<bool, MaterialRegistryError> {
        self.materials.check_generation(id, generation)?;
        let value = I64(i64::from(id.0));
        let valid_source = self.slot(path).is_some_and(|slot| {
            slot.origin == Host && slot.computed.is_none() && slot.secret.is_none()
        });
        if !valid_source || self.journal.is_some() || !self.can_set_value(path, &value) {
            return Err(MaterialRegistryError::InvalidSource);
        }
        let changed = self.set(path, value);
        let revision = self.slot(path).expect("validated host path").revision;
        let previous = self.material_sources.insert(path, (revision, generation));
        let generation_changed = previous != Some((revision, generation));
        if generation_changed && !changed {
            self.value_changed(path, Some(&I64(i64::from(id.0))), None);
        }
        Ok(changed || generation_changed)
    }

    pub(crate) fn resolve_material(
        &self,
        value: &UiValue,
        path: Option<PathId>,
        layout: &MaterialLayoutDigest,
    ) -> Result<Option<MaterialPaintLease>, MaterialRegistryError> {
        resolve_material(
            &self.materials,
            &self.material_sources,
            &self.state,
            value,
            path,
            layout,
        )
    }

    /// Maximum collection members exposed by a bounded inspection.
    pub const INSPECT_COLLECTION_LIMIT: usize = 50;

    /// A change detector for hosts that schedule binding flushes on demand.
    pub fn value_revision(&self) -> u64 {
        self.value_revision
    }

    /// Returns the generation of the store's privacy policies.
    pub fn privacy_generation(&self) -> u64 {
        self.privacy_generation
    }

    /// Updates visibility and invalidates readers of the previous public value.
    #[must_use]
    pub fn set_privacy(&mut self, path: PathId, privacy: PathPrivacy) -> bool {
        self.reap_dropped_mounts();
        if self.state.projections.contains_key(&path) || self.state.channels.contains_key(&path) {
            return false;
        }
        let Some(index) = self.state.interner.index(path) else {
            return false;
        };
        let slot = &self.state.paths[index];
        if matches!(slot.origin, Token | Asset)
            || privacy == PathPrivacy::Public
                && slot
                    .extern_refs
                    .as_ref()
                    .is_some_and(|(contract, _)| contract.secret)
        {
            return false;
        }
        match (privacy, slot.secret.as_ref()) {
            (PathPrivacy::Secret, None) => {
                self.touch(path);
                let value = self.state.values.owned(index);
                if !self.write(path, Null) {
                    let slot = &mut self.state.paths[index];
                    slot.revision = slot.revision.wrapping_add(1);
                    self.value_revision = self.value_revision.wrapping_add(1);
                }
                self.state.paths[index].secret = Some(value);
                let dependents = self.path_dependents(path).collect();
                self.clear_derived_cache(dependents);
            }
            (PathPrivacy::Public, Some(_)) => {
                self.touch(path);
                let value = self.state.paths[index].secret.take().unwrap_or_default();
                if !self.write(path, value) {
                    let slot = &mut self.state.paths[index];
                    slot.revision = slot.revision.wrapping_add(1);
                    self.value_revision = self.value_revision.wrapping_add(1);
                }
            }
            _ => return false,
        }
        self.privacy_generation = self.privacy_generation.wrapping_add(1);
        let mut affected: FxHashSet<PathId> = FxHashSet::default();
        affected.insert(path);
        affected.extend(self.path_dependents(path));
        let channel_paths: SmallVec<[PathId; 4]> = affected
            .iter()
            .filter_map(|path| self.state.channel_readers.get(path))
            .flat_map(|ids| ids.values().copied())
            .collect();
        affected.extend(channel_paths);
        for affected_path in affected {
            self.bundle_changes.changed(affected_path);
            for tree in self.trees.values_mut() {
                let ids: SmallVec<[BindingId; 4]> = tree
                    .subs
                    .paths
                    .get(&affected_path)
                    .map(|readers| {
                        readers
                            .direct
                            .iter()
                            .chain(readers.selectors.values().flatten())
                            .map(|&(id, _)| id)
                            .collect()
                    })
                    .unwrap_or_default();
                for id in ids {
                    let Some(binding) = tree.subs.bindings.get_mut(id) else {
                        continue;
                    };
                    if let Some(mount) = self.mounts.get_mut(&binding.owner) {
                        mount.changes.changed(binding.node);
                        if privacy == PathPrivacy::Secret {
                            mount.changes.privacy_dirty = true;
                        }
                    }
                    if privacy == PathPrivacy::Secret && binding.is_focus_request() {
                        tree.subs.focus_requests.remove(&binding.node);
                        binding.enqueue(id, &mut tree.subs.work, Forced);
                    }
                }
            }
        }
        true
    }
    accessors! {
        /// Creates a store with no application paths or mounted trees.
        pub fn new() -> Self = Self::default();
        /// Returns the identity used to associate a mount with this store.
        pub fn id(&self) -> StoreId = self.id;
        /// Returns the action names and IDs registered in this store.
        pub fn action_interner(&self) -> &ActionInterner = &self.state.actions;
        /// Returns the interner used to register additional application actions.
        pub fn action_interner_mut(&mut self) -> &mut ActionInterner = &mut self.state.actions;
        /// Finds a path without interning a new entry.
        pub fn find_path(&self, path: &str) -> Option<PathId> = self.state.interner.id(path);
        /// Resolves a live path ID to its interned spelling.
        pub fn resolve_path(&self, id: PathId) -> Option<&str> = self.state.interner.resolve(id);
        /// Returns the source category of a live path.
        pub fn origin(&self, path: PathId) -> Option<PathOrigin> = Some(self.slot(path)?.origin);
        /// Whether edits may write directly to an interned host path.
        pub fn is_host_source(&self, path: PathId) -> bool = self.origin(path) == Some(Host) && self.is_writable(path);
        /// Reads the value through the trusted host API.
        pub fn get(&self, path: PathId) -> Option<&UiValue> = {
            if let Some(lens) = self.value_lenses.get(&path) {
                let base = self.public_value(lens.base)?;
                if lens.vector_input(base).is_none() {
                    return lens.fields.iter().try_fold(base, |value, field| field.get(value));
                }
            }
            let index = self.state.interner.index(path)?;
            Some(self.state.paths[index].secret.as_ref().unwrap_or_else(|| &self.state.values[index]))
        };
        /// Reads a path through the same privacy boundary as a declarative binding.
        pub fn public_value(&self, path: PathId) -> Option<&UiValue> = {
            if self.value_lenses.contains_key(&path) { return self.get(path); }
            let index = self.state.interner.index(path)?;
            self.state.paths[index].secret.is_none().then(|| &self.state.values[index])
        };
        /// Returns the observation policy of a live path.
        pub fn privacy(&self, path: PathId) -> Option<PathPrivacy> = Some(match self.slot(path)?.secret {
            Some(_) => PathPrivacy::Secret, None => PathPrivacy::Public,
        });
        /// Returns the revision of the value at a live path.
        pub fn revision(&self, path: PathId) -> Option<u64> = {
            let base = self.value_lenses.get(&path)
                .filter(|_| self.vector_projection(path).is_none())
                .map_or(path, |lens| lens.base);
            Some(self.slot(base)?.revision)
        };
        fn slot(&self, path: PathId) -> Option<&PathState> = self.state.paths.get(self.state.interner.index(path)?);
        pub(crate) fn is_initialized(&self, path: PathId) -> bool = self.slot(path).is_some_and(|slot| slot.initialized);
        pub(crate) fn is_local_state(&self, path: PathId) -> bool =
            self.slot(path).is_some_and(|slot| slot.origin == Local && slot.computed.is_none());
        fn writable_slot(&self, path: PathId) -> bool = self.slot(path).is_some_and(|slot|
            matches!(slot.origin, Host | Local) && slot.computed.is_none()
                && !slot.extern_refs.as_ref().is_some_and(|(contract, _)| contract.read_only));
        fn public_writable_slot(&self, path: PathId) -> bool = self.slot(path).is_some_and(|slot|
            matches!(slot.origin, Host | Local) && slot.computed.is_none() && slot.secret.is_none()
                && !slot.extern_refs.as_ref().is_some_and(|(contract, _)| contract.read_only));
        pub(crate) fn is_writable(&self, mut path: PathId) -> bool = {
            while self.writable_slot(path) {
                if let Some(row) = self.state.projections.get(&path) {
                    if row.writes_key() || self.state.row_index(row).is_none() { return false; }
                    path = row.list;
                } else if let Some(lens) = self.value_lenses.get(&path) {
                    if lens.owner.is_none() || self.get(path).is_none() { return false; }
                    path = lens.base;
                } else if let Some((base, _)) = self.vector_projection(path) {
                    path = base;
                } else {
                    return true;
                }
            }
            false
        };
        /// Interns a host path or returns the ID already associated with its name.
        pub fn path(&mut self, path: &str) -> PathId = self.path_with_origin(path, Host);
        /// Interns a typed path for reads and writes using the `T` codec.
        pub fn key<T: UiValueCodec>(&mut self, path: &str) -> PathKey<T> = PathKey::new(self.path(path));
        /// Interns a typed path after checking any live extern contract.
        pub fn try_key<T: UiValueCodec>(&mut self, path: &str) -> Result<PathKey<T>, StoreError> = {
            self.reap_dropped_mounts();
            if let Some(id) = self.find_path(path) && !self.accepts(id, T::KIND) {
                return Err(StoreError::Extern(id));
            }
            Ok(self.key(path))
        };
        /// Reads a host value and decodes it with the key's codec.
        pub fn get_typed<T: UiValueCodec>(&self, key: PathKey<T>) -> Option<T> = {
            let index = self.state.interner.index(key.id())?;
            if let Some(secret) = &self.state.paths[index].secret { return T::decode(secret); }
            if let Some(value) = self.state.values.unboxed(index) { return T::decode(&value); }
            T::decode(&self.state.values[index])
        };
        /// Reads through a typed key without cloning or allocating an owned value.
        pub fn get_typed_ref<T: UiValueCodec>(&self, key: PathKey<T>) -> Option<T::Borrowed<'_>> = {
            let index = self.state.interner.index(key.id())?;
            if let Some(secret) = &self.state.paths[index].secret { return T::borrow(secret); }
            let values = &self.state.values;
            if let Some(value) = values.unboxed(index) { return borrow_stored_scalar::<T>(value); }
            match values.text(index) {
                Some(text) => borrow_stored_text::<T>(text),
                None => T::borrow(&values[index]),
            }
        };
        /// A recoverable fault on a public path, independent of the last successful value.
        pub fn path_fault(&self, path: PathId) -> Option<EvalFault> = {
            let fault = self.slot(path)?.fault?;
            (!self.is_diagnostic_redacted(path)).then_some(fault)
        };
        /// Encodes and sets a value through the typed host path.
        #[must_use]
        pub fn set_typed<T: UiValueCodec>(&mut self, key: PathKey<T>, value: T) -> bool =
            value.encode().is_some_and(|value| self.set(key.id(), value));
        /// Sets a default only if the path has not been initialized.
        pub fn set_default(&mut self, path: PathId, default: UiValue) -> () = {
            self.reap_dropped_mounts();
            if !self.is_initialized(path) { let _ = self.set(path, default); }
        };
        pub(crate) fn reset_source(&mut self, path: PathId) -> () = {
            let Some(index) = self.state.interner.index(path) else { return; };
            self.touch(path);
            let slot = &mut self.state.paths[index];
            slot.initialized = false;
            slot.state_default = None;
            slot.state_edited = false;
            let cleared = slot.fault.take().is_some() && slot.secret.is_none();
            if !self.write(path, Null) && cleared { self.value_changed(path, None, None); }
        };
        pub(crate) fn set_local_kind(&mut self, path: PathId, kind: Option<LocalKind>) -> () = {
            let Some(index) = self.state.interner.index(path) else { return; };
            if self.state.paths[index].local_kind != kind { self.touch(path); self.state.paths[index].local_kind = kind; }
        };
        pub(crate) fn set_local_type(&mut self, path: PathId, ty: Option<crate::lowering::types::LinkedType>) -> () = {
            let Some(index) = self.state.interner.index(path) else { return; };
            if self.state.paths[index].local_type != ty { self.touch(path); self.state.paths[index].local_type = ty; }
        };
        pub(crate) fn local_type(&self, path: PathId) -> Option<&crate::lowering::types::LinkedType> =
            self.slot(path)?.local_type.as_ref();
        pub(crate) fn can_set_value(&self, path: PathId, value: &UiValue) -> bool = {
            if let Some(lens) = self.value_lenses.get(&path) {
                return self.public_value(lens.base)
                    .and_then(|base| ValueField::replace(&lens.fields, base.clone(), value.clone()))
                    .is_some_and(|value| self.can_set_value(lens.base, &value));
            }
            self.prepare_write_value(path, Cow::Borrowed(value)).is_ok()
        };
        pub(crate) fn path_kind(&self, path: PathId) -> Option<ValueKind> = {
            let index = self.state.interner.index(path)?;
            let slot = &self.state.paths[index];
            slot.declared_kind().or_else(|| {
                if slot.secret.is_some() { return None; }
                let kind = self.state.values.kind(index);
                (kind != ValueKind::Null).then_some(kind)
            })
        };
        pub(crate) fn register_extern(&mut self, name: &str, contract: Extern) -> Result<PathId, StoreError> = {
            let path = self.path(name);
            if contract.linked.as_ref().is_some_and(crate::lowering::types::LinkedType::contains_node_ref) {
                return Err(StoreError::Extern(path));
            }
            let value = self.get(path).expect("interned extern path");
            let decoded = if let Some(codec) = contract.codec && *value != Null {
                Some(decode_extern(codec, value).ok_or(StoreError::Extern(path))?)
            } else {
                None
            };
            let value = decoded.as_ref().unwrap_or(value);
            let valid = *value == Null || contract.accepts_value(value);
            self.touch(path);
            let index = self.state.interner.index(path).expect("interned extern path");
            let slot = &mut self.state.paths[index];
            let conflict = slot.extern_refs.as_ref().is_some_and(|(active, _)| *active != contract);
            if !valid || conflict || slot.origin != Host || slot.computed.is_some() { return Err(StoreError::Extern(path)); }
            let secret = contract.secret;
            slot.extern_refs.get_or_insert((contract, 0)).1 += 1;
            if let Some(value) = decoded { self.write(path, value); }
            if secret && self.state.paths[index].secret.is_none() {
                let value = self.state.values[index].clone();
                self.write(path, Null);
                self.state.paths[index].secret = Some(value);
                self.clear_derived_cache(self.path_dependents(path).collect());
                self.privacy_generation = self.privacy_generation.wrapping_add(1);
            }
            Ok(path)
        };
        pub(crate) fn release_extern(&mut self, path: PathId) -> () = {
            let Some(index) = self.state.interner.index(path) else { return; };
            self.touch(path);
            let external = &mut self.state.paths[index].extern_refs;
            if let Some((_, refs)) = external { *refs -= 1; if *refs == 0 { *external = None; } }
        };
        fn accepts(&self, path: PathId, kind: ValueKind) -> bool = self.slot(path).is_some_and(|slot|
            slot.extern_refs.as_ref().is_none_or(|(contract, _)| contract.accepts_kind(kind))
                && slot.local_type.as_ref().map_or_else(|| slot.local_kind.is_none_or(|local| local.accepts(kind)), |ty| ty.accepts_kind(kind)));
        fn extern_codec(&self, path: PathId) -> Option<crate::action_wire::WireCodec> =
            self.slot(path)?.extern_refs.as_ref()?.0.codec;
        fn accepts_value(&self, path: PathId, value: &UiValue) -> bool =
            (!fret_core::layout::CalcLengths::has_expression_tag(value) || fret_core::layout::CalcLengths::is_expression(value))
            && !matches!(value, UiValue::Length(fret_core::layout::Length::Calc(_)))
            && self.slot(path).is_some_and(|slot|
            slot.extern_refs.as_ref().is_none_or(|(contract, _)| contract.accepts_value(value))
                && slot.local_type.as_ref().map_or_else(|| slot.local_kind.is_none_or(|local| local.accepts(crate::expr::value_kind(value))), |ty| ty.accepts(value)));
        /// Interns a fully qualified path and declares its origin.
        pub fn path_with_origin(&mut self, path: &str, origin: PathOrigin) -> PathId = {
            self.reap_dropped_mounts();
            if let Some(id) = self.find_path(path) { return id; }
            let origin = if is_asset_path(path) { Asset } else if token_path(path) { Token } else { origin };
            let temporary = matches!(origin, Local | Token) && !is_system_token(path)
                && self.journal.as_ref().and_then(|journal| self.mounts.get(&journal.mount))
                    .is_some_and(|mount| mount.namespace.contains(path));
            let (id, index) = self.state.interner.insert(path, temporary);
            self.init_path_slot(id, index, PathState { origin, ..PathState::default() }, Null);
            id
        };
    }

    pub(crate) fn can_bind_bundle_extern(
        &self,
        path: PathId,
        contract: &Extern,
        replacing: bool,
    ) -> bool {
        self.slot(path).is_some_and(|slot| {
            slot.origin == Host
                && slot.computed.is_none()
                && slot
                    .extern_refs
                    .as_ref()
                    .is_none_or(|(active, count)| *active == *contract || replacing && *count == 1)
                && self
                    .get(path)
                    .is_some_and(|value| !slot.initialized || contract.accepts_value(value))
        })
    }

    pub(crate) fn retain_bundle_extern(
        &mut self,
        token: MountToken,
        path: PathId,
        contract: Extern,
    ) {
        self.touch(path);
        let index = self
            .state
            .interner
            .index(path)
            .expect("admitted extern path");
        let (active, refs) = self.state.paths[index]
            .extern_refs
            .get_or_insert_with(|| (contract.clone(), 0));
        if *active != contract {
            debug_assert_eq!(*refs, 1);
            *active = contract;
        }
        *refs += 1;
        self.mounts
            .get_mut(&token)
            .expect("active mount")
            .sources
            .definitions
            .externs
            .push(path);
    }

    fn prepare_write_value<'a>(
        &self,
        path: PathId,
        value: Cow<'a, UiValue>,
    ) -> Result<Cow<'a, UiValue>, InspectionWriteError> {
        if !value_is_finite(&value) {
            return Err(InspectionWriteError::NonFinite);
        }
        let rejected = |value: &UiValue| {
            let actual = crate::expr::value_kind(value);
            self.slot(path)
                .and_then(PathState::declared_kind)
                .filter(|&expected| expected != actual)
                .map_or(InspectionWriteError::InvalidProjection, |expected| {
                    InspectionWriteError::TypeMismatch { expected, actual }
                })
        };
        let value = if let Some(codec) = self.extern_codec(path)
            && *value != Null
        {
            Cow::Owned(decode_extern(codec, &value).ok_or_else(|| rejected(&value))?)
        } else {
            value
        };
        if !self.accepts_value(path, &value) {
            return Err(rejected(&value));
        }
        Ok(value)
    }

    pub(crate) fn needs_state_default(&self, path: PathId, expr: &Expr) -> bool {
        let Some(slot) = self.slot(path) else {
            return false;
        };
        !slot.initialized
            || !slot.state_edited && slot.state_default.as_deref().is_some_and(|old| old != expr)
            || self
                .get(path)
                .is_some_and(|value| !self.can_set_value(path, value))
    }

    pub(crate) fn initialize_state(&mut self, path: PathId, expr: Expr, value: UiValue) {
        let index = self
            .state
            .interner
            .index(path)
            .expect("authored state slot");
        self.touch(path);
        let slot = &mut self.state.paths[index];
        if slot.state_default.as_deref() != Some(&expr) {
            slot.state_default = Some(Arc::new(expr));
        }
        slot.initialized = true;
        slot.state_edited = false;
        self.write(path, value);
    }

    pub(crate) fn restore_pooled_default(&mut self, path: PathId, value: UiValue) {
        if let Some(index) = self.state.interner.index(path) {
            self.touch(path);
            self.state.paths[index].state_edited = false;
            self.write(path, value);
        }
    }

    fn init_path_slot(&mut self, path: PathId, index: usize, slot: PathState, value: UiValue) {
        if index == self.state.values.len() {
            self.state.values.push(value);
            self.state.paths.push(slot);
        } else {
            self.state.values.replace(index, value);
            self.state.paths[index] = slot;
            self.bundle_changes.changed(path);
        }
        if let Some(journal) = &mut self.journal {
            journal.added.push(path);
        }
    }

    accessors! {
    /// Updates a source and reports whether its value changed. Rejects non-finite numeric values.
    #[must_use]
    pub fn set(&mut self, path: PathId, value: UiValue) -> bool = self.set_from(path, value, None);
    fn set_from(&mut self, mut path: PathId, mut value: UiValue, source: Option<(WriteSource, Option<TransactionId>)>) -> bool = {
        self.reap_dropped_mounts();
        if let Some(lens) = self.value_lenses.get(&path) {
            if !self.is_writable(path) { return false; }
            let Some(merged) = self.public_value(lens.base)
                .and_then(|base| ValueField::replace(&lens.fields, base.clone(), value)) else {
                return false;
            };
            path = lens.base;
            value = merged;
        }
        while let Some((base, channel)) = self.vector_projection(path) {
            if !self.writable_slot(path) { return false; }
            let Some(merged) = self.get(base).and_then(|current| channel.merge(current, &value)) else {
                return false;
            };
            if !self.writable_slot(base) { return false; }
            path = base;
            value = merged;
        }
        if self.state.projections.contains_key(&path) { return self.set_row_field(path, value, source); }
        let changed = self.set_source_from(path, value, source);
        if changed && !self.surface_env.is_empty() && self.state.interner.resolve(path).is_none()
            && let Some((&key, _)) = self.surface_env.iter().find(|(_, entry)| entry.paths.contains(&path))
        {
            self.touch_surface(key);
            let published = self.surface_env.get_mut(&key).expect("registered surface environment");
            published.metrics_published = false;
            published.preferences_published = false;
        }
        changed
    };
    fn set_source(&mut self, path: PathId, value: UiValue) -> bool = self.set_source_from(path, value, None);
    fn set_source_from(&mut self, path: PathId, value: UiValue, source: Option<(WriteSource, Option<TransactionId>)>) -> bool = {
        let Some(index) = self.state.interner.index(path) else { return false; };
        if path == PathId::LOCALE_REV || self.state.paths[index].computed.is_some() { return false; }
        let Ok(value) = self.prepare_write_value(path, Cow::Owned(value)) else { return false; };
        let cause = self.source_write_attribution(path, source);
        self.publish_source(path, index, value.into_owned(), cause)
    }; }

    fn source_write_attribution(
        &self,
        path: PathId,
        source: Option<(WriteSource, Option<TransactionId>)>,
    ) -> Option<WriteAttribution> {
        self.attributions.as_ref()?;
        let (source, transaction) = source.unwrap_or_else(|| {
            let source = match self.origin(path) {
                Some(Host) => WriteSource::Host,
                Some(Local) => WriteSource::Local,
                _ => WriteSource::Runtime,
            };
            (source, None)
        });
        let epoch = self.batch.as_ref().map(|batch| batch.id);
        Some(WriteAttribution::new(source, path, epoch, transaction))
    }

    fn publish_source(
        &mut self,
        path: PathId,
        index: usize,
        value: UiValue,
        cause: Option<WriteAttribution>,
    ) -> bool {
        self.mark_state_edited(path, index);
        if !self.state.paths[index].initialized {
            self.touch(path);
            self.state.paths[index].initialized = true;
        }
        self.write_from(path, value, cause)
    }

    fn mark_state_edited(&mut self, path: PathId, index: usize) {
        let slot = &self.state.paths[index];
        if slot.state_default.is_some() && !slot.state_edited {
            // An explicit write owns the slot even when equality cuts off notifications.
            self.touch(path);
            self.state.paths[index].state_edited = true;
        }
    }
    fn write(&mut self, path: PathId, value: UiValue) -> bool {
        self.write_from(path, value, None)
    }

    fn write_from(
        &mut self,
        path: PathId,
        value: UiValue,
        cause: Option<WriteAttribution>,
    ) -> bool {
        match self.replace_value(path, value) {
            Some(Some(old)) => self.value_changed_from(path, Some(&old), None, cause),
            Some(None) => {}
            None => return false,
        }
        true
    }

    fn replace_value(&mut self, path: PathId, value: UiValue) -> Option<Option<UiValue>> {
        let idx = self.state.interner.index(path)?;
        let slot = &self.state.paths[idx];
        if slot.secret.as_ref().map_or_else(
            || self.state.value_equals_at(idx, &value),
            |secret| slot.values_equal(secret, &value),
        ) {
            return None;
        }
        self.touch(path);
        let slot = &mut self.state.paths[idx];
        slot.revision = slot.revision.wrapping_add(1);
        if let Some(secret) = &mut slot.secret {
            *secret = value;
            self.value_revision = self.value_revision.wrapping_add(1);
            self.bundle_changes.changed(path);
            return Some(None);
        }
        Some(Some(self.state.values.replace(idx, value)))
    }
}

fn resolve_material(
    registry: &MaterialRegistry,
    sources: &FxHashMap<PathId, (u64, MaterialGeneration)>,
    state: &StoreState,
    value: &UiValue,
    path: Option<PathId>,
    layout: &MaterialLayoutDigest,
) -> Result<Option<MaterialPaintLease>, MaterialRegistryError> {
    let id = match value {
        Null => 0,
        I64(id) => u32::try_from(*id).map_err(|_| MaterialRegistryError::InvalidSource)?,
        _ => return Err(MaterialRegistryError::InvalidSource),
    };
    let generation = path.and_then(|path| {
        let &(revision, generation) = sources.get(&path)?;
        let slot = &state.paths[state.interner.index(path)?];
        (slot.revision == revision && slot.computed.is_none() && slot.secret.is_none())
            .then_some(generation)
    });
    match registry.resolve(MaterialId(id), generation, layout)? {
        MaterialResolution::Pending => Ok(None),
        MaterialResolution::Ready(lease) => Ok(registry.paint_lease(lease)),
    }
}
