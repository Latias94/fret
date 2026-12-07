use fret_render::Color;
#[cfg(feature = "backend-wgpu")]
use fret_render::ColorTransfer;
#[cfg(feature = "backend-wgpu")]
use fret_wgpu::{UiPassState, WgpuUiRenderer};
use winit::{dpi::PhysicalSize, event::SurfaceSizeWriter, window::Theme};

use super::super::HostConfig;
#[cfg(feature = "backend-wgpu")]
use super::super::{HostError, SharedGpuContext, gpu::gpu_error};
#[cfg(all(test, feature = "backend-wgpu"))]
use super::SurfaceCoordinates;
use super::{NativeWindow, window_seam::clamped_pixels};
use fret_core::{UiScalePolicy, UiScaleSnap};

#[derive(Clone, Copy)]
pub(in crate::session) struct WindowOptions {
    pub(in crate::session) clear_color: Color,
    #[cfg(feature = "backend-wgpu")]
    pub(super) present_mode: wgpu::PresentMode,
    #[cfg(feature = "backend-wgpu")]
    pub(super) transparent: bool,
    pub(in crate::session) theme: Option<Theme>,
    #[cfg(feature = "devtools")]
    pub(in crate::session) visual_inspector: bool,
    pub(in crate::session) scale_policy: UiScalePolicy,
    pub(in crate::session) scale_snap: UiScaleSnap,
}

impl From<&HostConfig> for WindowOptions {
    fn from(config: &HostConfig) -> Self {
        Self {
            clear_color: config.clear_color,
            #[cfg(feature = "backend-wgpu")]
            present_mode: config.present_mode,
            #[cfg(feature = "backend-wgpu")]
            transparent: config.transparent,
            theme: config.theme,
            #[cfg(feature = "devtools")]
            visual_inspector: config.visual_inspector,
            scale_policy: config.ui_scale_policy,
            scale_snap: config.ui_scale_snap,
        }
    }
}

#[cfg(feature = "backend-wgpu")]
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

#[cfg(feature = "backend-wgpu")]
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

#[cfg(feature = "backend-wgpu")]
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

#[cfg(feature = "backend-wgpu")]
fn native_pass(renderer: &WgpuUiRenderer, format: wgpu::TextureFormat) -> UiPassState {
    let mut pass = renderer.create_pass_state();
    pass.set_glyph_display_transfer(ColorTransfer::Srgb);
    if !format.is_srgb() {
        pass.set_target_encoding(ColorTransfer::Srgb);
    }
    pass
}

#[cfg(feature = "backend-wgpu")]
fn configured_pixels(size: PhysicalSize<u32>, config: &wgpu::SurfaceConfiguration) -> [u32; 2] {
    [size.width.min(config.width), size.height.min(config.height)]
}

#[cfg(feature = "backend-wgpu")]
pub(in crate::session) struct WindowGpu {
    pub(in crate::session) pass: UiPassState,
    pub(in crate::session) surface: wgpu::Surface<'static>,
    pub(in crate::session) config: wgpu::SurfaceConfiguration,
    pub(in crate::session) clear_color: wgpu::Color,
}

#[cfg(feature = "backend-wgpu")]
impl WindowGpu {
    pub(in crate::session) fn new(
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

impl NativeWindow {
    pub(in crate::session) fn resize(&mut self, size: PhysicalSize<u32>, limit: Option<u32>) {
        self.inner_size = size;
        let pixels = clamped_pixels(size, limit.unwrap_or(u32::MAX));
        if self.coordinates.pixels != pixels {
            self.coordinates.pixels = pixels;
            self.extracted = None;
            #[cfg(feature = "backend-wgpu")]
            {
                self.surface_dirty = true;
            }
            #[cfg(feature = "backend-cpu")]
            if let Some(cpu) = &mut self.cpu {
                cpu.invalidate();
            }
        }
        if !pixels.contains(&0) {
            self.request_redraw();
        }
    }

    #[cfg(feature = "backend-wgpu")]
    pub(in crate::session) fn refresh_surface(&mut self, gpu: &SharedGpuContext) {
        self.surface_dirty = true;
        self.resize(
            self.window.surface_size(),
            Some(gpu.device.limits().max_texture_dimension_2d),
        );
    }

    #[cfg(feature = "backend-wgpu")]
    pub(in crate::session) fn configure_surface(&mut self, gpu: &SharedGpuContext) {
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

    pub(in crate::session) fn scale_factor_changed(
        &mut self,
        scale_factor: f64,
        mut surface_size_writer: SurfaceSizeWriter,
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
        let size = if let Ok(proposed) = surface_size_writer.surface_size() {
            self.coordinates
                .change_dpi(scale_factor, self.inner_size, None);
            limit.and_then(|limit| super::window_seam::oversized_proposal(proposed, limit))
        } else {
            self.coordinates
                .change_dpi(scale_factor, self.inner_size, limit)
        };
        if let Some(size) = size {
            // Winit applies the request after the callback. Configure on SurfaceResized.
            let _ = surface_size_writer.request_surface_size(size);
        }
        self.invalidate_ime_area();
        self.extracted = None;
        self.request_redraw();
    }

    #[cfg(feature = "backend-wgpu")]
    pub(in crate::session) fn install_gpu(&mut self, graphics: WindowGpu, size: PhysicalSize<u32>) {
        self.inner_size = size;
        self.coordinates.pixels = configured_pixels(size, &graphics.config);
        self.gpu = Some(graphics);
        self.surface_dirty = false;
        self.extracted = None;
        self.request_redraw();
    }
}

#[cfg(all(test, feature = "backend-wgpu"))]
#[path = "../../../tests/support/native_gpu_window.rs"]
mod native_gpu_window;
