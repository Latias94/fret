use fret_core::{NodeId, TreeId, UiTree};
use fret_data::{
    patch::{CustomTagSpec, MountDelta, MountedBlueprint},
    schema::PartSpec,
};
use smallvec::SmallVec;

use crate::{CONTROL_SPECS, ControlProjector, ControlSpec, PartId};

/// The authored parts belonging to one custom tag instance.
#[derive(Debug)]
pub struct MountedParts {
    tree: TreeId,
    root: NodeId,
    tag: &'static str,
    spec: &'static [PartSpec],
    bindings: SmallVec<[(PartId, NodeId); 6]>,
    generation: u32,
    live: bool,
}

impl MountedParts {
    /// Resolve parts once for a new instance, including a consumer attached after the first delta.
    pub fn new(
        tree: &UiTree,
        mount: &MountedBlueprint,
        root: NodeId,
        spec: &CustomTagSpec,
    ) -> Self {
        let live = mount.tree_id() == tree.id()
            && mount.is_live_node(root)
            && mount.tag(root) == Some(spec.tag);
        let mut parts = Self {
            tree: tree.id(),
            root,
            tag: spec.tag,
            spec: spec.parts(),
            bindings: SmallVec::new(),
            generation: 0,
            live,
        };
        if live {
            let mut pending: SmallVec<[_; 8]> = owned_children(tree, mount, root).collect();
            while let Some(node) = pending.pop() {
                if boundary(tree, mount, node) != Some(root) {
                    continue;
                }
                parts.update(tree, mount, node);
                pending.extend(owned_children(tree, mount, node));
            }
            parts.bindings.sort_unstable_by_key(|&(_, node)| node);
        }
        parts
    }

    pub fn root(&self) -> NodeId {
        self.root
    }

    pub fn binding_generation(&self) -> u32 {
        self.generation
    }

    pub fn owns(&self, tree: &UiTree, node: NodeId) -> bool {
        self.live
            && self.tree == tree.id()
            && tree.kind(node).is_some()
            && (node == self.root || self.bindings.iter().any(|&(_, bound)| bound == node))
    }

    pub(crate) fn owns_part(&self, tree: &UiTree, node: NodeId, part: Option<PartId>) -> bool {
        self.owns(tree, node)
            && part.map_or(node == self.root, |part| {
                self.bindings.contains(&(part, node))
            })
    }

    pub fn part(&self, part: PartId) -> Option<NodeId> {
        self.nodes(part).next()
    }

    pub fn nodes(&self, part: PartId) -> impl Iterator<Item = NodeId> + '_ {
        self.bindings
            .iter()
            .filter(move |(name, _)| *name == part)
            .map(|&(_, node)| node)
    }

    /// Refresh only changed bindings. Returns whether the instance or its part bindings changed.
    pub fn sync(
        &mut self,
        tree: &mut UiTree,
        mount: &MountedBlueprint,
        delta: &MountDelta,
        projector: &ControlProjector,
    ) -> bool {
        if mount.tree_id() != tree.id() || self.tree != tree.id() {
            return false;
        }
        if !mount.is_live_node(self.root) || mount.tag(self.root) != Some(self.tag) {
            let changed = self.live;
            self.clear(tree, projector);
            return changed;
        }
        let mut changed = !self.live
            || delta.sessions_reset.contains(&self.root)
            || self
                .bindings
                .iter()
                .any(|&(_, node)| delta.sessions_reset.contains(&node));
        self.live = true;
        for &node in delta
            .removed
            .iter()
            .chain(&delta.parts_changed)
            .chain(&delta.spawned)
        {
            if self.update(tree, mount, node) {
                projector.clear(tree, node);
                changed = true;
            }
        }
        for &wrapper in &delta.parts_changed {
            if wrapper == self.root
                || !mount.is_live_node(wrapper)
                || boundary(tree, mount, wrapper) != Some(self.root)
            {
                continue;
            }
            let mut pending: SmallVec<[_; 8]> = owned_children(tree, mount, wrapper).collect();
            while let Some(node) = pending.pop() {
                if self.update(tree, mount, node) {
                    projector.clear(tree, node);
                    changed = true;
                }
                if !is_boundary(mount, node) {
                    pending.extend(owned_children(tree, mount, node));
                }
            }
        }
        if changed {
            self.generation = self.generation.wrapping_add(1);
            self.bindings.sort_unstable_by_key(|&(_, node)| node);
        }
        changed
    }

    fn update(&mut self, tree: &UiTree, mount: &MountedBlueprint, node: NodeId) -> bool {
        let previous = self.bindings.iter().position(|&(_, bound)| bound == node);
        let next = if mount.is_live_node(node) && boundary(tree, mount, node) == Some(self.root) {
            mount
                .part(node)
                .and_then(|name| self.spec.iter().find(|spec| spec.name == name))
                .map(|spec| PartId(spec.name))
        } else {
            None
        };
        if previous.map(|index| self.bindings[index].0) == next {
            return false;
        }
        if let Some(index) = previous {
            self.bindings.swap_remove(index);
        }
        if let Some(part) = next {
            self.bindings.push((part, node));
        }
        true
    }

    pub fn clear(&mut self, tree: &mut UiTree, projector: &ControlProjector) {
        if self.tree != tree.id() || !self.live {
            return;
        }
        self.live = false;
        self.generation = self.generation.wrapping_add(1);
        for (_, node) in self.bindings.drain(..) {
            projector.clear(tree, node);
        }
        projector.clear(tree, self.root);
    }
}

pub(crate) fn owned_children<'a>(
    tree: &'a UiTree,
    mount: &'a MountedBlueprint,
    node: NodeId,
) -> impl Iterator<Item = NodeId> + 'a {
    tree.children(node)
        .iter()
        .copied()
        .filter(|&child| mount.is_live_node(child))
}

pub(crate) fn mounted_spec(mount: &MountedBlueprint, node: NodeId) -> Option<&'static ControlSpec> {
    if !mount.is_live_node(node) {
        return None;
    }
    let tag = mount.tag(node)?;
    let spec = CONTROL_SPECS.iter().find(|spec| spec.tag == tag)?;
    let expected = spec.to_custom_tag_spec();
    mount
        .module()
        .custom_tags()
        .iter()
        .find(|descriptor| descriptor.tag == tag)
        .is_some_and(|descriptor| descriptor.is_compatible_with(&expected))
        .then_some(spec)
}

pub(crate) fn boundary(tree: &UiTree, mount: &MountedBlueprint, node: NodeId) -> Option<NodeId> {
    std::iter::successors(tree.parent(node), |&parent| tree.parent(parent))
        .take_while(|&parent| mount.is_live_node(parent))
        .find(|&parent| is_boundary(mount, parent))
}

fn is_boundary(mount: &MountedBlueprint, node: NodeId) -> bool {
    mount.tag(node).is_some_and(|name| {
        mount
            .module()
            .custom_tags()
            .iter()
            .any(|tag| tag.tag == name && tag.is_part_boundary())
    })
}
