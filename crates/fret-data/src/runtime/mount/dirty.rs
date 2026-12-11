use std::sync::{Mutex, MutexGuard, PoisonError};

use fret_core::{Direction, NodeId, RemovalCursor, UiTree};
use fret_loader::{
    OP_LOAD_CONTEXT, OP_LOAD_EXTERN, OP_LOAD_I18N, OP_LOAD_PARAM, OP_LOAD_PSEUDO_STATE,
    OP_LOAD_STATE, OP_LOAD_TOKEN, TY_LENGTH_ID, TY_SIZE_SPEC_ID,
};
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;

use super::{
    DataStore, FretBundle, ModLayer, MountedBundle, Property, ports, rom, style, typography,
};
use crate::{PathId, SurfaceEnvironment, store::bundle_changes::Subscription};

#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Features(u8);

impl Features {
    pub(super) const DISABLED: u8 = 1;
    pub(super) const INVALID: u8 = 2;
    pub(super) const SKIN: u8 = 4;
    pub(super) const PORTAL: u8 = 8;
    pub(super) const FOCUS_REQUEST: u8 = 16;
    pub(super) const MOTION: u8 = 32;
    pub(super) const COMMAND_CONTEXT: u8 = 64;

    pub(super) fn read(bundle: &FretBundle, props: &[Property]) -> Self {
        let mut features = 0;
        for prop in props {
            let name = bundle.string(prop.binding.name).unwrap_or_default();
            features |= match name {
                "disabled" | "read_only" | "readonly" | "selected" | "checked" => Self::DISABLED,
                "aria_invalid" | "a11y_invalid" => Self::INVALID,
                "skin" => Self::SKIN,
                "@portal:to" => Self::PORTAL,
                "@focus:request" => Self::FOCUS_REQUEST,
                "@transition:prop" | "@animation:track" => Self::MOTION,
                _ if name.starts_with("@command_context:")
                    || name.starts_with("@command_mask:") =>
                {
                    Self::COMMAND_CONTEXT
                }
                _ => 0,
            };
        }
        Self(features)
    }

    pub(super) fn has(self, mask: u8) -> bool {
        self.0 & mask != 0
    }
}

#[derive(Default)]
struct OrderedBits {
    levels: Vec<Vec<u64>>,
}

impl OrderedBits {
    fn new(count: usize) -> Self {
        let mut levels = Vec::new();
        let mut words = count.div_ceil(64);
        while words != 0 {
            levels.push(vec![0; words]);
            if words == 1 {
                break;
            }
            words = words.div_ceil(64);
        }
        Self { levels }
    }

    fn insert(&mut self, mut index: usize) {
        for words in &mut self.levels {
            let mask = 1u64 << (index % 64);
            index /= 64;
            let word = &mut words[index];
            let occupied = *word != 0;
            *word |= mask;
            if occupied {
                break;
            }
        }
    }

    fn first(&self, level: usize, start: usize) -> Option<usize> {
        let words = self.levels.get(level)?;
        let word = start / 64;
        let suffix = *words.get(word)? & (u64::MAX << (start % 64));
        if suffix != 0 {
            return Some(word * 64 + suffix.trailing_zeros() as usize);
        }
        let word = self.first(level + 1, word + 1)?;
        Some(word * 64 + words[word].trailing_zeros() as usize)
    }

    fn pop_from(&mut self, start: usize) -> Option<usize> {
        let result = self.first(0, start)?;
        let mut index = result;
        for words in &mut self.levels {
            let mask = 1u64 << (index % 64);
            index /= 64;
            words[index] &= !mask;
            if words[index] != 0 {
                break;
            }
        }
        Some(result)
    }
}

type Target = u32;
type Edges = SmallVec<[Target; 2]>;

#[derive(Default)]
struct Readers {
    paths: FxHashMap<PathId, Edges>,
    env: Edges,
    theme: FxHashMap<usize, Edges>,
    tokens: Edges,
    frame: Edges,
    direction: Edges,
    materials: Edges,
    pseudo: FxHashMap<NodeId, Edges>,
    outputs: Vec<Edges>,
    parameters: FxHashMap<(usize, u16), Edges>,
}

