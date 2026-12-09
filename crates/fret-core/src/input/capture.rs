use bitflags::bitflags;

use super::{
    ActionId, Capture, CaptureMode, ChangeSource, InputResponse, PointerButton, PointerCapture,
    PointerId, PointerInput, PointerPhase, ScrollSourceId,
    arena::{GestureDelivery, GestureEvent, GestureSpec},
};
use crate::{NodeId, UiTree};

#[derive(Debug, Clone, Copy)]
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
