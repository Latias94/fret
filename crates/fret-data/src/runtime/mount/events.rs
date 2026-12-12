//! Authored event routes for verified App ROM and the store's frame publication.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, OnceLock, PoisonError, RwLock, Weak},
};

use fret_core::{
    ActionId, AuthoredEvent, EventKind, NodeId, PseudoState, SeatId, UiAction, WriteBinding,
    layout::Direction,
};
use fret_loader::{
    ACTION_FLAG_HAS_SECRET_FIELD, ActionDesc, Blake3Hasher, DagOwnerKind,
    EXTERN_FLAG_CONTAINS_SECRET, EXTERN_FLAG_IS_OUTER_SECRET, EXTERN_FLAG_READONLY, OP_CONST_COLOR,
    OP_CONST_SCALAR, OP_FIELD_OR_TUPLE_GET, OP_INDEX_LIST, OP_IS_PROVIDED, OP_LOAD_CONTEXT,
    OP_LOAD_EXTERN, OP_LOAD_PARAM, OP_LOAD_PSEUDO_STATE, OP_LOAD_STATE, OP_LOAD_TOKEN, OP_SELECT,
    TAINT_CONTAINS_SECRET, TAINT_OUTER_SECRET, TAINT_PUBLIC, TY_BOOL_ID, blake3_64,
    type_assignable_to_slot,
};
use rustc_hash::FxHashSet;
use smallvec::SmallVec;
use smol_str::SmolStr;

use crate::{
    MountId, PathId, PathPrivacy, SurfaceEnvironment,
    store::{DroppedMounts, MountToken, StagedWrites, ValueField, next_id},
};

use super::{
    BundleError, DataStore, FretBundle, Instance, LiveBinding, MountedBundle, Pools, UiTree,
    UiValue, WriteChannel, WriteTarget, pools, rom, vm,
};

type Effects = SmallVec<[UiAction; 4]>;
type Cell = (usize, u8, u16);
type Values = BTreeMap<Cell, UiValue>;
type Lenses = BTreeMap<WriteTarget, BTreeMap<SmallVec<[ValueField; 2]>, PathId>>;
type ThemeScopes = BTreeMap<usize, SmallVec<[u64; 4]>>;

const MAX_OPERATIONS: usize = 1024;
const MAX_DEPTH: usize = 96;

pub(super) struct Scope {
    has_handlers: bool,
    registration: EventRegistration,
    _lifetime: Arc<()>,
    image: Arc<Image>,
}

#[cfg(feature = "source")]
impl Scope {
    pub(super) fn token(&self) -> MountToken {
        self.registration.token
    }
}

struct EventRegistration {
    token: MountToken,
    dropped: Weak<DroppedMounts>,
}

impl Drop for EventRegistration {
    fn drop(&mut self) {
        if let Some(dropped) = self.dropped.upgrade() {
            dropped.push(self.token, std::iter::empty());
        }
    }
}

type Signature = Vec<(Option<SmolStr>, u16)>;

struct Handler {
    kind: EventKind,
    frame: usize,
    body: usize,
    signature: Option<Signature>,
}

pub(super) struct PreparedEvents {
    registration: EventRegistration,
    sites: BTreeMap<usize, Vec<Handler>>,
    actions: BTreeMap<u64, (ActionId, ActionDesc)>,
}

impl PreparedEvents {
    #[cfg(feature = "hot-reload")]
    pub(super) fn has_route(&self, node: usize) -> bool {
        self.sites.contains_key(&node)
    }
}

#[derive(Debug)]
struct Image {
    bundle: FretBundle,
    rom: Arc<rom::Templates>,
    pools: Arc<Pools>,
    externs: BTreeMap<u16, (PathId, u16)>,
    actions: BTreeMap<u64, (ActionId, ActionDesc)>,
    fields: Arc<BTreeMap<u16, Vec<SmolStr>>>,
    globals: RwLock<BTreeMap<u16, UiValue>>,
    global_state: BTreeMap<u16, PathId>,
    state: BTreeMap<(usize, u16), PathId>,
    backing: BTreeMap<(usize, u16), PathId>,
    lenses: Lenses,
    frames: RwLock<Vec<Frame>>,
    theme_scopes: RwLock<ThemeScopes>,
    inherited_themes: SmallVec<[u64; 4]>,
    environment: RwLock<Option<SurfaceEnvironment>>,
    input_roles: RwLock<Vec<(SmolStr, SeatId)>>,
    presentation_seat: RwLock<SeatId>,
    allow_mod_hdr_headroom: bool,
}

impl Image {
    fn has_component_event(&self, frame: &Frame, name: &str) -> bool {
        self.rom.owners.get(&frame.owner).is_some_and(|owner| {
            owner
                .children(0)
                .filter(|(_, item)| item.tag == rom::COMPONENT_BODY)
                .flat_map(|(body, _)| owner.children(body))
                .any(|(_, item)| {
                    item.tag == rom::EVENT && self.bundle.string(item.symbol) == Some(name)
                })
        })
    }

    fn component_event_name<'a>(&self, frame: &Frame, name: &'a str) -> Option<&'a str> {
        name.strip_prefix("self::")
            .or_else(|| self.has_component_event(frame, name).then_some(name))
    }

    fn forwarded_handler(
        &self,
        frames: &[Frame],
        frame: usize,
        name: &str,
    ) -> Option<(usize, usize)> {
        let (caller, call) = frames.get(frame)?.caller?;
        let owner = self.rom.owners.get(&frames.get(caller)?.owner)?;
        let (handler, _) = owner
            .children(call)
            .filter(|(_, record)| record.tag == rom::NODE_BODY)
            .flat_map(|(body, _)| owner.children(body))
            .find(|(_, record)| {
                record.tag == rom::ON && self.bundle.string(record.symbol) == Some(name)
            })?;
        Some((caller, handler))
    }

    fn path(&self, target: WriteTarget) -> Option<PathId> {
        match target {
            WriteTarget::Extern(path) => Some(path),
            WriteTarget::State { instance, slot } => self
                .state
                .get(&(instance, slot))
                .or_else(|| self.global_state.get(&slot))
                .copied(),
            WriteTarget::Backing { instance, slot } => self.backing.get(&(instance, slot)).copied(),
        }
    }
}

struct Reachability<'a> {
    image: &'a Image,
    frames: &'a [Frame],
    visited: FxHashSet<(usize, usize, usize)>,
    remaining: usize,
}

impl Reachability<'_> {
    fn visit(&mut self) -> Option<()> {
        self.remaining = self.remaining.checked_sub(1)?;
        Some(())
    }

    fn constant_condition(&self, dag: u32) -> Option<bool> {
        use crate::runtime::bundle::ConstantValue;
        let constant = rom::literal(&self.image.bundle, dag)?;
        match (constant.ty, constant.value) {
            (TY_BOOL_ID, ConstantValue::Bits(bits)) => Some(bits != 0),
            _ => None,
        }
    }

    fn block(&mut self, frame: usize, block: usize, depth: usize) -> Option<bool> {
        if depth >= MAX_DEPTH || !self.visited.insert((frame, block, MAX_DEPTH - depth)) {
            return Some(false);
        }
        let owner = &self.image.rom.owners[&self.frames[frame].owner];
        for (child, record) in owner.children(block) {
            self.visit()?;
            let reachable = match record.tag {
                rom::SET => true,
                rom::EMIT if record.flags == 1 => true,
                rom::EMIT => {
                    let name = self.image.bundle.string(record.symbol)?;
                    if let Some(name) = self.image.component_event_name(&self.frames[frame], name) {
                        if let Some((caller, handler)) =
                            self.image.forwarded_handler(self.frames, frame, name)
                        {
                            self.block(caller, handler, depth + 1)?
                        } else {
                            false
                        }
                    } else {
                        self.image.actions.contains_key(&blake3_64(name.as_bytes()))
                    }
                }
                rom::HANDLER | rom::ELSE_HANDLER => self.block(frame, child, depth + 1)?,
                rom::IF_HANDLER => {
                    let &[dag, yes, no] = owner.payload(record) else {
                        return None;
                    };
                    let condition = self.constant_condition(dag);
                    (condition != Some(false)
                        && yes != rom::NO_REF
                        && self.block(frame, yes as usize, depth + 1)?)
                        || (condition != Some(true)
                            && no != rom::NO_REF
                            && self.block(frame, no as usize, depth + 1)?)
                }
                rom::MATCH_HANDLER => {
                    let mut reachable = false;
                    for (arm, record) in owner.children(child) {
                        self.visit()?;
                        if record.tag != rom::HANDLER_ARM {
                            continue;
                        }
                        let condition = self.constant_condition(*owner.payload(record).first()?);
                        if condition != Some(false) {
                            reachable = self.block(frame, arm, depth + 1)?;
                            if reachable || condition == Some(true) {
                                break;
                            }
                        }
                    }
                    reachable
                }
                _ => false,
            };
            if reachable {
                return Some(true);
            }
        }
        Some(false)
    }
}

pub(super) type PreservedRoutes = BTreeMap<NodeId, SmallVec<[(EventKind, u64, u64); 2]>>;

struct RouteFingerprint<'a> {
    image: &'a Image,
    frames: &'a [Frame],
    visited: FxHashSet<(usize, usize)>,
    remaining: usize,
    hash: Blake3Hasher,
}

