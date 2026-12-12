#![forbid(unsafe_code)]
//! Hostless runtime diagnostics for Fret.

mod elements;
mod events;
mod observe;
mod overlays;
mod perf;
mod skin;
mod views;
mod why_not;
pub mod workbench;

#[doc(hidden)]
mod public_boundary_contracts {
    //! Literal scrubs enter through the document's override table.
    //!
    //! ```compile_fail,E0603
    //! use fret_devtools::workbench::literals::LeasePreemptionGuard;
    //! ```
}

use std::{
    fmt,
    num::NonZeroUsize,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use fret_base::{BaseRuntime, ControlInputSnapshot};
use fret_canvas::{Painter2D, Stroke};
use fret_core::{
    InputDeviceId, InputEvent, InputResponse, KeyCode, NodeId, OccupantId, PathId, PointerButton,
    PointerId, PseudoState, SeatId, SurfaceOrigin, TreeError, TreeId, UiAction, UiTree,
    semantics::{SemanticActionRequest, SemanticsActions},
};
use fret_data::{
    BlueprintError, DataStore, UiValue, VirtualRowPoolError, patch::MountedBlueprint,
    store::StoreId,
};
use fret_render::Rect;
use thiserror::Error;

pub use elements::{ElementRow, GuardedElementAction};
pub use events::{
    ActionKind, EventFilter, EventRecord, EventTap, EventTrace, InputKind, RouteKind, RouteTrace,
};
pub use observe::{FrameCounters, Invalidation};
pub use overlays::{BatchTrace, OverlayDescriptor, OverlayKind, OverlayToggles};
pub use perf::{
    FastPathAttribution, FrameTiming, LatencyHistogram, PerfHistory, RendererPrepareFallback,
    StageTiming, TimingDevice, TimingSeries, TimingStage,
};
pub use skin::{DevToolsParts, DevToolsSkin};
pub use why_not::{
    InputDiagnostic, LayoutBlame, LayoutIssue, NodeDependencyTrace, ReactiveBinding, ReactiveEdge,
    ReactiveEdgeDiagnostic, ReactivePath, WakeDiagnostics,
};

use elements::{ElementRows, Elements, is_subject};
use observe::{Observed, Observer, ObserverSlot};
use overlays::Overlays;
use skin::Panel;
use views::StoreView;
use why_not::InputTrace;

/// Built-in neutral action names for authored controls in the diagnostic skin.
pub mod actions {
    pub const PICK: &str = "fret.devtools.pick";
    pub const VIEW: &str = "fret.devtools.view";
    pub const SELECT_ELEMENT: &str = "fret.devtools.select-element";
    pub const TOGGLE_BRANCH: &str = "fret.devtools.toggle-branch";
    pub const TOGGLE_PSEUDO: &str = "fret.devtools.toggle-pseudo";
    pub const TOGGLE_OVERLAY: &str = "fret.devtools.toggle-overlay";
    pub const HARD_RESET_STATE: &str = "fret.devtools.hard-reset-state";
    pub const SELECT_PATH: &str = "fret.devtools.select-path";
    pub const STORE_PAGE: &str = "fret.devtools.store-page";
    pub const APPLY_DRAFT: &str = "fret.devtools.apply-draft";
    pub const PAUSE_EVENTS: &str = "fret.devtools.pause-events";
    pub const FILTER_EVENTS: &str = "fret.devtools.filter-events";
    pub const CLOSE: &str = "fret.devtools.close";
}

const PREVIEW_BITS: PseudoState = PseudoState::HOVERED
    .union(PseudoState::FOCUS_VISIBLE)
    .union(PseudoState::ACTIVE)
    .union(PseudoState::DISABLED);

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum DevToolsView {
    #[default]
    Elements,
    Style,
    Store,
    /// Host event history and the core input Why-Not inspector.
    Events,
    Perf,
}

impl DevToolsView {
    pub const ALL: [Self; 5] = [
        Self::Elements,
        Self::Style,
        Self::Store,
        Self::Events,
        Self::Perf,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Elements => "elements",
            Self::Style => "style",
            Self::Store => "store",
            Self::Events => "events",
            Self::Perf => "perf",
        }
    }

    fn named(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|view| view.name() == name)
    }
}

/// How the application should settle an action routed through the diagnostic panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum DevToolsAction {
    /// Continue dispatch through the application's usual handlers.
    Forward,
    /// The diagnostic panel consumed the action.
    Handled,
    /// The diagnostic panel closed while handling the action.
    Closed,
    /// Run [`DevTools::hard_reset_state`] for the identified mount.
    HardResetState {
        /// Root of the mount whose local state should be reset.
        mount: NodeId,
    },
}