struct Link<'a> {
    mount: &'a MountedBundle,
    slots: FxHashMap<ports::ProbeSlot, usize>,
    readers: Readers,
}

fn push(list: &mut Edges, target: Target) {
    if list.last() != Some(&target) {
        list.push(target);
    }
}

impl Link<'_> {
    fn path(&mut self, path: Option<PathId>, target: Target) {
        if let Some(path) = path {
            push(self.readers.paths.entry(path).or_default(), target);
        }
    }

    fn slot(&mut self, key: ports::ProbeSlot, target: Target) {
        if let Some(&source) = self.slots.get(&key) {
            push(&mut self.readers.outputs[source], target);
        }
    }

    fn material(&mut self, binding: super::Binding, target: Target) {
        let mount = self.mount;
        if mount.bus.material_bindings.is_empty()
            || mount.bundle.string(binding.name) != Some("@material:")
        {
            return;
        }
        push(&mut self.readers.materials, target);
        if let Some(name) = rom::literal_text(&mount.bundle, binding.dag) {
            self.path(
                mount
                    .bus
                    .material_bindings
                    .get(name)
                    .map(super::BundleMaterialBinding::path),
                target,
            );
        } else {
            for material in mount.bus.material_bindings.values() {
                self.path(Some(material.path()), target);
            }
        }
    }

    fn theme(&mut self, scope: Option<usize>, target: Target) {
        push(&mut self.readers.tokens, target);
        let mut scope = scope;
        while let Some(index) = scope {
            let node = &self.mount.nodes[index];
            if node.theme_scope.is_some() {
                push(self.readers.theme.entry(index).or_default(), target);
            }
            scope = node.theme_parent;
        }
    }

    fn pseudo(&mut self, node: usize, target: Target, projected: bool) {
        let node = &self.mount.nodes[node];
        push(self.readers.pseudo.entry(node.node).or_default(), target);
        if projected {
            for source in &node.visual_sources {
                if let Some(id) = self.mount.scoped_handle(source.instance, source.target) {
                    push(self.readers.pseudo.entry(id).or_default(), target);
                }
            }
        }
    }

    fn dag(&mut self, dag: u32, frame: Option<usize>, node: Option<usize>, target: Target) {
        let Some(dag) = self.mount.bundle.dag(dag) else {
            return;
        };
        if dag.ops.len() > 8
            || dag.reg_types.iter().any(|ty| {
                matches!(
                    ty & !fret_loader::NULLABLE_TYPE_BIT,
                    TY_LENGTH_ID | TY_SIZE_SPEC_ID
                )
            })
        {
            push(&mut self.readers.env, target);
        }
        for source in dag.sources() {
            match source.opcode {
                OP_LOAD_EXTERN | OP_LOAD_PARAM | OP_LOAD_STATE => {
                    self.path(
                        self.mount
                            .diagnostic_input_path(frame, source.opcode, source.a),
                        target,
                    );
                }
                OP_LOAD_TOKEN if source.a < 2 => push(&mut self.readers.env, target),
                OP_LOAD_TOKEN => self.theme(node, target),
                OP_LOAD_I18N => push(&mut self.readers.frame, target),
                _ => {}
            }
            match source.opcode {
                OP_LOAD_STATE => {
                    self.slot((frame, source.opcode, source.a), target);
                    if frame.is_some() {
                        self.slot((None, source.opcode, source.a), target);
                    }
                }
                OP_LOAD_PARAM => {
                    self.slot((frame, source.opcode, source.a), target);
                    if let Some(frame) = frame
                        && self.mount.instances[frame]
                            .loop_inputs
                            .is_some_and(|inputs| {
                                [inputs.item, inputs.index].contains(&Some(source.a))
                            })
                    {
                        push(
                            self.readers
                                .parameters
                                .entry((frame, source.a))
                                .or_default(),
                            target,
                        );
                    }
                }
                OP_LOAD_CONTEXT => self.slot((frame, source.opcode, source.a), target),
                _ => {}
            }
        }
        // Pseudo-state operands are intrinsic and have no source tape entry.
        if let Some(node) = node {
            for &[opcode, _, lo, hi, ..] in dag.ops.as_chunks::<8>().0 {
                if opcode == OP_LOAD_PSEUDO_STATE {
                    self.pseudo(node, target, true);
                    if u16::from_le_bytes([lo, hi]) & (1 << 6) != 0 {
                        push(&mut self.readers.direction, target);
                    }
                }
            }
        }
    }
}

