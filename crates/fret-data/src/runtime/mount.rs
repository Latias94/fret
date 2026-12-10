//! Retained App mounting and frame-boundary Mod publication.

mod build;
pub(crate) mod choreography;
pub(crate) mod events;
mod inspection;
mod keyboard;
mod localize;
mod material;
mod motion;
mod overlay;
mod paint;
mod pools;
mod ports;
mod reload;
mod rom;
mod style;
mod typography;

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use fret_core::{
    ActionId, ModFrameUsage, ModRuntimeId, NodeId, NodeKind, NodeStyle, TreeId, UiTree,
    WriteBinding,
    layout::ContainerTopology,
    runtime::{ModRuntimeState, ModRuntimeUsage, ThemeContextId, ThemeScopeDiff, ThemeScopeId},
    semantics::SemanticsNode,
};
use fret_loader::{
    BundleRole, ControlWrapDesc, DOMAIN_PKGID, EXTERN_FLAG_CONTAINS_SECRET,
    EXTERN_FLAG_IS_OUTER_SECRET, EXTERN_FLAG_READONLY, EntryPortDesc, EntryPortKind,
    ExternSlotDesc, LoadError, MaterialParamLayout, MountProfile, PoolRelocationBase,
    StaticAdmissionSummary, blake3_64, blake3_128_domain, check_mod_admission_and_semver,
};
use smallvec::SmallVec;
use smol_str::SmolStr;

use crate::patch::{VirtualAdapterSnapshot, VirtualAdapters, VirtualRevision};
use crate::{DataStore, PathId, PathPrivacy, SurfaceEnvironment, UiValue, store::StoreId};

use super::{BundleError, FretBundle, ModArchive, vm};
pub use material::BundleMaterialBinding;
use pools::Pools;
pub(crate) use reload::PreparedReload;
use rom::{Binding, INVALID, QUOTA, Templates};

/// Host inputs to an App mount. All paths must belong to the supplied `DataStore`.
#[derive(Debug, Clone, Copy, Default)]
pub struct BundleMountOptions<'a> {
    /// Attach the mounted root to this existing node, if supplied.
    pub parent: Option<NodeId>,
    /// Candidate host paths for binding `extern` keys by their ABI hash.
    pub extern_paths: &'a [PathId],
    /// Host action names admitted for this mount, matched against the action table.
    pub actions: &'a [&'a str],
    /// Controller and extension tag definitions supplied by the host.
    pub tags: &'a [crate::patch::TagSpec],
    /// Initial values for named component input parameters.
    pub parameters: &'a [(&'a str, UiValue)],
    /// Host record field names in exact compiler-declared ordinal order, keyed by bundle type ID.
    /// The host may also supply record values as ordinal `UiValue::List` values.
    pub record_fields: &'a [(u16, &'a [&'a str])],
    /// Trusted package identifier used to check Mod target identity.
    pub package: Option<&'a str>,
    /// Exported token schema names, matched against the hashes in 0x04.
    pub schema_names: &'a [&'a str],
    /// Optional host binding hash pin from generated host bindings.
    pub host_schema_hash: Option<[u8; 16]>,
    /// Surface inputs for `$view` and `$env`, supplied explicitly by the host.
    pub environment: Option<SurfaceEnvironment>,
    /// Seat roles the host makes available to authored scopes.
    pub input_roles: &'a [(SmolStr, fret_core::SeatId)],
    /// Seat whose input prompts and deferred focus requests this entry presents.
    pub presentation_seat: fret_core::SeatId,
    /// Host-resolved textures, keyed by verified asset digest.
    pub textures: &'a [([u8; 16], fret_render::TextureId)],
    /// Host material bindings matched against the App's reflected layouts by name.
    pub materials: &'a [BundleMaterialBinding],
    /// Host snapshots for declared `@virtual` adapters, indexed by extern name.
    pub virtual_adapters: Option<&'a VirtualAdapters>,
    /// Host resource and signature policy for Mods attached to this App.
    pub profile: MountProfile,
    /// Retains published public property values for host inspection and change tracking.
    pub capture_properties: bool,
}

/// Result of attempting to add a Mod to a mounted App.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModMount {
    /// Live quota ledger registration, if any part or theme was admitted.
    pub id: Option<ModRuntimeId>,
    /// Number of absent export parts skipped with `W601`.
    pub stale_parts: usize,
}

impl ModMount {
    /// Returns the soft degradation diagnostic when at least one target disappeared.
    pub fn diagnostic_code(&self) -> Option<&'static str> {
        (self.stale_parts != 0).then_some("W601")
    }
}

#[derive(Debug)]
struct External {
    path: PathId,
    descriptor: ExternSlotDesc,
    contract: crate::store::Extern,
}

#[derive(Debug, Clone)]
pub(crate) struct ExternType {
    bundle: FretBundle,
    record_fields: Arc<BTreeMap<u16, Vec<SmolStr>>>,
    ty: u16,
    hash: u64,
}

impl PartialEq for ExternType {
    fn eq(&self, other: &Self) -> bool {
        self.hash == other.hash
    }
}

impl Eq for ExternType {}

impl ExternType {
    fn secret_inner(&self) -> Option<u16> {
        (self.bundle.nominal_kind(self.ty) == Some(fret_loader::NominalTypeKind::SecretWrap))
            .then(|| self.bundle.child_type(self.ty, 0))
            .flatten()
    }

    fn underlying_type(&self) -> u16 {
        self.secret_inner().unwrap_or(self.ty) & !fret_loader::NULLABLE_TYPE_BIT
    }

