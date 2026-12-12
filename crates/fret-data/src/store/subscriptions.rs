//! Binding subscriptions, layout feedback, and structural readers.

use super::*;

new_key_type! { pub(super) struct BindingId; }
pub(super) use Refresh::{Forced, Layout, PlacementCleared, Toggle, Unchanged};
#[derive(Clone, Copy, PartialEq, Eq)]
enum BindingPhase {
    Values,
    Presence,
    LayoutFocus(Option<NodeId>),
}

type BindingInput<E = BindingExpr> = (SmolStr, E, Option<UiValue>);
type Readers = SmallVec<[(BindingId, usize); 2]>;

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct BindingEffect {
    pub(crate) seat_role: Option<SmolStr>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct EffectRead {
    pub name: SmolStr,
    pub expr: BindingExpr,
    pub effect: BindingEffect,
}

data_records! {
    /// Work performed during one call to [`DataStore::flush`].
    [Default, Clone, Copy, PartialEq, Eq] pub struct FlushStats {
        /// Number of computed paths evaluated during the flush.
        pub derived_evaluated: usize,
        /// Number of dirty bindings evaluated during the flush.
        pub bindings_evaluated: usize,
        /// Number of evaluated bindings that patched their target.
        pub bindings_patched: usize,
    }
    // Selector work records match changes relative to the last evaluation or seed.
    [Clone, Copy, PartialEq, Eq] pub(super) enum Refresh { Forced, Toggle, Layout, PlacementCleared, Unchanged, }
    [Default] pub(super) struct NodeSubscriptions {
        pub(super) bindings: SmallVec<[BindingId; 2]>, pub(super) owner: MountToken, pub(super) max_string_bytes: Option<usize>,
    }
    [] pub(super) struct Binding {
        pub(super) node: NodeId, pub(super) prop: SmolStr, pub(super) expr: BindingExpr, pub(super) selector: Option<(PathId, ValueKey)>,
        // Reverse indices in the same order as the expression's static dependencies.
        readers: SmallVec<[usize; 2]>,
        previous: Option<UiValue>, privacy_generation: u64, pub(super) pending: Option<Refresh>, pub(super) owner: MountToken, pub(super) is_presence: bool,
        pub(super) effect: Option<Box<BindingEffect>>,
    }
    [Default] pub(super) struct BindingReaders { pub(super) direct: Readers, pub(super) selectors: FxHashMap<ValueKey, Readers> }
    [] pub(super) struct TreeSubscriptions {
        pub(super) nodes: SparseSecondaryMap<NodeId, NodeSubscriptions>, pub(super) subs: Subscriptions, pub(super) removed: RemovalCursor,
    }
    [Default] pub(super) struct Subscriptions {
        pub(super) paths: FxHashMap<PathId, BindingReaders>, pub(super) bindings: SlotMap<BindingId, Binding>, pub(super) work: FxHashMap<MountToken, Vec<BindingId>>,
        pub(super) selected_before: FxHashMap<PathId, Option<ValueKey>>,
        pub(super) layout: FxHashMap<MountToken, SparseSecondaryMap<NodeId, LayoutSample>>,
        focus_metrics: usize,
        pub(super) focus_requests: FxHashMap<NodeId, crate::patch::FocusRequest>,
    }
    [Default] pub(super) struct LayoutSample {
        settled_revision: u64, feedback_revision: u64, settled: LayoutReading, pub(super) mask: u8,
        delivered: SmallVec<[(SmolStr, u8); 2]>,
    }
    [Clone, Copy, Default] struct LayoutReading {
        layout: [f32; 4], placement: Option<PlacementSample>,
    }
    [Clone, Copy] struct PlacementSample {
        opening: OpeningId, surface: NodeId, available_size: [f32; 2],
    }
}

/// A read binding's interned source or shared compiled expression.
#[derive(Debug, Clone, PartialEq)]
pub enum BindingExpr {
    /// Reads a single path without running expression bytecode.
    Direct(PathId),
    /// Evaluates shared expression bytecode.
    Expr(Arc<Expr>),
}

impl From<PathId> for BindingExpr {
    fn from(path: PathId) -> Self {
        Self::Direct(path)
    }
}

impl From<Expr> for BindingExpr {
    fn from(expr: Expr) -> Self {
        match expr {
            Expr::Direct(path) => Self::Direct(path),
            expr => Self::Expr(Arc::new(expr)),
        }
    }
}

impl From<Arc<Expr>> for BindingExpr {
    fn from(expr: Arc<Expr>) -> Self {
        match expr.as_ref() {
            Expr::Direct(path) => Self::Direct(*path),
            _ => Self::Expr(expr),
        }
    }
}

impl BindingExpr {
    pub(crate) fn source_path(&self) -> Option<PathId> {
        match self {
            Self::Direct(path) => Some(*path),
            Self::Expr(expr) => expr.source_path(),
        }
    }

    accessors! {
        /// Returns the path when the binding consists of a single whole-path read.
        pub fn direct_path(&self) -> Option<PathId> = match self {
            Self::Direct(path) => Some(*path), Self::Expr(expr) => expr.direct_path(),
        };
        /// Iterates over the paths read by the binding.
        pub fn dependencies(&self) -> impl Iterator<Item = PathId> + '_ = {
            let (direct, compiled) = match self {
                Self::Direct(path) => (Some(*path), None),
                Self::Expr(expr) => (None, Some(expr.dependencies())),
            };
            direct.into_iter().chain(compiled.into_iter().flatten())
        };
        pub(crate) fn self_metrics(&self) -> u8 = match self {
            Self::Direct(_) => 0, Self::Expr(expr) => expr.self_metrics(),
        };
        fn selector(&self) -> Option<(PathId, ValueKey)> = match self {
            Self::Direct(_) => None, Self::Expr(expr) => expr.selector(),
        };
    }
}

impl FlushStats {
    pub(crate) fn accumulate(&mut self, follow: Self) {
        self.derived_evaluated += follow.derived_evaluated;
        self.bindings_evaluated += follow.bindings_evaluated;
        self.bindings_patched += follow.bindings_patched;
    }
}

impl TreeSubscriptions {
    accessors! {
        fn new(tree: &UiTree) -> Self = Self { nodes: SparseSecondaryMap::new(), subs: Subscriptions::default(), removed: tree.removal_cursor() };
        pub(super) fn unsubscribe(&mut self, node: NodeId) -> () = {
            if let Some(links) = self.nodes.remove(node) { self.subs.remove_node_bindings(node, links); }
        };
        pub(super) fn prune(&mut self, tree: &UiTree) -> () = {
            match tree.drain_removals(&mut self.removed) {
                Ok(removed) => for node in removed {
                    if let Some(links) = self.nodes.remove(node) { self.subs.remove_node_bindings(node, links); }
                },
                Err(_) => self.nodes.retain(|node, links| {
                    let live = tree.kind(node).is_some();
                    if !live { self.subs.remove_node_bindings(node, mem::take(links)); }
                    live
                }),
            }
        };
    }
}
impl BindingReaders {
    accessors! {
        fn bucket(&mut self, key: Option<ValueKey>) -> &mut Readers = match key {
            Some(key) => self.selectors.entry(key).or_default(), None => &mut self.direct,
        };
    }
}
impl Binding {
    pub(super) fn is_focus_request(&self) -> bool {
        self.effect.is_some()
    }

