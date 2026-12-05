use std::{
    fmt,
    sync::{Arc, LazyLock},
};

use fret_render::{
    Color, Rect,
    glyph::{GlyphCoverage, GlyphMaskKind, GlyphMaskMeta},
    raster::GlyphPlacement,
};
use swash::scale::image::{Content, Image};

use crate::pixel::{Pixel, lerp, premultiply, scale, srgb_to_linear};

static SRGB8_TO_LINEAR: LazyLock<[f32; 256]> =
    LazyLock::new(|| std::array::from_fn(|channel| srgb_to_linear(channel as f32 / 255.0)));

#[derive(Clone)]
enum Samples {
    Alpha(Arc<[u8]>),
    Color(Arc<[[u8; 4]]>),
}

/// A shared raster mask placed in the active transform's local coordinates.
#[derive(Clone)]
pub(crate) struct PlacedMask {
    pub(crate) bounds: Rect,
    pub(super) hint_independent: bool,
    extent: [i32; 2],
    samples: Samples,
    meta: GlyphMaskMeta,
}

impl fmt::Debug for PlacedMask {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PlacedMask")
            .field("bounds", &self.bounds)
            .field("extent", &self.extent)
            .field("color", &matches!(self.samples, Samples::Color(_)))
            .finish_non_exhaustive()
    }
}

impl PlacedMask {
    pub(super) fn from_image(image: &Image, bounds: Rect) -> Self {
        let samples = if image.content == Content::Color {
            Samples::Color(Arc::from(image.data.as_chunks::<4>().0))
        } else {
            Samples::Alpha(Arc::from(image.data.as_slice()))
        };
        let extent = [image.placement.width as i32, image.placement.height as i32];
        let kind = if image.content == Content::Color {
            GlyphMaskKind::ColorBitmap
        } else {
            GlyphMaskKind::LinearIcon
        };
        Self {
            bounds,
            hint_independent: false,
            extent,
            samples,
            meta: GlyphMaskMeta::new(kind, 0, false),
        }
    }

    pub(super) fn place_glyph(mut self, placement: GlyphPlacement) -> Option<Self> {
        let kind = match self.samples {
            Samples::Alpha(_) => GlyphMaskKind::MonochromeText,
            Samples::Color(_) => GlyphMaskKind::ColorBitmap,
        };
        self.meta = placement.mask_meta(kind, self.bounds, self.extent.map(|n| n as u32));
        let bounds = placement.bounds(self.bounds);
        self.placed(bounds)
    }

    pub(super) fn placed(mut self, bounds: Rect) -> Option<Self> {
        if bounds.width <= 0.0
            || bounds.height <= 0.0
            || ![
                bounds.x,
                bounds.y,
                bounds.x + bounds.width,
                bounds.y + bounds.height,
            ]
            .into_iter()
            .all(f32::is_finite)
        {
            return None;
        }
        self.bounds = bounds;
        Some(self)
    }

    pub(super) fn sample_bytes(&self) -> usize {
        match &self.samples {
            Samples::Alpha(data) => data.len(),
            Samples::Color(data) => data.len() * 4,
        }
    }

