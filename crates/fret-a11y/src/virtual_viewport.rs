use std::{
    collections::{HashMap, HashSet, hash_map::Entry},
    ops::Range,
};

use accesskit::{Action, Node, NodeId as AccessId, Role};
use fret_core::{
    NodeEligibility, NodeId, OccupantId, UiTree, behaviors::Interaction, layout::RevealAlignment,
};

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
    /// Retained collection node that owns the logical rows.
    pub container: NodeId,
    /// Number of items in the collection, including unrealized rows.
    pub total_count: usize,
    /// Committed range of visible item indices, with an exclusive end.
    pub visible: Range<usize>,
    /// Retained branches that stay exposed, such as column headers or a scrollbar.
    pub fixed_nodes: &'a [NodeId],
    /// The owner's logical accessibility focus, including an item outside the window.
    /// Keep the collection container focused while its focused row is unrealized.
    pub a11y_focused_item: Option<(usize, VirtualItem)>,
}

/// A request for the collection owner to reveal a logical row before settling focus.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct VirtualReveal {
    /// Retained collection that owns the row.
    pub container: NodeId,
    /// Focus or scroll action requested by the accessibility consumer.
    pub action: Action,
    /// Preferred physical horizontal and vertical reveal alignment.
    pub alignment: [RevealAlignment; 2],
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
    items: Vec<WindowItem>,
    keys: HashMap<Box<str>, usize>,
    slots: HashMap<NodeId, usize>,
    fixed_nodes: Vec<NodeId>,
    branches: HashMap<NodeId, Vec<NodeId>>,
    parents: HashMap<NodeId, NodeId>,
}

impl Window {
    fn new(owner: Binding) -> Self {
        Self {
            owner,
            opening: None,
            total_count: 0,
            items: Vec::new(),
            keys: HashMap::new(),
            slots: HashMap::new(),
            fixed_nodes: Vec::new(),
            branches: HashMap::new(),
            parents: HashMap::new(),
        }
    }

    fn stage(
        &mut self,
        tree: &UiTree,
        owner: Binding,
        input: VirtualViewport<'_>,
        mut item_at: impl FnMut(usize) -> Option<VirtualItem>,
        previous: Option<&Self>,
        branch_scratch: &mut Vec<Vec<NodeId>>,
    ) {
        let VirtualViewport {
            container,
            total_count,
            visible,
            fixed_nodes,
            a11y_focused_item,
        } = input;
        self.owner = owner;
        self.opening = opening(tree, container);
        self.total_count = total_count;
        self.items.clear();
        self.keys.clear();
        self.slots.clear();
        self.fixed_nodes.clear();
        self.fixed_nodes.extend_from_slice(fixed_nodes);
        let previous = previous.filter(|old| old.owner == owner && old.opening == self.opening);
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
        // Give the focus pin precedence if the provider supplies it twice.
        let pin_index = pin.as_ref().map(|(index, _)| *index);
        let window = band
            .filter(|&index| Some(index) != pin_index)
            .filter_map(|index| Some((index, item_at(index)?, false)));
        for (index, item, pinned) in pin
            .into_iter()
            .map(|(i, item)| (i, item, true))
            .chain(window)
        {
            let Entry::Vacant(key) = self.keys.entry(item.key) else {
                continue;
            };
            let binding = if let Some(node) = item.node {
                if node == container || !within(tree, node, container) || !is_public(tree, node) {
                    continue;
                }
                let Entry::Vacant(slot) = self.slots.entry(node) else {
                    continue;
                };
                let Some(binding) = Binding::new(tree, node) else {
                    continue;
                };
                slot.insert(self.items.len());
                Some(binding)
            } else {
                None
            };
            let id = previous
                .and_then(|old| {
                    old.keys
                        .get(key.key().as_ref())
                        .map(|&index| &old.items[index])
                })
                .filter(|previous| !previous.revoked)
                .filter(|previous| match (previous.binding, binding) {
                    (Some(old), Some(new)) if old.occupant.node == new.occupant.node => old == new,
                    _ => true,
                })
                .map_or_else(next_exposure, |previous| previous.id);
            key.insert(self.items.len());
            self.items.push(WindowItem {
                index,
                id,
                binding,
                pinned,
                overscan: !visible.contains(&index),
                revoked: false,
            });
        }
        self.rebuild_branches(tree, branch_scratch);
    }

