use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use accesskit_winit::Adapter;
use fret_core::{
    CursorIcon, ImePurpose, ImeQuery, LockOwner, SurfaceMapping, UiScalePolicy, UiScaleSnap,
    layout::Edges,
};
use fret_data::frame::SurfaceFrameInput;
use fret_render::{Color, ColorTransfer, UiSurface};
use fret_wgpu::{UiPassState, WgpuUiRenderer};
use winit::dpi::{LogicalPosition, LogicalSize, PhysicalPosition, PhysicalSize, Position};
use winit::event::{Ime, InnerSizeWriter, Modifiers as NativeModifiers};
use winit::event_loop::ActiveEventLoop;
use winit::monitor::MonitorHandle;
#[cfg(any(target_os = "macos", target_os = "windows"))]
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::window::{
    CursorGrabMode, Fullscreen, ImePurpose as WinitIme, Theme, Window, WindowAttributes,
};

#[cfg(feature = "backend-cpu")]
use super::cpu::WindowCpu;
use super::files::FileDrag;
use super::gpu::gpu_error;
use super::input::{TouchPositions, TrackpadHandoff, cursor_icon, ime_input};
use super::key::input_modifiers;
use super::popup::{InTreePopups, PopupWindow};
#[cfg(feature = "backend-cpu")]
use super::{HostBackend, SharedCpuContext};
use super::{
    HostConfig, HostEnvironment, HostError, HostEvent, HostSession, HostedSurface,
    SharedGpuContext, SurfacePaintIdentity, Surfaces, frame_input,
};
use crate::a11y::{Accessibility, GraftTarget};
use crate::dock::{
    DockRect, HostWindowId, MonitorBounds, PresentationTicket, SurfaceId, WindowGeometry,
    WindowMode, accessors, records,
};

