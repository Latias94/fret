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
    input::{CursorIcon, DragSession, KeyCode, KeyStroke, Modifiers, PointerPhase as Mouse},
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
        DeviceEvent, DeviceId, ElementState, Ime, MouseButton, MouseScrollDelta, TouchPhase,
        WindowEvent,
    },
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy},
    keyboard::{Key, NamedKey},
    window::{CursorGrabMode, Window, WindowId},
};

use crate::{
    a11y::{Accessibility, ActionResult},
    dock::{
        CloseDecision, CloseOutcome, ClosePlan, Dockspace, HostWindowId, PointerClearance,
        PointerPassthroughAck, PresentationOutcome, PresentationReceipt, PresentationTicket,
        RetirementTicket, SurfaceId,
    },
};

#[derive(Debug, Clone)]
pub struct HostConfig {
    pub title: String,
    pub width: u32,
    pub height: u32,
}

impl Default for HostConfig {
    fn default() -> Self {
        Self {
            title: "Fret".into(),
            width: 1280,
            height: 720,
        }
    }
}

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
    #[error("dock transaction was rejected")]
    Dock,
}

/// The last device error, shared by every window on this device.
#[derive(Debug, Default)]
pub struct DeviceErrorState(Mutex<Option<Arc<str>>>);

impl DeviceErrorState {
    pub fn latest(&self) -> Option<Arc<str>> {
        self.0.lock().ok()?.clone()
    }
}

#[derive(Debug)]
pub struct SharedGpuContext {
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub renderer: WgpuUiRenderer,
    pub errors: Arc<DeviceErrorState>,
    adapter: wgpu::Adapter,
    fonts: Vec<GlyphFont>,
}

impl SharedGpuContext {
    fn new(
        instance: &wgpu::Instance,
        surface: &wgpu::Surface<'_>,
        wake: EventLoopProxy<HostEvent>,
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
            renderer: WgpuUiRenderer::new(&device),
            device,
            queue,
            adapter,
            errors,
            fonts: Vec::new(),
        })
    }

    fn prepare(
        &mut self,
        ui: &mut HostedSurface,
        window: &mut NativeWindow,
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
                let font = ui
                    .text
                    .font(local)
                    .ok_or(fret_wgpu::RenderError::MissingFont(local))?;
                let index = self
                    .fonts
                    .iter()
                    .position(|known| {
                        known.face.data.id() == font.face.data.id()
                            && known.face.index == font.face.index
                            && known.normalized_coords == font.normalized_coords
                            && known.synthesis == font.synthesis
                    })
                    .unwrap_or_else(|| {
                        self.fonts.push(font.clone());
                        self.fonts.len() - 1
                    });
                let id = u32::try_from(index).map_err(gpu_error)?;
                ui.font_ids[local as usize] = Some(id);
                id
            };
            glyph.key.font_id = global;
        }
        ui.frame_stats = self.renderer.prepare_with_fonts(
            &mut window.pass,
            &self.queue,
            &ui.list,
            PassTargetKey {
                color_format: window.config.format,
                depth_format: None,
                sample_count: 1,
            },
            window.coordinates.surface(),
            |id| {
                self.fonts.get(id as usize).map(|font| FontSource {
                    data: font.face.data.data(),
                    index: font.face.index,
                    normalized_coords: &font.normalized_coords,
                    embolden: font.synthesis.embolden(),
                    skew_degrees: font.synthesis.skew(),
                })
            },
        )?;
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SurfaceCoordinates {
    pub pixels: [u32; 2],
    pub dpi: f64,
    pub zoom: f64,
}

