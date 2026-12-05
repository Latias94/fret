use std::{collections::VecDeque, num::NonZeroUsize};

use fret_core::{
    ActionId, ChangeSource, CueTrigger, EditPhase, HapticKind, InputEvent, InputResponse, NodeId,
    PathId, RoutingTraceSubscription, SeatId, SurfaceOrigin, TransactionId, UiAction, UiCue,
};
use fret_data::{DataStore, store::StoreId};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum InputKind {
    PointerMove,
    PointerDown,
    PointerUp,
    PointerLeave,
    PointerCancel,
    Wheel,
    TrackpadScroll,
    Pinch,
    Rotate,
    DoubleTap,
    ExternalFileHover,
    ExternalFileDrop,
    ExternalFileLeave,
    WindowFocus,
    KeyDown,
    KeyUp,
    ImePreedit,
    TextCommit,
    Navigate,
    GamepadAxis,
    Confirm,
    Cancel,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActionKind {
    Trigger(ActionId),
    Edit {
        /// Retained only when the path and its backing source are public.
        path: Option<PathId>,
        phase: EditPhase,
    },
    DragDrop,
    DragEnd,
    DragCancel,
    ExternalFileDrop,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RouteKind {
    HitTest,
    PointerCapture,
    Focus,
    Hover,
    Layer,
    Semantic,
    Host,
}

/// Fixed-size routing metadata supplied by the host at its dispatch or action boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RouteTrace {
    pub surface: SurfaceOrigin,
    pub target: Option<NodeId>,
    pub seat: SeatId,
    pub kind: RouteKind,
    pub consumed: bool,
}

/// An event observation contains identities and enum metadata only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventTrace {
    Input {
        kind: InputKind,
        target: Option<NodeId>,
        seat: SeatId,
        consumed: bool,
    },
    Route(RouteTrace),
    Action {
        kind: ActionKind,
        source: Option<NodeId>,
        destination: Option<NodeId>,
        source_kind: Option<ChangeSource>,
        seat: Option<SeatId>,
        transaction: Option<TransactionId>,
    },
    Cue {
        source: NodeId,
        trigger: CueTrigger,
        haptic: HapticKind,
        source_kind: ChangeSource,
        seat: SeatId,
    },
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum EventFilter {
    #[default]
    All,
    Input,
    Routing,
    Action,
    Edit,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EventRecord {
    pub sequence: u64,
    pub surface: SurfaceOrigin,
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

    pub fn record_input(
        &mut self,
        surface: SurfaceOrigin,
        event: &InputEvent,
        response: &InputResponse,
    ) {
        self.record(surface, || EventTrace::Input {
            kind: event.into(),
            target: response.target,
            seat: event.seat(),
            consumed: response.consumed,
        });
    }

    pub fn record_route(&mut self, route: RouteTrace) {
        self.record(route.surface, || EventTrace::Route(route));
    }

    pub fn record_action(&mut self, store: &DataStore, action: &UiAction) {
        let trusted = (store.id() == self.store).then_some(store);
        self.record(action.surface(), || action_trace(trusted, action));
    }

    pub fn record_cue(&mut self, surface: SurfaceOrigin, cue: &UiCue) {
        self.record(surface, || EventTrace::Cue {
            source: cue.source,
            trigger: cue.trigger,
            haptic: cue.haptic,
            source_kind: cue.source_kind,
            seat: cue.seat,
        });
    }

    pub fn set_paused(&mut self, paused: bool) {
        self.paused = paused;
        if paused {
            self.routing_trace = None;
        }
    }

    pub fn is_paused(&self) -> bool {
        self.paused
    }

    /// Counts evictions due to capacity. Paused or foreign events never enter the ring.
    pub fn dropped(&self) -> u64 {
        self.dropped
    }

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
