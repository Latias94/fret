//! Native windows, a shared GPU, and per-window input and presentation state.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use accesskit::TreeId;
use accesskit_winit::{Adapter, Event as AccessEvent, WindowEvent as AccessEventKind};
use fret_core::{
    InputEvent, InputResponse, NodeId, PointerButton, PointerId, UiAction, UiTree,
    behaviors::KeepLifecycle,
    input::{
        CursorIcon, DragKindId, DragPayload, DragSession, KeyCode, KeyStroke, Modifiers,
        PointerPhase as Mouse,
    },
    layout::{Size, ViewportMetrics, layout_tree},
    paint::extract_draw_list,
    text::{GlyphFont, TextLayoutCache},
};
use fret_data::DataStore;
use fret_render::{DrawList, UiSurface};
use fret_wgpu::{
    FrameStats, PassTargetKey, UiPassState, WgpuUiRenderer, atlas::FontSource, ortho_projection,
};
use fret_widgets::primitives::Widgets;
use thiserror::Error;
use winit::{
    application::ApplicationHandler,
    dpi::{LogicalPosition, LogicalSize, PhysicalPosition},
    event::{
        DeviceEvent, DeviceId, ElementState, Ime, KeyEvent, Modifiers as NativeModifiers,
        MouseButton, MouseScrollDelta, Touch, TouchPhase, WindowEvent,
    },
    event_loop::{ActiveEventLoop, ControlFlow, DeviceEvents, EventLoop, EventLoopProxy},
    keyboard::{Key, ModifiersKeyState, NamedKey},
    window::{CursorGrabMode, CursorIcon as WinitCursor, Window, WindowId},
};

use crate::{
    a11y::{Accessibility, ActionResult},
    dock::{
        CloseDecision, CloseOutcome, ClosePlan, Dockspace, HostWindowId, PointerClearance,
        PointerPassthroughAck, PresentationOutcome, PresentationReceipt, PresentationTicket,
        RetirementTicket, SurfaceId, accessors, records,
    },
};

records! {
    #[derive(Debug, Clone)]
    pub struct HostConfig {
        pub title: String, pub width: u32, pub height: u32,
    }
}

records! {
    impl Default for HostConfig {
        fn default() -> Self { Self { title: "Fret".into(), width: 1280, height: 720 } }
    }
}

