use bitflags::bitflags;

use super::{
    ActionId, Capture, CaptureMode, ChangeSource, InputResponse, PointerButton, PointerCapture,
    PointerId, PointerInput, PointerPhase, ScrollSourceId,
    arena::{
        ArenaCandidateId, AxisDragOptions, GestureDelivery, GestureEvent, GestureId, GestureSpec,
    },
};
use crate::{NodeId, UiTree, behaviors::Interaction};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TouchScroll {
    Pending,
    Active(ScrollSourceId),
}

bitflags! {
    /// Event classes recognized by a capture-phase rule.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct CaptureIntercept: u8 {
        /// Pointer input other than wheel input.
        const POINTER = 1 << 0;
        /// Keyboard input.
        const KEY = 1 << 1;
        /// Wheel scrolling input.
        const WHEEL = 1 << 2;
    }
}

/// A declarative action in the root-to-target capture phase.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CaptureRule {
    /// Event classes that match this rule.
    pub events: CaptureIntercept,
    /// Action triggered at the capturing node before routing continues.
    pub action: Option<ActionId>,
    /// Stops the route at this node when the rule matches.
    pub stop: bool,
}

impl UiTree {
    /// Sets direction and release policy before an axis-drag candidate receives its first sample.
    pub fn configure_axis_drag(
        &mut self,
        gesture: GestureId,
        candidate: ArenaCandidateId,
        options: AxisDragOptions,
    ) -> bool {
        let space = self
            .input
            .arena
            .candidate_registration(gesture, candidate)
            .and_then(|registration| self.node_to_surface(registration.owner.node));
        space.is_some_and(|space| {
            self.input
                .arena
                .configure_axis_drag(gesture, candidate, options, space)
        })
    }

    /// Hands an active descendant pan to a registered edge drag. The controller supplies
    /// the point at which it reached its dismissal edge as the new slop origin.
    pub fn handoff_scroll_pan(
        &mut self,
        gesture: GestureId,
        candidate: ArenaCandidateId,
        edge: [f32; 2],
    ) -> bool {
        let arena = &self.input.arena;
        let Some(sequence) = arena.sequence(gesture).copied() else {
            return false;
        };
        let key = sequence.key;
        let Some(owner) = arena
            .candidate_registration(gesture, candidate)
            .map(|registration| registration.owner)
        else {
            return false;
        };
        if self.occupant_epoch(owner.node) != Some(owner.occupant)
            || !self.can_interact_for_seat(
                sequence.surface,
                sequence.seat,
                owner.node,
                Interaction::Edit,
            )
            || !self
                .capture_for(key.device, key.pointer)
                .is_some_and(|capture| {
                    capture.surface == sequence.surface
                        && capture.touch_scroll == Some(TouchScroll::Active(key.scroll_source()))
                        && self.is_within(capture.spec.target, owner.node)
                })
        {
            return false;
        }
        let Some((from, to)) = self
            .layout_point(owner.node, edge)
            .zip(self.layout_point(owner.node, sequence.last))
        else {
            return false;
        };
        let delta = [to[0] - from[0], to[1] - from[1]];
        let distance = (sequence.last[0] - edge[0]).hypot(sequence.last[1] - edge[1]);
        let events = self
            .input
            .arena
            .handoff_scroll_pan(gesture, candidate, delta, distance);
        self.publish_gesture_events(&events, [0.0; 2]);
        !events.is_empty()
    }

    /// Replaces the node's capture rules in evaluation order. Pass an empty slice to clear them.
    pub fn set_capture_rules(&mut self, id: NodeId, rules: &[CaptureRule]) {
        self.set_node_list(id, rules, |node| &mut node.capture);
    }

