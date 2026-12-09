#![warn(missing_docs)]

use std::{collections::VecDeque, num::NonZeroUsize};

use fret_core::{
    ActionId, ChangeSource, CueTrigger, EditPhase, HapticKind, InputEvent, InputResponse, NodeId,
    PathId, RoutingTraceSubscription, SeatId, SurfaceOrigin, TransactionId, UiAction, UiCue,
};
use fret_data::{DataStore, store::StoreId};

/// Payload-free classification of a normalized input event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum InputKind {
    /// Pointer position update.
    PointerMove,
    /// Pointer press.
    PointerDown,
    /// Pointer release.
    PointerUp,
    /// Pointer left the surface.
    PointerLeave,
    /// Platform canceled the pointer sequence.
    PointerCancel,
    /// Discrete wheel delta.
    Wheel,
    /// Trackpad or momentum scroll update.
    TrackpadScroll,
    /// Pinch magnification.
    Pinch,
    /// Rotation gesture update.
    Rotate,
    /// Two taps recognized as one gesture.
    DoubleTap,
    /// External file drag moved over the surface.
    ExternalFileHover,
    /// External file drag was dropped on the surface.
    ExternalFileDrop,
    /// External file drag left the surface.
    ExternalFileLeave,
    /// Native window focus changed.
    WindowFocus,
    /// Key press, including repeats.
    KeyDown,
    /// Key release.
    KeyUp,
    /// IME composition changed.
    ImePreedit,
    /// Text was committed.
    TextCommit,
    /// Directional or sequential navigation request.
    Navigate,
    /// Analog gamepad axis update.
    GamepadAxis,
    /// Confirm request from normalized input.
    Confirm,
    /// Cancel request from normalized input.
    Cancel,
    /// Input without a dedicated diagnostic classification.
    Other,
}

impl From<&InputEvent> for InputKind {
    fn from(event: &InputEvent) -> Self {
        match event {
            InputEvent::PointerMove { .. } => Self::PointerMove,
            InputEvent::PointerDown { .. } => Self::PointerDown,
            InputEvent::PointerUp { .. } => Self::PointerUp,
            InputEvent::PointerLeave { .. } => Self::PointerLeave,
            InputEvent::PointerCancel { .. } => Self::PointerCancel,
            InputEvent::Wheel { .. } => Self::Wheel,
            InputEvent::TrackpadScroll { .. } => Self::TrackpadScroll,
            InputEvent::Pinch { .. } => Self::Pinch,
            InputEvent::Rotate { .. } => Self::Rotate,
            InputEvent::DoubleTap { .. } => Self::DoubleTap,
            InputEvent::ExternalFileHover { .. } => Self::ExternalFileHover,
            InputEvent::ExternalFileDrop { .. } => Self::ExternalFileDrop,
            InputEvent::ExternalFileLeave => Self::ExternalFileLeave,
            InputEvent::WindowFocus(_) => Self::WindowFocus,
            InputEvent::KeyDown { .. } => Self::KeyDown,
            InputEvent::KeyUp { .. } => Self::KeyUp,
            InputEvent::ImePreedit { .. } => Self::ImePreedit,
            InputEvent::TextCommit(_) => Self::TextCommit,
            InputEvent::Navigate { .. } => Self::Navigate,
            InputEvent::GamepadAxis { .. } => Self::GamepadAxis,
            InputEvent::Confirm { .. } => Self::Confirm,
            InputEvent::Cancel { .. } => Self::Cancel,
            _ => Self::Other,
        }
    }
}

/// Redacted classification of a routed UI action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ActionKind {
    /// Application action identified by its registered ID.
    Trigger(ActionId),
    /// One phase of a typed value edit.
    Edit {
        /// Retained only when the path and its backing source are public.
        path: Option<PathId>,
        /// Phase of the edit transaction.
        phase: EditPhase,
    },
    /// Drop routed to a destination.
    DragDrop,
    /// Source notification that a drag completed.
    DragEnd,
    /// Source notification that a drag was canceled.
    DragCancel,
    /// Drop from the platform's file drag path.
    ExternalFileDrop,
    /// Action without a dedicated diagnostic classification.
    Other,
}

/// Dispatch stage that selected a target or handled an event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RouteKind {
    /// Picked by geometric hit testing.
    HitTest,
    /// Routed to the pointer capture owner.
    PointerCapture,
    /// Routed to the focused element.
    Focus,
    /// Pointer hover routing.
    Hover,
    /// Routed through a retained input layer.
    Layer,
    /// Routed through the accessibility semantics path.
    Semantic,
    /// Reported by the embedding host.
    Host,
}

