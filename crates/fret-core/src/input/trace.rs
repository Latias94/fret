use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, PoisonError, Weak},
};

use super::{InputEvent, InputResponse, PointerPhase, ScrollPhase};
use crate::{NodeId, SeatId, UiTree, behaviors::FocusCause, layout::OverscrollBehavior};

pub(super) const TRACE_CAPACITY: usize = 512;

/// Input diagnostics collected in dispatch order. Entries contain identities and routing
/// decisions, never key text, IME content, action payloads, or timestamps.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct RoutingTrace {
    entries: Vec<RoutingTraceEntry>,
}

#[derive(Debug)]
/// Bounded observer for one visible route on one surface. Dropping it ends collection.
pub struct RoutingTraceSubscription(Arc<Mutex<VecDeque<RoutingTraceEntry>>>);

impl RoutingTraceSubscription {
    /// Returns this subscription's unread entries in dispatch order.
    pub fn drain(&self) -> Vec<RoutingTraceEntry> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .drain(..)
            .collect()
    }
}

#[derive(Debug)]
pub(super) struct TraceSubscriber {
    surface: NodeId,
    visible_node: NodeId,
    queue: Weak<Mutex<VecDeque<RoutingTraceEntry>>>,
}

#[derive(Debug, Default)]
pub(super) struct TraceDispatch {
    entries: VecDeque<RoutingTraceEntry>,
    next: usize,
    active: Option<usize>,
}

impl TraceDispatch {
    fn push(&mut self, entry: RoutingTraceEntry) -> usize {
        let index = self.next;
        self.next = index.wrapping_add(1);
        push_bounded(&mut self.entries, entry);
        index
    }

    fn entry(&mut self, index: usize) -> Option<&mut RoutingTraceEntry> {
        let offset = self
            .entries
            .len()
            .checked_sub(self.next.wrapping_sub(index))?;
        self.entries.get_mut(offset)
    }
}

