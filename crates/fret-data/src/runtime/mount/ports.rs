//! Links lexical output reads to component slots and controller values.

use rustc_hash::{FxHashMap, FxHashSet};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Mutex, PoisonError},
};

use fret_loader::{
    NULLABLE_TYPE_BIT, OP_LOAD_CONTEXT, OP_LOAD_PARAM, OP_LOAD_STATE, TAINT_PUBLIC, TY_BOOL_ID,
    TY_INT_ID, TY_NUMBER_ID, TY_STRING_ID, type_assignable_to_slot,
};
use smallvec::SmallVec;
use smol_str::SmolStr;

use super::{
    Binding, BundleError, DataStore, Guard, LiveBinding, MountedBundle, NodeId, UiTree, UiValue,
    events, mount_error, rom, style, vm,
};
use crate::{PathId, schema::OutputOwner, store::MountToken};

type Slot = (usize, u8, u16);
pub(super) type PortSlot = (usize, u16);

pub(super) struct Read {
    pub(super) instance: usize,
    pub(super) output: Output,
    pub(super) ty: u16,
    pub(super) guards: SmallVec<[Guard; 2]>,
}

pub(super) struct Port {
    pub(super) slot: u16,
    pub(super) output: Output,
    pub(super) ty: u16,
}

pub(super) enum Output {
    Component(Binding),
    Native(Native),
}

impl Output {
    fn native(&self) -> Option<&Native> {
        match self {
            Self::Component(_) => None,
            Self::Native(native) => Some(native),
        }
    }
}

pub(super) struct Native {
    node: usize,
    name: SmolStr,
    inputs: SmallVec<[(bool, usize); 2]>,
    paths: Option<[PathId; 2]>,
    prior_sample: Option<NativeSample>,
}

struct NativeSample {
    value: UiValue,
    observed: Option<UiValue>,
}

impl Native {
    pub(super) fn reads<'a>(
        &'a self,
        mount: &'a MountedBundle,
    ) -> impl Iterator<Item = (usize, u32)> + 'a {
        self.inputs.iter().flat_map(move |&(_, index)| {
            let property = &mount.nodes[self.node].props[index];
            std::iter::once((property.instance, property.binding.dag)).chain(
                property
                    .guards
                    .iter()
                    .map(|guard| (guard.instance, guard.dag)),
            )
        })
    }

    pub(super) fn paths(&self) -> impl Iterator<Item = PathId> {
        self.paths.into_iter().flatten()
    }

    fn sample<'a>(&'a self, store: &'a DataStore) -> Option<(&'a UiValue, Option<&'a UiValue>)> {
        if let Some([value, observed]) = self.paths {
            let read = |path| {
                store
                    .is_initialized(path)
                    .then(|| store.public_value(path))
                    .flatten()
            };
            return Some((read(value)?, read(observed)));
        }
        self.prior_sample
            .as_ref()
            .map(|sample| (&sample.value, sample.observed.as_ref()))
    }

    fn value(
        &self,
        mount: &MountedBundle,
        store: &DataStore,
        tree: &mut UiTree,
        ty: u16,
    ) -> UiValue {
        self.value_with_inputs(
            mount,
            store,
            &mut vm::Scratch::Live(tree),
            ty,
            (mount.environment, None),
        )
    }

    fn value_with_inputs(
        &self,
        mount: &MountedBundle,
        store: &DataStore,
        tree: &mut vm::Scratch<'_>,
        ty: u16,
        (environment, values): (Option<crate::SurfaceEnvironment>, Option<&ProbeValues>),
    ) -> UiValue {
        let node = &mount.nodes[self.node];
        let authored = self.inputs.iter().rev().find_map(|&(live, index)| {
            let property = &node.props[index];
            if !property.guards.iter().all(|guard| {
                if style::container_condition(&mount.bundle, guard.dag) {
                    return false;
                }
                let inputs = style::Inputs::app(
                    mount,
                    store,
                    Some(guard.instance),
                    Some(self.node),
                    Some(tree.tree()),
                )
                .with_structure_inputs(environment, values);
                vm::evaluate_in_with(&mount.bundle, guard.dag, &inputs, tree, |result, _| {
                    result.value().as_bool()
                })
                .ok()
                .flatten()
                    == Some(guard.sense)
            }) {
                return None;
            }
            let inputs = style::Inputs::app(
                mount,
                store,
                Some(property.instance),
                Some(self.node),
                Some(tree.tree()),
            )
            .with_structure_inputs(environment, values);
            Some((
                live,
                style::owned_in(&mount.bundle, property.binding.dag, &inputs, tree),
            ))
        });
        let sample = self.sample(store);
        let value = match &authored {
            Some((true, observed)) => sample.filter(|(_, sampled)| *sampled == observed.as_ref()),
            _ => sample,
        }
        .map(|(value, _)| value.clone())
        .or_else(|| authored.and_then(|(_, value)| value));
        value
            .and_then(|value| mount.native_output_value(ty, &value))
            .unwrap_or(match ty {
                TY_BOOL_ID => UiValue::Bool(false),
                _ => UiValue::Null,
            })
    }
}

