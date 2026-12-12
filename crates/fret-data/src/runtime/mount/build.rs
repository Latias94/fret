//! Cold instantiation of a checked preorder template.

use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Range,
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
    patch::{
        AdmittedWindow, VirtualAdapterSnapshot, VirtualAdmission, VirtualItemKey, WindowBudget,
    },
    store::ValueField,
};

use super::rom::{NO_REF, Owner};
use super::{
    Binding, BundleError, DataStore, FretBundle, Guard, Instance, LiveBinding, MountedBundle,
    NodeDefaults, QUOTA, Retained, UiValue, WriteChannel, WriteTarget, rom, style, tree_error,
    virtual_window::{
        AdmittedItems, EditPin, EditPins, Occupant, WindowGeometry, admit_window, occupant_value,
    },
};

pub(super) const MAX_MOUNT_NODES: usize = 32_768;
const MAX_SETTLE_PASSES: usize = 96;
const MAX_EXPANSION_DEPTH: usize = 256;

pub(super) struct VirtualSource {
    pub(super) name: SmolStr,
    pub(super) ty: u16,
    pub(super) handle: UiValue,
}

pub(super) struct VirtualWindow {
    pub(super) budget: WindowBudget,
    pub(super) admitted: Arc<AdmittedWindow>,
    pub(super) item_ty: u16,
    pub(super) rows: Vec<VirtualRow>,
    pub(super) identity: u64,
    pub(super) parent: Option<usize>,
    pub(super) extents: [Option<u64>; 2],
    pub(super) geometry: WindowGeometry,
    pub(super) grid_placements: Option<Vec<super::virtual_window::Placement>>,
    pub(super) edit_pins: SmallVec<[EditPin; 1]>,
    pub(super) max_items: u64,
}

#[derive(Clone)]
pub(super) struct VirtualRow {
    pub(super) frames: Range<usize>,
    pub(super) nodes: Range<usize>,
    pub(super) occupant: Occupant,
    pub(super) lease: crate::patch::VirtualKeyLease,
    pub(super) public_geometry: bool,
}

#[cfg(feature = "source")]
pub(super) struct VirtualRowRoot {
    pub(super) adapter: SmolStr,
    pub(super) generation: u64,
    pub(super) key: crate::patch::VirtualItemKey,
}

pub(super) fn virtual_sources(
    bundle: &FretBundle,
    rom: &rom::Templates,
) -> Result<BTreeMap<u16, VirtualSource>, BundleError> {
    let mut sources = BTreeMap::new();
    for &id in &rom.globals {
        let owner = &rom.owners[&id];
        let record = &owner.records[0];
        if record.tag != rom::EXTERN {
            continue;
        }
        let Some(binding) = owner
            .refs(record)
            .find(|binding| bundle.string(binding.name) == Some("virtual_adapter"))
        else {
            continue;
        };
        let slot = binding.slot.ok_or(rom::INVALID)?;
        let ty = bundle.dag(binding.dag).ok_or(rom::INVALID)?.result_ty;
        if bundle.nominal_kind(ty) != Some(fret_loader::NominalTypeKind::Struct)
            || bundle.child_count(ty) != Some(2)
            || !bundle.child_type(ty, 0).is_some_and(|items| {
                bundle.nominal_kind(items) == Some(fret_loader::NominalTypeKind::List)
            })
            || bundle.child_type(ty, 1) != Some(fret_loader::TY_U64_ID)
        {
            return Err(rom::INVALID.into());
        }
        let name = bundle.string(owner.name).ok_or(rom::INVALID)?.into();
        let handle =
            UiValue::List([UiValue::List(Arc::from([])), UiValue::U64(u64::from(slot))].into());
        sources.insert(slot, VirtualSource { name, ty, handle });
    }
    Ok(sources)
}

struct Build<'a> {
    mount: &'a mut MountedBundle,
    tree: &'a mut UiTree,
    store: &'a DataStore,
    defaults: BTreeMap<(u32, u16, Option<&'static str>), Arc<NodeDefaults>>,
    input_roles: &'a [(SmolStr, fret_core::SeatId)],
    branches: Vec<Branch>,
    loop_dags: Vec<(usize, u32)>,
    ports: BTreeMap<(usize, u16), super::ports::Read>,
    controller_scopes: BTreeMap<usize, usize>,
    public_parts: BTreeMap<(usize, u32), SmallVec<[usize; 1]>>,
    settled_branches: BTreeMap<(u64, usize), u32>,
    edit_pins: Option<&'a EditPins>,
    prior_state: Option<super::reload::PriorState<'a>>,
    #[cfg(feature = "source")]
    seeded_entry: bool,
}

#[derive(Clone, Copy)]
pub(super) struct Branch {
    pub(super) instance: usize,
    pub(super) parent: Option<usize>,
    record: usize,
    pub(super) selected: u32,
}

impl Branch {
    pub(super) fn dags(self, mount: &MountedBundle) -> impl Iterator<Item = u32> + '_ {
        let owner = &mount.rom.owners[&mount.instances[self.instance].owner];
        let record = &owner.records[self.record];
        owner.payload(record).first().copied().into_iter().chain(
            owner.children(self.record).filter_map(move |(_, arm)| {
                (record.tag == rom::MATCH && arm.tag == rom::ARM)
                    .then(|| owner.payload(arm).first().copied())
                    .flatten()
            }),
        )
    }

    fn select(
        self,
        owner: &Owner,
        mut evaluate: impl FnMut(u32) -> Result<Option<bool>, BundleError>,
    ) -> Result<u32, BundleError> {
        let record = owner.records.get(self.record).ok_or(rom::INVALID)?;
        let &[dag, yes, no] = owner.payload(record) else {
            return Err(rom::INVALID.into());
        };
        if record.tag == rom::IF {
            for branch in [yes, no].into_iter().filter(|&branch| branch != NO_REF) {
                if branch as usize <= self.record || branch as usize >= record.end {
                    return Err(rom::INVALID.into());
                }
            }
            return Ok(if evaluate(dag)? == Some(true) {
                yes
            } else {
                no
            });
        }
        // A successful scrutinee can be null. A fault admits no arm, including
        // patterns whose compiled predicate is the constant true.
        if evaluate(dag)?.is_some() {
            for (index, arm) in owner
                .children(self.record)
                .filter(|(_, arm)| arm.tag == rom::ARM)
            {
                let dag = *owner.payload(arm).first().ok_or(rom::INVALID)?;
                if evaluate(dag)? == Some(true) {
                    return Ok(index as u32);
                }
            }
        }
        Ok(NO_REF)
    }

    pub(super) fn resolve(
        self,
        mount: &MountedBundle,
        store: &DataStore,
        tree: &mut UiTree,
        environment: Option<crate::SurfaceEnvironment>,
        values: Option<&super::ports::ProbeValues>,
    ) -> Result<u32, BundleError> {
        let owner = &mount.rom.owners[&mount.instances[self.instance].owner];
        self.select(owner, |dag| {
            let input =
                style::Inputs::app(mount, store, Some(self.instance), self.parent, Some(tree))
                    .with_structure_inputs(environment, values);
            Ok(
                super::vm::evaluate_with(&mount.bundle, dag, &input, tree, |result, _| {
                    result.value().as_bool().unwrap_or(false)
                })
                .ok(),
            )
        })
    }
}

