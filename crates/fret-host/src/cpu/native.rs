use std::num::NonZeroU32;
use std::sync::Arc;

use fret_cpu::{CpuFrameStats, CpuUiRenderer};
use fret_render::{Color, DamageHistory, DamageRegion, DrawList, FontResolver};
use winit::event_loop::OwnedDisplayHandle;
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::window::Window;

use super::{CpuPresentError, Framebuffer, PresentFrame, pixel_rects};

/// Presents software frames to a desktop window via softbuffer.
///
/// Retains one RGBA framebuffer. Native buffers are refreshed from it according to their age.
/// Softbuffer presents opaque RGB. Translucent pixels are composited over black in linear light.
#[derive(Debug)]
pub struct CpuPresenter {
    surface: softbuffer::Surface<OwnedDisplayHandle, Arc<dyn Window>>,
    configured: Option<[NonZeroU32; 2]>,
    frame: Framebuffer,
    history: DamageHistory<3>,
    reblit_on_redraw: bool,
}

impl CpuPresenter {
    pub fn new(
        display: OwnedDisplayHandle,
        window: Arc<dyn Window>,
    ) -> Result<Self, CpuPresentError> {
        let display = softbuffer::Context::new(display)?;
        Self::with_display(&display, window)
    }

    pub(crate) fn with_display(
        display: &softbuffer::Context<OwnedDisplayHandle>,
        window: Arc<dyn Window>,
    ) -> Result<Self, CpuPresentError> {
        // Winit coalesces exposure events and app redraws. These platforms may need to
        // repaint the entire window even when the retained framebuffer is unchanged.
        let reblit_on_redraw = window.window_handle().is_ok_and(|handle| {
            matches!(
                handle.as_raw(),
                RawWindowHandle::Win32(_) | RawWindowHandle::Xlib(_) | RawWindowHandle::Xcb(_)
            )
        });
        let surface = softbuffer::Surface::new(display, window)?;
        Ok(Self {
            surface,
            configured: None,
            frame: Framebuffer::default(),
            history: DamageHistory::new(),
            reblit_on_redraw,
        })
    }

    /// Forces a complete update on the next call to [`Self::present`].
    pub fn invalidate(&mut self) {
        self.frame.presented = None;
        self.history.clear();
    }

    /// Renders logical `damage` at `scale_factor` and presents to the physical `size`.
    /// Returns `None` when no native presentation is needed.
    pub fn present(
        &mut self,
        renderer: &mut CpuUiRenderer,
        list: &DrawList,
        size: [u32; 2],
        scale_factor: f32,
        damage: DamageRegion,
        fonts: &dyn FontResolver,
    ) -> Result<Option<CpuFrameStats>, CpuPresentError> {
        self.present_if(
            renderer,
            PresentFrame {
                list,
                size,
                scale_factor,
                damage,
                fonts,
            },
            || true,
        )
    }

    pub(crate) fn present_if(
        &mut self,
        renderer: &mut CpuUiRenderer,
        mut frame: PresentFrame<'_>,
        can_present: impl FnOnce() -> bool,
    ) -> Result<Option<CpuFrameStats>, CpuPresentError> {
        let [Some(width), Some(height)] = frame.size.map(NonZeroU32::new) else {
            self.invalidate();
            return Ok(None);
        };
        frame.damage = self
            .frame
            .required_damage(frame.size, frame.scale_factor, frame.damage);
        if !self.reblit_on_redraw
            && pixel_rects(&frame.damage, frame.size, frame.scale_factor)
                .next()
                .is_none()
        {
            return Ok(None);
        }
        let result = match self.frame.render(renderer, &frame) {
            Ok(stats) if can_present() => self
                .present_pixels([width, height], frame.scale_factor, frame.damage)
                .map(|()| stats),
            Ok(_) => {
                self.invalidate();
                return Ok(None);
            }
            Err(error) => Err(error),
        };
        if result.is_err() {
            self.history.clear();
            self.configured = None;
        }
        self.frame
            .finish(frame.size, frame.scale_factor, result)
            .map(Some)
    }

