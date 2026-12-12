use std::fmt;

use skrifa::{
    FontRef, GlyphId, MetadataProvider,
    instance::{LocationRef, NormalizedCoord, Size},
    outline::DrawSettings,
};
use smallvec::SmallVec;
use zeno::{Angle, Cap, Fill, Join, Scratch, Stroke, Style, Transform, Vector};

use crate::{FontScope, FontSource, GlyphKey, Rect, font::EMBOLDEN_STRENGTH_EM};

use super::{GlyphVariant, RasterImage, bitmap, colr, hinting::VerticalHinter};

/// Shared monochrome and color rasterizer for the CPU mask cache and GPU atlas.
#[derive(Default)]
pub struct GlyphRasterizer {
    vertical: VerticalHinter,
    mask: Scratch,
    bitmap: bitmap::Decoder,
    scope: Option<FontScope>,
    epoch: u64,
}

impl fmt::Debug for GlyphRasterizer {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("GlyphRasterizer")
            .finish_non_exhaustive()
    }
}

impl GlyphRasterizer {
    /// Whether this glyph has a COLR paint graph or a color bitmap strike.
    pub fn has_color_source(source: FontSource<'_>, glyph: GlyphKey) -> bool {
        let size = Size::new(f32::from(glyph.size_px_q4) / 16.0);
        let id = GlyphId::from(glyph.glyph_id);
        FontRef::from_index(source.data, source.index).is_ok_and(|font| {
            font.color_glyphs().get(id).is_some()
                || bitmap::color_strikes(&font, size, id).next().is_some()
        })
    }

    /// Starts a raster request. The font scope and local ID identify the face and its variation.
    pub fn scale<'a>(
        &'a mut self,
        scope: FontScope,
        source: FontSource<'a>,
        variant: GlyphVariant,
        limit: u32,
    ) -> Option<ScaledGlyph<'a>> {
        if variant.glyph.size_px_q4 == 0 || limit == 0 {
            return None;
        }
        let font = FontRef::from_index(source.data, source.index).ok()?;
        if self.scope != Some(scope) {
            self.epoch = self.epoch.wrapping_add(1);
            if self.epoch == 0 {
                self.vertical = VerticalHinter::default();
            }
            self.scope = Some(scope);
        }
        let requested_size = f32::from(variant.glyph.size_px_q4) / 16.0;
        let size = requested_size.min(limit as f32);
        let restore_scale = requested_size / size;
        Some(ScaledGlyph {
            font,
            font_id: [self.epoch, u64::from(variant.glyph.font_id)],
            glyph: GlyphId::from(variant.glyph.glyph_id),
            coords: source
                .normalized_coords
                .iter()
                .copied()
                .map(NormalizedCoord::from_bits)
                .collect(),
            hint_mode: variant.hint_mode,
            size,
            restore_scale,
            rasterizer: self,
            skew: source.skew_degrees.map_or(Transform::IDENTITY, |skew| {
                Transform::skew(Angle::from_degrees(skew), Angle::ZERO)
            }),
            bold: if source.embolden {
                size * EMBOLDEN_STRENGTH_EM
            } else {
                0.0
            },
            stroke: f32::from(variant.stroke_q4) / (16.0 * restore_scale),
            offset: Vector::new(f32::from(variant.subpixel_x) * 0.25 / restore_scale, 0.0),
        })
    }
}

/// The raster for one glyph, before placement or budget-based mask reduction.
#[derive(Debug, Clone, Copy)]
pub struct GlyphBitmap {
    /// Ink bounds relative to the raster pen, expressed at the requested raster size.
    pub bounds: Rect,
    /// Whether this raster is reusable across outline hint modes.
    pub hint_independent: bool,
    /// Whether the image is outline coverage suitable for a distance field.
    pub outline: bool,
}

/// A font instance configured for one glyph mask request.
pub struct ScaledGlyph<'a> {
    font: FontRef<'a>,
    font_id: [u64; 2],
    glyph: GlyphId,
    coords: SmallVec<[NormalizedCoord; 4]>,
    hint_mode: bool,
    size: f32,
    restore_scale: f32,
    rasterizer: &'a mut GlyphRasterizer,
    skew: Transform,
    bold: f32,
    stroke: f32,
    offset: Vector,
}

impl fmt::Debug for ScaledGlyph<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ScaledGlyph")
            .field("glyph", &self.glyph)
            .finish_non_exhaustive()
    }
}

