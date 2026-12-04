use super::{InputEvent, InputResponse, PointerPhase, ScrollPhase};
use crate::{NodeId, SeatId, UiTree, behaviors::FocusCause, layout::OverscrollBehavior};

/// Input diagnostics collected in dispatch order. Entries contain identities and routing
/// decisions, never key text, IME content, action payloads, or timestamps.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct RoutingTrace {
    entries: Vec<RoutingTraceEntry>,
    active_input: Option<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoutingEvent {
    Wheel,
    TrackpadScroll(ScrollPhase),
    Pointer,
    Key,
    Focus(FocusCause),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoutingOutcome {
    Passed,
    Handled,
    Blocked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoutingReason {
    Routed,
    NoTarget,
    NoHandler,
    NoScrollDelta,
    Scrolled,
    Contained,
    Chained,
    WheelHandler,
    OverlayBoundary,
    CtrlWheel,
    SwallowingUntilEnded,
    PointerFilter,
    Clip,
    Capture,
    ModalTrap,
    ImePreedit,
    Ineligible,
    WindowInactive,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrollDecision {
    Chained,
    Contained,
    Scrolled,
    Overscrolled,
    Eligible,
    EdgeFallback,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ScrollCandidate {
    pub hit: NodeId,
    pub scroll_target: NodeId,
    pub scroll_limit: [f32; 2],
    pub overscroll_behavior: OverscrollBehavior,
    /// Horizontal and vertical decisions respectively. `None` means the axis was not inspected.
    pub axes: [Option<ScrollDecision>; 2],
}

#[derive(Debug, Clone, PartialEq)]
pub struct RoutingTraceEntry {
    pub event: RoutingEvent,
    pub surface: NodeId,
    pub seat: SeatId,
    pub hit_target: Option<NodeId>,
    /// From the hit target toward its surface or overlay boundary.
    pub hit_path: Vec<NodeId>,
    pub scroll_candidates: Vec<ScrollCandidate>,
    pub final_target: Option<NodeId>,
    pub outcome: RoutingOutcome,
    pub blocked_by: Option<NodeId>,
    pub reason: RoutingReason,
}

impl RoutingTrace {
    pub fn entries(&self) -> &[RoutingTraceEntry] {
        &self.entries
    }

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
            | InputEvent::Confirm { .. }
            | InputEvent::Cancel { .. }
            | InputEvent::Navigate { .. } => Some(Self::Key),
            _ => None,
        }
    }
}

impl UiTree {
    /// Enables diagnostic recording. Disabling it also discards the buffered entries.
    pub fn enable_routing_trace(&mut self, enabled: bool) {
        if enabled {
            self.input
                .routing_trace
                .get_or_insert_with(Default::default);
        } else {
            self.input.routing_trace = None;
        }
    }

    pub fn routing_trace(&self) -> Option<&RoutingTrace> {
        self.input.routing_trace.as_ref()
    }

    /// Drains the trace without changing whether recording is enabled.
    pub fn take_routing_trace(&mut self) -> Option<RoutingTrace> {
        self.input.routing_trace.as_mut().map(std::mem::take)
    }

    pub(super) fn trace_dispatch(
        &mut self,
        root: NodeId,
        kind: RoutingEvent,
        seat: SeatId,
        route: impl FnOnce(&mut Self) -> InputResponse,
    ) -> InputResponse {
        let Some(trace) = &mut self.input.routing_trace else {
            return route(self);
        };
        let index = trace.entries.len();
        let previous = trace.active_input.replace(index);
        trace.entries.push(RoutingTraceEntry::new(kind, root, seat));
        let response = route(self);
        if let Some(trace) = &mut self.input.routing_trace {
            trace.active_input = previous;
            if let Some(entry) = trace.entries.get_mut(index) {
                entry.final_target = entry.final_target.or(response.target);
                entry.outcome = if response.consumed
                    && entry.blocked_by.is_some()
                    && !matches!(
                        entry.reason,
                        RoutingReason::WheelHandler | RoutingReason::Scrolled
                    ) {
                    RoutingOutcome::Blocked
                } else if response.consumed {
                    RoutingOutcome::Handled
                } else {
                    RoutingOutcome::Passed
                };
                if entry.reason == RoutingReason::NoTarget && entry.final_target.is_some() {
                    entry.reason = if response.consumed {
                        RoutingReason::Routed
                    } else {
                        RoutingReason::NoHandler
                    };
                }
            }
        }
        response
    }

    fn active_routing_entry(&mut self) -> Option<&mut RoutingTraceEntry> {
        let trace = self.input.routing_trace.as_mut()?;
        trace.entries.get_mut(trace.active_input?)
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
        if let Some(trace) = &mut self.input.routing_trace {
            let mut entry = RoutingTraceEntry::new(RoutingEvent::Focus(cause), surface, seat);
            entry.hit_target = requested;
            entry.final_target = final_target;
            if let Some((reason, id)) = block {
                entry.reason = reason;
                entry.blocked_by = Some(id);
                entry.outcome = RoutingOutcome::Blocked;
            } else {
                entry.reason = RoutingReason::Routed;
                entry.outcome = RoutingOutcome::Handled;
            }
            trace.entries.push(entry);
        }
    }
}
