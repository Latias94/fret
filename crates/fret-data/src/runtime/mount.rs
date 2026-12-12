//! Retained App mounting and frame-boundary Mod publication.

mod anatomy;
mod build;
pub(crate) mod choreography;
mod controls;
mod dirty;
pub(crate) mod events;
mod inspection;
mod keyboard;
mod localize;
mod material;
mod motion;
mod overlay;
mod paint;
mod pools;
mod portal_binding;
mod ports;
mod presentation_reload;
mod queries;
mod reload;
mod rom;
#[cfg(feature = "source")]
pub(crate) mod row_pool;
mod style;
mod typography;
mod virtual_window;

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
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;
use smol_str::SmolStr;

use crate::patch::{GpuAdmissionBudget, VirtualAdapterSnapshot, VirtualAdapters, VirtualRevision};
use crate::sandbox::{
    Sandbox, SandboxLimit, SandboxPolicy, ValidationKind, bundle_gpu_bounds, issue,
};
use crate::{
    DataStore, PathId, PathPrivacy, SurfaceEnvironment, UiValue,
    store::{DroppedMounts, MountToken, StoreId, next_id},
};
use crate::{MountId, PathOrigin, SourceSpan};

use super::{BundleError, FretBundle, ModArchive, vm};
pub use material::BundleMaterialBinding;
use pools::Pools;
pub(crate) use reload::BundleReconcile;
pub(crate) use reload::PreparedReload;
#[cfg(feature = "source")]
pub(crate) use reload::{BundleCandidate, PreparedBundleUpdate};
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
    /// Hashes of inherited lexical themes, in ascending order of precedence.
    #[doc(hidden)]
    pub inherited_row_themes: &'a [u64],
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
    /// Decoded vector icons, keyed by verified `AssetRef<Icon>` digest.
    pub icons: &'a [([u8; 16], fret_render::Icon)],
    /// Host fallback cursor icons, keyed by verified `AssetRef<Cursor>` digest.
    pub cursors: &'a [([u8; 16], fret_core::CursorIcon)],
    /// Host material bindings matched against the App's reflected layouts by name.
    pub materials: &'a [BundleMaterialBinding],
    /// Host snapshots for declared `@virtual` adapters, indexed by extern name.
    pub virtual_adapters: Option<&'a VirtualAdapters>,
    /// Host resource and signature policy for Mods attached to this App.
    pub profile: MountProfile,
    /// Capability and resource policy for a restricted App mount.
    pub sandbox: Option<&'a SandboxPolicy>,
    /// Namespace admitted by the sandbox policy for this App mount.
    pub namespace: Option<&'a MountId>,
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
            ValueKind::Vec2 => vm::vector_width(&self.bundle, ty) == Some(2),
            ValueKind::Vec3 => vm::vector_width(&self.bundle, ty) == Some(3),
            ValueKind::Vec4 => vm::vector_width(&self.bundle, ty) == Some(4),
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
    action_keys: BTreeMap<SmolStr, ActionId>,
    action_prompts: FxHashMap<ActionId, SmolStr>,
    marker_actions: BTreeMap<u64, ActionId>,
    ports: Vec<EntryPortDesc>,
    controls: Vec<ControlWrapDesc>,
    materials: Vec<MaterialParamLayout>,
    material_bindings: BTreeMap<SmolStr, BundleMaterialBinding>,
    outputs: BTreeMap<u16, u16>,
}

struct BundleGpuLease {
    token: MountToken,
    dropped: std::sync::Weak<DroppedMounts>,
}

impl BundleGpuLease {
    fn new(store: &mut DataStore, tree: &UiTree) -> Result<Self, BundleError> {
        let token = MountToken(next_id());
        let namespace = MountId(smol_str::format_smolstr!("bundle-gpu.{}", token.0));
        let dropped = store
            .register_mount(tree.id(), token, &namespace)
            .ok_or(INVALID)?;
        Ok(Self { token, dropped })
    }
}