    pub(crate) fn accepts_kind(&self, kind: crate::ValueKind) -> bool {
        use crate::ValueKind;
        use fret_loader::*;
        let ty = self.underlying_type();
        match kind {
            ValueKind::Null => {
                (self.ty | self.secret_inner().unwrap_or_default()) & NULLABLE_TYPE_BIT != 0
            }
            ValueKind::Bool => ty == TY_BOOL_ID,
            ValueKind::I64 => ty == TY_INT_ID,
            ValueKind::U64 => {
                ty == TY_U64_ID
                    || matches!(
                        ty,
                        TY_ASSET_ICON_ID
                            | TY_ASSET_IMAGE_ID
                            | TY_ASSET_CUE_ID
                            | TY_ASSET_FONT_ID
                            | TY_ASSET_CURSOR_ID
                    )
                    || self.bundle.nominal_kind(ty) == Some(NominalTypeKind::Enum)
            }
            ValueKind::F64 => matches!(
                ty,
                TY_NUMBER_ID | TY_RATIO_ID | TY_RATIO_SCALE_ID | TY_ANGLE_ID | TY_DURATION_ID
            ),
            ValueKind::Str => ty == TY_STRING_ID,
            ValueKind::Color => ty == TY_COLOR_ID,
            ValueKind::Length => matches!(ty, TY_LENGTH_ID | TY_SIZE_SPEC_ID),
            ValueKind::List => matches!(
                self.bundle.nominal_kind(ty),
                Some(
                    NominalTypeKind::List
                        | NominalTypeKind::Struct
                        | NominalTypeKind::Tuple
                        | NominalTypeKind::Enum
                )
            ),
            ValueKind::Object => self.bundle.nominal_kind(ty) == Some(NominalTypeKind::Struct),
            _ => false,
        }
    }

    pub(crate) fn accepts_value(&self, value: &UiValue) -> bool {
        vm::accepts_ui(
            &self.bundle,
            &events::RecordFields(&self.record_fields),
            self.ty,
            value,
        )
    }
}

#[derive(Debug, Default)]
struct HostBus {
    externs: BTreeMap<u16, External>,
    actions: BTreeMap<u32, ActionId>,
    marker_actions: BTreeMap<u64, ActionId>,
    ports: Vec<EntryPortDesc>,
    controls: Vec<ControlWrapDesc>,
    materials: Vec<MaterialParamLayout>,
    material_bindings: BTreeMap<SmolStr, BundleMaterialBinding>,
    outputs: BTreeMap<u16, u16>,
}

fn extern_types(bundle: &FretBundle, rom: &Templates) -> Result<BTreeMap<u16, u16>, LoadError> {
    let mut types = BTreeMap::new();
    for id in &rom.globals {
        let owner = &rom.owners[id];
        let decl = &owner.records[0];
        if decl.tag != rom::EXTERN {
            continue;
        }
        let mut bindings = owner.refs(decl);
        let binding = bindings.next().ok_or(INVALID)?;
        let dag = bundle.dag(binding.dag).ok_or(INVALID)?;
        let slot = binding.slot.ok_or(INVALID)?;
        let mut sources = dag.sources();
        let source = sources.next().ok_or(INVALID)?;
        if bindings.next().is_some()
            || sources.next().is_some()
            || source.opcode != fret_loader::OP_LOAD_EXTERN
            || source.a != slot
            || source.ty != dag.result_ty
            || types.insert(slot, source.ty).is_some()
        {
            return Err(INVALID);
        }
    }
    Ok(types)
}

impl HostBus {
    fn bind(
        image: (&FretBundle, &rom::Templates),
        entry: &str,
        owner: &rom::Owner,
        store: &mut DataStore,
        opts: BundleMountOptions<'_>,
        record_fields: &Arc<BTreeMap<u16, Vec<SmolStr>>>,
        previous: Option<&Self>,
    ) -> Result<Self, BundleError> {
        let (bundle, rom) = image;
        let bus = bundle.host_bus().ok_or(INVALID)?;
        let entry_hash = blake3_64(entry.as_bytes());
        let mut bound = Self::default();
        let mut extern_types = extern_types(bundle, rom)?;
        for index in 0..bus.header.extern_count as usize {
            let descriptor = bus.extern_slot(index).ok_or(INVALID)?;
            let explicitly_bound = opts
                .extern_paths
                .iter()
                .filter_map(|&path| Some((path, store.resolve_path(path)?)))
                .find(|(_, name)| blake3_64(name.as_bytes()) == descriptor.key_hash);
            if let Some((path, _)) = explicitly_bound {
                let is_secret = descriptor.flags
                    & (EXTERN_FLAG_IS_OUTER_SECRET | EXTERN_FLAG_CONTAINS_SECRET)
                    != 0;
                if is_secret != (store.privacy(path) == Some(PathPrivacy::Secret)) {
                    return Err(mount_error(
                        "E501",
                        "extern privacy does not match the host binding",
                    ));
                }
                let slot = u16::try_from(descriptor.slot_id).map_err(|_| QUOTA)?;
                let ty = extern_types.remove(&slot).ok_or(INVALID)?;
                let contract = crate::store::Extern {
                    kind: crate::ValueKind::Null,
                    read_only: descriptor.flags & EXTERN_FLAG_READONLY != 0,
                    secret: is_secret,
                    codec: None,
                    nullable: ty & fret_loader::NULLABLE_TYPE_BIT != 0,
                    linked: None,
                    bundle_type: Some(ExternType {
                        bundle: bundle.clone(),
                        record_fields: Arc::clone(record_fields),
                        ty,
                        hash: descriptor.type_layout_hash,
                    }),
                };
                let replacing = previous
                    .is_some_and(|bus| bus.externs.values().any(|extern_| extern_.path == path));
                if !store.can_bind_bundle_extern(path, &contract, replacing) {
                    return Err(mount_error(
                        "E410",
                        "extern conflicts with the host value or an active contract",
                    ));
                }
                bound.externs.insert(
                    slot,
                    External {
                        path,
                        descriptor,
                        contract,
                    },
                );
            }
        }
        for name in opts.actions {
            let hash = blake3_64(name.as_bytes());
            let desc = (0..bus.header.action_count as usize)
                .find_map(|i| bus.action(i).filter(|desc| desc.key_hash == hash));
            if let Some(desc) = desc {
                let id = store.action_interner_mut().intern(name);
                bound.actions.insert(desc.action_id, id);
                if desc.payload_byte_size == 0 {
                    bound.marker_actions.insert(hash, id);
                }
            }
        }
        for index in 0..bus.header.control_wrap_count as usize {
            bound.controls.push(bus.control_wrap(index).ok_or(INVALID)?);
        }
        for index in 0..bus.header.material_count as usize {
            bound.materials.push(bus.material(index).ok_or(INVALID)?);
        }
        for binding in opts.materials {
            binding.check_source(store)?;
            if bound
                .material_bindings
                .insert(binding.name.clone(), binding.clone())
                .is_some()
            {
                return Err(mount_error("E410", "duplicate host material binding"));
            }
        }
        for i in 0..bus.header.entry_port_count as usize {
            let port = bus.entry_port(i).ok_or(INVALID)?;
            if port.comp_name_hash == entry_hash {
                if port.port_kind == EntryPortKind::Out {
                    let output = owner
                        .children(0)
                        .filter(|(_, body)| body.tag == rom::COMPONENT_BODY)
                        .flat_map(|(body, _)| owner.children(body))
                        .filter(|(_, record)| record.tag == rom::OUT)
                        .flat_map(|(_, record)| owner.refs(record))
                        .find(|binding| {
                            bundle.string(binding.name).is_some_and(|name| {
                                blake3_64(name.as_bytes()) == port.port_name_hash
                            })
                        })
                        .filter(|binding| binding.taint == fret_loader::TAINT_PUBLIC)
                        .and_then(|binding| binding.slot)
                        .ok_or(INVALID)?;
                    bound.outputs.insert(port.port_id, output);
                }
                bound.ports.push(port);
            }
        }
        Ok(bound)
    }

