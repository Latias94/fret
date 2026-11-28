//! Fine-grained reactive [`DataStore`] (`ADR-0002`).

use std::{fmt, rc::Rc, sync::Arc};

use fret_core::{ActionInterner, NodeId, UiAction, UiTree, layout::Direction};
use rustc_hash::FxHashMap;
use slotmap::{SecondaryMap, SlotMap, new_key_type};
use smallvec::SmallVec;
use smol_str::SmolStr;
use thiserror::Error;

use crate::expr::{CompiledExpr, EvalScratch};
use crate::i18n::Localizer;
use crate::value::{PathId, PathInterner, PathKey, PathOrigin, UiValue, UiValueCodec, ValueKey};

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

#[derive(Clone)]
struct Derived {
    expr: Arc<CompiledExpr>,
    rank: u32,
    queued: bool,
}

#[derive(Clone, Default)]
enum SlotKind {
    #[default]
    Source,
    Derived(Box<Derived>),
}

impl SlotKind {
    fn expr(&self) -> Option<&CompiledExpr> {
        match self {
            Self::Source => None,
            Self::Derived(derived) => Some(&derived.expr),
        }
    }
}

#[derive(Clone, Default)]
struct PathState {
    origin: PathOrigin,
    initialized: bool,
    revision: u64,
    kind: SlotKind,
}

#[derive(Default)]
struct PathSlot {
    state: PathState,
    selection_before: Option<Option<ValueKey>>,
    readers: Readers,
}

// A monotone radix queue for u32 ranks. Each move brings an entry to a lower
// bucket, so draining costs O(32 * queued paths) even across gaps in ranks.
#[derive(Clone)]
struct RankQueue {
    buckets: [Vec<(u32, PathId)>; 33],
    rank: u32,
}

impl Default for RankQueue {
    fn default() -> Self {
        Self {
            buckets: [const { Vec::new() }; 33],
            rank: 0,
        }
    }
}

impl RankQueue {
    fn push(&mut self, rank: u32, path: PathId) {
        debug_assert!(rank >= self.rank);
        let bucket = (u32::BITS - (rank ^ self.rank).leading_zeros()) as usize;
        self.buckets[bucket].push((rank, path));
    }

    fn pop(&mut self) -> Option<PathId> {
        if self.buckets[0].is_empty() {
            let Some(bucket) = self.buckets.iter().position(|entries| !entries.is_empty()) else {
                self.rank = 0;
                return None;
            };
            self.rank = self.buckets[bucket].iter().map(|&(rank, _)| rank).min()?;
            while let Some((rank, path)) = self.buckets[bucket].pop() {
                self.push(rank, path);
            }
        }
        self.buckets[0].pop().map(|(_, path)| path)
    }

    fn clear(&mut self) {
        self.buckets.iter_mut().for_each(Vec::clear);
        self.rank = 0;
    }
}

new_key_type! { struct BindingId; }

#[derive(Clone, Copy)]
struct BindingReader {
    id: BindingId,
    back: usize,
}

type Readers = SmallVec<[BindingReader; 2]>;

#[derive(Default)]
struct Observers {
    nodes: SmallVec<[NodeId; 2]>,
    reverse: SmallVec<[usize; 2]>,
}

#[derive(Default)]
struct NodeSubscriptions {
    bindings: SmallVec<[BindingId; 2]>,
    observed: SmallVec<[(PathId, usize); 2]>,
}

struct BindingLink {
    path: PathId,
    index: usize,
}

struct Binding {
    node: NodeId,
    prop: SmolStr,
    expr: Arc<CompiledExpr>,
    selection: Option<(PathId, ValueKey)>,
    previous: Option<UiValue>,
    readers: SmallVec<[BindingLink; 2]>,
    pending: Option<usize>,
}

impl Binding {
    fn selector_key(&self, path: PathId) -> Option<&ValueKey> {
        self.selection
            .as_ref()
            .filter(|(id, _)| *id == path)
            .map(|(_, key)| key)
    }

