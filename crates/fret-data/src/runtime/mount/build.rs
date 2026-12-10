//! Cold instantiation of a checked preorder template.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use fret_core::{CommitPolicy, NodeId, UiTree, semantics::SemanticsFlags};
use fret_loader::{
    NULLABLE_TYPE_BIT, OP_BRANCH_FALSE, OP_FIELD_OR_TUPLE_GET, OP_INDEX_LIST, OP_IS_PROVIDED,
    OP_LOAD_CONTEXT, OP_LOAD_EXTERN, OP_LOAD_PARAM, OP_LOAD_STATE, OP_PHI_MERGE, OP_SELECT,
    TAINT_PUBLIC, blake3_64,
};
use smallvec::SmallVec;
use smol_str::SmolStr;

use crate::{
    ValueKey,
    patch::{AdmittedWindow, VirtualAdapterSnapshot, VirtualAdmission, WindowBudget},
    store::ValueField,
};

use super::rom::{NO_REF, Owner};
use super::{
    Binding, BundleError, DataStore, FretBundle, Guard, Instance, LiveBinding, MountedBundle,
    NodeDefaults, QUOTA, Retained, UiValue, WriteChannel, WriteTarget, rom, style, tree_error,
};

pub(super) const MAX_MOUNT_NODES: usize = 32_768;
const MAX_EXPANSION_DEPTH: usize = 96;

struct Build<'a> {
    mount: &'a mut MountedBundle,
    tree: &'a mut UiTree,
    store: &'a DataStore,
    defaults: BTreeMap<(u32, u16, Option<&'static str>), Arc<NodeDefaults>>,
    input_roles: &'a [(SmolStr, fret_core::SeatId)],
    structural_dags: Vec<(usize, u32)>,
    loop_dags: Vec<(usize, u32)>,
    loop_sites: BTreeMap<(u64, u64, u64), u32>,
    ports: BTreeMap<(usize, u16), super::ports::Read>,
    public_parts: BTreeMap<(usize, u32), SmallVec<[usize; 1]>>,
    prior_state: Option<super::reload::PriorState<'a>>,
}

#[derive(Clone, Copy)]
pub(super) struct LoopInputs {
    #[cfg(feature = "source")]
    pub(super) row_key: Option<(u32, u64)>,
    pub(super) parent: usize,
    pub(super) source: Option<u32>,
    pub(super) item: Option<u16>,
    pub(super) index: Option<u16>,
}

#[derive(Clone, Copy)]
pub(super) struct CallerStyle {
    pub(super) instance: usize,
    pub(super) record: usize,
    pub(super) theme_parent: Option<usize>,
}

#[derive(Clone)]
struct Site {
    instance: usize,
    parent: Option<usize>,
    parent_node: NodeId,
    gates: SmallVec<[Guard; 2]>,
    depth: usize,
    caller: Option<(usize, usize)>,
    providers: SmallVec<[Provider; 4]>,
    projection: Option<(u64, Option<usize>)>,
    keyed_row: bool,
    controller: Option<&'static str>,
}

#[derive(Clone, Copy)]
struct Actual {
    value: Binding,
    flags: u16,
}

#[derive(Clone, Copy)]
struct Provider {
    context: u16,
    source: usize,
    actual: Actual,
}

impl MountedBundle {
    pub(super) fn instantiate(
        &mut self,
        tree: &mut UiTree,
        store: &DataStore,
        entry: u16,
        parameters: &[(&str, UiValue)],
        input_roles: &[(SmolStr, fret_core::SeatId)],
        previous: Option<&MountedBundle>,
    ) -> Result<(), BundleError> {
        let prior_state = previous.map(super::reload::PriorState::new);
        if let Some(prior) = &prior_state {
            prior.seed_globals(self, store);
        }
        self.refresh_globals(tree, store, true);
        let root = self.root;
        let mut build = Build {
            mount: self,
            tree,
            store,
            defaults: BTreeMap::new(),
            input_roles,
            structural_dags: Vec::new(),
            loop_dags: Vec::new(),
            loop_sites: BTreeMap::new(),
            ports: BTreeMap::new(),
            public_parts: BTreeMap::new(),
            prior_state,
        };
        let instance = build.instance(entry, None, None, parameters)?;
        build.walk(
            0,
            &Site {
                instance,
                parent: None,
                parent_node: root,
                gates: SmallVec::new(),
                depth: 0,
                caller: None,
                providers: SmallVec::new(),
                projection: None,
                keyed_row: false,
                controller: build.controller(entry),
            },
        )?;
        build.validate_parts()?;
        build.mount.port_schedule =
            super::ports::Schedule::build(build.mount, std::mem::take(&mut build.ports))?;
        let loop_dags = std::mem::take(&mut build.loop_dags);
        let loops = build.reads_for(loop_dags);
        let structural_dags = std::mem::take(&mut build.structural_dags);
        let structural = build.reads_for(structural_dags);
        build
            .mount
            .structural_reads
            .extend(structural.into_iter().map(|read| (read, false)));
        build
            .mount
            .structural_reads
            .extend(loops.into_iter().map(|read| (read, true)));
        build.mount.nodes.shrink_to_fit();
        Ok(())
    }
}

