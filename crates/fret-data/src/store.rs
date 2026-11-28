//! Fine-grained reactive [`DataStore`] (`ADR-0002`).

use crate::expr::{CompiledExpr, EvalScratch};
use crate::i18n::Localizer;
use crate::patch::MountChanges;
use crate::value::PathOrigin::{Host, Local, Token};
use crate::value::{
    INPUT_DEVICE_PATH, PathId, PathInterner, PathKey, PathOrigin, REDUCED_MOTION_PATH, UiValue,
    UiValueCodec, ValueKey, is_system_token, token_path,
};
use fret_core::{ActionInterner, EditPhase, NodeId, UiAction, UiTree, layout::Direction};
use rustc_hash::FxHashMap;
use slotmap::{SecondaryMap, SlotMap, new_key_type};
use smallvec::SmallVec;
use smol_str::SmolStr;
use std::{
    cell::RefCell,
    cmp::Reverse,
    collections::BinaryHeap,
    fmt,
    rc::{Rc, Weak},
    sync::Arc,
};
use thiserror::Error;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum StoreError {
    #[error("invalid computed path {0:?}")]
    InvalidPath(PathId),
    #[error("computed paths contain a dependency cycle")]
    Cycle,
}
/// Work performed during one call to [`DataStore::flush`].
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct FlushStats {
    pub derived_evaluated: usize,
    pub bindings_evaluated: usize,
    pub bindings_patched: usize,
}
#[derive(Clone, Default)]
struct PathState {
    expr: Option<Arc<CompiledExpr>>,
    dependents: SmallVec<[PathId; 2]>,
    revision: u64,
    rank: u32,
    origin: PathOrigin,
    initialized: bool,
    queued: bool,
}
#[derive(Clone)]
struct StoreState {
    interner: PathInterner,
    actions: ActionInterner,
    values: Vec<UiValue>,
    paths: Vec<PathState>,
    derived_work: BinaryHeap<Reverse<(u32, PathId)>>,
    localizer: Option<Rc<dyn Localizer>>,
    locale_revision: Option<Option<u64>>, // Outer None forces a refresh after replacement.
    change_revision: u64,
}
impl Default for StoreState {
    fn default() -> Self {
        Self {
            interner: PathInterner::default(),
            actions: ActionInterner::default(),
            values: vec![UiValue::I64(0)],
            paths: vec![PathState {
                origin: Token,
                initialized: true,
                ..PathState::default()
            }],
            derived_work: BinaryHeap::new(),
            localizer: None,
            locale_revision: Some(None),
            change_revision: 0,
        }
    }
}
impl StoreState {
    fn evaluate(
        &self,
        expr: &CompiledExpr,
        scratch: &mut EvalScratch,
        previous: Option<&UiValue>,
    ) -> UiValue {
        expr.evaluate(&self.values, self.localizer.as_deref(), scratch, previous)
    }
}

