//! Multi-viewport docking protocol. The host owns native windows, rendering and drag sessions.

use std::{
    collections::{BTreeSet, HashMap},
    sync::atomic::{AtomicU64, Ordering},
};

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
    #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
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
        phase: WindowPhase, surfaces: BTreeSet<SurfaceId>, presenting: bool, close: Option<u64>,
        passthrough: PointerPassthrough,
    }
}

impl WindowState {
    accessors! {
        fn interactive(&self) -> bool = matches!(self.phase, WindowPhase::Staged | WindowPhase::Live);
        fn accepts_presentation(&self) -> bool = self.interactive() && !self.presenting;
    }

    fn reserve_presentation(&mut self) {
        self.presenting = true;
        self.close = None;
    }
}

records! {
    /// Bindings stay live while each participating window is reserved for a presentation.
    #[derive(Debug, Default)]
    pub struct Dockspace {
        started: bool, windows: HashMap<HostWindowId, WindowState>,
        // A None value reserves a new logical surface until its first binding settles.
        bindings: HashMap<SurfaceId, Option<HostWindowId>>,
        presentations: HashMap<PresentationTicket, Vec<BindingChange>>,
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
                surfaces: BTreeSet::from([surface]),
                ..WindowState::default()
            },
        );
        self.bindings.insert(surface, Some(window));
        true
    }

    accessors! {
        pub fn window(&self, surface: SurfaceId) -> Option<HostWindowId> = self.bindings.get(&surface).copied().flatten();
        pub fn surfaces(&self, window: HostWindowId) -> impl Iterator<Item = SurfaceId> + '_ =
            self.windows.get(&window).into_iter().flat_map(|state| state.surfaces.iter().copied());
        pub fn is_admitted(&self, window: HostWindowId) -> bool =
            self.windows.get(&window).is_some_and(|state| state.phase == WindowPhase::Live);
        #[must_use]
        pub fn begin_presentation(&mut self, surface: SurfaceId, target: HostWindowId)
            -> Option<PresentationTicket> = self.begin_presentations(&[surface], target);
    }

    records! {
        /// Reserves the roster together and invalidates participant close plans. A new window
        /// enters the live roster only after its first accepted `Presented` receipt.
        #[must_use]
        pub fn begin_presentations(
            &mut self, surfaces: &[SurfaceId], target: HostWindowId,
        ) -> Option<PresentationTicket> {
            if surfaces.is_empty()
                || self.windows
                    .get(&target).is_some_and(|window| !window.accepts_presentation())
            {
                return None;
            }

            let mut seen = BTreeSet::new();
            let mut bindings = Vec::with_capacity(surfaces.len());
            for &surface in surfaces {
                if !seen.insert(surface) {
                    return None;
                }
                let source = match self.bindings.get(&surface) {
                    None => None,
                    Some(None) => return None,
                    Some(&Some(source)) => {
                        if source == target || !self.windows.get(&source)?.accepts_presentation() {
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
                .entry(target).or_default().reserve_presentation();
            for binding in &bindings {
                if let Some(source) = binding.source {
                    if let Some(window) = self.windows.get_mut(&source) {
                        window.reserve_presentation();
                    }
                } else {
                    self.bindings.insert(binding.surface, None);
                }
            }
            self.presentations.insert(ticket, bindings);
            Some(ticket)
        }
    }

    records! {
        /// Settles a frame once, using the exact ticket and destination window.
        pub fn acknowledge(
            &mut self, ticket: PresentationTicket, receipt: PresentationReceipt,
        ) -> Option<PresentationOutcome> {
            let presented = match receipt {
                PresentationReceipt::Presented(window) if window == ticket.target => true,
                PresentationReceipt::Dropped(window) if window == ticket.target => false,
                _ => return None,
            };
            let target = self.windows.get_mut(&ticket.target)?;
            let bindings = self.presentations.remove(&ticket)?;
            target.presenting = false;
            let first_live = presented && target.phase == WindowPhase::Staged;
            if presented {
                target.phase = WindowPhase::Live;
                for binding in &bindings {
                    target.surfaces.insert(binding.surface);
                    self.bindings.insert(binding.surface, Some(ticket.target));
                }
            }

            for binding in &bindings {
                if let Some(source) = binding.source {
                    if let Some(window) = self.windows.get_mut(&source) {
                        window.presenting = false;
                        if presented {
                            window.surfaces.remove(&binding.surface);
                        }
                    }
                } else if !presented {
                    self.bindings.remove(&binding.surface);
                }
            }

            Some(if presented {
                PresentationOutcome::Presented { first_live, bindings, }
            } else {
                PresentationOutcome::Dropped
            })
        }
    }

    accessors! {
        /// Resolves a visible destination after the host proves clearance for the current event.
        pub fn destination(&self, surface: SurfaceId, clearance: PointerClearance) -> Option<HostWindowId> = {
            let window = self.window(surface)?;
            (clearance == PointerClearance::Unobstructed && self.is_admitted(window)
                && self.pointer_passthrough(window) == Some(PointerPassthrough::Disabled)).then_some(window)
        };
        /// Allows routing through a dragged window after native passthrough is confirmed.
        pub fn destination_through(&self, dragged_window: HostWindowId, surface: SurfaceId,
            clearance: PointerClearance) -> Option<HostWindowId> = {
            let dragged = self.windows.get(&dragged_window)?;
            (dragged.interactive() && dragged.passthrough == PointerPassthrough::Enabled)
                .then(|| self.destination(surface, clearance))?
        };
    }

    records! {
        /// Captures an unreserved window's roster for one deferred approval.
        #[must_use]
        pub fn request_close(&mut self, window: HostWindowId) -> Option<ClosePlan> {
            let state = self.windows.get_mut(&window)?;
            if state.phase != WindowPhase::Live || state.presenting || state.close.is_some() {
                return None;
            }
            let generation = next_generation()?;
            state.close = Some(generation);
            Some(ClosePlan { window, generation, surfaces: state.surfaces.iter().copied().collect(), })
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
            if state.presenting || matches!(state.phase, WindowPhase::Retiring(_)) { return None; }
            state.phase = WindowPhase::Closing;
            state.close = None;
            let surfaces = std::mem::take(&mut state.surfaces);
            for surface in &surfaces { self.bindings.remove(surface); }
            Some(surfaces.into_iter().collect())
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
        if !state.surfaces.is_empty()
            || state.presenting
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
