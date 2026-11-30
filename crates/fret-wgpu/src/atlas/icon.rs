use std::sync::Arc;

use fret_render::{Icon, IconStyle, Rect};
use swash::{
    scale::image::Image,
    zeno::{Cap, Command, Fill, Join, Mask, PathData, Point, Scratch, Stroke, Style, Transform},
};

use super::{GlyphAtlas, GlyphRaster, PAGE_SIZE, Tile, glyph_padding};

impl GlyphAtlas {
    pub(crate) fn icon_tile(
        &mut self,
        device: &wgpu::Device,
        icon: &Icon,
        bounds: Rect,
        raster: GlyphRaster,
        pins: &mut Vec<Arc<()>>,
        visible: impl FnOnce(Rect) -> bool,
    ) -> Option<Tile> {
        if ![bounds.x, bounds.y, bounds.width, bounds.height]
            .into_iter()
            .all(f32::is_finite)
        {
            return None;
        }
        let side = bounds.width.min(bounds.height);
        let bounds = Rect::new(
            bounds.x + (bounds.width - side) * 0.5,
            bounds.y + (bounds.height - side) * 0.5,
            side,
            side,
        );
        if side <= 0.0 || icon.paths().is_empty() || !visible(bounds) {
            return None;
        }
        let extent = PAGE_SIZE.min(device.limits().max_texture_dimension_2d);
        if extent == 0 {
            return None;
        }
        let usable = extent - 2 * glyph_padding(extent);
        let pixels = ((side * raster.scale * raster.zoom).ceil() as u32).clamp(1, usable);
        let key = (icon.id(), pixels);
        let tile = match self.icons.get(&key).copied() {
            Some(tile) => tile,
            None => {
                if !self.icon_rasterizer.render(icon, pixels, &mut self.scratch) {
                    return None;
                }
                let tile = self.store_image(device, extent, false, Rect::default())?;
                self.icons.insert(key, tile);
                tile
            }
        };
        self.pin(tile, pins);
        Some(Tile { bounds, ..tile })
    }
}

#[derive(Default)]
pub(super) struct IconRasterizer {
    scratch: Scratch,
    commands: Vec<Command>,
    layer: Vec<u8>,
}

impl IconRasterizer {
    fn render(&mut self, icon: &Icon, pixels: u32, image: &mut Image) -> bool {
        let scale = pixels as f32 / Icon::VIEW_BOX_SIZE;
        let transform = Some(Transform::scale(scale, scale));
        // Zeno uses signed 8-bit fractional coordinates and multiplies their deltas
        // by one pixel. Bound the raster-space inputs, including the round stroke.
        let limit = 4096.0 / scale;
        let len = (pixels * pixels) as usize;
        image.clear();
        image.data.resize(len, 0);
        let mut painted = false;
        for path in icon.paths() {
            let (style, radius) = match path.style {
                IconStyle::Fill => (Style::Fill(Fill::NonZero), 0.0),
                IconStyle::EvenOddFill => (Style::Fill(Fill::EvenOdd), 0.0),
                IconStyle::Stroke { width } if width > 0.0 && width * 0.5 < limit => (
                    Style::Stroke(Stroke {
                        width,
                        join: Join::Round,
                        start_cap: Cap::Round,
                        end_cap: Cap::Round,
                        ..Stroke::default()
                    }),
                    width * 0.5,
                ),
                IconStyle::Stroke { .. } => continue,
            };
            self.commands.clear();
            let mut commands = path.data.as_ref().commands();
            let valid = commands.by_ref().all(|command| {
                if command_in_range(command, limit - radius) {
                    self.commands.push(command);
                    true
                } else {
                    false
                }
            });
            if !valid || commands.error || !commands.done || self.commands.is_empty() {
                continue;
            }
            let target = if painted {
                self.layer.clear();
                self.layer.resize(len, 0);
                &mut self.layer
            } else {
                &mut image.data
            };
            image.placement = Mask::with_scratch(self.commands.as_slice(), &mut self.scratch)
                .style(style)
                .transform(transform)
                .size(pixels, pixels)
                .render_into(target, None);
            if painted {
                for (dst, &src) in image.data.iter_mut().zip(&self.layer) {
                    let remaining = u16::from(*dst) * u16::from(255 - src);
                    *dst = src + ((remaining + 127) / 255) as u8;
                }
            }
            painted = true;
        }
        painted && image.data.iter().any(|&alpha| alpha != 0)
    }
}

fn command_in_range(command: Command, limit: f32) -> bool {
    let point = |p: Point| p.x.abs() <= limit && p.y.abs() <= limit;
    match command {
        Command::MoveTo(p) | Command::LineTo(p) => point(p),
        Command::QuadTo(a, b) => point(a) && point(b),
        Command::CurveTo(a, b, c) => point(a) && point(b) && point(c),
        Command::Close => true,
    }
}
