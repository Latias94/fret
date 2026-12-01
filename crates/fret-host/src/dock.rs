//! Multi-viewport docking protocol. The host owns native windows, rendering and drag sessions.

use std::{
    collections::{HashMap, HashSet},
    sync::atomic::{AtomicU64, Ordering},
};

use serde::{Deserialize, Serialize};

macro_rules! records {
    ($($item:item)*) => { $($item)* };
}

macro_rules! accessors {
    ($($(#[$attr:meta])* $vis:vis fn $name:ident($($arg:tt)*) -> $ret:ty = $body:expr;)*) => {
        $($(#[$attr])* $vis fn $name($($arg)*) -> $ret { $body })*
    };
}

pub(crate) use {accessors, records};

records! {
    /// Logical surface identity retained across native window presentations.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
    #[serde(transparent)]
    pub struct SurfaceId(pub u64);

    /// Physical window lifetime identity. Assign a fresh ID when creating a native window.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub struct HostWindowId(pub u64);

    /// Authority to report the terminal result of one proposed destination frame.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub struct PresentationTicket {
        target: HostWindowId, generation: u64,
    }
    impl PresentationTicket {
        pub const fn target(self) -> HostWindowId { self.target }
    }
}

impl SurfaceId {
    pub const ROOT: Self = Self(1);
}

impl HostWindowId {
    pub const PRIMARY: Self = Self(1);
}

/// The axis along which a pane is divided: left/right or top/bottom, respectively.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SplitAxis {
    Horizontal,
    Vertical,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DockEdge {
    Left,
    Right,
    Top,
    Bottom,
}

#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub enum DockPlacement {
    /// Append to the active pane, or to an empty destination.
    #[default]
    Tab,
    Before(SurfaceId),
    After(SurfaceId),
    /// Split the anchor's pane. `ratio` is the new pane's fraction along the split axis.
    Split {
        anchor: SurfaceId,
        edge: DockEdge,
        ratio: f32,
    },
}

/// A window's committed pane tree, without native window IDs or pending presentations.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WorkspaceLayout {
    Split {
        axis: SplitAxis,
        /// The first pane's fraction along `axis`, strictly between zero and one.
        ratio: f32,
        first: Box<WorkspaceLayout>,
        second: Box<WorkspaceLayout>,
    },
    Tabs {
        surfaces: Vec<SurfaceId>,
        active: Option<SurfaceId>,
    },
}

impl Default for WorkspaceLayout {
    fn default() -> Self {
        Self::Tabs {
            surfaces: Vec::new(),
            active: None,
        }
    }
}

impl WorkspaceLayout {
    /// Visits surfaces in pane order (first before second) and then in tab order.
    pub fn surfaces(&self) -> impl Iterator<Item = SurfaceId> + '_ {
        let mut next = Some(self);
        let mut rest = Vec::new();
        let mut tabs = [].iter().copied();
        std::iter::from_fn(move || {
            loop {
                if let Some(surface) = tabs.next() {
                    return Some(surface);
                }
                match next.take().or_else(|| rest.pop())? {
                    Self::Tabs { surfaces, .. } => tabs = surfaces.iter().copied(),
                    Self::Split { first, second, .. } => {
                        next = Some(first.as_ref());
                        rest.push(second.as_ref());
                    }
                }
            }
        })
    }

    fn is_empty(&self) -> bool {
        matches!(self, Self::Tabs { surfaces, .. } if surfaces.is_empty())
    }

    fn pane_mut(&mut self, anchor: SurfaceId) -> Option<&mut Self> {
        match self {
            Self::Tabs { surfaces, .. } => surfaces.contains(&anchor).then_some(self),
            Self::Split { first, second, .. } => {
                first.pane_mut(anchor).or_else(|| second.pane_mut(anchor))
            }
        }
    }

    fn remove(&mut self, surface: SurfaceId, recency: &[SurfaceId]) -> bool {
        match self {
            Self::Tabs { surfaces, active } => {
                let Some(index) = surfaces.iter().position(|&tab| tab == surface) else {
                    return false;
                };
                surfaces.remove(index);
                if *active == Some(surface) {
                    *active = recency
                        .iter()
                        .rev()
                        .find(|tab| surfaces.contains(tab))
                        .copied();
                }
            }
            Self::Split { first, second, .. } => {
                if !first.remove(surface, recency) && !second.remove(surface, recency) {
                    return false;
                }
                if first.is_empty() {
                    *self = std::mem::take(second.as_mut());
                } else if second.is_empty() {
                    *self = std::mem::take(first.as_mut());
                }
            }
        }
        true
    }

    fn place(
        &mut self,
        placement: DockPlacement,
        anchor: Option<SurfaceId>,
        bindings: &[BindingChange],
        selected: SurfaceId,
    ) {
        let pane = match anchor {
            Some(anchor) => self.pane_mut(anchor).expect("reserved anchor pane"),
            None => self,
        };
        let incoming = bindings.iter().map(|binding| binding.surface);
        if let DockPlacement::Split { edge, ratio, .. } = placement {
            let retained = Box::new(std::mem::take(pane));
            let inserted = Box::new(Self::Tabs {
                surfaces: incoming.collect(),
                active: Some(selected),
            });
            let (axis, before) = match edge {
                DockEdge::Left => (SplitAxis::Horizontal, true),
                DockEdge::Right => (SplitAxis::Horizontal, false),
                DockEdge::Top => (SplitAxis::Vertical, true),
                DockEdge::Bottom => (SplitAxis::Vertical, false),
            };
            let (first, second, ratio) = if before {
                (inserted, retained, ratio)
            } else {
                (retained, inserted, 1.0 - ratio)
            };
            *pane = Self::Split {
                axis,
                ratio,
                first,
                second,
            };
        } else if let Self::Tabs { surfaces, active } = pane {
            let index = match placement {
                DockPlacement::Before(anchor) | DockPlacement::After(anchor) => {
                    surfaces
                        .iter()
                        .position(|&tab| tab == anchor)
                        .expect("reserved tab anchor")
                        + usize::from(matches!(placement, DockPlacement::After(_)))
                }
                _ => surfaces.len(),
            };
            drop(surfaces.splice(index..index, incoming));
            *active = Some(selected);
        }
    }
}