#[derive(Default)]
struct Work {
    values: OrderedBits,
    nodes: OrderedBits,
    queries: OrderedBits,
    value_count: usize,
    node_count: usize,
}

impl Work {
    fn mark(&mut self, target: Target) {
        let target = target as usize;
        if target < self.value_count {
            self.values.insert(target);
        } else if target < self.value_count + self.node_count {
            self.nodes.insert(target - self.value_count);
        } else {
            self.queries
                .insert(target - self.value_count - self.node_count);
        }
    }

    fn extend(&mut self, targets: &[Target]) {
        for &target in targets {
            self.mark(target);
        }
    }
}

struct Removals {
    cursor: RemovalCursor,
    missing: FxHashSet<usize>,
}

pub(super) struct Invalidation {
    steps: Vec<ports::ValueStep>,
    readers: Readers,
    path_readers: Vec<Edges>,
    subscription: Option<Subscription>,
    work: Work,
    view: (Option<SurfaceEnvironment>, Direction, u64),
    layout: u64,
    theme_generation: u64,
    material_revision: u64,
    removals: Mutex<Removals>,
    part_nodes: FxHashMap<(u64, u64), SmallVec<[u32; 1]>>,
    frame_mods: Vec<u32>,
    #[cfg(feature = "source")]
    control_readers: FxHashMap<PathId, Vec<(NodeId, smol_str::SmolStr)>>,
    #[cfg(feature = "source")]
    control_work: Mutex<ControlWork>,
}

#[cfg(feature = "source")]
struct ControlWork {
    seen: FxHashSet<NodeId>,
    nodes: Vec<NodeId>,
}