/// Failure to attach the diagnostic panel or inspect the selected surface.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum DevToolsError {
    #[error("devtools already has an open panel")]
    AlreadyOpen,
    #[error("devtools is closed")]
    Closed,
    #[error("devtools is already observing this surface")]
    ObserverInUse,
    #[error("devtools belongs to a different tree or store")]
    ForeignOwner,
    #[error("the node is outside the inspected tree")]
    ForeignElement,
    #[error("the selected node needs its live blueprint mount to preview pseudo-states")]
    MissingSubjectMount,
    #[error("skin requires `{0}`")]
    MissingPart(&'static str),
    #[error("skin requires exactly one `{0}`")]
    DuplicatePart(&'static str),
    #[error("skin view panes must occupy separate subtrees")]
    NestedPane,
    #[error("skin part `element_rows` must be a host slot directly inside a vertical scroll_view")]
    ElementsHostSlot,
    #[error("skin has no compatible local state named `{0}`")]
    InvalidPort(&'static str),
    #[error("element rows require a finite positive row height and a nonzero capacity")]
    RowGeometry,
    #[error(transparent)]
    Blueprint(#[from] BlueprintError),
    #[error(transparent)]
    Pool(#[from] VirtualRowPoolError),
    #[error(transparent)]
    Tree(#[from] TreeError),
}

/// An opt-in diagnostic controller. Call [`Self::close`] at a frame boundary before
/// discarding an open controller. The tree owns the observer and skin mounts until close.
pub struct DevTools {
    session: Option<Session>,
    picked_pointers: Vec<PickedPointer>,
    event_capacity: NonZeroUsize,
    timing_capacity: NonZeroUsize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct PickedPointer {
    surface: SurfaceOrigin,
    store: StoreId,
    device: InputDeviceId,
    pointer: PointerId,
}

impl fmt::Debug for DevTools {
    fn fmt(&self, fmt: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt.debug_struct("DevTools")
            .field("view", &self.view())
            .finish_non_exhaustive()
    }
}

impl Default for DevTools {
    fn default() -> Self {
        Self::new(
            NonZeroUsize::new(512).unwrap(),
            NonZeroUsize::new(240).unwrap(),
        )
    }
}

impl DevTools {
    pub fn new(event_capacity: NonZeroUsize, timing_capacity: NonZeroUsize) -> Self {
        Self {
            session: None,
            picked_pointers: Vec::new(),
            event_capacity,
            timing_capacity,
        }
    }

    /// Mounts a caller-supplied skin under `panel_parent` and observes `surface` in the same tree.
    /// Pass the presenting root as `surface` and switch observation between frames.
    pub fn open(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        surface: NodeId,
        panel_parent: NodeId,
        skin: &DevToolsSkin,
    ) -> Result<(), DevToolsError> {
        if self.is_open() {
            return Err(DevToolsError::AlreadyOpen);
        }
        tree.kind(surface).ok_or(TreeError::MissingNode)?;
        let slot = ObserverSlot::reserve(tree.id(), surface).ok_or(DevToolsError::ObserverInUse)?;
        let (panel, rows) = mount_skin(tree, store, panel_parent, skin)?;
        let origin = SurfaceOrigin {
            tree: tree.id(),
            root: surface,
        };
        panel.set_view(tree, store, DevToolsView::Elements);
        let sample = Arc::default();
        self.session = Some(Session {
            tree: tree.id(),
            store: store.id(),
            surface,
            panel_parent,
            observer: Observer::install(tree, &sample),
            sample: Some(sample),
            _slot: slot,
            panel,
            rows,
            elements: Elements::default(),
            overlays: Overlays::default(),
            events: EventTap::new(origin, store.id(), self.event_capacity),
            input_trace: InputTrace::default(),
            event_filter: EventFilter::All,
            perf: PerfHistory::new(self.timing_capacity),
            store_view: StoreView::default(),
            view: DevToolsView::Elements,
            picking: false,
        });
        Ok(())
    }

    /// Validates a replacement before removing the current skin and retiring its interactions.
    pub fn replace_skin(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        mounts: &mut [&mut MountedBlueprint],
        skin: &DevToolsSkin,
    ) -> Result<(), DevToolsError> {
        let session = self.session.as_mut().ok_or(DevToolsError::Closed)?;
        session.check_owner(tree, store)?;
        let (mut panel, mut rows) = mount_skin(tree, store, session.panel_parent, skin)?;
        if let Err(error) = session.clear_preview(tree, store, mounts) {
            rows.unmount(tree, store);
            panel.unmount(tree, store);
            return Err(error);
        }
        session.rows.unmount(tree, store);
        session.panel.unmount(tree, store);
        panel.set_view(tree, store, session.view);
        tree.set_control_hidden(panel.mount.root(), session.picking);
        session.panel = panel;
        session.rows = rows;
        session.store_view = StoreView::default();
        session.events.routing_trace = None;
        session.update_input_trace(tree);
        Ok(())
    }

    /// Restores the wrapped observer, clears any active preview and unmounts the skin.
    /// `mounts` supplies the live subject mount if a pseudo-state preview is active.
    pub fn close(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        mounts: &mut [&mut MountedBlueprint],
    ) -> Result<bool, DevToolsError> {
        let Some(session) = &mut self.session else {
            return Ok(false);
        };
        session.check_owner(tree, store)?;
        session.clear_preview(tree, store, mounts)?;
        session.inspect_selected_style(tree, store, mounts, None)?;
        session.events.routing_trace = None;
        session.sample = None;
        session.observer.restore(tree);
        session.rows.unmount(tree, store);
        session.panel.unmount(tree, store);
        self.session = None;
        Ok(true)
    }

    pub fn is_open(&self) -> bool {
        self.session.is_some()
    }

    pub fn view(&self) -> Option<DevToolsView> {
        self.session.as_ref().map(|session| session.view)
    }

    pub fn root(&self) -> Option<NodeId> {
        Some(self.session.as_ref()?.panel.mount.root())
    }

    pub fn parts(&self) -> Option<DevToolsParts> {
        Some(self.session.as_ref()?.panel.parts)
    }

    pub fn is_picking(&self) -> bool {
        self.session.as_ref().is_some_and(|session| session.picking)
    }

    /// Arms element inspection and hides the panel until a pick or cancellation.
    pub fn set_picking(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        picking: bool,
    ) -> Result<(), DevToolsError> {
        let session = self.session.as_mut().ok_or(DevToolsError::Closed)?;
        session.check_owner(tree, store)?;
        session.set_picking(tree, store, picking)
    }

    /// Intercepts pick input before normal dispatch. A picked press consumes its matching release.
    pub fn pick_input(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        mounts: &mut [&mut MountedBlueprint],
        surface: NodeId,
        event: &InputEvent,
    ) -> Result<bool, DevToolsError> {
        self.pick_input_for_device(tree, store, mounts, surface, InputDeviceId::DEFAULT, event)
    }

    /// Intercepts pick input from a known device and consumes only its own paired release.
    pub fn pick_input_for_device(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        mounts: &mut [&mut MountedBlueprint],
        surface: NodeId,
        device: InputDeviceId,
        event: &InputEvent,
    ) -> Result<bool, DevToolsError> {
        if !self.picked_pointers.is_empty()
            && let InputEvent::PointerDown {
                id,
                button: PointerButton::Primary,
                ..
            }
            | InputEvent::PointerUp {
                id,
                button: PointerButton::Primary,
                ..
            }
            | InputEvent::PointerCancel { id } = *event
        {
            let pick = PickedPointer {
                surface: tree.surface_origin(surface),
                store: store.id(),
                device,
                pointer: id,
            };
            if let Some(index) = self
                .picked_pointers
                .iter()
                .position(|&pending| pending == pick)
            {
                self.picked_pointers.swap_remove(index);
                if matches!(event, InputEvent::PointerUp { .. }) {
                    return Ok(true);
                }
                if matches!(event, InputEvent::PointerCancel { .. }) {
                    return Ok(false);
                }
            }
        }
        let Some(session) = &mut self.session else {
            return Ok(false);
        };
        session.check_owner(tree, store)?;
        if session.surface != surface {
            return Ok(false);
        }
        Ok(match *event {
            InputEvent::PointerDown {
                id,
                button: PointerButton::Primary,
                point,
            } if session.picking => {
                let hit = tree
                    .inspect_hit_test(surface, point)
                    .filter(|&node| is_subject(tree, surface, node));
                session.select(tree, store, mounts, hit)?;
                if session.view != DevToolsView::Events {
                    session.set_view(tree, store, DevToolsView::Elements);
                }
                session.set_picking(tree, store, false)?;
                self.picked_pointers.push(PickedPointer {
                    surface: tree.surface_origin(surface),
                    store: store.id(),
                    device,
                    pointer: id,
                });
                true
            }
            InputEvent::WindowFocus(false) => {
                session.set_picking(tree, store, false)?;
                false
            }
            _ if session.picking
                && (matches!(event, InputEvent::Cancel { .. })
                    || matches!(event, InputEvent::KeyDown { stroke, repeat: false }
                    if stroke.key == KeyCode::Escape && !stroke.modifiers.shortcut())) =>
            {
                session.set_picking(tree, store, false)?;
                true
            }
            _ => false,
        })
    }

    /// Captures controller state just before dispatching input to the inspected tree.
    pub fn capture_input(&self, tree: &UiTree, event: &InputEvent) -> Option<ControlInputSnapshot> {
        let session = self
            .session
            .as_ref()
            .filter(|session| session.tree == tree.id())?;
        Some(session.panel.controls.capture_input(tree, event))
    }

    /// Routes the panel's Base controls after the host dispatches the event once to Core.
    pub fn route_input(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        event: &InputEvent,
        snapshot: ControlInputSnapshot,
        response: &mut InputResponse,
    ) -> Result<(), DevToolsError> {
        let Some(session) = &mut self.session else {
            return Ok(());
        };
        session.check_owner(tree, store)?;
        session.panel.controls.route_host_input(
            tree,
            store,
            session.surface,
            event,
            snapshot,
            response,
        );
        session.sync_panel_view(tree, store);
        Ok(())
    }

    /// Routes an accessibility request to the panel's controls or authored activation handler.
    pub fn route_semantic(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        seat: SeatId,
        request: SemanticActionRequest,
    ) -> Result<bool, DevToolsError> {
        let Some(session) = &mut self.session else {
            return Ok(false);
        };
        session.check_owner(tree, store)?;
        if request.semantics_id != tree.semantics_id(request.target)
            || !std::iter::successors(Some(request.target), |&node| tree.parent(node))
                .any(|node| node == session.panel.mount.root())
        {
            return Ok(false);
        }
        let result = session.panel.controls.dispatch_semantic_detailed(
            tree,
            store,
            session.surface,
            seat,
            request,
        );
        let activated = request.action == SemanticsActions::ACTIVATE
            && !result.consumed_activate
            && tree.activate_semantic(session.surface, request.target);
        session.sync_panel_view(tree, store);
        Ok(result.handled || result.consumed_activate || activated)
    }

    pub fn selected(&self) -> Option<NodeId> {
        Some(self.session.as_ref()?.observed()?.selected?.node)
    }

    pub fn elements(&self) -> &[ElementRow] {
        self.session
            .as_ref()
            .map_or(&[], |session| session.elements.rows())
    }

    pub fn element_row_root(&self, node: NodeId) -> Option<NodeId> {
        self.session.as_ref()?.rows.row_root(node)
    }

    /// Finds an authored handle in the current panel skin.
    pub fn panel_node(&self, handle: &str) -> Option<NodeId> {
        self.session.as_ref()?.panel.mount.named_node(handle)
    }

    /// Resolves a public state path in the mounted panel.
    pub fn panel_state_path(&self, name: &str) -> Option<PathId> {
        self.session.as_ref()?.panel.mount.state_path(None, name)
    }

    /// Finds an authored handle in the resident row for a subject node.
    pub fn element_row_node(&self, node: NodeId, handle: &str) -> Option<NodeId> {
        self.session.as_ref()?.rows.row_node(node, handle)
    }

    pub fn resident_element_slots(&self) -> usize {
        self.session
            .as_ref()
            .map_or(0, |session| session.rows.resident_slots())
    }

    pub fn event_tap(&mut self) -> Option<&mut EventTap> {
        let session = self.session.as_mut()?;
        (!session.picking).then_some(&mut session.events)
    }

    pub fn event_log(&self) -> Option<&EventTap> {
        Some(&self.session.as_ref()?.events)
    }

    /// Returns the inspected surface's routing history in dispatch order after [`Self::sync`].
    pub fn input_diagnostics<'a>(
        &'a self,
        tree: &'a UiTree,
    ) -> impl DoubleEndedIterator<Item = InputDiagnostic<'a>> {
        self.session
            .as_ref()
            .filter(|session| {
                session.input_view_visible()
                    && session.tree == tree.id()
                    && tree.is_available(session.panel.mount.root())
            })
            .into_iter()
            .flat_map(|session| session.input_trace.diagnostics(tree))
    }

    /// Reads layout blame for the currently picked node on the inspected surface.
    pub fn layout_blame(&self, tree: &UiTree) -> Option<LayoutBlame> {
        self.session.as_ref()?.layout_blame(tree)
    }

    /// Reports the picked node's settled container metrics and blame along its ancestry.
    pub fn container_diagnostics<'a>(
        &'a self,
        tree: &'a UiTree,
    ) -> impl Iterator<Item = LayoutBlame> + 'a {
        self.session
            .iter()
            .flat_map(|session| session.container_diagnostics(tree))
    }

    /// Reads the inspected surface's live wake demand and registered [`fret_core::WakeLease`]s.
    pub fn wake_diagnostics(&self, tree: &UiTree, monotonic_ns: u64) -> Option<WakeDiagnostics> {
        self.session.as_ref()?.wake_diagnostics(tree, monotonic_ns)
    }

    /// Inspects the current store graph around a path in both directions.
    pub fn reactive_edges(
        &self,
        store: &DataStore,
        path: PathId,
    ) -> Option<ReactiveEdgeDiagnostic> {
        self.session
            .as_ref()
            .filter(|session| session.store == store.id())?;
        ReactiveEdgeDiagnostic::inspect(store, path)
    }

    /// Traces the picked node's subscribed properties back to their source paths.
    pub fn node_dependencies(
        &self,
        tree: &UiTree,
        store: &DataStore,
        mounts: &[&MountedBlueprint],
    ) -> Option<NodeDependencyTrace> {
        self.session
            .as_ref()?
            .node_dependencies(tree, store, mounts.iter().copied())
    }

    pub fn perf_tap(&mut self) -> Option<&mut PerfHistory> {
        let session = self.session.as_mut()?;
        (!session.picking).then_some(&mut session.perf)
    }

    pub fn perf_history(&self) -> Option<&PerfHistory> {
        Some(&self.session.as_ref()?.perf)
    }

    pub fn frame_samples(&self) -> u64 {
        self.session
            .as_ref()
            .and_then(Session::observed)
            .map_or(0, |observed| observed.frames)
    }

    pub fn frame_counters(&self) -> Option<FrameCounters> {
        self.session.as_ref()?.observed()?.counters
    }

    pub fn last_invalidation(&self, node: NodeId) -> Option<Invalidation> {
        self.session.as_ref()?.last_invalidation(node)
    }

    pub fn set_view(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        view: DevToolsView,
    ) -> Result<(), DevToolsError> {
        let session = self.session.as_mut().ok_or(DevToolsError::Closed)?;
        session.check_owner(tree, store)?;
        session.set_view(tree, store, view);
        Ok(())
    }

    pub fn select(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        mounts: &mut [&mut MountedBlueprint],
        node: Option<NodeId>,
    ) -> Result<(), DevToolsError> {
        let session = self.session.as_mut().ok_or(DevToolsError::Closed)?;
        session.check_owner(tree, store)?;
        session.select(tree, store, mounts, node)
    }

    /// Cancels edits and restores authored local state for a mount on the inspected surface.
    /// Pass the surface's Base runtime. Flush the mount through the regular frame path
    /// to deliver the reset delta to attached controllers.
    pub fn hard_reset_state(
        &self,
        tree: &mut UiTree,
        store: &mut DataStore,
        controls: &mut BaseRuntime,
        mount: &mut MountedBlueprint,
    ) -> Result<(), DevToolsError> {
        let session = self.session.as_ref().ok_or(DevToolsError::Closed)?;
        session.check_owner(tree, store)?;
        if !session.is_subject_mount(tree, mount) {
            return Err(DevToolsError::ForeignElement);
        }
        Ok(controls.hard_reset_mount_state(tree, store, mount)?)
    }

    /// Forces visual predicates while preserving focus and input state.
    pub fn force_pseudo(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        mounts: &mut [&mut MountedBlueprint],
        states: PseudoState,
    ) -> Result<(), DevToolsError> {
        let session = self.session.as_mut().ok_or(DevToolsError::Closed)?;
        session.check_owner(tree, store)?;
        session.force_pseudo(tree, store, mounts, states & PREVIEW_BITS)
    }

    pub fn set_overlays(&mut self, toggles: OverlayToggles) {
        if let Some(session) = &mut self.session {
            session.overlays.set_toggles(toggles);
        }
    }

    pub fn wants_batch_trace(&self) -> bool {
        self.session
            .as_ref()
            .is_some_and(|session| !session.picking && session.overlays.toggles.batches)
    }

    pub fn record_batches(&mut self, batches: impl IntoIterator<Item = BatchTrace>) {
        if let Some(session) = &mut self.session
            && !session.picking
        {
            session.overlays.set_batches(batches);
        }
    }

    pub fn overlay_descriptors(&self, tree: &UiTree, store: &DataStore) -> Vec<OverlayDescriptor> {
        let Some(session) = self
            .session
            .as_ref()
            .filter(|session| !session.picking && session.check_owner(tree, store).is_ok())
        else {
            return Vec::new();
        };
        let invalidations = if session.overlays.toggles.dirty {
            session
                .observed()
                .map_or_else(Default::default, |observed| {
                    observed.recent_invalidations.clone()
                })
        } else {
            Default::default()
        };
        session.overlays.descriptors(
            tree,
            store,
            &session.panel,
            session.surface,
            session.selected_subject(tree),
            invalidations
                .into_iter()
                .filter(|event| event.occupant.is_live_in(tree)),
        )
    }

    /// Paints the available series in the skin's plot area. Colors follow the current skin theme.
    /// The caller emits the recorded commands in the panel surface's logical coordinates.
    pub fn paint_perf(&self, tree: &UiTree, store: &DataStore, painter: &mut Painter2D) -> usize {
        let Some(session) = self.session.as_ref().filter(|session| {
            !session.picking
                && session.view == DevToolsView::Perf
                && session.check_owner(tree, store).is_ok()
        }) else {
            return 0;
        };
        let Some(rect) = tree
            .visual_bounds(session.panel.parts.perf_plot)
            .filter(|&rect| valid_rect(rect))
        else {
            return 0;
        };
        let series = session.perf.series();
        let height = rect.height / series.len().max(1) as f32;
        series
            .into_iter()
            .enumerate()
            .filter(|&(index, series)| {
                let tint = match series.device {
                    TimingDevice::Cpu => skin::CPU_COLOR,
                    TimingDevice::Gpu => skin::GPU_COLOR,
                };
                let Some(color) = session.panel.tint(tree, store, tint) else {
                    return false;
                };
                let band = Rect::new(rect.x, rect.y + index as f32 * height, rect.width, height);
                session.perf.paint_sparkline(
                    series,
                    band,
                    Stroke {
                        width: 1.0_f32.min(height),
                        color,
                    },
                    painter,
                )
            })
            .count()
    }

    /// Projects the active view and updates its mounted skin. Call after subject mounts flush,
    /// and again after layout or scrolling when the element viewport's geometry changes.
    pub fn sync(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        mounts: &mut [&mut MountedBlueprint],
    ) -> Result<(), DevToolsError> {
        let Some(session) = &mut self.session else {
            return Ok(());
        };
        session.check_owner(tree, store)?;
        session.redact_store_draft(tree, store);
        if session.picking {
            return Ok(());
        }
        if session.selected_occupant().is_some() && session.selected_subject(tree).is_none() {
            session.select(tree, store, mounts, None)?;
        }
        session.refresh_preview(tree, store, mounts)?;
        if session.view == DevToolsView::Elements || tree.has_input_output() {
            session.panel.flush(tree, store)?;
        }
        session.sync_panel_view(tree, store);
        tree.flush_observer_invalidations();
        let model = match session.view {
            DevToolsView::Elements => session.project_elements(tree, store, mounts)?,
            DevToolsView::Style => session.project_style(tree, store, mounts),
            DevToolsView::Store => session.project_store(store, tree),
            DevToolsView::Events => {
                session.update_input_trace(tree);
                if let Some(subscription) = &session.events.routing_trace {
                    session
                        .input_trace
                        .collect(subscription, self.event_capacity);
                }
                views::events(session, tree, store, mounts)
            }
            DevToolsView::Perf => views::perf(
                &session.perf,
                session.observed().and_then(|observed| observed.counters),
            ),
        };
        let _ = store.set(session.panel.ports.model(session.view), model);
        session.panel.flush(tree, store)?;
        Ok(())
    }

    /// Stamps a pooled-row action when the host defers delivery across a `sync` call.
    pub fn guard_element_action(
        &self,
        tree: &UiTree,
        store: &DataStore,
        action: UiAction,
    ) -> Option<GuardedElementAction> {
        self.session
            .as_ref()?
            .rows
            .guard_action(tree, store, action)
    }

    pub fn handle_guarded_element_action(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        mounts: &mut [&mut MountedBlueprint],
        action: GuardedElementAction,
    ) -> Result<DevToolsAction, DevToolsError> {
        let action = self
            .session
            .as_ref()
            .and_then(|session| session.rows.validate_action(tree, action));
        match action {
            Some(action) => self.handle_action(tree, store, mounts, &action),
            None => Ok(DevToolsAction::Handled),
        }
    }

    /// Routes diagnostic triggers. Apply reset requests with the remaining actions queued
    /// so resetting a mount can retire its pending writes before application delivery.
    pub fn handle_action(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        mounts: &mut [&mut MountedBlueprint],
        action: &UiAction,
    ) -> Result<DevToolsAction, DevToolsError> {
        let (
            Some(session),
            UiAction::Trigger {
                source,
                action,
                surface,
                payload,
                command_context,
                ..
            },
        ) = (&mut self.session, action)
        else {
            return Ok(DevToolsAction::Forward);
        };
        session.check_owner(tree, store)?;
        let row = session.rows.target(tree, *source);
        if surface.tree != session.tree
            || (!session.panel.mount.is_live_node(*source) && row.is_none())
        {
            return Ok(DevToolsAction::Forward);
        }
        if command_context
            .as_ref()
            .is_some_and(|context| !context.is_valid_in(tree))
        {
            return Ok(DevToolsAction::Handled);
        }
        let text = payload
            .as_ref()
            .and_then(UiValue::as_str)
            .unwrap_or_default();
        match store.action_interner().resolve(*action) {
            Some(actions::PICK) => session.set_picking(tree, store, !session.picking)?,
            Some(actions::VIEW) => {
                if let Some(view) = DevToolsView::named(text) {
                    session.set_view(tree, store, view);
                }
            }
            Some(actions::SELECT_ELEMENT) if session.view == DevToolsView::Elements => {
                if let Some(owner) = row.filter(|owner| owner.is_live_in(tree)) {
                    session.select(tree, store, mounts, Some(owner.node))?;
                }
            }
            Some(actions::TOGGLE_BRANCH) if session.view == DevToolsView::Elements => {
                if let Some(owner) = row.filter(|owner| owner.is_live_in(tree))
                    && let Some(sample) = &session.sample
                {
                    let mut observed = sample.lock().unwrap_or_else(PoisonError::into_inner);
                    session.elements.toggle(owner, &mut observed.collapsed);
                }
            }
            Some(actions::TOGGLE_PSEUDO) => {
                let mask = match text {
                    "hover" => PseudoState::HOVERED,
                    "focus-visible" => PseudoState::FOCUS_VISIBLE,
                    "active" => PseudoState::ACTIVE,
                    "disabled" => PseudoState::DISABLED,
                    _ => PseudoState::empty(),
                };
                if !mask.is_empty() && session.selected_subject(tree).is_some() {
                    let old = session.preview_mask(tree);
                    session.force_pseudo(tree, store, mounts, old ^ mask)?;
                }
            }
            Some(actions::TOGGLE_OVERLAY) => session.toggle_overlay(text),
            Some(actions::HARD_RESET_STATE) => {
                if *surface == tree.surface_origin(session.surface)
                    && let Some(mount) = session.selected_mount(tree, mounts)
                {
                    return Ok(DevToolsAction::HardResetState { mount });
                }
            }
            Some(actions::SELECT_PATH) if session.view == DevToolsView::Store => {
                if !session.picking
                    && let Some(path) = views::payload_path(payload.as_ref())
                {
                    session.select_path(tree, store, path);
                }
            }
            Some(actions::STORE_PAGE) if session.view == DevToolsView::Store => {
                session.store_view.page(text)
            }
            Some(actions::APPLY_DRAFT) if session.view == DevToolsView::Store => {
                if !session.picking {
                    session.apply_draft(store, payload.as_ref());
                }
            }
            Some(actions::PAUSE_EVENTS) => {
                session.events.set_paused(!session.events.is_paused());
                session.update_input_trace(tree);
            }
            Some(actions::FILTER_EVENTS) => {
                if let Some(filter) = EventFilter::named(text) {
                    session.event_filter = filter;
                }
            }
            Some(actions::CLOSE) => {
                self.close(tree, store, mounts)?;
                return Ok(DevToolsAction::Closed);
            }
            _ => return Ok(DevToolsAction::Forward),
        }
        Ok(DevToolsAction::Handled)
    }
}

struct Session {
    tree: TreeId,
    store: StoreId,
    surface: NodeId,
    panel_parent: NodeId,
    observer: Arc<Observer>,
    sample: Option<Arc<Mutex<Observed>>>,
    _slot: ObserverSlot,
    panel: Panel,
    rows: ElementRows,
    elements: Elements,
    overlays: Overlays,
    events: EventTap,
    input_trace: InputTrace,
    event_filter: EventFilter,
    perf: PerfHistory,
    store_view: StoreView,
    view: DevToolsView,
    picking: bool,
}

#[derive(Clone, Copy)]
struct Preview {
    owner: OccupantId,
    mount: NodeId,
    mask: PseudoState,
}

impl Session {
    fn input_view_visible(&self) -> bool {
        self.view == DevToolsView::Events && !self.picking
    }

    fn update_input_trace(&mut self, tree: &mut UiTree) {
        let enabled = self.input_view_visible() && !self.events.is_paused();
        if !enabled {
            self.events.routing_trace = None;
        } else if self.events.routing_trace.is_none() {
            self.events.routing_trace =
                Some(tree.subscribe_routing_trace(self.surface, self.panel.mount.root()));
        }
    }

    fn layout_blame(&self, tree: &UiTree) -> Option<LayoutBlame> {
        LayoutBlame::inspect(tree, self.selected_subject(tree)?)
    }

    fn selected_subject(&self, tree: &UiTree) -> Option<NodeId> {
        self.selected_occupant()
            .filter(|owner| owner.is_live_in(tree) && is_subject(tree, self.surface, owner.node))
            .map(|owner| owner.node)
    }

    fn selected_occupant(&self) -> Option<OccupantId> {
        self.observed()?.selected
    }

    fn container_diagnostics<'a>(
        &'a self,
        tree: &'a UiTree,
    ) -> impl Iterator<Item = LayoutBlame> + 'a {
        self.selected_subject(tree)
            .into_iter()
            .flat_map(|node| LayoutBlame::inspect_containers(tree, node))
    }

    fn wake_diagnostics(&self, tree: &UiTree, monotonic_ns: u64) -> Option<WakeDiagnostics> {
        (self.tree == tree.id())
            .then(|| WakeDiagnostics::inspect(tree, self.surface, monotonic_ns))
            .flatten()
    }

    fn node_dependencies<'a>(
        &self,
        tree: &UiTree,
        store: &DataStore,
        mounts: impl Iterator<Item = &'a MountedBlueprint>,
    ) -> Option<NodeDependencyTrace> {
        self.check_owner(tree, store).ok()?;
        let node = self.selected_subject(tree)?;
        let mount = mounts
            .filter(|mount| self.is_subject_mount(tree, mount))
            .find(|mount| mount.is_live_node(node));
        NodeDependencyTrace::inspect(tree, store, node, mount)
    }

    fn observed(&self) -> Option<MutexGuard<'_, Observed>> {
        Some(
            self.sample
                .as_ref()?
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        )
    }

    fn check_owner(&self, tree: &UiTree, store: &DataStore) -> Result<(), DevToolsError> {
        if self.tree == tree.id() && self.store == store.id() {
            Ok(())
        } else {
            Err(DevToolsError::ForeignOwner)
        }
    }

    fn is_subject_mount(&self, tree: &UiTree, mount: &MountedBlueprint) -> bool {
        mount.tree_id() == self.tree && is_subject(tree, self.surface, mount.root())
    }

    fn selected_mount(&self, tree: &UiTree, mounts: &[&mut MountedBlueprint]) -> Option<NodeId> {
        let node = self.selected_subject(tree)?;
        mounts.iter().find_map(|mount| {
            ((mount.root() == node || mount.is_live_node(node))
                && self.is_subject_mount(tree, mount))
            .then_some(mount.root())
        })
    }

    fn select(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        mounts: &mut [&mut MountedBlueprint],
        node: Option<NodeId>,
    ) -> Result<(), DevToolsError> {
        if node.is_some_and(|id| !is_subject(tree, self.surface, id)) {
            return Err(DevToolsError::ForeignElement);
        }
        let occupant = node.and_then(|node| tree.occupant_id(node));
        let previous = self.selected_occupant();
        if previous != occupant {
            self.clear_preview(tree, store, mounts)?;
            self.inspect_selected_style(tree, store, mounts, node)?;
            if !self.picking {
                self.elements.select(previous, occupant);
            }
            if let Some(mut observed) = self.observed() {
                observed.selected = occupant;
            }
        }
        Ok(())
    }

    fn inspect_selected_style(
        &self,
        tree: &mut UiTree,
        store: &mut DataStore,
        mounts: &mut [&mut MountedBlueprint],
        next: Option<NodeId>,
    ) -> Result<(), DevToolsError> {
        let previous = self.selected_occupant().map(|id| id.node);
        let owner = tree.id();
        for mount in mounts.iter_mut().filter(|mount| mount.tree_id() == owner) {
            let selected = next.filter(|&node| mount.is_live_node(node));
            if selected.is_some() || previous.is_some_and(|node| mount.is_live_node(node)) {
                mount.inspect_style(tree, store, selected)?;
            }
        }
        Ok(())
    }

    fn set_picking(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        picking: bool,
    ) -> Result<(), DevToolsError> {
        if self.picking == picking {
            return Ok(());
        }
        self.redact_store_draft(tree, store);
        if picking {
            self.pause_store_draft(tree, store);
        } else {
            self.resume_store_draft(store);
        }
        self.picking = picking;
        self.update_input_trace(tree);
        if let Some(mut observed) = self.observed() {
            observed.paused = picking;
            if picking {
                observed.hierarchy_candidates.clear();
                observed.recent_invalidations.clear();
            } else {
                observed.hierarchy_revision = observed.hierarchy_revision.wrapping_add(1);
            }
        }
        tree.set_control_hidden(self.panel.mount.root(), picking);
        if picking {
            let _ = store.set(self.panel.ports.model(self.view), UiValue::Null);
            self.overlays.set_batches(std::iter::empty());
            self.panel.flush(tree, store)?;
        }
        Ok(())
    }

    fn sync_panel_view(&mut self, tree: &mut UiTree, store: &mut DataStore) {
        if let Some(view) = store
            .get(self.panel.ports.view)
            .and_then(UiValue::as_str)
            .and_then(DevToolsView::named)
        {
            self.set_view(tree, store, view);
        }
    }

    fn set_view(&mut self, tree: &mut UiTree, store: &mut DataStore, view: DevToolsView) {
        if self.view != view {
            self.view = view;
            self.update_input_trace(tree);
            if view != DevToolsView::Events {
                self.input_trace = InputTrace::default();
            }
            self.panel.set_view(tree, store, view);
        }
    }

    fn toggle_overlay(&mut self, name: &str) {
        let mut toggles = self.overlays.toggles;
        match name {
            "box-model" => toggles.box_model = !toggles.box_model,
            "clips" => toggles.clips = !toggles.clips,
            "dirty" => toggles.dirty = !toggles.dirty,
            "batches" => toggles.batches = !toggles.batches,
            _ => return,
        }
        self.overlays.set_toggles(toggles);
    }

    fn force_pseudo(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        mounts: &mut [&mut MountedBlueprint],
        mask: PseudoState,
    ) -> Result<(), DevToolsError> {
        if mask.is_empty() {
            return self.clear_preview(tree, store, mounts);
        }
        let owner = self
            .selected_subject(tree)
            .and_then(|id| tree.occupant_id(id))
            .ok_or(DevToolsError::ForeignElement)?;
        let node = owner.node;
        let mount = mounts
            .iter_mut()
            .find(|mount| mount.tree_id() == self.tree && mount.is_live_node(node))
            .ok_or(DevToolsError::MissingSubjectMount)?;
        if !mount.force_pseudo(tree, store, node, Some(mask))? {
            return Err(DevToolsError::MissingSubjectMount);
        }
        if let Some(mut observed) = self.observed() {
            observed.preview = Some(Preview {
                owner,
                mount: mount.root(),
                mask,
            });
        }
        Ok(())
    }

    fn preview(&self) -> Option<Preview> {
        self.observed()?.preview
    }

    fn preview_mask(&self, tree: &UiTree) -> PseudoState {
        self.preview()
            .filter(|preview| preview.owner.is_live_in(tree))
            .map_or(PseudoState::empty(), |preview| preview.mask)
    }

    fn refresh_preview(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        mounts: &mut [&mut MountedBlueprint],
    ) -> Result<(), DevToolsError> {
        if self
            .preview()
            .is_some_and(|preview| !preview.owner.is_live_in(tree))
        {
            self.clear_preview(tree, store, mounts)?;
        }
        Ok(())
    }

    fn clear_preview(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        mounts: &mut [&mut MountedBlueprint],
    ) -> Result<(), DevToolsError> {
        if let Some(preview) = self.preview()
            && preview.owner.is_live_in(tree)
        {
            let mount = mounts
                .iter_mut()
                .find(|mount| mount.tree_id() == self.tree && mount.root() == preview.mount)
                .ok_or(DevToolsError::MissingSubjectMount)?;
            if !mount.force_pseudo(tree, store, preview.owner.node, None)? {
                return Err(DevToolsError::MissingSubjectMount);
            }
        }
        if let Some(mut observed) = self.observed() {
            observed.preview = None;
        }
        Ok(())
    }

    fn last_invalidation(&self, node: NodeId) -> Option<Invalidation> {
        self.observed()?
            .recent_invalidations
            .iter()
            .rev()
            .find(|event| event.node == node)
            .copied()
    }

    fn live_invalidation(&self, tree: &UiTree, node: NodeId) -> Option<Invalidation> {
        self.last_invalidation(node)
            .filter(|event| event.occupant.is_live_in(tree))
    }

    fn project_elements(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        mounts: &[&mut MountedBlueprint],
    ) -> Result<UiValue, DevToolsError> {
        let query = store
            .public_value(self.panel.ports.element_query)
            .and_then(UiValue::as_str)
            .unwrap_or_default();
        let reset_scroll = if let Some(sample) = &self.sample {
            let mut observed = sample.lock().unwrap_or_else(PoisonError::into_inner);
            let candidates = std::mem::take(&mut observed.hierarchy_candidates);
            if candidates
                .into_iter()
                .any(|node| is_subject(tree, self.surface, node))
            {
                observed.hierarchy_revision = observed.hierarchy_revision.wrapping_add(1);
            }
            let selected = observed.selected.filter(|owner| owner.is_live_in(tree));
            self.elements.sync(
                tree,
                self.surface,
                selected,
                observed.hierarchy_revision,
                query,
                &observed.collapsed,
            )
        } else {
            false
        };
        self.rows
            .sync(tree, store, self.elements.rows(), reset_scroll)?;
        Ok(views::elements(
            self,
            tree,
            self.selected_mount(tree, mounts).is_some(),
        ))
    }
}