pub(super) type ProbeSlot = (Option<usize>, u8, u16);
pub(super) type ProbeValues = FxHashMap<ProbeSlot, UiValue>;

#[derive(Default)]
pub(super) struct BranchProbe {
    order: Vec<(ProbeSlot, Value)>,
    values: Mutex<ProbeValues>,
}

impl BranchProbe {
    pub(super) fn new(mount: &MountedBundle, dags: &[(usize, u32)]) -> Result<Self, BundleError> {
        if dags.is_empty() {
            return Ok(Self::default());
        }
        let globals: FxHashMap<_, _> = mount
            .rom
            .globals
            .iter()
            .flat_map(|id| {
                let owner = &mount.rom.owners[id];
                let declaration = &owner.records[0];
                (declaration.tag != rom::STATE && declaration.tag != rom::EXTERN)
                    .then(|| owner.refs(declaration))
                    .into_iter()
                    .flatten()
                    .filter_map(|binding| Some((binding.slot?, binding)))
            })
            .collect();
        enum Step {
            Dag(Option<usize>, u32),
            Load(ProbeSlot),
            Finish(ProbeSlot, Value),
        }
        let mut pending: Vec<_> = dags
            .iter()
            .map(|&(frame, dag)| Step::Dag(Some(frame), dag))
            .collect();
        let mut visiting = FxHashSet::default();
        let mut settled = FxHashSet::default();
        let mut order = Vec::new();
        while let Some(step) = pending.pop() {
            match step {
                Step::Dag(frame, dag) => {
                    let dag = mount.bundle.dag(dag).ok_or(rom::INVALID)?;
                    pending.extend(dag.sources().filter_map(|source| {
                        matches!(
                            source.opcode,
                            OP_LOAD_PARAM | OP_LOAD_STATE | OP_LOAD_CONTEXT
                        )
                        .then_some(Step::Load((
                            frame,
                            source.opcode,
                            source.a,
                        )))
                    }));
                }
                Step::Load((frame, opcode, slot)) => {
                    let read = frame
                        .filter(|_| opcode == OP_LOAD_PARAM)
                        .and_then(|frame| mount.port_schedule.read(frame, slot));
                    let local = frame.and_then(|frame| {
                        let instance = &mount.instances[frame];
                        match opcode {
                            OP_LOAD_PARAM if read.is_some() => Some(Value::Output),
                            OP_LOAD_PARAM => {
                                instance
                                    .actuals
                                    .iter()
                                    .find_map(|&(source, target, binding)| {
                                        (target == slot).then_some(Value::Actual(source, binding))
                                    })
                            }
                            _ => instance.live_bindings.iter().find_map(|&binding| {
                                let target = match binding {
                                    LiveBinding::Value(binding) => (OP_LOAD_STATE, binding.slot),
                                    LiveBinding::Context { slot, .. } => {
                                        (OP_LOAD_CONTEXT, Some(slot))
                                    }
                                };
                                (target == (opcode, Some(slot))).then_some(Value::Live(binding))
                            }),
                        }
                    });
                    let (frame, value) = if let Some(value) = local {
                        (frame, value)
                    } else if opcode == OP_LOAD_STATE
                        && let Some(&binding) = globals.get(&slot)
                    {
                        (None, Value::Live(LiveBinding::Value(binding)))
                    } else {
                        continue;
                    };
                    let key = (frame, opcode, slot);
                    if settled.contains(&key) {
                        continue;
                    }
                    if !visiting.insert(key) {
                        return Err(mount_error("E216", "cyclic structural dependency"));
                    }
                    pending.push(Step::Finish(key, value));
                    if let Some(frame) = frame {
                        pending.extend(
                            value
                                .dags(mount, frame, read)
                                .into_iter()
                                .map(|(frame, dag)| Step::Dag(Some(frame), dag)),
                        );
                        pending.extend(
                            Value::output_slot(read).map(|(frame, opcode, slot)| {
                                Step::Load((Some(frame), opcode, slot))
                            }),
                        );
                    } else if let Value::Live(LiveBinding::Value(binding)) = value {
                        pending.push(Step::Dag(None, binding.dag));
                    }
                }
                Step::Finish(key, value) => {
                    visiting.remove(&key);
                    settled.insert(key);
                    order.push((key, value));
                }
            }
        }
        let mut values = ProbeValues::default();
        values.reserve(order.len());
        let values = Mutex::new(values);
        if !order.is_empty() {
            drop(values.lock().unwrap_or_else(PoisonError::into_inner));
        }
        Ok(Self { order, values })
    }