/// Fixed-size routing metadata supplied by the host at its dispatch or action boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RouteTrace {
    /// Surface that dispatched the event.
    pub surface: SurfaceOrigin,
    /// Selected target if the route has one.
    pub target: Option<NodeId>,
    /// Seat from which the event originated.
    pub seat: SeatId,
    /// Dispatch stage that supplied the observation.
    pub kind: RouteKind,
    /// Whether dispatch consumed the event.
    pub consumed: bool,
}

/// An event observation contains identities and enum metadata only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum EventTrace {
    /// Result of dispatching a normalized input event.
    Input {
        /// Input classification without its payload.
        kind: InputKind,
        /// Node identified by the dispatch response.
        target: Option<NodeId>,
        /// Originating input seat.
        seat: SeatId,
        /// Whether the dispatch response consumed the event.
        consumed: bool,
    },
    /// An observed routing decision.
    Route(RouteTrace),
    /// A queued action and its redacted dispatch metadata.
    Action {
        /// Classification of the action.
        kind: ActionKind,
        /// Originating node when available.
        source: Option<NodeId>,
        /// Destination node for actions addressed to one.
        destination: Option<NodeId>,
        /// How the change was initiated, when supplied by the action.
        source_kind: Option<ChangeSource>,
        /// Originating seat, when supplied by the action.
        seat: Option<SeatId>,
        /// Transaction identity for application actions and typed edits.
        transaction: Option<TransactionId>,
    },
    /// A feedback cue emitted by the retained UI.
    Cue {
        /// Element that emitted the cue.
        source: NodeId,
        /// Interaction that triggered the cue.
        trigger: CueTrigger,
        /// Haptic category requested by the cue.
        haptic: HapticKind,
        /// How the originating change was initiated.
        source_kind: ChangeSource,
        /// Seat associated with the cue.
        seat: SeatId,
    },
}

/// Subset of the recording selected for inspection.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum EventFilter {
    /// Every retained observation.
    #[default]
    All,
    /// Normalized input events.
    Input,
    /// Dispatch routing decisions.
    Routing,
    /// All queued actions, including edits.
    Action,
    /// Typed edit actions only.
    Edit,
    /// Feedback cues.
    Cue,
}

impl EventFilter {
    fn includes(self, trace: EventTrace) -> bool {
        match self {
            Self::All => true,
            Self::Input => matches!(trace, EventTrace::Input { .. }),
            Self::Routing => matches!(trace, EventTrace::Route(_)),
            Self::Action => matches!(trace, EventTrace::Action { .. }),
            Self::Edit => matches!(
                trace,
                EventTrace::Action {
                    kind: ActionKind::Edit { .. },
                    ..
                }
            ),
            Self::Cue => matches!(trace, EventTrace::Cue { .. }),
        }
    }

    /// Name used by the authored event filter control.
    pub fn name(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Input => "input",
            Self::Routing => "routing",
            Self::Action => "action",
            Self::Edit => "edit",
            Self::Cue => "cue",
        }
    }

    pub(crate) fn named(name: &str) -> Option<Self> {
        [
            Self::All,
            Self::Input,
            Self::Routing,
            Self::Action,
            Self::Edit,
            Self::Cue,
        ]
        .into_iter()
        .find(|filter| filter.name() == name)
    }
}

/// One observation in the event tap's bounded recording.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct EventRecord {
    /// Sequence number assigned when the observation entered the recording.
    pub sequence: u64,
    /// Surface that originated the observation.
    pub surface: SurfaceOrigin,
    /// Payload-free description of the observed event.
    pub trace: EventTrace,
}

/// The host supplies events at its existing routing boundaries while the panel is open.
/// The tap accepts the raw events by reference and only stores fixed-size metadata.
#[derive(Debug)]
pub struct EventTap {
    surface: SurfaceOrigin,
    store: StoreId,
    capacity: NonZeroUsize,
    records: VecDeque<EventRecord>,
    sequence: u64,
    dropped: u64,
    paused: bool,
    pub(crate) routing_trace: Option<RoutingTraceSubscription>,
}

