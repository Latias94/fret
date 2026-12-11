use super::{
    Capture, CaptureMode, DispatchOptions, GestureId, SequencePhase, drag::ActiveTransfer,
};
use crate::{
    NodeId, UiTree,
    behaviors::Interaction,
    layout::scroll::{EdgeScrollOwner, EdgeScrollSequence},
};

const EDGE_ZONE: f32 = 24.0;
const MAX_SPEED: f32 = 720.0;

type EdgeSteps = [Option<(NodeId, f32)>; 2];

impl UiTree {
    pub(crate) fn has_edge_scroll_work(&self) -> bool {
        self.input.arena.transfers().any(|(id, transfer)| {
            Self::drag_edge_route(id, transfer).is_some_and(|(owner, hit, point)| {
                self.edge_scroll_steps(owner, hit, point, false)
                    .iter()
                    .any(Option::is_some)
            })
        }) || self.input.captures.iter().copied().any(|capture| {
            self.capture_edge_route(capture)
                .is_some_and(|(target, point)| {
                    self.edge_scroll_steps(
                        self.capture_edge_owner(capture),
                        target,
                        point,
                        capture.press.is_some(),
                    )
                    .iter()
                    .any(Option::is_some)
                })
        })
    }

    pub(crate) fn tick_edge_scroll(&mut self, dt: f32) -> bool {
        if dt <= 0.0 {
            return false;
        }
        let mut changed = false;
        for id in self.transfer_ids() {
            let Some((owner, hit, point)) = self
                .input
                .arena
                .transfer(id)
                .and_then(|transfer| Self::drag_edge_route(id, transfer))
            else {
                continue;
            };
            if self.apply_edge_scroll(owner, hit, point, dt, false) {
                changed = true;
                if let Some(position) = self
                    .input
                    .arena
                    .transfer_mut(id)
                    .and_then(|transfer| transfer.position.as_mut())
                {
                    if position.has_custom_policy() {
                        position.needs_rehit = true;
                    } else {
                        self.reconcile_transfer_over(id, point, DispatchOptions::default());
                    }
                }
            }
        }
        for index in 0..self.input.captures.len() {
            let capture = self.input.captures[index];
            if let Some((target, point)) = self.capture_edge_route(capture)
                && self.apply_edge_scroll(
                    self.capture_edge_owner(capture),
                    target,
                    point,
                    dt,
                    capture.press.is_some(),
                )
            {
                changed = true;
                if capture.press.is_some() {
                    self.refresh_text_selection_point(
                        target,
                        (capture.device, capture.spec.id),
                        point,
                    );
                }
            }
        }
        changed
    }

    pub(super) fn retire_edge_scroll_gesture(&mut self, id: GestureId) {
        self.retire_edge_scroll_owners(|owner| owner.sequence == EdgeScrollSequence::Gesture(id));
    }

    pub(super) fn retire_edge_scroll_capture(&mut self, capture: Capture) {
        let owner = self.capture_edge_owner(capture);
        self.retire_edge_scroll_owners(|candidate| candidate == owner);
    }

    fn drag_edge_route(
        id: GestureId,
        transfer: &ActiveTransfer,
    ) -> Option<(EdgeScrollOwner, NodeId, [f32; 2])> {
        let position = transfer.position?;
        transfer.session.is_live().then_some((
            EdgeScrollOwner {
                root: transfer.root,
                sequence: EdgeScrollSequence::Gesture(id),
            },
            position.hit?,
            position.point,
        ))
    }

    fn capture_edge_owner(&self, capture: Capture) -> EdgeScrollOwner {
        let pointer = capture.spec.id;
        let button = capture.spec.button;
        let gesture = match capture.mode {
            CaptureMode::GestureEdit(id, _) => Some(id),
            _ => self
                .input
                .arena
                .legacy_id_for(capture.surface, capture.device, pointer, button),
        };
        EdgeScrollOwner {
            root: capture.surface,
            sequence: gesture.map_or(
                EdgeScrollSequence::Capture(capture.device, pointer, button),
                EdgeScrollSequence::Gesture,
            ),
        }
    }

    fn capture_edge_route(&self, capture: Capture) -> Option<(NodeId, [f32; 2])> {
        if capture.spec.pointer_lock
            || capture.touch_scroll.is_some()
            || !self.window_has_focus(capture.surface)
            || !self.capture_available(capture)
            || matches!(capture.mode, CaptureMode::GestureEdit(id, _)
            if self.input.arena.sequence(id).is_none_or(|sequence| {
                matches!(sequence.phase, SequencePhase::Ended | SequencePhase::Cancelled)
            }))
        {
            return None;
        }
        let target = if capture.press.is_some() {
            self.selection_drag_target(
                capture.surface,
                (capture.device, capture.spec.id),
                capture.spec.target,
            )?
        } else {
            capture.spec.target
        };
        Some((target, capture.point?))
    }

    fn edge_scroll_steps(
        &self,
        owner: EdgeScrollOwner,
        target: NodeId,
        point: [f32; 2],
        selecting: bool,
    ) -> EdgeSteps {
        let mut steps = [None; 2];
        let mut resolved = [false; 2];
        for id in self.routed_ancestors(owner.root, target) {
            if let Some(view) = self.scroll_viewport_rect(id)
                && self.can_interact_in(owner.root, id, Interaction::Pointer)
                && let Some(local) = self
                    .world_space(id)
                    .and_then(|space| space.unproject(point))
            {
                let bounds = [[view.x, view.width], [view.y, view.height]];
                for axis in 0..2 {
                    if resolved[axis] || !self.styles.flags[id].scroll_axes()[axis] {
                        continue;
                    }
                    let [cross_start, cross_size] = bounds[1 - axis];
                    if !selecting
                        && !(cross_start - EDGE_ZONE..=cross_start + cross_size + EDGE_ZONE)
                            .contains(&local[1 - axis])
                    {
                        continue;
                    }
                    let [start, extent] = bounds[axis];
                    let zone = EDGE_ZONE.min(extent / 2.0);
                    let position = local[axis] - start;
                    if zone <= 0.0
                        || !selecting && !(-EDGE_ZONE..=extent + EDGE_ZONE).contains(&position)
                    {
                        continue;
                    }
                    let leading = (1.0 - position / zone).clamp(0.0, 1.0);
                    let trailing = (1.0 - (extent - position) / zone).clamp(0.0, 1.0);
                    let speed = (trailing - leading) * MAX_SPEED;
                    if speed == 0.0 || self.scroll_limit(id)[axis] == 0.0 {
                        continue;
                    }
                    if self.can_chain_edge_scroll(owner, id, axis, speed) {
                        steps[axis] = Some((id, speed));
                        resolved[axis] = true;
                    } else if self.scroll_contains(
                        id,
                        std::array::from_fn(|other| if other == axis { speed } else { 0.0 }),
                    ) {
                        resolved[axis] = true;
                    }
                }
            }
            if resolved == [true; 2] || self.scroll_chain_boundary(owner.root, id) {
                break;
            }
        }
        steps
    }

    fn apply_edge_scroll(
        &mut self,
        owner: EdgeScrollOwner,
        target: NodeId,
        point: [f32; 2],
        dt: f32,
        selecting: bool,
    ) -> bool {
        let steps = self.edge_scroll_steps(owner, target, point, selecting);
        let mut changed = false;
        for (axis, step) in steps.into_iter().enumerate() {
            if let Some((id, speed)) = step {
                changed |= self.chain_edge_scroll(owner, id, axis, speed * dt);
            }
        }
        changed
    }
}