impl Drop for BundleGpuLease {
    fn drop(&mut self) {
        if let Some(dropped) = self.dropped.upgrade() {
            dropped.push(self.token, std::iter::empty());
        }
    }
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
        options: (BundleMountOptions<'_>, Option<&Sandbox>),
        record_fields: &Arc<BTreeMap<u16, Vec<SmolStr>>>,
        previous: Option<&Self>,
    ) -> Result<Self, BundleError> {
        let (bundle, rom) = image;
        let (opts, sandbox) = options;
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
            if let Some((path, name)) = explicitly_bound {
                let is_secret = descriptor.flags
                    & (EXTERN_FLAG_IS_OUTER_SECRET | EXTERN_FLAG_CONTAINS_SECRET)
                    != 0;
                let read_only = descriptor.flags & EXTERN_FLAG_READONLY != 0;
                if let Some(sandbox) = sandbox {
                    let span = SourceSpan::default();
                    sandbox
                        .access(store, name, PathOrigin::Host, !read_only, span)
                        .map_err(BundleError::Sandbox)?;
                    if is_secret {
                        return Err(BundleError::Sandbox(issue(
                            ValidationKind::ReadPath,
                            span,
                            "restricted App cannot bind a secret extern",
                        )));
                    }
                    if let Some(value) = store.public_value(path) {
                        sandbox.check_value(value).map_err(BundleError::Sandbox)?;
                    }
                }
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
                    read_only,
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
                    return Err(BundleError::ExternConflict(name.into()));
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
                let qualified = match sandbox {
                    Some(sandbox) => sandbox
                        .action(name, SourceSpan::default())
                        .map_err(BundleError::Sandbox)?,
                    None => SmolStr::new(*name),
                };
                let id = store.action_interner_mut().intern(&qualified);
                bound.actions.insert(desc.action_id, id);
                bound.action_keys.insert(SmolStr::new(*name), id);
                if let Some(prompt) = sandbox.and_then(|sandbox| sandbox.confirmation(&qualified)) {
                    bound.action_prompts.insert(id, prompt.into());
                }
                if desc.payload_byte_size == 0 {
                    bound.marker_actions.insert(hash, id);
                }
            }
        }
        if !bound.action_prompts.is_empty() {
            bound.check_direct_actions(bundle, rom)?;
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

    fn check_direct_actions(
        &self,
        bundle: &FretBundle,
        rom: &Templates,
    ) -> Result<(), BundleError> {
        let needs_confirmation = |key: &str| {
            self.action_keys
                .get(key)
                .is_some_and(|id| self.action_prompts.contains_key(id))
        };
        let denied = || {
            BundleError::Sandbox(issue(
                ValidationKind::Action,
                SourceSpan::default(),
                "a shortcut or motion marker cannot emit an action requiring confirmation",
            ))
        };
        for owner in rom.owners.values() {
            for frame in &owner.frames {
                for (_, record) in owner.children(frame.record) {
                    if record.tag == rom::EMIT
                        && bundle.string(record.symbol).is_some_and(needs_confirmation)
                    {
                        return Err(denied());
                    }
                }
            }
            if owner
                .records
                .first()
                .is_some_and(|record| record.tag == rom::KEYMAP)
            {
                for binding in owner
                    .bindings
                    .iter()
                    .filter(|binding| bundle.string(binding.name) == Some("action"))
                {
                    let key = rom::literal(bundle, binding.dag).and_then(|constant| {
                        let super::bundle::ConstantValue::String(text) = constant.value else {
                            return None;
                        };
                        let start = text.byte_offset();
                        str::from_utf8(
                            bundle
                                .text_bytes()
                                .get(start..start.checked_add(text.len as usize)?)?,
                        )
                        .ok()
                    });
                    if key.is_none_or(needs_confirmation) {
                        return Err(denied());
                    }
                }
            }
        }
        Ok(())
    }
}

fn verify_sandbox_image(
    bundle: &FretBundle,
    rom: &Templates,
    options: BundleMountOptions<'_>,
    sandbox: &Sandbox,
) -> Result<(), BundleError> {
    use fret_loader::SectionKind;

    let check = |limit, count| {
        sandbox
            .check_limit(limit, count)
            .map_err(BundleError::Sandbox)
    };
    let count = |kind| {
        bundle
            .section_entry(kind)
            .map_or(0, |entry| entry.elem_count)
    };
    for index in 0..count(SectionKind::StringAndSymPool) {
        let text = bundle.string(index).ok_or(INVALID)?;
        check(SandboxLimit::StringBytes, text.len())?;
    }
    for id in 0..bundle.asset_count() {
        let path = bundle
            .string(bundle.asset(id).ok_or(INVALID)?.path_id)
            .ok_or(INVALID)?;
        sandbox
            .policy
            .check_asset(path, SourceSpan::default())
            .map_err(BundleError::Sandbox)?;
    }
    for (_, value) in options.parameters {
        sandbox.check_value(value).map_err(BundleError::Sandbox)?;
    }
    let bindings = count(SectionKind::FlatExprDag);
    check(SandboxLimit::Bindings, bindings as usize)?;
    for id in 0..bindings {
        check(
            SandboxLimit::ExprOps,
            bundle.dag(id).ok_or(INVALID)?.reg_types.len(),
        )?;
    }
    let mut nodes = 0;
    let mut computed = 0;
    let mut styles = 0;
    let mut stops = 0;
    for owner in rom.owners.values() {
        for (index, record) in owner.records.iter().enumerate() {
            match record.tag {
                rom::NODE if record.flags & rom::NODE_COMPONENT == 0 => {
                    nodes += 1;
                    check(SandboxLimit::Nodes, nodes)?;
                    let tag = bundle.string(record.symbol).ok_or(INVALID)?;
                    sandbox
                        .check_bundle_tag(options.tags, tag)
                        .map_err(BundleError::Sandbox)?;
                }
                rom::COMPUTED => {
                    computed += 1;
                    check(SandboxLimit::Computed, computed)?;
                }
                rom::SKIN | rom::WHEN => {
                    styles += 1;
                    check(SandboxLimit::StyleRules, styles)?;
                    check(SandboxLimit::RulesPerBucket, styles)?;
                }
                rom::FRAME => {
                    stops += 1;
                    check(SandboxLimit::Keyframes, stops)?;
                }
                rom::ON => {
                    let body = owner.records.get(index + 1..record.end).ok_or(INVALID)?;
                    check(
                        SandboxLimit::EventOps,
                        body.iter()
                            .filter(|step| {
                                matches!(
                                    step.tag,
                                    rom::SET | rom::EMIT | rom::IF_HANDLER | rom::MATCH_HANDLER
                                )
                            })
                            .count(),
                    )?;
                }
                _ => {}
            }
        }
        if owner.records.iter().any(|record| {
            record.tag == rom::DIRECTIVE_ATTACHMENT
                && bundle.string(record.symbol) == Some("material")
        }) || owner
            .bindings
            .iter()
            .any(|binding| bundle.string(binding.name) == Some("material"))
        {
            sandbox
                .policy
                .allowed_tags
                .require_material(SourceSpan::default())
                .map_err(BundleError::Sandbox)?;
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Default)]
struct BundleEffects {
    isolation: bool,
    fade: bool,
    paint: bool,
    polygon: bool,
    rounded: bool,
    overlay: bool,
    drag: bool,
    skin: bool,
    motion: bool,
    blur: f32,
}

impl BundleEffects {
    fn consider(&mut self, bundle: &FretBundle, binding: Binding) -> Result<(), BundleError> {
        use super::bundle::ConstantValue::Bits;
        use fret_loader::*;

        let constant = || {
            let constant = rom::literal(bundle, binding.dag)?;
            let Bits(bits) = constant.value else {
                return None;
            };
            Some((constant.ty, bits))
        };
        let may_enable =
            |off: &str| constant().is_none_or(|(_, bits)| bits != blake3_64(off.as_bytes()));
        let name = bundle.string(binding.name).ok_or(INVALID)?;
        match name {
            "isolation" => self.isolation |= may_enable("auto"),
            "blend_mode" => self.isolation |= may_enable("normal"),
            "opacity" => {
                self.fade |= constant()
                    .is_none_or(|(ty, bits)| ty != TY_NUMBER_ID || f64::from_bits(bits) < 1.0)
            }
            "bg" | "bg_image" | "outline" | "box_shadow" | "border_color" | "@material:" => {
                self.paint = true
            }
            "clip_path" => self.polygon |= constant().is_none_or(|(ty, _)| ty != TY_NULL_LITERAL),
            "radius"
            | "radius_top_start"
            | "radius_top_end"
            | "radius_bottom_end"
            | "radius_bottom_start" => {
                self.rounded |=
                    constant().is_none_or(|(_, bits)| f32::from_bits(bits as u32) > 0.0);
            }
            "layer" | "@portal:to" => self.overlay = true,
            "drag_preview" => self.drag = true,
            "skin" => self.skin = true,
            "@animation:track" | "@transition:prop" => self.motion = true,
            "backdrop_blur" => {
                let radius = match constant() {
                    Some((TY_NULL_LITERAL, _)) => 0.0,
                    Some((TY_LENGTH_ID, bits)) if (bits >> 32) as u32 == LEN_TAG_PX => {
                        f32::from_bits(bits as u32)
                    }
                    _ => return Err(BundleError::Sandbox(bundle_gpu_bounds())),
                };
                self.blur = self.blur.max(radius);
            }
            _ => {}
        }
        Ok(())
    }

    fn combine(&mut self, other: Self) {
        let Self {
            isolation,
            fade,
            paint,
            polygon,
            rounded,
            overlay,
            drag,
            skin,
            motion,
            blur,
        } = other;
        self.isolation |= isolation;
        self.fade |= fade;
        self.paint |= paint;
        self.polygon |= polygon;
        self.rounded |= rounded;
        self.overlay |= overlay;
        self.drag |= drag;
        self.skin |= skin;
        self.motion |= motion;
        self.blur = self.blur.max(blur);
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
    record: u32,
    tag: SmolStr,
    wrapped_symbol: Option<u32>,
    part_name: Option<SmolStr>,
    self_part: Option<SmolStr>,
    input_role: Option<SmolStr>,
    host_slot: Option<SmolStr>,
    host_container: bool,
    positional: bool,
    keyed_row: bool,
    structural_branch: bool,
    defaults: std::sync::Arc<NodeDefaults>,
    writebacks: NodeWritebacks,
    instance: usize,
    parent: Option<usize>,
    theme_parent: Option<usize>,
    props: Vec<Property>,
    features: dirty::Features,
    visual_sources: Vec<style::VisualSource>,
    gates: SmallVec<[Guard; 2]>,
    theme_scope: Option<ThemeScopeId>,
    themes: SmallVec<[u64; 4]>,
    theme_context: u16,
    parts: SmallVec<[(u64, u64); 1]>,
    portal_host: bool,
    secret: bool,
    visible: bool,
    exiting: bool,
    transform: bool,
    gradient: bool,
    material: bool,
    text_reveal_mask: u8,
    media_mask: u8,
    authored_pseudo_mask: fret_core::PseudoState,
    authored_display: Option<fret_core::layout::DisplayMode>,
    projected_text_hash: Option<u64>,
    motion: Option<Box<motion::Projection>>,
    host_slot_style: Option<Box<NodeStyle>>,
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
    handles: FxHashMap<SmolStr, NodeId>,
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
    pools: Arc<Pools>,
    root: NodeId,
    tree: TreeId,
    store: StoreId,
    lifetime: Arc<()>,
    bus: HostBus,
    nodes: Vec<Retained>,
    drag: BTreeMap<NodeId, crate::patch::configuration::DragConfig>,
    row_exits: Vec<reload::RowExit>,
    exit_removals: Vec<NodeId>,
    closing_layers: SmallVec<[NodeId; 4]>,
    frozen_bindings: FxHashSet<NodeId>,
    capture_properties: bool,
    properties: FxHashMap<NodeId, Vec<inspection::PropertySample>>,
    property_scratch: Vec<inspection::PropertySample>,
    computed_styles: style::ComputedStyles,
    scroll_reveals: BTreeMap<NodeId, overlay::ScrollReveal>,
    control_properties: FxHashMap<NodeId, Vec<inspection::ControlProperty>>,
    preview_properties: BTreeMap<NodeId, Vec<inspection::PropertySample>>,
    preview_paint: Vec<fret_core::MotionSampleLease>,
    inspected_node: Option<fret_core::OccupantId>,
    pseudo_previews: BTreeMap<NodeId, (fret_core::OccupantId, fret_core::PseudoState)>,
    control_changes: controls::ControlChanges,
    invalidation: Option<dirty::Invalidation>,
    presentation_sites: presentation_reload::Sites,
    focus_sites: Vec<u32>,
    last_flush_nodes: usize,
    motion_faults: [usize; 2],
    pub(crate) changed_properties: FxHashSet<NodeId>,
    pub(crate) reset_sessions: BTreeSet<NodeId>,
    pub(crate) changed_parts: BTreeSet<NodeId>,
    instances: Vec<Instance>,
    port_schedule: ports::Schedule,
    event_sites: Vec<events::Site>,
    event_scope: Option<events::Scope>,
    #[cfg(feature = "source")]
    binding_mount: Option<MountToken>,
    structural_reads: BTreeSet<WriteTarget>,
    structural_paths: BTreeSet<PathId>,
    has_structure: bool,
    branches: Vec<build::Branch>,
    dormant_children: FxHashSet<u64>,
    branch_probe: ports::BranchProbe,
    loop_reads: BTreeSet<WriteTarget>,
    loop_revisions: BTreeMap<PathId, Option<u64>>,
    has_structural_loops: bool,
    structure_environment: Option<SurfaceEnvironment>,
    structure_direction: fret_core::Direction,
    #[cfg(feature = "source")]
    row_projection: Option<row_pool::RowProjection>,
    virtual_adapters: VirtualAdapters,
    virtual_sources: Arc<BTreeMap<u16, build::VirtualSource>>,
    virtual_revisions: BTreeMap<SmolStr, Option<VirtualRevision>>,
    virtual_windows: BTreeMap<SmolStr, SmallVec<[build::VirtualWindow; 1]>>,
    virtual_placements: FxHashMap<NodeId, virtual_window::Placement>,
    virtual_scrolls: FxHashMap<NodeId, [f32; 2]>,
    structural_virtual_rows: BTreeSet<usize>,
    #[cfg(feature = "source")]
    virtual_budgets: BTreeMap<usize, BTreeMap<SmolStr, crate::patch::WindowBudget>>,
    #[cfg(feature = "source")]
    virtual_row_roots: BTreeMap<usize, build::VirtualRowRoot>,
    structure_generation: u64,
    entry: EntryInputs,
    inherited_row_themes: SmallVec<[u64; 4]>,
    globals: BTreeMap<u16, UiValue>,
    record_fields: Arc<BTreeMap<u16, Vec<SmolStr>>>,
    tags: Vec<crate::patch::TagSpec>,
    profile: MountProfile,
    sandbox: Option<Sandbox>,
    sandbox_surface: Option<NodeId>,
    sandbox_gpu: GpuAdmissionBudget,
    sandbox_retained_gpu: GpuAdmissionBudget,
    sandbox_gpu_lease: Option<BundleGpuLease>,
    environment: Option<SurfaceEnvironment>,
    input_roles: Vec<(SmolStr, fret_core::SeatId)>,
    role_generations: BTreeMap<SmolStr, u64>,
    presentation_seat: fret_core::SeatId,
    presentation_seat_generation: u64,
    seat_generations: BTreeMap<fret_core::SeatId, u64>,
    focus_observations: BTreeMap<NodeId, UiValue>,
    decorator_sites: Vec<usize>,
    decorators: Vec<crate::patch::DecoratorAttachment>,
    portal_sites: Vec<usize>,
    portal_bindings: BTreeMap<NodeId, portal_binding::PortalBinding>,
    queries: queries::Queries,
    textures: BTreeMap<[u8; 16], fret_render::TextureId>,
    icons: BTreeMap<[u8; 16], fret_render::Icon>,
    cursors: BTreeMap<[u8; 16], fret_core::CursorIcon>,
    node_cursors: BTreeMap<NodeId, [u8; 16]>,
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
    fn check_app_header(&self, options: BundleMountOptions<'_>) -> Result<(), BundleError> {
        let header = self.header();
        if header.role != BundleRole::App
            || options
                .host_schema_hash
                .is_some_and(|hash| hash != header.binding_hash)
        {
            return Err(LoadError::BindingOrVersionMismatch.into());
        }
        Ok(())
    }

    #[cfg(feature = "source")]
    pub(crate) fn source_entries(&self) -> Result<Vec<(SmolStr, u16)>, BundleError> {
        Ok(Templates::read(self)?.entries.into_iter().collect())
    }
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
        self.mount_on_surface(entry, tree, store, options, None)
    }

    pub(crate) fn mount_on_surface(
        &self,
        entry: &str,
        tree: &mut UiTree,
        store: &mut DataStore,
        options: BundleMountOptions<'_>,
        surface: Option<NodeId>,
    ) -> Result<MountedBundle, BundleError> {
        if options.sandbox.is_some() {
            return tree.defer_observer_invalidations(|tree| {
                self.mount_on_surface_impl(entry, tree, store, options, surface)
            });
        }
        self.mount_on_surface_impl(entry, tree, store, options, surface)
    }

    fn mount_on_surface_impl(
        &self,
        entry: &str,
        tree: &mut UiTree,
        store: &mut DataStore,
        options: BundleMountOptions<'_>,
        surface: Option<NodeId>,
    ) -> Result<MountedBundle, BundleError> {
        store.reap_dropped_mounts();
        let checkpoint = store.action_interner().checkpoint();
        let mut mount = self.mount_candidate(entry, tree, store, options, None)?;
        mount.sandbox_surface = surface;
        let surface = mount.sandbox_presentation_surface(tree);
        let events = (|| {
            mount.prepare_sandbox_gpu(None, tree, store, surface, GpuAdmissionBudget::default())?;
            let events = mount.prepare_events(tree, store)?;
            mount.update_choreography(tree, store, None)?;
            Ok(events)
        })();
        let events = match events {
            Ok(events) => events,
            Err(error) => {
                mount.forget_choreography(store);
                mount.remove_sandbox_gpu_lease(store);
                let _ = tree.remove_subtree(mount.root);
                store.action_interner_mut().rollback(checkpoint);
                return Err(error);
            }
        };
        mount.activate_events(tree, store, events, None, false, None);
        mount.publish_sandbox_gpu(None, store, surface);
        mount.bind_structure_reads(store);
        mount.bind_invalidation(tree, store);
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
        previous: Option<(&MountedBundle, BundleReconcile<'_>)>,
    ) -> Result<MountedBundle, BundleError> {
        self.mount_candidate_with_state(
            entry,
            (tree, store),
            options,
            previous,
            #[cfg(feature = "source")]
            None,
        )
    }

    fn mount_candidate_with_state(
        &self,
        entry: &str,
        (tree, store): (&mut UiTree, &mut DataStore),
        options: BundleMountOptions<'_>,
        prior: Option<(&MountedBundle, BundleReconcile<'_>)>,
        #[cfg(feature = "source")] row_seed: Option<&mut row_pool::RowSeed<'_>>,
    ) -> Result<MountedBundle, BundleError> {
        self.check_app_header(options)?;
        let previous = prior.map(|(mount, _)| mount);
        let sandbox = Sandbox::for_bundle(
            previous.and_then(|mount| mount.sandbox.as_ref()),
            options.sandbox,
            options.namespace,
        )
        .map_err(BundleError::Sandbox)?;
        let same_image = previous.filter(|mount| self.same_image(&mount.bundle));
        let rom = if let Some(prior) = same_image {
            Arc::clone(&prior.rom)
        } else {
            Arc::new(Templates::read(self)?)
        };
        let id = rom
            .entries
            .get(entry)
            .copied()
            .or_else(|| {
                rom.owners
                    .values()
                    .find(|owner| {
                        owner
                            .records
                            .first()
                            .is_some_and(|record| record.tag == rom::COMPONENT)
                            && self.string(owner.name) == Some(entry)
                    })
                    .map(|owner| owner.id)
            })
            .ok_or_else(|| mount_error("E408", "entry component is missing"))?;
        if let Some(sandbox) = &sandbox {
            verify_sandbox_image(self, &rom, options, sandbox)?;
        }
        let base = PoolRelocationBase::default();
        let pools = if let Some(prior) = same_image.filter(|prior| {
            prior
                .entry
                .schema_names
                .iter()
                .map(SmolStr::as_str)
                .eq(options.schema_names.iter().copied())
        }) {
            Arc::clone(&prior.pools)
        } else {
            let pools = Pools::read(self, &rom, options.schema_names, true)?;
            pools.verify_bindings(
                rom.owners.values().flat_map(|owner| &owner.bindings),
                base,
                &BTreeMap::new(),
            )?;
            Arc::new(pools)
        };
        let end = pools::advance(base, pools.counts)?;
        let schema_count = pools.schema_count;
        let owner = rom.owners.get(&id).ok_or(INVALID)?;
        let virtual_sources = if let Some(prior) = same_image {
            Arc::clone(&prior.virtual_sources)
        } else {
            Arc::new(build::virtual_sources(self, &rom)?)
        };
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
            (options, sandbox.as_ref()),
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
            rom,
            pools,
            root,
            tree: tree.id(),
            store: store.id(),
            lifetime: Arc::new(()),
            bus,
            nodes: Vec::new(),
            drag: BTreeMap::new(),
            row_exits: Vec::new(),
            exit_removals: Vec::new(),
            closing_layers: SmallVec::new(),
            frozen_bindings: FxHashSet::default(),
            capture_properties: options.capture_properties,
            properties: FxHashMap::default(),
            property_scratch: Vec::new(),
            computed_styles: Default::default(),
            scroll_reveals: BTreeMap::new(),
            control_properties: FxHashMap::default(),
            preview_properties: BTreeMap::new(),
            preview_paint: Vec::new(),
            inspected_node: None,
            pseudo_previews: BTreeMap::new(),
            control_changes: controls::ControlChanges::default(),
            invalidation: None,
            presentation_sites: Default::default(),
            focus_sites: Vec::new(),
            last_flush_nodes: 0,
            motion_faults: [0; 2],
            changed_properties: FxHashSet::default(),
            reset_sessions: BTreeSet::new(),
            changed_parts: BTreeSet::new(),
            instances: Vec::new(),
            port_schedule: ports::Schedule::default(),
            event_sites: Vec::new(),
            event_scope: None,
            #[cfg(feature = "source")]
            binding_mount: None,
            structural_reads: BTreeSet::new(),
            structural_paths: BTreeSet::new(),
            has_structure: false,
            branches: Vec::new(),
            dormant_children: prior.map_or_else(FxHashSet::default, |(mount, options)| {
                options.dormant_children.cloned().unwrap_or_else(|| {
                    if options.replacement || options.reset {
                        FxHashSet::default()
                    } else {
                        mount.dormant_children.clone()
                    }
                })
            }),
            branch_probe: ports::BranchProbe::default(),
            loop_reads: BTreeSet::new(),
            loop_revisions: BTreeMap::new(),
            has_structural_loops: false,
            structure_environment: options.environment,
            structure_direction: tree.root_direction(),
            #[cfg(feature = "source")]
            row_projection: None,
            virtual_adapters: options.virtual_adapters.cloned().unwrap_or_default(),
            virtual_revisions: virtual_sources
                .values()
                .map(|source| {
                    let revision = options
                        .virtual_adapters
                        .and_then(|adapters| adapters.get(&source.name))
                        .map(adapter_revision);
                    (source.name.clone(), revision)
                })
                .collect(),
            virtual_sources,
            virtual_windows: BTreeMap::new(),
            virtual_placements: FxHashMap::default(),
            virtual_scrolls: FxHashMap::default(),
            structural_virtual_rows: BTreeSet::new(),
            #[cfg(feature = "source")]
            virtual_budgets: BTreeMap::new(),
            #[cfg(feature = "source")]
            virtual_row_roots: BTreeMap::new(),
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
            inherited_row_themes: SmallVec::from_slice(options.inherited_row_themes),
            globals: BTreeMap::new(),
            record_fields,
            tags: options.tags.to_vec(),
            profile: options.profile,
            sandbox,
            sandbox_surface: None,
            sandbox_gpu: GpuAdmissionBudget::default(),
            sandbox_retained_gpu: GpuAdmissionBudget::default(),
            sandbox_gpu_lease: None,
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
            decorator_sites: Vec::new(),
            decorators: Vec::new(),
            portal_sites: Vec::new(),
            portal_bindings: BTreeMap::new(),
            queries: queries::Queries::with_settled_extents(
                prior
                    .and_then(|(_, reconcile)| reconcile.settled_extents)
                    .cloned()
                    .unwrap_or_default(),
            ),
            package: options
                .package
                .map(|name| blake3_128_domain(DOMAIN_PKGID, name.as_bytes(), &[])),
            textures: options.textures.iter().copied().collect(),
            icons: options
                .icons
                .iter()
                .map(|(digest, icon)| (*digest, icon.clone()))
                .collect(),
            cursors: options.cursors.iter().copied().collect(),
            node_cursors: BTreeMap::new(),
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
            if let Some(parent) = options.parent.filter(|_| mounted.sandbox.is_none()) {
                tree.append_child(parent, root).map_err(tree_error)?;
            }
            mounted.instantiate(
                (tree, store),
                id,
                options.parameters,
                options.input_roles,
                prior.and_then(|(mount, options)| {
                    (!options.reset).then_some((mount, options.retained_output, options.edit_pins))
                }),
                #[cfg(feature = "source")]
                row_seed,
            )?;
            if previous.is_none() {
                mounted.check_sandbox_expansion()?;
                mounted.sandbox_gpu = mounted.preflight_sandbox_gpu()?;
                mounted.check_sandbox_surface(tree, options.parent, options.environment)?;
                mounted.install_sandbox_scope(tree)?;
            }
            if let Some(parent) = options.parent.filter(|_| mounted.sandbox.is_some()) {
                tree.append_child(parent, root).map_err(tree_error)?;
            }
            mounted.install_shortcuts(tree, store)?;
            mounted.refresh(tree, store)?;
            mounted.refresh_virtual_geometry(tree, store)?;
            mounted.link_choreography(tree, store)?;
            mounted.install_layout_scopes(tree, store, previous)?;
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
    pub(super) fn check_sandbox_limit(
        &self,
        limit: SandboxLimit,
        count: usize,
    ) -> Result<(), BundleError> {
        self.sandbox.as_ref().map_or(Ok(()), |sandbox| {
            sandbox
                .check_limit(limit, count)
                .map_err(BundleError::Sandbox)
        })
    }

    fn check_sandbox_expansion(&self) -> Result<(), BundleError> {
        let Some(sandbox) = &self.sandbox else {
            return Ok(());
        };
        self.check_sandbox_limit(SandboxLimit::Nodes, self.nodes.len())?;
        let mut subscribers = BTreeMap::<_, usize>::new();
        let mut depths = Vec::with_capacity(self.nodes.len());
        for node in &self.nodes {
            sandbox
                .check_bundle_tag(&self.tags, &node.tag)
                .map_err(BundleError::Sandbox)?;
            let depth = node
                .parent
                .and_then(|parent| depths.get(parent))
                .copied()
                .unwrap_or(0)
                + 1;
            self.check_sandbox_limit(SandboxLimit::Depth, depth)?;
            depths.push(depth);
            if !node.visual_sources.is_empty() {
                let mut directives = BTreeSet::new();
                for prop in &node.props {
                    if self.bundle.string(prop.binding.name) != Some("@visual_from:")
                        || !directives.insert(prop.directive)
                    {
                        continue;
                    }
                    if let Some(super::bundle::Constant {
                        value: super::bundle::ConstantValue::Bits(target),
                        ..
                    }) = rom::literal(&self.bundle, prop.binding.dag)
                        && let Some(source) = self.scoped_handle(prop.instance, target)
                    {
                        let count = subscribers.entry(source).or_default();
                        *count += 1;
                        self.check_sandbox_limit(SandboxLimit::VisualSubscribers, *count)?;
                    }
                }
            }
        }
        Ok(())
    }

    fn preflight_sandbox_gpu(&self) -> Result<GpuAdmissionBudget, BundleError> {
        let Some(sandbox) = &self.sandbox else {
            return Ok(GpuAdmissionBudget::default());
        };
        let mut skin = BundleEffects::default();
        for entry in self.rom.skins.values() {
            if let Some(owner) = self.rom.owners.get(&entry.owner) {
                for &binding in &owner.bindings {
                    skin.consider(&self.bundle, binding)?;
                }
            }
        }
        let animated_fade = self.rom.owners.values().any(|owner| {
            owner.frames.iter().any(|frame| {
                owner.children(frame.record).any(|(_, record)| {
                    record.tag == rom::PROPERTY
                        && self.bundle.string(record.symbol) == Some("opacity")
                })
            })
        });
        let mut budget = GpuAdmissionBudget::default();
        let mut branches = vec![false; self.nodes.len()];
        for node in &self.nodes {
            if let Some(parent) = node.parent.and_then(|parent| branches.get_mut(parent)) {
                *parent = true;
            }
        }
        let mut drag = false;
        let mut blur = 0.0_f32;
        let mut overlays = 0;
        for (index, node) in self.nodes.iter().enumerate() {
            let mut effects = BundleEffects::default();
            for prop in &node.props {
                effects.consider(&self.bundle, prop.binding)?;
            }
            for caller in self.caller_styles.get(&index).into_iter().flatten() {
                let owner = self
                    .instances
                    .get(caller.instance)
                    .and_then(|instance| self.rom.owners.get(&instance.owner))
                    .ok_or(INVALID)?;
                let end = owner.records.get(caller.record).ok_or(INVALID)?.end;
                let records = owner.records.get(caller.record..end).ok_or(INVALID)?;
                for binding in records.iter().flat_map(|record| owner.refs(record)) {
                    effects.consider(&self.bundle, binding)?;
                }
            }
            if effects.skin {
                effects.combine(skin);
            }
            let faded = effects.fade || effects.motion && animated_fade;
            let branch = branches[index];
            let content = !matches!(node.defaults.kind, NodeKind::Box);
            let overlapping = branch || content && effects.paint || effects.blur > 0.0;
            budget.isolated_layers += u64::from(effects.isolation || faded && overlapping);
            budget.clip_paths += u64::from(effects.polygon) + u64::from(effects.rounded);
            budget.backdrop_blurs +=
                u64::from(effects.blur > 0.0) * (1 + u64::from(effects.overlay));
            blur = blur.max(effects.blur);
            drag |= effects.drag;
            overlays += usize::from(effects.overlay);
        }
        self.check_sandbox_limit(SandboxLimit::Overlays, overlays)?;
        budget.nesting_depth = budget.isolated_layers;
        sandbox
            .bound_bundle_gpu(budget, blur, drag)
            .map_err(BundleError::Sandbox)
    }

    pub(crate) fn sandbox_gpu_budget(&self) -> GpuAdmissionBudget {
        self.sandbox_gpu
            .combine(self.sandbox_retained_gpu, SourceSpan::default())
            .unwrap_or(GpuAdmissionBudget {
                isolated_layers: u64::MAX,
                nesting_depth: u64::MAX,
                backdrop_blurs: u64::MAX,
                blur_radius: u64::MAX,
                clip_paths: u64::MAX,
                offscreen_samples: u64::MAX,
            })
    }

    pub(super) fn prepare_sandbox_gpu(
        &mut self,
        previous: Option<&Self>,
        tree: &UiTree,
        store: &mut DataStore,
        surface: NodeId,
        retained: GpuAdmissionBudget,
    ) -> Result<(), BundleError> {
        let Some(sandbox) = &self.sandbox else {
            return Ok(());
        };
        self.sandbox_retained_gpu = retained;
        let span = SourceSpan::default();
        let total = self
            .sandbox_gpu
            .combine(self.sandbox_retained_gpu, span)
            .map_err(BundleError::Sandbox)?;
        total
            .check(sandbox.policy.limits.gpu, span)
            .map_err(BundleError::Sandbox)?;
        self.check_sandbox_surface(tree, Some(surface), self.environment)?;
        let token = if let Some(lease) =
            previous.and_then(|previous| previous.sandbox_gpu_lease.as_ref())
        {
            lease.token
        } else {
            let lease = BundleGpuLease::new(store, tree)?;
            let token = lease.token;
            self.sandbox_gpu_lease = Some(lease);
            token
        };
        store
            .admit_bundle_gpu(token, (tree.id(), tree.interaction_root(surface)), total)
            .map_err(BundleError::Sandbox)
    }

    pub(crate) fn admit_sandbox_surface(
        &self,
        tree: &UiTree,
        store: &mut DataStore,
        surface: NodeId,
        environment: Option<SurfaceEnvironment>,
    ) -> Result<(), BundleError> {
        self.check_sandbox_surface(tree, Some(surface), environment)?;
        if let Some(lease) = &self.sandbox_gpu_lease {
            store
                .admit_bundle_gpu(
                    lease.token,
                    (tree.id(), tree.interaction_root(surface)),
                    self.sandbox_gpu_budget(),
                )
                .map_err(BundleError::Sandbox)?;
        }
        Ok(())
    }

    fn sandbox_presentation_surface(&self, tree: &UiTree) -> NodeId {
        tree.interaction_root(self.sandbox_surface.unwrap_or(self.root))
    }

    pub(super) fn publish_sandbox_gpu(
        &mut self,
        previous: Option<&mut Self>,
        store: &mut DataStore,
        surface: NodeId,
    ) {
        if let Some(previous) = previous {
            self.sandbox_gpu_lease = previous
                .sandbox_gpu_lease
                .take()
                .or(self.sandbox_gpu_lease.take());
        }
        if let Some(lease) = &self.sandbox_gpu_lease {
            store.publish_gpu_reservation(lease.token, surface, self.sandbox_gpu_budget());
            store.retain_published_mount(lease.token);
        }
    }

    fn remove_sandbox_gpu_lease(&mut self, store: &mut DataStore) {
        if let Some(lease) = self.sandbox_gpu_lease.take() {
            store.remove_mount(lease.token);
        }
    }

    pub(in crate::runtime) fn check_sandbox_surface(
        &self,
        tree: &UiTree,
        surface: Option<NodeId>,
        environment: Option<SurfaceEnvironment>,
    ) -> Result<(), BundleError> {
        self.sandbox.as_ref().map_or(Ok(()), |sandbox| {
            sandbox
                .check_bundle_surface(self.sandbox_gpu_budget(), tree, surface, environment)
                .map_err(BundleError::Sandbox)
        })
    }

    pub(super) fn check_sandbox_scope(
        &self,
        tree: &UiTree,
        root: NodeId,
    ) -> Result<(), BundleError> {
        if let Some(sandbox) = &self.sandbox {
            let limits = sandbox.policy.limits;
            tree.check_mount_interaction_limits(root, limits.max_overlays, limits.max_timers)
                .map_err(sandbox_interaction_error)?;
        }
        Ok(())
    }

    pub(super) fn install_sandbox_scope(&self, tree: &mut UiTree) -> Result<(), BundleError> {
        if let Some(sandbox) = &self.sandbox {
            let limits = sandbox.policy.limits;
            tree.set_mount_interaction_limits(
                self.root,
                Arc::downgrade(&self.lifetime),
                limits.max_overlays,
                limits.max_timers,
            )
            .map_err(sandbox_interaction_error)?;
        }
        Ok(())
    }

    #[cfg(feature = "source")]
    pub(crate) fn virtual_row_budget(
        &self,
        parent: NodeId,
        adapter: &str,
    ) -> Option<(usize, usize)> {
        let index = self.node_index(parent)?;
        let budget = self.virtual_budgets.get(&index)?.get(adapter)?;
        (budget.columns.is_none() && budget.frozen_rows == 0)
            .then_some((budget.rows.min(budget.cells), budget.overscan))
    }

    #[cfg(feature = "source")]
    pub(crate) fn structural_paths(&self) -> impl Iterator<Item = PathId> + '_ {
        self.structural_paths.iter().copied()
    }

    #[cfg(feature = "source")]
    pub(crate) fn reads_path(&self, path: PathId) -> bool {
        self.invalidation
            .as_ref()
            .is_some_and(|invalidation| invalidation.reads_path(path))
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
        self.node_index(id)
            .is_some_and(|index| self.nodes[index].host_container)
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
        self.nodes[self.node_index(id)?].input_role.as_deref()
    }

    /// Resolves the live seat for a retained node's authored input seat role.
    pub fn input_scope_seat(&self, tree: &UiTree, id: NodeId) -> Option<fret_core::SeatId> {
        if self.tree != tree.id() {
            return None;
        }
        tree.kind(id)?;
        let index = self.live_node_index(id)?;
        let role = self.nodes[index].input_role.as_deref()?;
        let seat = self
            .input_roles
            .iter()
            .find_map(|(name, seat)| (name == role).then_some(*seat))?;
        let generation = self.role_generations.get(role).copied()?;
        (tree.input_seat_generation(seat) == generation).then_some(seat)
    }

    /// Returns the verified `AssetRef<Cursor>` BLAKE3-128 digest projected on a live visible node.
    pub fn node_cursor_asset(&self, id: NodeId) -> Option<[u8; 16]> {
        let index = self.live_node_index(id)?;
        if !self.nodes[index].visible {
            return None;
        }
        self.node_cursors.get(&id).copied()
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
        Some(self.nodes[self.node_index(node)?].tag.as_str())
    }

    /// Returns the unqualified `wraps` controller name attached to a component root node,
    /// even when the host has not registered a runtime behavior for that controller.
    pub fn wrapped_controller(&self, node: NodeId) -> Option<&str> {
        let symbol = self.nodes[self.node_index(node)?].wrapped_symbol?;
        let qualified = self.bundle.string(symbol)?;
        Some(
            qualified
                .rsplit_once("::")
                .map_or(qualified, |(_, name)| name),
        )
    }

    #[cfg(feature = "source")]
    pub(crate) fn node_source_key(&self, node: NodeId) -> Option<(u16, u32)> {
        let retained = &self.nodes[self.node_index(node)?];
        Some((
            self.instances.get(retained.instance)?.owner,
            retained.record,
        ))
    }

    #[cfg(feature = "source")]
    pub(crate) fn instance_id(
        &self,
        root: crate::InstanceId,
        node: NodeId,
    ) -> Option<crate::InstanceId> {
        let scope = if node == self.root {
            0
        } else {
            let node = &self.nodes[self.live_node_index(node)?];
            self.instances.get(node.instance)?.state_scope
        };
        self.scoped_instance_id(root, scope)
    }

    #[cfg(feature = "source")]
    fn scoped_instance_id(
        &self,
        root: crate::InstanceId,
        scope: usize,
    ) -> Option<crate::InstanceId> {
        if scope == 0 {
            return Some(root);
        }
        let identity = self.instances.get(scope)?.identity;
        let mut key = [0; 16];
        key[..8].copy_from_slice(&root.0.to_le_bytes());
        key[8..].copy_from_slice(&identity.to_le_bytes());
        let id = crate::InstanceId(blake3_64(&key));
        (id != root).then_some(id)
    }

    #[cfg(feature = "source")]
    pub(crate) fn instance_state_path(
        &self,
        root: crate::InstanceId,
        id: crate::InstanceId,
        template: Option<&str>,
        name: &str,
    ) -> Option<PathId> {
        let mut matches = self
            .instances
            .iter()
            .enumerate()
            .filter(|&(index, instance)| {
                index == instance.state_scope && self.scoped_instance_id(root, index) == Some(id)
            });
        let (scope, instance) = matches.next()?;
        if matches.next().is_some() {
            return None;
        }
        let owner = self.rom.owners.get(&instance.owner)?;
        if template.is_some_and(|name| self.bundle.string(owner.name) != Some(name)) {
            return None;
        }
        if let Some(slot) = self.public_state_slot(owner, name) {
            return self.diagnostic_target_path(WriteTarget::State {
                instance: scope,
                slot,
            });
        }
        let slot = build::parameters(&self.bundle, owner)
            .ok()?
            .into_iter()
            .find_map(|(slot, param, _, mode)| (mode != 0 && param == name).then_some(slot))?;
        self.diagnostic_target_path(WriteTarget::Backing {
            instance: scope,
            slot,
        })
    }

    #[cfg(feature = "source")]
    pub(crate) fn global_state_path(&self, name: &str) -> Option<PathId> {
        let mut slots = self
            .rom
            .globals
            .iter()
            .filter_map(|id| self.public_state_slot(self.rom.owners.get(id)?, name));
        let slot = slots.next()?;
        slots.next().is_none().then_some(())?;
        self.diagnostic_input_path(None, fret_loader::OP_LOAD_STATE, slot)
    }

    #[cfg(feature = "source")]
    fn public_state_slot(&self, owner: &rom::Owner, name: &str) -> Option<u16> {
        owner
            .records
            .iter()
            .filter(|record| record.tag == rom::STATE)
            .flat_map(|record| owner.refs(record))
            .find(|binding| {
                binding.taint == fret_loader::TAINT_PUBLIC
                    && self.bundle.string(binding.name) == Some(name)
            })?
            .slot
    }

    /// Returns the authored part name of a mounted node.
    pub fn part(&self, node: NodeId) -> Option<&str> {
        self.nodes[self.node_index(node)?].part_name.as_deref()
    }

    /// Returns the part role a `wraps headless::*` control root declares for itself.
    pub fn self_part(&self, node: NodeId) -> Option<&str> {
        self.nodes[self.node_index(node)?].self_part.as_deref()
    }

    /// Resolves a projected node property to its admitted public host write channel.
    pub fn node_write_binding(&self, node: NodeId, property: &str) -> Option<WriteBinding> {
        let node = &self.nodes[self.node_index(node)?];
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

    fn sync_surface_environment(&mut self, tree: &UiTree, store: &DataStore, surface: NodeId) {
        if let Some(environment) = store.surface_environment(tree.id(), surface) {
            self.environment = Some(environment);
        }
    }

    fn site_seat(&self, index: usize) -> fret_core::SeatId {
        self.nodes[index]
            .input_role
            .as_ref()
            .and_then(|role| {
                self.input_roles
                    .iter()
                    .find_map(|(name, seat)| (name == role).then_some(*seat))
            })
            .unwrap_or(self.presentation_seat)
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
        if let Some(mut invalidation) = self.invalidation.take() {
            invalidation.input_seats_changed(self, tree);
            self.invalidation = Some(invalidation);
        }
    }

    /// Prepares the frame (`UiTree::begin_frame`), samples externally recorded Mod quotas, and
    /// updates retained bindings.
    ///
    /// Callers should not invoke `UiTree::begin_frame` separately before `flush` in the same frame,
    /// as doing so clears Mod quota diagnostics before `flush` runs.
    pub fn flush(&mut self, tree: &mut UiTree, store: &mut DataStore) -> Result<(), BundleError> {
        self.check_owner(tree, store)?;
        let surface = self.sandbox_presentation_surface(tree);
        self.sync_surface_environment(tree, store, surface);
        let prepared = self.prepare_structure(
            tree,
            store,
            None,
            self.environment,
            BundleReconcile::default(),
        )?;
        if prepared.is_none() {
            self.admit_sandbox_surface(tree, store, surface, self.environment)?;
        }
        self.flush_admitted(tree, store, prepared.map(|prepared| *prepared))?;
        self.publish_sandbox_surface(store, tree, surface);
        Ok(())
    }

    /// Admits controller-owned child subtrees before publishing refreshed bindings.
    #[cfg(feature = "source")]
    #[doc(hidden)]
    pub fn flush_with_controllers(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        force: bool,
        retained_output: &reload::RetainedOutput<'_>,
        mut prepare: impl FnMut(
            &mut DataStore,
            crate::patch::ControllerCandidate<'_>,
            &mut crate::patch::ControllerProjections<'_>,
        ),
    ) -> Result<(), BundleError> {
        self.check_owner(tree, store)?;
        let surface = self.sandbox_presentation_surface(tree);
        self.sync_surface_environment(tree, store, surface);
        let mut dormant = None;
        for _ in 0..96 {
            let prepared = self.prepare_structure(
                tree,
                store,
                None,
                self.environment,
                BundleReconcile {
                    force: force || dormant.is_some(),
                    dormant_children: dormant.as_ref(),
                    retained_output: Some(retained_output),
                    defer_admission: true,
                    ..Default::default()
                },
            )?;
            let prepared = if let Some(mut prepared) = prepared {
                if let Some(next) = prepared.prepare_controllers(self, None, |candidate, edits| {
                    prepare(store, candidate, edits);
                }) {
                    dormant = Some(next);
                    continue;
                }
                self.admit_reconciliation(tree, store, &mut prepared)?;
                Some(*prepared)
            } else {
                self.admit_sandbox_surface(tree, store, surface, self.environment)?;
                None
            };
            self.flush_admitted(tree, store, prepared)?;
            self.publish_sandbox_surface(store, tree, surface);
            return Ok(());
        }
        Err(mount_error("E205", "controller panel mounts do not settle"))
    }

    /// Authored nodes visited by the most recent binding publication.
    pub fn last_flush_node_count(&self) -> usize {
        self.last_flush_nodes
    }

    pub(crate) fn publish_sandbox_surface(
        &mut self,
        store: &mut DataStore,
        tree: &UiTree,
        surface: NodeId,
    ) {
        if self.sandbox.is_none() {
            return;
        }
        if self.row_exits.is_empty()
            && self.exit_removals.is_empty()
            && self.frozen_bindings.is_empty()
            && !self.has_portal_exit(tree)
        {
            self.sandbox_retained_gpu = GpuAdmissionBudget::default();
        }
        self.publish_sandbox_gpu(None, store, tree.interaction_root(surface));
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
        self.flush_projection(tree, store)
    }

    pub(crate) fn flush_projection(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
    ) -> Result<(), BundleError> {
        self.reap_exit_removals(tree, store);
        self.refresh_virtual_geometry(tree, store)?;
        self.refresh_dirty(tree, store)?;
        self.refresh_dirty_effects(tree, store)?;
        self.refresh_event_environment();
        self.publish_motion_faults(store);
        Ok(())
    }

    fn refresh_dirty_effects(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
    ) -> Result<(), BundleError> {
        if let Some(mut dirty) = self.invalidation.take() {
            let result = dirty.project_effects(self, tree, store);
            self.invalidation = Some(dirty);
            result
        } else {
            self.refresh_portals(tree, store)?;
            self.observe_focus_requests(tree, store);
            Ok(())
        }
    }

    #[cfg(feature = "source")]
    pub(crate) fn has_resumed_exit_bindings(&self, tree: &UiTree) -> bool {
        self.frozen_bindings
            .iter()
            .any(|&node| !tree.is_exiting_snapshot(node))
            || self
                .exit_removals
                .iter()
                .any(|&node| !tree.is_exiting_snapshot(node))
    }

    pub(crate) fn has_pending_selector_changes(&self, tree: &UiTree) -> bool {
        tree.has_pending_selector_changes(|node| self.node_index(*node).is_some())
    }

    #[cfg(feature = "source")]
    fn binding_owner(&self) -> Option<MountToken> {
        self.binding_mount
            .or_else(|| self.event_scope.as_ref().map(events::Scope::token))
    }

    /// Overrides visibility-based binding delivery for a live bundle subtree.
    #[cfg(feature = "source")]
    pub fn set_subtree_bindings(
        &self,
        store: &mut DataStore,
        node: NodeId,
        policy: crate::patch::SubtreeBindings,
    ) -> bool {
        self.store == store.id()
            && self.is_live_node(node)
            && self.binding_owner().is_some_and(|owner| {
                store
                    .mount_changes_mut(owner)
                    .set_subtree_bindings(node, policy, true)
            })
    }

    /// Projects bindings resumed by a controller after its panel became active.
    #[cfg(feature = "source")]
    pub fn publish_resumed_bindings(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
    ) -> Result<bool, BundleError> {
        self.check_owner(tree, store)?;
        if !self.has_resumed_exit_bindings(tree)
            && !self.has_pending_selector_changes(tree)
            && !self
                .binding_owner()
                .and_then(|owner| store.mount_changes(owner))
                .is_some_and(|changes| !changes.resumed_bindings.is_empty())
        {
            return Ok(false);
        }
        self.flush_projection(tree, store)?;
        Ok(true)
    }

    fn publish_motion_faults(&mut self, store: &mut DataStore) {
        let [range, divisor] = std::mem::take(&mut self.motion_faults);
        if range != 0 {
            store.record_animation_delay_faults(range as u64);
        }
        for _ in 0..divisor {
            store.record_presentation_fault(crate::expr::EvalFault::ZeroDivisor);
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
        if self.sandbox.is_some() {
            return Err(BundleError::Sandbox(issue(
                ValidationKind::GpuBoundsUnproved,
                SourceSpan::default(),
                "a Mod cannot replace restricted App paint without a combined admission proof",
            )));
        }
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
        if let Some(invalidation) = &mut self.invalidation {
            invalidation.mods_changed(&self.mods);
        }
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
        self.remove_sandbox_gpu_lease(store);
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
        if let Some(invalidation) = &mut self.invalidation {
            invalidation.mods_changed(&self.mods);
        }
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

fn sandbox_interaction_error(error: fret_core::TreeError) -> BundleError {
    match error {
        fret_core::TreeError::MountOverlayLimit(max) => {
            BundleError::Sandbox(SandboxLimit::Overlays.issue(max, SourceSpan::default()))
        }
        fret_core::TreeError::MountTimerLimit(max) => {
            BundleError::Sandbox(SandboxLimit::Timers.issue(max, SourceSpan::default()))
        }
        _ => tree_error(error),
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