    pub(super) fn matches(
        &self,
        mount: &MountedBundle,
        store: &DataStore,
        tree: &mut UiTree,
        environment: Option<crate::SurfaceEnvironment>,
    ) -> bool {
        self.with_values(
            mount,
            store,
            &mut vm::Scratch::Live(tree),
            environment,
            |tree, values| {
                let tree = tree.live().expect("live branch probe");
                mount.branches.iter().all(|branch| {
                    branch
                        .resolve(mount, store, tree, environment, values)
                        .is_ok_and(|selected| selected == branch.selected)
                })
            },
        )
    }

    pub(super) fn with_values<R>(
        &self,
        mount: &MountedBundle,
        store: &DataStore,
        tree: &mut vm::Scratch<'_>,
        environment: Option<crate::SurfaceEnvironment>,
        inspect: impl FnOnce(&mut vm::Scratch<'_>, Option<&ProbeValues>) -> R,
    ) -> R {
        if self.order.is_empty() {
            return inspect(tree, None);
        }
        let mut values = self.values.lock().unwrap_or_else(PoisonError::into_inner);
        values.clear();
        for &(key @ (frame, _, slot), value) in &self.order {
            let evaluate = |tree: &mut vm::Scratch<'_>, frame: Option<usize>, dag| {
                let scope = frame.and_then(|index| mount.instances[index].theme_parent);
                let input = style::Inputs::app(mount, store, frame, scope, Some(tree.tree()))
                    .with_structure_inputs(environment, Some(&values));
                style::owned_in(&mount.bundle, dag, &input, tree)
            };
            let next = match value {
                Value::Live(LiveBinding::Value(binding)) => evaluate(tree, frame, binding.dag),
                Value::Live(LiveBinding::Context {
                    source, binding, ..
                })
                | Value::Actual(source, binding) => evaluate(tree, Some(source), binding.dag),
                Value::Output => frame.and_then(|frame| {
                    let read = mount.port_schedule.read(frame, slot)?;
                    if read.ty & NULLABLE_TYPE_BIT != 0
                        && !read.guards.iter().all(|guard| {
                            evaluate(tree, Some(guard.instance), guard.dag)
                                .and_then(|value| value.as_bool())
                                == Some(guard.sense)
                        })
                    {
                        return None;
                    }
                    match &read.output {
                        Output::Component(binding) => values
                            .get(&(Some(read.instance), OP_LOAD_STATE, binding.slot?))
                            .cloned(),
                        Output::Native(native) => Some(native.value_with_inputs(
                            mount,
                            store,
                            tree,
                            read.ty,
                            (environment, Some(&values)),
                        )),
                    }
                }),
            };
            values.insert(key, next.unwrap_or_default());
        }
        inspect(tree, Some(&values))
    }
}

#[derive(Clone, Copy)]
enum Value {
    Live(LiveBinding),
    Actual(usize, Binding),
    Output,
}

#[derive(Clone, Copy)]
pub(super) struct ValueStep {
    pub(super) target: ProbeSlot,
    value: Value,
}

impl ValueStep {
    pub(super) fn inputs(
        self,
        mount: &MountedBundle,
    ) -> impl Iterator<Item = (Option<usize>, Option<usize>, u32)> {
        let (frame, _, _) = self.target;
        let read = self.read(mount);
        let node = read.and_then(|read| match &read.output {
            Output::Native(native) => Some(native.node),
            Output::Component(_) => None,
        });
        let mut dags = SmallVec::<[_; 4]>::new();
        if let Some(frame) = frame {
            dags.extend(
                self.value
                    .dags(mount, frame, read)
                    .into_iter()
                    .map(|(source, dag)| {
                        (
                            Some(source),
                            node.or(mount.instances[source].theme_parent),
                            dag,
                        )
                    }),
            );
        } else if let Value::Live(LiveBinding::Value(binding)) = self.value {
            dags.push((None, None, binding.dag));
        }
        dags.into_iter()
    }

