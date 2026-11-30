use bitflags::bitflags;

use super::{
    ActionId, Capture, ChangeSource, InputResponse, PointerButton, PointerCapture, PointerId,
    PointerInput, PointerPhase,
};
use crate::{NodeId, UiTree, behaviors::Interaction, layout::Overflow};

bitflags! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct CaptureIntercept: u8 {
        const POINTER = 1 << 0;
        const KEY = 1 << 1;
        const WHEEL = 1 << 2;
    }
}

/// A declarative action in the root-to-target capture phase.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CaptureRule {
    pub events: CaptureIntercept,
    pub action: Option<ActionId>,
    pub stop: bool,
}

impl UiTree {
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
        event: PointerInput,
        capture: Capture,
    ) -> Option<InputResponse> {
        let PointerInput {
            id,
            point,
            phase: PointerPhase::Move(delta),
        } = event
        else {
            return None;
        };
        if !matches!(id, PointerId::Touch(_)) {
            return None;
        }
        if capture.touch_scroll {
            self.scroll_by(capture.spec.target, delta.map(|v| -v), false);
            return Some(InputResponse::routed(Some(capture.spec.target), true));
        }
        let press = capture.press?;
        if self.selection_edit(capture.spec.target).is_some()
            || self
                .focused()
                .is_some_and(|id| id == press.owner && self.is_text_editing(id))
        {
            return None;
        }
        let offset = [press.point[0] - point[0], press.point[1] - point[1]];
        let distance = offset[0].hypot(offset[1]);
        if !distance.is_finite() || distance <= self.gesture_slop(id) {
            return None;
        }
        let mut scroll = Some(capture.spec.target);
        while let Some(target) = scroll {
            if self.styles[target].overflow == Overflow::Scroll
                && self.can_interact_in(root, target, Interaction::Pointer)
                && self.scroll_by(target, offset, false)
            {
                self.set_capture(
                    id,
                    Some(Capture {
                        spec: PointerCapture {
                            target,
                            button: PointerButton::Primary,
                            ..capture.spec
                        },
                        surface: root,
                        press: None,
                        touch_scroll: true,
                    }),
                );
                return Some(InputResponse::routed(Some(target), true));
            }
            if target == root || self.styles[target].stop_propagation {
                break;
            }
            scroll = self.route_parent(target);
        }
        None
    }
}
