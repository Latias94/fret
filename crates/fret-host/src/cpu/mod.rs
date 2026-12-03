use fret_cpu::{CpuFrameStats, CpuPixelFormat, CpuRenderError, CpuTarget, CpuUiRenderer};
use fret_render::{DamageRegion, DrawList, FontResolver};
use thiserror::Error;

#[cfg(not(target_arch = "wasm32"))]
mod native;
#[cfg(target_arch = "wasm32")]
mod web;

#[cfg(not(target_arch = "wasm32"))]
pub use native::CpuPresenter;
#[cfg(target_arch = "wasm32")]
pub use web::{BrowserPresentError, BrowserPresenter, CpuPresenter};

/// A software frame could not be rendered or presented.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum CpuPresentError {
    #[error(transparent)]
    Render(#[from] CpuRenderError),
    #[error("CPU framebuffer dimensions exceed the addressable byte count")]
    BufferSize,
    #[error("CPU framebuffer allocation failed ({0})")]
    Allocation(#[from] std::collections::TryReserveError),
    #[error("CPU presentation failed ({0})")]
    Platform(String),
}

#[derive(Default, Debug)]
struct Framebuffer {
    rgba: Vec<u8>,
    presented: Option<([u32; 2], f32)>,
}

pub(crate) struct PresentFrame<'a> {
    pub(crate) list: &'a DrawList,
    pub(crate) size: [u32; 2],
    pub(crate) scale_factor: f32,
    pub(crate) damage: DamageRegion,
    pub(crate) fonts: &'a dyn FontResolver,
}

impl Framebuffer {
    fn required_damage(&self, size: [u32; 2], scale: f32, damage: DamageRegion) -> DamageRegion {
        if self.presented == Some((size, scale)) {
            damage
        } else {
            DamageRegion::FULL
        }
    }

    fn render(
        &mut self,
        renderer: &mut CpuUiRenderer,
        frame: &PresentFrame<'_>,
    ) -> Result<CpuFrameStats, CpuPresentError> {
        let [width, height] = frame.size;
        let stride = (width as usize)
            .checked_mul(4)
            .ok_or(CpuPresentError::BufferSize)?;
        let len = stride
            .checked_mul(height as usize)
            .ok_or(CpuPresentError::BufferSize)?;
        self.rgba.try_reserve(len.saturating_sub(self.rgba.len()))?;
        self.rgba.resize(len, 0);
        let target = CpuTarget {
            pixels: &mut self.rgba,
            width,
            height,
            stride,
            format: CpuPixelFormat::Rgba8Srgb,
            scale_factor: frame.scale_factor,
        };
        Ok(renderer.render(frame.list, target, frame.damage, frame.fonts)?)
    }

    fn finish<T>(
        &mut self,
        size: [u32; 2],
        scale: f32,
        result: Result<T, CpuPresentError>,
    ) -> Result<T, CpuPresentError> {
        self.presented = result.is_ok().then_some((size, scale));
        result
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[derive(Default)]
pub(crate) struct HeadlessCpuPresenter {
    frame: Framebuffer,
    renderer: CpuUiRenderer,
}

#[cfg(all(test, not(target_arch = "wasm32")))]
impl HeadlessCpuPresenter {
    pub(crate) fn present(&mut self, mut frame: PresentFrame<'_>) -> CpuFrameStats {
        frame.damage = self
            .frame
            .required_damage(frame.size, frame.scale_factor, frame.damage);
        let stats = self.frame.render(&mut self.renderer, &frame);
        self.frame
            .finish(frame.size, frame.scale_factor, stats)
            .unwrap()
    }

    pub(crate) fn pixels(&self) -> &[u8] {
        &self.frame.rgba
    }
}

fn pixel_rects(
    damage: &DamageRegion,
    [w, h]: [u32; 2],
    scale: f32,
) -> impl Iterator<Item = [u32; 4]> + '_ {
    damage
        .iter()
        .filter_map(move |rect| {
            // Match the rasterizer's outward rounding at fractional scales.
            let edge = |value| f64::from(value) * f64::from(scale);
            let x = (edge(rect.x).floor() as u32).min(w);
            let y = (edge(rect.y).floor() as u32).min(h);
            let right = (edge(rect.x + rect.width).ceil() as u32).min(w);
            let bottom = (edge(rect.y + rect.height).ceil() as u32).min(h);
            let width = right.saturating_sub(x);
            let height = bottom.saturating_sub(y);
            (width != 0 && height != 0).then_some([x, y, width, height])
        })
        .chain(damage.is_full().then_some([0, 0, w, h]))
}

#[cfg(test)]
mod tests {
    use fret_render::Rect;

    use super::*;

    #[test]
    fn presentation_damage_covers_fractional_pixels_and_clips_to_target() {
        let mut logical = DamageRegion::from(Rect::new(-0.5, 0.5, 2.0, 2.0));
        logical.add(Rect::new(2.75, 4.0, 2.0, 2.0));
        let size = [6, 7];
        assert_eq!(
            pixel_rects(&logical, size, 1.5).collect::<Vec<_>>(),
            [[0, 0, 3, 4], [4, 6, 2, 1]]
        );
        assert_eq!(
            pixel_rects(&DamageRegion::FULL, size, 1.5).next(),
            Some([0, 0, 6, 7])
        );
        let logical = DamageRegion::from(Rect::new(0.5, 0.0, 2.0, 1.0));
        assert_eq!(pixel_rects(&logical, size, 1.2).next(), Some([0, 0, 4, 2]));
    }

    #[test]
    fn presentation_retries_refresh_every_pixel_after_failure_or_resize() {
        let mut buffer = Framebuffer::default();
        let size = [100, 100];
        let dirty = DamageRegion::from(Rect::new(10.0, 10.0, 3.0, 5.0));
        assert!(buffer.required_damage(size, 1.0, dirty).is_full());
        buffer.finish(size, 1.0, Ok(())).unwrap();
        assert_eq!(buffer.required_damage(size, 1.0, dirty), dirty);
        assert!(buffer.required_damage(size, 2.0, dirty).is_full());
        assert!(buffer.required_damage([101, 100], 1.0, dirty).is_full());
        buffer
            .finish(size, 1.0, Err::<(), _>(CpuPresentError::BufferSize))
            .unwrap_err();
        assert!(buffer.required_damage(size, 1.0, dirty).is_full());
    }
}
