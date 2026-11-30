use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use accesskit_winit::Adapter;
use fret_core::{CursorIcon, ImePurpose, ImeQuery};
use fret_data::frame::SurfaceFrameInput;
use fret_render::UiSurface;
use fret_wgpu::UiPassState;
use winit::dpi::{LogicalPosition, LogicalSize, PhysicalPosition, PhysicalSize};
use winit::event::Modifiers as NativeModifiers;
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
    HostConfig, HostError, HostEvent, HostSession, HostedSurface, SharedGpuContext, Surfaces,
    frame_input,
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
        pub(super) fn set_dpi(&mut self, dpi: f64) { *self = Self::new(self.pixels, dpi, self.zoom); }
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

fn valid_scale(value: f64) -> bool {
    let scale = value as f32;
    scale > 0.0 && scale.is_finite() && (f64::from(u32::MAX) / value) < f64::from(f32::MAX)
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
        pub(super) window: Arc<Window>, pub(super) surface: wgpu::Surface<'static>, pub(super) config: wgpu::SurfaceConfiguration,
        pub(super) pass: UiPassState, pub(super) coordinates: SurfaceCoordinates, pub(super) accesskit: Adapter,
        pub(super) a11y: Accessibility, pub(super) clipboard: Option<arboard::Clipboard>, pub(super) modifiers: NativeModifiers,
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
        fn new(window: Arc<Window>, surface: wgpu::Surface<'static>, config: wgpu::SurfaceConfiguration,
            accesskit: Adapter, gpu: &SharedGpuContext) -> Self = {
            let size = window.inner_size();
            let coordinates = SurfaceCoordinates::new([size.width, size.height], window.scale_factor(), 1.0);
            Self {
                window, surface, config, coordinates, accesskit,
                a11y: Accessibility::default(), pass: gpu.renderer.create_pass_state(),
                clipboard: None, modifiers: NativeModifiers::default(), cursor: None, lock: LockOwner::None,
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

    pub(super) fn resize(&mut self, device: &wgpu::Device, size: PhysicalSize<u32>) {
        self.coordinates.pixels = [size.width, size.height];
        self.extracted = None;
        if size.width > 0 && size.height > 0 {
            self.config.width = size.width;
            self.config.height = size.height;
            self.surface.configure(device, &self.config);
            self.window.request_redraw();
        }
    }

    pub(super) fn layout_ui(&self, ui: &mut HostedSurface) {
        self.frame_input(ui, 0.0).layout(&mut ui.tree, &mut ui.text);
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

    pub(super) fn set_ui_cursor(&mut self, icon: CursorIcon) {
        if self.ui_cursor != icon {
            self.window.set_cursor(cursor_icon(icon));
            self.ui_cursor = icon;
        }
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
        let observed = host.cursor_window?;
        let window = host.windows.get(&observed).filter(|w| !w.retiring && w.window.is_minimized() != Some(true))?;
        let cursor = window.cursor?;
        // X11 focus changes also generate CursorMoved. Prefer a client the pointer entered.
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

pub(super) fn window_attributes(config: &HostConfig) -> WindowAttributes {
    Window::default_attributes()
        .with_title(&config.title)
        .with_visible(false)
        .with_inner_size(LogicalSize::new(config.width, config.height))
}

impl HostSession {
    records! {
        pub(super) fn open(
            &mut self, event_loop: &ActiveEventLoop, id: HostWindowId, attributes: WindowAttributes,
        ) -> Result<(), HostError> {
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

        pub(super) fn retire(&mut self, event_loop: &ActiveEventLoop, id: HostWindowId) {
            self.clear_drag(event_loop, Some(id));
            let Some(window) = live_window(&mut self.windows, id) else { return; };
            let Some(ticket) = self.dock.begin_retirement(id) else { return; };
            window.retiring = true;
            window.disable_ime();
            window.window.set_visible(false);
            window.set_lock(LockOwner::None);
            let proxy = self.proxy.as_ref().expect("running host").clone();
            let gpu = self.gpu.as_ref().expect("live GPU");
            gpu.queue.on_submitted_work_done(move || {
                let _ = proxy.send_event(HostEvent::GpuDrained(ticket));
            });
        }

        pub(super) fn shutdown(&mut self, event_loop: &ActiveEventLoop) {
            self.clear_drag(event_loop, None);
            self.exiting = true;
            for (&id, window) in &mut self.windows {
                if let Some((_, Some(ticket))) = window.pending.take() {
                    self.dock.acknowledge(ticket, PresentationReceipt::Dropped(id));
                }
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