    fn layout_focus(&self) -> bool {
        self.is_focus_request() && self.expr.self_metrics() != 0
    }

    fn read_effect(
        &mut self,
        state: &StoreState,
        scratch: &mut EvalScratch,
        faults: &mut EvaluationFaultCounts,
        privacy_generation: u64,
        inputs: (usize, NodeMetrics),
    ) -> Option<UiValue> {
        if self.privacy_generation != privacy_generation {
            self.privacy_generation = privacy_generation;
            self.previous = None;
        }
        if self.expr.dependencies().any(|path| state.is_redacted(path)) {
            self.previous = None;
            return None;
        }
        match state.eval_binding(&self.expr, scratch, self.previous.as_ref(), inputs) {
            Ok(value) => Some(value),
            Err(EvalError::Arithmetic(fault)) => {
                faults.record(fault);
                None
            }
            Err(_) => None,
        }
    }

    accessors! {
        fn sources(&self) -> impl Iterator<Item = (PathId, Option<ValueKey>)> + '_ = self.expr.dependencies().map(|path| {
            let key = self.selector.as_ref().filter(|(id, _)| *id == path);
            (path, key.map(|(_, key)| key.clone()))
        });
    }
    pub(super) fn enqueue(
        &mut self,
        id: BindingId,
        work: &mut FxHashMap<MountToken, Vec<BindingId>>,
        refresh: Refresh,
    ) {
        let pending = self.pending.get_or_insert_with(|| {
            work.entry(self.owner).or_default().push(id);
            Unchanged
        });
        *pending = match (*pending, refresh) {
            (Forced, _)
            | (_, Forced)
            | (Layout | PlacementCleared, Toggle)
            | (Toggle, Layout | PlacementCleared) => Forced,
            (Toggle, Toggle) => Unchanged,
            (PlacementCleared, _) | (_, PlacementCleared) => PlacementCleared,
            (Layout, Layout) => Layout,
            (Unchanged, next) | (next, Unchanged) => next,
        };
    }
}
impl LayoutReading {
    fn metrics(self) -> NodeMetrics {
        NodeMetrics {
            layout: self.layout,
            available: self.placement.map(|sample| sample.available_size),
        }
    }

    fn changes(self, previous: Self) -> u8 {
        let mut changed = self.metrics().changes(previous.metrics());
        if let (Some(next), Some(old)) = (self.placement, previous.placement)
            && (next.opening, next.surface) != (old.opening, old.surface)
        {
            changed |= NodeMetrics::PLACEMENT;
        }
        changed
    }

    fn binding_metrics(mut self, tree: &UiTree, node: NodeId) -> NodeMetrics {
        self.placement = self.placement.filter(|sample| {
            tree.layer_surface(node) == Some(sample.surface)
                && tree.opening_id(node) == Some(sample.opening)
        });
        self.metrics()
    }
}
impl LayoutSample {
    fn read(&self, tree: &UiTree, node: NodeId) -> LayoutReading {
        LayoutReading {
            layout: if self.mask & NodeMetrics::LAYOUT != 0 {
                tree.layout_metrics(node)
            } else {
                [0.0; 4]
            },
            placement: if self.mask & NodeMetrics::PLACEMENT != 0 {
                match tree.placement_status(node) {
                    Some(PlacementStatus::Placed(placed)) => {
                        tree.opening_id(node).map(|opening| PlacementSample {
                            opening,
                            surface: placed.surface,
                            available_size: placed.available_size,
                        })
                    }
                    // An unrelated surface can settle while this opening is still pending.
                    Some(PlacementStatus::Pending) => self.settled.placement,
                    Some(PlacementStatus::Hidden | PlacementStatus::Unprojectable) | None => None,
                }
            } else {
                None
            },
        }
    }

    fn unread(&self, binding: &Binding, revision: u64, changed: u8) -> u8 {
        let delivered = if self.feedback_revision == revision {
            self.delivered
                .iter()
                .find(|(prop, _)| *prop == binding.prop)
                .map_or(0, |(_, bits)| *bits)
        } else {
            0
        };
        binding.expr.self_metrics() & changed & !delivered
    }

    fn deliver(&mut self, prop: &SmolStr, bits: u8) {
        if let Some((_, delivered)) = self.delivered.iter_mut().find(|(name, _)| name == prop) {
            *delivered |= bits;
        } else {
            self.delivered.push((prop.clone(), bits));
        }
    }
}
impl Subscriptions {
    pub(super) fn changed_for(
        &mut self,
        path: PathId,
        old: Option<&UiValue>,
        values: ValueSlots<'_>,
        include: impl Fn(MountToken) -> bool,
    ) {
        let Some(readers) = self.paths.get(&path) else {
            return;
        };
        for &(id, _) in &readers.direct {
            if include(self.bindings[id].owner) {
                self.bindings[id].enqueue(id, &mut self.work, Forced);
            }
        }
        if readers.selectors.is_empty() {
            return;
        }
        let before = old.and_then(|value| ValueKey::selector_key(value).ok());
        let after = ValueKey::selector_key(value_at(values, path)).ok();
        if before != after {
            for key in [before, after].into_iter().flatten() {
                for &(id, _) in readers.selectors.get(&key).into_iter().flatten() {
                    if include(self.bindings[id].owner) {
                        self.bindings[id].enqueue(id, &mut self.work, Toggle);
                    }
                }
            }
        }
    }

