//! Native windows, shared renderer resources, and per-window input and presentation state.

mod clipboard;
mod commands;
#[cfg(feature = "backend-cpu")]
mod cpu;
#[cfg(feature = "devtools")]
mod devtools_skin;
mod driver;
mod environment;
mod files;
mod gpu;
mod input;
#[cfg(feature = "devtools")]
mod inspector;
mod key;
#[cfg(test)]
#[path = "../../tests/support/mount_delta.rs"]
mod mount_delta_tests;
#[cfg(test)]
#[path = "../../tests/support/native_backend.rs"]
mod native_backend_tests;
mod popup;
mod window;

pub use crate::HostBackend;
pub use clipboard::{ClipboardError, ClipboardImage, ClipboardService};
#[cfg(feature = "backend-cpu")]
pub use cpu::SharedCpuContext;
pub use environment::HostEnvironment;
pub use fret_base::UiSurfaceRuntime;
pub use fret_core::input::LockOwner;
#[cfg(feature = "vello")]
pub use gpu::VectorFrame;
pub use gpu::{DeviceErrorState, SharedGpuConfig, SharedGpuContext};
pub use key::{NativeKey, gamepad_button_key};
pub use popup::NativePopup;
pub use window::SurfaceCoordinates;
pub use winit::window::{Fullscreen, Icon, ResizeDirection, UserAttentionType, WindowLevel};

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use accesskit::TreeId;
use accesskit_winit::Event as AccessEvent;
use fret_base::{BaseRuntime, ControlEvent, ControlInput, ControlKind, DraftPhase};
use fret_core::behaviors::KeepLifecycle;
use fret_core::input::{DragKindId, DragPayload};
use fret_core::layout::{AvailableSpace, Size, ViewportMetrics};
use fret_core::paint::{PaintCache, PaintOverlay};
use fret_core::semantics::{SemanticActionRequest, SemanticsActions};
use fret_core::text::{ResolvedTextStyle, TextLayoutCache};
use fret_core::{
    ChangeSource, CursorIcon, CursorResolver, EventKind, InputEvent, InputResponse, NodeId,
    NodeKind, PointerId, SeatId, ShortcutPlatform, SurfaceOrigin, UiAction, UiCue, UiTree,
};
use fret_data::frame::{SurfaceFrame, SurfaceFrameInput, SurfaceFrameResult};
use fret_data::patch::{MountDelta, MountedBlueprint};
use fret_data::{BlueprintError, DataStore};
use fret_render::{Color, DrawList, UiSurface};
use fret_wgpu::FrameStats;
use thiserror::Error;
use winit::event_loop::{EventLoop, EventLoopProxy};
use winit::window::WindowId;

use self::driver::{Driver, MouseDrag, MouseMotionBatch};
use self::gpu::GpuOwnership;
#[cfg(feature = "devtools")]
use self::inspector::HostInspector;
use self::window::{NativeWindow, Windows, live_window};
use crate::a11y::{Accessibility, ActionResult};
use crate::dock::{
    ActiveDocumentPane, CloseDecision, ClosePlan, DockPlacement, DockRect, Dockspace, DropTarget,
    HostWindowId, MonitorBounds, PaneHit, PointerClearance, RetirementTicket, SavedWorkspaceLayout,
    SplitBranch, SurfaceId, SurfaceRole, WindowGeometry, WorkspaceLayout, WorkspaceLayoutError,
    accessors, records,
};

records! {
    #[derive(Debug, Clone)]
    #[non_exhaustive]
    pub struct HostConfig {
        pub title: String, pub width: u32, pub height: u32,
        pub position: Option<[i32; 2]>,
        /// Window clear in linear RGBA. Use `Color::TRANSPARENT` to clear to transparent.
        pub clear_color: Color,
        /// Minimum client size in native logical pixels.
        pub min_size: Option<[u32; 2]>,
        /// Maximum client size in native logical pixels.
        pub max_size: Option<[u32; 2]>,
        pub resizable: bool,
        pub decorations: bool,
        /// Requests a transparent native window with WGPU. Software windows are opaque.
        pub transparent: bool,
        /// Selects the renderer for all windows. Used when starting the session.
        pub backend: HostBackend,
        /// WGPU presentation mode. Unsupported explicit modes fall back to automatic vsync.
        pub present_mode: wgpu::PresentMode,
        /// `None` follows the system theme.
        pub theme: Option<winit::window::Theme>,
        /// Enables the F12 inspector shortcut with the `devtools` feature.
        pub visual_inspector: bool,
        pub ui_scale_policy: fret_core::UiScalePolicy,
        pub ui_scale_snap: fret_core::UiScaleSnap,
    }
}

impl HostConfig {
    pub fn new(title: impl Into<String>, width: u32, height: u32) -> Self {
        Self {
            title: title.into(),
            width: width.max(1),
            height: height.max(1),
            position: None,
            clear_color: Color::BLACK,
            min_size: None,
            max_size: None,
            resizable: true,
            decorations: true,
            transparent: false,
            backend: HostBackend::default(),
            present_mode: wgpu::PresentMode::AutoVsync,
            theme: None,
            visual_inspector: false,
            ui_scale_policy: Default::default(),
            ui_scale_snap: Default::default(),
        }
    }
}

