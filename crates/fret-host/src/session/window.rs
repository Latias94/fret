use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use accesskit_winit::Adapter;
use fret_core::{CursorIcon, ImePurpose, ImeQuery};
use fret_data::frame::SurfaceFrameInput;
use fret_render::{ColorTransfer, UiSurface};
use fret_wgpu::{UiPassState, WgpuUiRenderer};
use winit::dpi::{LogicalPosition, LogicalSize, PhysicalPosition, PhysicalSize};
use winit::event::{InnerSizeWriter, Modifiers as NativeModifiers};
use winit::event_loop::ActiveEventLoop;
#[cfg(any(target_os = "macos", target_os = "windows"))]
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::window::{CursorGrabMode, ImePurpose as WinitIme, Window, WindowAttributes};

use super::files::FileDrag;
use super::gpu::gpu_error;
use super::input::{TouchPositions, cursor_icon};
use super::key::input_modifiers;
use super::popup::PopupWindow;
use super::{
    HostConfig, HostEnvironment, HostError, HostEvent, HostSession, HostedSurface,
    SharedGpuContext, Surfaces, frame_input,
};
use crate::a11y::Accessibility;
use crate::dock::{
    HostWindowId, PresentationReceipt, PresentationTicket, SurfaceId, accessors, records,
};

