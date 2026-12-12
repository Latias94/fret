//! Mounts declarative UI and reconciles edits against the live tree.
mod admission;
pub use admission::GpuAdmissionBudget;
mod analysis;
mod attachments;
#[path = "../motion/choreography/mount.rs"]
pub(crate) mod choreography;
pub(crate) mod configuration;
pub use attachments::DecoratorAttachment;
pub(crate) use configuration::{FocusRequest, settle_focus};
pub(crate) mod events;
pub use events::EventRoute;
mod expand;
mod instances;
pub(crate) mod keymap;
mod manifest;
mod parts;
mod portal;
mod reconcile;
mod row_pool;
mod semantics;
mod style;
pub(crate) use style::{
    gpu::parse_color_matrix, text_effect::parse_str as parse_text_effect, valid_filter,
};
#[cfg(test)]
pub(crate) mod test_support;
mod text_config;
mod theme_scope;
mod validation;
mod virtual_adapter;

pub use crate::handles::{LocalChannelPath, LocalPath, UntypedLocalPath};
pub use crate::schema::canonical_property;
pub(crate) use crate::schema::is_text_tag;
pub use analysis::StaticAnalysis;
pub use instances::InstanceId;
pub(crate) use reconcile::MountChanges;
#[cfg(feature = "hot-reload")]
pub use reconcile::patch_blueprint;
pub use reconcile::pool::{RowTemplateCandidate, RowTemplatePart};
pub use reconcile::{
    ControllerAnchor, ControllerCandidate, ControllerProjections, MountAdmission, MountPublication,
    MountedBlueprint, ResidentMountCandidate, SubtreeBindings,
};
pub use reconcile::{mount_blueprint, mount_blueprint_with_tags};
pub(crate) use reconcile::{mount_internal, patch_draft};
pub use row_pool::{
    GuardedRowAction, GuardedVirtualDrop, PreparedRowPoolMount, PreparedRowPoolReload,
    PreparedRowWindow, RowPoolTemplate, SlotId, SlotToken, VirtualRowPool, VirtualRowPoolError,
};
pub use row_pool::{VirtualFieldSource, VirtualWriteScope};
pub(crate) use style::{coerce_kind, valid_compositing_binding, valid_edge_length};
pub use virtual_adapter::{
    VirtualAdapterError, VirtualAdapterSnapshot, VirtualAdapters, VirtualKeyLease, VirtualRowLease,
    VirtualRowSize,
};

pub(crate) use virtual_adapter::window::{AdmittedWindow, VirtualAdmission, WindowBudget};
pub use virtual_adapter::window::{
    VirtualAxis, VirtualAxisSize, VirtualAxisWindow, VirtualCell, VirtualItemKey, VirtualKeyOracle,
    VirtualReadingAnchor, VirtualRegion, VirtualRevision, VirtualWindowItem, VirtualWindowSnapshot,
};

use std::{collections::BTreeMap, sync::Arc};

use fret_core::text::TextEditConfig;
use fret_core::{NodeId, NodeKind, OccupantId, WriteBinding};
use fret_core::{layout::Overflow, semantics::SemanticsNode};
use rustc_hash::{FxHashMap, FxHashSet};
#[cfg(feature = "hot-reload")]
use serde::Serialize;
use smallvec::SmallVec;
use smol_str::SmolStr;

use self::style::Theme;
use crate::blueprint::{BlueprintEntry as Entry, SourceSpan as Span, UiBlueprint};
use crate::expr::CompiledExpr as Expr;
use crate::macros::{accessors, data_records};
use crate::motion::{Effect, Effects};
use crate::sandbox::{Sandbox, SandboxTags};
use crate::schema::{
    ControlMetadata, ControlPortSpec, PartSpec, ProjectionSpec, PropSpec, PropType,
};
use crate::store::{BindingExpr, Extern};
use crate::value::{PathId, PathInterner, UiValue, ValueKind};
use crate::{DataStore, PathOrigin, SurfaceEnvironment};

pub(crate) mod rich_text;
mod submit;
pub use submit::{SubmitGrant, SubmitReceipt, SubmitReceiptError};

/// Ordered phases of frame publication across the affected mounts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PublicationStage {
    /// Stages and validates a batch of authored outputs.
    PhaseAStaging,
    /// Commits the staged changes atomically.
    PhaseBAtomicPublish,
    /// Routes host effects after the batch has been published.
    PostPublishHostEffects,
}

/// Serial issued by the data publisher for one publication batch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PublishBatchId(pub u64);

impl DataStore {
    /// Stages surface metrics, all supplied mounts, and optionally pending input in one publication.
    pub fn publish_surface_frame<'mount>(
        &mut self,
        tree: &mut fret_core::UiTree,
        mounts: impl IntoIterator<Item = &'mount mut MountedBlueprint>,
        metrics: Option<crate::frame::SurfaceFrameInput>,
        publish_actions: bool,
    ) -> crate::blueprint::Parsed<crate::frame::PublishedBatch> {
        self.publish_mount_group(tree, mounts, metrics, publish_actions)
    }
}