impl Build<'_> {
    fn validate_parts(&mut self) -> Result<(), BundleError> {
        use crate::schema::{ControlAttachError, ControlAttachErrorKind, PartPlacement};

        let mut boundaries = Vec::<Option<usize>>::with_capacity(self.mount.nodes.len());
        let mut parts = BTreeMap::<(usize, &str), SmallVec<[usize; 1]>>::new();
        let mut controls = Vec::new();
        for (index, node) in self.mount.nodes.iter().enumerate() {
            let boundary = node.parent.and_then(|parent| boundaries[parent]);
            if let Some(key) = boundary.zip(node.part_name.as_deref()) {
                parts.entry(key).or_default().push(index);
            }
            let spec = crate::schema::registered_tag(&self.mount.tags, &node.tag)
                .filter(|spec| spec.is_part_boundary());
            if let Some(spec) = spec {
                controls.push((index, spec));
            }
            boundaries.push(spec.map(|_| index).or(boundary));
        }
        for (root, spec) in controls {
            for part in spec.parts() {
                let nodes = parts
                    .get(&(root, part.name))
                    .map_or(&[][..], |nodes| nodes.as_slice());
                let error = |kind| {
                    BundleError::ControlPart(ControlAttachError {
                        tag: spec.tag,
                        part: part.name,
                        kind,
                        span: Default::default(),
                    })
                };
                let minimum = if part
                    .required_when
                    .is_none_or(|name| parts.contains_key(&(root, name)))
                {
                    part.min_count
                } else {
                    0
                };
                if nodes.len() < minimum {
                    return Err(error(ControlAttachErrorKind::Missing {
                        minimum,
                        actual: nodes.len(),
                    }));
                }
                if let Some(maximum) = part.max_count
                    && nodes.len() > maximum
                {
                    let actual = nodes
                        .iter()
                        .filter(|&&index| {
                            let gates = &self.mount.nodes[index].gates;
                            // The controller can be hidden by its caller. Its own anatomy still applies.
                            let outer = self.mount.nodes[root].gates.len().min(gates.len());
                            style::gates_pass(
                                self.mount,
                                &gates[outer..],
                                self.store,
                                self.tree,
                                index,
                            )
                        })
                        .count();
                    if actual > maximum {
                        return Err(error(ControlAttachErrorKind::Duplicate { maximum, actual }));
                    }
                }
                for &index in nodes {
                    let parent = self.mount.nodes[index].parent.ok_or(rom::INVALID)?;
                    let parent_is = |index: usize, name| {
                        self.mount.nodes[index].part_name.as_deref() == Some(name)
                    };
                    let placed = match part.placement {
                        PartPlacement::Descendant => true,
                        PartPlacement::DirectChild => parent == root,
                        PartPlacement::DirectChildOrChildOf(name) => {
                            parent == root
                                || self.mount.nodes[parent].parent == Some(root)
                                    && parent_is(parent, name)
                        }
                        PartPlacement::DescendantOf(name) => {
                            std::iter::successors(Some(parent), |&index| {
                                self.mount.nodes[index].parent
                            })
                            .take_while(|&index| index != root)
                            .any(|index| parent_is(index, name))
                        }
                    };
                    if !placed {
                        return Err(error(ControlAttachErrorKind::Misplaced(part.placement)));
                    }
                }
            }
        }
        Ok(())
    }

    fn controller(&self, owner: u16) -> Option<&'static str> {
        let (_, wraps) = self
            .mount
            .rom
            .owners
            .get(&owner)?
            .children(0)
            .find(|(_, record)| record.tag == rom::WRAPS)?;
        let name = self
            .mount
            .bundle
            .string(wraps.symbol)?
            .strip_prefix("headless::")?;
        self.mount
            .tags
            .iter()
            .find(|spec| {
                // The primitive `button` and the registered headless Button have distinct tags.
                let tag = match spec.tag {
                    "base_button" => "button",
                    tag => tag,
                };
                tag.bytes()
                    .filter(|&byte| byte != b'_')
                    .eq(name.bytes().map(|byte| byte.to_ascii_lowercase()))
            })
            .map(|spec| spec.tag)
    }

    fn reads_for(&self, pending: Vec<(usize, u32)>) -> BTreeSet<WriteTarget> {
        self.mount
            .walk_property_reads(
                &mut pending
                    .into_iter()
                    .map(|(instance, dag)| (Some(instance), dag))
                    .collect(),
            )
            .targets
            .into_iter()
            .collect()
    }

    fn instance(
        &mut self,
        owner: u16,
        caller: Option<(usize, usize)>,
        theme_parent: Option<usize>,
        provided: &[(&str, UiValue)],
    ) -> Result<usize, BundleError> {
        let id = self.mount.instances.len();
        if id >= MAX_MOUNT_NODES {
            return Err(QUOTA.into());
        }
        let definition = self.mount.rom.owners.get(&owner).ok_or(rom::INVALID)?;
        let name = self
            .mount
            .bundle
            .string(definition.name)
            .ok_or(rom::INVALID)?;
        let identity = if let Some((parent, record)) = caller {
            let parent = self.mount.instances.get(parent).ok_or(rom::INVALID)?;
            let caller_owner = self
                .mount
                .rom
                .owners
                .get(&parent.owner)
                .ok_or(rom::INVALID)?;
            site_identity(&self.mount.bundle, parent.identity, caller_owner, record)?
        } else {
            blake3_64(name.as_bytes())
        };
        let bundle = self.mount.bundle.clone();
        let params = parameters(&bundle, definition)?;
        let actuals = caller
            .and_then(|(instance, record)| {
                let caller = self.mount.instances.get(instance)?;
                let owner = self.mount.rom.owners.get(&caller.owner)?;
                Some(actual_properties(owner, record))
            })
            .unwrap_or_default();
        self.mount.instances.push(Instance {
            owner,
            identity,
            state_scope: id,
            caller,
            theme_parent,
            ..Instance::default()
        });
        for (slot, name, default, mode) in params {
            let value = if let Some((_, value)) = provided.iter().find(|(n, _)| *n == name) {
                self.mount.instances[id].provided.push(slot);
                self.mount.instances[id].host_parameters.push(slot);
                Some(value.clone())
            } else if let Some((parent, _)) = caller
                && let Some(actual) = actuals.iter().find(|actual| {
                    bundle.string(actual.value.name) == Some(name)
                        && self.has_actual(parent, **actual)
                })
            {
                let channel = self.write_channel(parent, *actual);
                self.mount.instances[id].provided.push(slot);
                self.mount.instances[id]
                    .actuals
                    .push((parent, slot, actual.value));
                if let Some(channel) = channel {
                    self.mount.instances[id].channels.insert(slot, channel);
                }
                let scope = self.mount.instances[parent].theme_parent;
                let inputs = style::Inputs::app(self.mount, self.store, Some(parent), scope, None);
                style::owned(&self.mount.bundle, actual.value, &inputs, self.tree)
            } else if let Some(default) = default {
                if mode == 0 {
                    self.mount.instances[id].actuals.push((id, slot, default));
                } else if default.taint == TAINT_PUBLIC {
                    self.mount.instances[id].channels.insert(
                        slot,
                        WriteChannel {
                            target: WriteTarget::Backing { instance: id, slot },
                            commit: CommitPolicy::Change,
                            fields: SmallVec::new(),
                        },
                    );
                }
                let inputs =
                    style::Inputs::app(self.mount, self.store, Some(id), theme_parent, None);
                let previous = (mode != 0)
                    .then(|| {
                        self.prior_state
                            .as_ref()?
                            .backing_value(self.mount, self.store, id, slot)
                    })
                    .flatten();
                previous
                    .cloned()
                    .or_else(|| style::owned(&self.mount.bundle, default, &inputs, self.tree))
            } else {
                None
            };
            if let Some(value) = value {
                self.mount.instances[id].parameters.insert(slot, value);
            }
        }
        Ok(id)
    }

    fn walk(&mut self, index: usize, site: &Site) -> Result<(), BundleError> {
        if site.depth >= MAX_EXPANSION_DEPTH {
            return Err(QUOTA.into());
        }
        let owner = self.owner(site)?;
        let record = owner.records.get(index).ok_or(rom::INVALID)?;
        let tag = record.tag;
        let children = || {
            owner
                .children(index)
                .map(|(i, _)| i)
                .collect::<SmallVec<[usize; 16]>>()
        };
        let mut next = Site {
            depth: site.depth + 1,
            ..site.clone()
        };
        match tag {
            rom::NODE => self.node(index, &next)?,
            rom::COMPONENT | rom::COMPONENT_BODY | rom::NODE_BODY | rom::BODY | rom::FILL => {
                self.walk_items(children(), &mut next)?;
            }
            rom::CONSUME => self.consume(index, site)?,
            rom::STATE | rom::LET | rom::COMPUTED | rom::OUT | rom::PURE_ALIAS => {
                let bindings: SmallVec<[_; 1]> = owner.refs(record).collect();
                for binding in bindings {
                    if tag == rom::STATE
                        && let Some(slot) = binding.slot
                        && let Some(value) = self.prior_state.as_ref().and_then(|prior| {
                            prior.component_value(self.mount, self.store, site.instance, slot)
                        })
                    {
                        self.mount.instances[site.instance]
                            .values
                            .insert(slot, value.clone());
                        continue;
                    }
                    let live = LiveBinding::Value(binding);
                    self.evaluate_live(site.instance, live);
                    if tag != rom::STATE {
                        self.mount.instances[site.instance].live_bindings.push(live);
                    }
                }
            }
            rom::WHEN => {
                let dag = *owner.payload(record).first().ok_or(rom::INVALID)?;
                if !style::container_condition(&self.mount.bundle, dag) {
                    next.gates.push(Guard {
                        instance: site.instance,
                        dag,
                        sense: true,
                    });
                    for child in children() {
                        self.walk(child, &next)?;
                    }
                }
            }
            rom::IF => {
                let &[dag, yes, no] = owner.payload(record) else {
                    return Err(rom::INVALID.into());
                };
                let end = record.end;
                self.structural_dags.push((site.instance, dag));
                for (branch, sense) in [(yes, true), (no, false)] {
                    if branch == NO_REF {
                        continue;
                    }
                    let branch = branch as usize;
                    if branch <= index || branch >= end {
                        return Err(rom::INVALID.into());
                    }
                    next.gates.push(Guard {
                        instance: site.instance,
                        dag,
                        sense,
                    });
                    self.walk(branch, &next)?;
                    next.gates.pop();
                }
            }
            rom::ELSE | rom::ARM => {
                for child in children() {
                    self.walk(child, &next)?;
                }
            }
            rom::MATCH => {
                let arms: SmallVec<[(usize, u32); 8]> = owner
                    .children(index)
                    .filter(|(_, r)| r.tag == rom::ARM)
                    .filter_map(|(i, r)| Some((i, *owner.payload(r).first()?)))
                    .collect();
                for (arm, dag) in arms {
                    self.structural_dags.push((site.instance, dag));
                    next.gates.push(Guard {
                        instance: site.instance,
                        dag,
                        sense: true,
                    });
                    self.walk(arm, &next)?;
                    if let Some(prior) = next.gates.last_mut() {
                        prior.sense = false;
                    }
                }
            }
            rom::FOR => self.expand_loop(index, site)?,
            rom::SLOT => self.slot(index, &next)?,
            _ => {}
        }
        Ok(())
    }

    fn walk_items(
        &mut self,
        items: impl IntoIterator<Item = usize>,
        site: &mut Site,
    ) -> Result<(), BundleError> {
        for index in items {
            let owner = self.owner(site)?;
            let record = owner.records.get(index).ok_or(rom::INVALID)?;
            if record.tag == rom::PROVIDE {
                let &[context] = owner.payload(record) else {
                    return Err(rom::INVALID.into());
                };
                let context = u16::try_from(context).map_err(|_| rom::INVALID)?;
                let actual = Actual {
                    value: owner.refs(record).next().ok_or(rom::INVALID)?,
                    flags: record.flags,
                };
                if self.has_actual(site.instance, actual) {
                    site.providers.push(Provider {
                        context,
                        source: site.instance,
                        actual,
                    });
                }
            } else {
                self.walk(index, site)?;
            }
        }
        Ok(())
    }

    fn consume(&mut self, index: usize, site: &Site) -> Result<(), BundleError> {
        let owner = self.owner(site)?;
        let record = owner.records.get(index).ok_or(rom::INVALID)?;
        let &[context, slot] = owner.payload(record) else {
            return Err(rom::INVALID.into());
        };
        let context = u16::try_from(context).map_err(|_| rom::INVALID)?;
        let slot = u16::try_from(slot).map_err(|_| rom::INVALID)?;
        let provider = site
            .providers
            .iter()
            .rev()
            .find(|entry| entry.context == context);
        let inout = record.flags & 1 != 0;
        let (source, binding) = if let Some(provider) = provider {
            let channel = inout
                .then(|| self.write_channel(provider.source, provider.actual))
                .flatten();
            let instance = &mut self.mount.instances[site.instance];
            instance.provided.push(slot);
            if let Some(channel) = channel {
                instance.channels.insert(slot, channel);
            }
            (provider.source, provider.actual.value)
        } else if let Some(fallback) = owner.refs(record).next() {
            (site.instance, fallback)
        } else {
            return Ok(());
        };
        let live = LiveBinding::Context {
            slot,
            source,
            binding,
        };
        self.evaluate_live(site.instance, live);
        self.mount.instances[site.instance].live_bindings.push(live);
        Ok(())
    }

    fn evaluate_live(&mut self, instance: usize, live: LiveBinding) {
        self.mount
            .evaluate_live(instance, live, self.store, self.tree);
    }

    fn slot(&mut self, index: usize, site: &Site) -> Result<(), BundleError> {
        let first = self.mount.nodes.len();
        self.project_slot(index, site)?;
        let owner = self.owner(site)?;
        let mut part = None;
        let mut handle = None;
        for (_, arg) in owner
            .children(index)
            .filter(|(_, args)| args.tag == rom::SLOT_ARGS)
            .flat_map(|(args, _)| owner.children(args))
            .filter(|(_, arg)| arg.tag == rom::SLOT_HEAD_ARG)
        {
            if let Some(name) = self.mount.bundle.string(arg.handle) {
                handle = Some(SmolStr::new(name));
            } else if owner.refs(arg).next().is_none() {
                part = self
                    .mount
                    .bundle
                    .string(arg.symbol)
                    .filter(|name| *name != "anchor")
                    .map(SmolStr::new)
                    .or(part);
            }
        }
        if part.is_some() || handle.is_some() {
            for index in first..self.mount.nodes.len() {
                let node = &mut self.mount.nodes[index];
                if node.parent != site.parent {
                    continue;
                }
                if let Some(part) = &part {
                    node.part_name = Some(part.clone());
                }
                if let Some(handle) = &handle
                    && style::gates_pass(
                        self.mount,
                        &self.mount.nodes[index].gates,
                        self.store,
                        self.tree,
                        index,
                    )
                {
                    self.mount.instances[site.instance]
                        .handles
                        .insert(handle.clone(), self.mount.nodes[index].node);
                }
            }
        }
        Ok(())
    }

    fn project_slot(&mut self, index: usize, site: &Site) -> Result<(), BundleError> {
        let owner = self.owner(site)?;
        let record = owner.records.get(index).ok_or(rom::INVALID)?;
        let name = self.mount.bundle.string(record.symbol);
        let fallback: SmallVec<[usize; 4]> = owner.children(index).map(|(i, _)| i).collect();
        if let Some((caller, call)) = site.caller {
            let callee = &self.mount.instances[site.instance];
            let identity = site_identity(&self.mount.bundle, callee.identity, owner, index)?;
            let mut caller_site = Site {
                instance: caller,
                caller: self.mount.instances[caller].caller,
                projection: Some((identity, callee.theme_parent)),
                ..site.clone()
            };
            let caller_owner = self.owner(&caller_site)?;
            let body = caller_owner
                .children(call)
                .find_map(|(index, record)| (record.tag == rom::NODE_BODY).then_some(index));
            if let Some(body) = body {
                let fill = caller_owner.children(body).find_map(|(index, record)| {
                    (record.tag == rom::FILL && self.mount.bundle.string(record.symbol) == name)
                        .then_some(index)
                });
                if let Some(fill) = fill {
                    let bindings = caller_owner
                        .children(fill)
                        .filter(|(_, r)| r.tag == rom::FILL_ARG);
                    let fields = owner
                        .children(index)
                        .filter(|(_, r)| r.tag == rom::SLOT_ARGS)
                        .flat_map(|(args, _)| owner.children(args))
                        .filter(|(_, r)| r.tag == rom::SLOT_HEAD_ARG)
                        .flat_map(|(_, r)| owner.refs(r))
                        .collect::<SmallVec<[Binding; 4]>>();
                    let mut actuals = Vec::new();
                    for (_, record) in bindings {
                        match caller_owner.payload(record) {
                            [] => (),
                            &[field, slot] => {
                                let binding = fields
                                    .iter()
                                    .find(|binding| binding.slot.map(u32::from) == Some(field))
                                    .ok_or(rom::INVALID)?;
                                actuals.push((
                                    site.instance,
                                    u16::try_from(slot).map_err(|_| rom::INVALID)?,
                                    *binding,
                                ));
                            }
                            _ => return Err(rom::INVALID.into()),
                        }
                    }
                    if !actuals.is_empty() {
                        let original = self.mount.instances.get(caller).ok_or(rom::INVALID)?;
                        let mut frame = Instance {
                            owner: original.owner,
                            identity,
                            state_scope: original.state_scope,
                            caller: original.caller,
                            theme_parent: original.theme_parent,
                            parameters: original.parameters.clone(),
                            loop_inputs: original.loop_inputs,
                            values: original.values.clone(),
                            contexts: original.contexts.clone(),
                            provided: original.provided.clone(),
                            host_parameters: original.host_parameters.clone(),
                            channels: original.channels.clone(),
                            live_bindings: original.live_bindings.clone(),
                            actuals: original.actuals.clone(),
                            ..Instance::default()
                        };
                        for &(_, slot, binding) in &actuals {
                            let inputs = style::Inputs::app(
                                self.mount,
                                self.store,
                                Some(site.instance),
                                None,
                                None,
                            );
                            let value =
                                style::owned(&self.mount.bundle, binding, &inputs, self.tree)
                                    .unwrap_or_default();
                            frame.parameters.insert(slot, value);
                        }
                        frame.actuals.extend(actuals);
                        caller_site.instance = self.mount.instances.len();
                        if caller_site.instance >= MAX_MOUNT_NODES {
                            return Err(QUOTA.into());
                        }
                        self.mount.instances.push(frame);
                    }
                    return self.walk(fill, &caller_site);
                }
                if name.is_none() {
                    let children: SmallVec<[usize; 4]> = caller_owner
                        .children(body)
                        .filter(|(_, r)| {
                            matches!(
                                r.tag,
                                rom::NODE | rom::IF | rom::MATCH | rom::FOR | rom::SLOT
                            )
                        })
                        .map(|(index, _)| index)
                        .collect();
                    if !children.is_empty() || caller_owner.children(body).next().is_none() {
                        for index in children {
                            self.walk(index, &caller_site)?;
                        }
                        return Ok(());
                    }
                }
            }
        }
        self.walk_items(fallback, &mut site.clone())
    }

    fn node(&mut self, index: usize, site: &Site) -> Result<(), BundleError> {
        let owner = self.owner(site)?;
        let record = owner.records.get(index).ok_or(rom::INVALID)?;
        let handle = self.mount.bundle.string(record.handle).map(SmolStr::new);
        if record.flags & rom::NODE_COMPONENT != 0 {
            let body = owner.children(index).find_map(|(body, item)| {
                (item.tag == rom::NODE_BODY
                    && owner.children(body).any(|(_, child)| child.tag == rom::ON))
                .then_some(body)
            });
            let Some((&callee, ports)) = owner.payload(record).split_first() else {
                return Err(rom::INVALID.into());
            };
            let callee = u16::try_from(callee).map_err(|_| rom::INVALID)?;
            let before = self.mount.nodes.len();
            let caller = (site.instance, index);
            let ports = super::ports::decode(self.mount, callee, ports)?;
            let instance = self.instance(callee, Some(caller), site.parent, &[])?;
            if let Some((projection, theme_parent)) = site.projection {
                let callee = &mut self.mount.instances[instance];
                callee.identity = scoped_identity(callee.identity, projection);
                callee.theme_parent = theme_parent;
            }
            for port in ports {
                if self
                    .ports
                    .insert(
                        (site.instance, port.slot),
                        super::ports::Read {
                            instance,
                            output: port.output,
                            ty: port.ty,
                            guards: site.gates.clone(),
                        },
                    )
                    .is_some()
                {
                    return Err(rom::INVALID.into());
                }
            }
            self.walk(
                0,
                &Site {
                    instance,
                    caller: Some(caller),
                    projection: None,
                    controller: self.controller(callee).or(site.controller),
                    ..site.clone()
                },
            )?;
            self.link_call_parts(index, site, instance, before)?;
            if let Some(body) = body
                && self.mount.nodes.len() > before
                && self
                    .mount
                    .rom
                    .owners
                    .get(&callee)
                    .is_some_and(|owner| owner.children(0).any(|(_, r)| r.tag == rom::WRAPS))
            {
                self.mount.event_sites.push(super::events::Site {
                    node: before,
                    frame: site.instance,
                    body,
                    native: Some(callee),
                });
            }
            if let Some(handle) = handle
                && let Some(node) = self.mount.nodes.get(before)
            {
                self.mount.instances[site.instance]
                    .handles
                    .insert(handle, node.node);
            }
            return Ok(());
        }
        if self.mount.nodes.len() >= MAX_MOUNT_NODES {
            return Err(QUOTA.into());
        }
        let bundle = self.mount.bundle.clone();
        let symbol = bundle.string(record.symbol).ok_or(rom::INVALID)?;
        let tag = site.controller.unwrap_or(symbol);
        let mut identity = site_identity(
            &self.mount.bundle,
            self.mount.instances[site.instance].identity,
            owner,
            index,
        )?;
        if let Some((projection, _)) = site.projection {
            identity = scoped_identity(identity, projection);
        }
        let defaults_key = (record.symbol, record.flags, site.controller);
        let secret = record.flags & rom::NODE_SECRET != 0;
        let authored_part = owner.children(index).find_map(|(_, part)| {
            if part.tag != rom::PART {
                return None;
            }
            Some((self.mount.bundle.string(part.symbol)?, part.flags))
        });
        // A wrapper's root export belongs to its own skin. Only the caller or
        // a slot can assign that root a behavioral part in an enclosing control.
        let part_name = authored_part
            .filter(|_| site.controller.is_none())
            .map(|(name, _)| SmolStr::new(name));
        let part = authored_part
            .filter(|(_, flags)| *flags == 1)
            .and_then(|(part, _)| {
                Some((
                    blake3_64(self.mount.bundle.string(owner.name)?.as_bytes()),
                    blake3_64(part.as_bytes()),
                ))
            });
        let mut writebacks = SmallVec::new();
        let mut props = Vec::new();
        let actuals = self.projected_actuals(owner, index, site.instance);
        for (instance, actual) in actuals {
            if let Some(name) = bundle.string(actual.value.name) {
                let property = style::property_key(tag, name);
                writebacks.retain(|(key, _)| key != &property);
                props.retain(|previous: &super::Property| {
                    bundle
                        .string(previous.binding.name)
                        .is_none_or(|name| style::property_key(tag, name) != property)
                });
                if let Some(binding) = self.write_channel(instance, actual) {
                    writebacks.push((property, binding));
                }
            }
            props.push(super::Property {
                binding: actual.value,
                instance,
                guards: SmallVec::new(),
                directive: None,
            });
        }
        let owner = self.owner(site)?;
        let mut portal_host = false;
        let mut body = None;
        for (child, record) in owner.children(index) {
            match record.tag {
                rom::DIRECTIVE_ATTACHMENT => collect_directive(
                    owner,
                    child,
                    site.instance,
                    &self.mount.bundle,
                    &mut props,
                    &mut portal_host,
                    &SmallVec::new(),
                ),
                rom::NODE_BODY => {
                    collect_body(
                        owner,
                        child,
                        site.instance,
                        &mut props,
                        &self.mount.bundle,
                        &mut portal_host,
                        SmallVec::new(),
                    );
                    body = Some(child);
                }
                _ => {}
            }
        }
        let event_body =
            body.filter(|&body| owner.children(body).any(|(_, item)| item.tag == rom::ON));
        let tag = SmolStr::new(tag);
        let spec = crate::schema::registered_tag(&self.mount.tags, &tag);
        let host_container = tag == "host_slot" || spec.is_some();
        let node_record = u32::try_from(index).map_err(|_| QUOTA)?;
        if let Some(spec) = spec {
            validate_host_properties(&bundle, spec, &props, (owner.id, node_record))?;
        }
        let mut initial = |name| {
            props
                .iter()
                .rev()
                .find(|prop| self.mount.bundle.string(prop.binding.name) == Some(name))
                .and_then(|prop| {
                    let input =
                        style::Inputs::app(self.mount, self.store, Some(prop.instance), None, None);
                    style::owned(&self.mount.bundle, prop.binding, &input, self.tree)
                })
        };
        let host_slot = if tag == "host_slot" {
            let Some(UiValue::Str(key)) =
                initial("key").filter(|value| value.as_str().is_some_and(|s| !s.is_empty()))
            else {
                return Err(super::mount_error(
                    "E205",
                    "host_slot requires a non-empty literal key",
                ));
            };
            Some(SmolStr::new(key.as_ref()))
        } else {
            None
        };
        let input_role = match initial("@input_seat:").or_else(|| initial("@input_seat:seat")) {
            Some(UiValue::Str(role)) => {
                if !self
                    .input_roles
                    .iter()
                    .any(|(name, _)| name == role.as_ref())
                {
                    return Err(super::mount_error("E205", "unknown input seat role"));
                }
                Some(SmolStr::new(role.as_ref()))
            }
            _ => site
                .parent
                .and_then(|parent| self.mount.nodes[parent].input_role.clone()),
        };
        let has_theme = props
            .iter()
            .any(|p| self.mount.bundle.string(p.binding.name) == Some("@theme:apply"));
        let visual_sources = style::visual_sources(&self.mount.bundle, &props);
        let defaults = self.defaults.entry(defaults_key).or_insert_with(|| {
            let (mut kind, mut style) = style::primitive(symbol, defaults_key.1);
            let spec = spec.or_else(|| crate::schema::builtin_tag(&tag));
            let mut semantics = spec.and_then(|spec| spec.bundle_defaults(&mut kind, &mut style));
            if secret {
                style.overflow_x = fret_core::layout::Overflow::Clip;
                style.overflow_y = fret_core::layout::Overflow::Clip;
                semantics
                    .get_or_insert_default()
                    .flags
                    .insert(SemanticsFlags::SECRET);
            }
            Arc::new(NodeDefaults {
                kind,
                style,
                semantics,
                editor: style::text_editor_config(symbol),
            })
        });
        let node = self
            .tree
            .spawn(defaults.kind.clone(), defaults.style.clone());
        if let Err(error) = self.tree.append_child(site.parent_node, node) {
            let _ = self.tree.remove_subtree(node);
            return Err(tree_error(error));
        }
        if let Some(key) = &host_slot {
            self.tree
                .node_mut(node)
                .map_err(tree_error)?
                .set_key(key.clone())
                .map_err(tree_error)?;
        }
        let theme_scope = if has_theme {
            let mut schema_mask = [0; 4];
            for theme in self.mount.pools.themes.values() {
                let schema = usize::from(theme.schema);
                if let Some(lane) = schema_mask.get_mut(schema / 64) {
                    *lane |= 1 << (schema % 64);
                }
            }
            Some(
                self.tree
                    .mount_theme_scope(node, super::ThemeContextId(0), schema_mask)
                    .ok_or(QUOTA)?,
            )
        } else {
            None
        };
        if defaults.semantics.is_some() {
            self.tree
                .node_mut(node)
                .map_err(tree_error)?
                .set_semantics(defaults.semantics.clone())
                .map_err(tree_error)?;
        }
        let parent = self.mount.nodes.len();
        let owner = &self.mount.rom.owners[&self.mount.instances[site.instance].owner];
        for (_, part) in owner
            .children(index)
            .filter(|(_, record)| record.tag == rom::PART && record.flags == 1)
        {
            self.public_parts
                .entry((site.instance, part.symbol))
                .or_default()
                .push(parent);
        }
        if props
            .iter()
            .any(|prop| bundle.string(prop.binding.name) == Some("@portal:to"))
        {
            self.mount.portal_sites.push(parent);
        }
        if let Some(body) = event_body {
            self.mount.event_sites.push(super::events::Site {
                node: parent,
                frame: site.instance,
                body,
                native: None,
            });
        }
        self.mount.nodes.push(Retained {
            #[cfg(feature = "source")]
            record: node_record,
            tag,
            part_name,
            input_role,
            host_slot,
            host_container,
            positional: handle.is_none(),
            keyed_row: site.keyed_row,
            defaults: Arc::clone(defaults),
            writebacks,
            node,
            identity,
            instance: site.instance,
            parent: site.parent,
            theme_parent: site.projection.map_or(site.parent, |(_, parent)| parent),
            props,
            visual_sources,
            gates: site.gates.clone(),
            theme_scope,
            themes: SmallVec::new(),
            theme_context: 0,
            part,
            portal_host,
            secret,
            visible: false,
            exiting: false,
            transform: false,
            gradient: false,
            material: false,
            motion: None,
        });
        if theme_scope.is_some() {
            self.mount.refresh_theme(parent, self.store, self.tree)?;
        }
        if let Some(handle) = handle {
            self.mount.instances[site.instance]
                .handles
                .insert(handle, node);
        }
        if let Some(body) = body {
            self.walk(
                body,
                &Site {
                    parent: Some(parent),
                    parent_node: node,
                    gates: site.gates.clone(),
                    projection: site.projection.map(|(scope, _)| (scope, Some(parent))),
                    controller: None,
                    ..site.clone()
                },
            )?;
        }
        Ok(())
    }

    fn link_call_parts(
        &mut self,
        call: usize,
        site: &Site,
        callee: usize,
        root: usize,
    ) -> Result<(), BundleError> {
        let frame = &self.mount.instances[site.instance];
        let owner = &self.mount.rom.owners[&frame.owner];
        let records: SmallVec<[_; 4]> = owner
            .children(call)
            .flat_map(|(index, item)| {
                let direct = (item.tag == rom::PART).then_some((index, item));
                direct
                    .into_iter()
                    .chain(owner.children(index).filter(move |(_, child)| {
                        item.tag == rom::NODE_BODY
                            && matches!(
                                child.tag,
                                rom::EXPORT_PART | rom::OVERRIDE_PART | rom::COMMAND_CONTEXT
                            )
                    }))
            })
            .collect();
        for (index, record) in records {
            if record.tag == rom::COMMAND_CONTEXT {
                if let Some(node) = self.mount.nodes.get_mut(root) {
                    collect_command_context(
                        owner,
                        index,
                        site.instance,
                        &SmallVec::new(),
                        &mut node.props,
                    );
                }
                continue;
            }
            let endpoints = match (record.tag, owner.payload(record)) {
                (rom::OVERRIDE_PART, []) => {
                    self.public_parts.get(&(callee, record.symbol)).cloned()
                }
                (rom::PART | rom::EXPORT_PART, &[inner]) => {
                    self.public_parts.get(&(callee, inner)).cloned()
                }
                (rom::PART, []) if root < self.mount.nodes.len() => {
                    Some(SmallVec::from_slice(&[root]))
                }
                _ => return Err(rom::INVALID.into()),
            }
            .unwrap_or_default();
            if record.tag == rom::OVERRIDE_PART {
                for endpoint in endpoints {
                    self.mount
                        .caller_styles
                        .entry(endpoint)
                        .or_default()
                        .push(CallerStyle {
                            instance: site.instance,
                            record: index,
                            theme_parent: site.parent,
                        });
                }
            } else {
                if record.tag == rom::PART {
                    let name = self
                        .mount
                        .bundle
                        .string(record.symbol)
                        .ok_or(rom::INVALID)?;
                    let callee_is_controller = self
                        .controller(self.mount.instances[callee].owner)
                        .is_some();
                    for &endpoint in &endpoints {
                        if !style::gates_pass(
                            self.mount,
                            &self.mount.nodes[endpoint].gates,
                            self.store,
                            self.tree,
                            endpoint,
                        ) {
                            continue;
                        }
                        let node = &mut self.mount.nodes[endpoint];
                        if record.flags == 0 || !callee_is_controller || endpoint == root {
                            node.part_name = Some(SmolStr::new(name));
                        }
                    }
                }
                if record.tag != rom::PART || record.flags != 0 {
                    self.public_parts
                        .entry((site.instance, record.symbol))
                        .or_default()
                        .extend(endpoints);
                }
            }
        }
        Ok(())
    }

    fn projected_actuals(
        &self,
        owner: &Owner,
        record: usize,
        instance: usize,
    ) -> SmallVec<[(usize, Actual); 8]> {
        let mut actuals = SmallVec::new();
        for (index, record) in actual_records(owner, record) {
            match record.tag {
                rom::ACTUAL => {
                    actuals.extend(
                        actual_bindings(owner, index, record).map(|actual| (instance, actual)),
                    );
                }
                rom::ROOT_SPREAD => self.for_each_root_actual(instance, &mut |caller, actual| {
                    actuals.push((caller, actual));
                }),
                _ => (),
            }
        }
        actuals
    }

    fn for_each_root_actual(&self, mut instance: usize, append: &mut impl FnMut(usize, Actual)) {
        while let Some(frame) = self.mount.instances.get(instance) {
            let Some((caller, call)) = frame.caller else {
                break;
            };
            let Some(owner) = self.mount.rom.owners.get(&frame.owner) else {
                break;
            };
            let Some(caller_owner) = self
                .mount
                .instances
                .get(caller)
                .and_then(|frame| self.mount.rom.owners.get(&frame.owner))
            else {
                break;
            };
            for (index, record) in actual_records(caller_owner, call) {
                if record.tag == rom::ACTUAL {
                    for actual in actual_bindings(caller_owner, index, record) {
                        if !parameter_records(owner)
                            .any(|(_, param)| param.symbol == actual.value.name)
                        {
                            append(caller, actual);
                        }
                    }
                }
            }
            if !actual_records(caller_owner, call).any(|(_, record)| record.tag == rom::ROOT_SPREAD)
            {
                break;
            }
            instance = caller;
        }
    }

    fn write_channel(&mut self, instance: usize, actual: Actual) -> Option<WriteChannel> {
        if actual.flags & 3 < 2 || actual.value.taint != TAINT_PUBLIC {
            return None;
        }
        let (opcode, slot, fields) = self.actual_source(instance, actual.value)?;
        let mut channel = match opcode {
            OP_LOAD_PARAM | OP_LOAD_CONTEXT => self
                .mount
                .instances
                .get(instance)?
                .channels
                .get(&slot)?
                .clone(),
            OP_LOAD_EXTERN => {
                let path = self.mount.writeback_channel(slot)?;
                if !self.store.is_host_source(path)
                    || self.store.privacy(path) != Some(crate::PathPrivacy::Public)
                {
                    return None;
                }
                WriteChannel {
                    target: WriteTarget::Extern(path),
                    commit: CommitPolicy::Change,
                    fields: SmallVec::new(),
                }
            }
            OP_LOAD_STATE => WriteChannel {
                target: WriteTarget::State {
                    instance: self.mount.instances.get(instance)?.state_scope,
                    slot,
                },
                commit: CommitPolicy::Change,
                fields: SmallVec::new(),
            },
            _ => return None,
        };
        channel.fields.extend(fields);
        channel.commit = match actual.flags >> 2 {
            0 => channel.commit,
            1 => CommitPolicy::Change,
            2 => CommitPolicy::Blur,
            4 => CommitPolicy::Enter,
            _ => return None,
        };
        Some(channel)
    }

    fn has_actual(&mut self, instance: usize, actual: Actual) -> bool {
        if actual.flags & 3 == 3 {
            match self.actual_source(instance, actual.value) {
                Some((OP_LOAD_PARAM, slot, _)) => {
                    return self.mount.instances[instance].provided.contains(&slot);
                }
                Some((OP_LOAD_CONTEXT, slot, _)) => {
                    return self.mount.instances[instance].provided.contains(&slot);
                }
                _ => (),
            }
        }
        true
    }

    // Forwarding can choose a place with a structured branch on channel supply.
    // Other branches are ordinary value expressions and never supply a writer.
    fn actual_source(
        &mut self,
        instance: usize,
        binding: Binding,
    ) -> Option<(u8, u16, SmallVec<[ValueField; 2]>)> {
        let dag = self.mount.bundle.dag(binding.dag)?;
        let ops = dag.ops.as_chunks::<8>().0;
        let operands = |op: &[u8; 8]| {
            [
                u16::from_le_bytes([op[2], op[3]]),
                u16::from_le_bytes([op[4], op[5]]),
                u16::from_le_bytes([op[6], op[7]]),
            ]
        };
        let mut index = ops.len().checked_sub(1)?;
        let mut fields = SmallVec::new();
        loop {
            let op = ops.get(index)?;
            let [a, b, c] = operands(op);
            let next = match op[0] {
                OP_LOAD_PARAM | OP_LOAD_CONTEXT | OP_LOAD_EXTERN | OP_LOAD_STATE => {
                    fields.reverse();
                    return Some((op[0], a, fields));
                }
                OP_FIELD_OR_TUPLE_GET if op[1] & 7 == 1 => {
                    let ordinal = usize::from(b);
                    let ty = *dag.reg_types.get(usize::from(a))? & !NULLABLE_TYPE_BIT;
                    let name = self
                        .mount
                        .record_fields
                        .get(&ty)
                        .and_then(|fields| fields.get(ordinal))
                        .cloned();
                    fields.push(ValueField { ordinal, name });
                    a
                }
                OP_INDEX_LIST if op[1] & 7 == 3 => {
                    let inputs =
                        style::Inputs::app(self.mount, self.store, Some(instance), None, None);
                    let result =
                        super::vm::evaluate(&self.mount.bundle, binding.dag, &inputs, self.tree)
                            .ok()?;
                    let value = result.register_value(b)?;
                    let ordinal = if let Some(value) = value.as_u64() {
                        usize::try_from(value).ok()?
                    } else {
                        usize::try_from(value.as_i64()?).ok()?
                    };
                    fields.push(ValueField {
                        ordinal,
                        name: None,
                    });
                    a
                }
                OP_SELECT if a == b => a,
                OP_PHI_MERGE => {
                    let branch = ops
                        .get(usize::from(c))
                        .filter(|op| op[0] == OP_BRANCH_FALSE)?;
                    let test = ops.get(usize::from(operands(branch)[0]))?;
                    if test[0] != OP_IS_PROVIDED {
                        return None;
                    }
                    let [slot, ..] = operands(test);
                    if self.mount.instances[instance].provided.contains(&slot) {
                        a
                    } else {
                        b
                    }
                }
                _ => return None,
            };
            if usize::from(next) >= index {
                return None;
            }
            index = usize::from(next);
        }
    }

    fn expand_loop(&mut self, index: usize, site: &Site) -> Result<(), BundleError> {
        let owner = self.owner(site)?;
        let record = owner.records.get(index).ok_or(rom::INVALID)?;
        let &[source, key, body, item_slot, index_slot, lo, hi] = owner.payload(record) else {
            return Err(rom::INVALID.into());
        };
        let virtualized = record.flags & 1 != 0;
        if body as usize <= index || body as usize >= record.end {
            return Err(rom::INVALID.into());
        }
        let bundle = self.mount.bundle.clone();
        let max = {
            let mut bounds = owner.children(index).filter(|(_, record)| {
                record.tag == rom::DIRECTIVE_ATTACHMENT
                    && bundle.string(record.symbol) == Some("bounded")
            });
            if let Some((directive, _)) = bounds.next() {
                let mut bindings = owner.directive_bindings(directive);
                let binding = bindings.next().ok_or(rom::INVALID)?;
                if bounds.next().is_some()
                    || bindings.next().is_some()
                    || binding.taint != TAINT_PUBLIC
                    || bundle.string(binding.name) != Some("@bounded:max")
                {
                    return Err(rom::INVALID.into());
                }
                let Some(crate::runtime::bundle::Constant {
                    ty: fret_loader::TY_INT_ID,
                    value: crate::runtime::bundle::ConstantValue::Bits(max),
                }) = rom::literal(&bundle, binding.dag)
                else {
                    return Err(rom::INVALID.into());
                };
                if (max as i64) <= 0 {
                    return Err(rom::INVALID.into());
                }
                max
            } else {
                u64::MAX
            }
        };
        let slot = |raw| {
            (raw != NO_REF)
                .then(|| u16::try_from(raw).map_err(|_| rom::INVALID))
                .transpose()
        };
        let (item_slot, index_slot) = (slot(item_slot)?, slot(index_slot)?);
        if item_slot.is_some() && item_slot == index_slot {
            return Err(rom::INVALID.into());
        }
        let outer = self
            .mount
            .instances
            .get(site.instance)
            .ok_or(rom::INVALID)?;
        let parent = site
            .parent
            .map_or(outer.identity, |parent| self.mount.nodes[parent].identity);
        let header = u64::from(lo) | u64::from(hi) << 32;
        let occurrence = self
            .loop_sites
            .entry((outer.identity, parent, header))
            .or_default();
        let mut identity_bytes = [0; 28];
        identity_bytes[..8].copy_from_slice(&outer.identity.to_le_bytes());
        identity_bytes[8..16].copy_from_slice(&parent.to_le_bytes());
        identity_bytes[16..24].copy_from_slice(&header.to_le_bytes());
        identity_bytes[24..].copy_from_slice(&occurrence.to_le_bytes());
        *occurrence += 1;
        let loop_identity = blake3_64(&identity_bytes);
        let (items, window) = if virtualized {
            let Some(window) = self.virtual_window(index, site, source)? else {
                return Ok(());
            };
            (None, Some(window))
        } else {
            self.loop_dags.push((site.instance, source));
            let inputs = style::Inputs::app(
                self.mount,
                self.store,
                Some(site.instance),
                site.parent,
                None,
            );
            let Some(UiValue::List(items)) = style::owned_dag(&bundle, source, &inputs, self.tree)
            else {
                return Ok(());
            };
            (Some(items), None)
        };
        let count = items.as_ref().map_or_else(
            || {
                window
                    .as_ref()
                    .map_or(0, |(_, admitted)| admitted.rows.len())
            },
            |items| items.len(),
        );
        if count as u64 > max {
            return Err(super::mount_error(
                "W603",
                "loop exceeds its @bounded maximum",
            ));
        }
        if count > MAX_MOUNT_NODES.saturating_sub(self.mount.nodes.len()) {
            return Err(QUOTA.into());
        }
        let mut duplicates = std::collections::BTreeMap::<u64, u32>::new();
        for ordinal in 0..count {
            let (item, virtual_key, item_index) = if let Some((snapshot, admitted)) = &window {
                let (index, key) = &admitted.rows[ordinal];
                let item = snapshot.row_at(*index).ok_or(rom::INVALID)?;
                (item, Some((snapshot.generation(), key)), *index)
            } else {
                (
                    items
                        .as_ref()
                        .and_then(|items| items.get(ordinal))
                        .ok_or(rom::INVALID)?,
                    None,
                    ordinal,
                )
            };
            let id = self.mount.instances.len();
            if id >= MAX_MOUNT_NODES {
                return Err(QUOTA.into());
            }
            let outer = self
                .mount
                .instances
                .get(site.instance)
                .ok_or(rom::INVALID)?;
            let mut parameters = outer.parameters.clone();
            if let Some(slot) = item_slot {
                parameters.insert(slot, item.clone());
            }
            if let Some(slot) = index_slot {
                parameters.insert(
                    slot,
                    UiValue::I64(i64::try_from(item_index).map_err(|_| rom::INVALID)?),
                );
            }
            self.mount.instances.push(Instance {
                owner: outer.owner,
                state_scope: outer.state_scope,
                caller: outer.caller,
                theme_parent: site.parent,
                parameters,
                loop_inputs: Some(LoopInputs {
                    #[cfg(feature = "source")]
                    row_key: None,
                    parent: site.instance,
                    source: (!virtualized).then_some(source),
                    item: item_slot,
                    index: index_slot,
                }),
                values: outer.values.clone(),
                contexts: outer.contexts.clone(),
                provided: outer.provided.clone(),
                host_parameters: outer.host_parameters.clone(),
                channels: outer.channels.clone(),
                actuals: outer.actuals.clone(),
                ..Instance::default()
            });
            let input = style::Inputs::app(self.mount, self.store, Some(id), None, None);
            let key_hash = if let Some((generation, key)) = virtual_key {
                virtual_key_hash(generation, key).ok_or(rom::INVALID)?
            } else {
                match style::owned_dag(&bundle, key, &input, self.tree) {
                    Some(UiValue::Str(value)) => blake3_64(value.as_bytes()),
                    Some(UiValue::I64(value)) => blake3_64(&value.to_le_bytes()),
                    Some(UiValue::U64(value)) => {
                        #[cfg(feature = "source")]
                        if let Some(inputs) = &mut self.mount.instances[id].loop_inputs {
                            inputs.row_key = Some((key, value));
                        }
                        blake3_64(&value.to_le_bytes())
                    }
                    _ => ordinal as u64,
                }
            };
            let duplicate = duplicates.entry(key_hash).or_default();
            let mut bytes = [0; 24];
            bytes[..8].copy_from_slice(&loop_identity.to_le_bytes());
            bytes[8..16].copy_from_slice(&key_hash.to_le_bytes());
            bytes[16..].copy_from_slice(&u64::from(*duplicate).to_le_bytes());
            let identity = blake3_64(&bytes);
            *duplicate += 1;
            self.mount.instances[id].identity = identity;
            self.walk(
                body as usize,
                &Site {
                    instance: id,
                    depth: site.depth + 1,
                    keyed_row: true,
                    ..site.clone()
                },
            )?;
        }
        Ok(())
    }

    fn virtual_window(
        &mut self,
        index: usize,
        site: &Site,
        source: u32,
    ) -> Result<Option<(VirtualAdapterSnapshot, Arc<AdmittedWindow>)>, BundleError> {
        let owner = self.owner(site)?;
        let bundle = self.mount.bundle.clone();
        let dag = bundle.dag(source).ok_or(rom::INVALID)?;
        let mut sources = dag.sources();
        let adapter_slot = sources
            .next()
            .filter(|source| source.opcode == OP_LOAD_EXTERN)
            .ok_or(rom::INVALID)?
            .a;
        if sources.next().is_some() {
            return Err(rom::INVALID.into());
        }
        let adapter = self
            .mount
            .rom
            .globals
            .iter()
            .find_map(|id| {
                let owner = self.mount.rom.owners.get(id)?;
                let declaration = owner.records.first()?;
                if declaration.tag == rom::EXTERN
                    && owner
                        .refs(declaration)
                        .any(|binding| binding.slot == Some(adapter_slot))
                {
                    bundle.string(declaration.symbol)
                } else {
                    None
                }
            })
            .ok_or(rom::INVALID)?;
        let directive = owner
            .children(index)
            .flat_map(|(index, _)| owner.children(index))
            .find_map(|(index, record)| {
                (record.tag == rom::DIRECTIVE_ATTACHMENT
                    && bundle.string(record.symbol) == Some("virtual"))
                .then_some(index)
            })
            .ok_or(rom::INVALID)?;
        let bindings: SmallVec<[Binding; 8]> = owner.directive_bindings(directive).collect();
        self.mount.virtual_revisions.insert(
            SmolStr::new(adapter),
            self.mount
                .virtual_adapters
                .get(adapter)
                .map(super::adapter_revision),
        );
        let binding = |name| {
            bindings
                .iter()
                .find(|value| bundle.string(value.name) == Some(name))
        };
        let integer = |name, default| -> Result<usize, BundleError> {
            let Some(binding) = binding(name) else {
                return Ok(default);
            };
            let Some(crate::runtime::bundle::Constant {
                ty: fret_loader::TY_INT_ID,
                value: crate::runtime::bundle::ConstantValue::Bits(n),
            }) = rom::literal(&bundle, binding.dag)
            else {
                return Err(rom::INVALID.into());
            };
            usize::try_from(n as i64).map_err(|_| rom::INVALID.into())
        };
        let capacity = integer("@virtual:capacity", MAX_MOUNT_NODES)?;
        if !(1..=MAX_MOUNT_NODES).contains(&capacity) {
            return Err(QUOTA.into());
        }
        let budget = WindowBudget {
            rows: integer("@virtual:rows", capacity)?,
            columns: binding("@virtual:cols")
                .map(|_| integer("@virtual:cols", capacity))
                .transpose()?,
            cells: capacity,
            frozen_rows: integer("@virtual:frozen_rows", 0)?,
            frozen_columns: integer("@virtual:frozen_cols", 0)?,
            overscan: integer("@virtual:overscan", 0)?,
        };
        #[cfg(feature = "source")]
        if let Some(parent) = site.parent {
            self.mount
                .virtual_budgets
                .entry(parent)
                .or_default()
                .insert(adapter.into(), budget);
        }
        if let Some(when) = binding("@virtual:when") {
            self.loop_dags.push((site.instance, when.dag));
            let input = style::Inputs::app(
                self.mount,
                self.store,
                Some(site.instance),
                site.parent,
                None,
            );
            let visible =
                style::owned(&bundle, *when, &input, self.tree).and_then(|value| value.as_bool());
            if visible != Some(true) {
                return Ok(None);
            }
        }
        let snapshot = self
            .mount
            .virtual_adapters
            .get(adapter)
            .ok_or_else(|| super::mount_error("E410", "virtual adapter snapshot is missing"))?;
        let admitted = VirtualAdmission::default()
            .admit(adapter, snapshot, budget)
            .map_err(|_| super::mount_error("E307", "virtual adapter window exceeds its budget"))?;
        if admitted.columns.is_some() {
            return Err(super::mount_error(
                "E307",
                "expected a one-dimensional virtual adapter",
            ));
        }
        let adapter_items = bundle.child_type(dag.result_ty, 0).ok_or(rom::INVALID)?;
        let item_ty = bundle.child_type(adapter_items, 0).ok_or(rom::INVALID)?;
        for (index, _) in &admitted.rows {
            let item = snapshot.row_at(*index).ok_or(rom::INVALID)?;
            if !super::vm::accepts_ui(
                &bundle,
                &super::events::RecordFields(&self.mount.record_fields),
                item_ty,
                item,
            ) {
                return Err(super::mount_error(
                    "E205",
                    "virtual item does not match the declared adapter type",
                ));
            }
        }
        Ok(Some((snapshot.clone(), admitted)))
    }

    fn owner(&self, site: &Site) -> Result<&Owner, BundleError> {
        let id = self
            .mount
            .instances
            .get(site.instance)
            .ok_or(rom::INVALID)?
            .owner;
        self.mount
            .rom
            .owners
            .get(&id)
            .ok_or_else(|| rom::INVALID.into())
    }
}