impl ScaledGlyph<'_> {
    /// Conservative clipping probe before allocating or rasterizing an atlas tile.
    pub fn ink_may_reach_clip(&mut self, mut visible: impl FnMut(Rect) -> bool) -> bool {
        if self.restore_scale != 1.0 {
            return true;
        }
        let size = Size::new(self.size);
        if self.stroke == 0.0
            && (self.font.color_glyphs().get(self.glyph).is_some()
                || bitmap::color_strikes(&self.font, size, self.glyph)
                    .next()
                    .is_some()
                || bitmap::alpha_strikes(&self.font, size, self.glyph)
                    .next()
                    .is_some())
        {
            return true;
        }
        let path = &mut self.rasterizer.vertical.path;
        let outlines = self.font.outline_glyphs();
        let Some(glyph) = outlines.get(self.glyph) else {
            return false;
        };
        let coords = LocationRef::new(&self.coords);
        if !path.draw(&glyph, DrawSettings::unhinted(size, coords)) {
            return self.hint_mode;
        }
        if self.bold > 0.0 {
            path.embolden(self.bold);
        }
        path.bounds(self.skew).is_some_and(|bounds| {
            // TrueType instructions can move ink beyond the unhinted outline.
            let outset = 2.0 + self.stroke * 0.5;
            self.hint_mode
                || visible(Rect::new(
                    bounds.min.x - outset,
                    -bounds.max.y - outset,
                    bounds.width() + 2.0 * outset,
                    bounds.height() + 2.0 * outset,
                ))
        })
    }

    /// Writes outline coverage, bitmap coverage, or a color image to reusable storage.
    pub fn render_into(&mut self, image: &mut RasterImage) -> Option<GlyphBitmap> {
        image.clear();
        let size = Size::new(self.size);
        let coords = LocationRef::new(&self.coords);
        if self.stroke == 0.0 {
            let color_transform = self.skew.then_translate(self.offset.x, self.offset.y);
            if colr::render(
                &self.font,
                self.glyph,
                self.size,
                coords,
                color_transform,
                image,
            )
            .is_some()
            {
                return self.result(image, false, true, false);
            }
            for strike in bitmap::color_strikes(&self.font, size, self.glyph) {
                if self
                    .rasterizer
                    .bitmap
                    .render(&self.font, &strike, self.size, image)
                    .is_some()
                {
                    return self.result(image, false, true, true);
                }
            }
        }
        let outlines = self.font.outline_glyphs();
        let vertical = &mut self.rasterizer.vertical;
        let style = if self.stroke > 0.0 {
            let mut stroke = Stroke::new(self.stroke);
            stroke.join(Join::Round).cap(Cap::Round);
            Style::Stroke(stroke)
        } else {
            Style::Fill(Fill::NonZero)
        };
        let render_outline = |path: &mut super::outline::OutlinePath,
                              mask: &mut Scratch,
                              image: &mut RasterImage| {
            if self.bold > 0.0 {
                path.embolden(self.bold);
            }
            path.mask(mask, style, self.skew, self.offset, image)
        };
        let mask = &mut self.rasterizer.mask;
        if self.hint_mode
            && vertical.draw(&outlines, coords, self.font_id, self.size, self.glyph)
            && render_outline(&mut vertical.path, mask, image)
        {
            return self.result(image, true, false, false);
        }
        if let Some(glyph) = outlines.get(self.glyph)
            && vertical
                .path
                .draw(&glyph, DrawSettings::unhinted(size, coords))
            && render_outline(&mut vertical.path, mask, image)
        {
            return self.result(image, true, self.hint_mode, false);
        }
        if self.stroke == 0.0 {
            for strike in bitmap::alpha_strikes(&self.font, size, self.glyph) {
                if self
                    .rasterizer
                    .bitmap
                    .render(&self.font, &strike, self.size, image)
                    .is_some()
                {
                    return self.result(image, false, true, true);
                }
            }
        }
        None
    }

    fn result(
        &self,
        image: &RasterImage,
        outline: bool,
        hint_independent: bool,
        bitmap: bool,
    ) -> Option<GlyphBitmap> {
        let placement = image.placement;
        if placement.width == 0 || placement.height == 0 {
            return None;
        }
        let left = placement.left as f32 + if bitmap { self.offset.x } else { 0.0 };
        Some(GlyphBitmap {
            bounds: Rect::new(
                left * self.restore_scale,
                -(placement.top as f32) * self.restore_scale,
                placement.width as f32 * self.restore_scale,
                placement.height as f32 * self.restore_scale,
            ),
            hint_independent,
            outline,
        })
    }
}
