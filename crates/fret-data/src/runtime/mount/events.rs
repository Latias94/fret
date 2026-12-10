//! Authored event routes for verified App ROM and the store's frame publication.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, PoisonError, RwLock, Weak},
};

use fret_core::{ActionId, AuthoredEvent, EventKind, NodeId, UiAction, WriteBinding};
use fret_loader::{
    ActionDesc, DagOwnerKind, OP_FIELD_OR_TUPLE_GET, OP_INDEX_LIST, OP_IS_PROVIDED,
    OP_LOAD_CONTEXT, OP_LOAD_EXTERN, OP_LOAD_PARAM, OP_LOAD_STATE, OP_SELECT, TAINT_PUBLIC,
    blake3_64, type_assignable_to_slot,
};
use smallvec::SmallVec;
use smol_str::SmolStr;

use crate::{
    MountId, PathId, PathPrivacy,
    store::{DroppedMounts, MountToken, StagedWrites, ValueField, next_id},
};

use super::{
    BundleError, DataStore, FretBundle, Instance, LiveBinding, MountedBundle, UiTree, UiValue,
    WriteChannel, WriteTarget, rom, vm,
};

type Effects = SmallVec<[UiAction; 4]>;
type Cell = (usize, u8, u16);
type Values = BTreeMap<Cell, UiValue>;
type Lenses = BTreeMap<WriteTarget, BTreeMap<SmallVec<[ValueField; 2]>, PathId>>;

const MAX_OPERATIONS: usize = 1024;
const MAX_DEPTH: usize = 96;

pub(super) struct Scope {
    token: MountToken,
    dropped: Weak<DroppedMounts>,
    _lifetime: Arc<()>,
    image: Arc<Image>,
}

impl Drop for Scope {
    fn drop(&mut self) {
        if let Some(dropped) = self.dropped.upgrade() {
            dropped.push(self.token, std::iter::empty());
        }
    }
}

#[derive(Debug)]
struct Image {
    bundle: FretBundle,
    rom: Arc<rom::Templates>,
    externs: BTreeMap<u16, (PathId, bool)>,
    actions: BTreeMap<u64, (ActionId, ActionDesc)>,
    fields: Arc<BTreeMap<u16, Vec<SmolStr>>>,
    globals: RwLock<BTreeMap<u16, UiValue>>,
    global_state: BTreeMap<u16, PathId>,
    state: BTreeMap<(usize, u16), PathId>,
    backing: BTreeMap<(usize, u16), PathId>,
    lenses: Lenses,
    frames: RwLock<Vec<Frame>>,
}