    fn read(self, mount: &MountedBundle) -> Option<&Read> {
        (matches!(self.value, Value::Output))
            .then(|| mount.port_schedule.read(self.target.0?, self.target.2))
            .flatten()
    }

    pub(super) fn output_slot(self, mount: &MountedBundle) -> Option<ProbeSlot> {
        let (frame, opcode, slot) = Value::output_slot(self.read(mount))?;
        Some((Some(frame), opcode, slot))
    }

    pub(super) fn native_paths(self, mount: &MountedBundle) -> impl Iterator<Item = PathId> {
        self.read(mount)
            .and_then(|read| read.output.native())
            .into_iter()
            .flat_map(Native::paths)
    }

    pub(super) fn refresh(self, mount: &mut MountedBundle, store: &DataStore, tree: &mut UiTree) {
        let (frame, opcode, slot) = self.target;
        match (frame, self.value) {
            (Some(frame), Value::Live(binding)) => mount.evaluate_live(frame, binding, store, tree),
            (Some(frame), value) => {
                let next = mount.linked_parameter(value, self.read(mount), store, tree);
                mount.instances[frame].parameters.insert(slot, next);
            }
            (None, Value::Live(LiveBinding::Value(binding))) => {
                let input = style::Inputs::app(mount, store, None, None, Some(tree));
                let next = style::owned(&mount.bundle, binding, &input, tree).unwrap_or_default();
                mount.globals.insert(slot, next);
            }
            _ => return,
        }
        mount.refresh_event_value(frame, opcode, slot);
    }
}

impl Value {
    fn dags(
        self,
        mount: &MountedBundle,
        instance: usize,
        read: Option<&Read>,
    ) -> SmallVec<[(usize, u32); 4]> {
        let mut dags = SmallVec::new();
        match self {
            Self::Live(LiveBinding::Value(binding)) => dags.push((instance, binding.dag)),
            Self::Live(LiveBinding::Context {
                source, binding, ..
            })
            | Self::Actual(source, binding) => dags.push((source, binding.dag)),
            Self::Output => {
                if let Some(read) = read {
                    if read.ty & NULLABLE_TYPE_BIT != 0 {
                        dags.extend(read.guards.iter().map(|guard| (guard.instance, guard.dag)));
                    }
                    if let Output::Native(output) = &read.output {
                        dags.extend(output.reads(mount));
                    }
                }
            }
        }
        dags
    }

    fn output_slot(read: Option<&Read>) -> Option<Slot> {
        let read = read?;
        match &read.output {
            Output::Component(binding) => Some((read.instance, OP_LOAD_STATE, binding.slot?)),
            Output::Native(_) => None,
        }
    }
}

#[derive(Default)]
pub(super) struct Schedule {
    reads: BTreeMap<PortSlot, Read>,
    ordered: Vec<(Slot, Value)>,
    native: FxHashMap<(u64, SmolStr), PortSlot>,
    structural_native: BTreeSet<PortSlot>,
}

pub(super) fn decode(
    mount: &MountedBundle,
    callee: u16,
    ports: &[u32],
) -> Result<SmallVec<[Port; 4]>, BundleError> {
    let (ports, tail) = ports.as_chunks::<3>();
    if !tail.is_empty() {
        return Err(rom::INVALID.into());
    }
    let owner = mount.rom.owners.get(&callee).ok_or(rom::INVALID)?;
    ports
        .iter()
        .map(|&[name, slot, ty]| {
            let name = mount.bundle.string(name).ok_or(rom::INVALID)?;
            let binding = owner
                .children(0)
                .filter(|(_, record)| record.tag == rom::COMPONENT_BODY)
                .flat_map(|(index, _)| owner.children(index))
                .filter(|(_, record)| record.tag == rom::OUT)
                .flat_map(|(_, record)| owner.refs(record))
                .find(|binding| {
                    binding.slot.is_some() && mount.bundle.string(binding.name) == Some(name)
                })
                .ok_or(rom::INVALID)?;
            let slot = u16::try_from(slot).map_err(|_| rom::INVALID)?;
            let ty = u16::try_from(ty).map_err(|_| rom::INVALID)?;
            let result = mount.bundle.dag(binding.dag).ok_or(rom::INVALID)?.result_ty;
            if !type_assignable_to_slot(result, ty) {
                return Err(rom::INVALID.into());
            }
            Ok(Port {
                slot,
                ty,
                output: Output::Component(binding),
            })
        })
        .collect()
}