pub use fret_core::WriterAuthority;

impl DataStore {
    /// Resolves a live binding's write path. A host may arbitrate edits to a row list
    /// explicitly even when the list is stored locally. The selected path preserves
    /// the binding's projection, including any vector channel.
    pub fn writer_authority(&self, path: PathId) -> WriterAuthority {
        use WriterAuthority::*;
        if !self.is_writable(path) {
            return ReadOnly;
        }
        let origin = self.origin(path);
        if let Some(host) = self.projected_host_source(path) {
            return ProjectedHostPath { local: path, host };
        }
        match origin {
            Some(PathOrigin::Local) => MountedLocalPath(path),
            Some(PathOrigin::Host) => HostPath(path),
            _ => ReadOnly,
        }
    }
}

impl EventRoute {
    /// Dispatches an edit with its live occupant and the skin's declared payload.
    pub fn dispatch_proposal(
        self,
        tree: &mut fret_core::UiTree,
        owner: NodeId,
        origin: NodeId,
        kind: &fret_core::EventKind,
        input: fret_core::input::AuthoredEventInput,
        proposal: fret_core::CoreEditProposal,
    ) -> bool {
        match self {
            Self::Authored(generation) => {
                tree.queue_scoped_authored_edit(owner, origin, kind, generation, input, proposal)
            }
        }
    }
}

/// Pins a submission to the issuing editor, draft, and destination path revision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EditorSubmitProvenance {
    /// Live identity of the editor that produced the submit.
    pub editor: OccupantId,
    /// Revision of the draft captured when issuing the receipt.
    pub draft_revision: u64,
    /// Source path revision captured when issuing the receipt.
    pub path_revision: u64,
}

/// Independently sized container axes proved during admission.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContainerAxisProof {
    /// Proof that the inline axis is locally independent.
    Inline,
    /// Proof that the block axis is locally independent.
    Block,
    /// Proof that both axes are locally independent.
    BothIndependent,
}

type ThemeStack = SmallVec<[SmolStr; 4]>;