records! {
    impl Default for HostConfig {
        fn default() -> Self { Self::new("Fret", 1280, 720) }
    }
}

records! {
    #[derive(Debug, Error)]
    #[non_exhaustive]
    pub enum HostError {
        #[error(transparent)]
        EventLoop(#[from] winit::error::EventLoopError),
        #[error(transparent)]
        Window(#[from] winit::error::OsError),
        #[error("GPU: {0}")]
        Gpu(String),
        #[error(transparent)]
        Render(#[from] fret_wgpu::RenderError),
        #[cfg(feature = "backend-cpu")]
        #[error(transparent)]
        Cpu(#[from] crate::CpuPresentError),
        #[cfg(feature = "backend-cpu")]
        #[error("GPU startup failed ({gpu}), and software fallback failed ({cpu})")]
        BackendStartup { gpu: String, #[source] cpu: Box<HostError> },
        #[error("the CPU backend requires the backend-cpu feature")]
        CpuBackendDisabled,
        #[error("a shared GPU requires the Auto or Wgpu backend")]
        CpuWithSharedGpu,
        #[error(transparent)]
        Blueprint(#[from] fret_data::BlueprintError),
        #[cfg(feature = "devtools")]
        #[error(transparent)]
        Inspector(#[from] fret_devtools::DevToolsError),
        #[cfg(feature = "vello")]
        #[error(transparent)]
        Vello(#[from] fret_wgpu::VelloLayerError),
        #[error("native popup positioning is unavailable for this owner and anchor")]
        PopupUnavailable,
        #[error("dock transaction was rejected")]
        Dock,
    }
}

/// Native dock hover geometry in destination-window logical coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NativeDockPreview {
    pub container: DockRect,
    pub pane: Option<PaneHit>,
    pub target: DropTarget,
    pub bounds: DockRect,
}

records! {
    /// Logical surface state survives a window move. GPU pass state belongs to the native window.
    #[derive(Debug)]
    pub struct HostedSurface {
        pub tree: UiTree, pub store: DataStore, pub controls: BaseRuntime, pub root: NodeId,
        pub frame_stats: FrameStats, paint_cache: PaintCache, list: DrawList,
        focused: Option<NodeId>, tree_id: TreeId,
        #[cfg(feature = "devtools")]
        inspector: HostInspector,
        active_touches: Vec<PointerId>,
        shortcut_epoch: Instant, native_dock_preview: Option<NativeDockPreview>,
    }
}

type SurfacePaintIdentity = (SurfaceId, fret_core::TreeId, NodeId);

impl HostedSurface {
    accessors! {
        pub fn new(mut tree: UiTree, store: DataStore, controls: BaseRuntime, root: NodeId) -> Self = {
            tree.set_default_shortcut_platform(ShortcutPlatform::from_os(std::env::consts::OS));
            Self {
                tree, store, controls, root,
                frame_stats: FrameStats::default(),
                paint_cache: PaintCache::new(),
                list: DrawList::with_capacity(256, 1024),
                focused: None, tree_id: TreeId(uuid::Uuid::new_v4()),
                #[cfg(feature = "devtools")]
                inspector: HostInspector::default(),
                active_touches: Vec::new(),
                shortcut_epoch: Instant::now(), native_dock_preview: None,
            }
        };
        /// Routes a native request through the published tree, host, and built-in controls.
        #[must_use]
        pub fn accessibility_action(&mut self, surface: SurfaceId, app: &mut impl HostApp,
            bridge: &Accessibility, request: accesskit::ActionRequest) -> bool = match bridge.action(&mut self.tree, request) {
            ActionResult::Ignored => false,
            ActionResult::Handled => true,
            ActionResult::Widget(request) => app.handle_semantic_action(surface, self, request)
                || self.run_semantic_action(request),
            _ => false,
        };
    }

    fn run_semantic_action(&mut self, mut request: SemanticActionRequest) -> bool {
        let target = request.target;
        let action = request.action;
        if request.semantics_id != self.tree.semantics_id(target)
            || !self.tree.semantic_action_allowed(self.root, target, action)
        {
            return false;
        }
        let part_owner = self.controls.part_owner(target);
        let control = part_owner
            .map(|owner| owner.control)
            .or_else(|| self.controls.control(target));
        let kind = control
            .and_then(|id| self.controls.state(id))
            .map(|state| state.spec().kind);
        if matches!(kind, Some(ControlKind::ScrollBar | ControlKind::ScrollArea))
            && matches!(
                action,
                SemanticsActions::INCREMENT | SemanticsActions::DECREMENT
            )
        {
            // The application may have changed the scroll position since the request was published.
            request.numeric = None;
        }
        let dispatch = |ui: &mut Self| {
            ui.controls
                .dispatch_semantic(
                    &mut ui.tree,
                    &mut ui.store,
                    ui.root,
                    SeatId::PRIMARY,
                    request,
                )
                .is_some()
        };
        match action {
            SemanticsActions::ACTIVATE
                if part_owner.is_some_and(|owner| {
                    matches!(owner.part.0, "trigger" | "option" | "close")
                        && self.controls.collection(owner.control).is_some()
                }) =>
            {
                dispatch(self)
            }
            SemanticsActions::ACTIVATE => {
                let triggered = self.tree.activate_semantic(self.root, target);
                dispatch(self) || triggered
            }
            SemanticsActions::EXPAND | SemanticsActions::COLLAPSE => {
                let event = if action == SemanticsActions::EXPAND {
                    EventKind::Expand
                } else {
                    EventKind::Collapse
                };
                self.tree
                    .trigger(target, &event, ChangeSource::Programmatic)
                    || dispatch(self)
            }
            _ if control.is_none() => request.numeric.is_some_and(|value| {
                self.tree.edit_semantic_value(
                    self.root,
                    target,
                    action,
                    fret_core::UiValue::F64(value),
                )
            }),
            _ => dispatch(self),
        }
    }

    /// Returns the origin stored in actions issued by this logical surface.
    pub fn surface_origin(&self) -> SurfaceOrigin {
        self.tree.surface_origin(self.root)
    }

    /// Returns the current native drop preview for painting over this surface.
    pub fn native_dock_preview(&self) -> Option<NativeDockPreview> {
        self.native_dock_preview
    }

    fn advance_shortcut_clock(&mut self, now: Instant) -> bool {
        self.tree
            .advance_keymap_clock(now.saturating_duration_since(self.shortcut_epoch))
    }

    fn shortcut_deadline(&self) -> Option<Instant> {
        self.shortcut_epoch
            .checked_add(self.tree.key_chord_deadline()?)
    }

    /// Resolves layout with caller-provided fonts and the default intrinsic sizes.
    pub fn layout(&mut self, surface: UiSurface, text: &mut TextLayoutCache) {
        let input = frame_input(self.root, surface, 0.0);
        input.layout(&mut self.tree, text);
        self.controls.sync_layout(&mut self.tree);
        if self.input_layout_pending(input, text) {
            input.layout(&mut self.tree, text);
        }
    }

    /// Resolves layout with the application's intrinsic measurement hook.
    pub fn layout_with_app(
        &mut self,
        surface: SurfaceId,
        input: SurfaceFrameInput,
        text: &mut TextLayoutCache,
        app: &mut impl HostApp,
    ) {
        self.solve_layout_with_app(surface, input, text, app);
        self.controls.sync_layout(&mut self.tree);
        if self.input_layout_pending(input, text) {
            self.solve_layout_with_app(surface, input, text, app);
        }
    }

    fn solve_layout_with_app(
        &mut self,
        surface: SurfaceId,
        mut input: SurfaceFrameInput,
        text: &mut TextLayoutCache,
        app: &mut impl HostApp,
    ) {
        input.root = self.root;
        input.layout_with_measure(&mut self.tree, text, app_measure(app, surface));
    }

    pub fn draw_list(&self) -> &DrawList {
        &self.list
    }

    fn paint_identity(&self, surface: SurfaceId) -> SurfacePaintIdentity {
        (surface, self.tree.id(), self.root)
    }

    /// Resolves mounts and shares their drained deltas with built-in and external controllers.
    ///
    /// Enable [`fret_data::patch::MountOptions::track_changes`] to record changes.
    /// The runtime retires mounts whose roots have already been removed.
    /// Explicitly unmounting a blueprint returns its final delta from [`MountedBlueprint::unmount`].
    /// Dispatch that delta to the external controllers at the point of unmount.
    pub fn flush_with_mount_deltas<'mount>(
        &mut self,
        text: &mut TextLayoutCache,
        mounts: impl IntoIterator<Item = &'mount mut MountedBlueprint>,
        receive: impl FnMut(&mut UiTree, &DataStore, &MountedBlueprint, &MountDelta),
    ) -> Result<(), HostError> {
        self.control_frame(text)
            .flush_with_mount_deltas(mounts, receive)?;
        Ok(())
    }

    /// Runs the same retained frame step as the window driver.
    pub fn step<'mount>(
        &mut self,
        mut input: SurfaceFrameInput,
        text: &mut TextLayoutCache,
        mounts: impl IntoIterator<Item = &'mount mut MountedBlueprint>,
    ) -> Result<SurfaceFrameResult, HostError> {
        input.root = self.root;
        Ok(self.control_frame(text).step(input, mounts)?)
    }

    /// Runs the embedded frame with Base controls and application overlays in paint order.
    pub fn step_with_overlay<'mount>(
        &mut self,
        mut input: SurfaceFrameInput,
        text: &mut TextLayoutCache,
        mounts: impl IntoIterator<Item = &'mount mut MountedBlueprint>,
        overlay: &mut dyn PaintOverlay,
    ) -> Result<SurfaceFrameResult, HostError> {
        input.root = self.root;
        Ok(self
            .control_frame(text)
            .step_with_overlay(input, mounts, overlay)?)
    }

    /// Dispatches mount deltas before layout and paint in an embedded frame.
    pub fn step_with_mount_deltas<'mount>(
        &mut self,
        mut input: SurfaceFrameInput,
        text: &mut TextLayoutCache,
        mounts: impl IntoIterator<Item = &'mount mut MountedBlueprint>,
        receive: impl FnMut(&mut UiTree, &DataStore, &MountedBlueprint, &MountDelta),
    ) -> Result<SurfaceFrameResult, HostError> {
        input.root = self.root;
        Ok(self
            .control_frame(text)
            .step_with_mount_deltas(input, mounts, receive)?)
    }

    /// Dispatches mount deltas before layout and paints the application overlay in retained order.
    pub fn step_with_overlay_and_mount_deltas<'mount>(
        &mut self,
        mut input: SurfaceFrameInput,
        text: &mut TextLayoutCache,
        mounts: impl IntoIterator<Item = &'mount mut MountedBlueprint>,
        overlay: &mut dyn PaintOverlay,
        receive: impl FnMut(&mut UiTree, &DataStore, &MountedBlueprint, &MountDelta),
    ) -> Result<SurfaceFrameResult, HostError> {
        input.root = self.root;
        Ok(self
            .control_frame(text)
            .step_with_overlay_and_mount_deltas(input, mounts, overlay, receive)?)
    }

    /// Resolves the application's mounts, advances time, and extracts paint with its measurements.
    pub fn step_with_app(
        &mut self,
        surface: SurfaceId,
        mut input: SurfaceFrameInput,
        text: &mut TextLayoutCache,
        app: &mut impl HostApp,
    ) -> Result<SurfaceFrameResult, HostError> {
        input.root = self.root;
        input.publish_metrics(&self.tree, &mut self.store);
        #[cfg(feature = "devtools")]
        let inspector = &mut self.inspector;
        #[cfg(feature = "devtools")]
        let started = inspector.is_open().then(Instant::now);
        let mut runtime = UiSurfaceRuntime::new(
            SurfaceFrame {
                tree: &mut self.tree,
                store: &mut self.store,
                text,
                paint_cache: &mut self.paint_cache,
                draw_list: &mut self.list,
            },
            &mut self.controls,
        );
        runtime.advance(
            std::time::Duration::try_from_secs_f32(input.delta_seconds).unwrap_or_default(),
        );
        app.flush_surface_mounts(surface, &mut runtime)?;
        let layout = |app: &mut &mut _,
                      input: SurfaceFrameInput,
                      tree: &mut UiTree,
                      text: &mut TextLayoutCache| {
            input.layout_with_measure(tree, text, app_measure(*app, surface));
        };
        #[cfg(feature = "devtools")]
        if let Some(started) = started
            && !inspector.detach_if_foreign(runtime.frame.tree, runtime.frame.store)
        {
            inspector.present(runtime.frame.tree, self.root)?;
            let layout_start = Instant::now();
            layout(
                &mut &mut *app,
                input,
                runtime.frame.tree,
                runtime.frame.text,
            );
            inspector.sync(
                &mut runtime.frame,
                self.root,
                &mut app.frame_mounts(surface).collect::<Vec<_>>(),
                layout_start.duration_since(started),
                layout_start,
            )?;
            let mut overlay = devtools_skin::DiagnosticOverlay {
                root: self.root,
                marks: &inspector.marks,
                app: None,
            };
            return Ok(runtime.finish_with_context(input, app, layout, |app| {
                overlay.app = app.paint_overlay(surface);
                Some(&mut overlay)
            }));
        }
        Ok(runtime.finish_with_context(input, app, layout, |app| app.paint_overlay(surface)))
    }

    fn cursor_with_app(&self, surface: SurfaceId, app: &impl HostApp) -> CursorIcon {
        self.tree
            .cursor_icon_with(PointerId::Mouse, app.cursor_resolver(surface))
    }

    fn flush_mounts_with_app(
        &mut self,
        surface: SurfaceId,
        text: &mut TextLayoutCache,
        app: &mut impl HostApp,
    ) -> Result<(), HostError> {
        Ok(app.flush_surface_mounts(surface, &mut self.control_frame(text))?)
    }

    fn control_frame<'a>(&'a mut self, text: &'a mut TextLayoutCache) -> UiSurfaceRuntime<'a> {
        UiSurfaceRuntime::new(
            SurfaceFrame {
                tree: &mut self.tree,
                store: &mut self.store,
                text,
                paint_cache: &mut self.paint_cache,
                draw_list: &mut self.list,
            },
            &mut self.controls,
        )
    }

    fn suspend(&mut self) {
        self.focused = self.tree.focused().or(self.focused);
        let focused: Vec<_> = self.tree.focused_seats().collect();
        for (seat, target) in focused {
            if self
                .controls
                .part_owner(target)
                .and_then(|owner| self.controls.state(owner.control))
                .is_some_and(|state| state.draft_phase() == Some(DraftPhase::Editing))
            {
                let _ = self.controls.handle(
                    &mut self.tree,
                    &mut self.store,
                    self.root,
                    ControlInput {
                        target,
                        seat,
                        source: ChangeSource::Programmatic,
                        event: ControlEvent::Cancel,
                    },
                );
            }
        }
        self.tree.suspend_input(self.root);
        self.active_touches.clear();
        self.retire_control_gesture(InputEvent::WindowFocus(false));
        self.tree.set_focus(None);
    }

    fn suspend_for_transfer(&mut self) {
        self.tree.suspend_input_for_window_transfer(self.root);
        // Core has released capture. Retire pointer transactions while preserving the focused editor.
        self.retire_control_gesture(InputEvent::PointerCancel {
            id: PointerId::Mouse,
        });
        let mut touches = std::mem::take(&mut self.active_touches);
        for id in touches.drain(..) {
            self.retire_control_gesture(InputEvent::PointerCancel { id });
        }
        self.active_touches = touches;
        self.tree_id = TreeId(uuid::Uuid::new_v4());
    }

    fn retire_control_gesture(&mut self, event: InputEvent) {
        let before = self.controls.capture_input(&self.tree, &event);
        self.controls.route_input(
            &mut self.tree,
            &mut self.store,
            self.root,
            &event,
            before,
            &mut InputResponse::default(),
        );
    }

    accessors! {
        /// Makes a node a grip for docking this surface when it is in a floating window.
        pub fn set_dock_drag_handle(&mut self, node: NodeId, surface: SurfaceId) -> () =
            self.tree.set_drag_source(node, Some(DragPayload::new(DragKindId::DOCK, surface.0)));
    }
}

fn native_fonts() -> TextLayoutCache {
    #[cfg(feature = "bundled-fonts")]
    {
        TextLayoutCache::with_bundled_fonts()
    }
    #[cfg(all(
        not(feature = "bundled-fonts"),
        feature = "system-fonts",
        not(target_arch = "wasm32")
    ))]
    {
        TextLayoutCache::with_system_fonts()
    }
    #[cfg(not(any(
        feature = "bundled-fonts",
        all(feature = "system-fonts", not(target_arch = "wasm32"))
    )))]
    {
        TextLayoutCache::new()
    }
}

