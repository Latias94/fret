use std::{
    fmt::Display,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
};

use fret_wgpu::WgpuUiRenderer;
use wasm_bindgen::prelude::JsError;
use web_sys::HtmlCanvasElement;

pub(crate) fn error(message: impl Display) -> JsError {
    JsError::new(&message.to_string())
}

/// Owns the browser surface. Each demo owns its scene and records into the acquired view.
pub(crate) struct GpuCanvas {
    surface: wgpu::Surface<'static>,
    pub(crate) adapter: wgpu::Adapter,
    pub(crate) device: wgpu::Device,
    pub(crate) queue: wgpu::Queue,
    pub(crate) format: wgpu::TextureFormat,
    config: wgpu::SurfaceConfiguration,
    lost: Arc<AtomicBool>,
    failed: Arc<AtomicBool>,
}

impl GpuCanvas {
    pub(crate) async fn create(
        canvas: HtmlCanvasElement,
        [width, height]: [u32; 2],
    ) -> Result<Self, JsError> {
        canvas.set_width(width);
        canvas.set_height(height);
        let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
        descriptor.backends = wgpu::Backends::BROWSER_WEBGPU;
        let instance = wgpu::Instance::new(descriptor);
        let surface = instance
            .create_surface(wgpu::SurfaceTarget::Canvas(canvas))
            .map_err(error)?;
        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                compatible_surface: Some(&surface),
                ..Default::default()
            })
            .await
            .map_err(error)?;
        let (device, queue) = adapter
            .request_device(&wgpu::DeviceDescriptor {
                required_limits: WgpuUiRenderer::required_limits()
                    .using_resolution(adapter.limits()),
                required_features: WgpuUiRenderer::required_features(),
                ..Default::default()
            })
            .await
            .map_err(error)?;
        let lost = Arc::new(AtomicBool::new(false));
        let signal = Arc::clone(&lost);
        device.set_device_lost_callback(move |_, _| signal.store(true, Relaxed));
        let failed = Arc::new(AtomicBool::new(false));
        let signal = Arc::clone(&failed);
        device.on_uncaptured_error(Arc::new(move |_| signal.store(true, Relaxed)));

        let mut config = surface
            .get_default_config(&adapter, width, height)
            .ok_or_else(|| error("No compatible WebGPU canvas format"))?;
        let srgb = config.format.add_srgb_suffix();
        let format = if srgb != config.format
            && adapter
                .get_texture_format_features(srgb)
                .allowed_usages
                .contains(wgpu::TextureUsages::RENDER_ATTACHMENT)
        {
            config.view_formats.push(srgb);
            srgb
        } else {
            config.format
        };
        let validation = device.push_error_scope(wgpu::ErrorFilter::Validation);
        surface.configure(&device, &config);
        if let Some(failure) = validation.pop().await {
            return Err(error(failure));
        }
        Ok(Self {
            surface,
            adapter,
            device,
            queue,
            format,
            config,
            lost,
            failed,
        })
    }

    pub(crate) fn check(&self) -> Result<(), JsError> {
        if self.lost.load(Relaxed) {
            return Err(error("WebGPU device lost"));
        }
        if self.failed.load(Relaxed) {
            return Err(error("WebGPU reported an uncaptured device error"));
        }
        Ok(())
    }

    pub(crate) fn frame(
        &self,
        mut draw: impl FnMut(&wgpu::TextureView) -> Result<(), JsError>,
    ) -> Result<bool, JsError> {
        use wgpu::CurrentSurfaceTexture::*;
        self.check()?;
        let (frame, suboptimal) = match self.surface.get_current_texture() {
            Success(frame) => (frame, false),
            Suboptimal(frame) => (frame, true),
            Outdated => {
                self.surface.configure(&self.device, &self.config);
                return Ok(false);
            }
            Lost => return Err(error("WebGPU canvas surface lost")),
            Validation => return Err(error("WebGPU canvas configuration rejected")),
            _ => return Ok(false),
        };
        let view = frame.texture.create_view(&wgpu::TextureViewDescriptor {
            format: Some(self.format),
            ..Default::default()
        });
        draw(&view)?;
        self.queue.present(frame);
        if suboptimal {
            self.surface.configure(&self.device, &self.config);
        }
        Ok(true)
    }
}
