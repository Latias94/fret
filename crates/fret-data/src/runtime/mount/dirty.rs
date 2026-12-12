use std::sync::{Mutex, MutexGuard, PoisonError};

use fret_core::{
    Direction, NodeId, OccupantId, RemovalCursor, SeatId, UiTree, layout::LayoutDirection,
};
use fret_loader::{
    OP_LOAD_CONTAINER, OP_LOAD_CONTEXT, OP_LOAD_EXTERN, OP_LOAD_I18N, OP_LOAD_PARAM,
    OP_LOAD_PSEUDO_STATE, OP_LOAD_STATE, OP_LOAD_TOKEN, TY_LENGTH_ID, TY_SIZE_SPEC_ID,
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
    motion_preference: Edges,
    theme: FxHashMap<usize, Edges>,
    tokens: Edges,
    frame: Edges,
    direction: FxHashMap<NodeId, Edges>,
    layout: FxHashMap<usize, Edges>,
    locale: Edges,
    prompts: Edges,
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
    fn branch(&mut self, steps: &[ports::ValueStep], branch: super::build::Branch, target: Target) {
        let mut pending: SmallVec<[_; 8]> = branch
            .dags(self.mount)
            .map(|dag| (Some(branch.instance), branch.parent, dag))
            .collect();
        let mut visited = SmallVec::<[_; 8]>::new();
        let mut linked = SmallVec::<[_; 8]>::new();
        while let Some(input @ (frame, node, dag)) = pending.pop() {
            if visited.contains(&input) {
                continue;
            }
            visited.push(input);
            self.dag(dag, frame, node, target);
            let Some(dag) = self.mount.bundle.dag(dag) else {
                continue;
            };
            for source in dag.sources() {
                if !matches!(
                    source.opcode,
                    OP_LOAD_PARAM | OP_LOAD_STATE | OP_LOAD_CONTEXT
                ) {
                    continue;
                }
                let key = (frame, source.opcode, source.a);
                let mut next = self.slots.get(&key).copied().or_else(|| {
                    (source.opcode == OP_LOAD_STATE)
                        .then(|| self.slots.get(&(None, source.opcode, source.a)).copied())
                        .flatten()
                });
                while let Some(index) = next {
                    if linked.contains(&index) {
                        break;
                    }
                    linked.push(index);
                    let step = steps[index];
                    pending.extend(step.inputs(self.mount));
                    for path in step.native_paths(self.mount) {
                        self.path(Some(path), target);
                    }
                    next = step
                        .output_slot(self.mount)
                        .and_then(|slot| self.slots.get(&slot).copied());
                }
            }
        }
        let origins = self.mount.walk_property_reads(
            &mut branch
                .dags(self.mount)
                .map(|dag| (Some(branch.instance), dag))
                .collect(),
        );
        for origin in origins.targets {
            self.path(self.mount.diagnostic_target_path(origin), target);
        }
    }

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

    fn direction(&mut self, node: Option<usize>, target: Target) {
        let id = node.map_or(self.mount.root, |index| self.mount.nodes[index].node);
        push(self.readers.direction.entry(id).or_default(), target);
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
                OP_LOAD_TOKEN if source.a == 0 && matches!(source.b, 4 | 5 | 8) => {
                    self.direction(node, target);
                    if source.b != 8 {
                        push(&mut self.readers.env, target);
                    }
                }
                OP_LOAD_TOKEN if source.a < 2 => {
                    push(&mut self.readers.env, target);
                    if (source.a, source.b) == (1, 2) {
                        push(&mut self.readers.motion_preference, target);
                    }
                }
                OP_LOAD_TOKEN => self.theme(node, target),
                OP_LOAD_CONTAINER => {
                    if let Some(node) = node {
                        push(self.readers.layout.entry(node).or_default(), target);
                    }
                }
                OP_LOAD_I18N => {
                    push(&mut self.readers.locale, target);
                    if source.a == u16::MAX {
                        push(&mut self.readers.prompts, target);
                    }
                }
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
                        self.direction(Some(node), target);
                        for source in &self.mount.nodes[node].visual_sources {
                            if source.mask & (1 << 6) != 0
                                && let Some(id) =
                                    self.mount.scoped_handle(source.instance, source.target)
                            {
                                push(self.readers.direction.entry(id).or_default(), target);
                            }
                        }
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

#[derive(Clone, Copy, PartialEq, Eq)]
struct DirectionSource {
    parent: Option<NodeId>,
    authored: Option<LayoutDirection>,
}

impl DirectionSource {
    fn sample(tree: &UiTree, node: NodeId) -> Self {
        Self {
            parent: tree.parent(node),
            authored: tree.authored_layout_direction(node),
        }
    }
}

#[derive(Default)]
struct Directions {
    root: Direction,
    sources: FxHashMap<NodeId, (DirectionSource, SmallVec<[NodeId; 2]>)>,
    surfaces: FxHashMap<NodeId, (Direction, SmallVec<[NodeId; 2]>)>,
    resolved: FxHashMap<NodeId, Direction>,
}

impl Directions {
    fn new(tree: &UiTree, nodes: impl Iterator<Item = NodeId>) -> Self {
        let mut result = Self {
            root: tree.root_direction(),
            ..Self::default()
        };
        for node in nodes {
            result
                .resolved
                .insert(node, style::layout_direction(tree, node));
            let surface = tree.interaction_root(node);
            let (_, sites) = result
                .surfaces
                .entry(surface)
                .or_insert_with(|| (style::layout_direction(tree, surface), SmallVec::new()));
            sites.push(node);
            for ancestor in std::iter::successors(Some(node), |&node| tree.parent(node)) {
                let (_, sites) = result
                    .sources
                    .entry(ancestor)
                    .or_insert_with(|| (DirectionSource::sample(tree, ancestor), SmallVec::new()));
                sites.push(node);
            }
        }
        result
    }

    fn collect(&mut self, tree: &UiTree, surface_changed: bool, mut changed: impl FnMut(NodeId)) {
        if self.resolved.is_empty() {
            return;
        }
        let mut visit = |node| {
            if let Some(previous) = self.resolved.get_mut(&node) {
                let next = style::layout_direction(tree, node);
                if *previous != next {
                    *previous = next;
                    changed(node);
                }
            }
        };
        let mut reparented = false;
        for &node in tree.dirty_nodes() {
            if let Some((prior, sites)) = self.sources.get_mut(&node) {
                let next = DirectionSource::sample(tree, node);
                if *prior != next {
                    reparented |= prior.parent != next.parent;
                    *prior = next;
                    for &site in sites.iter() {
                        visit(site);
                    }
                }
            }
        }
        let root_changed = self.root != tree.root_direction();
        if root_changed {
            self.root = tree.root_direction();
        }
        if surface_changed || root_changed {
            for (&surface, (prior, sites)) in &mut self.surfaces {
                let next = style::layout_direction(tree, surface);
                if *prior != next {
                    *prior = next;
                    for &site in sites.iter() {
                        visit(site);
                    }
                }
            }
        }
        if reparented {
            *self = Self::new(tree, self.resolved.keys().copied());
        }
    }

    fn note_node_changed(&mut self, tree: &UiTree, node: NodeId, mut changed: impl FnMut(NodeId)) {
        let Some((prior, sites)) = self.sources.get_mut(&node) else {
            return;
        };
        let next = DirectionSource::sample(tree, node);
        if *prior == next {
            return;
        }
        let reparented = prior.parent != next.parent;
        *prior = next;
        for &site in sites.iter() {
            if let Some(previous) = self.resolved.get_mut(&site) {
                let next_dir = style::layout_direction(tree, site);
                if *previous != next_dir {
                    *previous = next_dir;
                    changed(site);
                }
            }
        }
        if reparented {
            *self = Self::new(tree, self.resolved.keys().copied());
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct LocaleKey {
    locale: Option<u64>,
    catalog_revision: Option<u64>,
}

impl LocaleKey {
    pub(super) fn sample(store: &DataStore) -> Self {
        Self {
            locale: store
                .catalog_locale()
                .map(|locale| fret_loader::blake3_64(locale.as_bytes())),
            catalog_revision: store.localizer().map(crate::i18n::Localizer::revision),
        }
    }
}

struct BranchInputs {
    readers: Readers,
    probes: Option<Vec<ports::BranchProbe>>,
    direction: Directions,
    layout: u64,
    samples: Vec<(usize, [Option<f32>; 2])>,
    view: (Option<SurfaceEnvironment>, Direction, u64),
    locale: Option<LocaleKey>,
    prompts: PromptSamples,
    queue: OrderedBits,
}

impl BranchInputs {
    fn new(
        mount: &MountedBundle,
        steps: &[ports::ValueStep],
        tree: &UiTree,
        store: &DataStore,
    ) -> Self {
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
        for (index, &branch) in mount.branches.iter().enumerate() {
            link.branch(steps, branch, index as u32);
        }
        let readers = link.readers;
        let samples = readers
            .layout
            .keys()
            .map(|&node| {
                (
                    node,
                    mount
                        .queries
                        .extents(node, mount.nodes[node].identity, tree),
                )
            })
            .collect();
        let direction = Directions::new(tree, readers.direction.keys().copied());
        let locale = (!readers.locale.is_empty()).then(|| LocaleKey::sample(store));
        let probes = mount
            .branches
            .iter()
            .map(|branch| {
                let dags = branch
                    .dags(mount)
                    .map(|dag| (branch.instance, dag))
                    .collect::<SmallVec<[_; 4]>>();
                ports::BranchProbe::new(mount, &dags)
            })
            .collect::<Result<Vec<_>, _>>()
            .ok();
        Self {
            direction,
            layout: tree.settled_layout_revision(),
            samples,
            view: Invalidation::view(mount, tree),
            locale,
            prompts: SmallVec::new(),
            probes,
            readers,
            queue: OrderedBits::new(mount.branches.len()),
        }
    }

    fn matches(
        &mut self,
        mount: &MountedBundle,
        store: &DataStore,
        tree: &mut UiTree,
        subscription: Option<&Subscription>,
        environment: Option<SurfaceEnvironment>,
    ) -> bool {
        let mut mark = |readers: &[Target]| {
            for &index in readers {
                self.queue.insert(index as usize);
            }
        };
        let view = (
            environment,
            tree.root_direction(),
            tree.motion_preference_revision(),
        );
        let layout = tree.settled_layout_revision();
        self.direction.collect(
            tree,
            self.layout != layout || self.view.1 != view.1,
            |node| {
                if let Some(readers) = self.readers.direction.get(&node) {
                    mark(readers);
                }
            },
        );
        if self.layout != layout {
            for (node, sample) in &mut self.samples {
                let next = mount
                    .queries
                    .extents(*node, mount.nodes[*node].identity, tree);
                if *sample != next {
                    *sample = next;
                    mark(&self.readers.layout[node]);
                }
            }
        }
        self.layout = layout;
        if self.view.0 != view.0 {
            mark(&self.readers.env);
        }
        if self.view.2 != view.2 {
            mark(&self.readers.motion_preference);
        }
        self.view = view;
        if let Some(locale) = &mut self.locale {
            let next = LocaleKey::sample(store);
            if *locale != next {
                *locale = next;
                mark(&self.readers.locale);
            }
        }
        if !self.readers.prompts.is_empty() && sample_prompts(mount, tree, &mut self.prompts) {
            mark(&self.readers.prompts);
        }
        if let Some(subscription) = subscription {
            subscription.any_pending(|path| {
                if let Some(readers) = self.readers.paths.get(&path) {
                    mark(readers);
                }
                false
            });
        }
        #[cfg(feature = "source")]
        for path in store.staged_paths_since(0) {
            if let Some(readers) = self.readers.paths.get(&path) {
                mark(readers);
            }
        }
        tree.has_pending_selector_changes(|node| {
            if let Some(readers) = self.readers.pseudo.get(node) {
                mark(readers);
            }
            false
        });
        while let Some(index) = self.queue.pop_from(0) {
            let Some(probes) = &self.probes else {
                return mount.branch_probe.matches(mount, store, tree, environment);
            };
            let branch = mount.branches[index];
            let matches = probes[index].with_values(
                mount,
                store,
                &mut super::vm::Scratch::Live(tree),
                environment,
                |scratch, values| {
                    scratch.live().is_some_and(|tree| {
                        branch
                            .resolve(mount, store, tree, environment, values)
                            .is_ok_and(|selected| selected == branch.selected)
                    })
                },
            );
            if !matches {
                self.queue.insert(index);
                return false;
            }
        }
        true
    }
}

type PromptSamples = SmallVec<[(SeatId, &'static str, bool); 2]>;

fn sample_prompts(mount: &MountedBundle, tree: &UiTree, samples: &mut PromptSamples) -> bool {
    let seats = std::iter::once(mount.presentation_seat)
        .chain(mount.input_roles.iter().map(|(_, seat)| *seat));
    let locate = |seat| {
        (
            seat,
            tree.controller_glyph_family_for_seat(seat).as_str(),
            tree.focused_for_seat(seat).is_some_and(|id| {
                tree.pseudo_state(id)
                    .contains(fret_core::PseudoState::ENGAGED)
            }),
        )
    };
    if samples.iter().copied().eq(seats.clone().map(locate)) {
        return false;
    }
    samples.clear();
    samples.extend(seats.map(locate));
    true
}

#[derive(Clone, PartialEq, Eq)]
struct Endpoint {
    occupant: Option<OccupantId>,
    parent: Option<NodeId>,
    surface: NodeId,
    available: bool,
    opening: Option<fret_core::behaviors::OpeningId>,
    exiting: bool,
    command: Option<u64>,
}

impl Endpoint {
    fn sample(tree: &UiTree, node: NodeId) -> Self {
        let surface = tree.interaction_root(node);
        Self {
            occupant: tree.occupant_id(node),
            parent: tree.parent(node),
            surface,
            available: tree.is_available(node),
            opening: tree.retained_opening_id(node),
            exiting: tree.is_exiting_snapshot(node),
            command: tree.context_menu_revision(surface, node),
        }
    }
}

#[derive(Default)]
struct Effects {
    portal_inputs: FxHashMap<NodeId, (Endpoint, Edges)>,
    seat_inputs: FxHashMap<SeatId, (u64, Edges, Edges)>,
    removals: Option<RemovalCursor>,
    command_revision: u64,
    portal_queue: OrderedBits,
    focus_queue: OrderedBits,
    portals: Vec<usize>,
    focus: Vec<u32>,
}

impl Effects {
    fn new(mount: &MountedBundle, tree: &UiTree) -> Self {
        let mut effects = Self::default();
        if !mount.portal_sites.is_empty() {
            effects.portal_queue = OrderedBits::new(mount.nodes.len());
            effects.portals.reserve(mount.portal_sites.len());
        }
        if !mount.focus_sites.is_empty() {
            effects.focus_queue = OrderedBits::new(mount.nodes.len());
            effects.focus.reserve(mount.focus_sites.len());
        }
        for &index in &mount.portal_sites {
            let site = &mount.nodes[index];
            let endpoints = ["@portal:to", "@anchor_to:", "@anchor_to:target"]
                .into_iter()
                .filter_map(|property| {
                    let prop = mount.directive_property(site, property)?;
                    let constant = rom::literal(&mount.bundle, prop.binding.dag)?;
                    let crate::runtime::bundle::ConstantValue::Bits(handle) = constant.value else {
                        return None;
                    };
                    Some(mount.find_handle((prop.instance, handle))?.1.node)
                });
            for node in std::iter::once(site.node).chain(endpoints) {
                for ancestor in std::iter::successors(Some(node), |&node| tree.parent(node)) {
                    let (_, readers) = effects
                        .portal_inputs
                        .entry(ancestor)
                        .or_insert_with(|| (Endpoint::sample(tree, ancestor), Edges::new()));
                    push(readers, index as u32);
                }
            }
            let seat = mount.site_seat(index);
            let (_, readers, _) = effects
                .seat_inputs
                .entry(seat)
                .or_insert_with(|| (tree.input_seat_generation(seat), Edges::new(), Edges::new()));
            push(readers, index as u32);
        }
        for &index in &mount.focus_sites {
            let seat = mount.site_seat(index as usize);
            let (_, _, readers) = effects
                .seat_inputs
                .entry(seat)
                .or_insert_with(|| (tree.input_seat_generation(seat), Edges::new(), Edges::new()));
            push(readers, index);
        }
        effects.removals = (!effects.portal_inputs.is_empty()).then(|| tree.removal_cursor());
        effects.command_revision = tree.context_menu_publication_revision();
        effects
    }

    fn collect(&mut self, mount: &MountedBundle, tree: &UiTree) {
        for (&seat, (generation, portals, focus)) in &mut self.seat_inputs {
            let next = tree.input_seat_generation(seat);
            if *generation != next {
                *generation = next;
                for &index in portals.iter() {
                    self.portal_queue.insert(index as usize);
                }
                for &index in focus.iter() {
                    self.focus_queue.insert(index as usize);
                }
            }
        }
        let Some(cursor) = &mut self.removals else {
            return;
        };
        let mut moved = false;
        let mut overflow = false;
        let mut sample_node = |node| {
            if let Some((sample, readers)) = self.portal_inputs.get_mut(&node) {
                let next = Endpoint::sample(tree, node);
                if *sample != next {
                    moved |= sample.parent != next.parent && next.occupant.is_some();
                    *sample = next;
                    for &index in readers.iter() {
                        self.portal_queue.insert(index as usize);
                    }
                }
            }
        };
        match tree.drain_removals(cursor) {
            Ok(nodes) => nodes.for_each(&mut sample_node),
            Err(_) => overflow = true,
        }
        for &node in tree.dirty_nodes() {
            sample_node(node);
        }
        match tree.context_menu_sources_since(self.command_revision) {
            Some(nodes) => nodes.for_each(sample_node),
            None => overflow = true,
        }
        self.command_revision = tree.context_menu_publication_revision();
        if overflow {
            for &index in &mount.portal_sites {
                self.portal_queue.insert(index);
            }
        }
        if moved || overflow {
            self.portal_inputs = Self::new(mount, tree).portal_inputs;
        }
    }

    fn mark(&mut self, node: &super::Retained, index: usize) {
        if node.features.has(Features::PORTAL) {
            self.portal_queue.insert(index);
        }
        if node.features.has(Features::FOCUS_REQUEST) {
            self.focus_queue.insert(index);
        }
        if let Some((_, readers)) = self.portal_inputs.get(&node.node) {
            for &index in readers {
                self.portal_queue.insert(index as usize);
            }
        }
    }

    fn publish(
        &mut self,
        mount: &mut MountedBundle,
        tree: &mut UiTree,
        store: &mut DataStore,
    ) -> Result<(), super::BundleError> {
        while let Some(index) = self.portal_queue.pop_from(0) {
            self.portals.push(index);
        }
        if !self.portals.is_empty() {
            std::mem::swap(&mut mount.portal_sites, &mut self.portals);
            let result = mount.refresh_portals(tree, store);
            std::mem::swap(&mut mount.portal_sites, &mut self.portals);
            if result.is_err() {
                for &index in &self.portals {
                    self.portal_queue.insert(index);
                }
            }
            self.portals.clear();
            result?;
        }
        while let Some(index) = self.focus_queue.pop_from(0) {
            self.focus.push(index as u32);
        }
        if !self.focus.is_empty() {
            std::mem::swap(&mut mount.focus_sites, &mut self.focus);
            mount.observe_focus_requests(tree, store);
            std::mem::swap(&mut mount.focus_sites, &mut self.focus);
            self.focus.clear();
        }
        Ok(())
    }
}

pub(super) struct Invalidation {
    steps: Vec<ports::ValueStep>,
    readers: Readers,
    path_readers: Vec<Edges>,
    subscription: Option<Subscription>,
    work: Work,
    view: (Option<SurfaceEnvironment>, Direction, u64),
    layout: u64,
    direction: Directions,
    locale: Option<LocaleKey>,
    prompts: PromptSamples,
    branches: Option<Mutex<BranchInputs>>,
    effects: Effects,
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
                if prop.binding.pool != 0
                    || matches!(
                        mount.bundle.string(prop.binding.name),
                        Some("backdrop_blur" | "scrim_blur")
                    )
                {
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
                link.pseudo(index, target, true);
                link.theme(caller.theme_parent, target);
                link.direction(Some(index), target);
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
                link.direction(Some(index), target);
                for &binding in &skin_materials {
                    link.material(binding, target);
                }
            }
            if node.tag == "spacer" {
                push(&mut link.readers.frame, target);
            }
            for &part in &node.parts {
                part_nodes.entry(part).or_default().push(index as u32);
            }
        }
        let mut readers = link.readers;
        let direction = Directions::new(tree, readers.direction.keys().copied());
        let locale = (!readers.locale.is_empty()).then(|| LocaleKey::sample(store));
        let branches = if mount.branches.is_empty() {
            None
        } else {
            let inputs = BranchInputs::new(mount, &steps, tree, store);
            for &path in inputs.readers.paths.keys() {
                readers.paths.entry(path).or_default();
            }
            let branches = Mutex::new(inputs);
            drop(branches.lock().unwrap_or_else(PoisonError::into_inner));
            Some(branches)
        };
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
            direction,
            locale,
            prompts: SmallVec::new(),
            branches,
            effects: Effects::new(mount, tree),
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

    pub(super) fn branches_match(
        &self,
        mount: &MountedBundle,
        store: &DataStore,
        tree: &mut UiTree,
        environment: Option<SurfaceEnvironment>,
    ) -> bool {
        self.branches.as_ref().is_none_or(|branches| {
            branches
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .matches(mount, store, tree, self.subscription.as_ref(), environment)
        })
    }

    // Presentation reload can carry pending work only while the current shape is settled.
    pub(super) fn structure_inputs_changed(&self, mount: &MountedBundle, tree: &UiTree) -> bool {
        self.view != Self::view(mount, tree)
            || self.theme_generation != mount.motion_generation
            || self.branches.as_ref().is_some_and(|branches| {
                let branches = branches.lock().unwrap_or_else(PoisonError::into_inner);
                branches.queue.first(0, 0).is_some()
                    || (!branches.readers.direction.is_empty() || !branches.samples.is_empty())
                        && branches.layout != tree.settled_layout_revision()
            })
    }

    pub(super) fn paths_changed(&self) -> bool {
        self.subscription
            .as_ref()
            .is_some_and(|subscription| subscription.any_pending(|_| true))
    }

    pub(super) fn environment_changed(
        &self,
        mount: &MountedBundle,
        tree: &UiTree,
        store: &DataStore,
    ) -> bool {
        self.view != Self::view(mount, tree)
            || self.theme_generation != mount.motion_generation
            || self
                .locale
                .is_some_and(|locale| locale != LocaleKey::sample(store))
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
            || self
                .locale
                .is_some_and(|locale| locale != LocaleKey::sample(store))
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
        self.locale = previous.locale;
        self.prompts = previous.prompts;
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
        let layout = tree.settled_layout_revision();
        let layout_changed = self.layout != layout;
        self.layout = layout;
        self.direction
            .collect(tree, layout_changed || self.view.1 != view.1, |node| {
                if let Some(readers) = self.readers.direction.get(&node) {
                    self.work.extend(readers);
                }
            });
        if self.view.0 != view.0 {
            self.work.extend(&self.readers.env);
        }
        if self.view.2 != view.2 {
            self.work.extend(&self.readers.motion_preference);
        }
        self.view = view;
        if let Some(current) = &mut self.locale {
            let next = LocaleKey::sample(store);
            if *current != next {
                *current = next;
                self.work.extend(&self.readers.locale);
            }
        }
        if !self.readers.prompts.is_empty() && sample_prompts(mount, tree, &mut self.prompts) {
            self.work.extend(&self.readers.prompts);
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
            if let Some(index) = mount.node_index(node) {
                self.work.nodes.insert(index);
            }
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
        let matches = |node: &NodeId| {
            self.readers.pseudo.contains_key(node) || mount.node_index(*node).is_some()
        };
        let mut mark = |node: NodeId| {
            if let Some(targets) = self.readers.pseudo.get(&node) {
                self.work.extend(targets);
            }
            if exits && let Some(index) = mount.node_index(node) {
                self.work.nodes.insert(index);
            }
        };
        for node in tree.drain_pseudo_dirty(matches) {
            mark(node);
        }
        for node in tree.drain_state_attr_changes(matches) {
            mark(node);
        }
    }

    pub(super) fn watch_state_attrs(&self, tree: &mut UiTree) {
        const ATTRS: [&str; 8] = [
            "data-active",
            "data-dragging",
            "data-scrubbing",
            "data-drop-target",
            "data-invalid",
            "data-disabled",
            "data-state",
            "data-autoplay",
        ];
        for &node in self.readers.pseudo.keys() {
            tree.watch_state_attrs(node, ATTRS);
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

    pub(super) fn project_effects(
        &mut self,
        mount: &mut MountedBundle,
        tree: &mut UiTree,
        store: &mut DataStore,
    ) -> Result<(), super::BundleError> {
        self.effects.collect(mount, tree);
        self.effects.publish(mount, tree, store)
    }

    pub(super) fn mark_effects(&mut self, node: &super::Retained, index: usize) {
        self.effects.mark(node, index);
    }

    pub(super) fn input_seats_changed(&mut self, mount: &MountedBundle, tree: &UiTree) {
        self.effects = Effects::new(mount, tree);
        for &index in &mount.portal_sites {
            self.effects.portal_queue.insert(index);
        }
        for &index in &mount.focus_sites {
            self.effects.focus_queue.insert(index as usize);
        }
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

    pub(super) fn direction_changed(&mut self, tree: &UiTree, node: NodeId) {
        let work = &mut self.work;
        let readers = &self.readers.direction;
        self.direction.note_node_changed(tree, node, |site| {
            if let Some(targets) = readers.get(&site) {
                work.extend(targets);
            }
        });
    }

    pub(super) fn theme_changed(&mut self, index: usize) {
        if let Some(targets) = self.readers.theme.get(&index) {
            self.work.extend(targets);
        }
        if let Some(branches) = &mut self.branches {
            let branches = branches.get_mut().unwrap_or_else(PoisonError::into_inner);
            for &branch in branches.readers.theme.get(&index).into_iter().flatten() {
                branches.queue.insert(branch as usize);
            }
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
