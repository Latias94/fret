use std::{mem, time::Duration};

use fret_render::Rect;
use rustc_hash::FxHashMap;
use slotmap::SparseSecondaryMap;

use super::OverscrollBehavior;
use crate::{
    EventKind, FrameDiagnosticRecord, GestureId, InputDeviceId, InputEvent, InputResponse,
    InputRoutingVerdict, Modifiers, NodeId, OccupantId, PhysicalSequenceId, PointerButton,
    PointerId, RoutingReason, ScrollDecision, ScrollSample, ScrollSessionState, ScrollSourceId,
    ScrollWriteLease, SeatId, UiTree,
    behaviors::Interaction,
    input::{DispatchOptions, OwnerStamp, PointerDispatchOptions, PointerPhase, ScrollPhase},
    tree::update_sparse,
};

const DECAY: f32 = 7.5;
const FLING_STOP_SPEED: f32 = 8.0;
const SPRING: f32 = 19.0;
const WHEEL_GLIDE_SPRING: f64 = 24.0;
const MAX_OVERSHOOT: f32 = 36.0;
const WHEEL_IDLE_SECONDS: f32 = 0.12;
const PHASED_WHEEL_IDLE_SECONDS: f32 = 2.0;
const PREWARM_WINDOW: usize = 128;

/// Physical alignment of the revealed item along one viewport axis.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum RevealAlignment {
    /// Move the minimum distance needed to show the item.
    #[default]
    Nearest,
    /// Align the left or top edges.
    Start,
    /// Align the right or bottom edges.
    End,
}

/// Projects exponential fling decay down to the runtime's stop speed (8 px/s),
/// then returns the nearest finite detent. Detents must be within the caller's
/// scroll range. Exact ties select the smaller detent.
pub fn project_fling_snap_target(
    offset: f32,
    velocity: f32,
    decay: f32,
    detents: &[f32],
) -> Option<f32> {
    if !offset.is_finite() || !velocity.is_finite() || !decay.is_finite() || decay <= 0.0 {
        return None;
    }
    let velocity = f64::from(velocity);
    let travel = (velocity.abs() - f64::from(FLING_STOP_SPEED))
        .max(0.0)
        .copysign(velocity);
    let projected = f64::from(offset) + travel / f64::from(decay);
    detents
        .iter()
        .copied()
        .filter(|detent| detent.is_finite())
        .min_by(|left, right| {
            let order = left.total_cmp(right);
            let midpoint = f64::from(*left).midpoint(f64::from(*right));
            if projected > midpoint {
                order.reverse()
            } else {
                order
            }
        })
}

#[derive(Debug, Clone)]
struct TimingWindow {
    times: [Duration; PREWARM_WINDOW],
    next: usize,
    len: usize,
    p99: Duration,
}

impl Default for TimingWindow {
    fn default() -> Self {
        Self {
            times: [Duration::ZERO; PREWARM_WINDOW],
            next: 0,
            len: 0,
            p99: Duration::ZERO,
        }
    }
}

impl TimingWindow {
    fn record(&mut self, time: Duration) {
        self.times[self.next] = time;
        self.next = (self.next + 1) % PREWARM_WINDOW;
        self.len = (self.len + 1).min(PREWARM_WINDOW);
        let mut ordered = self.times;
        let rank = (self.len * 99).div_ceil(100) - 1;
        self.p99 = *ordered[..self.len].select_nth_unstable(rank).1;
    }
}

/// A host-driven admission budget for optional, disposable overscan preparation.
/// Keeps rolling p99 frame and prewarm costs over 128 samples. The host reports
/// complete frame costs and missed presentation counts, and measures each
/// speculative work item before publishing it. Work should be split into bounded
/// items that can be discarded without touching visible retained state.
#[derive(Debug, Clone)]
pub struct OverscanPrewarmBudget {
    frame_budget: Duration,
    frames: TimingWindow,
    work: TimingWindow,
    misses: [u32; PREWARM_WINDOW],
    missed_frames: u64,
}

impl OverscanPrewarmBudget {
    /// Starts with no observations and the host's target duration for a complete frame.
    pub fn new(frame_budget: Duration) -> Self {
        Self {
            frame_budget,
            frames: TimingWindow::default(),
            work: TimingWindow::default(),
            misses: [0; PREWARM_WINDOW],
            missed_frames: 0,
        }
    }

    /// Records a completed frame and its missed presentations in the rolling window.
    pub fn record_frame(&mut self, elapsed: Duration, missed_frames: u32) {
        let index = self.frames.next;
        self.missed_frames -= u64::from(self.misses[index]);
        self.misses[index] = missed_frames.max(u32::from(elapsed > self.frame_budget));
        self.missed_frames += u64::from(self.misses[index]);
        self.frames.record(elapsed);
    }

    /// Returns the rolling 99th percentile of complete frame time.
    pub fn p99_frame_time(&self) -> Duration {
        self.frames.p99
    }

    /// Returns the rolling 99th percentile of the measured cost per prewarm item.
    pub fn p99_work_time(&self) -> Duration {
        self.work.p99
    }

    /// Counts missed presentations in the rolling window, including frames over budget.
    pub fn missed_frames(&self) -> u64 {
        self.missed_frames
    }

    /// Tests the remaining budget against both the caller's estimate and the
    /// measured p99 cost. Pass elapsed frame time including earlier prewarming.
    pub fn can_prewarm(&self, elapsed: Duration, estimated_work: Duration) -> bool {
        self.frames.len != 0
            && self.missed_frames == 0
            && elapsed
                .max(self.frames.p99)
                .saturating_add(estimated_work.max(self.work.p99))
                < self.frame_budget
    }

    /// Records actual work, returning the staged value only while budget remains.
    /// `elapsed` is the frame time just before this work item started.
    pub fn finish_prewarm<T>(&mut self, elapsed: Duration, work: Duration, staged: T) -> Option<T> {
        let admitted = self.can_prewarm(elapsed, work);
        self.work.record(work);
        admitted.then_some(staged)
    }
}

#[derive(Debug, Clone, Copy)]
struct Rebound {
    start: f32,
    velocity: f32,
    elapsed: f32,
}

impl Rebound {
    fn displacement(self) -> f32 {
        crate::behaviors::SpringState::critical_offset(
            f64::from(SPRING),
            f64::from(self.start),
            f64::from(self.velocity),
            f64::from(self.elapsed),
        )
        .0 as f32
    }
}

#[derive(Debug, Default, Clone, Copy)]
enum ScrollMode {
    #[default]
    Idle,
    Held {
        overshoot: f32,
    },
    Coast {
        velocity: f32,
    },
    Rebound(Rebound),
    Wheel {
        target: f64,
        velocity: f32,
    },
}

impl ScrollMode {
    fn held(self) -> bool {
        matches!(self, Self::Held { .. })
    }

    fn overshoot(self) -> f32 {
        match self {
            Self::Held { overshoot } => overshoot,
            Self::Rebound(rebound) => rebound.displacement().clamp(-MAX_OVERSHOOT, MAX_OVERSHOOT),
            _ => 0.0,
        }
    }

    fn release(self, velocity: f32) -> Self {
        match self {
            Self::Held { overshoot } if overshoot != 0.0 => Self::Rebound(Rebound {
                start: overshoot,
                velocity: 0.0,
                elapsed: 0.0,
            }),
            Self::Held { .. } if velocity != 0.0 => Self::Coast { velocity },
            Self::Held { .. } => Self::Idle,
            mode => mode,
        }
    }

    fn wheel_target(self) -> Option<f64> {
        match self {
            Self::Wheel { target, .. } => Some(target),
            _ => None,
        }
    }

    fn wheel_to(self, target: f64) -> Self {
        let velocity = match self {
            Self::Wheel { velocity, .. } => velocity,
            _ => 0.0,
        };
        Self::Wheel { target, velocity }
    }

    fn tick(
        self,
        offset: f64,
        limit: f32,
        dt: f32,
        reduced: bool,
    ) -> (Self, f64, Option<AxisImpact>) {
        match self {
            Self::Idle => (Self::Idle, offset, None),
            Self::Held { .. } if reduced => (Self::Held { overshoot: 0.0 }, offset, None),
            Self::Held { .. } => (self, offset, None),
            Self::Wheel { target, .. } if reduced => (Self::Idle, target, None),
            Self::Coast { .. } | Self::Rebound(_) if reduced => (Self::Idle, offset, None),
            Self::Coast { velocity } => tick_fling_axis(velocity, limit, offset, dt),
            Self::Wheel { target, velocity } => {
                let (mode, next) = tick_wheel_glide(target, velocity, offset, limit, dt);
                (mode, next, None)
            }
            Self::Rebound(mut rebound) => {
                rebound.elapsed = (rebound.elapsed + dt).min(1.0);
                let mode =
                    if rebound.elapsed > SPRING.recip() && rebound.displacement().abs() < 0.05 {
                        Self::Idle
                    } else {
                        Self::Rebound(rebound)
                    };
                (mode, offset, None)
            }
        }
    }
}

fn tick_wheel_glide(
    target: f64,
    velocity: f32,
    offset: f64,
    limit: f32,
    dt: f32,
) -> (ScrollMode, f64) {
    let limit = f64::from(limit);
    let target = target.clamp(limit.min(0.0), limit.max(0.0));
    let (displacement, velocity) = crate::behaviors::SpringState::critical_offset(
        WHEEL_GLIDE_SPRING,
        offset - target,
        f64::from(velocity),
        f64::from(dt),
    );
    let velocity = velocity as f32;
    let next = target + displacement;
    let clamped = next.clamp(limit.min(0.0), limit.max(0.0));
    if (displacement.abs() < 0.01 && velocity.abs() < 0.1) || clamped == target && next != clamped {
        (ScrollMode::Idle, target)
    } else {
        let velocity = if next == clamped { velocity } else { 0.0 };
        (ScrollMode::Wheel { target, velocity }, clamped)
    }
}

#[derive(Debug, Default, Clone, Copy)]
struct AxisMotion {
    lease: Option<ScrollWriteLease>,
    owner: Option<AxisOwner>,
    mode: ScrollMode,
}

impl AxisMotion {
    fn active(self) -> bool {
        !matches!(self.mode, ScrollMode::Idle)
    }

    fn overshoot(self) -> f32 {
        self.mode.overshoot()
    }
}

#[derive(Debug, Clone, Copy)]
struct AxisImpact {
    velocity: f32,
    time_left: f32,
}

#[derive(Debug, Default, Clone, Copy)]
struct ScrollTrack {
    axes: [AxisMotion; 2],
}

