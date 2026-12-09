use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering::Relaxed},
};

use fret_cpu::{CpuPixelFormat, CpuTarget, CpuUiRenderer};
use fret_render::{ColorTransfer, DamageRegion};
use fret_wgpu::{
    BackdropSource, BatchBreakReason, PassTargetKey, UiPassState, UiRenderPass, WgpuUiRenderer,
};
use wasm_bindgen::{Clamped, JsCast, prelude::*};
use web_sys::{CanvasRenderingContext2d, HtmlCanvasElement, ImageData};

use crate::{WebPlayer, error, session::Size};

#[wasm_bindgen]
pub struct DrawStats {
    pub draw_calls: u32,
    pub pso_switches: Option<u32>,
}

#[wasm_bindgen]
pub struct CpuPresenter {
    canvas: HtmlCanvasElement,
    context: CanvasRenderingContext2d,
    renderer: CpuUiRenderer,
    pixels: Vec<u8>,
    last: Option<(Size, u64)>,
}

#[wasm_bindgen]
impl CpuPresenter {
    #[wasm_bindgen(constructor)]
    pub fn new(canvas: HtmlCanvasElement) -> Result<Self, JsError> {
        let context = canvas
            .get_context("2d")
            .map_err(|e| error(format!("{e:?}")))?
            .and_then(|context| context.dyn_into().ok())
            .ok_or_else(|| error("Canvas2D context unavailable"))?;
        Ok(Self {
            canvas,
            context,
            renderer: CpuUiRenderer::default(),
            pixels: Vec::new(),
            last: None,
        })
    }

    pub fn invalidate(&mut self) {
        self.last = None;
    }

    pub fn present(&mut self, player: &WebPlayer) -> Result<Option<DrawStats>, JsError> {
        let ui = &player.session;
        let size = ui.size;
        let current = (size, ui.painted);
        if ui.painted == 0 || self.last == Some(current) {
            return Ok(None);
        }
        let [width, height] = size.pixels;
        let stride = width as usize * 4;
        if self.canvas.width() != width {
            self.canvas.set_width(width);
        }
        if self.canvas.height() != height {
            self.canvas.set_height(height);
        }
        let len = stride * height as usize;
        self.pixels
            .try_reserve(len.saturating_sub(self.pixels.len()))
            .map_err(error)?;
        self.pixels.resize(len, 0);
        let damage = if self.last == Some((size, ui.painted - 1)) {
            ui.paint.damage_region()
        } else {
            DamageRegion::FULL
        };
        if damage == DamageRegion::EMPTY {
            self.last = Some(current);
            return Ok(None);
        }
        let stats = self
            .renderer
            .render(
                &ui.list,
                CpuTarget {
                    pixels: &mut self.pixels,
                    width,
                    height,
                    stride,
                    format: CpuPixelFormat::Rgba8Srgb,
                    scale_factor: size.scale,
                },
                damage,
                &ui.text,
            )
            .map_err(error)?;
        let image =
            ImageData::new_with_u8_clamped_array_and_sh(Clamped(&self.pixels), width, height)
                .map_err(|e| error(format!("{e:?}")))?;
        self.context
            .put_image_data(&image, 0.0, 0.0)
            .map_err(|e| error(format!("{e:?}")))?;
        self.last = Some(current);
        Ok(Some(DrawStats {
            draw_calls: stats.commands_drawn as u32,
            pso_switches: None,
        }))
    }
}

#[wasm_bindgen]
pub struct GpuPresenter {
    surface: wgpu::Surface<'static>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
    target: PassTargetKey,
    renderer: WgpuUiRenderer,
    pass: UiPassState,
    lost: Arc<AtomicBool>,
    device_error: Arc<AtomicBool>,
    last: Option<(Size, u64)>,
    configured: bool,
}

#[wasm_bindgen]
impl GpuPresenter {
    pub async fn create(canvas: HtmlCanvasElement) -> Result<GpuPresenter, JsError> {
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
        let device_error = Arc::new(AtomicBool::new(false));
        let signal = Arc::clone(&device_error);
        device.on_uncaptured_error(Arc::new(move |_| signal.store(true, Relaxed)));
        let capabilities = surface.get_capabilities(&adapter);
        let mut config = surface
            .get_default_config(&adapter, 1, 1)
            .ok_or_else(|| error("WebGPU canvas format unavailable"))?;
        // wgpu's WebGPU backend currently reports only `RENDER_ATTACHMENT` in
        // `SurfaceCapabilities::usages`, even though WebGPU canvas formats
        // support `COPY_SRC` and `WebSurface::configure` forwards `config.usage`.
        config.usage |= wgpu::TextureUsages::COPY_SRC;
        config.alpha_mode = transparent_alpha_mode(&capabilities.alpha_modes);
        let premultiplied = config.alpha_mode == wgpu::CompositeAlphaMode::PreMultiplied;
        let srgb = config.format.add_srgb_suffix();
        if !premultiplied
            && srgb != config.format
            && adapter
                .get_texture_format_features(srgb)
                .allowed_usages
                .contains(wgpu::TextureUsages::RENDER_ATTACHMENT)
        {
            config.view_formats.push(srgb);
        }
        let format = config
            .view_formats
            .first()
            .copied()
            .unwrap_or(config.format);
        let validation = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let renderer = WgpuUiRenderer::new(&device, &adapter).map_err(error)?;
        let mut pass = renderer.create_pass_state();
        if premultiplied {
            // The browser composites premultiplied sRGB canvas values. Encode straight
            // RGB in the shaders before multiplying by alpha on the unorm view.
            pass.set_target_encoding(ColorTransfer::Srgb);
        }
        if let Some(failure) = validation.pop().await {
            return Err(error(failure));
        }
        Ok(Self {
            surface,
            device,
            queue,
            config,
            target: PassTargetKey::new(format),
            renderer,
            pass,
            lost,
            device_error,
            last: None,
            configured: false,
        })
    }