/// Persistent layout and geometry for a floating window. The host allocates its native ID.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FloatingWindowLayout {
    pub layout: WorkspaceLayout,
    /// Desktop position in physical pixels, when the platform can provide it.
    pub position: Option<[i32; 2]>,
    /// Client size in logical pixels.
    pub size: [u32; 2],
    pub zoom: f64,
}

records! {
    /// The host's terminal result for the ticket's actual presentation window.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum PresentationReceipt {
        Presented(HostWindowId), Dropped(HostWindowId),
    }
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct BindingChange {
        pub surface: SurfaceId, pub source: Option<HostWindowId>,
    }
    #[derive(Debug, PartialEq, Eq)]
    pub enum PresentationOutcome {
        Presented {
            /// Whether this presentation admitted the destination window.
            first_live: bool,
            bindings: Vec<BindingChange>,
        },
        Dropped,
    }
    /// Host proof of occlusion for the current pointer event and placement.
    #[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
    pub enum PointerClearance {
        Unobstructed, Blocked,
        #[default]
        Unknown,
    }
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct SetPointerPassthrough {
        window: HostWindowId, generation: u64, enabled: bool,
    }
    impl SetPointerPassthrough {
        pub const fn window(self) -> HostWindowId { self.window }
        pub const fn enabled(self) -> bool { self.enabled }
    }
}

records! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum PointerPassthroughAck {
        Applied, Failed,
    }
    #[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
    pub enum PointerPassthrough {
        #[default]
        Disabled, Enabled, Pending(SetPointerPassthrough), Unknown,
    }
    /// A deferred request to close the complete committed roster in a physical window.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct ClosePlan {
        window: HostWindowId, generation: u64, surfaces: Vec<SurfaceId>,
    }
    impl ClosePlan {
        pub const fn window(&self) -> HostWindowId { self.window }
        pub fn surfaces(&self) -> &[SurfaceId] { &self.surfaces }
    }
}

records! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum CloseDecision {
        Allow, Cancel, Defer,
    }
    /// Approval removes the roster together and allows the window to proceed to retirement.
    #[derive(Debug, PartialEq, Eq)]
    pub enum CloseOutcome {
        Approved(Vec<SurfaceId>), Rejected,
    }
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct RetirementTicket {
        window: HostWindowId, generation: u64,
    }
    impl RetirementTicket {
        pub const fn window(self) -> HostWindowId { self.window }
    }
}

