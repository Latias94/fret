//! Fine-grained reactive [`DataStore`] (`ADR-0002`).

use crate::{
    SourceSpan,
    expr::{CompiledExpr as Expr, EvalScratch},
    i18n::Localizer,
    macros::{accessors, data_records},
    patch::MountChanges,
    sandbox::{Checked, SandboxLimit},
    value::{
        INPUT_DEVICE_PATH, MountId, PathId, PathInterner, PathKey, PathOrigin,
        PathOrigin::{Host, Token},
        PathPrivacy, REDUCED_MOTION_PATH, UiValue, UiValueCodec, ValueKey, ValueKind,
        is_system_token, token_path,
    },
};
use UiValue::{Bool, I64, Null, Str};
use fret_core::{
    ActionInterner, EditMode, EditPhase, NodeId, NodeKind, RemovalCursor, TreeId, UiAction, UiTree,
    layout::Direction,
};
use rustc_hash::{FxHashMap, FxHashSet};
use slotmap::{SlotMap, SparseSecondaryMap, new_key_type};
use smallvec::SmallVec;
use smol_str::SmolStr;
use std::{
    cmp::Reverse,
    collections::BinaryHeap,
    fmt, mem,
    sync::{
        Arc, Mutex, PoisonError, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};
use thiserror::Error;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum StoreError {
    #[error("invalid computed path {0:?}")]
    InvalidPath(PathId),
    #[error("computed paths contain a dependency cycle")]
    Cycle,
    #[error("path {0:?} conflicts with an active extern contract")]
    Extern(PathId),
}
static NEXT_ID: AtomicU64 = AtomicU64::new(1);
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct StoreId(u64);

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct MountToken(pub(crate) u64);

struct MountRuntime {
    tree: TreeId,
    namespace: MountId,
    sources: MountSources,
    changes: MountChanges,
    watched: FxHashSet<PathId>,
}

#[derive(Debug, Default)]
pub(crate) struct MountSources {
    pub(crate) definitions: Definitions,
    pub(crate) tokens: FxHashSet<PathId>,
    pub(crate) scoped_tokens: FxHashSet<PathId>,
}

#[derive(Debug, Default)]
pub(crate) struct Definitions {
    pub(crate) externs: Vec<PathId>,
    pub(crate) state: FxHashSet<PathId>,
    pub(crate) computed: FxHashSet<PathId>,
}

#[derive(Debug, Default)]
pub(crate) struct DroppedMounts {
    pending: AtomicBool,
    queue: Mutex<Vec<(MountToken, Vec<NodeId>)>>,
}

impl DroppedMounts {
    pub(crate) fn push(&self, token: MountToken, nodes: impl Iterator<Item = NodeId>) {
        let nodes = nodes.collect();
        let mut queue = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
        queue.push((token, nodes));
        self.pending.store(true, Ordering::Release);
    }

    fn take(&self) -> Vec<(MountToken, Vec<NodeId>)> {
        if !self.pending.load(Ordering::Acquire) {
            return Vec::new();
        }
        let mut queue = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
        self.pending.store(false, Ordering::Relaxed);
        mem::take(&mut *queue)
    }
}

data_records! {
    [Clone, Copy, PartialEq, Eq] pub(crate) struct Extern { pub kind: ValueKind, pub read_only: bool }
    /// Work performed during one call to [`DataStore::flush`].
    [Default, Clone, Copy, PartialEq, Eq] pub struct FlushStats {
        pub derived_evaluated: usize, pub bindings_evaluated: usize, pub bindings_patched: usize,
    }
    // Selector work records match changes relative to the last evaluation or seed.
    [Clone, Copy, PartialEq, Eq] enum Refresh { Forced, Toggle, Unchanged, }
    [Default] struct NodeSubscriptions {
        bindings: SmallVec<[BindingId; 2]>, owner: MountToken, max_string_bytes: Option<usize>,
    }
    [PartialEq] pub(crate) struct Computed { pub expr: Expr, pub max_string_bytes: usize, pub span: SourceSpan }
    [Clone, Default] struct PathState {
        computed: Option<Arc<Computed>>, revision: u64, rank: u32, origin: PathOrigin,
        initialized: bool, queued: bool, secret: Option<UiValue>, extern_refs: Option<(Extern, u32)>,
    }
    [] struct Binding {
        node: NodeId, prop: SmolStr, expr: Arc<Expr>, selector: Option<(PathId, ValueKey)>,
        // Reverse indices in the same order as the expression's static dependencies.
        readers: SmallVec<[usize; 2]>,
        previous: Option<UiValue>, pending: Option<Refresh>, animated: bool, owner: MountToken,
    }
    [Default] struct BindingReaders { direct: Readers, selectors: FxHashMap<ValueKey, Readers> }
    [] struct TreeSubscriptions {
        nodes: SparseSecondaryMap<NodeId, NodeSubscriptions>, subs: Subscriptions, removed: RemovalCursor,
    }
    [Default] struct Subscriptions {
        paths: FxHashMap<PathId, BindingReaders>, bindings: SlotMap<BindingId, Binding>, work: FxHashMap<MountToken, Vec<BindingId>>,
        selected_before: FxHashMap<PathId, Option<ValueKey>>,
    }
    [Clone, Default] struct Environment {
        locale_revision: Option<Option<u64>>, language: Option<(Direction, Option<SmolStr>)>, input_stamps: [u64; 2],
    }
}
type Dependents = SmallVec<[PathId; 2]>;
type Topology = (FxHashSet<PathId>, FxHashMap<PathId, Dependents>);
type Work = BinaryHeap<Reverse<(u32, PathId)>>;
#[derive(Default)]
struct StoreState {
    interner: PathInterner,
    actions: ActionInterner,
    values: Vec<UiValue>,
    paths: Vec<PathState>,
    topology: Topology,
    derived_work: Work,
    localizer: Option<Box<dyn Localizer>>,
    environment: Environment,
}
struct Journal {
    paths: usize,
    actions: usize,
    touched: FxHashMap<PathId, (PathState, UiValue)>,
    topology: Option<Topology>,
    work: Work,
    environment: Environment,
}
new_key_type! { struct BindingId; }
use Refresh::{Forced, Toggle, Unchanged};
type BindingInput = (SmolStr, Arc<Expr>, Option<UiValue>);
type BoundExpression = (Arc<Expr>, Option<UiValue>);
type Readers = SmallVec<[(BindingId, usize); 2]>;

struct RelativeEdit {
    owner: (TreeId, NodeId),
    baseline: UiValue,
    revision: u64,
}

pub(crate) fn next_id() -> u64 {
    NEXT_ID.fetch_add(1, Ordering::Relaxed)
}

impl TreeSubscriptions {
    accessors! {
        fn new(tree: &UiTree) -> Self = Self { nodes: SparseSecondaryMap::new(), subs: Subscriptions::default(), removed: tree.removal_cursor() };
        fn unsubscribe(&mut self, node: NodeId) -> () = {
            if let Some(links) = self.nodes.remove(node) { self.subs.remove_node_bindings(links); }
        };
        fn prune(&mut self, tree: &UiTree) -> () = {
            match tree.drain_removals(&mut self.removed) {
                Ok(removed) => for node in removed {
                    if let Some(links) = self.nodes.remove(node) { self.subs.remove_node_bindings(links); }
                },
                Err(_) => self.nodes.retain(|node, links| {
                    let live = tree.kind(node).is_some();
                    if !live { self.subs.remove_node_bindings(mem::take(links)); }
                    live
                }),
            }
        };
    }
}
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
    fn enqueue(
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
            if let Some((path, _)) = expr.selector() && let Some(before) = self.selected_before.remove(&path) {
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
        fn insert(&mut self, node: NodeId, owner: MountToken, (prop, (expr, seed)): (SmolStr, BoundExpression), path_count: usize) -> Option<BindingId> = {
            expr.dependencies().all(|path| (path.0 as usize) < path_count).then_some(())?;
            let id = self.bindings.insert(Binding {
                node,
                prop,
                selector: expr.selector(),
                expr,
                readers: SmallVec::new(),
                previous: None,
                pending: None,
                animated: false, owner,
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
    fn remove_node_bindings(&mut self, links: NodeSubscriptions) {
        for id in links.bindings {
            self.remove_binding(id);
        }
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
    id: StoreId,
    state: StoreState,
    trees: FxHashMap<TreeId, TreeSubscriptions>,
    relative_edits: FxHashMap<PathId, RelativeEdit>,
    scratch: EvalScratch,
    journal: Option<Journal>,
    mounts: FxHashMap<MountToken, MountRuntime>,
    watches: FxHashMap<PathId, FxHashSet<MountToken>>,
    dropped_mounts: Arc<DroppedMounts>,
}
impl Default for DataStore {
    accessors! {
        fn default() -> Self = Self {
            id: StoreId(next_id()), trees: FxHashMap::default(), scratch: EvalScratch::default(),
            journal: None, mounts: FxHashMap::default(), watches: FxHashMap::default(),
            dropped_mounts: Arc::default(), relative_edits: FxHashMap::default(),
            state: StoreState {
                values: vec![I64(0)], environment: Environment { locale_revision: Some(None), ..Environment::default() },
                paths: vec![PathState { origin: Token, initialized: true, ..PathState::default() }],
                ..StoreState::default()
            },
        };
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
    #[must_use]
    pub fn set_privacy(&mut self, path: PathId, privacy: PathPrivacy) -> bool {
        self.reap_dropped_mounts();
        let index = path.0 as usize;
        let Some(slot) = self.state.paths.get_mut(index) else {
            return false;
        };
        if slot.origin == Token || path == PathId::LOCALE_REV {
            return false;
        }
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
        pub fn id(&self) -> StoreId = self.id;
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
        fn slot(&self, path: PathId) -> Option<&PathState> = self.state.paths.get(path.0 as usize);
        pub(crate) fn is_initialized(&self, path: PathId) -> bool = self.slot(path).is_some_and(|slot| slot.initialized);
        pub(crate) fn is_writable(&self, path: PathId) -> bool =
            self.slot(path).is_some_and(|slot| slot.origin != Token && slot.computed.is_none()
                && slot.secret.is_none() && !slot.extern_refs.is_some_and(|(contract, _)| contract.read_only));
        pub(crate) fn evaluate(&mut self, expr: &Expr, max_bytes: usize) -> Result<UiValue, fmt::Error> =
            self.state.eval(expr, &mut self.scratch, None, max_bytes);
        pub fn path(&mut self, path: &str) -> PathId = self.find_path(path).unwrap_or_else(|| self.path_with_origin(path, Host));
        pub fn key<T: UiValueCodec>(&mut self, path: &str) -> PathKey<T> = PathKey::new(self.path(path));
        pub fn try_key<T: UiValueCodec>(&mut self, path: &str) -> Result<PathKey<T>, StoreError> = {
            self.reap_dropped_mounts();
            if let Some(id) = self.find_path(path) && !self.accepts(id, T::KIND) {
                return Err(StoreError::Extern(id));
            }
            Ok(self.key(path))
        };
        pub fn get_typed<T: UiValueCodec>(&self, key: PathKey<T>) -> Option<T> = self.get(key.id()).and_then(T::decode);
        #[must_use]
        pub fn set_typed<T: UiValueCodec>(&mut self, key: PathKey<T>, value: T) -> bool =
            value.encode().is_some_and(|value| self.set(key.id(), value));
        pub fn set_default(&mut self, path: PathId, default: UiValue) -> () = {
            self.reap_dropped_mounts();
            if !self.is_initialized(path) { let _ = self.set(path, default); }
        };
        pub(crate) fn reset_source(&mut self, path: PathId) -> () = {
            self.touch(path);
            self.state.paths[path.0 as usize].initialized = false;
            self.write(path, Null);
        };
        pub(crate) fn register_extern(&mut self, name: &str, contract: Extern) -> Result<PathId, StoreError> = {
            let path = self.path(name);
            let valid = self.get(path).is_none_or(|v| *v == Null || ValueKind::from(v) == contract.kind);
            self.touch(path);
            let slot = &mut self.state.paths[path.0 as usize];
            let conflict = slot.extern_refs.is_some_and(|(active, _)| active != contract);
            if !valid || conflict || slot.origin != Host || slot.computed.is_some() { return Err(StoreError::Extern(path)); }
            slot.extern_refs.get_or_insert((contract, 0)).1 += 1;
            Ok(path)
        };
        pub(crate) fn release_extern(&mut self, path: PathId) -> () = {
            self.touch(path);
            let external = &mut self.state.paths[path.0 as usize].extern_refs;
            if let Some((_, refs)) = external { *refs -= 1; if *refs == 0 { *external = None; } }
        };
        fn accepts(&self, path: PathId, kind: ValueKind) -> bool = self.slot(path).is_some_and(|slot|
            slot.extern_refs.is_none_or(|(contract, _)| contract.kind == kind));
        /// Interns a fully qualified path and declares its origin.
        pub fn path_with_origin(&mut self, path: &str, origin: PathOrigin) -> PathId = {
            let id = self.state.interner.intern(path);
            let index = id.0 as usize;
            if index == self.state.values.len() {
                self.state.values.push(Null);
                let origin = if token_path(path) { Token } else { origin };
                self.state.paths.push(PathState { origin, ..PathState::default() });
            }
            id
        };
    }
    accessors! {
    /// Updates a source and reports whether its value changed. Bindings refresh on the next flush.
    #[must_use]
    pub fn set(&mut self, path: PathId, value: UiValue) -> bool = {
        self.reap_dropped_mounts();
        if !self.accepts(path, ValueKind::from(&value)) || path == PathId::LOCALE_REV
            || self.state.paths[path.0 as usize].computed.is_some() { return false; }
        if !self.state.paths[path.0 as usize].initialized {
            self.touch(path);
            self.state.paths[path.0 as usize].initialized = true;
        }
        self.write(path, value)
    }; }
    accessors! {
        /// Validates the proposed graph before changing any values, edges, or queued work.
        /// The last replacement for a path wins. Removing an expression clears its value.
        pub fn replace_computed(&mut self, replacements: impl IntoIterator<Item = (PathId, Option<Expr>)>) -> Result<(), StoreError> = {
            self.reap_dropped_mounts();
            self.replace_computed_internal(replacements.into_iter().map(|(path, expr)| {
                (path, expr.map(|expr| Computed::new(expr, None, SourceSpan::default())))
            }))
        };
    }
    accessors! {
        pub(crate) fn replace_computed_internal(&mut self, replacements: impl IntoIterator<Item = (PathId, Option<Computed>)>) -> Result<(), StoreError> = {
            let mut changes = FxHashMap::default();
            for (path, replacement) in replacements {
                let slot = self.slot(path).ok_or(StoreError::InvalidPath(path))?;
                if slot.computed.as_deref() == replacement.as_ref() {
                    changes.remove(&path);
                    continue;
                }
                if self.resolve_path(path).is_some_and(is_system_token) { return Err(StoreError::InvalidPath(path)); }
                if slot.extern_refs.is_some() { return Err(StoreError::Extern(path)); }
                changes.insert(path, replacement);
            }
            if changes.is_empty() { return Ok(()); }

            let expressions: FxHashMap<_, _> = self.state.topology.0.iter().chain(changes.keys())
                .filter_map(|&path| {
                    let expr = changes.get(&path).map_or(self.slot(path)?.computed.as_deref(), Option::as_ref)?;
                    Some((path, expr))
                }).collect();
            let mut dependents = FxHashMap::<_, Dependents>::default();
            let mut ranks = FxHashMap::default();
            let mut ready = Vec::new();
            for (&path, computed) in &expressions {
                let mut remaining = 0;
                for dep in computed.expr.dependencies() {
                    self.slot(dep).ok_or(StoreError::InvalidPath(dep))?;
                    dependents.entry(dep).or_default().push(path);
                    remaining += usize::from(expressions.contains_key(&dep));
                }
                ranks.insert(path, (1, remaining));
                if remaining == 0 { ready.push(path); }
            }
            let mut visited = 0;
            while let Some(path) = ready.pop() {
                visited += 1;
                let rank = ranks[&path].0 + 1;
                for next in dependents.get(&path).into_iter().flatten() {
                    let (target, remaining) = ranks.get_mut(next).expect("computed dependent");
                    *target = (*target).max(rank);
                    *remaining -= 1;
                    if *remaining == 0 { ready.push(*next); }
                }
            }
            if visited != ranks.len() { return Err(StoreError::Cycle); }
            let topology = (expressions.keys().copied().collect(), dependents);
            let old = mem::replace(&mut self.state.topology, topology);
            if let Some(journal) = &mut self.journal { journal.topology.get_or_insert(old); }
            self.state.derived_work.clear();
            for (path, (rank, _)) in ranks {
                self.touch(path);
                let slot = &mut self.state.paths[path.0 as usize];
                slot.rank = rank;
                if let Some(computed) = changes.remove(&path).flatten() {
                    slot.computed = Some(Arc::new(computed));
                    slot.queued = true;
                }
                if slot.queued { self.state.derived_work.push(Reverse((rank, path))); }
            }
            for path in changes.into_keys() {
                self.reset_source(path);
                let slot = &mut self.state.paths[path.0 as usize];
                slot.computed = None;
                slot.queued = false;
            }
            Ok(())
        };
        /// Removes all reverse edges for the node in time proportional to its subscriptions.
        pub fn unsubscribe_node(&mut self, tree: TreeId, node: NodeId) -> () = {
            if let Some(bindings) = self.trees.get_mut(&tree) {
                bindings.unsubscribe(node);
                if bindings.nodes.is_empty() { self.trees.remove(&tree); }
            }
        };
        pub(crate) fn mount_changes(&self, token: MountToken) -> Option<&MountChanges> = Some(&self.mounts.get(&token)?.changes);
        pub(crate) fn mount_changes_mut(&mut self, token: MountToken) -> &mut MountChanges = &mut self.mounts.get_mut(&token).expect("active mount").changes;
        pub(crate) fn mount_sources_mut(&mut self, token: MountToken) -> &mut MountSources = &mut self.mounts.get_mut(&token).expect("active mount").sources;
        pub(crate) fn has_structural_reads(&self, token: MountToken) -> bool = self.mounts.get(&token).is_some_and(|mount| !mount.watched.is_empty());
        fn touch(&mut self, path: PathId) -> () = {
            if let Some(journal) = &mut self.journal { journal.save(&self.state, path); }
        };
        /// Validates edits before notifying binding or structural readers.
        pub(crate) fn transaction<T>(&mut self, operation: impl FnOnce(&mut Self) -> Checked<T>) -> Checked<T> = {
            self.reap_dropped_mounts();
            let state = &mut self.state;
            debug_assert!(self.journal.is_none());
            self.journal = Some(Journal {
                paths: state.paths.len(), actions: state.actions.checkpoint(), work: state.derived_work.clone(),
                environment: state.environment.clone(), touched: FxHashMap::default(), topology: None,
            });
            let result = operation(self);
            let journal = self.journal.take().expect("active store transaction");
            if result.is_err() {
                journal.rollback(&mut self.state);
            } else {
                for (path, (_, old)) in journal.touched {
                    if self.state.values[path.0 as usize] != old { self.notify(path, &old); }
                }
            }
            result
        };
        pub(crate) fn watch(&mut self, token: MountToken, next: FxHashSet<PathId>) -> () = {
            let Some(mount) = self.mounts.get_mut(&token) else { return; };
            for path in mount.watched.difference(&next) {
                if let Some(watches) = self.watches.get_mut(path) {
                    watches.remove(&token);
                    if watches.is_empty() { self.watches.remove(path); }
                }
            }
            for &path in next.difference(&mount.watched) { self.watches.entry(path).or_default().insert(token); }
            mount.watched = next;
        };
        fn notify(&mut self, path: PathId, old: &UiValue) -> () = {
            self.trees.retain(|_, tree| {
                let live = tree.removed.is_live();
                if live { tree.subs.changed(path, old); }
                live
            });
            if let Some(watches) = self.watches.get(&path) {
                for token in watches {
                    if let Some(mount) = self.mounts.get_mut(token) { mount.changes.structural_dirty = true; }
                }
            }
        };
        /// Replaces the node's bindings. A pre-applied value supersedes queued work for that property.
        pub fn replace_bindings(&mut self, tree: &UiTree, node: NodeId, bindings: impl IntoIterator<Item = BindingInput>) -> () = {
            self.reap_dropped_mounts();
            self.replace_owned_bindings(tree, node, bindings, None, |_| false);
        };
        /// Adds missing property bindings while preserving existing subscriptions and queued work.
        pub fn bind_defaults(&mut self, tree: &UiTree, node: NodeId, bindings: impl IntoIterator<Item = BindingInput>) -> () = {
            self.reap_dropped_mounts();
            if tree.kind(node).is_none() { return; }
            let mut bindings = bindings.into_iter().peekable();
            if bindings.peek().is_none() { return; }
            let subscriptions = self.trees.entry(tree.id()).or_insert_with(|| TreeSubscriptions::new(tree));
            subscriptions.prune(tree);
            let TreeSubscriptions { nodes, subs, .. } = subscriptions;
            let Some(entry) = nodes.entry(node) else { return; };
            let links = entry.or_default();
            for (property, expr, seed) in bindings {
                if links.bindings.iter().any(|&id| subs.bindings[id].prop == property) { continue; }
                subs.settle_binding(&expr, &self.state.values);
                links.bindings.extend(subs.insert(node, links.owner, (property, (expr, seed)), self.state.values.len()));
            }
        };
        pub(crate) fn replace_owned_bindings(
            &mut self, tree: &UiTree, node: NodeId, bindings: impl IntoIterator<Item = BindingInput>,
            owner: Option<(MountToken, Option<usize>)>, animated: impl Fn(&str) -> bool,
        ) -> () = {
            if tree.kind(node).is_none() { return; }
            let mut incoming: FxHashMap<_, _> = bindings.into_iter().map(|(prop, expr, seed)| (prop, (expr, seed))).collect();
            // Write limits still apply when the cascade overrides every read binding.
            if incoming.is_empty() && owner.is_none_or(|(_, limit)| limit.is_none())
                && self.trees.get(&tree.id()).and_then(|tree| tree.nodes.get(node)).is_none_or(|node| node.max_string_bytes.is_none()) {
                self.unsubscribe_node(tree.id(), node);
                return;
            }
            let subscriptions = self.trees.entry(tree.id()).or_insert_with(|| TreeSubscriptions::new(tree));
            subscriptions.prune(tree);
            let TreeSubscriptions { nodes, subs, .. } = subscriptions;
            let Some(entry) = nodes.entry(node) else { return; };
            let links = entry.or_default();
            if let Some((mount, limit)) = owner {
                links.owner = mount;
                links.max_string_bytes = limit;
            }
            let owner = links.owner;
            for (expr, _) in incoming.values() { subs.settle_binding(expr, &self.state.values); }
            links.bindings.retain(|&mut id| {
                let binding = &subs.bindings[id];
                if binding.owner == owner && incoming.get(&binding.prop).is_some_and(|(expr, _)| *expr == binding.expr) {
                    let (_, seed) = incoming.remove(&binding.prop).expect("retained binding");
                    subs.seed(id, seed);
                    true
                } else {
                    subs.remove_binding(id);
                    false
                }
            });
            links.bindings.extend(incoming.into_iter().filter_map(|input| subs.insert(node, owner, input, self.state.values.len())));
            for &id in &links.bindings {
                let binding = &mut subs.bindings[id];
                binding.animated = animated(&binding.prop);
            }
            if links.bindings.is_empty() && links.max_string_bytes.is_none() { self.unsubscribe_node(tree.id(), node); }
        };
        pub fn set_localizer(&mut self, localizer: Option<Box<dyn Localizer>>) -> () = {
            if localizer.is_some() || self.state.localizer.is_some() { self.state.environment.locale_revision = None; }
            self.state.localizer = localizer;
        };
        /// Applies UI-local edits and returns host edits and triggers in their original order.
        pub fn drain_actions(&mut self, tree: &mut UiTree) -> Vec<UiAction> =
            {
                let id = tree.id();
                tree.drain_actions().filter_map(|action| self.route_action(id, action)).collect()
            };
        /// Routes one action after any host-owned action consumers have inspected it.
        pub fn route_action(&mut self, tree: TreeId, action: UiAction) -> Option<UiAction> = {
            let UiAction::SetPath { source, path, ref mode, phase, .. } = action else { return Some(action); };
            self.reap_dropped_mounts();
            if !self.is_writable(path) { return None; }
            let host = self.origin(path) == Some(Host);
            match mode {
                EditMode::RelativeDelta(delta) => {
                    if !delta.is_finite() { return None; }
                    if host { return Some(action); }
                    self.route_relative_edit(path, (tree, source), phase, mode);
                }
                EditMode::Absolute(Null) if phase == EditPhase::Cancel => {
                    if host { return Some(action); }
                    self.route_relative_edit(path, (tree, source), phase, mode);
                }
                EditMode::Absolute(value) => {
                    let limit = self.trees.get(&tree).and_then(|tree| tree.nodes.get(source)).and_then(|node| node.max_string_bytes);
                    if limit.is_some_and(|max| !value.strings_fit(max)) || !self.accepts(path, ValueKind::from(value)) { return None; }
                    if host { return Some(action); }
                    if let UiAction::SetPath { mode: EditMode::Absolute(value), .. } = action { let _ = self.set(path, value); }
                }
            }
            None
        };
        pub(crate) fn evaluate_derived(&mut self, tree: &mut UiTree) -> usize = {
            self.reap_dropped_mounts();
            self.sync_tree_tokens(tree);
            self.sync_localizer();
            self.sync_tree_language(tree);
            self.settle(None).expect("reactive settling retains bounded values")
        };
        /// Settles shared derived values and patches pending bindings for this tree.
        pub fn flush(&mut self, tree: &mut UiTree) -> FlushStats = {
            let derived = self.evaluate_derived(tree);
            self.flush_bindings(tree, derived, None)
        };
    }
    accessors! {
        pub(crate) fn settle(&mut self, validate: Option<&FxHashSet<PathId>>) -> Checked<usize> = {
            let mut count = 0;
            while let Some(Reverse((_, path))) = self.state.derived_work.pop() {
                self.touch(path);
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
        pub(crate) fn flush_bindings(&mut self, tree: &mut UiTree, derived_evaluated: usize, owner: Option<MountToken>) -> FlushStats = {
            let mut stats = FlushStats { derived_evaluated, ..FlushStats::default() };
            let Some(bindings) = self.trees.get_mut(&tree.id()) else { return stats };
            bindings.prune(tree);
            if bindings.nodes.is_empty() { self.trees.remove(&tree.id()); return stats; }
            let TreeSubscriptions { nodes, subs, .. } = bindings;
            let finished: SmallVec<[_; 8]> = tree.drain_finished_text_edits(|id| owner.is_none_or(|m| nodes.get(*id).is_some_and(|links| links.owner == m))).collect();
            subs.settle_selection(&self.state.values);
            for &id in finished
                .into_iter()
                .filter_map(|node| nodes.get(node))
                .flat_map(|links| &links.bindings)
            {
                let binding = &mut subs.bindings[id];
                match (binding.prop.as_str(), binding.pending, &binding.previous) {
                    ("value", None | Some(Unchanged), Some(value)) => {
                        let patched = tree.node_mut(binding.node).is_ok_and(|mut node| node.apply_property("value", value));
                        stats.bindings_patched += usize::from(patched);
                    }
                    ("value", ..) => binding.enqueue(id, &mut subs.work, Forced),
                    _ => {}
                }
            }
            let mut promoted = SmallVec::<[_; 2]>::new();
            let mut apply = |work: &mut Vec<BindingId>| for id in work.drain(..) {
                let Some(binding) = subs.bindings.get_mut(id) else { continue };
                if binding.pending.take() == Some(Unchanged) {
                    continue;
                }
                stats.bindings_evaluated += 1;
                let links = nodes.get(binding.node);
                let max_bytes = links.and_then(|node| node.max_string_bytes).unwrap_or(usize::MAX);
                let Ok(value) = self.state.eval(&binding.expr, &mut self.scratch, binding.previous.as_ref(), max_bytes) else { continue };
                if !binding.animated {
                    let introduces_material = binding.prop == "material"
                        && !matches!(tree.kind(binding.node), Some(NodeKind::Custom { .. }));
                    let patched = tree.node_mut(binding.node).is_ok_and(|mut node| node.apply_property(&binding.prop, &value));
                    stats.bindings_patched += usize::from(patched);
                    if patched && introduces_material { promoted.push((binding.node, binding.owner)); }
                }
                if binding.previous.as_ref() != Some(&value) {
                    if let Some(mount) = self.mounts.get_mut(&binding.owner) {
                        mount.changes.update_binding(binding.node, &binding.prop, &value);
                    }
                    binding.previous = Some(value);
                }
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
            stats
        };
        pub(crate) fn sync_localizer(&mut self) -> () = {
            let state = &mut self.state;
            let localizer = state.localizer.as_deref();
            let revision = localizer.map(Localizer::revision);
            if state.environment.locale_revision.replace(revision) == Some(revision) { return; }
            state.environment.language = Some(localizer.map_or((Direction::Ltr, None), |host| {
                (host.direction(), Some(host.locale().into()))
            }));
            let stamp = state.paths[0].revision.wrapping_add(1);
            self.write(PathId::LOCALE_REV, I64(stamp as i64));
        };
        pub(crate) fn sync_tree_language(&mut self, tree: &mut UiTree) -> () = {
            if let Some((direction, locale)) = &self.state.environment.language { tree.set_root_language(*direction, locale.clone()); }
        };
        pub(crate) fn sync_tree_tokens(&mut self, tree: &UiTree) -> () = {
            let tokens = [(INPUT_DEVICE_PATH, tree.input_activity()), (REDUCED_MOTION_PATH, tree.motion_preference_revision())];
            for (index, (name, stamp)) in tokens.into_iter().enumerate() {
                let path = self.path(name);
                if stamp > self.state.environment.input_stamps[index] || !self.is_initialized(path) {
                    self.state.environment.input_stamps[index] = stamp;
                    let value = if index == 0 { Str(tree.active_input_device().as_str().into()) } else { Bool(tree.reduced_motion()) };
                    let _ = self.set(path, value);
                }
            }
        };
    }
    fn route_relative_edit(
        &mut self,
        path: PathId,
        owner: (TreeId, NodeId),
        phase: EditPhase,
        mode: &EditMode,
    ) {
        let Some(revision) = self.revision(path) else {
            return;
        };
        if phase == EditPhase::Begin {
            let Some(baseline) = self.get(path).filter(|value| {
                matches!(value, UiValue::I64(_)) || value.as_f64().is_some_and(f64::is_finite)
            }) else {
                return;
            };
            self.relative_edits.insert(
                path,
                RelativeEdit {
                    owner,
                    baseline: baseline.clone(),
                    revision,
                },
            );
            return;
        }
        let Some(edit) = self
            .relative_edits
            .get(&path)
            .filter(|edit| edit.owner == owner)
        else {
            return;
        };
        if revision != edit.revision {
            self.relative_edits.remove(&path);
            return;
        }
        let value = match phase {
            EditPhase::Cancel => Some(edit.baseline.clone()),
            _ => mode.apply_to(&edit.baseline),
        };
        if phase != EditPhase::Live {
            self.relative_edits.remove(&path);
        }
        if let Some(value) = value {
            let _ = self.set(path, value);
            if let Some(revision) = self.revision(path)
                && let Some(edit) = self.relative_edits.get_mut(&path)
            {
                edit.revision = revision;
            }
        }
    }

    /// Releases a retired tree's mounts, subscriptions, and pending binding work.
    pub fn remove_tree(&mut self, tree: TreeId) {
        self.trees.remove(&tree);
        self.relative_edits.retain(|_, edit| edit.owner.0 != tree);
        let mounts: Vec<_> = self
            .mounts
            .iter()
            .filter_map(|(&token, mount)| (mount.tree == tree).then_some(token))
            .collect();
        for token in mounts {
            self.remove_mount(token);
        }
        self.reap_dropped_mounts();
    }

    pub(crate) fn register_mount(
        &mut self,
        tree: TreeId,
        token: MountToken,
        namespace: &MountId,
    ) -> Option<Weak<DroppedMounts>> {
        self.reap_dropped_mounts();
        if self.mounts.values().any(|mount| {
            let other = &mount.namespace;
            namespace == other || namespace.contains(&other.0) || other.contains(&namespace.0)
        }) {
            return None;
        }
        self.mounts.insert(
            token,
            MountRuntime {
                tree,
                namespace: namespace.clone(),
                sources: MountSources::default(),
                changes: MountChanges::default(),
                watched: FxHashSet::default(),
            },
        );
        Some(Arc::downgrade(&self.dropped_mounts))
    }

    pub(crate) fn remove_mount(&mut self, token: MountToken) -> Option<MountChanges> {
        self.watch(token, FxHashSet::default());
        let mount = self.mounts.remove(&token)?;
        if let Some(tree) = self.trees.get_mut(&mount.tree) {
            tree.subs.work.remove(&token);
        }
        let MountSources {
            definitions,
            tokens,
            scoped_tokens,
        } = mount.sources;
        let Definitions {
            externs,
            state,
            computed,
        } = definitions;
        let _ = self.replace_computed_internal(computed.into_iter().map(|path| (path, None)));
        for path in state.into_iter().chain(tokens).chain(scoped_tokens) {
            self.relative_edits.remove(&path);
            self.reset_source(path);
        }
        for path in externs {
            self.release_extern(path);
        }
        Some(mount.changes)
    }

    fn reap_dropped_mounts(&mut self) {
        if self.journal.is_some() {
            return;
        }
        for (token, nodes) in self.dropped_mounts.take() {
            let Some(mount) = self.mounts.get(&token) else {
                continue;
            };
            let tree = mount.tree;
            if let Some(bindings) = self.trees.get_mut(&tree) {
                for node in nodes {
                    if bindings
                        .nodes
                        .get(node)
                        .is_some_and(|links| links.owner == token)
                    {
                        bindings.unsubscribe(node);
                    }
                }
                if bindings.nodes.is_empty() {
                    self.trees.remove(&tree);
                }
            }
            self.remove_mount(token);
        }
    }

    fn write(&mut self, path: PathId, value: UiValue) -> bool {
        let idx = path.0 as usize;
        if self.get(path) == Some(&value) {
            return false;
        }
        self.touch(path);
        if let Some(secret) = &mut self.state.paths[idx].secret {
            *secret = value;
            return true;
        }
        let old = mem::replace(&mut self.state.values[idx], value);
        if self.journal.is_none() {
            self.notify(path, &old);
        }
        let state = &mut self.state;
        state.paths[idx].revision = state.paths[idx].revision.wrapping_add(1);
        for &next in state.topology.1.get(&path).into_iter().flatten() {
            let idx = next.0 as usize;
            if !state.paths[idx].queued {
                if let Some(journal) = &mut self.journal {
                    journal.save(state, next);
                }
                let slot = &mut state.paths[idx];
                slot.queued = true;
                state.derived_work.push(Reverse((slot.rank, next)));
            }
        }
        true
    }
}
impl Journal {
    fn rollback(self, state: &mut StoreState) {
        state.paths.truncate(self.paths);
        state.values.truncate(self.paths);
        state.interner.truncate(self.paths - 1);
        state.actions.rollback(self.actions);
        for (path, (slot, value)) in self.touched {
            state.paths[path.0 as usize] = slot;
            state.values[path.0 as usize] = value;
        }
        if let Some(topology) = self.topology {
            state.topology = topology;
        }
        state.derived_work = self.work;
        state.environment = self.environment;
    }

    fn save(&mut self, state: &StoreState, path: PathId) {
        let index = path.0 as usize;
        if index < self.paths {
            self.touched
                .entry(path)
                .or_insert_with(|| (state.paths[index].clone(), state.values[index].clone()));
        }
    }
}
impl StoreState {
    accessors! {
        fn eval(&self, expr: &Expr, scratch: &mut EvalScratch, previous: Option<&UiValue>, max_bytes: usize) -> Result<UiValue, fmt::Error> =
            expr.evaluate_limited(&self.values, self.localizer.as_deref(), scratch, previous, max_bytes);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{blueprint::parse_blueprint, patch::mount_blueprint};

    #[test]
    fn retiring_mounts_removes_structural_readers_even_without_bindings() {
        let mut store = DataStore::new();
        let mut left = UiTree::new();
        let mut right = UiTree::new();
        let visible = store.path("visible");
        let source = || parse_blueprint(r#"template Main { if "{visible}" { box; }; }"#).unwrap();
        let a = mount_blueprint(&mut left, &mut store, source(), "Main", None).unwrap();
        let b = mount_blueprint(&mut right, &mut store, source(), "Main", None).unwrap();
        assert!(store.trees.is_empty());
        assert_eq!(store.watches[&visible].len(), 2);

        drop(a);
        store.flush(&mut left);
        assert_eq!(store.mounts.len(), 1);
        assert_eq!(store.watches[&visible].len(), 1);

        store.remove_tree(b.tree_id());
        assert!(store.mounts.is_empty());
        assert!(store.watches.is_empty());
    }
}