fn push_bounded(entries: &mut VecDeque<RoutingTraceEntry>, entry: RoutingTraceEntry) {
    if entries.len() == TRACE_CAPACITY {
        entries.pop_front();
    }
    entries.push_back(entry);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Event family recorded without character, composition, or payload data.
pub enum RoutingEvent {
    /// Discrete wheel input.
    Wheel,
    /// Continuous scroll with a platform phase.
    TrackpadScroll(ScrollPhase),
    /// Pointer or pointer gesture input.
    Pointer,
    /// Keyboard or focus-directed navigation input.
    Key,
    /// An attempt to change focus with its initiating cause.
    Focus(FocusCause),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Disposition after applying the routing policy.
pub enum RoutingOutcome {
    /// Input remained available to underlying consumers.
    Passed,
    /// The route handled the event.
    Handled,
    /// A boundary retained the event without handing it to an underlying consumer.
    Blocked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Explanation recorded for a routing decision.
pub enum RoutingReason {
    /// A target accepted the route.
    Routed,
    /// No target was found.
    NoTarget,
    /// A candidate had no applicable handler.
    NoHandler,
    /// The scroll sample had no usable movement.
    NoScrollDelta,
    /// A scroll target moved on at least one axis.
    Scrolled,
    /// Overscroll containment prevented further chaining.
    Contained,
    /// The latched scroll owner reached its boundary.
    LockedScrollBoundary,
    /// An ancestor was considered for residual scroll.
    Chained,
    /// A node's wheel handler took the input.
    WheelHandler,
    /// An overlay boundary constrained the route.
    OverlayBoundary,
    /// Modified wheel input was reserved from ordinary scrolling.
    CtrlWheel,
    /// Remaining samples of a retired sequence were suppressed.
    SwallowingUntilEnded,
    /// A node's pointer policy stopped propagation or picking.
    PointerFilter,
    /// A candidate lay outside its effective clip.
    Clip,
    /// An existing pointer capture determined the route.
    Capture,
    /// Modal focus ownership prevented the route.
    ModalTrap,
    /// The active composition claimed the event.
    ImePreedit,
    /// The node or its ancestors failed interaction eligibility.
    Ineligible,
    /// The surface has lost window focus.
    WindowInactive,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Per-axis result of considering a scroll target.
pub enum ScrollDecision {
    /// The residual delta continued along the hit route.
    Chained,
    /// The target's overscroll policy kept the residual delta at its boundary.
    Contained,
    /// The target consumed displacement by changing its scroll offset.
    Scrolled,
    /// The target consumed displacement as overscroll feedback.
    Overscrolled,
    /// The target was eligible to acquire ownership of this axis.
    Eligible,
    /// Routing fell back to a target at its scroll edge.
    EdgeFallback,
    /// An existing axis lease prevented chaining past its owner.
    LockedBoundary,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Geometric hit skipped while selecting an eligible target.
pub struct SkippedHit {
    /// Node examined by the hit tester.
    pub node: NodeId,
    /// Constraint that rejected the candidate.
    pub reason: RoutingReason,
}

#[derive(Debug, Clone, PartialEq)]
/// Scroll target considered along the hit route.
pub struct ScrollCandidate {
    /// Hit-path node that led to this candidate.
    pub hit: NodeId,
    /// Scroll container evaluated for the delta.
    pub scroll_target: NodeId,
    /// Available scroll range on the horizontal and vertical axes, in logical pixels.
    pub scroll_limit: [f32; 2],
    /// Candidate's policy for the remaining delta at a scroll edge.
    pub overscroll_behavior: OverscrollBehavior,
    /// Horizontal and vertical decisions respectively. `None` means the axis was not inspected.
    pub axes: [Option<ScrollDecision>; 2],
}

#[derive(Debug, Clone, PartialEq)]
/// Observed routing decision for a single dispatch or focus attempt.
pub struct RoutingTraceEntry {
    /// Event family being routed.
    pub event: RoutingEvent,
    /// Root of the presenting surface.
    pub surface: NodeId,
    /// Seat on whose behalf routing ran.
    pub seat: SeatId,
    /// Initial eligible hit before later routing policy is applied.
    pub hit_target: Option<NodeId>,
    /// From the hit target toward its surface or overlay boundary.
    pub hit_path: Vec<NodeId>,
    /// Rejected geometric candidates, separate from the node that decided the route.
    pub skipped_hits: Vec<SkippedHit>,
    /// Owner of a latched gesture, even when the pointer is over another node.
    pub gesture_owner: Option<NodeId>,
    /// Considered scroll containers in evaluation order.
    pub scroll_candidates: Vec<ScrollCandidate>,
    /// Target selected after routing, if any.
    pub final_target: Option<NodeId>,
    /// Final disposition of the event.
    pub outcome: RoutingOutcome,
    /// Node whose policy blocked further routing, when applicable.
    pub blocked_by: Option<NodeId>,
    /// Explanation of the final decision.
    pub reason: RoutingReason,
}

impl RoutingTrace {
    /// Borrows retained entries in dispatch order, oldest first.
    pub fn entries(&self) -> &[RoutingTraceEntry] {
        &self.entries
    }

    /// Takes ownership of the entries in dispatch order.
    pub fn into_entries(self) -> Vec<RoutingTraceEntry> {
        self.entries
    }
}

impl RoutingTraceEntry {
    fn new(event: RoutingEvent, surface: NodeId, seat: SeatId) -> Self {
        Self {
            event,
            surface,
            seat,
            hit_target: None,
            hit_path: Vec::new(),
            skipped_hits: Vec::new(),
            gesture_owner: None,
            scroll_candidates: Vec::new(),
            final_target: None,
            outcome: RoutingOutcome::Passed,
            blocked_by: None,
            reason: RoutingReason::NoTarget,
        }
    }
}

impl RoutingEvent {
    pub(super) fn of(event: &InputEvent) -> Option<Self> {
        if let Some(pointer) = event.pointer() {
            return Some(match pointer.phase {
                PointerPhase::Wheel(..) => Self::Wheel,
                PointerPhase::TrackpadScroll(_, _, phase) => Self::TrackpadScroll(phase),
                _ => Self::Pointer,
            });
        }
        match event {
            InputEvent::PointerCancel { .. } | InputEvent::PointerLeave { .. } => {
                Some(Self::Pointer)
            }
            InputEvent::KeyDown { .. }
            | InputEvent::KeyUp { .. }
            | InputEvent::GamepadButton { .. }
            | InputEvent::Confirm { .. }
            | InputEvent::Cancel { .. }
            | InputEvent::Navigate { .. } => Some(Self::Key),
            _ => None,
        }
    }
}

impl UiTree {
    /// Enables the host's diagnostic recorder. Disabling it discards only the host's entries.
    pub fn enable_routing_trace(&mut self, enabled: bool) {
        if enabled {
            self.input
                .routing_trace
                .get_or_insert_with(Default::default);
        } else {
            self.input.routing_trace = None;
        }
    }

    /// Borrows current host trace entries while recording is enabled.
    pub fn routing_trace(&self) -> Option<&RoutingTrace> {
        self.input.routing_trace.as_ref()
    }

    /// Drains the trace without changing whether recording is enabled.
    pub fn take_routing_trace(&mut self) -> Option<RoutingTrace> {
        self.input.routing_trace.as_mut().map(std::mem::take)
    }

    /// Records only this surface while `visible_node` and its ancestors are available.
    /// Dropping the subscription stops recording and discards its unread entries.
    pub fn subscribe_routing_trace(
        &mut self,
        surface: NodeId,
        visible_node: NodeId,
    ) -> RoutingTraceSubscription {
        let queue = Arc::default();
        self.input
            .trace_subscribers
            .retain(|subscriber| subscriber.queue.strong_count() != 0);
        self.input.trace_subscribers.push(TraceSubscriber {
            surface,
            visible_node,
            queue: Arc::downgrade(&queue),
        });
        RoutingTraceSubscription(queue)
    }

    /// Whether this surface currently has any active recording consumer.
    pub fn is_routing_trace_enabled(&self, surface: NodeId) -> bool {
        self.input.routing_trace.is_some()
            || self.input.trace_subscribers.iter().any(|subscriber| {
                subscriber.surface == surface
                    && subscriber.queue.strong_count() != 0
                    && self.is_available(subscriber.visible_node)
            })
    }

    fn publish_trace(&mut self, entry: RoutingTraceEntry) {
        let surface = entry.surface;
        let record_host = self.input.routing_trace.is_some();
        let mut queues = self
            .input
            .trace_subscribers
            .iter()
            .filter_map(|subscriber| {
                if subscriber.surface != surface {
                    return None;
                }
                subscriber
                    .queue
                    .upgrade()
                    .filter(|_| self.is_available(subscriber.visible_node))
            })
            .peekable();
        while let Some(queue) = queues.next() {
            let mut queue = queue.lock().unwrap_or_else(PoisonError::into_inner);
            if !record_host && queues.peek().is_none() {
                push_bounded(&mut queue, entry);
                return;
            }
            push_bounded(&mut queue, entry.clone());
        }
        if let Some(trace) = &mut self.input.routing_trace {
            if trace.entries.len() == TRACE_CAPACITY {
                trace.entries.remove(0);
            }
            trace.entries.push(entry);
        }
    }

    pub(super) fn trace_dispatch(
        &mut self,
        root: NodeId,
        kind: RoutingEvent,
        seat: SeatId,
        route: impl FnOnce(&mut Self) -> InputResponse,
    ) -> InputResponse {
        let dispatch = &mut self.input.trace_dispatch;
        let index = dispatch.push(RoutingTraceEntry::new(kind, root, seat));
        let previous = dispatch.active.replace(index);
        let response = route(self);
        let dispatch = &mut self.input.trace_dispatch;
        dispatch.active = previous;
        if let Some(entry) = dispatch.entry(index) {
            entry.final_target = entry.final_target.or(response.target);
            let handled = response.consumed || entry.outcome == RoutingOutcome::Handled;
            entry.outcome = if handled
                && entry.blocked_by.is_some()
                && !matches!(
                    entry.reason,
                    RoutingReason::WheelHandler | RoutingReason::Scrolled
                ) {
                RoutingOutcome::Blocked
            } else if handled {
                RoutingOutcome::Handled
            } else {
                RoutingOutcome::Passed
            };
            if entry.reason == RoutingReason::NoTarget && entry.final_target.is_some() {
                entry.reason = if handled {
                    RoutingReason::Routed
                } else {
                    RoutingReason::NoHandler
                };
            }
        }
        if previous.is_none() {
            let mut entries = std::mem::take(&mut self.input.trace_dispatch.entries);
            while let Some(entry) = entries.pop_front() {
                self.publish_trace(entry);
            }
            self.input.trace_dispatch.entries = entries;
        }
        response
    }

    fn active_routing_entry(&mut self) -> Option<&mut RoutingTraceEntry> {
        let dispatch = &mut self.input.trace_dispatch;
        dispatch.entry(dispatch.active?)
    }

    pub(super) fn trace_skipped_hits(&mut self, hits: impl IntoIterator<Item = SkippedHit>) {
        if let Some(entry) = self.active_routing_entry() {
            entry.skipped_hits.extend(
                hits.into_iter()
                    .take(TRACE_CAPACITY - entry.skipped_hits.len()),
            );
        }
    }

    pub(super) fn trace_gesture_owner(&mut self, owner: NodeId) {
        if let Some(entry) = self.active_routing_entry() {
            entry.gesture_owner = Some(owner);
        }
    }

    pub(super) fn trace_hit_path(&mut self, surface: NodeId, hit: Option<NodeId>) {
        if let Some(entry) = self.active_routing_entry() {
            let mut path = std::mem::take(&mut entry.hit_path);
            path.clear();
            if let Some(hit) = hit {
                path.extend(self.routed_ancestors(surface, hit));
            }
            if let Some(entry) = self.active_routing_entry() {
                entry.hit_target = hit;
                entry.hit_path = path;
            }
        }
    }

    pub(super) fn trace_path(&mut self, path: &[NodeId]) {
        if let Some(entry) = self.active_routing_entry() {
            entry.hit_target = path.first().copied();
            entry.hit_path.clear();
            entry.hit_path.extend_from_slice(path);
        }
    }

    pub(super) fn trace_handler(&mut self, target: NodeId) {
        if let Some(entry) = self.active_routing_entry() {
            entry.final_target = Some(target);
            entry.outcome = RoutingOutcome::Handled;
        }
    }

    pub(crate) fn trace_decision(
        &mut self,
        reason: RoutingReason,
        blocked_by: Option<NodeId>,
        final_target: Option<NodeId>,
    ) {
        if let Some(entry) = self.active_routing_entry() {
            entry.reason = reason;
            entry.blocked_by = blocked_by;
            if final_target.is_some() {
                entry.final_target = final_target;
            }
        }
    }

    pub(crate) fn trace_scroll_candidate(
        &mut self,
        hit: NodeId,
        scroll_target: NodeId,
        axes: [Option<ScrollDecision>; 2],
    ) {
        if self.input.trace_dispatch.active.is_none() {
            return;
        }
        let scroll_limit = self.scroll_limit(scroll_target);
        let overscroll_behavior = self.styles.flags[scroll_target].overscroll_behavior;
        if let Some(entry) = self.active_routing_entry() {
            entry.scroll_candidates.push(ScrollCandidate {
                hit,
                scroll_target,
                scroll_limit,
                overscroll_behavior,
                axes,
            });
        }
    }

    pub(crate) fn trace_selected_scroll(
        &mut self,
        id: NodeId,
        decisions: [Option<ScrollDecision>; 2],
    ) {
        if let Some(candidate) = self.active_routing_entry().and_then(|entry| {
            entry
                .scroll_candidates
                .iter_mut()
                .rev()
                .find(|candidate| candidate.scroll_target == id)
        }) {
            for (current, decision) in candidate.axes.iter_mut().zip(decisions) {
                if decision.is_some() {
                    *current = decision;
                }
            }
        }
    }

    pub(crate) fn trace_focus(
        &mut self,
        surface: NodeId,
        seat: SeatId,
        requested: Option<NodeId>,
        cause: FocusCause,
        block: Option<(RoutingReason, NodeId)>,
    ) {
        let final_target = self.focused_for_seat(seat);
        let mut entry = RoutingTraceEntry::new(RoutingEvent::Focus(cause), surface, seat);
        entry.hit_target = requested;
        if let Some(requested) = requested {
            entry
                .hit_path
                .extend(self.routed_ancestors(surface, requested));
        }
        entry.final_target = final_target;
        if let Some((reason, id)) = block {
            entry.reason = reason;
            entry.blocked_by = Some(id);
            entry.outcome = RoutingOutcome::Blocked;
        } else {
            entry.reason = RoutingReason::Routed;
            entry.outcome = RoutingOutcome::Handled;
        }
        if self.input.trace_dispatch.active.is_some() {
            self.input.trace_dispatch.push(entry);
        } else {
            self.publish_trace(entry);
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::{NodeKind, NodeStyle};

    use super::*;

    #[test]
    fn both_trace_queues_keep_only_the_latest_bounded_history() {
        let mut tree = UiTree::new();
        let root = tree.spawn(NodeKind::Box, NodeStyle::default());
        let subscription = tree.subscribe_routing_trace(root, root);
        tree.enable_routing_trace(true);
        for index in 0..TRACE_CAPACITY + 40 {
            let seat = SeatId(index as u32);
            tree.trace_dispatch(root, RoutingEvent::Key, seat, |_| InputResponse::default());
        }
        let trace = tree.take_routing_trace().unwrap().into_entries();
        assert_eq!(trace.len(), TRACE_CAPACITY);
        assert_eq!(trace[0].seat, SeatId(40));
        assert_eq!(
            trace[TRACE_CAPACITY - 1].seat,
            SeatId((TRACE_CAPACITY + 39) as u32)
        );
        assert_eq!(subscription.drain(), trace);
    }
}