fn frame_input(root: NodeId, surface: UiSurface, dt: f32) -> SurfaceFrameInput {
    SurfaceFrameInput::new(
        root,
        ViewportMetrics::new(surface.logical_size().into()),
        surface.scale_factor(),
        dt,
    )
    .for_surface(surface)
}

fn app_measure(
    app: &mut impl HostApp,
    surface: SurfaceId,
) -> impl FnMut(
    NodeId,
    &NodeKind,
    ResolvedTextStyle<'_>,
    Size<Option<f32>>,
    Size<AvailableSpace>,
) -> Size<f32> {
    move |node, kind, style, known, available| {
        app.measure(surface, node, kind, style, known, available)
    }
}

records! {
    #[derive(Debug)]
    #[non_exhaustive]
    pub enum HostCommand {
        TearOut { surface: SurfaceId, config: HostConfig },
        Dock { surface: SurfaceId, window: HostWindowId, placement: DockPlacement },
        /// Resizes a committed split. An empty path addresses the window's root split.
        SetSplitRatio { window: HostWindowId, path: Vec<SplitBranch>, ratio: f32 },
        CloseTab(SurfaceId),
        Show(SurfaceId),
        OpenPopup(NativePopup),
        ClosePopup(SurfaceId),
        Zoom { window: HostWindowId, factor: f64 },
        /// Delivers the committed workspace to [`HostApp::workspace_snapshot`].
        SnapshotWorkspace,
        Redraw(SurfaceId),
        /// Flushes mounted bindings and native semantics for the presenting window.
        FlushSemantics(SurfaceId),
        #[cfg(feature = "vello")]
        RemoveVelloLayer(fret_render::TextureId),
        SetPointerLock { window: HostWindowId, owner: LockOwner },
        /// Sets the native title. Titles containing NUL bytes are reported to [`HostApp::on_error`].
        SetTitle { window: HostWindowId, title: String },
        SetIcon { window: HostWindowId, icon: Option<Icon> },
        SetMaximized { window: HostWindowId, maximized: bool },
        SetMinimized { window: HostWindowId, minimized: bool },
        SetFullscreen { window: HostWindowId, fullscreen: Option<Fullscreen> },
        /// Issue from the mouse press on a custom title bar.
        DragWindow { window: HostWindowId },
        /// Issue from the mouse press on a custom resize handle.
        DragResizeWindow { window: HostWindowId, direction: ResizeDirection },
        SetWindowLevel { window: HostWindowId, level: WindowLevel },
        RequestUserAttention { window: HostWindowId, request: Option<UserAttentionType> },
        /// Updates the native document-edited indicator on macOS.
        SetDocumentEdited { window: HostWindowId, edited: bool },
        Exit,
    }
    #[derive(Debug)]
    #[non_exhaustive]
    pub enum HostEvent {
        Accessibility(AccessEvent),
        GpuError { device: Arc<DeviceErrorState>, error: Arc<str>, lost: bool },
        Commands(Vec<HostCommand>),
        GpuDrained(RetirementTicket), ResolveClose { plan: ClosePlan, decision: CloseDecision },
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum RedrawPolicy {
    #[default]
    OnDemand,
    Continuous,
}

/// Schedules this surface and any other surfaces affected by the same application update.
#[derive(Debug, Default)]
pub struct FrameRequests {
    pub redraw: RedrawPolicy,
    pub siblings: Vec<SurfaceId>,
}

/// Distinguishes closing one native window from leaving the entire session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseReason {
    Window,
    SessionExit,
}

impl From<AccessEvent> for HostEvent {
    accessors! { fn from(event: AccessEvent) -> Self = Self::Accessibility(event); }
}

pub trait HostApp {
    /// Mounts for the default surface flush and DevTools.
    fn frame_mounts(&mut self, _id: SurfaceId) -> impl Iterator<Item = &mut MountedBlueprint> {
        std::iter::empty()
    }

    /// Resolves mounts before input layout, presentation, or accessibility publication.
    ///
    /// Override this to call [`UiSurfaceRuntime::flush_with_mount_deltas`] for external kit
    /// controllers. See [`HostedSurface::flush_with_mount_deltas`] for tracking and unmount
    /// behavior. Expose the same mounts through [`Self::frame_mounts`] for DevTools.
    fn flush_surface_mounts(
        &mut self,
        id: SurfaceId,
        runtime: &mut UiSurfaceRuntime<'_>,
    ) -> Result<(), BlueprintError> {
        runtime.flush(self.frame_mounts(id))
    }

    /// Runs before the session destroys a surface, while its tree and store are still available.
    /// Application-owned mounts can unmount here and dispatch their final deltas.
    fn on_surface_destroyed(&mut self, _id: SurfaceId, _ui: &mut HostedSurface) {}

    /// Borrows a painter for overlays drawn after a widget's children in this surface.
    /// Invalidate paint or request an animation frame when application-owned overlay state changes.
    fn paint_overlay(&mut self, _id: SurfaceId) -> Option<&mut dyn PaintOverlay> {
        None
    }

    /// Borrows a resolver for coordinate-dependent widget cursors on this surface.
    fn cursor_resolver(&self, _id: SurfaceId) -> Option<&CursorResolver<'_>> {
        None
    }

    /// Returns the intrinsic content size of a non-text leaf in logical pixels.
    ///
    /// Taffy may probe with different constraints. Use a definite `available.width` to measure
    /// height at the content width. Mark the node with [`fret_core::DirtyFlags::LAYOUT`] when
    /// application-owned measurement inputs change. The default returns zero.
    fn measure(
        &mut self,
        _surface: SurfaceId,
        _node: NodeId,
        _kind: &NodeKind,
        _style: ResolvedTextStyle<'_>,
        _known: Size<Option<f32>>,
        _available: Size<AvailableSpace>,
    ) -> Size<f32> {
        Size::ZERO
    }

    accessors! {
        fn ready(&mut self, _proxy: EventLoopProxy<HostEvent>) -> () = ();
        /// Supplies the engine's replacement GPU after a shared device is lost, including at startup.
        /// Called on the native event loop. The replacement must support every live window.
        /// Install the engine's callbacks with a fresh observer before returning the replacement.
        /// Return `None` if the device is unavailable. The host retries with a bounded backoff.
        fn recover_shared_gpu(&mut self, _lost: &DeviceErrorState) -> Option<SharedGpuConfig> = None;
        /// Rebuilds application-owned device resources before the next frame on the replacement GPU.
        fn on_gpu_recovered(&mut self, _gpu: &mut SharedGpuContext) -> () = ();
        /// Returns true to consume an event before the surface handles it.
        fn intercept_input(&mut self, _id: SurfaceId, _ui: &mut HostedSurface, _event: &InputEvent) -> bool = false;
        /// Claims a validated accessibility request before the built-in widget controller.
        /// For a relative numeric action, the proposed value uses current surface state.
        fn handle_semantic_action(&mut self, _id: SurfaceId, _ui: &mut HostedSurface, _request: SemanticActionRequest) -> bool = false;
        /// Prepares application resources before a WGPU frame.
        fn before_frame(
            &mut self, _id: SurfaceId, _ui: &mut HostedSurface, _gpu: &mut SharedGpuContext,
            _encoder: &mut wgpu::CommandEncoder, _input: SurfaceFrameInput, _text: &mut TextLayoutCache,
        ) -> FrameRequests = FrameRequests::default();
        #[cfg(feature = "backend-cpu")]
        /// Prepares application resources and requests redraws before a software frame.
        fn before_cpu_frame(
            &mut self, _id: SurfaceId, _ui: &mut HostedSurface, _cpu: &mut SharedCpuContext,
            _input: SurfaceFrameInput, _text: &mut TextLayoutCache,
        ) -> FrameRequests = FrameRequests::default();
        /// Supplies platform preferences that are managed by the embedding application.
        fn environment(&mut self, _id: SurfaceId, _preferences: &mut HostEnvironment) -> () = ();
        #[cfg(feature = "vello")]
        /// Encode vector layers into the same submission as the UI pass.
        fn vector_frame(&mut self, _id: SurfaceId, _ui: &mut HostedSurface, _frame: VectorFrame<'_, '_>)
            -> Result<(), HostError> = Ok(());
        /// Runs after input routing with access to the clipboard shared by the session's windows.
        /// Controllers can inspect the event and claim its target or capture.
        fn on_actions(
            &mut self, _id: SurfaceId, _ui: &mut HostedSurface,
            _event: Option<&InputEvent>, _response: &mut InputResponse, _clipboard: &mut ClipboardService,
            _text: &mut TextLayoutCache,
        ) -> Vec<HostCommand> = Vec::new();
        /// Receives queued actions with the logical dock ID and their original tree and root.
        fn unhandled_action(&mut self, _id: SurfaceId, _action: UiAction) -> () = ();
        /// Approves a sandboxed event action before the complete handler is published.
        fn confirm_authored_action(&mut self, _id: SurfaceId, _event: &fret_core::AuthoredEvent,
            _action: fret_core::ActionId, _prompt: &str) -> bool = false;
        /// Decides a modal dismissal before it changes focus, drafts, or the layer stack.
        fn accept_dismiss_attempt(&mut self, _id: SurfaceId, _ui: &HostedSurface, _attempt: fret_core::behaviors::DismissAttempt) -> bool = true;
        fn on_cues(&mut self, _id: SurfaceId, _cues: &[UiCue]) -> () = ();
        /// Optionally collects a snapshot of renderer batch boundaries for this frame.
        fn wants_batch_trace(&self, _id: SurfaceId) -> bool = false;
        fn batch_trace(&mut self, _id: SurfaceId, _trace: &mut dyn Iterator<Item = fret_wgpu::BatchBreak>) -> () = ();
        /// Receives a successfully presented WGPU frame.
        fn presented(&mut self, _surface: SurfaceId, _window: HostWindowId, _stats: FrameStats)
            -> Vec<HostCommand> = Vec::new();
        #[cfg(feature = "backend-cpu")]
        /// Receives a successfully presented software frame and its capability counters.
        fn cpu_presented(&mut self, _surface: SurfaceId, _window: HostWindowId, _stats: fret_cpu::CpuFrameStats)
            -> Vec<HostCommand> = Vec::new();
        fn on_close(&mut self, _plan: &ClosePlan, _reason: CloseReason) -> CloseDecision = CloseDecision::Allow;
        /// Receives the committed ordered layout after docking or resizing a split.
        fn dock_layout(&mut self, _window: HostWindowId, _layout: &WorkspaceLayout) -> () = ();
        /// Classifies application surfaces when they first enter or are restored into the workspace.
        fn surface_role(&self, _surface: SurfaceId) -> SurfaceRole = SurfaceRole::Document;
        /// Supplies the committed document fallback for command contexts, including detached tools.
        fn active_document_context(&mut self, _document: Option<ActiveDocumentPane>) -> () = ();
        /// Supplies a stable key for a persistent panel when capturing the workspace.
        fn workspace_panel_key(&self, _surface: SurfaceId) -> Option<&str> = None;
        /// Receives the snapshot requested by [`HostCommand::SnapshotWorkspace`].
        fn workspace_snapshot(&mut self, _layout: SavedWorkspaceLayout) -> () = ();
        fn restore_tab(&mut self, _id: SurfaceId) -> Option<HostedSurface> = None;
        fn pointer_clearance(&mut self, _id: SurfaceId, _ui: &HostedSurface, _point: [f32; 2])
            -> PointerClearance = PointerClearance::Unobstructed;
        fn on_error(&mut self, _window: HostWindowId, error: &str) -> () = eprintln!("Fret: {error}");
    }
}