    accessors! {
        pub(super) fn changed(&mut self, path: PathId, old: Option<&UiValue>) -> () = {
            if let Some(readers) = self.paths.get(&path) {
                for &(id, _) in &readers.direct { self.bindings[id].enqueue(id, &mut self.work, Forced); }
                if !readers.selectors.is_empty() {
                    self.selected_before.entry(path).or_insert_with(|| old.and_then(|value| ValueKey::selector_key(value).ok()));
                }
            }
        };
        fn select(&mut self, path: PathId, before: Option<ValueKey>, value: &UiValue) -> () = {
            let after = ValueKey::selector_key(value).ok();
            if before != after && let Some(readers) = self.paths.get(&path) {
                for key in [before, after].into_iter().flatten() {
                    for &(id, _) in readers.selectors.get(&key).into_iter().flatten() {
                        self.bindings[id].enqueue(id, &mut self.work, Toggle);
                    }
                }
            }
        };
        fn settle_selection(&mut self, values: ValueSlots<'_>) -> () = {
            let mut pending = mem::take(&mut self.selected_before);
            for (path, before) in pending.drain() { self.select(path, before, value_at(values, path)); }
            self.selected_before = pending;
        };
        // Flush before replacing a seed so queued deltas describe changes after that seed.
        fn settle_binding(&mut self, expr: &BindingExpr, values: ValueSlots<'_>) -> () = {
            if let Some((path, _)) = expr.selector() && let Some(before) = self.selected_before.remove(&path) {
                self.select(path, before, value_at(values, path));
            }
        };
        fn seed(&mut self, id: BindingId, seed: Option<UiValue>, privacy_generation: u64) -> () = {
            let binding = &mut self.bindings[id];
            if let Some(value) = seed {
                if let Some(pending) = &mut binding.pending { *pending = Unchanged; }
                binding.previous = Some(value);
                binding.privacy_generation = privacy_generation;
            } else if binding.previous.is_none() { binding.enqueue(id, &mut self.work, Forced); }
        };
        fn insert(&mut self, node: NodeId, owner: MountToken, (prop, expr, seed): BindingInput, values: ValueSlots<'_>, (is_presence, privacy_generation, effect): (bool, u64, Option<BindingEffect>)) -> Option<BindingId> = {
            expr.dependencies().all(|path| values.contains(path)).then_some(())?;
            let id = self.bindings.insert(Binding {
                node,
                prop,
                selector: expr.selector(),
                expr,
                readers: SmallVec::new(),
                previous: None,
                privacy_generation,
                pending: None,
                owner,
                is_presence,
                effect: effect.map(Box::new),
            });
            let binding = &mut self.bindings[id];
            binding.readers = binding
                .sources()
                .enumerate()
                .map(|(back, (path, key))| {
                    let bucket = self.paths.entry(path).or_default().bucket(key);
                    bucket.push((id, back));
                    bucket.len() - 1
                })
                .collect();
            self.seed(id, seed, privacy_generation);
            if self.bindings[id].layout_focus() { self.focus_metrics += 1; }
            Some(id)
        };
    }
    fn track_layout(&mut self, node: NodeId, links: &NodeSubscriptions) {
        let mask = links
            .bindings
            .iter()
            .fold(0, |mask, &id| mask | self.bindings[id].expr.self_metrics());
        if mask != 0 {
            let sample = self
                .layout
                .entry(links.owner)
                .or_default()
                .entry(node)
                .expect("live binding node")
                .or_default();
            if mask & !sample.mask != 0 {
                sample.settled_revision = u64::MAX;
            }
            sample.mask = mask;
        } else {
            self.remove_layout(node, links.owner);
        }
    }

    fn remove_layout(&mut self, node: NodeId, owner: MountToken) {
        if let Some(samples) = self.layout.get_mut(&owner) {
            samples.remove(node);
            if samples.is_empty() {
                self.layout.remove(&owner);
            }
        }
    }

    fn poll_layout(
        &mut self,
        tree: &UiTree,
        nodes: &SparseSecondaryMap<NodeId, NodeSubscriptions>,
        owner: Option<MountToken>,
    ) {
        let settled_revision = tree.settled_layout_revision();
        let feedback_revision = tree.layout_feedback_revision();
        for (mount, samples) in &mut self.layout {
            if owner.is_some_and(|owner| owner != *mount) {
                continue;
            }
            for (node, sample) in samples {
                if sample.settled_revision == settled_revision {
                    continue;
                }
                sample.settled_revision = settled_revision;
                let reading = sample.read(tree, node);
                let changed = reading.changes(sample.settled);
                sample.settled = reading;
                if sample.feedback_revision != feedback_revision {
                    sample.feedback_revision = feedback_revision;
                    sample.delivered.clear();
                }
                if changed != 0 {
                    for &id in &nodes[node].bindings {
                        let binding = &mut self.bindings[id];
                        let unread = sample.unread(binding, feedback_revision, changed);
                        if unread != 0 {
                            if !binding.is_focus_request() {
                                sample.deliver(&binding.prop, unread);
                            }
                            let refresh = if reading.placement.is_none()
                                && unread & NodeMetrics::PLACEMENT != 0
                            {
                                PlacementCleared
                            } else {
                                Layout
                            };
                            binding.enqueue(id, &mut self.work, refresh);
                        }
                    }
                }
            }
        }
    }

    fn remove_node_bindings(&mut self, node: NodeId, links: NodeSubscriptions) {
        self.remove_layout(node, links.owner);
        self.focus_requests.remove(&node);
        for id in links.bindings {
            self.remove_binding(id);
        }
    }
    fn remove_binding(&mut self, id: BindingId) {
        let binding = self.bindings.remove(id).expect("registered binding");
        if binding.layout_focus() {
            self.focus_metrics -= 1;
        }
        if binding.is_focus_request() {
            self.focus_requests.remove(&binding.node);
        }
        for ((path, key), &index) in binding.sources().zip(&binding.readers) {
            let groups = self.paths.get_mut(&path).expect("indexed path");
            let readers = groups.bucket(key.clone());
            readers.swap_remove(index);
            if let Some(&(moved, back)) = readers.get(index) {
                self.bindings[moved].readers[back] = index;
            } else if readers.is_empty()
                && let Some(key) = key
            {
                groups.selectors.remove(&key);
            }
            if groups.direct.is_empty() && groups.selectors.is_empty() {
                self.paths.remove(&path);
                self.selected_before.remove(&path);
            }
        }
    }
}

impl DataStore {
    pub(crate) fn queue_focus_request(
        &mut self,
        tree: &UiTree,
        node: NodeId,
        request: crate::patch::FocusRequest,
    ) {
        self.trees
            .entry(tree.id())
            .or_insert_with(|| TreeSubscriptions::new(tree))
            .subs
            .focus_requests
            .insert(node, request);
    }

    pub(crate) fn cancel_focus_request(&mut self, tree: TreeId, node: NodeId) {
        if let Some(bindings) = self.trees.get_mut(&tree) {
            bindings.subs.focus_requests.remove(&node);
        }
    }

    pub(crate) fn settle_focus_requests(
        &mut self,
        tree: &mut UiTree,
        surface: Option<NodeId>,
    ) -> bool {
        let Some(bindings) = self.trees.get(&tree.id()) else {
            return false;
        };
        if bindings.subs.focus_metrics != 0 {
            self.flush_binding_phase(tree, 0, None, BindingPhase::LayoutFocus(surface));
        }
        let mut ready = SmallVec::<[_; 4]>::new();
        if let Some(bindings) = self.trees.get_mut(&tree.id()) {
            bindings.subs.focus_requests.retain(|_, request| {
                if !request.is_live(tree) {
                    return false;
                }
                if surface.is_none_or(|surface| surface == request.surface.node)
                    && tree.has_settled_surface_layout(request.surface.node)
                {
                    ready.push(*request);
                    false
                } else {
                    true
                }
            });
        }
        crate::patch::settle_focus(tree, ready)
    }

    /// Reports whether a settled layout can refresh a binding on the given surface.
    pub fn has_pending_layout_feedback(&self, tree: &UiTree, surface: NodeId) -> bool {
        self.pending_layout_feedback(tree, surface, false)
    }