records! {
    #[derive(Debug, Default, PartialEq, Eq)]
    enum WindowPhase {
        #[default]
        Staged, Live, Closing, Retiring(RetirementTicket),
    }
    #[derive(Debug, Default)]
    struct WindowState {
        phase: WindowPhase, layout: WorkspaceLayout, recency: Vec<SurfaceId>,
        presentation: Option<PresentationTicket>, close: Option<u64>,
        passthrough: PointerPassthrough,
    }
}

impl WindowState {
    accessors! {
        fn interactive(&self) -> bool = matches!(self.phase, WindowPhase::Staged | WindowPhase::Live);
        fn accepts_presentation(&self) -> bool = self.interactive() && self.presentation.is_none();
    }

    fn reserve_presentation(&mut self, ticket: PresentationTicket) {
        self.presentation = Some(ticket);
        self.close = None;
    }

    fn mark_recent(&mut self, surface: SurfaceId) {
        if self.recency.last() != Some(&surface) {
            self.recency.retain(|&tab| tab != surface);
            self.recency.push(surface);
        }
    }

    fn remove(&mut self, surface: SurfaceId) {
        self.recency.retain(|&tab| tab != surface);
        self.layout.remove(surface, &self.recency);
    }

    fn commit_placement(&mut self, target: HostWindowId, presentation: &Presentation) {
        let Presentation {
            bindings,
            placement,
            anchor,
        } = presentation;
        let selected = bindings[0].surface;
        for binding in bindings
            .iter()
            .filter(|binding| binding.source == Some(target))
        {
            self.layout.remove(binding.surface, &self.recency);
        }
        self.layout.place(*placement, *anchor, bindings, selected);
        let new_tabs = bindings
            .iter()
            .rev()
            .filter(|binding| binding.source != Some(target))
            .map(|binding| binding.surface);
        drop(self.recency.splice(..0, new_tabs));
        self.mark_recent(selected);
    }
}

records! {
    #[derive(Debug)]
    struct Presentation {
        bindings: Vec<BindingChange>, placement: DockPlacement, anchor: Option<SurfaceId>,
    }

    /// Bindings stay live while each participating window is reserved for a presentation.
    #[derive(Debug, Default)]
    pub struct Dockspace {
        started: bool, windows: HashMap<HostWindowId, WindowState>,
        // A None value reserves a new logical surface until its first binding settles.
        bindings: HashMap<SurfaceId, Option<HostWindowId>>,
        presentations: HashMap<PresentationTicket, Presentation>,
    }
}

impl Dockspace {
    /// Bootstraps the already live primary surface and window at session startup.
    #[must_use]
    pub fn register(&mut self, surface: SurfaceId, window: HostWindowId) -> bool {
        if self.started {
            return false;
        }
        self.started = true;
        self.windows.insert(
            window,
            WindowState {
                phase: WindowPhase::Live,
                layout: WorkspaceLayout::Tabs {
                    surfaces: vec![surface],
                    active: Some(surface),
                },
                recency: vec![surface],
                ..WindowState::default()
            },
        );
        self.bindings.insert(surface, Some(window));
        true
    }

    accessors! {
        pub fn window(&self, surface: SurfaceId) -> Option<HostWindowId> = self.bindings.get(&surface).copied().flatten();
        /// Returns the committed pane tree, including the empty tab group of an empty window.
        pub fn layout(&self, window: HostWindowId) -> Option<&WorkspaceLayout> =
            self.windows.get(&window).map(|state| &state.layout);
        pub fn surfaces(&self, window: HostWindowId) -> impl Iterator<Item = SurfaceId> + '_ =
            self.layout(window).into_iter().flat_map(WorkspaceLayout::surfaces);
        /// Visits the active surface first and remaining surfaces in fallback order.
        pub fn surfaces_by_recency(&self, window: HostWindowId) -> impl Iterator<Item = SurfaceId> + '_ =
            self.windows.get(&window).into_iter().flat_map(|state| state.recency.iter().rev().copied());
        pub fn active_surface(&self, window: HostWindowId) -> Option<SurfaceId> =
            self.surfaces_by_recency(window).next();
        pub fn is_admitted(&self, window: HostWindowId) -> bool =
            self.windows.get(&window).is_some_and(|state| state.phase == WindowPhase::Live);
        pub(crate) fn live_windows(&self) -> impl Iterator<Item = HostWindowId> + '_ =
            self.windows.keys().copied().filter(|&window| self.is_admitted(window));
        #[must_use]
        pub fn begin_presentation(&mut self, surface: SurfaceId, target: HostWindowId)
            -> Option<PresentationTicket> = self.begin_presentations(&[surface], target);
        #[must_use]
        pub fn begin_presentations(&mut self, surfaces: &[SurfaceId], target: HostWindowId)
            -> Option<PresentationTicket> = self.begin_presentations_at(surfaces, target, DockPlacement::Tab);
        #[must_use]
        pub fn begin_presentation_at(&mut self, surface: SurfaceId, target: HostWindowId,
            placement: DockPlacement,
        ) -> Option<PresentationTicket> = self.begin_presentations_at(&[surface], target, placement);
    }

