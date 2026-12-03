use fret_core::{
    AttrChannel, FocusMode, NodeId, PseudoState, UiTree,
    input::ControlKeys,
    semantics::{ControlSemantics, Orientation, SemanticsActions},
};
use smallvec::SmallVec;
use smol_str::SmolStr;

use crate::{ControlSpec, PartId};

#[derive(Debug)]
pub struct ControlProjector {
    channel: AttrChannel,
}

#[derive(Debug, Default)]
pub(crate) struct Projection {
    pub pseudo: PseudoState,
    pub state: Option<&'static str>,
    pub active: bool,
    pub scrubbing: bool,
    pub semantics: ControlSemantics,
    pub(crate) attrs: SmallVec<[(&'static str, SmolStr); 4]>,
}

impl Projection {
    pub fn attr(&mut self, key: &'static str, value: impl Into<SmolStr>) {
        self.attrs.push((key, value.into()));
    }
}

impl ControlProjector {
    pub fn new(tree: &mut UiTree) -> Self {
        Self {
            channel: tree.intern_state_attr_channel("fret.base"),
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
        mut projection: Projection,
    ) {
        let Some(rule) = spec.projections.iter().find(|rule| rule.part == part) else {
            return;
        };
        projection.semantics.role = rule.role;
        projection.semantics.owned = rule.pseudo_states;
        projection.semantics.state = projection.pseudo;
        let orientation = projection.semantics.orientation;
        tree.set_control_semantics(node, Some(projection.semantics));
        let state = tree.pseudo_state(node);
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
    }

    pub(crate) fn clear(&self, tree: &mut UiTree, node: NodeId) {
        tree.set_control_semantics(node, None);
        tree.set_control_hidden(node, false);
        tree.clear_state_attr_channel(node, self.channel);
        tree.set_control_activation(node, false);
        tree.set_control_keys(node, ControlKeys::empty());
    }
}

pub(crate) fn activation(tree: &mut UiTree, node: NodeId, focus: FocusMode, keys: ControlKeys) {
    if tree.focus_mode(node) != focus {
        let _ = tree
            .node_mut(node)
            .and_then(|mut node| node.edit_style(|style| style.focus_mode = focus));
    }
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
