use std::{
    collections::{HashMap, HashSet},
    ops::Range,
};

use accesskit::{Action, Node, NodeId as AccessId, Role};
use fret_core::{NodeEligibility, NodeId, OccupantId, UiTree, behaviors::Interaction};

use crate::{
    ExposureIdentity, F, ProjectionScope, ancestors, next_exposure, without_inline_objects,
};

const MAX_ITEMS: usize = 500;
const OVERSCAN: usize = 12;

/// An item supplied by the collection owner at a position in the current order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VirtualItem {
    /// Stable business key within the collection. It must distinguish different items.
    pub key: Box<str>,
    /// Current retained semantic row, a descendant of the container, if mounted.
    pub node: Option<NodeId>,
}

/// The collection owner's committed viewport. Indices are zero-based.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VirtualViewport<'a> {
    pub container: NodeId,
    pub total_count: usize,
    pub visible: Range<usize>,
    /// Retained branches that stay exposed, such as column headers or a scrollbar.
    pub fixed_nodes: &'a [NodeId],
    /// The owner's logical accessibility focus, including an item outside the window.
    /// Keep the collection container focused while its focused row is unrealized.
    pub a11y_focused_item: Option<(usize, VirtualItem)>,
}

/// A request for the collection owner to reveal a logical row before settling focus.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VirtualReveal {
    pub container: NodeId,
    pub action: Action,
    pub(super) address: AccessId,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Binding {
    pub(super) occupant: OccupantId,
    semantics_id: u64,
}

impl Binding {
    fn new(tree: &UiTree, node: NodeId) -> Option<Self> {
        Some(Self {
            occupant: tree.occupant_id(node)?,
            semantics_id: tree.semantics_id(node),
        })
    }