impl RouteFingerprint<'_> {
    fn visit(&mut self) -> Option<()> {
        self.remaining = self.remaining.checked_sub(1)?;
        Some(())
    }

    fn hash_str(&mut self, text: Option<&str>) {
        match text {
            Some(text) => {
                self.hash.update(&[1]);
                self.hash.update(&(text.len() as u32).to_le_bytes());
                self.hash.update(text.as_bytes());
            }
            None => self.hash.update(&[0]),
        }
    }

    fn hash_dag(&mut self, frame: usize, dag_id: u32) -> Option<()> {
        if dag_id == rom::NO_REF {
            self.hash.update(&[0]);
            return Some(());
        }
        let dag = self.image.bundle.dag(dag_id)?;
        self.hash.update(&[1]);
        self.hash.update(&(dag.ops.len() as u32).to_le_bytes());
        let (ops, tail) = dag.ops.as_chunks::<8>();
        if !tail.is_empty() {
            return None;
        }
        for &raw in ops {
            self.visit()?;
            let op = raw[0];
            let flags = raw[1];
            let a = u16::from_le_bytes([raw[2], raw[3]]);
            let b = u16::from_le_bytes([raw[4], raw[5]]);
            self.hash.update(&[op, flags]);
            match op {
                OP_CONST_SCALAR | OP_CONST_COLOR => {
                    use crate::runtime::bundle::ConstantValue;
                    let id = dag.const_base.checked_add(u32::from(a))?;
                    let constant = self.image.bundle.constant(id)?;
                    match constant.value {
                        ConstantValue::Bits(bits) => {
                            self.hash.update(&[1]);
                            self.hash.update(&bits.to_le_bytes());
                        }
                        ConstantValue::String(text) => {
                            let offset = text.byte_offset();
                            let bytes = self
                                .image
                                .bundle
                                .text_bytes()
                                .get(offset..offset.checked_add(text.len as usize)?)?;
                            self.hash.update(&[2]);
                            self.hash.update(&(bytes.len() as u32).to_le_bytes());
                            self.hash.update(bytes);
                        }
                        ConstantValue::Color(words) => {
                            self.hash.update(&[3]);
                            for word in words {
                                self.hash.update(&word.to_le_bytes());
                            }
                        }
                    }
                }
                OP_LOAD_EXTERN => {
                    let &(path, extern_flags) = self.image.externs.get(&a)?;
                    self.hash.update(&path.0.to_le_bytes());
                    self.hash.update(&extern_flags.to_le_bytes());
                }
                OP_LOAD_STATE => {
                    let scope = self.frames.get(frame)?.state_scope;
                    let path = self
                        .image
                        .state
                        .get(&(scope, a))
                        .or_else(|| self.image.global_state.get(&a))
                        .copied();
                    self.hash
                        .update(&path.map_or(u32::MAX, |path| path.0).to_le_bytes());
                }
                OP_LOAD_PARAM => {
                    if let Some(&path) = self.image.backing.get(&(frame, a)) {
                        self.hash.update(&[1]);
                        self.hash.update(&path.0.to_le_bytes());
                    } else {
                        self.hash.update(&[2]);
                        self.hash.update(&a.to_le_bytes());
                    }
                }
                OP_LOAD_TOKEN => {
                    self.hash.update(&a.to_le_bytes());
                    self.hash.update(&b.to_le_bytes());
                    if let Some(token) = self.image.pools.value(a, b, None) {
                        self.hash.update(&[token.tag]);
                        for word in token.words {
                            self.hash.update(&word.to_le_bytes());
                        }
                    }
                }
                _ => self.hash.update(&raw[2..]),
            }
        }
        Some(())
    }

    fn block(&mut self, frame: usize, block: usize, depth: usize) -> Option<()> {
        if depth >= MAX_DEPTH || !self.visited.insert((frame, block)) {
            return Some(());
        }
        let owner = self.image.rom.owners.get(&self.frames.get(frame)?.owner)?;
        for (child, record) in owner.children(block) {
            self.visit()?;
            self.hash.update(&record.tag.to_le_bytes());
            self.hash.update(&record.flags.to_le_bytes());
            self.hash_str(self.image.bundle.string(record.symbol));
            match record.tag {
                rom::SET => {
                    for &dag in owner.payload(record) {
                        self.hash_dag(frame, dag)?;
                    }
                }
                rom::EMIT if record.flags == 1 => {
                    for &dag in owner.payload(record) {
                        self.hash_dag(frame, dag)?;
                    }
                }
                rom::EMIT => {
                    let payload = owner.payload(record);
                    let (args, tail) = payload.as_chunks::<3>();
                    if !tail.is_empty() {
                        return None;
                    }
                    for &[dag, slot, key] in args {
                        self.hash.update(&slot.to_le_bytes());
                        self.hash_str(if key == rom::NO_REF {
                            None
                        } else {
                            self.image.bundle.string(key)
                        });
                        self.hash_dag(frame, dag)?;
                    }
                    if let Some(name) = self.image.bundle.string(record.symbol)
                        && let Some(event) =
                            self.image.component_event_name(&self.frames[frame], name)
                        && let Some((caller, handler)) =
                            self.image.forwarded_handler(self.frames, frame, event)
                    {
                        self.hash.update(&[0xFE]);
                        self.block(caller, handler, depth + 1)?;
                    }
                }
                rom::HANDLER | rom::ELSE_HANDLER => self.block(frame, child, depth + 1)?,
                rom::IF_HANDLER => {
                    let &[dag, yes, no] = owner.payload(record) else {
                        return None;
                    };
                    self.hash_dag(frame, dag)?;
                    if yes != rom::NO_REF {
                        self.block(frame, yes as usize, depth + 1)?;
                    }
                    if no != rom::NO_REF {
                        self.block(frame, no as usize, depth + 1)?;
                    }
                }
                rom::MATCH_HANDLER => {
                    let &[dag, _, count] = owner.payload(record) else {
                        return None;
                    };
                    self.hash_dag(frame, dag)?;
                    self.hash.update(&count.to_le_bytes());
                    for (arm, arm_record) in owner.children(child) {
                        self.visit()?;
                        if arm_record.tag != rom::HANDLER_ARM {
                            continue;
                        }
                        if let Some(&arm_dag) = owner.payload(arm_record).first() {
                            self.hash_dag(frame, arm_dag)?;
                        }
                        self.block(frame, arm, depth + 1)?;
                    }
                }
                _ => {}
            }
        }
        Some(())
    }
}

#[derive(Debug, Default)]
struct Frame {
    owner: u16,
    caller: Option<(usize, usize)>,
    state_scope: usize,
    parameters: BTreeMap<u16, UiValue>,
    host_parameters: SmallVec<[u16; 4]>,
    provided: SmallVec<[u16; 4]>,
    values: BTreeMap<u16, UiValue>,
    contexts: BTreeMap<u16, UiValue>,
    channels: BTreeMap<u16, WriteChannel>,
    computed: BTreeMap<(u8, u16), (usize, u32)>,
}

impl Frame {
    fn from_instance(index: usize, instance: &Instance) -> Self {
        let mut computed = BTreeMap::new();
        for &live in &instance.live_bindings {
            match live {
                LiveBinding::Value(binding) => {
                    if let Some(slot) = binding.slot {
                        computed.insert((OP_LOAD_STATE, slot), (index, binding.dag));
                    }
                }
                LiveBinding::Context {
                    slot,
                    source,
                    binding,
                } => {
                    computed.insert((OP_LOAD_CONTEXT, slot), (source, binding.dag));
                }
            }
        }
        for &(source, slot, binding) in &instance.actuals {
            computed.insert((OP_LOAD_PARAM, slot), (source, binding.dag));
        }
        Self {
            owner: instance.owner,
            caller: instance.caller,
            state_scope: instance.state_scope,
            computed,
            parameters: instance.parameters.clone(),
            host_parameters: instance.host_parameters.clone(),
            provided: instance.provided.clone(),
            values: instance.values.clone(),
            contexts: instance.contexts.clone(),
            channels: instance.channels.clone(),
        }
    }

    fn refresh(&mut self, instance: &Instance) {
        refresh_slots(&mut self.parameters, &instance.parameters);
        refresh_slots(&mut self.values, &instance.values);
        refresh_slots(&mut self.contexts, &instance.contexts);
    }
}

fn refresh_slots(slots: &mut BTreeMap<u16, UiValue>, source: &BTreeMap<u16, UiValue>) {
    // Slot membership stays fixed for the lifetime of the instantiated ROM.
    for (&slot, value) in source {
        slots.entry(slot).or_default().clone_from(value);
    }
}

#[derive(Debug)]
pub(crate) struct BundleEventRoute {
    kind: EventKind,
    node: NodeId,
    theme_path: Arc<[usize]>,
    image: Arc<Image>,
    frame: usize,
    handler: usize,
    signature: Option<Signature>,
    readbacks: Arc<BTreeMap<SmolStr, (usize, u32)>>,
    reachable: OnceLock<bool>,
}

pub(super) struct Site {
    pub(super) node: usize,
    pub(super) frame: usize,
    pub(super) body: usize,
    pub(super) native: Option<u16>,
}