    pub(crate) fn pending_layout_feedback(
        &self,
        tree: &UiTree,
        surface: NodeId,
        proved: bool,
    ) -> bool {
        let Some(TreeSubscriptions { nodes, subs, .. }) = self.trees.get(&tree.id()) else {
            return false;
        };
        let settled = tree.settled_layout_revision();
        let revision = tree.layout_feedback_revision();
        subs.layout.iter().any(|(owner, samples)| {
            let containers = self
                .mounts
                .get(owner)
                .map(|mount| &mount.changes.proved_containers);
            if proved && containers.is_none_or(FxHashSet::is_empty) {
                return false;
            }
            samples.iter().any(|(node, sample)| {
                if sample.settled_revision == settled
                    || proved && !containers.is_some_and(|containers| containers.contains(&node))
                {
                    return false;
                }
                let reading = sample.read(tree, node);
                let mut changed = reading.changes(sample.settled);
                if changed & NodeMetrics::LAYOUT != 0 && tree.interaction_root(node) != surface {
                    changed &= !NodeMetrics::LAYOUT;
                }
                if changed & NodeMetrics::PLACEMENT != 0
                    && reading
                        .placement
                        .or(sample.settled.placement)
                        .is_none_or(|placement| placement.surface != surface)
                {
                    changed &= !NodeMetrics::PLACEMENT;
                }
                changed != 0
                    && tree.kind(node).is_some()
                    && nodes[node].bindings.iter().any(|&id| {
                        let binding = &subs.bindings[id];
                        let unread = sample.unread(binding, revision, changed);
                        unread != 0
                            && (binding_can_run(tree, binding, &self.mounts)
                                || unread & NodeMetrics::PLACEMENT != 0
                                    && reading.placement.is_none()
                                    && !binding_exiting(tree, node))
                    })
            })
        })
    }

    pub(crate) fn layout_feedback_bound(&self, tree: &UiTree) -> usize {
        let Some(TreeSubscriptions { nodes, subs, .. }) = self.trees.get(&tree.id()) else {
            return 0;
        };
        subs.layout
            .keys()
            .filter_map(|owner| self.mounts.get(owner))
            .flat_map(|mount| mount.changes.proved_containers.iter())
            .filter_map(|&node| nodes.get(node))
            .map(|node| {
                node.bindings
                    .iter()
                    .map(|&id| subs.bindings[id].expr.self_metrics().count_ones() as usize)
                    .sum::<usize>()
            })
            .sum()
    }