    /// Records a successful in-window presentation without changing tab order or reservations.
    pub fn activate(&mut self, window: HostWindowId, surface: SurfaceId) -> bool {
        if self.window(surface) != Some(window) {
            return false;
        }
        let Some(state) = self.windows.get_mut(&window) else {
            return false;
        };
        let Some(WorkspaceLayout::Tabs { active, .. }) = state.layout.pane_mut(surface) else {
            return false;
        };
        *active = Some(surface);
        state.mark_recent(surface);
        true
    }

    /// Permanently removes a committed surface. Cancel any participant reservation first.
    pub fn detach_surface(&mut self, surface: SurfaceId) -> Option<HostWindowId> {
        let window = self.window(surface)?;
        let state = self.windows.get_mut(&window)?;
        if !state.accepts_presentation() {
            return None;
        }
        state.remove(surface);
        state.close = None;
        self.bindings.remove(&surface);
        Some(window)
    }

    records! {
        /// Reserves the roster together and invalidates participant close plans. A new window
        /// enters the live roster only after its first accepted `Presented` receipt.
        /// The first requested surface becomes active on success. Explicit placements allow
        /// in-window moves; their anchor must stay in the destination's committed roster.
        #[must_use]
        pub fn begin_presentations_at(
            &mut self, surfaces: &[SurfaceId], target: HostWindowId, placement: DockPlacement,
        ) -> Option<PresentationTicket> {
            if surfaces.is_empty()
                || self.windows
                    .get(&target).is_some_and(|window| !window.accepts_presentation())
            {
                return None;
            }

            let anchor = match placement {
                DockPlacement::Tab => self.active_surface(target),
                DockPlacement::Before(anchor) | DockPlacement::After(anchor) => Some(anchor),
                DockPlacement::Split { anchor, ratio, .. }
                    if ratio > 0.0 && ratio < 1.0 && 1.0 - ratio < 1.0 => Some(anchor),
                DockPlacement::Split { .. } => return None,
            };
            if anchor.is_some_and(|anchor| self.window(anchor) != Some(target) || surfaces.contains(&anchor)) {
                return None;
            }

            let mut seen = HashSet::with_capacity(surfaces.len());
            let mut bindings = Vec::with_capacity(surfaces.len());
            for &surface in surfaces {
                if !seen.insert(surface) {
                    return None;
                }
                let source = match self.bindings.get(&surface) {
                    None => None,
                    Some(None) => return None,
                    Some(&Some(source)) => {
                        if (source == target && placement == DockPlacement::Tab)
                            || !self.windows.get(&source)?.accepts_presentation() {
                            return None;
                        }
                        Some(source)
                    }
                };
                bindings.push(BindingChange { surface, source });
            }

            let ticket = PresentationTicket { target, generation: next_generation()?, };
            self.started = true;
            self.windows
                .entry(target).or_default().reserve_presentation(ticket);
            for binding in &bindings {
                if let Some(source) = binding.source {
                    if let Some(window) = self.windows.get_mut(&source) {
                        window.reserve_presentation(ticket);
                    }
                } else {
                    self.bindings.insert(binding.surface, None);
                }
            }
            self.presentations.insert(ticket, Presentation { bindings, placement, anchor });
            Some(ticket)
        }
    }

