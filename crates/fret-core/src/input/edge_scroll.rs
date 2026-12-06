use super::{Capture, DispatchOptions, drag::ActiveTransfer};
use crate::{NodeId, UiTree, behaviors::Interaction};

const EDGE_ZONE: f32 = 24.0;
const MAX_SPEED: f32 = 720.0;

type EdgeSteps = [Option<(NodeId, f32)>; 2];

impl UiTree {
    pub(crate) fn has_edge_scroll_work(&self) -> bool {
        self.input.arena.transfers().any(|(_, transfer)| {
            Self::drag_edge_route(transfer).is_some_and(|(root, hit, point)| {
                self.edge_scroll_steps(root, hit, point, false)
                    .iter()
                    .any(Option::is_some)
            })
        }) || self.input.captures.iter().copied().any(|capture| {
            self.capture_edge_route(capture)
                .is_some_and(|(target, point)| {
                    self.edge_scroll_steps(capture.surface, target, point, capture.press.is_some())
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
            let Some((root, hit, point)) = self
                .input
                .arena
                .transfer(id)
                .and_then(Self::drag_edge_route)
            else {
                continue;
            };
            if self.apply_edge_scroll(root, hit, point, dt, false) {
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
                    capture.surface,
                    target,
                    point,
                    dt,
                    capture.press.is_some(),
                )
            {
                changed = true;
                if capture.press.is_some() {
                    self.refresh_text_selection_point(target, capture.spec.id, point);
                }
            }
        }
        changed
    }

    fn drag_edge_route(transfer: &ActiveTransfer) -> Option<(NodeId, NodeId, [f32; 2])> {
        let position = transfer.position?;
        transfer
            .session
            .is_live()
            .then_some((transfer.root, position.hit?, position.point))
    }

    fn capture_edge_route(&self, capture: Capture) -> Option<(NodeId, [f32; 2])> {
        if capture.spec.pointer_lock
            || capture.touch_scroll.is_some()
            || !self.window_has_focus(capture.surface)
            || !self.capture_available(capture)
        {
            return None;
        }
        let target = if capture.press.is_some() {
            self.selection_drag_target(capture.spec.id, capture.spec.target)?
        } else {
            capture.spec.target
        };
        Some((target, capture.point?))
    }

    fn edge_scroll_steps(
        &self,
        root: NodeId,
        target: NodeId,
        point: [f32; 2],
        selecting: bool,
    ) -> EdgeSteps {
        let mut steps = [None; 2];
        let mut resolved = [false; 2];
        for id in self.routed_ancestors(root, target) {
            if let Some(view) = self.scroll_viewport_rect(id)
                && self.can_interact_in(root, id, Interaction::Pointer)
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
                    if self.scroll_can_move(id, axis, speed) {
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
            if resolved == [true; 2] || self.scroll_chain_boundary(root, id) {
                break;
            }
        }
        steps
    }

    fn apply_edge_scroll(
        &mut self,
        root: NodeId,
        target: NodeId,
        point: [f32; 2],
        dt: f32,
        selecting: bool,
    ) -> bool {
        let steps = self.edge_scroll_steps(root, target, point, selecting);
        let mut changed = false;
        for (axis, step) in steps.into_iter().enumerate() {
            let Some((mut id, speed)) = step else {
                continue;
            };
            let mut delta =
                std::array::from_fn(|other| if other == axis { speed * dt } else { 0.0 });
            loop {
                let (moved, residual, _) = self.step_scroll(id, delta);
                changed |= moved;
                if residual[axis] == 0.0 || self.scroll_chain_boundary(root, id) {
                    break;
                }
                let Some(parent) = self.route_parent(id) else {
                    break;
                };
                id = parent;
                if !self.can_interact_in(root, id, Interaction::Pointer) {
                    break;
                }
                delta = residual;
            }
        }
        changed
    }
}
