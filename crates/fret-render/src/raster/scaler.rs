use std::fmt;

use skrifa::{GlyphId, MetadataProvider, color::ColorGlyphFormat};
use swash::{
    FontRef,
    scale::{
        Render, ScaleContext, Scaler, Source, StrikeWith,
        image::{Content, Image},
    },
    zeno::{Angle, Cap, Fill, Join, Mask, Origin, Stroke, Style, Transform, Vector},
};

use crate::{FontScope, FontSource, GlyphKey, Rect};

use super::{GlyphVariant, hinting::VerticalHinter};

const COLOR_SOURCES: &[Source] = &[
    Source::ColorOutline(0),
    Source::ColorBitmap(StrikeWith::BestFit),
];
const MONOCHROME_SOURCES: &[Source] = &[Source::Outline, Source::Bitmap(StrikeWith::BestFit)];
const ALL_SOURCES: &[Source] = &[
    Source::ColorOutline(0),
    Source::ColorBitmap(StrikeWith::BestFit),
    Source::Outline,
    Source::Bitmap(StrikeWith::BestFit),
];

/// Shared monochrome and color rasterizer for the CPU mask cache and GPU atlas.
#[derive(Default)]
pub struct GlyphRasterizer {
    swash: ScaleContext,
    vertical: VerticalHinter,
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
    /// Whether Swash has a color outline or bitmap strike for this glyph.
    pub fn has_color_source(source: FontSource<'_>, glyph: GlyphKey) -> bool {
        if FontRef::from_index(source.data, source.index as usize).is_some_and(|face| {
            face.color_strikes()
                .find_by_nearest_ppem(glyph.size_px_q4 / 16, glyph.glyph_id)
                .is_some_and(|strike| strike.ppem() != 0)
        }) {
            return true;
        }
        // Swash paints the COLR v0 layers, including those in a v1 table.
        skrifa::FontRef::from_index(source.data, source.index)
            .ok()
            .and_then(|face| {
                face.color_glyphs()
                    .get_with_format(GlyphId::from(glyph.glyph_id), ColorGlyphFormat::ColrV0)
            })
            .is_some()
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
        let font = FontRef::from_index(source.data, source.index as usize)?;
        if self.scope != Some(scope) {
            self.epoch = self.epoch.wrapping_add(1);
            if self.epoch == 0 {
                *self = Self::default();
            }
            self.scope = Some(scope);
        }
        let font_id = [self.epoch, u64::from(variant.glyph.font_id)];
        let requested_size = f32::from(variant.glyph.size_px_q4) / 16.0;
        let size = requested_size.min(limit as f32);
        let restore_scale = requested_size / size;
        let swash = self
            .swash
            .builder_with_id(font, font_id)
            .size(size)
            .normalized_coords(source.normalized_coords.iter())
            .build();
        Some(ScaledGlyph {
            font,
            font_id,
            source,
            variant,
            size,
            restore_scale,
            swash,
            vertical: &mut self.vertical,
            skew: source
                .skew_degrees
                .map(|skew| Transform::skew(Angle::from_degrees(skew), Angle::ZERO)),
            bold: if source.embolden { size / 32.0 } else { 0.0 },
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
}

/// A font instance configured for one glyph mask request.
pub struct ScaledGlyph<'a> {
    font: FontRef<'a>,
    font_id: [u64; 2],
    source: FontSource<'a>,
    variant: GlyphVariant,
    size: f32,
    restore_scale: f32,
    swash: Scaler<'a>,
    vertical: &'a mut VerticalHinter,
    skew: Option<Transform>,
    bold: f32,
    stroke: f32,
    offset: Vector,
}

impl fmt::Debug for ScaledGlyph<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ScaledGlyph")
            .field("variant", &self.variant)
            .finish_non_exhaustive()
    }
}