impl Invalidation {
    pub(super) fn build(mount: &MountedBundle, tree: &UiTree, store: &mut DataStore) -> Self {
        let steps = mount.value_steps();
        let mut link = Link {
            mount,
            slots: steps
                .iter()
                .enumerate()
                .map(|(index, step)| (step.target, index))
                .collect(),
            readers: Readers {
                outputs: vec![Edges::new(); steps.len()],
                ..Readers::default()
            },
        };
        for (index, &step) in steps.iter().enumerate() {
            let target = index as Target;
            for (frame, node, dag) in step.inputs(mount) {
                link.dag(dag, frame, node, target);
            }
            if let Some(slot) = step.output_slot(mount) {
                link.slot(slot, target);
            }
            for path in step.native_paths(mount) {
                link.path(Some(path), target);
            }
        }
        let mut part_nodes: FxHashMap<_, SmallVec<[u32; 1]>> = FxHashMap::default();
        let skin_materials: SmallVec<[_; 4]> = mount
            .rom
            .owners
            .values()
            .filter(|owner| owner.records[0].tag == rom::SKIN)
            .flat_map(|owner| &owner.bindings)
            .filter(|binding| mount.bundle.string(binding.name) == Some("@material:"))
            .copied()
            .collect();
        for (index, node) in mount.nodes.iter().enumerate() {
            let target = (steps.len() + index) as Target;
            let scope = Some(index);
            let query = (steps.len() + mount.nodes.len() + index) as Target;
            if let Some(uses_tokens) =
                mount.queries.definition_inputs(mount, index, |frame, dag| {
                    link.dag(dag, Some(frame), scope, query);
                })
            {
                push(&mut link.readers.env, query);
                if uses_tokens {
                    link.theme(scope, query);
                }
            }
            for guard in &node.gates {
                link.dag(guard.dag, Some(guard.instance), scope, target);
            }
            for prop in &node.props {
                for guard in &prop.guards {
                    link.dag(guard.dag, Some(guard.instance), scope, target);
                }
                link.dag(prop.binding.dag, Some(prop.instance), scope, target);
                link.material(prop.binding, target);
                if mount.bundle.string(prop.binding.name) == Some("@theme:apply") {
                    for guard in &prop.guards {
                        link.dag(guard.dag, Some(guard.instance), node.theme_parent, target);
                    }
                    link.dag(
                        prop.binding.dag,
                        Some(prop.instance),
                        node.theme_parent,
                        target,
                    );
                }
                if prop.binding.pool != 0 {
                    push(&mut link.readers.env, target);
                }
                if typography::metric_tokens(&mount.bundle, prop.binding)
                    .next()
                    .is_some()
                {
                    link.theme(scope, target);
                }
            }
            for caller in mount.caller_styles.get(&index).into_iter().flatten() {
                let owner = &mount.rom.owners[&mount.instances[caller.instance].owner];
                for record in &owner.records[caller.record..owner.records[caller.record].end] {
                    for binding in owner.refs(record) {
                        link.material(binding, target);
                        link.dag(
                            binding.dag,
                            Some(caller.instance),
                            caller.theme_parent,
                            target,
                        );
                    }
                    if record.tag == rom::WHEN
                        && let Some(&dag) = owner.payload(record).first()
                    {
                        link.dag(dag, Some(caller.instance), caller.theme_parent, target);
                    }
                }
                link.pseudo(index, target, false);
                link.theme(caller.theme_parent, target);
                push(&mut link.readers.direction, target);
                push(&mut link.readers.env, target);
                push(&mut link.readers.frame, target);
            }
            if node
                .features
                .has(Features::SKIN | Features::DISABLED | Features::INVALID)
            {
                link.pseudo(index, target, true);
            }
            if node.features.has(Features::SKIN | Features::MOTION) {
                link.theme(scope, target);
                push(&mut link.readers.env, target);
            }
            if node.features.has(Features::SKIN) {
                push(&mut link.readers.direction, target);
                for &binding in &skin_materials {
                    link.material(binding, target);
                }
            }
            if node.defaults.editor.is_some() || node.tag == "spacer" {
                push(&mut link.readers.frame, target);
            }
            for &part in &node.parts {
                part_nodes.entry(part).or_default().push(index as u32);
            }
        }
        let mut readers = link.readers;
        for &path in &mount.structural_paths {
            readers.paths.entry(path).or_default();
        }
        let mut paths: Vec<_> = std::mem::take(&mut readers.paths).into_iter().collect();
        paths.sort_unstable_by_key(|&(path, _)| path);
        let (paths, path_readers): (_, _) = paths.into_iter().unzip();
        let subscription = store.bundle_changes.subscribe(paths);
        let removals = Mutex::new(Removals {
            cursor: tree.removal_cursor(),
            missing: FxHashSet::default(),
        });
        // Some targets allocate their OS lock on first use.
        drop(removals.lock().unwrap_or_else(PoisonError::into_inner));
        let mut invalidation = Self {
            work: Work {
                values: OrderedBits::new(steps.len()),
                nodes: OrderedBits::new(mount.nodes.len()),
                queries: if mount.queries.has_subscribers() {
                    OrderedBits::new(mount.nodes.len())
                } else {
                    OrderedBits::default()
                },
                value_count: steps.len(),
                node_count: mount.nodes.len(),
            },
            steps,
            readers,
            path_readers,
            subscription,
            view: Self::view(mount, tree),
            layout: tree.settled_layout_revision(),
            theme_generation: mount.motion_generation,
            material_revision: store.material_registry().revision(),
            removals,
            part_nodes,
            frame_mods: Vec::new(),
            #[cfg(feature = "source")]
            control_readers: mount.control_binding_readers(),
            #[cfg(feature = "source")]
            control_work: Mutex::new(ControlWork {
                seen: FxHashSet::with_capacity_and_hasher(mount.nodes.len(), Default::default()),
                nodes: Vec::with_capacity(mount.nodes.len()),
            }),
        };
        #[cfg(feature = "source")]
        drop(
            invalidation
                .control_work
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        );
        invalidation.link_mod_parts(&mount.mods);
        invalidation
    }