#[cfg(feature = "hot-reload")]
fn serialize_optional_reload_span<S: serde::Serializer>(
    span: &Option<Span>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    #[derive(Serialize)]
    #[serde(transparent)]
    struct Wire(#[serde(serialize_with = "crate::blueprint::SourceSpanWire::serialize")] Span);

    span.map(Wire).serialize(serializer)
}

data_records! {
    /// Validated, store-independent declarations and expressions shared by mounted trees.
    [Default] pub struct CompiledModule {
        source: Arc<UiBlueprint>, authored_source: Option<Arc<UiBlueprint>>, sandbox: Option<Sandbox>, symbols: PathInterner,
        templates: FxHashMap<SmolStr, Template>, base: Theme, themes: FxHashMap<SmolStr, Theme>,
        visible: Arc<[FxHashSet<u32>]>, named_templates: FxHashMap<(u32, SmolStr), SmolStr>,
        entry_template_spellings: FxHashMap<usize, SmolStr>,
        theme_declarations: FxHashMap<Span, SmolStr>, theme_references: FxHashMap<Span, Arc<[SmolStr]>>,
        sites: Option<instances::AuthoredSites>,
        keymaps: Vec<keymap::AuthoredKeyBinding>,
        color_schemes: [Option<SmolStr>; 2], high_contrast: Option<SmolStr>, anchors: bool,
        local: FxHashSet<SmolStr>, definitions: Vec<instances::Definition>,
        externs: FxHashMap<SmolStr, (Extern, Span)>, actions: FxHashSet<SmolStr>, custom_tags: Vec<CustomTagSpec>,
        expressions: FxHashMap<(ExprMode, SmolStr, Span), Expr>,
        path_kinds: FxHashMap<SmolStr, ValueKind>,
        extern_aliases: FxHashMap<(u32, SmolStr), SmolStr>,
        parts: parts::PublicParts,
        attachments: attachments::Topology,
        type_tables: Arc<crate::lowering::types::TypeGraph>,
        virtual_sites: virtual_adapter::VirtualSites,
        action_signatures: FxHashMap<SmolStr, crate::action_wire::ActionSignature>,
        manifest: manifest::ManifestGraph,
        choreography: choreography::Compiled,
        has_compositing: bool,
        #[cfg(feature = "source")]
        bundle: Option<crate::runtime::FretBundle>,
        #[cfg(feature = "source")]
        bundle_entries: std::collections::BTreeMap<SmolStr, Span>,
    }
    [] enum Template { Source(usize), Checking, Compiled(usize) }
    [Clone, Copy, PartialEq, Eq, Hash] enum ExprMode { Target, Value }
}

#[cfg(feature = "hot-reload")]
data_records! {
    /// Why reconciliation resets retained state or an active interaction.
    #[derive(Serialize)]
    #[serde(rename_all = "snake_case")]
    [Clone, Copy, PartialEq, Eq] pub enum ReloadResetReason {
        /// The retained node moved into a different container.
        ContainerShift,
        /// The owning component boundary changed.
        OwnerBoundaryReset,
        /// The event or write route changed.
        RouteChanged,
    }
    /// Reconciliation outcome for a node or a node-owned resource.
    #[derive(Serialize)]
    #[serde(rename_all = "snake_case")]
    [Clone, Copy, PartialEq, Eq] pub enum ReloadDecision {
        /// Keep the existing retained resource or session.
        Preserve,
        /// Replace the session because its continuity contract changed.
        Reset(ReloadResetReason),
        /// Retire the resource because its node no longer survives.
        Remove,
    }
    /// Reconciliation receipt for a node in the previous mount.
    [Clone, PartialEq, Eq, Serialize] pub struct ReloadSurvivor {
        /// Node before reconciliation.
        pub previous: NodeId,
        /// Matching node after reconciliation, when one survives.
        pub current: Option<NodeId>,
        #[serde(serialize_with = "crate::blueprint::SourceSpanWire::serialize")]
        /// Source location of the previous node.
        pub site: Span,
        #[serde(serialize_with = "serialize_optional_reload_span")]
        /// Source location of the matching replacement.
        pub current_site: Option<Span>,
        /// Authored and structural evidence used to match the nodes.
        pub evidence: ReloadEvidence,
        /// Reconciliation decision for the node's retained identity.
        pub decision: ReloadDecision,
        /// Individual lifecycle decisions for the node's resources.
        pub resources: ReloadResources,
    }
    /// Authored identity and position considered during reconciliation.
    [Clone, PartialEq, Eq, Serialize] pub struct ReloadEvidence {
        /// Authored reconciliation key, when available.
        pub key: Option<SmolStr>,
        /// Authored handle, when available.
        pub handle: Option<SmolStr>,
        /// Owning template instance, when known.
        pub instance: Option<InstanceId>,
        /// Original sibling position used by unkeyed reconciliation.
        pub ordinal: Option<usize>,
    }
    /// Reconciliation decisions for resources previously owned by a node.
    [Clone, Copy, PartialEq, Eq, Serialize] pub struct ReloadResources {
        /// Whether the node retains its state.
        pub retained_state: ReloadDecision,
        /// Whether an editor session continues.
        pub editor: ReloadDecision,
        /// Whether active IME composition continues.
        pub ime: ReloadDecision,
        /// Whether focus is retained.
        pub focus: ReloadDecision,
        /// Whether pointer capture continues.
        pub capture: ReloadDecision,
        /// Whether host-owned children remain attached.
        pub host_children: ReloadDecision,
        /// Whether a presence transition continues.
        pub presence: ReloadDecision,
        /// Whether the authored event route remains valid.
        pub event_route: ReloadDecision,
    }
    /// Retained-node impact of a successful blueprint reload.
    [Default, Clone, PartialEq, Eq, Serialize] pub struct PatchImpactReport {
        /// Decisions for nodes considered during reconciliation.
        pub survivors: Vec<ReloadSurvivor>,
        /// Nodes entering the mount after reconciliation.
        pub entering: Vec<NodeId>,
    }
}

data_records! {
    [Clone] enum PropertyValue { Literal(UiValue), Bound(BindingExpr), Declaration(Arc<[Entry]>, Effect), }
    [PartialEq, Eq, Hash, Clone] struct Identity {
        group: SmolStr, key: SmolStr, ordinal: Option<usize>, key_kind: IdentityKeyKind,
    }
    [PartialEq, Eq, Hash, Clone, Copy] enum IdentityKeyKind { Derived, Text, Signed, Unsigned }
    /// Source-level properties and widget parts for an authored tag.
    #[non_exhaustive]
    [Clone, Copy] pub struct TagSpec {
        /// Registered tag spelling.
        pub tag: &'static str,
        /// Properties supplied by the host extension.
        pub props: &'static [CustomPropSpec],
        /// Capability required by a sandboxed mount to use the tag.
        pub sandbox_tag: SandboxTags,
        properties: &'static [PropSpec], parts: Option<&'static [PartSpec]>,
        ports: &'static [ControlPortSpec], projections: &'static [ProjectionSpec],
        control_metadata: ControlMetadata,
        default_kind: Option<fn() -> NodeKind>, default_focusable: Option<bool>,
        default_semantics: Option<fn() -> SemanticsNode>, default_overflow: Option<[Overflow; 2]>,
        checked_scope: bool, authoring: Option<fn() -> crate::schema::TagDescriptor>,
        package: Option<&'static str>, contract: Option<u32>,
        commit_policies: &'static [(&'static str, &'static [crate::schema::CommitPolicy])],
        value_events: &'static [(&'static str, &'static str)],
        record_types: Option<fn() -> Vec<crate::schema::TypeDescriptor>>,
        pub(crate) root_part: Option<(crate::schema::PartRole, &'static [&'static str])>,
        pub(crate) property_coercions: &'static [crate::schema::PropertyCoercionSpec],
        pub(crate) scalar_coercions: &'static [crate::schema::PropertyCoercionSpec],
        pub(crate) port_domains: &'static [crate::schema::PortDomainSpec],
        pub(crate) template_ref_props: &'static [&'static str],
        pub(crate) virtual_source_policy: crate::schema::VirtualSourcePolicy,
        pub(crate) reset_contract: Option<crate::schema::ResetSpec>,
        pub(crate) adapters: Option<fn() -> Vec<crate::schema::AdapterDescriptor>>,
    }
    /// Required properties are validated on the element. Reactive consumers still check the runtime kind.
    [Clone, Copy, PartialEq, Eq] pub struct CustomPropSpec {
        /// Author-facing property name.
        pub name: &'static str,
        /// Runtime value kind accepted by the property.
        pub kind: ValueKind,
        /// Whether a declaration must supply the property.
        pub required: bool,
    }
    /// Coalesced changes since the last delta drain, in node ID order.
    [Default, PartialEq, Eq] pub struct MountDelta {
        /// Nodes entering the mounted tree.
        pub spawned: Vec<NodeId>,
        /// Surviving nodes whose active properties changed.
        pub props_changed: Vec<NodeId>,
        /// Nodes removed from the mounted tree.
        pub removed: Vec<NodeId>,
        /// Reused nodes whose controller-owned interaction should be cancelled.
        pub sessions_reset: Vec<NodeId>,
        /// Reused nodes whose authored part name, tag, or active membership changed.
        pub parts_changed: Vec<NodeId>,
        /// Parents whose authored children changed order.
        pub reordered: Vec<NodeId>,
        /// Surviving parents whose authored child membership changed.
        pub dirty_parents: Vec<NodeId>,
    }
    /// A Rust child attached directly to a blueprint container without a host slot.
    [Clone, Copy, PartialEq, Eq] pub struct MountOwnership {
        /// Node that owns the attachment point.
        pub parent: NodeId,
        /// Host-owned child attached outside the declared blueprint structure.
        pub child: NodeId
    }
    [] struct Desired {
        node: MountedNode, seeds: Vec<Option<UiValue>>, children: Vec<Self>, positional: bool,
        conditional_children: bool, controller_children_mounted: Option<bool>,
        publication_anchor: std::sync::OnceLock<ControllerAnchor>,
        link_scope: usize, public_key: Option<SmolStr>, has_links: bool,
        visual: Option<semantics::VisualLink>,
        attachment_endpoint: Option<Box<attachments::Endpoint>>,
        portal_endpoint: Option<Box<portal::Endpoint>>,
        handlers: Option<Box<[events::Handler]>>, instance: Option<InstanceId>,
        virtual_viewport: Option<virtual_adapter::ViewportOwner>,
        virtual_row: Option<Box<virtual_adapter::VirtualRow>>,
        choreography_site: Option<choreography::Site>,
    }
    [] struct MountedNode {
        identity: Identity, owner: Option<InstanceId>, tag: SmolStr, span: Span, props: Vec<Property>,
        input_role: Option<SmolStr>,
        focus_request: Option<Box<crate::store::EffectRead>>,
        style: NodeStyleState,
        active: Vec<Property>, effects: Option<Box<Effects>>,
        text_edit: Option<TextEditConfig>, text_selectable: bool, max_string_bytes: Option<usize>, writes: WriteBindings, host_container: bool,
        button_container: bool, presence: Option<PresenceProperties>,
        controller_outputs: Box<[(SmolStr, PathId)]>,
    }
    [Clone, Copy, PartialEq, Eq] struct PresenceProperties { primary: &'static str, default: Option<&'static str>, }
    [Clone, Default, PartialEq] struct NodeStyleState {
        theme: theme_scope::ThemeScope, handle: Option<SmolStr>, part: Option<SmolStr>,
    }
    /// Configures instance-local state without mutating the compiled module.
    [Default] pub struct MountOptions {
        /// An optional local namespace. A unique namespace is generated by default.
        pub namespace: Option<crate::MountId>,
        /// Records deltas for controllers that regularly call [`MountedBlueprint::take_delta`].
        /// Defaults to `false`. Effective properties and tree updates are available with either setting.
        pub track_changes: bool,
        /// Environment scope used to resolve responsive and preference values.
        pub environment: EnvironmentScope,
        /// Seat used by unqualified input reads during presentation.
        pub presentation_seat: fret_core::SeatId,
        /// Named seat roles supplied by the host for this mount.
        pub input_roles: Vec<(SmolStr, fret_core::SeatId)>,
        /// Host-injected initial snapshots for active `@virtual` adapters.
        pub virtual_adapters: Option<VirtualAdapters>,
    }
}

