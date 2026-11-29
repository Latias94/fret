//! Fine-grained reactive [`DataStore`] (`ADR-0002`).

use crate::{
    SourceSpan,
    expr::{CompiledExpr as Expr, EvalScratch},
    i18n::Localizer,
    macros::{accessors, data_records},
    patch::MountChanges,
    sandbox::{Checked, SandboxLimit},
    value::{
        INPUT_DEVICE_PATH, PathId, PathInterner, PathKey, PathOrigin,
        PathOrigin::{Host, Local, Token},
        PathPrivacy, REDUCED_MOTION_PATH, UiValue, UiValueCodec, ValueKey, is_system_token,
        token_path,
    },
};
use UiValue::{Bool, I64, Null, Str};
use fret_core::{
    ActionInterner, ActiveInputDevice, EditPhase, NodeId, TreeId, UiAction, UiTree,
    layout::Direction,
};
use rustc_hash::{FxHashMap, FxHashSet};
use slotmap::{SecondaryMap, SlotMap, new_key_type};
use smallvec::SmallVec;
use smol_str::SmolStr;
use std::{
    cell::RefCell,
    cmp::Reverse,
    collections::BinaryHeap,
    fmt, mem,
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
data_records! {
    /// Work performed during one call to [`DataStore::flush`].
    [Default, Clone, Copy, PartialEq, Eq] pub struct FlushStats {
        pub derived_evaluated: usize, pub bindings_evaluated: usize, pub bindings_patched: usize,
    }
    // Selector work records match changes relative to the last evaluation or seed.
    [Clone, Copy, PartialEq, Eq] enum Refresh { Forced, Toggle, Unchanged, }
    [Default] struct NodeSubscriptions {
        bindings: SmallVec<[BindingId; 2]>, mount: Weak<RefCell<MountChanges>>, max_string_bytes: Option<usize>,
    }
    [PartialEq] pub(crate) struct Computed { pub expr: Expr, pub max_string_bytes: usize, pub span: SourceSpan }
    [Clone, Default] struct PathState {
        computed: Option<Arc<Computed>>, revision: u64, rank: u32, mount_refs: u32, origin: PathOrigin,
        initialized: bool, queued: bool, secret: Option<UiValue>,
    }
    [] struct Binding {
        node: NodeId, prop: SmolStr, expr: Arc<Expr>, selector: Option<(PathId, ValueKey)>,
        // Reverse indices in the same order as the expression's static dependencies.
        readers: SmallVec<[usize; 2]>,
        previous: Option<UiValue>, pending: Option<Refresh>, animated: bool,
    }
    [Default] struct BindingReaders { direct: Readers, selectors: FxHashMap<ValueKey, Readers> }
    [Default] struct TreeSubscriptions {
        nodes: SecondaryMap<NodeId, NodeSubscriptions>, subs: Subscriptions, locale_revision: u64,
    }
    [Default] struct Subscriptions {
        paths: FxHashMap<PathId, BindingReaders>, bindings: SlotMap<BindingId, Binding>, work: Vec<BindingId>,
        selected_before: FxHashMap<PathId, Option<ValueKey>>,
    }
}
type Dependents = SmallVec<[PathId; 2]>;
#[derive(Clone, Default)]
struct StoreState {
    interner: PathInterner,
    actions: ActionInterner,
    values: Vec<UiValue>,
    paths: Vec<PathState>,
    dependents: Vec<Dependents>,
    derived_work: BinaryHeap<Reverse<(u32, PathId)>>,
    localizer: Option<Rc<dyn Localizer>>,
    locale_revision: Option<Option<u64>>, // Outer None forces a refresh after replacement.
    language: Option<(Direction, Option<SmolStr>)>,
    tree_inputs: FxHashMap<TreeId, (ActiveInputDevice, bool)>,
    change_revision: u64,
}
new_key_type! { struct BindingId; }
use Refresh::{Forced, Toggle, Unchanged};
type BindingInput = (SmolStr, Arc<Expr>, Option<UiValue>);
type BoundExpression = (Arc<Expr>, Option<UiValue>);
type Readers = SmallVec<[(BindingId, usize); 2]>;
impl Computed {
    accessors! {
        pub(crate) fn new(expr: Expr, limit: Option<usize>, span: SourceSpan) -> Self = Self {
            expr, max_string_bytes: limit.unwrap_or(usize::MAX),
            span: limit.map_or(SourceSpan::default(), |_| span),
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
    accessors! {
        fn sources(&self) -> impl Iterator<Item = (PathId, Option<ValueKey>)> + '_ = self.expr.dependencies().map(|path| {
            let key = self.selector.as_ref().filter(|(id, _)| *id == path);
            (path, key.map(|(_, key)| key.clone()))
        });
    }
    fn enqueue(&mut self, id: BindingId, work: &mut Vec<BindingId>, refresh: Refresh) {
        let pending = self.pending.get_or_insert_with(|| {
            work.push(id);
            Unchanged
        });
        *pending = match (*pending, refresh) {
            (Forced, _) | (_, Forced) => Forced,
            (Toggle, Toggle) | (Unchanged, Unchanged) => Unchanged,
            _ => Toggle,
        };
    }
}
impl Subscriptions {
    accessors! {
        fn changed(&mut self, path: PathId, old: &UiValue) -> () = {
            if let Some(readers) = self.paths.get(&path) {
                for &(id, _) in &readers.direct { self.bindings[id].enqueue(id, &mut self.work, Forced); }
                if !readers.selectors.is_empty() {
                    self.selected_before.entry(path).or_insert_with(|| ValueKey::try_from(old).ok());
                }
            }
        };
        fn select(&mut self, path: PathId, before: Option<ValueKey>, value: &UiValue) -> () = {
            let after = ValueKey::try_from(value).ok();
            if before != after && let Some(readers) = self.paths.get(&path) {
                for key in [before, after].into_iter().flatten() {
                    for &(id, _) in readers.selectors.get(&key).into_iter().flatten() {
                        self.bindings[id].enqueue(id, &mut self.work, Toggle);
                    }
                }
            }
        };
        fn settle_selection(&mut self, values: &[UiValue]) -> () = {
            let mut pending = mem::take(&mut self.selected_before);
            for (path, before) in pending.drain() { self.select(path, before, &values[path.0 as usize]); }
            self.selected_before = pending;
        };
        // Flush before replacing a seed so queued deltas describe changes after that seed.
        fn settle_binding(&mut self, expr: &Expr, values: &[UiValue]) -> () = {
            if !self.selected_before.is_empty() && let Some((path, _)) = expr.selector()
                && let Some(before) = self.selected_before.remove(&path) {
                self.select(path, before, &values[path.0 as usize]);
            }
        };
        fn seed(&mut self, id: BindingId, seed: Option<UiValue>) -> () = {
            let binding = &mut self.bindings[id];
            if let Some(value) = seed {
                if let Some(pending) = &mut binding.pending { *pending = Unchanged; }
                binding.previous = Some(value);
            } else if binding.previous.is_none() { binding.enqueue(id, &mut self.work, Forced); }
        };
        fn insert(&mut self, node: NodeId, (prop, (expr, seed)): (SmolStr, BoundExpression), path_count: usize) -> Option<BindingId> = {
            expr.dependencies().all(|path| (path.0 as usize) < path_count).then_some(())?;
            let id = self.bindings.insert(Binding {
                node,
                prop,
                selector: expr.selector(),
                expr,
                readers: SmallVec::new(),
                previous: None,
                pending: None,
                animated: false,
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
            self.seed(id, seed);
            Some(id)
        };
    }
    fn remove_binding(&mut self, id: BindingId) {
        let binding = self.bindings.remove(id).expect("registered binding");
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
            }
        }
    }
}

/// Dense, interned values and their reactive graph.
pub struct DataStore {
    state: StoreState,
    trees: FxHashMap<TreeId, TreeSubscriptions>,
    scratch: EvalScratch,
}
impl Default for DataStore {
    accessors! {
        fn default() -> Self = Self::from_state(StoreState {
            values: vec![I64(0)], locale_revision: Some(None),
            paths: vec![PathState { origin: Token, initialized: true, ..PathState::default() }],
            ..StoreState::default()
        });
    }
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
    pub const INSPECT_COLLECTION_LIMIT: usize = 50;

    accessors! {
        /// Walks paths in interning order. Secret values are represented by `None`.
        pub fn inspect_paths(&self, limit: usize) -> impl Iterator<Item = (PathId, &str, Option<&UiValue>)> =
            self.state.paths.iter().zip(&self.state.values).take(limit.min(Self::INSPECT_COLLECTION_LIMIT))
                .enumerate().filter_map(|(index, (slot, value))| {
                    let id = PathId(index as u32);
                    Some((id, self.resolve_path(id)?, slot.secret.is_none().then_some(value)))
                });
    }

    /// Updates visibility and invalidates readers of the previous public value.
    pub fn set_privacy(&mut self, path: PathId, privacy: PathPrivacy) -> bool {
        let index = path.0 as usize;
        let Some(slot) = self.state.paths.get_mut(index) else {
            return false;
        };
        match (privacy, slot.secret.as_ref()) {
            (PathPrivacy::Secret, None) => {
                let value = self.state.values[index].clone();
                self.write(path, Null);
                self.state.paths[index].secret = Some(value);
            }
            (PathPrivacy::Public, Some(_)) => {
                let value = slot.secret.take().unwrap_or_default();
                self.write(path, value);
            }
            _ => return false,
        }
        true
    }
    accessors! {
        pub fn new() -> Self = Self::default();
        pub fn action_interner(&self) -> &ActionInterner = &self.state.actions;
        pub fn action_interner_mut(&mut self) -> &mut ActionInterner = &mut self.state.actions;
        pub fn find_path(&self, path: &str) -> Option<PathId> = self.state.interner.id(path);
        pub fn resolve_path(&self, id: PathId) -> Option<&str> = self.state.interner.resolve(id);
        pub fn origin(&self, path: PathId) -> Option<PathOrigin> = Some(self.slot(path)?.origin);
        /// Whether edits may write directly to an interned host path.
        pub fn is_host_source(&self, path: PathId) -> bool = self.origin(path) == Some(Host) && self.is_writable(path);
        /// Reads the value through the trusted host API.
        pub fn get(&self, path: PathId) -> Option<&UiValue> =
            self.slot(path)?.secret.as_ref().or_else(|| self.state.values.get(path.0 as usize));
        pub fn privacy(&self, path: PathId) -> Option<PathPrivacy> = Some(match self.slot(path)?.secret {
            Some(_) => PathPrivacy::Secret, None => PathPrivacy::Public,
        });
        pub fn revision(&self, path: PathId) -> Option<u64> = Some(self.slot(path)?.revision);
        pub(crate) fn change_revision(&self) -> u64 = self.state.change_revision;
        fn slot(&self, path: PathId) -> Option<&PathState> = self.state.paths.get(path.0 as usize);
        pub(crate) fn is_initialized(&self, path: PathId) -> bool = self.slot(path).is_some_and(|slot| slot.initialized);
        pub(crate) fn is_writable(&self, path: PathId) -> bool =
            matches!(self.slot(path), Some(slot) if slot.origin != Token && slot.computed.is_none() && slot.secret.is_none());
        pub(crate) fn evaluate(&mut self, expr: &Expr, max_bytes: usize) -> Result<UiValue, fmt::Error> =
            self.state.eval(expr, &mut self.scratch, None, max_bytes);
        pub fn path(&mut self, path: &str) -> PathId = self.find_path(path).unwrap_or_else(|| self.path_with_origin(path, Host));
        pub fn key<T: UiValueCodec>(&mut self, path: &str) -> PathKey<T> = PathKey::new(self.path(path));
        pub fn get_typed<T: UiValueCodec>(&self, key: PathKey<T>) -> Option<T> = self.get(key.id()).and_then(T::decode);
        pub fn set_typed<T: UiValueCodec>(&mut self, key: PathKey<T>, value: T) -> bool = self.set(key.id(), value.encode());
        pub fn set_default(&mut self, path: PathId, default: UiValue) -> () = {
            if !self.is_initialized(path) { self.set(path, default); }
        };
        /// Stages authoring changes without touching subscriptions or retained nodes.
        pub(crate) fn draft(&self) -> Self = Self::from_state(self.state.clone());
        fn from_state(state: StoreState) -> Self = Self {
            state, trees: FxHashMap::default(), scratch: EvalScratch::default(),
        };
        pub(crate) fn publish(&mut self, draft: Self) -> () = {
            let old = mem::replace(&mut self.state, draft.state);
            for (index, (old, new)) in old.values.into_iter().zip(&mut self.state.values).enumerate() {
                if old == *new { *new = old; } else {
                    for tree in self.trees.values_mut() { tree.subs.changed(PathId(index as u32), &old); }
                }
            }
        };
        // Shared declarations live until the last mount releases them.
        pub(crate) fn replace_mount_paths(&mut self, old: &FxHashSet<PathId>, new: &FxHashSet<PathId>) -> SmallVec<[PathId; 4]> = {
            for id in new.difference(old) { self.state.paths[id.0 as usize].mount_refs += 1; }
            old.difference(new).copied().filter(|id| {
                let refs = &mut self.state.paths[id.0 as usize].mount_refs;
                *refs -= 1;
                *refs == 0
            }).collect()
        };
        /// Interns a fully qualified path and declares its origin.
        pub fn path_with_origin(&mut self, path: &str, origin: PathOrigin) -> PathId = {
            let id = self.state.interner.intern(path);
            let index = id.0 as usize;
            if index == self.state.values.len() {
                self.state.values.push(Null);
                self.state.paths.push(PathState::default());
            }
            self.state.paths[index].origin = if token_path(path) { Token } else { origin };
            id
        };
    }
    /// Updates a source and reports whether its value changed. Bindings refresh on the next flush.
    pub fn set(&mut self, path: PathId, value: UiValue) -> bool {
        match self.state.paths.get_mut(path.0 as usize) {
            Some(slot) if slot.computed.is_none() && path != PathId::LOCALE_REV => {
                slot.initialized = true;
                self.write(path, value)
            }
            _ => false,
        }
    }
    accessors! {
        /// Validates the proposed graph before changing any values, edges, or queued work.
        /// The last replacement for a path wins. Removing an expression clears its value.
        pub fn replace_computed(&mut self, replacements: impl IntoIterator<Item = (PathId, Option<Expr>)>) -> Result<(), StoreError> =
            self.replace_computed_internal(replacements.into_iter().map(|(path, expr)| {
                (path, expr.map(|expr| Computed::new(expr, None, SourceSpan::default())))
            }));
    }
    pub(crate) fn replace_computed_internal(
        &mut self,
        replacements: impl IntoIterator<Item = (PathId, Option<Computed>)>,
    ) -> Result<(), StoreError> {
        let mut changes = FxHashMap::default();
        for (path, replacement) in replacements {
            let slot = self.slot(path).ok_or(StoreError::InvalidPath(path))?;
            if slot.computed.as_deref() == replacement.as_ref() {
                changes.remove(&path);
                continue;
            }
            if self.resolve_path(path).is_some_and(is_system_token) {
                return Err(StoreError::InvalidPath(path));
            }
            changes.insert(path, replacement);
        }
        if changes.is_empty() {
            return Ok(());
        }

        let state = &mut self.state;
        let mut dependents = vec![Dependents::new(); state.paths.len()];
        let mut ranks = vec![(0, 0); state.paths.len()];
        let mut ready = Vec::new();
        for (index, slot) in state.paths.iter().enumerate() {
            let id = PathId(index as u32);
            let computed = changes
                .get(&id)
                .map_or(slot.computed.as_deref(), Option::as_ref);
            ranks[index].0 = u32::from(computed.is_some());
            for dep in computed
                .into_iter()
                .flat_map(|compiled| compiled.expr.dependencies())
            {
                let list = dependents
                    .get_mut(dep.0 as usize)
                    .ok_or(StoreError::InvalidPath(dep))?;
                list.push(id);
                ranks[index].1 += 1;
            }
            ready.extend((ranks[index].1 == 0).then_some(index));
        }
        while let Some(index) = ready.pop() {
            let rank = ranks[index].0 + 1;
            for &next in &dependents[index] {
                let (target_rank, remaining) = &mut ranks[next.0 as usize];
                *target_rank = (*target_rank).max(rank);
                *remaining -= 1;
                ready.extend((*remaining == 0).then_some(next.0 as usize));
            }
        }
        if ranks.iter().any(|&(_, remaining)| remaining != 0) {
            return Err(StoreError::Cycle);
        }
        state.dependents = dependents;
        let mut removed = SmallVec::<[PathId; 4]>::new();
        state.derived_work.clear();
        for (index, (slot, (rank, _))) in state.paths.iter_mut().zip(ranks).enumerate() {
            let path = PathId(index as u32);
            slot.rank = rank;
            if let Some(computed) = changes.remove(&path) {
                slot.computed = computed.map(Arc::new);
                slot.queued = slot.computed.is_some();
                slot.initialized &= slot.queued;
                removed.extend((!slot.queued).then_some(path));
            }
            if slot.queued {
                state.derived_work.push(Reverse((rank, path)));
            }
        }
        for path in removed {
            self.write(path, Null);
        }
        Ok(())
    }
    accessors! {
        /// Releases a retired tree's subscriptions and pending binding work.
        pub fn remove_tree(&mut self, tree: TreeId) -> () = {
            self.trees.remove(&tree);
            self.state.tree_inputs.remove(&tree);
        };
        /// Removes all reverse edges for the node in time proportional to its subscriptions.
        pub fn unsubscribe_node(&mut self, tree: TreeId, node: NodeId) -> () = {
            if let Some(TreeSubscriptions { nodes, subs, .. }) = self.trees.get_mut(&tree)
                && let Some(links) = nodes.remove(node) {
                for id in links.bindings { subs.remove_binding(id); }
            }
        };
    }
    /// Replaces the node's bindings. A pre-applied value supersedes queued work for that property.
    pub fn replace_bindings(
        &mut self,
        tree: TreeId,
        node: NodeId,
        bindings: impl IntoIterator<Item = BindingInput>,
    ) {
        let mut incoming: FxHashMap<_, _> = bindings
            .into_iter()
            .map(|(prop, expr, seed)| (prop, (expr, seed)))
            .collect();
        if incoming.is_empty() {
            self.unsubscribe_node(tree, node);
            return;
        }
        let TreeSubscriptions { nodes, subs, .. } = self.trees.entry(tree).or_default();
        let Some(entry) = nodes.entry(node) else {
            return;
        };
        let links = entry.or_default();
        incoming
            .values()
            .for_each(|(expr, _)| subs.settle_binding(expr, &self.state.values));
        links.bindings.retain(|&mut id| {
            let binding = &subs.bindings[id];
            let retained = incoming
                .get(&binding.prop)
                .is_some_and(|(expr, _)| *expr == binding.expr);
            if retained {
                let (_, seed) = incoming.remove(&binding.prop).expect("retained binding");
                subs.seed(id, seed);
            } else {
                subs.remove_binding(id);
            }
            retained
        });
        links.bindings.extend(
            incoming
                .into_iter()
                .filter_map(|input| subs.insert(node, input, self.state.values.len())),
        );
        if links.bindings.is_empty() {
            nodes.remove(node);
        }
    }
    accessors! {
        pub(crate) fn track_mount(&mut self, tree: TreeId, id: NodeId, mount: &Rc<RefCell<MountChanges>>, max_string_bytes: Option<usize>, animated: impl Fn(&str) -> bool) -> () = {
            if let Some(TreeSubscriptions { nodes, subs, .. }) = self.trees.get_mut(&tree)
                && let Some(links) = nodes.get_mut(id) {
                links.mount = Rc::downgrade(mount);
                links.max_string_bytes = max_string_bytes;
                for &id in &links.bindings {
                    let binding = &mut subs.bindings[id];
                    binding.animated = animated(&binding.prop);
                }
            }
        };
        pub fn set_localizer(&mut self, localizer: Option<Box<dyn Localizer>>) -> () = {
            if localizer.is_some() || self.state.localizer.is_some() { self.state.locale_revision = None; }
            self.state.localizer = localizer.map(Rc::from);
        };
        /// Applies UI-local edits and returns host edits and triggers in their original order.
        pub fn drain_actions(&mut self, tree: &mut UiTree) -> Vec<UiAction> =
            tree.drain_actions().filter_map(|action| self.route_action(action)).collect();
        /// Routes one action after any host-owned action consumers have inspected it.
        pub fn route_action(&mut self, action: UiAction) -> Option<UiAction> = match action {
            UiAction::SetPath { path, .. } if self.privacy(path) == Some(PathPrivacy::Secret) => None,
            UiAction::SetPath { path, value, phase, .. } if self.origin(path) != Some(Host) => {
                if self.origin(path) == Some(Local) && (phase != EditPhase::Cancel || value != Null) {
                    self.set(path, value);
                }
                None
            }
            _ => Some(action),
        };
        pub(crate) fn evaluate_derived(&mut self, tree: &mut UiTree) -> usize = {
            self.sync_tree_tokens(tree);
            self.sync_localizer();
            self.sync_tree_language(tree);
            self.settle(None).expect("reactive settling retains bounded values")
        };
        /// Settles shared derived values and patches pending bindings for this tree.
        pub fn flush(&mut self, tree: &mut UiTree) -> FlushStats = {
            let derived = self.evaluate_derived(tree);
            self.flush_bindings(tree, derived)
        };
    }
    accessors! {
        pub(crate) fn settle(&mut self, validate: Option<&FxHashSet<PathId>>) -> Checked<usize> = {
            let mut count = 0;
            while let Some(Reverse((_, path))) = self.state.derived_work.pop() {
                let idx = path.0 as usize;
                let state = &mut self.state;
                state.paths[idx].queued = false;
                let computed = state.paths[idx].computed.as_ref().expect("queued expression");
                let previous = Some(&state.values[idx]);
                let value = state.eval(&computed.expr, &mut self.scratch, previous, computed.max_string_bytes);
                match value {
                    Ok(value) => { self.write(path, value); }
                    Err(_) if validate.is_some_and(|paths| paths.contains(&path)) => {
                        return Err(SandboxLimit::StringBytes.issue(computed.max_string_bytes, computed.span));
                    }
                    // Reactive host updates keep the last successful result and retry on the next change.
                    Err(_) => {}
                }
                count += 1;
            }
            Ok(count)
        };
        pub(crate) fn flush_bindings(&mut self, tree: &mut UiTree, derived_evaluated: usize) -> FlushStats = {
            let mut stats = FlushStats { derived_evaluated, ..FlushStats::default() };
            let finished: SmallVec<[_; 8]> = tree.drain_finished_text_edits().collect();
            let Some(TreeSubscriptions { nodes, subs, .. }) = self.trees.get_mut(&tree.id()) else { return stats };
            subs.settle_selection(&self.state.values);
            for &id in finished
                .into_iter()
                .filter_map(|node| nodes.get(node))
                .flat_map(|links| &links.bindings)
            {
                let binding = &mut subs.bindings[id];
                match (binding.prop.as_str(), binding.pending, &binding.previous) {
                    ("value", None | Some(Unchanged), Some(value)) => {
                        let patched = tree.apply_property(binding.node, "value", value);
                        stats.bindings_patched += usize::from(patched);
                    }
                    ("value", ..) => binding.enqueue(id, &mut subs.work, Forced),
                    _ => {}
                }
            }
            for id in subs.work.drain(..) {
                let Some(binding) = subs.bindings.get_mut(id) else { continue };
                if binding.pending.take() == Some(Unchanged) {
                    continue;
                }
                stats.bindings_evaluated += 1;
                let links = nodes.get(binding.node);
                let max_bytes = links.and_then(|node| node.max_string_bytes).unwrap_or(usize::MAX);
                let Ok(value) = self.state.eval(&binding.expr, &mut self.scratch, binding.previous.as_ref(), max_bytes) else { continue };
                if !binding.animated {
                    stats.bindings_patched +=
                        usize::from(tree.apply_property(binding.node, &binding.prop, &value));
                }
                if binding.previous.as_ref() != Some(&value) {
                    if let Some(mount) = links.and_then(|node| node.mount.upgrade()) {
                        mount
                            .borrow_mut()
                            .update_binding(binding.node, &binding.prop, &value);
                    }
                    binding.previous = Some(value);
                }
            }
            stats
        };
        pub(crate) fn sync_localizer(&mut self) -> () = {
            let state = &mut self.state;
            let localizer = state.localizer.as_deref();
            let revision = localizer.map(Localizer::revision);
            if state.locale_revision.replace(revision) == Some(revision) { return; }
            state.language = Some(localizer.map_or((Direction::Ltr, None), |host| {
                (host.direction(), Some(host.locale().into()))
            }));
            let stamp = state.paths[0].revision.wrapping_add(1);
            self.write(PathId::LOCALE_REV, I64(stamp as i64));
        };
        pub(crate) fn sync_tree_language(&mut self, tree: &mut UiTree) -> () = {
            let Some((direction, locale)) = &self.state.language else { return; };
            let revision = self.state.paths[0].revision;
            let seen = &mut self.trees.entry(tree.id()).or_default().locale_revision;
            if mem::replace(seen, revision) != revision { tree.set_root_language(*direction, locale.clone()); }
        };
        pub(crate) fn sync_tree_tokens(&mut self, tree: &UiTree) -> () = {
            // A shared token reflects the latest input change, not the latest idle flush.
            let (device, motion) = (tree.active_input_device(), tree.reduced_motion());
            let old = self.state.tree_inputs.insert(tree.id(), (device, motion));
            if old.is_none_or(|(last, _)| last != device) {
                let path = self.path(INPUT_DEVICE_PATH);
                self.set(path, Str(device.as_str().into()));
            }
            if old.is_none_or(|(_, last)| last != motion) {
                let path = self.path(REDUCED_MOTION_PATH);
                self.set(path, Bool(motion));
            }
        };
    }
    fn write(&mut self, path: PathId, value: UiValue) -> bool {
        let idx = path.0 as usize;
        let state = &mut self.state;
        if let Some(secret) = &mut state.paths[idx].secret {
            return *secret != value && {
                *secret = value;
                true
            };
        }
        let slot = &mut state.values[idx];
        if *slot == value {
            return false;
        }
        for tree in self.trees.values_mut() {
            tree.subs.changed(path, slot);
        }
        *slot = value;
        state.change_revision = state.change_revision.wrapping_add(1);
        state.paths[idx].revision = state.paths[idx].revision.wrapping_add(1);
        for &next in state.dependents.get(idx).into_iter().flatten() {
            let slot = &mut state.paths[next.0 as usize];
            if !mem::replace(&mut slot.queued, true) {
                state.derived_work.push(Reverse((slot.rank, next)));
            }
        }
        true
    }
}
impl StoreState {
    accessors! {
        fn eval(&self, expr: &Expr, scratch: &mut EvalScratch, previous: Option<&UiValue>, max_bytes: usize) -> Result<UiValue, fmt::Error> =
            expr.evaluate_limited(&self.values, self.localizer.as_deref(), scratch, previous, max_bytes);
    }
}