impl ScrollTrack {
    fn overshoot(self) -> [f32; 2] {
        self.axes.map(AxisMotion::overshoot)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct ScrollOwner {
    root: NodeId,
    source: ScrollSourceId,
    legacy: bool,
}

impl ScrollOwner {
    fn physical(root: NodeId, source: ScrollSourceId) -> Self {
        Self {
            root,
            source,
            legacy: false,
        }
    }

    fn legacy(root: NodeId, device: InputDeviceId, pointer: PointerId) -> Self {
        Self {
            root,
            source: ScrollSourceId {
                device,
                pointer,
                sequence: PhysicalSequenceId(0),
            },
            legacy: true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EdgeScrollSequence {
    Gesture(GestureId),
    Capture(InputDeviceId, PointerId, PointerButton),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct EdgeScrollOwner {
    pub root: NodeId,
    pub sequence: EdgeScrollSequence,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AxisOwner {
    Session(ScrollOwner),
    Edge(EdgeScrollOwner),
    Controller(NodeId),
    Wheel(NodeId),
}

impl AxisOwner {
    fn session(self) -> Option<ScrollOwner> {
        match self {
            Self::Session(owner) => Some(owner),
            Self::Edge(_) | Self::Controller(_) | Self::Wheel(_) => None,
        }
    }

    fn root(self) -> NodeId {
        match self {
            Self::Session(owner) => owner.root,
            Self::Edge(owner) => owner.root,
            Self::Controller(root) | Self::Wheel(root) => root,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct AxisStep {
    offset: f64,
    overshoot: f32,
    prior_overshoot: f32,
    residual: f32,
    contains: bool,
}

fn axis_step(limit: f32, offset: f64, overshoot: f32, delta: f32, contain: bool) -> AxisStep {
    let delta = if delta.is_finite() { delta } else { 0.0 };
    if limit == 0.0 {
        return AxisStep {
            offset: 0.0,
            overshoot: 0.0,
            prior_overshoot: 0.0,
            residual: delta,
            contains: false,
        };
    }
    let unwind = if delta * overshoot < 0.0 {
        delta.abs().min(overshoot.abs()).copysign(delta)
    } else {
        0.0
    };
    let step = f64::from(delta - unwind);
    let limit = f64::from(limit);
    let low = limit.min(0.0);
    let high = limit.max(0.0);
    let applied = step.clamp((low - offset).min(0.0), (high - offset).max(0.0));
    AxisStep {
        offset: (offset + applied).clamp(low, high),
        overshoot: overshoot + unwind,
        prior_overshoot: overshoot,
        residual: (step - applied) as f32,
        contains: contain && delta != 0.0,
    }
}

pub(crate) enum WheelRoute {
    Locked(NodeId),
    Exhausted(NodeId),
    Number(NodeId),
}

#[derive(Debug, Default, Clone, Copy)]
enum WheelLock {
    #[default]
    Unlocked,
    Target(OccupantId, usize),
    Number(OccupantId),
    SwallowingUntilEnded(NodeId),
}

impl WheelLock {
    fn target(self) -> Option<OccupantId> {
        match self {
            Self::Target(id, _) | Self::Number(id) => Some(id),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WheelSequence {
    Phased,
    Implied,
    Handoff,
}

impl WheelSequence {
    fn timeout(self) -> f32 {
        match self {
            Self::Phased => PHASED_WHEEL_IDLE_SECONDS,
            Self::Implied | Self::Handoff => WHEEL_IDLE_SECONDS,
        }
    }
}

#[derive(Debug)]
struct ScrollSession {
    state: ScrollSessionState,
    generation: u32,
    pan: Option<TouchPan>,
    lock: WheelLock,
    origin: Option<OccupantId>,
    boundary: Option<OccupantId>,
    sequence: WheelSequence,
    idle_left: f32,
    last_input: f64,
    point: Option<[f32; 2]>,
    direction: Option<(usize, bool)>,
}

impl ScrollSession {
    fn new(sequence: WheelSequence, now: f64, generation: u32) -> Self {
        Self {
            state: ScrollSessionState::Direct,
            generation,
            pan: None,
            lock: WheelLock::Unlocked,
            origin: None,
            boundary: None,
            sequence,
            idle_left: sequence.timeout(),
            last_input: now,
            point: None,
            direction: None,
        }
    }

    fn refresh(&mut self, sequence: WheelSequence, now: f64) {
        self.sequence = sequence;
        self.idle_left = sequence.timeout();
        self.last_input = now;
    }

    fn expired(&self, now: f64) -> bool {
        now - self.last_input >= f64::from(self.sequence.timeout())
    }

    fn remember_sample(&mut self, point: [f32; 2], direction: Option<(usize, bool)>) {
        self.point = Some(point);
        self.direction = direction.or(self.direction);
    }

    fn continues_from(&self, point: [f32; 2], direction: Option<(usize, bool)>) -> bool {
        self.point
            .is_none_or(|[x, y]| (point[0] - x).hypot(point[1] - y) <= 2.0)
            && direction
                .zip(self.direction)
                .is_none_or(|(next, previous)| next == previous)
    }

    fn targets(&self) -> impl Iterator<Item = OccupantId> {
        [
            self.boundary,
            self.lock.target(),
            self.origin,
            self.pan.map(|pan| pan.origin),
        ]
        .into_iter()
        .flatten()
    }
}

fn wheel_direction(delta: [f32; 2]) -> Option<(usize, bool)> {
    let axis = usize::from(delta[1].abs() > delta[0].abs());
    (delta[axis] != 0.0).then_some((axis, delta[axis] > 0.0))
}

#[derive(Debug, Clone, Copy)]
struct TouchPan {
    origin: OccupantId,
    receiver: NodeId,
    last_input: f64,
    velocity: [f32; 2],
    point: [f32; 2],
    sampled: bool,
}

#[derive(Debug, Default)]
pub(crate) struct ScrollMotion {
    tracks: FxHashMap<NodeId, ScrollTrack>,
    resting: FxHashMap<NodeId, ScrollTrack>,
    wheel_targets: SparseSecondaryMap<NodeId, NodeId>,
    wheel_glides: SparseSecondaryMap<NodeId, ()>,
    sessions: FxHashMap<ScrollOwner, ScrollSession>,
    sample: Option<ScrollSample>,
    legacy_device: InputDeviceId,
    number_candidate: Option<(NodeId, OccupantId)>,
    number_sample: Option<(NodeId, OccupantId)>,
    generation: u32,
}

impl ScrollMotion {
    fn insert_session(
        &mut self,
        owner: ScrollOwner,
        sequence: WheelSequence,
        now: f64,
    ) -> &mut ScrollSession {
        self.sessions.entry(owner).or_insert_with(|| {
            self.generation = self.generation.wrapping_add(1);
            ScrollSession::new(sequence, now, self.generation)
        })
    }

    pub(crate) fn has_overshoot(&self) -> bool {
        self.tracks
            .values()
            .any(|track| track.overshoot() != [0.0; 2])
    }

    pub(crate) fn running(&self) -> bool {
        self.has_motion(|_| true, |_| true)
    }

    pub(crate) fn running_on(&self, root: NodeId, on_surface: impl Fn(NodeId) -> bool) -> bool {
        self.has_motion(on_surface, |owner| owner.root == root)
    }

    fn has_motion(
        &self,
        on_surface: impl Fn(NodeId) -> bool,
        owns: impl Fn(ScrollOwner) -> bool,
    ) -> bool {
        self.tracks.iter().any(|(&node, track)| {
            on_surface(node)
                && track
                    .axes
                    .iter()
                    .any(|axis| !axis.mode.held() && axis.active())
        }) || self.sessions.iter().any(|(&owner, session)| {
            owns(owner)
                && session.pan.is_none()
                && session.sequence == WheelSequence::Implied
                && session.state != ScrollSessionState::RetiredTail
        })
    }
}

impl UiTree {
    /// Dispatches one precise scroll sample with its original device, sequence, and clock.
    #[must_use]
    pub fn dispatch_scroll_sample(&mut self, root: NodeId, sample: ScrollSample) -> InputResponse {
        self.dispatch_scroll_sample_with_options(
            root,
            sample,
            Modifiers::default(),
            DispatchOptions::default(),
        )
    }

    /// Dispatches a precise scroll sample with explicit modifiers and routing options.
    #[must_use]
    pub fn dispatch_scroll_sample_with_options(
        &mut self,
        root: NodeId,
        sample: ScrollSample,
        modifiers: Modifiers,
        options: DispatchOptions<'_>,
    ) -> InputResponse {
        self.dispatch_scroll_sample_with(root, sample, modifiers, options, |_, _| None)
    }

    /// Lets a controller consume an admitted scroll update with its physical ownership in scope.
    #[must_use]
    pub fn dispatch_scroll_sample_with(
        &mut self,
        root: NodeId,
        sample: ScrollSample,
        modifiers: Modifiers,
        options: DispatchOptions<'_>,
        handle: impl FnOnce(&mut UiTree, &InputEvent) -> Option<InputResponse>,
    ) -> InputResponse {
        self.start_number_wheel_dispatch();
        let owner = ScrollOwner::physical(root, sample.source);
        let prior = self.scroll_motion.sessions.get(&owner);
        // A sample can be offered to multiple surfaces. Each receiver begins its own participation.
        if (sample.phase == ScrollPhase::Started) == prior.is_some() {
            let consumed = prior.is_some()
                || sample.phase == ScrollPhase::Moved
                    && !self.wheel_hits_engine_only(
                        root,
                        self.pointer_device_seat(self.scroll_sample_device()),
                        sample.point,
                        options.hit_filter,
                    );
            return self.finish_input_dispatch(
                root,
                SeatId::PRIMARY,
                InputResponse {
                    consumed,
                    verdict: if consumed {
                        InputRoutingVerdict::CleanupOnly
                    } else {
                        InputRoutingVerdict::PassToEngine
                    },
                    ..Default::default()
                },
            );
        }
        if matches!(sample.phase, ScrollPhase::Moved | ScrollPhase::Ended)
            && let Some(prior) = prior
            && prior.state != ScrollSessionState::RetiredTail
            && prior.expired(sample.time_ns as f64 / 1e9)
        {
            let retired = prior.targets().next().map_or(root, |target| target.node);
            self.retire_wheel_gesture(owner, retired);
        }
        let event = PointerPhase::TrackpadScroll(sample.delta, modifiers, sample.phase)
            .at(sample.source.pointer, sample.point);
        let allow_controller = matches!(sample.phase, ScrollPhase::Started | ScrollPhase::Moved)
            && self.scroll_session_state(root, sample.source)
                != Some(ScrollSessionState::RetiredTail);
        self.dispatch_wheel_event_with(root, sample, event, options, |tree, event| {
            allow_controller.then(|| handle(tree, event)).flatten()
        })
    }

    /// Offers a discrete wheel sample to `handle` before falling back to tree dispatch.
    /// The sample's device and timestamp apply to either route.
    #[must_use]
    pub fn dispatch_discrete_scroll_with(
        &mut self,
        root: NodeId,
        sample: ScrollSample,
        modifiers: Modifiers,
        options: DispatchOptions<'_>,
        handle: impl FnOnce(&mut UiTree, &InputEvent) -> Option<InputResponse>,
    ) -> InputResponse {
        let event =
            PointerPhase::Wheel(sample.delta, modifiers).at(sample.source.pointer, sample.point);
        self.dispatch_wheel_event_with(root, sample, event, options, handle)
    }

    fn dispatch_wheel_event_with(
        &mut self,
        root: NodeId,
        sample: ScrollSample,
        event: InputEvent,
        options: DispatchOptions<'_>,
        handle: impl FnOnce(&mut UiTree, &InputEvent) -> Option<InputResponse>,
    ) -> InputResponse {
        self.start_number_wheel_dispatch();
        let previous = self.scroll_motion.sample.replace(sample);
        let response = if let Some(response) = handle(self, &event) {
            self.finish_input_dispatch(root, SeatId::PRIMARY, response)
        } else {
            self.dispatch_with_pointer_options(
                root,
                event,
                options,
                PointerDispatchOptions {
                    device: Some(sample.source.device),
                    collect_gestures: None,
                },
            )
        };
        self.scroll_motion.sample = previous;
        response
    }

    /// Reports retained precise-scroll participation for a source on this surface.
    pub fn scroll_session_state(
        &self,
        root: NodeId,
        source: ScrollSourceId,
    ) -> Option<ScrollSessionState> {
        self.scroll_motion
            .sessions
            .get(&ScrollOwner::physical(root, source))
            .map(|session| session.state)
    }

    fn wheel_owner(&self, root: NodeId, pointer: PointerId) -> ScrollOwner {
        self.scroll_motion.sample.map_or_else(
            || ScrollOwner::legacy(root, self.scroll_motion.legacy_device, pointer),
            |sample| ScrollOwner::physical(root, sample.source),
        )
    }

    pub(crate) fn routing_scroll_sample(&self) -> bool {
        self.scroll_motion.sample.is_some()
    }

    pub(crate) fn scroll_sample_device(&self) -> InputDeviceId {
        self.scroll_motion
            .sample
            .map_or(self.scroll_motion.legacy_device, |sample| {
                sample.source.device
            })
    }

    pub(crate) fn set_legacy_wheel_device(&mut self, device: InputDeviceId) -> InputDeviceId {
        mem::replace(&mut self.scroll_motion.legacy_device, device)
    }

    /// Offers an eligible numeric control for the next wheel dispatch on this surface.
    /// An established scroll route, a wheel capture, or a retired tail has priority.
    pub fn set_number_wheel_candidate(&mut self, surface: NodeId, target: Option<NodeId>) {
        self.scroll_motion.number_candidate = target
            .and_then(|target| self.occupant_id(target))
            .map(|target| (surface, target));
        self.scroll_motion.number_sample = None;
    }

    /// Takes the control that owns the most recent numeric wheel sample on this surface.
    pub fn take_number_wheel_sample(&mut self, surface: NodeId) -> Option<NodeId> {
        let (root, target) = self.scroll_motion.number_sample?;
        if root != surface {
            return None;
        }
        self.scroll_motion.number_sample = None;
        self.valid_number_wheel_target(surface, target)
            .then_some(target.node)
    }

    pub(crate) fn start_number_wheel_dispatch(&mut self) {
        self.scroll_motion.number_sample = None;
    }

    pub(crate) fn finish_number_wheel_dispatch(&mut self) {
        self.scroll_motion.number_candidate = None;
    }

    pub(crate) fn claim_number_wheel(
        &mut self,
        root: NodeId,
        pointer: PointerId,
        smooth: bool,
        path: &[NodeId],
    ) -> Option<NodeId> {
        let (surface, target) = self.scroll_motion.number_candidate?;
        if surface != root || !self.valid_number_wheel_target(root, target) {
            return None;
        }
        let reachable = path
            .iter()
            .copied()
            .find(|&node| node == target.node || self.scroll_chain_boundary(root, node));
        if reachable != Some(target.node) {
            return None;
        }
        if smooth {
            let owner = self.wheel_owner(root, pointer);
            let now = self.scroll_input_time();
            let session = self
                .scroll_motion
                .insert_session(owner, WheelSequence::Implied, now);
            session.lock = WheelLock::Number(target);
            self.refresh_smooth_wheel(root, pointer);
        }
        self.scroll_motion.number_sample = Some((root, target));
        Some(target.node)
    }

    pub(crate) fn deliver_number_wheel(
        &mut self,
        root: NodeId,
        pointer: PointerId,
        target: NodeId,
    ) {
        self.scroll_motion.number_sample = self.occupant_id(target).map(|target| (root, target));
        self.refresh_smooth_wheel(root, pointer);
    }

    fn valid_number_wheel_target(&self, root: NodeId, target: OccupantId) -> bool {
        target.is_live_in(self)
            && self.input_route_policy(root, target.node).allows_ui()
            && self.can_interact_in(root, target.node, Interaction::Edit)
    }

    fn scroll_input_time(&self) -> f64 {
        self.scroll_motion
            .sample
            .map_or_else(|| self.input_time(), |sample| sample.time_ns as f64 / 1e9)
    }

    pub(crate) fn scroll_handoff_open(last_ns: u64, now_ns: u64) -> bool {
        (now_ns.saturating_sub(last_ns) as f64 / 1e9) < f64::from(WHEEL_IDLE_SECONDS)
    }

    /// Returns the live writer lease of an active scroll track on axis `0` (x) or `1` (y).
    pub fn scroll_write_lease(&self, node: NodeId, axis: u8) -> Option<ScrollWriteLease> {
        let motion = self
            .scroll_motion
            .tracks
            .get(&node)?
            .axes
            .get(usize::from(axis))?;
        let lease = motion.lease?;
        (motion.active() && self.occupant_epoch(node) == Some(lease.owner.occupant))
            .then_some(lease)
    }

    fn session_scroll_lease(
        &self,
        owner: ScrollOwner,
        node: NodeId,
        axis: usize,
    ) -> Option<ScrollWriteLease> {
        self.new_scroll_lease(
            node,
            axis,
            self.scroll_motion.sessions.get(&owner)?.generation,
        )
    }

    fn new_scroll_lease(
        &self,
        node: NodeId,
        axis: usize,
        generation: u32,
    ) -> Option<ScrollWriteLease> {
        Some(ScrollWriteLease {
            node,
            axis: axis as u8,
            owner: OwnerStamp {
                node,
                occupant: self.occupant_epoch(node)?,
                registration_gen: generation,
            },
        })
    }

    pub(crate) fn scroll_chain_boundary(&self, root: NodeId, node: NodeId) -> bool {
        node == root
            || self.layers.contains(node)
            || self
                .styles
                .flags
                .get(node)
                .is_none_or(|style| style.stops_scroll_bubble())
    }

    /// Routes wheel input over a scrollbar part to its sibling scroll viewport.
    pub fn set_wheel_scroll_target(&mut self, part: NodeId, target: Option<NodeId>) {
        let target = target.filter(|&target| self.valid_wheel_target(part, target));
        update_sparse(&mut self.scroll_motion.wheel_targets, part, target);
    }

    pub(crate) fn remove_wheel_scroll_target(&mut self, part: NodeId) {
        self.scroll_motion.wheel_targets.remove(part);
        self.scroll_motion.wheel_glides.remove(part);
    }

    pub(crate) fn wheel_scroll_target(&self, part: NodeId) -> NodeId {
        self.scroll_motion
            .wheel_targets
            .get(part)
            .copied()
            .filter(|&target| {
                self.valid_wheel_target(part, target)
                    && self.can_interact_in(
                        self.interaction_root(part),
                        target,
                        crate::behaviors::Interaction::Pointer,
                    )
            })
            .unwrap_or(part)
    }

    fn valid_wheel_target(&self, part: NodeId, target: NodeId) -> bool {
        part != target
            && !self.layers.is_layer_root(part)
            && !self.layers.is_layer_root(target)
            && self
                .parent(part)
                .is_some_and(|parent| self.parent(target) == Some(parent))
            && self
                .styles
                .flags
                .get(target)
                .is_some_and(|style| style.scrolls())
    }

    /// Enables caller-clocked discrete wheel animation for this viewport. Native
    /// trackpad samples, touch pans, and programmatic scroll writes stay direct.
    /// Disabling glide settles an active wheel target immediately.
    pub fn set_wheel_glide(&mut self, id: NodeId, enabled: bool) {
        if enabled && self.kind(id).is_some() {
            self.scroll_motion.wheel_glides.insert(id, ());
        } else if self.scroll_motion.wheel_glides.remove(id).is_some()
            && let Some(track) = self.scroll_motion.tracks.get(&id)
        {
            let mut offset = self.scroll_offset_f64(id);
            let axes = track.axes.map(|axis| axis.mode.wheel_target().is_some());
            for (offset, axis) in offset.iter_mut().zip(track.axes) {
                if let Some(target) = axis.mode.wheel_target() {
                    *offset = target;
                }
            }
            self.stop_scroll_axes(id, axes);
            self.write_scroll(id, offset, self.scroll_limit(id));
        }
    }

    /// Returns the scroll offset at the far edge of each axis, signed from its layout origin.
    pub fn scroll_limit(&self, id: NodeId) -> [f32; 2] {
        self.measured_scroll_limit(id).unwrap_or_default()
    }

    /// Returns the horizontal and vertical scroll offsets in logical pixels, defaulting to zero.
    pub fn scroll_offset(&self, id: NodeId) -> [f32; 2] {
        self.scroll_offset_f64(id).map(|offset| offset as f32)
    }

    /// Sets the origin used by caller-positioned content in this viewport. Lay out
    /// its content relative to this origin. Scroll offsets and ranges stay absolute.
    pub fn set_scroll_scene_origin(&mut self, id: NodeId, origin: [f64; 2]) -> bool {
        if self.kind(id).is_none() || !origin.into_iter().all(|v| (v as f32).is_finite()) {
            return false;
        }
        let changed = update_sparse(
            &mut self.scroll_scene_origins,
            id,
            (origin != [0.0; 2]).then_some(origin),
        );
        self.scroll_geometry_changed(id, changed)
    }

    /// Returns the scroll viewport's padding box, excluding reserved gutters, in node-local coordinates.
    pub fn scroll_viewport_rect(&self, id: NodeId) -> Option<Rect> {
        self.styles.flags.get(id).filter(|flags| flags.scrolls())?;
        let bounds = self.local_bounds(id)?;
        Some(super::inset_rect(
            Rect::new(0.0, 0.0, bounds.width, bounds.height),
            self.viewport_insets(id),
        ))
    }

    fn measured_scroll_limit(&self, id: NodeId) -> Option<[f32; 2]> {
        let axes = self.styles.flags.get(id)?.scroll_axes();
        let limit = self.layout.scroll_limit(id, self.local_bounds(id)?)?;
        Some(std::array::from_fn(
            |i| if axes[i] { limit[i] } else { 0.0 },
        ))
    }

    /// Sets an offset in layout pixels, clamped to the current scroll range.
    #[must_use]
    pub fn set_scroll_offset(&mut self, id: NodeId, offset: [f32; 2]) -> bool {
        if self.kind(id).is_none() {
            return false;
        }
        self.stop_scroll_motion(id)
            | self.write_scroll(id, offset.map(f64::from), self.scroll_limit(id))
    }

    /// Claims one scroll axis for a controller on this surface, preempting its previous writer.
    pub fn acquire_scroll_write_lease(
        &mut self,
        surface: NodeId,
        node: NodeId,
        axis: u8,
    ) -> Option<ScrollWriteLease> {
        let index = usize::from(axis);
        if *self.scroll_limit(node).get(index)? == 0.0
            || !self.can_interact_in(surface, node, Interaction::Pointer)
            || !self.input_route_policy(surface, node).allows_ui()
        {
            return None;
        }
        self.scroll_motion.generation = self.scroll_motion.generation.wrapping_add(1);
        let lease = self.new_scroll_lease(node, index, self.scroll_motion.generation)?;
        self.stop_scroll_axes(node, axis_vector(index, 1.0).map(|value| value != 0.0));
        self.scroll_motion.tracks.entry(node).or_default().axes[index] = AxisMotion {
            lease: Some(lease),
            owner: Some(AxisOwner::Controller(surface)),
            mode: ScrollMode::Held { overshoot: 0.0 },
        };
        Some(lease)
    }

    /// Writes the leased axis if this lease still owns it. Other axes retain their motion.
    pub fn write_leased_scroll(&mut self, lease: ScrollWriteLease, value: f32) -> bool {
        if self.scroll_write_lease(lease.node, lease.axis) != Some(lease) || !value.is_finite() {
            return false;
        }
        let mut offset = self.scroll_offset_f64(lease.node);
        offset[usize::from(lease.axis)] = f64::from(value);
        self.write_scroll(lease.node, offset, self.scroll_limit(lease.node));
        true
    }

    /// Releases this writer if it still owns the axis.
    pub fn release_scroll_write_lease(&mut self, lease: ScrollWriteLease) {
        if self.scroll_write_lease(lease.node, lease.axis) == Some(lease) {
            self.stop_scroll_axes(lease.node, [lease.axis == 0, lease.axis == 1]);
        }
    }

    /// Reveals a node through its enclosing scroll views on this surface.
    #[must_use]
    pub fn scroll_into_view(&mut self, root: NodeId, id: NodeId) -> bool {
        self.scroll_into_view_aligned(root, id, [RevealAlignment::Nearest; 2])
    }

    /// Reveals a node with the requested physical horizontal and vertical alignment.
    #[must_use]
    pub fn scroll_into_view_aligned(
        &mut self,
        root: NodeId,
        id: NodeId,
        alignment: [RevealAlignment; 2],
    ) -> bool {
        if self.has_presentation_flag(id, crate::semantics::SemanticsFlags::HIDDEN) {
            return false;
        }
        let Some(rect) = self.bounds(id) else {
            return false;
        };
        self.reveal_rect_aligned(root, id, rect, alignment)
    }

    fn write_scroll(&mut self, id: NodeId, offset: [f64; 2], limit: [f32; 2]) -> bool {
        let offset = Self::clamped_scroll(self.scroll_offset_f64(id), offset, limit);
        self.write_clamped_scroll(id, offset)
    }

    fn clamped_scroll(previous: [f64; 2], offset: [f64; 2], limit: [f32; 2]) -> [f64; 2] {
        std::array::from_fn(|i| {
            let value = if offset[i].is_finite() {
                offset[i]
            } else {
                previous[i]
            };
            let limit = f64::from(limit[i]);
            value.clamp(limit.min(0.0), limit.max(0.0))
        })
    }

    fn write_clamped_scroll(&mut self, id: NodeId, offset: [f64; 2]) -> bool {
        let changed = update_sparse(
            &mut self.scroll_offsets,
            id,
            (offset != [0.0; 2]).then_some(offset),
        );
        self.scroll_geometry_changed(id, changed)
    }

    pub(crate) fn reclamp_scroll(&mut self, id: NodeId) {
        let previous = self.scroll_offset_f64(id);
        let limit = self.scroll_limit(id);
        self.write_scroll(id, previous, limit);
        let offset = self.scroll_offset_f64(id);
        self.stop_scroll_axes(
            id,
            std::array::from_fn(|axis| limit[axis] == 0.0 || previous[axis] != offset[axis]),
        );
    }

    pub(crate) fn reveal_scroll_by(&mut self, id: NodeId, delta: [f32; 2]) -> bool {
        let previous = self.scroll_offset_f64(id);
        let offset = std::array::from_fn(|axis| previous[axis] + f64::from(delta[axis]));
        if let Some(limit) = self.measured_scroll_limit(id) {
            self.apply_reveal_offset(id, previous, offset, limit)
        } else {
            let Some(style) = self.styles.flags.get(id) else {
                return false;
            };
            let axes = style.scroll_axes();
            let limit = std::array::from_fn(|axis| {
                if axes[axis] && offset[axis].is_finite() {
                    offset[axis] as f32
                } else {
                    previous[axis] as f32
                }
            });
            self.apply_reveal_offset(id, previous, offset, limit)
        }
    }

    /// Reveals a caller-positioned item by moving to a clamped offset. Leases on
    /// axes whose offsets remain unchanged continue to own those axes.
    #[must_use]
    pub fn set_scroll_offset_for_reveal(&mut self, id: NodeId, offset: [f32; 2]) -> bool {
        let previous = self.scroll_offset_f64(id);
        self.set_scroll_offset_for_reveal_f64(
            id,
            std::array::from_fn(|axis| {
                if offset[axis] == previous[axis] as f32 {
                    previous[axis]
                } else {
                    f64::from(offset[axis])
                }
            }),
        )
    }

    /// Reveals caller-positioned content using an absolute logical offset at full precision.
    #[must_use]
    pub fn set_scroll_offset_for_reveal_f64(&mut self, id: NodeId, offset: [f64; 2]) -> bool {
        self.measured_scroll_limit(id).is_some_and(|limit| {
            self.apply_reveal_offset(id, self.scroll_offset_f64(id), offset, limit)
        })
    }

    fn apply_reveal_offset(
        &mut self,
        id: NodeId,
        previous: [f64; 2],
        offset: [f64; 2],
        limit: [f32; 2],
    ) -> bool {
        let offset = Self::clamped_scroll(previous, offset, limit);
        if offset == previous {
            return false;
        }
        self.stop_scroll_axes(
            id,
            std::array::from_fn(|axis| previous[axis] != offset[axis]),
        );
        self.write_clamped_scroll(id, offset)
    }

    /// Compensates for a signed extent inserted before the visible content.
    /// Call after publishing the new scroll range, with node-based overflow
    /// anchoring disabled when the caller owns the keyed content anchor.
    #[must_use]
    pub fn compensate_prepend(&mut self, id: NodeId, delta: [f32; 2]) -> bool {
        self.measured_scroll_limit(id).is_some() && self.write_anchored_scroll(id, delta)
    }

    pub(super) fn write_anchored_scroll(&mut self, id: NodeId, delta: [f32; 2]) -> bool {
        let limit = self.scroll_limit(id);
        let before = self.scroll_offset_f64(id);
        let mut offset = before;
        for axis in 0..2 {
            let wheel = self.wheel_glide_target(id, axis);
            if wheel.is_none() && self.scroll_write_lease(id, axis as u8).is_some() {
                continue;
            }
            let next = axis_step(limit[axis], before[axis], 0.0, delta[axis], false).offset;
            offset[axis] = next;
            if let Some(target) = wheel
                && let Some(track) = self.scroll_motion.tracks.get_mut(&id)
            {
                let target = axis_step(
                    limit[axis],
                    target,
                    0.0,
                    (next - before[axis]) as f32,
                    false,
                )
                .offset;
                track.axes[axis].mode = track.axes[axis].mode.wheel_to(target);
            }
        }
        self.write_scroll(id, offset, limit)
    }

    pub(crate) fn stop_scroll_motion(&mut self, id: NodeId) -> bool {
        let changed = self
            .scroll_motion
            .tracks
            .remove(&id)
            .is_some_and(|track| track.overshoot() != [0.0; 2]);
        self.scroll_geometry_changed(id, changed)
    }

    fn stop_scroll_axes(&mut self, id: NodeId, axes: [bool; 2]) -> bool {
        let Some(track) = self.scroll_motion.tracks.get_mut(&id) else {
            return false;
        };
        let before = track.overshoot();
        for (axis, stop) in track.axes.iter_mut().zip(axes) {
            if stop {
                *axis = AxisMotion::default();
            }
        }
        let changed = before != track.overshoot();
        if !track.axes.iter().any(|axis| axis.active()) {
            self.scroll_motion.tracks.remove(&id);
        }
        self.scroll_geometry_changed(id, changed)
    }

    /// Applies a discrete wheel write, reserving its destination immediately.
    /// Returns motion, per-axis residual, and which axes contained their residual.
    pub(crate) fn step_scroll(
        &mut self,
        id: NodeId,
        delta: [f32; 2],
    ) -> (bool, [f32; 2], [bool; 2]) {
        if self.scroll_motion.wheel_glides.contains_key(id) && !self.reduced_motion() {
            return self.wheel_glide(id, delta);
        }
        self.step_scroll_immediate(id, delta)
    }

    fn step_scroll_immediate(
        &mut self,
        id: NodeId,
        delta: [f32; 2],
    ) -> (bool, [f32; 2], [bool; 2]) {
        let limit = self.scroll_limit(id);
        let axes = std::array::from_fn(|axis| {
            limit[axis] != 0.0 && delta[axis] != 0.0 && delta[axis].is_finite()
        });
        let steps = self.scroll_steps(id, delta, None);
        let changed = self.stop_scroll_axes(id, axes)
            | self.write_scroll(id, steps.map(|step| step.offset), limit);
        let contained = steps.map(|step| step.contains && step.residual != 0.0);
        (
            changed,
            std::array::from_fn(|axis| {
                if contained[axis] {
                    0.0
                } else {
                    steps[axis].residual
                }
            }),
            contained,
        )
    }

    fn wheel_glide_target(&self, id: NodeId, axis: usize) -> Option<f64> {
        let motion = self.scroll_motion.tracks.get(&id)?.axes[axis];
        let target = motion.mode.wheel_target()?;
        (self.occupant_epoch(id)? == motion.lease?.owner.occupant).then_some(target)
    }

    fn wheel_glide(&mut self, id: NodeId, delta: [f32; 2]) -> (bool, [f32; 2], [bool; 2]) {
        let limit = self.scroll_limit(id);
        let offset = self.scroll_offset_f64(id);
        let contain = self.styles.flags[id].overscroll_behavior == OverscrollBehavior::Contain;
        let root = self.interaction_root(id);
        let mut residual = [0.0; 2];
        let mut contained = [false; 2];
        let mut changed = false;
        let mut visual_changed = false;
        for axis in 0..2 {
            let existing = self.wheel_glide_target(id, axis);
            let extent = f64::from(limit[axis]);
            let target = existing
                .unwrap_or(offset[axis])
                .clamp(extent.min(0.0), extent.max(0.0));
            let step = axis_step(limit[axis], target, 0.0, delta[axis], contain);
            contained[axis] = step.contains && step.residual != 0.0;
            residual[axis] = if contained[axis] { 0.0 } else { step.residual };
            if step.offset == target {
                continue;
            }
            let motion = if existing.is_some() {
                self.scroll_motion.tracks[&id].axes[axis]
            } else {
                self.scroll_motion.generation = self.scroll_motion.generation.wrapping_add(1);
                let Some(lease) = self.new_scroll_lease(id, axis, self.scroll_motion.generation)
                else {
                    continue;
                };
                AxisMotion {
                    lease: Some(lease),
                    owner: Some(AxisOwner::Wheel(root)),
                    ..Default::default()
                }
            };
            let next = &mut self.scroll_motion.tracks.entry(id).or_default().axes[axis];
            visual_changed |= next.overshoot() != 0.0;
            *next = AxisMotion {
                mode: motion.mode.wheel_to(step.offset),
                ..motion
            };
            changed = true;
        }
        self.scroll_geometry_changed(id, visual_changed);
        (changed || visual_changed, residual, contained)
    }

    pub(crate) fn can_chain_edge_scroll(
        &self,
        owner: EdgeScrollOwner,
        from: NodeId,
        axis: usize,
        delta: f32,
    ) -> bool {
        self.next_edge_scroll_step(owner, from, axis, delta)
            .is_some()
    }

    fn next_edge_scroll_step(
        &self,
        owner: EdgeScrollOwner,
        mut id: NodeId,
        axis: usize,
        delta: f32,
    ) -> Option<(NodeId, AxisStep)> {
        loop {
            if !self.can_interact_in(owner.root, id, Interaction::Pointer) {
                return None;
            }
            let limit = self.scroll_limit(id)[axis];
            if limit != 0.0 {
                let offset = self.scroll_offset_f64(id)[axis];
                let contain =
                    self.styles.flags[id].overscroll_behavior == OverscrollBehavior::Contain;
                let step = axis_step(limit, offset, 0.0, delta, contain);
                let leased_by_other = self.scroll_write_lease(id, axis as u8).is_some()
                    && self.scroll_motion.tracks[&id].axes[axis].owner
                        != Some(AxisOwner::Edge(owner));
                if step.offset != offset && !leased_by_other {
                    return Some((id, step));
                }
                if step.contains {
                    return None;
                }
            }
            if self.scroll_chain_boundary(owner.root, id) {
                return None;
            }
            id = self.route_parent(id)?;
        }
    }

    pub(crate) fn chain_edge_scroll(
        &mut self,
        owner: EdgeScrollOwner,
        mut from: NodeId,
        axis: usize,
        mut delta: f32,
    ) -> bool {
        let mut changed = false;
        while let Some((id, step)) = self.next_edge_scroll_step(owner, from, axis, delta) {
            if self.scroll_write_lease(id, axis as u8).is_none() {
                self.scroll_motion.generation = self.scroll_motion.generation.wrapping_add(1);
                let Some(lease) = self.new_scroll_lease(id, axis, self.scroll_motion.generation)
                else {
                    break;
                };
                self.scroll_motion.tracks.entry(id).or_default().axes[axis] = AxisMotion {
                    lease: Some(lease),
                    owner: Some(AxisOwner::Edge(owner)),
                    mode: ScrollMode::Held { overshoot: 0.0 },
                };
            }
            let mut offset = self.scroll_offset_f64(id);
            offset[axis] = step.offset;
            changed |= self.write_scroll(id, offset, self.scroll_limit(id));
            if step.residual == 0.0 || step.contains || self.scroll_chain_boundary(owner.root, id) {
                break;
            }
            let Some(parent) = self.route_parent(id) else {
                break;
            };
            from = parent;
            delta = step.residual;
        }
        changed
    }

    pub(crate) fn retire_edge_scroll_owners(&mut self, matches: impl Fn(EdgeScrollOwner) -> bool) {
        if self.scroll_motion.tracks.is_empty() {
            return;
        }
        self.scroll_motion.tracks.retain(|_, track| {
            for axis in &mut track.axes {
                if let Some(AxisOwner::Edge(owner)) = axis.owner
                    && matches(owner)
                {
                    *axis = AxisMotion::default();
                }
            }
            track.axes.iter().any(|axis| axis.active())
        });
    }

    pub(crate) fn scroll_geometry_changed(&mut self, id: NodeId, changed: bool) -> bool {
        if self.spatial_changed(id, changed) {
            self.refresh_sticky_offsets();
        }
        changed
    }

    pub(crate) fn visual_scroll_offset(&self, id: NodeId) -> [f32; 2] {
        let offset = self.scene_scroll_offset(id);
        match self.scroll_motion.tracks.get(&id) {
            Some(track) => std::array::from_fn(|i| offset[i] + track.axes[i].overshoot()),
            None => offset,
        }
    }

    pub(crate) fn scene_scroll_offset(&self, id: NodeId) -> [f32; 2] {
        let offset = self.scroll_offset_f64(id);
        let origin = self
            .scroll_scene_origins
            .get(id)
            .copied()
            .unwrap_or_default();
        std::array::from_fn(|axis| (offset[axis] - origin[axis]) as f32)
    }

    pub(crate) fn scroll_contains(&self, id: NodeId, delta: [f32; 2]) -> bool {
        self.contained_scroll_axes(id, delta)
            .into_iter()
            .any(|axis| axis)
    }

    pub(crate) fn contained_scroll_axes(&self, id: NodeId, delta: [f32; 2]) -> [bool; 2] {
        self.scroll_steps(id, delta, None).map(|step| step.contains)
    }

    pub(crate) fn scroll_can_move(&self, id: NodeId, axis: usize, delta: f32) -> bool {
        let limit = self.scroll_limit(id)[axis];
        let extent = f64::from(limit);
        let offset = self
            .wheel_glide_target(id, axis)
            .unwrap_or_else(|| self.scroll_offset_f64(id)[axis])
            .clamp(extent.min(0.0), extent.max(0.0));
        axis_step(limit, offset, 0.0, delta, false).offset != offset
    }

    fn scroll_steps(
        &self,
        id: NodeId,
        delta: [f32; 2],
        owner: Option<ScrollOwner>,
    ) -> [AxisStep; 2] {
        let limit = self.scroll_limit(id);
        let offset = self.scroll_offset_f64(id);
        let contain = self
            .styles
            .flags
            .get(id)
            .is_some_and(|style| style.overscroll_behavior == OverscrollBehavior::Contain);
        let motion = self.scroll_motion.tracks.get(&id);
        std::array::from_fn(|axis| {
            let overshoot = motion.map_or(0.0, |track| {
                let motion = track.axes[axis];
                if owner.is_some()
                    && motion.owner.and_then(AxisOwner::session) == owner
                    && motion.mode.held()
                    && !self.reduced_motion()
                {
                    motion.overshoot()
                } else {
                    0.0
                }
            });
            axis_step(limit[axis], offset[axis], overshoot, delta[axis], contain)
        })
    }

    pub(crate) fn route_smooth_wheel<const TRACE: bool>(
        &mut self,
        root: NodeId,
        pointer: PointerId,
        path: &[NodeId],
        delta: [f32; 2],
    ) -> bool {
        let dominant = usize::from(delta[1].abs() > delta[0].abs());
        let order = [dominant, 1 - dominant];
        let mut fallback = [None; 2];
        let mut targets = [None; 2];
        for (index, &hit) in path.iter().enumerate() {
            let id = self.wheel_scroll_target(hit);
            let mut decisions = [None; 2];
            if self.valid_smooth_wheel_target(root, id) {
                let style = self.styles.flags[id];
                let steps = self.scroll_steps(id, delta, None);
                let limit = self.scroll_limit(id);
                let offset = self.scroll_offset_f64(id);
                for axis in order {
                    if !style.scroll_axes()[axis] || targets[axis].is_some() || delta[axis] == 0.0 {
                        continue;
                    }
                    if steps[axis].contains || steps[axis].offset != offset[axis] {
                        targets[axis] = Some((index, id));
                        if TRACE {
                            decisions[axis] = Some(ScrollDecision::Eligible);
                        }
                    } else if !self.reduced_motion() && limit[axis] != 0.0 {
                        fallback[axis].get_or_insert(id);
                        if TRACE {
                            decisions[axis] = Some(ScrollDecision::EdgeFallback);
                        }
                    } else if TRACE {
                        decisions[axis] = Some(ScrollDecision::Chained);
                    }
                }
            }
            if TRACE && self.styles.flags[id].scrolls() {
                self.trace_scroll_candidate(hit, id, decisions);
            }
            if targets[dominant].is_some() || self.has_node_event(hit, &EventKind::Wheel) {
                break;
            }
        }
        let axis = if self.scroll_motion.sample.is_some()
            && let [Some((horizontal, _)), Some((vertical, _))] = targets
            && horizontal != vertical
        {
            usize::from(vertical < horizontal)
        } else if targets[dominant].is_some() || fallback[dominant].is_some() {
            dominant
        } else {
            1 - dominant
        };
        let target = targets[axis];
        for &hit in &path[..target.map_or(path.len(), |(index, _)| index)] {
            if self.trigger(hit, &EventKind::Wheel, pointer.source()) {
                if TRACE {
                    self.trace_decision(RoutingReason::WheelHandler, None, Some(hit));
                }
                return true;
            }
        }
        let Some(id) = target.map(|(_, id)| id).or(fallback[axis]) else {
            return false;
        };
        let Some(target) = self.occupant_id(id) else {
            return false;
        };
        let owner = self.wheel_owner(root, pointer);
        let now = self.scroll_input_time();
        self.scroll_motion
            .insert_session(owner, WheelSequence::Implied, now)
            .lock = WheelLock::Target(target, axis);
        self.chain_smooth_wheel::<TRACE>(root, pointer, id, delta, false);
        true
    }

    pub(crate) fn chain_smooth_wheel<const TRACE: bool>(
        &mut self,
        root: NodeId,
        pointer: PointerId,
        id: NodeId,
        delta: [f32; 2],
        latched: bool,
    ) {
        self.refresh_smooth_wheel(root, pointer);
        let delta = if self.scroll_motion.sample.is_none() {
            let axes = self.styles.flags[id].scroll_axes();
            std::array::from_fn(|axis| if axes[axis] { delta[axis] } else { 0.0 })
        } else {
            delta
        };
        self.chain_scroll::<TRACE>(self.wheel_owner(root, pointer), id, delta, None, latched);
    }

    fn chain_scroll<const TRACE: bool>(
        &mut self,
        owner: ScrollOwner,
        mut id: NodeId,
        mut delta: [f32; 2],
        point: Option<[f32; 2]>,
        mut latched: bool,
    ) -> Option<NodeId> {
        let mut receiver = None;
        while delta != [0.0; 2] {
            let boundary = self.scroll_chain_boundary(owner.root, id);
            if self.valid_smooth_wheel_target(owner.root, id) {
                let local = self.scroll_local_delta(id, point, delta);
                let steps = self.scroll_steps(id, local, Some(owner));
                let mut residual = [0.0; 2];
                let mut bounce = [false; 2];
                for (axis, step) in steps.into_iter().enumerate() {
                    if step.residual == 0.0 {
                        continue;
                    }
                    let lane =
                        self.scroll_surface_delta(id, point, axis_vector(axis, step.residual));
                    if !boundary
                        && !step.contains
                        && (self.scroll_limit(id)[axis] == 0.0
                            || self.ancestor_accepts_scroll(owner.root, id, lane, point))
                    {
                        for (total, value) in residual.iter_mut().zip(lane) {
                            *total += value;
                        }
                    } else {
                        bounce[axis] = true;
                    }
                }
                if self.apply_session_steps::<TRACE>(owner, id, local, steps, bounce, latched)
                    || steps.iter().any(|step| step.contains)
                {
                    receiver = Some(id);
                }
                delta = residual;
                latched = true;
            }
            if boundary {
                break;
            }
            let Some(parent) = self.route_parent(id) else {
                break;
            };
            id = parent;
        }
        receiver
    }

    fn ancestor_accepts_scroll(
        &self,
        root: NodeId,
        id: NodeId,
        delta: [f32; 2],
        point: Option<[f32; 2]>,
    ) -> bool {
        let mut ancestor = self.route_parent(id);
        while let Some(node) = ancestor {
            if self.valid_smooth_wheel_target(root, node) {
                let local = self.scroll_local_delta(node, point, delta);
                let steps = self.scroll_steps(node, local, None);
                if steps
                    .iter()
                    .zip(self.scroll_offset_f64(node))
                    .any(|(step, offset)| step.offset != offset || step.contains)
                {
                    return true;
                }
            }
            if self.scroll_chain_boundary(root, node) {
                break;
            }
            ancestor = self.route_parent(node);
        }
        false
    }

    fn scroll_local_delta(&self, id: NodeId, point: Option<[f32; 2]>, delta: [f32; 2]) -> [f32; 2] {
        let Some([x, y]) = point else { return delta };
        let Some(space) = self.node_to_surface(id) else {
            return [0.0; 2];
        };
        if let Some(affine) = space.affine() {
            return affine
                .inverse(1e-6)
                .map_or([0.0; 2], |inverse| affine_delta(inverse, delta));
        }
        let Some([a, b]) = space.unproject([x, y]) else {
            return [0.0; 2];
        };
        let Some([c, d]) = space.unproject([x + delta[0], y + delta[1]]) else {
            return [0.0; 2];
        };
        clean_delta([c - a, d - b])
    }

    fn scroll_surface_delta(
        &self,
        id: NodeId,
        point: Option<[f32; 2]>,
        delta: [f32; 2],
    ) -> [f32; 2] {
        let Some([x, y]) = point else { return delta };
        let Some(space) = self.node_to_surface(id) else {
            return [0.0; 2];
        };
        if let Some(affine) = space.affine() {
            return affine_delta(affine, delta);
        }
        let Some([a, b]) = space.unproject([x, y]) else {
            return [0.0; 2];
        };
        let Some([c, d]) = space.point([a + delta[0], b + delta[1]]) else {
            return [0.0; 2];
        };
        clean_delta([c - x, d - y])
    }

    fn apply_session_steps<const TRACE: bool>(
        &mut self,
        owner: ScrollOwner,
        id: NodeId,
        delta: [f32; 2],
        steps: [AxisStep; 2],
        bounce: [bool; 2],
        latched: bool,
    ) -> bool {
        let limit = self.scroll_limit(id);
        let before = self.scroll_offset_f64(id);
        let visual_before = self.visual_scroll_offset(id);
        let axes: [bool; 2] = std::array::from_fn(|axis| delta[axis] != 0.0 && limit[axis] != 0.0);
        let reduced = self.reduced_motion();
        let mut changed = false;
        for axis in 0..2 {
            if !axes[axis] {
                continue;
            }
            let step = steps[axis];
            let overshoot = if reduced {
                0.0
            } else if bounce[axis] {
                (step.overshoot + step.residual * 0.28).clamp(-MAX_OVERSHOOT, MAX_OVERSHOOT)
            } else {
                step.overshoot
            };
            if step.offset == before[axis] && !step.contains && overshoot == step.prior_overshoot {
                continue;
            }
            if let Some(lease) = self.session_scroll_lease(owner, id, axis) {
                let track = &mut self.scroll_motion.tracks.entry(id).or_default().axes[axis];
                changed |= track.overshoot() != overshoot;
                *track = AxisMotion {
                    lease: Some(lease),
                    owner: Some(AxisOwner::Session(owner)),
                    mode: ScrollMode::Held { overshoot },
                };
            }
        }
        changed = self.write_scroll(id, steps.map(|step| step.offset), limit)
            | self.scroll_geometry_changed(id, changed);
        let offset = self.scroll_offset_f64(id);
        let visual = self.visual_scroll_offset(id);
        let decisions = std::array::from_fn(|axis| {
            (axes[axis] || delta[axis] != 0.0).then_some(if offset[axis] != before[axis] {
                ScrollDecision::Scrolled
            } else if visual[axis] != visual_before[axis] {
                ScrollDecision::Overscrolled
            } else if steps[axis].contains {
                ScrollDecision::Contained
            } else if bounce[axis] {
                ScrollDecision::LockedBoundary
            } else {
                ScrollDecision::Chained
            })
        });
        let contained = steps
            .into_iter()
            .any(|step| step.contains && step.residual != 0.0);
        if TRACE && axes.into_iter().any(|axis| axis) {
            if latched {
                self.trace_scroll_candidate(id, id, decisions);
            } else {
                self.trace_selected_scroll(id, decisions);
            }
            if contained {
                self.trace_decision(RoutingReason::Contained, Some(id), Some(id));
            } else if changed {
                self.trace_decision(RoutingReason::Scrolled, None, Some(id));
            } else {
                self.trace_decision(RoutingReason::LockedScrollBoundary, Some(id), Some(id));
            }
        }
        for (axis, decision) in decisions.into_iter().enumerate() {
            if let Some(decision) = decision {
                self.record_diagnostic(FrameDiagnosticRecord::ScrollDecision {
                    node: id,
                    source: owner.source,
                    axis: axis as u8,
                    decision,
                });
            }
        }
        changed
    }

    pub(crate) fn smooth_wheel_route(
        &mut self,
        root: NodeId,
        pointer: PointerId,
        delta: [f32; 2],
    ) -> Option<WheelRoute> {
        let owner = self.wheel_owner(root, pointer);
        let gesture = self.scroll_motion.sessions.get(&owner)?;
        if gesture.expired(self.scroll_input_time()) {
            self.finish_smooth_wheel(root, pointer, false);
            return None;
        }
        let (target, axis) = match gesture.lock {
            WheelLock::Number(target) => {
                if self.valid_number_wheel_target(root, target) {
                    return Some(WheelRoute::Number(target.node));
                }
                self.retire_wheel_gesture(owner, target.node);
                return None;
            }
            WheelLock::Target(target, axis) => (target, axis),
            _ => return None,
        };
        let id = target.node;
        if !target.is_live_in(self)
            || !self.valid_smooth_wheel_target(root, id)
            || !self.styles.flags[id].scroll_axes()[axis]
        {
            self.retire_wheel_gesture(owner, id);
            return None;
        }
        if self.scroll_motion.sample.is_some() {
            return Some(WheelRoute::Locked(id));
        }
        let axes = self.styles.flags[id].scroll_axes();
        if !axes
            .into_iter()
            .zip(delta)
            .any(|(enabled, step)| enabled && step != 0.0)
        {
            self.scroll_motion.sessions.get_mut(&owner)?.lock = WheelLock::Unlocked;
            self.stop_scroll_owner(owner);
            return None;
        }
        let limit = self.scroll_limit(id);
        if !(0..2).any(|axis| axes[axis] && delta[axis] != 0.0 && limit[axis] != 0.0) {
            self.scroll_motion.sessions.get_mut(&owner)?.lock = WheelLock::Unlocked;
            self.stop_scroll_owner(owner);
            return Some(WheelRoute::Exhausted(id));
        }
        Some(WheelRoute::Locked(id))
    }

    fn valid_smooth_wheel_target(&self, root: NodeId, id: NodeId) -> bool {
        self.styles
            .flags
            .get(id)
            .is_some_and(|flags| flags.scrolls())
            && self.can_interact_in(root, id, Interaction::Pointer)
            && self.input_route_policy(root, id).allows_ui()
    }

    pub(crate) fn refresh_smooth_wheel(&mut self, root: NodeId, pointer: PointerId) {
        let now = self.scroll_input_time();
        let owner = self.wheel_owner(root, pointer);
        if let Some(gesture) = self.scroll_motion.sessions.get_mut(&owner) {
            let sequence = match gesture.sequence {
                WheelSequence::Handoff => WheelSequence::Phased,
                sequence => sequence,
            };
            if gesture.state == ScrollSessionState::AwaitMomentum {
                gesture.state = ScrollSessionState::NativeMomentum;
            }
            gesture.refresh(sequence, now);
        }
    }

    pub(crate) fn refresh_overlay_wheel_boundary(&mut self, root: NodeId, pointer: PointerId) {
        let now = self.scroll_input_time();
        if let Some(gesture) = self
            .scroll_motion
            .sessions
            .get(&self.wheel_owner(root, pointer))
            && gesture.boundary.is_some()
            && !gesture.expired(now)
        {
            self.refresh_smooth_wheel(root, pointer);
        }
    }

    pub(crate) fn begin_smooth_wheel(&mut self, root: NodeId, pointer: PointerId) -> bool {
        let released = self.finish_smooth_wheel(root, pointer, false);
        let owner = self.wheel_owner(root, pointer);
        let now = self.scroll_input_time();
        self.scroll_motion
            .insert_session(owner, WheelSequence::Phased, now);
        released
    }

    /// Whether a reveal is queued for the layer's next layout pass.
    pub fn has_pending_layer_reveal(&self, layer: NodeId) -> bool {
        self.layout.pending_layer_reveals.contains_key(&layer)
    }

    pub(crate) fn wheel_tombstone(&self, root: NodeId, pointer: PointerId) -> Option<NodeId> {
        let gesture = self
            .scroll_motion
            .sessions
            .get(&self.wheel_owner(root, pointer))?;
        match gesture.lock {
            WheelLock::SwallowingUntilEnded(id)
                if self.scroll_motion.sample.is_some()
                    || gesture.sequence == WheelSequence::Phased
                    || !gesture.expired(self.scroll_input_time()) =>
            {
                Some(id)
            }
            _ => None,
        }
    }

    pub(crate) fn remember_smooth_wheel_sample(
        &mut self,
        root: NodeId,
        pointer: PointerId,
        point: [f32; 2],
        delta: [f32; 2],
    ) {
        let owner = self.wheel_owner(root, pointer);
        if let Some(gesture) = self.scroll_motion.sessions.get_mut(&owner) {
            gesture.remember_sample(point, wheel_direction(delta));
        }
    }

    pub(crate) fn consume_retired_wheel(
        &mut self,
        root: NodeId,
        pointer: PointerId,
        point: [f32; 2],
        delta: [f32; 2],
        phase: ScrollPhase,
    ) -> Option<NodeId> {
        let now = self.scroll_input_time();
        let owner = self.wheel_owner(root, pointer);
        let gesture = self.scroll_motion.sessions.get_mut(&owner)?;
        let WheelLock::SwallowingUntilEnded(id) = gesture.lock else {
            return None;
        };
        let direction = wheel_direction(delta);
        if phase == ScrollPhase::Cancelled {
            self.scroll_motion.sessions.remove(&owner);
            return Some(id);
        }
        if self.scroll_motion.sample.is_none()
            && gesture.sequence != WheelSequence::Phased
            && (gesture.expired(now)
                || phase == ScrollPhase::Moved && !gesture.continues_from(point, direction))
        {
            self.scroll_motion.sessions.remove(&owner);
            return None;
        }
        // The finger phase ends before momentum starts. Keep swallowing compatible samples
        // while they arrive within the idle window, without reviving the retired target.
        let sequence = if phase == ScrollPhase::Ended {
            WheelSequence::Handoff
        } else {
            gesture.sequence
        };
        gesture.remember_sample(point, direction);
        gesture.refresh(sequence, now);
        Some(id)
    }

    pub(crate) fn set_wheel_origin(
        &mut self,
        root: NodeId,
        pointer: PointerId,
        origin: Option<NodeId>,
        boundary: Option<NodeId>,
    ) {
        let now = self.scroll_input_time();
        let owner = self.wheel_owner(root, pointer);
        let origin = origin.and_then(|id| self.occupant_id(id));
        let boundary = boundary.and_then(|id| self.occupant_id(id));
        let gesture = if boundary.is_some() {
            Some(
                self.scroll_motion
                    .insert_session(owner, WheelSequence::Implied, now),
            )
        } else {
            self.scroll_motion.sessions.get_mut(&owner)
        };
        if let Some(gesture) = gesture {
            gesture.origin = origin;
            gesture.boundary = boundary;
        }
    }

    pub(crate) fn take_wheel_origin(
        &mut self,
        root: NodeId,
        pointer: PointerId,
    ) -> (Option<NodeId>, Option<NodeId>) {
        let owner = self.wheel_owner(root, pointer);
        if self
            .scroll_motion
            .sessions
            .get(&owner)
            .is_some_and(|gesture| {
                !matches!(gesture.lock, WheelLock::SwallowingUntilEnded(_))
                    && gesture.expired(self.scroll_input_time())
            })
        {
            self.finish_smooth_wheel(root, pointer, false);
        }
        if let Some(retired) = self
            .scroll_motion
            .sessions
            .get(&owner)
            .and_then(|session| session.targets().find(|&target| !target.is_live_in(self)))
        {
            self.retire_wheel_gesture(owner, retired.node);
        }
        self.scroll_motion
            .sessions
            .get_mut(&owner)
            .map_or((None, None), |gesture| {
                (
                    gesture.origin.take().map(|target| target.node),
                    gesture.boundary.map(|target| target.node),
                )
            })
    }

    pub(crate) fn finish_smooth_wheel(
        &mut self,
        root: NodeId,
        pointer: PointerId,
        retain_for_handoff: bool,
    ) -> bool {
        let owner = self.wheel_owner(root, pointer);
        let Some(mut session) = self.scroll_motion.sessions.remove(&owner) else {
            return false;
        };
        if retain_for_handoff
            && (self.scroll_motion.sample.is_some()
                || session.lock.target().is_some()
                || session.boundary.is_some()
                || session.state == ScrollSessionState::RetiredTail)
        {
            if self.scroll_motion.sample.is_some()
                && session.state == ScrollSessionState::NativeMomentum
            {
                let retired = session.targets().next().map_or(root, |target| target.node);
                session.state = ScrollSessionState::RetiredTail;
                session.lock = WheelLock::SwallowingUntilEnded(retired);
            } else if session.state != ScrollSessionState::RetiredTail {
                session.state = ScrollSessionState::AwaitMomentum;
            }
            session.refresh(WheelSequence::Handoff, self.scroll_input_time());
            self.scroll_motion.sessions.insert(owner, session);
        }
        self.release_scroll_owner(owner)
    }

    fn release_scroll_owner(&mut self, owner: ScrollOwner) -> bool {
        let mut released = false;
        self.scroll_motion.tracks.retain(|_, track| {
            for axis in &mut track.axes {
                if axis.owner == Some(AxisOwner::Session(owner)) && axis.mode.held() {
                    axis.mode = axis.mode.release(0.0);
                    if !axis.active() {
                        *axis = AxisMotion::default();
                    }
                    released = true;
                }
            }
            track.axes.iter().any(|axis| axis.active())
        });
        released
    }

    fn stop_scroll_owner(&mut self, owner: ScrollOwner) -> bool {
        let stops: smallvec::SmallVec<[_; 8]> = self
            .scroll_motion
            .tracks
            .iter()
            .filter_map(|(&id, track)| {
                let axes = track
                    .axes
                    .map(|axis| axis.owner == Some(AxisOwner::Session(owner)));
                (axes != [false; 2]).then_some((id, axes))
            })
            .collect();
        let mut changed = false;
        for (id, axes) in stops {
            changed |= self.stop_scroll_axes(id, axes);
        }
        changed
    }

    pub(crate) fn cancel_smooth_wheel(&mut self, root: NodeId, pointer: PointerId) -> bool {
        self.cancel_scroll_owner(ScrollOwner::legacy(
            root,
            self.scroll_motion.legacy_device,
            pointer,
        ))
    }

    pub(crate) fn cancel_scroll_phase(&mut self, root: NodeId, pointer: PointerId) -> bool {
        self.cancel_scroll_owner(self.wheel_owner(root, pointer))
    }

    fn cancel_scroll_owner(&mut self, owner: ScrollOwner) -> bool {
        self.scroll_motion.sessions.remove(&owner).is_some() | self.stop_scroll_owner(owner)
    }

    fn retire_wheel_gesture(&mut self, owner: ScrollOwner, retired: NodeId) {
        let Some(gesture) = self.scroll_motion.sessions.get_mut(&owner) else {
            return;
        };
        gesture.state = ScrollSessionState::RetiredTail;
        gesture.lock = WheelLock::SwallowingUntilEnded(retired);
        gesture.origin = None;
        gesture.boundary = None;
        self.stop_scroll_owner(owner);
    }

    pub(crate) fn retire_wheel_targets_in(&mut self, root: NodeId, subtree: bool) {
        self.retire_sessions(|tree, _, target| {
            target.node == root || subtree && tree.is_within(target.node, root)
        });
    }

    pub(crate) fn retire_unavailable_wheel_targets(&mut self) {
        self.retire_sessions(|tree, root, target| {
            !target.is_live_in(tree)
                || !tree.can_interact_in(root, target.node, Interaction::Pointer)
                || !tree.input_route_policy(root, target.node).allows_ui()
        });
    }

    pub(crate) fn retire_engine_only_scroll_tracks(&mut self) {
        while let Some((node, axes)) =
            self.scroll_motion.tracks.iter().find_map(|(&node, track)| {
                let axes = track.axes.map(|axis| {
                    axis.owner.is_some_and(|owner| {
                        !self.input_route_policy(owner.root(), node).allows_ui()
                    })
                });
                (axes != [false; 2]).then_some((node, axes))
            })
        {
            self.stop_scroll_axes(node, axes);
        }
    }

    fn retire_sessions(&mut self, retire: impl Fn(&Self, NodeId, OccupantId) -> bool) {
        let retired: smallvec::SmallVec<[_; 4]> = self
            .scroll_motion
            .sessions
            .iter()
            .filter_map(|(&owner, gesture)| {
                gesture
                    .targets()
                    .find(|&target| retire(self, owner.root, target))
                    .map(|target| (owner, target.node))
            })
            .collect();
        for (owner, id) in retired {
            self.retire_wheel_gesture(owner, id);
        }
    }

    pub(crate) fn start_touch_pan(&mut self, root: NodeId, origin: NodeId, sample: ScrollSample) {
        let Some(target) = self.occupant_id(origin) else {
            return;
        };
        let owner = ScrollOwner::physical(root, sample.source);
        self.stop_scroll_owner(owner);
        self.scroll_motion.sessions.remove(&owner);
        let now = sample.time_ns as f64 / 1e9;
        let session = self
            .scroll_motion
            .insert_session(owner, WheelSequence::Phased, now);
        session.pan = Some(TouchPan {
            origin: target,
            receiver: origin,
            last_input: now,
            velocity: [0.0; 2],
            point: sample.point,
            sampled: false,
        });
        if let Some(receiver) =
            self.chain_scroll::<false>(owner, origin, sample.delta, Some(sample.point), false)
            && let Some(pan) = self
                .scroll_motion
                .sessions
                .get_mut(&owner)
                .and_then(|session| session.pan.as_mut())
        {
            pan.receiver = receiver;
        }
    }

    pub(crate) fn move_touch_pan(&mut self, root: NodeId, sample: ScrollSample) {
        let owner = ScrollOwner::physical(root, sample.source);
        let Some(pan) = self
            .scroll_motion
            .sessions
            .get_mut(&owner)
            .filter(|session| session.state == ScrollSessionState::Direct)
            .and_then(|session| session.pan.as_mut())
        else {
            return;
        };
        let now = sample.time_ns as f64 / 1e9;
        let seconds = (now - pan.last_input) as f32;
        let dt = if seconds > 0.0 {
            seconds.clamp(0.004, 0.08)
        } else {
            1.0 / 60.0
        };
        let delta = sample
            .delta
            .map(|step| if step.is_finite() { step } else { 0.0 });
        pan.velocity = std::array::from_fn(|axis| {
            if seconds > 0.1 {
                0.0
            } else {
                (pan.velocity[axis] * 0.28 + delta[axis] / dt * 0.72).clamp(-2400.0, 2400.0)
            }
        });
        pan.last_input = now;
        pan.point = sample.point;
        pan.sampled = true;
        let origin = pan.origin.node;
        if let Some(receiver) =
            self.chain_scroll::<false>(owner, origin, delta, Some(sample.point), true)
            && let Some(pan) = self
                .scroll_motion
                .sessions
                .get_mut(&owner)
                .and_then(|session| session.pan.as_mut())
        {
            pan.receiver = receiver;
        }
    }

    pub(crate) fn touch_pan_target(&self, root: NodeId, source: ScrollSourceId) -> Option<NodeId> {
        self.scroll_motion
            .sessions
            .get(&ScrollOwner::physical(root, source))?
            .pan
            .map(|pan| pan.receiver)
    }

    pub(crate) fn finish_touch_pan(&mut self, root: NodeId, source: ScrollSourceId, time_ns: u64) {
        let owner = ScrollOwner::physical(root, source);
        let Some(pan) = self
            .scroll_motion
            .sessions
            .get(&owner)
            .filter(|session| session.state == ScrollSessionState::Direct)
            .and_then(|session| session.pan)
        else {
            return;
        };
        let mut velocity = if !self.reduced_motion()
            && pan.sampled
            && time_ns as f64 / 1e9 - pan.last_input < 0.10
        {
            pan.velocity
        } else {
            [0.0; 2]
        };
        let mut node = pan.origin.is_live_in(self).then_some(pan.origin.node);
        while let Some(id) = node {
            let boundary = self.scroll_chain_boundary(root, id);
            if velocity == [0.0; 2] {
                break;
            }
            let mut local = self.scroll_local_delta(id, Some(pan.point), velocity);
            let epoch = self.occupant_epoch(id);
            if let Some(track) = self.scroll_motion.tracks.get_mut(&id) {
                for (motion, delta) in track.axes.iter_mut().zip(&mut local) {
                    if motion.owner == Some(AxisOwner::Session(owner))
                        && motion.mode.held()
                        && motion
                            .lease
                            .is_some_and(|lease| epoch == Some(lease.owner.occupant))
                    {
                        let released = motion.mode.release(std::mem::take(delta));
                        if matches!(released, ScrollMode::Idle) {
                            *motion = AxisMotion::default();
                        } else {
                            motion.mode = released;
                        }
                    }
                }
            }
            if boundary {
                break;
            }
            velocity = self.scroll_surface_delta(id, Some(pan.point), local);
            node = self.route_parent(id);
        }
        self.release_scroll_owner(owner);
        if let Some(session) = self.scroll_motion.sessions.get_mut(&owner) {
            session.state = ScrollSessionState::Fling;
            session.idle_left = WHEEL_IDLE_SECONDS;
        }
    }

    pub(crate) fn cancel_touch_pan(&mut self, root: NodeId, source: ScrollSourceId) -> bool {
        self.cancel_scroll_owner(ScrollOwner::physical(root, source))
    }

    pub(crate) fn retire_scroll_occupant(&mut self, occupant: crate::OccupantId) {
        if occupant.tree == self.id() {
            self.retire_sessions(|_, _, target| target == occupant);
            let owners = self
                .scroll_motion
                .tracks
                .get(&occupant.node)
                .map_or([None; 2], |track| {
                    track.axes.map(|axis| {
                        axis.lease
                            .filter(|lease| lease.owner.occupant == occupant.epoch)
                            .and(axis.owner)
                    })
                });
            for owner in owners.into_iter().flatten().filter_map(AxisOwner::session) {
                self.retire_wheel_gesture(owner, occupant.node);
            }
            self.stop_scroll_axes(occupant.node, owners.map(|owner| owner.is_some()));
        }
    }

    pub(crate) fn stop_inertial_scroll_at(&mut self, id: NodeId) -> bool {
        let Some(track) = self.scroll_motion.tracks.get(&id) else {
            return false;
        };
        self.stop_scroll_axes(id, track.axes.map(|axis| !axis.mode.held()))
    }

    pub(crate) fn tick_scroll_motion(&mut self, dt: f32) -> bool {
        if (self.scroll_motion.tracks.is_empty() && self.scroll_motion.sessions.is_empty())
            || dt <= 0.0 && !self.reduced_motion()
        {
            return false;
        }
        for session in self.scroll_motion.sessions.values_mut() {
            session.idle_left -= dt;
        }
        let mut tracks = mem::take(&mut self.scroll_motion.tracks);
        let mut retained = mem::take(&mut self.scroll_motion.resting);
        let reduced = self.reduced_motion();
        let mut changed = false;
        let mut impacts = smallvec::SmallVec::<[_; 8]>::new();
        for (id, mut track) in tracks.drain() {
            let limit = self.scroll_limit(id);
            let mut offset = self.scroll_offset_f64(id);
            let old = track.overshoot();
            for (index, axis) in track.axes.iter_mut().enumerate() {
                if !axis.active() {
                    continue;
                }
                if limit[index] == 0.0
                    || !self.is_available(id)
                    || axis
                        .lease
                        .is_none_or(|lease| self.occupant_epoch(id) != Some(lease.owner.occupant))
                {
                    *axis = AxisMotion::default();
                    continue;
                }
                let mut axis_dt = dt;
                if axis.mode.held()
                    && let Some(session) = axis
                        .owner
                        .and_then(AxisOwner::session)
                        .and_then(|owner| self.scroll_motion.sessions.get(&owner))
                    && session.pan.is_none()
                    && session.idle_left <= 0.0
                {
                    axis_dt = (-session.idle_left).min(dt);
                    axis.mode = axis.mode.release(0.0);
                }
                let (mode, next, impact) =
                    axis.mode
                        .tick(offset[index], limit[index], axis_dt, reduced);
                offset[index] = next;
                if let Some(impact) = impact
                    && let (Some(AxisOwner::Session(owner)), Some(lease)) = (axis.owner, axis.lease)
                {
                    impacts.push((owner, lease, impact));
                }
                if matches!(mode, ScrollMode::Idle) {
                    *axis = AxisMotion::default();
                } else {
                    axis.mode = mode;
                }
            }
            changed |= self.write_scroll(id, offset, limit);
            changed |= self.spatial_changed(id, old != track.overshoot());
            if track.axes.iter().any(|axis| axis.active()) {
                retained.insert(id, track);
            }
        }
        self.scroll_motion.tracks = retained;
        self.scroll_motion.resting = tracks;
        impacts.sort_unstable_by_key(|(_, lease, _)| {
            (lease.owner.registration_gen, lease.node, lease.axis)
        });
        for (owner, lease, impact) in impacts {
            changed |= self.route_fling_impact(owner, lease, impact);
        }
        if changed {
            self.refresh_sticky_offsets();
        }
        let tracks = &self.scroll_motion.tracks;
        self.scroll_motion.sessions.retain(|owner, session| {
            match session.state {
                ScrollSessionState::Direct if session.pan.is_some() => return true,
                ScrollSessionState::Fling => {
                    if tracks.values().any(|track| {
                        track.axes.iter().any(|axis| {
                            axis.owner == Some(AxisOwner::Session(*owner)) && axis.active()
                        })
                    }) {
                        return true;
                    }
                    session.state = ScrollSessionState::RetiredTail;
                    session.idle_left = WHEEL_IDLE_SECONDS;
                }
                ScrollSessionState::RetiredTail
                    if owner.legacy && session.sequence == WheelSequence::Phased =>
                {
                    return true;
                }
                _ => {}
            }
            session.idle_left > 0.0
        });
        changed || self.scroll_motion.running()
    }

    pub(crate) fn cancel_surface_scroll(&mut self, root: NodeId) -> bool {
        self.scroll_motion
            .sessions
            .retain(|owner, _| owner.root != root);
        self.stop_surface_scroll_tracks(root)
    }

    fn route_fling_impact(
        &mut self,
        owner: ScrollOwner,
        lease: ScrollWriteLease,
        impact: AxisImpact,
    ) -> bool {
        let Some(point) = self
            .scroll_motion
            .sessions
            .get(&owner)
            .and_then(|session| session.pan.map(|pan| pan.point))
        else {
            return false;
        };
        let mut changed = false;
        let mut impacts = smallvec::SmallVec::<[_; 8]>::new();
        impacts.push((lease, impact));
        while let Some((lease, impact)) = impacts.pop() {
            let node = lease.node;
            let axis = usize::from(lease.axis);
            if self.occupant_epoch(node) != Some(lease.owner.occupant) {
                continue;
            }
            let velocity = axis_vector(axis, impact.velocity);
            let contained = self.contained_scroll_axes(node, velocity)[axis];
            let next = (!contained && !self.scroll_chain_boundary(owner.root, node))
                .then(|| self.fling_receiver(owner.root, node, point, velocity))
                .flatten();
            if let Some((id, velocity)) = next {
                let mut offset = self.scroll_offset_f64(id);
                let limit = self.scroll_limit(id);
                for axis in 0..2 {
                    if velocity[axis] == 0.0 {
                        continue;
                    }
                    let Some(lease) = self.session_scroll_lease(owner, id, axis) else {
                        continue;
                    };
                    let (mode, next, impact) = tick_fling_axis(
                        velocity[axis],
                        limit[axis],
                        offset[axis],
                        impact.time_left,
                    );
                    offset[axis] = next;
                    if let Some(impact) = impact {
                        impacts.push((lease, impact));
                    } else if !matches!(mode, ScrollMode::Idle) {
                        self.scroll_motion.tracks.entry(id).or_default().axes[axis] = AxisMotion {
                            lease: Some(lease),
                            owner: Some(AxisOwner::Session(owner)),
                            mode,
                        };
                    }
                }
                changed |= self.write_scroll(id, offset, limit);
            } else {
                let rebound = ScrollMode::Rebound(Rebound {
                    start: 0.0,
                    velocity: impact.velocity * 0.12,
                    elapsed: 0.0,
                });
                let (mode, _, _) = rebound.tick(0.0, 0.0, impact.time_left, false);
                if !matches!(mode, ScrollMode::Idle) {
                    changed |= self.spatial_changed(node, mode.overshoot() != 0.0);
                    self.scroll_motion.tracks.entry(node).or_default().axes[axis] = AxisMotion {
                        lease: Some(lease),
                        owner: Some(AxisOwner::Session(owner)),
                        mode,
                    };
                }
            }
        }
        changed
    }

    fn fling_receiver(
        &self,
        root: NodeId,
        from: NodeId,
        point: [f32; 2],
        velocity: [f32; 2],
    ) -> Option<(NodeId, [f32; 2])> {
        let velocity = self.scroll_surface_delta(from, Some(point), velocity);
        let mut ancestor = self.route_parent(from);
        while let Some(id) = ancestor {
            if self.valid_smooth_wheel_target(root, id) {
                let mut local = self.scroll_local_delta(id, Some(point), velocity);
                let steps = self.scroll_steps(id, local, None);
                let offset = self.scroll_offset_f64(id);
                for axis in 0..2 {
                    if self.scroll_write_lease(id, axis as u8).is_some()
                        || !steps[axis].contains && steps[axis].offset == offset[axis]
                    {
                        local[axis] = 0.0;
                    }
                }
                if local != [0.0; 2] {
                    return Some((id, local));
                }
            }
            if self.scroll_chain_boundary(root, id) {
                break;
            }
            ancestor = self.route_parent(id);
        }
        None
    }

    pub(crate) fn blur_surface_scroll(&mut self, root: NodeId) -> bool {
        let retired: smallvec::SmallVec<[_; 4]> = self
            .scroll_motion
            .sessions
            .iter()
            .filter_map(|(&owner, gesture)| {
                (owner.root == root).then_some((owner, gesture.boundary?.node))
            })
            .collect();
        let stopped = self.stop_surface_scroll_tracks(root);
        for (owner, boundary) in retired {
            self.retire_wheel_gesture(owner, boundary);
        }
        self.scroll_motion.sessions.retain(|owner, gesture| {
            owner.root != root || matches!(gesture.lock, WheelLock::SwallowingUntilEnded(_))
        });
        stopped
    }

    fn stop_surface_scroll_tracks(&mut self, root: NodeId) -> bool {
        self.retire_scroll_tracks(|tree, id, track| {
            track
                .axes
                .iter()
                .any(|axis| axis.owner.is_some_and(|owner| owner.root() == root))
                || tree.is_within(id, root)
                || tree.layers.surface(tree.routed_root(id)) == Some(root)
        })
    }

    pub(crate) fn stop_unheld_scroll_in(&mut self, root: NodeId) {
        let nodes: smallvec::SmallVec<[_; 8]> = self
            .scroll_motion
            .tracks
            .keys()
            .copied()
            .filter(|&id| self.is_within(id, root))
            .collect();
        for id in nodes {
            self.stop_inertial_scroll_at(id);
        }
    }

    pub(crate) fn stop_blocked_scroll(&mut self, root: NodeId) {
        self.retire_scroll_tracks(|tree, id, _| {
            tree.surface_ancestors(id).any(|node| node == root)
                && !tree.can_interact_in(root, id, crate::behaviors::Interaction::Pointer)
        });
    }

    fn retire_scroll_tracks(
        &mut self,
        matches: impl Fn(&Self, NodeId, &ScrollTrack) -> bool,
    ) -> bool {
        let retired: smallvec::SmallVec<[_; 8]> = self
            .scroll_motion
            .tracks
            .iter()
            .filter_map(|(&id, track)| matches(self, id, track).then_some(id))
            .collect();
        let mut changed = false;
        for id in retired {
            changed |= self.stop_scroll_motion(id);
        }
        changed
    }
}

fn axis_vector(axis: usize, value: f32) -> [f32; 2] {
    std::array::from_fn(|index| if index == axis { value } else { 0.0 })
}

fn clean_delta(delta: [f32; 2]) -> [f32; 2] {
    let roundoff = f32::EPSILON * delta[0].abs().max(delta[1].abs());
    delta.map(|step| if step.abs() <= roundoff { 0.0 } else { step })
}

fn affine_delta(transform: fret_render::Affine2d, [x, y]: [f32; 2]) -> [f32; 2] {
    let [a, b, c, d, _, _] = transform.to_cols_array();
    clean_delta([a * x + c * y, b * x + d * y])
}

fn tick_fling_axis(
    velocity: f32,
    limit: f32,
    offset: f64,
    dt: f32,
) -> (ScrollMode, f64, Option<AxisImpact>) {
    let speed = velocity.abs();
    let active_dt = dt.min((speed / FLING_STOP_SPEED).ln().max(0.0) / DECAY);
    let delta = velocity * -(-DECAY * active_dt).exp_m1() / DECAY;
    let step = axis_step(limit, offset, 0.0, delta, false);
    if step.residual != 0.0 {
        let distance = (step.offset - offset).abs() as f32;
        let collision = (-DECAY * distance / speed).ln_1p() / -DECAY;
        (
            ScrollMode::Idle,
            step.offset,
            Some(AxisImpact {
                velocity: velocity * (-DECAY * collision).exp(),
                time_left: (dt - collision).max(0.0),
            }),
        )
    } else {
        let mode = if active_dt < dt {
            ScrollMode::Idle
        } else {
            ScrollMode::Coast {
                velocity: velocity * (-DECAY * dt).exp(),
            }
        };
        (mode, step.offset, None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        CaptureIntercept, CaptureRule, InputEvent, NodeKind, NodeStyle, PointerButton,
        behaviors::{Layer, LayerKind},
        layout::{FlexDirection, LayoutPass, Length, Overflow, ViewportMetrics},
    };

    fn sized(width: f32, height: f32) -> NodeStyle {
        NodeStyle {
            width: Length::Px(width),
            height: Length::Px(height),
            flex_shrink: 0.0,
            ..Default::default()
        }
    }

    fn page() -> (UiTree, NodeId) {
        let mut tree = UiTree::new();
        let root = tree.spawn(
            NodeKind::Box,
            NodeStyle {
                overflow_y: Overflow::Scroll,
                ..sized(100.0, 100.0)
            },
        );
        tree.spawn_child(root, NodeKind::Box, sized(100.0, 300.0))
            .unwrap();
        (tree, root)
    }

    fn layout(tree: &mut UiTree) {
        tree.layout(LayoutPass::new(ViewportMetrics::new([100.0; 2])));
    }

    fn source(device: u64) -> ScrollSourceId {
        ScrollSourceId {
            device: InputDeviceId(device),
            pointer: PointerId::Mouse,
            sequence: PhysicalSequenceId(1),
        }
    }

    fn scroll(
        tree: &mut UiTree,
        root: NodeId,
        source: ScrollSourceId,
        phase: ScrollPhase,
        delta: [f32; 2],
        time_ns: u64,
    ) -> InputResponse {
        tree.dispatch_scroll_sample(
            root,
            ScrollSample {
                source,
                phase,
                delta,
                point: [20.0; 2],
                time_ns,
            },
        )
    }

    fn wheel(tree: &mut UiTree, root: NodeId, delta: f32) -> bool {
        tree.dispatch(
            root,
            PointerPhase::Wheel([0.0, delta], Modifiers::default()).at(PointerId::Mouse, [20.0; 2]),
            Default::default(),
        )
        .consumed
    }

    fn wheel_velocity(axis: AxisMotion) -> f32 {
        let ScrollMode::Wheel { velocity, .. } = axis.mode else {
            panic!("expected wheel glide, got {:?}", axis.mode);
        };
        velocity
    }

    #[test]
    fn releasing_an_axis_chooses_coast_or_rebound_and_reduced_motion_settles_both() {
        let held = ScrollMode::Held { overshoot: 12.0 };
        let rebound = held.release(200.0);
        assert!(matches!(rebound, ScrollMode::Rebound(_)));
        assert_eq!(rebound.overshoot(), 12.0);
        let (stopped, offset, impact) = rebound.tick(50.0, 50.0, 0.0, true);
        assert!(matches!(stopped, ScrollMode::Idle));
        assert_eq!(offset, 50.0);
        assert!(impact.is_none());

        let held = ScrollMode::Held { overshoot: 0.0 };
        let coast = held.release(200.0);
        assert!(matches!(coast, ScrollMode::Coast { velocity: 200.0 }));
        let (stopped, offset, impact) = coast.tick(49.0, 50.0, 0.1, false);
        assert!(matches!(stopped, ScrollMode::Idle));
        assert_eq!(offset, 50.0);
        assert!(impact.is_some_and(|hit| hit.velocity > 0.0 && hit.time_left > 0.0));
    }

    #[test]
    fn wheel_glide_retargets_without_resetting_velocity() {
        let (mut tree, root) = page();
        layout(&mut tree);
        tree.set_wheel_glide(root, true);
        assert!(wheel(&mut tree, root, 80.0));
        assert_eq!(tree.scroll_offset(root)[1], 0.0);
        assert!(tree.tick_scroll_motion(0.025));
        let before = tree.scroll_offset(root)[1];
        let motion = tree.scroll_motion.tracks[&root].axes[1];
        assert!(before > 0.0 && before < 80.0);
        assert!(wheel_velocity(motion) > 0.0);

        assert!(wheel(&mut tree, root, 60.0));
        assert!(wheel(&mut tree, root, -30.0));
        let next = tree.scroll_motion.tracks[&root].axes[1];
        assert_eq!(wheel_velocity(next), wheel_velocity(motion));
        assert_eq!(next.lease, motion.lease);
        assert_eq!(tree.scroll_offset(root)[1], before);
        let _ = tree.tick_scroll_motion(1.0);
        assert_eq!(tree.scroll_offset(root)[1], 110.0);
        assert!(tree.scroll_write_lease(root, 1).is_none());
        assert!(!tree.scroll_motion.running());
    }

    #[test]
    fn wheel_glide_partitions_ticks_and_settles_when_motion_is_reduced() {
        let sample = |steps: &[f32]| {
            let (mut tree, root) = page();
            layout(&mut tree);
            tree.set_wheel_glide(root, true);
            assert!(wheel(&mut tree, root, 90.0));
            for &dt in steps {
                let _ = tree.tick_scroll_motion(dt);
            }
            let sampled = tree.scroll_offset(root)[1];
            tree.set_reduced_motion(true);
            assert_eq!(tree.scroll_offset(root)[1], 90.0);
            assert!(!tree.scroll_motion.running());
            sampled
        };
        assert!((sample(&[0.032]) - sample(&[0.008; 4])).abs() < 0.0001);
    }

    #[test]
    fn wheel_glide_chains_only_unreserved_distance() {
        for overscroll_behavior in [OverscrollBehavior::Auto, OverscrollBehavior::Contain] {
            let (mut tree, root) = page();
            let inner = tree
                .spawn_child(
                    tree.children(root)[0],
                    NodeKind::Box,
                    NodeStyle {
                        overflow_y: Overflow::Scroll,
                        overscroll_behavior,
                        ..sized(80.0, 60.0)
                    },
                )
                .unwrap();
            tree.spawn_child(inner, NodeKind::Box, sized(80.0, 90.0))
                .unwrap();
            layout(&mut tree);
            tree.set_wheel_glide(inner, true);
            assert!(wheel(&mut tree, root, 20.0));
            assert!(wheel(&mut tree, root, 20.0));
            let _ = tree.tick_scroll_motion(1.0);
            assert_eq!(tree.scroll_offset(inner)[1], 30.0);
            assert_eq!(
                tree.scroll_offset(root)[1],
                if overscroll_behavior == OverscrollBehavior::Contain {
                    0.0
                } else {
                    10.0
                }
            );
        }
    }

    #[test]
    fn prepend_compensation_translates_the_active_glide() {
        let mut tree = UiTree::new();
        let root = tree.spawn(
            NodeKind::Box,
            NodeStyle {
                flex_direction: FlexDirection::Column,
                overflow_y: Overflow::Scroll,
                overflow_anchor: crate::layout::OverflowAnchor::None,
                ..sized(100.0, 100.0)
            },
        );
        let anchor = tree
            .spawn_child(root, NodeKind::Box, sized(100.0, 300.0))
            .unwrap();
        layout(&mut tree);
        assert!(tree.set_scroll_offset(root, [0.0, 60.0]));
        tree.set_wheel_glide(root, true);
        assert!(wheel(&mut tree, root, 40.0));
        let _ = tree.tick_scroll_motion(0.03);
        let before = tree.paint_bounds(anchor).unwrap();
        let motion = tree.scroll_motion.tracks[&root].axes[1];
        let prepend = tree
            .spawn_child(root, NodeKind::Box, sized(100.0, 30.0))
            .unwrap();
        tree.reorder_children(root, &[prepend, anchor]).unwrap();
        layout(&mut tree);
        assert!(tree.compensate_prepend(root, [0.0, 30.0]));
        let after = tree.paint_bounds(anchor).unwrap();
        assert!(
            (after.y - before.y).abs() < 0.0001,
            "{before:?} -> {after:?}"
        );
        assert_eq!(
            wheel_velocity(tree.scroll_motion.tracks[&root].axes[1]),
            wheel_velocity(motion)
        );
        assert_eq!(tree.scroll_write_lease(root, 1), motion.lease);
        let _ = tree.tick_scroll_motion(1.0);
        assert_eq!(tree.scroll_offset(root)[1], 130.0);
    }

    #[test]
    fn fling_projection_uses_the_analytic_terminal_position_and_exact_detents() {
        let detents = [150.0, 0.0, 100.0, 50.0];
        assert_eq!(
            project_fling_snap_target(40.0, 480.0, DECAY, &detents),
            Some(100.0)
        );
        assert_eq!(
            project_fling_snap_target(40.0, -480.0, DECAY, &detents),
            Some(0.0)
        );
        assert_eq!(
            project_fling_snap_target(74.75, 8.0, DECAY, &detents),
            Some(50.0)
        );
        assert_eq!(
            project_fling_snap_target(75.0, 0.0, DECAY, &detents),
            Some(50.0)
        );
        assert_eq!(
            project_fling_snap_target(-70.0, -480.0, DECAY, &[-100.0, -150.0]),
            Some(-150.0)
        );
        assert_eq!(project_fling_snap_target(40.0, 480.0, 0.0, &detents), None);
        assert_eq!(project_fling_snap_target(40.0, 480.0, DECAY, &[]), None);
        assert_eq!(
            project_fling_snap_target(40.0, f32::MAX, f32::MIN_POSITIVE, &detents),
            Some(150.0)
        );
    }

    #[test]
    fn prewarm_budget_discards_overruns_and_pauses_after_missed_frames() {
        use std::{cell::Cell, time::Duration};

        struct Staged<'a>(&'a Cell<bool>);
        impl Drop for Staged<'_> {
            fn drop(&mut self) {
                self.0.set(true);
            }
        }

        let ms = Duration::from_millis;
        let mut budget = OverscanPrewarmBudget::new(ms(10));
        assert!(!budget.can_prewarm(ms(1), ms(1)));
        for _ in 0..128 {
            budget.record_frame(ms(5), 0);
        }
        assert_eq!(budget.p99_frame_time(), ms(5));
        assert!(budget.can_prewarm(ms(4), ms(2)));
        assert_eq!(budget.finish_prewarm(ms(4), ms(2), 7), Some(7));
        assert_eq!(budget.p99_work_time(), ms(2));
        assert!(!budget.can_prewarm(ms(9), ms(1)));
        let dropped = Cell::new(false);
        assert!(
            budget
                .finish_prewarm(ms(8), ms(3), Staged(&dropped))
                .is_none()
        );
        assert!(dropped.get());
        assert_eq!(budget.p99_work_time(), ms(3));
        budget.record_frame(ms(5), 1);
        assert_eq!(budget.missed_frames(), 1);
        assert!(!budget.can_prewarm(ms(1), ms(1)));
        for _ in 0..128 {
            budget.record_frame(ms(5), 0);
        }
        assert_eq!(budget.missed_frames(), 0);
        assert!(budget.can_prewarm(ms(1), ms(1)));
        budget.record_frame(ms(9), 0);
        assert_eq!(budget.p99_frame_time(), ms(5));
        budget.record_frame(ms(9), 0);
        assert_eq!(budget.p99_frame_time(), ms(9));
        assert!(!budget.can_prewarm(ms(1), ms(1)));
    }

    #[test]
    fn retired_tail_does_not_clobber_or_leak_into_another_device_session() {
        let (mut tree, root) = page();
        let popup = tree.spawn(
            NodeKind::Box,
            NodeStyle {
                overflow_y: Overflow::Scroll,
                overscroll_behavior: OverscrollBehavior::Contain,
                ..sized(80.0, 60.0)
            },
        );
        tree.open_layer(root, Layer::new(popup, LayerKind::Persistent))
            .unwrap();
        tree.set_bounds(popup, Rect::new(0.0, 0.0, 80.0, 60.0));
        layout(&mut tree);
        let first = source(1);
        let second = source(2);
        assert!(scroll(&mut tree, root, first, ScrollPhase::Started, [0.0, 10.0], 0).consumed);
        assert_eq!(tree.scroll_offset(root), [0.0; 2]);
        assert!(tree.close_layer(popup));
        assert_eq!(
            tree.scroll_session_state(root, first),
            Some(ScrollSessionState::RetiredTail)
        );
        assert!(
            scroll(
                &mut tree,
                root,
                second,
                ScrollPhase::Started,
                [0.0, 20.0],
                1
            )
            .consumed
        );
        assert!(scroll(&mut tree, root, first, ScrollPhase::Ended, [0.0, 70.0], 2).consumed);
        assert!(scroll(&mut tree, root, first, ScrollPhase::Moved, [0.0, 90.0], 3).consumed);
        assert_eq!(tree.scroll_offset(root), [0.0, 20.0]);
        assert_eq!(
            tree.scroll_session_state(root, first),
            Some(ScrollSessionState::RetiredTail)
        );
        assert_eq!(
            tree.scroll_session_state(root, second),
            Some(ScrollSessionState::Direct)
        );
        let _ = tree.dispatch(
            root,
            InputEvent::PointerCancel {
                id: PointerId::Mouse,
            },
            Default::default(),
        );
        assert_eq!(
            tree.scroll_session_state(root, second),
            Some(ScrollSessionState::Direct)
        );
        assert!(scroll(&mut tree, root, second, ScrollPhase::Moved, [0.0, 5.0], 4).consumed);
        assert_eq!(tree.scroll_offset(root), [0.0, 25.0]);
        let _ = scroll(&mut tree, root, second, ScrollPhase::Ended, [0.0; 2], 5);
        assert_eq!(
            tree.scroll_session_state(root, second),
            Some(ScrollSessionState::AwaitMomentum)
        );
        let _ = scroll(&mut tree, root, second, ScrollPhase::Moved, [0.0, 5.0], 6);
        assert_eq!(
            tree.scroll_session_state(root, second),
            Some(ScrollSessionState::NativeMomentum)
        );
        assert_eq!(tree.scroll_offset(root), [0.0, 30.0]);
    }

    #[test]
    fn mouse_cancel_cannot_reach_a_keyed_scroll_with_default_ids() {
        let (mut tree, root) = page();
        layout(&mut tree);
        let source = ScrollSourceId {
            device: InputDeviceId::DEFAULT,
            pointer: PointerId::Mouse,
            sequence: PhysicalSequenceId(0),
        };
        assert!(
            scroll(
                &mut tree,
                root,
                source,
                ScrollPhase::Started,
                [0.0, 10.0],
                0
            )
            .consumed
        );
        let lease = tree.scroll_write_lease(root, 1).unwrap();
        let _ = tree.dispatch(
            root,
            InputEvent::PointerCancel {
                id: PointerId::Mouse,
            },
            Default::default(),
        );
        assert_eq!(tree.scroll_write_lease(root, 1), Some(lease));
        assert!(scroll(&mut tree, root, source, ScrollPhase::Moved, [0.0, 10.0], 1).consumed);
        assert_eq!(tree.scroll_offset(root), [0.0, 20.0]);
    }

    #[test]
    fn a_recycled_scroller_cannot_receive_its_old_momentum() {
        let (mut tree, root) = page();
        layout(&mut tree);
        let source = source(3);
        let _ = scroll(
            &mut tree,
            root,
            source,
            ScrollPhase::Started,
            [0.0, 10.0],
            0,
        );
        let _ = scroll(&mut tree, root, source, ScrollPhase::Ended, [0.0; 2], 1);
        let occupant = tree.occupant_id(root).unwrap();
        assert!(tree.retire_occupant(root).is_some());
        tree.cancel_gestures_for_occupant(occupant);
        assert_eq!(
            tree.scroll_session_state(root, source),
            Some(ScrollSessionState::RetiredTail)
        );
        assert!(scroll(&mut tree, root, source, ScrollPhase::Moved, [0.0, 40.0], 2).consumed);
        assert_eq!(tree.scroll_offset(root), [0.0, 10.0]);
        assert_eq!(tree.scroll_write_lease(root, 1), None);
    }

    #[test]
    fn pure_residual_chaining_preserves_the_inner_scrollbar_lease() {
        let mut tree = UiTree::new();
        let scroller = |height| NodeStyle {
            overflow_y: Overflow::Scroll,
            ..sized(100.0, height)
        };
        let root = tree.spawn(NodeKind::Box, scroller(100.0));
        let inner = tree
            .spawn_child(root, NodeKind::Box, scroller(80.0))
            .unwrap();
        tree.spawn_child(inner, NodeKind::Box, sized(100.0, 300.0))
            .unwrap();
        tree.spawn_child(root, NodeKind::Box, sized(100.0, 300.0))
            .unwrap();
        layout(&mut tree);
        let source = source(1);
        let _ = scroll(
            &mut tree,
            root,
            source,
            ScrollPhase::Started,
            [0.0, 10.0],
            0,
        );
        assert_eq!(tree.scroll_offset(inner), [0.0, 10.0]);
        assert_eq!(tree.scroll_offset(root), [0.0; 2]);
        let limit = tree.scroll_limit(inner)[1];
        let scrollbar = tree.acquire_scroll_write_lease(root, inner, 1).unwrap();
        assert!(tree.write_leased_scroll(scrollbar, limit));

        let _ = scroll(&mut tree, root, source, ScrollPhase::Moved, [0.0, 20.0], 1);
        assert_eq!(tree.scroll_offset(root), [0.0, 20.0]);
        assert_eq!(tree.scroll_offset(inner), [0.0, limit]);
        assert_eq!(tree.scroll_write_lease(inner, 1), Some(scrollbar));
        assert!(tree.write_leased_scroll(scrollbar, limit - 10.0));
    }

    #[test]
    fn number_wheel_claim_respects_existing_routes_and_expires_on_retirement() {
        let (mut tree, root) = page();
        let content = tree.children(root)[0];
        let number = tree
            .spawn_child(content, NodeKind::Box, sized(80.0, 40.0))
            .unwrap();
        layout(&mut tree);
        let direct = ScrollSample {
            source: source(1),
            phase: ScrollPhase::Started,
            delta: [0.0, 10.0],
            point: [20.0, 20.0],
            time_ns: 0,
        };
        assert_eq!(
            tree.dispatch_scroll_sample(root, direct).target,
            Some(number)
        );
        tree.set_number_wheel_candidate(root, Some(number));
        let moved = ScrollSample {
            phase: ScrollPhase::Moved,
            time_ns: 1,
            ..direct
        };
        assert_eq!(tree.dispatch_scroll_sample(root, moved).target, Some(root));
        assert_eq!(tree.take_number_wheel_sample(root), None);
        assert_eq!(tree.scroll_offset(root), [0.0, 20.0]);

        tree.set_capture_rules(
            root,
            &[CaptureRule {
                events: CaptureIntercept::WHEEL,
                stop: true,
                action: None,
            }],
        );
        tree.set_number_wheel_candidate(root, Some(number));
        let intercepted = ScrollSample {
            source: source(3),
            ..direct
        };
        assert_eq!(
            tree.dispatch_scroll_sample(root, intercepted).verdict,
            InputRoutingVerdict::Capture
        );
        assert_eq!(tree.take_number_wheel_sample(root), None);
        assert_eq!(tree.scroll_offset(root), [0.0, 20.0]);
        tree.set_capture_rules(root, &[]);

        let other = ScrollSample {
            source: source(2),
            time_ns: 2,
            ..direct
        };
        tree.set_number_wheel_candidate(root, Some(number));
        assert_eq!(
            tree.dispatch_scroll_sample(root, other).target,
            Some(number)
        );
        assert_eq!(tree.take_number_wheel_sample(root), Some(number));
        assert_eq!(tree.take_number_wheel_sample(root), None);
        let outside = ScrollSample {
            point: [90.0, 90.0],
            source: other.source,
            ..moved
        };
        assert_eq!(
            tree.dispatch_scroll_sample(root, outside).target,
            Some(number)
        );
        assert_eq!(tree.take_number_wheel_sample(root), Some(number));
        assert_eq!(tree.scroll_offset(root), [0.0, 20.0]);

        tree.retire_occupant(number).unwrap();
        assert_eq!(
            tree.scroll_session_state(root, other.source),
            Some(ScrollSessionState::RetiredTail)
        );
        assert_eq!(
            tree.dispatch_scroll_sample(root, outside).verdict,
            InputRoutingVerdict::CleanupOnly
        );
        assert_eq!(tree.take_number_wheel_sample(root), None);
        assert_eq!(tree.scroll_offset(root), [0.0, 20.0]);
    }

    #[test]
    fn scroll_writes_and_anchoring_resolve_leases_by_axis() {
        let mut tree = UiTree::new();
        let root = tree.spawn(
            NodeKind::Box,
            NodeStyle {
                overflow_x: Overflow::Scroll,
                overflow_y: Overflow::Scroll,
                ..sized(100.0, 100.0)
            },
        );
        tree.spawn_child(root, NodeKind::Box, sized(300.0, 300.0))
            .unwrap();
        layout(&mut tree);
        let vertical = source(1);
        let horizontal = source(2);
        assert!(
            scroll(
                &mut tree,
                root,
                vertical,
                ScrollPhase::Started,
                [0.0, 10.0],
                0
            )
            .consumed
        );
        let vertical_lease = tree.scroll_write_lease(root, 1).unwrap();
        assert!(tree.write_anchored_scroll(root, [5.0; 2]));
        assert_eq!(tree.scroll_offset(root), [5.0, 10.0]);
        assert_eq!(tree.scroll_write_lease(root, 1), Some(vertical_lease));
        assert!(
            scroll(
                &mut tree,
                root,
                horizontal,
                ScrollPhase::Started,
                [10.0, 0.0],
                1
            )
            .consumed
        );
        let horizontal_lease = tree.scroll_write_lease(root, 0).unwrap();
        assert!(tree.reveal_scroll_by(root, [0.0, 20.0]));
        assert_eq!(tree.scroll_offset(root), [15.0, 30.0]);
        assert_eq!(tree.scroll_write_lease(root, 1), None);
        assert_eq!(tree.scroll_write_lease(root, 0), Some(horizontal_lease));
        let _ = scroll(&mut tree, root, horizontal, ScrollPhase::Ended, [0.0; 2], 2);
        assert!(tree.scroll_motion.tracks.is_empty());
    }

    #[test]
    fn contained_axis_and_zero_overflow_axis_resolve_independently() {
        let mut tree = UiTree::new();
        let root = tree.spawn(
            NodeKind::Box,
            NodeStyle {
                overflow_x: Overflow::Scroll,
                ..sized(100.0, 100.0)
            },
        );
        let content = tree
            .spawn_child(root, NodeKind::Box, sized(200.0, 100.0))
            .unwrap();
        let inner = tree
            .spawn_child(
                content,
                NodeKind::Box,
                NodeStyle {
                    overflow_x: Overflow::Scroll,
                    overflow_y: Overflow::Scroll,
                    overscroll_behavior: OverscrollBehavior::Contain,
                    ..sized(80.0, 60.0)
                },
            )
            .unwrap();
        tree.spawn_child(inner, NodeKind::Box, sized(80.0, 66.0))
            .unwrap();
        layout(&mut tree);
        assert_eq!(tree.scroll_limit(inner), [0.0, 6.0]);
        for touch in [false, true] {
            let _ = tree.set_scroll_offset(root, [0.0; 2]);
            let _ = tree.set_scroll_offset(inner, [0.0; 2]);
            if touch {
                let finger = PointerId::Touch(1);
                let _ = tree.dispatch(
                    root,
                    PointerPhase::Down(PointerButton::Primary).at(finger, [40.0; 2]),
                    Default::default(),
                );
                let _ = tree.dispatch(
                    root,
                    PointerPhase::Move([-20.0; 2]).at(finger, [20.0; 2]),
                    Default::default(),
                );
                let _ = tree.dispatch(
                    root,
                    PointerPhase::Up(PointerButton::Primary).at(finger, [20.0; 2]),
                    Default::default(),
                );
            } else {
                assert!(
                    scroll(
                        &mut tree,
                        root,
                        source(1),
                        ScrollPhase::Started,
                        [20.0; 2],
                        0
                    )
                    .consumed
                );
                let _ = scroll(
                    &mut tree,
                    root,
                    source(1),
                    ScrollPhase::Cancelled,
                    [0.0; 2],
                    1,
                );
            }
            assert_eq!(tree.scroll_offset(inner), [0.0, 6.0]);
            assert_eq!(tree.scroll_offset(root), [20.0, 0.0]);
        }
    }

    #[test]
    fn fling_and_rebound_match_across_tick_partitions() {
        fn sample(chunks: &[f32], boundary: Option<OverscrollBehavior>) -> [f32; 4] {
            let (mut tree, root) = page();
            let scroller = boundary.map_or(root, |overscroll_behavior| {
                let scroller = tree
                    .spawn_child(
                        tree.children(root)[0],
                        NodeKind::Box,
                        NodeStyle {
                            overflow_y: Overflow::Scroll,
                            overscroll_behavior,
                            ..sized(100.0, 60.0)
                        },
                    )
                    .unwrap();
                tree.spawn_child(scroller, NodeKind::Box, sized(100.0, 85.0))
                    .unwrap();
                scroller
            });
            layout(&mut tree);
            let finger = PointerId::Touch(5);
            for (phase, point) in [
                (PointerPhase::Down(PointerButton::Primary), [20.0, 60.0]),
                (PointerPhase::Move([0.0, -9.0]), [20.0, 51.0]),
                (PointerPhase::Move([0.0, -8.0]), [20.0, 43.0]),
                (PointerPhase::Up(PointerButton::Primary), [20.0, 43.0]),
            ] {
                tree.tick_caret(0.008);
                let _ = tree.dispatch(root, phase.at(finger, point), Default::default());
            }
            for &dt in chunks {
                let _ = tree.tick_animations(dt);
            }
            [
                tree.scroll_offset(scroller)[1],
                tree.visual_scroll_offset(scroller)[1],
                tree.scroll_offset(root)[1],
                tree.visual_scroll_offset(root)[1],
            ]
        }
        for boundary in [
            None,
            Some(OverscrollBehavior::Auto),
            Some(OverscrollBehavior::Contain),
        ] {
            let once = sample(&[0.032], boundary);
            let split = sample(&[0.008; 4], boundary);
            assert!(
                once.into_iter()
                    .zip(split)
                    .all(|(first, second)| (first - second).abs() < 0.0001),
                "{once:?} != {split:?}"
            );
            match boundary {
                Some(OverscrollBehavior::Contain) => {
                    assert_eq!(once[0], 25.0);
                    assert!(once[1] > once[0]);
                    assert_eq!(once[2], 0.0);
                }
                Some(OverscrollBehavior::Auto) => {
                    assert_eq!(once[0], 25.0);
                    assert_eq!(once[0], once[1]);
                    assert!(once[2] > 0.0);
                    assert_eq!(once[2], once[3]);
                }
                _ => {
                    assert!(once[0] > 17.0);
                    assert_eq!(once[0], once[1]);
                }
            }
        }
    }
}