impl MountedBundle {
    #[cfg(feature = "source")]
    pub(crate) fn state_path(&self, node: Option<NodeId>, name: &str) -> Option<PathId> {
        let index = match node {
            Some(node) => self.nodes[self.node_index(node)?].instance,
            None => 0,
        };
        let owner = self.rom.owners.get(&self.instances.get(index)?.owner)?;
        let binding = owner
            .records
            .iter()
            .filter(|record| record.tag == rom::STATE)
            .flat_map(|record| owner.refs(record))
            .find(|binding| self.bundle.string(binding.name) == Some(name));
        let image = &self.event_scope.as_ref()?.image;
        if let Some(binding) = binding {
            return image
                .state
                .get(&(self.instances[index].state_scope, binding.slot?))
                .copied();
        }
        if let Ok(params) = super::build::parameters(&self.bundle, owner)
            && let Some(slot) = params
                .into_iter()
                .find_map(|(slot, param, _, mode)| (mode != 0 && param == name).then_some(slot))
            && let Some(path) = self.diagnostic_target_path(super::WriteTarget::Backing {
                instance: self.instances[index].state_scope,
                slot,
            })
        {
            return Some(path);
        }
        self.rom.globals.iter().find_map(|owner| {
            let owner = self.rom.owners.get(owner)?;
            let record = owner
                .records
                .first()
                .filter(|record| record.tag == rom::STATE)?;
            let slot = owner
                .refs(record)
                .find(|binding| self.bundle.string(binding.name) == Some(name))?
                .slot?;
            image.global_state.get(&slot).copied()
        })
    }

    #[cfg(feature = "source")]
    pub(crate) fn public_binding_path(&self, node: NodeId, name: &str) -> Option<PathId> {
        let retained = &self.nodes[self.node_index(node)?];
        let property = crate::schema::canonical_property(&retained.tag, name);
        let declaration = retained.props.iter().rev().find(|prop| {
            self.bundle
                .string(prop.binding.name)
                .is_some_and(|name| super::style::property_key(&retained.tag, name) == property)
        })?;
        if !declaration.guards.is_empty() || declaration.binding.taint != TAINT_PUBLIC {
            return None;
        }
        let dag = self.bundle.dag(declaration.binding.dag)?;
        let source = dag.sources().next()?;
        (dag.reg_types.len() == 1).then_some(())?;
        self.diagnostic_input_path(Some(declaration.instance), source.opcode, source.a)
    }

    pub(super) fn diagnostic_target_path(&self, target: WriteTarget) -> Option<PathId> {
        match target {
            WriteTarget::Extern(path) => Some(path),
            _ => self.event_scope.as_ref()?.image.path(target),
        }
    }

    pub(super) fn diagnostic_input_path(
        &self,
        instance: Option<usize>,
        opcode: u8,
        slot: u16,
    ) -> Option<PathId> {
        if opcode == OP_LOAD_EXTERN {
            return self.extern_path(slot);
        }
        let image = &self.event_scope.as_ref()?.image;
        let scope = instance.and_then(|index| self.instances.get(index).map(|f| f.state_scope));
        match opcode {
            OP_LOAD_PARAM => image.backing.get(&(scope?, slot)).copied(),
            OP_LOAD_STATE => scope
                .and_then(|scope| image.state.get(&(scope, slot)))
                .or_else(|| image.global_state.get(&slot))
                .copied(),
            _ => None,
        }
    }

    pub(super) fn bind_structure_reads(&mut self, store: &DataStore) {
        self.structural_paths.clear();
        self.structural_paths
            .extend(self.port_schedule.structural_native_paths());
        for &target in &self.structural_reads {
            if let Some(path) = self.diagnostic_target_path(target) {
                self.structural_paths.insert(path);
            }
        }
        self.loop_revisions = self
            .loop_reads
            .iter()
            .filter_map(|&target| {
                let path = self.diagnostic_target_path(target)?;
                Some((path, store.revision(path)))
            })
            .collect();
    }

    #[cfg(feature = "source")]
    pub(crate) fn bind_event_input(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        input_mount: MountToken,
    ) {
        self.binding_mount = Some(input_mount);
        if let Some(scope) = &self.event_scope {
            store.link_bundle_mount(scope.token(), input_mount);
            for site in &self.event_sites {
                let node = &self.nodes[site.node];
                store.bind_bundle_event_input(
                    tree,
                    node.node,
                    input_mount,
                    node.input_role.as_deref(),
                    &scope._lifetime,
                );
            }
        }
    }

    pub(super) fn renew_row_events(
        &self,
        tree: &mut UiTree,
        store: &mut DataStore,
        node: &super::Retained,
    ) {
        if let Some(scope) = &self.event_scope {
            #[cfg(feature = "source")]
            let input = self
                .binding_mount
                .and_then(|owner| store.bundle_input_route(owner, node.input_role.as_deref()));
            #[cfg(not(feature = "source"))]
            let input = None;
            store.renew_bundle_events(tree, node.node, &scope._lifetime, input);
        }
    }

    pub(super) fn prepare_events(
        &self,
        tree: &UiTree,
        store: &mut DataStore,
    ) -> Result<Option<PreparedEvents>, BundleError> {
        let needs_scope = self.nodes.iter().any(|node| {
            node.writebacks.iter().any(|(_, write)| {
                !matches!(write.target, WriteTarget::Extern(_)) || !write.fields.is_empty()
            })
        });
        let has_state =
            self.rom
                .globals
                .iter()
                .copied()
                .chain(self.instances.iter().map(|instance| instance.owner))
                .any(|id| {
                    let owner = &self.rom.owners[&id];
                    owner.records.iter().any(|record| {
                        record.tag == rom::STATE && owner.refs(record).next().is_some()
                    })
                });
        let has_backing = self.instances.iter().enumerate().any(|(index, instance)| {
            instance.channels.iter().any(|(&slot, channel)| {
                channel.target
                    == WriteTarget::Backing {
                        instance: index,
                        slot,
                    }
                    && instance.parameters.contains_key(&slot)
            })
        });
        if self.event_sites.is_empty()
            && !needs_scope
            && self.bus.externs.is_empty()
            && !has_state
            && !has_backing
            && !self.port_schedule.has_native_outputs()
        {
            return Ok(None);
        }
        let bus = self.bundle.host_bus().ok_or(rom::INVALID)?;
        let mut sites = BTreeMap::<usize, Vec<Handler>>::new();
        for &Site {
            node,
            frame,
            body,
            native,
        } in &self.event_sites
        {
            let owner = &self.rom.owners[&self.instances[frame].owner];
            for (handler, record) in owner
                .children(body)
                .filter(|(_, record)| record.tag == rom::ON)
            {
                let name = self.bundle.string(record.symbol).ok_or(rom::INVALID)?;
                let kind = EventKind::named(name);
                let handlers = sites.entry(node).or_default();
                if !handlers.iter().any(|prior| prior.kind == kind) {
                    let signature = native
                        .map(|callee| self.event_signature(callee, name))
                        .transpose()?;
                    handlers.push(Handler {
                        kind,
                        frame,
                        body: handler,
                        signature,
                    });
                }
            }
        }
        let actions = (0..bus.header.action_count as usize)
            .filter_map(|index| {
                let desc = bus.action(index)?;
                Some((
                    desc.key_hash,
                    (*self.bus.actions.get(&desc.action_id)?, desc),
                ))
            })
            .collect();
        let token = MountToken(next_id());
        let namespace = MountId(SmolStr::new(format!("bundle-events.{}", token.0)));
        let dropped = store
            .register_mount(tree.id(), token, &namespace)
            .ok_or(rom::INVALID)?;
        Ok(Some(PreparedEvents {
            registration: EventRegistration { token, dropped },
            sites,
            actions,
        }))
    }

