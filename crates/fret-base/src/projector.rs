use std::sync::{Mutex, OnceLock, PoisonError};

use fret_core::{
    AttrChannel, FocusMode, FocusOnPointer, NodeId, OccupantEpoch, OccupantId, PseudoState, TreeId,
    UiTree,
    input::ControlKeys,
    semantics::{ControlSemantics, Orientation, SemanticsActions},
};
use rustc_hash::FxHashMap;
use smallvec::SmallVec;
use smol_str::SmolStr;

use crate::{ControlSpec, MountedParts, PartId, ProjectionSpec};

/// Applies declared control state to live tree nodes in a named attribute channel.
///
/// Independent controllers use [`Self::project_part`] with their [`MountedParts`]
/// so a mount change can clear projections owned by the retiring occupant.
#[derive(Debug)]
pub struct ControlProjector {
    tree: TreeId,
    channel: AttrChannel,
    owned: OnceLock<Mutex<FxHashMap<NodeId, OwnedProjection>>>,
}

#[derive(Debug, Default)]
struct OwnedProjection {
    state: Option<ProjectionOwner>,
    activation: Option<ProjectionOwner>,
    pointer_focus: Option<ProjectionOwner>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ProjectionOwner {
    source: OccupantId,
    target_epoch: OccupantEpoch,
}

impl OwnedProjection {
    fn is_empty(&self) -> bool {
        self.state.is_none() && self.activation.is_none() && self.pointer_focus.is_none()
    }
}

/// Controller state supplied to a root or part's [`ProjectionSpec`].
#[derive(Debug, Default)]
pub struct Projection {
    /// Pseudo-state bits to set within those owned by the rule.
    pub pseudo: PseudoState,
    /// Value for `data-state` when declared by the rule.
    pub state: Option<&'static str>,
    /// Supplies `data-active="true"` while the control is active.
    pub active: bool,
    /// Supplies `data-scrubbing="true"` during a numeric scrub.
    pub scrubbing: bool,
    /// Accessibility payload, with role and pseudo-state ownership set by the rule.
    pub semantics: ControlSemantics,
    /// Explicit state attributes. The rule selects the keys that are published.
    pub attrs: SmallVec<[(&'static str, SmolStr); 4]>,
}

impl Projection {
    /// Adds an explicit value for a declared attribute, overriding its standard fallback.
    pub fn attr(&mut self, key: &'static str, value: impl Into<SmolStr>) {
        self.attrs.push((key, value.into()));
    }
}

impl ControlProjector {
    /// Uses the default `fret.base` state attribute channel on this tree.
    pub fn new(tree: &mut UiTree) -> Self {
        Self::with_channel(tree, "fret.base")
    }

    /// Uses a tree-local channel name. Give each custom control family its own name.
    pub fn with_channel(tree: &mut UiTree, name: &str) -> Self {
        Self {
            tree: tree.id(),
            channel: tree.intern_state_attr_channel(name),
            owned: OnceLock::new(),
        }
    }

    /// Returns the tree-local channel used for contributed state attributes.
    pub fn channel(&self) -> AttrChannel {
        self.channel
    }

    pub(crate) fn project(
        &self,
        tree: &mut UiTree,
        spec: &ControlSpec,
        node: NodeId,
        part: Option<PartId>,
        projection: Projection,
    ) {
        self.project_rules(tree, node, spec.projections, part, projection);
    }

    /// Applies the declared rule for the root (`None`) or named part.
    pub fn project_part(
        &self,
        tree: &mut UiTree,
        parts: &MountedParts,
        rules: &[ProjectionSpec],
        node: NodeId,
        part: Option<PartId>,
        projection: Projection,
    ) -> bool {
        parts.owns_part(tree, node, part)
            && parts.source().is_some_and(|source| {
                self.project_owned(tree, source, node, rules, part, projection)
            })
    }

    pub(crate) fn project_owned(
        &self,
        tree: &mut UiTree,
        source: OccupantId,
        node: NodeId,
        rules: &[ProjectionSpec],
        part: Option<PartId>,
        projection: Projection,
    ) -> bool {
        let Some(target_epoch) = tree.occupant_epoch(node) else {
            return false;
        };
        if !source.is_live_in(tree) || !self.write_projection(tree, node, rules, part, projection) {
            return false;
        }
        let owner = ProjectionOwner {
            source,
            target_epoch,
        };
        self.record(node, |owned| owned.state = Some(owner));
        true
    }

    pub(crate) fn project_rules(
        &self,
        tree: &mut UiTree,
        node: NodeId,
        rules: &[ProjectionSpec],
        part: Option<PartId>,
        projection: Projection,
    ) -> bool {
        if !self.write_projection(tree, node, rules, part, projection) {
            return false;
        }
        if let Some(owned) = self.owned.get() {
            let mut owned = owned.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(previous) = owned.get_mut(&node) {
                previous.state = None;
                if previous.is_empty() {
                    owned.remove(&node);
                }
            }
        }
        true
    }

    fn write_projection(
        &self,
        tree: &mut UiTree,
        node: NodeId,
        rules: &[ProjectionSpec],
        part: Option<PartId>,
        mut projection: Projection,
    ) -> bool {
        let Some(rule) = rules.iter().find(|rule| rule.part == part) else {
            return false;
        };
        if self.tree != tree.id() || tree.kind(node).is_none() {
            return false;
        }
        projection.semantics.role = rule.role;
        projection.semantics.owned = rule.pseudo_states;
        projection.semantics.state = projection.pseudo;
        let orientation = projection.semantics.orientation;
        tree.set_control_semantics(node, Some(projection.semantics));
        let state = tree.pseudo_state(node);
        tree.retain_state_attr_channel(node, self.channel, rule.state_attrs);
        for &key in rule.state_attrs {
            let value = projection
                .attrs
                .iter()
                .find(|(name, _)| *name == key)
                .map(|(_, value)| value.as_str())
                .or_else(|| match key {
                    "data-state" => projection.state,
                    "data-active" => projection.active.then_some("true"),
                    "data-scrubbing" => projection.scrubbing.then_some("true"),
                    "data-disabled" => state.contains(PseudoState::DISABLED).then_some("true"),
                    "data-invalid" => state.contains(PseudoState::INVALID).then_some("true"),
                    "data-orientation" => orientation.map(|orientation| match orientation {
                        Orientation::Horizontal => "horizontal",
                        Orientation::Vertical => "vertical",
                    }),
                    _ => None,
                });
            tree.set_state_attr(node, self.channel, key, value);
        }
        true
    }

    /// Installs focus and activation keys for a live root or part owned by `parts`.
    ///
    /// Returns `false` for a different tree or a stale or unowned target.
    pub fn configure_activation(
        &self,
        tree: &mut UiTree,
        parts: &MountedParts,
        node: NodeId,
        focus: FocusMode,
        keys: ControlKeys,
    ) -> bool {
        if self.tree != tree.id() {
            return false;
        }
        let Some((source, target_epoch)) = parts.projection_occupants(tree, node) else {
            return false;
        };
        activation(tree, node, focus, keys);
        let owner = ProjectionOwner {
            source,
            target_epoch,
        };
        self.record(node, |owned| owned.activation = Some(owner));
        true
    }

    /// Sets the pointer-only focus policy for an owned control root or part.
    pub fn configure_focus_on_pointer(
        &self,
        tree: &mut UiTree,
        parts: &MountedParts,
        node: NodeId,
        policy: FocusOnPointer,
    ) -> bool {
        if self.tree != tree.id() {
            return false;
        }
        let Some((source, target_epoch)) = parts.projection_occupants(tree, node) else {
            return false;
        };
        tree.set_focus_on_pointer(node, policy);
        let owner = ProjectionOwner {
            source,
            target_epoch,
        };
        self.record(node, |owned| {
            owned.pointer_focus = (policy != FocusOnPointer::Default).then_some(owner);
        });
        true
    }

    fn record(&self, node: NodeId, update: impl FnOnce(&mut OwnedProjection)) {
        let mut owned = self
            .owned
            .get_or_init(Mutex::default)
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let current = owned.entry(node).or_default();
        update(current);
        if current.is_empty() {
            owned.remove(&node);
        }
    }

    pub(crate) fn clear_owned(&self, tree: &mut UiTree, source: OccupantId, target: OccupantId) {
        if self.tree != tree.id() || target.tree != self.tree {
            return;
        }
        let Some(owned) = self.owned.get() else {
            return;
        };
        let node = target.node;
        let owner = ProjectionOwner {
            source,
            target_epoch: target.epoch,
        };
        let (state, activation, pointer_focus) = {
            let mut owned = owned.lock().unwrap_or_else(PoisonError::into_inner);
            let Some(current) = owned.get_mut(&node) else {
                return;
            };
            let cleared = (
                current
                    .state
                    .take_if(|previous| *previous == owner)
                    .is_some(),
                current
                    .activation
                    .take_if(|previous| *previous == owner)
                    .is_some(),
                current
                    .pointer_focus
                    .take_if(|previous| *previous == owner)
                    .is_some(),
            );
            if current.is_empty() {
                owned.remove(&node);
            }
            cleared
        };
        if state {
            tree.set_control_semantics(node, None);
            tree.clear_state_attr_channel(node, self.channel);
        }
        if activation {
            tree.set_control_activation(node, false);
            tree.set_control_keys(node, ControlKeys::empty());
            tree.set_control_focus_mode(node, None);
        }
        if pointer_focus {
            tree.set_focus_on_pointer(node, FocusOnPointer::Default);
        }
    }

    pub(crate) fn project_description(
        &self,
        tree: &mut UiTree,
        description: NodeId,
        anchor: Option<NodeId>,
    ) {
        if self.tree == tree.id() {
            tree.set_control_description_anchor(description, anchor);
        }
    }

    pub(crate) fn clear(&self, tree: &mut UiTree, node: NodeId) {
        self.clear_part(tree, node, false);
    }

    pub(crate) fn clear_part(&self, tree: &mut UiTree, node: NodeId, exiting: bool) {
        if self.tree != tree.id() {
            return;
        }
        if let Some(owned) = self.owned.get() {
            owned
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&node);
        }
        tree.set_control_description_anchor(node, None);
        tree.set_control_semantics(node, None);
        tree.set_control_hidden(node, false);
        if !exiting {
            tree.clear_state_attr_channel(node, self.channel);
        }
        tree.set_control_activation(node, false);
        tree.set_control_keys(node, ControlKeys::empty());
        tree.set_control_focus_mode(node, None);
        tree.set_focus_on_pointer(node, FocusOnPointer::Default);
    }
}

pub(crate) fn activation(tree: &mut UiTree, node: NodeId, focus: FocusMode, keys: ControlKeys) {
    tree.set_control_focus_mode(node, Some(focus));
    tree.set_control_activation(node, true);
    tree.set_control_keys(node, keys);
}

pub(crate) fn activatable(writable: bool) -> SemanticsActions {
    if writable {
        SemanticsActions::ACTIVATE
    } else {
        SemanticsActions::empty()
    }
}

#[cfg(test)]
mod tests {
    use fret_core::{NodeKind, NodeStyle, semantics::SemanticsRole};