fn virtual_key_hash(generation: u64, key: &ValueKey) -> Option<u64> {
    let mut hash = fret_loader::Blake3Hasher::new();
    hash.update(&generation.to_le_bytes());
    match key {
        ValueKey::I64(value) => {
            hash.update(b"i");
            hash.update(&value.to_le_bytes());
        }
        ValueKey::U64(value) => {
            hash.update(b"u");
            hash.update(&value.to_le_bytes());
        }
        ValueKey::Str(value) => {
            hash.update(b"s");
            hash.update(value.as_bytes());
        }
        _ => return None,
    }
    let [a, b, c, d, e, f, g, h, ..] = hash.finalize();
    Some(u64::from_le_bytes([a, b, c, d, e, f, g, h]))
}

fn actual_properties(owner: &Owner, index: usize) -> Vec<Actual> {
    actual_records(owner, index)
        .filter(|(_, actual)| actual.tag == rom::ACTUAL)
        .flat_map(|(index, record)| actual_bindings(owner, index, record))
        .collect()
}

fn actual_records(owner: &Owner, index: usize) -> impl Iterator<Item = (usize, &rom::Record)> {
    owner
        .children(index)
        .filter(|(_, r)| r.tag == rom::ACTUALS)
        .flat_map(|(i, _)| owner.children(i))
}