    pub(super) fn items(&self) -> impl Iterator<Item = &WindowItem> {
        ordered_items(&self.items)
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

    fn rebuild_branches(&mut self, tree: &UiTree, scratch: &mut Vec<Vec<NodeId>>) {
        for children in self.branches.values_mut() {
            children.clear();
        }
        self.parents.clear();
        let container = self.owner.occupant.node;
        self.branches
            .entry(container)
            .or_insert_with(|| scratch.pop().unwrap_or_default());
        let admitted = self.fixed_nodes.iter().copied().chain(
            ordered_items(&self.items)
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
                self.branches
                    .entry(parent)
                    .or_insert_with(|| scratch.pop().unwrap_or_default())
                    .push(child);
            }
        }
        self.branches.retain(|&node, children| {
            if node == container || !children.is_empty() {
                true
            } else {
                scratch.push(std::mem::take(children));
                false
            }
        });
    }

    fn mark_dirty(&self, dirty: &mut HashSet<NodeId>) {
        dirty.extend(self.branches.keys().copied());
        dirty.extend(self.slots.keys().copied());
    }

    fn mark_changes(&self, previous: &Self, dirty: &mut HashSet<NodeId>) {
        if self.owner != previous.owner || self.opening != previous.opening {
            previous.mark_dirty(dirty);
            self.mark_dirty(dirty);
            return;
        }
        dirty.insert(self.owner.occupant.node);
        for (current, old) in [(self, previous), (previous, self)] {
            dirty.extend(current.branches.iter().filter_map(|(&parent, children)| {
                (old.branches.get(&parent) != Some(children)).then_some(parent)
            }));
            dirty.extend(current.slots.keys().copied().filter(|&node| {
                self.total_count != previous.total_count || current.slot(node) != old.slot(node)
            }));
        }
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

fn ordered_items(items: &[WindowItem]) -> impl Iterator<Item = &WindowItem> {
    // Admission places the pin first and visits the remainder in index order.
    let (pin, band) = items
        .split_first()
        .filter(|(item, _)| item.pinned)
        .map_or((None, items), |(pin, band)| (Some(pin), band));
    let index = pin.map_or(0, |pin| band.partition_point(|item| item.index < pin.index));
    let (before, after) = band.split_at(index);
    before.iter().chain(pin).chain(after)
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
    scratch: Option<Window>,
    branch_scratch: Vec<Vec<NodeId>>,
}

impl VirtualWindows {
    pub(super) fn set(
        &mut self,
        tree: &UiTree,
        input: VirtualViewport<'_>,
        item_at: impl FnMut(usize) -> Option<VirtualItem>,
    ) {
        let container = input.container;
        let Some(owner) = Binding::new(tree, container) else {
            self.clear(container);
            return;
        };
        let old = self.windows.get(&container);
        let mut next = self.scratch.take().unwrap_or_else(|| Window::new(owner));
        next.stage(tree, owner, input, item_at, old, &mut self.branch_scratch);
        let mut scratch = if old == Some(&next) {
            Some(next)
        } else {
            if let Some(old) = old {
                next.mark_changes(old, &mut self.dirty);
            } else {
                next.mark_dirty(&mut self.dirty);
            }
            self.windows.insert(container, next)
        };
        if let Some(window) = &mut scratch {
            window.keys.clear();
        }
        self.scratch = scratch;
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
                window.rebuild_branches(tree, &mut self.branch_scratch);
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

    pub(super) fn dirty(&self) -> impl Iterator<Item = NodeId> + '_ {
        self.dirty.iter().copied()
    }

    pub(super) fn clear_dirty(&mut self) {
        self.dirty.clear();
    }

    pub(super) fn has_dirty(&self) -> bool {
        !self.dirty.is_empty()
    }

    pub(super) fn item_containing(&self, tree: &UiTree, node: NodeId) -> Option<&WindowItem> {
        if self.windows.is_empty() {
            return None;
        }
        ancestors(tree, node).find_map(|node| self.slot(tree, node).map(|(_, item)| item))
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
        let (key, item) = window
            .keys
            .iter()
            .map(|(key, &index)| (key, &window.items[index]))
            .find(|(_, item)| !item.revoked && item.id == target.item)?;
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
        Some(key)
    }
}