impl ScaledGlyph<'_> {
    /// Conservative clipping probe before allocating or rasterizing an atlas tile.
    pub fn ink_may_reach_clip(&mut self, mut visible: impl FnMut(Rect) -> bool) -> bool {
        if self.restore_scale != 1.0 {
            return true;
        }
        let glyph = self.variant.glyph.glyph_id;
        if self.stroke == 0.0
            && [self.font.color_strikes(), self.font.alpha_strikes()]
                .into_iter()
                .any(|strikes| {
                    strikes
                        .find_by_nearest_ppem(self.size as u16, glyph)
                        .is_some()
                })
        {
            return true;
        }
        [
            self.swash.scale_outline(glyph),
            (self.stroke == 0.0)
                .then(|| self.swash.scale_color_outline(glyph))
                .flatten(),
        ]
        .into_iter()
        .flatten()
        .filter(|outline| !outline.points().is_empty())
        .any(|mut outline| {
            if !outline.is_color() {
                // TrueType instructions can move ink beyond the unhinted outline.
                if self.variant.hint_mode {
                    return true;
                }
                if self.bold != 0.0 {
                    outline.embolden(self.bold, self.bold);
                }
            }
            if let Some(skew) = self.skew {
                outline.transform(&skew);
            }
            let bounds = outline.bounds();
            let outset = 2.0 + self.stroke * 0.5;
            visible(Rect::new(
                bounds.min.x - outset,
                -bounds.max.y - outset,
                bounds.width() + 2.0 * outset,
                bounds.height() + 2.0 * outset,
            ))
        })
    }

    /// Writes alpha-only outline coverage or an unmodified Swash color glyph.
    pub fn render_into(&mut self, image: &mut Image) -> Option<GlyphBitmap> {
        let glyph = self.variant.glyph.glyph_id;
        let style = stroke_style(self.stroke);
        image.clear();
        let mut hinted = false;
        let rendered = if self.variant.hint_mode {
            let color = self.stroke == 0.0 && self.render_swash(COLOR_SOURCES, style, image);
            if !color {
                hinted = self
                    .vertical
                    .draw(self.source, self.font_id, self.size, glyph)
                    && self.render_hinted(style, image);
            }
            color || hinted || self.render_swash(MONOCHROME_SOURCES, style, image)
        } else {
            self.render_swash(ALL_SOURCES, style, image)
        };
        let placement = image.placement;
        if !rendered || placement.width == 0 || placement.height == 0 {
            return None;
        }
        let bitmap = matches!(image.source, Source::Bitmap(_) | Source::ColorBitmap(_));
        let left = placement.left as f32 + if bitmap { self.offset.x } else { 0.0 };
        Some(GlyphBitmap {
            bounds: Rect::new(
                left * self.restore_scale,
                -(placement.top as f32) * self.restore_scale,
                placement.width as f32 * self.restore_scale,
                placement.height as f32 * self.restore_scale,
            ),
            hint_independent: !matches!(image.source, Source::Outline)
                || (self.variant.hint_mode && !hinted),
        })
    }

    fn render_swash(
        &mut self,
        sources: &'static [Source],
        style: Style<'_>,
        image: &mut Image,
    ) -> bool {
        let sources = if self.stroke > 0.0 {
            &[Source::Outline][..]
        } else {
            sources
        };
        image.clear();
        Render::new(sources)
            .style(style)
            .transform(self.skew)
            .offset(self.offset)
            .embolden(self.bold)
            .render_into(&mut self.swash, self.variant.glyph.glyph_id, image)
    }

    fn render_hinted(&mut self, style: Style<'_>, image: &mut Image) -> bool {
        let path = &self.vertical.path;
        let outline;
        let data = if self.bold != 0.0 {
            let Some(mut bold) = self.swash.scale_outline(self.variant.glyph.glyph_id) else {
                return false;
            };
            if bold.verbs() != path.verbs || bold.points().len() != path.points.len() {
                return false;
            }
            bold.points_mut().copy_from_slice(&path.points);
            bold.embolden(self.bold, self.bold);
            outline = bold;
            (outline.points(), outline.verbs())
        } else {
            (path.points.as_slice(), path.verbs.as_slice())
        };
        image.clear();
        image.placement = Mask::with_scratch(data, &mut self.vertical.mask)
            .style(style)
            .origin(Origin::BottomLeft)
            .transform(self.skew)
            .offset(self.offset)
            .render_offset(self.offset)
            .inspect(|format, width, height| {
                image.data.resize(format.buffer_size(width, height), 0)
            })
            .render_into(&mut image.data, None);
        image.content = Content::Mask;
        image.source = Source::Outline;
        true
    }
}

fn stroke_style(stroke_width: f32) -> Style<'static> {
    if stroke_width > 0.0 {
        let mut stroke = Stroke::new(stroke_width);
        stroke.join(Join::Round).cap(Cap::Round);
        Style::Stroke(stroke)
    } else {
        Style::Fill(Fill::NonZero)
    }
}
