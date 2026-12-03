use bitflags::bitflags;

use super::{
    ActionId, Capture, CaptureMode, ChangeSource, InputResponse, PointerButton, PointerCapture,
    PointerId, PointerInput, PointerPhase,
};
use crate::{NodeId, UiTree, behaviors::Interaction};

#[derive(Debug, Clone, Copy)]
pub(super) enum TouchScroll {
    Pending { start: [f32; 2] },
    Active(ScrollSample),
}

impl TouchScroll {
    pub(super) fn lift(self, now: f64) -> Option<[f32; 2]> {
        let Self::Active(sample) = self else {
            return None;
        };
        Some(if now - sample.at < 0.10 {
            sample.velocity
        } else {
            [0.0; 2]
        })
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) struct ScrollSample {
    at: f64,
    velocity: [f32; 2],
}

impl ScrollSample {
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
        let start = match capture.touch_scroll {
            Some(TouchScroll::Active(sample)) => {
                let delta =
                    self.scroll_drag_delta(capture.spec.target, point, delta.map(|v| -v))?;
                self.touch_scroll(capture.spec.target, delta);
                let sampled = sample.sample(self.input_time(), delta);
                if let Some(capture) = self.input.captures.iter_mut().find(|c| c.spec.id == id) {
                    capture.touch_scroll = Some(TouchScroll::Active(sampled));
                }
                return Some(InputResponse::routed(Some(capture.spec.target), true));
            }
            Some(TouchScroll::Pending { start }) => start,
            None => {
                let press = capture.press?;
                if self
                    .routed_ancestors(root, capture.spec.target)
                    .take_while(|&node| !self.styles.flags[node].scrolls())
                    .any(|node| {
                        self.selection_edit(node).is_some()
                            || self.drag_source(node).is_some()
                            || self
                                .input
                                .nodes
                                .get(node)
                                .is_some_and(|input| input.touch_drag)
                    })
                {
                    return None;
                }
                press.point
            }
        };
        let displacement = [start[0] - point[0], start[1] - point[1]];
        let distance = displacement[0].hypot(displacement[1]);
        if !distance.is_finite() || distance <= self.gesture_slop(id) {
            return None;
        }
        let mut scroll = Some(capture.spec.target);
        let mut fallback = None;
        let mut claimed = None;
        while let Some(target) = scroll {
            if self.styles.flags[target].scrolls()
                && self.can_interact_in(root, target, Interaction::Pointer)
                && let Some(offset) = self.scroll_drag_delta(target, point, displacement)
            {
                let moves_axis = self.styles.flags[target]
                    .scroll_axes()
                    .into_iter()
                    .zip(offset)
                    .zip(self.scroll_limit(target))
                    .any(|((enabled, delta), limit)| enabled && delta != 0.0 && limit != 0.0);
                if moves_axis {
                    fallback = fallback.or(Some((target, offset, false)));
                }
                if self.scroll_by(target, offset, false) {
                    claimed = Some((target, offset, true));
                    break;
                }
                if self.scroll_contains(target, offset) {
                    claimed = Some((target, offset, false));
                    break;
                }
            }
            if target == root || self.styles.flags[target].stop_propagation() {
                break;
            }
            scroll = self.route_parent(target);
        }
        if let Some((target, offset, moved)) = claimed.or(fallback) {
            self.stop_scroll_motion(target);
            if !moved {
                self.touch_scroll(target, offset);
            }
            self.hover_at(root, id, point, None);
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
                    touch_scroll: Some(TouchScroll::Active(ScrollSample {
                        at,
                        velocity: [0.0; 2],
                    })),
                    mode: CaptureMode::Pointer,
                    lock_cursor: capture.lock_cursor,
                    point: Some(point),
                    token: None,
                }),
            );
            return Some(InputResponse::routed(Some(target), true));
        }
        None
    }

    fn scroll_drag_delta(
        &self,
        target: NodeId,
        point: [f32; 2],
        [x, y]: [f32; 2],
    ) -> Option<[f32; 2]> {
        let world = self.node_to_surface(target)?;
        let delta = if let Some(affine) = world.affine() {
            let [a, b, c, d, _, _] = affine.inverse(1e-6)?.to_cols_array();
            [a * x + c * y, b * x + d * y]
        } else {
            let from = world.unproject(point)?;
            let to = world.unproject([point[0] + x, point[1] + y])?;
            [to[0] - from[0], to[1] - from[1]]
        };
        let roundoff = f32::EPSILON * delta[0].abs().max(delta[1].abs());
        Some(delta.map(|step| if step.abs() <= roundoff { 0.0 } else { step }))
    }
}