pub(super) fn link_native(
    mount: &mut MountedBundle,
    store: &DataStore,
    tree: &mut UiTree,
    node: usize,
    payload: &[u32],
    prior: Option<&super::reload::PriorState<'_>>,
    reads: &mut BTreeMap<PortSlot, Read>,
) -> Result<(), BundleError> {
    if payload.is_empty() {
        return Ok(());
    }
    let (ports, tail) = payload.as_chunks::<3>();
    if !tail.is_empty() || mount.nodes[node].secret {
        return Err(rom::INVALID.into());
    }
    let owner = mount.nodes[node].instance;
    for &[name, slot, ty] in ports {
        let retained = &mount.nodes[node];
        let name = mount.bundle.string(name).ok_or(rom::INVALID)?;
        let slot = u16::try_from(slot).map_err(|_| rom::INVALID)?;
        let ty = u16::try_from(ty).map_err(|_| rom::INVALID)?;
        let output = crate::schema::value_output(&retained.tag, name, &mount.tags)
            .filter(|output| output.owner == OutputOwner::Controller && output.source == "root")
            .ok_or(rom::INVALID)?;
        let (kind, is_nullable) = output
            .kind
            .strip_suffix('?')
            .map_or((output.kind.as_str(), false), |base| (base, true));
        let base = match kind {
            "Bool" => TY_BOOL_ID,
            "Int" => TY_INT_ID,
            "Number" => TY_NUMBER_ID,
            "String" => TY_STRING_ID,
            "Value"
                if matches!(
                    ty & !NULLABLE_TYPE_BIT,
                    TY_BOOL_ID | TY_INT_ID | TY_NUMBER_ID | TY_STRING_ID
                ) =>
            {
                ty & !NULLABLE_TYPE_BIT
            }
            _ => return Err(rom::INVALID.into()),
        };
        if ty & !NULLABLE_TYPE_BIT != base || is_nullable && ty & NULLABLE_TYPE_BIT == 0 {
            return Err(rom::INVALID.into());
        }
        let default = crate::schema::registered_tag(&mount.tags, &retained.tag)
            .and_then(|spec| spec.ports().iter().find(|port| port.name == name))
            .and_then(|port| port.default_prop);
        let mut inputs = SmallVec::new();
        for (live, property_name) in default
            .into_iter()
            .map(|name| (false, name))
            .chain([(true, name)])
        {
            for (index, property) in retained.props.iter().enumerate().filter(|(_, property)| {
                property.directive.is_none()
                    && mount
                        .bundle
                        .string(property.binding.name)
                        .is_some_and(|name| {
                            style::property_matches(&retained.tag, name, property_name)
                        })
            }) {
                if property.binding.taint != TAINT_PUBLIC {
                    return Err(rom::INVALID.into());
                }
                inputs.push((live, index));
            }
        }
        let name = SmolStr::new(name);
        let prior_sample = prior.and_then(|prior| {
            prior
                .mount()
                .port_schedule
                .native
                .get(&(retained.identity, name.clone()))
                .and_then(|slot| prior.mount().port_schedule.reads.get(slot))
                .filter(|read| read.ty == ty)
                .and_then(|read| {
                    let (value, observed) = read.output.native()?.sample(store)?;
                    Some(NativeSample {
                        value: value.clone(),
                        observed: observed.cloned(),
                    })
                })
                .or_else(|| {
                    let previous = prior.node(retained)?;
                    let value = prior.retained_output?(previous, &name)?;
                    let observed = prior
                        .mount()
                        .active_property(store, previous, &name)
                        .cloned();
                    Some(NativeSample { value, observed })
                })
        });
        let output = Native {
            node,
            name,
            inputs,
            paths: None,
            prior_sample,
        };
        let value = output.value(mount, store, tree, ty);
        let read = Read {
            instance: owner,
            output: Output::Native(output),
            ty,
            guards: retained.gates.clone(),
        };
        if reads.insert((owner, slot), read).is_some() {
            return Err(rom::INVALID.into());
        }
        mount.instances[owner].parameters.insert(slot, value);
    }
    Ok(())
}

