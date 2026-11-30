use bitflags::bitflags;

use super::{
    ActionId, Capture, ChangeSource, InputResponse, PointerButton, PointerCapture, PointerId,
    PointerInput, PointerPhase,
};
use crate::{NodeId, UiTree, behaviors::Interaction};

#[derive(Debug, Clone, Copy)]
pub(super) struct TouchScroll {
    at: f64,
    velocity: [f32; 2],
}

impl TouchScroll {
    fn sample(self, at: f64, delta: [f32; 2]) -> Self {
        let seconds = (at - self.at) as f32;
        let dt = if seconds > 0.0 {
            seconds.clamp(0.004, 0.08)
        } else {
            1.0 / 60.0
        };
        let velocity = if seconds > 0.1 {
            [0.0; 2]
        } else {
            std::array::from_fn(|i| {
                if delta[i].is_finite() {
                    (self.velocity[i] * 0.28 + (delta[i] / dt) * 0.72).clamp(-2400.0, 2400.0)
                } else {
                    0.0
                }
            })
        };
        Self { at, velocity }
    }

    pub(super) fn lift(self, now: f64) -> [f32; 2] {
        if now - self.at < 0.10 {
            self.velocity
        } else {
            [0.0; 2]
        }
    }
}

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
        if let Some(touch) = capture.touch_scroll {
            let delta = delta.map(|v| -v);
            self.touch_scroll(capture.spec.target, delta);
            let sampled = touch.sample(self.input_time(), delta);
            if let Some(capture) = self.input.captures.iter_mut().find(|c| c.spec.id == id) {
                capture.touch_scroll = Some(sampled);
            }
            return Some(InputResponse::routed(Some(capture.spec.target), true));
        }
        let press = capture.press?;
        if press.count > 0
            && self
                .routed_ancestors(root, capture.spec.target)
                .any(|node| {
                    self.selection_edit(node).is_some()
                        || self.input.drag_sources.contains_key(&node)
                        || self
                            .input
                            .nodes
                            .get(node)
                            .is_some_and(|input| input.touch_drag)
                })
        {
            return None;
        }
        let offset = [press.point[0] - point[0], press.point[1] - point[1]];
        let distance = offset[0].hypot(offset[1]);
        if !distance.is_finite() || distance <= self.gesture_slop(id) {
            return None;
        }
        let mut scroll = Some(capture.spec.target);
        let mut fallback = None;
        let mut claimed = None;
        while let Some(target) = scroll {
            if self.styles.flags[target].scrolls()
                && self.can_interact_in(root, target, Interaction::Pointer)
            {
                let moves_axis = self.styles.flags[target]
                    .scroll_axes()
                    .into_iter()
                    .zip(offset)
                    .zip(self.scroll_limit(target))
                    .any(|((enabled, delta), limit)| enabled && delta != 0.0 && limit != 0.0);
                if moves_axis {
                    fallback = fallback.or(Some(target));
                }
                if self.scroll_by(target, offset, false) {
                    claimed = Some((target, true));
                    break;
                }
                if self.scroll_contains(target, offset) {
                    claimed = Some((target, false));
                    break;
                }
            }
            if target == root || self.styles.flags[target].stop_propagation() {
                break;
            }
            scroll = self.route_parent(target);
        }
        if let Some((target, moved)) = claimed.or_else(|| fallback.map(|id| (id, false))) {
            self.stop_scroll_motion(target);
            if !moved {
                self.touch_scroll(target, offset);
            }
            let at = self.input_time();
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
                    touch_scroll: Some(TouchScroll {
                        at,
                        velocity: [0.0; 2],
                    }),
                }),
            );
            return Some(InputResponse::routed(Some(target), true));
        }
        None
    }
}