    pub(super) fn activate_events(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        prepared: Option<PreparedEvents>,
        previous: Option<&Self>,
        reset: bool,
        preserved: Option<&PreservedRoutes>,
    ) {
        let Some(PreparedEvents {
            registration,
            sites,
            actions,
        }) = prepared
        else {
            self.install_write_bindings(tree);
            return;
        };
        let token = registration.token;
        store.set_bundle_action_confirmations(token, &self.bus.action_prompts);
        for external in self.bus.externs.values() {
            store.retain_bundle_extern(token, external.path, external.contract.clone());
        }
        let previous = previous
            .filter(|mount| mount.event_scope.is_some())
            .map(super::reload::PriorState::new);
        let bind_state =
            |store: &mut DataStore, old: Option<PathId>, value: &UiValue, secret: bool| {
                if let Some((path, scope)) = old.zip(
                    previous
                        .as_ref()
                        .and_then(|prior| prior.mount().event_scope.as_ref()),
                ) && (store.privacy(path) == Some(PathPrivacy::Secret)) == secret
                    && store.transfer_bundle_state(scope.registration.token, token, path)
                {
                    if reset {
                        let _ = store.set(path, value.clone());
                    }
                    path
                } else if secret {
                    store.allocate_bundle_secret_state(token, value.clone())
                } else {
                    store.allocate_bundle_state(token, value.clone())
                }
            };
        let mut state = BTreeMap::new();
        let mut backing = BTreeMap::new();
        for (index, instance) in self.instances.iter().enumerate() {
            if instance.state_scope == index
                && let Some(owner) = self.rom.owners.get(&instance.owner)
            {
                for binding in owner
                    .records
                    .iter()
                    .filter(|r| r.tag == rom::STATE)
                    .flat_map(|r| owner.refs(r))
                {
                    if let Some(slot) = binding.slot
                        && let Some(value) = instance.values.get(&slot)
                    {
                        let old = previous.as_ref().and_then(|prior| {
                            let key = prior.component_slot(self, index, slot)?;
                            prior
                                .mount()
                                .event_scope
                                .as_ref()?
                                .image
                                .state
                                .get(&key)
                                .copied()
                        });
                        let path = bind_state(store, old, value, binding.taint != TAINT_PUBLIC);
                        state.insert((index, slot), path);
                    }
                }
            }
            let owner = self.rom.owners.get(&instance.owner);
            for (&slot, channel) in &instance.channels {
                if channel.target
                    == (WriteTarget::Backing {
                        instance: index,
                        slot,
                    })
                    && let Some(value) = instance.parameters.get(&slot)
                {
                    let is_secret = owner.is_some_and(|owner| {
                        owner
                            .records
                            .iter()
                            .filter(|r| r.tag == rom::PARAM)
                            .flat_map(|r| owner.refs(r))
                            .any(|b| b.slot == Some(slot) && b.taint != TAINT_PUBLIC)
                    });
                    let old = previous.as_ref().and_then(|prior| {
                        let key = prior.backing_slot(self, index, slot)?;
                        prior
                            .mount()
                            .event_scope
                            .as_ref()?
                            .image
                            .backing
                            .get(&key)
                            .copied()
                    });
                    backing.insert((index, slot), bind_state(store, old, value, is_secret));
                }
            }
        }
        let mut global_state = BTreeMap::new();
        for &id in &self.rom.globals {
            let owner = &self.rom.owners[&id];
            let declaration = &owner.records[0];
            if declaration.tag != rom::STATE {
                continue;
            }
            for binding in owner.refs(declaration) {
                if let Some(slot) = binding.slot
                    && let Some(value) = self.globals.get(&slot)
                {
                    let old = previous.as_ref().and_then(|prior| {
                        let slot = prior.global_slot(self, id, slot)?;
                        prior
                            .mount()
                            .event_scope
                            .as_ref()?
                            .image
                            .global_state
                            .get(&slot)
                            .copied()
                    });
                    global_state.insert(
                        slot,
                        bind_state(store, old, value, binding.taint != TAINT_PUBLIC),
                    );
                }
            }
        }
        let has_handlers = !sites.is_empty();
        let mut image = Image {
            bundle: self.bundle.clone(),
            rom: self.rom.clone(),
            pools: self.pools.clone(),
            externs: self
                .bus
                .externs
                .iter()
                .map(|(&slot, external)| (slot, (external.path, external.descriptor.flags)))
                .collect(),
            actions,
            fields: self.record_fields.clone(),
            globals: RwLock::new(if has_handlers {
                self.globals.clone()
            } else {
                BTreeMap::new()
            }),
            global_state,
            state,
            backing,
            lenses: Lenses::new(),
            frames: RwLock::new(if has_handlers {
                self.instances
                    .iter()
                    .enumerate()
                    .map(|(index, instance)| Frame::from_instance(index, instance))
                    .collect()
            } else {
                Vec::new()
            }),
            theme_scopes: RwLock::new(ThemeScopes::new()),
            inherited_themes: self.inherited_row_themes.iter().rev().copied().collect(),
            environment: RwLock::new(self.environment),
            input_roles: RwLock::new(self.input_roles.clone()),
            presentation_seat: RwLock::new(self.presentation_seat),
            allow_mod_hdr_headroom: self.profile.allow_mod_hdr_headroom,
        };
        let mut prior_lenses = BTreeMap::new();
        let prior_scope = previous
            .as_ref()
            .and_then(|prior| prior.mount().event_scope.as_ref());
        if let Some(prior) = prior_scope {
            for (&target, fields) in &prior.image.lenses {
                if let Some(base) = prior.image.path(target) {
                    prior_lenses.insert(base, fields);
                }
            }
        }
        for channel in self
            .nodes
            .iter()
            .flat_map(|node| node.writebacks.iter().map(|(_, channel)| channel))
        {
            if channel.fields.is_empty() {
                continue;
            }
            let Some(base) = image.path(channel.target) else {
                continue;
            };
            let paths = image.lenses.entry(channel.target).or_default();
            if paths.contains_key(&channel.fields) {
                continue;
            }
            let previous = prior_lenses
                .get(&base)
                .and_then(|paths| paths.get(&channel.fields))
                .copied()
                .zip(prior_scope);
            let path = if let Some((path, prior)) = previous
                && store.transfer_bundle_state(prior.registration.token, token, path)
            {
                Some(path)
            } else {
                store.allocate_value_lens(token, base, channel.fields.clone())
            };
            if let Some(path) = path {
                paths.insert(channel.fields.clone(), path);
            }
        }
        let theme_paths: BTreeMap<_, Arc<[usize]>> = sites
            .keys()
            .map(|&index| {
                let mut path = Vec::new();
                let scopes = image
                    .theme_scopes
                    .get_mut()
                    .unwrap_or_else(PoisonError::into_inner);
                let mut cursor = Some(index);
                while let Some(scope) = cursor {
                    let current = &self.nodes[scope];
                    if current.theme_scope.is_some() {
                        scopes
                            .entry(scope)
                            .or_insert_with(|| current.themes.clone());
                        path.push(scope);
                    }
                    cursor = current.theme_parent;
                }
                (index, path.into())
            })
            .collect();
        let image = Arc::new(image);
        let lifetime = Arc::new(());
        for (retained_index, handlers) in sites {
            let node = &self.nodes[retained_index];
            let readbacks = Arc::new(
                node.props
                    .iter()
                    .filter(|prop| {
                        prop.guards.is_empty()
                            && prop.directive.is_none()
                            && prop.binding.taint == TAINT_PUBLIC
                    })
                    .filter_map(|prop| {
                        let name = self.bundle.string(prop.binding.name)?;
                        Some((SmolStr::new(name), (prop.instance, prop.binding.dag)))
                    })
                    .collect::<BTreeMap<_, _>>(),
            );
            let theme_path = &theme_paths[&retained_index];
            let routes = handlers.into_iter().map(|handler| BundleEventRoute {
                kind: handler.kind,
                node: node.node,
                theme_path: theme_path.clone(),
                image: image.clone(),
                frame: handler.frame,
                handler: handler.body,
                signature: handler.signature,
                readbacks: readbacks.clone(),
                reachable: OnceLock::new(),
            });
            store.install_bundle_events(
                tree,
                node.node,
                token,
                &lifetime,
                routes,
                preserved
                    .and_then(|map| map.get(&node.node))
                    .map(SmallVec::as_slice),
            );
        }
        self.event_scope = Some(Scope {
            has_handlers,
            registration,
            _lifetime: lifetime,
            image,
        });
        self.bind_native_outputs(store, token);
        self.install_write_bindings(tree);
        store.retain_published_mount(token);
    }

    pub(super) fn deactivate_events(&mut self, tree: &mut UiTree, store: &mut DataStore) {
        self.clear_event_routes(tree, store);
        if let Some(scope) = self.event_scope.take() {
            store.remove_mount(scope.registration.token);
        }
    }

    pub(super) fn clear_event_routes(&self, tree: &mut UiTree, store: &mut DataStore) {
        if let Some(scope) = &self.event_scope {
            store.preserve_bundle_edit_paths(tree, scope.registration.token);
            for Site { node, .. } in &self.event_sites {
                store.retire_node_events(tree, self.nodes[*node].node);
            }
        }
    }

    pub(super) fn retire_events(self, store: &mut DataStore) {
        if let Some(scope) = self.event_scope {
            store.remove_mount(scope.registration.token);
        }
    }

    fn event_signature(&self, callee: u16, name: &str) -> Result<Signature, BundleError> {
        let owner = self.rom.owners.get(&callee).ok_or(rom::INVALID)?;
        let declaration = owner
            .children(0)
            .filter(|(_, item)| item.tag == rom::COMPONENT_BODY)
            .flat_map(|(body, _)| owner.children(body))
            .find_map(|(_, item)| {
                (item.tag == rom::EVENT && self.bundle.string(item.symbol) == Some(name))
                    .then_some(item)
            })
            .ok_or(rom::INVALID)?;
        let (fields, remainder) = owner.payload(declaration).as_chunks::<2>();
        if !remainder.is_empty() {
            return Err(rom::INVALID.into());
        }
        fields
            .iter()
            .map(|&[name, ty]| {
                let name = if name == rom::NO_REF {
                    None
                } else {
                    Some(SmolStr::new(self.bundle.string(name).ok_or(rom::INVALID)?))
                };
                let ty = u16::try_from(ty).map_err(|_| rom::INVALID)?;
                if self.bundle.taint(ty).is_none() {
                    return Err(rom::INVALID.into());
                }
                Ok((name, ty))
            })
            .collect()
    }