#[derive(Clone, Copy)]
pub(super) struct LoopInputs {
    pub(super) frame: usize,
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
    structural_branch: bool,
    controller: Option<(&'static str, usize)>,
    wrapped_symbol: Option<u32>,
    root_directives: SmallVec<[(usize, usize); 2]>,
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

enum Step {
    Record {
        index: usize,
        site: Site,
    },
    Items {
        remaining_rev: SmallVec<[usize; 16]>,
        site: Site,
        handle_provide: bool,
    },
    FinishComponent(Box<FinishComponent>),
    FinishSlot {
        index: usize,
        site: Site,
        first: usize,
    },
    Loop(Box<LoopFrame>),
}

struct FinishComponent {
    index: usize,
    site: Site,
    callee: u16,
    instance: usize,
    before: usize,
    body: Option<usize>,
    handle: Option<SmolStr>,
    projects_directives: bool,
}

struct LoopFrame {
    site: Site,
    source: u32,
    key: u32,
    body: usize,
    item_slot: Option<u16>,
    index_slot: Option<u16>,
    virtualized: bool,
    loop_identity: u64,
    items: Option<Arc<[UiValue]>>,
    window: Option<(
        SmolStr,
        VirtualAdapterSnapshot,
        VirtualWindow,
        Vec<Occupant>,
    )>,
    count: usize,
    ordinal: usize,
    duplicates: BTreeMap<u64, u32>,
    active_row: Option<(usize, usize, usize)>,
}

fn children_rev(owner: &Owner, index: usize) -> SmallVec<[usize; 16]> {
    let mut items: SmallVec<[usize; 16]> = owner.children(index).map(|(i, _)| i).collect();
    items.reverse();
    items
}

impl MountedBundle {
    pub(super) fn instantiate(
        &mut self,
        (tree, store): (&mut UiTree, &DataStore),
        entry: u16,
        parameters: &[(&str, UiValue)],
        input_roles: &[(SmolStr, fret_core::SeatId)],
        previous: Option<(
            &MountedBundle,
            Option<&super::reload::RetainedOutput<'_>>,
            Option<&EditPins>,
        )>,
        #[cfg(feature = "source")] mut row_seed: Option<&mut super::row_pool::RowSeed<'_>>,
    ) -> Result<(), BundleError> {
        let prior_state = previous.map(|(mount, retained_output, _)| {
            let mut prior = super::reload::PriorState::new(mount);
            prior.forget_revoked_rows(&self.virtual_adapters);
            prior.retained_output = retained_output;
            prior
        });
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
            branches: Vec::new(),
            loop_dags: Vec::new(),
            ports: BTreeMap::new(),
            controller_scopes: BTreeMap::new(),
            public_parts: BTreeMap::new(),
            settled_branches: BTreeMap::new(),
            edit_pins: previous.and_then(|(_, _, pins)| pins),
            prior_state,
            #[cfg(feature = "source")]
            seeded_entry: false,
        };
        if !previous.is_some_and(|(prior, ..)| {
            Arc::ptr_eq(&prior.rom, &build.mount.rom)
                && prior.entry.name == build.mount.entry.name
                && prior.input_roles == input_roles
        }) {
            build.validate_input_roles(entry)?;
        }
        for pass in 0..MAX_SETTLE_PASSES {
            let instance = build.instance(entry, None, None, None, parameters)?;
            let site = Site {
                instance,
                parent: None,
                parent_node: root,
                gates: SmallVec::new(),
                depth: 0,
                caller: None,
                providers: SmallVec::new(),
                projection: None,
                keyed_row: false,
                structural_branch: false,
                controller: build.controller(entry).map(|tag| (tag, instance)),
                wrapped_symbol: build.wrapped_symbol(entry),
                root_directives: SmallVec::new(),
            };
            #[cfg(feature = "source")]
            if let Some(seed) = row_seed.as_deref_mut() {
                build.seed_entry(&site, seed)?;
            }
            build.walk(0, &site)?;
            build.mount.port_schedule =
                super::ports::Schedule::build(build.mount, std::mem::take(&mut build.ports))?;
            if !build.settle_branches()? {
                break;
            }
            if pass + 1 == MAX_SETTLE_PASSES {
                return Err(super::mount_error(
                    "E216",
                    "structural output dependencies did not settle",
                ));
            }
            #[cfg(feature = "source")]
            if row_seed.is_some() {
                return Err(super::mount_error(
                    "E410",
                    "a pooled row cannot have dynamic structure",
                ));
            }
            build.clear_cold_projection()?;
        }
        build.finish()
    }
}

impl Build<'_> {
    fn finish(self) -> Result<(), BundleError> {
        let build = self;
        let loop_dags = build.loop_dags;
        let branches = build.branches;
        let branch_dags: Vec<_> = branches
            .iter()
            .flat_map(|branch| branch.dags(build.mount).map(|dag| (branch.instance, dag)))
            .collect();
        build.mount.has_structure = !branches.is_empty() || !loop_dags.is_empty();
        build.mount.loop_reads = build
            .mount
            .collect_structure_reads(loop_dags.iter().copied());
        build.mount.structural_reads = build
            .mount
            .collect_structure_reads(branch_dags.iter().copied());
        build.mount.structural_reads.extend(&build.mount.loop_reads);
        build.mount.branch_probe = super::ports::BranchProbe::new(build.mount, &branch_dags)?;
        build.mount.branches = branches;
        build.mount.has_structural_loops = !loop_dags.is_empty();
        build.mount.nodes.shrink_to_fit();
        for (index, node) in build.mount.nodes.iter_mut().enumerate() {
            node.features = super::dirty::Features::read(&build.mount.bundle, &node.props);
            if node.features.has(super::dirty::Features::FOCUS_REQUEST) {
                build.mount.focus_sites.push(index as u32);
            }
        }
        build.mount.reindex_nodes();
        Ok(())
    }
    fn settle_branches(&mut self) -> Result<bool, BundleError> {
        if self.mount.port_schedule.is_empty() || self.branches.is_empty() {
            return Ok(false);
        }
        self.mount.refresh_values(self.tree, self.store)?;
        let mut changed = false;
        for &branch in &self.branches {
            let selected = branch.resolve(
                self.mount,
                self.store,
                self.tree,
                self.mount.environment,
                None,
            )?;
            changed |= selected != branch.selected;
            let instance = &self.mount.instances[branch.instance];
            self.settled_branches
                .insert((instance.identity, branch.record), selected);
        }
        Ok(changed)
    }

    fn clear_cold_projection(&mut self) -> Result<(), BundleError> {
        while let Some(&child) = self.tree.children(self.mount.root).last() {
            if !self.tree.remove_subtree(child) {
                return Err(rom::INVALID.into());
            }
        }
        self.mount.nodes.clear();
        self.mount.instances.clear();
        self.mount.decorator_sites.clear();
        self.mount.portal_sites.clear();
        self.mount.event_sites.clear();
        self.mount.focus_sites.clear();
        self.mount.virtual_windows.clear();
        self.mount.caller_styles.clear();
        self.mount.port_schedule = Default::default();
        #[cfg(feature = "source")]
        {
            self.mount.virtual_budgets.clear();
            self.mount.virtual_row_roots.clear();
        }
        self.branches.clear();
        self.loop_dags.clear();
        self.controller_scopes.clear();
        self.public_parts.clear();
        Ok(())
    }