fn actual_bindings<'a>(
    owner: &'a Owner,
    index: usize,
    record: &'a rom::Record,
) -> impl Iterator<Item = Actual> + 'a {
    let flags = owner
        .children(index)
        .find_map(|(_, binding)| (binding.tag == rom::BINDING).then_some(binding.flags))
        .unwrap_or_default();
    owner.refs(record).map(move |value| Actual { value, flags })
}

fn validate_host_properties(
    bundle: &FretBundle,
    spec: &crate::patch::TagSpec,
    props: &[super::Property],
    site: (u16, u32),
) -> Result<(), BundleError> {
    use crate::ValueKind;
    use fret_loader::*;

    for property in spec.properties() {
        let key = style::property_key(spec.tag, property.name);
        let error = |missing| BundleError::ControlProperty {
            tag: spec.tag,
            property: property.name,
            missing,
            site,
        };
        let mut unconditional = false;
        for prop in props.iter().filter(|prop| {
            bundle
                .string(prop.binding.name)
                .is_some_and(|name| style::property_key(spec.tag, name) == key)
        }) {
            unconditional |= prop.guards.is_empty();
            let Some(expected) = spec
                .authored_property_kind(property.name)
                .and_then(crate::schema::PropType::value_kind)
            else {
                continue;
            };
            let ty = bundle.dag(prop.binding.dag).ok_or(rom::INVALID)?.result_ty;
            let nominal = bundle.nominal_kind(ty);
            let actual = match ty & !NULLABLE_TYPE_BIT {
                TY_BOOL_ID => Some(ValueKind::Bool),
                TY_INT_ID => Some(ValueKind::I64),
                TY_U64_ID => Some(ValueKind::U64),
                TY_NUMBER_ID | TY_RATIO_ID | TY_RATIO_SCALE_ID => Some(ValueKind::F64),
                TY_LENGTH_ID => Some(ValueKind::Length),
                TY_COLOR_ID => Some(ValueKind::Color),
                TY_STRING_ID => Some(ValueKind::Str),
                _ if nominal == Some(NominalTypeKind::List) => Some(ValueKind::List),
                _ if nominal == Some(NominalTypeKind::Struct) => Some(ValueKind::Object),
                _ => None,
            };
            if actual.is_some_and(|kind| kind != expected)
                || ty == TY_NULL_LITERAL && property.required
            {
                return Err(error(false));
            }
        }
        if property.required && !unconditional {
            return Err(error(true));
        }
    }
    Ok(())
}