    records! {
        /// Settles a frame once, committing bindings, tab order and layout together.
        pub fn acknowledge(
            &mut self, ticket: PresentationTicket, receipt: PresentationReceipt,
        ) -> Option<PresentationOutcome> {
            let presented = match receipt {
                PresentationReceipt::Presented(window) if window == ticket.target => true,
                PresentationReceipt::Dropped(window) if window == ticket.target => false,
                _ => return None,
            };
            let mut presentation = self.presentations.remove(&ticket)?;
            let target = self.windows.get_mut(&ticket.target)?;
            target.presentation = None;
            let first_live = presented && target.phase == WindowPhase::Staged;
            if presented {
                target.phase = WindowPhase::Live;
                target.commit_placement(ticket.target, &presentation);
                for binding in &presentation.bindings {
                    self.bindings.insert(binding.surface, Some(ticket.target));
                }
            }

            presentation.bindings.retain(|binding| binding.source != Some(ticket.target));
            for binding in &presentation.bindings {
                if let Some(source) = binding.source {
                    if let Some(window) = self.windows.get_mut(&source) {
                        window.presentation = None;
                        if presented {
                            window.remove(binding.surface);
                        }
                    }
                } else if !presented {
                    self.bindings.remove(&binding.surface);
                }
            }

            Some(if presented {
                PresentationOutcome::Presented { first_live, bindings: presentation.bindings }
            } else {
                PresentationOutcome::Dropped
            })
        }
    }

    /// Drops the reservation involving `participant`, whether it is a source or the target.
    /// The returned ticket identifies the native window whose pending frame must be cleared.
    #[must_use]
    pub fn cancel_presentation(&mut self, participant: HostWindowId) -> Option<PresentationTicket> {
        let ticket = self.windows.get(&participant)?.presentation?;
        self.acknowledge(ticket, PresentationReceipt::Dropped(ticket.target))?;
        Some(ticket)
    }

    pub(crate) fn transferring_from(&self, window: HostWindowId, surface: SurfaceId) -> bool {
        self.windows
            .get(&window)
            .and_then(|state| state.presentation)
            .filter(|ticket| ticket.target != window)
            .and_then(|ticket| self.presentations.get(&ticket))
            .is_some_and(|presentation| {
                presentation
                    .bindings
                    .iter()
                    .any(|binding| binding.surface == surface && binding.source == Some(window))
            })
    }

    accessors! {
        /// Resolves a visible destination after the host proves clearance for the current event.
        pub fn destination(&self, surface: SurfaceId, clearance: PointerClearance) -> Option<HostWindowId> =
            self.destination_window(self.window(surface)?, clearance);
        /// Resolves the native hit directly, even if an admitted window has no tabs.
        pub fn destination_window(&self, window: HostWindowId, clearance: PointerClearance) -> Option<HostWindowId> = {
            (clearance == PointerClearance::Unobstructed && self.is_admitted(window)
                && self.pointer_passthrough(window) == Some(PointerPassthrough::Disabled)).then_some(window)
        };
        /// Allows routing through a dragged window after native passthrough is confirmed.
        pub fn destination_through(&self, dragged_window: HostWindowId, surface: SurfaceId,
            clearance: PointerClearance) -> Option<HostWindowId> =
            self.destination_window_through(dragged_window, self.window(surface)?, clearance);
        /// Like [`Self::destination_through`], without a required tab at the destination.
        pub fn destination_window_through(&self, dragged_window: HostWindowId, window: HostWindowId,
            clearance: PointerClearance) -> Option<HostWindowId> = {
            let dragged = self.windows.get(&dragged_window)?;
            (dragged.interactive() && dragged.passthrough == PointerPassthrough::Enabled)
                .then(|| self.destination_window(window, clearance))?
        };
    }

    records! {
        /// Captures an unreserved window's roster for one deferred approval.
        #[must_use]
        pub fn request_close(&mut self, window: HostWindowId) -> Option<ClosePlan> {
            let state = self.windows.get_mut(&window)?;
            if state.phase != WindowPhase::Live || state.presentation.is_some() || state.close.is_some() {
                return None;
            }
            let generation = next_generation()?;
            state.close = Some(generation);
            Some(ClosePlan { window, generation, surfaces: state.layout.surfaces().collect(), })
        }
    }

    /// Settles a current plan. Rejection preserves bindings, routing and window lifetime.
    #[must_use]
    pub fn resolve_close(
        &mut self,
        plan: &ClosePlan,
        decision: CloseDecision,
    ) -> Option<CloseOutcome> {
        let state = self.windows.get_mut(&plan.window)?;
        if state.close != Some(plan.generation) {
            return None;
        }
        match decision {
            CloseDecision::Allow => self.quiesce(plan.window).map(CloseOutcome::Approved),
            CloseDecision::Cancel => {
                state.close = None;
                Some(CloseOutcome::Rejected)
            }
            CloseDecision::Defer => None,
        }
    }