records! {
    #[derive(Debug, Error)]
    pub enum HostError {
        #[error(transparent)]
        EventLoop(#[from] winit::error::EventLoopError),
        #[error(transparent)]
        Window(#[from] winit::error::OsError),
        #[error("GPU: {0}")]
        Gpu(String),
        #[error(transparent)]
        Render(#[from] fret_wgpu::RenderError),
        #[cfg(feature = "vello")]
        #[error(transparent)]
        Vello(#[from] fret_wgpu::vello_layer::VelloLayerError),
        #[error("dock transaction was rejected")]
        Dock,
    }
    /// The last device error, shared by every window on this device.
    #[derive(Debug, Default)]
    pub struct DeviceErrorState(Mutex<Option<Arc<str>>>);
    impl DeviceErrorState {
        pub fn latest(&self) -> Option<Arc<str>> { self.0.lock().ok()?.clone() }
    }
}

records! {
    #[derive(Debug)]
    pub struct SharedGpuContext {
        pub device: wgpu::Device, pub queue: wgpu::Queue, pub renderer: WgpuUiRenderer,
        pub errors: Arc<DeviceErrorState>, adapter: wgpu::Adapter, fonts: Vec<GlyphFont>,
    }
}

impl SharedGpuContext {
    records! {
        fn new(
            instance: &wgpu::Instance, surface: &wgpu::Surface<'_>, wake: EventLoopProxy<HostEvent>,
        ) -> Result<Self, HostError> {
            let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                compatible_surface: Some(surface),
                ..Default::default()
            }))
            .map_err(gpu_error)?;
            let (device, queue) =
                pollster::block_on(adapter.request_device(&Default::default())).map_err(gpu_error)?;
            let errors = Arc::new(DeviceErrorState::default());
            let shared = errors.clone();
            let report = move |error: String| {
                let error: Arc<str> = error.into();
                *shared.0.lock().expect("device error state") = Some(error.clone());
                let _ = wake.send_event(HostEvent::GpuError(error));
            };
            let uncaptured = report.clone();
            device.on_uncaptured_error(Arc::new(move |error: wgpu::Error| {
                uncaptured(error.to_string())
            }));
            device.set_device_lost_callback(move |reason, message| {
                report(format!("device lost ({reason:?}): {message}"))
            });
            Ok(Self {
                renderer: WgpuUiRenderer::new(&device), device, queue, adapter, errors,
                fonts: Vec::new(),
            })
        }
    }

    records! {
        fn prepare(
            &mut self, ui: &mut HostedSurface, window: &mut NativeWindow,
        ) -> Result<(), HostError> {
            for glyph in &mut ui.list.glyphs {
                let local = glyph.key.font_id;
                let index = local as usize;
                if index >= ui.font_ids.len() {
                    ui.font_ids.resize(index + 1, None);
                }
                let global = if let Some(id) = ui.font_ids[index] {
                    id
                } else {
                    let font = ui.text.font(local).ok_or(fret_wgpu::RenderError::MissingFont(local))?;
                    let font_index = self.fonts.iter().position(|known| {
                            known.face.data.id() == font.face.data.id()
                                && known.face.index == font.face.index
                                && known.normalized_coords == font.normalized_coords
                                && known.synthesis == font.synthesis
                        })
                        .unwrap_or_else(|| {
                            self.fonts.push(font.clone());
                            self.fonts.len() - 1
                        });
                    let id = u32::try_from(font_index).map_err(gpu_error)?;
                    ui.font_ids[index] = Some(id);
                    id
                };
                glyph.key.font_id = global;
            }
            ui.frame_stats = self.renderer.prepare_with_fonts(
                &mut window.pass,
                &self.queue,
                &ui.list,
                PassTargetKey {
                    color_format: window.config.format, depth_format: None, sample_count: 1,
                },
                window.coordinates.surface(),
                |id| {
                    self.fonts.get(id as usize).map(|font| FontSource {
                        data: font.face.data.data(), index: font.face.index,
                        normalized_coords: &font.normalized_coords, embolden: font.synthesis.embolden(),
                        skew_degrees: font.synthesis.skew(),
                    })
                },
            )?;
            Ok(())
        }
    }
}

records! {
    #[derive(Debug, Clone, Copy, PartialEq)]
    pub struct SurfaceCoordinates {
        pub pixels: [u32; 2], pub dpi: f64, pub zoom: f64,
    }
    impl SurfaceCoordinates {
        pub fn scale(self) -> f64 { self.dpi * self.zoom }
        pub fn logical(self, xy: [f64; 2]) -> [f32; 2] { xy.map(|p| (p / self.scale()) as f32) }
        pub fn surface(self) -> UiSurface {
            let [width, height] = self.logical(self.pixels.map(f64::from));
            UiSurface::ScreenOverlay { width, height, scale_factor: self.scale() as f32 }
        }
    }
    #[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
    pub enum LockOwner {
        #[default]
        None, EngineFpsLook, EngineCameraOrbit, FretWidget,
    }
}

records! {
    /// Logical surface state survives a window move. GPU pass state belongs to the native window.
    #[derive(Debug)]
    pub struct HostedSurface {
        pub tree: UiTree, pub store: DataStore, pub widgets: Widgets, pub root: NodeId,
        pub text: TextLayoutCache, pub frame_stats: FrameStats, list: DrawList,
        font_ids: Vec<Option<u32>>, font_revision: u64, focused: Option<NodeId>, tree_id: TreeId,
    }
}

impl HostedSurface {
    accessors! {
        pub fn new(tree: UiTree, store: DataStore, widgets: Widgets, root: NodeId) -> Self = Self {
            tree, store, widgets, root,
            text: TextLayoutCache::new(), frame_stats: FrameStats::default(),
            list: DrawList::with_capacity(256, 1024), font_ids: Vec::new(),
            font_revision: 0, focused: None, tree_id: TreeId(uuid::Uuid::new_v4()),
        };
    }

    /// Runs the same sizing path used by a native frame, also usable by headless callers.
    pub fn layout(&mut self, surface: UiSurface) {
        let scale = surface.scale_factor();
        layout_tree(
            &mut self.tree,
            ViewportMetrics::new(surface.logical_size()),
            |id, kind, style, known, space| {
                let (width, height) = kind.text_content().map_or((0.0, 0.0), |content| {
                    self.text
                        .measure_intrinsic(id, content, style, space.width, scale)
                });
                Size {
                    width: known.width.unwrap_or(width),
                    height: known.height.unwrap_or(height),
                }
            },
        );
    }

    fn suspend(&mut self) {
        self.focused = self.tree.focused();
        self.widgets.suspend(&mut self.tree, self.root);
        self.tree.set_focus(None);
    }

    accessors! {
        /// Makes a node a grip for docking this surface when it is in a floating window.
        pub fn set_dock_drag_handle(&mut self, node: NodeId, surface: SurfaceId) -> () =
            self.tree.set_drag_source(node, Some(DragPayload { kind: DOCK_DRAG, handle: surface.0, text: None }));
    }
}

records! {
    #[derive(Debug)]
    pub enum HostCommand {
        TearOut { surface: SurfaceId, config: HostConfig },
        Dock { surface: SurfaceId, window: HostWindowId },
        Show(SurfaceId),
        Zoom { window: HostWindowId, factor: f64 },
        Redraw(SurfaceId),
        SetPointerLock { window: HostWindowId, owner: LockOwner },
        Exit,
    }
    #[derive(Debug)]
    pub enum HostEvent {
        Accessibility(AccessEvent), GpuError(Arc<str>), Commands(Vec<HostCommand>),
        GpuDrained(RetirementTicket), ResolveClose { plan: ClosePlan, approve: bool },
    }
}

impl From<AccessEvent> for HostEvent {
    accessors! { fn from(event: AccessEvent) -> Self = Self::Accessibility(event); }
}

pub trait HostApp {
    accessors! {
        fn ready(&mut self, _proxy: EventLoopProxy<HostEvent>) -> () = ();
        /// Returns true to consume an event before the surface handles it.
        fn intercept_input(&mut self, _id: SurfaceId, _ui: &mut HostedSurface, _event: &InputEvent) -> bool = false;
        fn before_frame(
            &mut self, _id: SurfaceId, _ui: &mut HostedSurface, _gpu: &mut SharedGpuContext,
            _encoder: &mut wgpu::CommandEncoder, _screen: UiSurface, _dt: f32,
        ) -> bool = false;
        #[cfg(feature = "vello")]
        /// Encode vector layers into the same submission as the UI pass.
        fn vector_frame(&mut self, _id: SurfaceId, _ui: &mut HostedSurface, _frame: VectorFrame<'_, '_>)
            -> Result<(), HostError> = Ok(());
        fn on_actions(
            &mut self, _id: SurfaceId, _ui: &mut HostedSurface,
            _event: Option<&InputEvent>, _response: &mut InputResponse,
        ) -> Vec<HostCommand> = Vec::new();
        fn unhandled_action(&mut self, _id: SurfaceId, _action: UiAction) -> () = ();
        fn presented(&mut self, _surface: SurfaceId, _window: HostWindowId, _stats: FrameStats)
            -> Vec<HostCommand> = Vec::new();
        fn on_close(&mut self, _plan: &ClosePlan) -> Option<bool> = Some(true);
        fn restore_tab(&mut self, _id: SurfaceId) -> Option<HostedSurface> = None;
        fn pointer_clearance(&mut self, _id: SurfaceId, _ui: &HostedSurface, _point: [f32; 2])
            -> PointerClearance = PointerClearance::Unobstructed;
        fn on_error(&mut self, _window: HostWindowId, error: &str) -> () = eprintln!("Fret: {error}");
    }
}

records! {
    #[cfg(feature = "vello")]
    #[derive(Debug)]
    pub struct VectorFrame<'a, 'r> {
        pub renderer: &'a mut WgpuUiRenderer,
        pub prepass: &'a mut fret_wgpu::vello_layer::VelloPrepass<'r>,
        pub encoder: &'a mut wgpu::CommandEncoder, pub screen: UiSurface,
    }
    struct NativeWindow {
        window: Arc<Window>, surface: wgpu::Surface<'static>, config: wgpu::SurfaceConfiguration,
        pass: UiPassState, coordinates: SurfaceCoordinates, accesskit: Adapter,
        a11y: Accessibility, clipboard: Option<arboard::Clipboard>, modifiers: NativeModifiers,
        cursor: Option<PhysicalPosition<f64>>, lock: LockOwner, frame: Option<Instant>,
        prepared: Option<SurfaceId>, retiring: bool, active: Option<SurfaceId>,
        pending: Option<(SurfaceId, Option<PresentationTicket>)>,
    }
}

impl NativeWindow {
    accessors! {
        fn new(window: Arc<Window>, surface: wgpu::Surface<'static>, config: wgpu::SurfaceConfiguration,
            accesskit: Adapter, gpu: &SharedGpuContext) -> Self = {
            let size = window.inner_size();
            let coordinates = SurfaceCoordinates { pixels: [size.width, size.height], dpi: window.scale_factor(), zoom: 1.0 };
            Self {
                window, surface, config, coordinates, accesskit,
                a11y: Accessibility::default(), pass: gpu.renderer.create_pass_state(),
                clipboard: None, modifiers: NativeModifiers::default(), cursor: None, lock: LockOwner::None,
                frame: None, prepared: None, retiring: false, active: None, pending: None,
            }
        };
    }

    fn show(&mut self, surface: Option<SurfaceId>) -> Option<SurfaceId> {
        self.a11y.reset();
        self.window.set_ime_allowed(false);
        self.set_lock(LockOwner::None);
        std::mem::replace(&mut self.active, surface)
    }

    fn resize(&mut self, device: &wgpu::Device) {
        let size = self.window.inner_size();
        self.coordinates.pixels = [size.width, size.height];
        self.coordinates.dpi = self.window.scale_factor();
        self.prepared = None;
        if size.width > 0 && size.height > 0 {
            self.config.width = size.width;
            self.config.height = size.height;
            self.surface.configure(device, &self.config);
            self.window.request_redraw();
        }
    }

    fn point(&self, cursor: PhysicalPosition<f64>) -> Option<[f32; 2]> {
        let xy = [cursor.x, cursor.y];
        xy.into_iter()
            .zip(self.coordinates.pixels)
            .all(|(p, extent)| (0.0..f64::from(extent)).contains(&p))
            .then(|| self.coordinates.logical(xy))
    }

    fn pointer_lock(&mut self, request: bool) -> bool {
        if !matches!(self.lock, LockOwner::None | LockOwner::FretWidget) {
            return !request;
        }
        self.set_lock(if request {
            LockOwner::FretWidget
        } else {
            LockOwner::None
        })
    }

    fn set_lock(&mut self, owner: LockOwner) -> bool {
        if owner == self.lock {
            return true;
        }
        if self.lock != LockOwner::None && owner != LockOwner::None {
            return false;
        }
        let request = owner != LockOwner::None;
        let mode = if request {
            CursorGrabMode::Locked
        } else {
            CursorGrabMode::None
        };
        if self.window.set_cursor_grab(mode).is_err()
            && (!request
                || self
                    .window
                    .set_cursor_grab(CursorGrabMode::Confined)
                    .is_err())
        {
            return false;
        }
        self.window.set_cursor_visible(!request);
        self.lock = owner;
        true
    }

    records! {
        fn update_ime(&self, ui: &HostedSurface) {
            let focused = ui.tree.focused().filter(|&id| ui.tree.is_text_editing(id));
            self.window.set_ime_allowed(focused.is_some());
            if let Some(rect) = focused.and_then(|id| {
                let caret = ui.tree.text_edit(id)?.caret_utf16();
                ui.tree.bounds_for_range(id, caret..caret)
            }) {
                let [x, y, width, height] = [rect.x, rect.y, rect.width, rect.height]
                    .map(|value| f64::from(value) * self.coordinates.zoom);
                self.window.set_ime_cursor_area(LogicalPosition::new(x, y), LogicalSize::new(width, height));
            }
        }
    }
}

records! {
    pub struct HostSession {
        config: HostConfig, surfaces: Surfaces, windows: Windows, native: HashMap<WindowId, HostWindowId>,
        dock: Dockspace, drag: Option<DragSession>, drag_window: Option<HostWindowId>,
        floating_drag: Option<(HostWindowId, SurfaceId)>, released_drag: bool,
        instance: wgpu::Instance, gpu: Option<SharedGpuContext>,
        #[cfg(feature = "vello")]
        vectors: Option<fret_wgpu::vello_layer::VelloLayerRenderer>,
        proxy: Option<EventLoopProxy<HostEvent>>, next_window: u64, fatal: Option<HostError>,
        exiting: bool,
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

const PRIMARY: HostWindowId = HostWindowId(1);
const ROOT: SurfaceId = SurfaceId(1);
const DOCK_DRAG: DragKindId = DragKindId(u32::MAX);
const PRIMARY_DEVICE_BUTTON: u32 = if cfg!(target_os = "linux") { 1 } else { 0 };
type Windows = HashMap<HostWindowId, NativeWindow>;
type Surfaces = HashMap<SurfaceId, (HostedSurface, KeepLifecycle)>;

fn live_window(windows: &mut Windows, id: HostWindowId) -> Option<&mut NativeWindow> {
    windows.get_mut(&id).filter(|window| !window.retiring)
}

records! {
    // AppKit can keep delivering the drag to its press window. Ask it which view a new press would hit.
    #[cfg(target_os = "macos")]
    fn native_drop_target(windows: &Windows) -> Option<(HostWindowId, PhysicalPosition<f64>)> {
        use objc2_app_kit::{NSApplication, NSEvent, NSWindow};
        use objc2_foundation::MainThreadMarker;
        use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
        let main = MainThreadMarker::new()?;
        let cursor = NSEvent::mouseLocation();
        let number = NSWindow::windowNumberAtPoint_belowWindowWithWindowNumber(cursor, 0, main);
        let native = NSApplication::sharedApplication(main).windowWithWindowNumber(number)?;
        let view = native.contentView()?;
        let address = std::ptr::from_ref(&*view).cast_mut().cast();
        let (&id, window) = windows.iter().find(|(_, w)| !w.retiring && matches!(
            w.window.window_handle().map(|handle| handle.as_raw()),
            Ok(RawWindowHandle::AppKit(handle)) if handle.ns_view.as_ptr() == address,
        ))?;
        let point = view.convertPoint_fromView(native.convertPointFromScreen(cursor), None);
        let scale = window.window.scale_factor();
        let y = if view.isFlipped() { point.y } else { view.bounds().size.height - point.y };
        Some((id, PhysicalPosition::new(point.x * scale, y * scale)))
    }
    #[cfg(target_os = "windows")]
    fn native_drop_target(windows: &Windows) -> Option<(HostWindowId, PhysicalPosition<f64>)> {
        use winsafe::{GetCursorPos, HWND, prelude::Handle};
        use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
        let cursor = GetCursorPos().ok()?;
        let native = HWND::WindowFromPoint(cursor)?;
        let (&id, _) = windows.iter().find(|(_, w)| !w.retiring && matches!(
            w.window.window_handle().map(|handle| handle.as_raw()),
            Ok(RawWindowHandle::Win32(handle)) if handle.hwnd.get() == native.ptr() as isize,
        ))?;
        let point = native.ScreenToClient(cursor).ok()?;
        Some((id, PhysicalPosition::new(f64::from(point.x), f64::from(point.y))))
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    fn native_drop_target(_: &Windows) -> Option<(HostWindowId, PhysicalPosition<f64>)> { None }
}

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
    accessors! {
        pub fn new(config: HostConfig, primary: HostedSurface) -> Self = Self {
            config, surfaces: HashMap::from([(ROOT, (primary, KeepLifecycle::Keep))]),
            windows: HashMap::new(), native: HashMap::new(), dock: Dockspace::default(),
            drag: None, drag_window: None, floating_drag: None, released_drag: false,
            instance: wgpu::Instance::default(), gpu: None, proxy: None,
            #[cfg(feature = "vello")]
            vectors: None,
            next_window: 2, fatal: None, exiting: false,
        };
        fn active_mut(&mut self, id: HostWindowId) -> Option<(&mut NativeWindow, SurfaceId, &mut HostedSurface)> = {
            let window = live_window(&mut self.windows, id)?;
            let surface = window.active?;
            Some((window, surface, &mut self.surfaces.get_mut(&surface)?.0))
        };
    }

    accessors! {
        pub fn add_tab(&mut self, id: SurfaceId, ui: HostedSurface, lifecycle: KeepLifecycle) -> bool = {
            use std::collections::hash_map::Entry;
            let Entry::Vacant(entry) = self.surfaces.entry(id) else { return false; };
            entry.insert((ui, lifecycle));
            true
        };
    }

    pub fn run(mut self, mut app: impl HostApp + 'static) -> Result<(), HostError> {
        let events = EventLoop::<HostEvent>::with_user_event().build()?;
        let proxy = events.create_proxy();
        self.proxy = Some(proxy.clone());
        app.ready(proxy);
        let mut handler = Driver { session: self, app };
        events.run_app(&mut handler)?;
        handler.session.fatal.map_or(Ok(()), Err)
    }

    records! {
        fn open(
            &mut self, event_loop: &ActiveEventLoop, id: HostWindowId, config: &HostConfig,
        ) -> Result<(), HostError> {
            let attributes = Window::default_attributes().with_title(&config.title).with_visible(false)
                .with_inner_size(LogicalSize::new(config.width, config.height));
            let window = Arc::new(event_loop.create_window(attributes)?);
            let proxy = self.proxy.as_ref().expect("running host").clone();
            let accesskit = Adapter::with_event_loop_proxy(event_loop, &window, proxy.clone());
            let surface = self.instance.create_surface(window.clone()).map_err(gpu_error)?;
            if self.gpu.is_none() {
                self.gpu = Some(SharedGpuContext::new(&self.instance, &surface, proxy)?);
            }
            let gpu = self.gpu.as_ref().expect("host GPU initialized");
            let size = window.inner_size();
            let config = surface.get_default_config(&gpu.adapter, size.width.max(1), size.height.max(1))
                .ok_or_else(|| gpu_error("window surface unsupported by shared adapter"))?;
            surface.configure(&gpu.device, &config);
            self.native.insert(window.id(), id);
            self.windows.insert(
                id, NativeWindow::new(window, surface, config, accesskit, gpu),
            );
            Ok(())
        }
    }

    fn retire(&mut self, id: HostWindowId) {
        let Some(window) = live_window(&mut self.windows, id) else {
            return;
        };
        let Some(ticket) = self.dock.begin_retirement(id) else {
            return;
        };
        window.retiring = true;
        window.window.set_visible(false);
        window.set_lock(LockOwner::None);
        let proxy = self.proxy.as_ref().expect("running host").clone();
        self.gpu
            .as_ref()
            .expect("live GPU")
            .queue
            .on_submitted_work_done(move || {
                let _ = proxy.send_event(HostEvent::GpuDrained(ticket));
            });
    }

    fn shutdown(&mut self) {
        self.exiting = true;
        for (&id, window) in &mut self.windows {
            if let Some((_, Some(ticket))) = window.pending.take() {
                self.dock
                    .acknowledge(ticket, PresentationReceipt::Dropped(id));
            }
        }
        for id in self.windows.keys().copied().collect::<Vec<_>>() {
            self.dock.quiesce(id);
            self.retire(id);
        }
    }
}

struct Driver<A> {
    session: HostSession,
    app: A,
}

fn drain_actions(
    app: &mut impl HostApp,
    surface: SurfaceId,
    ui: &mut HostedSurface,
    event: Option<&InputEvent>,
    response: &mut InputResponse,
) -> Vec<HostCommand> {
    let commands = app.on_actions(surface, ui, event, response);
    for action in ui.store.drain_actions(&mut ui.tree) {
        app.unhandled_action(surface, action);
    }
    commands
}

fn gpu_error(error: impl std::fmt::Display) -> HostError {
    HostError::Gpu(error.to_string())
}

impl<A: HostApp> Driver<A> {
    fn commands(&mut self, event_loop: &ActiveEventLoop, commands: Vec<HostCommand>) {
        use HostCommand::*;
        for command in commands {
            let host = &mut self.session;
            let result = match command {
                TearOut { surface, config } => {
                    let id = HostWindowId(host.next_window);
                    host.next_window += 1;
                    self.present_at(event_loop, surface, id, Some(&config))
                }
                Dock { surface, window } => self.present_at(event_loop, surface, window, None),
                Show(surface) => {
                    let window = host.dock.window(surface).unwrap_or(PRIMARY);
                    self.present_at(event_loop, surface, window, None)
                }
                Zoom { window, factor } => {
                    if let Some(window) = live_window(&mut host.windows, window)
                        && factor.is_finite()
                    {
                        window.coordinates.zoom = factor.clamp(0.25, 4.0);
                        window.prepared = None;
                        window.window.request_redraw();
                    }
                    Ok(())
                }
                Redraw(surface) => {
                    if let Some(window) = host
                        .dock
                        .window(surface)
                        .and_then(|id| live_window(&mut host.windows, id))
                    {
                        window.window.request_redraw();
                    }
                    Ok(())
                }
                SetPointerLock { window, owner } => live_window(&mut host.windows, window)
                    .is_some_and(|window| window.set_lock(owner))
                    .then_some(())
                    .ok_or(HostError::Dock),
                Exit => {
                    host.shutdown();
                    Ok(())
                }
            };
            if let Err(error) = result {
                self.app.on_error(PRIMARY, &error.to_string());
            }
        }
    }

    records! {
        fn present_at(
            &mut self, event_loop: &ActiveEventLoop, surface: SurfaceId, id: HostWindowId,
            create: Option<&HostConfig>,
        ) -> Result<(), HostError> {
            let host = &mut self.session;
            let source = host.dock.window(surface);
            if host.exiting
                || host.windows.get(&id).map_or(create.is_none(), |w| {
                    w.retiring || matches!(w.pending, Some((_, Some(_))))
                })
                || !host.surfaces.contains_key(&surface)
                    && (source.is_none()
                        || !restore_surface(&mut self.app, &mut host.surfaces, surface))
            {
                return Err(HostError::Dock);
            }
            let transfer = (source != Some(id)).then(|| {
                    host.dock
                        .begin_presentation(surface, id).ok_or(HostError::Dock)
                })
                .transpose()?;
            if let Some(config) = create
                && let Err(error) = host.open(event_loop, id, config)
            {
                if let Some(ticket) = transfer {
                    host.dock
                        .acknowledge(ticket, PresentationReceipt::Dropped(id));
                }
                if let Some(ticket) = host.dock.begin_retirement(id) {
                    host.dock.acknowledge_retirement(ticket);
                }
                return Err(error);
            }
            let window = host.windows.get_mut(&id).ok_or(HostError::Dock)?;
            if create.is_some() {
                window.window.set_visible(true);
            }
            if window.active != Some(surface) {
                window.pending = Some((surface, transfer));
            }
            window.window.request_redraw();
            Ok(())
        }
    }

    records! {
        fn close(&mut self, event_loop: &ActiveEventLoop, plan: ClosePlan, approve: bool) {
            let decision = if approve { CloseDecision::Approve } else { CloseDecision::Reject };
            let Some(CloseOutcome::Approved(surfaces)) = self.session.dock.resolve_close(&plan, decision)
            else { return; };
            for surface in surfaces { self.suspend(event_loop, surface, true); }
            if plan.window() == PRIMARY { self.session.shutdown(); }
            else { self.session.retire(plan.window()); }
        }
        fn suspend(&mut self, event_loop: &ActiveEventLoop, surface: SurfaceId, closed: bool) {
            if let Some((ui, lifecycle)) = self.session.surfaces.get_mut(&surface) {
                ui.suspend();
                let commands = drain_actions(&mut self.app, surface, ui, None, &mut InputResponse::default());
                let lifecycle = if closed { KeepLifecycle::Destroy } else { *lifecycle };
                match lifecycle {
                    KeepLifecycle::Release => ui.list = DrawList::new(),
                    KeepLifecycle::Destroy => { self.session.surfaces.remove(&surface); }
                    KeepLifecycle::Keep => {}
                }
                self.commands(event_loop, commands);
            }
        }
    }

    records! {
        fn settle_frame(&mut self, event_loop: &ActiveEventLoop, id: HostWindowId, surface: SurfaceId) {
            let pending = self.session.windows.get_mut(&id).and_then(|w| w.pending.take());
            if let Some((_, ticket)) = pending {
                let moved = ticket.and_then(|ticket| {
                    self.session.dock.acknowledge(ticket, PresentationReceipt::Presented(id))
                });
                if ticket.is_some() && moved.is_none() {
                    return;
                }
                let window = self.session.windows.get_mut(&id).expect("presented window");
                let previous = window.show(Some(surface));
                if let Some(previous) = previous.filter(|&old| old != surface) {
                    self.suspend(event_loop, previous, false);
                }
                if let Some(PresentationOutcome::Presented { bindings, .. }) = moved {
                    let host = &mut self.session;
                    for binding in bindings {
                        let Some(source) = binding.source else { continue; };
                        if let Some(window) = live_window(&mut host.windows, source)
                            && window.active == Some(binding.surface)
                        {
                            window.show(None);
                            let next = host.dock.surfaces(source).find(|&next| restore_surface(&mut self.app, &mut host.surfaces, next));
                            window.pending = next.map(|next| (next, None));
                            if next.is_some() {
                                window.window.request_redraw();
                            }
                        }
                        if host.drag_window == Some(source) {
                            host.drag_window = Some(id);
                        }
                        if source != PRIMARY && host.dock.surfaces(source).next().is_none() {
                            host.retire(source);
                        }
                    }
                }
                if let Some((ui, _)) = self.session.surfaces.get_mut(&surface)
                    && let Some(focus) = ui.focused.take()
                {
                    ui.tree.set_focus(Some(focus));
                }
            }
        }
    }

    records! {
        fn drop_frame(&mut self, id: HostWindowId) {
            let host = &mut self.session;
            let Some((surface, ticket)) = host.windows.get_mut(&id).and_then(|w| w.pending.take())
            else { return; };
            if let Some(ticket) = ticket {
                host.dock.acknowledge(ticket, PresentationReceipt::Dropped(id));
            }
            for (&key, window) in &mut host.windows {
                if !window.retiring && (key == id || window.active == Some(surface)) {
                    window.prepared = None;
                    if window.active.is_some() { window.window.request_redraw(); }
                }
            }
            if !host.dock.is_admitted(id) { host.retire(id); }
        }
    }

    records! {
        fn redraw(&mut self, event_loop: &ActiveEventLoop, id: HostWindowId) -> Result<(), HostError> {
            use wgpu::CurrentSurfaceTexture as Acquire;
            let host = &mut self.session;
            let (Some(window), Some(gpu)) = (live_window(&mut host.windows, id), host.gpu.as_mut())
            else {
                return Ok(());
            };
            if window.coordinates.pixels.contains(&0) {
                return Ok(());
            }
            let Some(surface) = window.pending.map(|(id, _)| id).or(window.active) else {
                return Ok(());
            };
            let (frame, suboptimal) = match window.surface.get_current_texture() {
                Acquire::Success(frame) => (frame, false),
                Acquire::Suboptimal(frame) => (frame, true),
                Acquire::Timeout => {
                    window.window.request_redraw();
                    return Ok(());
                }
                Acquire::Occluded => return Ok(()),
                Acquire::Outdated => {
                    window.resize(&gpu.device);
                    return Ok(());
                }
                Acquire::Lost => {
                    window.surface = host
                        .instance
                        .create_surface(window.window.clone())
                        .map_err(gpu_error)?;
                    window.resize(&gpu.device);
                    return Ok(());
                }
                Acquire::Validation => return Err(gpu_error("invalid surface configuration")),
            };
            let (ui, _) = host.surfaces.get_mut(&surface).ok_or(HostError::Dock)?;
            let validation = window.pending.is_some().then(|| gpu.device.push_error_scope(wgpu::ErrorFilter::Validation));
            let now = Instant::now();
            let dt = window.frame.replace(now).map_or(0.0, |then| (now - then).as_secs_f32().min(0.1));
            let mut encoder = gpu.device.create_command_encoder(&Default::default());
            let screen = window.coordinates.surface();
            if window.prepared != Some(surface) {
                ui.layout(screen);
            }
            let continuous = self.app.before_frame(surface, ui, gpu, &mut encoder, screen, dt);
            #[cfg(feature = "vello")]
            let mut prepass = host.vectors.get_or_insert_with(|| {
                fret_wgpu::vello_layer::VelloLayerRenderer::new(&gpu.device, &gpu.queue)
            }).begin_prepass();
            #[cfg(feature = "vello")]
            self.app.vector_frame(surface, ui, VectorFrame {
                renderer: &mut gpu.renderer, prepass: &mut prepass, encoder: &mut encoder, screen,
            })?;
            let animated = ui.tree.tick_animations(dt);
            ui.store.flush(&mut ui.tree);
            let font_revision = ui.text.font_db_rev();
            if ui.font_revision != font_revision {
                ui.font_ids.clear();
                ui.font_revision = font_revision;
                window.prepared = None;
            }
            let paint_dirty = fret_core::DirtyFlags::PAINT | fret_core::DirtyFlags::LAYOUT;
            if window.prepared != Some(surface)
                || ui.tree.dirty_nodes().iter().any(|&id| ui.tree.dirty_flags(id).intersects(paint_dirty))
            {
                ui.layout(screen);
                extract_draw_list(&ui.tree, ui.root, &mut ui.text, screen.scale_factor(), &mut ui.list);
                // The same logical surface may render in a staged destination before it commits.
                gpu.prepare(ui, window)?;
                window.prepared = Some(surface);
                ui.tree.clear_dirty();
            }
            let view = frame.texture.create_view(&Default::default());
            {
                let (width, height) = screen.logical_size();
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &view, resolve_target: None, depth_slice: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store,
                        },
                    })],
                    ..Default::default()
                });
                gpu.renderer.render(&window.pass, &mut pass, ortho_projection(width, height));
            }
            let _submission = gpu.queue.submit([encoder.finish()]);
            if let Some(scope) = validation
                && let Some(error) = pollster::block_on(scope.pop())
            {
                return Err(gpu_error(error));
            }
            #[cfg(feature = "vello")]
            prepass.submitted(&_submission);
            window.window.pre_present_notify();
            gpu.queue.present(frame);
            let stats = ui.frame_stats;
            if suboptimal {
                window.resize(&gpu.device);
            }
            if continuous || animated {
                window.window.request_redraw();
            }
            self.settle_frame(event_loop, id, surface);
            self.refresh_native(id);
            let commands = self.app.presented(surface, id, stats);
            self.commands(event_loop, commands);
            Ok(())
        }
    }

    records! {
        fn refresh_native(&mut self, id: HostWindowId) {
            if let Some((window, _, ui)) = self.session.active_mut(id) {
                window.update_ime(ui);
                window.a11y.publish(
                    &mut window.accesskit, &mut ui.tree, ui.root, &ui.text,
                    window.coordinates.scale(), ui.tree_id,
                );
            }
        }
    }

    records! {
        fn actions(
            &mut self, event_loop: &ActiveEventLoop, id: HostWindowId, event: Option<&InputEvent>,
            mut response: InputResponse,
        ) -> InputResponse {
            let Some((window, surface, ui)) = self.session.active_mut(id)
            else { return InputResponse::default(); };
            let mut commands = drain_actions(&mut self.app, surface, ui, event, &mut response);
            if response
                .pointer_lock.is_some_and(|lock| !window.pointer_lock(lock))
            {
                let event = InputEvent::PointerCancel { id: PointerId::Mouse, };
                response = ui.widgets.dispatch_input(&mut ui.tree, ui.root, event);
                commands.extend(drain_actions(
                    &mut self.app, surface, ui, None, &mut response,
                ));
            }
            if matches!(
                event,
                Some(
                    InputEvent::PointerMove { .. }
                        | InputEvent::PointerDown { .. }
                        | InputEvent::PointerUp { .. }
                )
            ) {
                window.window.set_cursor(cursor_icon(response.cursor));
            }
            window.window.request_redraw();
            response.accepts_text &= response.target == ui.tree.focused();
            self.commands(event_loop, commands);
            response
        }
    }

    records! {
        fn dispatch(
            &mut self, event_loop: &ActiveEventLoop, id: HostWindowId, event: InputEvent,
        ) -> InputResponse {
            let Some((window, surface, ui)) = self.session.active_mut(id)
            else { return InputResponse::default(); };
            if self.app.intercept_input(surface, ui, &event) {
                window.window.request_redraw();
                return InputResponse { consumed: true, ..Default::default() };
            }
            let response = if clipboard(window, ui, &event) {
                InputResponse { consumed: true, ..Default::default() }
            } else {
                ui.widgets.dispatch_input(&mut ui.tree, ui.root, event.clone())
            };
            if let Some(drag) = ui
                .tree.drag_session().filter(|drag| drag.pointer() == PointerId::Mouse)
            {
                let floating = id != PRIMARY
                    && drag.payload().kind == DOCK_DRAG
                    && drag.payload().handle == surface.0;
            if self.session.drag_window.replace(id).is_none() { event_loop.listen_device_events(DeviceEvents::Always); }
                if floating {
                    self.detach_drag(id);
                }
            } else if self.session.drag_window == Some(id) {
                self.session.drag_window = None;
            }
            self.actions(event_loop, id, Some(&event), response)
        }
    }

    records! {
        fn detach_drag(&mut self, id: HostWindowId) {
            let host = &mut self.session;
            if host.drag_window != Some(id) { return; }
            let Some((window, surface, ui)) = host.active_mut(id) else { return; };
            let drag = ui.tree.take_drag_session();
            window.window.request_redraw();
            host.drag_window = None;
            if id != PRIMARY && drag.as_ref().is_some_and(|drag| {
                drag.payload().kind == DOCK_DRAG && drag.payload().handle == surface.0
            }) {
                host.floating_drag = Some((id, surface));
                host.passthrough(id, true);
            } else {
                host.drag = drag.filter(|drag| drag.payload().kind != DOCK_DRAG);
            }
        }
        // Native hit proof and in-client bounds are both required during a transfer.
        fn drag_destination(&mut self, id: HostWindowId, cursor: PhysicalPosition<f64>) -> Option<[f32; 2]> {
            let host = &self.session;
            let window = host.windows.get(&id)?;
            let point = window.point(cursor)?;
            let surface = window.active?;
            let (ui, _) = host.surfaces.get(&surface)?;
            if ui.tree.layers().top_overlay().is_some() || window.lock != LockOwner::None { return None; }
            let clearance = self.app.pointer_clearance(surface, ui, point);
            let destination = match host.floating_drag {
                Some((source, _)) => host.dock.destination_through(source, surface, clearance),
                None => host.dock.destination(surface, clearance),
            };
            (destination == Some(id)).then_some(point)
        }
    }

    fn mouse(&mut self, event_loop: &ActiveEventLoop, id: HostWindowId, event: Mouse) {
        let Some(window) = self.session.windows.get(&id) else {
            return;
        };
        let released = matches!(event, Mouse::Up(PointerButton::Primary));
        if let Some((source, surface)) = self.session.floating_drag {
            if released {
                let hit = if source == id {
                    native_drop_target(&self.session.windows)
                } else {
                    window.cursor.map(|cursor| (id, cursor))
                };
                self.drop_floating(event_loop, source, surface, hit);
            }
            return;
        }
        let Some(cursor) = window.cursor else {
            if released {
                self.cancel_drag(event_loop);
            }
            return;
        };
        let mut point = window.coordinates.logical([cursor.x, cursor.y]);
        if (self.session.drag.is_some() || self.session.drag_window.is_some())
            && matches!(event, Mouse::Move(_) | Mouse::Up(PointerButton::Primary))
        {
            let hit = if self.session.drag_window == Some(id) {
                Some(point)
            } else {
                self.drag_destination(id, cursor)
            };
            if let Some(owner) = self.session.drag_window
                && owner != id
            {
                self.detach_drag(owner);
            }
            let Some(hit) = hit else {
                if released {
                    self.cancel_drag(event_loop);
                }
                return;
            };
            if let Some(drag) = self.session.drag.take() {
                let Some((_, _, ui)) = self.session.active_mut(id) else {
                    return;
                };
                if let Err(drag) = ui.tree.resume_drag_session(drag, hit) {
                    self.session.drag = Some(drag);
                    return;
                }
                self.session.drag_window = Some(id);
            }
            point = hit;
        }
        self.dispatch(event_loop, id, event.at(PointerId::Mouse, point));
        if released {
            self.cancel_drag(event_loop);
        }
    }

    records! {
        fn drop_floating(&mut self, event_loop: &ActiveEventLoop, source: HostWindowId, surface: SurfaceId,
            hit: Option<(HostWindowId, PhysicalPosition<f64>)>) {
            let hit = hit.filter(|&(id, cursor)| source != id && self.drag_destination(id, cursor).is_some());
            self.cancel_drag(event_loop);
            if let Some((id, _)) = hit && let Err(error) = self.present_at(event_loop, surface, id, None) {
                self.app.on_error(id, &error.to_string());
            }
        }
    }

    records! {
        fn cancel_drag(&mut self, event_loop: &ActiveEventLoop) {
            let host = &mut self.session;
            host.drag = None;
            host.released_drag = false;
            let id = host.drag_window.take();
            if let Some((window, _)) = host.floating_drag.take() { host.passthrough(window, false); }
            event_loop.listen_device_events(DeviceEvents::WhenFocused);
            if let Some(id) = id {
                self.dispatch(event_loop, id, InputEvent::PointerCancel { id: PointerId::Mouse });
            }
        }
    }
}

