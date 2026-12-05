use std::mem;

use fret_render::Rect;
use rustc_hash::FxHashMap;
use slotmap::SparseSecondaryMap;

use super::OverscrollBehavior;
use crate::{
    EventKind, NodeId, PointerId, RoutingReason, ScrollDecision, UiTree, behaviors::Interaction,
    input::ScrollPhase, tree::update_sparse,
};

const DECAY: f32 = 7.5;
const SPRING: f32 = 19.0;
const MAX_OVERSHOOT: f32 = 36.0;
const WHEEL_IDLE_SECONDS: f32 = 0.12;
const PHASED_WHEEL_IDLE_SECONDS: f32 = 2.0;

#[derive(Debug, Clone, Copy)]
struct Rebound {
    start: f32,
    elapsed: f32,
}

impl Rebound {
    fn displacement(self) -> f32 {
        let t = self.elapsed * SPRING;
        self.start * (1.0 + t) * (-t).exp()
    }
}

#[derive(Debug, Default, Clone, Copy)]
struct ScrollTrack {
    velocity: [f32; 2],
    overshoot: [f32; 2],
    rebound: [Option<Rebound>; 2],
    held: bool,
    wheel: Option<WheelOwner>,
}

type WheelOwner = (NodeId, PointerId);

pub(crate) enum WheelRoute {
    Locked(NodeId),
    Exhausted(NodeId),
}

#[derive(Debug, Default, Clone, Copy)]
enum WheelLock {
    #[default]
    Unlocked,
    Target(NodeId, usize),
    SwallowingUntilEnded(NodeId),
}

