//! Retained App mounting and frame-boundary Mod publication.

mod build;
mod localize;
mod motion;
mod overlay;
mod paint;
mod pools;
mod reload;
mod rom;
mod style;

use std::collections::BTreeMap;

use fret_core::{
    ActionId, ModFrameUsage, ModRuntimeId, NodeId, NodeKind, NodeStyle, TreeId, UiTree,
    WriteBinding,
    layout::ContainerTopology,
    omega::{ModRuntimeState, ModRuntimeUsage, ThemeContextId, ThemeScopeDiff, ThemeScopeId},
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

use crate::{
    DataStore, PathId, PathOrigin, PathPrivacy, SurfaceEnvironment, UiValue, store::StoreId,
};

use super::{OmegaArchive, OmegaBundle, OmegaLoadError, vm};
use pools::Pools;
use rom::{Binding, INVALID, QUOTA, Templates};

/// Host inputs to an App mount. All paths must belong to the supplied `DataStore`.
#[derive(Debug, Clone, Copy, Default)]
pub struct OmegaMountOptions<'a> {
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
    /// Host-resolved textures, keyed by verified asset digest.
    pub textures: &'a [([u8; 16], fret_render::TextureId)],
    /// Host resource and signature policy for Mods attached to this App.
    pub profile: MountProfile,
}

/// Result of attempting to add a Mod to a mounted App.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OmegaModMount {
    /// Live quota ledger registration, if any part or theme was admitted.
    pub id: Option<ModRuntimeId>,
    /// Number of absent export parts skipped with `W601`.
    pub stale_parts: usize,
}

impl OmegaModMount {
    /// Returns the soft degradation diagnostic when at least one target disappeared.
    pub fn diagnostic_code(&self) -> Option<&'static str> {
        (self.stale_parts != 0).then_some("W601")
    }
}

#[derive(Debug)]
struct External {
    path: PathId,
    descriptor: ExternSlotDesc,
}

#[derive(Debug, Default)]
struct HostBus {
    externs: BTreeMap<u16, External>,
    actions: BTreeMap<u32, ActionId>,
    marker_actions: BTreeMap<u64, ActionId>,
    ports: Vec<EntryPortDesc>,
    controls: Vec<ControlWrapDesc>,
    materials: Vec<MaterialParamLayout>,
    outputs: BTreeMap<u16, u16>,
}