    accessors! {
        pub(crate) fn layout_sample(&self, tree: &UiTree, node: NodeId) -> NodeMetrics = {
            self.trees.get(&tree.id()).and_then(|subscriptions| {
                let owner = subscriptions.nodes.get(node)?.owner;
                let sample = subscriptions.subs.layout.get(&owner)?.get(node)?;
                Some(sample.settled.binding_metrics(tree, node))
            }).unwrap_or_default()
        };
        pub(crate) fn last_good_binding(&self, (tree, node, name): (TreeId, NodeId, &str), expr: &BindingExpr) -> Option<&UiValue> = {
            if expr.dependencies().any(|path| self.is_diagnostic_redacted(path)) { return None; }
            let tree = self.trees.get(&tree)?;
            tree.nodes.get(node)?.bindings.iter().find_map(|&id| {
                let binding = &tree.subs.bindings[id];
                (binding.prop == name && binding.expr == *expr && binding.privacy_generation == self.privacy_generation)
                    .then_some(binding.previous.as_ref()).flatten()
            })
        };
        /// Removes all reverse edges for the node in time proportional to its subscriptions.
        pub fn unsubscribe_node(&mut self, tree: TreeId, node: NodeId) -> () = {
            if let Some(bindings) = self.trees.get_mut(&tree) {
                bindings.unsubscribe(node);
                if bindings.nodes.is_empty() { self.trees.remove(&tree); }
            }
        };
        pub(crate) fn watch(&mut self, token: MountToken, next: FxHashSet<PathId>) -> () = {
            let Some(mount) = self.mounts.get_mut(&token) else { return; };
            replace_watches(&mut self.watches, token, &mut mount.watched, next);
        };
        pub(crate) fn watch_rows(&mut self, token: MountToken, next: RowWatches) -> () = {
            let Some(mount) = self.mounts.get_mut(&token) else { return; };
            for &path in mount.watched_rows.keys().filter(|path| !next.contains_key(path)) {
                if let Some(owners) = self.row_watches.get_mut(&path) {
                    owners.remove(&token);
                    if owners.is_empty() {
                        self.row_watches.remove(&path);
                    }
                }
            }
            for (&path, fields) in &next {
                if mount.watched_rows.get(&path) != Some(fields) {
                    self.row_watches.entry(path).or_default().insert(token, fields.clone());
                }
            }
            mount.watched_rows = next;
        };
        pub(super) fn notify(&mut self, path: PathId, old: Option<&UiValue>, rows_changed: bool) -> () = {
            if let Some(publication) = &mut self.publication {
                let (tree, owner) = (publication.tree, publication.owner);
                publication.notifications.entry(path)
                    .and_modify(|(_, changed)| *changed |= rows_changed)
                    .or_insert_with(|| (old.cloned().unwrap_or(Null), rows_changed));
                if let Some(readers) = self.trees.get_mut(&tree) {
                    let values = self.state.value_slots();
                    readers.subs.changed_for(path, old, values, |token| token == owner);
                }
                self.notify_watches(path, rows_changed, |token| token == owner);
                return;
            }
            self.trees.retain(|_, tree| {
                let live = tree.removed.is_live();
                if live { tree.subs.changed(path, old); }
                live
            });
            self.notify_watches(path, rows_changed, |_| true);
        };
        pub(super) fn notify_watches(&mut self, path: PathId, rows_changed: bool, include: impl Fn(MountToken) -> bool) -> () = {
            let ordinary = self.watches.get(&path);
            let rows = self.row_watches.get(&path).filter(|_| rows_changed);
            for token in ordinary.into_iter().flatten().chain(rows.into_iter().flat_map(|owners| owners.keys())) {
                if include(*token) && let Some(mount) = self.mounts.get_mut(token) { mount.changes.structural_dirty = true; }
            }
        };
        /// Replaces the node's bindings. A pre-applied value supersedes queued work for that property.
        pub fn replace_bindings<E: Into<BindingExpr>>(&mut self, tree: &UiTree, node: NodeId, bindings: impl IntoIterator<Item = BindingInput<E>>) -> () = {
            self.reap_dropped_mounts();
            self.replace_owned_bindings(tree, node, bindings, None, false);
        };
        pub(crate) fn flush_bindings(&mut self, tree: &mut UiTree, derived_evaluated: usize, owner: Option<MountToken>) -> (FlushStats, bool) = {
            self.flush_binding_phase(tree, derived_evaluated, owner, BindingPhase::Values)
        };
        pub(crate) fn flush_presence_bindings(&mut self, tree: &mut UiTree, owner: MountToken) -> FlushStats = {
            self.flush_binding_phase(tree, 0, Some(owner), BindingPhase::Presence).0
        };
        fn flush_binding_phase(&mut self, tree: &mut UiTree, derived_evaluated: usize, owner: Option<MountToken>, phase: BindingPhase) -> (FlushStats, bool) = {
            let presence_only = phase == BindingPhase::Presence;
            let mut stats = FlushStats { derived_evaluated, ..FlushStats::default() };
            let closing = self.batch.as_ref().map_or(&[][..], |batch| &batch.closing_layers);
            let Some(bindings) = self.trees.get_mut(&tree.id()) else { return (stats, false) };
            bindings.prune(tree);
            if bindings.nodes.is_empty() {
                if bindings.subs.focus_requests.is_empty() { self.trees.remove(&tree.id()); }
                return (stats, false);
            }
            let TreeSubscriptions { nodes, subs, .. } = bindings;
            subs.settle_selection(self.state.value_slots());
            subs.poll_layout(tree, nodes, owner);
            if phase == BindingPhase::Values {
                let finished: SmallVec<[_; 8]> = tree.drain_finished_text_edits(|id| owner.is_none_or(|m| nodes.get(*id).is_some_and(|links| links.owner == m))).collect();
                for &id in finished
                .into_iter()
                .filter_map(|node| nodes.get(node))
                .flat_map(|links| &links.bindings)
                {
                    let binding = &mut subs.bindings[id];
                    match (binding.prop.as_str(), binding.pending, &binding.previous) {
                        ("value", None | Some(Unchanged), Some(value)) if !in_closing_layer(tree, binding.node, closing) && binding_can_run(tree, binding, &self.mounts) => {
                            let patched = tree.node_mut(binding.node).is_ok_and(|mut node| node.apply_property("value", value));
                            stats.bindings_patched += usize::from(patched);
                        }
                        ("value", ..) => binding.enqueue(id, &mut subs.work, Forced),
                        _ => {}
                    }
                }
            }
            let mut promoted = SmallVec::<[_; 2]>::new();
            let mut revealed = false;
            let mut apply = |work: &mut Vec<BindingId>| {
                work.retain(|&id| {
                    let Some(binding) = subs.bindings.get_mut(id) else { return false };
                    if presence_only != binding.is_presence { return true; }
                    match phase {
                        BindingPhase::LayoutFocus(surface) => {
                            if !binding.layout_focus() { return true; }
                            let root = tree.interaction_root(binding.node);
                            if surface.is_some_and(|surface| surface != root)
                                || !tree.has_settled_surface_layout(root) { return true; }
                        }
                        _ if binding.layout_focus() => return true,
                        _ => {}
                    }
                    if matches!(binding.pending, None | Some(Unchanged)) {
                        binding.pending = None;
                        return false;
                    }
                    if in_closing_layer(tree, binding.node, closing)
                        || !binding_can_run(tree, binding, &self.mounts)
                            && !(binding.pending == Some(PlacementCleared)
                                && !binding_exiting(tree, binding.node)
                                && matches!(tree.placement_status(binding.node), None | Some(PlacementStatus::Hidden | PlacementStatus::Unprojectable)))
                    {
                        return true;
                    }
                    let layout_feedback = matches!(binding.pending.take(), Some(Layout | PlacementCleared));
                    stats.bindings_evaluated += 1;
                    let links = nodes.get(binding.node);
                    let max_bytes = links.and_then(|node| node.max_string_bytes).unwrap_or(usize::MAX);
                    let metrics = if binding.expr.self_metrics() != 0 {
                        subs.layout.get(&binding.owner).and_then(|samples| samples.get(binding.node))
                            .map_or_else(NodeMetrics::default, |sample| sample.settled.binding_metrics(tree, binding.node))
                    } else { NodeMetrics::default() };
                    if let Some(BindingEffect { seat_role }) = binding.effect.as_deref() {
                        let seat = self.mounts.get(&binding.owner)
                            .and_then(|mount| mount.effect_seat(tree, seat_role.as_deref()));
                        if let Some(value) = binding.read_effect(
                            &self.state, &mut self.scratch, &mut self.evaluation_faults,
                            self.privacy_generation, (max_bytes, metrics),
                        ) {
                            if crate::motion::impulse_fired(binding.previous.as_ref(), Some(&value))
                                && let Some(seat) = seat
                                && let Some(request) = crate::patch::FocusRequest::capture(tree, binding.node, seat)
                            {
                                subs.focus_requests.insert(binding.node, request);
                            }
                            binding.previous = Some(value);
                        } else if binding.expr.dependencies().any(|path| self.state.is_redacted(path)) {
                            subs.focus_requests.remove(&binding.node);
                        }
                        return false;
                    }
                    let previous = (binding.privacy_generation == self.privacy_generation)
                        .then_some(binding.previous.as_ref()).flatten();
                    let mut value = match self.state.eval_binding(&binding.expr, &mut self.scratch, previous, (max_bytes, metrics)) {
                        Ok(value) => value,
                        Err(EvalError::Arithmetic(fault)) if !presence_only => {
                            if binding.expr.dependencies().all(|path| !self.state.is_redacted(path)) {
                                self.evaluation_faults.record(fault);
                            }
                            if previous.is_none() && let Some(mount) = self.mounts.get_mut(&binding.owner) {
                                mount.changes.queue_configuration_from(binding.node, layout_feedback);
                            }
                            return false;
                        }
                        Err(_) => return false,
                    };
                    binding.privacy_generation = self.privacy_generation;
                    if binding.prop.starts_with("@fact:") {
                        if binding.previous.as_ref().is_none_or(|previous| !values_equal(previous, &value)) {
                            if let Some(mount) = self.mounts.get_mut(&binding.owner) {
                                mount.changes.queue_configuration_from(binding.node, layout_feedback);
                            }
                            binding.previous = Some(value);
                        }
                        return false;
                    }
                    let mount = self.mounts.get_mut(&binding.owner);
                    if binding.prop == "material"
                        && let Some(layout) = mount.as_ref().and_then(|m| m.changes.material_layout(binding.node))
                    {
                        let lease = resolve_material(
                            &self.materials, &self.material_sources, &self.state, &value,
                            binding.expr.source_path(), layout,
                        ).unwrap_or_default();
                        if lease.is_none() { value = I64(0); }
                        let _ = tree.set_material_paint_lease(binding.node, lease);
                    }
                    let introduces_material = binding.prop == "material"
                        && !matches!(tree.kind(binding.node), Some(NodeKind::Custom { .. }));
                    if mount.is_some()
                        && !valid_compositing_binding(
                            &binding.prop,
                            &value,
                            binding.prop == "id" && matches!(tree.kind(binding.node), Some(NodeKind::RenderSlot { .. })),
                        )
                    {
                        return false;
                    }
                    let was_hidden = matches!(binding.prop.as_str(), "display" | "aria-hidden")
                        && !tree.eligibility(binding.node).is_painted();
                    let patch = |tree: &mut UiTree| crate::asset::patch_texture_resource_binding(tree, binding.node, &binding.prop, &value)
                        .or_else(|| mount.as_deref().and_then(|mount| mount.changes.patch_style_binding(tree, binding.node, &binding.prop, &value)))
                        .unwrap_or_else(|| tree.node_mut(binding.node).is_ok_and(|mut node| node.apply_property(&binding.prop, &value)));
                    let patched = if layout_feedback { tree.with_layout_feedback(patch) } else { patch(tree) };
                    stats.bindings_patched += usize::from(patched);
                    // A reader earlier in the work queue may have parked before its branch opened.
                    revealed |= was_hidden && patched && tree.eligibility(binding.node).is_painted();
                    if patched && introduces_material { promoted.push((binding.node, binding.owner)); }
                    if binding.previous.as_ref().is_none_or(|previous| !values_equal(previous, &value)) {
                        if let Some(mount) = mount {
                            mount.changes.update_binding(binding.node, &binding.prop, &value, layout_feedback);
                        }
                        binding.previous = Some(value);
                    }
                    false
                });
            };
            if let Some(owner) = owner {
                subs.work.get_mut(&owner).into_iter().for_each(apply);
            } else { subs.work.values_mut().for_each(&mut apply); }
            // A vertex count may have settled before its node acquired a custom material.
            for (node, owner) in promoted {
                let count = nodes.get(node).into_iter().flat_map(|links| &links.bindings)
                    .map(|&id| &subs.bindings[id]).find(|binding| binding.prop == "vertex-count")
                    .and_then(|binding| binding.previous.as_ref())
                    .or_else(|| self.mounts.get(&owner)?.changes.prop(node, "vertex-count"));
                if let Some(count) = count {
                    stats.bindings_patched += usize::from(tree.node_mut(node).is_ok_and(|mut node| node.apply_property("vertex-count", count)));
                }
            }
            (stats, revealed)
        };
    }
}