    /// Returns a premultiplied linear pixel at a point in the mask's local coordinates.
    pub(crate) fn sample(
        &self,
        point: [f32; 2],
        color: Color,
        tint_color_glyphs: bool,
        coverage: GlyphCoverage,
    ) -> Pixel {
        let Rect {
            x,
            y,
            width,
            height,
        } = self.bounds;
        let [px, py] = point;
        if !(px >= x && py >= y && px < x + width && py < y + height) {
            return [0.0; 4];
        }

        let [w, h] = self.extent;
        let u = (px - x) / width * w as f32;
        let v = (py - y) / height * h as f32;
        if self.meta.exact_texel()
            && let Samples::Alpha(data) = &self.samples
        {
            let index = (v as i32).min(h - 1) * w + (u as i32).min(w - 1);
            let mask = f32::from(data[index as usize]) / 255.0;
            return premultiply(color.modulate_alpha(coverage.apply(mask, self.meta.strength())));
        }

        // Sample texel centers and treat out-of-range taps as transparent, like the atlas gutter.
        let texel_x = u - 0.5;
        let texel_y = v - 0.5;
        let (x0, y0) = (texel_x.floor(), texel_y.floor());
        let (tx, ty) = (texel_x - x0, texel_y - y0);
        let (x0, y0) = (x0 as i32, y0 as i32);
        let index =
            |(x, y)| ((0..w).contains(&x) && (0..h).contains(&y)).then(|| (y * w + x) as usize);
        let taps = [(x0, y0), (x0 + 1, y0), (x0, y0 + 1), (x0 + 1, y0 + 1)].map(index);
        let alpha = match &self.samples {
            Samples::Alpha(data) => taps.map(|i| i.map_or(0, |i| data[i])),
            Samples::Color(data) if tint_color_glyphs => taps.map(|i| i.map_or(0, |i| data[i][3])),
            Samples::Color(data) => {
                let linear = &*SRGB8_TO_LINEAR;
                let [tl, tr, bl, br] = taps.map(|i| {
                    i.map_or([0.0; 4], |i| {
                        let [r, g, b, a] = data[i];
                        [
                            linear[r as usize],
                            linear[g as usize],
                            linear[b as usize],
                            f32::from(a) / 255.0,
                        ]
                    })
                });
                return scale(lerp(lerp(tl, tr, tx), lerp(bl, br, tx), ty), color.a);
            }
        };
        let [tl, tr, bl, br] = alpha.map(|a| f32::from(a) / 255.0);
        let top = tl + (tr - tl) * tx;
        let bottom = bl + (br - bl) * tx;
        let mask = top + (bottom - top) * ty;
        let alpha = if self.meta.kind() == GlyphMaskKind::MonochromeText {
            coverage.apply(mask, self.meta.strength())
        } else {
            mask
        };
        premultiply(color.modulate_alpha(alpha))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fret_render::raster::premultiply_color_image;
    use fret_render::{ColorTransfer, glyph::GammaParams};
    use swash::scale::{Source, StrikeWith};

    #[test]
    fn snapped_monochrome_masks_fetch_the_containing_texel() {
        use fret_render::{Affine2d, GlyphKey, PositionedGlyph, raster::GlyphRaster};

        let mut image = Image::new();
        image.placement.width = 2;
        image.placement.height = 1;
        image.data.extend([255, 0]);
        let mask = PlacedMask::from_image(&image, Rect::new(0.0, 0.0, 2.0, 1.0));
        let glyph = PositionedGlyph {
            key: GlyphKey {
                size_px_q4: 12 * 16,
                ..GlyphKey::default()
            },
            x: 0.0,
            y: 0.0,
        };
        let raster = GlyphRaster::screen(1.0, Affine2d::IDENTITY).unwrap();
        let sample = |raster: GlyphRaster| {
            let mask = mask
                .clone()
                .place_glyph(raster.placement(glyph, 0.0).unwrap())
                .unwrap();
            let coverage =
                GlyphCoverage::new(Color::WHITE, GammaParams::default(), ColorTransfer::Linear);
            mask.sample([0.75, 0.5], Color::WHITE, false, coverage)
        };
        assert_eq!(sample(raster), [1.0; 4]);
        assert_eq!(
            sample(GlyphRaster {
                snap: false,
                ..raster
            }),
            [0.75; 4]
        );
    }

    #[test]
    fn color_texels_interpolate_in_premultiplied_linear_light() {
        let mut image = Image::new();
        image.source = Source::ColorBitmap(StrikeWith::BestFit);
        image.content = Content::Color;
        image.placement.width = 2;
        image.placement.height = 1;
        image
            .data
            .extend_from_slice(&[255, 0, 0, 128, 0, 255, 0, 0]);
        premultiply_color_image(&mut image);
        let mask = PlacedMask::from_image(&image, Rect::new(0.0, 0.0, 2.0, 1.0));
        let coverage =
            GlyphCoverage::new(Color::WHITE, GammaParams::default(), ColorTransfer::Linear);
        let sample = |x| mask.sample([x, 0.5], Color::WHITE, false, coverage);
        let [r, g, b, a] = sample(1.0);
        assert_eq!([g, b, a], [0.0, 0.0, 64.0 / 255.0]);
        assert!((r - a).abs() < 0.002);
        assert_eq!(sample(0.0), [r, g, b, a]);
        assert_eq!(sample(2.0), [0.0; 4]);
    }
}