impl WheelLock {
    fn target(self) -> Option<(NodeId, usize)> {
        match self {
            Self::Target(id, axis) => Some((id, axis)),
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
struct WheelGesture {
    lock: WheelLock,
    origin: Option<NodeId>,
    boundary: Option<NodeId>,
    sequence: WheelSequence,
    idle_left: f32,
    last_input: f64,
    point: Option<[f32; 2]>,
    direction: Option<(usize, bool)>,
}

impl WheelGesture {
    fn new(sequence: WheelSequence, now: f64) -> Self {
        Self {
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
}

fn wheel_direction(delta: [f32; 2]) -> Option<(usize, bool)> {
    let axis = usize::from(delta[1].abs() > delta[0].abs());
    (delta[axis] != 0.0).then_some((axis, delta[axis] > 0.0))
}

impl ScrollTrack {
    fn release(&mut self, velocity: [f32; 2]) {
        self.held = false;
        self.velocity = std::array::from_fn(|i| {
            if self.overshoot[i] == 0.0 {
                velocity[i]
            } else {
                0.0
            }
        });
        self.rebound = self.overshoot.map(|start| {
            (start != 0.0).then_some(Rebound {
                start,
                elapsed: 0.0,
            })
        });
    }
}

#[derive(Debug, Default)]
pub(crate) struct ScrollMotion {
    tracks: FxHashMap<NodeId, ScrollTrack>,
    resting: FxHashMap<NodeId, ScrollTrack>,
    wheel_targets: SparseSecondaryMap<NodeId, NodeId>,
    wheel_gestures: FxHashMap<WheelOwner, WheelGesture>,
}

impl ScrollMotion {
    pub(crate) fn has_overshoot(&self) -> bool {
        self.tracks
            .values()
            .any(|track| track.overshoot != [0.0; 2])
    }

    pub(crate) fn running(&self) -> bool {
        self.tracks.values().any(|track| !track.held)
            || self.wheel_gestures.values().any(|gesture| {
                gesture.sequence == WheelSequence::Implied
                    && !matches!(gesture.lock, WheelLock::SwallowingUntilEnded(_))
            })
    }
}

impl UiTree {
    /// Routes wheel input over a scrollbar part to its sibling scroll viewport.
    pub fn set_wheel_scroll_target(&mut self, part: NodeId, target: Option<NodeId>) {
        let target = target.filter(|&target| self.valid_wheel_target(part, target));
        update_sparse(&mut self.scroll_motion.wheel_targets, part, target);
    }

    pub(crate) fn remove_wheel_scroll_target(&mut self, part: NodeId) {
        self.scroll_motion.wheel_targets.remove(part);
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

    /// Returns the scroll offset at the far edge of each axis, signed from its layout origin.
    pub fn scroll_limit(&self, id: NodeId) -> [f32; 2] {
        self.measured_scroll_limit(id).unwrap_or_default()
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
        self.stop_scroll_motion(id) | self.write_scroll(id, offset, self.scroll_limit(id))
    }

    /// Reveals a node through its enclosing scroll views on this surface.
    #[must_use]
    pub fn scroll_into_view(&mut self, root: NodeId, id: NodeId) -> bool {
        if self.has_presentation_flag(id, crate::semantics::SemanticsFlags::HIDDEN) {
            return false;
        }
        let Some(rect) = self.bounds(id) else {
            return false;
        };
        self.reveal_in_scroll_ancestors(root, id, rect)
    }

    fn write_scroll(&mut self, id: NodeId, offset: [f32; 2], limit: [f32; 2]) -> bool {
        let previous = self.scroll_offset(id);
        let offset = std::array::from_fn(|i| {
            let value = if offset[i].is_finite() {
                offset[i]
            } else {
                previous[i]
            };
            value.clamp(limit[i].min(0.0), limit[i].max(0.0))
        });
        let changed = update_sparse(
            &mut self.scroll_offsets,
            id,
            (offset != [0.0; 2]).then_some(offset),
        );
        self.scroll_geometry_changed(id, changed)
    }

    pub(crate) fn reclamp_scroll(&mut self, id: NodeId) {
        if self.write_scroll(id, self.scroll_offset(id), self.scroll_limit(id)) {
            self.stop_scroll_motion(id);
        }
    }

    pub(crate) fn scroll_by(&mut self, id: NodeId, delta: [f32; 2], reveal: bool) -> bool {
        let Some(style) = self.styles.flags.get(id).copied() else {
            return false;
        };
        let previous = self.scroll_offset(id);
        let sum = std::array::from_fn(|i| previous[i] + delta[i]);
        let limit = self.measured_scroll_limit(id).unwrap_or_else(|| {
            let axes = style.scroll_axes();
            std::array::from_fn(|i| {
                if axes[i] && reveal && sum[i].is_finite() {
                    sum[i]
                } else {
                    previous[i]
                }
            })
        });
        self.write_scroll(id, sum, limit)
    }

    pub(crate) fn stop_scroll_motion(&mut self, id: NodeId) -> bool {
        let changed = self
            .scroll_motion
            .tracks
            .remove(&id)
            .is_some_and(|track| track.overshoot != [0.0; 2]);
        self.scroll_geometry_changed(id, changed)
    }

    pub(crate) fn scroll_geometry_changed(&mut self, id: NodeId, changed: bool) -> bool {
        if self.spatial_changed(id, changed) {
            self.refresh_sticky_offsets();
        }
        changed
    }

    pub(crate) fn visual_scroll_offset(&self, id: NodeId) -> [f32; 2] {
        let offset = self.scroll_offset(id);
        match self.scroll_motion.tracks.get(&id) {
            Some(track) => std::array::from_fn(|i| offset[i] + track.overshoot[i]),
            None => offset,
        }
    }

    pub(crate) fn scroll_contains(&self, id: NodeId, delta: [f32; 2]) -> bool {
        self.contained_scroll_axes(id, delta)
            .into_iter()
            .any(|axis| axis)
    }

    pub(crate) fn contained_scroll_axes(&self, id: NodeId, delta: [f32; 2]) -> [bool; 2] {
        let Some(style) = self.styles.flags.get(id) else {
            return [false; 2];
        };
        if style.overscroll_behavior != OverscrollBehavior::Contain {
            return [false; 2];
        }
        let axes = style.scroll_axes();
        let limit = self.scroll_limit(id);
        std::array::from_fn(|axis| {
            axes[axis] && limit[axis] != 0.0 && delta[axis] != 0.0 && delta[axis].is_finite()
        })
    }

    pub(crate) fn scroll_can_move(&self, id: NodeId, axis: usize, delta: f32) -> bool {
        let offset = self.scroll_offset(id)[axis];
        let limit = self.scroll_limit(id)[axis];
        delta > 0.0 && offset < limit.max(0.0) || delta < 0.0 && offset > limit.min(0.0)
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
                for axis in order {
                    if !style.scroll_axes()[axis] || targets[axis].is_some() || delta[axis] == 0.0 {
                        continue;
                    }
                    if style.overscroll_behavior == OverscrollBehavior::Contain
                        && self.scroll_limit(id)[axis] != 0.0
                        || self.scroll_can_move(id, axis, delta[axis])
                    {
                        targets[axis] = Some((index, id));
                        if TRACE {
                            decisions[axis] = Some(ScrollDecision::Eligible);
                        }
                    } else if !self.reduced_motion() && self.scroll_limit(id)[axis] != 0.0 {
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
        let axis = if targets[dominant].is_some() || fallback[dominant].is_some() {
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
        let owner = (root, pointer);
        let now = self.input_time();
        self.scroll_motion
            .wheel_gestures
            .entry(owner)
            .or_insert_with(|| WheelGesture::new(WheelSequence::Implied, now))
            .lock = WheelLock::Target(id, axis);
        self.chain_smooth_wheel::<TRACE>(root, pointer, id, delta, false);
        true
    }

    pub(crate) fn chain_smooth_wheel<const TRACE: bool>(
        &mut self,
        root: NodeId,
        pointer: PointerId,
        mut id: NodeId,
        mut delta: [f32; 2],
        mut latched: bool,
    ) {
        let mut chaining = false;
        loop {
            let axes = self.styles.flags[id].scroll_axes();
            let overshoot = self
                .scroll_motion
                .tracks
                .get(&id)
                .map_or([0.0; 2], |track| {
                    if track.wheel == Some((root, pointer)) {
                        track.overshoot
                    } else {
                        [0.0; 2]
                    }
                });
            let offset = self.scroll_offset(id);
            let limit = self.scroll_limit(id);
            let contained = self.contained_scroll_axes(id, delta);
            let unused: [f32; 2] = std::array::from_fn(|axis| {
                if contained[axis] {
                    return 0.0;
                }
                if !axes[axis] {
                    return if chaining { delta[axis] } else { 0.0 };
                }
                if limit[axis] == 0.0 {
                    return delta[axis];
                }
                let unwind = if delta[axis] * overshoot[axis] < 0.0 {
                    delta[axis]
                        .abs()
                        .min(overshoot[axis].abs())
                        .copysign(delta[axis])
                } else {
                    0.0
                };
                let step = delta[axis] - unwind;
                let room = if step > 0.0 {
                    limit[axis].max(0.0) - offset[axis]
                } else {
                    offset[axis] - limit[axis].min(0.0)
                };
                (step.abs() - room).max(0.0).copysign(step)
            });
            let mut next = None;
            let mut residual = [0.0; 2];
            if unused != [0.0; 2] && id != root && !self.styles.flags[id].stops_scroll_bubble() {
                for ancestor in self.ancestors(id).skip(1) {
                    if self.valid_smooth_wheel_target(root, ancestor) {
                        let ancestor_axes = self.styles.flags[ancestor].scroll_axes();
                        let contains = self.contained_scroll_axes(ancestor, unused);
                        for axis in 0..2 {
                            if ancestor_axes[axis]
                                && unused[axis] != 0.0
                                && (contains[axis]
                                    || self.scroll_can_move(ancestor, axis, unused[axis]))
                            {
                                next.get_or_insert(ancestor);
                                residual[axis] = unused[axis];
                            }
                        }
                    }
                    if ancestor == root
                        || self.styles.flags[ancestor].stops_scroll_bubble()
                        || residual == unused
                    {
                        break;
                    }
                }
            }
            let local = std::array::from_fn(|axis| delta[axis] - residual[axis]);
            self.apply_routed_smooth_wheel::<TRACE>(root, pointer, id, local, latched);
            let Some(ancestor) = next else {
                break;
            };
            id = ancestor;
            delta = residual;
            latched = true;
            chaining = true;
        }
    }

    fn apply_routed_smooth_wheel<const TRACE: bool>(
        &mut self,
        root: NodeId,
        pointer: PointerId,
        id: NodeId,
        delta: [f32; 2],
        latched: bool,
    ) {
        if TRACE {
            let before = self.scroll_offset(id);
            let visual_before = self.visual_scroll_offset(id);
            self.apply_smooth_wheel(root, pointer, id, delta);
            let offset = self.scroll_offset(id);
            let visual = self.visual_scroll_offset(id);
            let contained = self.contained_scroll_axes(
                id,
                std::array::from_fn(|axis| delta[axis] - (offset[axis] - before[axis])),
            );
            let axes = self.styles.flags[id].scroll_axes();
            let decisions = std::array::from_fn(|axis| {
                (axes[axis] && delta[axis] != 0.0).then_some(if offset[axis] != before[axis] {
                    ScrollDecision::Scrolled
                } else if visual[axis] != visual_before[axis] {
                    ScrollDecision::Overscrolled
                } else if contained[axis] {
                    ScrollDecision::Contained
                } else {
                    ScrollDecision::LockedBoundary
                })
            });
            if latched {
                self.trace_scroll_candidate(id, id, decisions);
            } else {
                self.trace_selected_scroll(id, decisions);
            }
            if contained.into_iter().any(|axis| axis) {
                self.trace_decision(RoutingReason::Contained, Some(id), Some(id));
            } else if visual != visual_before || offset != before {
                self.trace_decision(RoutingReason::Scrolled, None, Some(id));
            } else {
                self.trace_decision(RoutingReason::LockedScrollBoundary, Some(id), Some(id));
            }
        } else {
            self.apply_smooth_wheel(root, pointer, id, delta);
        }
    }

    pub(crate) fn smooth_wheel_route(
        &mut self,
        root: NodeId,
        pointer: PointerId,
        delta: [f32; 2],
    ) -> Option<WheelRoute> {
        let owner = (root, pointer);
        let gesture = self.scroll_motion.wheel_gestures.get(&owner)?;
        if gesture.expired(self.input_time()) {
            self.finish_smooth_wheel(root, pointer, false);
            return None;
        }
        let (id, axis) = gesture.lock.target()?;
        if !self.valid_smooth_wheel_target(root, id) || !self.styles.flags[id].scroll_axes()[axis] {
            self.retire_wheel_gesture(owner, id);
            return None;
        }
        let axes = self.styles.flags[id].scroll_axes();
        if !axes
            .into_iter()
            .zip(delta)
            .any(|(enabled, step)| enabled && step != 0.0)
        {
            self.scroll_motion.wheel_gestures.get_mut(&owner)?.lock = WheelLock::Unlocked;
            self.retire_scroll_tracks(|_, _, track| track.wheel == Some(owner));
            return None;
        }
        let limit = self.scroll_limit(id);
        if !(0..2).any(|axis| axes[axis] && delta[axis] != 0.0 && limit[axis] != 0.0) {
            self.scroll_motion.wheel_gestures.get_mut(&owner)?.lock = WheelLock::Unlocked;
            self.retire_scroll_tracks(|_, _, track| track.wheel == Some(owner));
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
    }

    pub(crate) fn refresh_smooth_wheel(&mut self, root: NodeId, pointer: PointerId) {
        let now = self.input_time();
        if let Some(gesture) = self.scroll_motion.wheel_gestures.get_mut(&(root, pointer)) {
            let sequence = match gesture.sequence {
                WheelSequence::Handoff => WheelSequence::Phased,
                sequence => sequence,
            };
            gesture.refresh(sequence, now);
        }
    }

    pub(crate) fn refresh_overlay_wheel_boundary(&mut self, root: NodeId, pointer: PointerId) {
        let now = self.input_time();
        if let Some(gesture) = self.scroll_motion.wheel_gestures.get(&(root, pointer))
            && gesture.boundary.is_some()
            && !gesture.expired(now)
        {
            self.refresh_smooth_wheel(root, pointer);
        }
    }

    fn apply_smooth_wheel(
        &mut self,
        root: NodeId,
        pointer: PointerId,
        id: NodeId,
        delta: [f32; 2],
    ) {
        let owner = (root, pointer);
        self.refresh_smooth_wheel(root, pointer);
        if self
            .scroll_motion
            .tracks
            .get(&id)
            .is_some_and(|track| track.wheel != Some(owner))
        {
            self.stop_scroll_motion(id);
        }
        self.touch_scroll(id, delta);
        let Some(track) = self.scroll_motion.tracks.get_mut(&id) else {
            return;
        };
        if track.overshoot == [0.0; 2] {
            self.scroll_motion.tracks.remove(&id);
        } else {
            track.wheel = Some(owner);
        }
    }

    pub(crate) fn begin_smooth_wheel(&mut self, root: NodeId, pointer: PointerId) -> bool {
        let released = self.finish_smooth_wheel(root, pointer, false);
        self.scroll_motion.wheel_gestures.insert(
            (root, pointer),
            WheelGesture::new(WheelSequence::Phased, self.input_time()),
        );
        released
    }

    /// Whether a reveal is queued for the layer's next layout pass.
    pub fn has_pending_layer_reveal(&self, layer: NodeId) -> bool {
        self.layout.pending_layer_reveals.contains_key(&layer)
    }

    pub(crate) fn wheel_tombstone(&self, root: NodeId, pointer: PointerId) -> Option<NodeId> {
        let gesture = self.scroll_motion.wheel_gestures.get(&(root, pointer))?;
        match gesture.lock {
            WheelLock::SwallowingUntilEnded(id)
                if gesture.sequence == WheelSequence::Phased
                    || !gesture.expired(self.input_time()) =>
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
        if let Some(gesture) = self.scroll_motion.wheel_gestures.get_mut(&(root, pointer)) {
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
        let now = self.input_time();
        let owner = (root, pointer);
        let gesture = self.scroll_motion.wheel_gestures.get_mut(&owner)?;
        let WheelLock::SwallowingUntilEnded(id) = gesture.lock else {
            return None;
        };
        let direction = wheel_direction(delta);
        if phase == ScrollPhase::Cancelled {
            self.scroll_motion.wheel_gestures.remove(&owner);
            return Some(id);
        }
        if gesture.sequence != WheelSequence::Phased
            && (gesture.expired(now)
                || phase == ScrollPhase::Moved && !gesture.continues_from(point, direction))
        {
            self.scroll_motion.wheel_gestures.remove(&owner);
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
        let now = self.input_time();
        let owner = (root, pointer);
        let gesture = if boundary.is_some() {
            Some(
                self.scroll_motion
                    .wheel_gestures
                    .entry(owner)
                    .or_insert_with(|| WheelGesture::new(WheelSequence::Implied, now)),
            )
        } else {
            self.scroll_motion.wheel_gestures.get_mut(&owner)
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
        let owner = (root, pointer);
        if self
            .scroll_motion
            .wheel_gestures
            .get(&owner)
            .is_some_and(|gesture| {
                !matches!(gesture.lock, WheelLock::SwallowingUntilEnded(_))
                    && gesture.expired(self.input_time())
            })
        {
            self.finish_smooth_wheel(root, pointer, false);
        }
        self.scroll_motion
            .wheel_gestures
            .get_mut(&owner)
            .map_or((None, None), |gesture| {
                (gesture.origin.take(), gesture.boundary)
            })
    }

    pub(crate) fn finish_smooth_wheel(
        &mut self,
        root: NodeId,
        pointer: PointerId,
        retain_for_handoff: bool,
    ) -> bool {
        let owner = (root, pointer);
        let Some(mut gesture) = self.scroll_motion.wheel_gestures.remove(&owner) else {
            return false;
        };
        if retain_for_handoff
            && (gesture.lock.target().is_some()
                || gesture.boundary.is_some()
                || matches!(gesture.lock, WheelLock::SwallowingUntilEnded(_)))
        {
            if gesture.sequence != WheelSequence::Handoff {
                gesture.refresh(WheelSequence::Handoff, self.input_time());
            }
            self.scroll_motion.wheel_gestures.insert(owner, gesture);
        }
        let mut released = false;
        for track in self
            .scroll_motion
            .tracks
            .values_mut()
            .filter(|track| track.wheel == Some(owner))
        {
            track.wheel = None;
            track.release([0.0; 2]);
            released = true;
        }
        released
    }

    pub(crate) fn cancel_smooth_wheel(&mut self, root: NodeId, pointer: PointerId) -> bool {
        let owner = (root, pointer);
        self.scroll_motion.wheel_gestures.remove(&owner);
        self.retire_scroll_tracks(|_, _, track| track.wheel == Some(owner))
    }

    fn retire_wheel_gesture(&mut self, owner: WheelOwner, retired: NodeId) {
        let Some(gesture) = self.scroll_motion.wheel_gestures.get_mut(&owner) else {
            return;
        };
        gesture.lock = WheelLock::SwallowingUntilEnded(retired);
        gesture.origin = None;
        gesture.boundary = None;
        self.retire_scroll_tracks(|_, _, track| track.wheel == Some(owner));
    }

    pub(crate) fn retire_wheel_targets_in(&mut self, root: NodeId, subtree: bool) {
        self.retire_wheel_gestures(|tree, _, id| id == root || subtree && tree.is_within(id, root));
    }

    pub(crate) fn retire_unavailable_wheel_targets(&mut self) {
        self.retire_wheel_gestures(|tree, root, id| {
            !tree.can_interact_in(root, id, Interaction::Pointer)
        });
    }

    fn retire_wheel_gestures(&mut self, retire: impl Fn(&Self, NodeId, NodeId) -> bool) {
        let retired: smallvec::SmallVec<[_; 4]> = self
            .scroll_motion
            .wheel_gestures
            .iter()
            .filter_map(|(&owner, gesture)| {
                [
                    gesture.boundary,
                    gesture.lock.target().map(|(id, _)| id),
                    gesture.origin,
                ]
                .into_iter()
                .flatten()
                .find(|&id| retire(self, owner.0, id))
                .map(|id| (owner, id))
            })
            .collect();
        for (owner, id) in retired {
            self.retire_wheel_gesture(owner, id);
        }
    }

    pub(crate) fn touch_scroll(&mut self, id: NodeId, delta: [f32; 2]) -> bool {
        let Some(style) = self.styles.flags.get(id).copied() else {
            return false;
        };
        let axes = style.scroll_axes();
        if self.reduced_motion() {
            return self.scroll_by(id, delta, false);
        }
        let before = self.scroll_offset(id);
        let limit = self.scroll_limit(id);
        let track = self.scroll_motion.tracks.entry(id).or_default();
        track.held = true;
        track.wheel = None;
        track.velocity = [0.0; 2];
        track.rebound = [None; 2];
        let previous = track.overshoot;
        let delta = std::array::from_fn(|i| {
            let step = delta[i];
            if !axes[i] || limit[i] == 0.0 || !step.is_finite() {
                track.overshoot[i] = 0.0;
                return 0.0;
            }
            if step * track.overshoot[i] < 0.0 {
                let unwind = step.abs().min(track.overshoot[i].abs()).copysign(step);
                track.overshoot[i] += unwind;
                step - unwind
            } else {
                step
            }
        });
        let moved = self.scroll_by(id, delta, false);
        let after = self.scroll_offset(id);
        let track = self.scroll_motion.tracks.entry(id).or_default();
        for i in 0..2 {
            let remainder = delta[i] - (after[i] - before[i]);
            track.overshoot[i] =
                (track.overshoot[i] + remainder * 0.28).clamp(-MAX_OVERSHOOT, MAX_OVERSHOOT);
        }
        let changed = track.overshoot != previous;
        moved | self.scroll_geometry_changed(id, changed)
    }

    pub(crate) fn release_touch_scroll(&mut self, id: NodeId, velocity: [f32; 2]) {
        let axes = self
            .styles
            .flags
            .get(id)
            .map_or([false; 2], |style| style.scroll_axes());
        if self.reduced_motion() || !axes.into_iter().any(|scroll| scroll) {
            self.stop_scroll_motion(id);
            return;
        }
        let track = self.scroll_motion.tracks.entry(id).or_default();
        track.wheel = None;
        track.release(std::array::from_fn(
            |i| if axes[i] { velocity[i] } else { 0.0 },
        ));
        if track.overshoot == [0.0; 2] && track.velocity == [0.0; 2] {
            self.scroll_motion.tracks.remove(&id);
        }
    }

    pub(crate) fn tick_scroll_motion(&mut self, dt: f32) -> bool {
        if (self.scroll_motion.tracks.is_empty() && self.scroll_motion.wheel_gestures.is_empty())
            || dt <= 0.0 && !self.reduced_motion()
        {
            return false;
        }
        for gesture in self.scroll_motion.wheel_gestures.values_mut() {
            gesture.idle_left -= dt;
        }
        let mut tracks = mem::take(&mut self.scroll_motion.tracks);
        let mut retained = mem::take(&mut self.scroll_motion.resting);
        let reduced = self.reduced_motion();
        let mut changed = false;
        for (id, mut track) in tracks.drain() {
            let active = !reduced
                && self
                    .styles
                    .flags
                    .get(id)
                    .is_some_and(|flags| flags.scrolls())
                && self.is_available(id);
            if !active {
                changed |= self.spatial_changed(id, track.overshoot != [0.0; 2]);
                continue;
            }
            let mut track_dt = dt;
            if let Some(idle_left) = track
                .wheel
                .and_then(|owner| self.scroll_motion.wheel_gestures.get(&owner))
                .map(|gesture| gesture.idle_left)
                && idle_left <= 0.0
            {
                track_dt = -idle_left;
                track.wheel = None;
                track.release([0.0; 2]);
            }
            if !track.held {
                let decay = (-DECAY * track_dt).exp();
                let step = -(-DECAY * track_dt).exp_m1() / DECAY;
                let before = self.scroll_offset(id);
                let delta = track.velocity.map(|v| v * step);
                changed |= self.scroll_by(id, delta, false);
                let after = self.scroll_offset(id);
                let old = track.overshoot;
                for i in 0..2 {
                    let rest = delta[i] - (after[i] - before[i]);
                    // At a bound, transfer residual travel to the damped spring.
                    if rest.abs() > 0.01 {
                        track.rebound[i] = Some(Rebound {
                            start: (rest * 0.12).clamp(-MAX_OVERSHOOT, MAX_OVERSHOOT),
                            elapsed: 0.0,
                        });
                        track.velocity[i] = 0.0;
                    }
                    if let Some(rebound) = &mut track.rebound[i] {
                        rebound.elapsed = (rebound.elapsed + track_dt).min(1.0);
                        let distance = rebound.displacement();
                        if distance.abs() < 0.05 {
                            track.overshoot[i] = 0.0;
                            track.rebound[i] = None;
                        } else {
                            track.overshoot[i] = distance;
                        }
                    }
                    track.velocity[i] *= decay;
                    if track.velocity[i].abs() < 8.0 {
                        track.velocity[i] = 0.0;
                    }
                }
                changed |= self.spatial_changed(id, old != track.overshoot);
            }
            if track.held || track.overshoot != [0.0; 2] || track.velocity != [0.0; 2] {
                retained.insert(id, track);
            }
        }
        self.scroll_motion.tracks = retained;
        self.scroll_motion.resting = tracks;
        if changed {
            self.refresh_sticky_offsets();
        }
        self.scroll_motion.wheel_gestures.retain(|_, gesture| {
            (matches!(gesture.lock, WheelLock::SwallowingUntilEnded(_))
                && gesture.sequence == WheelSequence::Phased)
                || gesture.idle_left > 0.0
        });
        changed || self.scroll_motion.running()
    }

    pub(crate) fn cancel_surface_scroll(&mut self, root: NodeId) -> bool {
        self.scroll_motion
            .wheel_gestures
            .retain(|&(surface, _), _| surface != root);
        self.stop_surface_scroll_tracks(root)
    }

    pub(crate) fn blur_surface_scroll(&mut self, root: NodeId) -> bool {
        let retired: smallvec::SmallVec<[_; 4]> = self
            .scroll_motion
            .wheel_gestures
            .iter()
            .filter_map(|(&owner, gesture)| (owner.0 == root).then_some((owner, gesture.boundary?)))
            .collect();
        let stopped = self.stop_surface_scroll_tracks(root);
        for (owner, boundary) in retired {
            self.retire_wheel_gesture(owner, boundary);
        }
        self.scroll_motion
            .wheel_gestures
            .retain(|&(surface, _), gesture| {
                surface != root || matches!(gesture.lock, WheelLock::SwallowingUntilEnded(_))
            });
        stopped
    }

    fn stop_surface_scroll_tracks(&mut self, root: NodeId) -> bool {
        self.retire_scroll_tracks(|tree, id, track| {
            track.wheel.is_some_and(|(surface, _)| surface == root)
                || tree.is_within(id, root)
                || tree.layers.surface(tree.routed_root(id)) == Some(root)
        })
    }

    pub(crate) fn stop_unheld_scroll_in(&mut self, root: NodeId) {
        self.retire_scroll_tracks(|tree, id, track| !track.held && tree.is_within(id, root));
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
