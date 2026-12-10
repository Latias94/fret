//! Native windows, shared renderer resources, and per-window input and presentation state.

mod clipboard;
mod commands;
#[cfg(feature = "backend-cpu")]
mod cpu;
#[cfg(feature = "devtools")]
mod devtools_skin;
mod docking;
mod driver;
mod environment;
mod files;
mod fonts;
pub use fonts::FontPolicy;
#[cfg(feature = "backend-wgpu")]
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
pub use clipboard::{ClipboardError, ClipboardImage, ClipboardPayload, ClipboardService};
#[cfg(feature = "backend-cpu")]
pub use cpu::SharedCpuContext;
pub use environment::HostEnvironment;
pub use fret_base::UiSurfaceRuntime;
pub use fret_core::input::LockOwner;
#[cfg(feature = "vello")]
pub use gpu::VectorFrame;
#[cfg(feature = "backend-wgpu")]
pub use gpu::{DeviceErrorState, SharedGpuConfig, SharedGpuContext};
pub use key::{NativeKey, gamepad_button_key};
pub use popup::NativePopup;
pub use window::{ContinuousGrab, ContinuousGrabMode, CursorGrab, SurfaceCoordinates};
pub use winit::icon::Icon;
pub use winit::monitor::Fullscreen;
pub use winit::window::{ResizeDirection, UserAttentionType, WindowLevel};

use std::collections::HashMap;
#[cfg(feature = "backend-wgpu")]
use std::sync::Arc;
use std::sync::mpsc;
use std::time::Instant;

use accesskit::TreeId;
use accesskit_xplat::WindowEvent as AccessEvent;
use fret_base::{BaseRuntime, ControlEvent, ControlInput, ControlKind, DraftPhase};
use fret_core::behaviors::KeepLifecycle;
use fret_core::layout::{AvailableSpace, Size, ViewportMetrics};
use fret_core::paint::{PaintCache, PaintOverlay};
use fret_core::semantics::{SemanticActionRequest, SemanticsActions};
use fret_core::text::{ResolvedTextStyle, TextLayoutCache};
use fret_core::{
    ChangeSource, CursorIcon, CursorResolver, EventKind, FrameClockSample, InputEvent,
    InputResponse, NodeId, NodeKind, PointerId, SeatId, ShortcutPlatform, SurfaceOrigin,
    SurfaceWakeDemand, UiAction, UiCue, UiTree, WakeDemand,
};
use fret_data::frame::{
    PublishedAction, PublishedBatch, SurfaceFrame, SurfaceFrameInput, SurfaceFrameResult,
};
use fret_data::patch::{MountDelta, MountedBlueprint};
use fret_data::{BlueprintError, DataStore};
use fret_render::{Color, DrawList, UiSurface};
#[cfg(feature = "backend-wgpu")]
use fret_wgpu::FrameStats;
use thiserror::Error;
use winit::event_loop::{EventLoop, EventLoopProxy};
use winit::window::WindowId;