impl HostSession {
    fn passthrough(&mut self, id: HostWindowId, enabled: bool) {
        let Some(window) = self.windows.get(&id) else {
            return;
        };
        let Some(effect) = self.dock.set_pointer_passthrough(id, enabled) else {
            return;
        };
        let ack = if window.window.set_cursor_hittest(!effect.enabled()).is_ok() {
            PointerPassthroughAck::Applied
        } else {
            PointerPassthroughAck::Failed
        };
        self.dock.acknowledge_pointer_passthrough(effect, ack);
    }
}

impl<A: HostApp> ApplicationHandler<HostEvent> for Driver<A> {
    records! {
        fn resumed(&mut self, event_loop: &ActiveEventLoop) {
            if self.session.gpu.is_some() {
                return;
            }
            let config = self.session.config.clone();
            let result = self.session.open(event_loop, PRIMARY, &config);
            if let Err(error) = result {
                self.session.fatal = Some(error);
                event_loop.exit();
                return;
            }
            self.session.dock.register(ROOT, PRIMARY);
            let window = self.session.windows.get_mut(&PRIMARY).expect("primary window");
            window.active = Some(ROOT);
            window.window.set_visible(true);
            window.window.request_redraw();
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: HostEvent) {
        match event {
            HostEvent::Accessibility(event) => {
                let Some(&id) = self.session.native.get(&event.window_id) else {
                    return;
                };
                let Some(window) = live_window(&mut self.session.windows, id) else {
                    return;
                };
                match event.window_event {
                    AccessEventKind::InitialTreeRequested => {
                        window.a11y.set_active(true);
                        window.window.request_redraw();
                    }
                    AccessEventKind::AccessibilityDeactivated => window.a11y.set_active(false),
                    AccessEventKind::ActionRequested(request) => {
                        let Some((ui, _)) = window
                            .active
                            .and_then(|surface| self.session.surfaces.get_mut(&surface))
                        else {
                            return;
                        };
                        let handled = match window.a11y.action(&mut ui.tree, request) {
                            ActionResult::Ignored => false,
                            ActionResult::Handled => true,
                            ActionResult::Widget {
                                id,
                                action,
                                numeric,
                            } => ui.widgets.run_semantic_action(
                                &mut ui.tree,
                                ui.root,
                                id,
                                action,
                                numeric,
                            ),
                        };
                        if handled {
                            self.actions(event_loop, id, None, InputResponse::default());
                        }
                    }
                }
            }
            HostEvent::Commands(commands) => self.commands(event_loop, commands),
            HostEvent::ResolveClose { plan, approve } => self.close(event_loop, plan, approve),
            HostEvent::GpuDrained(ticket) => {
                if self.session.dock.acknowledge_retirement(ticket)
                    && let Some(window) = self.session.windows.remove(&ticket.window())
                {
                    self.session.native.remove(&window.window.id());
                }
            }
            HostEvent::GpuError(error) => {
                for &id in self.session.windows.keys() {
                    self.app.on_error(id, &error);
                }
            }
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, native: WindowId, event: WindowEvent) {
        let Some(&id) = self.session.native.get(&native) else {
            return;
        };
        let Some(window) = live_window(&mut self.session.windows, id) else {
            return;
        };
        window.accesskit.process_event(&window.window, &event);
        match event {
            WindowEvent::RedrawRequested => {
                if let Err(error) = self.redraw(event_loop, id) {
                    self.drop_frame(id);
                    self.app.on_error(id, &error.to_string());
                }
            }
            WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => {
                window.resize(&self.session.gpu.as_ref().expect("window GPU").device);
            }
            WindowEvent::Occluded(false) => window.window.request_redraw(),
            WindowEvent::CloseRequested => {
                if let Some(plan) = self.session.dock.request_close(id) {
                    if let Some(decision) = self.app.on_close(&plan) {
                        self.close(event_loop, plan, decision);
                    }
                } else if !self.session.dock.is_admitted(id) {
                    self.drop_frame(id);
                }
            }
            WindowEvent::Focused(focused) => {
                if !focused {
                    window.modifiers = NativeModifiers::default();
                    window.set_lock(LockOwner::None);
                    self.detach_drag(id);
                }
                self.dispatch(event_loop, id, InputEvent::WindowFocus(focused));
            }
            WindowEvent::CursorMoved { position, .. } => {
                let prior = window.cursor.replace(position).unwrap_or(position);
                let delta = window
                    .coordinates
                    .logical([position.x - prior.x, position.y - prior.y]);
                if window.lock == LockOwner::None {
                    self.mouse(event_loop, id, Mouse::Move(delta));
                }
            }
            WindowEvent::CursorLeft { .. } => {
                if window.lock != LockOwner::None {
                    return;
                }
                if self.session.drag_window == Some(id) {
                    window.cursor = None;
                    self.detach_drag(id);
                } else if window
                    .active
                    .and_then(|surface| self.session.surfaces.get(&surface))
                    .is_none_or(|(ui, _)| ui.tree.pointer_capture(PointerId::Mouse).is_none())
                {
                    window.cursor = None;
                    self.dispatch(
                        event_loop,
                        id,
                        Mouse::Move([0.0; 2]).at(PointerId::Mouse, [-f32::MAX; 2]),
                    );
                }
            }
            WindowEvent::MouseInput { state, button, .. } => {
                self.mouse(event_loop, id, mouse_button(button, state))
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let delta = match delta {
                    MouseScrollDelta::LineDelta(x, y) => [-x * 24.0, -y * 24.0],
                    MouseScrollDelta::PixelDelta(pos) => {
                        window.coordinates.logical([-pos.x, -pos.y])
                    }
                };
                if window
                    .cursor
                    .and_then(|cursor| window.point(cursor))
                    .is_some()
                {
                    self.mouse(event_loop, id, Mouse::Wheel(delta));
                }
            }
            WindowEvent::Touch(touch) => {
                let event = touch_input(window.coordinates, touch);
                self.dispatch(event_loop, id, event);
            }
            WindowEvent::ModifiersChanged(modifiers) => window.modifiers = modifiers,
            WindowEvent::KeyboardInput { event, .. } => {
                let modifiers = window.modifiers;
                if event.state == ElementState::Pressed
                    && matches!(event.logical_key, Key::Named(NamedKey::Escape))
                {
                    self.cancel_drag(event_loop);
                }
                NativeKey::from_winit(&event, modifiers)
                    .dispatch(|event| self.dispatch(event_loop, id, event));
            }
            WindowEvent::Ime(ime) => {
                if let Some(event) = ime_input(ime) {
                    self.dispatch(event_loop, id, event);
                }
            }
            _ => {}
        }
    }

    records! {
        fn device_event(&mut self, event_loop: &ActiveEventLoop, _: DeviceId, event: DeviceEvent) {
            if let DeviceEvent::Button { button: PRIMARY_DEVICE_BUTTON, state: ElementState::Released } = event {
                // A native window can receive the same release later in this event batch.
                self.session.released_drag = true;
            }
            let DeviceEvent::MouseMotion { delta: (x, y) } = event else { return; };
            let Some((&id, window)) = self.session.windows.iter().find(|(_, w)| w.lock != LockOwner::None)
            else { return; };
            let Some(cursor) = window.cursor else { return; };
            let point = window.coordinates.logical([cursor.x, cursor.y]);
            let movement =
                Mouse::Move(window.coordinates.logical([x, y])).at(PointerId::Mouse, point);
            if window.lock == LockOwner::FretWidget {
                self.dispatch(event_loop, id, movement);
            } else {
                self.actions(event_loop, id, Some(&movement), InputResponse::default());
            }
        }
        fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
            let host = &self.session;
            let dragging = host.drag_window.is_some() || host.drag.is_some() || host.floating_drag.is_some();
            if host.released_drag && let Some((source, surface)) = host.floating_drag {
                self.drop_floating(event_loop, source, surface, native_drop_target(&host.windows));
            } else if dragging && (host.released_drag || !host.windows.values().any(|w| !w.retiring && w.window.has_focus())) {
                self.cancel_drag(event_loop);
            }
            let host = &mut self.session;
            host.released_drag = false;
            if host.exiting && host.windows.is_empty() {
                event_loop.exit();
                return;
            }
            if let Some(gpu) = &host.gpu {
                let _ = gpu.device.poll(wgpu::PollType::Poll);
            }
            let draining = host.windows.values().any(|window| window.retiring);
            event_loop.set_control_flow(if draining {
                ControlFlow::WaitUntil(Instant::now() + Duration::from_millis(4))
            } else { ControlFlow::Wait });
        }
    }
}

accessors! {
    fn cursor_icon(icon: CursorIcon) -> WinitCursor = match icon {
        CursorIcon::Default => WinitCursor::Default, CursorIcon::Pointer => WinitCursor::Pointer,
        CursorIcon::Text => WinitCursor::Text, CursorIcon::Crosshair => WinitCursor::Crosshair,
        CursorIcon::Grab => WinitCursor::Grab, CursorIcon::Grabbing => WinitCursor::Grabbing,
    };
    fn mouse_button(button: MouseButton, state: ElementState) -> Mouse = {
        let button = match button {
            MouseButton::Left => PointerButton::Primary, MouseButton::Right => PointerButton::Secondary,
            MouseButton::Middle => PointerButton::Middle, MouseButton::Back => PointerButton::Other(4),
            MouseButton::Forward => PointerButton::Other(5), MouseButton::Other(key) => PointerButton::Other(key),
        };
        if state == ElementState::Pressed { Mouse::Down(button) } else { Mouse::Up(button) }
    };
    fn touch_input(coordinates: SurfaceCoordinates, touch: Touch) -> InputEvent = {
        let pointer = PointerId::Touch(touch.id);
        let point = coordinates.logical([touch.location.x, touch.location.y]);
        let button = PointerButton::Primary;
        match touch.phase {
            TouchPhase::Started => Mouse::Down(button).at(pointer, point),
            TouchPhase::Moved => Mouse::Move([0.0; 2]).at(pointer, point),
            TouchPhase::Ended => Mouse::Up(button).at(pointer, point),
            TouchPhase::Cancelled => InputEvent::PointerCancel { id: pointer },
        }
    };
    fn ime_input(ime: Ime) -> Option<InputEvent> = Some(match ime {
        Ime::Preedit(text, range) => {
            let units = |byte| text.get(..byte).map(|text| text.encode_utf16().count());
            let selection_utf16 = range.and_then(|(a, b)| Some(units(a)?..units(b)?));
            InputEvent::ImePreedit { text: text.into(), selection_utf16 }
        }
        Ime::Commit(text) => InputEvent::TextCommit(text.into()),
        Ime::Disabled => InputEvent::ImePreedit { text: Default::default(), selection_utf16: None },
        Ime::Enabled => return None,
    });
}

records! {
    fn clipboard(window: &mut NativeWindow, ui: &mut HostedSurface, event: &InputEvent) -> bool {
        use fret_core::{ChangeSource, semantics::SemanticsFlags};
        let InputEvent::KeyDown { stroke: KeyStroke { key: KeyCode::Character(key), modifiers }, repeat: false } = event
        else { return false; };
        if !(modifiers.ctrl || modifiers.meta) || modifiers.alt { return false; }
        let Some(id) = ui.tree.focused().filter(|&id| ui.tree.is_text_editing(id))
        else { return false; };
        if ui.tree.marked_range_utf16(id).is_some() { return true; }
        let cut = key.eq_ignore_ascii_case("x");
        let paste = key.eq_ignore_ascii_case("v");
        if !cut && !paste && !key.eq_ignore_ascii_case("c") { return false; }
        if window.clipboard.is_none() { window.clipboard = arboard::Clipboard::new().ok(); }
        let (Some(clipboard), Some(range)) = (&mut window.clipboard, ui.tree.selected_range_utf16(id))
        else { return true; };
        let replacement = if paste {
            clipboard.get_text().ok()
        } else if !ui.tree.semantic_flags(id).contains(SemanticsFlags::SECRET)
            && let Some(text) = ui.tree.text_for_range(id, range.clone()).filter(|text| !text.is_empty())
        {
            (clipboard.set_text(text).is_ok() && cut).then(String::new)
        } else { None };
        if let Some(text) = replacement {
            ui.tree.replace_text_in_range_utf16(id, range, &text, ChangeSource::Keyboard);
        }
        true
    }
}

records! {
    /// Winit's logical key and committed character data, also usable by headless drivers.
    #[derive(Debug)]
    pub struct NativeKey<'a> {
        pub key: &'a Key, pub state: ElementState, pub repeat: bool, pub text: Option<&'a str>,
        pub modifiers: Modifiers, pub alt_graph: bool,
    }
}