new_key_type! { struct BindingId; }
type PathLinks = SmallVec<[(PathId, usize); 2]>;
type BindingWork = Vec<(BindingId, Option<bool>)>;
#[derive(Default)]
struct Readers<K> {
    ids: SmallVec<[K; 2]>,
    back: SmallVec<[usize; 2]>,
}
impl<K: Copy> Readers<K> {
    fn link(&mut self, id: K, path: PathId, links: &mut PathLinks) {
        self.back.push(links.len());
        links.push((path, self.ids.len()));
        self.ids.push(id);
    }
    fn unlink(&mut self, index: usize) -> Option<(K, usize)> {
        self.ids.swap_remove(index);
        self.back.swap_remove(index);
        self.ids.get(index).map(|&moved| (moved, self.back[index]))
    }
}
#[derive(Default)]
struct PathReaders {
    manual: Readers<NodeId>,
    direct: Readers<BindingId>,
    selectors: FxHashMap<ValueKey, Readers<BindingId>>,
}
impl PathReaders {
    fn is_empty(&self) -> bool {
        self.manual.ids.is_empty() && self.direct.ids.is_empty() && self.selectors.is_empty()
    }
}
#[derive(Default)]
struct NodeSubscriptions {
    bindings: SmallVec<[BindingId; 2]>,
    observed: PathLinks,
    mount: Weak<RefCell<MountChanges>>,
}
struct Binding {
    node: NodeId,
    prop: SmolStr,
    expr: Arc<CompiledExpr>,
    selector: Option<(PathId, ValueKey)>,
    previous: Option<UiValue>,
    readers: PathLinks,
    pending: Option<usize>,
    animated: bool,
}
impl Binding {
    fn selector_key(&self, path: PathId) -> Option<&ValueKey> {
        let (selector, key) = self.selector.as_ref()?;
        (*selector == path).then_some(key)
    }
    fn enqueue(&mut self, id: BindingId, work: &mut BindingWork, selected: Option<bool>) {
        let index = *self.pending.get_or_insert_with(|| {
            work.push((id, selected));
            work.len() - 1
        });
        // A forced refresh overrides selector-only work.
        work[index].1 = selected.and(work[index].1);
    }
}
#[derive(Default)]
struct Subscriptions {
    paths: FxHashMap<PathId, PathReaders>,
    bindings: SlotMap<BindingId, Binding>,
    work: BindingWork,
    selected_before: FxHashMap<PathId, Option<ValueKey>>,
}
impl Subscriptions {
    fn changed(&mut self, path: PathId, old: &UiValue) -> &[NodeId] {
        let Some(readers) = self.paths.get(&path) else {
            return &[];
        };
        for &id in &readers.direct.ids {
            self.bindings[id].enqueue(id, &mut self.work, None);
        }
        if !readers.selectors.is_empty() {
            let entry = self.selected_before.entry(path);
            entry.or_insert_with(|| ValueKey::try_from(old).ok());
        }
        &readers.manual.ids
    }
    fn queue_selectors(&mut self, values: &[UiValue]) {
        for (path, before) in self.selected_before.drain() {
            let after = ValueKey::try_from(&values[path.0 as usize]).ok();
            if before == after {
                continue;
            }
            let groups = self.paths.get(&path);
            for (key, matched) in [(before, true), (after, false)] {
                let group = key.and_then(|key| groups?.selectors.get(&key));
                for &id in group.into_iter().flat_map(|group| &group.ids) {
                    self.bindings[id].enqueue(id, &mut self.work, Some(matched));
                }
            }
        }
    }
    fn seed(&mut self, id: BindingId, value: UiValue, values: &[UiValue]) {
        self.cancel_pending(id);
        let binding = &mut self.bindings[id];
        binding.previous = Some(value);
        if let Some((path, key)) = &binding.selector
            && let Some(before) = self.selected_before.get(path)
            && let matched = ValueKey::try_from(&values[path.0 as usize]).as_ref() == Ok(key)
            && matched != (before.as_ref() == Some(key))
        {
            binding.enqueue(id, &mut self.work, Some(matched));
        }
    }
    fn cancel_pending(&mut self, id: BindingId) {
        if let Some(index) = self.bindings[id].pending.take() {
            self.work.swap_remove(index);
            if let Some(&(moved, _)) = self.work.get(index) {
                self.bindings[moved].pending = Some(index);
            }
        }
    }
    fn remove_binding(&mut self, id: BindingId) {
        self.cancel_pending(id);
        let binding = self.bindings.remove(id).expect("registered binding");
        for &(path, index) in &binding.readers {
            let groups = self.paths.get_mut(&path).expect("indexed path");
            let key = binding.selector_key(path);
            let readers = match key {
                Some(key) => groups.selectors.get_mut(key).expect("indexed selector"),
                None => &mut groups.direct,
            };
            if let Some((moved, back)) = readers.unlink(index) {
                self.bindings[moved].readers[back].1 = index;
            }
            if let Some(key) = key.filter(|_| readers.ids.is_empty()) {
                groups.selectors.remove(key);
            }
            if groups.is_empty() {
                self.paths.remove(&path);
            }
        }
    }
}