fn mount_skin(
    tree: &mut UiTree,
    store: &mut DataStore,
    parent: NodeId,
    skin: &DevToolsSkin,
) -> Result<(Panel, ElementRows), DevToolsError> {
    let mut panel = Panel::mount(tree, store, parent, skin)?;
    let viewport = panel.parts.element_viewport(tree)?;
    match ElementRows::mount(tree, store, viewport, panel.parts.element_rows, skin) {
        Ok(rows) => Ok((panel, rows)),
        Err(error) => {
            panel.unmount(tree, store);
            Err(error)
        }
    }
}

fn valid_rect(rect: Rect) -> bool {
    rect.width > 0.0
        && rect.height > 0.0
        && [rect.x, rect.y, rect.x + rect.width, rect.y + rect.height]
            .into_iter()
            .all(f32::is_finite)
}

#[cfg(test)]
mod tests {
    use super::*;
    use fret_core::{
        KeyStroke, NavDirection, NodeKind,
        input::PointerPhase,
        layout::{LayoutPass, ViewportMetrics},
        semantics::{SemanticsActions, SemanticsFlags, SemanticsNode, SemanticsNumeric},
    };
    use fret_data::parse_blueprint;

    const ACCESSIBLE_PANEL: &str = include_str!("../tests/fixtures/accessible_panel.fret");

