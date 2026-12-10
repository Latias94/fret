use std::collections::{BTreeSet, HashSet, VecDeque};

use fret_core::{NodeId, PathId, TreeId, UiTree};
use fret_data::{DataStore, UiValue, patch::MountedBlueprint, store::BindingSubscriber};
use smol_str::SmolStr;

use crate::{
    skin::{list, object},
    views::{enum_name, node_value},
};

const PATH_LIMIT: usize = 256;
const EDGE_LIMIT: usize = 1024;
const BINDING_LIMIT: usize = 1024;
const DISCOVERY_LIMIT: usize = 4096;

/// Value-free metadata for a path. Private and retired paths have opaque IDs only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReactivePath {
    pub id: PathId,
    pub name: Option<SmolStr>,
    pub redacted: bool,
}

impl ReactivePath {
    pub(crate) fn inspect(store: &DataStore, id: PathId) -> Self {
        let redacted = store.is_diagnostic_redacted(id);
        Self {
            id,
            name: if redacted {
                None
            } else {
                store.resolve_path(id).map(Into::into)
            },
            redacted,
        }
    }

    pub(crate) fn model(&self) -> UiValue {
        object([
            ("id", self.id.0.into()),
            (
                "name",
                self.name.as_deref().map_or(UiValue::Null, UiValue::from),
            ),
            ("redacted", self.redacted.into()),
        ])
    }
}

/// An immediate reactive edge, directed from the read path to its dependent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct ReactiveEdge {
    pub source: PathId,
    pub dependent: PathId,
}

impl ReactiveEdge {
    fn model(self) -> UiValue {
        object([
            ("source", self.source.0.into()),
            ("dependent", self.dependent.0.into()),
        ])
    }
}

/// A direct subscription to a retained node property in the owning tree.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct ReactiveBinding {
    pub path: PathId,
    pub tree: TreeId,
    pub node: NodeId,
    pub property: SmolStr,
}

impl ReactiveBinding {
    fn new(path: PathId, subscriber: BindingSubscriber<'_>) -> Self {
        Self {
            path,
            tree: subscriber.tree,
            node: subscriber.node,
            property: subscriber.property.into(),
        }
    }

    fn model(&self) -> UiValue {
        object([
            ("path", self.path.0.into()),
            ("tree", enum_name(self.tree)),
            ("node", node_value(Some(self.node))),
            ("property", self.property.clone().into()),
        ])
    }
}

/// A bounded snapshot of the store's current dependencies and invalidation edges. Upstream
/// includes reads used for initialization. Downstream follows the store's invalidation graph,
/// where propagation can stop when a derived value stays equal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReactiveEdgeDiagnostic {
    pub roots: Vec<PathId>,
    pub paths: Vec<ReactivePath>,
    pub upstream: Vec<ReactiveEdge>,
    pub downstream: Vec<ReactiveEdge>,
    /// Subscriptions to the roots and their downstream dependents.
    pub subscribers: Vec<ReactiveBinding>,
    /// Additional paths, edges or subscriptions exceeded the inspection budget.
    pub truncated: bool,
}

impl ReactiveEdgeDiagnostic {
    pub fn inspect(store: &DataStore, path: PathId) -> Option<Self> {
        store.origin(path)?;
        Some(Self::from_roots(store, vec![path]))
    }

    fn from_roots(store: &DataStore, roots: Vec<PathId>) -> Self {
        let mut walk = GraphWalk {
            paths: roots.iter().copied().collect(),
            subscribers: Vec::new(),
            truncated: false,
        };
        let upstream = walk.trace(store, &roots, true);
        let downstream = walk.trace(store, &roots, false);
        walk.subscribers.sort_unstable();
        Self {
            roots,
            paths: walk
                .paths
                .into_iter()
                .map(|path| ReactivePath::inspect(store, path))
                .collect(),
            upstream,
            downstream,
            subscribers: walk.subscribers,
            truncated: walk.truncated,
        }
    }

    pub(crate) fn model(&self) -> UiValue {
        object([
            ("roots", list(self.roots.iter().map(|path| path.0.into()))),
            ("paths", list(self.paths.iter().map(ReactivePath::model))),
            (
                "upstream",
                list(self.upstream.iter().copied().map(ReactiveEdge::model)),
            ),
            (
                "downstream",
                list(self.downstream.iter().copied().map(ReactiveEdge::model)),
            ),
            (
                "subscribers",
                list(self.subscribers.iter().map(ReactiveBinding::model)),
            ),
            ("truncated", self.truncated.into()),
        ])
    }
}

struct GraphWalk {
    paths: BTreeSet<PathId>,
    subscribers: Vec<ReactiveBinding>,
    truncated: bool,
}