records! {
    pub struct HostSession {
        config: HostConfig, surfaces: Surfaces, windows: Windows, native: HashMap<WindowId, HostWindowId>,
        text: TextLayoutCache,
        dock: Dockspace, drag: MouseDrag, mouse_motion: MouseMotionBatch,
        restored_windows: Vec<(HostWindowId, WindowGeometry)>,
        clipboard: ClipboardService,
        #[cfg(target_os = "linux")]
        x11: files::X11,
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        cursor_window: Option<HostWindowId>,
        instance: Option<wgpu::Instance>, gpu: Option<SharedGpuContext>, gpu_ownership: GpuOwnership,
        #[cfg(feature = "backend-cpu")]
        cpu: Option<SharedCpuContext>,
        recovery_observer: Option<Arc<DeviceErrorState>>,
        #[cfg(feature = "vello")]
        vectors: Option<fret_wgpu::VelloLayerRenderer>,
        proxy: Option<EventLoopProxy<HostEvent>>, next_window: u64, fatal: Option<HostError>,
        shutdown_deadline: Option<std::time::Instant>, exiting: bool,
        deferred_close: HashMap<HostWindowId, ClosePlan>, exit_pending: Option<HashMap<HostWindowId, (ClosePlan, CloseDecision)>>,
    }
}