records! {
    #[derive(Debug, Clone, Copy, PartialEq)]
    pub struct SurfaceCoordinates {
        pub pixels: [u32; 2], dpi: f64, zoom: f64,
    }
    impl SurfaceCoordinates {
        /// Normalizes unusable scale components to 1.0.
        pub fn new(pixels: [u32; 2], dpi: f64, zoom: f64) -> Self {
            let fallback = |value| if valid_scale(value) { value } else { 1.0 };
            let (dpi, zoom) = (fallback(dpi), fallback(zoom));
            if valid_scale(dpi * zoom) { Self { pixels, dpi, zoom } }
            else { Self { pixels, dpi: 1.0, zoom: 1.0 } }
        }
        pub fn scale(self) -> f64 { self.dpi * self.zoom }
        pub fn zoom(self) -> f64 { self.zoom }
        pub(super) fn set_zoom(&mut self, zoom: f64) { *self = Self::new(self.pixels, self.dpi, zoom); }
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

impl SurfaceCoordinates {
    /// Updates the DPI while retaining the last physical extent until a resize event.
    /// Returns a clamped physical size when the estimated platform proposal exceeds `limit`.
    pub fn change_dpi(
        &mut self,
        dpi: f64,
        size: PhysicalSize<u32>,
        limit: Option<u32>,
    ) -> Option<PhysicalSize<u32>> {
        let previous_dpi = self.dpi;
        *self = Self::new(self.pixels, dpi, self.zoom);
        let limit = limit?;
        if self.dpi == previous_dpi || size.width == 0 || size.height == 0 {
            return None;
        }
        // Winit's writer exposes only a setter. Estimate its proposal from the last client size.
        let proposed = size.to_logical::<f64>(previous_dpi).to_physical(self.dpi);
        let [width, height] = clamped_pixels(proposed, limit);
        (width != proposed.width || height != proposed.height)
            .then_some(PhysicalSize::new(width.max(1), height.max(1)))
    }
}

fn valid_scale(value: f64) -> bool {
    let scale = value as f32;
    scale > 0.0 && scale.is_finite() && (f64::from(u32::MAX) / value) < f64::from(f32::MAX)
}

fn clamped_pixels(size: PhysicalSize<u32>, limit: u32) -> [u32; 2] {
    [size.width.min(limit), size.height.min(limit)]
}

fn surface_config(
    surface: &wgpu::Surface<'_>,
    gpu: &SharedGpuContext,
    size: PhysicalSize<u32>,
) -> Result<wgpu::SurfaceConfiguration, HostError> {
    let caps = surface.get_capabilities(&gpu.adapter);
    config_from_capabilities(&caps, size, gpu.device.limits().max_texture_dimension_2d)
        .ok_or_else(|| gpu_error("window surface unsupported by shared adapter"))
}

fn config_from_capabilities(
    caps: &wgpu::SurfaceCapabilities,
    size: PhysicalSize<u32>,
    limit: u32,
) -> Option<wgpu::SurfaceConfiguration> {
    let [width, height] = clamped_pixels(size, limit);
    let format = caps
        .formats
        .iter()
        .copied()
        .find(|format| format.is_srgb())
        .or_else(|| caps.formats.first().copied())?;
    Some(wgpu::SurfaceConfiguration {
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        format,
        color_space: wgpu::SurfaceColorSpace::Auto,
        width: width.max(1),
        height: height.max(1),
        present_mode: *caps.present_modes.first()?,
        desired_maximum_frame_latency: 2,
        alpha_mode: wgpu::CompositeAlphaMode::Auto,
        view_formats: Vec::new(),
    })
}

fn native_pass(renderer: &WgpuUiRenderer, format: wgpu::TextureFormat) -> UiPassState {
    let mut pass = renderer.create_pass_state();
    pass.set_glyph_display_transfer(ColorTransfer::Srgb);
    if !format.is_srgb() {
        pass.set_target_encoding(ColorTransfer::Srgb);
    }
    pass
}

fn configured_pixels(size: PhysicalSize<u32>, config: &wgpu::SurfaceConfiguration) -> [u32; 2] {
    [size.width.min(config.width), size.height.min(config.height)]
}

pub(super) struct WindowGpu {
    pub(super) pass: UiPassState,
    pub(super) surface: wgpu::Surface<'static>,
    pub(super) config: wgpu::SurfaceConfiguration,
}

impl WindowGpu {
    pub(super) fn new(
        surface: wgpu::Surface<'static>,
        gpu: &SharedGpuContext,
        size: PhysicalSize<u32>,
    ) -> Result<Option<Self>, HostError> {
        if gpu.errors.is_lost() {
            return Ok(None);
        }
        let config = surface_config(&surface, gpu, size)?;
        Ok(gpu.errors.if_live(|| {
            surface.configure(&gpu.device, &config);
            let pass = native_pass(&gpu.renderer, config.format);
            Self {
                pass,
                surface,
                config,
            }
        }))
    }
}

pub(super) struct CaretClock(Instant);

impl CaretClock {
    fn new(now: Instant) -> Self {
        Self(now)
    }

    pub(super) fn tick(&mut self, ui: &mut HostedSurface, now: Instant) -> bool {
        let previous = std::mem::replace(&mut self.0, now);
        ui.tree
            .tick_caret(now.duration_since(previous).as_secs_f32())
    }

    pub(super) fn tick_for_wait(
        &mut self,
        ui: &mut HostedSurface,
        now: Instant,
    ) -> (bool, Option<Instant>) {
        let changed = self.tick(ui, now);
        let deadline = ui
            .tree
            .caret_redraw_after(ui.root)
            .map(|seconds| now + Duration::from_secs_f32(seconds));
        (changed, deadline)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum ImeUpdate {
    Allowed(bool),
    Purpose(WinitIme),
    CursorArea([f64; 4]),
}

#[derive(Default)]
struct ImeCache {
    last_ime_allowed: bool,
    last_ime_purpose: WinitIme,
    last_sent_ime_area: Option<[f64; 4]>,
}

impl ImeCache {
    fn sync(&mut self, query: Option<ImeQuery>, zoom: f64, mut send: impl FnMut(ImeUpdate)) {
        let Some(query) = query else {
            if std::mem::take(&mut self.last_ime_allowed) {
                send(ImeUpdate::Allowed(false));
            }
            self.invalidate_cursor_area();
            return;
        };
        let purpose = match query.purpose {
            ImePurpose::Normal => WinitIme::Normal,
            ImePurpose::Password => WinitIme::Password,
        };
        if self.last_ime_purpose != purpose {
            send(ImeUpdate::Purpose(purpose));
            self.last_ime_purpose = purpose;
        }
        if !self.last_ime_allowed {
            send(ImeUpdate::Allowed(true));
            self.last_ime_allowed = true;
        }
        let rect = query.cursor_area;
        let area = [rect.x, rect.y, rect.width, rect.height].map(|value| f64::from(value) * zoom);
        if self.last_sent_ime_area != Some(area) {
            send(ImeUpdate::CursorArea(area));
            self.last_sent_ime_area = Some(area);
        }
    }

    fn invalidate_cursor_area(&mut self) -> bool {
        self.last_sent_ime_area.take().is_some()
    }
}

records! {
    pub(super) struct NativeWindow {
        pub(super) window: Arc<Window>, pub(super) gpu: Option<WindowGpu>, inner_size: PhysicalSize<u32>,
        pub(super) coordinates: SurfaceCoordinates, pub(super) accesskit: Adapter,
        pub(super) environment: HostEnvironment,
        pub(super) safe_area: fret_core::layout::Edges<f32>,
        pub(super) revealed: bool, pub(super) occluded: bool,
        pub(super) a11y: Accessibility, pub(super) modifiers: NativeModifiers,
        pub(super) cursor: Option<PhysicalPosition<f64>>, pub(super) lock: LockOwner, pub(super) frame: Option<Instant>,
        pub(super) caret_clock: CaretClock,
        ime: ImeCache,
        ui_cursor: CursorIcon,
        pub(super) touches: TouchPositions,
        pub(super) files: FileDrag,
        pub(super) popup: Option<PopupWindow>,
        pub(super) extracted: Option<SurfaceId>, pub(super) retiring: bool, pub(super) active: Option<SurfaceId>,
        pub(super) pending: Option<(SurfaceId, Option<PresentationTicket>)>,
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        pub(super) focused_at: Option<Instant>,
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        pub(super) cursor_entered: bool,
    }
}

impl NativeWindow {
    accessors! {
        fn new(window: Arc<Window>, accesskit: Adapter) -> Self = {
            let inner_size = window.inner_size();
            let coordinates = SurfaceCoordinates::new([inner_size.width, inner_size.height], window.scale_factor(), 1.0);
            Self {
                environment: HostEnvironment::native(&window),
                safe_area: Default::default(),
                revealed: false, occluded: false,
                window, gpu: None, inner_size, coordinates, accesskit,
                a11y: Accessibility::default(),
                modifiers: NativeModifiers::default(), cursor: None, lock: LockOwner::None,
                caret_clock: CaretClock::new(Instant::now()), ime: ImeCache::default(),
                ui_cursor: CursorIcon::Default,
                touches: TouchPositions::default(),
                files: FileDrag::default(),
                popup: None,
                frame: None, extracted: None, retiring: false, active: None, pending: None,
                #[cfg(not(any(target_os = "macos", target_os = "windows")))]
                focused_at: None,
                #[cfg(not(any(target_os = "macos", target_os = "windows")))]
                cursor_entered: false,
            }
        };
    }

    pub(super) fn show(
        &mut self,
        surface: Option<SurfaceId>,
        surfaces: &mut Surfaces,
        now: Instant,
    ) -> Option<SurfaceId> {
        if let Some((_, ui)) = self.active_surface(surfaces) {
            self.caret_clock.tick(ui, now);
        } else {
            self.caret_clock = CaretClock::new(now);
        }
        self.a11y.reset();
        self.touches.clear();
        self.files = FileDrag::default();
        self.disable_ime();
        self.set_lock(LockOwner::None);
        std::mem::replace(&mut self.active, surface)
    }

    pub(super) fn active_surface<'a>(
        &self,
        surfaces: &'a mut Surfaces,
    ) -> Option<(SurfaceId, &'a mut HostedSurface)> {
        let surface = self.active?;
        Some((surface, &mut surfaces.get_mut(&surface)?.0))
    }

    pub(super) fn set_modifiers(&mut self, modifiers: NativeModifiers, surfaces: &mut Surfaces) {
        self.modifiers = modifiers;
        if let Some((_, ui)) = self.active_surface(surfaces) {
            ui.tree.set_input_modifiers(input_modifiers(modifiers));
        }
    }

    pub(super) fn resize(&mut self, gpu: Option<&SharedGpuContext>, size: PhysicalSize<u32>) {
        self.inner_size = size;
        let limit = gpu.map_or(u32::MAX, |gpu| gpu.device.limits().max_texture_dimension_2d);
        let [width, height] = clamped_pixels(size, limit);
        self.coordinates.pixels = [width, height];
        self.extracted = None;
        if let Some((gpu, graphics)) = gpu.zip(self.gpu.as_mut())
            && width > 0
            && height > 0
            && !gpu.errors.is_lost()
        {
            graphics.config.width = width;
            graphics.config.height = height;
            graphics.surface.configure(&gpu.device, &graphics.config);
            self.window.request_redraw();
        }
    }

    pub(super) fn scale_factor_changed(
        &mut self,
        scale_factor: f64,
        mut inner_size_writer: InnerSizeWriter,
        limit: Option<u32>,
    ) {
        let limit = if let Some(popup) = &mut self.popup {
            popup.dpi_resize_pending = true;
            None
        } else {
            limit.filter(|_| {
                !self.window.is_maximized()
                    && self.window.fullscreen().is_none()
                    && self.window.is_minimized() != Some(true)
            })
        };
        if let Some(size) = self
            .coordinates
            .change_dpi(scale_factor, self.inner_size, limit)
        {
            // Winit applies the request after the callback. Configure on the actual Resized event.
            let _ = inner_size_writer.request_inner_size(size);
        }
        self.invalidate_ime_area();
        self.extracted = None;
        self.window.request_redraw();
    }

    pub(super) fn install_gpu(&mut self, graphics: WindowGpu, size: PhysicalSize<u32>) {
        self.inner_size = size;
        self.coordinates.pixels = configured_pixels(size, &graphics.config);
        self.gpu = Some(graphics);
        self.extracted = None;
        self.window.request_redraw();
    }

    pub(super) fn frame_input(&self, ui: &HostedSurface, dt: f32) -> SurfaceFrameInput {
        if let Some(popup) = &self.popup {
            popup.frame_input(ui.root, dt)
        } else {
            frame_input(ui.root, self.coordinates.surface(), dt)
        }
    }

    pub(super) fn point(&self, cursor: PhysicalPosition<f64>) -> Option<[f32; 2]> {
        in_client(cursor, self.coordinates.pixels)
            .then(|| self.coordinates.logical([cursor.x, cursor.y]))
    }

    pub(super) fn set_ui_cursor(&mut self, icon: CursorIcon) -> bool {
        if self.ui_cursor == icon {
            return false;
        }
        self.window.set_cursor(cursor_icon(icon));
        self.ui_cursor = icon;
        true
    }

    pub(super) fn pointer_lock(&mut self, request: bool) -> bool {
        if !matches!(self.lock, LockOwner::None | LockOwner::FretWidget) {
            return !request;
        }
        self.set_lock(if request {
            LockOwner::FretWidget
        } else {
            LockOwner::None
        })
    }

    pub(super) fn set_lock(&mut self, owner: LockOwner) -> bool {
        if owner == self.lock {
            return true;
        }
        if self.lock != LockOwner::None && owner != LockOwner::None {
            return false;
        }
        let request = owner != LockOwner::None;
        let grab = if request {
            self.window
                .set_cursor_grab(CursorGrabMode::Locked)
                .or_else(|_| self.window.set_cursor_grab(CursorGrabMode::Confined))
        } else {
            self.window.set_cursor_grab(CursorGrabMode::None)
        };
        if grab.is_err() {
            return false;
        }
        self.window.set_cursor_visible(!request);
        self.lock = owner;
        true
    }

    pub(super) fn update_ime(&mut self, ui: &mut HostedSurface) {
        self.sync_ime(ui.tree.ime_query(ui.root, &mut ui.text));
    }

    pub(super) fn disable_ime(&mut self) {
        self.sync_ime(None);
    }

    pub(super) fn invalidate_ime_area(&mut self) -> bool {
        self.ime.invalidate_cursor_area()
    }

    fn sync_ime(&mut self, query: Option<ImeQuery>) {
        let window = &self.window;
        self.ime
            .sync(query, self.coordinates.zoom(), |update| match update {
                ImeUpdate::Allowed(allowed) => window.set_ime_allowed(allowed),
                ImeUpdate::Purpose(purpose) => window.set_ime_purpose(purpose),
                ImeUpdate::CursorArea([x, y, width, height]) => window.set_ime_cursor_area(
                    LogicalPosition::new(x, y),
                    LogicalSize::new(width, height),
                ),
            });
    }
}

pub(super) type Windows = HashMap<HostWindowId, NativeWindow>;
pub(super) fn live_window(windows: &mut Windows, id: HostWindowId) -> Option<&mut NativeWindow> {
    windows.get_mut(&id).filter(|window| !window.retiring)
}

records! {
    // AppKit can keep delivering the drag to its press window. Ask it which view a new press would hit.
    #[cfg(target_os = "macos")]
    pub(super) fn native_drop_target(host: &HostSession, _source: HostWindowId) -> Option<(HostWindowId, PhysicalPosition<f64>)> {
        use objc2_app_kit::{NSApplication, NSEvent, NSWindow};
        use objc2_foundation::MainThreadMarker;
        let main = MainThreadMarker::new()?;
        let cursor = NSEvent::mouseLocation();
        let number = NSWindow::windowNumberAtPoint_belowWindowWithWindowNumber(cursor, 0, main);
        let native = NSApplication::sharedApplication(main).windowWithWindowNumber(number)?;
        let view = native.contentView()?;
        let address = std::ptr::from_ref(&*view).cast_mut().cast();
        let (&id, window) = host.windows.iter().find(|(_, w)| !w.retiring && matches!(
            w.window.window_handle().map(|handle| handle.as_raw()),
            Ok(RawWindowHandle::AppKit(handle)) if handle.ns_view.as_ptr() == address,
        ))?;
        let point = view.convertPoint_fromView(native.convertPointFromScreen(cursor), None);
        let scale = window.window.scale_factor();
        let y = if view.isFlipped() { point.y } else { view.bounds().size.height - point.y };
        Some((id, PhysicalPosition::new(point.x * scale, y * scale)))
    }
    #[cfg(target_os = "windows")]
    pub(super) fn native_drop_target(host: &HostSession, _source: HostWindowId) -> Option<(HostWindowId, PhysicalPosition<f64>)> {
        use winsafe::{GetCursorPos, HWND};
        let cursor = GetCursorPos().ok()?;
        let native = HWND::WindowFromPoint(cursor)?;
        let (&id, _) = host.windows.iter().find(|(_, w)| !w.retiring && matches!(
            w.window.window_handle().map(|handle| handle.as_raw()),
            Ok(RawWindowHandle::Win32(handle)) if handle.hwnd.get() == native.ptr() as isize,
        ))?;
        let point = native.ScreenToClient(cursor).ok()?;
        Some((id, PhysicalPosition::new(f64::from(point.x), f64::from(point.y))))
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    pub(super) fn native_drop_target(host: &HostSession, source: HostWindowId) -> Option<(HostWindowId, PhysicalPosition<f64>)> {
        #[cfg(target_os = "linux")]
        if let Some(((connection, screen), _)) = host.x11.get().as_deref().zip(host.windows.get(&source)
            .and_then(|window| super::files::xid(&window.window))) {
            use x11rb::connection::Connection;
            let mut native = connection.setup().roots.get(*screen)?.root;
            for _ in 0..32 {
                let pointer = host.x11.query_pointer(native)?;
                if let Some((&id, _)) = host.windows.iter().find(|(_, window)|
                    !window.retiring && super::files::xid(&window.window) == Some(native)) {
                    return pointer.same_screen.then(|| (id, PhysicalPosition::new(pointer.win_x.into(), pointer.win_y.into())));
                }
                if pointer.child == 0 || !pointer.same_screen { return None; }
                native = pointer.child;
            }
            return None;
        }
        let observed = host.cursor_window?;
        let window = host.windows.get(&observed).filter(|w| !w.retiring && w.window.is_minimized() != Some(true))?;
        let cursor = window.cursor?;
        if observed != source && window.cursor_entered && in_client(cursor, window.coordinates.pixels) {
            return Some((observed, cursor));
        }
        let origin = |window: &Window| window.inner_position().or_else(|error| {
            if window.is_decorated() { Err(error) } else { window.outer_position() }
        }).ok();
        let from = origin(&window.window)?;
        host.windows.iter().filter_map(|(&id, window)| {
            if id == source || window.retiring || !host.dock.is_admitted(id) { return None; }
            let to = origin(&window.window)?;
            let point = PhysicalPosition::new(
                cursor.x + f64::from(from.x) - f64::from(to.x),
                cursor.y + f64::from(from.y) - f64::from(to.y),
            );
            let size = window.window.inner_size();
            (in_client(point, [size.width, size.height]) && window.window.is_minimized() != Some(true))
                .then_some((id, point, window.focused_at))
        }).max_by_key(|(id, _, focused_at)| (*focused_at, id.0)).map(|(id, point, _)| (id, point))
    }
    fn in_client(cursor: PhysicalPosition<f64>, [width, height]: [u32; 2]) -> bool {
        (0.0..f64::from(width)).contains(&cursor.x) && (0.0..f64::from(height)).contains(&cursor.y)
    }
}

// AccessKit requires every window to start hidden until its adapter is attached. On macOS,
// wgpu 30 checks NSWindow occlusionState and returns SurfaceError::Occluded while hidden, so
// macOS must reveal the window immediately after attaching AccessKit instead of waiting for
// the first presented frame.
pub(super) const DEFER_WINDOW_REVEAL: bool = !cfg!(target_os = "macos");

pub(super) fn window_attributes(config: &HostConfig) -> WindowAttributes {
    let attributes = Window::default_attributes()
        .with_title(&config.title)
        .with_visible(false)
        .with_inner_size(LogicalSize::new(config.width, config.height));
    if let Some([x, y]) = config.position {
        return attributes.with_position(PhysicalPosition::new(x, y));
    }
    attributes
}

impl HostSession {
    records! {
        pub(super) fn open(
            &mut self, event_loop: &ActiveEventLoop, id: HostWindowId, attributes: WindowAttributes,
        ) -> Result<(), HostError> {
            let window = Arc::new(event_loop.create_window(attributes)?);
            let proxy = self.proxy.as_ref().expect("running host").clone();
            let accesskit = Adapter::with_event_loop_proxy(event_loop, &window, proxy);
            let mut window = NativeWindow::new(window, accesskit);
            if let Some(instance) = &self.instance && self.lost_gpu().is_none() {
                let surface = instance.create_surface(Arc::clone(&window.window)).map_err(gpu_error)?;
                self.ensure_gpu(Some(&surface))?;
                let size = window.inner_size;
                if let Some(gpu) = &self.gpu && let Some(graphics) = WindowGpu::new(surface, gpu, size)? {
                    window.install_gpu(graphics, size);
                }
            }
            if !DEFER_WINDOW_REVEAL {
                window.window.set_visible(true);
            }
            self.native.insert(window.window.id(), id);
            self.windows.insert(id, window);
            Ok(())
        }

        pub(super) fn retire(&mut self, event_loop: &ActiveEventLoop, id: HostWindowId) {
            self.clear_drag(event_loop, Some(id));
            let Some(window) = live_window(&mut self.windows, id) else { return; };
            let Some(ticket) = self.dock.begin_retirement(id) else { return; };
            window.retiring = true;
            window.disable_ime();
            window.window.set_visible(false);
            window.set_lock(LockOwner::None);
            let proxy = self.proxy.as_ref().expect("running host").clone();
            if let Some(gpu) = self.gpu.as_ref().filter(|gpu| !gpu.errors.is_lost()) {
                gpu.queue.on_submitted_work_done(move || {
                    let _ = proxy.send_event(HostEvent::GpuDrained(ticket));
                });
            } else {
                let _ = proxy.send_event(HostEvent::GpuDrained(ticket));
            }
        }

        pub(super) fn shutdown(&mut self, event_loop: &ActiveEventLoop) {
            self.clear_drag(event_loop, None);
            self.exiting = true;
            self.shutdown_deadline = Some(Instant::now() + Duration::from_secs(2));
            for (&id, window) in &mut self.windows {
                if let Some((_, Some(ticket))) = window.pending.take() {
                    self.dock.acknowledge(ticket, PresentationReceipt::Dropped(id));
                }
                window.show(None, &mut self.surfaces, Instant::now());
            }
            for id in self.windows.keys().copied().collect::<Vec<_>>() {
                self.dock.quiesce(id);
                self.retire(event_loop, id);
            }
        }
    }
}

#[cfg(test)]
#[path = "../../tests/support/native_text.rs"]
mod native_text;

#[cfg(test)]
#[path = "../../tests/support/native_gpu_window.rs"]
mod native_gpu_window;
