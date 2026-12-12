//! The node-local part of layout, presentation, and interaction eligibility.

use crate::{
    NodeId, PointerFilter, PseudoState, SeatId, UiTree,
    behaviors::{Interaction, LayerKind},
    layout::Display,
    semantics::SemanticsFlags as Flags,
};

/// Eligibility of one retained node before applying a surface's focus and layer scope.
#[derive(Debug, Clone, Copy)]
pub struct NodeEligibility {
    presentation: Flags,
    aria_hidden: bool,
    pointer_filter: PointerFilter,
    exiting: bool,
    tooltip: bool,
    focus_when_disabled: bool,
    boxless: bool,
}

impl NodeEligibility {
    /// The node participates in paint. Opacity and clips still determine pixel coverage.
    pub fn is_painted(self) -> bool {
        !self.presentation.contains(Flags::HIDDEN)
    }

    /// Checks node-local eligibility for focus. Focus mode and surface scope are checked separately.
    pub fn is_focus_eligible(self) -> bool {
        !self.boxless && self.is_interaction_branch()
    }

    pub(crate) fn is_interaction_branch(self) -> bool {
        self.is_painted()
            && !self.aria_hidden
            && !self.exiting
            && !self.tooltip
            && (!self.is_disabled() || self.focus_when_disabled)
    }

    /// Whether the node's own shape participates in geometric picking.
    /// Disabled nodes remain obstacles but cannot activate or capture.
    pub fn is_pointer_hittable(self) -> bool {
        self.is_pointer_branch()
            && matches!(
                self.pointer_filter,
                PointerFilter::Pass | PointerFilter::Stop | PointerFilter::StopScroll
            )
    }

    /// Checks whether the node's branch can participate in cursor hit testing.
    pub fn is_cursor_visible(self) -> bool {
        self.is_pointer_branch()
    }

    /// A disabled target still occupies geometry from which an enabled ancestor can scroll.
    pub fn is_scroll_passthrough(self) -> bool {
        self.is_pointer_branch()
    }

    /// Checks whether these flags admit this node to accessibility projection.
    pub fn is_a11y_projected(self) -> bool {
        Self::projects_semantics(self.semantic_flags())
    }

    /// Projects flags already resolved for a branch, including ancestor presentation.
    pub fn projects_semantics(flags: Flags) -> bool {
        !flags.intersects(Flags::HIDDEN | Flags::DEBUG_OVERLAY)
    }

    /// Whether a projected semantic node can receive interaction.
    pub fn semantics_allow_interaction(flags: Flags) -> bool {
        Self::projects_semantics(flags) && !flags.contains(Flags::DISABLED)
    }

    pub(crate) fn is_inspectable(self) -> bool {
        self.is_painted() && !self.presentation.contains(Flags::DEBUG_OVERLAY)
    }

    pub(crate) fn is_pointer_branch(self) -> bool {
        self.is_painted()
            && !self.exiting
            && !self.tooltip
            && self.pointer_filter != PointerFilter::IgnoreTree
    }

    pub(crate) fn allows(self, intent: Interaction) -> bool {
        self.is_interaction_branch()
            && match intent {
                Interaction::Pointer => self.is_pointer_branch() && !self.is_disabled(),
                Interaction::Edit => !self.is_read_only() && !self.is_disabled(),
                Interaction::Activate => !self.is_disabled(),
                _ => true,
            }
    }

    pub(crate) fn is_read_only(self) -> bool {
        self.presentation.contains(Flags::READ_ONLY)
    }

    pub(crate) fn is_disabled(self) -> bool {
        self.presentation.contains(Flags::DISABLED)
    }

    pub(crate) fn presentation_flags(self) -> Flags {
        self.presentation
    }

    pub(crate) fn semantic_flags(self) -> Flags {
        let mut flags = self.presentation;
        flags.set(
            Flags::HIDDEN,
            self.exiting || self.aria_hidden || !self.is_painted(),
        );
        flags
    }
}

impl UiTree {
    pub(crate) fn is_presented_on(&self, surface_root: NodeId, node: NodeId) -> bool {
        self.interaction_root(node) == surface_root || self.is_within(node, surface_root)
    }

    /// Whether the node and its presenting ancestors participate in paint.
    pub fn is_painted(&self, node: NodeId) -> bool {
        self.surface_ancestors(node)
            .all(|id| self.eligibility(id).is_painted())
    }

    /// Evaluates node-local presentation, pointer policy, and interaction eligibility.
    pub fn eligibility(&self, id: NodeId) -> NodeEligibility {
        let mut presentation = self
            .authored_semantics(id)
            .map_or(Flags::empty(), |node| node.flags);
        let style = self.styles.flags.get(id);
        if style.is_none_or(|style| style.display() == Display::None)
            || self.layers.is_closed(id)
            || self.layers.is_placement_hidden(id)
            || self.panel_parked_in_flow(id)
        {
            presentation.insert(Flags::HIDDEN);
        }
        let state = self.pseudo_state(id);
        presentation.set(Flags::DISABLED, state.contains(PseudoState::DISABLED));
        presentation.set(Flags::READ_ONLY, state.contains(PseudoState::READ_ONLY));
        NodeEligibility {
            presentation,
            aria_hidden: style.is_some_and(|style| style.aria_hidden()),
            pointer_filter: style.map_or(PointerFilter::IgnoreTree, |style| style.pointer_filter),
            exiting: state.contains(PseudoState::EXITING)
                || self.is_exiting_snapshot(id)
                || self.control_inert(id),
            focus_when_disabled: self.control_focus_when_disabled(id),
            boxless: style.is_some_and(|style| style.display() == Display::Contents),
            tooltip: self.layers.is_layer_root(id)
                && self
                    .layers
                    .layer(id)
                    .is_some_and(|layer| layer.kind == LayerKind::Tooltip && !layer.occlude),
        }
    }

    pub(crate) fn is_text_selection_visible(&self, root: NodeId, id: NodeId) -> bool {
        self.visible_text_seat(root, id).is_some()
    }

    pub(crate) fn visible_text_seat(&self, root: NodeId, id: NodeId) -> Option<SeatId> {
        self.text_selection_seat(root, id)
            .filter(|&seat| self.can_interact_for_seat(root, seat, id, Interaction::Read))
    }
}