    use super::*;

    const RULE: ProjectionSpec = ProjectionSpec {
        part: None,
        role: SemanticsRole::Slider,
        pseudo_states: PseudoState::empty(),
        state_attrs: &["data-active"],
    };

    #[test]
    fn retiring_a_target_does_not_clear_its_replacement_projection() {
        let mut tree = UiTree::new();
        let source = tree.spawn(NodeKind::Box, NodeStyle::default());
        let node = tree.spawn(NodeKind::Box, NodeStyle::default());
        tree.append_child(source, node).unwrap();
        let source = tree.occupant_id(source).unwrap();
        let old = tree.occupant_id(node).unwrap();
        let projector = ControlProjector::new(&mut tree);
        assert!(projector.project_owned(
            &mut tree,
            source,
            node,
            &[RULE],
            None,
            Projection::default()
        ));
        tree.retire_occupant(node).unwrap();
        let current = tree.occupant_id(node).unwrap();
        assert!(projector.project_owned(
            &mut tree,
            source,
            node,
            &[RULE],
            None,
            Projection {
                active: true,
                ..Default::default()
            },
        ));
        projector.clear_owned(&mut tree, source, old);
        assert_eq!(tree.state_attr(node, "data-active"), Some("true"));
        assert_eq!(
            tree.semantic_node(node).unwrap().role,
            SemanticsRole::Slider
        );
        projector.clear_owned(&mut tree, source, current);
        assert_eq!(tree.state_attr(node, "data-active"), None);
    }

