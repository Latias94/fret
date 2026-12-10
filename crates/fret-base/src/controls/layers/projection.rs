use fret_core::semantics::HasPopup;

use crate::{
    ControlProjector,
    projector::{Projection, activatable},
};

use super::*;

impl Layers {
    pub(super) fn find_wrapped_trigger(
        &self,
        tree: &UiTree,
        wrapper: Option<NodeId>,
    ) -> Option<OccupantId> {
        if !self.trigger_wrapper || self.retired || self.content.is_none() {
            return None;
        }
        let wrapper = wrapper?;
        let mut pending: SmallVec<[NodeId; 8]> =
            tree.children(wrapper).iter().rev().copied().collect();
        while let Some(node) = pending.pop() {
            if tree.layers().is_layer_root(node) || !tree.is_available(node) {
                continue;
            }
            if tree.focus_mode(node) != fret_core::FocusMode::None
                && tree.eligibility(node).is_focus_eligible()
            {
                return tree.occupant_id(node);
            }
            pending.extend(tree.children(node).iter().rev().copied());
        }
        None
    }

    pub fn project(&self, projector: &ControlProjector, tree: &mut UiTree, control: &ControlState) {
        let writable = control.writable();
        let presented = self.content.is_some_and(|node| layer_live(tree, node));
        if self.kind == ControlKind::Tooltip
            && let Some(content) = self.content
        {
            projector.project_description(
                tree,
                content,
                if self.trigger_wrapper {
                    self.wrapped_trigger.map(|target| target.node)
                } else {
                    control.part(TRIGGER)
                }
                .filter(|_| presented),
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
            if part == TRIGGER && !self.trigger_wrapper && self.kind != ControlKind::Tooltip {
                next.semantics.has_popup = Some(HasPopup::Dialog);
                next.semantics.controls.extend(self.content);
                next.semantics.actions = activatable(writable || self.delegate_open);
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

impl BaseRuntime {
    pub(super) fn sync_wrapped_trigger(&mut self, tree: &mut UiTree, id: ControlId) {
        let control = &mut self.controls[id];
        let wrapper = control.part(TRIGGER);
        let Behavior::Layers(layers) = &mut control.behavior else {
            return;
        };
        let next = layers.find_wrapped_trigger(tree, wrapper);
        let previous = std::mem::replace(&mut layers.wrapped_trigger, next);
        if layers.kind != ControlKind::Tooltip {
            if let Some(old) = previous.filter(|&old| Some(old) != next) {
                self.clear_wrapped_popup(tree, old);
            }
            if let Some(target) = next {
                self.project_decorator_anchor(tree, target.node);
            }
        }
    }

    pub(super) fn clear_wrapped_popup(&mut self, tree: &mut UiTree, target: OccupantId) {
        if !target.is_live_in(tree) {
            return;
        }
        if let Some(owner) = self
            .part_owner(target.node)
            .map(|owner| owner.control)
            .or_else(|| self.control(target.node))
        {
            self.project_synced_control(tree, owner);
        } else {
            tree.set_control_semantics(target.node, None);
            self.project_decorator_anchor(tree, target.node);
        }
    }

    pub(in crate::runtime) fn project_decorator_anchor(&self, tree: &mut UiTree, anchor: NodeId) {
        let wrapped = std::iter::successors(tree.parent(anchor), |&node| tree.parent(node))
            .filter_map(|node| self.part_owner(node).filter(|owner| owner.part == TRIGGER))
            .map(|owner| owner.control)
            .find(|&id| matches!(&self.controls[id].behavior, Behavior::Layers(layers)
                if layers.wrapped_trigger.is_some_and(|target| target.node == anchor && target.is_live_in(tree))));
        let candidates = || self.part_decorators(anchor).iter().copied().chain(wrapped);
        let Some((_, content, open)) = candidates()
            .filter_map(|id| {
                let control = &self.controls[id];
                let Behavior::Layers(overlay) = &control.behavior else {
                    return None;
                };
                let content = control.part(CONTENT)?;
                let priority = match overlay.kind {
                    ControlKind::Popover => 2,
                    ControlKind::HoverCard => 1,
                    ControlKind::Dialog
                    | ControlKind::AlertDialog
                    | ControlKind::Drawer
                    | ControlKind::Sheet
                        if Some(id) == wrapped =>
                    {
                        3
                    }
                    _ => return None,
                };
                let open = overlay.presented(tree);
                Some(((open, priority), content, open))
            })
            .max_by_key(|&(priority, _, _)| priority)
        else {
            return;
        };
        let Some(primary) = tree.semantic_node(anchor) else {
            return;
        };
        let mut controls = primary.controls;
        controls
            .retain(|node| !candidates().any(|id| self.controls[id].part(CONTENT) == Some(*node)));
        controls.push(content);
        let owned = P::OPEN | P::SELECTED | P::CHECKED | P::INVALID;
        let mut state = (tree.pseudo_state(anchor) & owned) - P::OPEN;
        state.set(P::OPEN, open);
        let next = fret_core::semantics::ControlSemantics {
            role: primary.role,
            actions: primary.actions,
            numeric: primary.numeric,
            pressed: primary.pressed,
            orientation: primary.orientation,
            active_descendant: primary.active_descendant,
            live: primary.live,
            level: primary.level,
            position_in_set: primary.position_in_set,
            size_of_set: primary.size_of_set,
            multiselectable: primary.multiselectable,
            properties: primary.properties,
            controls,
            has_popup: Some(HasPopup::Dialog),
            aria_disabled: primary.flags.contains(Flags::DISABLED),
            owned,
            state,
            ..Default::default()
        };
        tree.set_control_semantics(anchor, Some(next));
    }
}