    fn enqueue(&mut self, id: BindingId, work: &mut Vec<BindingId>) {
        if self.pending.is_none() {
            self.pending = Some(work.len());
            work.push(id);
        }
    }
}

/// Dense, interned values and their reactive graph.
pub struct DataStore {
    interner: PathInterner,
    actions: ActionInterner,
    values: Vec<UiValue>,
    slots: Vec<PathSlot>,
    dependents: Vec<SmallVec<[PathId; 2]>>,
    derived_work: RankQueue,
    bindings: SlotMap<BindingId, Binding>,
    binding_work: Vec<BindingId>,
    selectors: FxHashMap<PathId, FxHashMap<ValueKey, Readers>>,
    observers: FxHashMap<PathId, Observers>,
    node_subscriptions: SecondaryMap<NodeId, NodeSubscriptions>,
    selection_work: Vec<PathId>,
    localizer: Option<Rc<dyn Localizer>>,
    localizer_changed: bool,
    locale_revision: Option<u64>,
    scratch: EvalScratch,
}

impl fmt::Debug for DataStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DataStore")
            .field("interner", &self.interner)
            .field("values", &self.values)
            .finish_non_exhaustive()
    }
}

impl Default for DataStore {
    fn default() -> Self {
        Self {
            interner: PathInterner::new(),
            actions: ActionInterner::default(),
            values: vec![UiValue::I64(0)],
            slots: vec![PathSlot {
                state: PathState {
                    origin: PathOrigin::Token,
                    initialized: true,
                    ..PathState::default()
                },
                ..PathSlot::default()
            }],
            dependents: vec![SmallVec::new()],
            derived_work: RankQueue::default(),
            bindings: SlotMap::with_key(),
            binding_work: Vec::new(),
            selectors: FxHashMap::default(),
            observers: FxHashMap::default(),
            node_subscriptions: SecondaryMap::new(),
            selection_work: Vec::new(),
            localizer: None,
            localizer_changed: false,
            locale_revision: None,
            scratch: EvalScratch::default(),
        }
    }
}

impl DataStore {
    pub fn action_interner(&self) -> &ActionInterner {
        &self.actions
    }

    pub fn action_interner_mut(&mut self) -> &mut ActionInterner {
        &mut self.actions
    }

    pub fn new() -> Self {
        Self::default()
    }

    /// Stages authoring changes without touching subscriptions or retained nodes.
    pub(crate) fn draft(&self) -> Self {
        Self {
            interner: self.interner.clone(),
            actions: self.actions.clone(),
            values: self.values.clone(),
            slots: self
                .slots
                .iter()
                .map(|slot| PathSlot {
                    state: slot.state.clone(),
                    ..PathSlot::default()
                })
                .collect(),
            dependents: self.dependents.clone(),
            derived_work: self.derived_work.clone(),
            localizer: self.localizer.clone(),
            localizer_changed: self.localizer_changed,
            locale_revision: self.locale_revision,
            ..Self::default()
        }
    }

    pub(crate) fn publish(&mut self, draft: Self) {
        self.interner = draft.interner;
        self.actions = draft.actions;
        self.values.resize(draft.values.len(), UiValue::Null);
        self.slots.resize_with(draft.slots.len(), PathSlot::default);
        self.dependents = draft.dependents;
        self.derived_work = draft.derived_work;
        self.localizer_changed = draft.localizer_changed;
        self.locale_revision = draft.locale_revision;
        for (index, (value, staged)) in draft.values.into_iter().zip(draft.slots).enumerate() {
            self.write(PathId(index as u32), value, false);
            self.slots[index].state = staged.state;
        }
    }

    pub fn path(&mut self, path: &str) -> PathId {
        self.path_with_origin(path, PathOrigin::Host)
    }

    /// Interns a fully qualified path. Existing paths retain their origin.
    pub fn path_with_origin(&mut self, path: &str, origin: PathOrigin) -> PathId {
        let id = self.interner.intern(path);
        if id.0 as usize == self.values.len() {
            self.values.push(UiValue::Null);
            self.slots.push(PathSlot::default());
            self.dependents.push(SmallVec::new());
            self.set_path_kind(id, origin);
        }
        id
    }