impl EventTap {
    pub(crate) fn new(surface: SurfaceOrigin, store: StoreId, capacity: NonZeroUsize) -> Self {
        Self {
            surface,
            store,
            capacity,
            records: VecDeque::new(),
            sequence: 0,
            dropped: 0,
            paused: false,
            routing_trace: None,
        }
    }

    /// Records input classification and the dispatch response on the observed surface.
    pub fn record_input(
        &mut self,
        surface: SurfaceOrigin,
        event: &InputEvent,
        response: &InputResponse,
    ) {
        self.record(surface, || EventTrace::Input {
            kind: event.into(),
            target: response.target,
            seat: response.seat,
            consumed: response.consumed,
        });
    }

    /// Records an explicit routing decision on the observed surface.
    pub fn record_route(&mut self, route: RouteTrace) {
        self.record(route.surface, || EventTrace::Route(route));
    }

    /// Records action identities and redacts paths when their source is private or foreign.
    pub fn record_action(&mut self, store: &DataStore, action: &UiAction) {
        let trusted = (store.id() == self.store).then_some(store);
        self.record(action.surface(), || action_trace(trusted, action));
    }

    /// Records the identities and trigger classification of a feedback cue.
    pub fn record_cue(&mut self, surface: SurfaceOrigin, cue: &UiCue) {
        self.record(surface, || EventTrace::Cue {
            source: cue.source,
            trigger: cue.trigger,
            haptic: cue.haptic,
            source_kind: cue.source_kind,
            seat: cue.seat,
        });
    }

    /// Suspends recording and releases detailed routing observation when paused.
    pub fn set_paused(&mut self, paused: bool) {
        self.paused = paused;
        if paused {
            self.routing_trace = None;
        }
    }

    /// Whether incoming observations are currently skipped.
    pub fn is_paused(&self) -> bool {
        self.paused
    }

    /// Counts evictions due to capacity. Paused or foreign events never enter the ring.
    pub fn dropped(&self) -> u64 {
        self.dropped
    }

    /// Iterates retained matching records in chronological order.
    pub fn records(&self, filter: EventFilter) -> impl DoubleEndedIterator<Item = &EventRecord> {
        self.records
            .iter()
            .filter(move |record| filter.includes(record.trace))
    }

    fn record(&mut self, surface: SurfaceOrigin, summarize: impl FnOnce() -> EventTrace) {
        if self.paused || surface != self.surface {
            return;
        }
        if self.records.len() == self.capacity.get() {
            self.records.pop_front();
            self.dropped = self.dropped.saturating_add(1);
        }
        self.sequence = self.sequence.wrapping_add(1);
        self.records.push_back(EventRecord {
            sequence: self.sequence,
            surface,
            trace: summarize(),
        });
    }
}

fn action_trace(store: Option<&DataStore>, action: &UiAction) -> EventTrace {
    use ActionKind as Kind;
    let (kind, source, destination, source_kind, seat, transaction) = match *action {
        UiAction::Trigger {
            source,
            action,
            source_kind,
            seat,
            tx,
            ..
        } => (
            Kind::Trigger(action),
            Some(source),
            None,
            Some(source_kind),
            Some(seat),
            Some(tx),
        ),
        UiAction::SetPath {
            source,
            path,
            phase,
            source_kind,
            seat,
            tx,
            ..
        } => {
            let public = store.is_some_and(|store| !store.is_diagnostic_redacted(path));
            (
                Kind::Edit {
                    path: public.then_some(path),
                    phase,
                },
                Some(source),
                None,
                Some(source_kind),
                Some(seat),
                Some(tx),
            )
        }
        UiAction::DragDrop {
            source,
            target,
            source_kind,
            ..
        } => (
            Kind::DragDrop,
            source,
            Some(target),
            Some(source_kind),
            None,
            None,
        ),
        UiAction::DragEnd {
            source,
            destination,
            source_kind,
            ..
        } => (
            Kind::DragEnd,
            Some(source),
            Some(destination.target),
            Some(source_kind),
            None,
            None,
        ),
        UiAction::DragCancel {
            source,
            source_kind,
            ..
        } => (
            Kind::DragCancel,
            Some(source),
            None,
            Some(source_kind),
            None,
            None,
        ),
        UiAction::ExternalFileDrop { target, .. } => {
            (Kind::ExternalFileDrop, None, Some(target), None, None, None)
        }
        _ => (Kind::Other, None, None, None, None, None),
    };
    EventTrace::Action {
        kind,
        source,
        destination,
        source_kind,
        seat,
        transaction,
    }
}