/// Canonical host path values pinned by a caller for the lifetime of a mount.
#[derive(Debug, Default)]
pub struct PinnedConstants(BTreeMap<SmolStr, UiValue>);

impl<S: Into<SmolStr>> FromIterator<(S, UiValue)> for PinnedConstants {
    fn from_iter<T: IntoIterator<Item = (S, UiValue)>>(values: T) -> Self {
        Self(
            values
                .into_iter()
                .map(|(path, value)| (path.into(), value))
                .collect(),
        )
    }
}

/// A host wire contract and compatibility values for its removed read-only paths.
#[derive(Debug)]
pub struct SchemaCompatPolicy {
    host: Arc<CompiledModule>,
    deprecated: FxHashSet<SmolStr>,
    defaults: BTreeMap<SmolStr, CompatDefault>,
}

#[derive(Debug)]
enum CompatDefault {
    Value(UiValue),
    Fault(crate::expr::EvalFault),
}

impl SchemaCompatPolicy {
    /// Uses the host's current linked `extern` and `action` declarations.
    pub fn new(host: Arc<CompiledModule>) -> Self {
        Self {
            host,
            deprecated: FxHashSet::default(),
            defaults: BTreeMap::new(),
        }
    }

    /// Applies the compatibility policy to a read-only path the host still declares.
    pub fn with_deprecated(mut self, path: impl Into<SmolStr>) -> Self {
        self.deprecated.insert(path.into());
        self
    }