impl DataStore {
    /// Reads only queued presence and part bindings before publication begins.
    fn pending_mount_bindings(
        &self,
        tree: &UiTree,
        owner: MountToken,
        include_layout: bool,
    ) -> SmallVec<[BindingId; 16]> {
        let Some(TreeSubscriptions { nodes, subs, .. }) = self.trees.get(&tree.id()) else {
            return SmallVec::new();
        };
        let mut work = SmallVec::<[BindingId; 16]>::new();
        work.extend(
            subs.work
                .get(&owner)
                .into_iter()
                .flatten()
                .copied()
                .filter(|&id| {
                    subs.bindings
                        .get(id)
                        .is_some_and(|binding| !matches!(binding.pending, None | Some(Unchanged)))
                }),
        );
        let values = self.state.value_slots();
        let mut select = |path, before| {
            let Some(readers) = subs
                .paths
                .get(&path)
                .filter(|readers| !readers.selectors.is_empty())
            else {
                return;
            };
            let after = ValueKey::selector_key(value_at(values, path)).ok();
            if before != after {
                work.extend([before, after].into_iter().flatten().flat_map(|key| {
                    readers
                        .selectors
                        .get(&key)
                        .into_iter()
                        .flatten()
                        .map(|&(id, _)| id)
                }));
            }
        };
        for (&path, before) in &subs.selected_before {
            select(path, before.clone());
        }
        if let Some(batch) = &self.batch {
            for (&path, (old, _)) in &batch.notifications {
                select(path, ValueKey::selector_key(old).ok());
            }
        }
        if let Some(journal) = &self.journal {
            for (&path, (old_state, old)) in &journal.touched {
                if self.state.value_equals(path, &old.value)
                    && self.slot(path).is_none_or(|slot| {
                        slot.revision == old_state.revision && slot.fault == old_state.fault
                    })
                {
                    continue;
                }
                select(path, ValueKey::selector_key(&old.value).ok());
            }
            for &path in journal.touched.keys() {
                if let Some(readers) = subs.paths.get(&path) {
                    work.extend(readers.direct.iter().map(|&(id, _)| id));
                }
            }
        }
        if let Some(batch) = &self.batch {
            for path in batch.notifications.keys() {
                if let Some(readers) = subs.paths.get(path) {
                    work.extend(readers.direct.iter().map(|&(id, _)| id));
                }
            }
        }
        if include_layout {
            let samples = subs.layout.get(&owner);
            for (node, sample) in samples.into_iter().flatten() {
                if sample.settled_revision == tree.settled_layout_revision() {
                    continue;
                }
                let changed = sample.read(tree, node).changes(sample.settled);
                work.extend(nodes[node].bindings.iter().copied().filter(|&id| {
                    sample.unread(&subs.bindings[id], tree.layout_feedback_revision(), changed) != 0
                }));
            }
        }
        work.sort_unstable();
        work.dedup();
        work
    }

    pub(crate) fn pending_binding_nodes(
        &self,
        tree: &UiTree,
        owner: MountToken,
        mut include: impl FnMut(NodeId, &str) -> bool,
    ) -> SmallVec<[NodeId; 16]> {
        let mut nodes = SmallVec::new();
        if let Some(registry) = self.trees.get(&tree.id()) {
            for id in self.pending_mount_bindings(tree, owner, false) {
                if let Some(binding) = registry.subs.bindings.get(id)
                    && binding.owner == owner
                    && binding_can_run(tree, binding, &self.mounts)
                    && include(binding.node, &binding.prop)
                {
                    nodes.push(binding.node);
                }
            }
            nodes.sort_unstable();
            nodes.dedup();
        }
        nodes
    }