    fn marker_action(&self, name: &str) -> Option<ActionId> {
        self.marker_actions
            .get(&blake3_64(name.as_bytes()))
            .copied()
    }
}

#[derive(Debug, Clone, Copy)]
struct Guard {
    instance: usize,
    dag: u32,
    sense: bool,
}

#[derive(Debug)]
struct Property {
    binding: Binding,
    instance: usize,
    guards: SmallVec<[Guard; 2]>,
    directive: Option<usize>,
}

#[derive(Debug)]
struct Retained {
    node: NodeId,
    identity: u64,
    #[cfg(feature = "source")]
    record: u32,
    tag: SmolStr,
    part_name: Option<SmolStr>,
    input_role: Option<SmolStr>,
    host_slot: Option<SmolStr>,
    host_container: bool,
    positional: bool,
    keyed_row: bool,
    defaults: std::sync::Arc<NodeDefaults>,
    writebacks: NodeWritebacks,
    instance: usize,
    parent: Option<usize>,
    theme_parent: Option<usize>,
    props: Vec<Property>,
    visual_sources: Vec<style::VisualSource>,
    gates: SmallVec<[Guard; 2]>,
    theme_scope: Option<ThemeScopeId>,
    themes: SmallVec<[u64; 4]>,
    theme_context: u16,
    part: Option<(u64, u64)>,
    portal_host: bool,
    secret: bool,
    visible: bool,
    exiting: bool,
    transform: bool,
    gradient: bool,
    material: bool,
    motion: Option<Box<motion::Projection>>,
}

