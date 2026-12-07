use fret_core::{
    GestureId, KeyCode, TransactionId,
    input::{InputDeviceId, PointerCapture, PointerLockCursor},
};

use super::*;

const SWIPE_FLING_SPEED: f32 = 650.0;

const SWIPE_SAMPLE_WINDOW: Duration = Duration::from_millis(100);

impl Layers {
    pub(super) fn at_edge(&self) -> bool {
        matches!(self.kind, ControlKind::Sheet | ControlKind::Drawer)
    }

    pub(super) fn swipe_offset(&self) -> Option<f32> {
        self.swipe
            .filter(|swipe| swipe.claimed)
            .map(|swipe| swipe.offset)
            .or_else(|| self.release.map(|swipe| swipe.offset))
            .or_else(|| self.recovery.map(|spring| spring.pos))
    }

    pub(super) fn swipe_extent(&self, tree: &UiTree, content: NodeId) -> Option<f32> {
        let bounds = tree.local_bounds(content)?;
        let extent = match self.placement.side {
            PlacementSide::Above | PlacementSide::Below => bounds.height,
            PlacementSide::Left | PlacementSide::Right => bounds.width,
        };
        (extent > 0.0).then_some(extent)
    }

    pub(super) fn recover_swipe(&mut self, tree: &UiTree, previous: Option<Swipe>) {
        self.recovery = previous
            .filter(|swipe| {
                swipe.is_live(tree)
                    && swipe.claimed
                    && swipe.offset != 0.0
                    && !tree.reduced_motion()
            })
            .map(|swipe| SpringState::new(swipe.offset, 0.0));
    }
}

#[derive(Debug, Clone, Copy)]
pub(in crate::runtime) enum SwipeDirection {
    Left,
    Right,
    Up,
    Down,
}

impl From<PlacementSide> for SwipeDirection {
    fn from(side: PlacementSide) -> Self {
        match side {
            PlacementSide::Above => Self::Up,
            PlacementSide::Below => Self::Down,
            PlacementSide::Left => Self::Left,
            PlacementSide::Right => Self::Right,
        }
    }
}