    pub(super) fn is_current(self, tree: &UiTree) -> bool {
        self.occupant.is_live_in(tree) && self.semantics_id == tree.semantics_id(self.occupant.node)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct WindowItem {
    pub(super) index: usize,
    pub(super) key: Box<str>,
    pub(super) id: AccessId,
    pub(super) binding: Option<Binding>,
    pub(super) pinned: bool,
    pub(super) overscan: bool,
    pub(super) revoked: bool,
}

impl WindowItem {
    pub(super) fn stub(&self, owner: Role, count: usize, available: bool) -> Node {
        let mut node = Node::new(match owner {
            Role::Table | Role::Grid => Role::Row,
            Role::Tree => Role::TreeItem,
            Role::ListBox => Role::ListBoxOption,
            _ => Role::ListItem,
        });
        self.place(&mut node, count);
        // Keep the placeholder discoverable beyond the clip while it awaits a retained row.
        node.set_label(format!("Row {}", self.index + 1));
        node.set_live(accesskit::Live::Off);
        if available {
            node.add_action(Action::Focus);
            node.add_action(Action::ScrollIntoView);
        } else {
            node.set_disabled();
        }
        node
    }

    pub(super) fn place(&self, node: &mut Node, count: usize) {
        node.set_position_in_set(self.index);
        if node.role() == Role::Row {
            node.set_row_index(self.index);
        } else {
            node.set_size_of_set(count);
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Window {
    owner: Binding,
    opening: Option<u64>,
    pub(super) total_count: usize,
    pub(super) items: Vec<WindowItem>,
    slots: HashMap<NodeId, usize>,
    fixed_nodes: Vec<NodeId>,
    branches: HashMap<NodeId, Vec<NodeId>>,
    parents: HashMap<NodeId, NodeId>,
}

impl Window {
    fn new(
        tree: &UiTree,
        input: VirtualViewport<'_>,
        mut item_at: impl FnMut(usize) -> Option<VirtualItem>,
        previous: Option<&Self>,
    ) -> Option<Self> {
        let VirtualViewport {
            container,
            total_count,
            visible,
            fixed_nodes,
            a11y_focused_item,
        } = input;
        let owner = Binding::new(tree, container)?;
        let opening = opening(tree, container);
        let prior: HashMap<_, _> = previous
            .filter(|old| old.owner == owner && old.opening == opening)
            .into_iter()
            .flat_map(|window| &window.items)
            .filter(|item| !item.revoked)
            .map(|item| (item.key.as_ref(), item))
            .collect();
        let public = is_public(tree, container);
        let pin = a11y_focused_item.filter(|(index, _)| public && *index < total_count);
        let budget = MAX_ITEMS - usize::from(pin.is_some());
        let visible = visible.start.min(total_count)..visible.end.min(total_count);
        let before = OVERSCAN.min(budget.saturating_sub(visible.len()));
        let start = visible.start.saturating_sub(before);
        let end = visible
            .end
            .saturating_add(OVERSCAN)
            .min(total_count)
            .min(start.saturating_add(budget));
        let band = if visible.is_empty() || !public {
            0..0
        } else {
            start..end
        };
        let mut items = Vec::with_capacity(band.len() + usize::from(pin.is_some()));
        // Give the focus pin precedence if the provider supplies it twice.
        let pin_index = pin.as_ref().map(|(index, _)| *index);
        let window = band
            .filter(|&index| Some(index) != pin_index)
            .filter_map(|index| Some((index, item_at(index)?, false)));
        let mut keys = HashSet::new();
        let mut used_slots = HashSet::new();
        for (index, item, pinned) in pin
            .into_iter()
            .map(|(i, item)| (i, item, true))
            .chain(window)
        {
            if keys.contains(&item.key) {
                continue;
            }
            let binding = match item.node {
                Some(node)
                    if node != container
                        && within(tree, node, container)
                        && is_public(tree, node)
                        && used_slots.insert(node) =>
                {
                    Binding::new(tree, node)
                }
                Some(_) => continue,
                None => None,
            };
            let id = prior
                .get(item.key.as_ref())
                .filter(|previous| match (previous.binding, binding) {
                    (Some(old), Some(new)) if old.occupant.node == new.occupant.node => old == new,
                    _ => true,
                })
                .map_or_else(next_exposure, |previous| previous.id);
            keys.insert(item.key.clone());
            items.push(WindowItem {
                index,
                key: item.key,
                id,
                binding,
                pinned,
                overscan: !visible.contains(&index),
                revoked: false,
            });
        }
        items.sort_unstable_by_key(|item| item.index);
        let slots = items
            .iter()
            .enumerate()
            .filter_map(|(index, item)| Some((item.binding?.occupant.node, index)))
            .collect();
        let mut window = Self {
            owner,
            opening,
            total_count,
            items,
            slots,
            fixed_nodes: fixed_nodes.to_vec(),
            branches: HashMap::new(),
            parents: HashMap::new(),
        };
        window.rebuild_branches(tree);
        Some(window)
    }

    pub(super) fn slot(&self, node: NodeId) -> Option<&WindowItem> {
        self.slots.get(&node).map(|&index| &self.items[index])
    }

    pub(super) fn children(&self, node: NodeId) -> Option<&[NodeId]> {
        self.branches.get(&node).map(Vec::as_slice)
    }

    pub(super) fn branch_for(&self, mut node: NodeId) -> Option<NodeId> {
        while let Some(&parent) = self.parents.get(&node) {
            if parent == self.owner.occupant.node {
                return Some(node);
            }
            node = parent;
        }
        None
    }

    fn allows_child(&self, parent: NodeId, child: NodeId) -> bool {
        self.children(parent).is_none() || self.parents.get(&child) == Some(&parent)
    }

    fn rebuild_branches(&mut self, tree: &UiTree) {
        self.branches.clear();
        self.parents.clear();
        let container = self.owner.occupant.node;
        self.branches.entry(container).or_default();
        let admitted = self.fixed_nodes.iter().copied().chain(
            self.items
                .iter()
                .filter_map(|item| (!item.revoked).then_some(item.binding?.occupant.node)),
        );
        for node in admitted.filter(|&node| within(tree, node, container)) {
            for child in ancestors(tree, node).take_while(|&node| node != container) {
                let Some(parent) = tree.parent(child) else {
                    break;
                };
                if self.parents.insert(child, parent).is_some() {
                    break;
                }
                self.branches.entry(parent).or_default().push(child);
            }
        }
    }

    fn mark_dirty(&self, dirty: &mut HashSet<NodeId>) {
        dirty.extend(self.branches.keys().copied());
        dirty.extend(self.slots.keys().copied());
    }

    fn is_current(&self, tree: &UiTree) -> bool {
        self.owner.is_current(tree) && self.opening == opening(tree, self.owner.occupant.node)
    }

    pub(super) fn describe(&self, node: &mut Node) {
        let count = self.total_count;
        let description = node.description().map_or_else(
            || format!("{count} rows"),
            |description| format!("{description}. {count} rows"),
        );
        node.set_description(without_inline_objects(&description).as_ref());
        if matches!(node.role(), Role::Table | Role::Grid) {
            node.set_row_count(count);
        } else {
            node.set_size_of_set(count);
        }
    }
}

fn within(tree: &UiTree, node: NodeId, container: NodeId) -> bool {
    ancestors(tree, node).any(|node| node == container)
}

fn opening(tree: &UiTree, node: NodeId) -> Option<u64> {
    ancestors(tree, node).find_map(|parent| tree.layer_open_generation(parent))
}

fn is_public(tree: &UiTree, node: NodeId) -> bool {
    let flags = tree.semantic_flags(node);
    NodeEligibility::projects_semantics(flags) && !flags.contains(F::SECRET)
}

#[derive(Debug, Clone, Copy)]
pub(super) struct RevealTarget {
    pub(super) container: NodeId,
    pub(super) item: AccessId,
    pub(super) binding: Option<Binding>,
}

#[derive(Debug, Default)]
pub(super) struct VirtualWindows {
    windows: HashMap<NodeId, Window>,
    dirty: HashSet<NodeId>,
}

impl VirtualWindows {
    pub(super) fn set(
        &mut self,
        tree: &UiTree,
        input: VirtualViewport<'_>,
        item_at: impl FnMut(usize) -> Option<VirtualItem>,
    ) {
        let container = input.container;
        let old = self.windows.get(&container);
        let next = Window::new(tree, input, item_at, old);
        if old == next.as_ref() {
            return;
        }
        self.clear(container);
        if let Some(next) = next {
            next.mark_dirty(&mut self.dirty);
            self.windows.insert(container, next);
        }
    }

    pub(super) fn clear(&mut self, container: NodeId) {
        if let Some(old) = self.windows.remove(&container) {
            old.mark_dirty(&mut self.dirty);
        }
    }

    pub(super) fn enclosing(&self, tree: &UiTree, node: NodeId) -> Option<&Window> {
        if self.windows.is_empty() {
            return None;
        }
        ancestors(tree, node).find_map(|node| self.windows.get(&node))
    }

    pub(super) fn allows_edge(&self, tree: &UiTree, parent: NodeId, child: NodeId) -> bool {
        self.enclosing(tree, parent).is_none_or(|window| {
            window.allows_child(parent, child)
                && window.slot(child).is_none_or(|item| {
                    !item.revoked
                        && item.binding.is_some_and(|binding| binding.is_current(tree))
                        && is_public(tree, child)
                })
        })
    }

    pub(super) fn allows_path(&self, tree: &UiTree, node: NodeId) -> bool {
        self.windows.is_empty()
            || ancestors(tree, node).all(|child| {
                tree.parent(child).is_none_or(|parent| {
                    tree.layers().is_layer_root(child) || self.allows_edge(tree, parent, child)
                })
            })
    }

    /// Retire exposures affected by discrete retained changes before constructing the delta.
    pub(super) fn revoke_stale(&mut self, tree: &UiTree, scope: &ProjectionScope) {
        self.windows.retain(|&container, window| {
            if window.owner.occupant.tree != tree.id() || tree.kind(container).is_none() {
                window.mark_dirty(&mut self.dirty);
                return false;
            }
            let live = window.is_current(tree)
                && is_public(tree, container)
                && scope.presented_root(tree, container).is_some();
            let mut changed = false;
            for item in &mut window.items {
                if !item.revoked
                    && (!live
                        || item.binding.is_some_and(|binding| {
                            let node = binding.occupant.node;
                            !binding.is_current(tree)
                                || !within(tree, node, container)
                                || !is_public(tree, node)
                                || ancestors(tree, node)
                                    .take_while(|&node| node != container)
                                    .any(|node| {
                                        window.parents.get(&node).copied() != tree.parent(node)
                                    })
                        }))
                {
                    item.revoked = true;
                    changed = true;
                }
            }
            if changed {
                window.mark_dirty(&mut self.dirty);
                window.rebuild_branches(tree);
                window.mark_dirty(&mut self.dirty);
            }
            true
        });
    }

    pub(super) fn slot(&self, tree: &UiTree, node: NodeId) -> Option<(&Window, &WindowItem)> {
        let window = self.enclosing(tree, tree.parent(node)?)?;
        let item = window.slot(node)?;
        (!item.revoked).then_some((window, item))
    }

    pub(super) fn take_dirty(&mut self) -> HashSet<NodeId> {
        std::mem::take(&mut self.dirty)
    }

    pub(super) fn has_dirty(&self) -> bool {
        !self.dirty.is_empty()
    }

    pub(super) fn in_item(&self, tree: &UiTree, node: NodeId) -> bool {
        !self.windows.is_empty()
            && ancestors(tree, node).any(|node| self.slot(tree, node).is_some())
    }

    pub(super) fn get(&self, container: NodeId) -> Option<&Window> {
        self.windows.get(&container)
    }

    pub(super) fn is_empty(&self) -> bool {
        self.windows.is_empty()
    }

    pub(super) fn children<'a>(&'a self, tree: &'a UiTree, node: NodeId) -> &'a [NodeId] {
        self.enclosing(tree, node)
            .and_then(|window| window.children(node))
            .unwrap_or_else(|| tree.children(node))
    }

    pub(super) fn rotate_exposures(&mut self) {
        for window in self.windows.values_mut() {
            for item in &mut window.items {
                if !item.revoked {
                    item.id = next_exposure();
                }
            }
        }
    }

    pub(super) fn reveal_key(
        &self,
        tree: &UiTree,
        surface: NodeId,
        scope: &ProjectionScope,
        target: RevealTarget,
        identity: ExposureIdentity,
    ) -> Option<&str> {
        let container = target.container;
        let window = self.windows.get(&container)?;
        let presenting = scope.presented_root(tree, container)?;
        let flags = tree.semantic_flags(container);
        if !window.is_current(tree)
            || !self.allows_path(tree, container)
            || flags.contains(F::SECRET)
            || !NodeEligibility::semantics_allow_interaction(flags)
            || identity
                != ExposureIdentity::current(tree, container, scope.openings[&presenting], flags)?
        {
            return None;
        }
        let owner = if presenting == surface {
            surface
        } else {
            tree.layer_surface(presenting)?
        };
        if !tree.can_interact_in(owner, container, Interaction::Activate) {
            return None;
        }
        let item = window
            .items
            .iter()
            .find(|item| !item.revoked && item.id == target.item)?;
        if item.binding != target.binding || item.binding.is_some() && !item.overscan {
            return None;
        }
        if let Some(binding) = item.binding {
            let node = binding.occupant.node;
            if !binding.is_current(tree)
                || !within(tree, node, container)
                || !self.allows_path(tree, node)
                || !is_public(tree, node)
                || !tree.can_interact_in(owner, node, Interaction::Activate)
            {
                return None;
            }
        }
        Some(&item.key)
    }
}