    pub fn find_path(&self, path: &str) -> Option<PathId> {
        self.interner.id(path)
    }

    pub fn resolve_path(&self, id: PathId) -> Option<&str> {
        self.interner.resolve(id)
    }

    pub fn origin(&self, path: PathId) -> Option<PathOrigin> {
        self.slots
            .get(path.0 as usize)
            .map(|slot| slot.state.origin)
    }

    /// Records a declaration's origin for an already interned path.
    pub fn set_path_kind(&mut self, path: PathId, origin: PathOrigin) {
        let Some(name) = self.interner.resolve(path) else {
            return;
        };
        self.slots[path.0 as usize].state.origin =
            if name.starts_with('$') || name == "ui.input.device" {
                PathOrigin::Token
            } else {
                origin
            };
    }

    pub fn get(&self, path: PathId) -> Option<&UiValue> {
        self.values.get(path.0 as usize)
    }

    pub fn revision(&self, path: PathId) -> Option<u64> {
        self.slots
            .get(path.0 as usize)
            .map(|slot| slot.state.revision)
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

    /// Initializes a declared source once, preserving live values across reloads.
    pub fn set_default(&mut self, path: PathId, default: UiValue) {
        if matches!(self.slots.get(path.0 as usize), Some(slot) if !slot.state.initialized) {
            self.set(path, default);
        }
    }

    /// Updates a source and returns its manual subscribers. Bindings refresh on the next flush.
    pub fn set(&mut self, path: PathId, value: UiValue) -> &[NodeId] {
        let Some(slot) = self.slots.get_mut(path.0 as usize) else {
            return &[];
        };
        if !matches!(slot.state.kind, SlotKind::Source) || path == PathId::LOCALE_REV {
            return &[];
        }
        slot.state.initialized = true;
        if self.write(path, value, true) {
            return self
                .observers
                .get(&path)
                .map_or(&[], |observers| observers.nodes.as_slice());
        }
        &[]
    }

    pub fn register_computed(
        &mut self,
        path: PathId,
        expr: CompiledExpr,
    ) -> Result<(), StoreError> {
        self.replace_computed(&[(path, Some(expr))])
    }

    /// Validates the proposed graph before changing any values, edges, or queued work.
    /// The last replacement for a path wins. Removing an expression clears its value.
    pub fn replace_computed(
        &mut self,
        replacements: &[(PathId, Option<CompiledExpr>)],
    ) -> Result<(), StoreError> {
        let mut changes = FxHashMap::default();
        for (path, replacement) in replacements {
            let Some(slot) = self.slots.get(path.0 as usize) else {
                return Err(StoreError::InvalidPath(*path));
            };
            let old = slot.state.kind.expr();
            if old == replacement.as_ref() {
                changes.remove(path);
            } else if *path == PathId::LOCALE_REV {
                return Err(StoreError::InvalidPath(*path));
            } else {
                changes.insert(*path, replacement);
            }
        }
        if changes.is_empty() {
            return Ok(());
        }

        let len = self.slots.len();
        let mut dependents = vec![SmallVec::<[PathId; 2]>::new(); len];
        let mut ranks = vec![0_u32; len];
        let mut incoming = vec![0_usize; len];
        let mut ready = Vec::new();
        for (idx, slot) in self.slots.iter().enumerate() {
            let path = PathId(idx as u32);
            let expr = changes
                .get(&path)
                .map_or_else(|| slot.state.kind.expr(), |expr| expr.as_ref());
            if let Some(expr) = expr {
                ranks[idx] = 1;
                for dep in expr.dependencies() {
                    dependents
                        .get_mut(dep.0 as usize)
                        .ok_or(StoreError::InvalidPath(dep))?
                        .push(path);
                    incoming[idx] += 1;
                }
            }
            if incoming[idx] == 0 {
                ready.push(path);
            }
        }
        while let Some(path) = ready.pop() {
            let idx = path.0 as usize;
            for &next in &dependents[idx] {
                let next_idx = next.0 as usize;
                ranks[next_idx] = ranks[next_idx].max(ranks[idx] + 1);
                incoming[next_idx] -= 1;
                if incoming[next_idx] == 0 {
                    ready.push(next);
                }
            }
        }
        if incoming.iter().any(|&count| count != 0) {
            return Err(StoreError::Cycle);
        }

        self.dependents = dependents;
        self.derived_work.clear();
        let mut removed = SmallVec::<[PathId; 4]>::new();
        for (idx, (slot, rank)) in self.slots.iter_mut().zip(ranks).enumerate() {
            let path = PathId(idx as u32);
            if let Some(expr) = changes.remove(&path) {
                slot.state.kind = if let Some(expr) = expr {
                    SlotKind::Derived(Box::new(Derived {
                        expr: Arc::new(expr.clone()),
                        rank,
                        queued: true,
                    }))
                } else {
                    slot.state.initialized = false;
                    removed.push(path);
                    SlotKind::Source
                };
            }
            if let SlotKind::Derived(derived) = &mut slot.state.kind {
                derived.rank = rank;
                if derived.queued {
                    self.derived_work.push(rank, path);
                }
            }
        }
        for path in removed {
            self.write(path, UiValue::Null, true);
        }
        Ok(())
    }

    /// Registers a manual consumer of the change list returned by [`Self::set`].
    pub fn subscribe(&mut self, path: PathId, node: NodeId) {
        if self.get(path).is_none() {
            return;
        }
        let Some(entry) = self.node_subscriptions.entry(node) else {
            return;
        };
        let links = &mut entry.or_default().observed;
        if links.iter().all(|&(id, _)| id != path) {
            let observers = self.observers.entry(path).or_default();
            observers.reverse.push(links.len());
            links.push((path, observers.nodes.len()));
            observers.nodes.push(node);
        }
    }

    /// Removes all reverse edges for the node in time proportional to its subscriptions.
    pub fn unsubscribe_node(&mut self, node: NodeId) {
        let Some(links) = self.node_subscriptions.remove(node) else {
            return;
        };
        for id in links.bindings {
            self.remove_binding(id);
        }
        for (path, index) in links.observed {
            let observers = self.observers.get_mut(&path).expect("observed path");
            observers.nodes.swap_remove(index);
            observers.reverse.swap_remove(index);
            if let Some(&moved) = observers.nodes.get(index) {
                self.node_subscriptions[moved].observed[observers.reverse[index]].1 = index;
            }
            if observers.nodes.is_empty() {
                self.observers.remove(&path);
            }
        }
    }

    /// Replaces the node's expression bindings, preserving unchanged properties.
    pub fn replace_bindings(&mut self, node: NodeId, bindings: Vec<(SmolStr, Arc<CompiledExpr>)>) {
        if bindings.is_empty() && !self.node_subscriptions.contains_key(node) {
            return;
        }
        let Some(entry) = self.node_subscriptions.entry(node) else {
            return;
        };
        let mut ids = std::mem::take(&mut entry.or_default().bindings);
        let mut incoming: FxHashMap<_, _> = bindings.into_iter().collect();
        ids.retain(|id| {
            let id = *id;
            let binding = &self.bindings[id];
            if incoming.get(&binding.prop) == Some(&binding.expr) {
                incoming.remove(&binding.prop);
                true
            } else {
                self.remove_binding(id);
                false
            }
        });
        for (prop, expr) in incoming {
            let mut deps: SmallVec<[PathId; 4]> = expr.dependencies().collect();
            deps.sort_unstable();
            deps.dedup();
            if deps.iter().any(|&path| self.get(path).is_none()) {
                continue;
            }
            let selection = expr.selector();
            let id = self.bindings.insert(Binding {
                node,
                prop,
                expr,
                selection,
                previous: None,
                readers: SmallVec::new(),
                pending: None,
            });
            for (back, path) in deps.into_iter().enumerate() {
                let readers = match self.bindings[id].selector_key(path) {
                    Some(key) => self
                        .selectors
                        .entry(path)
                        .or_default()
                        .entry(key.clone())
                        .or_default(),
                    None => &mut self.slots[path.0 as usize].readers,
                };
                self.bindings[id].readers.push(BindingLink {
                    path,
                    index: readers.len(),
                });
                readers.push(BindingReader { id, back });
            }
            self.bindings[id].enqueue(id, &mut self.binding_work);
            ids.push(id);
        }
        let links = &mut self.node_subscriptions[node];
        if ids.is_empty() && links.observed.is_empty() {
            self.node_subscriptions.remove(node);
        } else {
            links.bindings = ids;
        }
    }

    fn remove_binding(&mut self, id: BindingId) {
        let binding = self.bindings.remove(id).expect("registered binding");
        if let Some(index) = binding.pending {
            self.binding_work.swap_remove(index);
            if let Some(&moved) = self.binding_work.get(index) {
                self.bindings[moved].pending = Some(index);
            }
        }
        for &BindingLink { path, index } in &binding.readers {
            let key = binding.selector_key(path);
            let readers = match key {
                Some(key) => self.selectors.get_mut(&path).unwrap().get_mut(key).unwrap(),
                None => &mut self.slots[path.0 as usize].readers,
            };
            readers.swap_remove(index);
            if let Some(&moved) = readers.get(index) {
                self.bindings[moved.id].readers[moved.back].index = index;
            }
            if readers.is_empty()
                && let Some(key) = key
            {
                let buckets = self.selectors.get_mut(&path).expect("indexed selectors");
                buckets.remove(key);
                if buckets.is_empty() {
                    self.selectors.remove(&path);
                }
            }
        }
    }

    pub fn set_localizer(&mut self, localizer: Box<dyn Localizer>) {
        self.localizer = Some(Rc::from(localizer));
        self.localizer_changed = true;
    }

    pub fn clear_localizer(&mut self) {
        self.localizer_changed |= self.localizer.take().is_some();
    }

    /// Applies UI-local edits and returns host edits and triggers in their original order.
    pub fn drain_actions(&mut self, tree: &mut UiTree) -> Vec<UiAction> {
        tree.drain_actions()
            .filter_map(|action| match action {
                UiAction::SetPath { path, value, .. }
                    if self.origin(path) == Some(PathOrigin::Local) =>
                {
                    self.set(path, value);
                    None
                }
                UiAction::SetPath { path, .. } if self.origin(path) != Some(PathOrigin::Host) => {
                    None
                }
                action => Some(action),
            })
            .collect()
    }

    /// Evaluates a structural expression against the current value snapshot.
    pub(crate) fn evaluate(&mut self, expr: &CompiledExpr) -> UiValue {
        expr.evaluate(
            &self.values,
            self.localizer.as_deref(),
            &mut self.scratch,
            None,
        )
    }

    pub(crate) fn evaluate_derived(&mut self, tree: &mut UiTree) -> usize {
        if let Some((direction, locale)) = self.sync_localizer() {
            tree.set_root_language(direction, locale);
        }
        self.settle()
    }

    pub(crate) fn settle(&mut self) -> usize {
        let mut count = 0;
        while let Some(path) = self.derived_work.pop() {
            let idx = path.0 as usize;
            let SlotKind::Derived(derived) = &mut self.slots[idx].state.kind else {
                unreachable!("queued expression")
            };
            derived.queued = false;
            let value = derived.expr.evaluate(
                &self.values,
                self.localizer.as_deref(),
                &mut self.scratch,
                Some(&self.values[idx]),
            );
            self.write(path, value, true);
            count += 1;
        }
        count
    }

    /// Settles derived values and patches the bindings affected by their final values.
    pub fn flush(&mut self, tree: &mut UiTree) -> FlushStats {
        let derived_evaluated = self.evaluate_derived(tree);
        for node in tree.drain_finished_text_edits() {
            for &id in self
                .node_subscriptions
                .get(node)
                .into_iter()
                .flat_map(|links| &links.bindings)
            {
                let binding = &mut self.bindings[id];
                if binding.prop == "value" {
                    binding.enqueue(id, &mut self.binding_work);
                }
            }
        }
        for path in self.selection_work.drain(..) {
            let idx = path.0 as usize;
            let previous = self.slots[idx].selection_before.take().flatten();
            let Some(buckets) = self.selectors.get(&path) else {
                continue;
            };
            let next = ValueKey::try_from(&self.values[idx]).ok();
            if previous != next {
                for key in [previous, next].into_iter().flatten() {
                    for reader in buckets.get(&key).into_iter().flatten() {
                        self.bindings[reader.id].enqueue(reader.id, &mut self.binding_work);
                    }
                }
            }
        }
        let mut stats = FlushStats {
            derived_evaluated,
            bindings_evaluated: self.binding_work.len(),
            bindings_patched: 0,
        };
        for id in self.binding_work.drain(..) {
            let binding = &mut self.bindings[id];
            binding.pending = None;
            let value = binding.expr.evaluate(
                &self.values,
                self.localizer.as_deref(),
                &mut self.scratch,
                binding.previous.as_ref(),
            );
            stats.bindings_patched +=
                usize::from(tree.apply_property(binding.node, &binding.prop, &value));
            binding.previous = Some(value);
        }
        stats
    }

    pub(crate) fn sync_localizer(&mut self) -> Option<(Direction, Option<SmolStr>)> {
        let localizer = self.localizer.as_deref();
        let revision = localizer.map(Localizer::revision);
        if !self.localizer_changed && self.locale_revision == revision {
            return None;
        }
        self.localizer_changed = false;
        self.locale_revision = revision;
        let (direction, locale) = localizer.map_or((Direction::Ltr, None), |localizer| {
            (
                localizer.direction(),
                Some(SmolStr::new(localizer.locale())),
            )
        });
        let stamp = self.revision(PathId::LOCALE_REV).unwrap().wrapping_add(1);
        self.write(PathId::LOCALE_REV, UiValue::I64(stamp as i64), true);
        Some((direction, locale))
    }

    fn write(&mut self, path: PathId, value: UiValue, propagate: bool) -> bool {
        let idx = path.0 as usize;
        if self.values[idx] == value {
            return false;
        }
        let slot = &mut self.slots[idx];
        if slot.selection_before.is_none() && self.selectors.contains_key(&path) {
            slot.selection_before = Some(ValueKey::try_from(&self.values[idx]).ok());
            self.selection_work.push(path);
        }
        self.values[idx] = value;
        slot.state.revision = slot.state.revision.wrapping_add(1);
        for reader in &slot.readers {
            self.bindings[reader.id].enqueue(reader.id, &mut self.binding_work);
        }
        if propagate {
            for &next in &self.dependents[idx] {
                let SlotKind::Derived(derived) = &mut self.slots[next.0 as usize].state.kind else {
                    unreachable!("derived dependent")
                };
                if !derived.queued {
                    derived.queued = true;
                    self.derived_work.push(derived.rank, next);
                }
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::Cell, rc::Rc};

    use fret_core::{ActionId, ChangeSource, DirtyFlags, EditPhase, NodeKind, NodeStyle};

    use super::*;
    use crate::{i18n::L10nRequest, value::MountId};

    #[test]
    fn diamond_settles_once_before_structural_reads() {
        let mut store = DataStore::new();
        let [sum, left, right, intermediate, source] =
            ["sum", "left", "right", "intermediate", "source"].map(|p| store.path(p));
        let add = CompiledExpr::compile("left + right", |path| store.path(path)).unwrap();
        let direct = CompiledExpr::Direct(source);
        store
            .replace_computed(&[
                (sum, Some(add)),
                (left, Some(direct.clone())),
                (right, Some(CompiledExpr::Direct(intermediate))),
                (intermediate, Some(direct)),
            ])
            .unwrap();
        let mut tree = UiTree::new();
        store.set(source, UiValue::I64(1));
        assert_eq!(store.evaluate_derived(&mut tree), 4);
        store.set(source, UiValue::I64(2));
        store.set(source, UiValue::I64(3));
        assert_eq!(store.evaluate_derived(&mut tree), 4);
        assert_eq!(store.evaluate(&CompiledExpr::Direct(sum)), UiValue::I64(6));
        assert_eq!(store.revision(sum), Some(2));
        assert_eq!(store.flush(&mut tree), FlushStats::default());
    }

    #[test]
    fn rejected_graph_changes_preserve_pending_work_and_equality_cutoff() {
        use CompiledExpr::Direct;

        let mut store = DataStore::new();
        let [source, positive, sink, spare] =
            ["source", "positive", "sink", "spare"].map(|p| store.path(p));
        let filter = CompiledExpr::compile("source > 0", |path| store.path(path)).unwrap();
        store.set(source, UiValue::I64(1));
        store.register_computed(positive, filter.clone()).unwrap();
        store.register_computed(sink, Direct(positive)).unwrap();
        let mut tree = UiTree::new();
        assert_eq!(store.evaluate_derived(&mut tree), 2);

        store.set(source, UiValue::I64(2));
        assert_eq!(
            store.replace_computed(&[(spare, Some(Direct(source))), (source, Some(Direct(sink)))]),
            Err(StoreError::Cycle)
        );
        let invalid = PathId(u32::MAX);
        assert_eq!(
            store.register_computed(sink, Direct(invalid)),
            Err(StoreError::InvalidPath(invalid))
        );
        assert_eq!(
            store.register_computed(invalid, Direct(source)),
            Err(StoreError::InvalidPath(invalid))
        );
        assert_eq!(store.get(spare), Some(&UiValue::Null));
        store.register_computed(positive, filter.clone()).unwrap();
        assert_eq!(store.evaluate_derived(&mut tree), 1);
        assert_eq!(store.get(sink), Some(&UiValue::Bool(true)));
        assert_eq!(store.revision(sink), Some(1));
        store.register_computed(positive, filter).unwrap();
        assert_eq!(store.evaluate_derived(&mut tree), 0);

        store
            .replace_computed(&[(source, Some(Direct(sink))), (positive, None)])
            .unwrap();
        assert_eq!(store.evaluate_derived(&mut tree), 2);
        assert_eq!(store.get(source), Some(&UiValue::Null));
    }

    #[test]
    fn removing_bindings_repairs_pending_work_and_reverse_indices() {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let path = store.path("label");
        let nodes = [(); 3].map(|_| tree.spawn(NodeKind::Text("".into()), NodeStyle::default()));
        let [first, kept, last] = nodes;
        let selected = Arc::new(CompiledExpr::compile("label == 'three'", |_| path).unwrap());
        let binding = || {
            vec![
                ("value".into(), Arc::new(CompiledExpr::Direct(path))),
                ("focusable".into(), selected.clone()),
            ]
        };
        for node in nodes {
            store.subscribe(path, node);
            store.replace_bindings(node, binding());
        }
        assert_eq!(store.set(path, UiValue::Str("one".into())), &nodes);
        assert!(store.set(path, UiValue::Str("one".into())).is_empty());
        assert_eq!(store.flush(&mut tree).bindings_patched, 3);
        tree.clear_dirty();
        store.replace_bindings(kept, binding());
        assert_eq!(store.flush(&mut tree), FlushStats::default());

        store.set(path, UiValue::Str("two".into()));
        store.replace_bindings(first, Vec::new());
        assert_eq!(store.set(path, UiValue::Str("three".into())), &nodes);
        store.unsubscribe_node(first);
        store.unsubscribe_node(last);
        let stats = store.flush(&mut tree);
        assert_eq!(stats.bindings_evaluated, 2);
        assert_eq!(stats.bindings_patched, 2);
        assert_eq!(tree.dirty_nodes(), &[kept]);
        assert_eq!(
            tree.dirty_flags(kept),
            DirtyFlags::LAYOUT | DirtyFlags::PAINT | DirtyFlags::A11Y
        );
        assert_eq!(tree.kind(kept), Some(&NodeKind::Text("three".into())));
        assert_eq!(store.set(path, UiValue::Null), &[kept]);
        store.unsubscribe_node(kept);
        assert_eq!(store.flush(&mut tree), FlushStats::default());
        assert!(!store.selectors.contains_key(&path));
    }

    #[test]
    fn action_drain_applies_qualified_local_state_and_preserves_host_events() {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let node = tree.spawn(NodeKind::Box, NodeStyle::default());
        let qualified = MountId("mod.hud".into()).qualify("tab");
        let local = store.path(&qualified);
        store.set_path_kind(local, PathOrigin::Local);
        store.set_default(local, UiValue::I64(1));
        let host = store.key::<i32>("tab");
        store.set_typed(host, 3);
        let token = store.path("$env.reduced-motion");
        assert_eq!(store.find_path(&qualified), Some(local));
        assert_eq!(store.origin(token), Some(PathOrigin::Token));
        let edit = |path, value| UiAction::SetPath {
            source: node,
            path,
            value,
            phase: EditPhase::Live,
            source_kind: ChangeSource::Keyboard,
        };
        let host_edit = edit(host.id(), UiValue::I64(42));
        let trigger = UiAction::Trigger {
            source: node,
            action: ActionId(0),
            source_kind: ChangeSource::Keyboard,
        };
        for action in [
            edit(local, UiValue::Null),
            host_edit.clone(),
            edit(token, UiValue::Bool(true)),
            trigger.clone(),
        ] {
            tree.emit_action(action);
        }
        assert_eq!(store.drain_actions(&mut tree), [host_edit, trigger]);
        assert!(store.drain_actions(&mut tree).is_empty());
        store.set_default(local, UiValue::I64(9));
        assert_eq!(store.get(local), Some(&UiValue::Null));
        assert_eq!(store.revision(local), Some(2));
        assert_eq!(store.get_typed(host), Some(3));
        assert_eq!(store.get(token), Some(&UiValue::Null));
    }

    #[test]
    fn localizer_replacement_and_revision_both_invalidate() {
        struct Locale(Rc<Cell<u64>>, &'static str, Direction);
        impl Localizer for Locale {
            fn revision(&self) -> u64 {
                self.0.get()
            }
            fn locale(&self) -> &str {
                self.1
            }
            fn direction(&self) -> Direction {
                self.2
            }
            fn format(&self, _req: &L10nRequest<'_>, out: &mut String) -> bool {
                out.push_str(self.locale());
                true
            }
        }

        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let title = store.path("title");
        let expr = CompiledExpr::compile("t('title')", |path| store.path(path)).unwrap();
        store.register_computed(title, expr).unwrap();
        let revision = Rc::new(Cell::new(0));
        store.set_localizer(Box::new(Locale(revision.clone(), "en", Direction::Ltr)));
        assert_eq!(store.evaluate_derived(&mut tree), 1);
        store.set_localizer(Box::new(Locale(revision.clone(), "ar", Direction::Rtl)));
        assert_eq!(store.evaluate_derived(&mut tree), 1);
        assert_eq!(tree.root_locale(), Some("ar"));
        assert_eq!(tree.root_direction(), Direction::Rtl);
        assert_eq!(store.get(title), Some(&UiValue::Str("ar".into())));

        revision.set(9);
        assert_eq!(store.evaluate_derived(&mut tree), 1);
        assert_eq!(store.revision(PathId::LOCALE_REV), Some(3));
        assert_eq!(store.evaluate_derived(&mut tree), 0);
        store.clear_localizer();
        assert_eq!(store.evaluate_derived(&mut tree), 1);
        assert_eq!(
            (tree.root_locale(), tree.root_direction()),
            (None, Direction::Ltr)
        );
    }
}