/// Refreshes the lexical inputs of one structural expression during instantiation.
pub(super) fn refresh_cold_dag(
    mount: &mut MountedBundle,
    store: &DataStore,
    tree: &mut UiTree,
    reads: &BTreeMap<PortSlot, Read>,
    instance: usize,
    dag: u32,
) -> Result<(), BundleError> {
    if reads.is_empty() {
        return Ok(());
    }
    enum Step {
        Dag(usize, u32),
        Load(Slot),
        Evaluate(Slot, Value),
    }
    let mut seen = BTreeMap::new();
    let mut pending = SmallVec::<[_; 16]>::new();
    pending.push(Step::Dag(instance, dag));
    while let Some(step) = pending.pop() {
        match step {
            Step::Dag(instance, dag) => {
                let expression = mount.bundle.dag(dag).ok_or(rom::INVALID)?;
                pending.extend(
                    expression
                        .sources()
                        .map(|source| Step::Load((instance, source.opcode, source.a))),
                );
            }
            Step::Load(slot @ (instance, opcode, id)) => {
                let frame = &mount.instances[instance];
                let read = (opcode == OP_LOAD_PARAM)
                    .then(|| reads.get(&(instance, id)))
                    .flatten();
                let value = match opcode {
                    OP_LOAD_PARAM if read.is_some() => Some(Value::Output),
                    OP_LOAD_PARAM => frame.actuals.iter().find_map(|&(caller, key, binding)| {
                        (key == id).then_some(Value::Actual(caller, binding))
                    }),
                    OP_LOAD_STATE | OP_LOAD_CONTEXT => {
                        frame.live_bindings.iter().find_map(|&binding| {
                            let matches = match binding {
                                LiveBinding::Value(binding) => {
                                    opcode == OP_LOAD_STATE && binding.slot == Some(id)
                                }
                                LiveBinding::Context { slot, .. } => {
                                    opcode == OP_LOAD_CONTEXT && slot == id
                                }
                            };
                            matches.then_some(Value::Live(binding))
                        })
                    }
                    _ => None,
                };
                let Some(value) = value else {
                    continue;
                };
                match seen.get(&slot) {
                    Some(true) => continue,
                    Some(false) => {
                        return Err(mount_error("E216", "cyclic component output dependency"));
                    }
                    None => {
                        seen.insert(slot, false);
                    }
                }
                pending.push(Step::Evaluate(slot, value));
                pending.extend(
                    value
                        .dags(mount, instance, read)
                        .into_iter()
                        .map(|(instance, dag)| Step::Dag(instance, dag)),
                );
                pending.extend(Value::output_slot(read).map(Step::Load));
            }
            Step::Evaluate(slot @ (instance, _, id), value) => {
                if let Value::Live(binding) = value {
                    mount.evaluate_live(instance, binding, store, tree);
                } else {
                    let value =
                        mount.linked_parameter(value, reads.get(&(instance, id)), store, tree);
                    mount.instances[instance].parameters.insert(id, value);
                }
                seen.insert(slot, true);
            }
        }
    }
    Ok(())
}

impl Schedule {
    pub(super) fn read(&self, instance: usize, slot: u16) -> Option<&Read> {
        self.reads.get(&(instance, slot))
    }

    pub(super) fn is_empty(&self) -> bool {
        self.reads.is_empty()
    }

    pub(super) fn has_native_outputs(&self) -> bool {
        !self.native.is_empty()
    }

    pub(super) fn watch_native(&mut self, slots: impl IntoIterator<Item = PortSlot>) {
        self.structural_native.extend(slots);
    }