    #[test]
    fn tabs_switch_the_live_session_for_keyboard_pointer_and_semantic_activation() {
        let source = ACCESSIBLE_PANEL.replace(
            "col as part elements {",
            r#"tabs(w: 1fr, h: 26dp, value <=> view) {
                row(w: 1fr, h: 26dp) as part strip {
                    frame &elements_tab(w: 40dp, h: 26dp, item_key: "elements") as part tab
                    frame &style_tab(w: 40dp, h: 26dp, item_key: "style") as part tab
                    frame &store_tab(w: 40dp, h: 26dp, item_key: "store") as part tab
                    frame &events_tab(w: 40dp, h: 26dp, item_key: "events") as part tab
                    frame &perf_tab(w: 40dp, h: 26dp, item_key: "perf") as part tab
                }
            }
            col as part elements {"#,
        );
        let module = parse_blueprint(&source)
            .unwrap()
            .compile(&[DevToolsParts::TAGS, fret_base::CONTROL_TAGS].concat())
            .unwrap();
        let skin = DevToolsSkin::new(module, "Panel", "Row", 20.0, 4);
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let surface = tree.spawn(NodeKind::Box, Default::default());
        let mut tools = DevTools::default();
        tools
            .open(&mut tree, &mut store, surface, surface, &skin)
            .unwrap();
        let tabs = DevToolsView::ALL
            .map(|view| tools.panel_node(&format!("{}_tab", view.name())).unwrap());
        let tab = |view| {
            tabs[DevToolsView::ALL
                .iter()
                .position(|&item| item == view)
                .unwrap()]
        };
        for frame in 1..=2 {
            tools.perf_tap().unwrap().record(FrameTiming {
                frame,
                stages: [(
                    TimingStage::Layout,
                    StageTiming {
                        cpu: Some(std::time::Duration::from_millis(frame)),
                        gpu: None,
                    },
                )]
                .into(),
            });
        }

        let dispatch = |tools: &mut DevTools, tree: &mut UiTree, store: &mut DataStore, event| {
            let snapshot = tools.capture_input(tree, &event).unwrap();
            let mut response = tree.dispatch(surface, event.clone(), Default::default());
            tools
                .route_input(tree, store, &event, snapshot, &mut response)
                .unwrap();
        };
        let assert_view = |tools: &mut DevTools,
                           tree: &mut UiTree,
                           store: &mut DataStore,
                           expected: DevToolsView| {
            for action in store.publish_frame(tree, []).unwrap().into_actions() {
                assert_eq!(
                    tools.handle_action(tree, store, &mut [], &action).unwrap(),
                    DevToolsAction::Handled
                );
            }
            tools.sync(tree, store, &mut []).unwrap();
            tree.layout(LayoutPass::new(ViewportMetrics::new([640.0, 360.0])));

            assert_eq!(tools.view(), Some(expected));
            let session = tools.session.as_ref().unwrap();
            assert_eq!(
                store
                    .get(session.panel.ports.view)
                    .and_then(UiValue::as_str),
                Some(expected.name())
            );
            for view in DevToolsView::ALL {
                let active = view == expected;
                assert_eq!(
                    tree.semantic_flags(tab(view))
                        .contains(SemanticsFlags::SELECTED),
                    active
                );
                assert_eq!(tree.is_available(session.panel.parts.pane(view)), active);
                let model = store.get(session.panel.ports.model(view)).unwrap();
                if active {
                    assert!(model.as_object().is_some(), "{view:?}: {model:?}");
                } else {
                    assert_eq!(model, &UiValue::Null);
                }
            }
            assert_eq!(
                session.events.routing_trace.is_some(),
                expected == DevToolsView::Events
            );
            let mut painter = Painter2D::new();
            assert_eq!(
                tools.paint_perf(tree, store, &mut painter),
                usize::from(expected == DevToolsView::Perf)
            );
        };

        assert_view(&mut tools, &mut tree, &mut store, DevToolsView::Elements);
        let elements = tab(DevToolsView::Elements);
        assert!(tree.set_focus_in(surface, elements));
        for (key, expected) in [
            (KeyCode::Arrow(NavDirection::Right), DevToolsView::Style),
            (KeyCode::Arrow(NavDirection::Right), DevToolsView::Store),
            (KeyCode::Arrow(NavDirection::Right), DevToolsView::Events),
            (KeyCode::End, DevToolsView::Perf),
        ] {
            dispatch(
                &mut tools,
                &mut tree,
                &mut store,
                InputEvent::KeyDown {
                    stroke: KeyStroke::logical(key, Default::default()),
                    repeat: false,
                },
            );
            assert_eq!(tree.focused(), Some(tab(expected)));
            assert_view(&mut tools, &mut tree, &mut store, expected);
        }

        let events = tab(DevToolsView::Events);
        let bounds = tree.visual_bounds(events).unwrap();
        let point = [
            bounds.x + bounds.width / 2.0,
            bounds.y + bounds.height / 2.0,
        ];
        for phase in [
            PointerPhase::Down(PointerButton::Primary),
            PointerPhase::Up(PointerButton::Primary),
        ] {
            dispatch(
                &mut tools,
                &mut tree,
                &mut store,
                phase.at(PointerId::Mouse, point),
            );
        }
        assert_view(&mut tools, &mut tree, &mut store, DevToolsView::Events);

        let perf = tab(DevToolsView::Perf);
        assert!(tree.semantic_action_allowed(surface, perf, SemanticsActions::ACTIVATE));
        let request = SemanticActionRequest {
            target: perf,
            action: SemanticsActions::ACTIVATE,
            semantics_id: tree.semantics_id(perf),
            numeric: None,
        };
        assert!(
            tools
                .route_semantic(&mut tree, &mut store, SeatId::PRIMARY, request)
                .unwrap()
        );
        assert_view(&mut tools, &mut tree, &mut store, DevToolsView::Perf);
    }