impl GraphWalk {
    fn trace(&mut self, store: &DataStore, roots: &[PathId], upstream: bool) -> Vec<ReactiveEdge> {
        let mut visited: HashSet<_> = roots.iter().copied().collect();
        let mut pending: VecDeque<_> = roots.iter().copied().collect();
        let mut edges = Vec::new();
        while let Some(path) = pending.pop_front() {
            let Some(info) = store.inspect_path(path) else {
                continue;
            };
            if !upstream {
                for subscriber in info.subscribers {
                    if self.subscribers.len() == BINDING_LIMIT {
                        self.truncated = true;
                        break;
                    }
                    self.subscribers
                        .push(ReactiveBinding::new(path, subscriber));
                }
            }
            let neighbors = if upstream {
                info.dependencies
            } else {
                info.dependents
            };
            for neighbor in neighbors {
                if edges.len() == EDGE_LIMIT
                    || self.paths.len() == PATH_LIMIT && !self.paths.contains(&neighbor)
                {
                    self.truncated = true;
                    break;
                }
                self.paths.insert(neighbor);
                let (source, dependent) = if upstream {
                    (neighbor, path)
                } else {
                    (path, neighbor)
                };
                edges.push(ReactiveEdge { source, dependent });
                if visited.insert(neighbor) {
                    pending.push_back(neighbor);
                }
            }
        }
        edges.sort_unstable();
        edges
    }
}

/// Direct subscriptions of the picked node and their transitive source and dependent paths.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeDependencyTrace {
    pub node: NodeId,
    pub bindings: Vec<ReactiveBinding>,
    pub graph: ReactiveEdgeDiagnostic,
}

impl NodeDependencyTrace {
    /// Use the live subject mount to include active v1 declarations in the dependency graph.
    /// The bounded store scan also finds host subscriptions and anonymous paths.
    pub fn inspect(
        tree: &UiTree,
        store: &DataStore,
        node: NodeId,
        mount: Option<&MountedBlueprint>,
    ) -> Option<Self> {
        tree.kind(node)?;
        let mut seen = HashSet::new();
        let mut pending = VecDeque::new();
        let mut truncated = false;
        let mut roots = BTreeSet::new();
        let mut bindings = Vec::new();
        if let Some(trace) = mount.and_then(|mount| mount.style_trace(tree, store, node)) {
            'properties: for (property, _, _, dependencies) in trace {
                for path in dependencies {
                    if bindings.len() == BINDING_LIMIT
                        || roots.len() == PATH_LIMIT && !roots.contains(&path)
                    {
                        truncated = true;
                        break 'properties;
                    }
                    roots.insert(path);
                    bindings.push(ReactiveBinding {
                        path,
                        tree: tree.id(),
                        node,
                        property: property.into(),
                    });
                    schedule(&mut seen, &mut pending, path);
                }
            }
        }
        let mut named = store
            .inspect_paths(DISCOVERY_LIMIT + 1)
            .map(|(path, _, _)| path);
        loop {
            let path = if let Some(path) = pending.pop_front() {
                path
            } else {
                let Some(path) = named.find(|path| !seen.contains(path)) else {
                    break;
                };
                if seen.len() == DISCOVERY_LIMIT {
                    truncated = true;
                    break;
                }
                seen.insert(path);
                path
            };
            let Some(info) = store.inspect_path(path) else {
                continue;
            };
            for subscriber in info
                .subscribers
                .into_iter()
                .filter(|subscriber| subscriber.tree == tree.id() && subscriber.node == node)
            {
                if bindings.len() == BINDING_LIMIT
                    || roots.len() == PATH_LIMIT && !roots.contains(&path)
                {
                    truncated = true;
                    break;
                }
                roots.insert(path);
                bindings.push(ReactiveBinding::new(path, subscriber));
            }
            // inspect_paths lists named slots only. Anonymous projected paths are reached
            // through their source's outgoing edges, including nested projections.
            for dependent in info.dependents {
                if store.resolve_path(dependent).is_none()
                    && !schedule(&mut seen, &mut pending, dependent)
                {
                    truncated = true;
                    break;
                }
            }
        }
        bindings.sort_unstable();
        bindings.dedup();
        let mut graph = ReactiveEdgeDiagnostic::from_roots(store, roots.into_iter().collect());
        graph.truncated |= truncated;
        Some(Self {
            node,
            bindings,
            graph,
        })
    }

    pub(crate) fn model(&self) -> UiValue {
        object([
            ("node", node_value(Some(self.node))),
            (
                "bindings",
                list(self.bindings.iter().map(ReactiveBinding::model)),
            ),
            ("graph", self.graph.model()),
        ])
    }
}

fn schedule(seen: &mut HashSet<PathId>, pending: &mut VecDeque<PathId>, path: PathId) -> bool {
    if seen.contains(&path) {
        return true;
    }
    if seen.len() == DISCOVERY_LIMIT {
        return false;
    }
    seen.insert(path);
    pending.push_back(path);
    true
}