    pub(super) fn structural_native_paths(&self) -> impl Iterator<Item = PathId> + '_ {
        self.structural_native
            .iter()
            .filter_map(|slot| self.reads.get(slot)?.output.native())
            .flat_map(Native::paths)
    }

    pub(super) fn build(
        mount: &MountedBundle,
        reads: BTreeMap<(usize, u16), Read>,
    ) -> Result<Self, BundleError> {
        if reads.is_empty() {
            return Ok(Self::default());
        }
        let mut values = BTreeMap::new();
        for (index, instance) in mount.instances.iter().enumerate() {
            for &(caller, slot, binding) in &instance.actuals {
                values.insert((index, OP_LOAD_PARAM, slot), Value::Actual(caller, binding));
            }
            for &binding in &instance.live_bindings {
                let (opcode, slot) = match binding {
                    LiveBinding::Value(binding) => (OP_LOAD_STATE, binding.slot),
                    LiveBinding::Context { slot, .. } => (OP_LOAD_CONTEXT, Some(slot)),
                };
                if let Some(slot) = slot {
                    values.insert((index, opcode, slot), Value::Live(binding));
                }
            }
        }
        for &(index, slot) in reads.keys() {
            if values
                .insert((index, OP_LOAD_PARAM, slot), Value::Output)
                .is_some()
            {
                return Err(rom::INVALID.into());
            }
        }
        let mut reverse = BTreeMap::<Slot, Vec<Slot>>::new();
        let mut indegree = BTreeMap::new();
        let mut ready = Vec::new();
        for (&slot, &value) in &values {
            let (index, opcode, id) = slot;
            let read = (opcode == OP_LOAD_PARAM)
                .then(|| reads.get(&(index, id)))
                .flatten();
            let mut dependencies = Vec::new();
            for (instance, dag) in value.dags(mount, index, read) {
                for source in mount.bundle.dag(dag).ok_or(rom::INVALID)?.sources() {
                    if source.opcode == OP_LOAD_PARAM
                        && let Some(read) = reads.get(&(instance, source.a))
                        && read.ty != source.ty
                    {
                        return Err(rom::INVALID.into());
                    }
                    let input = (instance, source.opcode, source.a);
                    if values.contains_key(&input) {
                        dependencies.push(input);
                    }
                }
            }
            dependencies.extend(Value::output_slot(read));
            dependencies.sort_unstable();
            dependencies.dedup();
            if dependencies.is_empty() {
                ready.push(slot);
            }
            indegree.insert(slot, dependencies.len());
            for dependency in dependencies {
                reverse.entry(dependency).or_default().push(slot);
            }
        }
        let mut ordered = Vec::with_capacity(values.len());
        while let Some(slot) = ready.pop() {
            ordered.push((slot, values[&slot]));
            for dependency in reverse.get(&slot).into_iter().flatten() {
                if let Some(degree) = indegree.get_mut(dependency) {
                    *degree -= 1;
                    if *degree == 0 {
                        ready.push(*dependency);
                    }
                }
            }
        }
        if ordered.len() != values.len() {
            return Err(mount_error("E216", "cyclic component output dependency"));
        }
        let mut native = FxHashMap::default();
        for (&slot, read) in &reads {
            if let Output::Native(output) = &read.output
                && native
                    .insert(
                        (mount.nodes[output.node].identity, output.name.clone()),
                        slot,
                    )
                    .is_some()
            {
                return Err(rom::INVALID.into());
            }
        }
        Ok(Self {
            reads,
            ordered,
            native,
            structural_native: BTreeSet::new(),
        })
    }
}

impl MountedBundle {
    pub(super) fn value_steps(&self) -> Vec<ValueStep> {
        let mut steps: Vec<_> = self
            .rom
            .globals
            .iter()
            .flat_map(|id| {
                let owner = &self.rom.owners[id];
                let declaration = &owner.records[0];
                owner.refs(declaration).filter_map(move |binding| {
                    (!matches!(declaration.tag, rom::EXTERN | rom::STATE)).then_some(ValueStep {
                        target: (None, OP_LOAD_STATE, binding.slot?),
                        value: Value::Live(LiveBinding::Value(binding)),
                    })
                })
            })
            .collect();
        if self.port_schedule.is_empty() {
            for (frame, instance) in self.instances.iter().enumerate() {
                steps.extend(
                    instance
                        .actuals
                        .iter()
                        .map(|&(source, slot, binding)| ValueStep {
                            target: (Some(frame), OP_LOAD_PARAM, slot),
                            value: Value::Actual(source, binding),
                        }),
                );
                steps.extend(instance.live_bindings.iter().filter_map(|&binding| {
                    let (opcode, slot) = match binding {
                        LiveBinding::Value(binding) => (OP_LOAD_STATE, binding.slot?),
                        LiveBinding::Context { slot, .. } => (OP_LOAD_CONTEXT, slot),
                    };
                    Some(ValueStep {
                        target: (Some(frame), opcode, slot),
                        value: Value::Live(binding),
                    })
                }));
            }
        } else {
            steps.extend(self.port_schedule.ordered.iter().map(
                |&((frame, opcode, slot), value)| ValueStep {
                    target: (Some(frame), opcode, slot),
                    value,
                },
            ));
        }
        steps
    }