#[derive(Debug)]
struct NodeDefaults {
    kind: NodeKind,
    style: NodeStyle,
    semantics: Option<SemanticsNode>,
    editor: Option<fret_core::text::TextEditConfig>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum WriteTarget {
    Extern(PathId),
    State { instance: usize, slot: u16 },
    Backing { instance: usize, slot: u16 },
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct WriteChannel {
    target: WriteTarget,
    commit: fret_core::CommitPolicy,
    fields: SmallVec<[crate::store::ValueField; 2]>,
}

type NodeWritebacks = SmallVec<[(SmolStr, WriteChannel); 2]>;

#[derive(Clone, Copy)]
enum LiveBinding {
    Value(Binding),
    Context {
        slot: u16,
        source: usize,
        binding: Binding,
    },
}

#[derive(Default)]
struct Instance {
    owner: u16,
    identity: u64,
    state_scope: usize,
    caller: Option<(usize, usize)>,
    theme_parent: Option<usize>,
    values: BTreeMap<u16, UiValue>,
    contexts: BTreeMap<u16, UiValue>,
    parameters: BTreeMap<u16, UiValue>,
    loop_inputs: Option<build::LoopInputs>,
    handles: BTreeMap<SmolStr, NodeId>,
    provided: SmallVec<[u16; 4]>,
    host_parameters: SmallVec<[u16; 4]>,
    channels: BTreeMap<u16, WriteChannel>,
    live_bindings: Vec<LiveBinding>,
    actuals: Vec<(usize, u16, Binding)>,
}

#[derive(Debug)]
struct ModLayer {
    id: ModRuntimeId,
    archive: ModArchive,
    bundle: FretBundle,
    rom: Templates,
    pools: Pools,
    imports: BTreeMap<u16, (u16, u16)>,
    overrides: Vec<rom::Override>,
    counts: PoolRelocationBase,
    summary: StaticAdmissionSummary,
    base: PoolRelocationBase,
    previous_usage: StaticAdmissionSummary,
    previous_schema_count: u16,
    dynamic: BTreeMap<u32, ModRuntimeUsage>,
    active: bool,
}

struct EntryInputs {
    name: SmolStr,
    parameters: Vec<(SmolStr, UiValue)>,
    schema_names: Vec<SmolStr>,
    package_name: Option<SmolStr>,
}

/// A verified App instantiated in one tree and one data store.
pub struct MountedBundle {
    bundle: FretBundle,
    rom: Arc<Templates>,
    pools: Pools,
    root: NodeId,
    tree: TreeId,
    store: StoreId,
    lifetime: Arc<()>,
    bus: HostBus,
    nodes: Vec<Retained>,
    drag: BTreeMap<NodeId, crate::patch::configuration::DragConfig>,
    row_exits: Vec<reload::RowExit>,
    capture_properties: bool,
    properties: BTreeMap<NodeId, Vec<inspection::PropertySample>>,
    control_properties: BTreeMap<NodeId, Vec<inspection::ControlProperty>>,
    preview_properties: BTreeMap<NodeId, Vec<inspection::PropertySample>>,
    preview_paint: Vec<fret_core::MotionSampleLease>,
    inspected_node: Option<fret_core::OccupantId>,
    pseudo_previews: BTreeMap<NodeId, (fret_core::OccupantId, fret_core::PseudoState)>,
    #[cfg(feature = "source")]
    pub(crate) changed_properties: BTreeSet<NodeId>,
    #[cfg(feature = "source")]
    pub(crate) reset_sessions: BTreeSet<NodeId>,
    #[cfg(feature = "source")]
    pub(crate) changed_parts: BTreeSet<NodeId>,
    instances: Vec<Instance>,
    port_schedule: ports::Schedule,
    event_sites: Vec<events::Site>,
    event_scope: Option<events::Scope>,
    structural_reads: BTreeMap<WriteTarget, bool>,
    structural_paths: BTreeSet<PathId>,
    loop_revisions: BTreeMap<PathId, Option<u64>>,
    virtual_adapters: VirtualAdapters,
    virtual_revisions: BTreeMap<SmolStr, Option<VirtualRevision>>,
    #[cfg(feature = "source")]
    virtual_budgets: BTreeMap<usize, BTreeMap<SmolStr, crate::patch::WindowBudget>>,
    structure_generation: u64,
    entry: EntryInputs,
    globals: BTreeMap<u16, UiValue>,
    record_fields: Arc<BTreeMap<u16, Vec<SmolStr>>>,
    tags: Vec<crate::patch::TagSpec>,
    profile: MountProfile,
    environment: Option<SurfaceEnvironment>,
    input_roles: Vec<(SmolStr, fret_core::SeatId)>,
    role_generations: BTreeMap<SmolStr, u64>,
    presentation_seat: fret_core::SeatId,
    presentation_seat_generation: u64,
    seat_generations: BTreeMap<fret_core::SeatId, u64>,
    focus_observations: BTreeMap<NodeId, UiValue>,
    portal_sites: Vec<usize>,
    portal_seats: BTreeMap<NodeId, fret_core::SeatStamp>,
    retired_portals: std::collections::BTreeSet<NodeId>,
    textures: BTreeMap<[u8; 16], fret_render::TextureId>,
    package: Option<[u8; 16]>,
    mods: Vec<ModLayer>,
    motion_generation: u64,
    choreography: Vec<choreography::Declaration>,
    caller_styles: BTreeMap<usize, Vec<build::CallerStyle>>,
    mod_frame_usage: Vec<ModFrameUsage>,
    end: PoolRelocationBase,
    usage: StaticAdmissionSummary,
    schema_count: u16,
}

impl std::fmt::Debug for MountedBundle {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("MountedBundle")
            .field("root", &self.root)
            .field("node_count", &self.nodes.len())
            .field("mod_count", &self.mods.len())
            .finish_non_exhaustive()
    }
}

impl FretBundle {
    #[cfg(feature = "source")]
    pub(crate) fn public_extern_types(&self) -> Result<Vec<(ExternSlotDesc, u16)>, BundleError> {
        let rom = Templates::read(self)?;
        let types = extern_types(self, &rom)?;
        let bus = self.host_bus().ok_or(INVALID)?;
        let mut externs = Vec::new();
        for index in 0..bus.header.extern_count as usize {
            let descriptor = bus.extern_slot(index).ok_or(INVALID)?;
            if descriptor.flags & (EXTERN_FLAG_IS_OUTER_SECRET | EXTERN_FLAG_CONTAINS_SECRET) == 0 {
                let slot = u16::try_from(descriptor.slot_id).map_err(|_| QUOTA)?;
                externs.push((descriptor, *types.get(&slot).ok_or(INVALID)?));
            }
        }
        Ok(externs)
    }

    /// Instantiates one named App entry into the store and the retained tree.
    pub fn mount(
        &self,
        entry: &str,
        tree: &mut UiTree,
        store: &mut DataStore,
        options: BundleMountOptions<'_>,
    ) -> Result<MountedBundle, BundleError> {
        store.reap_dropped_mounts();
        let mut mount = self.mount_candidate(entry, tree, store, options, None)?;
        let events = mount.prepare_events(tree, store).and_then(|events| {
            mount.update_choreography(tree, store, false)?;
            Ok(events)
        });
        let events = match events {
            Ok(events) => events,
            Err(error) => {
                mount.forget_choreography(store);
                let _ = tree.remove_subtree(mount.root);
                return Err(error);
            }
        };
        mount.activate_events(tree, store, events, None, false);
        mount.bind_structure_reads(store);
        mount.observe_focus_requests(tree, store);
        mount.publish_motion_faults(store);
        Ok(mount)
    }