impl SurfaceCoordinates {
    pub fn scale(self) -> f64 {
        self.dpi * self.zoom
    }
    pub fn logical(self, [x, y]: [f64; 2]) -> [f32; 2] {
        [(x / self.scale()) as f32, (y / self.scale()) as f32]
    }
    pub fn surface(self) -> UiSurface {
        let [width, height] = self.logical(self.pixels.map(f64::from));
        UiSurface::ScreenOverlay {
            width,
            height,
            scale_factor: self.scale() as f32,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum LockOwner {
    #[default]
    None,
    EngineFpsLook,
    EngineCameraOrbit,
    FretWidget,
}

/// Logical surface state survives a window move. GPU pass state belongs to the native window.
#[derive(Debug)]
pub struct HostedSurface {
    pub tree: UiTree,
    pub store: DataStore,
    pub widgets: Widgets,
    pub root: NodeId,
    pub text: TextLayoutCache,
    pub frame_stats: FrameStats,
    list: DrawList,
    font_ids: Vec<Option<u32>>,
    font_revision: u64,
    focused: Option<NodeId>,
    tree_id: TreeId,
}

impl HostedSurface {
    pub fn new(tree: UiTree, store: DataStore, widgets: Widgets, root: NodeId) -> Self {
        Self {
            tree,
            store,
            widgets,
            root,
            text: TextLayoutCache::new(),
            frame_stats: FrameStats::default(),
            list: DrawList::with_capacity(256, 1024),
            font_ids: Vec::new(),
            font_revision: 0,
            focused: None,
            tree_id: TreeId(uuid::Uuid::new_v4()),
        }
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
}

#[derive(Debug)]
pub enum HostCommand {
    TearOut {
        surface: SurfaceId,
        config: HostConfig,
    },
    Dock {
        surface: SurfaceId,
        window: HostWindowId,
    },
    Show(SurfaceId),
    Zoom {
        window: HostWindowId,
        factor: f64,
    },
    Redraw(SurfaceId),
    SetPointerLock {
        window: HostWindowId,
        owner: LockOwner,
    },
    Exit,
}

#[derive(Debug)]
pub enum HostEvent {
    Accessibility(AccessEvent),
    GpuError(Arc<str>),
    Commands(Vec<HostCommand>),
    GpuDrained(RetirementTicket),
    ResolveClose { plan: ClosePlan, approve: bool },
}

impl From<AccessEvent> for HostEvent {
    fn from(event: AccessEvent) -> Self {
        Self::Accessibility(event)
    }
}

pub trait HostApp {
    fn ready(&mut self, _proxy: EventLoopProxy<HostEvent>) {}
    fn before_frame(
        &mut self,
        _id: SurfaceId,
        _ui: &mut HostedSurface,
        _gpu: &mut SharedGpuContext,
        _encoder: &mut wgpu::CommandEncoder,
        _dt: f32,
    ) -> bool {
        false
    }
    fn on_actions(
        &mut self,
        _id: SurfaceId,
        _ui: &mut HostedSurface,
        _event: Option<&InputEvent>,
        _response: &mut InputResponse,
    ) -> Vec<HostCommand> {
        Vec::new()
    }
    fn unhandled_action(&mut self, _id: SurfaceId, _action: UiAction) {}
    fn presented(
        &mut self,
        _surface: SurfaceId,
        _window: HostWindowId,
        _stats: FrameStats,
    ) -> Vec<HostCommand> {
        Vec::new()
    }
    fn on_close(&mut self, _plan: &ClosePlan) -> Option<bool> {
        Some(true)
    }
    fn restore_tab(&mut self, _id: SurfaceId) -> Option<HostedSurface> {
        None
    }
    fn pointer_clearance(
        &mut self,
        _id: SurfaceId,
        _ui: &HostedSurface,
        _point: [f32; 2],
    ) -> PointerClearance {
        PointerClearance::Unobstructed
    }
    fn on_error(&mut self, _window: HostWindowId, error: &str) {
        eprintln!("Fret: {error}");
    }
}

struct NativeWindow {
    window: Arc<Window>,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    pass: UiPassState,
    coordinates: SurfaceCoordinates,
    accesskit: Adapter,
    a11y: Accessibility,
    clipboard: Option<arboard::Clipboard>,
    modifiers: Modifiers,
    cursor: Option<PhysicalPosition<f64>>,
    lock: LockOwner,
    frame: Option<Instant>,
    prepared: Option<SurfaceId>,
    retiring: bool,
    active: Option<SurfaceId>,
    pending: Option<(SurfaceId, Option<PresentationTicket>)>,
}

impl NativeWindow {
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
        let result = self.window.set_cursor_grab(mode).or_else(|error| {
            if request {
                self.window.set_cursor_grab(CursorGrabMode::Confined)
            } else {
                Err(error)
            }
        });
        if result.is_err() {
            return false;
        }
        self.window.set_cursor_visible(!request);
        self.lock = owner;
        true
    }

    fn update_ime(&self, ui: &HostedSurface) {
        let focused = ui.tree.focused().filter(|&id| ui.tree.is_text_editing(id));
        self.window.set_ime_allowed(focused.is_some());
        if let Some(rect) = focused.and_then(|id| {
            ui.tree
                .selected_range_utf16(id)
                .and_then(|range| ui.tree.bounds_for_range(id, range.end..range.end))
        }) {
            let scale = self.coordinates.zoom;
            self.window.set_ime_cursor_area(
                LogicalPosition::new(f64::from(rect.x) * scale, f64::from(rect.y) * scale),
                LogicalSize::new(
                    f64::from(rect.width) * scale,
                    f64::from(rect.height) * scale,
                ),
            );
        }
    }
}

pub struct HostSession {
    config: HostConfig,
    surfaces: HashMap<SurfaceId, (HostedSurface, KeepLifecycle)>,
    windows: HashMap<HostWindowId, NativeWindow>,
    native: HashMap<WindowId, HostWindowId>,
    dock: Dockspace,
    drag: Option<DragSession>,
    drag_window: Option<HostWindowId>,
    instance: wgpu::Instance,
    gpu: Option<SharedGpuContext>,
    proxy: Option<EventLoopProxy<HostEvent>>,
    next_window: u64,
    fatal: Option<HostError>,
    exiting: bool,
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

impl HostSession {
    pub fn new(config: HostConfig, primary: HostedSurface) -> Self {
        Self {
            config,
            surfaces: HashMap::from([(ROOT, (primary, KeepLifecycle::Keep))]),
            windows: HashMap::new(),
            native: HashMap::new(),
            dock: Dockspace::default(),
            drag: None,
            drag_window: None,
            instance: wgpu::Instance::default(),
            gpu: None,
            proxy: None,
            next_window: 2,
            fatal: None,
            exiting: false,
        }
    }

    fn active_mut(
        &mut self,
        id: HostWindowId,
    ) -> Option<(&mut NativeWindow, SurfaceId, &mut HostedSurface)> {
        let window = self
            .windows
            .get_mut(&id)
            .filter(|window| !window.retiring)?;
        let surface = window.active?;
        Some((window, surface, &mut self.surfaces.get_mut(&surface)?.0))
    }

    pub fn add_tab(&mut self, id: SurfaceId, ui: HostedSurface, lifecycle: KeepLifecycle) -> bool {
        if self.surfaces.contains_key(&id) {
            return false;
        }
        self.surfaces.insert(id, (ui, lifecycle));
        true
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

    fn open(
        &mut self,
        event_loop: &ActiveEventLoop,
        id: HostWindowId,
        config: &HostConfig,
    ) -> Result<(), HostError> {
        let attributes = Window::default_attributes()
            .with_title(&config.title)
            .with_visible(false)
            .with_inner_size(LogicalSize::new(config.width, config.height));
        let window = Arc::new(event_loop.create_window(attributes)?);
        let proxy = self.proxy.as_ref().expect("running host").clone();
        let accesskit = Adapter::with_event_loop_proxy(event_loop, &window, proxy.clone());
        let surface = self
            .instance
            .create_surface(window.clone())
            .map_err(gpu_error)?;
        if self.gpu.is_none() {
            self.gpu = Some(SharedGpuContext::new(&self.instance, &surface, proxy)?);
        }
        let gpu = self.gpu.as_ref().expect("host GPU initialized");
        let size = window.inner_size();
        let config = surface
            .get_default_config(&gpu.adapter, size.width.max(1), size.height.max(1))
            .ok_or_else(|| gpu_error("window surface unsupported by shared adapter"))?;
        surface.configure(&gpu.device, &config);
        let coordinates = SurfaceCoordinates {
            pixels: [size.width, size.height],
            dpi: window.scale_factor(),
            zoom: 1.0,
        };
        self.native.insert(window.id(), id);
        self.windows.insert(
            id,
            NativeWindow {
                window,
                surface,
                config,
                coordinates,
                accesskit,
                a11y: Accessibility::default(),
                pass: gpu.renderer.create_pass_state(),
                clipboard: None,
                modifiers: Modifiers::default(),
                cursor: None,
                lock: LockOwner::None,
                frame: None,
                prepared: None,
                retiring: false,
                active: None,
                pending: None,
            },
        );
        Ok(())
    }

    fn retire(&mut self, id: HostWindowId) {
        let Some(window) = self.windows.get_mut(&id).filter(|window| !window.retiring) else {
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
            let result = match command {
                TearOut { surface, config } => {
                    let id = HostWindowId(self.session.next_window);
                    self.session.next_window += 1;
                    self.present_at(event_loop, surface, id, Some(&config))
                }
                Dock { surface, window } => self.present_at(event_loop, surface, window, None),
                Show(surface) => {
                    let window = self.session.dock.window(surface).unwrap_or(PRIMARY);
                    self.present_at(event_loop, surface, window, None)
                }
                Zoom { window, factor } => {
                    if let Some(window) = self.session.windows.get_mut(&window)
                        && factor.is_finite()
                    {
                        window.coordinates.zoom = factor.clamp(0.25, 4.0);
                        window.prepared = None;
                        window.window.request_redraw();
                    }
                    Ok(())
                }
                Redraw(surface) => {
                    if let Some(window) = self
                        .session
                        .dock
                        .window(surface)
                        .and_then(|id| self.session.windows.get(&id))
                    {
                        window.window.request_redraw();
                    }
                    Ok(())
                }
                SetPointerLock { window, owner } => {
                    if self
                        .session
                        .windows
                        .get_mut(&window)
                        .is_some_and(|window| window.set_lock(owner))
                    {
                        Ok(())
                    } else {
                        Err(HostError::Dock)
                    }
                }
                Exit => {
                    self.session.shutdown();
                    Ok(())
                }
            };
            if let Err(error) = result {
                self.app.on_error(PRIMARY, &error.to_string());
            }
        }
    }

    fn present_at(
        &mut self,
        event_loop: &ActiveEventLoop,
        surface: SurfaceId,
        id: HostWindowId,
        create: Option<&HostConfig>,
    ) -> Result<(), HostError> {
        let host = &mut self.session;
        if host.exiting {
            return Err(HostError::Dock);
        }
        if create.is_none() && !host.windows.contains_key(&id) {
            return Err(HostError::Dock);
        }
        if !host.surfaces.contains_key(&surface) {
            if host.dock.window(surface).is_none() {
                return Err(HostError::Dock);
            }
            let ui = self.app.restore_tab(surface).ok_or(HostError::Dock)?;
            host.surfaces.insert(surface, (ui, KeepLifecycle::Destroy));
        }
        if host
            .windows
            .get(&id)
            .is_some_and(|w| w.pending.is_some_and(|(_, ticket)| ticket.is_some()) || w.retiring)
        {
            return Err(HostError::Dock);
        }
        let transfer = if host.dock.window(surface) == Some(id) {
            None
        } else {
            Some(
                host.dock
                    .begin_presentation(surface, id)
                    .ok_or(HostError::Dock)?,
            )
        };
        if let Some(config) = create {
            if let Err(error) = host.open(event_loop, id, config) {
                host.dock.acknowledge(
                    transfer.ok_or(HostError::Dock)?,
                    PresentationReceipt::Dropped(id),
                );
                if let Some(ticket) = host.dock.begin_retirement(id) {
                    host.dock.acknowledge_retirement(ticket);
                }
                return Err(error);
            }
            // An unadmitted window may render, but cannot become a docking destination.
            host.windows[&id].window.set_visible(true);
        }
        let Some(window) = host.windows.get_mut(&id) else {
            if let Some(ticket) = transfer {
                host.dock
                    .acknowledge(ticket, PresentationReceipt::Dropped(id));
            }
            return Err(HostError::Dock);
        };
        if window.active != Some(surface) {
            window.pending = Some((surface, transfer));
        }
        window.window.request_redraw();
        Ok(())
    }

    fn close(&mut self, event_loop: &ActiveEventLoop, plan: ClosePlan, approve: bool) {
        let decision = if approve {
            CloseDecision::Approve
        } else {
            CloseDecision::Reject
        };
        let Some(CloseOutcome::Approved(surfaces)) =
            self.session.dock.resolve_close(&plan, decision)
        else {
            return;
        };
        for surface in surfaces {
            self.suspend(event_loop, surface, false);
            self.session.surfaces.remove(&surface);
        }
        if plan.window() == PRIMARY {
            self.session.shutdown();
        } else {
            self.session.retire(plan.window());
        }
    }

    fn suspend(&mut self, event_loop: &ActiveEventLoop, surface: SurfaceId, hide: bool) {
        if let Some((ui, lifecycle)) = self.session.surfaces.get_mut(&surface) {
            ui.suspend();
            let lifecycle = *lifecycle;
            let mut response = InputResponse::default();
            let commands = drain_actions(&mut self.app, surface, ui, None, &mut response);
            match (hide, lifecycle) {
                (true, KeepLifecycle::Release) => ui.list = DrawList::new(),
                (true, KeepLifecycle::Destroy) => {
                    self.session.surfaces.remove(&surface);
                }
                _ => {}
            }
            self.commands(event_loop, commands);
        }
    }

    fn settle_frame(&mut self, event_loop: &ActiveEventLoop, id: HostWindowId, surface: SurfaceId) {
        let pending = self
            .session
            .windows
            .get_mut(&id)
            .and_then(|w| w.pending.take());
        if let Some((_, ticket)) = pending {
            let moved = ticket.and_then(|ticket| {
                self.session
                    .dock
                    .acknowledge(ticket, PresentationReceipt::Presented(id))
            });
            if ticket.is_some() && moved.is_none() {
                return;
            }
            let window = self.session.windows.get_mut(&id).expect("presented window");
            let previous = window.show(Some(surface));
            if let Some(previous) = previous.filter(|&old| old != surface) {
                self.suspend(event_loop, previous, true);
            }
            if let Some(PresentationOutcome::Presented { bindings, .. }) = moved {
                for source in bindings.into_iter().filter_map(|binding| binding.source) {
                    let next = self
                        .session
                        .dock
                        .surfaces(source)
                        .find(|s| self.session.surfaces.contains_key(s));
                    if let Some(window) = self.session.windows.get_mut(&source)
                        && window.active == Some(surface)
                    {
                        window.show(None);
                        if let Some(next) = next {
                            window.pending = Some((next, None));
                            window.window.request_redraw();
                        }
                    }
                    if self.session.drag_window == Some(source) {
                        self.session.drag_window = Some(id);
                    }
                    if source != PRIMARY && self.session.dock.surfaces(source).next().is_none() {
                        self.session.retire(source);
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

    fn drop_frame(&mut self, id: HostWindowId) {
        let window = self.session.windows.get_mut(&id).expect("known window");
        if let Some((_, ticket)) = window.pending.take() {
            if let Some(ticket) = ticket {
                self.session
                    .dock
                    .acknowledge(ticket, PresentationReceipt::Dropped(id));
            }
            window.prepared = None;
            if window.active.is_some() {
                window.window.request_redraw();
            }
            if !self.session.dock.is_admitted(id) {
                self.session.retire(id);
            }
        }
    }

    fn redraw(&mut self, event_loop: &ActiveEventLoop, id: HostWindowId) -> Result<(), HostError> {
        use wgpu::CurrentSurfaceTexture as Acquire;
        let host = &mut self.session;
        let (Some(window), Some(gpu)) = (host.windows.get_mut(&id), host.gpu.as_mut()) else {
            return Ok(());
        };
        if window.retiring || window.coordinates.pixels.contains(&0) {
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
        let validation = window
            .pending
            .is_some()
            .then(|| gpu.device.push_error_scope(wgpu::ErrorFilter::Validation));
        let now = Instant::now();
        let dt = window
            .frame
            .replace(now)
            .map_or(0.0, |then| (now - then).as_secs_f32().min(0.1));
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        let screen = window.coordinates.surface();
        if window.prepared != Some(surface) {
            ui.layout(screen);
        }
        let continuous = self.app.before_frame(surface, ui, gpu, &mut encoder, dt);
        let animated = ui.tree.tick_animations(dt);
        ui.store.flush(&mut ui.tree);
        let font_revision = ui.text.font_db_rev();
        if ui.font_revision != font_revision {
            ui.font_ids.clear();
            ui.font_revision = font_revision;
            window.prepared = None;
        }
        if window.prepared != Some(surface)
            || ui.tree.dirty_nodes().iter().any(|&id| {
                ui.tree
                    .dirty_flags(id)
                    .intersects(fret_core::DirtyFlags::PAINT | fret_core::DirtyFlags::LAYOUT)
            })
        {
            ui.layout(screen);
            extract_draw_list(
                &ui.tree,
                ui.root,
                &mut ui.text,
                screen.scale_factor(),
                &mut ui.list,
            );
            // The same logical surface may render in a staged destination before it commits.
            gpu.prepare(ui, window)?;
            window.prepared = Some(surface);
            ui.tree.clear_dirty();
        }
        let (width, height) = screen.logical_size();
        let view = frame.texture.create_view(&Default::default());
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    depth_slice: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            gpu.renderer
                .render(&window.pass, &mut pass, ortho_projection(width, height));
        }
        gpu.queue.submit([encoder.finish()]);
        if let Some(scope) = validation
            && let Some(error) = pollster::block_on(scope.pop())
        {
            return Err(gpu_error(error));
        }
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

    fn refresh_native(&mut self, id: HostWindowId) {
        let host = &mut self.session;
        let Some(window) = host.windows.get_mut(&id) else {
            return;
        };
        let Some((ui, _)) = window.active.and_then(|id| host.surfaces.get_mut(&id)) else {
            return;
        };
        window.update_ime(ui);
        // AccessKit initializes lazily and only calls the updater once the adapter is active.
        window.a11y.publish(
            &mut window.accesskit,
            &mut ui.tree,
            ui.root,
            &ui.text,
            window.coordinates.scale(),
            ui.tree_id,
        );
    }
}

impl<A: HostApp> Driver<A> {
    fn actions(
        &mut self,
        event_loop: &ActiveEventLoop,
        id: HostWindowId,
        event: Option<&InputEvent>,
        mut response: InputResponse,
    ) {
        let Some((window, surface, ui)) = self.session.active_mut(id) else {
            return;
        };
        let mut commands = drain_actions(&mut self.app, surface, ui, event, &mut response);
        if response
            .pointer_lock
            .is_some_and(|lock| !window.pointer_lock(lock))
        {
            let event = InputEvent::PointerCancel {
                id: PointerId::Mouse,
            };
            response = ui.widgets.dispatch_input(&mut ui.tree, ui.root, event);
            commands.extend(drain_actions(
                &mut self.app,
                surface,
                ui,
                None,
                &mut response,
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
            use winit::window::CursorIcon as WinitCursor;
            window.window.set_cursor(match response.cursor {
                CursorIcon::Default => WinitCursor::Default,
                CursorIcon::Pointer => WinitCursor::Pointer,
                CursorIcon::Text => WinitCursor::Text,
                CursorIcon::Crosshair => WinitCursor::Crosshair,
                CursorIcon::Grab => WinitCursor::Grab,
                CursorIcon::Grabbing => WinitCursor::Grabbing,
            });
        }
        window.window.request_redraw();
        self.commands(event_loop, commands);
    }

    fn dispatch(&mut self, event_loop: &ActiveEventLoop, id: HostWindowId, event: InputEvent) {
        let host = &mut self.session;
        let Some((window, _, ui)) = host.active_mut(id) else {
            return;
        };
        let response = if clipboard(window, ui, &event) {
            InputResponse {
                consumed: true,
                ..Default::default()
            }
        } else {
            ui.widgets
                .dispatch_input(&mut ui.tree, ui.root, event.clone())
        };
        if ui
            .tree
            .drag_session()
            .is_some_and(|drag| drag.pointer() == PointerId::Mouse)
        {
            host.drag_window = Some(id);
        } else if host.drag_window == Some(id) {
            host.drag_window = None;
        }
        self.actions(event_loop, id, Some(&event), response);
    }

    fn detach_drag(&mut self, id: HostWindowId) {
        let host = &mut self.session;
        if host.drag_window != Some(id) {
            return;
        }
        let Some((window, _, ui)) = host.active_mut(id) else {
            return;
        };
        let drag = ui.tree.take_drag_session();
        window.window.request_redraw();
        host.drag = drag;
        host.drag_window = None;
        if id != PRIMARY && host.drag.is_some() {
            host.passthrough(id, true);
        }
    }

    // Native delivery and in-client bounds are the host's hit proof during a transfer.
    fn drag_destination(
        &mut self,
        id: HostWindowId,
        cursor: PhysicalPosition<f64>,
    ) -> Option<[f32; 2]> {
        let host = &self.session;
        let window = host.windows.get(&id)?;
        let point = window.point(cursor)?;
        let surface = window.active?;
        let (ui, _) = host.surfaces.get(&surface)?;
        if ui.tree.layers().top_overlay().is_some() || window.lock != LockOwner::None {
            return None;
        }
        let clearance = self.app.pointer_clearance(surface, ui, point);
        (host.dock.destination(surface, clearance) == Some(id)).then_some(point)
    }

    fn mouse(&mut self, event_loop: &ActiveEventLoop, id: HostWindowId, event: Mouse) {
        let Some(window) = self.session.windows.get(&id) else {
            return;
        };
        let Some(cursor) = window.cursor else {
            if matches!(event, Mouse::Up(PointerButton::Primary)) {
                self.cancel_drag(event_loop);
            }
            return;
        };
        let mut point = window.coordinates.logical([cursor.x, cursor.y]);
        if (self.session.drag.is_some() || self.session.drag_window.is_some())
            && matches!(event, Mouse::Move(_) | Mouse::Up(PointerButton::Primary))
        {
            let hit = self.drag_destination(id, cursor);
            if let Some(owner) = self.session.drag_window
                && (hit.is_none() || owner != id)
            {
                self.detach_drag(owner);
            }
            let Some(hit) = hit else {
                if matches!(event, Mouse::Up(PointerButton::Primary)) {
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
        if matches!(event, Mouse::Up(PointerButton::Primary)) {
            self.cancel_drag(event_loop);
        }
    }

    fn cancel_drag(&mut self, event_loop: &ActiveEventLoop) {
        self.session.drag = None;
        if let Some(id) = self.session.drag_window.take() {
            self.dispatch(
                event_loop,
                id,
                InputEvent::PointerCancel {
                    id: PointerId::Mouse,
                },
            );
        }
        for window in self.session.windows.keys().copied().collect::<Vec<_>>() {
            self.session.passthrough(window, false);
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
        let window = self
            .session
            .windows
            .get_mut(&PRIMARY)
            .expect("primary window");
        window.active = Some(ROOT);
        window.window.set_visible(true);
        window.window.request_redraw();
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: HostEvent) {
        match event {
            HostEvent::Accessibility(event) => {
                let Some(&id) = self.session.native.get(&event.window_id) else {
                    return;
                };
                let Some(window) = self
                    .session
                    .windows
                    .get_mut(&id)
                    .filter(|win| !win.retiring)
                else {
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
        let Some(window) = self
            .session
            .windows
            .get_mut(&id)
            .filter(|window| !window.retiring)
        else {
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
                    window.modifiers = Modifiers::default();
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
                if self.session.drag_window == Some(id) {
                    self.detach_drag(id);
                } else if window
                    .active
                    .and_then(|surface| self.session.surfaces.get(&surface))
                    .is_some_and(|(ui, _)| ui.tree.pointer_capture(PointerId::Mouse).is_none())
                {
                    self.dispatch(
                        event_loop,
                        id,
                        Mouse::Move([0.0; 2]).at(PointerId::Mouse, [-f32::MAX; 2]),
                    );
                }
            }
            WindowEvent::MouseInput { state, button, .. } => {
                let button = match button {
                    MouseButton::Left => PointerButton::Primary,
                    MouseButton::Right => PointerButton::Secondary,
                    MouseButton::Middle => PointerButton::Middle,
                    MouseButton::Back => PointerButton::Other(4),
                    MouseButton::Forward => PointerButton::Other(5),
                    MouseButton::Other(key) => PointerButton::Other(key),
                };
                let event = if state == ElementState::Pressed {
                    Mouse::Down(button)
                } else {
                    Mouse::Up(button)
                };
                self.mouse(event_loop, id, event);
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
                let pointer = PointerId::Touch(touch.id);
                let point = window
                    .coordinates
                    .logical([touch.location.x, touch.location.y]);
                let button = PointerButton::Primary;
                let event = match touch.phase {
                    TouchPhase::Started => Mouse::Down(button).at(pointer, point),
                    TouchPhase::Moved => Mouse::Move([0.0; 2]).at(pointer, point),
                    TouchPhase::Ended => Mouse::Up(button).at(pointer, point),
                    TouchPhase::Cancelled => InputEvent::PointerCancel { id: pointer },
                };
                self.dispatch(event_loop, id, event);
            }
            WindowEvent::ModifiersChanged(modifiers) => {
                let m = modifiers.state();
                window.modifiers = Modifiers {
                    shift: m.shift_key(),
                    ctrl: m.control_key(),
                    alt: m.alt_key(),
                    meta: m.super_key(),
                };
            }
            WindowEvent::KeyboardInput { event, .. } => {
                if event.state == ElementState::Pressed
                    && matches!(event.logical_key, Key::Named(NamedKey::Escape))
                {
                    self.cancel_drag(event_loop);
                }
                if let Some(key) = key(&event.logical_key) {
                    let stroke = KeyStroke {
                        key,
                        modifiers: self.session.windows[&id].modifiers,
                    };
                    let input = if event.state == ElementState::Pressed {
                        InputEvent::KeyDown {
                            stroke,
                            repeat: event.repeat,
                        }
                    } else {
                        InputEvent::KeyUp { stroke }
                    };
                    self.dispatch(event_loop, id, input);
                }
            }
            WindowEvent::Ime(ime) => {
                let event = match ime {
                    Ime::Preedit(text, range) => {
                        let units = |byte| text.get(..byte).map(|text| text.encode_utf16().count());
                        let selection_utf16 = range.and_then(|(a, b)| Some(units(a)?..units(b)?));
                        InputEvent::ImePreedit {
                            text: text.into(),
                            selection_utf16,
                        }
                    }
                    Ime::Commit(text) => InputEvent::TextCommit(text.into()),
                    Ime::Disabled => InputEvent::ImePreedit {
                        text: Default::default(),
                        selection_utf16: None,
                    },
                    Ime::Enabled => return,
                };
                self.dispatch(event_loop, id, event);
            }
            _ => {}
        }
    }

    fn device_event(&mut self, event_loop: &ActiveEventLoop, _: DeviceId, event: DeviceEvent) {
        if let DeviceEvent::MouseMotion { delta: (x, y) } = event
            && let Some((&id, window)) = self
                .session
                .windows
                .iter()
                .find(|(_, window)| window.lock != LockOwner::None)
            && let Some(cursor) = window.cursor
        {
            let point = window.coordinates.logical([cursor.x, cursor.y]);
            let movement =
                Mouse::Move(window.coordinates.logical([x, y])).at(PointerId::Mouse, point);
            if window.lock == LockOwner::FretWidget {
                self.dispatch(event_loop, id, movement);
            } else {
                self.actions(event_loop, id, Some(&movement), InputResponse::default());
            }
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if self.session.exiting && self.session.windows.is_empty() {
            event_loop.exit();
            return;
        }
        let draining = self.session.windows.values().any(|window| window.retiring);
        if let Some(gpu) = &self.session.gpu {
            let _ = gpu.device.poll(wgpu::PollType::Poll);
        }
        event_loop.set_control_flow(if draining {
            ControlFlow::WaitUntil(Instant::now() + Duration::from_millis(4))
        } else {
            ControlFlow::Wait
        });
    }
}

fn clipboard(window: &mut NativeWindow, ui: &mut HostedSurface, event: &InputEvent) -> bool {
    let InputEvent::KeyDown {
        stroke:
            KeyStroke {
                key: KeyCode::Character(key),
                modifiers,
            },
        repeat: false,
    } = event
    else {
        return false;
    };
    if !(modifiers.ctrl || modifiers.meta) || modifiers.alt {
        return false;
    }
    let Some(id) = ui.tree.focused().filter(|&id| ui.tree.is_text_editing(id)) else {
        return false;
    };
    if ui.tree.marked_range_utf16(id).is_some() {
        return true;
    }
    let copy = key.eq_ignore_ascii_case("c");
    let cut = key.eq_ignore_ascii_case("x");
    let paste = key.eq_ignore_ascii_case("v");
    if !copy && !cut && !paste {
        return false;
    }
    if window.clipboard.is_none() {
        window.clipboard = arboard::Clipboard::new().ok();
    }
    let Some(clipboard) = window.clipboard.as_mut() else {
        return true;
    };
    if let Some(range) = ui.tree.selected_range_utf16(id) {
        if paste {
            if let Ok(text) = clipboard.get_text() {
                ui.tree.replace_text_in_range_utf16(
                    id,
                    range,
                    &text,
                    fret_core::ChangeSource::Keyboard,
                );
            }
        } else if !ui
            .tree
            .semantic_flags(id)
            .contains(fret_core::semantics::SemanticsFlags::SECRET)
            && let Some(text) = ui
                .tree
                .text_for_range(id, range.clone())
                .filter(|text| !text.is_empty())
            && clipboard.set_text(text).is_ok()
            && cut
        {
            ui.tree
                .replace_text_in_range_utf16(id, range, "", fret_core::ChangeSource::Keyboard);
        }
    }
    true
}

fn key(key: &Key) -> Option<KeyCode> {
    use fret_core::NavDirection::*;
    Some(match key {
        Key::Character(text) => KeyCode::Character(text.as_str().into()),
        Key::Named(key) => match key {
            NamedKey::Enter => KeyCode::Enter,
            NamedKey::Escape => KeyCode::Escape,
            NamedKey::Tab => KeyCode::Tab,
            NamedKey::Space => KeyCode::Space,
            NamedKey::Backspace => KeyCode::Backspace,
            NamedKey::Delete => KeyCode::Delete,
            NamedKey::Home => KeyCode::Home,
            NamedKey::End => KeyCode::End,
            NamedKey::PageUp => KeyCode::PageUp,
            NamedKey::PageDown => KeyCode::PageDown,
            NamedKey::ArrowUp => KeyCode::Arrow(Up),
            NamedKey::ArrowDown => KeyCode::Arrow(Down),
            NamedKey::ArrowLeft => KeyCode::Arrow(Left),
            NamedKey::ArrowRight => KeyCode::Arrow(Right),
            NamedKey::F1 => KeyCode::Function(1),
            NamedKey::F2 => KeyCode::Function(2),
            NamedKey::F3 => KeyCode::Function(3),
            NamedKey::F4 => KeyCode::Function(4),
            NamedKey::F5 => KeyCode::Function(5),
            NamedKey::F6 => KeyCode::Function(6),
            NamedKey::F7 => KeyCode::Function(7),
            NamedKey::F8 => KeyCode::Function(8),
            NamedKey::F9 => KeyCode::Function(9),
            NamedKey::F10 => KeyCode::Function(10),
            NamedKey::F11 => KeyCode::Function(11),
            NamedKey::F12 => KeyCode::Function(12),
            NamedKey::Shift
            | NamedKey::Control
            | NamedKey::Alt
            | NamedKey::Super
            | NamedKey::Meta => KeyCode::Modifier,
            _ => return None,
        },
        _ => return None,
    })
}