    pub(super) fn event_state<'a>(
        &self,
        store: &'a DataStore,
        instance: usize,
        slot: u16,
    ) -> Option<&'a UiValue> {
        store.get(
            *self
                .event_scope
                .as_ref()?
                .image
                .state
                .get(&(instance, slot))?,
        )
    }

    pub(super) fn backing_value<'a>(
        &self,
        store: &'a DataStore,
        index: usize,
        slot: u16,
    ) -> Option<&'a UiValue> {
        store.get(self.diagnostic_input_path(Some(index), OP_LOAD_PARAM, slot)?)
    }

    fn install_write_bindings(&self, tree: &mut UiTree) {
        for node in &self.nodes {
            let bindings: SmallVec<[_; 2]> = node
                .writebacks
                .iter()
                .filter_map(|(name, channel)| Some((name.clone(), self.resolve_channel(channel)?)))
                .collect();
            tree.set_write_bindings(node.node, &bindings);
        }
    }

    pub(super) fn resolve_channel(&self, channel: &WriteChannel) -> Option<WriteBinding> {
        let path = if channel.fields.is_empty() {
            match channel.target {
                WriteTarget::Extern(path) => path,
                target => self.event_scope.as_ref()?.image.path(target)?,
            }
        } else {
            *self
                .event_scope
                .as_ref()?
                .image
                .lenses
                .get(&channel.target)?
                .get(&channel.fields)?
        };
        Some(WriteBinding {
            path,
            commit: channel.commit,
        })
    }

    pub(super) fn global_value<'a>(
        &'a self,
        store: &'a DataStore,
        slot: u16,
    ) -> Option<&'a UiValue> {
        self.event_scope
            .as_ref()
            .and_then(|scope| store.get(*scope.image.global_state.get(&slot)?))
            .or_else(|| self.globals.get(&slot))
    }

    pub(super) fn refresh_event_inputs(&self) {
        if let Some(scope) = self.event_scope.as_ref().filter(|scope| scope.has_handlers) {
            let mut frames = scope
                .image
                .frames
                .write()
                .unwrap_or_else(PoisonError::into_inner);
            for (frame, instance) in frames.iter_mut().zip(&self.instances) {
                frame.refresh(instance);
            }
            refresh_slots(
                &mut scope
                    .image
                    .globals
                    .write()
                    .unwrap_or_else(PoisonError::into_inner),
                &self.globals,
            );
            self.refresh_event_environment();
            *scope
                .image
                .input_roles
                .write()
                .unwrap_or_else(PoisonError::into_inner) = self.input_roles.clone();
            *scope
                .image
                .presentation_seat
                .write()
                .unwrap_or_else(PoisonError::into_inner) = self.presentation_seat;
        }
    }

    pub(super) fn refresh_event_environment(&self) {
        if let Some(scope) = self.event_scope.as_ref().filter(|scope| scope.has_handlers) {
            *scope
                .image
                .environment
                .write()
                .unwrap_or_else(PoisonError::into_inner) = self.environment;
        }
    }

    pub(super) fn refresh_event_theme(&self, index: usize) {
        if let Some(scope) = self.event_scope.as_ref().filter(|scope| scope.has_handlers)
            && let Some(themes) = scope
                .image
                .theme_scopes
                .write()
                .unwrap_or_else(PoisonError::into_inner)
                .get_mut(&index)
        {
            themes.clone_from(&self.nodes[index].themes);
        }
    }

    pub(super) fn refresh_event_value(&self, frame: Option<usize>, opcode: u8, slot: u16) {
        let Some(scope) = self.event_scope.as_ref().filter(|scope| scope.has_handlers) else {
            return;
        };
        if let Some(index) = frame {
            let mut frames = scope
                .image
                .frames
                .write()
                .unwrap_or_else(PoisonError::into_inner);
            let Some(frame) = frames.get_mut(index) else {
                return;
            };
            let instance = &self.instances[index];
            let (snapshot, current) = match opcode {
                OP_LOAD_PARAM => (&mut frame.parameters, &instance.parameters),
                OP_LOAD_CONTEXT => (&mut frame.contexts, &instance.contexts),
                _ => (&mut frame.values, &instance.values),
            };
            if let Some(value) = current.get(&slot) {
                snapshot.entry(slot).or_default().clone_from(value);
            }
        } else if let Some(value) = self.globals.get(&slot) {
            scope
                .image
                .globals
                .write()
                .unwrap_or_else(PoisonError::into_inner)
                .entry(slot)
                .or_default()
                .clone_from(value);
        }
    }
}

impl BundleEventRoute {
    pub(crate) fn kind(&self) -> &EventKind {
        &self.kind
    }

    pub(crate) fn route_fingerprint(&self) -> Option<u64> {
        let frames = self
            .image
            .frames
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        let mut fingerprint = RouteFingerprint {
            image: &self.image,
            frames: &frames,
            visited: FxHashSet::default(),
            remaining: MAX_OPERATIONS,
            hash: Blake3Hasher::new(),
        };
        if let Some(signature) = &self.signature {
            fingerprint
                .hash
                .update(&(signature.len() as u32).to_le_bytes());
            for (name, _) in signature {
                fingerprint.hash_str(name.as_deref());
            }
        }
        fingerprint.block(self.frame, self.handler, 0)?;
        let digest = fingerprint.hash.finalize();
        Some(u64::from_le_bytes([
            digest[0], digest[1], digest[2], digest[3], digest[4], digest[5], digest[6], digest[7],
        ]))
    }

    pub(crate) fn delivers(&self) -> bool {
        *self.reachable.get_or_init(|| {
            let frames = self
                .image
                .frames
                .read()
                .unwrap_or_else(PoisonError::into_inner);
            Reachability {
                image: &self.image,
                frames: &frames,
                visited: FxHashSet::default(),
                remaining: MAX_OPERATIONS,
            }
            .block(self.frame, self.handler, 0)
            .unwrap_or(false)
        })
    }

    pub(crate) fn prepare(
        &self,
        tree: &UiTree,
        store: &DataStore,
        event: &AuthoredEvent,
    ) -> Option<(StagedWrites, Effects)> {
        let frames = self
            .image
            .frames
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        let globals = self
            .image
            .globals
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        let environment = *self
            .image
            .environment
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        let input_roles = self
            .image
            .input_roles
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        let presentation_seat = *self
            .image
            .presentation_seat
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        let themes = self
            .image
            .theme_scopes
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        let mut script = Script {
            image: &self.image,
            frames: &frames,
            globals: &globals,
            store,
            tree,
            node: Some(self.node),
            themes: &themes,
            theme_path: &self.theme_path,
            environment,
            input_roles: &input_roles,
            presentation_seat,
            event,
            scratch: Default::default(),
            remaining: MAX_OPERATIONS,
            captures: Values::new(),
            locals: StagedWrites::default(),
            host_writes: StagedWrites::default(),
            actions: SmallVec::new(),
        };
        if let Some(signature) = &self.signature {
            let values = script.native_payload(signature, event.payload.as_ref())?;
            script.handler(self.frame, self.handler, Payload::Forwarded(&values), 0)?;
        } else {
            script.handler(
                self.frame,
                self.handler,
                Payload::Native(event.payload.as_ref()),
                0,
            )?;
        }
        script
            .actions
            .iter()
            .all(|action| tree.accepts_action(action))
            .then_some((script.locals, script.actions))
    }

    pub(crate) fn changes_request_readback(
        &self,
        store: &DataStore,
        staged: &StagedWrites,
        event: &AuthoredEvent,
        prop: &str,
    ) -> bool {
        if staged.is_empty() {
            return false;
        }
        let Some(&(frame, dag)) = self.readbacks.get(prop) else {
            return false;
        };
        let frames = self
            .image
            .frames
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        let globals = self
            .image
            .globals
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        let environment = *self
            .image
            .environment
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        let input_roles = self
            .image
            .input_roles
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        let presentation_seat = *self
            .image
            .presentation_seat
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        let themes = self
            .image
            .theme_scopes
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        let tree = UiTree::new();
        let mut before_script = Script {
            image: &self.image,
            frames: &frames,
            globals: &globals,
            store,
            tree: &tree,
            node: None,
            themes: &themes,
            theme_path: &self.theme_path,
            environment,
            input_roles: &input_roles,
            presentation_seat,
            event,
            scratch: Default::default(),
            remaining: MAX_OPERATIONS,
            captures: Values::new(),
            locals: StagedWrites::default(),
            host_writes: StagedWrites::default(),
            actions: SmallVec::new(),
        };
        let before = before_script.eval(frame, dag);
        before_script.locals = staged.clone();
        let after = before_script.eval(frame, dag);
        matches!((before, after), (Some(before), Some(after)) if before != after)
    }
}

enum Payload<'a> {
    Native(Option<&'a UiValue>),
    Forwarded(&'a [UiValue]),
}

#[derive(Clone, Copy)]
enum Projection {
    Local,
    Host,
    Index(u16),
}

struct Script<'a> {
    image: &'a Image,
    frames: &'a [Frame],
    globals: &'a BTreeMap<u16, UiValue>,
    store: &'a DataStore,
    tree: &'a UiTree,
    node: Option<NodeId>,
    themes: &'a ThemeScopes,
    theme_path: &'a [usize],
    environment: Option<SurfaceEnvironment>,
    input_roles: &'a [(SmolStr, SeatId)],
    presentation_seat: SeatId,
    event: &'a AuthoredEvent,
    scratch: fret_core::runtime::FrameScratchBytes,
    remaining: usize,
    captures: Values,
    locals: StagedWrites,
    host_writes: StagedWrites,
    actions: Effects,
}