    fn mount_candidate(
        &self,
        entry: &str,
        tree: &mut UiTree,
        store: &mut DataStore,
        options: BundleMountOptions<'_>,
        previous: Option<&MountedBundle>,
    ) -> Result<MountedBundle, BundleError> {
        if self.header().role != BundleRole::App
            || options
                .host_schema_hash
                .is_some_and(|hash| hash != self.header().binding_hash)
        {
            return Err(LoadError::BindingOrVersionMismatch.into());
        }
        let rom = Templates::read(self)?;
        let id = rom
            .owners
            .values()
            .find(|owner| {
                owner
                    .records
                    .first()
                    .is_some_and(|record| record.tag == rom::COMPONENT)
                    && self.string(owner.name) == Some(entry)
            })
            .map(|owner| owner.id)
            .ok_or_else(|| mount_error("E408", "entry component is missing"))?;
        let pools = Pools::read(self, &rom, options.schema_names, true)?;
        let base = PoolRelocationBase::default();
        let end = pools::advance(base, pools.counts)?;
        pools.verify_bindings(
            rom.owners.values().flat_map(|owner| &owner.bindings),
            base,
            &BTreeMap::new(),
        )?;
        let schema_count = pools.schema_count;
        let owner = rom.owners.get(&id).ok_or(INVALID)?;
        let checkpoint = store.action_interner().checkpoint();
        let record_fields = Arc::new(
            options
                .record_fields
                .iter()
                .map(|&(ty, names)| (ty, names.iter().map(|name| SmolStr::new(*name)).collect()))
                .collect(),
        );
        let bus = match HostBus::bind(
            (self, &rom),
            entry,
            owner,
            store,
            options,
            &record_fields,
            previous.map(|mount| &mount.bus),
        ) {
            Ok(bus) => bus,
            Err(error) => {
                store.action_interner_mut().rollback(checkpoint);
                return Err(error);
            }
        };
        let root = tree.spawn(
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.topology = Some(ContainerTopology::Stack);
                style.pointer_filter = fret_core::PointerFilter::IgnoreSelf;
            }),
        );
        let mut mounted = MountedBundle {
            bundle: self.clone(),
            rom: Arc::new(rom),
            pools,
            root,
            tree: tree.id(),
            store: store.id(),
            lifetime: Arc::new(()),
            bus,
            nodes: Vec::new(),
            drag: BTreeMap::new(),
            row_exits: Vec::new(),
            capture_properties: options.capture_properties,
            properties: BTreeMap::new(),
            control_properties: BTreeMap::new(),
            preview_properties: BTreeMap::new(),
            preview_paint: Vec::new(),
            inspected_node: None,
            pseudo_previews: BTreeMap::new(),
            #[cfg(feature = "source")]
            changed_properties: BTreeSet::new(),
            #[cfg(feature = "source")]
            reset_sessions: BTreeSet::new(),
            #[cfg(feature = "source")]
            changed_parts: BTreeSet::new(),
            instances: Vec::new(),
            port_schedule: ports::Schedule::default(),
            event_sites: Vec::new(),
            event_scope: None,
            structural_reads: BTreeMap::new(),
            structural_paths: BTreeSet::new(),
            loop_revisions: BTreeMap::new(),
            virtual_adapters: options.virtual_adapters.cloned().unwrap_or_default(),
            virtual_revisions: BTreeMap::new(),
            #[cfg(feature = "source")]
            virtual_budgets: BTreeMap::new(),
            structure_generation: 0,
            entry: EntryInputs {
                name: SmolStr::new(entry),
                parameters: options
                    .parameters
                    .iter()
                    .map(|(name, value)| (SmolStr::new(name), value.clone()))
                    .collect(),
                schema_names: options.schema_names.iter().map(SmolStr::new).collect(),
                package_name: options.package.map(SmolStr::new),
            },
            globals: BTreeMap::new(),
            record_fields,
            tags: options.tags.to_vec(),
            profile: options.profile,
            environment: options.environment,
            input_roles: options.input_roles.to_vec(),
            role_generations: options
                .input_roles
                .iter()
                .map(|(name, seat)| (name.clone(), tree.input_seat_generation(*seat)))
                .collect(),
            presentation_seat: options.presentation_seat,
            presentation_seat_generation: tree.input_seat_generation(options.presentation_seat),
            seat_generations: std::iter::once(options.presentation_seat)
                .chain(options.input_roles.iter().map(|(_, seat)| *seat))
                .map(|seat| (seat, tree.input_seat_generation(seat)))
                .collect(),
            focus_observations: BTreeMap::new(),
            portal_sites: Vec::new(),
            portal_seats: BTreeMap::new(),
            retired_portals: std::collections::BTreeSet::new(),
            package: options
                .package
                .map(|name| blake3_128_domain(DOMAIN_PKGID, name.as_bytes(), &[])),
            textures: options.textures.iter().copied().collect(),
            mods: Vec::new(),
            motion_generation: 0,
            choreography: Vec::new(),
            caller_styles: BTreeMap::new(),
            mod_frame_usage: Vec::new(),
            end,
            usage: StaticAdmissionSummary::default(),
            schema_count,
        };
        let result = (|| {
            if let Some(parent) = options.parent {
                tree.append_child(parent, root).map_err(tree_error)?;
            }
            mounted.instantiate(
                tree,
                store,
                id,
                options.parameters,
                options.input_roles,
                previous,
            )?;
            mounted.install_shortcuts(tree, store)?;
            mounted.refresh(tree, store)?;
            mounted.link_choreography(tree, store)?;
            mounted.install_layout_scopes(tree, store)?;
            Ok::<_, BundleError>(())
        })();
        if let Err(error) = result {
            let _ = tree.remove_subtree(root);
            store.action_interner_mut().rollback(checkpoint);
            return Err(error);
        }
        Ok(mounted)
    }
}

