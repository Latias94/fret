use fret_core::input::{
    ArenaCandidateId, CandidateState, DragAxis, GestureSpec, arena::AxisDragOptions,
};

use crate::controls::pointer_lease::PointerLease;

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

    pub(super) fn swipe_is_current(
        &self,
        tree: &UiTree,
        swipe: Swipe,
        content: Option<NodeId>,
    ) -> bool {
        self.swipe_enabled
            && swipe.direction == self.placement.side.into()
            && swipe
                .drawer
                .is_some_and(|drawer| Some(drawer.content.node) == content)
            && swipe.is_live(tree)
    }

    pub(super) fn recover_swipe(&mut self, tree: &UiTree, previous: Option<Swipe>) {
        self.recovery = previous
            .filter(|swipe| {
                swipe.is_live(tree)
                    && self.swipe_enabled
                    && swipe.direction == self.placement.side.into()
                    && swipe.claimed
                    && swipe.offset != 0.0
                    && !tree.reduced_motion()
            })
            .map(|swipe| SpringState::new(swipe.offset, 0.0));
    }

    pub(super) fn reset_swipe(&mut self, tree: &mut UiTree) {
        cancel_swipe(tree, &mut self.swipe);
        self.release = None;
        self.recovery = None;
    }

    pub(super) fn lost_swipe_capture(&self, tree: &UiTree) -> bool {
        self.swipe
            .is_some_and(|swipe| !swipe.has_capture(tree) && !swipe.scroll_capture(tree))
    }

    pub(super) fn reconcile_swipe(&mut self, tree: &mut UiTree, content: Option<NodeId>) {
        if !self.swipe_enabled
            || self
                .swipe
                .is_some_and(|swipe| !self.swipe_is_current(tree, swipe, content))
            || self
                .release
                .is_some_and(|swipe| swipe.direction != self.placement.side.into())
        {
            self.reset_swipe(tree);
        } else if self.lost_swipe_capture(tree) {
            let previous = self.swipe;
            cancel_swipe(tree, &mut self.swipe);
            self.recover_swipe(tree, previous);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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
    fn axis(self) -> DragAxis {
        match self {
            Self::Left | Self::Right => DragAxis::Horizontal,
            Self::Up | Self::Down => DragAxis::Vertical,
        }
    }

    fn sign(self) -> f32 {
        match self {
            Self::Left | Self::Up => -1.0,
            Self::Right | Self::Down => 1.0,
        }
    }

    fn axes(self, delta: [f32; 2]) -> (f32, f32) {
        let axis = usize::from(self.axis() == DragAxis::Vertical);
        (delta[axis] * self.sign(), delta[1 - axis])
    }
}

#[derive(Debug, Clone, Copy)]
struct DrawerCandidate {
    id: ArenaCandidateId,
    content: OccupantId,
    opening: u64,
    scroll_has_room: bool,
}

#[derive(Debug, Clone, Copy)]
pub(in crate::runtime) struct Swipe {
    pub(super) lease: PointerLease,
    pressed: OccupantId,
    direction: SwipeDirection,
    drawer: Option<DrawerCandidate>,
    origin: [f32; 2],
    // A sample from before the injected clock's epoch can have a negative timestamp.
    sample_at_ns: i128,
    sample_distance: f32,
    velocity: f32,
    pub(in crate::runtime) offset: f32,
    pub(in crate::runtime) claimed: bool,
}

impl Swipe {
    fn begin(
        input: &RoutedInput<'_>,
        owner: NodeId,
        direction: SwipeDirection,
        now: Duration,
    ) -> Option<Self> {
        let tree = &*input.tree;
        let InputEvent::PointerDown {
            point,
            button: PointerButton::Primary,
            ..
        } = *input.event
        else {
            return None;
        };
        let pressed = input.target.filter(|&target| within(tree, target, owner))?;
        if input.cleanup_only
            || !point.into_iter().all(f32::is_finite)
            || tree.swipe_press_reserved(pressed, owner)
        {
            return None;
        }
        let swipe = Self {
            lease: PointerLease::new(input.tree, input.pointer_route(), owner)?,
            pressed: tree.occupant_id(pressed)?,
            direction,
            drawer: None,
            origin: point,
            sample_at_ns: now.as_nanos() as i128,
            sample_distance: 0.0,
            velocity: 0.0,
            offset: 0.0,
            claimed: false,
        };
        (swipe.has_capture(tree)
            && tree
                .pointer_press_count_for_device(swipe.lease.device(), swipe.lease.pointer())
                .is_some())
        .then_some(swipe)
    }

    pub(in crate::runtime) fn owner(self) -> NodeId {
        self.lease.owner.node
    }

    fn is_live(self, tree: &UiTree) -> bool {
        self.lease.is_live(tree)
            && self.pressed.is_live_in(tree)
            && within(tree, self.pressed.node, self.owner())
            && tree.can_interact_for_seat(
                self.lease.surface,
                self.lease.seat(),
                self.pressed.node,
                Interaction::Pointer,
            )
            && self.drawer.is_none_or(|drawer| {
                drawer.content.is_live_in(tree)
                    && within(tree, self.owner(), drawer.content.node)
                    && tree.layer_surface(drawer.content.node) == Some(self.lease.surface)
                    && tree.layer_open_generation(drawer.content.node) == Some(drawer.opening)
                    && top_modal(tree, self.lease.surface, drawer.content.node)
                        == Some(drawer.content.node)
            })
    }

    pub(in crate::runtime) fn has_capture(self, tree: &UiTree) -> bool {
        let owner = if self.claimed {
            self.lease.owner
        } else {
            self.pressed
        };
        self.is_live(tree)
            && self.lease.has_capture_at(tree, owner)
            && self.drawer.is_none_or(|drawer| {
                matches!(
                    self.lease.candidate_state(tree, drawer.id),
                    Some(CandidateState::Pending | CandidateState::Claimed)
                )
            })
    }

    pub(super) fn scroll_capture(self, tree: &UiTree) -> bool {
        self.is_live(tree)
            && self.drawer.is_some_and(|drawer| {
                self.lease.candidate_state(tree, drawer.id) == Some(CandidateState::Pending)
            })
            && self
                .lease
                .gesture
                .and_then(|gesture| tree.gesture_arena().winner_registration(gesture))
                .is_some_and(|registration| {
                    matches!(registration.spec, GestureSpec::ScrollPan { .. })
                })
            && tree
                .pointer_capture_for_device(self.lease.device(), self.lease.pointer())
                .is_some_and(|capture| {
                    within(tree, capture.target, self.owner())
                        && within(tree, self.pressed.node, capture.target)
                })
    }

    fn sample(&mut self, distance: f32, now: Duration) {
        if distance == self.sample_distance {
            return;
        }
        let elapsed = self.sample_age_ns(now);
        if elapsed == 0 {
            return;
        }
        self.velocity = if elapsed <= SWIPE_SAMPLE_WINDOW.as_nanos() as i128 {
            (distance - self.sample_distance) / (elapsed as f32 * 1e-9).max(0.004)
        } else {
            0.0
        };
        self.sample_at_ns = now.as_nanos() as i128;
        self.sample_distance = distance;
    }

    fn sample_age_ns(&self, now: Duration) -> i128 {
        (now.as_nanos() as i128 - self.sample_at_ns).max(0)
    }

    pub(super) fn rebase_sample(&mut self, old: Duration, now: Duration) {
        self.sample_at_ns = now.as_nanos() as i128 - self.sample_age_ns(old);
    }

    fn handoff_scroll(&mut self, tree: &mut UiTree, point: [f32; 2], now: Duration) {
        let owner = self.owner();
        let Some(drawer) = &mut self.drawer else {
            return;
        };
        let had_room = drawer.scroll_has_room;
        drawer.scroll_has_room = !at_scroll_edge(tree, self.pressed.node, owner, self.direction);
        if had_room || drawer.scroll_has_room {
            self.origin = point;
            self.sample_at_ns = now.as_nanos() as i128;
            self.sample_distance = 0.0;
            self.velocity = 0.0;
        } else if let Some(gesture) = self.lease.gesture {
            tree.handoff_scroll_pan(gesture, drawer.id, self.origin);
        }
    }

    fn release_result(
        mut self,
        input: &RoutedInput<'_>,
        point: [f32; 2],
        threshold: f32,
        now: Duration,
    ) -> SwipeResult {
        let target = if self.claimed {
            self.owner()
        } else {
            self.pressed.node
        };
        let held = self
            .lease
            .accepts_release(input.pointer_route(), input.capture_before, target)
            && self
                .drawer
                .is_none_or(|drawer| self.lease.ended_as_winner(input.tree, drawer.id));
        let (distance, cross) = self
            .direction
            .axes([point[0] - self.origin[0], point[1] - self.origin[1]]);
        let fresh = self.sample_age_ns(now) <= SWIPE_SAMPLE_WINDOW.as_nanos() as i128;
        self.sample(distance, now);
        let fling = fresh
            && self.velocity >= SWIPE_FLING_SPEED
            && distance >= self.offset.abs() - 1.0
            && distance > input.tree.gesture_slop(self.lease.pointer());
        let eligible = self.claimed || self.drawer.is_some();
        let dismissed = held
            && distance.is_finite()
            && distance >= cross.abs()
            && (eligible && distance >= threshold || fling);
        self.offset = distance.max(0.0) * self.direction.sign();
        self.claimed |= dismissed;
        SwipeResult {
            changed: true,
            consumed: held && self.claimed,
            release: dismissed.then_some(self),
        }
    }
}

impl BaseRuntime {
    pub(super) fn begin_drawer_swipe(
        &self,
        input: &mut RoutedInput<'_>,
        id: ControlId,
        content: NodeId,
        owner: NodeId,
        direction: SwipeDirection,
        now: Duration,
    ) -> Option<Swipe> {
        if !input.physical_pointer {
            return None;
        }
        let mut swipe = Swipe::begin(input, owner, direction, now)?;
        let tree = &mut *input.tree;
        let opening = tree.layer_open_generation(content)?;
        let content_identity = tree.occupant_id(content)?;
        let scroll_handoff =
            owner == content && matches!(swipe.lease.pointer(), PointerId::Touch(_));
        let negative = direction.sign() < 0.0;
        let candidate = swipe.lease.register_axis_drag(
            self,
            tree,
            id,
            direction.axis(),
            AxisDragOptions {
                negative,
                positive: !negative,
                claim_on_release: true,
                scroll_handoff,
            },
        )?;
        swipe.drawer = Some(DrawerCandidate {
            id: candidate,
            content: content_identity,
            opening,
            scroll_has_room: scroll_handoff
                && !at_scroll_edge(tree, swipe.pressed.node, owner, direction),
        });
        Some(swipe)
    }
}

pub(in crate::runtime) fn cancel_swipe(tree: &mut UiTree, swipe: &mut Option<Swipe>) {
    if let Some(swipe) = swipe.take() {
        if let Some(drawer) = swipe.drawer.filter(|_| !swipe.claimed) {
            swipe.lease.cancel_candidate(tree, drawer.id);
        }
        swipe.lease.release(tree);
    }
}

#[derive(Debug, Default)]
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
    let Some(mut active) = *swipe else {
        *swipe = Swipe::begin(input, owner, direction, now);
        return SwipeResult {
            changed: swipe.is_some(),
            ..Default::default()
        };
    };
    let cancelled = active.lease.matches_cancel(input.pointer_route());
    if cancelled
        || !active.is_live(input.tree)
        || active.owner() != owner
        || active.direction != direction
    {
        cancel_swipe(input.tree, swipe);
        return SwipeResult {
            changed: true,
            consumed: cancelled && active.claimed,
            ..Default::default()
        };
    }
    let matching = active.lease.matches_input(input.pointer_route());
    if matching
        && let InputEvent::PointerUp {
            point,
            button: PointerButton::Primary,
            ..
        } = *input.event
    {
        cancel_swipe(input.tree, swipe);
        return active.release_result(input, point, threshold, now);
    }
    let scrolling = scroll_handoff && active.scroll_capture(input.tree);
    if !active.has_capture(input.tree) && !scrolling {
        cancel_swipe(input.tree, swipe);
        return SwipeResult {
            changed: true,
            ..Default::default()
        };
    }
    let InputEvent::PointerMove { point, .. } = *input.event else {
        return SwipeResult::default();
    };
    if !matching || input.cleanup_only || !point.into_iter().all(f32::is_finite) {
        return SwipeResult::default();
    }
    let tree = &mut *input.tree;
    if scrolling {
        active.handoff_scroll(tree, point, now);
        *swipe = Some(active);
    }
    let (distance, cross) =
        direction.axes([point[0] - active.origin[0], point[1] - active.origin[1]]);
    if !distance.is_finite() || !cross.is_finite() {
        return SwipeResult::default();
    }
    if !active.claimed {
        let candidate = if let Some(drawer) = active.drawer {
            if active.lease.candidate_state(tree, drawer.id) != Some(CandidateState::Claimed) {
                return SwipeResult::default();
            }
            Some(drawer.id)
        } else {
            let slop = tree.gesture_slop(active.lease.pointer());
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
            None
        };
        if !active.lease.claim(tree, candidate) {
            cancel_swipe(tree, swipe);
            return SwipeResult {
                changed: true,
                ..Default::default()
            };
        }
    }
    active.sample(distance, now);
    active.claimed = true;
    active.offset = distance.max(0.0) * direction.sign();
    *swipe = Some(active);
    SwipeResult {
        changed: true,
        consumed: true,
        release: None,
    }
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