    #[cfg(feature = "source")]
    fn seed_entry(
        &mut self,
        site: &Site,
        seed: &mut super::row_pool::RowSeed<'_>,
    ) -> Result<(), BundleError> {
        if seed.is_empty() {
            return Ok(());
        }
        // Resolve declarations against their defaults before seeding the row.
        // Child calls and live bindings then see the initialized values.
        let owner = self.owner(site)?;
        let declarations: SmallVec<[usize; 8]> = owner
            .children(0)
            .filter(|(_, record)| record.tag == rom::COMPONENT_BODY)
            .flat_map(|(body, _)| owner.children(body))
            .filter(|(_, record)| {
                matches!(
                    record.tag,
                    rom::STATE
                        | rom::LET
                        | rom::COMPUTED
                        | rom::OUT
                        | rom::PURE_ALIAS
                        | rom::CONSUME
                )
            })
            .map(|(index, _)| index)
            .collect();
        for index in declarations {
            self.walk(index, site)?;
        }
        self.mount.instances[site.instance].live_bindings.clear();
        seed.apply(self.mount, site.instance)?;
        self.mount.refresh_globals(self.tree, self.store, false);
        self.seeded_entry = true;
        Ok(())
    }

    fn validate_input_roles(&mut self, entry: u16) -> Result<(), BundleError> {
        let mut pending = vec![entry];
        let mut visited = BTreeSet::new();
        while let Some(id) = pending.pop() {
            if !visited.insert(id) {
                continue;
            }
            let owner = self.mount.rom.owners.get(&id).ok_or(rom::INVALID)?;
            for (index, record) in owner.records.iter().enumerate() {
                if record.tag == rom::NODE && record.flags & rom::NODE_COMPONENT != 0 {
                    let callee = *owner.payload(record).first().ok_or(rom::INVALID)?;
                    pending.push(u16::try_from(callee).map_err(|_| rom::INVALID)?);
                }
                if record.tag != rom::DIRECTIVE_ATTACHMENT
                    || self.mount.bundle.string(record.symbol) != Some("input_seat")
                {
                    continue;
                }
                for binding in owner.directive_bindings(index) {
                    if !matches!(
                        self.mount.bundle.string(binding.name),
                        Some("@input_seat:" | "@input_seat:seat")
                    ) {
                        continue;
                    }
                    let input = style::Inputs::app(self.mount, self.store, None, None, None);
                    let role = style::owned(&self.mount.bundle, binding, &input, self.tree);
                    if !role
                        .as_ref()
                        .and_then(UiValue::as_str)
                        .is_some_and(|role| self.input_roles.iter().any(|(name, _)| name == role))
                    {
                        return Err(super::mount_error("E205", "unknown input seat role"));
                    }
                }
            }
        }
        Ok(())
    }