impl MountedBundle {
    #[cfg(feature = "source")]
    pub(crate) fn update_virtual_adapters(&mut self, adapters: &VirtualAdapters) {
        self.virtual_adapters = adapters.clone();
    }

    #[cfg(feature = "source")]
    pub(crate) fn virtual_row_budget(
        &self,
        parent: NodeId,
        adapter: &str,
    ) -> Option<(usize, usize)> {
        let index = self.nodes.iter().position(|node| node.node == parent)?;
        let budget = self.virtual_budgets.get(&index)?.get(adapter)?;
        (budget.columns.is_none() && budget.frozen_rows == 0)
            .then_some((budget.rows.min(budget.cells), budget.overscan))
    }

    #[cfg(feature = "source")]
    pub(crate) fn structural_paths(&self) -> impl Iterator<Item = PathId> + '_ {
        self.structural_paths.iter().copied()
    }

    #[cfg(feature = "source")]
    pub(crate) fn structure_generation(&self) -> u64 {
        self.structure_generation
    }

    #[cfg(feature = "source")]
    pub(crate) fn tracked_nodes(&self) -> impl Iterator<Item = (NodeId, bool)> + '_ {
        self.nodes
            .iter()
            .map(|node| (node.node, node.host_container))
    }

    #[cfg(feature = "source")]
    pub(crate) fn is_host_container(&self, id: NodeId) -> bool {
        self.nodes
            .iter()
            .any(|node| node.node == id && node.host_container)
    }

    /// Returns the retained root of the component instance.
    pub fn root(&self) -> NodeId {
        self.root
    }

    /// Looks up a handle declared in the root component instance.
    pub fn named_node(&self, handle: &str) -> Option<NodeId> {
        self.instances.first()?.handles.get(handle).copied()
    }

    /// Returns the authored seat role inherited by a retained node.
    pub fn input_role(&self, id: NodeId) -> Option<&str> {
        self.nodes
            .iter()
            .find(|node| node.node == id)?
            .input_role
            .as_deref()
    }

    /// Looks up a visible host slot by its public key.
    pub fn host_slot(&self, key: &str) -> Option<NodeId> {
        self.nodes.iter().find_map(|node| {
            (node.visible && node.host_slot.as_deref() == Some(key)).then_some(node.node)
        })
    }

    /// Returns the host data path bound to this ABI extern slot.
    pub fn extern_path(&self, id: u16) -> Option<PathId> {
        Some(self.bus.externs.get(&id)?.path)
    }

    /// Returns the writeback path for a bound, public, writable extern.
    pub fn writeback_channel(&self, id: u16) -> Option<PathId> {
        let external = self.bus.externs.get(&id)?;
        (external.descriptor.flags == 0).then_some(external.path)
    }

    /// Resolves an admitted host action ID from the binary action table.
    pub fn action(&self, id: u32) -> Option<ActionId> {
        self.bus.actions.get(&id).copied()
    }

    /// All ABI port descriptors for the selected component, including events and out ports.
    pub fn entry_ports(&self) -> &[EntryPortDesc] {
        &self.bus.ports
    }

    /// Controller protocol descriptors of the verified App.
    pub fn controller_wraps(&self) -> &[ControlWrapDesc] {
        &self.bus.controls
    }

    /// Reflected material parameter layouts of the verified App.
    pub fn material_layouts(&self) -> &[MaterialParamLayout] {
        &self.bus.materials
    }

    #[cfg(feature = "source")]
    pub(crate) fn material_bindings(&self) -> impl Iterator<Item = &BundleMaterialBinding> {
        self.bus.material_bindings.values()
    }

    /// Returns the controller or primitive tag attached to a live authored node.
    pub fn tag(&self, node: NodeId) -> Option<&str> {
        self.nodes
            .iter()
            .find(|retained| retained.node == node)
            .map(|retained| retained.tag.as_str())
    }

    #[cfg(feature = "source")]
    pub(crate) fn node_source_key(&self, node: NodeId) -> Option<(u16, u32)> {
        let retained = self.nodes.iter().find(|entry| entry.node == node)?;
        Some((
            self.instances.get(retained.instance)?.owner,
            retained.record,
        ))
    }

    /// Returns the authored part name of a mounted node.
    pub fn part(&self, node: NodeId) -> Option<&str> {
        self.nodes
            .iter()
            .find(|retained| retained.node == node)?
            .part_name
            .as_deref()
    }

    /// Resolves a projected node property to its admitted public host write channel.
    pub fn node_write_binding(&self, node: NodeId, property: &str) -> Option<WriteBinding> {
        let node = self.nodes.iter().find(|retained| retained.node == node)?;
        let property = crate::schema::canonical_property(&node.tag, property);
        node.writebacks
            .iter()
            .find(|(name, _)| name == property)
            .and_then(|(_, channel)| self.resolve_channel(channel))
    }

    /// Borrows the latest value of a public `out` port after mount or frame evaluation.
    pub fn output(&self, port: u16) -> Option<&UiValue> {
        self.instances
            .first()?
            .values
            .get(self.bus.outputs.get(&port)?)
    }

    /// The next free coordinate for each of the twelve relocation pools.
    pub fn pool_watermark(&self) -> PoolRelocationBase {
        self.end
    }

    /// Returns the current relocation coordinates of an admitted Mod.
    pub fn mod_pool_base(&self, id: ModRuntimeId) -> Option<PoolRelocationBase> {
        self.mods
            .iter()
            .find(|layer| layer.id == id && layer.active)
            .map(|layer| layer.base)
    }

    /// Updates host-provided surface inputs for the next expression pass.
    pub fn set_surface_environment(&mut self, environment: SurfaceEnvironment) {
        self.environment = Some(environment);
    }

    #[cfg(feature = "source")]
    pub(crate) fn update_input_seats(
        &mut self,
        tree: &UiTree,
        presentation: (fret_core::SeatId, u64),
        roles: Vec<(SmolStr, fret_core::SeatId, u64)>,
    ) {
        let next_roles: Vec<(SmolStr, fret_core::SeatId)> = roles
            .iter()
            .map(|(name, seat, _)| (name.clone(), *seat))
            .collect();
        let next_role_gens: BTreeMap<SmolStr, u64> = roles
            .iter()
            .map(|(name, _, generation)| (name.clone(), *generation))
            .collect();
        if self.presentation_seat == presentation.0
            && self.presentation_seat_generation == presentation.1
            && self.input_roles == next_roles
            && self.role_generations == next_role_gens
        {
            return;
        }
        self.presentation_seat = presentation.0;
        self.presentation_seat_generation = presentation.1;
        self.input_roles = next_roles;
        self.role_generations = next_role_gens;
        self.seat_generations = std::iter::once(self.presentation_seat)
            .chain(self.input_roles.iter().map(|(_, seat)| *seat))
            .map(|seat| (seat, tree.input_seat_generation(seat)))
            .collect();
        self.focus_observations.clear();
    }

    /// Prepares the frame (`UiTree::begin_frame`), samples externally recorded Mod quotas, and
    /// updates retained bindings.
    ///
    /// Callers should not invoke `UiTree::begin_frame` separately before `flush` in the same frame,
    /// as doing so clears Mod quota diagnostics before `flush` runs.
    pub fn flush(&mut self, tree: &mut UiTree, store: &mut DataStore) -> Result<(), BundleError> {
        self.check_owner(tree, store)?;
        let prepared = self.prepare_structure(tree, store, None, self.environment, false)?;
        self.flush_admitted(tree, store, prepared.map(|prepared| *prepared))
    }

    pub(crate) fn flush_admitted(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        prepared: Option<PreparedReload>,
    ) -> Result<(), BundleError> {
        self.release_preview_paint(tree);
        store.sync_material_paint(tree);
        tree.begin_frame();
        let mut rolled_back = 0;
        for layer in &mut self.mods {
            if layer.active && tree.mod_runtime_state(layer.id) == Some(ModRuntimeState::RolledBack)
            {
                layer.active = false;
                rolled_back += 1;
            }
        }
        if rolled_back != 0 {
            self.compact_mods(rolled_back)?;
        }
        if let Some(prepared) = prepared {
            self.publish_reconciliation(prepared, tree, store)?;
            self.reap_row_exits(tree, store);
            return Ok(());
        }
        self.reap_row_exits(tree, store);
        self.refresh_values(tree, store)?;
        self.update_choreography(tree, store, false)?;
        self.publish_nodes(tree, store)?;
        self.refresh_portals(tree, store, false)?;
        self.observe_focus_requests(tree, store);
        self.publish_motion_faults(store);
        Ok(())
    }

    fn publish_motion_faults(&mut self, store: &mut DataStore) {
        for projection in self
            .nodes
            .iter_mut()
            .filter_map(|node| node.motion.as_mut())
        {
            for fault in projection.delay_faults.drain(..) {
                match fault {
                    motion::DelayFault::Range(_) => store.record_animation_delay_faults(1),
                    motion::DelayFault::ZeroDivisor => {
                        store.record_presentation_fault(crate::expr::EvalFault::ZeroDivisor)
                    }
                }
            }
        }
    }

    /// Admits a verified archive, preserving the App and earlier layers on failure.
    pub fn mount_mod(
        &mut self,
        archive: &ModArchive,
        tree: &mut UiTree,
        store: &mut DataStore,
    ) -> Result<ModMount, BundleError> {
        self.check_owner(tree, store)?;
        let bundle = archive.bundle();
        if bundle.header().role != BundleRole::Mod
            || self.package != Some(bundle.header().binding_hash)
        {
            return Err(LoadError::BindingOrVersionMismatch.into());
        }
        archive.enforce_profile(&self.profile)?;
        let declared = bundle.admission();
        check_mod_admission_and_semver(
            self.bundle.admission().pkg_semver,
            &self.usage,
            &declared,
            &StaticAdmissionSummary::default(),
            &self.profile,
        )?;
        let rom = Templates::read(bundle)?;
        let pools = Pools::read(bundle, &rom, &[], self.profile.allow_mod_hdr_headroom)?;
        let imports = pools.relocate_imports(&self.pools, bundle)?;
        let mut overrides = rom::overrides(bundle)?;
        let mut stale_parts = 0;
        for entry in &overrides {
            if let Some(&caps) = self.rom.caps.get(&entry.part) {
                if entry.caps & !caps != 0 {
                    return Err(mount_error(
                        "W602",
                        "host revoked required part capabilities",
                    ));
                }
            } else {
                stale_parts += 1;
            }
            style::validate_override(bundle, entry, &self.profile)?;
            motion::validate_mod(bundle, &rom, entry)?;
        }
        pools.verify_bindings(
            rom.owners
                .values()
                .chain(overrides.iter().map(|part| &part.owner))
                .flat_map(|owner| &owner.bindings),
            self.end,
            &imports,
        )?;
        let (derived, dynamic) =
            pools::derive_mod_minimum(bundle, &rom, &overrides, &self.profile)?;
        if stale_parts != 0 {
            overrides.retain(|entry| self.rom.caps.contains_key(&entry.part));
        }
        if overrides.is_empty() && pools.themes.is_empty() {
            return Ok(ModMount {
                id: None,
                stale_parts,
            });
        }
        let usage = check_mod_admission_and_semver(
            self.bundle.admission().pkg_semver,
            &self.usage,
            &declared,
            &derived,
            &self.profile,
        )?;
        let schema_count = self
            .schema_count
            .checked_add(pools.schema_count)
            .filter(|&n| n <= 254)
            .ok_or(QUOTA)?;
        let end = pools::advance(self.end, pools.counts)?;
        // The candidate's ROM views are private until this point. Publishing a single
        // layer and its watermark commits all pool coordinates together.
        let id = tree.register_mod_runtime(ModFrameUsage {
            resources: mod_usage(declared),
            blur_radius_dp: declared.max_blur_radius_dp,
        });
        self.mods.push(ModLayer {
            id,
            archive: archive.clone(),
            bundle: bundle.clone(),
            rom,
            counts: pools.counts,
            pools,
            imports,
            overrides,
            summary: declared,
            base: self.end,
            previous_usage: self.usage,
            previous_schema_count: self.schema_count,
            dynamic,
            active: true,
        });
        self.mod_frame_usage.push(ModFrameUsage::default());
        self.end = end;
        self.schema_count = schema_count;
        self.usage = usage;
        self.motion_generation = self.motion_generation.wrapping_add(1);
        Ok(ModMount {
            id: Some(id),
            stale_parts,
        })
    }

    /// Removes an active overlay. Resting App styles and prior overlays are resolved on flush.
    pub fn unmount_mod(
        &mut self,
        id: ModRuntimeId,
        tree: &mut UiTree,
    ) -> Result<bool, BundleError> {
        if self.tree != tree.id() {
            return Err(owner_error());
        }
        let Some(layer) = self
            .mods
            .iter_mut()
            .find(|layer| layer.id == id && layer.active)
        else {
            return Ok(false);
        };
        layer.active = false;
        tree.rollback_mod_runtime(id);
        self.compact_mods(1)?;
        Ok(true)
    }

    /// Removes the mounted subtree and its Mod ledger registrations.
    pub fn unmount(mut self, tree: &mut UiTree, store: &mut DataStore) -> Result<(), BundleError> {
        self.check_owner(tree, store)?;
        self.forget_choreography(store);
        self.deactivate_events(tree, store);
        for (node, config) in self.drag {
            crate::patch::configuration::DragConfig::default().apply(
                tree,
                node,
                &config,
                Arc::downgrade(&self.lifetime),
            );
        }
        for layer in self.mods {
            tree.rollback_mod_runtime(layer.id);
        }
        tree.remove_subtree(self.root)
            .then_some(())
            .ok_or_else(owner_error)
    }

    fn check_owner(&self, tree: &UiTree, store: &DataStore) -> Result<(), BundleError> {
        (self.tree == tree.id() && self.store == store.id() && tree.kind(self.root).is_some())
            .then_some(())
            .ok_or_else(owner_error)
    }

    fn compact_mods(&mut self, mut removed: usize) -> Result<(), BundleError> {
        self.motion_generation = self.motion_generation.wrapping_add(1);
        while self.mods.last().is_some_and(|layer| !layer.active) {
            let layer = self.mods.pop().ok_or(INVALID)?;
            self.end = layer.base;
            self.schema_count = layer.previous_schema_count;
            self.usage = layer.previous_usage;
            self.mod_frame_usage.pop();
            removed -= 1;
        }
        if removed == 0 {
            return Ok(());
        }
        self.mods.retain(|layer| layer.active);
        self.mod_frame_usage.truncate(self.mods.len());
        self.end = self.pools.counts;
        self.schema_count = self.pools.schema_count;
        self.usage = StaticAdmissionSummary::default();
        for layer in &mut self.mods {
            layer.base = self.end;
            layer.previous_usage = self.usage;
            layer.previous_schema_count = self.schema_count;
            self.end = pools::advance(self.end, layer.counts)?;
            self.schema_count += layer.pools.schema_count;
            self.usage = check_mod_admission_and_semver(
                self.bundle.admission().pkg_semver,
                &self.usage,
                &layer.summary,
                &StaticAdmissionSummary::default(),
                &self.profile,
            )?;
        }
        Ok(())
    }
}

fn adapter_revision(snapshot: &VirtualAdapterSnapshot) -> VirtualRevision {
    VirtualRevision {
        generation: snapshot.generation(),
        revision: snapshot.revision(),
    }
}

fn mod_usage(declared: StaticAdmissionSummary) -> ModRuntimeUsage {
    ModRuntimeUsage {
        offscreen_layers: u32::from(declared.offscreen_layers),
        dynamic_ink_slots: u32::from(declared.dynamic_ink_slots),
        dynamic_gradient_slots: u32::from(declared.dynamic_gradient_slots),
        dynamic_clamp_calc_slots: u32::from(declared.dynamic_clamp_calc_slots),
        total_anim_tracks: u32::from(declared.concurrent_anim_tracks),
        font_atlas_bytes: u64::from(declared.font_atlas_bytes),
        texture_atlas_bytes: u64::from(declared.texture_atlas_bytes),
    }
}

fn mount_error(code: &'static str, message: &'static str) -> BundleError {
    BundleError::Mount { code, message }
}
fn owner_error() -> BundleError {
    mount_error("E609", "mount belongs to a different tree or store")
}
fn tree_error(_: fret_core::TreeError) -> BundleError {
    mount_error("E310", "retained tree rejected the operation")
}