    fn view(mount: &MountedBundle, tree: &UiTree) -> (Option<SurfaceEnvironment>, Direction, u64) {
        (
            mount.environment,
            tree.root_direction(),
            tree.motion_preference_revision(),
        )
    }

    pub(super) fn structure_inputs_changed(&self, mount: &MountedBundle, tree: &UiTree) -> bool {
        self.view != Self::view(mount, tree)
            || self.layout != tree.settled_layout_revision()
            || self.theme_generation != mount.motion_generation
            || self.subscription.as_ref().is_some_and(|subscription| {
                subscription.any_pending(|path| mount.structural_paths.contains(&path))
            })
            || tree.has_pending_selector_changes(|node| mount.node_index(*node).is_some())
            || !mount.mods.is_empty()
    }

    pub(super) fn paths_changed(&self) -> bool {
        self.subscription
            .as_ref()
            .is_some_and(|subscription| subscription.any_pending(|_| true))
    }

    #[cfg(feature = "source")]
    pub(super) fn pending_controls(
        &self,
        store: &DataStore,
        mut include: impl FnMut(NodeId, &str) -> bool,
        mut visit: impl FnMut(NodeId),
    ) {
        let mut work = self
            .control_work
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let ControlWork { seen, nodes } = &mut *work;
        let mut collect = |path| {
            for (node, property) in self.control_readers.get(&path).into_iter().flatten() {
                if !seen.contains(node) && include(*node, property) {
                    seen.insert(*node);
                    nodes.push(*node);
                }
            }
        };
        for path in store.staged_paths_since(0) {
            collect(path);
        }
        if let Some(subscription) = &self.subscription {
            subscription.any_pending(|path| {
                collect(path);
                false
            });
        }
        for node in nodes.drain(..) {
            seen.remove(&node);
            visit(node);
        }
    }

    #[cfg(feature = "source")]
    pub(super) fn reads_path(&self, path: PathId) -> bool {
        self.subscription
            .as_ref()
            .is_some_and(|subscription| subscription.reads(path))
    }

    #[cfg(feature = "source")]
    pub(super) fn has_pending_values(&self, store: &DataStore) -> bool {
        self.paths_changed()
            || self.subscription.as_ref().is_some_and(|subscription| {
                store
                    .staged_paths_since(0)
                    .any(|path| subscription.reads(path))
            })
    }

    pub(super) fn inherit_pending(&mut self, previous: Self) {
        // A presentation update retains value and node ordinals.
        debug_assert_eq!(self.steps.len(), previous.steps.len());
        self.work = previous.work;
        self.view = previous.view;
        self.layout = previous.layout;
        self.theme_generation = previous.theme_generation;
        self.material_revision = previous.material_revision;
        self.removals = previous.removals;
        if let (Some(next), Some(old)) = (&self.subscription, &previous.subscription) {
            next.inherit_pending(old);
        }
    }