    fn controller(&self, owner: u16) -> Option<&'static str> {
        super::anatomy::wrapped_controller(
            &self.mount.bundle,
            self.mount.rom.owners.get(&owner)?,
            &self.mount.tags,
        )
        .map(|spec| spec.tag)
    }

    fn wrapped_symbol(&self, owner: u16) -> Option<u32> {
        super::anatomy::wrapper_symbol(self.mount.rom.owners.get(&owner)?)
    }

    fn instance(
        &mut self,
        owner: u16,
        caller: Option<(usize, usize)>,
        theme_parent: Option<usize>,
        projection: Option<(u64, Option<usize>)>,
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
        let mut identity = if let Some((parent, record)) = caller {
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
        let theme_parent = if let Some((projection_id, projected_theme)) = projection {
            identity = scoped_identity(identity, projection_id);
            projected_theme
        } else {
            theme_parent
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
            parameters: definition
                .outputs
                .keys()
                .map(|&slot| (slot, UiValue::Null))
                .collect(),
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
                        && (self.has_actual(parent, **actual)
                            || self.write_channel(parent, **actual).is_some())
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
                let inputs = style::Inputs::app(
                    self.mount,
                    self.store,
                    Some(parent),
                    scope,
                    Some(self.tree),
                );
                style::owned(&self.mount.bundle, actual.value, &inputs, self.tree)
            } else if let Some(default) = default {
                if mode == 0 {
                    self.mount.instances[id].actuals.push((id, slot, default));
                } else {
                    self.mount.instances[id].channels.insert(
                        slot,
                        WriteChannel {
                            target: WriteTarget::Backing { instance: id, slot },
                            commit: CommitPolicy::Change,
                            fields: SmallVec::new(),
                        },
                    );
                }
                let inputs = style::Inputs::app(
                    self.mount,
                    self.store,
                    Some(id),
                    theme_parent,
                    Some(self.tree),
                );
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
        let mut stack = vec![Step::Record {
            index,
            site: site.clone(),
        }];
        while let Some(step) = stack.pop() {
            match step {
                Step::Record { index, site } => self.step_record(index, site, &mut stack)?,
                Step::Items {
                    mut remaining_rev,
                    mut site,
                    handle_provide,
                } => {
                    while let Some(child) = remaining_rev.pop() {
                        if handle_provide && self.try_provide(child, &mut site)? {
                            continue;
                        }
                        if !remaining_rev.is_empty() {
                            let child_site = site.clone();
                            stack.push(Step::Items {
                                remaining_rev,
                                site,
                                handle_provide,
                            });
                            stack.push(Step::Record {
                                index: child,
                                site: child_site,
                            });
                        } else {
                            stack.push(Step::Record { index: child, site });
                        }
                        break;
                    }
                }
                Step::FinishComponent(finish) => self.finish_component_node(*finish)?,
                Step::FinishSlot { index, site, first } => {
                    self.finish_slot(index, &site, first)?;
                }
                Step::Loop(mut frame) => {
                    if let Some((body, row_site)) = self.step_loop(&mut frame)? {
                        stack.push(Step::Loop(frame));
                        stack.push(Step::Record {
                            index: body,
                            site: row_site,
                        });
                    } else if let Some((adapter, _, window, _)) = frame.window {
                        self.mount
                            .virtual_windows
                            .entry(adapter)
                            .or_default()
                            .push(window);
                    }
                }
            }
        }
        Ok(())
    }

    #[inline(never)]
    fn step_record(
        &mut self,
        index: usize,
        mut site: Site,
        stack: &mut Vec<Step>,
    ) -> Result<(), BundleError> {
        if site.depth >= MAX_EXPANSION_DEPTH {
            return Err(QUOTA.into());
        }
        let (tag, flags) = {
            let owner = self.owner(&site)?;
            let record = owner.records.get(index).ok_or(rom::INVALID)?;
            (record.tag, record.flags)
        };
        site.depth += 1;
        match tag {
            rom::NODE => {
                if flags & rom::NODE_COMPONENT != 0 {
                    let (finish, callee_site) = self.enter_component_node(index, site)?;
                    stack.push(Step::FinishComponent(Box::new(finish)));
                    stack.push(Step::Record {
                        index: 0,
                        site: callee_site,
                    });
                } else if let Some((body, body_site)) = self.enter_primitive_node(index, &site)? {
                    stack.push(Step::Record {
                        index: body,
                        site: body_site,
                    });
                }
            }
            rom::COMPONENT | rom::COMPONENT_BODY | rom::NODE_BODY | rom::BODY | rom::FILL => {
                let remaining_rev = children_rev(self.owner(&site)?, index);
                if !remaining_rev.is_empty() {
                    stack.push(Step::Items {
                        remaining_rev,
                        site,
                        handle_provide: true,
                    });
                }
            }
            rom::CONSUME => self.consume(index, &site)?,
            rom::STATE | rom::LET | rom::COMPUTED | rom::OUT | rom::PURE_ALIAS => {
                self.eval_decl(index, tag, &site)?;
            }
            rom::WHEN => {
                let (dag, remaining_rev) = {
                    let owner = self.owner(&site)?;
                    let record = owner.records.get(index).ok_or(rom::INVALID)?;
                    let dag = *owner.payload(record).first().ok_or(rom::INVALID)?;
                    (dag, children_rev(owner, index))
                };
                if !style::container_condition(&self.mount.bundle, dag) {
                    site.gates.push(Guard {
                        instance: site.instance,
                        dag,
                        sense: true,
                    });
                    if !remaining_rev.is_empty() {
                        stack.push(Step::Items {
                            remaining_rev,
                            site,
                            handle_provide: false,
                        });
                    }
                }
            }
            rom::IF | rom::MATCH => {
                let mut branch = Branch {
                    instance: site.instance,
                    parent: site.parent,
                    record: index,
                    selected: NO_REF,
                };
                let identity = self.mount.instances[site.instance].identity;
                branch.selected =
                    if let Some(&selected) = self.settled_branches.get(&(identity, index)) {
                        selected
                    } else {
                        let image = self.mount.rom.clone();
                        let owner = &image.owners[&self.mount.instances[site.instance].owner];
                        branch.select(owner, |dag| self.condition(&site, dag))?
                    };
                self.branches.push(branch);
                if branch.selected != NO_REF {
                    site.structural_branch = true;
                    stack.push(Step::Record {
                        index: branch.selected as usize,
                        site,
                    });
                }
            }
            rom::ELSE | rom::ARM => {
                let remaining_rev = children_rev(self.owner(&site)?, index);
                if !remaining_rev.is_empty() {
                    stack.push(Step::Items {
                        remaining_rev,
                        site,
                        handle_provide: false,
                    });
                }
            }
            rom::FOR => {
                if let Some(frame) = self.enter_loop(index, site)? {
                    stack.push(Step::Loop(Box::new(frame)));
                }
            }
            rom::SLOT => {
                let first = self.mount.nodes.len();
                let projected = self.project_slot(index, &site)?;
                stack.push(Step::FinishSlot { index, site, first });
                if let Some(step) = projected {
                    stack.push(step);
                }
            }
            _ => {}
        }
        Ok(())
    }

    #[inline(never)]
    fn eval_decl(&mut self, index: usize, tag: u16, site: &Site) -> Result<(), BundleError> {
        #[cfg(feature = "source")]
        if tag == rom::STATE && site.instance == 0 && self.seeded_entry {
            return Ok(());
        }
        let owner = self.owner(site)?;
        let record = owner.records.get(index).ok_or(rom::INVALID)?;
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
        Ok(())
    }

    fn condition(&mut self, site: &Site, dag: u32) -> Result<Option<bool>, BundleError> {
        super::ports::refresh_cold_dag(
            self.mount,
            self.store,
            self.tree,
            &self.ports,
            site.instance,
            dag,
        )?;
        let inputs = style::Inputs::app(
            self.mount,
            self.store,
            Some(site.instance),
            site.parent,
            Some(self.tree),
        );
        Ok(
            super::vm::evaluate_with(&self.mount.bundle, dag, &inputs, self.tree, |result, _| {
                result.value().as_bool().unwrap_or(false)
            })
            .ok(),
        )
    }

    #[inline(never)]
    fn try_provide(&mut self, index: usize, site: &mut Site) -> Result<bool, BundleError> {
        let owner = self.owner(site)?;
        let record = owner.records.get(index).ok_or(rom::INVALID)?;
        if record.tag != rom::PROVIDE {
            return Ok(false);
        }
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
        Ok(true)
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

    #[inline(never)]
    fn finish_slot(&mut self, index: usize, site: &Site, first: usize) -> Result<(), BundleError> {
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

    #[inline(never)]
    fn project_slot(&mut self, index: usize, site: &Site) -> Result<Option<Step>, BundleError> {
        let owner = self.owner(site)?;
        let record = owner.records.get(index).ok_or(rom::INVALID)?;
        let name = self.mount.bundle.string(record.symbol);
        let mut fallback: SmallVec<[usize; 16]> = owner.children(index).map(|(i, _)| i).collect();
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
                if let Some(fill) = fill
                    && self.fill_is_supplied(caller_site.clone(), fill)?
                {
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
                    return Ok(Some(Step::Record {
                        index: fill,
                        site: caller_site,
                    }));
                }
                if name.is_none() {
                    let mut children: SmallVec<[usize; 16]> = caller_owner
                        .children(body)
                        .filter(|(_, r)| {
                            matches!(
                                r.tag,
                                rom::NODE
                                    | rom::IF
                                    | rom::MATCH
                                    | rom::FOR
                                    | rom::SLOT
                                    | rom::LET
                                    | rom::PROVIDE
                                    | rom::CONSUME
                            )
                        })
                        .map(|(index, _)| index)
                        .collect();
                    if !children.is_empty() || caller_owner.children(body).next().is_none() {
                        children.reverse();
                        return Ok((!children.is_empty()).then_some(Step::Items {
                            remaining_rev: children,
                            site: caller_site,
                            handle_provide: true,
                        }));
                    }
                }
            }
        }
        fallback.reverse();
        Ok((!fallback.is_empty()).then_some(Step::Items {
            remaining_rev: fallback,
            site: site.clone(),
            handle_provide: true,
        }))
    }

    fn fill_is_supplied(&self, mut site: Site, mut fill: usize) -> Result<bool, BundleError> {
        let mut depth = 0usize;
        loop {
            let owner = self.owner(&site)?;
            let record = owner.records.get(fill).ok_or(rom::INVALID)?;
            if record.flags & rom::FILL_RELAY == 0 {
                return Ok(true);
            }
            let mut children = owner.children(fill).filter(|(_, r)| r.tag != rom::FILL_ARG);
            let Some((first_index, first_record)) = children.next() else {
                return Ok(true);
            };
            if children.next().is_some() {
                return Ok(true);
            }
            let slot_index = if first_record.tag == rom::BODY {
                let mut body_children = owner.children(first_index);
                let Some((slot_index, slot_record)) = body_children.next() else {
                    return Ok(true);
                };
                if slot_record.tag != rom::SLOT || body_children.next().is_some() {
                    return Ok(true);
                }
                slot_index
            } else if first_record.tag == rom::SLOT {
                first_index
            } else {
                return Ok(true);
            };
            let has_fallback = owner.children(slot_index).any(|(i, r)| {
                if r.tag == rom::SLOT_ARGS {
                    false
                } else if r.tag == rom::BODY {
                    owner.children(i).next().is_some()
                } else {
                    true
                }
            });
            if has_fallback {
                return Ok(true);
            }
            let Some((upstream_caller, upstream_call)) = site.caller else {
                return Ok(false);
            };
            depth += 1;
            if depth > 64 {
                return Err(QUOTA.into());
            }
            let slot_record = owner.records.get(slot_index).ok_or(rom::INVALID)?;
            let upstream_name = self.mount.bundle.string(slot_record.symbol);
            site = Site {
                instance: upstream_caller,
                caller: self.mount.instances[upstream_caller].caller,
                ..site
            };
            let upstream_owner = self.owner(&site)?;
            let Some(body) = upstream_owner
                .children(upstream_call)
                .find_map(|(i, r)| (r.tag == rom::NODE_BODY).then_some(i))
            else {
                return Ok(false);
            };
            if let Some(upstream_fill) = upstream_owner.children(body).find_map(|(i, r)| {
                (r.tag == rom::FILL && self.mount.bundle.string(r.symbol) == upstream_name)
                    .then_some(i)
            }) {
                fill = upstream_fill;
                continue;
            }
            if upstream_name.is_none() {
                let has_default = upstream_owner.children(body).any(|(_, r)| {
                    matches!(
                        r.tag,
                        rom::NODE
                            | rom::IF
                            | rom::MATCH
                            | rom::FOR
                            | rom::SLOT
                            | rom::LET
                            | rom::PROVIDE
                            | rom::CONSUME
                    )
                });
                return Ok(has_default);
            }
            return Ok(false);
        }
    }

    #[inline(never)]
    fn enter_component_node(
        &mut self,
        index: usize,
        site: Site,
    ) -> Result<(FinishComponent, Site), BundleError> {
        let owner = self.owner(&site)?;
        let record = owner.records.get(index).ok_or(rom::INVALID)?;
        let handle = self.mount.bundle.string(record.handle).map(SmolStr::new);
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
        let mut root_directives = site.root_directives.clone();
        root_directives.extend(owner.children(index).filter_map(|(index, record)| {
            (record.tag == rom::DIRECTIVE_ATTACHMENT
                && matches!(
                    self.mount.bundle.string(record.symbol),
                    Some(
                        "attach_to"
                            | "input_seat"
                            | "theme"
                            | "portal"
                            | "portal_host"
                            | "anchor_to"
                            | "visual_from"
                            | "focus"
                            | "focus_scope"
                            | "container"
                    )
                ))
            .then_some((site.instance, index))
        }));
        let projects_directives = !root_directives.is_empty();
        let ports = super::ports::decode(self.mount, callee, ports)?;
        let instance = self.instance(callee, Some(caller), site.parent, site.projection, &[])?;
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
        let callee_site = Site {
            instance,
            caller: Some(caller),
            projection: None,
            controller: self
                .controller(callee)
                .map(|tag| (tag, instance))
                .or(site.controller),
            wrapped_symbol: self.wrapped_symbol(callee).or(site.wrapped_symbol),
            root_directives,
            ..site.clone()
        };
        let finish = FinishComponent {
            index,
            site,
            callee,
            instance,
            before,
            body,
            handle,
            projects_directives,
        };
        Ok((finish, callee_site))
    }

    #[inline(never)]
    fn finish_component_node(&mut self, finish: FinishComponent) -> Result<(), BundleError> {
        let FinishComponent {
            index,
            site,
            callee,
            instance,
            before,
            body,
            handle,
            projects_directives,
        } = finish;
        for (&(caller, slot), read) in &self.ports {
            if caller == site.instance
                && read.instance == instance
                && let super::ports::Output::Component(binding) = read.output
                && let Some(value) = binding
                    .slot
                    .and_then(|slot| self.mount.instances[instance].values.get(&slot))
                    .cloned()
            {
                self.mount.instances[caller].parameters.insert(slot, value);
            }
        }
        if projects_directives
            && self.mount.nodes[before..]
                .iter()
                .filter(|node| node.parent == site.parent)
                .nth(1)
                .is_some()
        {
            return Err(super::mount_error(
                "E205",
                "component directive requires one retained root",
            ));
        }
        self.link_call_parts(index, &site, instance, before)?;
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
        Ok(())
    }

    #[inline(never)]
    fn enter_primitive_node(
        &mut self,
        index: usize,
        site: &Site,
    ) -> Result<Option<(usize, Site)>, BundleError> {
        let owner = self.owner(site)?;
        let record = owner.records.get(index).ok_or(rom::INVALID)?;
        let handle = self.mount.bundle.string(record.handle).map(SmolStr::new);
        if self.mount.nodes.len() >= MAX_MOUNT_NODES {
            return Err(QUOTA.into());
        }
        let bundle = self.mount.bundle.clone();
        let symbol = bundle.string(record.symbol).ok_or(rom::INVALID)?;
        let controller = site.controller.map(|(tag, _)| tag);
        let tag = controller.unwrap_or(symbol);
        let mut identity = site_identity(
            &self.mount.bundle,
            self.mount.instances[site.instance].identity,
            owner,
            index,
        )?;
        if let Some((projection, _)) = site.projection {
            identity = scoped_identity(identity, projection);
        }
        let defaults_key = (record.symbol, record.flags, controller);
        let secret = record.flags & rom::NODE_SECRET != 0;
        let authored_part = owner.children(index).find_map(|(_, part)| {
            if part.tag != rom::PART {
                return None;
            }
            Some((self.mount.bundle.string(part.symbol)?, part.flags))
        });
        // A wrapper's root export belongs to its own skin or its own wrapped
        // controller (`self_part`). Only the caller or a slot can assign that
        // root a behavioral part in an enclosing control (`part_name`).
        let part_name = authored_part
            .filter(|_| site.controller.is_none())
            .map(|(name, _)| SmolStr::new(name));
        let self_part = authored_part
            .filter(|(name, _)| {
                controller
                    .and_then(|tag| crate::schema::registered_tag(&self.mount.tags, tag))
                    .is_some_and(|spec| spec.parts().iter().any(|part| part.name == *name))
            })
            .map(|(name, _)| SmolStr::new(name));
        let mut writebacks = SmallVec::new();
        let mut props = Vec::new();
        let actuals = self.projected_actuals(owner, index, site.instance);
        for (instance, actual) in actuals {
            if !self.has_actual(instance, actual) && self.write_channel(instance, actual).is_none()
            {
                continue;
            }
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
        for &(instance, directive) in site.root_directives.iter().rev() {
            let owner = &self.mount.rom.owners[&self.mount.instances[instance].owner];
            collect_directive(
                owner,
                directive,
                instance,
                &bundle,
                &mut props,
                &mut portal_host,
                &SmallVec::new(),
            );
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
        let node_key = initial("key");
        let host_slot = if tag == "host_slot" {
            let Some(key) = node_key
                .as_ref()
                .and_then(UiValue::as_str)
                .filter(|s| !s.is_empty())
            else {
                return Err(super::mount_error(
                    "E205",
                    "host_slot requires a non-empty literal key",
                ));
            };
            Some(SmolStr::new(key))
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
        if let Some(key) = node_key.as_ref().and_then(UiValue::as_str) {
            self.tree
                .node_mut(node)
                .map_err(tree_error)?
                .set_key(key)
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
        if spec.is_some_and(crate::patch::TagSpec::is_part_boundary) {
            let scope = site.controller.map_or(site.instance, |(_, scope)| scope);
            self.controller_scopes
                .insert(parent, self.mount.instances[scope].state_scope);
        }
        let owner = &self.mount.rom.owners[&self.mount.instances[site.instance].owner];
        let parts = owner
            .children(index)
            .filter(|(_, record)| record.tag == rom::PART && record.flags == 1)
            .map(|(_, part)| part.symbol)
            .collect::<SmallVec<[u32; 1]>>();
        if props
            .iter()
            .any(|prop| bundle.string(prop.binding.name) == Some("@portal:to"))
        {
            self.mount.portal_sites.push(parent);
        }
        if props.iter().any(|prop| {
            matches!(
                bundle.string(prop.binding.name),
                Some("@attach_to:" | "@attach_to:target")
            )
        }) {
            self.mount.decorator_sites.push(parent);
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
            record: node_record,
            tag,
            wrapped_symbol: site.wrapped_symbol,
            part_name,
            self_part,
            input_role,
            host_slot,
            host_container,
            positional: handle.is_none(),
            keyed_row: site.keyed_row,
            structural_branch: site.structural_branch,
            defaults: Arc::clone(defaults),
            writebacks,
            node,
            identity,
            instance: site.instance,
            parent: site.parent,
            theme_parent: site.projection.map_or(site.parent, |(_, parent)| parent),
            props,
            features: Default::default(),
            visual_sources,
            gates: site.gates.clone(),
            theme_scope,
            themes: SmallVec::new(),
            theme_context: 0,
            parts: SmallVec::new(),
            portal_host,
            secret,
            visible: false,
            exiting: false,
            transform: false,
            gradient: false,
            material: false,
            text_reveal_mask: 0,
            media_mask: 0,
            authored_pseudo_mask: fret_core::PseudoState::empty(),
            authored_display: None,
            projected_text_hash: None,
            motion: None,
            host_slot_style: None,
        });
        for part in parts {
            self.publish_part(site.instance, part, parent)?;
        }
        let owner = &self.mount.rom.owners[&self.mount.instances[site.instance].owner];
        let record = &owner.records[index];
        if record.flags & rom::NODE_TEXT == 0 && !owner.payload(record).is_empty() {
            let ports = owner.payload(record).to_vec();
            super::ports::link_native(
                self.mount,
                self.store,
                self.tree,
                parent,
                &ports,
                self.prior_state.as_ref(),
                &mut self.ports,
            )?;
        }
        if theme_scope.is_some() {
            self.mount.refresh_theme(parent, self.store, self.tree)?;
        }
        if let Some(handle) = handle {
            self.mount.instances[site.instance]
                .handles
                .insert(handle, node);
        }
        Ok(body
            .filter(|_| !self.mount.dormant_children.contains(&identity))
            .map(|body| {
                (
                    body,
                    Site {
                        parent: Some(parent),
                        parent_node: node,
                        gates: site.gates.clone(),
                        projection: site.projection.map(|(scope, _)| (scope, Some(parent))),
                        controller: None,
                        wrapped_symbol: None,
                        root_directives: SmallVec::new(),
                        ..site.clone()
                    },
                )
            }))
    }

    fn link_call_parts(
        &mut self,
        call: usize,
        site: &Site,
        callee: usize,
        root: usize,
    ) -> Result<(), BundleError> {
        let frame = &self.mount.instances[site.instance];
        let caller = frame.state_scope;
        let rom = Arc::clone(&self.mount.rom);
        let owner = &rom.owners[&frame.owner];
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
                let name = self
                    .mount
                    .bundle
                    .string(record.symbol)
                    .ok_or(rom::INVALID)?;
                for &endpoint in &endpoints {
                    let local = record.tag == rom::PART
                        && (record.flags == 0 || owner.payload(record).is_empty());
                    let forwarded = !local
                        && self.forwarded_behavior_part(
                            endpoint,
                            root,
                            caller,
                            record.tag == rom::PART,
                            record.flags != 0,
                        );
                    if (local || forwarded)
                        && style::gates_pass(
                            self.mount,
                            &self.mount.nodes[endpoint].gates,
                            self.store,
                            self.tree,
                            endpoint,
                        )
                    {
                        self.mount.nodes[endpoint].part_name = Some(SmolStr::new(name));
                    }
                }
                if record.tag != rom::PART || record.flags != 0 {
                    let symbol = record.symbol;
                    for endpoint in endpoints {
                        self.publish_part(site.instance, symbol, endpoint)?;
                    }
                }
            }
        }
        Ok(())
    }

    fn nearest_controller(&self, node: Option<usize>) -> Option<(usize, usize)> {
        std::iter::successors(node, |&index| self.mount.nodes[index].parent)
            .find_map(|index| Some((index, *self.controller_scopes.get(&index)?)))
    }

    fn forwarded_behavior_part(
        &self,
        endpoint: usize,
        callee_root: usize,
        caller: usize,
        is_part: bool,
        exported: bool,
    ) -> bool {
        match self.nearest_controller(Some(endpoint)) {
            // A nested controller root tracks its own role via `self_part`. An
            // unexported `as part X = Y` always targets the enclosing controller,
            // whereas `as export part` / `export part` binds only when the
            // enclosing controller itself owns the call.
            Some((root, _)) if root == endpoint => {
                (is_part && !exported)
                    || self
                        .nearest_controller(self.mount.nodes[root].parent)
                        .is_some_and(|(_, scope)| scope == caller)
            }
            boundary => is_part && boundary.is_none_or(|(root, _)| root < callee_root),
        }
    }

    fn publish_part(
        &mut self,
        instance: usize,
        symbol: u32,
        endpoint: usize,
    ) -> Result<(), BundleError> {
        let frame = &self.mount.instances[instance];
        let owner = &self.mount.rom.owners[&frame.owner];
        let part = |symbol| {
            self.mount
                .bundle
                .string(symbol)
                .map(|name| blake3_64(name.as_bytes()))
                .ok_or(rom::INVALID)
        };
        let name = (part(owner.name)?, part(symbol)?);
        let endpoints = self
            .public_parts
            .entry((frame.state_scope, symbol))
            .or_default();
        if !endpoints.contains(&endpoint) {
            endpoints.push(endpoint);
        }
        let names = &mut self.mount.nodes[endpoint].parts;
        if !names.contains(&name) {
            names.push(name);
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
        if actual.flags & 3 < 2 {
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
                let external = self.mount.bus.externs.get(&slot)?;
                if external.descriptor.flags & fret_loader::EXTERN_FLAG_READONLY != 0 {
                    return None;
                }
                let path = external.path;
                let expect_secret = actual.value.taint != TAINT_PUBLIC
                    || external.descriptor.flags
                        & (fret_loader::EXTERN_FLAG_IS_OUTER_SECRET
                            | fret_loader::EXTERN_FLAG_CONTAINS_SECRET)
                        != 0;
                if !self.store.is_host_source(path)
                    || (self.store.privacy(path) == Some(crate::PathPrivacy::Secret))
                        != expect_secret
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
                    let ordinal = super::vm::evaluate_with(
                        &self.mount.bundle,
                        binding.dag,
                        &inputs,
                        self.tree,
                        |result, _| {
                            let value = result.register_value(b)?;
                            if let Some(value) = value.as_u64() {
                                usize::try_from(value).ok()
                            } else {
                                usize::try_from(value.as_i64()?).ok()
                            }
                        },
                    )
                    .ok()
                    .flatten()?;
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

    #[inline(never)]
    fn enter_loop(&mut self, index: usize, site: Site) -> Result<Option<LoopFrame>, BundleError> {
        let owner = self.owner(&site)?;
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
        let mut identity = fret_loader::Blake3Hasher::new();
        identity.update(&outer.identity.to_le_bytes());
        identity.update(&parent.to_le_bytes());
        identity.update(&header.to_le_bytes());
        if let Some((projection, _)) = site.projection {
            identity.update(&projection.to_le_bytes());
        }
        if owner.repeated_loop_headers.contains(&header) {
            identity.update(&outer.owner.to_le_bytes());
            identity.update(&(index as u64).to_le_bytes());
        }
        let [byte0, byte1, byte2, byte3, byte4, byte5, byte6, byte7, ..] = identity.finalize();
        let loop_identity =
            u64::from_le_bytes([byte0, byte1, byte2, byte3, byte4, byte5, byte6, byte7]);
        let (items, window) = if virtualized {
            let Some((
                adapter,
                snapshot,
                budget,
                item_ty,
                extents,
                AdmittedItems {
                    admitted,
                    occupants,
                    pins,
                    grid_placements,
                },
            )) = self.virtual_window(index, &site, source, loop_identity)?
            else {
                return Ok(None);
            };
            (
                None,
                Some((
                    adapter,
                    snapshot,
                    VirtualWindow {
                        budget,
                        item_ty,
                        rows: Vec::with_capacity(occupants.len()),
                        admitted,
                        identity: loop_identity,
                        parent: site.parent,
                        extents,
                        geometry: WindowGeometry::default(),
                        grid_placements,
                        edit_pins: pins,
                        max_items: max,
                    },
                    occupants,
                )),
            )
        } else {
            self.loop_dags.push((site.instance, source));
            let inputs = style::Inputs::app(
                self.mount,
                self.store,
                Some(site.instance),
                site.parent,
                Some(self.tree),
            );
            let Some(UiValue::List(items)) = style::owned_dag(&bundle, source, &inputs, self.tree)
            else {
                return Ok(None);
            };
            (Some(items), None)
        };
        let count = window.as_ref().map_or_else(
            || items.as_ref().map_or(0, |items| items.len()),
            |(_, _, _, occupants)| occupants.len(),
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
        Ok(Some(LoopFrame {
            site,
            source,
            key,
            body: body as usize,
            item_slot,
            index_slot,
            virtualized,
            loop_identity,
            items,
            window,
            count,
            ordinal: 0,
            duplicates: BTreeMap::new(),
            active_row: None,
        }))
    }

    #[inline(never)]
    fn step_loop(&mut self, frame: &mut LoopFrame) -> Result<Option<(usize, Site)>, BundleError> {
        if let Some((id, first_node, row_ordinal)) = frame.active_row.take()
            && let Some((adapter, snapshot, window, occupants)) = &mut frame.window
        {
            let occupant = occupants.get(row_ordinal).ok_or(rom::INVALID)?.clone();
            #[cfg(feature = "source")]
            {
                let generation = snapshot.generation();
                for index in first_node..self.mount.nodes.len() {
                    if self.mount.nodes[index].parent == frame.site.parent {
                        self.mount
                            .virtual_row_roots
                            .entry(index)
                            .or_insert_with(|| VirtualRowRoot {
                                adapter: adapter.clone(),
                                generation,
                                key: occupant.key.clone(),
                            });
                    }
                }
            }
            #[cfg(not(feature = "source"))]
            let _ = snapshot;
            let lease = self
                .mount
                .virtual_adapters
                .lease_admitted_key(adapter, occupant.key.clone())
                .ok_or(rom::INVALID)?;
            window.rows.push(VirtualRow {
                frames: id..self.mount.instances.len(),
                nodes: first_node..self.mount.nodes.len(),
                occupant,
                lease,
                public_geometry: self.mount.nodes[first_node..]
                    .iter()
                    .all(|node| !node.secret),
            });
        }
        if frame.ordinal >= frame.count {
            return Ok(None);
        }
        let ordinal = frame.ordinal;
        frame.ordinal += 1;
        let id = self.mount.instances.len();
        let (item, virtual_key, item_index) =
            if let Some((adapter, snapshot, window, occupants)) = &frame.window {
                let occupant = occupants.get(ordinal).ok_or(rom::INVALID)?;
                let value = occupant_value(snapshot, &window.edit_pins, occupant)?;
                let item = occupant.project_value(value, window.budget)?;
                let index = occupant.index()?;
                (
                    item,
                    Some((
                        adapter.as_str(),
                        snapshot.generation(),
                        occupant.key.clone(),
                    )),
                    index,
                )
            } else {
                (
                    frame
                        .items
                        .as_ref()
                        .and_then(|items| items.get(ordinal))
                        .ok_or(rom::INVALID)?
                        .clone(),
                    None,
                    UiValue::I64(i64::try_from(ordinal).map_err(|_| rom::INVALID)?),
                )
            };
        if id >= MAX_MOUNT_NODES {
            return Err(QUOTA.into());
        }
        let outer = self
            .mount
            .instances
            .get(frame.site.instance)
            .ok_or(rom::INVALID)?;
        let mut parameters = outer.parameters.clone();
        if let Some(slot) = frame.item_slot {
            parameters.insert(slot, item);
        }
        if let Some(slot) = frame.index_slot {
            parameters.insert(slot, item_index);
        }
        self.mount.instances.push(Instance {
            owner: outer.owner,
            state_scope: outer.state_scope,
            caller: outer.caller,
            theme_parent: frame.site.parent,
            parameters,
            loop_inputs: Some(LoopInputs {
                frame: id,
                #[cfg(feature = "source")]
                row_key: None,
                parent: frame.site.instance,
                source: (!frame.virtualized).then_some(frame.source),
                item: frame.item_slot,
                index: frame.index_slot,
            }),
            values: outer.values.clone(),
            contexts: outer.contexts.clone(),
            provided: outer.provided.clone(),
            host_parameters: outer.host_parameters.clone(),
            channels: outer.channels.clone(),
            actuals: outer.actuals.clone(),
            ..Instance::default()
        });
        let bundle = self.mount.bundle.clone();
        let input = style::Inputs::app(
            self.mount,
            self.store,
            Some(id),
            frame.site.parent,
            Some(self.tree),
        );
        let key_hash = if let Some((adapter, generation, key)) = virtual_key {
            scoped_identity(
                virtual_key_hash(generation, &key).ok_or(rom::INVALID)?,
                blake3_64(adapter.as_bytes()),
            )
        } else {
            self.loop_dags.push((id, frame.key));
            match style::owned_dag(&bundle, frame.key, &input, self.tree) {
                Some(UiValue::Str(value)) => blake3_64(value.as_bytes()),
                Some(UiValue::I64(value)) => blake3_64(&value.to_le_bytes()),
                Some(UiValue::U64(value)) => {
                    #[cfg(feature = "source")]
                    if let Some(inputs) = &mut self.mount.instances[id].loop_inputs {
                        inputs.row_key = Some((frame.key, value));
                    }
                    blake3_64(&value.to_le_bytes())
                }
                _ => ordinal as u64,
            }
        };
        let duplicate = frame.duplicates.entry(key_hash).or_default();
        let identity = row_identity(frame.loop_identity, key_hash, *duplicate);
        *duplicate += 1;
        self.mount.instances[id].identity = identity;
        let first_node = self.mount.nodes.len();
        frame.active_row = Some((id, first_node, ordinal));
        let row_site = Site {
            instance: id,
            keyed_row: true,
            ..frame.site.clone()
        };
        Ok(Some((frame.body, row_site)))
    }

    fn virtual_window(
        &mut self,
        index: usize,
        site: &Site,
        source: u32,
        identity: u64,
    ) -> Result<Option<AdmittedLoop>, BundleError> {
        let owner = self.owner(site)?;
        let bundle = self.mount.bundle.clone();
        let dag = bundle.dag(source).ok_or(rom::INVALID)?;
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
        let mut extent = |name| -> Result<Option<u64>, BundleError> {
            let Some(binding) = binding(name) else {
                return Ok(None);
            };
            if let Some(crate::runtime::bundle::Constant {
                ty: fret_loader::TY_LENGTH_ID,
                value: crate::runtime::bundle::ConstantValue::Bits(bits),
            }) = rom::literal(&bundle, binding.dag)
            {
                return Ok(Some(bits));
            }
            let input = style::Inputs::app(
                self.mount,
                self.store,
                Some(site.instance),
                site.parent,
                Some(self.tree),
            );
            let bits =
                super::vm::evaluate_with(&bundle, binding.dag, &input, self.tree, |value, _| {
                    let length = value.value().as_length()?;
                    match length {
                        super::vm::LengthValue::Unit(unit, amount)
                            if amount.is_finite() && amount > 0.0 && unit.tag() != 6 =>
                        {
                            Some((u64::from(unit.tag()) << 32) | u64::from(amount.to_bits()))
                        }
                        _ => None,
                    }
                })
                .ok()
                .flatten()
                .ok_or(rom::INVALID)?;
            Ok(Some(bits))
        };
        let row_extent = match extent("@virtual:extent")? {
            Some(bits) => Some(bits),
            None => extent("@virtual:row_extent")?,
        };
        let col_extent = extent("@virtual:col_extent")?;
        let extents = [row_extent, col_extent];
        let grid = extents[1].is_some();
        let budget = WindowBudget {
            rows: integer("@virtual:rows", capacity)?,
            columns: grid
                .then(|| integer("@virtual:cols", capacity))
                .transpose()?,
            cells: capacity,
            frozen_rows: integer("@virtual:frozen_rows", 0)?,
            frozen_columns: integer("@virtual:frozen_cols", 0)?,
            overscan: integer("@virtual:overscan", 0)?,
        };
        let visible = if let Some(when) = binding("@virtual:when") {
            self.loop_dags.push((site.instance, when.dag));
            let input = style::Inputs::app(
                self.mount,
                self.store,
                Some(site.instance),
                site.parent,
                None,
            );
            style::owned(&bundle, *when, &input, self.tree).and_then(|value| value.as_bool())
                == Some(true)
        } else {
            true
        };
        self.loop_dags.push((site.instance, source));
        let input = style::Inputs::app(
            self.mount,
            self.store,
            Some(site.instance),
            site.parent,
            None,
        );
        let handle = style::owned_dag(&bundle, source, &input, self.tree);
        let adapter = handle
            .as_ref()
            .and_then(UiValue::as_list)
            .and_then(|fields| {
                let [_, UiValue::U64(slot)] = fields else {
                    return None;
                };
                self.mount.virtual_sources.get(&u16::try_from(*slot).ok()?)
            })
            .filter(|adapter| adapter.ty & !NULLABLE_TYPE_BIT == dag.result_ty);
        let Some(adapter) = adapter else {
            return if visible {
                Err(super::mount_error(
                    "E410",
                    "virtual adapter is not supplied",
                ))
            } else {
                Ok(None)
            };
        };
        let adapter = adapter.name.clone();
        #[cfg(feature = "source")]
        if let Some(parent) = site.parent {
            self.mount
                .virtual_budgets
                .entry(parent)
                .or_default()
                .insert(adapter.clone(), budget);
        }
        if !visible {
            return Ok(None);
        }
        let snapshot = self
            .mount
            .virtual_adapters
            .get(&adapter)
            .ok_or_else(|| super::mount_error("E410", "virtual adapter snapshot is missing"))?;
        let pins = self
            .edit_pins
            .and_then(|pins| pins.get(&identity))
            .cloned()
            .unwrap_or_default();
        let admitted = admit_window(
            &mut VirtualAdmission::default(),
            &adapter,
            snapshot,
            budget,
            pins,
        )?;
        let adapter_items = bundle.child_type(dag.result_ty, 0).ok_or(rom::INVALID)?;
        let item_ty = bundle.child_type(adapter_items, 0).ok_or(rom::INVALID)?;
        for occupant in &admitted.occupants {
            let item = occupant_value(snapshot, &admitted.pins, occupant)?;
            self.mount.check_virtual_item(item_ty, item)?;
        }
        Ok(Some((
            adapter,
            snapshot.clone(),
            budget,
            item_ty,
            extents,
            admitted,
        )))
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

type AdmittedLoop = (
    SmolStr,
    VirtualAdapterSnapshot,
    WindowBudget,
    u16,
    [Option<u64>; 2],
    AdmittedItems,
);

impl MountedBundle {
    pub(super) fn check_virtual_item(&self, ty: u16, item: &UiValue) -> Result<(), BundleError> {
        if super::vm::accepts_ui(
            &self.bundle,
            &super::events::RecordFields(&self.record_fields),
            ty,
            item,
        ) {
            Ok(())
        } else {
            Err(super::mount_error(
                "E205",
                "virtual item does not match the declared adapter type",
            ))
        }
    }
}

pub(super) fn virtual_row_identity(
    loop_id: u64,
    adapter: &str,
    generation: u64,
    key: &VirtualItemKey,
) -> Option<u64> {
    let key = scoped_identity(
        virtual_key_hash(generation, key)?,
        blake3_64(adapter.as_bytes()),
    );
    Some(row_identity(loop_id, key, 0))
}

fn row_identity(loop_id: u64, key: u64, duplicate: u32) -> u64 {
    let mut bytes = [0; 24];
    bytes[..8].copy_from_slice(&loop_id.to_le_bytes());
    bytes[8..16].copy_from_slice(&key.to_le_bytes());
    bytes[16..].copy_from_slice(&u64::from(duplicate).to_le_bytes());
    blake3_64(&bytes)
}

fn virtual_key_hash(generation: u64, key: &VirtualItemKey) -> Option<u64> {
    let mut hash = fret_loader::Blake3Hasher::new();
    hash.update(&generation.to_le_bytes());
    let mut feed = |key: &ValueKey| {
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
                hash.update(&(value.len() as u64).to_le_bytes());
                hash.update(value.as_bytes());
            }
            _ => return None,
        }
        Some(())
    };
    match key {
        VirtualItemKey::Row(row) => feed(row)?,
        VirtualItemKey::Cell { row, column } => {
            feed(row)?;
            feed(column)?;
        }
    };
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
    let mut pending: SmallVec<[(usize, SmallVec<[Guard; 2]>); 4]> =
        SmallVec::from_iter([(index, guards)]);
    while let Some((body_index, guards)) = pending.pop() {
        let mut nested_when: SmallVec<[(usize, SmallVec<[Guard; 2]>); 4]> = SmallVec::new();
        for (i, record) in owner.children(body_index) {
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
                        collect_directive(
                            owner,
                            index,
                            instance,
                            bundle,
                            props,
                            portal_host,
                            &guards,
                        );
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
                    nested_when.push((i, nested));
                }
                _ => {}
            }
        }
        pending.extend(nested_when.into_iter().rev());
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

pub(super) fn site_identity(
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
        // Property and part records can change without moving a lexical mount site.
        hash.update(&site.site_ordinal.to_le_bytes());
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