    pub(crate) fn preflight_presence(
        &mut self,
        tree: &UiTree,
        owner: MountToken,
        structural: bool,
        closing: &mut SmallVec<[NodeId; 4]>,
    ) -> Checked<(FxHashMap<NodeId, Option<SmolStr>>, bool)> {
        let mut parts = FxHashMap::default();
        let Some(TreeSubscriptions { nodes, subs, .. }) = self.trees.get(&tree.id()) else {
            return Ok((parts, false));
        };
        let work = self.pending_mount_bindings(tree, owner, true);
        let samples = subs.layout.get(&owner);
        let evaluate = |binding: &Binding, scratch: &mut EvalScratch| {
            let max_bytes = nodes
                .get(binding.node)
                .and_then(|node| node.max_string_bytes)
                .unwrap_or(usize::MAX);
            let metrics = samples
                .and_then(|samples| samples.get(binding.node))
                .map_or_else(NodeMetrics::default, |sample| {
                    sample
                        .read(tree, binding.node)
                        .binding_metrics(tree, binding.node)
                });
            self.state
                .eval_binding(
                    &binding.expr,
                    scratch,
                    binding.previous.as_ref(),
                    (max_bytes, metrics),
                )
                .map_err(|error| eval_issue(error, max_bytes, SourceSpan::default()))
        };
        let eligible = |binding: &Binding| {
            binding.owner == owner && binding_can_run(tree, binding, &self.mounts)
        };
        let mut has_presence = false;
        let mut reversing = false;
        let changes = self.mounts.get(&owner).map(|mount| &mount.changes);
        for &id in &work {
            let Some(binding) = subs.bindings.get(id).filter(|binding| eligible(binding)) else {
                continue;
            };
            if !binding.is_presence {
                if changes.and_then(|changes| changes.presence_default_property(binding.node))
                    == Some(binding.prop.as_str())
                    && evaluate(binding, &mut self.scratch)?.as_bool().is_none()
                {
                    return Err(crate::blueprint::invalid(
                        SourceSpan::default(),
                        "presence default requires a non-null boolean",
                    )
                    .into());
                }
                continue;
            }
            has_presence = true;
            match evaluate(binding, &mut self.scratch)? {
                Bool(false) => closing.push(binding.node),
                Bool(true) => {
                    reversing |= tree
                        .pseudo_state(binding.node)
                        .contains(fret_core::PseudoState::EXITING)
                }
                _ => {
                    return Err(crate::blueprint::invalid(
                        SourceSpan::default(),
                        "presence port requires a non-null boolean",
                    )
                    .into());
                }
            }
        }
        if !structural {
            for id in work {
                let Some(binding) = subs
                    .bindings
                    .get(id)
                    .filter(|binding| !binding.is_presence && eligible(binding))
                else {
                    continue;
                };
                if !has_presence && binding.prop != "part" {
                    continue;
                }
                if closing.iter().any(|&root| {
                    std::iter::successors(Some(binding.node), |&node| tree.parent(node))
                        .any(|node| node == root)
                }) {
                    continue;
                }
                let value = match evaluate(binding, &mut self.scratch) {
                    Err(issue)
                        if matches!(issue.kind, crate::ValidationKind::Arithmetic(_))
                            && binding.prop != "part"
                            && !binding.prop.starts_with("@fact:") =>
                    {
                        continue;
                    }
                    result => result?,
                };
                if binding.prop == "part" {
                    parts.insert(binding.node, value.as_str().map(SmolStr::new));
                }
            }
        }
        Ok((parts, reversing))
    }

    pub(crate) fn has_staged_structural_changes(&self, owner: MountToken) -> bool {
        let watched = |path| self.mount_watches_path(owner, path);
        self.staged_paths_since(0).any(watched)
            || self.journal.as_ref().is_some_and(|journal| {
                journal.touched.iter().any(|(&path, (before, old))| {
                    watched(path)
                        && (!self.state.value_equals(path, &old.value)
                            || self
                                .slot(path)
                                .is_some_and(|slot| slot.fault != before.fault))
                })
            })
    }