    pub(super) fn absent_output(&self, instance: usize, slot: u16) -> Option<&UiValue> {
        static ABSENT: UiValue = UiValue::Null;
        let owner = self.rom.owners.get(&self.instances.get(instance)?.owner)?;
        let port = owner.outputs.get(&slot)?;
        (port.ty & NULLABLE_TYPE_BIT != 0).then_some(&ABSENT)
    }

    fn native_output_value(&self, ty: u16, value: &UiValue) -> Option<UiValue> {
        let value = match ty & !NULLABLE_TYPE_BIT {
            TY_NUMBER_ID if *value != UiValue::Null => UiValue::F64(value.as_f64()?),
            TY_INT_ID if *value != UiValue::Null => UiValue::I64(value.as_i64()?),
            _ => value.clone(),
        };
        vm::accepts_ui(
            &self.bundle,
            &events::RecordFields(&self.record_fields),
            ty,
            &value,
        )
        .then_some(value)
    }

    pub(super) fn bind_native_outputs(&mut self, store: &mut DataStore, token: MountToken) {
        for read in self.port_schedule.reads.values_mut() {
            if let Output::Native(native) = &mut read.output {
                let sample = native.prior_sample.take();
                let (value, observed) =
                    sample.map_or((None, None), |sample| (Some(sample.value), sample.observed));
                native.paths = Some(
                    [value, observed].map(|value| store.allocate_bundle_sample_slot(token, value)),
                );
            }
        }
    }

    fn native_output(&self, node: NodeId, name: &str) -> Option<(&Native, u16)> {
        let retained = &self.nodes[self.live_node_index(node)?];
        let slot = self
            .port_schedule
            .native
            .get(&(retained.identity, name.into()))?;
        let read = self.port_schedule.reads.get(slot)?;
        Some((read.output.native()?, read.ty))
    }

    /// Reports whether a live node has a lexical subscriber to this controller output.
    pub fn has_controller_output(&self, node: NodeId, name: &str) -> bool {
        self.native_output(node, name).is_some()
    }

    /// Publishes a typed, accepted controller value for the next mount evaluation.
    pub fn publish_controller_output(
        &self,
        store: &mut DataStore,
        node: NodeId,
        name: &str,
        value: &UiValue,
    ) -> bool {
        if self.store != store.id() {
            return false;
        }
        let Some((native, ty)) = self.native_output(node, name) else {
            return false;
        };
        let Some([value_path, observed_path]) = native.paths else {
            return false;
        };
        let Some(value) = self.native_output_value(ty, value) else {
            return false;
        };
        let observed = self.active_property(store, node, name).cloned();
        store.set_bundle_sample_slot(value_path, Some(value))
            | store.set_bundle_sample_slot(observed_path, observed)
    }

    pub(super) fn refresh_linked_outputs(&mut self, tree: &mut UiTree, store: &DataStore) {
        for position in 0..self.port_schedule.ordered.len() {
            let ((index, _, slot), step) = self.port_schedule.ordered[position];
            if let Value::Live(binding) = step {
                self.evaluate_live(index, binding, store, tree);
            } else {
                let value =
                    self.linked_parameter(step, self.port_schedule.read(index, slot), store, tree);
                self.instances[index].parameters.insert(slot, value);
            }
        }
    }

    fn linked_parameter(
        &self,
        step: Value,
        read: Option<&Read>,
        store: &DataStore,
        tree: &mut UiTree,
    ) -> UiValue {
        match step {
            Value::Live(_) => None,
            Value::Actual(source, binding) => {
                let scope = self.instances[source].theme_parent;
                let inputs = style::Inputs::app(self, store, Some(source), scope, Some(tree));
                style::owned(&self.bundle, binding, &inputs, tree)
            }
            Value::Output => read.and_then(|read| {
                if read.ty & NULLABLE_TYPE_BIT != 0
                    && !read.guards.iter().all(|guard| {
                        let scope = self.instances[guard.instance].theme_parent;
                        let inputs = style::Inputs::app(
                            self,
                            store,
                            Some(guard.instance),
                            scope,
                            Some(tree),
                        );
                        style::owned_dag(&self.bundle, guard.dag, &inputs, tree)
                            .and_then(|value| value.as_bool())
                            == Some(guard.sense)
                    })
                {
                    return None;
                }
                match &read.output {
                    Output::Component(binding) => binding
                        .slot
                        .and_then(|slot| self.instances[read.instance].values.get(&slot))
                        .cloned(),
                    Output::Native(output) => Some(output.value(self, store, tree, read.ty)),
                }
            }),
        }
        .unwrap_or_default()
    }
}