impl std::fmt::Debug for HostSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostSession")
            .field("surfaces", &self.surfaces.keys())
            .field("windows", &self.windows.keys())
            .finish_non_exhaustive()
    }
}

type Surfaces = HashMap<SurfaceId, (HostedSurface, KeepLifecycle)>;

accessors! {
    fn restore_surface(app: &mut impl HostApp, surfaces: &mut Surfaces, id: SurfaceId) -> bool = {
        use std::collections::hash_map::Entry;
        match surfaces.entry(id) {
            Entry::Occupied(_) => true,
            Entry::Vacant(entry) => app.restore_tab(id).map(|ui| entry.insert((ui, KeepLifecycle::Destroy))).is_some(),
        }
    };
}

impl HostSession {
    /// Returns the most recently active committed document, excluding utility surfaces.
    pub fn active_document_context(&self) -> Option<ActiveDocumentPane> {
        self.dock.active_document_context()
    }

    /// Accesses the shared clipboard before handing the session to the native event loop.
    pub fn clipboard(&mut self) -> &mut ClipboardService {
        &mut self.clipboard
    }

    /// Registers fonts and configures shaping for every surface in this session.
    pub fn text_cache_mut(&mut self) -> &mut TextLayoutCache {
        &mut self.text
    }

    /// Restores a workspace before [`Self::run`]. Install its surfaces with [`Self::add_tab`]
    /// first. The primary surface passed to [`Self::new`] uses [`SurfaceId::ROOT`].
    /// Keys resolving to unavailable surfaces are treated as missing panels.
    /// If no monitor bounds are supplied, native startup still clamps to the live work areas.
    pub fn restore_workspace(
        &mut self,
        saved: &SavedWorkspaceLayout,
        mut panel_id: impl FnMut(&str) -> Option<SurfaceId>,
        monitors: &[MonitorBounds],
    ) -> Result<(), WorkspaceLayoutError> {
        let surfaces = &self.surfaces;
        self.restored_windows = self.dock.restore(
            saved,
            |key| panel_id(key).filter(|id| surfaces.contains_key(id)),
            monitors,
        )?;
        if let Some((last, _)) = self.restored_windows.last() {
            self.next_window = last.0 + 1;
        }
        Ok(())
    }