    pub(super) fn capture_route(
        &mut self,
        path: &[NodeId],
        event: CaptureIntercept,
        source: ChangeSource,
    ) -> Option<NodeId> {
        for &id in path.iter().rev() {
            let mut index = 0;
            while let Some(rule) = self
                .input
                .nodes
                .get(id)
                .and_then(|node| node.capture.get(index))
                .copied()
            {
                index += 1;
                if rule.events.contains(event) {
                    if let Some(action) = rule.action {
                        self.trigger_id(id, action, source);
                    }
                    if rule.stop {
                        return Some(id);
                    }
                }
            }
        }
        None
    }

    pub(super) fn route_touch_scroll(
        &mut self,
        root: NodeId,
        event: PointerInput<'_>,
        capture: Capture,
        gestures: &[GestureEvent],
    ) -> Option<InputResponse> {
        let PointerInput {
            id,
            point,
            phase: PointerPhase::Move(_),
            ..
        } = event
        else {
            return None;
        };
        if !matches!(id, PointerId::Touch(_)) {
            return None;
        }
        let target = if let Some(TouchScroll::Active(source)) = capture.touch_scroll {
            let target = self
                .touch_pan_target(root, source)
                .unwrap_or(capture.spec.target);
            if target != capture.spec.target {
                let mut next = capture;
                next.spec.target = target;
                next.point = Some(point);
                self.set_capture_for(capture.device, id, Some(next));
            }
            target
        } else {
            let event = gestures.iter().find(|event| {
                matches!(event.delivery, GestureDelivery::Begin { .. })
                    && matches!(event.spec, GestureSpec::ScrollPan { .. })
            })?;
            let sequence = self.input.arena.sequence(event.gesture)?;
            let source = sequence.key.scroll_source();
            let target = self
                .touch_pan_target(root, source)
                .unwrap_or(event.owner.node);
            self.hover_at(root, id, point, None);
            self.set_capture_for(
                capture.device,
                id,
                Some(Capture {
                    spec: PointerCapture {
                        target,
                        button: PointerButton::Primary,
                        ..capture.spec
                    },
                    device: capture.device,
                    seat: capture.seat,
                    surface: root,
                    press: None,
                    touch_scroll: Some(TouchScroll::Active(source)),
                    mode: CaptureMode::Pointer,
                    lock_cursor: capture.lock_cursor,
                    point: Some(point),
                    token: None,
                }),
            );
            target
        };
        Some(InputResponse::routed(Some(target), true))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        NodeKind, NodeStyle,
        layout::{LayoutPass, Length, Overflow, ViewportMetrics},
    };

    #[test]
    fn first_pan_chains_residual_in_the_same_sample() {
        let mut tree = UiTree::new();
        let sized = |height| NodeStyle {
            width: Length::Px(100.0),
            height: Length::Px(height),
            flex_shrink: 0.0,
            ..Default::default()
        };
        let scroller = |height| NodeStyle {
            overflow_y: Overflow::Scroll,
            ..sized(height)
        };
        let root = tree.spawn(NodeKind::Box, scroller(100.0));
        let content = tree.spawn_child(root, NodeKind::Box, sized(200.0)).unwrap();
        let inner = tree
            .spawn_child(content, NodeKind::Box, scroller(60.0))
            .unwrap();
        tree.spawn_child(inner, NodeKind::Box, sized(66.0)).unwrap();
        tree.layout(LayoutPass::new(ViewportMetrics::new([100.0; 2])));
        assert_eq!(tree.scroll_limit(inner), [0.0, 6.0]);

        let finger = PointerId::Touch(1);
        let _ = tree.dispatch(
            root,
            PointerPhase::Down(PointerButton::Primary).at(finger, [10.0, 40.0]),
            Default::default(),
        );
        let _ = tree.dispatch(
            root,
            PointerPhase::Move([0.0, -20.0]).at(finger, [10.0, 20.0]),
            Default::default(),
        );
        assert_eq!(tree.scroll_offset(inner), [0.0, 6.0]);
        assert_eq!(tree.scroll_offset(root), [0.0, 14.0]);
    }
}
