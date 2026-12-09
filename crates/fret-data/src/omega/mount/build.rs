//! Cold instantiation of a checked preorder template.

use std::collections::BTreeSet;

use fret_core::{CommitPolicy, NodeId, UiTree, WriteBinding, semantics::SemanticsFlags};
use fret_loader::{OP_LOAD_EXTERN, OP_LOAD_PARAM, SafeBytes, TAINT_PUBLIC, blake3_64};
use smallvec::SmallVec;
use smol_str::SmolStr;

use super::rom::{NO_REF, Owner};
use super::{
    Binding, DataStore, Guard, Instance, MountedOmegaBundle, OmegaBundle, OmegaLoadError, QUOTA,
    Retained, UiValue, rom, style, tree_error,
};

pub(super) const MAX_MOUNT_NODES: usize = 32_768;
const MAX_EXPANSION_DEPTH: usize = 96;

struct Build<'a> {
    mount: &'a mut MountedOmegaBundle,
    tree: &'a mut UiTree,
    store: &'a DataStore,
}

#[derive(Clone)]
struct Site {
    instance: usize,
    parent: Option<usize>,
    parent_node: NodeId,
    gates: SmallVec<[Guard; 2]>,
    depth: usize,
    caller: Option<(usize, usize)>,
}

#[derive(Clone, Copy)]
struct Actual {
    value: Binding,
    flags: u16,
}

impl MountedOmegaBundle {
    pub(super) fn instantiate(
        &mut self,
        tree: &mut UiTree,
        store: &DataStore,
        entry: u16,
        parameters: &[(&str, UiValue)],
    ) -> Result<(), OmegaLoadError> {
        for &id in &self.rom.globals {
            let Some(owner) = self.rom.owners.get(&id) else {
                continue;
            };
            for binding in &owner.bindings {
                if let Some(slot) = binding.slot {
                    let inputs = style::Inputs::app(self, store, None, None, None);
                    let value =
                        style::owned(&self.bundle, *binding, &inputs, tree).unwrap_or_default();
                    self.globals.insert(slot, value);
                }
            }
        }
        let root = self.root;
        let mut build = Build {
            mount: self,
            tree,
            store,
        };
        let instance = build.instance(entry, None, parameters)?;
        build.walk(
            0,
            &Site {
                instance,
                parent: None,
                parent_node: root,
                gates: SmallVec::new(),
                depth: 0,
                caller: None,
            },
        )
    }
}