records! {
    #[derive(Debug, Clone, Copy, PartialEq)]
    pub struct SurfaceCoordinates {
        pub pixels: [u32; 2], dpi: f64, zoom: f64, policy: UiScalePolicy, snap: UiScaleSnap,
    }
    impl SurfaceCoordinates {
        /// Normalizes unusable scale components to 1.0.
        pub fn new(pixels: [u32; 2], dpi: f64, zoom: f64) -> Self {
            let fallback = |value| if valid_scale(value) { value } else { 1.0 };
            let (dpi, zoom) = (fallback(dpi), fallback(zoom));
            let (dpi, zoom) = if valid_scale(dpi * zoom) { (dpi, zoom) } else { (1.0, 1.0) };
            Self { pixels, dpi, zoom, policy: UiScalePolicy::NativeDpi, snap: UiScaleSnap::Continuous }
        }
        pub fn scale(self) -> f64 { f64::from(self.mapping().scale()) }
        pub fn dpi(self) -> f64 { self.dpi }
        pub fn zoom(self) -> f64 { self.zoom }
        pub(super) fn set_zoom(&mut self, zoom: f64) { *self = Self::new(self.pixels, self.dpi, zoom).with_policy(self.policy, self.snap); }
        #[must_use]
        pub fn with_policy(mut self, policy: UiScalePolicy, snap: UiScaleSnap) -> Self { self.policy = policy; self.snap = snap; self }
        pub fn logical(self, xy: [f64; 2]) -> [f32; 2] { self.mapping().logical_point(xy.map(|p| p as f32)) }
        pub fn logical_delta(self, xy: [f64; 2]) -> [f32; 2] { xy.map(|p| (p / self.scale()) as f32) }
        pub fn surface(self) -> UiSurface { self.mapping().render_surface() }
        pub fn mapping(self) -> SurfaceMapping { self.mapping_with_safe_area(Edges::default()) }
        pub(super) fn mapping_with_safe_area(self, safe_area: Edges<f32>) -> SurfaceMapping {
            self.policy.resolve(self.pixels.map(|px| px as f32), self.dpi as f32, self.zoom as f32, self.snap,
                safe_area.map(|edge| edge * self.dpi as f32))
        }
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
        *self = Self::new(self.pixels, dpi, self.zoom).with_policy(self.policy, self.snap);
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

#[derive(Clone, Copy)]
pub(super) struct WindowOptions {
    pub(super) clear_color: Color,
    present_mode: wgpu::PresentMode,
    transparent: bool,
    pub(super) theme: Option<Theme>,
    #[cfg(feature = "devtools")]
    pub(super) visual_inspector: bool,
    pub(super) scale_policy: UiScalePolicy,
    pub(super) scale_snap: UiScaleSnap,
}

impl From<&HostConfig> for WindowOptions {
    fn from(config: &HostConfig) -> Self {
        Self {
            clear_color: config.clear_color,
            present_mode: config.present_mode,
            transparent: config.transparent,
            theme: config.theme,
            #[cfg(feature = "devtools")]
            visual_inspector: config.visual_inspector,
            scale_policy: config.ui_scale_policy,
            scale_snap: config.ui_scale_snap,
        }
    }
}

fn surface_config(
    surface: &wgpu::Surface<'_>,
    gpu: &SharedGpuContext,
    size: PhysicalSize<u32>,
    options: WindowOptions,
) -> Result<wgpu::SurfaceConfiguration, HostError> {
    let caps = surface.get_capabilities(&gpu.adapter);
    config_from_capabilities(
        &caps,
        size,
        gpu.device.limits().max_texture_dimension_2d,
        options,
    )
    .ok_or_else(|| gpu_error("window surface unsupported by shared adapter"))
}

fn config_from_capabilities(
    caps: &wgpu::SurfaceCapabilities,
    size: PhysicalSize<u32>,
    limit: u32,
    options: WindowOptions,
) -> Option<wgpu::SurfaceConfiguration> {
    use wgpu::{CompositeAlphaMode as Alpha, PresentMode};

    let [width, height] = clamped_pixels(size, limit);
    let format = caps
        .formats
        .iter()
        .copied()
        .find(|format| format.is_srgb())
        .or_else(|| caps.formats.first().copied())?;
    if caps.present_modes.is_empty() {
        return None;
    }
    let present_mode = match options.present_mode {
        mode @ (PresentMode::AutoVsync | PresentMode::AutoNoVsync) => mode,
        mode if caps.present_modes.contains(&mode) => mode,
        _ => PresentMode::AutoVsync,
    };
    let alpha_mode = if options.transparent {
        [Alpha::PreMultiplied, Alpha::Inherit, Alpha::PostMultiplied]
            .into_iter()
            .find(|mode| caps.alpha_modes.contains(mode))
            .unwrap_or(Alpha::Auto)
    } else {
        Alpha::Auto
    };
    Some(wgpu::SurfaceConfiguration {
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        format,
        color_space: wgpu::SurfaceColorSpace::Auto,
        width: width.max(1),
        height: height.max(1),
        present_mode,
        desired_maximum_frame_latency: 2,
        alpha_mode,
        view_formats: Vec::new(),
    })
}

fn window_clear(color: Color, format: wgpu::TextureFormat) -> wgpu::Color {
    let encode = |channel: f32| {
        let channel = f64::from(channel);
        let encoded = if format.is_srgb() {
            channel
        } else {
            let channel = channel.clamp(0.0, 1.0);
            if channel <= 0.0031308 {
                12.92 * channel
            } else {
                1.055 * channel.powf(1.0 / 2.4) - 0.055
            }
        };
        encoded * f64::from(color.a)
    };
    wgpu::Color {
        r: encode(color.r),
        g: encode(color.g),
        b: encode(color.b),
        a: f64::from(color.a),
    }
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
    pub(super) clear_color: wgpu::Color,
}

impl WindowGpu {
    pub(super) fn new(
        surface: wgpu::Surface<'static>,
        gpu: &SharedGpuContext,
        size: PhysicalSize<u32>,
        options: WindowOptions,
    ) -> Result<Option<Self>, HostError> {
        if gpu.errors.is_lost() {
            return Ok(None);
        }
        let config = surface_config(&surface, gpu, size, options)?;
        Ok(gpu.errors.if_live(|| {
            surface.configure(&gpu.device, &config);
            let pass = native_pass(&gpu.renderer, config.format);
            let clear_color = window_clear(options.clear_color, config.format);
            Self {
                pass,
                surface,
                config,
                clear_color,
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
    enabled: bool,
    last_ime_purpose: WinitIme,
    last_sent_ime_area: Option<[f64; 4]>,
}

impl ImeCache {
    fn sync_for_window(
        &mut self,
        query: Option<ImeQuery>,
        coordinates: SurfaceCoordinates,
        send: impl FnMut(ImeUpdate),
    ) {
        let query = query.map(|mut query| {
            query.cursor_area = coordinates.mapping().physical_rect(query.cursor_area);
            query
        });
        self.sync(query, coordinates.dpi().recip(), send);
    }

    fn sync(&mut self, query: Option<ImeQuery>, zoom: f64, mut send: impl FnMut(ImeUpdate)) {
        let Some(query) = query else {
            self.enabled = false;
            if std::mem::take(&mut self.last_ime_allowed) {
                send(ImeUpdate::Allowed(false));
            }
            self.invalidate_cursor_area();
            return;
        };
        let purpose = match query.purpose {
            ImePurpose::Password => WinitIme::Password,
            ImePurpose::Normal
            | ImePurpose::Number
            | ImePurpose::Decimal
            | ImePurpose::Email
            | ImePurpose::Url
            | ImePurpose::Phone
            | ImePurpose::Search => WinitIme::Normal,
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

    fn accepts_event(&mut self, event: &Ime) -> bool {
        match event {
            Ime::Enabled => {
                self.enabled = self.last_ime_allowed;
                self.invalidate_cursor_area();
                false
            }
            Ime::Disabled => std::mem::take(&mut self.enabled),
            Ime::Preedit(..) | Ime::Commit(_) => self.enabled,
        }
    }

    fn input_event(&mut self, event: Ime, transferring: bool) -> Option<fret_core::InputEvent> {
        let accepts = self.accepts_event(&event);
        if accepts && (!transferring || matches!(event, Ime::Commit(_))) {
            return ime_input(event);
        }
        None
    }
}

records! {
    pub(super) struct NativeWindow {
        pub(super) window: Arc<Window>, pub(super) gpu: Option<WindowGpu>, inner_size: PhysicalSize<u32>,
        #[cfg(feature = "backend-cpu")]
        pub(super) cpu: Option<WindowCpu>,
        surface_dirty: bool,
        pub(super) options: WindowOptions,
        pub(super) coordinates: SurfaceCoordinates, pub(super) accesskit: Adapter,
        pub(super) environment: HostEnvironment,
        safe_area: fret_core::layout::Edges<f32>, root_font_size: f32,
        pub(super) revealed: bool, pub(super) occluded: bool,
        pub(super) a11y: Accessibility, pub(super) modifiers: NativeModifiers,
        pub(super) semantic_flush: bool,
        pub(super) cursor: Option<PhysicalPosition<f64>>, pub(super) lock: LockOwner, pub(super) frame: Option<Instant>,
        pub(super) mouse_press: Option<PhysicalPosition<f64>>,
        pub(super) trackpad: TrackpadHandoff,
        pub(super) caret_clock: CaretClock,
        ime: ImeCache,
        pub(super) transfer_blur: bool,
        ui_cursor: CursorIcon,
        lock_cursor_visible: bool,
        pub(super) touches: TouchPositions,
        pub(super) files: FileDrag,
        pub(super) popup: Option<PopupWindow>,
        pub(super) in_tree_popups: InTreePopups,
        pub(super) extracted: Option<SurfacePaintIdentity>, pub(super) retiring: bool, pub(super) active: Option<SurfaceId>,
        pub(super) pending: Option<(SurfaceId, Option<PresentationTicket>)>,
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        pub(super) focused_at: Option<Instant>,
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        pub(super) cursor_entered: bool,
    }
}

impl NativeWindow {
    accessors! {
        fn new(window: Arc<Window>, accesskit: Adapter, options: WindowOptions) -> Self = {
            let inner_size = window.inner_size();
            let coordinates = SurfaceCoordinates::new([inner_size.width, inner_size.height], window.scale_factor(), 1.0)
                .with_policy(options.scale_policy, options.scale_snap);
            let mut environment = HostEnvironment::native(&window, None, None);
            environment.theme = options.theme.or(environment.theme);
            Self {
                environment, options,
                safe_area: Default::default(),
                root_font_size: fret_core::layout::ViewportMetrics::new([0.0; 2]).root_font_size,
                revealed: false, occluded: false,
                window, gpu: None, inner_size, surface_dirty: false, coordinates, accesskit,
                #[cfg(feature = "backend-cpu")]
                cpu: None,
                a11y: Accessibility::default(),
                semantic_flush: false,
                modifiers: NativeModifiers::default(), cursor: None, lock: LockOwner::None,
                mouse_press: None, trackpad: TrackpadHandoff::default(),
                caret_clock: CaretClock::new(Instant::now()), ime: ImeCache::default(),
                transfer_blur: false,
                ui_cursor: CursorIcon::Default,
                lock_cursor_visible: true,
                touches: TouchPositions::default(),
                files: FileDrag::default(),
                popup: None,
                in_tree_popups: InTreePopups::default(),
                frame: None, extracted: None, retiring: false, active: None, pending: None,
                #[cfg(not(any(target_os = "macos", target_os = "windows")))]
                focused_at: None,
                #[cfg(not(any(target_os = "macos", target_os = "windows")))]
                cursor_entered: false,
            }
        };
    }

    pub(super) fn workspace_geometry(&self) -> WindowGeometry {
        let mode = if self.window.fullscreen().is_some() {
            WindowMode::Fullscreen
        } else if self.window.is_maximized() {
            WindowMode::Maximized
        } else {
            WindowMode::Windowed
        };
        // Winit interprets startup positions as client origins on macOS.
        let position = if cfg!(target_os = "macos") {
            self.window.inner_position()
        } else {
            self.window.outer_position()
        };
        sampled_workspace_geometry(
            mode,
            self.window.inner_size(),
            position.ok(),
            self.window.scale_factor(),
        )
    }

    pub(super) fn show(
        &mut self,
        surface: Option<SurfaceId>,
        surfaces: &mut Surfaces,
        now: Instant,
    ) -> Option<SurfaceId> {
        if self.active == surface {
            if surface.is_none() {
                self.clear_accessibility();
            }
            return self.active;
        }
        let mut previous_ui = self.active_surface(surfaces).map(|(_, ui)| ui);
        self.in_tree_popups.close_all(previous_ui.as_deref_mut());
        if let Some(ui) = previous_ui {
            self.caret_clock.tick(ui, now);
        } else {
            self.caret_clock = CaretClock::new(now);
        }
        self.a11y.reset();
        self.touches.clear();
        self.mouse_press = None;
        self.trackpad.reset();
        self.files = FileDrag::default();
        self.transfer_blur = false;
        self.disable_ime();
        self.set_lock(LockOwner::None);
        let previous = std::mem::replace(&mut self.active, surface);
        self.semantic_flush = false;
        if surface.is_none() {
            self.clear_accessibility();
        }
        previous
    }

    fn clear_accessibility(&mut self) {
        self.a11y
            .clear_window_if_active(|update| self.accesskit.update_if_active(update));
    }

    pub(super) fn publish_accessibility(
        &mut self,
        ui: Option<&mut HostedSurface>,
        text: &mut fret_core::text::TextLayoutCache,
    ) {
        publish_accessibility(&mut self.a11y, ui, self.coordinates, text, |update| {
            self.accesskit.update_if_active(update);
        });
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
        let pixels = clamped_pixels(size, limit);
        if self.coordinates.pixels != pixels {
            self.coordinates.pixels = pixels;
            self.extracted = None;
            self.surface_dirty = true;
            #[cfg(feature = "backend-cpu")]
            if let Some(cpu) = &mut self.cpu {
                cpu.invalidate();
            }
        }
        if !pixels.contains(&0) {
            self.window.request_redraw();
        }
    }

    pub(super) fn refresh_surface(&mut self, gpu: &SharedGpuContext) {
        self.surface_dirty = true;
        self.resize(Some(gpu), self.window.inner_size());
    }

    pub(super) fn configure_surface(&mut self, gpu: &SharedGpuContext) {
        let [width, height] = self.coordinates.pixels;
        if self.surface_dirty
            && width != 0
            && height != 0
            && let Some(graphics) = &mut self.gpu
            && gpu
                .errors
                .if_live(|| {
                    graphics.config.width = width;
                    graphics.config.height = height;
                    graphics.surface.configure(&gpu.device, &graphics.config);
                })
                .is_some()
        {
            self.surface_dirty = false;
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
        self.surface_dirty = false;
        self.extracted = None;
        self.window.request_redraw();
    }

    pub(super) fn frame_input(&self, ui: &HostedSurface, dt: f32) -> SurfaceFrameInput {
        let mapping = self.coordinates.mapping_with_safe_area(self.safe_area);
        let mut input = frame_input(ui.root, mapping.render_surface(), dt).with_mapping(mapping);
        input.viewport.root_font_size = self.root_font_size;
        if self.popup.is_some() {
            input.root_sizing = fret_core::layout::RootSizing::Pane;
        }
        input
    }

    pub(super) fn sync_surface_environment(
        &mut self,
        surface: SurfaceId,
        ui: &mut HostedSurface,
        app: &mut impl super::HostApp,
        input: &mut SurfaceFrameInput,
    ) {
        self.safe_area = self
            .environment
            .sync(surface, ui, app, input, self.coordinates);
        self.root_font_size = input.viewport.root_font_size;
    }

    pub(super) fn point(&self, cursor: PhysicalPosition<f64>) -> Option<[f32; 2]> {
        self.coordinates
            .mapping()
            .hit_point([cursor.x as f32, cursor.y as f32])
    }

    pub(super) fn dock_container(&self) -> DockRect {
        DockRect::new([0.0; 2], self.coordinates.mapping().logical_size())
    }

    pub(super) fn set_ui_cursor(&mut self, icon: CursorIcon) -> bool {
        if self.ui_cursor == icon {
            return false;
        }
        if let Some(cursor) = cursor_icon(icon) {
            self.window.set_cursor(cursor);
        }
        self.ui_cursor = icon;
        self.window
            .set_cursor_visible(self.lock_cursor_visible && icon != CursorIcon::None);
        true
    }

    pub(super) fn reveal_on_present(&mut self) {
        if !self.revealed {
            self.revealed = true;
            if self.window.is_visible() != Some(true) {
                self.window.set_visible(true);
            }
        }
    }

    pub(super) fn pointer_lock(&mut self, request: bool, hide_cursor: bool) -> bool {
        if !matches!(self.lock, LockOwner::None | LockOwner::FretWidget) {
            return !request;
        }
        self.set_lock_with_cursor(
            if request {
                LockOwner::FretWidget
            } else {
                LockOwner::None
            },
            hide_cursor,
        )
    }

    pub(super) fn set_lock(&mut self, owner: LockOwner) -> bool {
        self.set_lock_with_cursor(owner, true)
    }

    fn set_lock_with_cursor(&mut self, owner: LockOwner, hide_widget_cursor: bool) -> bool {
        apply_cursor_lock(
            &mut self.lock,
            owner,
            hide_widget_cursor,
            |mode| self.window.set_cursor_grab(mode).is_ok(),
            |visible| {
                self.lock_cursor_visible = visible;
                self.window
                    .set_cursor_visible(visible && self.ui_cursor != CursorIcon::None);
            },
        )
    }

    pub(super) fn update_ime(
        &mut self,
        ui: &mut HostedSurface,
        text: &mut fret_core::text::TextLayoutCache,
    ) {
        if self.transfer_blur {
            return;
        }
        self.sync_ime(ui.tree.ime_query(ui.root, text));
    }

    pub(super) fn disable_ime(&mut self) {
        self.sync_ime(None);
    }

    pub(super) fn ime_event(
        &mut self,
        event: Ime,
        transferring: bool,
    ) -> Option<fret_core::InputEvent> {
        self.ime.input_event(event, transferring)
    }

    pub(super) fn invalidate_ime_area(&mut self) -> bool {
        self.ime.invalidate_cursor_area()
    }

    fn sync_ime(&mut self, query: Option<ImeQuery>) {
        let window = &self.window;
        self.ime
            .sync_for_window(query, self.coordinates, |update| match update {
                ImeUpdate::Allowed(allowed) => window.set_ime_allowed(allowed),
                ImeUpdate::Purpose(purpose) => window.set_ime_purpose(purpose),
                ImeUpdate::CursorArea([x, y, width, height]) => window.set_ime_cursor_area(
                    LogicalPosition::new(x, y),
                    LogicalSize::new(width, height),
                ),
            });
    }
}

pub(super) fn apply_cursor_lock(
    current: &mut LockOwner,
    owner: LockOwner,
    hide_widget_cursor: bool,
    mut grab: impl FnMut(CursorGrabMode) -> bool,
    set_visible: impl FnOnce(bool),
) -> bool {
    let visible = match owner {
        LockOwner::None => true,
        LockOwner::FretWidget => !hide_widget_cursor,
        LockOwner::EngineFpsLook | LockOwner::EngineCameraOrbit => false,
    };
    if owner == *current {
        if owner == LockOwner::FretWidget {
            set_visible(visible);
        }
        return true;
    }
    if *current != LockOwner::None && owner != LockOwner::None {
        return false;
    }
    let grabbed = if owner == LockOwner::None {
        grab(CursorGrabMode::None)
    } else {
        grab(CursorGrabMode::Locked) || grab(CursorGrabMode::Confined)
    };
    if grabbed {
        set_visible(visible);
        *current = owner;
    }
    grabbed
}

pub(super) fn publish_accessibility(
    bridge: &mut Accessibility,
    ui: Option<&mut HostedSurface>,
    coordinates: SurfaceCoordinates,
    text: &mut fret_core::text::TextLayoutCache,
    deliver: impl FnMut(&mut dyn FnMut() -> accesskit::TreeUpdate),
) {
    let Some(ui) = ui else {
        bridge.clear_window_if_active(deliver);
        return;
    };
    let target = GraftTarget {
        tree_id: ui.tree_id,
        scale: coordinates.scale(),
    };
    bridge.update_if_active(&ui.tree, ui.root, text, target, deliver);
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
        let observed_hit = (window.cursor_entered && in_client(cursor, window.coordinates.pixels)).then_some((observed, cursor));
        if observed != source && observed_hit.is_some() {
            return observed_hit;
        }
        let origin = |window: &Window| window.inner_position().or_else(|error| {
            if window.is_decorated() { Err(error) } else { window.outer_position() }
        }).ok();
        let Some(from) = origin(&window.window) else { return observed_hit };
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
        }).max_by_key(|(id, _, focused_at)| (*focused_at, id.0)).map(|(id, point, _)| (id, point)).or(observed_hit)
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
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
    let mut attributes = Window::default_attributes()
        .with_title(&config.title)
        .with_visible(false)
        .with_resizable(config.resizable)
        .with_decorations(config.decorations)
        .with_transparent(config.transparent)
        .with_theme(config.theme)
        .with_inner_size(LogicalSize::new(config.width, config.height));
    if let Some([width, height]) = config.min_size {
        attributes = attributes.with_min_inner_size(LogicalSize::new(width, height));
    }
    if let Some([width, height]) = config.max_size {
        attributes = attributes.with_max_inner_size(LogicalSize::new(width, height));
    }
    if let Some([x, y]) = config.position {
        return attributes.with_position(PhysicalPosition::new(x, y));
    }
    attributes
}

pub(super) fn restored_window_attributes(
    config: &HostConfig,
    geometry: WindowGeometry,
    monitor: Option<MonitorHandle>,
) -> WindowAttributes {
    let [width, height] = geometry.size;
    let mut attributes = window_attributes(config).with_inner_size(LogicalSize::new(width, height));
    attributes.position = geometry.position.map(workspace_position);
    match geometry.mode {
        WindowMode::Windowed => attributes,
        WindowMode::Maximized => attributes.with_maximized(true),
        WindowMode::Fullscreen => attributes.with_fullscreen(Some(Fullscreen::Borderless(monitor))),
    }
}

pub(super) fn workspace_position([x, y]: [i32; 2]) -> Position {
    if cfg!(target_os = "macos") {
        LogicalPosition::new(x, y).into()
    } else {
        PhysicalPosition::new(x, y).into()
    }
}

pub(super) fn sampled_workspace_geometry(
    mode: WindowMode,
    size: PhysicalSize<u32>,
    position: Option<PhysicalPosition<i32>>,
    scale: f64,
) -> WindowGeometry {
    let size = size.to_logical::<u32>(scale);
    let position = position.map(|point| {
        if cfg!(target_os = "macos") {
            // Winit scaled the entire AppKit desktop position by this window's backing scale.
            let point = point.to_logical::<i32>(scale);
            [point.x, point.y]
        } else {
            [point.x, point.y]
        }
    });
    WindowGeometry {
        mode,
        size: [size.width, size.height],
        position,
    }
}

#[cfg(target_os = "macos")]
pub(super) fn workspace_monitor_bounds(
    monitor: &MonitorHandle,
    primary: bool,
    config: &HostConfig,
) -> MonitorBounds {
    use objc2_app_kit::{NSScreen, NSWindow, NSWindowStyleMask};
    use objc2_foundation::{MainThreadMarker, NSNumber, NSPoint, NSRect, NSSize, NSString};
    use winit::platform::macos::MonitorHandleExtMacOS;

    let scale = monitor.scale_factor();
    let origin = monitor.position().to_logical::<f64>(scale);
    let size = monitor.size().to_logical::<u32>(scale);
    let fallback = MonitorBounds {
        position: [origin.x.round() as i32, origin.y.round() as i32],
        size: [size.width, size.height],
        scale_factor: 1.0,
        primary,
    };
    let Some(main) = MainThreadMarker::new() else {
        return fallback;
    };
    let screens = NSScreen::screens(main);
    let key = NSString::from_str("NSScreenNumber");
    let Some(screen) = screens.iter().find(|screen| {
        screen
            .deviceDescription()
            .objectForKey(&key)
            .and_then(|value| value.downcast::<NSNumber>().ok())
            .is_some_and(|number| number.unsignedIntValue() == monitor.native_id())
    }) else {
        return fallback;
    };
    let frame = screen.frame();
    let visible = screen.visibleFrame();
    // Match winit's top-left content coordinates while keeping the title bar in the work area.
    let content = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(800.0, 600.0));
    let decoration = if config.decorations {
        NSWindow::frameRectForContentRect_styleMask(content, NSWindowStyleMask::Titled, main)
    } else {
        content
    };
    let x = origin.x + visible.origin.x - frame.origin.x;
    let y = origin.y + frame.origin.y + frame.size.height - visible.origin.y - visible.size.height;
    let left = (x - decoration.origin.x).ceil() as i32;
    let top =
        (y + decoration.origin.y + decoration.size.height - content.size.height).ceil() as i32;
    let right = (x + visible.size.width - decoration.origin.x - decoration.size.width
        + content.size.width)
        .floor() as i32;
    let bottom = (y + visible.size.height + decoration.origin.y).floor() as i32;
    MonitorBounds {
        position: [left, top],
        size: [
            right.saturating_sub(left).max(0) as u32,
            bottom.saturating_sub(top).max(0) as u32,
        ],
        ..fallback
    }
}

#[cfg(not(target_os = "macos"))]
pub(super) fn workspace_monitor_bounds(
    monitor: &MonitorHandle,
    primary: bool,
    #[cfg(target_os = "linux")] desktop_work_area: Option<[i32; 4]>,
) -> MonitorBounds {
    let position = monitor.position();
    let size = monitor.size();
    let bounds = MonitorBounds {
        position: [position.x, position.y],
        size: [size.width, size.height],
        scale_factor: monitor.scale_factor(),
        primary,
    };
    #[cfg(target_os = "windows")]
    {
        use winsafe::{HMONITOR, POINT, co::MONITOR};
        let [x, y] = std::array::from_fn(|axis| {
            bounds.position[axis].saturating_add_unsigned(bounds.size[axis] / 2)
        });
        let native = HMONITOR::MonitorFromPoint(POINT::with(x, y), MONITOR::DEFAULTTONEAREST);
        if let Ok(info) = native.GetMonitorInfo() {
            let area = info.rcWork;
            return MonitorBounds {
                position: [area.left, area.top],
                size: [
                    (area.right - area.left) as u32,
                    (area.bottom - area.top) as u32,
                ],
                ..bounds
            };
        }
    }
    #[cfg(target_os = "linux")]
    if let Some([left, top, width, height]) = desktop_work_area {
        let [x, y] = bounds.position;
        let right = x
            .saturating_add_unsigned(bounds.size[0])
            .min(left.saturating_add(width));
        let bottom = y
            .saturating_add_unsigned(bounds.size[1])
            .min(top.saturating_add(height));
        let left = left.max(x);
        let top = top.max(y);
        if right > left && bottom > top {
            return MonitorBounds {
                position: [left, top],
                size: [right.abs_diff(left), bottom.abs_diff(top)],
                ..bounds
            };
        }
    }
    bounds
}

#[cfg(target_os = "linux")]
pub(super) fn workspace_x11_work_area(event_loop: &ActiveEventLoop) -> Option<[i32; 4]> {
    use winit::platform::x11::ActiveEventLoopExtX11;
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{AtomEnum, ConnectionExt};

    if !event_loop.is_x11() {
        return None;
    }
    let (connection, index) = x11rb::connect(None).ok()?;
    let root = connection.setup().roots.get(index)?.root;
    let property = |name| Some(connection.intern_atom(true, name).ok()?.reply().ok()?.atom);
    let desktop = connection
        .get_property(
            false,
            root,
            property(b"_NET_CURRENT_DESKTOP")?,
            AtomEnum::CARDINAL,
            0,
            1,
        )
        .ok()?
        .reply()
        .ok()?
        .value32()?
        .next()?;
    let area = connection
        .get_property(
            false,
            root,
            property(b"_NET_WORKAREA")?,
            AtomEnum::CARDINAL,
            desktop.checked_mul(4)?,
            4,
        )
        .ok()?
        .reply()
        .ok()?;
    let mut values = area.value32()?;
    Some([
        values.next()? as i32,
        values.next()? as i32,
        values.next()? as i32,
        values.next()? as i32,
    ])
}

impl HostSession {
    pub(super) fn open(
        &mut self,
        event_loop: &ActiveEventLoop,
        id: HostWindowId,
        attributes: WindowAttributes,
        options: WindowOptions,
    ) -> Result<(), HostError> {
        #[cfg(feature = "backend-cpu")]
        let window = self.open_with_backend(event_loop, attributes, options)?;
        #[cfg(not(feature = "backend-cpu"))]
        let window = {
            let mut window = self.create_native_window(event_loop, attributes, options)?;
            self.open_gpu_window(&mut window)?;
            window
        };
        if !DEFER_WINDOW_REVEAL {
            window.window.set_visible(true);
        }
        self.native.insert(window.window.id(), id);
        self.windows.insert(id, window);
        Ok(())
    }

    fn create_native_window(
        &self,
        event_loop: &ActiveEventLoop,
        attributes: WindowAttributes,
        mut options: WindowOptions,
    ) -> Result<NativeWindow, HostError> {
        options.transparent = attributes.transparent;
        let window = Arc::new(event_loop.create_window(attributes.with_theme(options.theme))?);
        if options.theme.is_some() {
            window.set_theme(options.theme);
        }
        let proxy = self.proxy.as_ref().expect("running host").clone();
        let accesskit = Adapter::with_event_loop_proxy(event_loop, &window, proxy);
        Ok(NativeWindow::new(window, accesskit, options))
    }

    fn open_gpu_window(&mut self, window: &mut NativeWindow) -> Result<(), HostError> {
        if let Some(instance) = &self.instance
            && self.lost_gpu().is_none()
        {
            let surface = instance
                .create_surface(Arc::clone(&window.window))
                .map_err(gpu_error)?;
            self.ensure_gpu(Some(&surface))?;
            let size = window.inner_size;
            if let Some(gpu) = &self.gpu
                && let Some(graphics) = WindowGpu::new(surface, gpu, size, window.options)?
            {
                window.install_gpu(graphics, size);
            }
            if self.windows.is_empty() && self.prefers_hardware_gpu() && self.lost_gpu().is_some() {
                return Err(gpu_error("device lost during startup"));
            }
        }
        Ok(())
    }

    #[cfg(feature = "backend-cpu")]
    fn open_with_backend(
        &mut self,
        event_loop: &ActiveEventLoop,
        attributes: WindowAttributes,
        options: WindowOptions,
    ) -> Result<NativeWindow, HostError> {
        if self.config.backend == HostBackend::Cpu || self.cpu.is_some() {
            return self.open_cpu_window(event_loop, attributes, options);
        }
        let mut window = self.create_native_window(event_loop, attributes.clone(), options)?;
        match self.open_gpu_window(&mut window) {
            Err(error) if self.windows.is_empty() && self.prefers_hardware_gpu() => {
                // Release the GPU's window surface before initializing software presentation.
                drop(window);
                self.gpu = None;
                self.instance = None;
                self.open_cpu_window(event_loop, attributes, options)
                    .map_err(|cpu| HostError::BackendStartup {
                        gpu: error.to_string(),
                        cpu: Box::new(cpu),
                    })
            }
            result => result.map(|()| window),
        }
    }

    #[cfg(feature = "backend-cpu")]
    fn open_cpu_window(
        &mut self,
        event_loop: &ActiveEventLoop,
        attributes: WindowAttributes,
        options: WindowOptions,
    ) -> Result<NativeWindow, HostError> {
        let mut window =
            self.create_native_window(event_loop, attributes.with_transparent(false), options)?;
        let cpu = match &mut self.cpu {
            Some(cpu) => cpu,
            slot => slot.insert(SharedCpuContext::new(event_loop.owned_display_handle())?),
        };
        window.cpu = Some(cpu.create_window(Arc::clone(&window.window))?);
        Ok(window)
    }

    records! {
        pub(super) fn retire(&mut self, event_loop: &ActiveEventLoop, id: HostWindowId) {
            self.clear_drag(event_loop, Some(id));
            let Some(window) = live_window(&mut self.windows, id) else { return; };
            let Some(ticket) = self.dock.begin_retirement(id) else { return; };
            window.show(None, &mut self.surfaces, Instant::now());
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
            for window in self.windows.values_mut() {
                if let Some((_, Some(ticket))) = window.pending.take() {
                    self.drag.settle_dock(&mut self.dock, ticket, false);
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