    #[test]
    fn releasing_a_projection_preserves_a_new_owner_on_the_same_target() {
        let mut tree = UiTree::new();
        let old_owner = tree.spawn(NodeKind::Box, NodeStyle::default());
        let new_owner = tree.spawn(NodeKind::Box, NodeStyle::default());
        let target = tree.spawn(NodeKind::Box, NodeStyle::default());
        let old_owner = tree.occupant_id(old_owner).unwrap();
        let new_owner = tree.occupant_id(new_owner).unwrap();
        let target = tree.occupant_id(target).unwrap();
        let projector = ControlProjector::new(&mut tree);

        for (source, active) in [(old_owner, false), (new_owner, true)] {
            assert!(projector.project_owned(
                &mut tree,
                source,
                target.node,
                &[RULE],
                None,
                Projection {
                    active,
                    ..Default::default()
                },
            ));
        }
        projector.clear_owned(&mut tree, old_owner, target);
        assert_eq!(tree.state_attr(target.node, "data-active"), Some("true"));
        assert_eq!(
            tree.semantic_node(target.node).unwrap().role,
            SemanticsRole::Slider,
        );
        projector.clear_owned(&mut tree, new_owner, target);
        assert_eq!(tree.state_attr(target.node, "data-active"), None);
    }
}
