use fret_render::Color;
use winit::{dpi::PhysicalSize, event::SurfaceSizeWriter, window::Theme};

use super::super::HostConfig;
#[cfg(feature = "backend-wgpu")]
use super::super::SharedGpuContext;
#[cfg(all(test, feature = "backend-wgpu"))]
use super::SurfaceCoordinates;
use super::{NativeWindow, window_seam::clamped_pixels};
#[cfg(feature = "backend-wgpu")]
use crate::surface::GpuOptions;
#[cfg(feature = "backend-wgpu")]
pub(in crate::session) use crate::surface::WindowGpu;
use fret_core::{UiScalePolicy, UiScaleSnap};

#[derive(Clone, Copy)]
pub(in crate::session) struct WindowOptions {
    pub(in crate::session) clear_color: Color,
    #[cfg(feature = "backend-wgpu")]
    pub(super) present_mode: wgpu::PresentMode,
    #[cfg(feature = "backend-wgpu")]
    pub(super) display_color: crate::surface::DisplayColor,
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
            display_color: config.display_color,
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
impl WindowOptions {
    pub(in crate::session) fn gpu(self) -> GpuOptions {
        GpuOptions {
            clear_color: self.clear_color,
            present_mode: self.present_mode,
            transparent: self.transparent,
            color: self.display_color,
        }
    }
}

#[cfg(feature = "backend-wgpu")]
fn configured_pixels(size: PhysicalSize<u32>, config: &wgpu::SurfaceConfiguration) -> [u32; 2] {
    [size.width.min(config.width), size.height.min(config.height)]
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