impl<'a> Script<'a> {
    fn native_payload(
        &self,
        signature: &[(Option<SmolStr>, u16)],
        payload: Option<&UiValue>,
    ) -> Option<SmallVec<[UiValue; 4]>> {
        let fields = RecordFields(&self.image.fields);
        match (signature, payload) {
            ([], None) => Some(SmallVec::new()),
            ([(_, ty)], Some(value)) if vm::accepts_ui(&self.image.bundle, &fields, *ty, value) => {
                Some(smallvec::smallvec![value.clone()])
            }
            (signature, Some(UiValue::Object(values))) if values.len() == signature.len() => {
                signature
                    .iter()
                    .map(|(name, ty)| {
                        let value = values.get(name.as_ref()?)?;
                        vm::accepts_ui(&self.image.bundle, &fields, *ty, value)
                            .then(|| value.clone())
                    })
                    .collect()
            }
            _ => None,
        }
    }

    fn owner(&self, frame: usize) -> Option<&'a rom::Owner> {
        self.image.rom.owners.get(&self.frames.get(frame)?.owner)
    }

    fn handler(
        &mut self,
        frame: usize,
        index: usize,
        payload: Payload<'_>,
        depth: usize,
    ) -> Option<()> {
        let owner = self.owner(frame)?;
        for (_, binder) in owner
            .children(index)
            .filter(|(_, record)| record.tag == rom::BIND_FIELD)
        {
            let &[ordinal, slot] = owner.payload(binder) else {
                continue;
            };
            let ordinal = ordinal as usize;
            let slot = u16::try_from(slot).ok()?;
            let value = match &payload {
                Payload::Forwarded(values) => values.get(ordinal),
                Payload::Native(Some(UiValue::Object(fields))) => self
                    .image
                    .bundle
                    .string(binder.symbol)
                    .and_then(|name| fields.get(name)),
                Payload::Native(Some(value)) if ordinal == 0 => Some(*value),
                _ => None,
            }?;
            self.captures
                .insert((frame, OP_LOAD_PARAM, slot), value.clone());
        }
        self.block(frame, index, depth)
    }

    fn block(&mut self, frame: usize, index: usize, depth: usize) -> Option<()> {
        if depth >= MAX_DEPTH {
            return None;
        }
        let owner = self.owner(frame)?;
        for (child, record) in owner.children(index) {
            self.remaining = self.remaining.checked_sub(1)?;
            match record.tag {
                rom::HANDLER | rom::ELSE_HANDLER => self.block(frame, child, depth + 1)?,
                rom::LET => {
                    for binding in owner.refs(record) {
                        let value = self.eval(frame, binding.dag)?;
                        self.captures
                            .insert((frame, OP_LOAD_STATE, binding.slot?), value);
                    }
                }
                rom::SET => {
                    let &[value, target] = owner.payload(record) else {
                        return None;
                    };
                    self.write(frame, value, &[target], false)?;
                }
                rom::EMIT if record.flags == 1 => {
                    let (&value, targets) = owner.payload(record).split_first()?;
                    self.write(frame, value, targets, true)?;
                }
                rom::EMIT => self.emit(frame, child, depth + 1)?,
                rom::IF_HANDLER => {
                    let &[dag, yes, no] = owner.payload(record) else {
                        return None;
                    };
                    let branch = match self.eval(frame, dag)? {
                        UiValue::Bool(true) => yes,
                        UiValue::Bool(false) => no,
                        _ => return None,
                    };
                    if branch != rom::NO_REF {
                        let branch = branch as usize;
                        if branch <= child || branch >= record.end {
                            return None;
                        }
                        self.block(frame, branch, depth + 1)?;
                    }
                }
                rom::MATCH_HANDLER => {
                    let &scrutinee = owner.payload(record).first()?;
                    let binding = owner
                        .refs(record)
                        .find(|binding| binding.dag == scrutinee)?;
                    let value = self.eval(frame, scrutinee)?;
                    self.captures
                        .insert((frame, OP_LOAD_STATE, binding.slot?), value);
                    for (arm, record) in owner
                        .children(child)
                        .filter(|(_, record)| record.tag == rom::HANDLER_ARM)
                    {
                        if self.eval(frame, *owner.payload(record).first()?)
                            == Some(UiValue::Bool(true))
                        {
                            self.block(frame, arm, depth + 1)?;
                            break;
                        }
                    }
                }
                _ => (),
            }
        }
        Some(())
    }

    fn emit(&mut self, frame: usize, index: usize, depth: usize) -> Option<()> {
        let owner = self.owner(frame)?;
        let record = owner.records.get(index)?;
        let name = self.image.bundle.string(record.symbol)?;
        let (args, remainder) = owner.payload(record).as_chunks::<3>();
        if !remainder.is_empty() || record.flags & !2 != 0 {
            return None;
        }
        let named = record.flags == 2;
        let component_event = self
            .image
            .component_event_name(self.frames.get(frame)?, name);
        let (projection, allows_secret, host_target) = if component_event.is_some() {
            (Projection::Local, true, None)
        } else {
            let Some(&(action, descriptor)) = self.image.actions.get(&blake3_64(name.as_bytes()))
            else {
                return Some(());
            };
            if descriptor.flags & !ACTION_FLAG_HAS_SECRET_FIELD != 0
                || (descriptor.payload_layout_hash == 0) != args.is_empty()
            {
                return None;
            }
            (
                Projection::Host,
                descriptor.flags & ACTION_FLAG_HAS_SECRET_FIELD != 0,
                Some((action, descriptor)),
            )
        };
        let mut values = SmallVec::<[Option<(u32, UiValue)>; 4]>::from_elem(None, args.len());
        for &[dag, ordinal, key] in args {
            let Some(value) = self.evaluate_with_privacy(frame, dag, projection, allows_secret)
            else {
                // Expression faults suppress the individual emission.
                return Some(());
            };
            if values
                .get_mut(ordinal as usize)?
                .replace((key, value))
                .is_some()
            {
                return None;
            }
        }
        let values: SmallVec<[_; 4]> = values.into_iter().collect::<Option<_>>()?;
        if let Some(event_name) = component_event {
            if let Some((caller, handler)) =
                self.image.forwarded_handler(self.frames, frame, event_name)
            {
                let values: SmallVec<[_; 4]> = values.into_iter().map(|(_, value)| value).collect();
                self.handler(caller, handler, Payload::Forwarded(&values), depth)?;
            }
            return Some(());
        }
        let Some((action, _descriptor)) = host_target else {
            return Some(());
        };
        let payload = if named {
            Some(UiValue::from(
                values
                    .into_iter()
                    .map(|(key, value)| Some((SmolStr::new(self.image.bundle.string(key)?), value)))
                    .collect::<Option<BTreeMap<_, _>>>()?,
            ))
        } else {
            let mut values = values.into_iter();
            let payload = values.next().map(|(_, value)| value);
            if values.next().is_some() {
                return None;
            }
            payload
        };
        self.actions.push(UiAction::Trigger {
            source: self.event.origin,
            action,
            payload,
            source_kind: self.event.source_kind,
            seat: self.event.seat,
            surface: self.event.surface,
            tx: self.event.tx,
            point: self.event.point,
            command_context: self.event.command_context.clone(),
        });
        Some(())
    }

    fn write(&mut self, frame: usize, value: u32, targets: &[u32], intent: bool) -> Option<()> {
        let Some((place, ty)) = targets
            .iter()
            .find_map(|&dag| self.place(frame, dag, intent))
        else {
            return intent.then_some(());
        };
        let host = self.store.is_host_source(place.path);
        let actual_dag = self.image.bundle.dag(value)?;
        let actual = actual_dag.result_ty;
        let actual_taint = self.image.bundle.taint(actual)?;
        let privacy = self.store.privacy(place.path)?;
        if !type_assignable_to_slot(actual, ty)
            || (actual_taint != TAINT_PUBLIC && privacy != PathPrivacy::Secret)
        {
            return None;
        }
        let allow_secret = privacy == PathPrivacy::Secret;
        let value = self.evaluate_with_privacy(frame, value, Projection::Local, allow_secret)?;
        let staged = if host {
            &mut self.host_writes
        } else {
            &mut self.locals
        };
        let value = if place.fields.is_empty() {
            value
        } else {
            let current = staged
                .get(place.path)
                .or_else(|| self.store.get(place.path))?
                .clone();
            ValueField::replace(&place.fields, current, value)?
        };
        if privacy == PathPrivacy::Secret {
            self.store
                .stage_bundle_secret_write(staged, place.path, value.clone())
                .ok()?;
        } else {
            self.store
                .stage_event_write(
                    staged,
                    crate::expr::PathAccess::whole(place.path),
                    value.clone(),
                )
                .ok()?;
        }
        if host {
            self.actions
                .push(self.event.path_edit(place.path, value, None));
        }
        Some(())
    }

    fn place(&mut self, index_of_frame: usize, id: u32, intent: bool) -> Option<(Place, u16)> {
        let frame = self.frames.get(index_of_frame)?;
        let dag = self.image.bundle.dag(id)?;
        if dag.owner != frame.owner || dag.kind != DagOwnerKind::AppComponent {
            return None;
        }
        let ops = dag.ops.as_chunks::<8>().0;
        let mut index = ops.len().checked_sub(1)?;
        let mut fields: SmallVec<[_; 2]> = SmallVec::new();
        let mut prefix = &[][..];
        let path = loop {
            let &[opcode, flags, a0, a1, b0, b1, _, _] = ops.get(index)?;
            let a = u16::from_le_bytes([a0, a1]);
            let b = u16::from_le_bytes([b0, b1]);
            match opcode {
                OP_LOAD_EXTERN if intent => {
                    let &(path, extern_flags) = self.image.externs.get(&a)?;
                    if extern_flags & EXTERN_FLAG_READONLY != 0 || !self.store.is_host_source(path)
                    {
                        return None;
                    }
                    break path;
                }
                OP_LOAD_CONTEXT | OP_LOAD_PARAM if intent => {
                    let channel = frame.channels.get(&a)?;
                    prefix = &channel.fields;
                    break self.image.path(channel.target)?;
                }
                OP_LOAD_STATE => {
                    break *self
                        .image
                        .state
                        .get(&(frame.state_scope, a))
                        .or_else(|| self.image.global_state.get(&a))?;
                }
                OP_SELECT if a == b && usize::from(a) < index => index = usize::from(a),
                OP_FIELD_OR_TUPLE_GET if flags & 7 == 1 && usize::from(a) < index => {
                    let ordinal = usize::from(b);
                    let ty = *dag.reg_types.get(usize::from(a))? & !fret_loader::NULLABLE_TYPE_BIT;
                    let name = self
                        .image
                        .fields
                        .get(&ty)
                        .and_then(|fields| fields.get(ordinal))
                        .cloned();
                    fields.push(ValueField { ordinal, name });
                    index = usize::from(a);
                }
                OP_INDEX_LIST if flags & 7 == 3 && usize::from(a) < index => {
                    let ordinal = match self.evaluate(index_of_frame, id, Projection::Index(b))? {
                        UiValue::U64(index) => usize::try_from(index).ok()?,
                        UiValue::I64(index) => usize::try_from(index).ok()?,
                        _ => return None,
                    };
                    fields.push(ValueField {
                        ordinal,
                        name: None,
                    });
                    index = usize::from(a);
                }
                _ => return None,
            }
        };
        fields.reverse();
        if !prefix.is_empty() {
            fields.insert_many(0, prefix.iter().cloned());
        }
        Some((Place { path, fields }, dag.result_ty))
    }

    fn eval(&mut self, frame: usize, id: u32) -> Option<UiValue> {
        self.evaluate_with_privacy(frame, id, Projection::Local, false)
    }

    fn evaluate(&mut self, frame: usize, id: u32, projection: Projection) -> Option<UiValue> {
        self.evaluate_with_privacy(frame, id, projection, false)
    }

    fn evaluate_with_privacy(
        &mut self,
        frame: usize,
        id: u32,
        projection: Projection,
        allow_secret: bool,
    ) -> Option<UiValue> {
        let mut cache = Values::new();
        self.eval_with(
            frame,
            id,
            &mut cache,
            &mut BTreeSet::new(),
            0,
            projection,
            allow_secret,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn eval_with(
        &mut self,
        frame: usize,
        id: u32,
        cache: &mut Values,
        pending: &mut BTreeSet<Cell>,
        depth: usize,
        projection: Projection,
        allow_secret: bool,
    ) -> Option<UiValue> {
        let slot = self.frames.get(frame)?;
        let dag = self.image.bundle.dag(id)?;
        if depth >= MAX_DEPTH
            || dag.owner != slot.owner
            || (!allow_secret && dag.taint != TAINT_PUBLIC)
            || dag.kind != DagOwnerKind::AppComponent
        {
            return None;
        }
        for source in dag.sources() {
            let key = (frame, source.opcode, source.a);
            if cache.contains_key(&key) || self.captures.contains_key(&key) {
                continue;
            }
            if let Some(&(frame, dag)) = slot.computed.get(&(source.opcode, source.a)) {
                if !pending.insert(key) {
                    return None;
                }
                let value = self.eval_with(
                    frame,
                    dag,
                    cache,
                    pending,
                    depth + 1,
                    Projection::Local,
                    allow_secret,
                )?;
                pending.remove(&key);
                cache.insert(key, value);
            }
        }
        let rtl = self
            .node
            .is_some_and(|node| super::style::layout_direction(self.tree, node) == Direction::Rtl);
        let pseudo = self
            .node
            .map_or(0, |node| event_pseudo_bits(self.tree, node));
        let input = Inputs {
            image: self.image,
            store: self.store,
            tree: self.tree,
            themes: self.themes,
            theme_path: self.theme_path,
            frame: slot,
            globals: self.globals,
            environment: self.environment,
            input_roles: self.input_roles,
            presentation_seat: self.presentation_seat,
            rtl,
            pseudo,
            index: frame,
            captures: &self.captures,
            locals: &self.locals,
            cache,
            allow_secret,
        };
        self.scratch.reset_frame();
        vm::evaluate_in_with(
            &self.image.bundle,
            id,
            &input,
            &mut vm::Scratch::Detached(self.tree, &mut self.scratch),
            |result, scratch| match projection {
                Projection::Local => result.value().to_owned_value(scratch, allow_secret).ok(),
                Projection::Host => host_value_with_privacy(
                    result.value(),
                    &self.image.fields,
                    scratch,
                    0,
                    allow_secret,
                ),
                Projection::Index(register) => result
                    .register_value(register)?
                    .as_u64()
                    .map(UiValue::U64)
                    .or_else(|| result.register_value(register)?.as_i64().map(UiValue::I64)),
            },
        )
        .ok()
        .flatten()
    }
}

pub(super) struct RecordFields<'a>(pub(super) &'a BTreeMap<u16, Vec<SmolStr>>);

