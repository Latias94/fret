//! Fine-grained reactive [`DataStore`] (`ADR-0006`).

mod attribution;
pub(crate) mod bundle_changes;
mod columns;
mod compat;
mod computed;
mod diagnostics;
mod direct;
mod format;
mod gpu;
mod ingress;
mod snapshot;

pub use attribution::{WriteAttribution, WriteSource};
pub(crate) use columns::ValueColumns;
pub use diagnostics::{BindingSubscriber, InspectedValue, InspectionWriteError, PathInspection};
pub use ingress::StoreIngressQueue;
pub use snapshot::DataSnapshot;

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[non_exhaustive]
/// A reactive graph update was rejected before publication.
pub enum StoreError {
    #[error("invalid computed path {0:?}")]
    /// The path is outside this store's interner.
    InvalidPath(PathId),
    #[error("computed paths contain a dependency cycle")]
    /// The proposed computed dependencies contain a cycle.
    Cycle,
    #[error("computed path {0:?} reads node-local layout metrics")]
    /// A node-local layout dependency would make the layout recursive.
    NodeLocalLayout(PathId),
    #[error("path {0:?} conflicts with an active extern contract")]
    /// The computed declaration conflicts with a mounted extern contract.
    Extern(PathId),
}
static NEXT_ID: AtomicU64 = AtomicU64::new(1);
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
/// Identity of the store that owns paths and mounts.
pub struct StoreId(u64);

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct MountToken(pub(crate) u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LocalKind {
    pub kind: ValueKind,
    pub nullable: bool,
}

impl LocalKind {
    pub(crate) fn accepts(self, kind: ValueKind) -> bool {
        kind == self.kind || self.nullable && kind == ValueKind::Null
    }
}

impl PathState {
    fn values_equal(&self, left: &UiValue, right: &UiValue) -> bool {
        if self.computed.is_some() {
            computed_values_equal(left, right)
        } else {
            values_equal(left, right)
        }
    }

    pub(crate) fn check_read_fault(&self) -> Result<(), EvalError> {
        match self.fault {
            Some(fault) if self.secret.is_none() => Err(EvalError::Arithmetic(fault)),
            _ => Ok(()),
        }
    }

    fn can_buffer_format(&self) -> bool {
        use crate::lowering::types::Type;

        self.secret.is_none()
            && self.local_type.as_ref().is_none_or(|ty| {
                matches!(
                    ty.graph.get_type(ty.graph.nonnull(ty.id)),
                    Some(Type::Scalar(_, ValueKind::Str) | Type::Value | Type::RowKey)
                ) && ty.accepts_kind(ValueKind::Str)
            })
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
/// Cumulative checked evaluation faults recorded by the store.
pub struct EvaluationFaultCounts {
    /// Number of operations with a zero divisor.
    pub zero_divisor: u64,
    /// Number of checked integer overflows.
    pub integer_overflow: u64,
    /// Number of non-finite arithmetic results.
    pub non_finite: u64,
    /// Number of clamp calls with inverted bounds.
    pub inverted_clamp: u64,
    /// Number of animation delays outside their admitted range.
    pub animation_delay_out_of_range: u64,
}

impl EvaluationFaultCounts {
    fn record(&mut self, fault: crate::expr::EvalFault) {
        use crate::expr::EvalFault::*;
        let count = match fault {
            ZeroDivisor => &mut self.zero_divisor,
            IntegerOverflow => &mut self.integer_overflow,
            NonFinite => &mut self.non_finite,
            InvertedClamp => &mut self.inverted_clamp,
        };
        *count = count.saturating_add(1);
    }
}

pub(crate) fn eval_issue(
    error: EvalError,
    max_bytes: usize,
    span: SourceSpan,
) -> crate::ValidationIssue {
    match error {
        EvalError::StringLimit => SandboxLimit::StringBytes.issue(max_bytes, span),
        EvalError::Arithmetic(fault) => crate::ValidationIssue {
            kind: crate::ValidationKind::Arithmetic(fault),
            span,
            message: fault.to_string(),
        },
        _ => crate::blueprint::invalid(span, error.to_string()).into(),
    }
}

impl FlushStats {
    pub(crate) fn accumulate(&mut self, follow: Self) {
        self.derived_evaluated += follow.derived_evaluated;
        self.bindings_evaluated += follow.bindings_evaluated;
        self.bindings_patched += follow.bindings_patched;
    }
}

struct MountRuntime {
    tree: TreeId,
    root: NodeId,
    // A parent can remove this root while the child handle is absent.
    tracked_nodes: SparseSecondaryMap<NodeId, bool>,
    gpu: (NodeId, GpuAdmissionBudget),
    input: Option<MountInput>,
    namespace: MountId,
    pooled: bool,
    transactional_row_sources: FxHashSet<PathId>,
    bundle_parent: Option<MountToken>,
    bundle_action_prompts: FxHashMap<crate::ActionId, SmolStr>,
    sources: MountSources,
    owned_paths: FxHashSet<PathId>,
    changes: MountChanges,
    watched: FxHashSet<PathId>,
    watched_rows: RowWatches,
    projected: FxHashSet<PathId>,
    next_projections: FxHashSet<PathId>,
    schema: Option<Box<compat::MountSchema>>,
}

#[derive(Debug, Default)]
pub(crate) struct MountSources {
    pub(crate) definitions: Definitions,
    pub(crate) tokens: FxHashSet<PathId>,
    pub(crate) scoped_tokens: FxHashSet<PathId>,
}

#[derive(Debug, Default)]
pub(crate) struct Definitions {
    pub(crate) externs: Vec<PathId>,
    pub(crate) state: FxHashSet<PathId>,
    pub(crate) computed: FxHashSet<PathId>,
}

#[derive(Debug, Default)]
pub(crate) struct DroppedMounts {
    pending: AtomicBool,
    queue: Mutex<Vec<(MountToken, Vec<NodeId>)>>,
}

impl DroppedMounts {
    pub(crate) fn push(&self, token: MountToken, nodes: impl Iterator<Item = NodeId>) {
        let nodes = nodes.collect();
        let mut queue = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
        queue.push((token, nodes));
        self.pending.store(true, Ordering::Release);
    }

    fn pending_tokens(&self) -> FxHashSet<MountToken> {
        if !self.pending.load(Ordering::Acquire) {
            return FxHashSet::default();
        }
        self.queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .map(|(token, _)| *token)
            .collect()
    }

    fn take(&self) -> Vec<(MountToken, Vec<NodeId>)> {
        if !self.pending.load(Ordering::Acquire) {
            return Vec::new();
        }
        let mut queue = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
        self.pending.store(false, Ordering::Relaxed);
        mem::take(&mut *queue)
    }
}

data_records! {
    [Clone, PartialEq, Eq] pub(crate) struct Extern {
        pub kind: ValueKind, pub read_only: bool, pub secret: bool,
        pub codec: Option<crate::action_wire::WireCodec>, pub nullable: bool,
        pub linked: Option<crate::lowering::types::LinkedType>,
        pub bundle_type: Option<crate::runtime::ExternType>,
    }
    /// Work performed during one call to [`DataStore::flush`].
    [Default, Clone, Copy, PartialEq, Eq] pub struct FlushStats {
        /// Number of computed paths evaluated during the flush.
        pub derived_evaluated: usize,
        /// Number of dirty bindings evaluated during the flush.
        pub bindings_evaluated: usize,
        /// Number of evaluated bindings that patched their target.
        pub bindings_patched: usize,
    }
    // Selector work records match changes relative to the last evaluation or seed.
    [Clone, Copy, PartialEq, Eq] enum Refresh { Forced, Toggle, Layout, PlacementCleared, Unchanged, }
    [Default] struct NodeSubscriptions {
        bindings: SmallVec<[BindingId; 2]>, owner: MountToken, max_string_bytes: Option<usize>,
    }
    [PartialEq] pub(crate) struct Computed {
        pub expr: Expr, pub max_string_bytes: usize, pub span: SourceSpan, pub authored: bool,
        buffered: Option<BufferedFormat>,
    }
    [Clone, Default] pub(crate) struct PathState {
        computed: Option<Arc<Computed>>, revision: u64, rank_index: u32, origin: PathOrigin,
        initialized: bool, queued: bool, secret: Option<UiValue>, extern_refs: Option<(Extern, u32)>, local_kind: Option<LocalKind>, local_type: Option<crate::lowering::types::LinkedType>,
        state_default: Option<Arc<Expr>>, state_edited: bool, input_generation: u64, pub(crate) fault: Option<crate::expr::EvalFault>,
    }
    [] struct Binding {
        node: NodeId, prop: SmolStr, expr: BindingExpr, selector: Option<(PathId, ValueKey)>,
        // Reverse indices in the same order as the expression's static dependencies.
        readers: SmallVec<[usize; 2]>,
        previous: Option<UiValue>, privacy_generation: u64, pending: Option<Refresh>, owner: MountToken, is_presence: bool,
        effect: Option<Box<BindingEffect>>,
    }
    [Default] struct BindingReaders { direct: Readers, selectors: FxHashMap<ValueKey, Readers> }
    [] struct TreeSubscriptions {
        nodes: SparseSecondaryMap<NodeId, NodeSubscriptions>, subs: Subscriptions, removed: RemovalCursor,
    }
    [Default] struct Subscriptions {
        paths: FxHashMap<PathId, BindingReaders>, bindings: SlotMap<BindingId, Binding>, work: FxHashMap<MountToken, Vec<BindingId>>,
        selected_before: FxHashMap<PathId, Option<ValueKey>>,
        layout: FxHashMap<MountToken, SparseSecondaryMap<NodeId, LayoutSample>>,
        focus_metrics: usize,
        focus_requests: FxHashMap<NodeId, crate::patch::FocusRequest>,
    }
    [Default] struct LayoutSample {
        settled_revision: u64, feedback_revision: u64, settled: LayoutReading, mask: u8,
        delivered: SmallVec<[(SmolStr, u8); 2]>,
    }
    [Clone, Copy, Default] struct LayoutReading {
        layout: [f32; 4], placement: Option<PlacementSample>,
    }
    [Clone, Copy] struct PlacementSample {
        opening: OpeningId, surface: NodeId, available_size: [f32; 2],
    }
    [Clone, Default] struct Environment {
        locale_revision: Option<Option<u64>>, language: Option<(Direction, Option<SmolStr>)>,
        system_locale: Option<(Direction, SmolStr)>,
    }
}
type Topology = FxHashMap<PathId, DependentList>;
type ProjectionUpdates = SmallVec<[(PathId, UiValue, PathId); 4]>;

enum DerivedValue {
    Value(UiValue),
    Formatted,
}

#[derive(Default)]
struct ParkedReaders {
    work: SmallVec<[PathId; 4]>,
    seen: FxHashSet<PathId>,
}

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

type RowLists = FxHashMap<SmolStr, FxHashMap<ValueKey, RowFields>>;
type RowKeyFields = SmallVec<[SmolStr; 1]>;
pub(crate) type RowWatches = FxHashMap<PathId, RowKeyFields>;

#[derive(Default)]
struct RowFields {
    index: Option<usize>,
    paths: FxHashMap<(MountToken, SmolStr), PathId>,
}

#[derive(Clone)]
struct RowProjection {
    list: PathId,
    key_field: SmolStr,
    key: ValueKey,
    field: SmolStr,
    owner: MountToken,
}

#[derive(Debug, Default, Clone)]
pub(crate) struct StagedWrites(FxHashMap<PathId, UiValue>);

impl StagedWrites {
    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(crate) fn get(&self, path: PathId) -> Option<&UiValue> {
        self.0.get(&path)
    }

    pub(crate) fn capture(&mut self, path: PathId, value: UiValue) {
        self.0.insert(path, value);
    }

    pub(crate) fn discard_captures(&mut self, paths: &[PathId]) {
        for path in paths {
            self.0.remove(path);
        }
    }
}

#[derive(Debug)]
pub(crate) enum StagedEvalError {
    HostReadAfterWrite,
    StringLimit(usize),
    NonFinite,
    InexactUnsigned,
    InvalidOperand,
    ListScanLimit,
    Arithmetic(crate::expr::EvalFault),
}

impl RowProjection {
    fn writes_key(&self) -> bool {
        self.field.is_empty()
            || field_covers(&self.field, &self.key_field)
            || field_covers(&self.key_field, &self.field)
    }
}

fn field_covers(parent: &str, field: &str) -> bool {
    field == parent
        || field
            .strip_prefix(parent)
            .is_some_and(|tail| tail.starts_with('.'))
}

type TouchedPaths = FxHashMap<PathId, (PathState, SavedValue)>;

struct Journal {
    mount: MountToken,
    paths: usize,
    temporary_cursor: u32,
    added: SmallVec<[PathId; 4]>,
    actions: usize,
    touched: TouchedPaths,
    topology: Option<(Topology, RankedWork)>,
    attributions: AttributionUndo,
    environment: Environment,
    projected: FxHashSet<PathId>,
    input_registered: bool,
    surfaces: SmallVec<[(TreeId, NodeId); 1]>,
    surface_updates: SmallVec<[((TreeId, NodeId), PublishedSurfaceEnvironment); 1]>,
    local_edits: FxHashMap<LocalAddress, Option<LocalEdit>>,
    value_revision: u64,
    privacy_generation: u64,
    evaluation_faults: EvaluationFaultCounts,
}

struct PublicationBatch {
    id: PublishBatchId,
    stage: PublicationStage,
    new_mounts: FxHashSet<MountToken>,
    checkpoints: Vec<Journal>,
    notifications: MountNotifications,
    changed_at: FxHashMap<PathId, u64>,
    revision: u64,
    gpu: FxHashMap<MountToken, (NodeId, GpuAdmissionBudget)>,
    row_overlay_growth: FxHashMap<(TreeId, NodeId), usize>,
    action_projections: FxHashSet<PathId>,
    closing_layers: SmallVec<[NodeId; 4]>,
}

impl Default for PublicationBatch {
    fn default() -> Self {
        Self {
            id: PublishBatchId(0),
            stage: PublicationStage::PhaseAStaging,
            new_mounts: FxHashSet::default(),
            checkpoints: Vec::new(),
            notifications: FxHashMap::default(),
            changed_at: FxHashMap::default(),
            revision: 0,
            gpu: FxHashMap::default(),
            row_overlay_growth: FxHashMap::default(),
            action_projections: FxHashSet::default(),
            closing_layers: SmallVec::new(),
        }
    }
}

pub(crate) struct Publication<'a>(&'a mut DataStore);

impl std::ops::Deref for Publication<'_> {
    type Target = DataStore;

    fn deref(&self) -> &Self::Target {
        self.0
    }
}

impl std::ops::DerefMut for Publication<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.0
    }
}

impl Drop for Publication<'_> {
    fn drop(&mut self) {
        self.0.discard_publication();
    }
}

struct MountSourceLease<'a> {
    store: &'a mut DataStore,
    mount: MountToken,
    sources: MountSources,
}

impl Drop for MountSourceLease<'_> {
    fn drop(&mut self) {
        *self.store.mount_sources_mut(self.mount) = mem::take(&mut self.sources);
    }
}

pub(crate) type MountNotifications = FxHashMap<PathId, (UiValue, bool)>;

struct MountPublication {
    owner: MountToken,
    tree: TreeId,
    notifications: MountNotifications,
}
new_key_type! { struct BindingId; }
use Refresh::{Forced, Layout, PlacementCleared, Toggle, Unchanged};
#[derive(Clone, Copy, PartialEq, Eq)]
enum BindingPhase {
    Values,
    Presence,
    LayoutFocus(Option<NodeId>),
}

type BindingInput<E = BindingExpr> = (SmolStr, E, Option<UiValue>);
type Readers = SmallVec<[(BindingId, usize); 2]>;

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct BindingEffect {
    pub(crate) seat_role: Option<SmolStr>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct EffectRead {
    pub name: SmolStr,
    pub expr: BindingExpr,
    pub effect: BindingEffect,
}

/// A read binding's interned source or shared compiled expression.
#[derive(Debug, Clone, PartialEq)]
pub enum BindingExpr {
    /// Reads a single path without running expression bytecode.
    Direct(PathId),
    /// Evaluates shared expression bytecode.
    Expr(Arc<Expr>),
}

impl From<PathId> for BindingExpr {
    fn from(path: PathId) -> Self {
        Self::Direct(path)
    }
}

impl From<Expr> for BindingExpr {
    fn from(expr: Expr) -> Self {
        match expr {
            Expr::Direct(path) => Self::Direct(path),
            expr => Self::Expr(Arc::new(expr)),
        }
    }
}

impl From<Arc<Expr>> for BindingExpr {
    fn from(expr: Arc<Expr>) -> Self {
        match expr.as_ref() {
            Expr::Direct(path) => Self::Direct(*path),
            _ => Self::Expr(expr),
        }
    }
}

impl BindingExpr {
    pub(crate) fn source_path(&self) -> Option<PathId> {
        match self {
            Self::Direct(path) => Some(*path),
            Self::Expr(expr) => expr.source_path(),
        }
    }

    accessors! {
        /// Returns the path when the binding consists of a single whole-path read.
        pub fn direct_path(&self) -> Option<PathId> = match self {
            Self::Direct(path) => Some(*path), Self::Expr(expr) => expr.direct_path(),
        };
        /// Iterates over the paths read by the binding.
        pub fn dependencies(&self) -> impl Iterator<Item = PathId> + '_ = {
            let (direct, compiled) = match self {
                Self::Direct(path) => (Some(*path), None),
                Self::Expr(expr) => (None, Some(expr.dependencies())),
            };
            direct.into_iter().chain(compiled.into_iter().flatten())
        };
        pub(crate) fn self_metrics(&self) -> u8 = match self {
            Self::Direct(_) => 0, Self::Expr(expr) => expr.self_metrics(),
        };
        fn selector(&self) -> Option<(PathId, ValueKey)> = match self {
            Self::Direct(_) => None, Self::Expr(expr) => expr.selector(),
        };
    }
}

struct MountInput {
    surface: NodeId,
    surface_generation: Arc<AtomicU64>,
    seat: SeatId,
    seat_generation: u64,
    profile: InputProfilePaths,
    motion: PathId,
    roles: Vec<MountInputRole>,
}

struct MountInputRole {
    name: SmolStr,
    binding: Arc<InputRoleBinding>,
    profile: InputProfilePaths,
    seat_generation: u64,
}

impl MountRuntime {
    fn effect_seat(&self, tree: &UiTree, role: Option<&str>) -> Option<SeatId> {
        let (seat, generation) = if let Some(role) = role {
            let role = self
                .input
                .as_ref()?
                .roles
                .iter()
                .find(|entry| entry.name == role)?;
            (role.binding.seat(), role.seat_generation)
        } else {
            self.input.as_ref().map_or((SeatId::PRIMARY, 0), |input| {
                (input.seat, input.seat_generation)
            })
        };
        (tree.input_seat_generation(seat) == generation).then_some(seat)
    }
}

#[derive(Clone, Copy)]
struct InputProfilePaths([PathId; 3]);

#[derive(Clone, Copy)]
enum InputProfileValue {
    Text(&'static str),
    Bool(bool),
}

impl InputProfileValue {
    fn into_value(self) -> UiValue {
        match self {
            Self::Text(text) => Str(text.into()),
            Self::Bool(value) => Bool(value),
        }
    }

    fn matches(self, current: Option<&UiValue>) -> bool {
        match self {
            Self::Text(text) => current.and_then(UiValue::as_str) == Some(text),
            Self::Bool(value) => current.and_then(UiValue::as_bool) == Some(value),
        }
    }
}

impl InputProfilePaths {
    fn path(self, field: &str) -> Option<PathId> {
        let index = match field {
            "device" => 0,
            "glyph-family" => 1,
            "engaged" => 2,
            _ => return None,
        };
        Some(self.0[index])
    }

    fn values(tree: &UiTree, surface: NodeId, seat: SeatId) -> [InputProfileValue; 3] {
        [
            InputProfileValue::Text(tree.input_device_on(surface, seat).as_str()),
            InputProfileValue::Text(tree.controller_glyph_family_for_seat(seat).as_str()),
            InputProfileValue::Bool(tree.gamepad_engaged_for_seat(seat)),
        ]
    }
}

type LocalAddress = (PathId, Option<VectorChannel>);

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct ValueField {
    pub(crate) ordinal: usize,
    pub(crate) name: Option<SmolStr>,
}

impl ValueField {
    fn get<'a>(&self, value: &'a UiValue) -> Option<&'a UiValue> {
        match value {
            UiValue::List(values) => values.get(self.ordinal),
            UiValue::Object(values) => values.get(self.name.as_deref()?),
            _ => None,
        }
    }

    pub(crate) fn replace(
        fields: &[Self],
        mut value: UiValue,
        replacement: UiValue,
    ) -> Option<UiValue> {
        let mut destination = &mut value;
        for (index, field) in fields.iter().enumerate() {
            destination = match destination {
                UiValue::List(values) => Arc::make_mut(values).get_mut(field.ordinal)?,
                UiValue::Object(values) => Arc::make_mut(values).get_mut(field.name.as_deref()?)?,
                vector if index + 1 == fields.len() && vector.as_vector().is_some() => {
                    *vector =
                        VectorChannel::from_index(field.ordinal)?.merge(vector, &replacement)?;
                    return Some(value);
                }
                _ => return None,
            };
        }
        *destination = replacement;
        Some(value)
    }
}

struct ValueLens {
    owner: Option<MountToken>,
    base: PathId,
    fields: SmallVec<[ValueField; 2]>,
}

impl ValueLens {
    fn vector_input<'a>(&self, base: &'a UiValue) -> Option<(&'a UiValue, VectorChannel)> {
        let (last, prefix) = self.fields.split_last()?;
        let component = VectorChannel::from_index(last.ordinal)?;
        let value = prefix
            .iter()
            .try_fold(base, |value, field| field.get(value))?;
        value.as_vector()?.get(component.index())?;
        Some((value, component))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct LocalEditOwner {
    tree: TreeId,
    source: NodeId,
    seat: SeatId,
    tx: TransactionId,
}

#[derive(Clone)]
struct LocalEdit {
    owner: LocalEditOwner,
    occupant: Option<OccupantId>,
    baseline: UiValue,
    version_path: PathId,
    revision: u64,
    current: UiValue,
}

pub(crate) fn next_id() -> u64 {
    NEXT_ID.fetch_add(1, Ordering::Relaxed)
}

impl TreeSubscriptions {
    accessors! {
        fn new(tree: &UiTree) -> Self = Self { nodes: SparseSecondaryMap::new(), subs: Subscriptions::default(), removed: tree.removal_cursor() };
        fn unsubscribe(&mut self, node: NodeId) -> () = {
            if let Some(links) = self.nodes.remove(node) { self.subs.remove_node_bindings(node, links); }
        };
        fn prune(&mut self, tree: &UiTree) -> () = {
            match tree.drain_removals(&mut self.removed) {
                Ok(removed) => for node in removed {
                    if let Some(links) = self.nodes.remove(node) { self.subs.remove_node_bindings(node, links); }
                },
                Err(_) => self.nodes.retain(|node, links| {
                    let live = tree.kind(node).is_some();
                    if !live { self.subs.remove_node_bindings(node, mem::take(links)); }
                    live
                }),
            }
        };
    }
}
impl Computed {
    accessors! {
        pub(crate) fn new(expr: Expr, limit: Option<usize>, span: SourceSpan) -> Self = Self {
            buffered: BufferedFormat::compile(&expr),
            expr, max_string_bytes: limit.unwrap_or(usize::MAX),
            span: limit.map_or(SourceSpan::default(), |_| span),
            authored: false,
        };
    }
}
impl BindingReaders {
    accessors! {
        fn bucket(&mut self, key: Option<ValueKey>) -> &mut Readers = match key {
            Some(key) => self.selectors.entry(key).or_default(), None => &mut self.direct,
        };
    }
}
impl Binding {
    fn is_focus_request(&self) -> bool {
        self.effect.is_some()
    }

    fn layout_focus(&self) -> bool {
        self.is_focus_request() && self.expr.self_metrics() != 0
    }

    fn read_effect(
        &mut self,
        state: &StoreState,
        scratch: &mut EvalScratch,
        faults: &mut EvaluationFaultCounts,
        privacy_generation: u64,
        inputs: (usize, NodeMetrics),
    ) -> Option<UiValue> {
        if self.privacy_generation != privacy_generation {
            self.privacy_generation = privacy_generation;
            self.previous = None;
        }
        if self.expr.dependencies().any(|path| state.is_redacted(path)) {
            self.previous = None;
            return None;
        }
        match state.eval_binding(&self.expr, scratch, self.previous.as_ref(), inputs) {
            Ok(value) => Some(value),
            Err(EvalError::Arithmetic(fault)) => {
                faults.record(fault);
                None
            }
            Err(_) => None,
        }
    }

    accessors! {
        fn sources(&self) -> impl Iterator<Item = (PathId, Option<ValueKey>)> + '_ = self.expr.dependencies().map(|path| {
            let key = self.selector.as_ref().filter(|(id, _)| *id == path);
            (path, key.map(|(_, key)| key.clone()))
        });
    }
    fn enqueue(
        &mut self,
        id: BindingId,
        work: &mut FxHashMap<MountToken, Vec<BindingId>>,
        refresh: Refresh,
    ) {
        let pending = self.pending.get_or_insert_with(|| {
            work.entry(self.owner).or_default().push(id);
            Unchanged
        });
        *pending = match (*pending, refresh) {
            (Forced, _)
            | (_, Forced)
            | (Layout | PlacementCleared, Toggle)
            | (Toggle, Layout | PlacementCleared) => Forced,
            (Toggle, Toggle) => Unchanged,
            (PlacementCleared, _) | (_, PlacementCleared) => PlacementCleared,
            (Layout, Layout) => Layout,
            (Unchanged, next) | (next, Unchanged) => next,
        };
    }
}
impl LayoutReading {
    fn metrics(self) -> NodeMetrics {
        NodeMetrics {
            layout: self.layout,
            available: self.placement.map(|sample| sample.available_size),
        }
    }