    pub(crate) fn check_affected_mounts<'tree>(
        &self,
        tree: impl Fn(TreeId) -> Option<&'tree UiTree>,
        includes: impl Fn(MountToken) -> bool,
    ) -> Checked<()> {
        let missing = |owner: MountToken| {
            !includes(owner)
                && self.mounts.get(&owner).is_some_and(|mount| {
                    tree(mount.tree).is_none_or(|tree| tree.kind(mount.root).is_some())
                })
        };
        let affected = self.staged_paths_since(0).find_map(|path| {
            self.watches
                .get(&path)
                .into_iter()
                .flatten()
                .chain(
                    self.row_watches
                        .get(&path)
                        .into_iter()
                        .flat_map(|owners| owners.keys()),
                )
                .copied()
                .find(|&owner| missing(owner))
                .or_else(|| {
                    self.trees.values().find_map(|partition| {
                        if !partition.removed.is_live() {
                            return None;
                        }
                        let subs = &partition.subs;
                        let readers = subs.paths.get(&path)?;
                        readers
                            .direct
                            .iter()
                            .chain(readers.selectors.values().flatten())
                            .map(|&(id, _)| &subs.bindings[id])
                            .find_map(|binding| {
                                let owner = binding.owner;
                                (missing(owner)
                                    && !self.mounts[&owner].pooled
                                    && (binding.is_presence
                                        || binding.prop == "part"
                                        || self.mounts[&owner]
                                            .changes
                                            .presence_default_property(binding.node)
                                            == Some(binding.prop.as_str())))
                                .then_some(owner)
                            })
                    })
                })
        });
        if let Some(owner) = affected {
            let namespace = &self.mounts[&owner].namespace;
            return Err(crate::blueprint::invalid(
                SourceSpan::default(),
                format!(
                    "affected mount `{}` must participate in publication",
                    namespace.0
                ),
            )
            .into());
        }
        Ok(())
    }

    pub(crate) fn mount_reads_for_admission(
        &self,
        tree: TreeId,
        owner: MountToken,
        path: PathId,
    ) -> bool {
        self.mount_watches_path(owner, path)
            || self
                .trees
                .get(&tree)
                .and_then(|tree| {
                    tree.subs
                        .paths
                        .get(&path)
                        .map(|readers| (&tree.subs, readers))
                })
                .is_some_and(|(subs, readers)| {
                    readers
                        .direct
                        .iter()
                        .chain(readers.selectors.values().flatten())
                        .any(|&(id, _)| subs.bindings[id].owner == owner)
                })
    }

    fn mount_watches_path(&self, owner: MountToken, path: PathId) -> bool {
        self.watches
            .get(&path)
            .is_some_and(|owners| owners.contains(&owner))
            || self
                .row_watches
                .get(&path)
                .is_some_and(|owners| owners.contains_key(&owner))
    }

    pub(crate) fn replace_owned_bindings<E: Into<BindingExpr>>(
        &mut self,
        tree: &UiTree,
        node: NodeId,
        bindings: impl IntoIterator<Item = BindingInput<E>>,
        owner: Option<(MountToken, Option<usize>)>,
        frozen: bool,
    ) {
        self.replace_node_bindings(
            tree,
            node,
            bindings
                .into_iter()
                .map(|(prop, expr, seed)| (prop, expr, seed, None)),
            owner,
            (false, frozen, false),
        );
    }

    pub(crate) fn replace_effect_bindings(
        &mut self,
        tree: &UiTree,
        node: NodeId,
        inputs: impl IntoIterator<Item = EffectRead>,
        owner: (MountToken, Option<usize>),
        rebase: bool,
    ) {
        self.replace_node_bindings(
            tree,
            node,
            inputs
                .into_iter()
                .map(|read| (read.name, read.expr, None, Some(read.effect))),
            Some(owner),
            (true, false, rebase),
        );
    }

    /// Schedules fresh focus observations for a recycled node.
    pub(crate) fn rebase_effect_bindings(&mut self, tree: TreeId, node: NodeId) {
        let Some(TreeSubscriptions { nodes, subs, .. }) = self.trees.get_mut(&tree) else {
            return;
        };
        subs.focus_requests.remove(&node);
        let Some(links) = nodes.get(node) else {
            return;
        };
        for &id in &links.bindings {
            let binding = &mut subs.bindings[id];
            if binding.effect.is_some() {
                binding.previous = None;
                binding.enqueue(id, &mut subs.work, Forced);
            }
        }
    }

    fn replace_node_bindings<E: Into<BindingExpr>>(
        &mut self,
        tree: &UiTree,
        node: NodeId,
        bindings: impl IntoIterator<Item = (SmolStr, E, Option<UiValue>, Option<BindingEffect>)>,
        owner: Option<(MountToken, Option<usize>)>,
        (effects, frozen, rebase): (bool, bool, bool),
    ) {
        if tree.kind(node).is_none() {
            return;
        }
        let mut incoming = SmallVec::<[_; 2]>::from_iter(bindings.into_iter().enumerate());
        if effects
            && incoming.is_empty()
            && self.trees.get(&tree.id()).is_none_or(|tree| {
                tree.nodes.get(node).is_none_or(|links| {
                    links
                        .bindings
                        .iter()
                        .all(|&id| tree.subs.bindings[id].effect.is_none())
                })
            })
        {
            return;
        }
        if incoming.is_empty()
            && owner.is_none_or(|(_, limit)| limit.is_none())
            && self
                .trees
                .get(&tree.id())
                .and_then(|tree| tree.nodes.get(node))
                .is_none_or(|node| node.max_string_bytes.is_none() && node.bindings.is_empty())
        {
            self.unsubscribe_node(tree.id(), node);
            return;
        }
        incoming.sort_unstable_by(|(left_order, (left, ..)), (right_order, (right, ..))| {
            left.cmp(right).then_with(|| right_order.cmp(left_order))
        });
        incoming.dedup_by(|(_, (left, ..)), (_, (right, ..))| left == right);
        let presence =
            owner.and_then(|(token, _)| self.mount_changes(token)?.presence_property(node));
        let values = self.state.value_slots();
        let subscriptions = self
            .trees
            .entry(tree.id())
            .or_insert_with(|| TreeSubscriptions::new(tree));
        subscriptions.prune(tree);
        let TreeSubscriptions { nodes, subs, .. } = subscriptions;
        let Some(entry) = nodes.entry(node) else {
            return;
        };
        let links = entry.or_default();
        if let Some((mount, limit)) = owner {
            if links.owner != mount {
                subs.remove_layout(node, links.owner);
            }
            links.owner = mount;
            links.max_string_bytes = limit;
        }
        links.bindings.sort_unstable_by(|&left, &right| {
            subs.bindings[left].prop.cmp(&subs.bindings[right].prop)
        });
        let mut replaced = SmallVec::<[_; 2]>::new();
        links.bindings.retain(|&mut id| {
            if subs.bindings[id].effect.is_some() == effects {
                replaced.push(id);
                false
            } else {
                true
            }
        });
        if rebase {
            subs.focus_requests.remove(&node);
        }
        let mut previous = replaced.into_iter().peekable();
        for (_, (property, expr, seed, effect)) in incoming {
            let expr = expr.into();
            let is_presence = presence == Some(property.as_str());
            subs.settle_binding(&expr, values);
            while previous
                .peek()
                .is_some_and(|&id| subs.bindings[id].prop < property)
            {
                subs.remove_binding(previous.next().expect("peeked binding"));
            }
            let old = previous.next_if(|&id| subs.bindings[id].prop == property);
            let retained = old.filter(|&id| {
                let binding = &subs.bindings[id];
                binding.owner == links.owner
                    && binding.expr == expr
                    && binding.is_presence == is_presence
                    && binding.effect.as_deref() == effect.as_ref()
            });
            let id = if let Some(id) = retained {
                if rebase {
                    subs.bindings[id].previous = None;
                }
                if !effects || rebase {
                    subs.seed(id, seed, self.privacy_generation);
                }
                Some(id)
            } else {
                if let Some(id) = old {
                    subs.remove_binding(id);
                }
                subs.insert(
                    node,
                    links.owner,
                    (property, expr, seed),
                    values,
                    (is_presence, self.privacy_generation, effect),
                )
            };
            if let Some(id) = id {
                links.bindings.push(id);
                if frozen && !subs.bindings[id].is_presence {
                    subs.bindings[id].enqueue(id, &mut subs.work, Forced);
                }
            }
        }
        for id in previous {
            subs.remove_binding(id);
        }
        subs.track_layout(node, links);
        if links.bindings.is_empty() && links.max_string_bytes.is_none() {
            self.unsubscribe_node(tree.id(), node);
        }
    }
}

pub(crate) fn in_closing_layer(tree: &UiTree, node: NodeId, closing: &[NodeId]) -> bool {
    !closing.is_empty()
        && successors(Some(node), |&node| tree.parent(node)).any(|node| closing.contains(&node))
}

pub(super) fn binding_can_run(
    tree: &UiTree,
    binding: &Binding,
    mounts: &FxHashMap<MountToken, MountRuntime>,
) -> bool {
    let prop = binding.prop.as_str();
    let changes = mounts.get(&binding.owner).map(|mount| &mount.changes);
    // These bindings can change the visibility or controller eligibility of their node.
    let reveals_self = matches!(
        prop,
        "display"
            | "aria-hidden"
            | "layer"
            | "part"
            | "disabled"
            | "read-only"
            | "checked"
            | "selected"
            | "aria-invalid"
            | "aria-expanded"
    ) || binding.is_presence;
    let mut current = Some(binding.node);
    while let Some(node) = current {
        let at_target = node == binding.node;
        let surface = tree.layer_surface(node);
        if changes.is_some_and(|changes| changes.suspends_bindings(node))
            || !(crate::schema::is_identity_property(prop)
                || tree.eligibility(node).is_painted()
                || at_target && reveals_self
                || changes.is_some_and(|changes| changes.keeps_bindings(node)))
            || binding_exiting(tree, node) && !(at_target && binding.is_presence)
        {
            return false;
        }
        let parent = tree.parent(node);
        current = if let Some(surface) = surface {
            if successors(parent, |&id| tree.parent(id))
                .take_while(|&id| id != surface)
                .any(|id| {
                    binding_exiting(tree, id)
                        || changes.is_some_and(|changes| changes.suspends_bindings(id))
                })
            {
                return false;
            }
            Some(surface)
        } else {
            parent
        };
    }
    true
}

fn binding_exiting(tree: &UiTree, node: NodeId) -> bool {
    tree.pseudo_state(node).contains(PseudoState::EXITING)
}

fn replace_watches(
    watches: &mut FxHashMap<PathId, FxHashSet<MountToken>>,
    token: MountToken,
    previous: &mut FxHashSet<PathId>,
    next: FxHashSet<PathId>,
) {
    for path in previous.difference(&next) {
        if let Some(readers) = watches.get_mut(path) {
            readers.remove(&token);
            if readers.is_empty() {
                watches.remove(path);
            }
        }
    }
    for &path in next.difference(previous) {
        watches.entry(path).or_default().insert(token);
    }
    *previous = next;
}
