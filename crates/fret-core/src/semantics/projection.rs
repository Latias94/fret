use rustc_hash::FxHashMap;

use crate::{EventKind, NodeId, UiTree};

use super::{A, F, SemanticsNode};

pub(super) const PRESENTATION_FLAGS: F = F::AGENT_HIDDEN.union(F::DEBUG_OVERLAY).union(F::HIDDEN);

/// Resolves semantics against a read-only tree, sharing inherited state between queries.
///
/// Reuse one projection for a batch of node reads. Each visited ancestry edge is resolved
/// once per kind of inheritance, even when queries arrive out of tree order.
#[derive(Debug)]
pub struct SemanticsProjection<'a> {
    tree: &'a UiTree,
    presentation: FxHashMap<NodeId, F>,
    privacy: FxHashMap<NodeId, bool>,
    navigation: FxHashMap<NodeId, A>,
    path: Vec<NodeId>,
}

impl UiTree {
    /// Borrows the host-neutral projection used for incremental accessibility publication.
    pub fn semantics_projection(&self) -> SemanticsProjection<'_> {
        SemanticsProjection {
            tree: self,
            presentation: FxHashMap::default(),
            privacy: FxHashMap::default(),
            navigation: FxHashMap::default(),
            path: Vec::new(),
        }
    }
}

impl SemanticsProjection<'_> {
    /// Applies distinct presentation, physical ownership, and interaction ancestry.
    pub fn flags(&mut self, id: NodeId) -> F {
        let tree = self.tree;
        let presentation = top_down(
            &mut self.path,
            &mut self.presentation,
            id,
            |node| tree.state_parent(node),
            |node, inherited| tree.own_semantic_flags(node) | (inherited & PRESENTATION_FLAGS),
        );
        let secret = top_down(
            &mut self.path,
            &mut self.privacy,
            id,
            |node| tree.parent(node),
            |node, inherited| {
                inherited
                    || tree
                        .authored_semantics(node)
                        .is_some_and(|semantics| semantics.flags.contains(F::SECRET))
            },
        );
        let mut flags = presentation;
        flags.set(F::SECRET, secret);
        flags
    }

    /// Resolves the same node as [`UiTree::semantic_node`] without repeated ancestor walks.
    pub fn node(&mut self, id: NodeId) -> Option<SemanticsNode> {
        let tree = self.tree;
        tree.kind(id)?;
        let flags = self.flags(id);
        tree.resolve_semantic_node(id, flags, || {
            let mut actions = tree.route_parent(id).map_or_else(A::empty, |parent| {
                top_down(
                    &mut self.path,
                    &mut self.navigation,
                    parent,
                    |node| tree.route_parent(node),
                    |node, inherited| {
                        let mut actions = inherited;
                        actions.set(A::SHOW_CONTEXT_MENU, context_menu(tree, node, inherited));
                        if tree
                            .styles
                            .flags
                            .get(node)
                            .is_some_and(|style| style.scrolls())
                        {
                            actions.insert(A::SCROLL_INTO_VIEW);
                        }
                        actions
                    },
                )
            });
            actions.set(A::SHOW_CONTEXT_MENU, context_menu(tree, id, actions));
            actions
        })
    }
}

fn context_menu(tree: &UiTree, id: NodeId, inherited: A) -> bool {
    tree.has_node_event(id, &EventKind::ContextMenu)
        || inherited.contains(A::SHOW_CONTEXT_MENU)
            && !tree
                .styles
                .flags
                .get(id)
                .is_some_and(|style| style.stop_propagation())
}

fn top_down<T: Copy + Default>(
    path: &mut Vec<NodeId>,
    cache: &mut FxHashMap<NodeId, T>,
    id: NodeId,
    parent: impl Fn(NodeId) -> Option<NodeId>,
    step: impl Fn(NodeId, T) -> T,
) -> T {
    let mut node = Some(id);
    let mut value = T::default();
    while let Some(id) = node {
        if let Some(&cached) = cache.get(&id) {
            value = cached;
            break;
        }
        path.push(id);
        node = parent(id);
    }
    while let Some(id) = path.pop() {
        value = step(id, value);
        cache.insert(id, value);
    }
    value
}