    pub(super) fn collect(&mut self, mount: &MountedBundle, store: &DataStore, tree: &mut UiTree) {
        // Structural admission samples the context before binding publication.
        // A scope switched during this flush must be probed on the next one.
        self.theme_generation = mount.motion_generation;
        if let Some(subscription) = &self.subscription {
            subscription.drain(|index| self.work.extend(&self.path_readers[index]));
        }
        let view = Self::view(mount, tree);
        if self.view != view {
            self.view = view;
            self.work.extend(&self.readers.env);
            self.work.extend(&self.readers.direction);
        }
        let layout = tree.settled_layout_revision();
        if self.layout != layout {
            self.layout = layout;
            self.work.extend(&self.readers.direction);
        }
        let material_revision = store.material_registry().revision();
        if self.material_revision != material_revision {
            self.material_revision = material_revision;
            self.work.extend(&self.readers.materials);
        }
        self.work.extend(&self.readers.frame);
        for &index in &self.frame_mods {
            self.work.nodes.insert(index as usize);
        }
        self.collect_pseudo(mount, tree);
        for node in tree.drain_finished_text_edits(|node| {
            mount
                .node_index(*node)
                .is_some_and(|index| mount.nodes[index].defaults.editor.is_some())
        }) {
            self.work
                .nodes
                .insert(mount.node_index(node).expect("mounted editor"));
        }
        let removed = self
            .removals
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner);
        for &index in &removed.missing {
            if mount.is_live_node(mount.nodes[index].node) {
                self.work.nodes.insert(index);
            }
        }
    }

    pub(super) fn collect_pseudo(&mut self, mount: &MountedBundle, tree: &mut UiTree) {
        let exits = tree.has_pending_selector_changes(|node| {
            mount.node_index(*node).is_some() && tree.is_exiting_snapshot(*node)
        });
        for node in tree.drain_pseudo_dirty(|node| {
            self.readers.pseudo.contains_key(node) || mount.node_index(*node).is_some()
        }) {
            if let Some(targets) = self.readers.pseudo.get(&node) {
                self.work.extend(targets);
            }
            if exits && let Some(index) = mount.node_index(node) {
                self.work.nodes.insert(index);
            }
        }
    }

    pub(super) fn update_values(
        &mut self,
        mount: &mut MountedBundle,
        store: &DataStore,
        tree: &mut UiTree,
    ) {
        let mut next = 0;
        while let Some(index) = self.work.values.pop_from(next) {
            self.steps[index].refresh(mount, store, tree);
            self.work.extend(&self.readers.outputs[index]);
            next = index + 1;
        }
    }

    pub(super) fn next_node(&mut self, start: usize) -> Option<usize> {
        self.work.nodes.pop_from(start)
    }

    pub(super) fn mark_node(&mut self, index: usize) {
        self.work.nodes.insert(index);
    }

    pub(super) fn collect_query_definitions(&mut self, queries: &mut super::queries::Queries) {
        let mut next = 0;
        while let Some(index) = self.work.queries.pop_from(next) {
            queries.invalidate_definitions(index);
            next = index + 1;
        }
    }

    pub(super) fn parameter_changed(&mut self, frame: usize, slot: u16) {
        if let Some(readers) = self.readers.parameters.get(&(frame, slot)) {
            self.work.extend(readers);
        }
    }

    pub(super) fn theme_changed(&mut self, index: usize) {
        if let Some(targets) = self.readers.theme.get(&index) {
            self.work.extend(targets);
        }
    }

    pub(super) fn mods_changed(&mut self, mods: &[ModLayer]) {
        self.work.extend(&self.readers.tokens);
        for &index in &self.frame_mods {
            self.work.nodes.insert(index as usize);
        }
        self.link_mod_parts(mods);
    }

    fn link_mod_parts(&mut self, mods: &[ModLayer]) {
        self.frame_mods.clear();
        self.frame_mods.extend(
            mods.iter()
                .filter(|layer| layer.active)
                .flat_map(|layer| &layer.overrides)
                .filter_map(|entry| self.part_nodes.get(&entry.part))
                .flatten()
                .copied(),
        );
        self.frame_mods.sort_unstable();
        self.frame_mods.dedup();
    }

    pub(super) fn has_missing_visible(
        &self,
        mount: &MountedBundle,
        tree: &mut UiTree,
        store: &DataStore,
    ) -> bool {
        self.sync_removals(mount, tree)
            .missing
            .iter()
            .any(|&index| {
                std::iter::successors(Some(index), |&index| mount.nodes[index].parent).all(
                    |index| style::gates_pass(mount, &mount.nodes[index].gates, store, tree, index),
                )
            })
    }

    pub(super) fn has_missing_nodes(&self, mount: &MountedBundle, tree: &UiTree) -> bool {
        !self.sync_removals(mount, tree).missing.is_empty()
    }

    fn sync_removals(&self, mount: &MountedBundle, tree: &UiTree) -> MutexGuard<'_, Removals> {
        let mut removed = self.removals.lock().unwrap_or_else(PoisonError::into_inner);
        let Removals { cursor, missing } = &mut *removed;
        match tree.drain_removals(cursor) {
            Ok(nodes) => missing.extend(nodes.filter_map(|node| mount.node_index(node))),
            Err(_) => {
                missing.extend(
                    mount.nodes.iter().enumerate().filter_map(|(index, node)| {
                        tree.kind(node.node).is_none().then_some(index)
                    }),
                )
            }
        }
        removed
    }
}