impl Image {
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

#[derive(Debug, Default)]
struct Frame {
    owner: u16,
    caller: Option<(usize, usize)>,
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
    image: Arc<Image>,
    frame: usize,
    handler: usize,
    signature: Option<Vec<(Option<SmolStr>, u16)>>,
    readbacks: Arc<BTreeMap<SmolStr, (usize, u32)>>,
}

pub(super) struct Site {
    pub(super) node: usize,
    pub(super) frame: usize,
    pub(super) body: usize,
    pub(super) native: Option<u16>,
}

impl MountedBundle {
    #[cfg(feature = "source")]
    pub(crate) fn bind_event_input(
        &self,
        tree: &mut UiTree,
        store: &DataStore,
        input_mount: MountToken,
    ) {
        if let Some(scope) = &self.event_scope {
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

    pub(super) fn activate_events(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
    ) -> Result<(), BundleError> {
        let needs_scope = self.nodes.iter().any(|node| {
            node.writebacks.iter().any(|(_, write)| {
                !matches!(write.target, WriteTarget::Extern(_)) || !write.fields.is_empty()
            })
        });
        if self.event_sites.is_empty() && !needs_scope && self.bus.externs.is_empty() {
            self.install_write_bindings(tree);
            return Ok(());
        }
        let bus = self.bundle.host_bus().ok_or(rom::INVALID)?;
        let mut sites = BTreeMap::<
            NodeId,
            (
                usize,
                Vec<(EventKind, usize, usize, Option<Vec<(Option<SmolStr>, u16)>>)>,
            ),
        >::new();
        for &Site {
            node,
            frame,
            body,
            native,
        } in &self.event_sites
        {
            let owner = &self.rom.owners[&self.instances[frame].owner];
            let (_, handlers) = sites
                .entry(self.nodes[node].node)
                .or_insert_with(|| (node, Vec::new()));
            for (handler, record) in owner
                .children(body)
                .filter(|(_, record)| record.tag == rom::ON)
            {
                let name = self.bundle.string(record.symbol).ok_or(rom::INVALID)?;
                let kind = EventKind::named(name);
                if !handlers.iter().any(|(prior, ..)| *prior == kind) {
                    let signature = native
                        .map(|callee| self.event_signature(callee, name))
                        .transpose()?;
                    handlers.push((kind, frame, handler, signature));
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
        for external in self.bus.externs.values() {
            store.retain_bundle_extern(token, external.path, external.contract.clone());
        }
        let mut state = BTreeMap::new();
        let mut backing = BTreeMap::new();
        for (index, instance) in self.instances.iter().enumerate() {
            if let Some(owner) = self.rom.owners.get(&instance.owner) {
                for binding in owner
                    .records
                    .iter()
                    .filter(|r| r.tag == rom::STATE)
                    .flat_map(|r| owner.refs(r))
                {
                    if let Some(slot) = binding.slot
                        && let Some(value) = instance.values.get(&slot)
                        && binding.taint == TAINT_PUBLIC
                    {
                        let path = store.allocate_bundle_state(token, value.clone());
                        state.insert((index, slot), path);
                    }
                }
            }
            for (&slot, channel) in &instance.channels {
                if channel.target
                    == (WriteTarget::Backing {
                        instance: index,
                        slot,
                    })
                    && let Some(value) = instance.parameters.get(&slot)
                {
                    backing.insert(
                        (index, slot),
                        store.allocate_bundle_state(token, value.clone()),
                    );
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
                if binding.taint == TAINT_PUBLIC
                    && let Some(slot) = binding.slot
                    && let Some(value) = self.globals.get(&slot)
                {
                    global_state.insert(slot, store.allocate_bundle_state(token, value.clone()));
                }
            }
        }
        let has_handlers = sites.values().any(|(_, handlers)| !handlers.is_empty());
        let mut image = Image {
            bundle: self.bundle.clone(),
            rom: self.rom.clone(),
            externs: self
                .bus
                .externs
                .iter()
                .map(|(&slot, external)| (slot, (external.path, external.descriptor.flags == 0)))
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
        };
        for channel in self
            .nodes
            .iter()
            .flat_map(|node| node.writebacks.iter().map(|(_, channel)| channel))
        {
            if !channel.fields.is_empty()
                && let Some(base) = image.path(channel.target)
            {
                let paths = image.lenses.entry(channel.target).or_default();
                if !paths.contains_key(&channel.fields)
                    && let Some(path) =
                        store.allocate_value_lens(token, base, channel.fields.clone())
                {
                    paths.insert(channel.fields.clone(), path);
                }
            }
        }
        let image = Arc::new(image);
        let lifetime = Arc::new(());
        for (node, (retained_index, handlers)) in sites {
            let readbacks = Arc::new(
                self.nodes[retained_index]
                    .props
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
            let routes = handlers
                .into_iter()
                .map(|(kind, frame, handler, signature)| BundleEventRoute {
                    kind,
                    image: image.clone(),
                    frame,
                    handler,
                    signature,
                    readbacks: readbacks.clone(),
                });
            store.install_bundle_events(tree, node, token, &lifetime, routes);
        }
        self.event_scope = Some(Scope {
            token,
            dropped,
            _lifetime: lifetime,
            image,
        });
        self.install_write_bindings(tree);
        store.retain_published_mount(token);
        Ok(())
    }

    pub(super) fn deactivate_events(&mut self, tree: &mut UiTree, store: &mut DataStore) {
        if let Some(scope) = self.event_scope.take() {
            for Site { node, .. } in &self.event_sites {
                store.retire_node_events(tree, self.nodes[*node].node);
            }
            store.remove_mount(scope.token);
        }
    }

    fn event_signature(
        &self,
        callee: u16,
        name: &str,
    ) -> Result<Vec<(Option<SmolStr>, u16)>, BundleError> {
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
                if self.bundle.taint(ty) != Some(TAINT_PUBLIC) {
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
        store.get(
            *self
                .event_scope
                .as_ref()?
                .image
                .backing
                .get(&(index, slot))?,
        )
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
        if let Some(scope) = &self.event_scope {
            let mut frames = scope
                .image
                .frames
                .write()
                .unwrap_or_else(PoisonError::into_inner);
            if frames.is_empty() {
                return;
            }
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
        }
    }
}

impl BundleEventRoute {
    pub(crate) fn kind(&self) -> &EventKind {
        &self.kind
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
        let mut script = Script {
            image: &self.image,
            frames: &frames,
            globals: &globals,
            store,
            event,
            scratch: UiTree::new(),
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
        let mut before_script = Script {
            image: &self.image,
            frames: &frames,
            globals: &globals,
            store,
            event,
            scratch: UiTree::new(),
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
    event: &'a AuthoredEvent,
    scratch: UiTree,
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
            ([(None, ty)], Some(value)) => vm::accepts_ui(&self.image.bundle, &fields, *ty, value)
                .then(|| smallvec::smallvec![value.clone()]),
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
        let projection = if name.starts_with("self::") {
            Projection::Local
        } else {
            Projection::Host
        };
        let mut values = SmallVec::<[Option<(u32, UiValue)>; 4]>::from_elem(None, args.len());
        for &[dag, ordinal, key] in args {
            let Some(value) = self.evaluate(frame, dag, projection) else {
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
        if let Some(name) = name.strip_prefix("self::") {
            let Some((caller, call)) = self.frames.get(frame)?.caller else {
                return Some(());
            };
            let owner = self.owner(caller)?;
            if let Some(handler) = owner
                .children(call)
                .filter(|(_, r)| r.tag == rom::NODE_BODY)
                .flat_map(|(body, _)| owner.children(body))
                .find(|(_, r)| r.tag == rom::ON && self.image.bundle.string(r.symbol) == Some(name))
                .map(|(handler, _)| handler)
            {
                let values: SmallVec<[_; 4]> = values.into_iter().map(|(_, value)| value).collect();
                self.handler(caller, handler, Payload::Forwarded(&values), depth)?;
            }
            return Some(());
        }
        let Some(&(action, descriptor)) = self.image.actions.get(&blake3_64(name.as_bytes()))
        else {
            return Some(());
        };
        if descriptor.flags != 0 || (descriptor.payload_layout_hash == 0) != values.is_empty() {
            return None;
        }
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
        let actual = self.image.bundle.dag(value)?.result_ty;
        if !type_assignable_to_slot(actual, ty)
            || self.store.privacy(place.path) != Some(PathPrivacy::Public)
        {
            return None;
        }
        let value = self.eval(frame, value)?;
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
        self.store
            .stage_event_write(
                staged,
                crate::expr::PathAccess::whole(place.path),
                value.clone(),
            )
            .ok()?;
        if host {
            self.actions
                .push(self.event.path_edit(place.path, value, None));
        }
        Some(())
    }

    fn place(&mut self, index_of_frame: usize, id: u32, intent: bool) -> Option<(Place, u16)> {
        let frame = self.frames.get(index_of_frame)?;
        let dag = self.image.bundle.dag(id)?;
        if dag.owner != frame.owner
            || dag.taint != TAINT_PUBLIC
            || dag.kind != DagOwnerKind::AppComponent
        {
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
                    let &(path, writable) = self.image.externs.get(&a)?;
                    if !writable || !self.store.is_host_source(path) {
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
                        .get(&(index_of_frame, a))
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
        self.evaluate(frame, id, Projection::Local)
    }

    fn evaluate(&mut self, frame: usize, id: u32, projection: Projection) -> Option<UiValue> {
        let mut cache = Values::new();
        self.eval_with(frame, id, &mut cache, &mut BTreeSet::new(), 0, projection)
    }

    fn eval_with(
        &mut self,
        frame: usize,
        id: u32,
        cache: &mut Values,
        pending: &mut BTreeSet<Cell>,
        depth: usize,
        projection: Projection,
    ) -> Option<UiValue> {
        let slot = self.frames.get(frame)?;
        let dag = self.image.bundle.dag(id)?;
        if depth >= MAX_DEPTH
            || dag.owner != slot.owner
            || dag.taint != TAINT_PUBLIC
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
                let value =
                    self.eval_with(frame, dag, cache, pending, depth + 1, Projection::Local)?;
                pending.remove(&key);
                cache.insert(key, value);
            }
        }
        let input = Inputs {
            image: self.image,
            store: self.store,
            frame: slot,
            globals: self.globals,
            index: frame,
            captures: &self.captures,
            locals: &self.locals,
            cache,
        };
        let result = vm::evaluate(&self.image.bundle, id, &input, &mut self.scratch).ok()?;
        match projection {
            Projection::Local => result.value().to_owned_value(&self.scratch, false).ok(),
            Projection::Host => host_value(result.value(), &self.image.fields, &self.scratch, 0),
            Projection::Index(register) => result
                .register_value(register)?
                .as_u64()
                .map(UiValue::U64)
                .or_else(|| result.register_value(register)?.as_i64().map(UiValue::I64)),
        }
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
    tree: &UiTree,
    depth: usize,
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
    if let Some(names) = fields.get(&(value.ty() & !fret_loader::NULLABLE_TYPE_BIT))
        && value.len() == Some(names.len())
    {
        return names
            .iter()
            .enumerate()
            .map(|(i, name)| {
                Some((
                    name.clone(),
                    host_value(value.field(i)?, fields, tree, depth + 1)?,
                ))
            })
            .collect::<Option<BTreeMap<_, _>>>()
            .map(UiValue::from);
    }
    value.to_owned_value(tree, false).ok()
}

struct Place {
    path: PathId,
    fields: SmallVec<[ValueField; 2]>,
}

struct Inputs<'a> {
    image: &'a Image,
    store: &'a DataStore,
    frame: &'a Frame,
    globals: &'a BTreeMap<u16, UiValue>,
    index: usize,
    captures: &'a Values,
    locals: &'a StagedWrites,
    cache: &'a Values,
}

impl vm::VmInputs for Inputs<'_> {
    fn load(&self, source: vm::Source) -> Option<vm::InputValue<'_>> {
        let vm::Source { opcode, a, ty, .. } = source;
        let frame = self.frame;
        let key = (self.index, opcode, a);
        let value = if let Some(value) = self.captures.get(&key).or_else(|| self.cache.get(&key)) {
            vm::Input::Stored(value)
        } else {
            match opcode {
                OP_LOAD_EXTERN => {
                    let &(path, _) = self.image.externs.get(&a)?;
                    if self.store.privacy(path) != Some(PathPrivacy::Public) {
                        return None;
                    }
                    vm::Input::Ui(self.store.get(path)?)
                }
                OP_LOAD_PARAM if frame.host_parameters.contains(&a) => {
                    vm::Input::Ui(frame.parameters.get(&a)?)
                }
                OP_LOAD_PARAM => vm::Input::Stored(
                    self.image
                        .backing
                        .get(&(self.index, a))
                        .and_then(|&path| self.locals.get(path).or_else(|| self.store.get(path)))
                        .or_else(|| frame.parameters.get(&a))?,
                ),
                OP_LOAD_CONTEXT => vm::Input::Stored(frame.contexts.get(&a)?),
                OP_LOAD_STATE => vm::Input::Stored(
                    if let Some(&path) = self
                        .image
                        .state
                        .get(&(self.index, a))
                        .or_else(|| self.image.global_state.get(&a))
                    {
                        self.locals.get(path).or_else(|| self.store.get(path))?
                    } else {
                        frame.values.get(&a).or_else(|| self.globals.get(&a))?
                    },
                ),
                OP_IS_PROVIDED => vm::Input::Bits(u64::from(frame.provided.contains(&a))),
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
}
