use fret_cpu::{CpuFrameStats, CpuUiRenderer};
use fret_render::{DamageRegion, DrawList, FontResolver};
use wasm_bindgen::{Clamped, JsCast, JsValue};
use web_sys::{CanvasRenderingContext2d, HtmlCanvasElement, ImageData};

use super::{CpuPresentError, Framebuffer, PresentFrame, pixel_rects};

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