    accessors! {
        /// Ends the logical window lifetime after its presentations settle, detaching all surfaces.
        /// Call [`Self::begin_retirement`] once any pending pointer effect has settled.
        pub fn quiesce(&mut self, window: HostWindowId) -> Option<Vec<SurfaceId>> = {
            let state = self.windows.get_mut(&window)?;
            if state.presentation.is_some() || matches!(state.phase, WindowPhase::Retiring(_)) { return None; }
            state.phase = WindowPhase::Closing;
            state.close = None;
            let surfaces: Vec<_> = std::mem::take(&mut state.layout).surfaces().collect();
            state.recency.clear();
            for surface in &surfaces { self.bindings.remove(surface); }
            Some(surfaces)
        };
    }

    records! {
        #[must_use]
        pub fn set_pointer_passthrough(
            &mut self, window: HostWindowId, enabled: bool,
        ) -> Option<SetPointerPassthrough> {
            let state = self.windows.get_mut(&window)?;
            if !(state.interactive() || !enabled && state.phase == WindowPhase::Closing)
                || matches!(state.passthrough, PointerPassthrough::Pending(_))
                || state.passthrough == settled_passthrough(enabled)
            {
                return None;
            }
            let effect = SetPointerPassthrough { window, generation: next_generation()?, enabled, };
            state.passthrough = PointerPassthrough::Pending(effect);
            Some(effect)
        }
    }

    /// Settles the exact native operation. Failure revokes proof of both hit-test states.
    pub fn acknowledge_pointer_passthrough(
        &mut self,
        effect: SetPointerPassthrough,
        ack: PointerPassthroughAck,
    ) -> bool {
        let Some(state) = self.windows.get_mut(&effect.window) else {
            return false;
        };
        if state.passthrough != PointerPassthrough::Pending(effect) {
            return false;
        }
        state.passthrough = match ack {
            PointerPassthroughAck::Applied => settled_passthrough(effect.enabled),
            PointerPassthroughAck::Failed => PointerPassthrough::Unknown,
        };
        true
    }

    pub fn pointer_passthrough(&self, window: HostWindowId) -> Option<PointerPassthrough> {
        Some(self.windows.get(&window)?.passthrough)
    }

    /// Freezes an empty window with no pending protocol work before draining GPU submissions.
    #[must_use]
    pub fn begin_retirement(&mut self, window: HostWindowId) -> Option<RetirementTicket> {
        let state = self.windows.get_mut(&window)?;
        if !state.layout.is_empty()
            || window == HostWindowId::PRIMARY && state.phase == WindowPhase::Live
            || state.presentation.is_some()
            || state.close.is_some()
            || matches!(state.phase, WindowPhase::Retiring(_))
            || matches!(state.passthrough, PointerPassthrough::Pending(_))
        {
            return None;
        }
        let ticket = RetirementTicket {
            window,
            generation: next_generation()?,
        };
        state.phase = WindowPhase::Retiring(ticket);
        Some(ticket)
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn retirement_tickets(&self) -> impl Iterator<Item = RetirementTicket> + '_ {
        self.windows.values().filter_map(|state| match state.phase {
            WindowPhase::Retiring(ticket) => Some(ticket),
            _ => None,
        })
    }

    /// After GPU quiescence, authorizes dropping the corresponding native window.
    #[must_use]
    pub fn acknowledge_retirement(&mut self, ticket: RetirementTicket) -> bool {
        if self
            .windows
            .get(&ticket.window)
            .is_none_or(|state| state.phase != WindowPhase::Retiring(ticket))
        {
            return false;
        }
        self.windows.remove(&ticket.window);
        true
    }
}

fn settled_passthrough(enabled: bool) -> PointerPassthrough {
    if enabled {
        PointerPassthrough::Enabled
    } else {
        PointerPassthrough::Disabled
    }
}

fn next_generation() -> Option<u64> {
    // Exact receipts also reject tickets issued by another Dockspace in the same process.
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let mut previous = NEXT.load(Ordering::Relaxed);
    while let Err(found) = NEXT.compare_exchange_weak(
        previous,
        previous.checked_add(1)?,
        Ordering::Relaxed,
        Ordering::Relaxed,
    ) {
        previous = found;
    }
    Some(previous)
}