    fn changes(self, previous: Self) -> u8 {
        let mut changed = self.metrics().changes(previous.metrics());
        if let (Some(next), Some(old)) = (self.placement, previous.placement)
            && (next.opening, next.surface) != (old.opening, old.surface)
        {
            changed |= NodeMetrics::PLACEMENT;
        }
        changed
    }

    fn binding_metrics(mut self, tree: &UiTree, node: NodeId) -> NodeMetrics {
        self.placement = self.placement.filter(|sample| {
            tree.layer_surface(node) == Some(sample.surface)
                && tree.opening_id(node) == Some(sample.opening)
        });
        self.metrics()
    }
}
impl LayoutSample {
    fn read(&self, tree: &UiTree, node: NodeId) -> LayoutReading {
        LayoutReading {
            layout: if self.mask & NodeMetrics::LAYOUT != 0 {
                tree.layout_metrics(node)
            } else {
                [0.0; 4]
            },
            placement: if self.mask & NodeMetrics::PLACEMENT != 0 {
                match tree.placement_status(node) {
                    Some(PlacementStatus::Placed(placed)) => {
                        tree.opening_id(node).map(|opening| PlacementSample {
                            opening,
                            surface: placed.surface,
                            available_size: placed.available_size,
                        })
                    }
                    // An unrelated surface can settle while this opening is still pending.
                    Some(PlacementStatus::Pending) => self.settled.placement,
                    Some(PlacementStatus::Hidden | PlacementStatus::Unprojectable) | None => None,
                }
            } else {
                None
            },
        }
    }

    fn unread(&self, binding: &Binding, revision: u64, changed: u8) -> u8 {
        let delivered = if self.feedback_revision == revision {
            self.delivered
                .iter()
                .find(|(prop, _)| *prop == binding.prop)
                .map_or(0, |(_, bits)| *bits)
        } else {
            0
        };
        binding.expr.self_metrics() & changed & !delivered
    }

    fn deliver(&mut self, prop: &SmolStr, bits: u8) {
        if let Some((_, delivered)) = self.delivered.iter_mut().find(|(name, _)| name == prop) {
            *delivered |= bits;
        } else {
            self.delivered.push((prop.clone(), bits));
        }
    }
}
impl Subscriptions {
    fn changed_for(
        &mut self,
        path: PathId,
        old: Option<&UiValue>,
        values: ValueSlots<'_>,
        include: impl Fn(MountToken) -> bool,
    ) {
        let Some(readers) = self.paths.get(&path) else {
            return;
        };
        for &(id, _) in &readers.direct {
            if include(self.bindings[id].owner) {
                self.bindings[id].enqueue(id, &mut self.work, Forced);
            }
        }
        if readers.selectors.is_empty() {
            return;
        }
        let before = old.and_then(|value| ValueKey::selector_key(value).ok());
        let after = ValueKey::selector_key(value_at(values, path)).ok();
        if before != after {
            for key in [before, after].into_iter().flatten() {
                for &(id, _) in readers.selectors.get(&key).into_iter().flatten() {
                    if include(self.bindings[id].owner) {
                        self.bindings[id].enqueue(id, &mut self.work, Toggle);
                    }
                }
            }
        }
    }

    accessors! {
        fn changed(&mut self, path: PathId, old: Option<&UiValue>) -> () = {
            if let Some(readers) = self.paths.get(&path) {
                for &(id, _) in &readers.direct { self.bindings[id].enqueue(id, &mut self.work, Forced); }
                if !readers.selectors.is_empty() {
                    self.selected_before.entry(path).or_insert_with(|| old.and_then(|value| ValueKey::selector_key(value).ok()));
                }
            }
        };
        fn select(&mut self, path: PathId, before: Option<ValueKey>, value: &UiValue) -> () = {
            let after = ValueKey::selector_key(value).ok();
            if before != after && let Some(readers) = self.paths.get(&path) {
                for key in [before, after].into_iter().flatten() {
                    for &(id, _) in readers.selectors.get(&key).into_iter().flatten() {
                        self.bindings[id].enqueue(id, &mut self.work, Toggle);
                    }
                }
            }
        };
        fn settle_selection(&mut self, values: ValueSlots<'_>) -> () = {
            let mut pending = mem::take(&mut self.selected_before);
            for (path, before) in pending.drain() { self.select(path, before, value_at(values, path)); }
            self.selected_before = pending;
        };
        // Flush before replacing a seed so queued deltas describe changes after that seed.
        fn settle_binding(&mut self, expr: &BindingExpr, values: ValueSlots<'_>) -> () = {
            if let Some((path, _)) = expr.selector() && let Some(before) = self.selected_before.remove(&path) {
                self.select(path, before, value_at(values, path));
            }
        };
        fn seed(&mut self, id: BindingId, seed: Option<UiValue>, privacy_generation: u64) -> () = {
            let binding = &mut self.bindings[id];
            if let Some(value) = seed {
                if let Some(pending) = &mut binding.pending { *pending = Unchanged; }
                binding.previous = Some(value);
                binding.privacy_generation = privacy_generation;
            } else if binding.previous.is_none() { binding.enqueue(id, &mut self.work, Forced); }
        };
        fn insert(&mut self, node: NodeId, owner: MountToken, (prop, expr, seed): BindingInput, values: ValueSlots<'_>, (is_presence, privacy_generation, effect): (bool, u64, Option<BindingEffect>)) -> Option<BindingId> = {
            expr.dependencies().all(|path| values.contains(path)).then_some(())?;
            let id = self.bindings.insert(Binding {
                node,
                prop,
                selector: expr.selector(),
                expr,
                readers: SmallVec::new(),
                previous: None,
                privacy_generation,
                pending: None,
                owner,
                is_presence,
                effect: effect.map(Box::new),
            });
            let binding = &mut self.bindings[id];
            binding.readers = binding
                .sources()
                .enumerate()
                .map(|(back, (path, key))| {
                    let bucket = self.paths.entry(path).or_default().bucket(key);
                    bucket.push((id, back));
                    bucket.len() - 1
                })
                .collect();
            self.seed(id, seed, privacy_generation);
            if self.bindings[id].layout_focus() { self.focus_metrics += 1; }
            Some(id)
        };
    }
    fn track_layout(&mut self, node: NodeId, links: &NodeSubscriptions) {
        let mask = links
            .bindings
            .iter()
            .fold(0, |mask, &id| mask | self.bindings[id].expr.self_metrics());
        if mask != 0 {
            let sample = self
                .layout
                .entry(links.owner)
                .or_default()
                .entry(node)
                .expect("live binding node")
                .or_default();
            if mask & !sample.mask != 0 {
                sample.settled_revision = u64::MAX;
            }
            sample.mask = mask;
        } else {
            self.remove_layout(node, links.owner);
        }
    }

    fn remove_layout(&mut self, node: NodeId, owner: MountToken) {
        if let Some(samples) = self.layout.get_mut(&owner) {
            samples.remove(node);
            if samples.is_empty() {
                self.layout.remove(&owner);
            }
        }
    }

    fn poll_layout(
        &mut self,
        tree: &UiTree,
        nodes: &SparseSecondaryMap<NodeId, NodeSubscriptions>,
        owner: Option<MountToken>,
    ) {
        let settled_revision = tree.settled_layout_revision();
        let feedback_revision = tree.layout_feedback_revision();
        for (mount, samples) in &mut self.layout {
            if owner.is_some_and(|owner| owner != *mount) {
                continue;
            }
            for (node, sample) in samples {
                if sample.settled_revision == settled_revision {
                    continue;
                }
                sample.settled_revision = settled_revision;
                let reading = sample.read(tree, node);
                let changed = reading.changes(sample.settled);
                sample.settled = reading;
                if sample.feedback_revision != feedback_revision {
                    sample.feedback_revision = feedback_revision;
                    sample.delivered.clear();
                }
                if changed != 0 {
                    for &id in &nodes[node].bindings {
                        let binding = &mut self.bindings[id];
                        let unread = sample.unread(binding, feedback_revision, changed);
                        if unread != 0 {
                            if !binding.is_focus_request() {
                                sample.deliver(&binding.prop, unread);
                            }
                            let refresh = if reading.placement.is_none()
                                && unread & NodeMetrics::PLACEMENT != 0
                            {
                                PlacementCleared
                            } else {
                                Layout
                            };
                            binding.enqueue(id, &mut self.work, refresh);
                        }
                    }
                }
            }
        }
    }

    fn remove_node_bindings(&mut self, node: NodeId, links: NodeSubscriptions) {
        self.remove_layout(node, links.owner);
        self.focus_requests.remove(&node);
        for id in links.bindings {
            self.remove_binding(id);
        }
    }
    fn remove_binding(&mut self, id: BindingId) {
        let binding = self.bindings.remove(id).expect("registered binding");
        if binding.layout_focus() {
            self.focus_metrics -= 1;
        }
        if binding.is_focus_request() {
            self.focus_requests.remove(&binding.node);
        }
        for ((path, key), &index) in binding.sources().zip(&binding.readers) {
            let groups = self.paths.get_mut(&path).expect("indexed path");
            let readers = groups.bucket(key.clone());
            readers.swap_remove(index);
            if let Some(&(moved, back)) = readers.get(index) {
                self.bindings[moved].readers[back] = index;
            } else if readers.is_empty()
                && let Some(key) = key
            {
                groups.selectors.remove(&key);
            }
            if groups.direct.is_empty() && groups.selectors.is_empty() {
                self.paths.remove(&path);
                self.selected_before.remove(&path);
            }
        }
    }
}

#[derive(Clone, Copy)]
struct PublishedSurfaceEnvironment {
    paths: [PathId; SURFACE_ENV_NAMES.len()],
    last: Option<SurfaceEnvironment>,
    metrics_published: bool,
    preferences_published: bool,
}

struct SurfaceRemovals {
    cursor: RemovalCursor,
    surfaces: usize,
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

    /// The current atomic publication guard, if any. An idle store can accept the next batch.
    pub fn publication_stage(&self) -> Option<(PublishBatchId, PublicationStage)> {
        self.batch.as_ref().map(|batch| (batch.id, batch.stage))
    }