impl vm::VmInputs for RecordFields<'_> {
    fn load(&self, _: vm::Source) -> Option<vm::InputValue<'_>> {
        None
    }

    fn record_field<'a>(&self, ty: u16, value: &'a UiValue, ordinal: usize) -> Option<&'a UiValue> {
        let UiValue::Object(fields) = value else {
            return None;
        };
        fields.get(
            self.0
                .get(&(ty & !fret_loader::NULLABLE_TYPE_BIT))?
                .get(ordinal)?,
        )
    }
}

pub(super) fn host_value(
    value: vm::ValueRef<'_>,
    fields: &BTreeMap<u16, Vec<SmolStr>>,
    tree: &impl vm::ResolveText,
    depth: usize,
) -> Option<UiValue> {
    host_value_inner(value, fields, tree, depth, None, false)
}

fn host_value_with_privacy(
    value: vm::ValueRef<'_>,
    fields: &BTreeMap<u16, Vec<SmolStr>>,
    tree: &impl vm::ResolveText,
    depth: usize,
    allow_secret: bool,
) -> Option<UiValue> {
    host_value_inner(value, fields, tree, depth, None, allow_secret)
}

pub(super) fn controller_value(
    value: vm::ValueRef<'_>,
    fields: &BTreeMap<u16, Vec<SmolStr>>,
    tree: &impl vm::ResolveText,
    bundle: &FretBundle,
    previous: Option<&UiValue>,
    expect_vec2: bool,
    degree_scalar: bool,
) -> Option<UiValue> {
    let base_ty = value.ty() & !fret_loader::NULLABLE_TYPE_BIT;
    if degree_scalar
        && base_ty == fret_loader::TY_NUMBER_ID
        && let Some(degrees) = value.as_f64()
        && degrees.is_finite()
    {
        return Some(UiValue::F64(degrees.to_radians()));
    }
    if expect_vec2
        && !fields.contains_key(&base_ty)
        && value.len() == Some(2)
        && matches!(
            bundle.nominal_kind(value.ty()),
            Some(fret_loader::NominalTypeKind::Tuple | fret_loader::NominalTypeKind::Struct)
        )
        && let (Some(x), Some(y)) = (
            value.field(0).and_then(super::style::number),
            value.field(1).and_then(super::style::number),
        )
    {
        return Some(UiValue::Vec2([x, y]));
    }
    host_value_inner(value, fields, tree, 0, previous, false)
}

fn host_value_inner(
    value: vm::ValueRef<'_>,
    fields: &BTreeMap<u16, Vec<SmolStr>>,
    tree: &impl vm::ResolveText,
    depth: usize,
    previous: Option<&UiValue>,
    allow_secret: bool,
) -> Option<UiValue> {
    if depth >= MAX_DEPTH {
        return None;
    }
    if let Some(length) = value.as_length() {
        return length.to_core(1.0).map(UiValue::Length);
    }
    if let Some(vm::SizeValue::Simple(vm::SizeAtom::Length(length))) = value.as_size() {
        return length.to_core(1.0).map(UiValue::Length);
    }
    if let Some(color) = value.as_color() {
        return Some(UiValue::Color(color));
    }
    if (allow_secret || value.taint() == TAINT_PUBLIC)
        && let Some(names) = fields.get(&(value.ty() & !fret_loader::NULLABLE_TYPE_BIT))
        && value.len() == Some(names.len())
    {
        if let Some(UiValue::Object(previous)) = previous
            && previous.len() == names.len()
            && names.iter().enumerate().all(|(i, name)| {
                value
                    .field(i)
                    .zip(previous.get(name))
                    .is_some_and(|(value, old)| {
                        host_value_inner(value, fields, tree, depth + 1, Some(old), allow_secret)
                            .as_ref()
                            == Some(old)
                    })
            })
        {
            return Some(UiValue::Object(previous.clone()));
        }
        return names
            .iter()
            .enumerate()
            .map(|(i, name)| {
                Some((
                    name.clone(),
                    host_value_inner(value.field(i)?, fields, tree, depth + 1, None, allow_secret)?,
                ))
            })
            .collect::<Option<BTreeMap<_, _>>>()
            .map(UiValue::from);
    }
    if !fields.is_empty()
        && (allow_secret || value.taint() == TAINT_PUBLIC)
        && value.is_list_or_tuple()
        && let Some(len) = value.len()
    {
        if let Some(UiValue::List(previous)) = previous
            && previous.len() == len
            && (0..len).all(|i| {
                value.field(i).is_some_and(|item| {
                    host_value_inner(
                        item,
                        fields,
                        tree,
                        depth + 1,
                        Some(&previous[i]),
                        allow_secret,
                    )
                    .as_ref()
                        == Some(&previous[i])
                })
            })
        {
            return Some(UiValue::List(previous.clone()));
        }
        return (0..len)
            .map(|i| host_value_inner(value.field(i)?, fields, tree, depth + 1, None, allow_secret))
            .collect::<Option<Vec<_>>>()
            .map(|items| UiValue::List(items.into()));
    }
    if !fields.is_empty()
        && let Some((variant, payload)) = value.as_enum_variant(allow_secret)
    {
        let tag = UiValue::U64(u64::from(variant));
        return match payload {
            None => Some(tag),
            Some(payload) => Some(UiValue::List(
                [
                    tag,
                    host_value_inner(payload, fields, tree, depth + 1, None, allow_secret)?,
                ]
                .into(),
            )),
        };
    }
    if let Some(previous @ (UiValue::Str(_) | UiValue::List(_))) = previous
        && value.taint() == TAINT_PUBLIC
        && value.matches_stored(tree, previous)
    {
        return Some(previous.clone());
    }
    value.to_owned_value(tree, allow_secret).ok()
}

