use fret_core::{
    AttrChannel, FocusMode, FocusOnPointer, NodeId, PseudoState, TreeId, UiTree,
    input::ControlKeys,
    semantics::{ControlSemantics, Orientation, SemanticsActions},
};
use smallvec::SmallVec;
use smol_str::SmolStr;

use crate::{ControlSpec, MountedParts, PartId, ProjectionSpec};

#[derive(Debug)]
pub struct ControlProjector {
    tree: TreeId,
    channel: AttrChannel,
}

#[derive(Debug, Default)]
pub struct Projection {
    pub pseudo: PseudoState,
    pub state: Option<&'static str>,
    pub active: bool,
    pub scrubbing: bool,
    pub semantics: ControlSemantics,
    pub attrs: SmallVec<[(&'static str, SmolStr); 4]>,
}

impl Projection {
    pub fn attr(&mut self, key: &'static str, value: impl Into<SmolStr>) {
        self.attrs.push((key, value.into()));
    }
}

impl ControlProjector {
    pub fn new(tree: &mut UiTree) -> Self {
        Self::with_channel(tree, "fret.base")
    }

    pub fn with_channel(tree: &mut UiTree, name: &str) -> Self {
        Self {
            tree: tree.id(),
            channel: tree.intern_state_attr_channel(name),
        }
    }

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
        parts.owns_part(tree, node, part) && self.project_rules(tree, node, rules, part, projection)
    }

    pub(crate) fn project_rules(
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

    pub fn configure_activation(
        &self,
        tree: &mut UiTree,
        parts: &MountedParts,
        node: NodeId,
        focus: FocusMode,
        keys: ControlKeys,
    ) -> bool {
        if self.tree != tree.id() || !parts.owns(tree, node) {
            return false;
        }
        activation(tree, node, focus, keys);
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
        if self.tree != tree.id() || !parts.owns(tree, node) {
            return false;
        }
        tree.set_focus_on_pointer(node, policy);
        true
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
        if self.tree != tree.id() {
            return;
        }
        tree.set_control_description_anchor(node, None);
        tree.set_control_semantics(node, None);
        tree.set_control_hidden(node, false);
        tree.clear_state_attr_channel(node, self.channel);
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