impl Build<'_> {
    fn instance(
        &mut self,
        owner: u16,
        caller: Option<(usize, usize)>,
        provided: &[(&str, UiValue)],
    ) -> Result<usize, OmegaLoadError> {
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
        let params = parameters(&self.mount.bundle, definition);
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
            ..Instance::default()
        });
        for (slot, name, default) in params {
            let value = if let Some((_, value)) = provided.iter().find(|(n, _)| *n == name) {
                self.mount.instances[id].provided.push(slot);
                self.mount.instances[id].host_parameters.push(slot);
                Some(value.clone())
            } else if let Some((parent, _)) = caller
                && let Some(actual) = actuals
                    .iter()
                    .find(|actual| self.mount.bundle.string(actual.value.name) == Some(name))
            {
                let channel = self.write_channel(parent, *actual);
                self.mount.instances[id].provided.push(slot);
                self.mount.instances[id]
                    .actuals
                    .push((parent, slot, actual.value));
                if let Some(channel) = channel {
                    self.mount.instances[id].channels.insert(slot, channel);
                }
                let inputs = style::Inputs::app(self.mount, self.store, Some(parent), None, None);
                style::owned(&self.mount.bundle, actual.value, &inputs, self.tree)
            } else if let Some(default) = default {
                let inputs = style::Inputs::app(self.mount, self.store, Some(id), None, None);
                style::owned(&self.mount.bundle, default, &inputs, self.tree)
            } else {
                None
            };
            if let Some(value) = value {
                self.mount.instances[id].parameters.insert(slot, value);
            }
        }
        let bindings: Vec<_> = self.mount.rom.owners[&owner]
            .records
            .iter()
            .filter(|r| {
                matches!(
                    r.tag,
                    rom::STATE | rom::LET | rom::COMPUTED | rom::OUT | rom::PURE_ALIAS
                )
            })
            .flat_map(|r| {
                self.mount.rom.owners[&owner]
                    .refs(r)
                    .map(move |binding| (r.tag, binding))
            })
            .collect();
        for (tag, binding) in bindings {
            if let Some(slot) = binding.slot {
                let inputs = style::Inputs::app(self.mount, self.store, Some(id), None, None);
                let value = style::owned(&self.mount.bundle, binding, &inputs, self.tree)
                    .unwrap_or_default();
                self.mount.instances[id].values.insert(slot, value);
                if tag != rom::STATE {
                    self.mount.instances[id].live_bindings.push(binding);
                }
            }
        }
        Ok(id)
    }

    fn walk(&mut self, index: usize, site: &Site) -> Result<(), OmegaLoadError> {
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
                for child in children() {
                    self.walk(child, &next)?;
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
            rom::FOR => self.eager_loop(index, site)?,
            rom::SLOT => {
                let name = self.mount.bundle.string(record.symbol).map(str::to_owned);
                let fallback = children();
                let mut fill = None;
                if let Some((caller, call)) = site.caller {
                    let caller_site = Site {
                        instance: caller,
                        caller: None,
                        ..next.clone()
                    };
                    let caller_owner = self.owner(&caller_site)?;
                    if let Some((body, _)) = caller_owner
                        .children(call)
                        .find(|(_, r)| r.tag == rom::NODE_BODY)
                    {
                        fill = caller_owner
                            .children(body)
                            .find(|(_, r)| {
                                r.tag == rom::FILL
                                    && self.mount.bundle.string(r.symbol) == name.as_deref()
                            })
                            .map(|(record, _)| (record, caller_site));
                    }
                }
                if let Some((record, caller_site)) = fill {
                    self.walk(record, &caller_site)?;
                } else {
                    for child in fallback {
                        self.walk(child, &next)?;
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn node(&mut self, index: usize, site: &Site) -> Result<(), OmegaLoadError> {
        let owner = self.owner(site)?;
        let record = owner.records.get(index).ok_or(rom::INVALID)?;
        let handle = self.mount.bundle.string(record.handle).map(SmolStr::new);
        if record.flags & rom::NODE_COMPONENT != 0 {
            let &[callee] = owner.payload(record) else {
                return Err(rom::INVALID.into());
            };
            let callee = u16::try_from(callee).map_err(|_| rom::INVALID)?;
            let before = self.mount.nodes.len();
            let caller = (site.instance, index);
            let instance = self.instance(callee, Some(caller), &[])?;
            self.walk(
                0,
                &Site {
                    instance,
                    caller: Some(caller),
                    ..site.clone()
                },
            )?;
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
        let symbol = self
            .mount
            .bundle
            .string(record.symbol)
            .ok_or(rom::INVALID)?;
        let identity = site_identity(
            &self.mount.bundle,
            self.mount.instances[site.instance].identity,
            owner,
            index,
        )?;
        let (mut kind, mut base) = style::primitive(symbol, record.flags);
        let secret = record.flags & rom::NODE_SECRET != 0;
        let tag = crate::schema::registered_tag(&self.mount.tags, symbol)
            .or_else(|| crate::schema::builtin_tag(symbol));
        let mut semantics = tag.and_then(|spec| spec.omega_defaults(&mut kind, &mut base));
        if secret {
            base.overflow_x = fret_core::layout::Overflow::Clip;
            base.overflow_y = fret_core::layout::Overflow::Clip;
            semantics
                .get_or_insert_default()
                .flags
                .insert(SemanticsFlags::SECRET);
        }
        let authored_part = owner.children(index).find_map(|(_, part)| {
            if part.tag != rom::PART {
                return None;
            }
            Some((self.mount.bundle.string(part.symbol)?, part.flags))
        });
        let part_name = authored_part.map(|(name, _)| SmolStr::new(name));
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
        self.project_actuals(
            owner,
            index,
            site.instance,
            symbol,
            &mut props,
            &mut writebacks,
        );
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
        if let Some((caller, call)) = site.caller
            && owner
                .children(index)
                .any(|(_, r)| r.tag == rom::ROOT_SPREAD)
            && let Some(caller_owner) = self
                .mount
                .instances
                .get(caller)
                .and_then(|instance| self.mount.rom.owners.get(&instance.owner))
        {
            self.project_actuals(
                caller_owner,
                call,
                caller,
                symbol,
                &mut props,
                &mut writebacks,
            );
        }
        let tag = SmolStr::new(symbol);
        let has_theme = props
            .iter()
            .any(|p| self.mount.bundle.string(p.binding.name) == Some("@theme:apply"));
        let node = self.tree.spawn(kind, base.clone());
        if let Err(error) = self.tree.append_child(site.parent_node, node) {
            let _ = self.tree.remove_subtree(node);
            return Err(tree_error(error));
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
        if semantics.is_some() {
            self.tree
                .node_mut(node)
                .map_err(tree_error)?
                .set_semantics(semantics.clone())
                .map_err(tree_error)?;
        }
        self.tree.set_write_bindings(node, &writebacks);
        let parent = self.mount.nodes.len();
        self.mount.nodes.push(Retained {
            tag,
            part_name,
            semantics,
            writebacks,
            node,
            identity,
            instance: site.instance,
            parent: site.parent,
            base,
            props,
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
            motion: None,
        });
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
                    gates: SmallVec::new(),
                    ..site.clone()
                },
            )?;
        }
        Ok(())
    }

    fn project_actuals(
        &self,
        owner: &Owner,
        record: usize,
        instance: usize,
        tag: &str,
        props: &mut Vec<super::Property>,
        writebacks: &mut super::NodeWritebacks,
    ) {
        for actual in actual_properties(owner, record) {
            if let Some(name) = self.mount.bundle.string(actual.value.name) {
                let property = crate::schema::canonical_property(tag, name);
                writebacks.retain(|(key, _)| key != property);
                if let Some(binding) = self.write_channel(instance, actual) {
                    writebacks.push((SmolStr::new(property), binding));
                }
            }
            props.push(super::Property {
                binding: actual.value,
                instance,
                guards: SmallVec::new(),
                directive: None,
            });
        }
    }

    fn write_channel(&self, instance: usize, actual: Actual) -> Option<WriteBinding> {
        if actual.flags & 3 < 2 || actual.value.taint != TAINT_PUBLIC {
            return None;
        }
        let dag = self.mount.bundle.dag(actual.value.dag)?;
        let &[opcode, _, low, high, ..] = dag.ops.first_chunk::<8>()?;
        if dag.ops.len() != 8 {
            return None;
        }
        let slot = u16::from_le_bytes([low, high]);
        let mut channel = match opcode {
            OP_LOAD_PARAM => *self.mount.instances.get(instance)?.channels.get(&slot)?,
            OP_LOAD_EXTERN => WriteBinding {
                path: self.mount.writeback_channel(slot)?,
                commit: CommitPolicy::Change,
            },
            _ => return None,
        };
        if !self.store.is_host_source(channel.path)
            || self.store.privacy(channel.path) != Some(crate::PathPrivacy::Public)
        {
            return None;
        }
        channel.commit = match actual.flags >> 2 {
            0 => channel.commit,
            1 => CommitPolicy::Change,
            2 => CommitPolicy::Blur,
            4 => CommitPolicy::Enter,
            _ => return None,
        };
        Some(channel)
    }

    fn eager_loop(&mut self, index: usize, site: &Site) -> Result<(), OmegaLoadError> {
        let owner = self.owner(site)?;
        let record = owner.records.get(index).ok_or(rom::INVALID)?;
        let &[source, key, body] = owner.payload(record) else {
            return Err(rom::INVALID.into());
        };
        if body as usize <= index || body as usize >= record.end {
            return Err(rom::INVALID.into());
        }
        let bundle = self.mount.bundle.clone();
        let mut slots = read_params(&bundle, owner, body as usize..record.end);
        if let Some(dag) = bundle.dag(key) {
            slots.extend(param_slots(dag));
        }
        let outer = self
            .mount
            .instances
            .get(site.instance)
            .ok_or(rom::INVALID)?;
        slots.retain(|slot| !outer.parameters.contains_key(slot));
        let loop_identity = site_identity(&bundle, outer.identity, owner, index)?;
        let inputs = style::Inputs::app(self.mount, self.store, Some(site.instance), None, None);
        let Some(items) = style::owned_dag(&bundle, source, &inputs, self.tree) else {
            return Ok(());
        };
        let UiValue::List(items) = items else {
            return Ok(());
        };
        if items.len() > MAX_MOUNT_NODES.saturating_sub(self.mount.nodes.len()) {
            return Err(QUOTA.into());
        }
        let item_slot = slots.iter().next().copied();
        let index_slot = slots.iter().nth(1).copied();
        let mut duplicates = std::collections::BTreeMap::<u64, u32>::new();
        for (ordinal, item) in items.iter().enumerate() {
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
                parameters.insert(slot, UiValue::I64(ordinal as i64));
            }
            self.mount.instances.push(Instance {
                owner: outer.owner,
                parameters,
                values: outer.values.clone(),
                provided: outer.provided.clone(),
                host_parameters: outer.host_parameters.clone(),
                channels: outer.channels.clone(),
                ..Instance::default()
            });
            let input = style::Inputs::app(self.mount, self.store, Some(id), None, None);
            let key_value = style::owned_dag(&bundle, key, &input, self.tree);
            let key_hash = match key_value {
                Some(UiValue::Str(value)) => blake3_64(value.as_bytes()),
                Some(UiValue::I64(value)) => blake3_64(&value.to_le_bytes()),
                Some(UiValue::U64(value)) => blake3_64(&value.to_le_bytes()),
                _ => ordinal as u64,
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
                    ..site.clone()
                },
            )?;
        }
        Ok(())
    }

    fn owner(&self, site: &Site) -> Result<&Owner, OmegaLoadError> {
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

fn actual_properties(owner: &Owner, index: usize) -> Vec<Actual> {
    owner
        .children(index)
        .filter(|(_, r)| r.tag == rom::ACTUALS)
        .flat_map(|(i, _)| owner.children(i))
        .filter(|(_, actual)| actual.tag == rom::ACTUAL)
        .flat_map(|(index, record)| {
            let flags = owner
                .children(index)
                .find_map(|(_, binding)| (binding.tag == rom::BINDING).then_some(binding.flags))
                .unwrap_or_default();
            owner.refs(record).map(move |value| Actual { value, flags })
        })
        .collect()
}

fn collect_directive(
    owner: &Owner,
    index: usize,
    instance: usize,
    bundle: &OmegaBundle,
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
    bundle: &OmegaBundle,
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

fn read_params(
    bundle: &OmegaBundle,
    owner: &Owner,
    records: std::ops::Range<usize>,
) -> BTreeSet<u16> {
    owner
        .records
        .get(records)
        .into_iter()
        .flatten()
        .flat_map(|r| owner.refs(r))
        .filter_map(|binding| bundle.dag(binding.dag))
        .flat_map(param_slots)
        .collect()
}

fn param_slots(dag: crate::omega::bundle::Dag<'_>) -> impl Iterator<Item = u16> + '_ {
    dag.ops.as_chunks::<8>().0.iter().filter_map(|op| {
        let r = SafeBytes(op);
        (r.u8_at(0) == Some(OP_LOAD_PARAM))
            .then(|| r.u16_le(2))
            .flatten()
    })
}

fn site_identity(
    bundle: &OmegaBundle,
    instance: u64,
    owner: &Owner,
    record: usize,
) -> Result<u64, OmegaLoadError> {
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

fn parameters<'a>(bundle: &'a OmegaBundle, owner: &Owner) -> Vec<(u16, &'a str, Option<Binding>)> {
    let params: Vec<_> = owner
        .children(0)
        .filter(|(_, r)| r.tag == rom::COMPONENT_PARAMS)
        .flat_map(|(i, _)| owner.children(i))
        .filter(|(_, r)| r.tag == rom::PARAM && r.flags & 3 != 3)
        .filter_map(|(_, r)| {
            Some((
                bundle.string(r.symbol)?,
                owner.refs(r).find(|b| b.slot.is_some()),
            ))
        })
        .collect();
    let used = read_params(bundle, owner, 0..owner.records.len());
    let base = params.iter().enumerate().find_map(|(index, (_, binding))| {
        binding
            .as_ref()?
            .slot?
            .checked_sub(u16::try_from(index).ok()?)
    });
    if let Some(base) = base {
        params
            .into_iter()
            .enumerate()
            .filter_map(|(index, (name, fallback))| {
                Some((
                    base.checked_add(u16::try_from(index).ok()?)?,
                    name,
                    fallback,
                ))
            })
            .collect()
    } else if used.len() == params.len() {
        used.into_iter()
            .zip(params)
            .map(|(id, (name, fallback))| (id, name, fallback))
            .collect()
    } else {
        Vec::new()
    }
}
