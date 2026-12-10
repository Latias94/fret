//! Links lexical output reads to the callee's exact output slot at mount time.

use std::collections::BTreeMap;

use fret_loader::{
    NULLABLE_TYPE_BIT, OP_LOAD_CONTEXT, OP_LOAD_PARAM, OP_LOAD_STATE, type_assignable_to_slot,
};
use smallvec::SmallVec;

use super::{
    Binding, BundleError, DataStore, Guard, LiveBinding, MountedBundle, UiTree, UiValue,
    mount_error, rom, style,
};

type Slot = (usize, u8, u16);

pub(super) struct Read {
    pub(super) instance: usize,
    pub(super) output: Binding,
    pub(super) ty: u16,
    pub(super) guards: SmallVec<[Guard; 2]>,
}

pub(super) struct Port {
    pub(super) slot: u16,
    pub(super) output: Binding,
    pub(super) ty: u16,
}

#[derive(Clone, Copy)]
enum Value {
    Live(LiveBinding),
    Actual(usize, Binding),
    Output,
}

#[derive(Default)]
pub(super) struct Schedule {
    reads: BTreeMap<(usize, u16), Read>,
    ordered: Vec<(Slot, Value)>,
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
                output: binding,
            })
        })
        .collect()
}

impl Schedule {
    pub(super) fn read(&self, instance: usize, slot: u16) -> Option<&Read> {
        self.reads.get(&(instance, slot))
    }

    pub(super) fn is_empty(&self) -> bool {
        self.reads.is_empty()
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
            let (index, _, id) = slot;
            let mut dependencies = Vec::new();
            let mut dag_dependencies = |instance, dag| -> Result<(), BundleError> {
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
                Ok(())
            };
            match value {
                Value::Live(LiveBinding::Value(binding)) => dag_dependencies(index, binding.dag)?,
                Value::Live(LiveBinding::Context {
                    source, binding, ..
                })
                | Value::Actual(source, binding) => dag_dependencies(source, binding.dag)?,
                Value::Output => {
                    let read = reads.get(&(index, id)).ok_or(rom::INVALID)?;
                    let output = read.output.slot.ok_or(rom::INVALID)?;
                    if read.ty & NULLABLE_TYPE_BIT != 0 {
                        for guard in &read.guards {
                            dag_dependencies(guard.instance, guard.dag)?;
                        }
                    }
                    dependencies.push((read.instance, OP_LOAD_STATE, output));
                }
            }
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
        Ok(Self { reads, ordered })
    }
}

impl MountedBundle {
    pub(super) fn refresh_linked_outputs(&mut self, tree: &mut UiTree, store: &DataStore) {
        for position in 0..self.port_schedule.ordered.len() {
            let ((index, _, slot), step) = self.port_schedule.ordered[position];
            let value = match step {
                Value::Live(binding) => {
                    self.evaluate_live(index, binding, store, tree);
                    continue;
                }
                Value::Actual(source, binding) => {
                    let inputs = style::Inputs::app(self, store, Some(source), None, Some(tree));
                    style::owned(&self.bundle, binding, &inputs, tree)
                }
                Value::Output => {
                    let read = &self.port_schedule.reads[&(index, slot)];
                    let nullable = read.ty & NULLABLE_TYPE_BIT != 0;
                    let present = !nullable
                        || read.guards.iter().all(|guard| {
                            let inputs = style::Inputs::app(
                                self,
                                store,
                                Some(guard.instance),
                                None,
                                Some(tree),
                            );
                            let pass = style::owned_dag(&self.bundle, guard.dag, &inputs, tree)
                                == Some(UiValue::Bool(true));
                            pass == guard.sense
                        });
                    present
                        .then(|| {
                            self.instances[read.instance]
                                .values
                                .get(&read.output.slot?)
                                .cloned()
                        })
                        .flatten()
                }
            };
            self.instances[index]
                .parameters
                .insert(slot, value.unwrap_or_default());
        }
    }
}