    /// Supplies a fallback value for a missing compatible schema path.
    pub fn with_default(mut self, path: impl Into<SmolStr>, value: UiValue) -> Self {
        self.defaults
            .insert(path.into(), CompatDefault::Value(value));
        self
    }

    /// Delivers a recoverable fault to an older mount reading a removed scalar.
    pub fn with_fault(mut self, path: impl Into<SmolStr>, fault: crate::expr::EvalFault) -> Self {
        self.defaults
            .insert(path.into(), CompatDefault::Fault(fault));
        self
    }
}

/// Describes the fallback used by this mount for a removed or deprecated path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchemaCompatWarning {
    /// Path missing from the currently admitted schema.
    pub path: SmolStr,
    /// Source location of the read that requires a fallback.
    pub span: Span,
    /// Behavior taken for the read.
    pub fallback: SchemaCompatFallback,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Fallback used when an optional compatibility read cannot resolve its original path.
pub enum SchemaCompatFallback {
    /// The read yields null.
    Null,
    /// The read yields the explicitly configured value.
    Value,
    /// The fallback expression encountered an arithmetic fault.
    Fault(crate::expr::EvalFault),
}

/// Opt-in specialization of mount admission for a host schema and pinned values.
#[derive(Debug, Default)]
#[non_exhaustive]
pub struct MountAdmissionOptions {
    /// Configuration used by the retained mount.
    pub mount: MountOptions,
    /// Optional host-provided values fixed during mount admission.
    pub pinned_constants: Option<Arc<PinnedConstants>>,
    /// Optional compatibility policy for schema reads.
    pub schema_compat: Option<Arc<SchemaCompatPolicy>>,
    /// Host material bindings for the compiled App.
    #[cfg(feature = "source")]
    pub materials: Vec<crate::runtime::BundleMaterialBinding>,
}

impl MountOptions {
    /// Freezes the supplied host constants for this mount.
    pub fn with_pinned_constants(
        self,
        pins: impl Into<Arc<PinnedConstants>>,
    ) -> MountAdmissionOptions {
        MountAdmissionOptions {
            mount: self,
            pinned_constants: Some(pins.into()),
            ..Default::default()
        }
    }

    /// Supplies a policy for reads absent from the current schema.
    pub fn with_schema_compat(
        self,
        policy: impl Into<Arc<SchemaCompatPolicy>>,
    ) -> MountAdmissionOptions {
        MountAdmissionOptions {
            mount: self,
            schema_compat: Some(policy.into()),
            ..Default::default()
        }
    }

    /// Supplies the host's reflected `@material` bindings for this mount.
    #[cfg(feature = "source")]
    pub fn with_materials(
        self,
        materials: Vec<crate::runtime::BundleMaterialBinding>,
    ) -> MountAdmissionOptions {
        MountAdmissionOptions {
            mount: self,
            materials,
            ..Default::default()
        }
    }
}

impl MountAdmissionOptions {
    /// Replaces the constants considered during reload admission.
    pub fn with_pinned_constants(mut self, pins: impl Into<Arc<PinnedConstants>>) -> Self {
        self.pinned_constants = Some(pins.into());
        self
    }

    /// Replaces the policy used to admit reads on reload.
    pub fn with_schema_compat(mut self, policy: impl Into<Arc<SchemaCompatPolicy>>) -> Self {
        self.schema_compat = Some(policy.into());
        self
    }

    /// Mounts a compiled module with this host admission configuration.
    pub fn mount(
        self,
        program: &Arc<CompiledModule>,
        tree: &mut fret_core::UiTree,
        store: &mut DataStore,
        template: &str,
    ) -> crate::blueprint::Parsed<MountedBlueprint> {
        program.mount_with_admission(tree, store, template, self)
    }
}