    /// Captures the committed workspace, using startup geometry before native windows open.
    /// During [`Self::run`], request a snapshot through [`HostCommand::SnapshotWorkspace`].
    pub fn snapshot_workspace<'key>(
        &self,
        panel_key: impl FnMut(SurfaceId) -> Option<&'key str>,
    ) -> SavedWorkspaceLayout {
        self.dock.snapshot(panel_key, |id| {
            self.windows.get(&id).map_or_else(
                || {
                    self.restored_windows
                        .iter()
                        .find(|(window, _)| *window == id)
                        .expect("placement for a restored window")
                        .1
                },
                NativeWindow::workspace_geometry,
            )
        })
    }

    accessors! {
        pub fn new(config: HostConfig, primary: HostedSurface) -> Self =
            Self::with_ownership(config, primary, GpuOwnership::Owned(Default::default()));
        /// Starts the window host on an application-owned GPU. Recovery takes its replacement from
        /// [`HostApp::recover_shared_gpu`] and requires the original device features and limits.
        pub fn with_gpu(config: HostConfig, primary: HostedSurface, gpu: SharedGpuConfig) -> Result<Self, HostError> = {
            if config.backend == HostBackend::Cpu {
                return Err(HostError::CpuWithSharedGpu);
            }
            Ok(Self::with_ownership(config, primary, GpuOwnership::external(gpu)?))
        };
        fn with_ownership(config: HostConfig, primary: HostedSurface, gpu_ownership: GpuOwnership) -> Self = {
            let instance = (config.backend != HostBackend::Cpu).then(|| gpu_ownership.initial_instance());
            Self::with_instance(config, primary, gpu_ownership, instance)
        };
        fn with_instance(config: HostConfig, primary: HostedSurface, gpu_ownership: GpuOwnership,
            instance: Option<wgpu::Instance>,
        ) -> Self = Self {
            config, surfaces: HashMap::from([(SurfaceId::ROOT, (primary, KeepLifecycle::Keep))]),
            text: native_fonts(),
            windows: HashMap::new(), native: HashMap::new(), dock: Dockspace::default(),
            drag: MouseDrag::default(), mouse_motion: MouseMotionBatch::default(), restored_windows: Vec::new(),
            clipboard: ClipboardService::default(),
            #[cfg(target_os = "linux")]
            x11: files::X11::default(),
            #[cfg(not(any(target_os = "macos", target_os = "windows")))]
            cursor_window: None,
            instance, gpu_ownership, gpu: None, proxy: None,
            #[cfg(feature = "backend-cpu")]
            cpu: None,
            recovery_observer: None,
            #[cfg(feature = "vello")]
            vectors: None,
            next_window: 2, fatal: None, shutdown_deadline: None, exiting: false,
            deferred_close: HashMap::new(), exit_pending: None,
        };
        fn active_mut(&mut self, id: HostWindowId) -> Option<(&mut NativeWindow, SurfaceId, &mut HostedSurface, &mut TextLayoutCache)> = {
            let window = live_window(&mut self.windows, id)?;
            let (surface, ui) = window.active_surface(&mut self.surfaces)?;
            Some((window, surface, ui, &mut self.text))
        };
        #[must_use]
        pub fn add_tab(&mut self, id: SurfaceId, ui: HostedSurface, lifecycle: KeepLifecycle) -> bool = {
            use std::collections::hash_map::Entry;
            let Entry::Vacant(entry) = self.surfaces.entry(id) else { return false; };
            entry.insert((ui, lifecycle));
            true
        };
    }

    pub fn run(mut self, mut app: impl HostApp + 'static) -> Result<(), HostError> {
        if self.config.backend == HostBackend::Cpu && !cfg!(feature = "backend-cpu") {
            return Err(HostError::CpuBackendDisabled);
        }
        let events = EventLoop::<HostEvent>::with_user_event().build()?;
        let proxy = events.create_proxy();
        self.proxy = Some(proxy.clone());
        #[cfg(target_os = "linux")]
        self.x11.connect();
        app.ready(proxy);
        let mut handler = Driver {
            session: self,
            app,
            check_popup_lifetimes: false,
            gpu_recovery: Default::default(),
        };
        events.run_app(&mut handler)?;
        handler.session.fatal.map_or(Ok(()), Err)
    }
}