impl SwipeDirection {
    fn axes(self, delta: [f32; 2]) -> (f32, f32, f32) {
        match self {
            Self::Left => (-delta[0], delta[1], -1.0),
            Self::Right => (delta[0], delta[1], 1.0),
            Self::Up => (-delta[1], delta[0], -1.0),
            Self::Down => (delta[1], delta[0], 1.0),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(in crate::runtime) struct Swipe {
    device: InputDeviceId,
    pub(super) pointer: PointerId,
    pub(super) seat: SeatId,
    gesture: GestureId,
    capture: Option<TransactionId>,
    owner: OccupantId,
    pressed: OccupantId,
    surface: OccupantId,
    origin: [f32; 2],
    sample_at: Duration,
    sample_distance: f32,
    velocity: f32,
    scroll_has_room: bool,
    pub(in crate::runtime) offset: f32,
    pub(in crate::runtime) claimed: bool,
}

impl Swipe {
    pub(in crate::runtime) fn owner(self) -> NodeId {
        self.owner.node
    }

    fn is_live(self, tree: &UiTree) -> bool {
        self.owner.is_live_in(tree)
            && self.pressed.is_live_in(tree)
            && self.surface.is_live_in(tree)
    }

    pub(in crate::runtime) fn has_capture(self, tree: &UiTree) -> bool {
        let target = if self.claimed {
            self.owner.node
        } else {
            self.pressed.node
        };
        self.is_live(tree) && self.captures(tree, target)
    }

    fn captures(self, tree: &UiTree, target: NodeId) -> bool {
        tree.pointer_capture_for_device(self.device, self.pointer)
            .is_some_and(|capture| {
                capture.target == target && capture.button == PointerButton::Primary
            })
            && if let Some(token) = self.capture {
                tree.controller_capture_token_for_device(self.device, self.pointer) == Some(token)
            } else {
                self.current_press(tree)
            }
    }

    fn current_press(self, tree: &UiTree) -> bool {
        tree.pointer_gesture_for_device(
            self.surface.node,
            self.device,
            self.pointer,
            PointerButton::Primary,
        ) == Some(self.gesture)
    }

    pub(super) fn scroll_capture(self, tree: &UiTree) -> bool {
        self.is_live(tree)
            && !self.claimed
            && matches!(self.pointer, PointerId::Touch(_))
            && self.current_press(tree)
            && tree
                .pointer_capture_for_device(self.device, self.pointer)
                .is_some_and(|capture| {
                    within(tree, capture.target, self.owner.node)
                        && within(tree, self.pressed.node, capture.target)
                        && tree.scroll_viewport_rect(capture.target).is_some()
                })
    }

    fn sample(&mut self, distance: f32, now: Duration) {
        let elapsed = now.saturating_sub(self.sample_at);
        if elapsed.is_zero() {
            return;
        }
        self.velocity = if elapsed <= SWIPE_SAMPLE_WINDOW {
            (distance - self.sample_distance) / elapsed.as_secs_f32().max(0.004)
        } else {
            0.0
        };
        self.sample_at = now;
        self.sample_distance = distance;
    }
}

pub(in crate::runtime) fn cancel_swipe(tree: &mut UiTree, swipe: &mut Option<Swipe>) {
    if let Some(swipe) = swipe.take()
        && swipe.claimed
        && swipe.owner.is_live_in(tree)
        && swipe.surface.is_live_in(tree)
        && swipe.captures(tree, swipe.owner.node)
        && tree
            .pointer_press_count_for_device(swipe.device, swipe.pointer)
            .is_none()
    {
        let _ =
            tree.release_pointer_capture_for_device(swipe.device, swipe.pointer, swipe.owner.node);
    }
}

#[derive(Default)]
pub(in crate::runtime) struct SwipeResult {
    pub(in crate::runtime) changed: bool,
    pub(in crate::runtime) consumed: bool,
    pub(in crate::runtime) release: Option<Swipe>,
}

pub(in crate::runtime) fn route_swipe(
    input: &mut RoutedInput<'_>,
    swipe: &mut Option<Swipe>,
    owner: NodeId,
    direction: SwipeDirection,
    threshold: f32,
    scroll_handoff: bool,
    now: Duration,
) -> SwipeResult {
    let tree = &mut *input.tree;
    let device = input.pointer_device;
    if swipe.is_none() {
        if !input.cleanup_only
            && let InputEvent::PointerDown {
                id,
                point,
                button: PointerButton::Primary,
            } = *input.event
            && point.into_iter().all(f32::is_finite)
            && let Some(pressed) = input.target.filter(|&target| within(tree, target, owner))
            && !tree.swipe_press_reserved(pressed, owner)
            && let Some(capture) = tree.pointer_capture_for_device(device, id)
            && capture.target == pressed
            && tree.pointer_press_count_for_device(device, id).is_some()
            && let Some(gesture) =
                tree.pointer_gesture_for_device(input.surface, device, id, PointerButton::Primary)
            && let (Some(owner_occupant), Some(pressed_occupant), Some(surface)) = (
                tree.occupant_id(owner),
                tree.occupant_id(pressed),
                tree.occupant_id(input.surface),
            )
        {
            *swipe = Some(Swipe {
                device,
                pointer: id,
                seat: input.event.seat(),
                gesture,
                capture: None,
                owner: owner_occupant,
                pressed: pressed_occupant,
                surface,
                origin: point,
                offset: 0.0,
                claimed: false,
                sample_at: now,
                sample_distance: 0.0,
                velocity: 0.0,
                scroll_has_room: scroll_handoff && !at_scroll_edge(tree, pressed, owner, direction),
            });
            return SwipeResult {
                changed: true,
                ..Default::default()
            };
        }
        return SwipeResult::default();
    }
    let Some(mut gesture) = *swipe else {
        return SwipeResult::default();
    };
    if !gesture.is_live(tree)
        || gesture.owner.node != owner
        || gesture.surface.node != input.surface
    {
        cancel_swipe(tree, swipe);
        return SwipeResult {
            changed: true,
            ..Default::default()
        };
    }
    let matches_capture = if let Some(token) = gesture.capture {
        input.capture_token_before == Some(token)
    } else {
        input.gesture_before == Some(gesture.gesture)
    };
    let cancelled = matches!(input.event, InputEvent::WindowFocus(false))
        || input.event.seat() == gesture.seat
            && (matches!(input.event, InputEvent::Cancel { .. })
                || matches!(input.event, InputEvent::KeyDown { stroke, .. } if stroke.key == KeyCode::Escape))
        || matches!(*input.event, InputEvent::PointerCancel { id } if (device, id) == (gesture.device, gesture.pointer) && matches_capture);
    let scrolling = scroll_handoff && gesture.scroll_capture(tree);
    if input.cleanup_only {
        if cancelled || (!gesture.has_capture(tree) && !scrolling) {
            cancel_swipe(tree, swipe);
            return SwipeResult {
                changed: true,
                ..Default::default()
            };
        }
        return SwipeResult::default();
    }
    if let InputEvent::PointerUp {
        id,
        point,
        button: PointerButton::Primary,
    } = *input.event
        && (device, id) == (gesture.device, gesture.pointer)
    {
        let (distance, cross, sign) =
            direction.axes([point[0] - gesture.origin[0], point[1] - gesture.origin[1]]);
        let target = if gesture.claimed {
            gesture.owner.node
        } else {
            gesture.pressed.node
        };
        let held = input.capture_before.is_some_and(|capture| {
            capture.target == target && capture.button == PointerButton::Primary
        }) && matches_capture
            && input.target == Some(target);
        let fresh = now.saturating_sub(gesture.sample_at) <= SWIPE_SAMPLE_WINDOW;
        gesture.sample(distance, now);
        let fling = fresh
            && gesture.velocity >= SWIPE_FLING_SPEED
            && distance >= gesture.offset.abs() - 1.0
            && distance > tree.gesture_slop(id);
        let dismissed = held
            && !gesture.scroll_has_room
            && distance.is_finite()
            && distance >= cross.abs()
            && (gesture.claimed && distance >= threshold || fling);
        *swipe = None;
        return SwipeResult {
            changed: true,
            consumed: held && (gesture.claimed || dismissed),
            release: dismissed.then_some(Swipe {
                offset: distance.max(0.0) * sign,
                claimed: true,
                ..gesture
            }),
        };
    }
    if cancelled || (!gesture.has_capture(tree) && !scrolling) {
        cancel_swipe(tree, swipe);
        return SwipeResult {
            changed: true,
            consumed: gesture.claimed && cancelled,
            ..Default::default()
        };
    }
    if let InputEvent::PointerMove { id, point, .. } = *input.event
        && (device, id) == (gesture.device, gesture.pointer)
        && point.into_iter().all(f32::is_finite)
    {
        let (distance, cross, sign) =
            direction.axes([point[0] - gesture.origin[0], point[1] - gesture.origin[1]]);
        if !distance.is_finite() || !cross.is_finite() {
            return SwipeResult::default();
        }
        if !gesture.claimed {
            if scroll_handoff {
                let had_room = gesture.scroll_has_room;
                gesture.scroll_has_room =
                    !at_scroll_edge(tree, gesture.pressed.node, owner, direction);
                if gesture.scroll_has_room || scrolling && had_room {
                    gesture.origin = point;
                    gesture.sample_at = now;
                    gesture.sample_distance = 0.0;
                    gesture.velocity = 0.0;
                    *swipe = Some(gesture);
                    return SwipeResult::default();
                }
            }
            let slop = tree.gesture_slop(id);
            if distance < -slop || cross.abs() > slop && cross.abs() > distance {
                *swipe = None;
                return SwipeResult {
                    changed: true,
                    ..Default::default()
                };
            }
            if distance <= slop {
                return SwipeResult::default();
            }
            let spec = PointerCapture {
                id,
                target: owner,
                button: PointerButton::Primary,
                pointer_lock: false,
                cancel_on_escape: true,
            };
            if scrolling
                && (!tree.can_interact_in(input.surface, owner, Interaction::Edit)
                    || !tree.transfer_pointer_capture_for_device(device, id, owner))
                || !tree.capture_controller_edit_pointer_for_device(
                    device,
                    spec,
                    PointerLockCursor::Visible,
                )
            {
                return SwipeResult::default();
            }
            gesture.capture = tree.controller_capture_token_for_device(device, id);
        }
        gesture.sample(distance, now);
        *swipe = Some(Swipe {
            claimed: true,
            offset: distance.max(0.0) * sign,
            ..gesture
        });
        return SwipeResult {
            changed: true,
            consumed: true,
            ..Default::default()
        };
    }
    SwipeResult::default()
}

fn at_scroll_edge(
    tree: &UiTree,
    pressed: NodeId,
    owner: NodeId,
    direction: SwipeDirection,
) -> bool {
    let axis = usize::from(matches!(
        direction,
        SwipeDirection::Up | SwipeDirection::Down
    ));
    let toward_start = matches!(direction, SwipeDirection::Right | SwipeDirection::Down);
    std::iter::successors(Some(pressed), |&node| tree.parent(node))
        .take_while(|&node| within(tree, node, owner))
        .all(|node| {
            let limit = tree.scroll_limit(node)[axis];
            let offset = tree.scroll_offset(node)[axis];
            if toward_start {
                offset <= limit.min(0.0)
            } else {
                offset >= limit.max(0.0)
            }
        })
}
