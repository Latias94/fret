use swash::{
    scale::{
        Render, Source, StrikeWith,
        image::{Content, Image},
    },
    zeno::{Cap, Join, Stroke, Style},
};

use crate::{Affine2d, Color, GlyphKey, PositionedGlyph, Rect};

/// Largest default raster extent, excluding the transparent atlas filter border.
pub const MAX_MASK_EXTENT: u32 = 1022;
/// Largest nominal glyph size, in sixteenths of a physical pixel.
pub const MAX_GLYPH_Q4: u16 = (MAX_MASK_EXTENT as u16 / 2 - 1) * 16;

/// Raster density and pen snapping in the active transform.
#[derive(Debug, Clone, Copy)]
pub struct GlyphRaster {
    pub scale: f32,
    pub zoom: f32,
    /// Physical translation applied when snapping the pen.
    pub offset: [f32; 2],
    pub snap: bool,
}

/// Metrics that affect a glyph's raster image within its font scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct GlyphVariant {
    pub glyph: GlyphKey,
    pub stroke_q4: u16,
    pub subpixel_x: u8,
    pub hint_mode: bool,
}

/// Quantized raster metrics and their placement relative to the local pen.
#[derive(Debug, Clone, Copy)]
pub struct GlyphPlacement {
    pub variant: GlyphVariant,
    pen: [f32; 2],
    offset: [f32; 2],
    scale: f32,
}

impl GlyphRaster {
    /// Chooses raster density for a two-dimensional screen transform.
    pub fn screen(scale: f32, transform: Affine2d) -> Option<Self> {
        let [a, b, c, d, x, y] = transform.to_cols_array();
        if !scale.is_finite() || scale <= 0.0 || ![a, b, c, d, x, y].into_iter().all(f32::is_finite)
        {
            return None;
        }
        let zoom = a.hypot(b).max(c.hypot(d));
        let zoom = if zoom.is_finite() && zoom != 1.0 {
            let octave = zoom.clamp(0.25, f32::from(MAX_GLYPH_Q4)).log2();
            ((octave * 4.0).round() * 0.25).exp2()
        } else {
            1.0
        };
        let snap = [a, b, c, d] == [1.0, 0.0, 0.0, 1.0];
        let offset = if snap {
            [x * scale, y * scale]
        } else {
            [0.0; 2]
        };
        Some(Self {
            scale,
            zoom,
            offset,
            snap,
        })
    }

    /// Quantizes a pen position and stroke in physical pixels before rasterization.
    pub fn placement(self, glyph: PositionedGlyph, stroke_width: f32) -> Option<GlyphPlacement> {
        let mut key = glyph.key;
        if key.size_px_q4 == 0 || !glyph.x.is_finite() || !glyph.y.is_finite() {
            return None;
        }
        let mut scale = self.scale;
        let resampled = self.zoom != 1.0 || key.size_px_q4 > MAX_GLYPH_Q4;
        if resampled {
            let base = f32::from(key.size_px_q4);
            key.size_px_q4 = (base * self.zoom)
                .round()
                .clamp(1.0, f32::from(MAX_GLYPH_Q4)) as u16;
            scale *= f32::from(key.size_px_q4) / base;
        }
        let snap = self.snap && !resampled;
        let [dx, dy] = if snap { self.offset } else { [0.0; 2] };
        let (x, y) = (glyph.x * scale + dx, glyph.y * scale + dy);
        if scale <= 0.0 || ![scale, x, y].into_iter().all(f32::is_finite) {
            return None;
        }
        let (x, y, subpixel_x) = if snap {
            let (x, bin) = subpixel(x);
            (x, y.round(), bin)
        } else {
            (x, y, 0)
        };
        Some(GlyphPlacement {
            variant: GlyphVariant {
                glyph: key,
                stroke_q4: quantize_stroke(stroke_width, scale),
                subpixel_x,
                // The same physical size can be shared across different surface scales.
                hint_mode: self.scale < 2.0,
            },
            pen: [x, y],
            offset: [dx, dy],
            scale,
        })
    }
}