/// Dense, interned values and their reactive graph.
#[derive(Default)]
pub struct DataStore {
    state: StoreState,
    nodes: SecondaryMap<NodeId, NodeSubscriptions>,
    subs: Subscriptions,
    scratch: EvalScratch,
}
impl fmt::Debug for DataStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DataStore")
            .field("interner", &self.state.interner)
            .field("values", &self.state.values)
            .finish_non_exhaustive()
    }
}
impl DataStore {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn action_interner(&self) -> &ActionInterner {
        &self.state.actions
    }
    pub fn action_interner_mut(&mut self) -> &mut ActionInterner {
        &mut self.state.actions
    }
    /// Stages authoring changes without touching subscriptions or retained nodes.
    pub(crate) fn draft(&self) -> Self {
        Self {
            state: self.state.clone(),
            nodes: SecondaryMap::new(),
            subs: Subscriptions::default(),
            scratch: EvalScratch::default(),
        }
    }
    pub(crate) fn publish(&mut self, mut draft: Self) {
        let values = self.state.values.iter_mut().zip(&mut draft.state.values);
        for (index, (old, new)) in values.enumerate() {
            if old == new {
                std::mem::swap(old, new);
            } else {
                self.subs.changed(PathId(index as u32), old);
            }
        }
        self.state = draft.state;
    }
    pub fn path(&mut self, path: &str) -> PathId {
        self.find_path(path)
            .unwrap_or_else(|| self.path_with_origin(path, Host))
    }
    /// Interns a fully qualified path and declares its origin.
    pub fn path_with_origin(&mut self, path: &str, origin: PathOrigin) -> PathId {
        let id = self.state.interner.intern(path);
        let index = id.0 as usize;
        if index == self.state.values.len() {
            self.state.values.push(UiValue::Null);
            self.state.paths.push(PathState::default());
        }
        self.state.paths[index].origin = if token_path(path) { Token } else { origin };
        id
    }
    pub fn find_path(&self, path: &str) -> Option<PathId> {
        self.state.interner.id(path)
    }
    pub fn resolve_path(&self, id: PathId) -> Option<&str> {
        self.state.interner.resolve(id)
    }
    pub fn origin(&self, path: PathId) -> Option<PathOrigin> {
        self.slot(path).map(|slot| slot.origin)
    }
    pub fn get(&self, path: PathId) -> Option<&UiValue> {
        self.state.values.get(path.0 as usize)
    }
    pub fn revision(&self, path: PathId) -> Option<u64> {
        self.slot(path).map(|slot| slot.revision)
    }
    pub(crate) fn change_revision(&self) -> u64 {
        self.state.change_revision
    }
    pub fn key<T: UiValueCodec>(&mut self, path: &str) -> PathKey<T> {
        PathKey::new(self.path(path))
    }
    pub fn get_typed<T: UiValueCodec>(&self, key: PathKey<T>) -> Option<T> {
        self.get(key.id()).and_then(T::decode)
    }
    pub fn set_typed<T: UiValueCodec>(&mut self, key: PathKey<T>, value: T) -> &[NodeId] {
        self.set(key.id(), value.encode())
    }
    fn slot(&self, path: PathId) -> Option<&PathState> {
        self.state.paths.get(path.0 as usize)
    }
    pub(crate) fn is_initialized(&self, path: PathId) -> bool {
        self.slot(path).is_some_and(|slot| slot.initialized)
    }
    pub(crate) fn is_writable(&self, path: PathId) -> bool {
        matches!(self.slot(path), Some(slot) if slot.origin != Token && slot.expr.is_none())
    }
    pub fn set_default(&mut self, path: PathId, default: UiValue) {
        if !self.is_initialized(path) {
            self.set(path, default);
        }
    }
    /// Updates a source and returns its manual subscribers. Bindings refresh on the next flush.
    pub fn set(&mut self, path: PathId, value: UiValue) -> &[NodeId] {
        match self.state.paths.get_mut(path.0 as usize) {
            Some(slot) if slot.expr.is_none() && path != PathId::LOCALE_REV => {
                slot.initialized = true;
                self.write(path, value)
            }
            _ => &[],
        }
    }
    /// Validates the proposed graph before changing any values, edges, or queued work.
    /// The last replacement for a path wins. Removing an expression clears its value.
    pub fn replace_computed(
        &mut self,
        replacements: impl IntoIterator<Item = (PathId, Option<CompiledExpr>)>,
    ) -> Result<(), StoreError> {
        let mut changes = FxHashMap::default();
        for (path, replacement) in replacements {
            match self.slot(path) {
                Some(slot) if slot.expr.as_deref() == replacement.as_ref() => changes.remove(&path),
                Some(_) if !self.resolve_path(path).is_some_and(is_system_token) => {
                    changes.insert(path, replacement)
                }
                _ => return Err(StoreError::InvalidPath(path)),
            };
        }
        if changes.is_empty() {
            return Ok(());
        }

        let state = &mut self.state;
        let mut graph = vec![(0_u32, 0_usize, SmallVec::<[PathId; 2]>::new()); state.paths.len()];
        let mut ready = Vec::new();
        for (idx, slot) in state.paths.iter().enumerate() {
            let path = PathId(idx as u32);
            let current = slot.expr.as_deref();
            let expr = changes.get(&path).map_or(current, Option::as_ref);
            graph[idx].0 = u32::from(expr.is_some());
            for dep in expr.into_iter().flat_map(CompiledExpr::dependencies) {
                let target = graph.get_mut(dep.0 as usize);
                let (_, _, edges) = target.ok_or(StoreError::InvalidPath(dep))?;
                edges.push(path);
                graph[idx].1 += 1;
            }
            ready.extend((graph[idx].1 == 0).then_some(idx));
        }
        while let Some(idx) = ready.pop() {
            let next_rank = graph[idx].0 + 1;
            for edge in 0..graph[idx].2.len() {
                let next = graph[idx].2[edge].0 as usize;
                let (rank, incoming, _) = &mut graph[next];
                *rank = (*rank).max(next_rank);
                *incoming -= 1;
                ready.extend((*incoming == 0).then_some(next));
            }
        }
        if graph.iter().any(|&(_, count, _)| count != 0) {
            return Err(StoreError::Cycle);
        }

        state.derived_work.clear();
        let mut removed = SmallVec::<[PathId; 4]>::new();
        let slots = state.paths.iter_mut().zip(graph).enumerate();
        state
            .derived_work
            .extend(slots.filter_map(|(idx, (slot, (rank, _, dependents)))| {
                let path = PathId(idx as u32);
                slot.rank = rank;
                slot.dependents = dependents;
                if let Some(expr) = changes.remove(&path) {
                    slot.queued = expr.is_some();
                    slot.initialized &= slot.queued;
                    slot.expr = expr.map(Arc::new);
                    removed.extend((!slot.queued).then_some(path));
                }
                slot.queued.then_some(Reverse((rank, path)))
            }));
        for path in removed {
            self.write(path, UiValue::Null);
        }
        Ok(())
    }
    /// Registers a manual consumer of the change list returned by [`Self::set`].
    pub fn subscribe(&mut self, path: PathId, node: NodeId) {
        if (path.0 as usize) < self.state.values.len()
            && let Some(entry) = self.nodes.entry(node)
            && let links = &mut entry.or_default().observed
            && links.iter().all(|&(id, _)| id != path)
        {
            let readers = self.subs.paths.entry(path).or_default();
            readers.manual.link(node, path, links);
        }
    }
    /// Removes all reverse edges for the node in time proportional to its subscriptions.
    pub fn unsubscribe_node(&mut self, node: NodeId) {
        let links = self.nodes.remove(node).unwrap_or_default();
        for id in links.bindings {
            self.subs.remove_binding(id);
        }
        for (path, index) in links.observed {
            let readers = self.subs.paths.get_mut(&path).expect("observed path");
            if let Some((moved, back)) = readers.manual.unlink(index) {
                self.nodes[moved].observed[back].1 = index;
            }
            if readers.is_empty() {
                self.subs.paths.remove(&path);
            }
        }
    }
    /// Replaces the node's bindings. A pre-applied value supersedes queued work for that property.
    pub fn replace_bindings(
        &mut self,
        node: NodeId,
        bindings: impl IntoIterator<Item = (SmolStr, Arc<CompiledExpr>, Option<UiValue>)>,
    ) {
        let subs = &mut self.subs;
        let mut bindings = bindings.into_iter().peekable();
        if bindings.peek().is_none() && !self.nodes.contains_key(node) {
            return;
        }
        let Some(entry) = self.nodes.entry(node) else {
            return;
        };
        let links = entry.or_default();
        let values = &self.state.values;
        let pairs = bindings.map(|(prop, expr, seed)| (prop, (expr, seed)));
        let mut incoming: FxHashMap<_, _> = pairs.collect();
        links.bindings.retain(|&mut id| {
            let binding = &subs.bindings[id];
            let replacement = incoming.get(&binding.prop);
            let keep = replacement.is_some_and(|(expr, _)| expr == &binding.expr);
            if !keep {
                subs.remove_binding(id);
            } else if let Some((_, Some(seed))) = incoming.remove(&binding.prop) {
                subs.seed(id, seed, values);
            }
            keep
        });
        let capacity = values.len();
        for (prop, (expr, seed)) in incoming {
            if expr.dependencies().any(|path| path.0 as usize >= capacity) {
                continue;
            }
            let id = subs.bindings.insert(Binding {
                node,
                prop,
                selector: expr.selector(),
                expr,
                previous: None,
                readers: SmallVec::new(),
                pending: None,
                animated: false,
            });
            let binding = &mut subs.bindings[id];
            for path in binding.expr.dependencies() {
                let groups = subs.paths.entry(path).or_default();
                let readers = match binding.selector_key(path) {
                    Some(key) => groups.selectors.entry(key.clone()).or_default(),
                    None => &mut groups.direct,
                };
                readers.link(id, path, &mut binding.readers);
            }
            match seed {
                Some(seed) => subs.seed(id, seed, values),
                None => binding.enqueue(id, &mut subs.work, None),
            }
            links.bindings.push(id);
        }
        if links.bindings.is_empty() && links.observed.is_empty() {
            self.nodes.remove(node);
        }
    }
    pub(crate) fn track_mount(
        &mut self,
        id: NodeId,
        mount: &Rc<RefCell<MountChanges>>,
        animated: impl Fn(&str) -> bool,
    ) {
        if let Some(links) = self.nodes.get_mut(id)
            && !links.bindings.is_empty()
        {
            links.mount = Rc::downgrade(mount);
            for &id in &links.bindings {
                let binding = &mut self.subs.bindings[id];
                binding.animated = animated(&binding.prop);
            }
        }
    }
    pub fn set_localizer(&mut self, localizer: Option<Box<dyn Localizer>>) {
        if localizer.is_some() || self.state.localizer.is_some() {
            self.state.locale_revision = None;
        }
        self.state.localizer = localizer.map(Rc::from);
    }
    /// Applies UI-local edits and returns host edits and triggers in their original order.
    pub fn drain_actions(&mut self, tree: &mut UiTree) -> Vec<UiAction> {
        tree.drain_actions()
            .filter_map(|action| match action {
                UiAction::SetPath {
                    path, value, phase, ..
                } if self.origin(path) != Some(Host) => {
                    if phase != EditPhase::Cancel && self.origin(path) == Some(Local) {
                        self.set(path, value);
                    }
                    None
                }
                _ => Some(action),
            })
            .collect()
    }
    pub(crate) fn evaluate(&mut self, expr: &CompiledExpr) -> UiValue {
        self.state.evaluate(expr, &mut self.scratch, None)
    }
    pub(crate) fn evaluate_derived(&mut self, tree: &mut UiTree) -> usize {
        self.sync_tree_tokens(tree);
        if let Some((direction, locale)) = self.sync_localizer() {
            tree.set_root_language(direction, locale);
        }
        self.settle()
    }
    pub(crate) fn settle(&mut self) -> usize {
        let mut count = 0;
        while let Some(Reverse((_, path))) = self.state.derived_work.pop() {
            let idx = path.0 as usize;
            let state = &mut self.state;
            state.paths[idx].queued = false;
            let expr = state.paths[idx].expr.as_ref().expect("queued expression");
            let value = state.evaluate(expr, &mut self.scratch, Some(&state.values[idx]));
            self.write(path, value);
            count += 1;
        }
        count
    }
    /// Settles derived values and patches the bindings affected by their final values.
    pub fn flush(&mut self, tree: &mut UiTree) -> FlushStats {
        let derived_evaluated = self.evaluate_derived(tree);
        let mut stats = FlushStats::default();
        let subs = &mut self.subs;
        subs.queue_selectors(&self.state.values);
        let finished: SmallVec<[_; 8]> = tree.drain_finished_text_edits().collect();
        let links = finished.into_iter().filter_map(|node| self.nodes.get(node));
        for &id in links.flat_map(|entry| &entry.bindings) {
            let binding = &mut subs.bindings[id];
            match (binding.prop.as_str(), binding.pending, &binding.previous) {
                ("value", None, Some(value)) => {
                    let patched = tree.apply_property(binding.node, "value", value);
                    stats.bindings_patched += usize::from(patched);
                }
                ("value", ..) => binding.enqueue(id, &mut subs.work, None),
                _ => {}
            }
        }
        let state = &self.state;
        for (id, selected) in subs.work.drain(..) {
            let binding = &mut subs.bindings[id];
            binding.pending = None;
            if let (Some(selected), Some((path, key))) = (selected, &binding.selector)
                && selected
                    == (ValueKey::try_from(&state.values[path.0 as usize]).as_ref() == Ok(key))
            {
                continue;
            }
            stats.bindings_evaluated += 1;
            let value = state.evaluate(&binding.expr, &mut self.scratch, binding.previous.as_ref());
            if !binding.animated {
                stats.bindings_patched +=
                    usize::from(tree.apply_property(binding.node, &binding.prop, &value));
            }
            if binding.previous.as_ref() != Some(&value)
                && let Some(mount) = self
                    .nodes
                    .get(binding.node)
                    .and_then(|node| node.mount.upgrade())
            {
                mount
                    .borrow_mut()
                    .update_binding(binding.node, &binding.prop, &value);
            }
            binding.previous = Some(value);
        }
        stats.derived_evaluated = derived_evaluated;
        stats
    }
    pub(crate) fn sync_localizer(&mut self) -> Option<(Direction, Option<SmolStr>)> {
        let state = &mut self.state;
        let localizer = state.localizer.as_deref();
        let revision = localizer.map(Localizer::revision);
        if state.locale_revision.replace(revision) == Some(revision) {
            return None;
        }
        let language = localizer.map(|host| (host.direction(), Some(host.locale().into())));
        let path = PathId::LOCALE_REV;
        let stamp = state.paths[path.0 as usize].revision.wrapping_add(1);
        self.write(path, UiValue::I64(stamp as i64));
        Some(language.unwrap_or((Direction::Ltr, None)))
    }
    pub(crate) fn sync_tree_tokens(&mut self, tree: &UiTree) {
        let path = self.path(INPUT_DEVICE_PATH);
        let device = tree.active_input_device().as_str();
        if self.get(path).and_then(UiValue::as_str) != Some(device) {
            self.set(path, UiValue::Str(device.into()));
        }
        let path = self.path(REDUCED_MOTION_PATH);
        self.set(path, UiValue::Bool(tree.reduced_motion()));
    }
    fn write(&mut self, path: PathId, value: UiValue) -> &[NodeId] {
        let idx = path.0 as usize;
        let state = &mut self.state;
        if state.values[idx] == value {
            return &[];
        }
        let subscribers = self.subs.changed(path, &state.values[idx]);
        state.change_revision = state.change_revision.wrapping_add(1);
        state.values[idx] = value;
        let slot = &mut state.paths[idx];
        slot.revision = slot.revision.wrapping_add(1);
        for edge in 0..slot.dependents.len() {
            let next = state.paths[idx].dependents[edge];
            let slot = &mut state.paths[next.0 as usize];
            if !std::mem::replace(&mut slot.queued, true) {
                state.derived_work.push(Reverse((slot.rank, next)));
            }
        }
        subscribers
    }
}
