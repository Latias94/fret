use std::sync::Arc;

use fret_render::{Icon, IconStyle, Rect, StrokeLineCap, StrokeLineJoin};
use swash::{
    scale::image::Image,
    zeno::{Cap, Command, Fill, Join, Mask, Placement, Point, Scratch, Stroke, Style, Transform},
};

use super::{GlyphAtlas, GlyphMaskKind, PADDING, Tile, svg};
use crate::renderer::RenderError;

impl GlyphAtlas {
    /// `bounds` is the fitted view box, after any screen snapping.
    pub(crate) fn icon_tile(
        &mut self,
        device: &wgpu::Device,
        icon: &Icon,
        bounds: Rect,
        density: [f32; 2],
        pins: &mut Vec<Arc<()>>,
        visible: impl FnOnce(Rect) -> bool,
    ) -> Result<Option<Tile>, RenderError> {
        if icon.paths().is_empty()
            || bounds.width <= 0.0
            || bounds.height <= 0.0
            || ![bounds.x, bounds.y, bounds.width, bounds.height]
                .into_iter()
                .all(f32::is_finite)
        {
            return Ok(None);
        }
        let mask_kind = GlyphMaskKind::LinearIcon;
        let extent = self.page_extent(device, mask_kind);
        let Some(size) = RasterSize::new(icon, bounds, density, extent.saturating_sub(2 * PADDING))
        else {
            return Ok(None);
        };
        let bounds = size.paint_bounds(bounds);
        if !visible(bounds) {
            return Ok(None);
        }
        let [width, height] = size.pixels;
        // The page stores texel coordinates in 16 bits, and both extents fit the page.
        let key = (icon.id(), width | (height << 16));
        let tile = match self.icons.get(&key).copied() {
            Some(tile) => tile,
            None => {
                self.rasterizations += 1;
                if !self.icon_rasterizer.render(icon, size, &mut self.scratch) {
                    return Ok(None);
                }
                let tile = self.store_image(device, extent, mask_kind, Rect::default())?;
                self.icons.insert(key, tile);
                tile
            }
        };
        self.pin(tile, pins);
        Ok(Some(Tile { bounds, ..tile }))
    }
}

#[derive(Clone, Copy)]
struct RasterSize {
    pixels: [u32; 2],
    padding: [u32; 2],
}

impl RasterSize {
    fn new(icon: &Icon, bounds: Rect, density: [f32; 2], usable: u32) -> Option<Self> {
        let Rect { width, height, .. } = icon.view_box();
        let outset = f64::from(icon.stroke_outset());
        let margins = [width, height].map(|span| outset / f64::from(span));
        let requested = [
            f64::from(bounds.width) * f64::from(density[0]),
            f64::from(bounds.height) * f64::from(density[1]),
        ]
        .map(|span| span.round().max(1.0));
        // Reserve rounding room and one transparent texel beyond the stroke on each edge.
        let drawable = f64::from(usable.checked_sub(if outset > 0.0 { 4 } else { 0 })?);
        let scale = (0..2)
            .map(|i| drawable / (requested[i] * (1.0 + 2.0 * margins[i])))
            .fold(1.0_f64, f64::min);
        let pixels = requested.map(|span| ((span * scale).floor() as u32).max(1));
        let padding = if outset > 0.0 {
            let padding =
                |i: usize| ((f64::from(pixels[i]) * margins[i]).ceil() as u32).checked_add(1);
            [padding(0)?, padding(1)?]
        } else {
            [0; 2]
        };
        (0..2)
            .all(|i| u64::from(pixels[i]) + 2 * u64::from(padding[i]) <= u64::from(usable))
            .then_some(Self { pixels, padding })
    }

    fn paint_bounds(self, bounds: Rect) -> Rect {
        let pad_x = bounds.width * (self.padding[0] as f32 / self.pixels[0] as f32);
        let pad_y = bounds.height * (self.padding[1] as f32 / self.pixels[1] as f32);
        Rect::new(
            bounds.x - pad_x,
            bounds.y - pad_y,
            bounds.width + 2.0 * pad_x,
            bounds.height + 2.0 * pad_y,
        )
    }
}

#[derive(Default)]
pub(super) struct IconRasterizer {
    scratch: Scratch,
    commands: Vec<Command>,
    layer: Vec<u8>,
}