impl NativeKey<'_> {
    accessors! {
        fn from_winit(event: &KeyEvent, modifiers: NativeModifiers) -> NativeKey<'_> = {
            let state = modifiers.state();
            NativeKey {
                key: &event.logical_key, state: event.state, repeat: event.repeat, text: event.text.as_deref(),
                modifiers: Modifiers { shift: state.shift_key(), ctrl: state.control_key(), alt: state.alt_key(), meta: state.super_key() },
                alt_graph: !cfg!(target_os = "macos") && state.alt_key() && modifiers.ralt_state() == ModifiersKeyState::Pressed,
            }
        };
    }

    records! {
        /// Routes the key command before offering its printable text to a focused editor.
        pub fn dispatch(mut self, mut send: impl FnMut(InputEvent) -> InputResponse) {
            if self.alt_graph {
                self.modifiers.ctrl = false;
            }
            let Some(key) =
                key(self.key).or_else(|| self.text.map(|text| KeyCode::Character(text.into())))
            else {
                return;
            };
            let stroke = KeyStroke { key, modifiers: self.modifiers, };
            if self.state == ElementState::Released {
                send(InputEvent::KeyUp { stroke });
                return;
            }
            let response = send(InputEvent::KeyDown { stroke, repeat: self.repeat, });
            if response.accepts_text
                && !(self.modifiers.ctrl || self.modifiers.meta)
                && let Some(text) = self.text.filter(|text| !text.chars().all(char::is_control))
            {
                let text = if text.chars().any(char::is_control) {
                    text.chars()
                        .filter(|ch| !ch.is_control()).collect::<String>().into()
                } else {
                    text.into()
                };
                send(InputEvent::TextCommit(text));
            }
        }
    }
}