impl GlyphPlacement {
    /// Places pen-relative raster bounds in the logical coordinate system of the glyph run.
    pub fn bounds(self, raster_bounds: Rect) -> Rect {
        let [x, y] = self.pen;
        let [dx, dy] = self.offset;
        Rect::new(
            (x + raster_bounds.x - dx) / self.scale,
            (y + raster_bounds.y - dy) / self.scale,
            raster_bounds.width / self.scale,
            raster_bounds.height / self.scale,
        )
    }
}

fn quantize_stroke(width: f32, scale: f32) -> u16 {
    if width.is_finite() && width > 0.0 {
        (width * scale * 16.0)
            .round()
            .clamp(1.0, f32::from(MAX_GLYPH_Q4)) as u16
    } else {
        0
    }
}

fn subpixel(position: f32) -> (f32, u8) {
    let quarter = (position * 4.0).round() * 0.25;
    let pixel = quarter.floor();
    (pixel, ((quarter - pixel) * 4.0) as u8)
}

/// Configures Swash sources and the optional monochrome outline stroke.
pub fn glyph_render(stroke: f32) -> Render<'static> {
    if stroke > 0.0 {
        let mut render = Render::new(&[Source::Outline]);
        let mut outline = Stroke::new(stroke);
        outline.join(Join::Round).cap(Cap::Round);
        render.style(Style::Stroke(outline));
        render
    } else {
        Render::new(&[
            Source::ColorOutline(0),
            Source::ColorBitmap(StrikeWith::BestFit),
            Source::Outline,
            Source::Bitmap(StrikeWith::BestFit),
        ])
    }
}

/// Returns the y-down render bounds relative to the pen. Bitmap sources receive their
/// subpixel shift at placement time because Swash applies the offset only to outlines.
pub fn glyph_image_bounds(image: &Image, subpixel_x: f32, restore_scale: f32) -> Rect {
    let p = image.placement;
    let dx = match image.source {
        Source::Bitmap(_) | Source::ColorBitmap(_) => subpixel_x,
        _ => 0.0,
    };
    Rect::new(
        (p.left as f32 + dx) * restore_scale,
        -(p.top as f32) * restore_scale,
        p.width as f32 * restore_scale,
        p.height as f32 * restore_scale,
    )
}

/// Reduces an oversized Swash image in place. Compute its bounds before resampling.
pub fn fit_image(image: &mut Image, limit: u32) {
    let old = image.placement;
    let longest = old.width.max(old.height);
    if longest <= limit {
        return;
    }
    let reduce = |size| ((u64::from(size) * u64::from(limit)) / u64::from(longest)).max(1) as usize;
    let [width, height] = [reduce(old.width), reduce(old.height)];
    let stride = old.width as usize;
    let bpp = if image.content == Content::Mask { 1 } else { 4 };
    for y in 0..height {
        let source_y = (y as u64 * u64::from(old.height) / height as u64) as usize;
        for x in 0..width {
            let source_x = (x as u64 * u64::from(old.width) / width as u64) as usize;
            let source = (source_y * stride + source_x) * bpp;
            let target = (y * width + x) * bpp;
            image.data.copy_within(source..source + bpp, target);
        }
    }
    image.data.truncate(width * height * bpp);
    image.placement.width = width as u32;
    image.placement.height = height as u32;
}

/// Stores premultiplied linear RGB in sRGB bytes so filtering can decode before interpolating.
/// The input must be a color image from Swash.
pub fn premultiply_color_image(image: &mut Image) {
    let premultiplied = matches!(image.source, Source::ColorOutline(_));
    for rgba in image.data.as_chunks_mut::<4>().0 {
        let alpha = f32::from(rgba[3]) / 255.0;
        for channel in &mut rgba[..3] {
            let srgb = f32::from(*channel) / 255.0;
            let straight = if premultiplied && alpha > 0.0 {
                srgb / alpha
            } else {
                srgb
            };
            let linear = Color::from_srgb(straight, 0.0, 0.0, 1.0).r;
            *channel = (255.0 * encode_srgb(alpha * linear.min(1.0))).round() as u8;
        }
    }
}