    pub(crate) fn begin_publication(&mut self) -> Publication<'_> {
        assert!(self.batch.is_none(), "nested frame publication");
        self.reap_dropped_mounts();
        let mut batch = mem::take(&mut self.batch_buffer);
        batch.id = PublishBatchId(next_id());
        batch.stage = PublicationStage::PhaseAStaging;
        self.batch = Some(batch);
        Publication(self)
    }

    pub(crate) fn admit_row_overlay_growth(
        &mut self,
        mount: (TreeId, NodeId),
        growth: usize,
        check: impl FnOnce(usize) -> Result<(), fret_core::TreeError>,
    ) -> Result<(), fret_core::TreeError> {
        let batch = self.batch.as_mut().expect("staged frame publication");
        let total = batch
            .row_overlay_growth
            .get(&mount)
            .copied()
            .unwrap_or_default()
            .saturating_add(growth);
        check(total)?;
        batch.row_overlay_growth.insert(mount, total);
        Ok(())
    }

    pub(crate) fn start_atomic_publish(
        &mut self,
        closing_layers: impl IntoIterator<Item = NodeId>,
    ) {
        let batch = self.batch.as_mut().expect("staged frame publication");
        batch.stage = PublicationStage::PhaseBAtomicPublish;
        batch.closing_layers.extend(closing_layers);
        let mut checkpoints = mem::take(&mut batch.checkpoints);
        let mut notifications = mem::take(&mut batch.notifications);
        for checkpoint in checkpoints.drain(..) {
            self.commit_checkpoint(checkpoint);
        }
        for (path, (old, changed)) in notifications.drain() {
            self.notify(path, Some(&old), changed);
        }
        let batch = self.batch.as_mut().expect("publishing batch");
        batch.checkpoints = checkpoints;
        batch.notifications = notifications;
    }

    pub(crate) fn closing_layers(&self) -> &[NodeId] {
        self.batch
            .as_ref()
            .map_or(&[], |batch| &batch.closing_layers)
    }

    pub(crate) fn set_closing_layers(&mut self, layers: impl IntoIterator<Item = NodeId>) {
        let closing = &mut self
            .batch
            .as_mut()
            .expect("active publication")
            .closing_layers;
        closing.clear();
        closing.extend(layers);
    }

    pub(crate) fn finish_publication(&mut self, tree: &mut UiTree) -> PublishBatchId {
        self.finish_publication_for([tree])
    }

    pub(crate) fn finish_publication_for<'tree>(
        &mut self,
        trees: impl IntoIterator<Item = &'tree mut UiTree>,
    ) -> PublishBatchId {
        let mut batch = self.batch.take().expect("active frame publication");
        for mount in batch.new_mounts.drain() {
            self.remove_mount(mount);
        }
        if let Some(ingress) = &mut self.ingress {
            ingress.finish(true);
        }
        for tree in trees {
            tree.record_diagnostic(FrameDiagnosticRecord::PublicationBatch {
                batch_id: batch.id.0,
                committed: true,
                rejected_mounts: 0,
            });
        }
        let id = batch.id;
        self.recycle_batch(batch);
        id
    }

    pub(crate) fn reject_publication(&mut self, tree: &mut UiTree) {
        self.reject_publication_for([tree]);
    }

    pub(crate) fn reject_publication_for<'tree>(
        &mut self,
        trees: impl IntoIterator<Item = &'tree mut UiTree>,
    ) {
        let batch = self.discard_publication().expect("staged publication");
        for tree in trees {
            tree.record_diagnostic(FrameDiagnosticRecord::PublicationBatch {
                batch_id: batch.0,
                committed: false,
                rejected_mounts: 1,
            });
        }
    }

    fn discard_publication(&mut self) -> Option<PublishBatchId> {
        let mut batch = self.batch.take()?;
        self.publication = None;
        if let Some(journal) = self.journal.take() {
            self.rollback_checkpoint(journal);
        }
        for checkpoint in batch.checkpoints.drain(..).rev() {
            self.rollback_checkpoint(checkpoint);
        }
        for mount in batch.new_mounts.drain() {
            self.remove_mount(mount);
        }
        if let Some(ingress) = &mut self.ingress {
            ingress.finish(batch.stage == PublicationStage::PhaseBAtomicPublish);
        }
        let id = batch.id;
        self.recycle_batch(batch);
        Some(id)
    }

    fn recycle_batch(&mut self, mut batch: PublicationBatch) {
        batch.notifications.clear();
        batch.changed_at.clear();
        batch.gpu.clear();
        batch.row_overlay_growth.clear();
        batch.action_projections.clear();
        batch.closing_layers.clear();
        batch.revision = 0;
        self.batch_buffer = batch;
    }

    pub(crate) fn remember_local_receipts(
        &mut self,
        tree: &UiTree,
        settlements: &[crate::frame::EditSettlement],
    ) {
        if settlements.is_empty() {
            return;
        }
        let receipts = self.local_receipts.entry(tree.id()).or_default();
        receipts.retain(|receipt| receipt.occupant.is_live_in(tree));
        for &receipt in settlements
            .iter()
            .filter(|receipt| receipt.occupant.is_live_in(tree))
        {
            if let Some(previous) = receipts
                .iter_mut()
                .find(|previous| previous.occupant == receipt.occupant)
            {
                *previous = receipt;
            } else {
                receipts.push(receipt);
            }
        }
    }

    /// Claims a mounted local edit's receipt after the store publishes it.
    pub fn take_edit_settlement(
        &mut self,
        tree: TreeId,
        tx: TransactionId,
    ) -> Option<crate::frame::EditSettlement> {
        let outcomes = self.local_receipts.get_mut(&tree)?;
        let index = outcomes.iter().position(|outcome| outcome.tx == tx)?;
        Some(outcomes.swap_remove(index))
    }

    /// Reads the latest retained receipt for an edit, before its controller claims it.
    pub fn edit_settlement(
        &self,
        tree: TreeId,
        tx: TransactionId,
    ) -> Option<crate::frame::EditSettlement> {
        self.local_receipts
            .get(&tree)?
            .iter()
            .copied()
            .find(|receipt| receipt.tx == tx)
    }

    /// Reads one member's local receipt, including in edits shared by several controls.
    pub fn edit_settlement_for(
        &self,
        occupant: OccupantId,
        tx: TransactionId,
    ) -> Option<crate::frame::EditSettlement> {
        self.local_receipts
            .get(&occupant.tree)?
            .iter()
            .copied()
            .find(|receipt| receipt.tx == tx && receipt.occupant == occupant)
    }

    /// Claims one member's local receipt, including in edits shared by several controls.
    pub fn take_edit_settlement_for(
        &mut self,
        occupant: OccupantId,
        tx: TransactionId,
    ) -> Option<crate::frame::EditSettlement> {
        let receipts = self.local_receipts.get_mut(&occupant.tree)?;
        let index = receipts
            .iter()
            .position(|receipt| receipt.tx == tx && receipt.occupant == occupant)?;
        Some(receipts.swap_remove(index))
    }

    /// Whether the next publication has input, ingress writes, or receipts to release.
    pub fn has_pending_publication(&self, tree: &UiTree) -> bool {
        tree.has_input_output()
            || self.has_pending_ingress()
            || self.deferred_frame_actions.contains_key(&tree.id())
            || self
                .confirmation_decisions
                .iter()
                .any(|(request, _)| request.event.source_occupant().tree == tree.id())
            || self.published_begins.iter().any(|(&(owner, _), begins)| {
                owner == tree.id() && begins.iter().any(|begin| !begin.is_live(tree))
            })
    }

    pub(crate) fn staged_revision(&self) -> u64 {
        self.batch.as_ref().expect("staged publication").revision
    }

    pub(crate) fn restart_mount_admission(&mut self) {
        let batch = self.batch.as_mut().expect("staged publication");
        batch.gpu.clear();
        batch.row_overlay_growth.clear();
    }

    pub(crate) fn staged_paths_since(&self, revision: u64) -> impl Iterator<Item = PathId> + '_ {
        self.batch.iter().flat_map(move |batch| {
            batch
                .changed_at
                .iter()
                .filter_map(move |(&path, &at)| (at > revision).then_some(path))
        })
    }

    pub(crate) fn advance_frame(
        &mut self,
        tree: &mut UiTree,
        input: crate::frame::SurfaceFrameInput,
    ) {
        if let Some(clock) = input.clock() {
            input.catch_up_motion(tree);
            let _ = tree.tick_animations_domains_for_frame(clock.frame_epoch, 0.0, 0.0);
        } else if let Some(epoch) = input.frame_epoch() {
            let _ = tree.tick_animations_for_frame(epoch, input.delta_seconds);
        } else {
            let _ = tree.tick_animations(input.delta_seconds);
        }
        // A drained cue queue can accept pending markers at the existing time sample.
        self.advance_choreography(tree);
        self.bundle_choreography
            .advance(tree, &self.state.actions, self.privacy_generation);
    }

    fn advance_choreography(&mut self, tree: &mut UiTree) {
        let tree_id = tree.id();
        let wakes = &mut self.choreography_wakes;
        let ran = self
            .choreography
            .advance(tree, &mut self.state.actions, self.privacy_generation);
        if !ran {
            wakes.retain(|&(owner, _), _| owner != tree_id);
            return;
        }
        // The choreography store reports whether anything ran. Reuse that time sample
        // to distinguish settled playbacks from mounts that still need a frame.
        for (&token, mount) in &self.mounts {
            if mount.tree != tree_id {
                continue;
            }
            let key = (tree_id, token);
            let surface = mount.gpu.0;
            let Some(owner) = tree.occupant_id(surface) else {
                wakes.remove(&key);
                continue;
            };
            let mut playback = self.choreography.take(tree_id, token);
            let pending = playback.advance(tree, &mut self.state.actions, self.privacy_generation);
            self.choreography.put(tree_id, token, playback);
            if !pending {
                wakes.remove(&key);
                continue;
            }
            let demand = WakeDemand::ContinuousFrame;
            if wakes
                .get(&key)
                .is_some_and(|(root, wake)| *root == surface && wake.update(demand, None))
            {
                continue;
            }
            if let Some(wake) = tree.register_scoped_wake(
                surface,
                owner,
                WakeReason::Custom("choreography"),
                demand,
                None,
            ) {
                wakes.insert(key, (surface, wake));
            }
        }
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

    pub(crate) fn publish_mount<T>(
        &mut self,
        owner: MountToken,
        tree: TreeId,
        notifications: MountNotifications,
        publish: impl FnOnce(&mut Self) -> T,
    ) -> T {
        let outer = self.publication.take();
        self.publication = Some(MountPublication {
            owner,
            tree,
            notifications: FxHashMap::default(),
        });
        for (path, (old, changed)) in notifications {
            self.notify(path, Some(&old), changed);
        }
        let result = publish(self);
        if let Some(batch) = &mut self.batch {
            batch.new_mounts.remove(&owner);
        }
        let publication = self.publication.take().expect("active mount publication");
        self.publication = outer;
        for (path, (old, changed)) in publication.notifications {
            if self.publication.is_some() {
                self.notify(path, Some(&old), changed);
                continue;
            }
            let values = self.state.value_slots();
            self.trees.retain(|&id, subs| {
                if !subs.removed.is_live() {
                    return false;
                }
                if id == tree {
                    subs.subs
                        .changed_for(path, Some(&old), values, |token| token != owner);
                } else {
                    subs.subs.changed(path, Some(&old));
                }
                true
            });
            self.notify_watches(path, changed, |token| token != owner);
        }
        result
    }

    /// Aggregate presentation faults without expression values or private source locations.
    pub fn evaluation_faults(&self) -> EvaluationFaultCounts {
        self.evaluation_faults
    }

    pub(crate) fn record_presentation_fault(&mut self, fault: crate::expr::EvalFault) {
        self.evaluation_faults.record(fault);
    }

    pub(crate) fn record_animation_delay_faults(&mut self, count: u64) {
        let faults = &mut self.evaluation_faults.animation_delay_out_of_range;
        *faults = faults.saturating_add(count);
    }

    pub(crate) fn queue_focus_request(
        &mut self,
        tree: &UiTree,
        node: NodeId,
        request: crate::patch::FocusRequest,
    ) {
        self.trees
            .entry(tree.id())
            .or_insert_with(|| TreeSubscriptions::new(tree))
            .subs
            .focus_requests
            .insert(node, request);
    }

    pub(crate) fn cancel_focus_request(&mut self, tree: TreeId, node: NodeId) {
        if let Some(bindings) = self.trees.get_mut(&tree) {
            bindings.subs.focus_requests.remove(&node);
        }
    }

    pub(crate) fn settle_focus_requests(
        &mut self,
        tree: &mut UiTree,
        surface: Option<NodeId>,
    ) -> bool {
        let Some(bindings) = self.trees.get(&tree.id()) else {
            return false;
        };
        if bindings.subs.focus_metrics != 0 {
            self.flush_binding_phase(tree, 0, None, BindingPhase::LayoutFocus(surface));
        }
        let mut ready = SmallVec::<[_; 4]>::new();
        if let Some(bindings) = self.trees.get_mut(&tree.id()) {
            bindings.subs.focus_requests.retain(|_, request| {
                if !request.is_live(tree) {
                    return false;
                }
                if surface.is_none_or(|surface| surface == request.surface.node)
                    && tree.has_settled_surface_layout(request.surface.node)
                {
                    ready.push(*request);
                    false
                } else {
                    true
                }
            });
        }
        crate::patch::settle_focus(tree, ready)
    }

    /// Reports whether a settled layout can refresh a binding on the given surface.
    pub fn has_pending_layout_feedback(&self, tree: &UiTree, surface: NodeId) -> bool {
        self.pending_layout_feedback(tree, surface, false)
    }

    pub(crate) fn pending_layout_feedback(
        &self,
        tree: &UiTree,
        surface: NodeId,
        proved: bool,
    ) -> bool {
        let Some(TreeSubscriptions { nodes, subs, .. }) = self.trees.get(&tree.id()) else {
            return false;
        };
        let settled = tree.settled_layout_revision();
        let revision = tree.layout_feedback_revision();
        subs.layout.iter().any(|(owner, samples)| {
            let containers = self
                .mounts
                .get(owner)
                .map(|mount| &mount.changes.proved_containers);
            if proved && containers.is_none_or(FxHashSet::is_empty) {
                return false;
            }
            samples.iter().any(|(node, sample)| {
                if sample.settled_revision == settled
                    || proved && !containers.is_some_and(|containers| containers.contains(&node))
                {
                    return false;
                }
                let reading = sample.read(tree, node);
                let mut changed = reading.changes(sample.settled);
                if changed & NodeMetrics::LAYOUT != 0 && tree.interaction_root(node) != surface {
                    changed &= !NodeMetrics::LAYOUT;
                }
                if changed & NodeMetrics::PLACEMENT != 0
                    && reading
                        .placement
                        .or(sample.settled.placement)
                        .is_none_or(|placement| placement.surface != surface)
                {
                    changed &= !NodeMetrics::PLACEMENT;
                }
                changed != 0
                    && tree.kind(node).is_some()
                    && nodes[node].bindings.iter().any(|&id| {
                        let binding = &subs.bindings[id];
                        let unread = sample.unread(binding, revision, changed);
                        unread != 0
                            && (binding_can_run(tree, binding, &self.mounts)
                                || unread & NodeMetrics::PLACEMENT != 0
                                    && reading.placement.is_none()
                                    && !binding_exiting(tree, node))
                    })
            })
        })
    }

    pub(crate) fn layout_feedback_bound(&self, tree: &UiTree) -> usize {
        let Some(TreeSubscriptions { nodes, subs, .. }) = self.trees.get(&tree.id()) else {
            return 0;
        };
        subs.layout
            .keys()
            .filter_map(|owner| self.mounts.get(owner))
            .flat_map(|mount| mount.changes.proved_containers.iter())
            .filter_map(|&node| nodes.get(node))
            .map(|node| {
                node.bindings
                    .iter()
                    .map(|&id| subs.bindings[id].expr.self_metrics().count_ones() as usize)
                    .sum::<usize>()
            })
            .sum()
    }

    /// Maximum collection members exposed by a bounded inspection.
    pub const INSPECT_COLLECTION_LIMIT: usize = 50;

    pub(crate) fn register_mount_input(
        &mut self,
        tree: &UiTree,
        token: MountToken,
        surface: NodeId,
        seat: SeatId,
        roles: &[(SmolStr, SeatId)],
    ) {
        if self
            .mounts
            .get(&token)
            .is_none_or(|mount| mount.input.is_some())
        {
            return;
        }
        let reduced_motion = self.surface_reduced_motion(tree, surface);
        let mut allocate = |value| {
            let (path, index) = self.state.interner.insert_anonymous();
            self.init_path_slot(
                path,
                index,
                PathState {
                    origin: Token,
                    initialized: true,
                    ..Default::default()
                },
                value,
            );
            if self.journal.is_none() {
                self.mounts
                    .get_mut(&token)
                    .expect("active mount")
                    .owned_paths
                    .insert(path);
            }
            path
        };
        let motion = allocate(Bool(reduced_motion));
        let mut profile = |seat| {
            InputProfilePaths(
                InputProfilePaths::values(tree, surface, seat)
                    .map(|value| allocate(value.into_value())),
            )
        };
        let primary = profile(seat);
        let roles = roles
            .iter()
            .map(|(role, seat)| MountInputRole {
                name: role.clone(),
                binding: Arc::new(InputRoleBinding::new(*seat)),
                profile: profile(*seat),
                seat_generation: tree.input_seat_generation(*seat),
            })
            .collect();
        self.mounts.get_mut(&token).expect("active mount").input = Some(MountInput {
            surface,
            surface_generation: Arc::default(),
            seat,
            seat_generation: tree.input_seat_generation(seat),
            profile: primary,
            motion,
            roles,
        });
        if let Some(journal) = &mut self.journal {
            debug_assert_eq!(journal.mount, token);
            journal.input_registered = true;
        }
    }

    pub(crate) fn set_mount_input_surface(
        &mut self,
        tree: &UiTree,
        token: MountToken,
        surface: NodeId,
    ) {
        let Some(input) = self
            .mounts
            .get_mut(&token)
            .and_then(|mount| mount.input.as_mut())
        else {
            return;
        };
        if input.surface == surface {
            return;
        }
        input.surface = surface;
        input.surface_generation.fetch_add(1, Ordering::Relaxed);
        let routes: SmallVec<[_; 4]> = std::iter::once((input.profile, input.seat))
            .chain(
                input
                    .roles
                    .iter()
                    .map(|role| (role.profile, role.binding.seat())),
            )
            .collect();
        let motion = input.motion;
        for (path, seat) in routes {
            self.update_input_binding(tree, surface, seat, path, true);
        }
        self.set_source(motion, Bool(self.surface_reduced_motion(tree, surface)));
    }

    fn surface_reduced_motion(&self, tree: &UiTree, surface: NodeId) -> bool {
        self.surface_env
            .get(&(tree.id(), surface))
            .and_then(|env| env.last?.reduced_motion)
            .unwrap_or_else(|| tree.reduced_motion())
    }

    pub(crate) fn has_input_role(&self, token: MountToken, name: &str) -> bool {
        self.mount_input_role_seat(token, name).is_some()
    }

    fn mount_input_role(&self, token: MountToken, name: &str) -> Option<&MountInputRole> {
        self.mounts
            .get(&token)?
            .input
            .as_ref()?
            .roles
            .iter()
            .find(|role| role.name == name)
    }

    pub(crate) fn mount_input_role_seat(&self, token: MountToken, name: &str) -> Option<SeatId> {
        Some(self.mount_input_role(token, name)?.binding.seat())
    }

    #[cfg(feature = "source")]
    pub(crate) fn mount_input_roles(&self, token: MountToken) -> Vec<(SmolStr, SeatId)> {
        self.mounts
            .get(&token)
            .and_then(|mount| mount.input.as_ref())
            .into_iter()
            .flat_map(|input| &input.roles)
            .map(|role| (role.name.clone(), role.binding.seat()))
            .collect()
    }

    #[cfg(feature = "source")]
    pub(crate) fn mount_input_role_stamps(&self, token: MountToken) -> Vec<(SmolStr, SeatId, u64)> {
        self.mounts
            .get(&token)
            .and_then(|mount| mount.input.as_ref())
            .into_iter()
            .flat_map(|input| &input.roles)
            .map(|role| (role.name.clone(), role.binding.seat(), role.seat_generation))
            .collect()
    }

    #[cfg(feature = "source")]
    pub(crate) fn mount_presentation_seat_stamp(&self, token: MountToken) -> (SeatId, u64) {
        self.mounts
            .get(&token)
            .and_then(|mount| mount.input.as_ref())
            .map_or((SeatId::PRIMARY, 0), |input| {
                (input.seat, input.seat_generation)
            })
    }

    pub(crate) fn live_mount_input_role_seat(
        &self,
        tree: &UiTree,
        token: MountToken,
        name: &str,
    ) -> Option<SeatId> {
        let role = self.mount_input_role(token, name)?;
        let seat = role.binding.seat();
        (tree.input_seat_generation(seat) == role.seat_generation).then_some(seat)
    }

    pub(crate) fn set_mount_input_seat(&mut self, tree: &UiTree, token: MountToken, seat: SeatId) {
        if let Some(input) = self
            .mounts
            .get_mut(&token)
            .and_then(|mount| mount.input.as_mut())
        {
            let changed = input.seat != seat;
            input.seat = seat;
            input.seat_generation = tree.input_seat_generation(seat);
            let path = input.profile;
            let surface = input.surface;
            self.update_input_binding(tree, surface, seat, path, changed);
        }
    }

    pub(crate) fn mount_presentation_seat(&self, token: MountToken) -> SeatId {
        self.mounts
            .get(&token)
            .and_then(|mount| mount.input.as_ref())
            .map_or(SeatId::PRIMARY, |input| input.seat)
    }

    pub(crate) fn live_mount_presentation_seat(
        &self,
        tree: &UiTree,
        token: MountToken,
    ) -> Option<SeatId> {
        match self
            .mounts
            .get(&token)
            .and_then(|mount| mount.input.as_ref())
        {
            Some(input) => (tree.input_seat_generation(input.seat) == input.seat_generation)
                .then_some(input.seat),
            None => Some(SeatId::PRIMARY),
        }
    }

    #[cfg(feature = "source")]
    pub(crate) fn mount_presentation_surface(&self, token: MountToken) -> Option<NodeId> {
        Some(self.mounts.get(&token)?.input.as_ref()?.surface)
    }

    #[cfg(feature = "source")]
    pub(crate) fn bundle_input_route(
        &self,
        token: MountToken,
        role: Option<&str>,
    ) -> Option<AuthoredInputRoute> {
        let input = self.mounts.get(&token)?.input.as_ref()?;
        Some(AuthoredInputRoute {
            surface_generation: input.surface_generation.clone(),
            origin_seat: true,
            roles: role
                .and_then(|name| self.mount_input_role(token, name))
                .map(|role| role.binding.clone())
                .into_iter()
                .collect(),
        })
    }

    pub(crate) fn effect_seat(
        &self,
        tree: &UiTree,
        token: MountToken,
        role: Option<&str>,
    ) -> Option<SeatId> {
        self.mounts.get(&token)?.effect_seat(tree, role)
    }

    pub(crate) fn reads_mount_input(&self, expr: &Expr) -> bool {
        self.journal.as_ref().is_some_and(|journal| {
            self.authored_input_route(journal.mount, std::iter::once(expr))
                .is_some()
        })
    }

    pub(crate) fn authored_input_route<'a>(
        &self,
        mount: MountToken,
        expressions: impl IntoIterator<Item = &'a Expr>,
    ) -> Option<AuthoredInputRoute> {
        let input = self.mounts.get(&mount)?.input.as_ref()?;
        let mut pending = SmallVec::<[PathId; 4]>::from_iter(
            expressions.into_iter().flat_map(Expr::dependencies),
        );
        let mut seen = FxHashSet::default();
        let mut route = AuthoredInputRoute {
            surface_generation: input.surface_generation.clone(),
            origin_seat: false,
            roles: SmallVec::new(),
        };
        while let Some(path) = pending.pop() {
            if !seen.insert(path) {
                continue;
            }
            if input.profile.0.contains(&path) {
                route.origin_seat = true;
            } else if let Some(role) = input
                .roles
                .iter()
                .find(|role| role.profile.0.contains(&path))
            {
                if !route
                    .roles
                    .iter()
                    .any(|binding| Arc::ptr_eq(binding, &role.binding))
                {
                    route.roles.push(role.binding.clone());
                }
            } else if let Some(parent) = self.state.projection_parent(path) {
                pending.push(parent);
            } else if let Some(computed) = self.slot(path).and_then(|slot| slot.computed.as_ref()) {
                pending.extend(computed.expr.dependencies());
            }
        }
        (route.origin_seat || !route.roles.is_empty()).then_some(route)
    }

    pub(crate) fn scoped_projection_path(&self, name: &str) -> Option<PathId> {
        let input = self
            .mounts
            .get(&self.journal.as_ref()?.mount)?
            .input
            .as_ref()?;
        match name {
            INPUT_DEVICE_PATH => input.profile.path("device"),
            REDUCED_MOTION_PATH => Some(input.motion),
            name => {
                let name = name.strip_prefix("$input.")?;
                let Some((role, field)) = name.split_once('.') else {
                    return input.profile.path(name);
                };
                input
                    .roles
                    .iter()
                    .find(|entry| entry.name == role)?
                    .profile
                    .path(field)
            }
        }
    }

    pub(crate) fn set_mount_input_role(
        &mut self,
        tree: &UiTree,
        token: MountToken,
        role: &str,
        seat: SeatId,
    ) -> bool {
        let Some(input) = self
            .mounts
            .get_mut(&token)
            .and_then(|mount| mount.input.as_mut())
        else {
            return false;
        };
        let Some(role) = input.roles.iter_mut().find(|entry| entry.name == role) else {
            return false;
        };
        let changed = role.binding.rebind(seat);
        role.seat_generation = tree.input_seat_generation(seat);
        let path = role.profile;
        let surface = input.surface;
        self.update_input_binding(tree, surface, seat, path, changed);
        true
    }

    fn update_input_binding(
        &mut self,
        tree: &UiTree,
        surface: NodeId,
        seat: SeatId,
        profile: InputProfilePaths,
        changed: bool,
    ) {
        let generation = tree.input_seat_generation(seat);
        for (path, value) in profile
            .0
            .into_iter()
            .zip(InputProfilePaths::values(tree, surface, seat))
        {
            self.update_input_path(path, value.into_value(), generation, changed);
        }
    }

    fn update_input_path(&mut self, path: PathId, value: UiValue, generation: u64, changed: bool) {
        let index = self
            .state
            .interner
            .index(path)
            .expect("live input projection");
        let changed = changed || self.state.paths[index].input_generation != generation;
        if changed {
            self.touch(path);
            self.state.paths[index].input_generation = generation;
        }
        if !self.set_source(path, value) && changed {
            self.state.paths[index].revision = self.state.paths[index].revision.wrapping_add(1);
            let old = self.state.values.owned(index);
            self.value_changed(path, Some(&old), None);
        }
    }

    pub(crate) fn sync_mount_input(&mut self, tree: &UiTree) {
        let mut updates = SmallVec::<[(PathId, UiValue); 4]>::new();
        let mut profiles = SmallVec::<[(PathId, UiValue, u64); 12]>::new();
        for input in self
            .mounts
            .values()
            .filter(|mount| mount.tree == tree.id())
            .filter_map(|mount| mount.input.as_ref())
        {
            let surface = input.surface;
            for (path, seat) in std::iter::once((input.profile, input.seat)).chain(
                input
                    .roles
                    .iter()
                    .map(|role| (role.profile, role.binding.seat())),
            ) {
                let generation = tree.input_seat_generation(seat);
                let values = InputProfilePaths::values(tree, surface, seat);
                for (slot, value) in path.0.into_iter().zip(values) {
                    if !value.matches(self.public_value(slot))
                        || self
                            .slot(slot)
                            .is_some_and(|slot| slot.input_generation != generation)
                    {
                        profiles.push((slot, value.into_value(), generation));
                    }
                }
            }
            let motion = self.surface_reduced_motion(tree, surface);
            if self.public_value(input.motion).and_then(UiValue::as_bool) != Some(motion) {
                updates.push((input.motion, Bool(motion)));
            }
        }
        for (path, value) in updates {
            self.set_source(path, value);
        }
        for (path, value, generation) in profiles {
            self.update_input_path(path, value, generation, false);
        }
    }

    /// Publishes changed values to this surface's pre-interned reactive paths.
    pub fn set_surface_environment(
        &mut self,
        tree: &UiTree,
        surface: NodeId,
        environment: SurfaceEnvironment,
    ) {
        self.publish_surface_environment(tree, surface, environment, true);
    }

    /// Publishes geometry while preserving existing preferences and breakpoint thresholds.
    pub fn set_surface_metrics(
        &mut self,
        tree: &UiTree,
        surface: NodeId,
        environment: SurfaceEnvironment,
    ) {
        self.publish_surface_environment(tree, surface, environment, false);
    }

    fn publish_surface_environment(
        &mut self,
        tree: &UiTree,
        surface: NodeId,
        mut environment: SurfaceEnvironment,
        preferences: bool,
    ) {
        let key = (tree.id(), surface);
        let paths = if let Some(published) = self.surface_env.get(&key) {
            if !preferences && let Some(last) = published.last {
                environment.color_scheme = last.color_scheme;
                environment.high_contrast = last.high_contrast;
                environment.reduced_transparency = last.reduced_transparency;
                environment.reduced_motion = last.reduced_motion;
                environment.font_scale = last.font_scale;
                environment.hdr_headroom = last.hdr_headroom;
                environment.breakpoints = last.breakpoints;
            }
            if published.metrics_published
                && published.last == Some(environment)
                && (!preferences || published.preferences_published)
            {
                return;
            }
            let paths = published.paths;
            self.touch_surface(key);
            paths
        } else {
            self.register_surface_environment(tree, surface)
        };
        self.reap_dropped_mounts();
        let values = environment.metrics().into_iter().chain(
            preferences
                .then(|| environment.preferences())
                .into_iter()
                .flatten(),
        );
        for (path, value) in paths.into_iter().zip(values) {
            if self.public_value(path) != Some(&value) {
                self.set_source(path, value);
            }
        }
        let published = self
            .surface_env
            .get_mut(&key)
            .expect("registered surface environment");
        published.last = Some(environment);
        published.metrics_published = true;
        published.preferences_published |= preferences;
    }

    fn touch_surface(&mut self, surface: (TreeId, NodeId)) {
        if let Some(journal) = &mut self.journal
            && !journal.surfaces.contains(&surface)
            && !journal
                .surface_updates
                .iter()
                .any(|(key, _)| *key == surface)
        {
            journal
                .surface_updates
                .push((surface, self.surface_env[&surface]));
        }
    }

    /// Returns the environment path for this tree and presenting surface.
    pub fn surface_environment_path(
        &self,
        tree: TreeId,
        surface: NodeId,
        name: &str,
    ) -> Option<PathId> {
        let published = self.surface_env.get(&(tree, surface))?;
        let index = SURFACE_ENV_NAMES.iter().position(|&field| field == name)?;
        Some(published.paths[index])
    }

    pub(crate) fn surface_environment(
        &self,
        tree: TreeId,
        surface: NodeId,
    ) -> Option<SurfaceEnvironment> {
        self.surface_env.get(&(tree, surface))?.last
    }

    pub(crate) fn publish_mount_surface(&mut self, tree: TreeId, token: MountToken, root: NodeId) {
        if let Some(environment) = self.surface_env.remove(&(tree, NodeId::default())) {
            self.surface_env.insert((tree, root), environment);
        }
        if let Some(input) = self
            .mounts
            .get_mut(&token)
            .and_then(|mount| mount.input.as_mut())
            && input.surface == NodeId::default()
        {
            input.surface = root;
        }
    }

    pub(crate) fn register_surface_environment(
        &mut self,
        tree: &UiTree,
        surface: NodeId,
    ) -> [PathId; SURFACE_ENV_NAMES.len()] {
        let owner = tree.id();
        if let Some(published) = self.surface_env.get(&(owner, surface)) {
            return published.paths;
        }
        self.surface_removals
            .entry(owner)
            .or_insert_with(|| SurfaceRemovals {
                cursor: tree.removal_cursor(),
                surfaces: 0,
            })
            .surfaces += 1;
        // The surface and authored field name identify the token in `surface_env`.
        // Anonymous slots keep it outside the global path-name table.
        let paths = SURFACE_ENV_NAMES.map(|name| {
            let (id, index) = self.state.interner.insert_anonymous();
            self.init_path_slot(
                id,
                index,
                PathState {
                    origin: Token,
                    ..PathState::default()
                },
                if name == "$env.hdr-headroom" {
                    UiValue::F64(1.0)
                } else {
                    Null
                },
            );
            id
        });
        self.surface_env.insert(
            (owner, surface),
            PublishedSurfaceEnvironment {
                paths,
                last: None,
                metrics_published: false,
                preferences_published: false,
            },
        );
        if let Some(journal) = &mut self.journal {
            journal.surfaces.push((owner, surface));
        }
        paths
    }

    fn take_surface_environment(
        &mut self,
        tree: TreeId,
        surface: NodeId,
    ) -> Option<PublishedSurfaceEnvironment> {
        let published = self.surface_env.remove(&(tree, surface))?;
        if let Some(removals) = self.surface_removals.get_mut(&tree) {
            removals.surfaces -= 1;
            if removals.surfaces == 0 {
                self.surface_removals.remove(&tree);
            }
        }
        Some(published)
    }

    pub(crate) fn remove_surface_environment(&mut self, tree: TreeId, surface: NodeId) {
        self.gpu_surface_limits.remove(&(tree, surface));
        if let Some(published) = self.take_surface_environment(tree, surface) {
            for path in published.paths {
                self.reset_source(path);
                self.remove_path_slot(path);
            }
        }
    }

    fn prune_surface_environments(&mut self, tree: &UiTree) {
        let owner = tree.id();
        let Some(removals) = self.surface_removals.get_mut(&owner) else {
            return;
        };
        let gone: SmallVec<[_; 4]> = match tree.drain_removals(&mut removals.cursor) {
            Ok(removed) => removed
                .filter(|&surface| self.surface_env.contains_key(&(owner, surface)))
                .collect(),
            Err(_) => self
                .surface_env
                .keys()
                .filter_map(|&(id, surface)| {
                    (id == owner && tree.kind(surface).is_none()).then_some(surface)
                })
                .collect(),
        };
        for surface in gone {
            self.remove_surface_environment(owner, surface);
        }
    }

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
        pub(crate) fn evaluate(&mut self, expr: &Expr, max_bytes: usize) -> Result<UiValue, EvalError> =
            self.state.eval(expr, &mut self.scratch, None, max_bytes);
        pub(crate) fn evaluate_binding(&mut self, expr: &BindingExpr, max_bytes: usize) -> Result<UiValue, EvalError> =
            self.evaluate_node_binding(expr, (max_bytes, NodeMetrics::default()));
        pub(crate) fn evaluate_node_binding(&mut self, expr: &BindingExpr, inputs: (usize, NodeMetrics)) -> Result<UiValue, EvalError> =
            self.state.eval_binding(expr, &mut self.scratch, None, inputs);
        pub(crate) fn layout_sample(&self, tree: &UiTree, node: NodeId) -> NodeMetrics = {
            self.trees.get(&tree.id()).and_then(|subscriptions| {
                let owner = subscriptions.nodes.get(node)?.owner;
                let sample = subscriptions.subs.layout.get(&owner)?.get(node)?;
                Some(sample.settled.binding_metrics(tree, node))
            }).unwrap_or_default()
        };
        pub(crate) fn last_good_binding(&self, (tree, node, name): (TreeId, NodeId, &str), expr: &BindingExpr) -> Option<&UiValue> = {
            if expr.dependencies().any(|path| self.is_diagnostic_redacted(path)) { return None; }
            let tree = self.trees.get(&tree)?;
            tree.nodes.get(node)?.bindings.iter().find_map(|&id| {
                let binding = &tree.subs.bindings[id];
                (binding.prop == name && binding.expr == *expr && binding.privacy_generation == self.privacy_generation)
                    .then_some(binding.previous.as_ref()).flatten()
            })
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

    pub(crate) fn with_event_action_checkpoint<T>(
        &mut self,
        evaluate: impl FnOnce(&mut Self) -> Checked<T>,
    ) -> Checked<T> {
        let checkpoint = self.action_interner().checkpoint();
        let result = evaluate(self);
        if result.is_err() {
            self.action_interner_mut().rollback(checkpoint);
        }
        result
    }

    /// Resolves the reads of an event operation, including queued and staged computed values.
    pub(crate) fn evaluate_staged(
        &mut self,
        expr: &Expr,
        staged: &StagedWrites,
        host_writes: &FxHashSet<PathId>,
        (max_bytes, metrics): (usize, NodeMetrics),
        event_input: (MountToken, &UiTree, SeatId, NodeId),
    ) -> Result<UiValue, StagedEvalError> {
        let mut overlay = staged.0.clone();
        let (mount, tree, seat, surface) = event_input;
        if let Some(input) = self
            .mounts
            .get(&mount)
            .and_then(|mount| mount.input.as_ref())
        {
            for (path, seat) in std::iter::once((input.profile, seat)).chain(
                input
                    .roles
                    .iter()
                    .map(|role| (role.profile, role.binding.seat())),
            ) {
                overlay.extend(
                    path.0.into_iter().zip(
                        InputProfilePaths::values(tree, surface, seat)
                            .map(InputProfileValue::into_value),
                    ),
                );
            }
        }
        let mut seen = FxHashSet::default();
        let mut work: SmallVec<[_; 8]> = expr.dependencies().map(|path| (path, false)).collect();
        let state = &self.state;
        while let Some((path, ready)) = work.pop() {
            let parent = state.projection_parent(path);
            let slot = state
                .interner
                .index(path)
                .and_then(|index| state.paths.get(index));
            let computed = slot.and_then(|slot| slot.computed.as_deref());
            if !ready {
                if !seen.insert(path) {
                    continue;
                }
                if host_writes.contains(&path) {
                    return Err(StagedEvalError::HostReadAfterWrite);
                }
                if let Some(parent) = parent {
                    work.extend([(path, true), (parent, false)]);
                } else if let Some(computed) = computed {
                    work.push((path, true));
                    work.extend(computed.expr.dependencies().map(|dep| (dep, false)));
                }
                continue;
            }

            let value = if let Some(parent) = parent {
                let Some(source) = overlay.get(&parent) else {
                    continue;
                };
                state.project_staged_value(path, source)
            } else if let Some(computed) = computed.filter(|computed| {
                slot.is_some_and(|slot| slot.queued)
                    || computed
                        .expr
                        .dependencies()
                        .any(|dep| overlay.contains_key(&dep))
            }) {
                let limit = max_bytes.min(computed.max_string_bytes);
                let value = state.eval_overlay(
                    &computed.expr,
                    &overlay,
                    &mut self.scratch,
                    (limit, NodeMetrics::default()),
                )?;
                if !value_is_finite(&value) {
                    return Err(StagedEvalError::NonFinite);
                }
                value
            } else {
                continue;
            };
            if !state.value_equals(path, &value) || slot.is_some_and(|slot| slot.fault.is_some()) {
                overlay.insert(path, value);
            }
        }
        state.eval_overlay(expr, &overlay, &mut self.scratch, (max_bytes, metrics))
    }

    /// Stages a write before any live value changes. A direct whole-path write returns its
    /// canonical proposal for publication to the host.
    pub(crate) fn stage_bundle_secret_write(
        &self,
        staged: &mut StagedWrites,
        path: PathId,
        value: UiValue,
    ) -> Result<(), InspectionWriteError> {
        use InspectionWriteError::ReadOnly;
        let writable = self.slot(path).is_some_and(|slot| {
            matches!(slot.origin, Host | Local)
                && slot.computed.is_none()
                && slot.secret.is_some()
                && !slot
                    .extern_refs
                    .as_ref()
                    .is_some_and(|(contract, _)| contract.read_only)
        });
        if !writable {
            return Err(ReadOnly);
        }
        let value = self
            .prepare_write_value(path, Cow::Owned(value))?
            .into_owned();
        staged.0.insert(path, value);
        Ok(())
    }

    pub(crate) fn stage_event_write<'a>(
        &self,
        staged: &'a mut StagedWrites,
        target: PathAccess<PathId>,
        mut value: UiValue,
    ) -> Result<Option<&'a UiValue>, InspectionWriteError> {
        use InspectionWriteError::InvalidProjection;

        let path = target.base;
        if let Some(channel) = target.channel {
            value = channel
                .merge(
                    &self.staged_value(staged, path).ok_or(InvalidProjection)?,
                    &value,
                )
                .ok_or(InvalidProjection)?;
        }
        self.stage_value(staged, path, value, None)?;
        Ok(if target.channel.is_none() {
            staged.0.get(&path)
        } else {
            None
        })
    }

    fn staged_value(&self, staged: &StagedWrites, path: PathId) -> Option<UiValue> {
        self.state
            .staged_projection(path, &staged.0)
            .or_else(|| self.public_value(path).cloned())
    }

    pub(crate) fn changes_request_readback(
        &mut self,
        staged: &StagedWrites,
        node: NodeId,
        property: &str,
        scope: (MountToken, &UiTree, SeatId, NodeId),
    ) -> bool {
        if staged.0.is_empty() {
            return false;
        }
        let (mount, tree, _, _) = scope;
        let Some(subscriptions) = self.trees.get(&tree.id()) else {
            return false;
        };
        let Some(links) = subscriptions.nodes.get(node) else {
            return false;
        };
        let Some(binding) = links.bindings.iter().find_map(|&id| {
            let binding = &subscriptions.subs.bindings[id];
            (binding.owner == mount && binding.effect.is_none() && binding.prop == property)
                .then_some(&binding.expr)
        }) else {
            return false;
        };
        if binding
            .dependencies()
            .any(|path| self.state.is_redacted(path))
        {
            return false;
        }
        let limit = links.max_string_bytes.unwrap_or(usize::MAX);
        let (direct, compiled);
        let readback = match binding {
            BindingExpr::Direct(path) => {
                direct = Expr::Direct(*path);
                &direct
            }
            BindingExpr::Expr(expr) => {
                compiled = Arc::clone(expr);
                &compiled
            }
        };
        let hosts = FxHashSet::default();
        let inputs = (limit, self.layout_sample(tree, node));
        let before =
            self.evaluate_staged(readback, &StagedWrites::default(), &hosts, inputs, scope);
        let after = self.evaluate_staged(readback, staged, &hosts, inputs, scope);
        matches!((before, after), (Ok(before), Ok(after)) if !values_equal(&before, &after))
    }

    fn stage_value(
        &self,
        staged: &mut StagedWrites,
        mut path: PathId,
        mut value: UiValue,
        mut inferred_kind: Option<ValueKind>,
    ) -> Result<(), InspectionWriteError> {
        use InspectionWriteError::{InvalidProjection, ReadOnly, TypeMismatch};

        loop {
            if !self.public_writable_slot(path) {
                return Err(ReadOnly);
            }
            if let Some(lens) = self.value_lenses.get(&path) {
                let current = self
                    .staged_value(staged, lens.base)
                    .ok_or(InvalidProjection)?;
                value =
                    ValueField::replace(&lens.fields, current, value).ok_or(InvalidProjection)?;
                path = lens.base;
                continue;
            }
            value = self
                .prepare_write_value(path, Cow::Owned(value))?
                .into_owned();
            if let Some(expected) = inferred_kind.take() {
                let actual = crate::expr::value_kind(&value);
                if actual != expected
                    && !(self.vector_projection(path).is_some()
                        && matches!(actual, ValueKind::I64 | ValueKind::U64))
                {
                    return Err(TypeMismatch { expected, actual });
                }
            }
            if let Some((base, channel)) = self.vector_projection(path) {
                let current = self.staged_value(staged, base).ok_or(InvalidProjection)?;
                value = channel.merge(&current, &value).ok_or(InvalidProjection)?;
                path = base;
                continue;
            }
            if let Some(projection) = self.state.projections.get(&path) {
                if projection.writes_key() {
                    return Err(ReadOnly);
                }
                let list = projection.list;
                let (index, mut rows) =
                    if let Some(value) = self.state.staged_projection(list, &staged.0) {
                        let UiValue::List(rows) = value else {
                            return Err(InvalidProjection);
                        };
                        let index = unique_row_index(&rows, &projection.key_field, &projection.key)
                            .ok_or(InvalidProjection)?;
                        (index, rows)
                    } else {
                        let index = self.state.row_index(projection).ok_or(InvalidProjection)?;
                        let Some(UiValue::List(rows)) = self.public_value(list) else {
                            return Err(InvalidProjection);
                        };
                        (index, Arc::clone(rows))
                    };
                if let Some(edited) = edit_row_field(&rows[index], &projection.field, value)? {
                    Arc::make_mut(&mut rows)[index] = edited;
                }
                value = UiValue::List(rows);
                path = list;
            } else {
                staged.0.insert(path, value);
                return Ok(());
            }
        }
    }

    pub(crate) fn publish_staged_writes(&mut self, staged: StagedWrites) -> bool {
        self.publish_staged_write_revisions(staged).is_some()
    }

    pub(crate) fn publish_staged_write_revisions(&mut self, staged: StagedWrites) -> Option<u64> {
        staged
            .0
            .into_iter()
            .filter_map(|(path, value)| {
                let index = self
                    .state
                    .interner
                    .index(path)
                    .expect("validated event path");
                let cause = self.source_write_attribution(path, None);
                self.publish_source(path, index, value, cause)
                    .then(|| self.state.paths[index].revision)
            })
            .max()
    }

    /// Projects a field of a uniquely keyed list row into an interned path. `index` describes
    /// the row's current position. An empty `field` reads the whole row. A projection's write
    /// policy follows its source. Whole rows and fields overlapping the key are read-only.
    pub fn project_row(
        &mut self,
        list: PathId,
        key_field: &str,
        key: &ValueKey,
        index: usize,
        field: &str,
    ) -> Option<PathId> {
        self.reap_dropped_mounts();
        let origin = self.origin(list)?;
        let row = value_at(self.state.value_slots(), list)
            .as_list()?
            .get(index)?;
        if row_key(row, key_field).as_ref() != Some(key) {
            return None;
        }
        let value = row_field(row, field).cloned().unwrap_or(Null);
        let owner = self
            .journal
            .as_ref()
            .map_or(MountToken::default(), |j| j.mount);
        let fields = self
            .state
            .rows
            .entry(list)
            .or_default()
            .entry(key_field.into())
            .or_default()
            .entry(key.clone())
            .or_insert_with(|| RowFields {
                index: Some(index),
                ..RowFields::default()
            });
        let field = SmolStr::new(field);
        let path = if let Some(&path) = fields.paths.get(&(owner, field.clone())) {
            path
        } else {
            let (path, slot) = self.state.interner.insert_anonymous();
            fields.paths.insert((owner, field.clone()), path);
            self.state.projections.insert(
                path,
                RowProjection {
                    list,
                    key_field: key_field.into(),
                    key: key.clone(),
                    field,
                    owner,
                },
            );
            self.init_path_slot(
                path,
                slot,
                PathState {
                    origin,
                    initialized: true,
                    ..PathState::default()
                },
                value,
            );
            path
        };
        if let Some(journal) = &mut self.journal {
            journal.projected.insert(path);
        }
        Some(path)
    }

    /// Describes a projected write for hosts that own the underlying list.
    pub fn row_projection(&self, path: PathId) -> Option<(PathId, &str, &ValueKey, &str)> {
        let projection = self.state.projections.get(&path)?;
        Some((
            projection.list,
            &projection.key_field,
            &projection.key,
            &projection.field,
        ))
    }

    /// Returns the named backing path, including for a synthetic row projection.
    pub fn row_source_path(&self, path: PathId) -> PathId {
        self.state
            .row_source_path(self.value_lenses.get(&path).map_or(path, |lens| lens.base))
    }

    /// Resolves a projected row field into its backing list, row index, and field name.
    pub fn row_field_binding(&self, path: PathId) -> Option<(PathId, usize, &str)> {
        let lens = self.value_lenses.get(&path)?;
        let [row, field] = lens.fields.as_slice() else {
            return None;
        };
        row.name
            .is_none()
            .then_some((lens.base, row.ordinal, field.name.as_deref()?))
    }

    pub(crate) fn register_mount_row_writer(&mut self, mount: MountToken, source: PathId) -> bool {
        self.slot(source).is_some()
            && self
                .mounts
                .get_mut(&mount)
                .is_some_and(|mount| mount.transactional_row_sources.insert(source))
    }

    pub(crate) fn registered_row_writer(&self, projection: PathId, source: PathId) -> bool {
        self.state
            .projections
            .get(&projection)
            .and_then(|row| self.mounts.get(&row.owner))
            .is_some_and(|mount| mount.transactional_row_sources.contains(&source))
    }

    pub(crate) fn projected_host_source(&self, path: PathId) -> Option<PathId> {
        let base = self.vector_projection(path).map_or(path, |(base, _)| base);
        if self.row_projection(base).is_some() {
            let host = self.row_source_path(base);
            return (self.origin(path) == Some(Host) || self.registered_row_writer(base, host))
                .then_some(host);
        }
        let (host, _, _) = self.row_field_binding(path)?;
        let lens = self.value_lenses.get(&path)?;
        let owner = self.mounts.get(&lens.owner?)?;
        let parent = owner
            .bundle_parent
            .and_then(|parent| self.mounts.get(&parent));
        (self.origin(host) == Some(Host)
            || parent
                .unwrap_or(owner)
                .transactional_row_sources
                .contains(&host))
        .then_some(host)
    }

    /// Returns the base value path and component backing a controller's scalar path.
    pub fn vector_projection(&self, path: PathId) -> Option<(PathId, VectorChannel)> {
        let &(base, channel, _) = self.state.channels.get(&path)?;
        if self.value_lenses.contains_key(&path)
            && self
                .public_value(base)?
                .as_vector()?
                .get(channel.index())
                .is_none()
        {
            return None;
        }
        Some((base, channel))
    }

    pub(crate) fn project_channel(
        &mut self,
        base: PathId,
        channel: VectorChannel,
    ) -> Option<PathId> {
        let origin = self.origin(base)?;
        let owner = self.journal.as_ref()?.mount;
        let value = self
            .public_value(base)
            .and_then(|value| channel.project(value));
        let readers = self.state.channel_readers.entry(base).or_default();
        let path = if let Some(&path) = readers.get(&(channel, owner)) {
            path
        } else {
            let (path, slot) = self.state.interner.insert_anonymous();
            readers.insert((channel, owner), path);
            self.state.channels.insert(path, (base, channel, owner));
            self.init_path_slot(
                path,
                slot,
                PathState {
                    origin,
                    initialized: true,
                    ..Default::default()
                },
                value.unwrap_or(Null),
            );
            path
        };
        self.journal.as_mut()?.projected.insert(path);
        Some(path)
    }

    /// Releases projections that the mount's completed expansion no longer references.
    pub(crate) fn finish_rows(&mut self, tree: &UiTree, token: MountToken) {
        let Some(mount) = self.mounts.get_mut(&token) else {
            return;
        };
        let next = mem::take(&mut mount.next_projections);
        let previous = mem::replace(&mut mount.projected, next);
        let retired: SmallVec<[_; 4]> = previous.difference(&mount.projected).copied().collect();
        if retired.is_empty() {
            return;
        }
        let pending = self.queued_projections(tree);
        for path in retired {
            if pending.contains(&path) {
                self.hold_projection(tree.id(), path);
            } else {
                self.retire_projection(path);
            }
        }
    }

    /// Keeps only projections still needed to deliver edits queued by unmounting.
    pub(crate) fn preserve_unmount_edits(&mut self, tree: &UiTree, token: MountToken) {
        let pending = self.queued_projections(tree);
        let Some(mount) = self.mounts.get_mut(&token) else {
            return;
        };
        let held: SmallVec<[_; 4]> = pending
            .into_iter()
            .filter(|path| mount.projected.remove(path) | mount.next_projections.remove(path))
            .collect();
        for path in held {
            self.hold_projection(tree.id(), path);
        }
    }

    fn queued_projections(&self, tree: &UiTree) -> FxHashSet<PathId> {
        let open = self
            .published_begins
            .iter()
            .filter(|(key, _)| key.0 == tree.id())
            .flat_map(|(_, begins)| begins.iter().map(|begin| &begin.action));
        let deferred = self
            .deferred_frame_actions
            .get(&tree.id())
            .into_iter()
            .flat_map(|staged| staged.actions.iter().map(|item| &item.action));
        let mut pending =
            self.action_projections(tree.pending_actions().iter().chain(open).chain(deferred));
        let writer_paths = tree
            .queued_authored_input()
            .1
            .iter()
            .filter_map(|stamp| stamp.edit.as_ref()?.writer)
            .chain(
                self.published_begins
                    .iter()
                    .filter(|(key, _)| key.0 == tree.id())
                    .flat_map(|(_, begins)| begins.iter().filter_map(|begin| begin.writer)),
            );
        for writer in writer_paths {
            match writer {
                WriterAuthority::HostPath(path)
                | WriterAuthority::ProjectedHostPath { local: path, .. }
                | WriterAuthority::MountedLocalPath(path) => {
                    self.collect_projection_paths(path, &mut pending)
                }
                _ => {}
            }
        }
        if let Some(batch) = &self.batch {
            pending.extend(&batch.action_projections);
        }
        pending
    }

    fn action_projections<'a>(
        &self,
        actions: impl IntoIterator<Item = &'a UiAction>,
    ) -> FxHashSet<PathId> {
        let mut pending = FxHashSet::default();
        for action in actions {
            if let UiAction::SetPath { path, .. } = action {
                self.collect_projection_paths(*path, &mut pending);
            }
        }
        pending
    }

    fn collect_projection_paths(&self, mut path: PathId, pending: &mut FxHashSet<PathId>) {
        loop {
            let lens = self.value_lenses.get(&path);
            let Some(parent) = lens
                .map(|lens| lens.base)
                .or_else(|| self.state.projection_parent(path))
            else {
                break;
            };
            if !pending.insert(path) {
                break;
            }
            if lens.is_some() && self.origin(parent) == Some(Local) {
                pending.insert(parent);
            }
            path = parent;
        }
    }

    pub(crate) fn hold_staged_action_projections<'a>(
        &mut self,
        tree: &'a UiTree,
        actions: impl Iterator<Item = &'a UiAction>,
    ) {
        let pending = self.action_projections(actions.chain(tree.pending_actions()));
        if let Some(batch) = &mut self.batch {
            batch.action_projections.extend(pending);
        }
    }

    fn hold_projection(&mut self, tree: TreeId, path: PathId) {
        self.state.detach_projection_owner(path);
        self.retiring_projections
            .entry(tree)
            .or_default()
            .insert(path);
    }

    pub(crate) fn release_delivered_projections(&mut self, tree: &UiTree) {
        let Some(retiring) = self.retiring_projections.remove(&tree.id()) else {
            return;
        };
        let pending = self.queued_projections(tree);
        for path in retiring {
            if pending.contains(&path) {
                self.retiring_projections
                    .entry(tree.id())
                    .or_default()
                    .insert(path);
            } else {
                self.retire_projection(path);
            }
        }
    }

    fn retire_projection(&mut self, path: PathId) {
        self.retire_local_path(path);
        self.reset_source(path);
        self.state.forget_projection(path);
        self.remove_path_slot(path);
    }

    fn remove_path_slot(&mut self, path: PathId) {
        self.bundle_changes.changed(path);
        if let Some(lens) = self.value_lenses.remove(&path) {
            self.state.forget_projection(path);
            if let Entry::Occupied(mut entry) = self.nested_vector_readers.entry(lens.base) {
                entry.get_mut().retain(|reader| *reader != path);
                if entry.get().is_empty() {
                    entry.remove();
                }
            }
        }
        self.state.topology.remove(&path);
        let index = self.state.interner.remove(path, true);
        self.state.paths[index] = PathState::default();
        self.state.values.replace(index, Null);
        if let Some(attributions) = &mut self.attributions {
            attributions.remove(path);
        }
    }

    fn set_row_field(
        &mut self,
        mut path: PathId,
        mut value: UiValue,
        source: Option<(WriteSource, Option<TransactionId>)>,
    ) -> bool {
        if !self.is_writable(path) || !value_is_finite(&value) {
            return false;
        }
        loop {
            let projection = &self.state.projections[&path];
            let Some(index) = self.state.row_index(projection) else {
                return false;
            };
            let UiValue::List(rows) = value_at(self.state.value_slots(), projection.list) else {
                return false;
            };
            let Some(row) = rows.get(index) else {
                return false;
            };
            let Ok(edited) = edit_row_field(row, &projection.field, value) else {
                return false;
            };
            let Some(edited) = edited else {
                let base = self.state.row_source_path(projection.list);
                if let Some(index) = self.state.interner.index(base) {
                    self.mark_state_edited(base, index);
                }
                return false;
            };
            if self.state.projections.contains_key(&projection.list) {
                let mut rows = rows.clone();
                Arc::make_mut(&mut rows)[index] = edited;
                path = projection.list;
                value = UiValue::List(rows);
                continue;
            }
            let list = projection.list;
            let projected_keys = self.state.rows[&list].keys();
            let watched_keys = self
                .row_watches
                .get(&list)
                .into_iter()
                .flat_map(|owners| owners.values().flatten());
            let rekeyed = projected_keys
                .chain(watched_keys)
                .any(|field| row_key(row, field) != row_key(&edited, field));
            let slot = self.state.interner.index(list).expect("live row list");
            let state = &self.state.paths[slot];
            if !state
                .extern_refs
                .as_ref()
                .and_then(|(contract, _)| contract.linked.as_ref())
                .into_iter()
                .chain(&state.local_type)
                .all(|ty| ty.accepts_list_item(&edited))
            {
                return false;
            }
            self.touch(list);
            self.mark_state_edited(list, slot);
            let Some(UiValue::List(rows)) = self.state.values.dynamic_mut(slot) else {
                return false;
            };
            Arc::make_mut(rows)[index] = edited;
            self.state.paths[slot].revision = self.state.paths[slot].revision.wrapping_add(1);
            let cause = self.source_write_attribution(list, source);
            self.value_changed_from(list, None, (!rekeyed).then_some(index), cause);
            return true;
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
    accessors! {
        /// Validates the proposed graph before changing any values, edges, or queued work.
        /// The last replacement for a path wins. Changed expressions invalidate cached results
        /// along their dependent paths before evaluation resumes.
        pub fn replace_computed(&mut self, replacements: impl IntoIterator<Item = (PathId, Option<Expr>)>) -> Result<(), StoreError> = {
            self.reap_dropped_mounts();
            self.replace_computed_internal(replacements.into_iter().map(|(path, expr)| {
                (path, expr.map(|expr| Computed::new(expr, None, SourceSpan::default())))
            }))
        };
    }
    accessors! {
        pub(crate) fn replace_computed_internal(&mut self, replacements: impl IntoIterator<Item = (PathId, Option<Computed>)>) -> Result<(), StoreError> = {
            let mut changes = FxHashMap::default();
            for (path, replacement) in replacements {
                let slot = self.slot(path).ok_or(StoreError::InvalidPath(path))?;
                if replacement.as_ref().is_some_and(|computed| computed.expr.self_metrics() != 0) {
                    return Err(StoreError::NodeLocalLayout(path));
                }
                if slot.computed.as_deref() == replacement.as_ref() {
                    changes.remove(&path);
                    continue;
                }
                let system = self.resolve_path(path).map_or(slot.origin == Token, is_system_token);
                if slot.origin == Asset || self.state.projections.contains_key(&path) || system {
                    return Err(StoreError::InvalidPath(path));
                }
                if slot.extern_refs.is_some() { return Err(StoreError::Extern(path)); }
                changes.insert(path, replacement);
            }
            if changes.is_empty() { return Ok(()); }

            for dep in changes.values().flatten().flat_map(|computed| computed.expr.dependencies()) {
                self.slot(dep).ok_or(StoreError::InvalidPath(dep))?;
            }

            let expressions: FxHashMap<_, _> = self.state.derived_work.paths().iter().chain(changes.keys())
                .filter_map(|&path| {
                    let expr = changes.get(&path).map_or(self.slot(path)?.computed.as_deref(), Option::as_ref)?;
                    Some((path, expr))
                }).collect();
            let mut dependents = FxHashMap::<_, DependentList>::default();
            let mut graph = FxHashMap::<_, SmallVec<[PathId; 2]>>::default();
            let mut ranks = FxHashMap::default();
            let mut ready = Vec::new();
            for (&path, computed) in &expressions {
                let mut remaining = 0_usize;
                for dep in computed.expr.dependencies() {
                    if self.slot(dep).is_none() { continue; }
                    dependents.entry(dep).or_default().insert(path);
                    let source = self.state.row_source_path(dep);
                    if expressions.contains_key(&source) {
                        graph.entry(source).or_default().push(path);
                        remaining += 1;
                    }
                }
                ranks.insert(path, (1_usize, remaining));
                if remaining == 0 { ready.push(path); }
            }
            let mut visited = 0;
            while let Some(path) = ready.pop() {
                visited += 1;
                let rank = ranks[&path].0 + 1;
                for next in graph.get(&path).into_iter().flatten() {
                    let (target, remaining) = ranks.get_mut(next).expect("computed dependent");
                    *target = (*target).max(rank);
                    *remaining -= 1;
                    if *remaining == 0 { ready.push(*next); }
                }
            }
            if visited != ranks.len() { return Err(StoreError::Cycle); }
            let changed_paths = changes.iter().filter_map(|(&path, replacement)| {
                let old = self.slot(path)?.computed.as_ref().map(|computed| &computed.expr);
                let new = replacement.as_ref().map(|computed| &computed.expr);
                (old != new).then_some(path)
            }).collect();
            let mut order: Vec<_> = ranks.into_iter().map(|(path, (rank, _))| (rank, path)).collect();
            order.sort_unstable();
            let paths: Vec<_> = order.into_iter().map(|(_, path)| path).collect();
            let work = RankedWork::new(paths, |index_in_rank, path| {
                self.touch(path);
                let index = self.state.interner.index(path).expect("live computed path");
                let slot = &mut self.state.paths[index];
                slot.rank_index = index_in_rank as u32;
                if let Some(computed) = changes.remove(&path).flatten() {
                    slot.computed = Some(Arc::new(computed));
                    slot.queued = true;
                }
                slot.queued
            });
            let old = (
                mem::replace(&mut self.state.topology, dependents),
                mem::replace(&mut self.state.derived_work, work),
            );
            if let Some(journal) = &mut self.journal { journal.topology.get_or_insert(old); }
            for path in changes.into_keys() {
                self.reset_source(path);
                let index = self.state.interner.index(path).expect("live computed path");
                let slot = &mut self.state.paths[index];
                slot.computed = None;
                slot.queued = false;
                if let Some(attributions) = &mut self.attributions {
                    attributions.take_pending(path, self.privacy_generation, self.journal.as_mut().map(|journal| &mut journal.attributions));
                }
            }
            // The new graph cannot account for values cached under the old dependencies.
            self.clear_derived_cache(changed_paths);
            Ok(())
        };
        /// Removes all reverse edges for the node in time proportional to its subscriptions.
        pub fn unsubscribe_node(&mut self, tree: TreeId, node: NodeId) -> () = {
            if let Some(bindings) = self.trees.get_mut(&tree) {
                bindings.unsubscribe(node);
                if bindings.nodes.is_empty() { self.trees.remove(&tree); }
            }
        };
        pub(crate) fn mount_changes(&self, token: MountToken) -> Option<&MountChanges> = Some(&self.mounts.get(&token)?.changes);
        pub(crate) fn mount_namespace(&self, token: MountToken) -> Option<&MountId> =
            Some(&self.mounts.get(&token)?.namespace);
        pub(crate) fn mount_changes_mut(&mut self, token: MountToken) -> &mut MountChanges = &mut self.mounts.get_mut(&token).expect("active mount").changes;
        pub(crate) fn mount_sources_mut(&mut self, token: MountToken) -> &mut MountSources = &mut self.mounts.get_mut(&token).expect("active mount").sources;
        pub(crate) fn has_structural_reads(&self, token: MountToken) -> bool = self.mounts.get(&token)
            .is_some_and(|mount| !mount.watched.is_empty() || !mount.watched_rows.is_empty());
        fn touch(&mut self, path: PathId) -> () = {
            if let Some(journal) = &mut self.journal { journal.save(&self.state, path); }
        };
        #[cfg(test)]
        fn transaction<T>(&mut self, mount: MountToken, operation: impl FnOnce(&mut Self) -> Checked<T>) -> Checked<T> = {
            let (value, notifications) = self.prepare_mount(mount, operation)?;
            for (path, (old, changed)) in notifications {
                self.notify(path, Some(&old), changed);
            }
            Ok(value)
        };
        /// Borrows a mount's sources while its candidate reads and stages store values.
        pub(crate) fn prepare_owned_mount<T>(&mut self, mount: MountToken, operation: impl FnOnce(&mut Self, &MountSources) -> Checked<T>) -> Checked<(T, MountNotifications)> = {
            let sources = mem::take(self.mount_sources_mut(mount));
            let lease = MountSourceLease { store: self, mount, sources };
            lease.store.prepare_mount(mount, |store| operation(store, &lease.sources))
        };
        /// Stages edits without notifying binding or structural readers.
        pub(crate) fn prepare_mount<T>(&mut self, mount: MountToken, operation: impl FnOnce(&mut Self) -> Checked<T>) -> Checked<(T, MountNotifications)> = {
            self.reap_dropped_mounts();
            let resume = self.journal.take().map(|journal| {
                assert!(self.batch.as_ref().is_some_and(|batch| batch.stage == PublicationStage::PhaseAStaging));
                let owner = journal.mount;
                self.finish_mount_preparation(journal);
                owner
            });
            self.journal = Some(self.checkpoint(mount));
            let result = operation(self);
            let journal = self.journal.take().expect("active store transaction");
            let result = match result {
                Err(error) => {
                    self.rollback_checkpoint(journal);
                    Err(error)
                }
                Ok(value) => Ok((value, self.finish_mount_preparation(journal))),
            };
            self.journal = resume.map(|owner| self.checkpoint(owner));
            result
        };
        pub(crate) fn watch(&mut self, token: MountToken, next: FxHashSet<PathId>) -> () = {
            let Some(mount) = self.mounts.get_mut(&token) else { return; };
            replace_watches(&mut self.watches, token, &mut mount.watched, next);
        };
        pub(crate) fn watch_rows(&mut self, token: MountToken, next: RowWatches) -> () = {
            let Some(mount) = self.mounts.get_mut(&token) else { return; };
            for &path in mount.watched_rows.keys().filter(|path| !next.contains_key(path)) {
                if let Some(owners) = self.row_watches.get_mut(&path) {
                    owners.remove(&token);
                    if owners.is_empty() {
                        self.row_watches.remove(&path);
                    }
                }
            }
            for (&path, fields) in &next {
                if mount.watched_rows.get(&path) != Some(fields) {
                    self.row_watches.entry(path).or_default().insert(token, fields.clone());
                }
            }
            mount.watched_rows = next;
        };
        fn notify(&mut self, path: PathId, old: Option<&UiValue>, rows_changed: bool) -> () = {
            if let Some(publication) = &mut self.publication {
                let (tree, owner) = (publication.tree, publication.owner);
                publication.notifications.entry(path)
                    .and_modify(|(_, changed)| *changed |= rows_changed)
                    .or_insert_with(|| (old.cloned().unwrap_or(Null), rows_changed));
                if let Some(readers) = self.trees.get_mut(&tree) {
                    let values = self.state.value_slots();
                    readers.subs.changed_for(path, old, values, |token| token == owner);
                }
                self.notify_watches(path, rows_changed, |token| token == owner);
                return;
            }
            self.trees.retain(|_, tree| {
                let live = tree.removed.is_live();
                if live { tree.subs.changed(path, old); }
                live
            });
            self.notify_watches(path, rows_changed, |_| true);
        };
        fn notify_watches(&mut self, path: PathId, rows_changed: bool, include: impl Fn(MountToken) -> bool) -> () = {
            let ordinary = self.watches.get(&path);
            let rows = self.row_watches.get(&path).filter(|_| rows_changed);
            for token in ordinary.into_iter().flatten().chain(rows.into_iter().flat_map(|owners| owners.keys())) {
                if include(*token) && let Some(mount) = self.mounts.get_mut(token) { mount.changes.structural_dirty = true; }
            }
        };
        /// Replaces the node's bindings. A pre-applied value supersedes queued work for that property.
        pub fn replace_bindings<E: Into<BindingExpr>>(&mut self, tree: &UiTree, node: NodeId, bindings: impl IntoIterator<Item = BindingInput<E>>) -> () = {
            self.reap_dropped_mounts();
            self.replace_owned_bindings(tree, node, bindings, None, false);
        };
        /// Installs or clears the host's localizer and invalidates the cached locale revision.
        pub fn set_localizer(&mut self, localizer: Option<Box<dyn Localizer>>) -> () = {
            if localizer.is_some() || self.state.localizer.is_some() { self.state.environment.locale_revision = None; }
            self.state.localizer = localizer;
        };
        /// Returns the current localizer, if one is installed.
        pub fn localizer(&self) -> Option<&dyn Localizer> = self.state.localizer.as_deref();
        pub(crate) fn catalog_locale(&self) -> Option<&str> = self.localizer().map(Localizer::locale)
            .or_else(|| self.state.environment.system_locale.as_ref().map(|(_, tag)| tag.as_str()));
        /// Returns the injected localizer for host catalog updates.
        pub fn localizer_mut(&mut self) -> Option<&mut (dyn Localizer + 'static)> = self.state.localizer.as_deref_mut();
        /// Removes and returns the current localizer.
        pub fn take_localizer(&mut self) -> Option<Box<dyn Localizer>> = {
            let localizer = self.state.localizer.take();
            if localizer.is_some() { self.state.environment.locale_revision = None; }
            localizer
        };
        /// Compatibility wrapper for actions that do not require an additional mount candidate.
        /// Use [`Self::publish_frame`] to supply affected mounts and receive admission errors.
        pub fn drain_actions(&mut self, tree: &mut UiTree) -> Vec<UiAction> =
            {
                self.publish_frame(tree, []).map_or_else(|_| Vec::new(), |batch| batch.into_actions().collect())
            };
        pub(crate) fn evaluate_derived(&mut self, tree: &mut UiTree) -> usize = {
            self.reap_dropped_mounts();
            if self.batch.is_none() {
                self.release_delivered_projections(tree);
            }
            self.prune_surface_environments(tree);
            self.sync_mount_input(tree);
            self.sync_localizer();
            self.sync_tree_language(tree);
            self.settle_on(None, Some(tree)).expect("reactive settling retains bounded values")
        };
        /// Settles shared derived values and patches pending bindings for this tree.
        pub fn flush(&mut self, tree: &mut UiTree) -> FlushStats = {
            let derived = self.evaluate_derived(tree);
            let (mut stats, mut revealed) = self.flush_bindings(tree, derived, None);
            while revealed {
                let derived = self.evaluate_derived(tree);
                let (caught_up, next) = self.flush_bindings(tree, derived, None);
                stats.accumulate(caught_up);
                revealed = next;
            }
            stats
        };
    }

    /// Sets the fallback locale used when there is no application localizer.
    pub fn set_system_locale(&mut self, locale: Option<&str>, direction: Direction) {
        let environment = &mut self.state.environment;
        let previous = environment
            .system_locale
            .as_ref()
            .map(|(dir, tag)| (*dir, tag.as_str()));
        if previous != locale.map(|tag| (direction, tag)) {
            environment.system_locale = locale.map(|tag| (direction, tag.into()));
            if self.state.localizer.is_none() {
                environment.locale_revision = None;
                self.sync_localizer();
            }
        }
    }

    fn checkpoint(&mut self, mount: MountToken) -> Journal {
        let state = &self.state;
        Journal {
            mount,
            paths: state.paths.len(),
            temporary_cursor: state.interner.temporary_cursor(),
            added: SmallVec::new(),
            actions: state.actions.checkpoint(),
            environment: state.environment.clone(),
            touched: self.touched_path_buffers.pop().unwrap_or_default(),
            topology: None,
            attributions: FxHashMap::default(),
            projected: FxHashSet::default(),
            input_registered: false,
            surfaces: SmallVec::new(),
            surface_updates: SmallVec::new(),
            local_edits: FxHashMap::default(),
            value_revision: self.value_revision,
            privacy_generation: self.privacy_generation,
            evaluation_faults: self.evaluation_faults,
        }
    }

    /// Runs a group of local path edits in a savepoint of the enclosing publication.
    pub(crate) fn with_local_edit_checkpoint<T>(
        &mut self,
        edit: impl FnOnce(&mut Self) -> Result<T, SettlementOutcome>,
    ) -> Result<T, SettlementOutcome> {
        self.reap_dropped_mounts();
        let parent = self.journal.take();
        self.journal = Some(self.checkpoint(MountToken::default()));
        let result = edit(self);
        let mut checkpoint =
            mem::replace(&mut self.journal, parent).expect("local edit checkpoint");
        if result.is_err() {
            self.rollback_checkpoint(checkpoint);
        } else if let Some(parent) = &mut self.journal {
            for (path, before) in checkpoint.touched.drain() {
                if self
                    .state
                    .interner
                    .index(path)
                    .is_some_and(|index| index < parent.paths)
                    && !PathInterner::temporary_since(path, parent.temporary_cursor)
                {
                    parent.touched.entry(path).or_insert(before);
                }
            }
            for (address, before) in checkpoint.local_edits {
                parent.local_edits.entry(address).or_insert(before);
            }
            for (path, before) in checkpoint.attributions {
                parent.attributions.entry(path).or_insert(before);
            }
            self.recycle_touched_paths(checkpoint.touched);
        } else {
            for (path, (old, changed)) in self.checkpoint_notifications(&checkpoint) {
                self.notify(path, Some(&old), changed);
            }
            self.recycle_touched_paths(checkpoint.touched);
        }
        result
    }

    fn checkpoint_notifications(&self, journal: &Journal) -> MountNotifications {
        journal
            .touched
            .iter()
            .filter_map(|(&path, (before, old))| {
                self.state
                    .checkpoint_notification(path, before, old)
                    .map(|changed| (path, (old.value.clone(), changed)))
            })
            .collect()
    }

    fn finish_mount_preparation(&mut self, journal: Journal) -> MountNotifications {
        if let Some(batch) = &mut self.batch
            && batch.stage == PublicationStage::PhaseAStaging
        {
            let revision = batch.revision + 1;
            for (&path, (before, old)) in &journal.touched {
                if let Some(changed) = self.state.checkpoint_notification(path, before, old) {
                    batch.revision = revision;
                    batch.changed_at.insert(path, revision);
                    batch
                        .notifications
                        .entry(path)
                        .and_modify(|(_, changed_before)| *changed_before |= changed)
                        .or_insert_with(|| (old.value.clone(), changed));
                }
            }
            if !journal.added.is_empty()
                || !journal.touched.is_empty()
                || journal.input_registered
                || !journal.projected.is_empty()
                || !journal.surface_updates.is_empty()
                || !journal.local_edits.is_empty()
                || journal.actions != self.state.actions.checkpoint()
                || !journal.attributions.is_empty()
                || journal.evaluation_faults != self.evaluation_faults
                || journal.environment.locale_revision != self.state.environment.locale_revision
                || journal.topology.is_some()
            {
                batch.checkpoints.push(journal);
            } else {
                self.recycle_touched_paths(journal.touched);
            }
            FxHashMap::default()
        } else {
            let notifications = self.checkpoint_notifications(&journal);
            self.commit_checkpoint(journal);
            notifications
        }
    }

    fn recycle_touched_paths(&mut self, mut touched: TouchedPaths) {
        if touched.capacity() != 0 {
            touched.clear();
            self.touched_path_buffers.push(touched);
        }
    }

    fn commit_checkpoint(&mut self, journal: Journal) {
        self.recycle_touched_paths(journal.touched);
        let Some(mount) = self.mounts.get_mut(&journal.mount) else {
            return;
        };
        let surface_paths = journal
            .surfaces
            .iter()
            .flat_map(|key| self.surface_env[key].paths)
            .collect::<SmallVec<[_; 16]>>();
        mount
            .owned_paths
            .extend(journal.added.into_iter().filter(|&path| {
                PathInterner::temporary_since(path, journal.temporary_cursor)
                    && !self.state.projections.contains_key(&path)
                    && !self.state.channels.contains_key(&path)
                    && !surface_paths.contains(&path)
            }));
        mount.next_projections.extend(journal.projected);
    }

    fn rollback_checkpoint(&mut self, journal: Journal) {
        self.rollback_mount_schema(&journal);
        if journal.input_registered {
            self.mounts
                .get_mut(&journal.mount)
                .expect("active mount")
                .input = None;
        }
        for (key, before) in &journal.surface_updates {
            self.surface_env.insert(*key, *before);
        }
        for &(tree, surface) in &journal.surfaces {
            self.take_surface_environment(tree, surface);
        }
        for (&path, edit) in &journal.local_edits {
            if let Some(edit) = edit {
                self.local_edits.insert(path, edit.clone());
            } else {
                self.local_edits.remove(&path);
            }
        }
        self.value_revision = journal.value_revision;
        self.privacy_generation = journal.privacy_generation;
        self.evaluation_faults = journal.evaluation_faults;
        for &path in journal.touched.keys().chain(&journal.added) {
            self.bundle_changes.changed(path);
        }
        let touched = journal.rollback(&mut self.state, self.attributions.as_mut());
        self.recycle_touched_paths(touched);
    }

    /// Reads only queued presence and part bindings before publication begins.
    fn pending_mount_bindings(
        &self,
        tree: &UiTree,
        owner: MountToken,
        include_layout: bool,
    ) -> SmallVec<[BindingId; 16]> {
        let Some(TreeSubscriptions { nodes, subs, .. }) = self.trees.get(&tree.id()) else {
            return SmallVec::new();
        };
        let mut work = SmallVec::<[BindingId; 16]>::new();
        work.extend(
            subs.work
                .get(&owner)
                .into_iter()
                .flatten()
                .copied()
                .filter(|&id| {
                    subs.bindings
                        .get(id)
                        .is_some_and(|binding| !matches!(binding.pending, None | Some(Unchanged)))
                }),
        );
        let values = self.state.value_slots();
        let mut select = |path, before| {
            let Some(readers) = subs
                .paths
                .get(&path)
                .filter(|readers| !readers.selectors.is_empty())
            else {
                return;
            };
            let after = ValueKey::selector_key(value_at(values, path)).ok();
            if before != after {
                work.extend([before, after].into_iter().flatten().flat_map(|key| {
                    readers
                        .selectors
                        .get(&key)
                        .into_iter()
                        .flatten()
                        .map(|&(id, _)| id)
                }));
            }
        };
        for (&path, before) in &subs.selected_before {
            select(path, before.clone());
        }
        if let Some(batch) = &self.batch {
            for (&path, (old, _)) in &batch.notifications {
                select(path, ValueKey::selector_key(old).ok());
            }
        }
        if let Some(journal) = &self.journal {
            for (&path, (old_state, old)) in &journal.touched {
                if self.state.value_equals(path, &old.value)
                    && self.slot(path).is_none_or(|slot| {
                        slot.revision == old_state.revision && slot.fault == old_state.fault
                    })
                {
                    continue;
                }
                select(path, ValueKey::selector_key(&old.value).ok());
            }
            for &path in journal.touched.keys() {
                if let Some(readers) = subs.paths.get(&path) {
                    work.extend(readers.direct.iter().map(|&(id, _)| id));
                }
            }
        }
        if let Some(batch) = &self.batch {
            for path in batch.notifications.keys() {
                if let Some(readers) = subs.paths.get(path) {
                    work.extend(readers.direct.iter().map(|&(id, _)| id));
                }
            }
        }
        if include_layout {
            let samples = subs.layout.get(&owner);
            for (node, sample) in samples.into_iter().flatten() {
                if sample.settled_revision == tree.settled_layout_revision() {
                    continue;
                }
                let changed = sample.read(tree, node).changes(sample.settled);
                work.extend(nodes[node].bindings.iter().copied().filter(|&id| {
                    sample.unread(&subs.bindings[id], tree.layout_feedback_revision(), changed) != 0
                }));
            }
        }
        work.sort_unstable();
        work.dedup();
        work
    }

    pub(crate) fn pending_binding_nodes(
        &self,
        tree: &UiTree,
        owner: MountToken,
        mut include: impl FnMut(NodeId, &str) -> bool,
    ) -> SmallVec<[NodeId; 16]> {
        let mut nodes = SmallVec::new();
        if let Some(registry) = self.trees.get(&tree.id()) {
            for id in self.pending_mount_bindings(tree, owner, false) {
                if let Some(binding) = registry.subs.bindings.get(id)
                    && binding.owner == owner
                    && binding_can_run(tree, binding, &self.mounts)
                    && include(binding.node, &binding.prop)
                {
                    nodes.push(binding.node);
                }
            }
            nodes.sort_unstable();
            nodes.dedup();
        }
        nodes
    }

    pub(crate) fn preflight_presence(
        &mut self,
        tree: &UiTree,
        owner: MountToken,
        structural: bool,
        closing: &mut SmallVec<[NodeId; 4]>,
    ) -> Checked<(FxHashMap<NodeId, Option<SmolStr>>, bool)> {
        let mut parts = FxHashMap::default();
        let Some(TreeSubscriptions { nodes, subs, .. }) = self.trees.get(&tree.id()) else {
            return Ok((parts, false));
        };
        let work = self.pending_mount_bindings(tree, owner, true);
        let samples = subs.layout.get(&owner);
        let evaluate = |binding: &Binding, scratch: &mut EvalScratch| {
            let max_bytes = nodes
                .get(binding.node)
                .and_then(|node| node.max_string_bytes)
                .unwrap_or(usize::MAX);
            let metrics = samples
                .and_then(|samples| samples.get(binding.node))
                .map_or_else(NodeMetrics::default, |sample| {
                    sample
                        .read(tree, binding.node)
                        .binding_metrics(tree, binding.node)
                });
            self.state
                .eval_binding(
                    &binding.expr,
                    scratch,
                    binding.previous.as_ref(),
                    (max_bytes, metrics),
                )
                .map_err(|error| eval_issue(error, max_bytes, SourceSpan::default()))
        };
        let eligible = |binding: &Binding| {
            binding.owner == owner && binding_can_run(tree, binding, &self.mounts)
        };
        let mut has_presence = false;
        let mut reversing = false;
        let changes = self.mounts.get(&owner).map(|mount| &mount.changes);
        for &id in &work {
            let Some(binding) = subs.bindings.get(id).filter(|binding| eligible(binding)) else {
                continue;
            };
            if !binding.is_presence {
                if changes.and_then(|changes| changes.presence_default_property(binding.node))
                    == Some(binding.prop.as_str())
                    && evaluate(binding, &mut self.scratch)?.as_bool().is_none()
                {
                    return Err(crate::blueprint::invalid(
                        SourceSpan::default(),
                        "presence default requires a non-null boolean",
                    )
                    .into());
                }
                continue;
            }
            has_presence = true;
            match evaluate(binding, &mut self.scratch)? {
                Bool(false) => closing.push(binding.node),
                Bool(true) => {
                    reversing |= tree
                        .pseudo_state(binding.node)
                        .contains(fret_core::PseudoState::EXITING)
                }
                _ => {
                    return Err(crate::blueprint::invalid(
                        SourceSpan::default(),
                        "presence port requires a non-null boolean",
                    )
                    .into());
                }
            }
        }
        if !structural {
            for id in work {
                let Some(binding) = subs
                    .bindings
                    .get(id)
                    .filter(|binding| !binding.is_presence && eligible(binding))
                else {
                    continue;
                };
                if !has_presence && binding.prop != "part" {
                    continue;
                }
                if closing.iter().any(|&root| {
                    std::iter::successors(Some(binding.node), |&node| tree.parent(node))
                        .any(|node| node == root)
                }) {
                    continue;
                }
                let value = match evaluate(binding, &mut self.scratch) {
                    Err(issue)
                        if matches!(issue.kind, crate::ValidationKind::Arithmetic(_))
                            && binding.prop != "part"
                            && !binding.prop.starts_with("@fact:") =>
                    {
                        continue;
                    }
                    result => result?,
                };
                if binding.prop == "part" {
                    parts.insert(binding.node, value.as_str().map(SmolStr::new));
                }
            }
        }
        Ok((parts, reversing))
    }

    pub(crate) fn has_staged_structural_changes(&self, owner: MountToken) -> bool {
        let watched = |path| self.mount_watches_path(owner, path);
        self.staged_paths_since(0).any(watched)
            || self.journal.as_ref().is_some_and(|journal| {
                journal.touched.iter().any(|(&path, (before, old))| {
                    watched(path)
                        && (!self.state.value_equals(path, &old.value)
                            || self
                                .slot(path)
                                .is_some_and(|slot| slot.fault != before.fault))
                })
            })
    }

    pub(crate) fn check_affected_mounts<'tree>(
        &self,
        tree: impl Fn(TreeId) -> Option<&'tree UiTree>,
        includes: impl Fn(MountToken) -> bool,
    ) -> Checked<()> {
        let missing = |owner: MountToken| {
            !includes(owner)
                && self.mounts.get(&owner).is_some_and(|mount| {
                    tree(mount.tree).is_none_or(|tree| tree.kind(mount.root).is_some())
                })
        };
        let affected = self.staged_paths_since(0).find_map(|path| {
            self.watches
                .get(&path)
                .into_iter()
                .flatten()
                .chain(
                    self.row_watches
                        .get(&path)
                        .into_iter()
                        .flat_map(|owners| owners.keys()),
                )
                .copied()
                .find(|&owner| missing(owner))
                .or_else(|| {
                    self.trees.values().find_map(|partition| {
                        if !partition.removed.is_live() {
                            return None;
                        }
                        let subs = &partition.subs;
                        let readers = subs.paths.get(&path)?;
                        readers
                            .direct
                            .iter()
                            .chain(readers.selectors.values().flatten())
                            .map(|&(id, _)| &subs.bindings[id])
                            .find_map(|binding| {
                                let owner = binding.owner;
                                (missing(owner)
                                    && !self.mounts[&owner].pooled
                                    && (binding.is_presence
                                        || binding.prop == "part"
                                        || self.mounts[&owner]
                                            .changes
                                            .presence_default_property(binding.node)
                                            == Some(binding.prop.as_str())))
                                .then_some(owner)
                            })
                    })
                })
        });
        if let Some(owner) = affected {
            let namespace = &self.mounts[&owner].namespace;
            return Err(crate::blueprint::invalid(
                SourceSpan::default(),
                format!(
                    "affected mount `{}` must participate in publication",
                    namespace.0
                ),
            )
            .into());
        }
        Ok(())
    }

    pub(crate) fn mount_reads_for_admission(
        &self,
        tree: TreeId,
        owner: MountToken,
        path: PathId,
    ) -> bool {
        self.mount_watches_path(owner, path)
            || self
                .trees
                .get(&tree)
                .and_then(|tree| {
                    tree.subs
                        .paths
                        .get(&path)
                        .map(|readers| (&tree.subs, readers))
                })
                .is_some_and(|(subs, readers)| {
                    readers
                        .direct
                        .iter()
                        .chain(readers.selectors.values().flatten())
                        .any(|&(id, _)| subs.bindings[id].owner == owner)
                })
    }

    fn mount_watches_path(&self, owner: MountToken, path: PathId) -> bool {
        self.watches
            .get(&path)
            .is_some_and(|owners| owners.contains(&owner))
            || self
                .row_watches
                .get(&path)
                .is_some_and(|owners| owners.contains_key(&owner))
    }

    pub(crate) fn replace_owned_bindings<E: Into<BindingExpr>>(
        &mut self,
        tree: &UiTree,
        node: NodeId,
        bindings: impl IntoIterator<Item = BindingInput<E>>,
        owner: Option<(MountToken, Option<usize>)>,
        frozen: bool,
    ) {
        self.replace_node_bindings(
            tree,
            node,
            bindings
                .into_iter()
                .map(|(prop, expr, seed)| (prop, expr, seed, None)),
            owner,
            (false, frozen, false),
        );
    }

    pub(crate) fn replace_effect_bindings(
        &mut self,
        tree: &UiTree,
        node: NodeId,
        inputs: impl IntoIterator<Item = EffectRead>,
        owner: (MountToken, Option<usize>),
        rebase: bool,
    ) {
        self.replace_node_bindings(
            tree,
            node,
            inputs
                .into_iter()
                .map(|read| (read.name, read.expr, None, Some(read.effect))),
            Some(owner),
            (true, false, rebase),
        );
    }

    /// Schedules fresh focus observations for a recycled node.
    pub(crate) fn rebase_effect_bindings(&mut self, tree: TreeId, node: NodeId) {
        let Some(TreeSubscriptions { nodes, subs, .. }) = self.trees.get_mut(&tree) else {
            return;
        };
        subs.focus_requests.remove(&node);
        let Some(links) = nodes.get(node) else {
            return;
        };
        for &id in &links.bindings {
            let binding = &mut subs.bindings[id];
            if binding.effect.is_some() {
                binding.previous = None;
                binding.enqueue(id, &mut subs.work, Forced);
            }
        }
    }

    fn replace_node_bindings<E: Into<BindingExpr>>(
        &mut self,
        tree: &UiTree,
        node: NodeId,
        bindings: impl IntoIterator<Item = (SmolStr, E, Option<UiValue>, Option<BindingEffect>)>,
        owner: Option<(MountToken, Option<usize>)>,
        (effects, frozen, rebase): (bool, bool, bool),
    ) {
        if tree.kind(node).is_none() {
            return;
        }
        let mut incoming = SmallVec::<[_; 2]>::from_iter(bindings.into_iter().enumerate());
        if effects
            && incoming.is_empty()
            && self.trees.get(&tree.id()).is_none_or(|tree| {
                tree.nodes.get(node).is_none_or(|links| {
                    links
                        .bindings
                        .iter()
                        .all(|&id| tree.subs.bindings[id].effect.is_none())
                })
            })
        {
            return;
        }
        if incoming.is_empty()
            && owner.is_none_or(|(_, limit)| limit.is_none())
            && self
                .trees
                .get(&tree.id())
                .and_then(|tree| tree.nodes.get(node))
                .is_none_or(|node| node.max_string_bytes.is_none() && node.bindings.is_empty())
        {
            self.unsubscribe_node(tree.id(), node);
            return;
        }
        incoming.sort_unstable_by(|(left_order, (left, ..)), (right_order, (right, ..))| {
            left.cmp(right).then_with(|| right_order.cmp(left_order))
        });
        incoming.dedup_by(|(_, (left, ..)), (_, (right, ..))| left == right);
        let presence =
            owner.and_then(|(token, _)| self.mount_changes(token)?.presence_property(node));
        let values = self.state.value_slots();
        let subscriptions = self
            .trees
            .entry(tree.id())
            .or_insert_with(|| TreeSubscriptions::new(tree));
        subscriptions.prune(tree);
        let TreeSubscriptions { nodes, subs, .. } = subscriptions;
        let Some(entry) = nodes.entry(node) else {
            return;
        };
        let links = entry.or_default();
        if let Some((mount, limit)) = owner {
            if links.owner != mount {
                subs.remove_layout(node, links.owner);
            }
            links.owner = mount;
            links.max_string_bytes = limit;
        }
        links.bindings.sort_unstable_by(|&left, &right| {
            subs.bindings[left].prop.cmp(&subs.bindings[right].prop)
        });
        let mut replaced = SmallVec::<[_; 2]>::new();
        links.bindings.retain(|&mut id| {
            if subs.bindings[id].effect.is_some() == effects {
                replaced.push(id);
                false
            } else {
                true
            }
        });
        if rebase {
            subs.focus_requests.remove(&node);
        }
        let mut previous = replaced.into_iter().peekable();
        for (_, (property, expr, seed, effect)) in incoming {
            let expr = expr.into();
            let is_presence = presence == Some(property.as_str());
            subs.settle_binding(&expr, values);
            while previous
                .peek()
                .is_some_and(|&id| subs.bindings[id].prop < property)
            {
                subs.remove_binding(previous.next().expect("peeked binding"));
            }
            let old = previous.next_if(|&id| subs.bindings[id].prop == property);
            let retained = old.filter(|&id| {
                let binding = &subs.bindings[id];
                binding.owner == links.owner
                    && binding.expr == expr
                    && binding.is_presence == is_presence
                    && binding.effect.as_deref() == effect.as_ref()
            });
            let id = if let Some(id) = retained {
                if rebase {
                    subs.bindings[id].previous = None;
                }
                if !effects || rebase {
                    subs.seed(id, seed, self.privacy_generation);
                }
                Some(id)
            } else {
                if let Some(id) = old {
                    subs.remove_binding(id);
                }
                subs.insert(
                    node,
                    links.owner,
                    (property, expr, seed),
                    values,
                    (is_presence, self.privacy_generation, effect),
                )
            };
            if let Some(id) = id {
                links.bindings.push(id);
                if frozen && !subs.bindings[id].is_presence {
                    subs.bindings[id].enqueue(id, &mut subs.work, Forced);
                }
            }
        }
        for id in previous {
            subs.remove_binding(id);
        }
        subs.track_layout(node, links);
        if links.bindings.is_empty() && links.max_string_bytes.is_none() {
            self.unsubscribe_node(tree.id(), node);
        }
    }

    pub(crate) fn settle_on(
        &mut self,
        validate: Option<&FxHashSet<PathId>>,
        tree: Option<&UiTree>,
    ) -> Checked<usize> {
        let mut count = 0;
        let mut next = 0;
        while let Some((bit, path)) = self.state.derived_work.next(next) {
            next = bit + 1;
            if tree.is_some_and(|tree| self.only_parked_readers(tree, path)) {
                continue;
            }
            self.touch(path);
            self.state.derived_work.set(bit, false);
            let index = self.state.interner.index(path).expect("live computed path");
            self.state.paths[index].queued = false;
            let state = &self.state;
            let slot = &state.paths[index];
            let computed = slot.computed.as_ref().expect("queued expression");
            let (span, max_bytes, authored) =
                (computed.span, computed.max_string_bytes, computed.authored);
            let value = if let Some(format) = &computed.buffered
                && slot.can_buffer_format()
            {
                format
                    .write(state.value_slots(), &mut self.formatted, max_bytes)
                    .map(|()| DerivedValue::Formatted)
            } else {
                let previous = state.values.text(index).map(|_| &state.values[index]);
                state
                    .eval(&computed.expr, &mut self.scratch, previous, max_bytes)
                    .map(DerivedValue::Value)
            };
            match value {
                Ok(DerivedValue::Value(ref value))
                    if self.state.paths[index]
                        .local_type
                        .as_ref()
                        .is_some_and(|ty| !ty.accepts(value)) =>
                {
                    if validate.is_some_and(|paths| paths.contains(&path)) {
                        return Err(crate::blueprint::invalid(
                            span,
                            "computed value does not match its linked type",
                        )
                        .into());
                    }
                }
                Ok(DerivedValue::Value(ref value)) if !value_is_finite(value) => {}
                Ok(value) => {
                    let cause = self.take_computed_cause(path);
                    let slot = &mut self.state.paths[index];
                    let cleared = slot.fault.take().is_some() && slot.secret.is_none();
                    slot.initialized = true;
                    let changed = match value {
                        DerivedValue::Value(value) => self.write_from(path, value, cause),
                        DerivedValue::Formatted => self.write_formatted(path, index, cause),
                    };
                    if cleared && !changed {
                        self.value_changed_from(path, None, None, cause);
                    }
                }
                Err(EvalError::Arithmetic(fault)) if authored => {
                    self.set_path_fault(path, Some(fault));
                }
                Err(error) if validate.is_some_and(|paths| paths.contains(&path)) => {
                    return Err(eval_issue(error, max_bytes, span));
                }
                // Reactive host updates keep the last successful result and retry on the next change.
                Err(_) => {}
            }
            count += 1;
        }
        Ok(count)
    }

    accessors! {
        pub(crate) fn settle(&mut self, validate: Option<&FxHashSet<PathId>>) -> Checked<usize> = self.settle_on(validate, None);
        pub(crate) fn flush_bindings(&mut self, tree: &mut UiTree, derived_evaluated: usize, owner: Option<MountToken>) -> (FlushStats, bool) = {
            self.flush_binding_phase(tree, derived_evaluated, owner, BindingPhase::Values)
        };
        pub(crate) fn flush_presence_bindings(&mut self, tree: &mut UiTree, owner: MountToken) -> FlushStats = {
            self.flush_binding_phase(tree, 0, Some(owner), BindingPhase::Presence).0
        };
        fn flush_binding_phase(&mut self, tree: &mut UiTree, derived_evaluated: usize, owner: Option<MountToken>, phase: BindingPhase) -> (FlushStats, bool) = {
            let presence_only = phase == BindingPhase::Presence;
            let mut stats = FlushStats { derived_evaluated, ..FlushStats::default() };
            let closing = self.batch.as_ref().map_or(&[][..], |batch| &batch.closing_layers);
            let Some(bindings) = self.trees.get_mut(&tree.id()) else { return (stats, false) };
            bindings.prune(tree);
            if bindings.nodes.is_empty() {
                if bindings.subs.focus_requests.is_empty() { self.trees.remove(&tree.id()); }
                return (stats, false);
            }
            let TreeSubscriptions { nodes, subs, .. } = bindings;
            subs.settle_selection(self.state.value_slots());
            subs.poll_layout(tree, nodes, owner);
            if phase == BindingPhase::Values {
                let finished: SmallVec<[_; 8]> = tree.drain_finished_text_edits(|id| owner.is_none_or(|m| nodes.get(*id).is_some_and(|links| links.owner == m))).collect();
                for &id in finished
                .into_iter()
                .filter_map(|node| nodes.get(node))
                .flat_map(|links| &links.bindings)
                {
                    let binding = &mut subs.bindings[id];
                    match (binding.prop.as_str(), binding.pending, &binding.previous) {
                        ("value", None | Some(Unchanged), Some(value)) if !in_closing_layer(tree, binding.node, closing) && binding_can_run(tree, binding, &self.mounts) => {
                            let patched = tree.node_mut(binding.node).is_ok_and(|mut node| node.apply_property("value", value));
                            stats.bindings_patched += usize::from(patched);
                        }
                        ("value", ..) => binding.enqueue(id, &mut subs.work, Forced),
                        _ => {}
                    }
                }
            }
            let mut promoted = SmallVec::<[_; 2]>::new();
            let mut revealed = false;
            let mut apply = |work: &mut Vec<BindingId>| {
                work.retain(|&id| {
                    let Some(binding) = subs.bindings.get_mut(id) else { return false };
                    if presence_only != binding.is_presence { return true; }
                    match phase {
                        BindingPhase::LayoutFocus(surface) => {
                            if !binding.layout_focus() { return true; }
                            let root = tree.interaction_root(binding.node);
                            if surface.is_some_and(|surface| surface != root)
                                || !tree.has_settled_surface_layout(root) { return true; }
                        }
                        _ if binding.layout_focus() => return true,
                        _ => {}
                    }
                    if matches!(binding.pending, None | Some(Unchanged)) {
                        binding.pending = None;
                        return false;
                    }
                    if in_closing_layer(tree, binding.node, closing)
                        || !binding_can_run(tree, binding, &self.mounts)
                            && !(binding.pending == Some(PlacementCleared)
                                && !binding_exiting(tree, binding.node)
                                && matches!(tree.placement_status(binding.node), None | Some(PlacementStatus::Hidden | PlacementStatus::Unprojectable)))
                    {
                        return true;
                    }
                    let layout_feedback = matches!(binding.pending.take(), Some(Layout | PlacementCleared));
                    stats.bindings_evaluated += 1;
                    let links = nodes.get(binding.node);
                    let max_bytes = links.and_then(|node| node.max_string_bytes).unwrap_or(usize::MAX);
                    let metrics = if binding.expr.self_metrics() != 0 {
                        subs.layout.get(&binding.owner).and_then(|samples| samples.get(binding.node))
                            .map_or_else(NodeMetrics::default, |sample| sample.settled.binding_metrics(tree, binding.node))
                    } else { NodeMetrics::default() };
                    if let Some(BindingEffect { seat_role }) = binding.effect.as_deref() {
                        let seat = self.mounts.get(&binding.owner)
                            .and_then(|mount| mount.effect_seat(tree, seat_role.as_deref()));
                        if let Some(value) = binding.read_effect(
                            &self.state, &mut self.scratch, &mut self.evaluation_faults,
                            self.privacy_generation, (max_bytes, metrics),
                        ) {
                            if crate::motion::impulse_fired(binding.previous.as_ref(), Some(&value))
                                && let Some(seat) = seat
                                && let Some(request) = crate::patch::FocusRequest::capture(tree, binding.node, seat)
                            {
                                subs.focus_requests.insert(binding.node, request);
                            }
                            binding.previous = Some(value);
                        } else if binding.expr.dependencies().any(|path| self.state.is_redacted(path)) {
                            subs.focus_requests.remove(&binding.node);
                        }
                        return false;
                    }
                    let previous = (binding.privacy_generation == self.privacy_generation)
                        .then_some(binding.previous.as_ref()).flatten();
                    let mut value = match self.state.eval_binding(&binding.expr, &mut self.scratch, previous, (max_bytes, metrics)) {
                        Ok(value) => value,
                        Err(EvalError::Arithmetic(fault)) if !presence_only => {
                            if binding.expr.dependencies().all(|path| !self.state.is_redacted(path)) {
                                self.evaluation_faults.record(fault);
                            }
                            if previous.is_none() && let Some(mount) = self.mounts.get_mut(&binding.owner) {
                                mount.changes.queue_configuration_from(binding.node, layout_feedback);
                            }
                            return false;
                        }
                        Err(_) => return false,
                    };
                    binding.privacy_generation = self.privacy_generation;
                    if binding.prop.starts_with("@fact:") {
                        if binding.previous.as_ref().is_none_or(|previous| !values_equal(previous, &value)) {
                            if let Some(mount) = self.mounts.get_mut(&binding.owner) {
                                mount.changes.queue_configuration_from(binding.node, layout_feedback);
                            }
                            binding.previous = Some(value);
                        }
                        return false;
                    }
                    let mount = self.mounts.get_mut(&binding.owner);
                    if binding.prop == "material"
                        && let Some(layout) = mount.as_ref().and_then(|m| m.changes.material_layout(binding.node))
                    {
                        let lease = resolve_material(
                            &self.materials, &self.material_sources, &self.state, &value,
                            binding.expr.source_path(), layout,
                        ).unwrap_or_default();
                        if lease.is_none() { value = I64(0); }
                        let _ = tree.set_material_paint_lease(binding.node, lease);
                    }
                    let introduces_material = binding.prop == "material"
                        && !matches!(tree.kind(binding.node), Some(NodeKind::Custom { .. }));
                    if mount.is_some()
                        && !valid_compositing_binding(
                            &binding.prop,
                            &value,
                            binding.prop == "id" && matches!(tree.kind(binding.node), Some(NodeKind::RenderSlot { .. })),
                        )
                    {
                        return false;
                    }
                    let was_hidden = matches!(binding.prop.as_str(), "display" | "aria-hidden")
                        && !tree.eligibility(binding.node).is_painted();
                    let patch = |tree: &mut UiTree| crate::asset::patch_texture_resource_binding(tree, binding.node, &binding.prop, &value)
                        .or_else(|| mount.as_deref().and_then(|mount| mount.changes.patch_style_binding(tree, binding.node, &binding.prop, &value)))
                        .unwrap_or_else(|| tree.node_mut(binding.node).is_ok_and(|mut node| node.apply_property(&binding.prop, &value)));
                    let patched = if layout_feedback { tree.with_layout_feedback(patch) } else { patch(tree) };
                    stats.bindings_patched += usize::from(patched);
                    // A reader earlier in the work queue may have parked before its branch opened.
                    revealed |= was_hidden && patched && tree.eligibility(binding.node).is_painted();
                    if patched && introduces_material { promoted.push((binding.node, binding.owner)); }
                    if binding.previous.as_ref().is_none_or(|previous| !values_equal(previous, &value)) {
                        if let Some(mount) = mount {
                            mount.changes.update_binding(binding.node, &binding.prop, &value, layout_feedback);
                        }
                        binding.previous = Some(value);
                    }
                    false
                });
            };
            if let Some(owner) = owner {
                subs.work.get_mut(&owner).into_iter().for_each(apply);
            } else { subs.work.values_mut().for_each(&mut apply); }
            // A vertex count may have settled before its node acquired a custom material.
            for (node, owner) in promoted {
                let count = nodes.get(node).into_iter().flat_map(|links| &links.bindings)
                    .map(|&id| &subs.bindings[id]).find(|binding| binding.prop == "vertex-count")
                    .and_then(|binding| binding.previous.as_ref())
                    .or_else(|| self.mounts.get(&owner)?.changes.prop(node, "vertex-count"));
                if let Some(count) = count {
                    stats.bindings_patched += usize::from(tree.node_mut(node).is_ok_and(|mut node| node.apply_property("vertex-count", count)));
                }
            }
            (stats, revealed)
        };
        pub(crate) fn sync_localizer(&mut self) -> () = {
            let state = &mut self.state;
            let localizer = state.localizer.as_deref();
            let revision = localizer.map(Localizer::revision);
            if state.environment.locale_revision.replace(revision) == Some(revision) { return; }
            state.environment.language = Some(localizer.map_or_else(|| {
                state.environment.system_locale.as_ref().map_or((Direction::Ltr, None), |(direction, tag)| {
                    (*direction, Some(tag.clone()))
                })
            }, |host| (host.direction(), Some(host.locale().into()))));
            let stamp = state.paths[0].revision.wrapping_add(1);
            self.write(PathId::LOCALE_REV, I64(stamp as i64));
            for name in ["$locale.dir", "$locale.tag"] {
                if let Some(path) = self.find_path(name) { self.refresh_locale_token(path, name); }
            }
        };
        pub(crate) fn locale_direction(&self) -> Option<Direction> = Some(self.state.environment.language.as_ref()?.0);
        pub(crate) fn refresh_locale_token(&mut self, path: PathId, name: &str) -> () = {
            let value = match name {
                "$locale.dir" => if self.locale_direction().is_some_and(|direction| direction.is_rtl()) { "rtl" } else { "ltr" },
                "$locale.tag" => self.state.environment.language.as_ref().and_then(|(_, locale)| locale.as_deref()).unwrap_or("und"),
                _ => return,
            };
            let value = Str(value.into());
            let _ = self.set(path, value);
        };
        pub(crate) fn sync_tree_language(&mut self, tree: &mut UiTree) -> () = {
            if let Some((direction, locale)) = &self.state.environment.language { tree.set_root_language(*direction, locale.clone()); }
        };
    }

    pub(crate) fn pool_defaults(&mut self, token: MountToken) -> Option<Box<[(PathId, UiValue)]>> {
        if self.has_structural_reads(token) {
            return None;
        }
        let mount = self.mounts.get(&token)?;
        let mut defaults: Vec<_> = mount
            .sources
            .definitions
            .state
            .union(&mount.owned_paths)
            .filter(|&&path| self.origin(path) == Some(Local) && self.is_writable(path))
            .filter_map(|&path| Some((path, self.public_value(path)?.clone())))
            .collect();
        defaults.sort_unstable_by_key(|(path, _)| path.0);
        self.mounts.get_mut(&token)?.pooled = true;
        Some(defaults.into_boxed_slice())
    }

    pub(crate) fn retire_pooled_edits(
        &mut self,
        tree: &mut UiTree,
        paths: impl IntoIterator<Item = PathId>,
    ) {
        let retired: FxHashSet<_> = paths.into_iter().collect();
        if retired.is_empty() {
            return;
        }
        let state = &self.state;
        let belongs = |path| retired.contains(&state.row_source_path(path));
        self.local_edits.retain(|&(path, _), _| !belongs(path));
        tree.retire_queued_path_edits(|_, path| belongs(path));
    }

    pub(crate) fn cancel_mount_edits(&mut self, tree: &mut UiTree, owns: impl Fn(NodeId) -> bool) {
        let tree_id = tree.id();
        self.local_edits
            .retain(|_, edit| edit.owner.tree != tree_id || !owns(edit.owner.source));
        tree.retire_queued_path_edits(|source, _| owns(source));
    }

    pub(crate) fn route_publication_action(
        &mut self,
        tree: &UiTree,
        action: &PublishedAction,
        proposal: Option<&CoreEditProposal>,
    ) -> (Option<UiAction>, Option<SettlementOutcome>) {
        self.route_edit(
            tree.id(),
            action.action.clone(),
            action.writer,
            action.occupant,
            proposal,
        )
    }

    pub(crate) fn retire_local_edit_occupants(&mut self, tree: &UiTree) {
        self.local_edits.retain(|_, edit| {
            edit.owner.tree != tree.id()
                || edit
                    .occupant
                    .is_none_or(|occupant| occupant.is_live_in(tree))
                || tree.pending_actions().iter().any(|action| {
                    matches!(action, UiAction::SetPath {
                        source, seat, tx, phase: EditPhase::Cancel, ..
                    } if (*source, *seat, *tx) == (edit.owner.source, edit.owner.seat, edit.owner.tx))
                })
        });
    }

    fn route_edit(
        &mut self,
        tree: TreeId,
        action: UiAction,
        writer: Option<WriterAuthority>,
        occupant: Option<OccupantId>,
        proposal: Option<&CoreEditProposal>,
    ) -> (Option<UiAction>, Option<SettlementOutcome>) {
        use SettlementOutcome::Rejected;
        let UiAction::SetPath {
            source,
            path,
            mode,
            phase,
            source_kind,
            reason,
            seat,
            surface,
            tx,
            channel,
        } = action
        else {
            return (Some(action), None);
        };
        self.reap_dropped_mounts();
        let selected_writer = writer.unwrap_or_else(|| self.writer_authority(path));
        let (base, selected) = self.canonical_local_address(path, channel);
        let (bound, host) = match selected_writer {
            WriterAuthority::HostPath(bound)
            | WriterAuthority::ProjectedHostPath { local: bound, .. } => (bound, true),
            WriterAuthority::MountedLocalPath(bound) => (bound, false),
            _ => return (None, (phase == EditPhase::Commit).then_some(Rejected)),
        };
        let retiring_host_edit = host
            && phase == EditPhase::Cancel
            && (writer.is_some()
                || self
                    .retiring_projections
                    .get(&tree)
                    .is_some_and(|paths| paths.contains(&bound)));
        if (bound != path && self.canonical_local_address(bound, None) != (base, selected))
            || (!retiring_host_edit
                && (!self.is_writable(path) || self.writer_authority(bound) != selected_writer))
        {
            return (None, (phase == EditPhase::Commit).then_some(Rejected));
        }
        match &mode {
            EditMode::RelativeDelta(operand) | EditMode::ScaleRatio(operand)
                if !operand.is_finite() =>
            {
                return (None, Some(Rejected));
            }
            EditMode::Absolute(value) if phase != EditPhase::Cancel => {
                let limit = self
                    .trees
                    .get(&tree)
                    .and_then(|tree| tree.nodes.get(source))
                    .and_then(|node| node.max_string_bytes);
                let valid = if let Some(channel) = selected {
                    self.public_value(base)
                        .and_then(|vector| channel.merge(vector, value))
                        .is_some_and(|value| self.can_set_value(base, &value))
                } else {
                    self.can_set_value(path, value)
                };
                if limit.is_some_and(|max| !value.strings_fit(max)) || !valid {
                    return (None, (phase == EditPhase::Commit).then_some(Rejected));
                }
            }
            _ => {}
        }
        if host {
            let (base, mode) = if let Some(lens) = self.value_lenses.get(&path)
                && selected.is_none()
                && !matches!(selected_writer, WriterAuthority::ProjectedHostPath { .. })
            {
                let proposal = self
                    .public_value(path)
                    .and_then(|current| mode.apply_to(current))
                    .and_then(|value| {
                        ValueField::replace(
                            &lens.fields,
                            self.public_value(lens.base)?.clone(),
                            value,
                        )
                    })
                    .filter(|value| self.can_set_value(lens.base, value));
                let mode = match proposal {
                    Some(value) => EditMode::Absolute(value),
                    None if phase == EditPhase::Cancel => mode,
                    None => return (None, (phase == EditPhase::Commit).then_some(Rejected)),
                };
                (lens.base, mode)
            } else {
                (base, mode)
            };
            return (
                Some(UiAction::SetPath {
                    source,
                    path: base,
                    mode,
                    phase,
                    source_kind,
                    reason,
                    seat,
                    surface,
                    tx,
                    channel: selected,
                }),
                None,
            );
        }
        let version_path = match selected_writer {
            WriterAuthority::MountedLocalPath(bound) => bound,
            _ => path,
        };
        let owner = LocalEditOwner {
            tree,
            source,
            seat,
            tx,
        };
        (
            None,
            self.route_local_edit(
                (base, selected),
                version_path,
                (owner, occupant),
                phase,
                mode,
                proposal,
            ),
        )
    }

    fn canonical_local_address(
        &self,
        path: PathId,
        channel: Option<VectorChannel>,
    ) -> LocalAddress {
        self.vector_projection(path)
            .map_or((path, channel), |(base, channel)| (base, Some(channel)))
    }

    fn equivalent_local_path(&self, mut left: PathId, mut right: PathId) -> bool {
        while left != right {
            let (Some(l), Some(r)) = (
                self.state.projections.get(&left),
                self.state.projections.get(&right),
            ) else {
                return false;
            };
            if l.key_field != r.key_field || l.key != r.key || l.field != r.field {
                return false;
            }
            (left, right) = (l.list, r.list);
        }
        true
    }

    fn active_local_address(&self, address: LocalAddress) -> Option<LocalAddress> {
        if self.local_edits.contains_key(&address) {
            return Some(address);
        }
        self.local_edits.keys().copied().find(|&(path, channel)| {
            (channel == address.1 || channel.is_none() || address.1.is_none())
                && self.equivalent_local_path(path, address.0)
        })
    }

    fn retire_local_path(&mut self, path: PathId) {
        self.local_edits
            .retain(|&(base, _), edit| base != path && edit.version_path != path);
    }

    fn route_local_edit(
        &mut self,
        address: LocalAddress,
        version_path: PathId,
        (owner, occupant): (LocalEditOwner, Option<OccupantId>),
        phase: EditPhase,
        mode: EditMode,
        proposal: Option<&CoreEditProposal>,
    ) -> Option<SettlementOutcome> {
        use SettlementOutcome::*;
        let (path, channel) = address;
        let read = |store: &Self| {
            let base = if channel.is_some() {
                store.public_value(path)?
            } else {
                store.get(path)?
            };
            channel.map_or_else(|| Some(base.clone()), |channel| channel.project(base))
        };
        let current = read(self)?;
        let revision = self.revision(version_path)?;
        let active = self.active_local_address(address);
        let controller = proposal.is_some_and(|proposal| {
            matches!(proposal.writer, Some(WriterAuthority::MountedLocalPath(_)))
        });
        let capture = proposal.and_then(|proposal| proposal.address_revision);
        if let Some(journal) = &mut self.journal {
            let key = active.unwrap_or(address);
            journal
                .local_edits
                .entry(key)
                .or_insert_with(|| self.local_edits.get(&key).cloned());
        }
        if phase == EditPhase::Begin {
            if active.is_none()
                && capture.is_none_or(|captured| captured == revision)
                && (matches!(mode, EditMode::Absolute(_)) || mode.apply_to(&current).is_some())
            {
                self.local_edits.insert(
                    address,
                    LocalEdit {
                        owner,
                        occupant,
                        baseline: current.clone(),
                        version_path,
                        revision,
                        current,
                    },
                );
            }
            return None;
        }
        let value = if let Some(active) = active {
            let edit = &self.local_edits[&active];
            if edit.owner != owner || active.1 != channel {
                return (phase == EditPhase::Commit).then_some(Superseded);
            }
            let unchanged = edit.current == current
                && (self.revision(edit.version_path) == Some(edit.revision)
                    || channel.is_some() && self.vector_projection(edit.version_path).is_none());
            let value = if unchanged {
                match (phase, mode) {
                    (EditPhase::Cancel, _) if !controller => Some(edit.baseline.clone()),
                    (EditPhase::Cancel, _) | (EditPhase::Live, _) if controller => None,
                    (_, EditMode::Absolute(value)) => Some(value),
                    (_, mode) => mode.apply_to(&edit.baseline),
                }
            } else {
                None
            };
            if phase != EditPhase::Live {
                self.local_edits.remove(&active);
            }
            value
        } else if !controller && phase != EditPhase::Cancel {
            match mode {
                EditMode::Absolute(value) => Some(value),
                _ => None,
            }
        } else {
            None
        };
        let Some(value) = value else {
            return (phase == EditPhase::Commit).then_some(Superseded);
        };
        let merged = channel.map_or_else(
            || Some(value.clone()),
            |channel| channel.merge(self.public_value(path)?, &value),
        )?;
        if !self.can_set_value(path, &merged) {
            return (phase == EditPhase::Commit).then_some(Rejected);
        }
        let changed = self.set_from(
            path,
            merged.clone(),
            Some((WriteSource::Local, Some(owner.tx))),
        );
        let settled = changed
            || if channel.is_some() {
                self.public_value(path) == Some(&merged)
            } else {
                self.get(path) == Some(&merged)
            };
        if let Some(active) = active
            && let (Some(current), Some(revision)) = (read(self), self.revision(version_path))
            && let Some(edit) = self.local_edits.get_mut(&active)
        {
            edit.current = current;
            edit.revision = revision;
        }
        (phase == EditPhase::Commit).then(|| {
            if settled {
                Applied {
                    revision: self.revision(path).unwrap_or(revision),
                }
            } else {
                Rejected
            }
        })
    }

    /// Commits a controller edit to a UI-local path as a single store operation.
    /// The receipt is also returned for a valid identical-value write.
    pub fn commit_local_value(&mut self, path: PathId, value: UiValue) -> Option<u64> {
        self.reap_dropped_mounts();
        if self.origin(path) != Some(PathOrigin::Local)
            || !self.is_writable(path)
            || self
                .active_local_address(self.canonical_local_address(path, None))
                .is_some()
            || !self.can_set_value(path, &value)
        {
            return None;
        }
        let changed = self.set(path, value.clone());
        if changed || self.get(path) == Some(&value) {
            self.revision(self.vector_projection(path).map_or(path, |(base, _)| base))
        } else {
            None
        }
    }

    /// Releases a retired tree's mounts, subscriptions, and pending binding work.
    pub fn remove_tree(&mut self, tree: TreeId) {
        self.trees.remove(&tree);
        self.bundle_choreography.remove_tree(tree);
        self.material_paint_revisions.remove(&tree);
        self.choreography_wakes
            .retain(|(owner, _), _| *owner != tree);
        self.surface_removals.remove(&tree);
        self.gpu_surface_limits
            .retain(|(owner, _), _| *owner != tree);
        self.local_edits.retain(|_, edit| edit.owner.tree != tree);
        self.local_receipts.remove(&tree);
        self.deferred_frame_actions.remove(&tree);
        self.published_begins.retain(|&(owner, _), _| owner != tree);
        self.confirmation_decisions
            .retain(|(request, _)| request.event.source_occupant().tree != tree);
        for path in self
            .retiring_projections
            .remove(&tree)
            .into_iter()
            .flatten()
        {
            self.retire_projection(path);
        }
        let mounts: Vec<_> = self
            .mounts
            .iter()
            .filter_map(|(&token, mount)| (mount.tree == tree).then_some(token))
            .collect();
        for token in mounts {
            self.remove_mount(token);
        }
        let surfaces: SmallVec<[_; 4]> = self
            .surface_env
            .keys()
            .filter_map(|&(owner, surface)| (owner == tree).then_some(surface))
            .collect();
        for surface in surfaces {
            self.remove_surface_environment(tree, surface);
        }
        self.reap_dropped_mounts();
    }

    pub(crate) fn register_mount(
        &mut self,
        tree: TreeId,
        token: MountToken,
        namespace: &MountId,
    ) -> Option<Weak<DroppedMounts>> {
        self.reap_dropped_mounts();
        if self.mounts.values().any(|mount| {
            let other = &mount.namespace;
            namespace == other || namespace.contains(&other.0) || other.contains(&namespace.0)
        }) {
            return None;
        }
        self.mounts.insert(
            token,
            MountRuntime {
                tree,
                root: NodeId::default(),
                tracked_nodes: SparseSecondaryMap::new(),
                gpu: Default::default(),
                input: None,
                namespace: namespace.clone(),
                pooled: false,
                transactional_row_sources: FxHashSet::default(),
                bundle_parent: None,
                bundle_action_prompts: FxHashMap::default(),
                sources: MountSources::default(),
                owned_paths: FxHashSet::default(),
                changes: MountChanges::default(),
                watched: FxHashSet::default(),
                watched_rows: RowWatches::default(),
                projected: FxHashSet::default(),
                next_projections: FxHashSet::default(),
                schema: None,
            },
        );
        if let Some(batch) = &mut self.batch
            && batch.stage == PublicationStage::PhaseAStaging
        {
            batch.new_mounts.insert(token);
        }
        Some(Arc::downgrade(&self.dropped_mounts))
    }

    pub(crate) fn set_mount_root(&mut self, token: MountToken, root: NodeId) {
        let mount = self.mounts.get_mut(&token).expect("active mount");
        if mount.root != NodeId::default() {
            self.mount_roots.remove(&(mount.tree, mount.root));
        }
        mount.root = root;
        self.mount_roots.insert((mount.tree, root), token);
    }

    pub(crate) fn retain_published_mount(&mut self, token: MountToken) {
        if let Some(batch) = &mut self.batch {
            batch.new_mounts.remove(&token);
        }
    }

    pub(crate) fn mount_at_root(&self, tree: TreeId, root: NodeId) -> Option<MountToken> {
        self.mount_roots.get(&(tree, root)).copied()
    }

    pub(crate) fn track_mount_node(
        &mut self,
        token: MountToken,
        node: NodeId,
        host_container: bool,
    ) {
        self.mounts
            .get_mut(&token)
            .expect("active mount")
            .tracked_nodes
            .insert(node, host_container);
    }

    pub(crate) fn allocate_bundle_state(&mut self, token: MountToken, value: UiValue) -> PathId {
        self.allocate_bundle_sample_slot(token, Some(value))
    }

    pub(crate) fn allocate_bundle_secret_state(
        &mut self,
        token: MountToken,
        value: UiValue,
    ) -> PathId {
        let (path, index) = self.state.interner.insert_anonymous();
        self.init_path_slot(
            path,
            index,
            PathState {
                origin: Local,
                initialized: true,
                secret: Some(value),
                ..Default::default()
            },
            UiValue::Null,
        );
        self.mounts
            .get_mut(&token)
            .expect("active event scope")
            .owned_paths
            .insert(path);
        path
    }

    pub(crate) fn allocate_bundle_sample_slot(
        &mut self,
        token: MountToken,
        value: Option<UiValue>,
    ) -> PathId {
        let (path, index) = self.state.interner.insert_anonymous();
        self.init_path_slot(
            path,
            index,
            PathState {
                origin: Local,
                initialized: value.is_some(),
                ..Default::default()
            },
            value.unwrap_or_default(),
        );
        self.mounts
            .get_mut(&token)
            .expect("active event scope")
            .owned_paths
            .insert(path);
        path
    }

    pub(crate) fn set_bundle_sample_slot(&mut self, path: PathId, value: Option<UiValue>) -> bool {
        let Some(index) = self.state.interner.index(path) else {
            return false;
        };
        let initialized = value.is_some();
        let presence_changed = self.state.paths[index].initialized != initialized;
        if presence_changed {
            self.touch(path);
            let slot = &mut self.state.paths[index];
            slot.initialized = initialized;
            slot.input_generation = slot.input_generation.wrapping_add(1);
        }
        let changed = self.write(path, value.unwrap_or_default());
        if presence_changed && !changed {
            self.value_changed(path, None, None);
        }
        presence_changed || changed
    }

    pub(crate) fn transfer_bundle_state(
        &mut self,
        old: MountToken,
        new: MountToken,
        path: PathId,
    ) -> bool {
        if !self
            .mounts
            .get_mut(&old)
            .is_some_and(|mount| mount.owned_paths.remove(&path))
        {
            return false;
        }
        self.mounts
            .get_mut(&new)
            .expect("active event scope")
            .owned_paths
            .insert(path);
        if let Some(lens) = self.value_lenses.get_mut(&path) {
            lens.owner = Some(new);
            if let Some((base, channel, owner)) = self.state.channels.get_mut(&path) {
                let readers = self
                    .state
                    .channel_readers
                    .get_mut(base)
                    .expect("live channel");
                readers.remove(&(*channel, *owner));
                readers.insert((*channel, new), path);
                *owner = new;
            }
        }
        true
    }

    pub(crate) fn allocate_value_lens(
        &mut self,
        token: MountToken,
        base: PathId,
        fields: SmallVec<[ValueField; 2]>,
    ) -> Option<PathId> {
        let origin = self.origin(base)?;
        let _ = self.mounts.get(&token)?;
        let channel = match fields.as_slice() {
            [field] => VectorChannel::from_index(field.ordinal),
            _ => None,
        };
        let lens = ValueLens {
            owner: Some(token),
            base,
            fields,
        };
        let value = self
            .public_value(base)
            .and_then(|value| lens.vector_input(value))
            .and_then(|(value, channel)| channel.project(value))
            .unwrap_or(Null);
        let (path, index) = self.state.interner.insert_anonymous();
        self.init_path_slot(
            path,
            index,
            PathState {
                origin,
                ..Default::default()
            },
            value,
        );
        if let Some(channel) = channel {
            self.state
                .channel_readers
                .entry(base)
                .or_default()
                .insert((channel, token), path);
            self.state.channels.insert(path, (base, channel, token));
        } else if lens
            .fields
            .last()
            .is_some_and(|field| VectorChannel::from_index(field.ordinal).is_some())
        {
            self.nested_vector_readers
                .entry(base)
                .or_default()
                .push(path);
        }
        self.value_lenses.insert(path, lens);
        self.mounts.get_mut(&token)?.owned_paths.insert(path);
        Some(path)
    }

    #[cfg(feature = "source")]
    pub(crate) fn link_bundle_mount(&mut self, token: MountToken, parent: MountToken) {
        if let Some(mount) = self.mounts.get_mut(&token) {
            mount.bundle_parent = Some(parent);
        }
    }

    pub(crate) fn preserve_bundle_edit_paths(&mut self, tree: &UiTree, token: MountToken) {
        let pending = self.queued_projections(tree);
        let Some(mount) = self.mounts.get_mut(&token) else {
            return;
        };
        let retired: SmallVec<[_; 4]> = pending
            .into_iter()
            .filter(|path| mount.owned_paths.remove(path))
            .collect();
        for path in retired {
            if let Some(lens) = self.value_lenses.get_mut(&path) {
                lens.owner = None;
            }
            self.hold_projection(tree.id(), path);
        }
    }

    pub(crate) fn set_bundle_action_confirmations(
        &mut self,
        token: MountToken,
        prompts: &FxHashMap<crate::ActionId, SmolStr>,
    ) {
        if let Some(mount) = self.mounts.get_mut(&token) {
            mount.bundle_action_prompts.clone_from(prompts);
        }
    }

    pub(crate) fn bundle_action_confirmations(
        &self,
        token: MountToken,
        actions: &[UiAction],
    ) -> SmallVec<[(crate::ActionId, SmolStr); 2]> {
        let Some(mount) = self.mounts.get(&token) else {
            return SmallVec::new();
        };
        actions
            .iter()
            .filter_map(|action| {
                let UiAction::Trigger { action, .. } = action else {
                    return None;
                };
                Some((*action, mount.bundle_action_prompts.get(action)?.clone()))
            })
            .collect()
    }

    pub(crate) fn untrack_mount_node(&mut self, token: MountToken, node: NodeId) -> bool {
        self.mounts
            .get_mut(&token)
            .expect("active mount")
            .tracked_nodes
            .remove(node)
            .unwrap_or(false)
    }

    pub(crate) fn take_tracked_mount_nodes(
        &mut self,
        token: MountToken,
    ) -> SparseSecondaryMap<NodeId, bool> {
        mem::take(
            &mut self
                .mounts
                .get_mut(&token)
                .expect("active mount")
                .tracked_nodes,
        )
    }

    pub(crate) fn retire_instance_path(&mut self, token: MountToken, path: PathId) {
        if self
            .mounts
            .get_mut(&token)
            .is_some_and(|mount| mount.owned_paths.remove(&path))
        {
            self.retire_local_path(path);
            self.reset_source(path);
            self.remove_path_slot(path);
        }
    }

    pub(crate) fn remove_mount(&mut self, token: MountToken) -> Option<MountChanges> {
        self.watch(token, FxHashSet::default());
        self.watch_rows(token, RowWatches::default());
        let mount = self.mounts.remove(&token)?;
        self.mount_roots.remove(&(mount.tree, mount.root));
        self.choreography.remove(mount.tree, token);
        self.choreography_wakes.remove(&(mount.tree, token));
        self.events.retain(|_, events| events.mount != token);
        if let Some(tree) = self.trees.get_mut(&mount.tree) {
            tree.subs.work.remove(&token);
        }
        let MountSources {
            definitions,
            tokens,
            scoped_tokens,
        } = mount.sources;
        let Definitions {
            externs,
            state,
            mut computed,
        } = definitions;
        computed.extend(
            mount
                .owned_paths
                .iter()
                .copied()
                .filter(|&path| self.slot(path).is_some_and(|slot| slot.computed.is_some())),
        );
        let _ = self.replace_computed_internal(computed.into_iter().map(|path| (path, None)));
        for path in state.into_iter().chain(tokens).chain(scoped_tokens) {
            self.retire_local_path(path);
            self.reset_source(path);
        }
        for path in externs {
            self.release_extern(path);
        }
        for &path in mount.projected.union(&mount.next_projections) {
            self.retire_projection(path);
        }
        for path in mount.owned_paths {
            self.retire_local_path(path);
            self.reset_source(path);
            self.remove_path_slot(path);
        }
        Some(mount.changes)
    }

    pub(crate) fn record_retired_delta(
        &mut self,
        token: MountToken,
        delta: crate::patch::MountDelta,
    ) {
        if delta != crate::patch::MountDelta::default() {
            self.retired_deltas.insert(token, delta);
        }
    }

    pub(crate) fn retire_removed_mount(&mut self, tree: &UiTree, root: NodeId, token: MountToken) {
        debug_assert!(tree.kind(root).is_none());
        let nodes = self.take_tracked_mount_nodes(token);
        let changes = self.mount_changes_mut(token);
        for (node, host_container) in nodes {
            changes.remove(node, host_container);
        }
        self.preserve_unmount_edits(tree, token);
        let mut changes = self.remove_mount(token).expect("registered mount root");
        self.record_retired_delta(token, changes.take_delta());
        self.remove_surface_environment(tree.id(), root);
    }

    pub(crate) fn take_retired_delta(
        &mut self,
        token: MountToken,
    ) -> Option<crate::patch::MountDelta> {
        self.retired_deltas.remove(&token)
    }

    pub(crate) fn reap_dropped_mounts(&mut self) {
        if self.journal.is_some() || self.batch.is_some() {
            return;
        }
        for (token, nodes) in self.dropped_mounts.take() {
            self.retired_deltas.remove(&token);
            let Some(mount) = self.mounts.get(&token) else {
                continue;
            };
            let tree = mount.tree;
            if let Some(bindings) = self.trees.get_mut(&tree) {
                for node in nodes {
                    if bindings
                        .nodes
                        .get(node)
                        .is_some_and(|links| links.owner == token)
                    {
                        bindings.unsubscribe(node);
                    }
                }
                if bindings.nodes.is_empty() {
                    self.trees.remove(&tree);
                }
            }
            self.remove_mount(token);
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

    fn write_formatted(
        &mut self,
        path: PathId,
        index: usize,
        cause: Option<WriteAttribution>,
    ) -> bool {
        if self.state.values.text(index) == Some(self.formatted.as_str()) {
            return false;
        }
        let old = self
            .trees
            .values()
            .any(|tree| {
                tree.subs
                    .paths
                    .get(&path)
                    .is_some_and(|readers| !readers.selectors.is_empty())
            })
            .then(|| self.state.values.owned(index));
        self.state.values.set_text(index, &self.formatted);
        let slot = &mut self.state.paths[index];
        slot.revision = slot.revision.wrapping_add(1);
        self.value_changed_from(path, old.as_ref(), None, cause);
        true
    }

    /// Sets the recoverable read state independently of the last successful value.
    pub(crate) fn set_path_fault(&mut self, path: PathId, fault: Option<EvalFault>) -> bool {
        let Some(index) = self.state.interner.index(path) else {
            return false;
        };
        let cause = self.take_computed_cause(path);
        if self.state.paths[index].fault == fault {
            return false;
        }
        self.touch(path);
        let slot = &mut self.state.paths[index];
        slot.fault = fault;
        if slot.secret.is_none() {
            self.value_changed_from(path, None, None, cause);
        }
        true
    }

    fn take_computed_cause(&mut self, path: PathId) -> Option<WriteAttribution> {
        self.attributions.as_mut()?.take_pending(
            path,
            self.privacy_generation,
            self.journal
                .as_mut()
                .map(|journal| &mut journal.attributions),
        )
    }

    // Only public changes propagate to projections and readers.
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

    fn path_dependents(&self, path: PathId) -> impl Iterator<Item = PathId> + '_ {
        self.state
            .topology
            .get(&path)
            .into_iter()
            .flat_map(DependentList::iter)
            .chain(
                self.state
                    .channel_readers
                    .get(&path)
                    .into_iter()
                    .flat_map(|channels| channels.values().copied()),
            )
            .chain(
                self.nested_vector_readers
                    .get(&path)
                    .into_iter()
                    .flatten()
                    .copied(),
            )
            .chain(
                self.state
                    .rows
                    .get(&path)
                    .into_iter()
                    .flat_map(|lists| lists.values())
                    .flat_map(|rows| rows.values())
                    .flat_map(|row| row.paths.values().copied()),
            )
    }

    fn clear_derived_cache(&mut self, mut pending: SmallVec<[PathId; 8]>) {
        let mut visited = FxHashSet::default();
        while let Some(path) = pending.pop() {
            if !visited.insert(path) {
                continue;
            }
            pending.extend(self.path_dependents(path));
            let Some(index) = self.state.interner.index(path) else {
                continue;
            };
            if self.state.paths[index].computed.is_none() || !self.write(path, Null) {
                continue;
            }
            let slot = &mut self.state.paths[index];
            if !slot.queued {
                slot.queued = true;
                self.state.derived_work.set(slot.rank_index as usize, true);
            }
        }
    }

    fn value_changed(&mut self, path: PathId, old: Option<&UiValue>, row_index: Option<usize>) {
        self.value_changed_from(path, old, row_index, None);
    }

    fn value_changed_from(
        &mut self,
        path: PathId,
        old: Option<&UiValue>,
        row_index: Option<usize>,
        cause: Option<WriteAttribution>,
    ) {
        let cause = cause.or_else(|| {
            self.attributions.as_ref()?;
            let epoch = self.batch.as_ref().map(|batch| batch.id);
            Some(WriteAttribution::new(
                WriteSource::Runtime,
                path,
                epoch,
                None,
            ))
        });
        let mut pending = mem::take(&mut self.projection_work);
        self.enqueue_value_change(path, old, row_index, cause, &mut pending);
        while let Some((path, value, parent)) = pending.pop() {
            if let Some(Some(old)) = self.replace_value(path, value) {
                self.enqueue_value_change(
                    path,
                    Some(&old),
                    None,
                    cause.map(|cause| cause.through(parent)),
                    &mut pending,
                );
            }
        }
        self.projection_work = pending;
    }

    fn enqueue_value_change(
        &mut self,
        path: PathId,
        old: Option<&UiValue>,
        row_index: Option<usize>,
        cause: Option<WriteAttribution>,
        pending: &mut ProjectionUpdates,
    ) {
        self.value_revision = self.value_revision.wrapping_add(1);
        self.bundle_changes.changed(path);
        if self.journal.is_none() {
            self.notify(path, old, row_index.is_none());
        }
        let state = &mut self.state;
        let mut attributions = self.attributions.as_mut().zip(cause);
        if let Some((attributions, cause)) = &mut attributions {
            cause.revision =
                state.paths[state.interner.index(path).expect("changed path")].revision;
            attributions.record(
                path,
                (self.privacy_generation, *cause),
                self.journal
                    .as_mut()
                    .map(|journal| &mut journal.attributions),
            );
        }
        for next in state
            .topology
            .get(&path)
            .into_iter()
            .flat_map(DependentList::iter)
        {
            let idx = state.interner.index(next).expect("live computed reader");
            if let Some((attributions, cause)) = &mut attributions {
                attributions.queue(
                    next,
                    (self.privacy_generation, cause.through(path)),
                    self.journal
                        .as_mut()
                        .map(|journal| &mut journal.attributions),
                );
            }
            if !state.paths[idx].queued {
                if let Some(journal) = &mut self.journal {
                    journal.save(state, next);
                }
                let slot = &mut state.paths[idx];
                slot.queued = true;
                state.derived_work.set(slot.rank_index as usize, true);
            }
        }
        pending.extend(
            self.state
                .projected_values(path, row_index)
                .into_iter()
                .map(|(id, value)| (id, value, path)),
        );
        if let Some(readers) = self.state.channel_readers.get(&path) {
            let value = value_at(self.state.value_slots(), path);
            pending.extend(
                readers
                    .iter()
                    .map(|(&(channel, _), &id)| (id, channel.project(value).unwrap_or(Null), path)),
            );
        }
        if let Some(readers) = self.nested_vector_readers.get(&path) {
            let value = value_at(self.state.value_slots(), path);
            pending.extend(readers.iter().map(|&id| {
                let value = self.value_lenses[&id]
                    .vector_input(value)
                    .and_then(|(vector, channel)| channel.project(vector))
                    .unwrap_or(Null);
                (id, value, path)
            }));
        }
    }
}

impl DataStore {
    fn only_parked_readers(&mut self, tree: &UiTree, path: PathId) -> bool {
        if self
            .slot(path)
            .and_then(|slot| slot.computed.as_ref())
            .is_none_or(|computed| !computed.authored)
        {
            return false;
        }
        let ParkedReaders { work, seen } = &mut self.parked_readers;
        work.clear();
        work.push(path);
        seen.clear();
        let mut parked = false;
        while let Some(path) = work.pop() {
            if !seen.insert(path) {
                continue;
            }
            if self.watches.contains_key(&path) || self.row_watches.contains_key(&path) {
                return false;
            }
            for (&tree_id, partition) in &self.trees {
                let Some(readers) = partition.subs.paths.get(&path) else {
                    continue;
                };
                if tree_id != tree.id() {
                    return false;
                }
                for &(id, _) in readers
                    .direct
                    .iter()
                    .chain(readers.selectors.values().flatten())
                {
                    let binding = &partition.subs.bindings[id];
                    if tree.kind(binding.node).is_none() {
                        continue;
                    }
                    if binding_can_run(tree, binding, &self.mounts) {
                        return false;
                    }
                    parked = true;
                }
            }
            for reader in self
                .state
                .topology
                .get(&path)
                .into_iter()
                .flat_map(DependentList::iter)
            {
                if self
                    .state
                    .interner
                    .index(reader)
                    .and_then(|index| self.state.paths[index].computed.as_ref())
                    .is_some_and(|computed| !computed.authored)
                {
                    return false;
                }
                work.push(reader);
            }
        }
        parked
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

pub(crate) fn in_closing_layer(tree: &UiTree, node: NodeId, closing: &[NodeId]) -> bool {
    !closing.is_empty()
        && successors(Some(node), |&node| tree.parent(node)).any(|node| closing.contains(&node))
}

fn binding_can_run(
    tree: &UiTree,
    binding: &Binding,
    mounts: &FxHashMap<MountToken, MountRuntime>,
) -> bool {
    let prop = binding.prop.as_str();
    let changes = mounts.get(&binding.owner).map(|mount| &mount.changes);
    // These bindings can change the visibility or controller eligibility of their node.
    let reveals_self = matches!(
        prop,
        "display"
            | "aria-hidden"
            | "layer"
            | "part"
            | "disabled"
            | "read-only"
            | "checked"
            | "selected"
            | "aria-invalid"
            | "aria-expanded"
    ) || binding.is_presence;
    let mut current = Some(binding.node);
    while let Some(node) = current {
        let at_target = node == binding.node;
        let surface = tree.layer_surface(node);
        if changes.is_some_and(|changes| changes.suspends_bindings(node))
            || !(crate::schema::is_identity_property(prop)
                || tree.eligibility(node).is_painted()
                || at_target && reveals_self
                || changes.is_some_and(|changes| changes.keeps_bindings(node)))
            || binding_exiting(tree, node) && !(at_target && binding.is_presence)
        {
            return false;
        }
        let parent = tree.parent(node);
        current = if let Some(surface) = surface {
            if successors(parent, |&id| tree.parent(id))
                .take_while(|&id| id != surface)
                .any(|id| {
                    binding_exiting(tree, id)
                        || changes.is_some_and(|changes| changes.suspends_bindings(id))
                })
            {
                return false;
            }
            Some(surface)
        } else {
            parent
        };
    }
    true
}

fn binding_exiting(tree: &UiTree, node: NodeId) -> bool {
    tree.pseudo_state(node).contains(PseudoState::EXITING)
}

fn replace_watches(
    watches: &mut FxHashMap<PathId, FxHashSet<MountToken>>,
    token: MountToken,
    previous: &mut FxHashSet<PathId>,
    next: FxHashSet<PathId>,
) {
    for path in previous.difference(&next) {
        if let Some(readers) = watches.get_mut(path) {
            readers.remove(&token);
            if readers.is_empty() {
                watches.remove(path);
            }
        }
    }
    for &path in next.difference(previous) {
        watches.entry(path).or_default().insert(token);
    }
    *previous = next;
}

impl Journal {
    fn rollback(
        mut self,
        state: &mut StoreState,
        attributions: Option<&mut Attributions>,
    ) -> TouchedPaths {
        for path in self.added.into_iter().rev() {
            let index = state.interner.index(path).expect("new path");
            state.forget_projection(path);
            state.interner.remove(path, index < self.paths);
            if index < self.paths {
                state.paths[index] = PathState::default();
                state.values.replace(index, Null);
            }
        }
        state.paths.truncate(self.paths);
        state.values.truncate(self.paths);
        state.interner.truncate(self.paths - 1);
        state.actions.rollback(self.actions);
        if let Some((topology, work)) = self.topology {
            state.topology = topology;
            state.derived_work = work;
        }
        let mut restore_rows = SmallVec::<[_; 4]>::new();
        for (path, (slot, value)) in self.touched.drain() {
            let index = state.interner.index(path).expect("existing path");
            if slot.computed.is_some() {
                state
                    .derived_work
                    .set(slot.rank_index as usize, slot.queued);
            }
            state.paths[index] = slot;
            state.values.restore(index, value);
            if state.rows.contains_key(&path) {
                restore_rows.push(path);
            }
        }
        for path in restore_rows {
            let slot = state.interner.index(path).expect("live row list");
            let rows = state.values[slot].as_list().unwrap_or_default();
            for (field, fields) in state.rows.get_mut(&path).into_iter().flatten() {
                refresh_row_indices(rows, field, fields);
            }
        }
        if let Some(attributions) = attributions {
            attributions.rollback(self.attributions);
        }
        state.environment = self.environment;
        self.touched
    }

    fn save(&mut self, state: &StoreState, path: PathId) {
        let index = state.interner.index(path).expect("touched path");
        if index < self.paths && !PathInterner::temporary_since(path, self.temporary_cursor) {
            self.touched
                .entry(path)
                .or_insert_with(|| (state.paths[index].clone(), state.values.save(index)));
        }
    }
}
impl StoreState {
    fn checkpoint_notification(
        &self,
        path: PathId,
        before: &PathState,
        old: &SavedValue,
    ) -> Option<bool> {
        let current = self
            .interner
            .index(path)
            .and_then(|index| self.paths.get(index));
        let changed = !self.value_equals(path, &old.value)
            || current.is_some_and(|slot| slot.fault != before.fault);
        (changed || current.is_some_and(|slot| slot.input_generation != before.input_generation))
            .then_some(changed)
    }

    fn value_equals(&self, path: PathId, value: &UiValue) -> bool {
        match self.interner.index(path) {
            Some(index) => self.value_equals_at(index, value),
            None => *value == Null,
        }
    }

    fn value_equals_at(&self, index: usize, value: &UiValue) -> bool {
        self.values.equals(index, value, |left, right| {
            self.paths[index].values_equal(left, right)
        })
    }

    fn is_redacted(&self, path: PathId) -> bool {
        let mut pending = SmallVec::<[PathId; 8]>::from_slice(&[path]);
        let mut visited = FxHashSet::default();
        while let Some(path) = pending.pop() {
            let Some(index) = self.interner.index(path) else {
                return true;
            };
            if self.paths[index].secret.is_some() {
                return true;
            }
            let mut deps = self.privacy_dependencies(path).peekable();
            if deps.peek().is_some() && visited.insert(path) {
                pending.extend(deps);
            }
        }
        false
    }

    fn privacy_dependencies(&self, path: PathId) -> impl Iterator<Item = PathId> + '_ {
        let slot = self.interner.index(path).map(|index| &self.paths[index]);
        slot.and_then(|slot| slot.computed.as_deref())
            .into_iter()
            .flat_map(|computed| computed.expr.dependencies())
            .chain(
                slot.and_then(|slot| slot.state_default.as_deref())
                    .into_iter()
                    .flat_map(|expr| expr.dependencies()),
            )
            .chain(self.projection_parent(path))
    }

    fn row_source_path(&self, mut path: PathId) -> PathId {
        while let Some(parent) = self.projection_parent(path) {
            path = parent;
        }
        path
    }

    fn projection_parent(&self, path: PathId) -> Option<PathId> {
        self.channels
            .get(&path)
            .map(|&(base, ..)| base)
            .or_else(|| self.projections.get(&path).map(|row| row.list))
    }

    // Queued edits keep the old path until delivery, while a new mount expansion can create
    // a fresh projection for the same row or vector axis.
    fn detach_projection_owner(&mut self, path: PathId) {
        let detached = MountToken(next_id());
        if let Some((base, channel, owner)) = self.channels.get_mut(&path) {
            let readers = self
                .channel_readers
                .get_mut(base)
                .expect("live vector projection");
            readers.remove(&(*channel, *owner));
            readers.insert((*channel, detached), path);
            *owner = detached;
        } else if let Some(projection) = self.projections.get_mut(&path) {
            let fields = self
                .rows
                .get_mut(&projection.list)
                .and_then(|lists| lists.get_mut(&projection.key_field))
                .and_then(|keys| keys.get_mut(&projection.key))
                .expect("live row projection");
            fields
                .paths
                .remove(&(projection.owner, projection.field.clone()));
            fields
                .paths
                .insert((detached, projection.field.clone()), path);
            projection.owner = detached;
        }
    }

    fn staged_projection(
        &self,
        mut path: PathId,
        values: &FxHashMap<PathId, UiValue>,
    ) -> Option<UiValue> {
        let mut projections = SmallVec::<[PathId; 8]>::new();
        loop {
            if let Some(value) = values.get(&path) {
                return Some(
                    projections
                        .into_iter()
                        .rev()
                        .fold(value.clone(), |value, path| {
                            self.project_staged_value(path, &value)
                        }),
                );
            }
            projections.push(path);
            path = self.projection_parent(path)?;
        }
    }

    fn project_staged_value(&self, path: PathId, value: &UiValue) -> UiValue {
        if let Some(&(_, channel, _)) = self.channels.get(&path) {
            return channel.project(value).unwrap_or(Null);
        }
        let projection = &self.projections[&path];
        let field = value.as_list().and_then(|rows| {
            let index = unique_row_index(rows, &projection.key_field, &projection.key)?;
            row_field(&rows[index], &projection.field)
        });
        field.cloned().unwrap_or(Null)
    }

    fn eval_overlay(
        &self,
        expr: &Expr,
        overlay: &FxHashMap<PathId, UiValue>,
        scratch: &mut EvalScratch,
        (max_bytes, metrics): (usize, NodeMetrics),
    ) -> Result<UiValue, StagedEvalError> {
        expr.evaluate_with_metrics(
            self.value_slots().with_staged(overlay),
            self.localizer.as_deref(),
            scratch,
            None,
            (max_bytes, metrics),
        )
        .map_err(|error| match error {
            EvalError::StringLimit => StagedEvalError::StringLimit(max_bytes),
            EvalError::InexactUnsigned => StagedEvalError::InexactUnsigned,
            EvalError::InvalidOperand => StagedEvalError::InvalidOperand,
            EvalError::ListScanLimit => StagedEvalError::ListScanLimit,
            EvalError::Arithmetic(fault) => StagedEvalError::Arithmetic(fault),
        })
    }

    fn row_index(&self, projection: &RowProjection) -> Option<usize> {
        let index = self
            .rows
            .get(&projection.list)?
            .get(&projection.key_field)?
            .get(&projection.key)?
            .index
            .filter(|&index| index != usize::MAX)?;
        let row = value_at(self.value_slots(), projection.list)
            .as_list()?
            .get(index)?;
        (row_key(row, &projection.key_field).as_ref() == Some(&projection.key)).then_some(index)
    }

    fn forget_projection(&mut self, path: PathId) {
        if let Some((base, channel, owner)) = self.channels.remove(&path) {
            let readers = self
                .channel_readers
                .get_mut(&base)
                .expect("live vector projection");
            readers.remove(&(channel, owner));
            if readers.is_empty() {
                self.channel_readers.remove(&base);
            }
            return;
        }
        let Some(projection) = self.projections.remove(&path) else {
            return;
        };
        let lists = self
            .rows
            .get_mut(&projection.list)
            .expect("row projections");
        let keys = lists
            .get_mut(&projection.key_field)
            .expect("projected key field");
        let row = keys.get_mut(&projection.key).expect("projected row");
        row.paths.remove(&(projection.owner, projection.field));
        if row.paths.is_empty() {
            keys.remove(&projection.key);
        }
        if keys.is_empty() {
            lists.remove(&projection.key_field);
        }
        if lists.is_empty() {
            self.rows.remove(&projection.list);
        }
    }

    fn projected_values(
        &mut self,
        list: PathId,
        index: Option<usize>,
    ) -> SmallVec<[(PathId, UiValue); 4]> {
        let mut updates = SmallVec::new();
        let Some(lists) = self.rows.get_mut(&list) else {
            return updates;
        };
        let slot = self.interner.index(list).expect("row source path");
        let rows = self.values[slot].as_list().unwrap_or_default();
        for (key_field, keys) in lists {
            if let Some(index) = index {
                let row = &rows[index];
                if let Some(fields) = row_key(row, key_field).and_then(|key| keys.get(&key))
                    && fields.index == Some(index)
                {
                    collect_row_fields(fields, Some(row), &mut updates);
                }
            } else {
                refresh_row_indices(rows, key_field, keys);
                for fields in keys.values() {
                    collect_row_fields(
                        fields,
                        fields.index.and_then(|idx| rows.get(idx)),
                        &mut updates,
                    );
                }
            }
        }
        updates
    }

    accessors! {
        fn value_slots(&self) -> ValueSlots<'_> = ValueSlots::interned(&self.interner, &self.values, &self.paths);
        fn eval(&self, expr: &Expr, scratch: &mut EvalScratch, previous: Option<&UiValue>, max_bytes: usize) -> Result<UiValue, EvalError> =
            match expr {
                Expr::Direct(path) => {
                    let value = self.value_slots().read_owned(*path)?;
                    if value.as_str().is_some_and(|text| text.len() > max_bytes) { return Err(EvalError::StringLimit); }
                    Ok(value)
                }
                _ => expr.evaluate_limited(self.value_slots(), self.localizer.as_deref(), scratch, previous, max_bytes),
            };
        fn eval_binding(&self, expr: &BindingExpr, scratch: &mut EvalScratch, previous: Option<&UiValue>, (max_bytes, metrics): (usize, NodeMetrics)) -> Result<UiValue, EvalError> = match expr {
            BindingExpr::Direct(path) => {
                let value = self.value_slots().read_owned(*path)?;
                if !value.strings_fit(max_bytes) { return Err(EvalError::StringLimit); }
                Ok(value)
            }
            BindingExpr::Expr(expr) => expr.evaluate_with_metrics(self.value_slots(), self.localizer.as_deref(), scratch, previous, (max_bytes, metrics)),
        };
    }
}

fn edit_row_field(
    row: &UiValue,
    field: &str,
    value: UiValue,
) -> Result<Option<UiValue>, InspectionWriteError> {
    if row_field(row, field).is_some_and(|old| values_equal(old, &value)) {
        return Ok(None);
    }
    let mut edited = row.clone();
    replace_row_field(&mut edited, field, value)
        .then_some(Some(edited))
        .ok_or(InspectionWriteError::InvalidProjection)
}

fn refresh_row_indices(
    rows: &[UiValue],
    key_field: &str,
    keys: &mut FxHashMap<ValueKey, RowFields>,
) {
    for fields in keys.values_mut() {
        fields.index = None;
    }
    for (index, row) in rows.iter().enumerate() {
        if let Some(fields) = row_key(row, key_field).and_then(|key| keys.get_mut(&key)) {
            fields.index = Some(if fields.index.is_none() {
                index
            } else {
                usize::MAX
            });
        }
    }
}

fn collect_row_fields(
    fields: &RowFields,
    row: Option<&UiValue>,
    updates: &mut SmallVec<[(PathId, UiValue); 4]>,
) {
    updates.extend(fields.paths.iter().map(|((_, field), &path)| {
        let value = row
            .and_then(|row| row_field(row, field))
            .cloned()
            .unwrap_or(Null);
        (path, value)
    }));
}

impl Extern {
    fn accepts_kind(&self, kind: ValueKind) -> bool {
        if let Some(bundle_type) = &self.bundle_type {
            return bundle_type.accepts_kind(kind);
        }
        self.linked.as_ref().map_or_else(
            || self.kind == kind || self.nullable && kind == ValueKind::Null,
            |linked| linked.accepts_kind(kind),
        )
    }

    pub(crate) fn accepts_value(&self, value: &UiValue) -> bool {
        if let Some(bundle_type) = &self.bundle_type {
            return bundle_type.accepts_value(value);
        }
        self.linked.as_ref().map_or_else(
            || self.kind == crate::expr::value_kind(value) || self.nullable && *value == Null,
            |linked| linked.accepts(value),
        )
    }
}

fn decode_extern(codec: crate::action_wire::WireCodec, value: &UiValue) -> Option<UiValue> {
    if matches!(codec, crate::action_wire::WireCodec::LengthText)
        && fret_core::layout::CalcLengths::is_expression(value)
    {
        Some(value.clone())
    } else {
        codec.decode(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        expr::tests::equal,
        patch::{
            mount_blueprint,
            test_support::{BlueprintFixture, node, template},
        },
    };

    #[test]
    fn pending_placement_on_another_surface_preserves_metrics_and_feedback() {
        use crate::expr::{
            SelfMetric,
            tests::{at_least, metric},
        };
        use fret_core::{
            NodeStyle,
            behaviors::{Layer, LayerKind, PlacementStatus, PlacementTarget},
            layout::{AxisSizing, LayoutPass, Length, RootSizing, ViewportMetrics},
        };
        use fret_render::Rect;

        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let [first, second] = [(); 2].map(|()| tree.spawn(NodeKind::Box, NodeStyle::default()));
        let popup = tree
            .spawn_child(
                second,
                NodeKind::Box,
                NodeStyle::default().with(|style| {
                    style.w = Some(AxisSizing::Fixed(Length::Px(17.0)));
                    style.h = Some(AxisSizing::Fixed(Length::Px(12.0)));
                }),
            )
            .unwrap();
        let layer = |y| {
            Layer::new(popup, LayerKind::Persistent).with(|layer| {
                layer.placement_target =
                    Some(PlacementTarget::Rect(Rect::new(20.0, y, 30.0, 10.0)));
            })
        };
        let layout = |tree: &mut UiTree, surface, width| {
            tree.layout(
                LayoutPass::new(ViewportMetrics::new([width, 180.0]))
                    .for_root(surface, RootSizing::Surface),
            );
        };
        let move_anchor = |tree: &mut UiTree, y| {
            tree.with_layout_feedback(|tree| {
                assert!(tree.update_open_layer(second, layer(y)).unwrap());
            });
        };

        tree.open_layer(second, layer(20.0)).unwrap();
        let opening = tree.opening_id(popup).unwrap();
        store.replace_bindings(
            &tree,
            popup,
            [(
                "opacity".into(),
                Expr::select(
                    at_least(metric(SelfMetric::AvailableHeight), 140.0),
                    Expr::literal(UiValue::F64(0.5)),
                    Expr::literal(UiValue::F64(0.25)),
                ),
                None,
            )],
        );
        layout(&mut tree, first, 240.0);
        layout(&mut tree, second, 240.0);
        store.flush(&mut tree);
        let before = tree.layer_placement(popup).unwrap();
        assert_eq!(before.surface, second);
        assert_eq!(before.available_size[1], 150.0);
        assert_eq!(tree.style(popup).unwrap().opacity, 0.5);

        move_anchor(&mut tree, 40.0);
        assert_eq!(tree.placement_status(popup), Some(PlacementStatus::Pending));
        let settled = tree.settled_layout_revision();
        let feedback = tree.layout_feedback_revision();
        layout(&mut tree, first, 260.0);
        assert!(tree.settled_layout_revision() > settled);
        assert!(tree.layout_feedback_revision() > feedback);
        assert_eq!(tree.placement_status(popup), Some(PlacementStatus::Pending));
        assert_eq!(tree.opening_id(popup), Some(opening));
        assert_eq!(tree.layer_surface(popup), Some(second));
        let pending = store.has_pending_layout_feedback(&tree, second);
        assert_eq!(store.flush(&mut tree).bindings_evaluated, 0);
        assert_eq!(
            store.layout_sample(&tree, popup).available,
            Some(before.available_size)
        );
        assert_eq!(tree.style(popup).unwrap().opacity, 0.5);
        assert!(!pending);

        let feedback = tree.layout_feedback_revision();
        layout(&mut tree, second, 240.0);
        let after = tree.layer_placement(popup).unwrap();
        assert_eq!(after.available_size[1], 130.0);
        assert_eq!(tree.layout_feedback_revision(), feedback);
        assert!(!store.has_pending_layout_feedback(&tree, first));
        assert!(store.has_pending_layout_feedback(&tree, second));
        assert_eq!(store.flush(&mut tree).bindings_evaluated, 1);
        assert_eq!(
            store.layout_sample(&tree, popup).available,
            Some(after.available_size)
        );
        assert_eq!(tree.style(popup).unwrap().opacity, 0.25);

        move_anchor(&mut tree, 60.0);
        layout(&mut tree, second, 240.0);
        assert_eq!(
            tree.layer_placement(popup).unwrap().available_size[1],
            110.0
        );
        assert_eq!(tree.layout_feedback_revision(), feedback);
        assert!(!store.has_pending_layout_feedback(&tree, second));
        assert_eq!(store.flush(&mut tree).bindings_evaluated, 0);
        assert_eq!(tree.opening_id(popup), Some(opening));

        assert!(tree.close_presentation(opening));
        tree.open_layer(second, layer(60.0)).unwrap();
        let reopened = tree.opening_id(popup).unwrap();
        assert_ne!(reopened, opening);
        assert_eq!(tree.placement_status(popup), Some(PlacementStatus::Pending));
        assert!(!store.has_pending_layout_feedback(&tree, second));
        assert_eq!(store.flush(&mut tree).bindings_evaluated, 0);
        layout(&mut tree, second, 240.0);
        assert_eq!(
            tree.layer_placement(popup).unwrap().available_size[1],
            110.0
        );
        assert!(store.has_pending_layout_feedback(&tree, second));
        assert_eq!(store.flush(&mut tree).bindings_evaluated, 1);

        assert!(tree.close_presentation(reopened));
        assert_eq!(tree.placement_status(popup), None);
        assert!(!store.has_pending_layout_feedback(&tree, first));
        assert!(store.has_pending_layout_feedback(&tree, second));
        assert_eq!(store.flush(&mut tree).bindings_evaluated, 1);
        assert_eq!(store.layout_sample(&tree, popup).available, None);
    }

    #[test]
    fn reopened_pending_layer_rejects_previous_placement_metrics() {
        use crate::{
            expr::{SelfMetric, tests::metric},
            patch::test_support::{prop, px, state},
        };
        use fret_core::{
            behaviors::{Layer, LayerKind, PlacementTarget},
            layout::{LayoutPass, RootSizing, ViewportMetrics},
        };
        use fret_render::{Color, Rect};

        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let fixture = BlueprintFixture::default();
        let opacity = fixture.expression(
            Some("opacity"),
            Expr::select(
                metric(SelfMetric::AvailableHeight).is_present(),
                fixture.path("requested_opacity"),
                Expr::literal(0.25.into()),
            ),
        );
        let blueprint = fixture.finish([
            state("requested_opacity", "float", 0.5),
            template(
                "Main",
                [node(
                    "box",
                    [
                        prop("key", "popup"),
                        prop("width", px(17.0)),
                        prop("height", px(12.0)),
                        opacity,
                    ],
                    [],
                )],
            ),
        ]);
        let mut mount = mount_blueprint(&mut tree, &mut store, blueprint, "Main", None).unwrap();
        let surface = mount.root();
        let popup = tree.find_by_key(surface, "popup").unwrap();
        let path = mount
            .module_local_path(&store, popup, "requested_opacity")
            .unwrap();
        let owner = store.mount_roots[&(tree.id(), surface)];
        let mut staged = StagedWrites::default();
        store
            .stage_value(&mut staged, path, 0.875.into(), None)
            .unwrap();
        let readback_changes = |store: &mut DataStore, tree: &UiTree| {
            store.changes_request_readback(
                &staged,
                popup,
                "opacity",
                (owner, tree, SeatId::PRIMARY, surface),
            )
        };
        let layer = |y| {
            Layer::new(popup, LayerKind::Persistent).with(|layer| {
                layer.placement_target =
                    Some(PlacementTarget::Rect(Rect::new(20.0, y, 30.0, 10.0)));
            })
        };
        let layout = |tree: &mut UiTree| {
            tree.layout(
                LayoutPass::new(ViewportMetrics::new([240.0, 180.0]))
                    .for_root(surface, RootSizing::Surface),
            );
        };

        tree.open_layer(surface, layer(20.0)).unwrap();
        let opening = tree.opening_id(popup).unwrap();
        layout(&mut tree);
        store.flush(&mut tree);
        let before = tree.layer_placement(popup).unwrap().available_size;
        assert_eq!(before[1], 150.0);
        assert_eq!(store.layout_sample(&tree, popup).available, Some(before));
        assert_eq!(tree.style(popup).unwrap().opacity, 0.5);
        assert!(readback_changes(&mut store, &tree));

        assert!(tree.close_presentation(opening));
        tree.open_layer(surface, layer(40.0)).unwrap();
        let reopened = tree.opening_id(popup).unwrap();
        assert_ne!(opening, reopened);
        assert_eq!(tree.layer_surface(popup), Some(surface));
        assert_eq!(tree.placement_status(popup), Some(PlacementStatus::Pending));
        assert_eq!(store.layout_sample(&tree, popup).available, None);
        assert!(!readback_changes(&mut store, &tree));

        assert!(store.set(path, 0.75.into()));
        assert_eq!(store.flush(&mut tree).bindings_evaluated, 1);
        assert_eq!(tree.style(popup).unwrap().opacity, 0.25);

        // Updating another property refreshes the entire mounted style.
        assert!(mount.set_transition_value(
            &mut tree,
            &mut store,
            popup,
            "background",
            Some(UiValue::Color(Color::BLACK)),
        ));
        assert_eq!(tree.style(popup).unwrap().opacity, 0.25);
        assert_eq!(tree.placement_status(popup), Some(PlacementStatus::Pending));

        layout(&mut tree);
        assert_eq!(tree.opening_id(popup), Some(reopened));
        let after = tree.layer_placement(popup).unwrap().available_size;
        assert_eq!(after[1], 130.0);
        assert_eq!(store.flush(&mut tree).bindings_evaluated, 1);
        assert_eq!(store.layout_sample(&tree, popup).available, Some(after));
        assert_eq!(tree.style(popup).unwrap().opacity, 0.75);
        assert!(readback_changes(&mut store, &tree));
    }

    #[test]
    fn deep_row_projection_pushdown_writeback_and_rollback_fit_a_debug_thread() {
        std::thread::Builder::new()
            .stack_size(2 * 1024 * 1024)
            .spawn(|| {
                let bundle = |value| {
                    (0..768).fold(I64(value), |child, _| {
                        UiValue::from(vec![UiValue::from(std::collections::BTreeMap::from([
                            ("id".into(), I64(1)),
                            ("child".into(), child),
                        ]))])
                    })
                };
                let mut store = DataStore::new();
                let mut tree = UiTree::new();
                let root = store.path("rows");
                assert!(store.set(root, bundle(1)));
                let leaf = (0..768).fold(root, |path, _| {
                    store
                        .project_row(path, "id", &ValueKey::I64(1), 0, "child")
                        .unwrap()
                });
                assert_eq!(store.get(leaf), Some(&I64(1)));
                assert!(store.set(root, bundle(2)));
                assert_eq!(store.get(leaf), Some(&I64(2)));
                assert!(store.set(leaf, I64(3)));
                assert_eq!(store.get(leaf), Some(&I64(3)));
                assert!(values_equal(store.get(root).unwrap(), &bundle(3)));
                let revision = store.value_revision();
                let mut publication = store.begin_publication();
                publication
                    .prepare_mount(MountToken::default(), |store| {
                        assert!(store.set(leaf, I64(4)));
                        Ok(())
                    })
                    .unwrap();
                assert_eq!(publication.get(leaf), Some(&I64(4)));
                publication.reject_publication(&mut tree);
                drop(publication);
                assert_eq!(store.value_revision(), revision);
                assert_eq!(store.get(leaf), Some(&I64(3)));
                assert!(values_equal(store.get(root).unwrap(), &bundle(3)));
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn lagged_surface_removals_and_tree_retirement_release_owned_state() {
        use fret_core::{NodeStyle, layout::ViewportMetrics};

        let mut store = DataStore::new();
        let mut tree = UiTree::new();
        let owner = tree.id();
        let [gone, kept] = [(); 2].map(|_| tree.spawn(NodeKind::Box, NodeStyle::default()));
        let environment = SurfaceEnvironment::new(ViewportMetrics::new([100.0; 2]), 1.0, 1.0);
        store.set_surface_metrics(&tree, gone, environment);
        store.set_surface_metrics(&tree, kept, environment);
        let path = |store: &DataStore, root| {
            store
                .surface_environment_path(owner, root, "$env.dpi")
                .unwrap()
        };
        let [retired, alive] = [path(&store, gone), path(&store, kept)];
        tree.set_reduced_motion(true);
        store.flush(&mut tree);

        let mut probe = tree.removal_cursor();
        assert!(tree.remove_subtree(gone));
        for _ in 0..4_100 {
            let node = tree.spawn(NodeKind::Box, NodeStyle::default());
            assert!(tree.remove_subtree(node));
        }
        assert!(tree.drain_removals(&mut probe).is_err());
        store.flush(&mut tree);
        assert_eq!(
            store.surface_environment_path(owner, gone, "$env.dpi"),
            None
        );
        assert_eq!(store.get(retired), None);
        assert_eq!(store.get(alive), Some(&UiValue::F64(1.0)));

        assert!(tree.remove_subtree(kept));
        store.flush(&mut tree);
        assert_eq!(store.get(alive), None);
        assert!(!store.surface_removals.contains_key(&owner));
        store.remove_tree(owner);
        assert!(probe.is_live());
    }

    #[test]
    fn retiring_mounts_removes_structural_readers_even_without_bindings() {
        let mut store = DataStore::new();
        let mut left = UiTree::new();
        let mut right = UiTree::new();
        let visible = store.path("visible");
        let source = || {
            let fixture = BlueprintFixture::default();
            let condition = fixture.expression(None, equal(fixture.path("visible"), true));
            let branch = node("if", [condition], [node("box", [], [])]);
            fixture.finish([template("Main", [branch])])
        };
        let a = mount_blueprint(&mut left, &mut store, source(), "Main", None).unwrap();
        let b = mount_blueprint(&mut right, &mut store, source(), "Main", None).unwrap();
        assert!(store.trees.is_empty());
        assert_eq!(store.watches[&visible].len(), 2);

        drop(a);
        store.flush(&mut left);
        assert_eq!(store.mounts.len(), 1);
        assert_eq!(store.watches[&visible].len(), 1);

        store.remove_tree(b.tree_id());
        assert!(store.mounts.is_empty());
        assert!(store.watches.is_empty());
    }

    #[test]
    fn mount_churn_reuses_dense_slots_without_reusing_ids() {
        let mut store = DataStore::new();
        let tree = UiTree::new();
        let namespace = MountId("scope".into());
        let name = namespace.qualify("counter");
        let mut previous = None;

        for count in 0..64 {
            let token = MountToken(next_id());
            assert!(store.register_mount(tree.id(), token, &namespace).is_some());
            let path = store
                .transaction(token, |store| {
                    let path = store.path_with_origin(&name, Local);
                    assert!(store.set(path, I64(count)));
                    Ok(path)
                })
                .unwrap();
            assert_ne!(previous, Some(path));
            assert_eq!(store.get(path), Some(&I64(count)));
            assert_eq!(store.state.values.len(), 2);
            assert!(store.remove_mount(token).is_some());
            assert_eq!(store.get(path), None);
            previous = Some(path);
        }
    }
}