#[derive(Debug, PartialEq)]
pub(crate) enum AdmittedRead {
    Pinned(UiValue),
    Default(UiValue),
    Fault(crate::expr::EvalFault, ValueKind),
}

#[derive(Debug)]
pub(crate) struct MountSchemaAdmission {
    pins: Option<Arc<PinnedConstants>>,
    schema: Option<Arc<SchemaCompatPolicy>>,
    pub(crate) reads: BTreeMap<SmolStr, AdmittedRead>,
    warnings: Vec<SchemaCompatWarning>,
}

impl MountDelta {
    fn clear(&mut self) {
        self.spawned.clear();
        self.props_changed.clear();
        self.removed.clear();
        self.sessions_reset.clear();
        self.parts_changed.clear();
        self.reordered.clear();
        self.dirty_parents.clear();
    }
}

/// Chooses the presenting root whose environment the mount reads.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub enum EnvironmentScope {
    #[default]
    /// Samples the environment of the presenting surface.
    Surface,
    /// Publishes this environment before initializing the mount's state and bindings.
    Initial(SurfaceEnvironment),
    /// Reads the already published environment of an existing presenting root in this tree.
    Shared(NodeId),
}

/// A tag registered by a host or widget kit.
pub type CustomTagSpec = TagSpec;

impl TagSpec {
    /// Reports whether the environment scopes can share retained state during reload.
    pub fn is_compatible_with(&self, other: &Self) -> bool {
        fn same_factory<Output>(
            left: Option<fn() -> Output>,
            right: Option<fn() -> Output>,
        ) -> bool {
            match (left, right) {
                (None, None) => true,
                (Some(left), Some(right)) => std::ptr::fn_addr_eq(left, right),
                _ => false,
            }
        }
        self.tag == other.tag
            && self.props == other.props
            && self.sandbox_tag == other.sandbox_tag
            && self.properties == other.properties
            && self.parts == other.parts
            && self.ports == other.ports
            && self.projections == other.projections
            && self.control_metadata == other.control_metadata
            && same_factory(self.default_kind, other.default_kind)
            && same_factory(self.default_semantics, other.default_semantics)
            && self.default_focusable == other.default_focusable
            && self.default_overflow == other.default_overflow
            && self.checked_scope == other.checked_scope
            && self.package == other.package
            && self.contract == other.contract
            && self.commit_policies == other.commit_policies
            && self.value_events == other.value_events
            && same_factory(self.record_types, other.record_types)
            && same_factory(self.authoring, other.authoring)
            && self.root_part == other.root_part
            && self.property_coercions == other.property_coercions
            && self.scalar_coercions == other.scalar_coercions
            && self.port_domains == other.port_domains
            && self.template_ref_props == other.template_ref_props
            && self.virtual_source_policy == other.virtual_source_policy
            && self.reset_contract == other.reset_contract
            && same_factory(self.adapters, other.adapters)
    }
    /// Creates a tag with the supplied name and extension properties.
    pub const fn new(tag: &'static str, props: &'static [CustomPropSpec]) -> Self {
        Self {
            tag,
            props,
            sandbox_tag: SandboxTags::BOX,
            properties: &[],
            parts: None,
            ports: &[],
            projections: &[],
            control_metadata: ControlMetadata::EMPTY,
            default_kind: None,
            default_focusable: None,
            default_semantics: None,
            default_overflow: None,
            checked_scope: false,
            authoring: None,
            package: None,
            contract: None,
            commit_policies: &[],
            value_events: &[],
            record_types: None,
            root_part: None,
            property_coercions: &[],
            scalar_coercions: &[],
            port_domains: &[],
            template_ref_props: &[],
            virtual_source_policy: crate::schema::VirtualSourcePolicy::Adapter,
            reset_contract: None,
            adapters: None,
        }
    }

    /// Supplies the same data-only contract distributed to authoring tools.
    pub const fn with_authoring_descriptor(
        mut self,
        descriptor: fn() -> crate::schema::TagDescriptor,
    ) -> Self {
        self.authoring = Some(descriptor);
        self
    }

    /// Returns the authoring descriptor for this tag, when available.
    pub fn authoring_descriptor(&self) -> Option<crate::schema::TagDescriptor> {
        self.authoring.map(|describe| describe()).or_else(|| {
            let package = self.package?;
            let contract = self.contract?;
            Some(self.descriptor(package, contract, &format!("{package}.{}", self.tag)))
        })
    }

    /// Pins the package and revision of an externally registered controller contract.
    pub const fn with_projected_contract(mut self, package: &'static str, contract: u32) -> Self {
        self.package = Some(package);
        self.contract = Some(contract);
        self
    }

    pub(super) fn qualify(mut self, package: &'static str) -> Self {
        self.package = Some(package);
        self
    }

    pub(crate) fn matches_name(&self, name: &str) -> bool {
        name.split_once("::")
            .map_or(self.tag == name, |(package, key)| {
                self.package == Some(package) && self.tag == key
            })
    }

    pub(super) fn same_id(&self, other: &Self) -> bool {
        self.tag == other.tag && self.package == other.package
    }