impl IconRasterizer {
    fn render(&mut self, icon: &Icon, size: RasterSize, image: &mut Image) -> bool {
        let view_box = icon.view_box();
        let origin = Transform::translation(-view_box.x, -view_box.y);
        let scale = [
            size.pixels[0] as f32 / view_box.width,
            size.pixels[1] as f32 / view_box.height,
        ];
        if !scale
            .into_iter()
            .all(|scale| scale.is_finite() && scale > 0.0)
        {
            return false;
        }
        let transform = Some(Transform::scale(scale[0], scale[1]));
        // Bound the coordinates fed to Zeno's signed 24.8 rasterizer.
        let limit = scale.map(|scale| 4096.0 / scale);
        let [pad_x, pad_y] = size.padding;
        let width = size.pixels[0] + 2 * pad_x;
        let height = size.pixels[1] + 2 * pad_y;
        let stride = width as usize;
        let len = stride * height as usize;
        let gutter = u32::from(pad_x > 0);
        image.clear();
        image.data.resize(len, 0);
        image.placement = Placement {
            width,
            height,
            ..Default::default()
        };
        let mut painted = false;
        for path in icon.paths() {
            let style = match path.style {
                IconStyle::Fill => Style::Fill(Fill::NonZero),
                IconStyle::EvenOddFill => Style::Fill(Fill::EvenOdd),
                IconStyle::Stroke { width } if width.is_finite() && width > 0.0 => {
                    let cap = match path.line_cap {
                        StrokeLineCap::Butt => Cap::Butt,
                        StrokeLineCap::Round => Cap::Round,
                        StrokeLineCap::Square => Cap::Square,
                    };
                    Style::Stroke(Stroke {
                        width,
                        join: match path.line_join {
                            StrokeLineJoin::Miter => Join::Miter,
                            StrokeLineJoin::Round => Join::Round,
                            StrokeLineJoin::Bevel => Join::Bevel,
                        },
                        miter_limit: StrokeLineJoin::MITER_LIMIT,
                        start_cap: cap,
                        end_cap: cap,
                        ..Stroke::default()
                    })
                }
                IconStyle::Stroke { .. } => continue,
            };
            if svg::parse(&path.data, &mut self.commands).is_none() || self.commands.is_empty() {
                continue;
            }
            for command in &mut self.commands {
                *command = command.transform(&origin);
            }
            let limit = limit.map(|limit| limit - path.stroke_outset());
            if !self
                .commands
                .iter()
                .all(|&command| command_in_range(command, limit))
            {
                continue;
            }
            let target = if painted {
                self.layer.clear();
                self.layer.resize(len, 0);
                &mut self.layer
            } else {
                &mut image.data
            };
            let [inset_x, inset_y] = if style.is_stroke() {
                [gutter; 2]
            } else {
                size.padding
            };
            let start = inset_y as usize * stride + inset_x as usize;
            Mask::with_scratch(self.commands.as_slice(), &mut self.scratch)
                .style(style)
                .transform(transform)
                .offset([(pad_x - inset_x) as f32, (pad_y - inset_y) as f32])
                .size(width - 2 * inset_x, height - 2 * inset_y)
                .render_into(&mut target[start..], Some(stride));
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

fn command_in_range(command: Command, [x, y]: [f32; 2]) -> bool {
    let point = |p: Point| p.x.abs() <= x && p.y.abs() <= y;
    match command {
        Command::MoveTo(p) | Command::LineTo(p) => point(p),
        Command::QuadTo(a, b) => point(a) && point(b),
        Command::CurveTo(a, b, c) => point(a) && point(b) && point(c),
        Command::Close => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fret_render::IconPath;

    #[test]
    fn stroke_caps_and_joins_keep_their_coverage_inside_transparent_padding() {
        let view_box = Rect::new(8.0, 16.0, 24.0, 12.0);
        let mut raster = IconRasterizer::default();
        let mut image = Image::default();
        let mut render = |data, cap, join, [x, y]: [i32; 2]| {
            let icon =
                Icon::new([IconPath::new(data, IconStyle::Stroke { width: 8.0 })
                    .with_stroke_style(cap, join)])
                .with_view_box(view_box);
            let size = RasterSize::new(&icon, view_box, [1.0; 2], 128).unwrap();
            assert!(raster.render(&icon, size, &mut image));
            let stride = image.placement.width as usize;
            let rows = image.data.chunks_exact(stride);
            assert!(rows.clone().all(|row| row[0] == 0 && row[stride - 1] == 0));
            assert!(rows.clone().next().unwrap().iter().all(|&alpha| alpha == 0));
            assert!(rows.last().unwrap().iter().all(|&alpha| alpha == 0));
            let [pad_x, pad_y] = size.padding.map(|pad| pad as i32);
            image.data[(y + pad_y) as usize * stride + (x + pad_x) as usize]
        };
        let line = "M8 20H32";
        assert_eq!(
            render(line, StrokeLineCap::Butt, StrokeLineJoin::Round, [-1, 4]),
            0
        );
        assert_eq!(
            render(line, StrokeLineCap::Square, StrokeLineJoin::Round, [-1, 4]),
            255
        );
        let cusp = "M8 20L16 16L24 20";
        assert_eq!(
            render(cusp, StrokeLineCap::Butt, StrokeLineJoin::Bevel, [8, -5]),
            0
        );
        assert!(render(cusp, StrokeLineCap::Butt, StrokeLineJoin::Miter, [8, -5]) > 0);
    }
}