    pub fn invalidate(&mut self) {
        self.last = None;
        self.configured = false;
    }

    pub fn present(&mut self, player: &WebPlayer) -> Result<Option<DrawStats>, JsError> {
        use wgpu::CurrentSurfaceTexture::*;

        if self.lost.load(Relaxed) {
            return Err(error("WebGPU device lost"));
        }
        if self.device_error.load(Relaxed) {
            return Err(error("WebGPU reported an uncaptured device error"));
        }
        let ui = &player.session;
        let current = (ui.size, ui.painted);
        // The player polls on requestAnimationFrame even when layout and paint are idle.
        if !gpu_needs_frame(
            ui.painted,
            self.last == Some(current),
            self.pass.has_deferred_glyphs(),
        ) {
            return Ok(None);
        }
        let [width, height] = ui.size.pixels;
        if !self.configured || [self.config.width, self.config.height] != [width, height] {
            self.config.width = width;
            self.config.height = height;
            self.surface.configure(&self.device, &self.config);
            self.configured = true;
        }
        let (frame, suboptimal) = match self.surface.get_current_texture() {
            Success(frame) => (frame, false),
            Suboptimal(frame) => (frame, true),
            Outdated => {
                self.configured = false;
                return Ok(None);
            }
            Lost => return Err(error("WebGPU canvas surface lost")),
            Validation => return Err(error("WebGPU canvas configuration rejected")),
            _ => return Ok(None),
        };
        let view = frame.texture.create_view(&wgpu::TextureViewDescriptor {
            format: Some(self.target.color_format()),
            ..Default::default()
        });
        let stats = self
            .renderer
            .prepare_with_resolver(
                &mut self.pass,
                &self.queue,
                &ui.list,
                self.target,
                ui.size.surface(),
                &ui.text,
            )
            .map_err(error)?;
        let mut encoder = self.device.create_command_encoder(&Default::default());
        self.renderer
            .prepare_layers(
                &mut self.pass,
                &mut encoder,
                [width, height],
                BackdropSource::Clear(wgpu::Color::TRANSPARENT),
            )
            .map_err(error)?;
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            self.renderer
                .render_screen(
                    &self.pass,
                    &mut UiRenderPass::new(&mut pass, [width, height]),
                )
                .map_err(error)?;
        }
        self.queue.submit([encoder.finish()]);
        self.queue.present(frame);
        if suboptimal {
            self.invalidate();
        } else {
            self.last = Some(current);
        }
        Ok(Some(DrawStats {
            draw_calls: stats.draw_calls,
            pso_switches: Some(stats.batch_breaks.count(BatchBreakReason::PipelineKind)),
        }))
    }
}

fn transparent_alpha_mode(supported: &[wgpu::CompositeAlphaMode]) -> wgpu::CompositeAlphaMode {
    use wgpu::CompositeAlphaMode as Alpha;
    [Alpha::PreMultiplied, Alpha::PostMultiplied, Alpha::Opaque]
        .into_iter()
        .find(|mode| supported.contains(mode))
        .unwrap_or(Alpha::Auto)
}

fn gpu_needs_frame(paint: u64, unchanged: bool, deferred: bool) -> bool {
    paint != 0 && (!unchanged || deferred)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn webgpu_prefers_canvas_alpha_over_the_default_opaque_mode() {
        use wgpu::CompositeAlphaMode as Alpha;
        assert_eq!(
            transparent_alpha_mode(&[Alpha::Opaque, Alpha::PostMultiplied, Alpha::PreMultiplied]),
            Alpha::PreMultiplied
        );
        assert_eq!(
            transparent_alpha_mode(&[Alpha::Opaque, Alpha::PostMultiplied]),
            Alpha::PostMultiplied
        );
        assert_eq!(transparent_alpha_mode(&[Alpha::Opaque]), Alpha::Opaque);
    }

    #[test]
    fn gpu_retries_static_paint_until_glyph_preparation_settles() {
        assert!(!gpu_needs_frame(0, false, false));
        assert!(gpu_needs_frame(1, false, false));
        assert!(gpu_needs_frame(1, true, true));
        assert!(!gpu_needs_frame(1, true, false));
    }
}
