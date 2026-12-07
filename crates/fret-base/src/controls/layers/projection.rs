use fret_core::semantics::HasPopup;

use crate::{
    ControlProjector,
    projector::{Projection, activatable},
};

use super::*;

impl Layers {
    pub fn project(&self, projector: &ControlProjector, tree: &mut UiTree, control: &ControlState) {
        let writable = control.writable();
        let presented = self.content.is_some_and(|node| layer_live(tree, node));
        if self.kind == ControlKind::Tooltip
            && let Some(content) = self.content
        {
            projector.project_description(
                tree,
                content,
                control.part(TRIGGER).filter(|_| presented),
            );
        }
        let projection = || {
            // The open port controls presentation. It does not govern edits inside the overlay.
            let mut pseudo = control.projected_state() - P::READ_ONLY;
            pseudo.set(P::OPEN, presented);
            let mut projection = Projection {
                pseudo,
                state: Some(if self.requested_open {
                    "open"
                } else {
                    "closed"
                }),
                ..Default::default()
            };
            if presented {
                projection.attr("data-presented", "true");
            }
            if self.anchor_hidden {
                projection.attr("data-anchor-hidden", "true");
            }
            if self.at_edge() {
                projection.attr(
                    "data-edge",
                    match self.placement.side {
                        PlacementSide::Above => "top",
                        PlacementSide::Below => "bottom",
                        PlacementSide::Left => "left",
                        PlacementSide::Right => "right",
                    },
                );
            }
            if self.swipe.is_some_and(|swipe| swipe.claimed) {
                projection.attr("data-swiping", "true");
            }
            if let Some(offset) = self.swipe_offset() {
                projection.attr("data-swipe-offset", offset.to_string());
            }
            if self.recovery.is_some() {
                projection.attr("data-swipe-recovering", "true");
            }
            projection
        };
        projector.project(tree, control.spec, control.root, None, projection());
        for binding in &control.parts {
            let part = binding.owner.part;
            let mut next = projection();
            if part == CONTENT && self.requested_open && self.hover.warm_open {
                next.attr("data-instant", "group");
            }
            if part == TRIGGER && self.kind != ControlKind::Tooltip {
                next.semantics.has_popup = Some(HasPopup::Dialog);
                next.semantics.controls.extend(self.content);
                next.semantics.actions =
                    activatable(!self.trigger_wrapper && (writable || self.delegate_open));
            } else if part == AUTHORED_CLOSE {
                let actionable = self.has_exit_event(tree, binding.node, &EventKind::Click);
                next.semantics.actions = activatable(presented && actionable);
                next.pseudo.set(P::DISABLED, !actionable);
            } else if matches!(part, CLOSE | SAFE_ACTION) {
                let delegated = self.has_exit_event(tree, binding.node, &EventKind::Click)
                    || self.content.is_some_and(|content| {
                        self.has_exit_event(tree, content, &EventKind::Dismiss)
                    });
                next.semantics.actions = activatable(presented && (writable || delegated));
                next.pseudo.set(P::DISABLED, !writable && !delegated);
            }
            let spec = if part == TRIGGER && self.trigger_wrapper {
                &ControlSpec {
                    projections: TRIGGER_WRAPPER,
                    ..*control.spec
                }
            } else if part == CONTENT
                && self.kind == ControlKind::Dialog
                && tree
                    .authored_semantics(binding.node)
                    .is_some_and(|node| node.role == Role::AlertDialog)
            {
                &ControlSpec {
                    projections: ALERT_DIALOG.projections,
                    ..*control.spec
                }
            } else {
                control.spec
            };
            projector.project(tree, spec, binding.node, Some(part), next);
        }
    }
}