fn collect_directive(
    owner: &Owner,
    index: usize,
    instance: usize,
    bundle: &FretBundle,
    props: &mut Vec<super::Property>,
    portal_host: &mut bool,
    guards: &SmallVec<[Guard; 2]>,
) {
    *portal_host |= owner
        .records
        .get(index)
        .and_then(|r| bundle.string(r.symbol))
        == Some("portal_host");
    props.extend(
        owner
            .directive_bindings(index)
            .map(|binding| super::Property {
                binding,
                instance,
                guards: guards.clone(),
                directive: Some(index),
            }),
    );
}

fn collect_body(
    owner: &Owner,
    index: usize,
    instance: usize,
    props: &mut Vec<super::Property>,
    bundle: &FretBundle,
    portal_host: &mut bool,
    guards: SmallVec<[Guard; 2]>,
) {
    for (i, record) in owner.children(index) {
        match record.tag {
            rom::PROPERTY | rom::BINDING => {
                props.extend(owner.refs(record).map(|binding| super::Property {
                    binding,
                    instance,
                    guards: guards.clone(),
                    directive: None,
                }))
            }
            rom::DIRECTIVE => {
                for (index, _) in owner
                    .children(i)
                    .filter(|(_, r)| r.tag == rom::DIRECTIVE_ATTACHMENT)
                {
                    collect_directive(owner, index, instance, bundle, props, portal_host, &guards);
                }
            }
            rom::COMMAND_CONTEXT => collect_command_context(owner, i, instance, &guards, props),
            rom::WHEN => {
                let Some(&dag) = owner.payload(record).first() else {
                    continue;
                };
                let mut nested = guards.clone();
                nested.push(Guard {
                    instance,
                    dag,
                    sense: true,
                });
                collect_body(owner, i, instance, props, bundle, portal_host, nested);
            }
            _ => {}
        }
    }
}

