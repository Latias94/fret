use crate::glyph::{GlyphMaskKind, GlyphMaskMeta};
use crate::{Affine2d, GlyphKey, PositionedGlyph, Rect, SnapMode};

/// Largest default raster extent, excluding the transparent atlas filter border.
pub const MAX_MASK_EXTENT: u32 = 1022;
/// Largest nominal glyph size, in sixteenths of a physical pixel.
const MAX_GLYPH_Q4: u16 = (MAX_MASK_EXTENT as u16 / 2 - 1) * 16;
const MAX_HINTED_Q4: u16 = 18 * 16;

/// Raster density and pen snapping in the active transform.
#[derive(Debug, Clone, Copy)]
pub struct GlyphRaster {
    /// Base physical pixels per logical pixel before the local transform.
    pub scale: f32,
    /// Additional raster density multiplier for the transformed glyph run.
    pub zoom: f32,
    /// Physical translation applied when snapping the pen.
    pub offset: [f32; 2],
    /// Whether to snap the baseline and quantize the horizontal pen position.
    pub snap: bool,
}

/// Metrics that affect a glyph's raster image within its font scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct GlyphVariant {
    /// Font, glyph, and raster size for this mask.
    pub glyph: GlyphKey,
    /// Full outline width in sixteenths of a physical pixel. Zero requests a fill.
    pub stroke_q4: u16,
    /// Horizontal pen offset in quarter-pixel steps.
    pub subpixel_x: u8,
    /// Whether vertical outline hinting is requested.
    pub hint_mode: bool,
}

impl GlyphVariant {
    /// The cache identity for a raster source unaffected by outline hinting.
    pub fn unhinted(self) -> Self {
        Self {
            hint_mode: false,
            ..self
        }
    }
}

/// Quantized raster metrics and their placement relative to the local pen.
#[derive(Debug, Clone, Copy)]
pub struct GlyphPlacement {
    /// Raster variant to look up or generate for this placement.
    pub variant: GlyphVariant,
    pen: [f32; 2],
    offset: [f32; 2],
    scale: f32,
    snapped: bool,
}

impl GlyphRaster {
    /// Chooses raster density for a two-dimensional screen transform.
    pub fn screen(scale: f32, transform: Affine2d) -> Option<Self> {
        let [a, b, c, d, x, y] = transform.to_cols_array();
        if !scale.is_finite() || scale <= 0.0 || ![a, b, c, d, x, y].into_iter().all(f32::is_finite)
        {
            return None;
        }
        let snap = [a, b, c, d] == [1.0, 0.0, 0.0, 1.0];
        let offset = if snap {
            [x * scale, y * scale]
        } else {
            [0.0; 2]
        };
        Some(Self {
            scale,
            zoom: Self::zoom_bucket(a.hypot(b).max(c.hypot(d))),
            offset,
            snap,
        })
    }

    /// Raster density multiplier in quarter-octave steps.
    pub fn zoom_bucket(zoom: f32) -> f32 {
        if !zoom.is_finite() || zoom == 1.0 {
            return 1.0;
        }
        let octave = zoom.clamp(0.25, f32::from(MAX_GLYPH_Q4)).log2();
        ((octave * 4.0).round() * 0.25).exp2()
    }

    /// Quantizes a pen position and stroke in physical pixels before rasterization.
    pub fn placement(self, glyph: PositionedGlyph, stroke_width: f32) -> Option<GlyphPlacement> {
        self.placement_with_snap(glyph, stroke_width, SnapMode::Pixel)
    }

    /// Places a glyph using the scope's geometry policy. Preserved runs use the pen's
    /// local phase for the mask and carry the continuous translation in the transform.
    pub fn placement_with_snap(
        mut self,
        glyph: PositionedGlyph,
        stroke_width: f32,
        mode: SnapMode,
    ) -> Option<GlyphPlacement> {
        if mode == SnapMode::Preserve {
            self.offset = [0.0; 2];
        }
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
                hint_mode: snap && self.scale < 2.0 && key.size_px_q4 <= MAX_HINTED_Q4,
            },
            pen: [x, y],
            offset: [dx, dy],
            scale,
            snapped: snap && mode == SnapMode::Pixel,
        })
    }
}

impl GlyphPlacement {
    /// Describes sampling after rasterization, including any atlas size reduction.
    pub fn mask_meta(
        self,
        kind: GlyphMaskKind,
        raster_bounds: Rect,
        extent: [u32; 2],
    ) -> GlyphMaskMeta {
        let exact = self.snapped
            && raster_bounds.x.fract() == 0.0
            && raster_bounds.y.fract() == 0.0
            && [raster_bounds.width, raster_bounds.height] == extent.map(|n| n as f32);
        GlyphMaskMeta::new(kind, self.variant.glyph.size_px_q4, exact)
    }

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
    fn zoom_uses_a_quarter_octave_without_hinting_resampled_outlines() {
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
        assert!(!hinted.variant.hint_mode);
        assert!(!unhinted.variant.hint_mode);
        assert_eq!(hinted.variant.subpixel_x, 0);
        assert_eq!(
            hinted.bounds(Rect::new(0.0, 0.0, 10.0, 20.0)),
            Rect::new(glyph.x, glyph.y, 4.0, 8.0),
        );
    }
}