    fn present_pixels(
        &mut self,
        size: [NonZeroU32; 2],
        scale_factor: f32,
        damage: DamageRegion,
    ) -> Result<(), CpuPresentError> {
        let [width, height] = size;
        if self.configured != Some(size) {
            self.surface.resize(width, height)?;
            self.configured = Some(size);
            self.history.clear();
        }
        let window = Arc::clone(self.surface.window());
        let mut buffer = self.surface.buffer_mut()?;
        let needed = self
            .history
            .damage_for_age(damage, usize::from(buffer.age()));
        let extent = size.map(NonZeroU32::get);
        copy_rgb(&self.frame.rgba, &mut buffer, extent, scale_factor, needed);

        window.pre_present_notify();
        if self.reblit_on_redraw || damage.is_full() {
            buffer.present()
        } else {
            const PLACEHOLDER: softbuffer::Rect = softbuffer::Rect {
                x: 0,
                y: 0,
                width: NonZeroU32::MIN,
                height: NonZeroU32::MIN,
            };
            let mut rects = [PLACEHOLDER; DamageRegion::MAX_RECTS];
            let mut count = 0;
            for [x, y, width, height] in pixel_rects(&damage, extent, scale_factor) {
                let [Some(width), Some(height)] = [width, height].map(NonZeroU32::new) else {
                    continue;
                };
                rects[count] = softbuffer::Rect {
                    x,
                    y,
                    width,
                    height,
                };
                count += 1;
            }
            buffer.present_with_damage(&rects[..count])
        }?;
        self.history.record(damage);
        Ok(())
    }
}

impl From<softbuffer::SoftBufferError> for CpuPresentError {
    fn from(error: softbuffer::SoftBufferError) -> Self {
        Self::Platform(error.to_string())
    }
}

fn copy_rgb(rgba: &[u8], buffer: &mut [u32], extent: [u32; 2], scale: f32, damage: DamageRegion) {
    let stride = extent[0] as usize;
    for rect in pixel_rects(&damage, extent, scale) {
        let [x, y, width, height] = rect.map(|value| value as usize);
        for row in y..y + height {
            let start = row * stride + x;
            let end = start + width;
            let (pixels, _) = rgba[4 * start..4 * end].as_chunks::<4>();
            for (&pixel, dest) in pixels.iter().zip(&mut buffer[start..end]) {
                *dest = opaque_rgb(pixel);
            }
        }
    }
}

fn opaque_rgb([r, g, b, a]: [u8; 4]) -> u32 {
    match a {
        0 => 0,
        255 => u32::from_be_bytes([0, r, g, b]),
        _ => {
            let color = Color::from_srgb8(r, g, b, a);
            let [r, g, b] = [color.r, color.g, color.b].map(|channel| {
                let linear = channel * color.a;
                let srgb = if linear <= 0.0031308 {
                    linear * 12.92
                } else {
                    1.055 * linear.powf(1.0 / 2.4) - 0.055
                };
                (srgb * 255.0).round() as u8
            });
            u32::from_be_bytes([0, r, g, b])
        }
    }
}

#[cfg(test)]
mod tests {
    use fret_render::Rect;

    use super::*;

    #[test]
    fn an_aged_buffer_catches_up_from_the_latest_rgba() {
        let mut history = DamageHistory::<3>::new();
        let first = DamageRegion::from(Rect::new(0.0, 0.0, 1.0, 1.0));
        let second = DamageRegion::from(Rect::new(2.0, 0.0, 1.0, 1.0));
        let rgba = [255, 0, 0, 128, 0, 255, 0, 255, 0, 0, 255, 255];
        let mut buffer = [0, 0x00ff00, 0];
        history.record(first);
        let needed = history.damage_for_age(second, 2);
        copy_rgb(&rgba, &mut buffer, [3, 1], 1.0, needed);
        assert_eq!(buffer, [0xbc0000, 0x00ff00, 0x0000ff]);
    }
}