fn collect_command_context(
    owner: &Owner,
    index: usize,
    instance: usize,
    guards: &SmallVec<[Guard; 2]>,
    props: &mut Vec<super::Property>,
) {
    props.extend(
        owner
            .children(index)
            .filter(|(_, entry)| matches!(entry.tag, rom::CONTEXT_ENTRY | rom::CONTEXT_MASK))
            .flat_map(|(_, entry)| owner.refs(entry))
            .map(|binding| super::Property {
                binding,
                instance,
                guards: guards.clone(),
                directive: None,
            }),
    );
}

fn site_identity(
    bundle: &FretBundle,
    instance: u64,
    owner: &Owner,
    record: usize,
) -> Result<u64, BundleError> {
    use fret_loader::Blake3Hasher;
    let site = owner.records.get(record).ok_or(rom::INVALID)?;
    let mut hash = Blake3Hasher::new();
    hash.update(&instance.to_le_bytes());
    hash.update(&site.tag.to_le_bytes());
    if let Some(symbol) = bundle.string(site.symbol) {
        hash.update(symbol.as_bytes());
    }
    if let Some(handle) = bundle.string(site.handle) {
        hash.update(&[1]);
        hash.update(handle.as_bytes());
    } else {
        hash.update(&[0]);
        hash.update(&(record as u64).to_le_bytes());
    }
    let [a, b, c, d, e, f, g, h, ..] = hash.finalize();
    Ok(u64::from_le_bytes([a, b, c, d, e, f, g, h]))
}