impl HostBus {
    fn bind(
        bundle: &OmegaBundle,
        entry: &str,
        owner: &rom::Owner,
        store: &mut DataStore,
        opts: OmegaMountOptions<'_>,
    ) -> Result<Self, OmegaLoadError> {
        let bus = bundle.host_bus().ok_or(INVALID)?;
        let entry_hash = blake3_64(entry.as_bytes());
        let mut bound = Self::default();
        for index in 0..bus.header.extern_count as usize {
            let descriptor = bus.extern_slot(index).ok_or(INVALID)?;
            let matching = |(path, name): (PathId, &str)| {
                store.origin(path) == Some(PathOrigin::Host)
                    && blake3_64(name.as_bytes()) == descriptor.key_hash
            };
            let explicitly_bound = opts
                .extern_paths
                .iter()
                .filter_map(|&path| Some((path, store.resolve_path(path)?)))
                .find(|&candidate| matching(candidate));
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
                if descriptor.flags & EXTERN_FLAG_READONLY == 0 && !store.is_host_source(path) {
                    return Err(mount_error(
                        "E410",
                        "writable extern requires a writable host source",
                    ));
                }
                let index = u16::try_from(descriptor.slot_id).map_err(|_| QUOTA)?;
                bound.externs.insert(index, External { path, descriptor });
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
    tag: SmolStr,
    part_name: Option<SmolStr>,
    semantics: Option<SemanticsNode>,
    writebacks: NodeWritebacks,
    instance: usize,
    parent: Option<usize>,
    base: NodeStyle,
    props: Vec<Property>,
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
    motion: Option<Box<motion::Projection>>,
}

type NodeWritebacks = SmallVec<[(SmolStr, WriteBinding); 2]>;

#[derive(Default)]
struct Instance {
    owner: u16,
    identity: u64,
    values: BTreeMap<u16, UiValue>,
    parameters: BTreeMap<u16, UiValue>,
    handles: BTreeMap<SmolStr, NodeId>,
    provided: SmallVec<[u16; 4]>,
    host_parameters: SmallVec<[u16; 4]>,
    channels: BTreeMap<u16, WriteBinding>,
    live_bindings: Vec<Binding>,
    actuals: Vec<(usize, u16, Binding)>,
}

#[derive(Debug)]
struct ModLayer {
    id: ModRuntimeId,
    archive: OmegaArchive,
    bundle: OmegaBundle,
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

/// A verified App instantiated in one tree and one data store.
pub struct MountedOmegaBundle {
    bundle: OmegaBundle,
    rom: Templates,
    pools: Pools,
    root: NodeId,
    tree: TreeId,
    store: StoreId,
    bus: HostBus,
    nodes: Vec<Retained>,
    instances: Vec<Instance>,
    globals: BTreeMap<u16, UiValue>,
    record_fields: BTreeMap<u16, Vec<SmolStr>>,
    tags: Vec<crate::patch::TagSpec>,
    profile: MountProfile,
    environment: Option<SurfaceEnvironment>,
    textures: BTreeMap<[u8; 16], fret_render::TextureId>,
    package: Option<[u8; 16]>,
    mods: Vec<ModLayer>,
    motion_generation: u64,
    mod_frame_usage: Vec<ModFrameUsage>,
    end: PoolRelocationBase,
    usage: StaticAdmissionSummary,
    schema_count: u16,
}

impl std::fmt::Debug for MountedOmegaBundle {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("MountedOmegaBundle")
            .field("root", &self.root)
            .field("node_count", &self.nodes.len())
            .field("mod_count", &self.mods.len())
            .finish_non_exhaustive()
    }
}

impl OmegaBundle {
    /// Instantiates one named App entry into the store and the retained tree.
    pub fn mount(
        &self,
        entry: &str,
        tree: &mut UiTree,
        store: &mut DataStore,
        options: OmegaMountOptions<'_>,
    ) -> Result<MountedOmegaBundle, OmegaLoadError> {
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
        let bus = match HostBus::bind(self, entry, owner, store, options) {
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
        let mut mounted = MountedOmegaBundle {
            bundle: self.clone(),
            rom,
            pools,
            root,
            tree: tree.id(),
            store: store.id(),
            bus,
            nodes: Vec::new(),
            instances: Vec::new(),
            globals: BTreeMap::new(),
            record_fields: options
                .record_fields
                .iter()
                .map(|&(ty, names)| (ty, names.iter().map(|name| SmolStr::new(*name)).collect()))
                .collect(),
            tags: options.tags.to_vec(),
            profile: options.profile,
            environment: options.environment,
            package: options
                .package
                .map(|name| blake3_128_domain(DOMAIN_PKGID, name.as_bytes(), &[])),
            textures: options.textures.iter().copied().collect(),
            mods: Vec::new(),
            motion_generation: 0,
            mod_frame_usage: Vec::new(),
            end,
            usage: StaticAdmissionSummary::default(),
            schema_count,
        };
        let result = (|| {
            if let Some(parent) = options.parent {
                tree.append_child(parent, root).map_err(tree_error)?;
            }
            mounted.instantiate(tree, store, id, options.parameters)?;
            mounted.refresh(tree, store)?;
            mounted.install_layout_scopes(tree, store)
        })();
        if let Err(error) = result {
            let _ = tree.remove_subtree(root);
            store.action_interner_mut().rollback(checkpoint);
            return Err(error);
        }
        Ok(mounted)
    }
}

impl MountedOmegaBundle {
    /// Returns the retained root of the component instance.
    pub fn root(&self) -> NodeId {
        self.root
    }

    /// Looks up a handle declared in the root component instance.
    pub fn named_node(&self, handle: &str) -> Option<NodeId> {
        self.instances.first()?.handles.get(handle).copied()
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

    /// Returns the controller or primitive tag attached to a live authored node.
    pub fn tag(&self, node: NodeId) -> Option<&str> {
        self.nodes
            .iter()
            .find(|retained| retained.node == node)
            .map(|retained| retained.tag.as_str())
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
            .find_map(|(name, binding)| (name == property).then_some(*binding))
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

    /// Samples externally recorded Mod quotas and updates the retained bindings.
    pub fn flush(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
    ) -> Result<(), OmegaLoadError> {
        self.check_owner(tree, store)?;
        tree.begin_omega_frame();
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
        self.refresh(tree, store)
    }

    /// Admits a verified archive, preserving the App and earlier layers on failure.
    pub fn mount_mod(
        &mut self,
        archive: &OmegaArchive,
        tree: &mut UiTree,
        store: &mut DataStore,
    ) -> Result<OmegaModMount, OmegaLoadError> {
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
        let imports = pools.relocate_imports(&self.pools)?;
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
            return Ok(OmegaModMount {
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
        Ok(OmegaModMount {
            id: Some(id),
            stale_parts,
        })
    }

    /// Removes an active overlay. Resting App styles and prior overlays are resolved on flush.
    pub fn unmount_mod(
        &mut self,
        id: ModRuntimeId,
        tree: &mut UiTree,
    ) -> Result<bool, OmegaLoadError> {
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
    pub fn unmount(self, tree: &mut UiTree, store: &mut DataStore) -> Result<(), OmegaLoadError> {
        self.check_owner(tree, store)?;
        for layer in self.mods {
            tree.rollback_mod_runtime(layer.id);
        }
        tree.remove_subtree(self.root)
            .then_some(())
            .ok_or_else(owner_error)
    }

    fn check_owner(&self, tree: &UiTree, store: &DataStore) -> Result<(), OmegaLoadError> {
        (self.tree == tree.id() && self.store == store.id() && tree.kind(self.root).is_some())
            .then_some(())
            .ok_or_else(owner_error)
    }

    fn compact_mods(&mut self, mut removed: usize) -> Result<(), OmegaLoadError> {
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

fn mount_error(code: &'static str, message: &'static str) -> OmegaLoadError {
    OmegaLoadError::Mount { code, message }
}
fn owner_error() -> OmegaLoadError {
    mount_error("E609", "mount belongs to a different tree or store")
}
fn tree_error(_: fret_core::TreeError) -> OmegaLoadError {
    mount_error("E310", "retained tree rejected the operation")
}