fn encode_srgb(linear: f32) -> f32 {
    if linear <= 0.003_130_8 {
        linear * 12.92
    } else {
        1.055 * linear.powf(1.0 / 2.4) - 0.055
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quarter_pixel_binning_carries_across_the_integer_origin() {
        assert_eq!(subpixel(1.89), (2.0, 0));
        assert_eq!(subpixel(-0.26), (-1.0, 3));
        assert_eq!(subpixel(0.52), (0.0, 2));
        assert_eq!(subpixel(2.25), (2.0, 1));
    }

    #[test]
    fn zoom_uses_a_quarter_octave_and_hinting_uses_the_surface_scale() {
        let transform = Affine2d::from_cols([1.99, 0.0], [0.0, 1.25], [2.3, 1.8]);
        let glyph = PositionedGlyph {
            key: GlyphKey {
                size_px_q4: 16 * 16,
                ..GlyphKey::default()
            },
            x: 5.25,
            y: 8.125,
        };
        let place = |scale, stroke| {
            GlyphRaster::screen(scale, transform)
                .unwrap()
                .placement(glyph, stroke)
                .unwrap()
        };
        let hinted = place(1.25, 1.01);
        let unhinted = place(2.0, 0.0);
        assert_eq!(hinted.variant.glyph, unhinted.variant.glyph);
        assert_eq!(hinted.variant.glyph.size_px_q4, 32 * 16);
        assert_eq!(hinted.variant.stroke_q4, 40);
        assert!(hinted.variant.hint_mode);
        assert!(!unhinted.variant.hint_mode);
        assert_eq!(hinted.variant.subpixel_x, 0);
        assert_eq!(
            hinted.bounds(Rect::new(0.0, 0.0, 10.0, 20.0)),
            Rect::new(glyph.x, glyph.y, 4.0, 8.0),
        );
    }

    #[test]
    fn oversized_color_strike_fits_a_page_with_its_channels_and_placement_intact() {
        let mut image = Image::new();
        image.content = Content::Color;
        image.placement.width = 12;
        image.placement.height = 6;
        image.placement.top = 9;
        image.placement.left = -2;
        for row in 0..6 {
            for column in 0..12 {
                image.data.extend([column, row, 43, 128]);
            }
        }
        fit_image(&mut image, 4);
        assert_eq!((image.placement.width, image.placement.height), (4, 2));
        assert_eq!((image.placement.left, image.placement.top), (-2, 9));
        assert_eq!(
            image.data.as_chunks::<4>().0,
            [
                [0, 0, 43, 128],
                [3, 0, 43, 128],
                [6, 0, 43, 128],
                [9, 0, 43, 128],
                [0, 3, 43, 128],
                [3, 3, 43, 128],
                [6, 3, 43, 128],
                [9, 3, 43, 128],
            ]
        );
    }

    #[test]
    fn straight_color_bitmaps_and_premultiplied_outlines_encode_to_the_same_texels() {
        let mut bitmap = Image::new();
        bitmap.content = Content::Color;
        bitmap.source = Source::ColorBitmap(StrikeWith::BestFit);
        bitmap
            .data
            .extend_from_slice(&[255, 0, 0, 128, 0, 255, 0, 0]);
        let mut outline = Image::new();
        outline.content = Content::Color;
        outline.source = Source::ColorOutline(0);
        outline
            .data
            .extend_from_slice(&[128, 0, 0, 128, 0, 0, 0, 0]);
        premultiply_color_image(&mut bitmap);
        premultiply_color_image(&mut outline);
        assert_eq!(bitmap.data, [188, 0, 0, 128, 0, 0, 0, 0]);
        assert_eq!(bitmap.data, outline.data);
    }
}