fn scoped_identity(identity: u64, scope: u64) -> u64 {
    let mut bytes = [0; 16];
    bytes[..8].copy_from_slice(&identity.to_le_bytes());
    bytes[8..].copy_from_slice(&scope.to_le_bytes());
    blake3_64(&bytes)
}

fn parameter_records(owner: &Owner) -> impl Iterator<Item = (usize, &rom::Record)> {
    owner
        .children(0)
        .filter(|(_, r)| r.tag == rom::COMPONENT_PARAMS)
        .flat_map(|(i, _)| owner.children(i))
        .filter(|(_, r)| r.tag == rom::PARAM && r.flags & 3 != 3)
}

type Parameter<'a> = (u16, &'a str, Option<Binding>, u16);

pub(super) fn parameters<'a>(
    bundle: &'a FretBundle,
    owner: &Owner,
) -> Result<Vec<Parameter<'a>>, BundleError> {
    parameter_records(owner)
        .map(|(_, record)| {
            let &[slot] = owner.payload(record) else {
                return Err(rom::INVALID.into());
            };
            let slot = u16::try_from(slot).map_err(|_| rom::INVALID)?;
            let fallback = owner
                .refs(record)
                .find(|binding| binding.slot == Some(slot));
            Ok((
                slot,
                bundle.string(record.symbol).ok_or(rom::INVALID)?,
                fallback,
                record.flags & 3,
            ))
        })
        .collect()
}