struct Place {
    path: PathId,
    fields: SmallVec<[ValueField; 2]>,
}

struct Inputs<'a> {
    image: &'a Image,
    store: &'a DataStore,
    tree: &'a UiTree,
    themes: &'a ThemeScopes,
    theme_path: &'a [usize],
    frame: &'a Frame,
    globals: &'a BTreeMap<u16, UiValue>,
    environment: Option<SurfaceEnvironment>,
    input_roles: &'a [(SmolStr, SeatId)],
    presentation_seat: SeatId,
    rtl: bool,
    pseudo: u16,
    index: usize,
    captures: &'a Values,
    locals: &'a StagedWrites,
    cache: &'a Values,
    allow_secret: bool,
}

impl<'a> Inputs<'a> {
    fn token(&self, schema: u16, slot: u16) -> Option<pools::Token> {
        let names = self
            .theme_path
            .iter()
            .filter_map(|scope| self.themes.get(scope))
            .flat_map(|themes| themes.iter().rev())
            .chain(&self.image.inherited_themes);
        for &name in names {
            if let Some(value) = self
                .image
                .pools
                .themes
                .get(&name)
                .filter(|theme| theme.schema == schema)
                .and_then(|theme| theme.values.get(&slot))
            {
                return Some(*value);
            }
        }
        self.image.pools.value(schema, slot, None)
    }
}

impl vm::VmInputs for Inputs<'_> {
    fn load(&self, source: vm::Source) -> Option<vm::InputValue<'_>> {
        let vm::Source {
            opcode, a, b, ty, ..
        } = source;
        let frame = self.frame;
        let key = (self.index, opcode, a);
        let value = if let Some(value) = self.captures.get(&key).or_else(|| self.cache.get(&key)) {
            vm::Input::Stored(value)
        } else {
            match opcode {
                OP_LOAD_EXTERN => {
                    let Some(&(path, flags)) = self.image.externs.get(&a) else {
                        return (ty & fret_loader::NULLABLE_TYPE_BIT != 0
                            && self.image.bundle.taint(ty) == Some(TAINT_PUBLIC))
                        .then_some(vm::InputValue {
                            ty,
                            value: vm::Input::Ui(&UiValue::Null),
                        });
                    };
                    let privacy = self.store.privacy(path)?;
                    let taint = self.image.bundle.taint(ty)?;
                    let expected = if flags & EXTERN_FLAG_IS_OUTER_SECRET != 0 {
                        TAINT_OUTER_SECRET
                    } else if flags & EXTERN_FLAG_CONTAINS_SECRET != 0 {
                        TAINT_CONTAINS_SECRET
                    } else {
                        TAINT_PUBLIC
                    };
                    if taint != expected
                        || (privacy == PathPrivacy::Secret) != (expected != TAINT_PUBLIC)
                        || (!self.allow_secret && expected != TAINT_PUBLIC)
                    {
                        return None;
                    }
                    match self.store.get(path) {
                        Some(value) => vm::Input::Ui(value),
                        None if ty & fret_loader::NULLABLE_TYPE_BIT != 0
                            && expected == TAINT_PUBLIC =>
                        {
                            vm::Input::Ui(&UiValue::Null)
                        }
                        None => return None,
                    }
                }
                OP_LOAD_PARAM if frame.host_parameters.contains(&a) => {
                    vm::Input::Ui(frame.parameters.get(&a)?)
                }
                OP_LOAD_PARAM => vm::Input::Stored(
                    self.image
                        .backing
                        .get(&(frame.state_scope, a))
                        .and_then(|&path| self.locals.get(path).or_else(|| self.store.get(path)))
                        .or_else(|| frame.parameters.get(&a))?,
                ),
                OP_LOAD_CONTEXT => vm::Input::Stored(frame.contexts.get(&a)?),
                OP_LOAD_STATE => vm::Input::Stored(
                    if let Some(&path) = self
                        .image
                        .state
                        .get(&(frame.state_scope, a))
                        .or_else(|| self.image.global_state.get(&a))
                    {
                        self.locals.get(path).or_else(|| self.store.get(path))?
                    } else {
                        frame.values.get(&a).or_else(|| self.globals.get(&a))?
                    },
                ),
                OP_IS_PROVIDED => vm::Input::Bits(u64::from(frame.provided.contains(&a))),
                OP_LOAD_TOKEN if a < 2 => vm::Input::Bits(crate::environment::builtin_token(
                    self.environment,
                    a,
                    b,
                    self.rtl,
                    self.tree.reduced_motion(),
                )?),
                OP_LOAD_TOKEN => {
                    let token = self.token(a, b)?;
                    match token.tag {
                        0 => vm::Input::PremultipliedColor(token.words.map(f32::from_bits)),
                        9 => vm::Input::Text(self.image.bundle.string(token.words[0])?),
                        _ => vm::Input::Bits(token.bits()),
                    }
                }
                OP_LOAD_PSEUDO_STATE => vm::Input::Bits(u64::from(self.pseudo & a == a)),
                _ => return None,
            }
        };
        Some(vm::InputValue { ty, value })
    }

    fn record_field<'v>(&self, ty: u16, value: &'v UiValue, ordinal: usize) -> Option<&'v UiValue> {
        let key = self
            .image
            .fields
            .get(&(ty & !fret_loader::NULLABLE_TYPE_BIT))?
            .get(ordinal)?;
        let UiValue::Object(fields) = value else {
            return None;
        };
        fields.get(key)
    }

    fn viewport(&self) -> Option<fret_core::layout::ViewportMetrics> {
        self.environment.map(|env| env.viewport)
    }

    fn localize(
        &self,
        request: vm::LocaleRequest<'_>,
        writer: &mut vm::TextScratch<'_, '_>,
    ) -> Option<vm::Localized> {
        super::localize::format(
            &self.image.bundle,
            self.store,
            self.input_roles,
            self.presentation_seat,
            request,
            writer,
        )
    }

    fn density(&self) -> f32 {
        self.environment.map_or(1.0, |env| env.scale)
    }

    fn allow_mod_hdr_headroom(&self) -> bool {
        self.image.allow_mod_hdr_headroom
    }
}

fn event_pseudo_bits(tree: &UiTree, id: NodeId) -> u16 {
    super::style::pseudo_bits_for_node(tree, id, PseudoState::empty())
}

#[cfg(all(test, feature = "source"))]
mod tests {
    use fret_core::{ChangeSource, EventKind, UiAction, UiTree};

    use crate::{DataStore, UiValue, parse_blueprint, patch::MountOptions};

    #[test]
    fn keyed_row_handler_reads_staged_component_state() {
        let source = r#"@fret(1)
action report(Int) = "report"
export component Main() {
    state count: Int = 0
    out clicks: Int = count
    col {
        for key in [1u64] key key {
            button {
                on click => {
                    set count = count + 1
                    emit report(count)
                }
            }
        }
    }
}
"#;
        let module = parse_blueprint(source).unwrap().compile(&[]).unwrap();
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let mut mount = module
            .mount(&mut tree, &mut store, "Main", MountOptions::default())
            .unwrap();
        let button = mount
            .live_nodes()
            .find(|&node| mount.tag(node) == Some("button"))
            .unwrap();
        for expected in 1..=2 {
            assert!(tree.trigger(button, &EventKind::Click, ChangeSource::Programmatic));
            let actions: Vec<_> = store
                .publish_frame(&mut tree, [&mut mount])
                .unwrap()
                .into_actions()
                .collect();
            assert!(
                matches!(
                    actions.as_slice(),
                    [UiAction::Trigger { payload: Some(UiValue::I64(count)), .. }] if *count == expected
                ),
                "{actions:?}"
            );
            assert_eq!(mount.output("clicks"), Some(&UiValue::I64(expected)));
        }
    }
}
