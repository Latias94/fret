use fret_cpu::{CpuFrameStats, CpuUiRenderer};
use fret_render::{DamageRegion, DrawList, FontResolver};
use wasm_bindgen::{Clamped, JsCast, JsValue};
use web_sys::{CanvasRenderingContext2d, HtmlCanvasElement, ImageData};

use super::{CpuPresentError, Framebuffer, PresentFrame, pixel_rects};
use crate::HostBackend;

/// The presenter selected for a browser canvas. The application drives the frame loop.
#[derive(Debug)]
pub enum BrowserPresenter {
    Wgpu {
        surface: wgpu::Surface<'static>,
        adapter: wgpu::Adapter,
        device: wgpu::Device,
        queue: wgpu::Queue,
    },
    Cpu(CpuPresenter),
}

/// Browser canvas startup failed.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum BrowserPresentError {
    #[error(transparent)]
    Adapter(#[from] wgpu::RequestAdapterError),
    #[error(transparent)]
    Device(#[from] wgpu::RequestDeviceError),
    #[error(transparent)]
    Surface(#[from] wgpu::CreateSurfaceError),
    #[error(transparent)]
    Cpu(#[from] CpuPresentError),
}

impl BrowserPresenter {
    /// Selects a backend on a canvas whose rendering context has not been acquired.
    /// `Auto` tries WebGPU before falling back to Canvas2D. GPU applications configure
    /// the returned surface and manage their frame loop.
    pub async fn new(
        canvas: HtmlCanvasElement,
        backend: HostBackend,
    ) -> Result<Self, BrowserPresentError> {
        match backend {
            HostBackend::Cpu => Ok(Self::Cpu(CpuPresenter::new(canvas)?)),
            HostBackend::Wgpu => Self::webgpu(canvas).await,
            HostBackend::Auto => match Self::webgpu(canvas.clone()).await {
                Ok(presenter) => Ok(presenter),
                Err(_) => Ok(Self::Cpu(CpuPresenter::new(canvas)?)),
            },
        }
    }

    async fn webgpu(canvas: HtmlCanvasElement) -> Result<Self, BrowserPresentError> {
        let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
        descriptor.backends = wgpu::Backends::BROWSER_WEBGPU;
        let instance = wgpu::Instance::new(descriptor);
        // Creating a surface fixes the canvas context type. Ensure the GPU can provide
        // both an adapter and a device while Canvas2D is still an option.
        let adapter = instance.request_adapter(&Default::default()).await?;
        let (device, queue) = adapter.request_device(&Default::default()).await?;
        let surface = instance.create_surface(wgpu::SurfaceTarget::Canvas(canvas))?;
        Ok(Self::Wgpu {
            surface,
            adapter,
            device,
            queue,
        })
    }
}

/// Presents software frames to a browser canvas. The application drives the frame loop.
#[derive(Debug)]
pub struct CpuPresenter {
    canvas: HtmlCanvasElement,
    context: CanvasRenderingContext2d,
    frame: Framebuffer,
    rect_pixels: Vec<u8>,
}

impl CpuPresenter {
    pub fn new(canvas: HtmlCanvasElement) -> Result<Self, CpuPresentError> {
        let context = canvas
            .get_context("2d")
            .map_err(canvas_error)?
            .and_then(|context| context.dyn_into().ok())
            .ok_or_else(|| CpuPresentError::Platform("Canvas2D context is unavailable".into()))?;
        Ok(Self {
            canvas,
            context,
            frame: Framebuffer::default(),
            rect_pixels: Vec::new(),
        })
    }

    /// Forces a complete update on the next call to [`Self::present`].
    pub fn invalidate(&mut self) {
        self.frame.presented = None;
    }

    /// Renders logical `damage` at `scale_factor` and presents to the physical canvas `size`.
    /// Returns `None` when the canvas needs no update.
    pub fn present(
        &mut self,
        renderer: &mut CpuUiRenderer,
        list: &DrawList,
        size: [u32; 2],
        scale_factor: f32,
        damage: DamageRegion,
        fonts: &dyn FontResolver,
    ) -> Result<Option<CpuFrameStats>, CpuPresentError> {
        let [width, height] = size;
        if self.canvas.width() != width {
            self.invalidate();
            self.canvas.set_width(width);
        }
        if self.canvas.height() != height {
            self.invalidate();
            self.canvas.set_height(height);
        }
        if size.contains(&0) {
            return Ok(None);
        }
        let damage = self.frame.required_damage(size, scale_factor, damage);
        if pixel_rects(&damage, size, scale_factor).next().is_none() {
            return Ok(None);
        }
        let frame = PresentFrame {
            list,
            size,
            scale_factor,
            damage,
            fonts,
        };
        let result = self.frame.render(renderer, &frame).and_then(|stats| {
            self.put_pixels(size, scale_factor, damage)?;
            Ok(stats)
        });
        self.frame.finish(size, scale_factor, result).map(Some)
    }

    fn put_pixels(
        &mut self,
        size: [u32; 2],
        scale: f32,
        damage: DamageRegion,
    ) -> Result<(), CpuPresentError> {
        if damage.is_full() {
            return put_image(&self.context, &self.frame.rgba, size, [0, 0]);
        }
        let stride = size[0] as usize * 4;
        for [x, y, width, height] in pixel_rects(&damage, size, scale) {
            let row_bytes = width as usize * 4;
            self.rect_pixels.clear();
            self.rect_pixels.try_reserve(row_bytes * height as usize)?;
            let offset = y as usize * stride + x as usize * 4;
            for row in 0..height as usize {
                let start = offset + row * stride;
                self.rect_pixels
                    .extend_from_slice(&self.frame.rgba[start..start + row_bytes]);
            }
            put_image(&self.context, &self.rect_pixels, [width, height], [x, y])?;
        }
        Ok(())
    }
}

fn put_image(
    context: &CanvasRenderingContext2d,
    bytes: &[u8],
    [width, height]: [u32; 2],
    [x, y]: [u32; 2],
) -> Result<(), CpuPresentError> {
    let image = ImageData::new_with_u8_clamped_array_and_sh(Clamped(bytes), width, height)
        .map_err(canvas_error)?;
    context
        .put_image_data(&image, f64::from(x), f64::from(y))
        .map_err(canvas_error)
}

fn canvas_error(error: JsValue) -> CpuPresentError {
    CpuPresentError::Platform(format!("{error:?}"))
}