    /// Sets the allowed commit policies for the controller's ports.
    pub const fn with_port_commit_policies(
        mut self,
        policies: &'static [(&'static str, &'static [crate::schema::CommitPolicy])],
    ) -> Self {
        self.commit_policies = policies;
        self
    }

    pub(crate) fn port_commit_policies(
        &self,
        name: &str,
    ) -> Option<&'static [crate::schema::CommitPolicy]> {
        self.commit_policies
            .iter()
            .find_map(|(port, policies)| (*port == name).then_some(*policies))
    }

    /// Registers events emitted by value changes.
    pub const fn with_value_events(
        mut self,
        events: &'static [(&'static str, &'static str)],
    ) -> Self {
        self.value_events = events;
        self
    }

    pub(crate) fn event_payload_kind(&self, name: &str) -> Option<&'static str> {
        self.value_events
            .iter()
            .find_map(|(event, kind)| (*event == name).then_some(*kind))
    }

    pub(crate) fn value_events(&self) -> &'static [(&'static str, &'static str)] {
        self.value_events
    }

    /// Supplies named record types used by this tag's authoring contract.
    pub const fn with_record_types(
        mut self,
        types: fn() -> Vec<crate::schema::TypeDescriptor>,
    ) -> Self {
        self.record_types = Some(types);
        self
    }

    pub(crate) fn record_types(&self) -> Vec<crate::schema::TypeDescriptor> {
        self.record_types.map_or_else(Vec::new, |types| types())
    }

    /// Declares the retained root as an attachment endpoint, independently of named parts.
    pub const fn with_root_part(
        mut self,
        role: crate::schema::PartRole,
        routes: &'static [&'static str],
    ) -> Self {
        self.root_part = Some((role, routes));
        self
    }

    /// Registers author-to-runtime property coercions.
    pub const fn with_property_coercions(
        mut self,
        coercions: &'static [crate::schema::PropertyCoercionSpec],
    ) -> Self {
        self.property_coercions = coercions;
        self
    }

    /// Registers same-name scalar coercions (e.g. `Length::Px` or `Number` for distances).
    pub const fn with_scalar_coercions(
        mut self,
        coercions: &'static [crate::schema::PropertyCoercionSpec],
    ) -> Self {
        self.scalar_coercions = coercions;
        self
    }

    pub(crate) fn property_coercion(
        &self,
        name: &str,
    ) -> Option<crate::schema::PropertyCoercionSpec> {
        self.property_coercions
            .iter()
            .find(|spec| spec.property == name)
            .copied()
    }

    pub(crate) fn runtime_property<'a>(&self, name: &'a str) -> &'a str {
        self.property_coercion(name)
            .map_or(name, |spec| spec.runtime)
    }

    pub(crate) fn authored_property_kind(&self, name: &str) -> Option<PropType> {
        self.property_coercion(name)
            .map(|spec| spec.conversion.source_kind())
            .or_else(|| self.property(name).map(|prop| prop.kind))
    }

    /// Configures accepted kinds and constraints for writable ports.
    pub const fn with_port_domains(
        mut self,
        domains: &'static [crate::schema::PortDomainSpec],
    ) -> Self {
        self.port_domains = domains;
        self
    }

    pub(crate) fn port_domain(&self, name: &str) -> Option<crate::schema::PortDomainSpec> {
        self.port_domains
            .iter()
            .find(|domain| domain.port == name)
            .copied()
    }

    pub(crate) fn is_row_key_property(&self, name: &str) -> bool {
        self.ports.iter().any(|port| {
            (port.name == name || port.default_prop == Some(name))
                && self
                    .port_domain(port.name)
                    .is_some_and(|domain| domain.row_key)
        })
    }

    /// Registers properties that refer to checked template declarations.
    pub const fn with_template_ref_props(mut self, properties: &'static [&'static str]) -> Self {
        self.template_ref_props = properties;
        self
    }

    /// Sets the controller's admitted virtual source policy.
    pub const fn with_virtual_source_policy(
        mut self,
        policy: crate::schema::VirtualSourcePolicy,
    ) -> Self {
        self.virtual_source_policy = policy;
        self
    }

    /// Registers the transient state reset used when an occupant is recycled.
    pub const fn with_reset_contract(mut self, reset: crate::schema::ResetSpec) -> Self {
        self.reset_contract = Some(reset);
        self
    }

    /// Registers windowed data interfaces accepted by the controller.
    pub const fn with_adapters(
        mut self,
        adapters: fn() -> Vec<crate::schema::AdapterDescriptor>,
    ) -> Self {
        self.adapters = Some(adapters);
        self
    }

    /// Describes properties consumed by the tag in addition to general properties.
    pub const fn with_properties(mut self, properties: &'static [PropSpec]) -> Self {
        self.properties = properties;
        self
    }

    /// Describes the controller's parts and establishes an ownership boundary.
    pub const fn with_parts(mut self, parts: &'static [PartSpec]) -> Self {
        self.parts = Some(parts);
        self
    }

    /// Supplies the controller's authoring metadata and capabilities.
    pub const fn with_control_metadata(
        mut self,
        ports: &'static [ControlPortSpec],
        projections: &'static [ProjectionSpec],
    ) -> Self {
        self.ports = ports;
        self.projections = projections;
        self
    }

    /// Returns the declared controller ports.
    pub const fn ports(&self) -> &'static [ControlPortSpec] {
        self.ports
    }

    /// Returns the property driving presence for the declared control, if any.
    pub fn presence_property(&self) -> Option<&'static str> {
        self.ports
            .iter()
            .find(|port| port.phase == crate::schema::PortPhase::Presence)
            .map(|port| port.name)
    }

    /// Returns the control's declared visual and semantic projections.
    pub const fn projections(&self) -> &'static [ProjectionSpec] {
        self.projections
    }

    /// Declares the behavior associated with the root and the parts in [`Self::with_parts`].
    pub const fn with_control_behavior(mut self, metadata: ControlMetadata) -> Self {
        self.control_metadata = metadata;
        self
    }

    /// Returns the control's authoring metadata.
    pub const fn control_metadata(&self) -> ControlMetadata {
        self.control_metadata
    }

    /// Includes the exact kinds and required flags of registered extension properties.
    pub fn properties(&self) -> impl Iterator<Item = PropSpec> + '_ {
        self.props
            .iter()
            .map(|prop| PropSpec {
                name: prop.name,
                kind: PropType::Value(prop.kind),
                required: prop.required,
            })
            .chain(self.properties.iter().copied())
            .map(|mut prop| {
                prop.name = canonical_property(self.tag, prop.name);
                prop
            })
    }

    /// Finds a tag-specific property by its authored or canonical name.
    pub fn property(&self, name: &str) -> Option<PropSpec> {
        let name = canonical_property(self.tag, name);
        self.properties().find(|prop| prop.name == name)
    }

    /// A widget owns the parts below it, up to a nested widget's root.
    pub const fn is_part_boundary(&self) -> bool {
        self.parts.is_some()
    }

    /// Returns the declared parts for attachment validation.
    pub const fn parts(&self) -> &'static [PartSpec] {
        match self.parts {
            Some(parts) => parts,
            None => &[],
        }
    }

    /// Sets the starting kind before applying authored properties. Use a pure factory: it can
    /// be called again when authoring properties or pseudo-state styles change.
    pub const fn with_default_kind(mut self, make: fn() -> NodeKind) -> Self {
        self.default_kind = Some(make);
        self
    }

    /// Supplies the focusability when no `focusable` declaration applies.
    pub const fn with_default_focusable(mut self, focusable: bool) -> Self {
        self.default_focusable = Some(focusable);
        self
    }

    /// Supplies default overflow modes before applying authored scrolling properties.
    pub const fn with_default_overflow(mut self, horizontal: Overflow, vertical: Overflow) -> Self {
        self.default_overflow = Some([horizontal, vertical]);
        self
    }

    /// Exposes the effective `checked` declaration to descendants as `$self.checked`.
    pub const fn with_checked_scope(mut self) -> Self {
        self.checked_scope = true;
        self
    }

    /// Requires all of these sandbox capabilities to instantiate this tag.
    pub const fn with_sandbox_tag(mut self, sandbox_tag: SandboxTags) -> Self {
        self.sandbox_tag = sandbox_tag;
        self
    }

    /// Seeds semantics at mount or retag. Authored semantic fields override these defaults and
    /// use the pure factory again when their declarations no longer supply a value.
    pub const fn with_default_semantics(mut self, make: fn() -> SemanticsNode) -> Self {
        self.default_semantics = Some(make);
        self
    }

    pub(crate) fn bundle_defaults(
        &self,
        kind: &mut NodeKind,
        style: &mut fret_core::NodeStyle,
    ) -> Option<SemanticsNode> {
        if let Some(make) = self.default_kind {
            *kind = make();
        }
        if let Some(focusable) = self.default_focusable {
            style.focus_mode = focusable.into();
        }
        if let Some([x, y]) = self.default_overflow {
            style.overflow_x = x;
            style.overflow_y = y;
        }
        self.default_semantics.map(|make| make())
    }
}
#[derive(Debug, Clone)]
struct Property(SmolStr, PropertyValue, Option<Span>);
impl PartialEq for Property {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0 && self.1 == other.1
    }
}
impl PartialEq for PropertyValue {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Literal(left), Self::Literal(right)) => left == right,
            (Self::Bound(left), Self::Bound(right)) => left == right,
            (Self::Declaration(_, left), Self::Declaration(_, right)) => left == right,
            _ => false,
        }
    }
}
type WriteBindings = SmallVec<[(SmolStr, WriteBinding); 1]>;

accessors! {
    pub(crate) fn is_flow(tag: &str) -> bool = matches!(tag, "if" | "else-if" | "else" | "for" | "virtual-for" | "match" | "match-arm" | "slot" | "use");
}