    #[test]
    fn numeric_details_churn_does_not_invalidate_the_inspected_hierarchy() {
        let source = ACCESSIBLE_PANEL.replace(
            r#"text(elements?.accessibility?.role ?? "")"#,
            r#"if elements?.accessibility?.numeric != null { frame &numeric }"#,
        );
        let module = parse_blueprint(&source)
            .unwrap()
            .compile(DevToolsParts::TAGS)
            .unwrap();
        let skin = DevToolsSkin::new(module, "Panel", "Row", 20.0, 4);
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let surface = tree.spawn(NodeKind::Box, Default::default());
        let plain = tree
            .spawn_child(surface, NodeKind::Box, Default::default())
            .unwrap();
        let slider = tree
            .spawn_child(surface, NodeKind::Box, Default::default())
            .unwrap();
        tree.node_mut(slider)
            .unwrap()
            .set_semantics(Some(SemanticsNode::default().with(|semantics| {
                semantics.numeric = Some(SemanticsNumeric {
                    value: 1.0,
                    min: 0.0,
                    max: 2.0,
                    step: 1.0,
                });
            })))
            .unwrap();
        let mut tools = DevTools::default();
        tools
            .open(&mut tree, &mut store, surface, surface, &skin)
            .unwrap();
        let revision = |tools: &DevTools| {
            tools
                .session
                .as_ref()
                .unwrap()
                .observed()
                .unwrap()
                .hierarchy_revision
        };
        tools.sync(&mut tree, &mut store, &mut []).unwrap();
        let baseline = revision(&tools);
        for (selected, numeric) in [(slider, true), (plain, false)] {
            tools
                .select(&mut tree, &mut store, &mut [], Some(selected))
                .unwrap();
            tools.sync(&mut tree, &mut store, &mut []).unwrap();
            assert_eq!(
                tools
                    .panel_node("numeric")
                    .is_some_and(|node| tree.is_available(node)),
                numeric
            );
            tools.sync(&mut tree, &mut store, &mut []).unwrap();
            assert_eq!(revision(&tools), baseline);
        }
        tree.spawn_child(surface, NodeKind::Box, Default::default())
            .unwrap();
        tools.sync(&mut tree, &mut store, &mut []).unwrap();
        assert_ne!(revision(&tools), baseline);
    }
}