use self::driver::{Driver, MouseDrag};
#[cfg(feature = "backend-wgpu")]
use self::gpu::GpuOwnership;
#[cfg(feature = "devtools")]
use self::inspector::HostInspector;
use self::window::{NativeWindow, Windows, live_window};
use crate::a11y::{Accessibility, ActionResult, VirtualReveal};
use crate::driver_core::{DriverClockSample, EditLeases, HostSessionDriver, SurfaceClock};
use crate::{HostWindowId, SurfaceId, accessors, records};
use docking::DockContainer;
pub use fret_dockspace::{PointerClearance, SolvedSurface};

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
        #[cfg(feature = "backend-wgpu")]
        pub present_mode: wgpu::PresentMode,
        #[cfg(feature = "backend-wgpu")]
        pub display_color: crate::surface::DisplayColor,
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
            #[cfg(feature = "backend-wgpu")]
            present_mode: wgpu::PresentMode::AutoVsync,
            #[cfg(feature = "backend-wgpu")]
            display_color: Default::default(),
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
        Window(#[from] winit::error::CreateWindowError),
        #[error(transparent)]
        WindowHandle(#[from] raw_window_handle::HandleError),
        #[error(transparent)]
        TextureUpload(#[from] crate::TextureUploadError),
        #[error("GPU: {0}")]
        Gpu(String),
        #[error(transparent)]
        #[cfg(feature = "backend-wgpu")]
        Render(#[from] fret_wgpu::RenderError),
        #[cfg(feature = "backend-cpu")]
        #[error(transparent)]
        Cpu(#[from] crate::CpuPresentError),
        #[cfg(all(feature = "backend-cpu", feature = "backend-wgpu"))]
        #[error("GPU startup failed ({gpu}), and software fallback failed ({cpu})")]
        BackendStartup { gpu: String, #[source] cpu: Box<HostError> },
        #[error("the CPU backend requires the backend-cpu feature")]
        CpuBackendDisabled,
        #[error("the GPU backend requires the backend-wgpu feature")]
        GpuBackendDisabled,
        #[error("a shared GPU requires the Auto or Wgpu backend")]
        CpuWithSharedGpu,
        #[error("the selected rendering backend is unavailable")]
        BackendUnavailable,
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
        #[error("popup surface {0:?} is already open")]
        PopupAlreadyOpen(SurfaceId),
        #[error("surface {0:?} is not registered and could not be restored")]
        MissingSurface(SurfaceId),
        #[error("surface {0:?} already has a presentation")]
        SurfaceAlreadyPresented(SurfaceId),
        #[error("window {0:?} is unavailable")]
        WindowUnavailable(HostWindowId),
        #[error("surface {0:?} has no window presentation")]
        SurfaceNotPresented(SurfaceId),
        #[error("window {0:?} rejected the pointer lock request")]
        PointerLockRejected(HostWindowId),
        #[error("the session is closing")]
        SessionClosing,
        #[error("dock transaction was rejected")]
        Dock,
        #[error("a dock pane produced an incompatible or invalid draw list")]
        InvalidDockDrawList,
        #[error(transparent)]
        DockEngine(#[from] dockspace::DockError),
    }
}

#[cfg(feature = "backend-wgpu")]
impl From<crate::surface::GpuError> for HostError {
    fn from(error: crate::surface::GpuError) -> Self {
        Self::Gpu(error.0)
    }
}

records! {
    /// Logical surface state survives a window move. GPU pass state belongs to the native window.
    #[derive(Debug)]
    pub struct HostedSurface {
        pub tree: UiTree, pub store: DataStore, pub controls: BaseRuntime, pub root: NodeId,
        #[cfg(feature = "backend-wgpu")]
        pub frame_stats: FrameStats,
        paint_cache: PaintCache, list: DrawList,
        focused: Option<NodeId>, tree_id: TreeId,
        #[cfg(feature = "devtools")]
        inspector: HostInspector,
        active_touches: Vec<PointerId>,
        accessibility_scroll: window::AccessibilityScroll,
        clock: SurfaceClock,
        published_actions: Vec<PublishedAction>,
        delivered_edits: EditLeases,
    }
}

type SurfacePaintIdentity = (SurfaceId, fret_core::TreeId, NodeId);

impl HostedSurface {
    accessors! {
        pub fn new(mut tree: UiTree, store: DataStore, controls: BaseRuntime, root: NodeId) -> Self = {
            tree.set_default_shortcut_platform(ShortcutPlatform::from_os(std::env::consts::OS));
            Self {
                tree, store, controls, root,
                #[cfg(feature = "backend-wgpu")]
                frame_stats: FrameStats::default(),
                paint_cache: PaintCache::new(),
                list: DrawList::with_capacity(256, 1024),
                focused: None, tree_id: TreeId(uuid::Uuid::new_v4()),
                #[cfg(feature = "devtools")]
                inspector: HostInspector::default(),
                active_touches: Vec::new(),
                accessibility_scroll: Default::default(),
                clock: SurfaceClock::new(Instant::now()),
                published_actions: Vec::new(),
                delivered_edits: EditLeases::default(),
            }
        };
        /// Routes a native request through the published tree, host, and built-in controls.
        #[must_use]
        pub fn accessibility_action(&mut self, surface: SurfaceId, app: &mut impl HostApp,
            bridge: &Accessibility, request: accesskit::ActionRequest) -> bool = {
            self.accessibility_action_at(surface, app, bridge, request, Instant::now())
        };
    }

    pub(super) fn accessibility_action_at(
        &mut self,
        surface: SurfaceId,
        app: &mut impl HostApp,
        bridge: &Accessibility,
        request: accesskit::ActionRequest,
        now: Instant,
    ) -> bool {
        self.sample_control_clock(now);
        let set_value = request.action == accesskit::Action::SetValue;
        let editor = matches!(
            (request.action, request.data.as_ref()),
            (
                accesskit::Action::SetValue | accesskit::Action::ReplaceSelectedText,
                Some(accesskit::ActionData::Value(_)),
            )
        )
        .then(|| bridge.published_node(request.target_tree, request.target_node))
        .flatten()
        .and_then(|node| Some((node, self.tree.text_edit(node)?.content_revision())));
        let notify = |ui: &mut Self, target| {
            if let Some((node, revision)) = editor.filter(|&(node, _)| node == target) {
                // SetValue also commits a draft whose bytes already match the requested value.
                ui.notify_text_change(
                    node,
                    (!set_value).then_some(revision),
                    ChangeSource::Programmatic,
                );
            }
        };
        match bridge.action(&mut self.tree, request) {
            ActionResult::Ignored => false,
            ActionResult::Handled => {
                if let Some((target, _)) = editor {
                    notify(self, target);
                }
                true
            }
            ActionResult::TextEdited(target) => {
                notify(self, target);
                true
            }
            ActionResult::Widget(request) => {
                if request.action == SemanticsActions::EDIT_TEXT {
                    notify(self, request.target);
                }
                app.handle_semantic_action(surface, self, request)
                    || self.run_semantic_action(request)
            }
            ActionResult::RevealVirtual(reveal) => bridge
                .virtual_reveal_key(&self.tree, reveal)
                .is_some_and(|key| app.reveal_virtual_item(surface, self, reveal, key)),
            _ => false,
        }
    }

    fn notify_text_change(&mut self, editor: NodeId, revision: Option<u64>, source: ChangeSource) {
        if self
            .tree
            .text_edit(editor)
            .is_some_and(|edit| revision.is_none_or(|revision| edit.content_revision() != revision))
        {
            self.controls.notify_text_edited(
                &mut self.tree,
                &mut self.store,
                self.root,
                editor,
                source,
            );
        }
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
            ui.controls.dispatch_semantic_detailed(
                &mut ui.tree,
                &mut ui.store,
                ui.root,
                SeatId::PRIMARY,
                request,
            )
        };
        match action {
            SemanticsActions::ACTIVATE => {
                let result = dispatch(self);
                let triggered =
                    !result.consumed_activate && self.tree.activate_semantic(self.root, target);
                result.handled || triggered
            }
            SemanticsActions::EXPAND | SemanticsActions::COLLAPSE => {
                let event = if action == SemanticsActions::EXPAND {
                    EventKind::Expand
                } else {
                    EventKind::Collapse
                };
                self.tree
                    .trigger(target, &event, ChangeSource::Programmatic)
                    || dispatch(self).handled
            }
            _ if control.is_none() => request.numeric.is_some_and(|value| {
                self.tree.edit_semantic_value(
                    self.root,
                    target,
                    action,
                    fret_core::UiValue::F64(value),
                )
            }),
            _ => dispatch(self).handled,
        }
    }

    /// Returns the origin stored in actions issued by this logical surface.
    pub fn surface_origin(&self) -> SurfaceOrigin {
        self.tree.surface_origin(self.root)
    }

    /// Metadata for an item borrowed from the current native batch during `on_actions`.
    /// An equal action copied or queued elsewhere does not identify the batch item.
    pub fn published_action(&self, action: &UiAction) -> Option<&PublishedAction> {
        self.published_actions
            .iter()
            .find(|item| std::ptr::eq(&item.action, action))
    }

    /// The current native batch, available during `HostApp::on_actions`.
    pub fn published_actions(&self) -> &[PublishedAction] {
        &self.published_actions
    }

    /// Claims the remaining actions from the current native publication during `on_actions`.
    /// Actions queued by the callback remain pending for the next publication.
    pub fn take_published_actions(&mut self) -> Vec<PublishedAction> {
        std::mem::take(&mut self.published_actions)
    }

    fn request_publication_after(&mut self, revision: u64) {
        if self.store.value_revision() != revision || self.store.has_pending_publication(&self.tree)
        {
            self.tree.request_anim_frame(self.root);
        }
    }

    fn sample_control_clock(&mut self, now: Instant) {
        let nanos = self.control_clock_ns(now);
        self.tree.sample_frame_time(nanos);
        self.controls.sample_timer_time(&self.tree, nanos);
    }

    fn control_clock_ns(&self, now: Instant) -> u64 {
        self.clock.nanoseconds(now)
    }

    fn next_native_frame_epoch(&self) -> u64 {
        self.controls.frame_counter().saturating_add(1)
    }

    fn native_frame_clock(&self, dt_seconds: f32, now: Instant) -> FrameClockSample {
        self.clock.frame(
            DriverClockSample {
                real: now,
                sim_delta: std::time::Duration::try_from_secs_f32(dt_seconds).unwrap_or_default(),
            },
            self.next_native_frame_epoch(),
        )
    }

    fn advance_shortcut_clock(&mut self, now: Instant) -> bool {
        self.tree.advance_keymap_clock(self.clock.elapsed(now))
    }

    fn shortcut_deadline(&self) -> Option<Instant> {
        self.clock.instant_at(self.tree.key_chord_deadline()?)
    }

    /// Samples redraw work using the same monotonic nanosecond domain as the frame clock.
    pub fn wake_demand(&self, monotonic_ns: u64) -> SurfaceWakeDemand {
        HostSessionDriver::wake_demand(
            &self.tree,
            &self.store,
            &self.controls,
            self.root,
            monotonic_ns,
        )
    }

    fn instant_at_deadline(&self, demand: WakeDemand) -> Option<Instant> {
        self.clock
            .instant_at(std::time::Duration::from_nanos(demand.deadline_ns()?))
    }

    fn control_timer_deadline(&self, now: Instant) -> Option<Instant> {
        self.instant_at_deadline(
            self.controls
                .surface_timer_wake_demand(&self.tree, self.root, self.control_clock_ns(now))
                .demand,
        )
    }

    /// Returns the next one-shot wake in the native clock domain.
    pub fn next_deadline(&self, now: Instant) -> Option<Instant> {
        let wake = self.wake_demand(self.control_clock_ns(now));
        self.instant_at_deadline(wake.demand)
            .into_iter()
            .chain(self.shortcut_deadline())
            .min()
    }

    /// Resolves layout with caller-provided fonts and the default intrinsic sizes.
    pub fn layout(&mut self, surface: UiSurface, text: &mut TextLayoutCache) {
        let input = frame_input(self.root, surface, 0.0);
        self.control_frame(text)
            .layout_for_input(input, SurfaceFrameInput::layout);
    }

    /// Resolves layout with the application's intrinsic measurement hook.
    pub fn layout_with_app(
        &mut self,
        surface: SurfaceId,
        mut input: SurfaceFrameInput,
        text: &mut TextLayoutCache,
        app: &mut impl HostApp,
    ) {
        input.root = self.root;
        self.control_frame(text)
            .layout_for_input(input, |input, tree, text| {
                input.layout_with_measure(tree, text, app_measure(app, surface));
            });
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

    /// Publishes mounted changes and returns the ordered actions ready for host settlement.
    pub fn publish_with_mount_deltas<'mount>(
        &mut self,
        text: &mut TextLayoutCache,
        mounts: impl IntoIterator<Item = &'mount mut MountedBlueprint>,
        receive: impl FnMut(&mut UiTree, &DataStore, &MountedBlueprint, &MountDelta),
    ) -> Result<PublishedBatch, HostError> {
        Ok(self.control_frame(text).publish(mounts, receive)?)
    }

    #[doc(hidden)]
    pub fn publish_with_controller_mount<'mount>(
        &mut self,
        text: &mut TextLayoutCache,
        mounts: impl IntoIterator<Item = &'mount mut MountedBlueprint>,
        controller_mount: (&'mount mut MountedBlueprint, &mut BaseRuntime),
    ) -> Result<PublishedBatch, HostError> {
        Ok(self
            .control_frame(text)
            .publish_with_controller_mount(mounts, controller_mount)?)
    }

    /// Publishes and delivers queued input through the same callbacks as the native driver.
    pub fn settle_input_with_app(
        &mut self,
        app: &mut impl HostApp,
        clipboard: &mut ClipboardService,
        window_and_surface: (HostWindowId, SurfaceId),
        event: Option<&InputEvent>,
        response: &mut InputResponse,
        text: &mut TextLayoutCache,
    ) -> Vec<HostCommand> {
        driver::drain_actions(
            app,
            clipboard,
            window_and_surface,
            self,
            event,
            response,
            text,
        )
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

    /// Presents using the monotonic clock sample shared by this tree's presenting roots.
    pub fn step_with_clock<'mount>(
        &mut self,
        mut input: SurfaceFrameInput,
        clock: FrameClockSample,
        text: &mut TextLayoutCache,
        mounts: impl IntoIterator<Item = &'mount mut MountedBlueprint>,
    ) -> Result<SurfaceFrameResult, HostError> {
        input.root = self.root;
        Ok(self
            .control_frame(text)
            .with_clock(clock)
            .step(input, mounts)?)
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
        input: SurfaceFrameInput,
        text: &mut TextLayoutCache,
        app: &mut impl HostApp,
    ) -> Result<SurfaceFrameResult, HostError> {
        self.step_with_app_at(surface, input, Instant::now(), text, app)
    }

    /// Runs a surface frame with a caller-sampled native monotonic time.
    pub fn step_with_app_at(
        &mut self,
        surface: SurfaceId,
        mut input: SurfaceFrameInput,
        now: Instant,
        text: &mut TextLayoutCache,
        app: &mut impl HostApp,
    ) -> Result<SurfaceFrameResult, HostError> {
        input.root = self.root;
        let mut clock = self.native_frame_clock(input.delta_seconds, now);
        clock.frame_epoch = input.frame_epoch().unwrap_or(clock.frame_epoch);
        self.tree
            .flush_diagnostics(clock.frame_epoch, fret_core::FrameStage::InputArbitration);
        let mut runtime = self.control_frame(text).with_clock(clock);
        runtime.set_frame_metrics(input);
        app.flush_surface_mounts(surface, &mut runtime)?;
        self.finish_app_frame(surface, input, clock, text, app)
    }

    fn finish_app_frame(
        &mut self,
        surface: SurfaceId,
        mut input: SurfaceFrameInput,
        clock: FrameClockSample,
        text: &mut TextLayoutCache,
        app: &mut impl HostApp,
    ) -> Result<SurfaceFrameResult, HostError> {
        input.root = self.root;
        #[cfg(feature = "devtools")]
        let inspector = &mut self.inspector;
        #[cfg(feature = "devtools")]
        let started = inspector.is_open().then(Instant::now);
        let runtime = UiSurfaceRuntime::new(
            SurfaceFrame {
                tree: &mut self.tree,
                store: &mut self.store,
                text,
                paint_cache: &mut self.paint_cache,
                draw_list: &mut self.list,
            },
            &mut self.controls,
        )
        .with_clock(clock);
        #[cfg(feature = "devtools")]
        let mut runtime = runtime;
        let layout = |app: &mut &mut _,
                      input: SurfaceFrameInput,
                      tree: &mut UiTree,
                      text: &mut TextLayoutCache| {
            input.layout_with_measure(tree, text, app_measure(*app, surface));
        };
        #[cfg(feature = "devtools")]
        if let Some(started) = started
            && !inspector.detach_if_foreign(
                runtime.frame.tree,
                runtime.frame.store,
                self.root,
                app,
                surface,
            )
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
        if self.store.has_pending_publication(&self.tree) {
            return Ok(());
        }
        let epoch = self.next_native_frame_epoch();
        let mut runtime = self.control_frame(text);
        let result = app.flush_surface_mounts(surface, &mut runtime);
        runtime
            .frame
            .tree
            .flush_diagnostics(epoch, fret_core::FrameStage::Publication);
        result?;
        runtime.refresh_input_state();
        Ok(())
    }

    fn publish_mounts_with_app(
        &mut self,
        surface: SurfaceId,
        text: &mut TextLayoutCache,
        app: &mut impl HostApp,
        frame: Option<(SurfaceFrameInput, FrameClockSample)>,
    ) -> Result<(PublishedBatch, Option<BlueprintError>), HostError> {
        Ok(crate::driver_core::admit_publication(
            self.control_frame(text),
            frame,
            app,
            |app, runtime| app.flush_surface_mounts(surface, runtime),
            |app, runtime| runtime.publish(app.frame_mounts(surface), |_, _, _, _| {}),
        )?)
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

    fn retire_control_gesture(&mut self, event: InputEvent) {
        let before = self.controls.capture_input(&self.tree, &event);
        self.controls.route_host_input(
            &mut self.tree,
            &mut self.store,
            self.root,
            &event,
            before,
            &mut InputResponse::default(),
        );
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
        OpenWindow { surface: SurfaceId, config: HostConfig },
        FloatPane(SurfaceId),
        /// Presents a dock pane in its own native window while retaining its logical state.
        TearOutPane(SurfaceId),
        DockPane(SurfaceId),
        CloseTab(SurfaceId),
        Show(SurfaceId),
        OpenPopup(NativePopup),
        ClosePopup(SurfaceId),
        Zoom { window: HostWindowId, factor: f64 },
        /// Delivers the committed workspace to [`HostApp::workspace_snapshot`].
        SnapshotWorkspace,
        Redraw(SurfaceId),
        /// Exports the bounded presentation history through [`HostApp::blackbox_snapshot`].
        SnapshotBlackbox,
        /// Drops host-owned GPU presentation resources while retaining logical surfaces.
        #[cfg(feature = "backend-wgpu")]
        SuspendGraphics,
        /// Rebuilds GPU presentation resources and requests a frame on each visible window.
        #[cfg(feature = "backend-wgpu")]
        ResumeGraphics,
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
        Accessibility { window_id: WindowId, event: AccessEvent },
        #[cfg(feature = "backend-wgpu")]
        GpuError { device: Arc<DeviceErrorState>, error: Arc<str>, lost: bool },
        Commands(Vec<HostCommand>),
        GpuDrained(HostWindowId), ResolveClose { plan: ClosePlan, decision: CloseDecision },
    }
}

/// Sends commands and other host events to a running native session.
#[derive(Clone, Debug)]
pub struct HostEventProxy {
    sender: mpsc::Sender<HostEvent>,
    wake: EventLoopProxy,
}

impl HostEventProxy {
    fn channel(wake: EventLoopProxy) -> (Self, mpsc::Receiver<HostEvent>) {
        let (sender, events) = mpsc::channel();
        (Self { sender, wake }, events)
    }

    pub fn send_event(&self, event: HostEvent) -> Result<(), mpsc::SendError<HostEvent>> {
        self.sender.send(event)?;
        self.wake.wake_up();
        Ok(())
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseDecision {
    Allow,
    Cancel,
    Defer,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClosePlan {
    window: HostWindowId,
    generation: u64,
    surfaces: Vec<SurfaceId>,
}

impl ClosePlan {
    pub const fn window(&self) -> HostWindowId {
        self.window
    }

    pub fn surfaces(&self) -> &[SurfaceId] {
        &self.surfaces
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum SurfaceRole {
    #[default]
    Document,
    Utility,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ActiveDocumentPane {
    pub window: HostWindowId,
    pub surface: SurfaceId,
}

pub trait HostApp {
    /// Mounts for the default surface flush and DevTools.
    fn frame_mounts(&mut self, _id: SurfaceId) -> impl Iterator<Item = &mut MountedBlueprint> {
        std::iter::empty()
    }

    /// Supplies mounts for input layout, presentation, or accessibility publication.
    ///
    /// Override this to call [`UiSurfaceRuntime::flush_with_mount_deltas`] for external kit
    /// controllers. Supply all interdependent mounts in a single runtime flush. See
    /// [`HostedSurface::flush_with_mount_deltas`] for tracking and unmount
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

    /// Stages committed virtual collection windows before native accessibility publication.
    /// Clear a window with [`Accessibility::clear_virtual_viewport`] when its collection retires.
    fn publish_virtual_viewports(
        &mut self,
        _id: SurfaceId,
        _ui: &HostedSurface,
        _bridge: &mut Accessibility,
    ) {
    }

    /// Handles a native reveal for a published virtual item. Resolve the key against the
    /// current collection, reveal the item with the requested alignment, and settle focus
    /// when requested. Return true if the owner accepted the request.
    fn reveal_virtual_item(
        &mut self,
        _id: SurfaceId,
        _ui: &mut HostedSurface,
        _reveal: VirtualReveal,
        _key: &str,
    ) -> bool {
        false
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
        fn ready(&mut self, _proxy: HostEventProxy) -> () = ();
        #[cfg(feature = "backend-wgpu")]
        /// Drops application-owned GPU allocations when the device is lost or graphics are suspended.
        /// Keep the source data needed to rebuild them in `on_gpu_recovered`.
        fn purge_gpu_resources(&mut self) -> () = ();
        #[cfg(feature = "backend-wgpu")]
        /// Supplies the engine's replacement GPU after a shared device is lost, including at startup.
        /// Called on the native event loop. The replacement must support every live window.
        /// Install the engine's callbacks with a fresh observer before returning the replacement.
        /// Return `None` if the device is unavailable. The host retries with a bounded backoff.
        fn recover_shared_gpu(&mut self, _lost: &DeviceErrorState) -> Option<SharedGpuConfig> = None;
        #[cfg(feature = "backend-wgpu")]
        /// Rebuilds application-owned device resources before the next frame on the replacement GPU.
        fn on_gpu_recovered(&mut self, _gpu: &mut SharedGpuContext) -> () = ();
        /// Returns true to consume an event before the surface handles it.
        fn intercept_input(&mut self, _id: SurfaceId, _ui: &mut HostedSurface, _event: &InputEvent) -> bool = false;
        /// Receives the native device identity before dispatch, or the default device for unstamped events.
        fn intercept_input_for_device(
            &mut self, id: SurfaceId, ui: &mut HostedSurface, _device: fret_core::InputDeviceId, event: &InputEvent,
        ) -> bool = self.intercept_input(id, ui, event);
        /// Claims a validated accessibility request before the built-in widget controller.
        /// For a relative numeric action, the proposed value uses current surface state.
        fn handle_semantic_action(&mut self, _id: SurfaceId, _ui: &mut HostedSurface, _request: SemanticActionRequest) -> bool = false;
        #[cfg(feature = "backend-wgpu")]
        /// Prepares application resources after mount publication and before WGPU rendering.
        /// Changes to source values schedule a new frame to publish their mounted bindings.
        fn before_frame(
            &mut self, _id: SurfaceId, _ui: &mut HostedSurface, _gpu: &mut SharedGpuContext,
            _encoder: &mut wgpu::CommandEncoder, _input: SurfaceFrameInput, _text: &mut TextLayoutCache,
        ) -> FrameRequests = FrameRequests::default();
        #[cfg(feature = "backend-cpu")]
        /// Prepares application resources after mount publication and before software rendering.
        /// Changes to source values schedule a new frame to publish their mounted bindings.
        fn before_cpu_frame(
            &mut self, _id: SurfaceId, _ui: &mut HostedSurface, _cpu: &mut SharedCpuContext,
            _input: SurfaceFrameInput, _text: &mut TextLayoutCache,
        ) -> FrameRequests = FrameRequests::default();
        /// A visible surface may opt into stepping while running in ContinuousSim gear.
        fn sim_clock_active(&self, _id: SurfaceId) -> bool = false;
        /// Receives the current bounded blackbox history on request.
        fn blackbox_snapshot(&mut self, _frames: &[crate::BlackboxFrame]) -> () = ();
        /// Supplies platform preferences that are managed by the embedding application.
        fn environment(&mut self, _id: SurfaceId, _preferences: &mut HostEnvironment) -> () = ();
        #[cfg(feature = "vello")]
        /// Encode vector layers into the same submission as the UI pass.
        fn vector_frame(&mut self, _id: SurfaceId, _ui: &mut HostedSurface, _frame: VectorFrame<'_, '_>)
            -> Result<(), HostError> = Ok(());
        /// Runs after input routing with access to the clipboard shared by the session's windows.
        /// Controllers can inspect the event and claim its target or capture. Use
        /// `HostedSurface::take_published_actions` to consume the current host intents.
        fn on_actions(
            &mut self, _id: SurfaceId, _ui: &mut HostedSurface,
            _event: Option<&InputEvent>, _response: &mut InputResponse, _clipboard: &mut ClipboardService,
            _text: &mut TextLayoutCache,
        ) -> Vec<HostCommand> = Vec::new();
        /// Receives queued actions with the logical dock ID and their original tree and root.
        fn unhandled_action(&mut self, _id: SurfaceId, _action: UiAction) -> () = ();
        /// Receives the edit envelope when the application leaves an action unhandled.
        fn unhandled_published_action(&mut self, id: SurfaceId, action: PublishedAction) -> () = {
            self.unhandled_action(id, action.action);
        };
        /// Approves a sandboxed event action before the complete handler is published.
        fn confirm_authored_action(&mut self, _id: SurfaceId, _event: &fret_core::AuthoredEvent,
            _action: fret_core::ActionId, _prompt: &str) -> bool = false;
        /// Decides a modal dismissal before it changes focus, drafts, or the layer stack.
        fn accept_dismiss_attempt(&mut self, _id: SurfaceId, _ui: &HostedSurface, _attempt: fret_core::behaviors::DismissAttempt) -> bool = true;
        fn on_cues(&mut self, _id: SurfaceId, _cues: &[UiCue]) -> () = ();
        /// Optionally collects a snapshot of renderer batch boundaries for this frame.
        #[cfg(feature = "backend-wgpu")]
        fn wants_batch_trace(&self, _id: SurfaceId) -> bool = false;
        #[cfg(feature = "backend-wgpu")]
        fn batch_trace(&mut self, _id: SurfaceId, _trace: &mut dyn Iterator<Item = fret_wgpu::BatchBreak>) -> () = ();
        /// Receives a successfully presented WGPU frame.
        #[cfg(feature = "backend-wgpu")]
        fn presented(&mut self, _surface: SurfaceId, _window: HostWindowId, _stats: FrameStats)
            -> Vec<HostCommand> = Vec::new();
        /// Replaces the window's compositor plane placements in paint order after presentation.
        /// The application owns plane content, clipping, z-order, and teardown. An empty slice
        /// clears any previous placements, including on graphics suspension or window retirement.
        #[cfg(feature = "backend-wgpu")]
        fn compositor_layers(&mut self, _window: HostWindowId,
            _target: &dyn raw_window_handle::HasWindowHandle,
            _placements: &[crate::CompositorLayerPlacement]) -> () = ();
        #[cfg(feature = "backend-cpu")]
        /// Receives a successfully presented software frame and its capability counters.
        fn cpu_presented(&mut self, _surface: SurfaceId, _window: HostWindowId, _stats: fret_cpu::CpuFrameStats)
            -> Vec<HostCommand> = Vec::new();
        fn on_close(&mut self, _plan: &ClosePlan, _reason: CloseReason) -> CloseDecision = CloseDecision::Allow;
        /// Receives the solved dock surface after native presentation.
        fn dock_presented(&mut self, _window: HostWindowId, _surface: &SolvedSurface) -> () = ();
        fn pane_title(&self, _surface: SurfaceId) -> Option<&str> = None;
        /// Classifies application surfaces when they first enter or are restored into the workspace.
        fn surface_role(&self, _surface: SurfaceId) -> SurfaceRole = SurfaceRole::Document;
        /// Supplies the committed document fallback for command contexts, including detached tools.
        fn active_document_context(&mut self, _document: Option<ActiveDocumentPane>) -> () = ();
        /// Receives the snapshot requested by [`HostCommand::SnapshotWorkspace`].
        fn workspace_snapshot(&mut self, _json: Vec<u8>) -> () = ();
        fn restore_tab(&mut self, _id: SurfaceId) -> Option<HostedSurface> = None;
        fn pointer_clearance(&mut self, _id: SurfaceId, _ui: &HostedSurface, _point: [f32; 2])
            -> PointerClearance = PointerClearance::Unobstructed;
        fn on_error(&mut self, _window: HostWindowId, error: &str) -> () = eprintln!("Fret: {error}");
    }
}

impl HostApp for () {}

records! {
    pub struct HostSession {
        config: HostConfig, surfaces: Surfaces, windows: Windows, native: HashMap<WindowId, HostWindowId>,
        text: TextLayoutCache,
        dock: Option<Box<DockContainer>>, drag: MouseDrag, driver: HostSessionDriver,
        modal_lock_window_id: Option<HostWindowId>,
        documents: Vec<ActiveDocumentPane>, next_close: u64,
        deferred_pane_close: HashMap<u64, (ClosePlan, dockspace::ClosePlan)>,
        pane_close_during_exit: HashMap<u64, (ClosePlan, CloseDecision)>,
        clipboard: ClipboardService,
        #[cfg(target_os = "linux")]
        x11: files::X11,
        rendering: crate::surface::SurfaceRuntime,
        on_action: Option<crate::app_host::ActionHandler>,
        texture_wake_revision: u64,
        #[cfg(feature = "backend-cpu")]
        cpu_display: Option<softbuffer::Context<winit::event_loop::OwnedDisplayHandle>>,
        proxy: Option<HostEventProxy>, events: Option<mpsc::Receiver<HostEvent>>,
        next_window: u64, fatal: Option<HostError>,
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

// Retain each surface independently so the session can move and grow its registry cheaply.
type Surfaces = HashMap<SurfaceId, (Box<HostedSurface>, KeepLifecycle)>;

accessors! {
    fn restore_surface(app: &mut impl HostApp, surfaces: &mut Surfaces, id: SurfaceId) -> bool = {
        use std::collections::hash_map::Entry;
        match surfaces.entry(id) {
            Entry::Occupied(_) => true,
            Entry::Vacant(entry) => app.restore_tab(id).map(|ui| entry.insert((Box::new(ui), KeepLifecycle::Destroy))).is_some(),
        }
    };
}

impl HostSession {
    fn gpu_is_lost(&self) -> bool {
        #[cfg(feature = "backend-wgpu")]
        return self.lost_gpu().is_some();
        #[cfg(not(feature = "backend-wgpu"))]
        false
    }

    fn max_surface_extent(&self) -> Option<u32> {
        #[cfg(feature = "backend-wgpu")]
        return self
            .rendering
            .gpu
            .as_ref()
            .filter(|gpu| !gpu.errors.is_lost())
            .map(|gpu| gpu.device.limits().max_texture_dimension_2d);
        #[cfg(not(feature = "backend-wgpu"))]
        None
    }

    #[doc(hidden)]
    pub fn prepare_show(
        &mut self,
        app: &mut impl HostApp,
        surface: SurfaceId,
    ) -> Result<Option<HostWindowId>, HostError> {
        if let Some(window) = self.window_for_surface(surface)
            && window != HostWindowId::PRIMARY
        {
            return Ok(Some(window));
        }
        if !restore_surface(app, &mut self.surfaces, surface) {
            return Err(HostError::MissingSurface(surface));
        }
        if let Some(dock) = &mut self.dock {
            dock.show(surface)?;
        }
        Ok(None)
    }

    /// Borrows a registered surface, including one that is not currently presented.
    pub fn surface_mut(&mut self, surface: SurfaceId) -> Option<&mut HostedSurface> {
        self.surfaces.get_mut(&surface).map(|(ui, _)| ui.as_mut())
    }

    /// Returns the most recently active committed document, excluding utility surfaces.
    pub fn active_document_context(&self) -> Option<ActiveDocumentPane> {
        self.documents.iter().rev().copied().find(|document| {
            self.windows.get(&document.window).is_some_and(|window| {
                !window.retiring
                    && if document.window == HostWindowId::PRIMARY && self.dock.is_some() {
                        self.dock
                            .as_ref()
                            .is_some_and(|dock| dock.placement(document.surface).is_some())
                    } else {
                        window.active == Some(document.surface)
                    }
            })
        })
    }

    /// Accesses the shared clipboard before handing the session to the native event loop.
    pub fn clipboard(&mut self) -> &mut ClipboardService {
        &mut self.clipboard
    }

    /// Registers fonts and configures shaping for every surface in this session.
    pub fn text_cache_mut(&mut self) -> &mut TextLayoutCache {
        &mut self.text
    }

    accessors! {
        pub fn new(config: HostConfig, primary: impl Into<Box<HostedSurface>>) -> Self =
            Self::new_with_fonts(config, primary, FontPolicy::default());
        pub(crate) fn new_with_fonts(config: HostConfig, primary: impl Into<Box<HostedSurface>>, policy: FontPolicy) -> Self =
            Self::with_instance(config, primary, policy, #[cfg(feature = "backend-wgpu")] GpuOwnership::default());
        /// Starts the window host on an application-owned GPU. Recovery takes its replacement from
        /// [`HostApp::recover_shared_gpu`] and requires the original device features and limits.
        #[cfg(feature = "backend-wgpu")]
        pub fn with_gpu(config: HostConfig, primary: impl Into<Box<HostedSurface>>, gpu: SharedGpuConfig) -> Result<Self, HostError> = {
            if config.backend == HostBackend::Cpu {
                return Err(HostError::CpuWithSharedGpu);
            }
            Ok(Self::with_instance(config, primary, FontPolicy::default(), GpuOwnership::external(gpu)?))
        };
        fn with_instance(config: HostConfig, primary: impl Into<Box<HostedSurface>>, policy: FontPolicy,
            #[cfg(feature = "backend-wgpu")] gpu_ownership: GpuOwnership,
        ) -> Self = Self {
            #[cfg(feature = "backend-wgpu")]
            rendering: if config.backend == HostBackend::Cpu {
                Default::default()
            } else {
                crate::surface::SurfaceRuntime::with_gpu(gpu_ownership)
            },
            #[cfg(not(feature = "backend-wgpu"))]
            rendering: Default::default(),
            config, surfaces: HashMap::from([(SurfaceId::ROOT, (primary.into(), KeepLifecycle::Keep))]),
            text: fonts::text_cache(policy),
            on_action: None, texture_wake_revision: 0,
            windows: HashMap::new(), native: HashMap::new(), dock: None, modal_lock_window_id: None,
            drag: MouseDrag::default(), driver: HostSessionDriver::default(),
            documents: Vec::new(), next_close: 0, deferred_pane_close: HashMap::new(),
            pane_close_during_exit: HashMap::new(),
            clipboard: ClipboardService::default(),
            #[cfg(target_os = "linux")]
            x11: files::X11::default(),
            proxy: None,
            events: None,
            #[cfg(feature = "backend-cpu")]
            cpu_display: None,
            next_window: 2, fatal: None, shutdown_deadline: None, exiting: false,
            deferred_close: HashMap::new(), exit_pending: None,
        };
        fn active_mut(&mut self, id: HostWindowId) -> Option<(&mut NativeWindow, SurfaceId, &mut HostedSurface, &mut TextLayoutCache)> = {
            let window = live_window(&mut self.windows, id)?;
            let (surface, ui) = window.active_surface(&mut self.surfaces)?;
            Some((window, surface, ui, &mut self.text))
        };
        #[must_use]
        pub fn add_tab(&mut self, id: SurfaceId, ui: impl Into<Box<HostedSurface>>, lifecycle: KeepLifecycle) -> bool = {
            use std::collections::hash_map::Entry;
            let Entry::Vacant(entry) = self.surfaces.entry(id) else { return false; };
            entry.insert((ui.into(), lifecycle));
            true
        };
    }

    pub(crate) fn install_app_hooks(
        &mut self,
        driver: HostSessionDriver,
        on_action: Option<crate::app_host::ActionHandler>,
        #[cfg(feature = "backend-wgpu")] slots: crate::RenderSlots,
    ) {
        self.driver = driver;
        self.on_action = on_action;
        #[cfg(feature = "backend-wgpu")]
        {
            self.rendering.slots = slots;
        }
    }

    pub fn driver_mut(&mut self) -> &mut HostSessionDriver {
        &mut self.driver
    }

    /// Register an upload before starting the event loop. Action handlers can update it later.
    pub fn textures(&mut self) -> &mut crate::TextureUploads {
        &mut self.rendering.uploads
    }

    #[cfg(feature = "backend-wgpu")]
    pub fn render_slots(&mut self) -> &mut crate::RenderSlots {
        &mut self.rendering.slots
    }

    pub fn run(mut self, mut app: impl HostApp + 'static) -> Result<(), HostError> {
        if self.config.backend == HostBackend::Cpu && !cfg!(feature = "backend-cpu") {
            return Err(HostError::CpuBackendDisabled);
        }
        if self.config.backend == HostBackend::Wgpu && !cfg!(feature = "backend-wgpu") {
            return Err(HostError::GpuBackendDisabled);
        }
        if !cfg!(any(feature = "backend-cpu", feature = "backend-wgpu")) {
            return Err(HostError::BackendUnavailable);
        }
        let events = EventLoop::new()?;
        let (proxy, receiver) = HostEventProxy::channel(events.create_proxy());
        self.proxy = Some(proxy.clone());
        self.events = Some(receiver);
        #[cfg(target_os = "linux")]
        self.x11.connect();
        app.ready(proxy);
        let handler = Driver {
            session: self,
            app,
            check_popup_lifetimes: false,
            #[cfg(feature = "backend-wgpu")]
            gpu_recovery: Default::default(),
        };
        #[cfg(target_os = "ios")]
        return events.run_app(handler).map_err(Into::into);
        #[cfg(not(target_os = "ios"))]
        {
            use winit::event_loop::run_on_demand::EventLoopExtRunOnDemand;
            let mut events = events;
            let mut handler = handler;
            events.run_app_on_demand(&mut handler)?;
            handler.session.fatal.map_or(Ok(()), Err)
        }
    }
}