records! {
    fn key(key: &Key) -> Option<KeyCode> {
        use fret_core::NavDirection::*;
        use KeyCode as K;
        let key = match key {
            Key::Character(text) => return Some(K::Character(text.as_str().into())),
            Key::Named(key) => key,
            _ => return None,
        };
        Some(match key {
            NamedKey::Enter => K::Enter, NamedKey::Escape => K::Escape, NamedKey::Tab => K::Tab,
            NamedKey::Space => K::Space, NamedKey::Backspace => K::Backspace, NamedKey::Delete => K::Delete,
            NamedKey::Home => K::Home, NamedKey::End => K::End,
            NamedKey::PageUp => K::PageUp, NamedKey::PageDown => K::PageDown,
            NamedKey::ArrowUp => K::Arrow(Up), NamedKey::ArrowDown => K::Arrow(Down),
            NamedKey::ArrowLeft => K::Arrow(Left), NamedKey::ArrowRight => K::Arrow(Right),
            NamedKey::F1 => K::Function(1), NamedKey::F2 => K::Function(2), NamedKey::F3 => K::Function(3),
            NamedKey::F4 => K::Function(4), NamedKey::F5 => K::Function(5), NamedKey::F6 => K::Function(6),
            NamedKey::F7 => K::Function(7), NamedKey::F8 => K::Function(8), NamedKey::F9 => K::Function(9),
            NamedKey::F10 => K::Function(10), NamedKey::F11 => K::Function(11), NamedKey::F12 => K::Function(12),
            NamedKey::Shift | NamedKey::Control | NamedKey::Alt | NamedKey::Super | NamedKey::Meta => K::Modifier,
            _ => return None,
        })
    }
}
