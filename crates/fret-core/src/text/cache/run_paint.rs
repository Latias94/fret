use std::ops::Range;

use fret_render::{Color, DrawList, GlyphModulation, GlyphRunSource, PositionedGlyph, Rect};
use parley::{
    FontVariation, FontVariations, RangedBuilder, StyleProperty, layout::GlyphRun, setting::Tag,
};
use smallvec::SmallVec;

use crate::text::{
    Brush, ResolvedTextStyle, RichText, TextDecoration, TextDecorationLine, TextEffect,
    TextModifierUnit,
    effect::EffectSample,
    geometry::DisplayMap,
    paint_mark, positive_or,
    rich::{LayoutSpan, span_segments},
    typography::VisualGroup,
};

use super::{RevealGroup, StyleBudget};

pub(super) fn push_span_metrics(
    builder: &mut RangedBuilder<'_, Brush>,
    spans: &[LayoutSpan<'_>],
    budget: &mut StyleBudget,
) {
    for span in spans {
        let range = &span.range;
        if let Some(style) = span.style {
            budget.push(builder, style, range.clone());
        }
        if let Some(size) = span.size {
            budget.push(builder, StyleProperty::FontSize(size), range.clone());
        }
        if let Some(spacing) = span.letter_spacing {
            budget.push(
                builder,
                StyleProperty::LetterSpacing(spacing),
                range.clone(),
            );
        }
        if let Some(weight) = span.weight {
            budget.push(builder, weight, range.clone());
        }
        if let Some(variations) = span.variations {
            let settings: SmallVec<[FontVariation; 2]> = variations
                .iter()
                .filter(|(_, value)| value.is_finite())
                .map(|(tag, value)| FontVariation::new(Tag::new(tag), *value))
                .collect();
            budget.push(
                builder,
                StyleProperty::FontVariations(FontVariations::from(settings.as_slice())),
                range.clone(),
            );
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(super) struct SpanPaint {
    foreground: Option<Color>,
    background: Option<Color>,
    decoration: Option<Color>,
    lines: TextDecorationLine,
}

#[derive(Debug, Default)]
pub(super) struct PaintSpans(Vec<(Range<usize>, SpanPaint)>);

impl PaintSpans {
    pub(super) fn rebuild(
        &mut self,
        rich: Option<&RichText>,
        map: Option<&DisplayMap>,
        len: usize,
    ) {
        self.0.clear();
        let Some(rich) = rich else { return };
        span_segments(
            rich.spans_in_display(map, len),
            |s| {
                [
                    s.color.is_some(),
                    s.background_color.is_some(),
                    s.decoration_color.is_some(),
                    s.underline,
                    s.strikethrough,
                    s.overline,
                ]
            },
            |range, [fg, bg, color, underline, strike, overline]| {
                let mut lines = TextDecorationLine::empty();
                lines.set(TextDecorationLine::UNDERLINE, underline.is_some());
                lines.set(TextDecorationLine::LINE_THROUGH, strike.is_some());
                lines.set(TextDecorationLine::OVERLINE, overline.is_some());
                let paint = SpanPaint {
                    foreground: fg.and_then(|s| s.color),
                    background: bg.and_then(|s| s.background_color),
                    decoration: color.and_then(|s| s.decoration_color),
                    lines,
                };
                if let Some((last, previous)) = self.0.last_mut()
                    && last.end == range.start
                    && *previous == paint
                {
                    last.end = range.end;
                } else {
                    self.0.push((range, paint));
                }
            },
        );
    }

    pub(super) fn allocated_bytes(&self) -> usize {
        self.0.capacity() * size_of::<(Range<usize>, SpanPaint)>()
    }

    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(super) fn split(
        &self,
        groups: &[VisualGroup],
        range: Range<usize>,
        mut emit: impl FnMut(usize, SpanPaint),
    ) {
        let first = groups.partition_point(|group| group.glyphs.end <= range.start);
        let mut groups = groups[first..]
            .iter()
            .take_while(|group| group.glyphs.start < range.end)
            .peekable();
        let mut index = groups.peek().map_or(0, |group| {
            self.0
                .partition_point(|(range, _)| range.end <= group.text.start)
        });
        let mut start = range.start;
        let mut end = start;
        let mut current = SpanPaint::default();
        for group in groups {
            let byte = group.text.start;
            // Display bytes are monotone within a glyph run, descending for RTL.
            while self
                .0
                .get(index)
                .is_some_and(|(range, _)| range.end <= byte)
            {
                index += 1;
            }
            while index > 0 && self.0[index - 1].0.end > byte {
                index -= 1;
            }
            let span = self
                .0
                .get(index)
                .filter(|(range, _)| range.contains(&byte))
                .map_or(SpanPaint::default(), |(_, paint)| *paint);
            if span != current {
                if end > start {
                    emit(end - start, current);
                }
                current = span;
                start = end;
            }
            end = group.glyphs.end.min(range.end);
        }
        if range.end > start {
            emit(range.end - start, current);
        }
    }
}

#[derive(Debug)]
pub(super) struct GlyphRunPaint {
    pub(super) range: Range<usize>,
    pub(super) color: Option<Color>,
    pub(super) background: Option<(Rect, Color)>,
    decoration_color: Option<Color>,
    marks: SmallVec<[Rect; 3]>,
}

impl GlyphRunPaint {
    pub(super) fn new(
        run: &GlyphRun<'_, Brush>,
        range: Range<usize>,
        [x, width]: [f32; 2],
        [dy, line_top, line_bottom]: [f32; 3],
        scale: f32,
        (decoration, span): (TextDecoration, SpanPaint),
    ) -> Self {
        let metrics = run.run().font_metrics();
        let baseline = run.baseline() + dy;
        let mut marks = SmallVec::new();
        let mut mark = |position: f32, size: f32| {
            if width > 0.0 && size > 0.0 {
                marks.push(Rect::new(
                    x / scale,
                    position / scale,
                    width / scale,
                    size / scale,
                ));
            }
        };
        let lines = decoration.line | span.lines;
        let size = |metric| {
            decoration
                .thickness
                .map_or_else(|| positive_or(metric, scale), |size| size * scale)
        };
        if lines.contains(TextDecorationLine::UNDERLINE) {
            mark(
                decoration
                    .offset
                    .map_or(baseline - metrics.underline_offset, |offset| {
                        baseline + scale * offset
                    }),
                size(metrics.underline_size),
            );
        }
        if lines.contains(TextDecorationLine::LINE_THROUGH) {
            mark(
                decoration
                    .offset
                    .map_or(baseline - metrics.strikethrough_offset, |offset| {
                        baseline - scale * offset
                    }),
                size(metrics.strikethrough_size),
            );
        }
        if lines.contains(TextDecorationLine::OVERLINE) {
            mark(line_top, size(metrics.underline_size));
        }
        Self {
            range,
            color: span.foreground,
            background: span.background.filter(|color| color.a > 0.0).map(|color| {
                (
                    Rect::new(
                        x / scale,
                        line_top / scale,
                        width / scale,
                        (line_bottom - line_top) / scale,
                    ),
                    color,
                )
            }),
            decoration_color: span.decoration,
            marks,
        }
    }

    pub(super) fn paint_marks(
        &self,
        out: &mut DrawList,
        origin: [f32; 2],
        (fill, decoration): (Color, Option<Color>),
        opacity: f32,
        x: Option<&Range<f32>>,
    ) {
        let color = self
            .decoration_color
            .or(decoration)
            .unwrap_or(fill)
            .modulate_alpha(opacity);
        if color.a > 0.0 {
            for &line in &self.marks {
                if let Some(line) = restrict_x(line, x) {
                    paint_mark(out, line.translated(origin), color);
                }
            }
        }
    }
}

pub(super) fn restrict_x(rect: Rect, x: Option<&Range<f32>>) -> Option<Rect> {
    let (left, right) = x.map_or((rect.x, rect.x + rect.width), |x| {
        (rect.x.max(x.start), (rect.x + rect.width).min(x.end))
    });
    (left < right).then_some(Rect::new(left, rect.y, right - left, rect.height))
}

pub(super) struct GlyphPaint<'a> {
    pub(super) origin: [f32; 2],
    pub(super) glide_scale: Option<f32>,
    pub(super) style: ResolvedTextStyle<'a>,
    pub(super) opacity: f32,
    pub(super) effect: Option<EffectSample>,
    pub(super) modifier_groups: &'a [RevealGroup],
    pub(super) private: bool,
}

impl GlyphPaint<'_> {
    pub(super) fn paint(
        &self,
        out: &mut DrawList,
        glyphs: &[PositionedGlyph],
        range: Range<usize>,
        fill: Color,
    ) {
        if range.is_empty() {
            return;
        }
        let shadow = self
            .style
            .shadow
            .filter(|shadow| shadow.color.a > 0.0 && shadow.offset.into_iter().all(f32::is_finite));
        let stroke = self.style.stroke.filter(|stroke| {
            stroke.color.a > 0.0 && stroke.width.is_finite() && stroke.width > 0.0
        });
        let (base, alpha) = self.effect.map_or((fill, 1.0), |effect| {
            effect.run_ink(&range, glyphs.len(), fill)
        });
        let opacity = self.opacity * alpha;
        let ink = base.modulate_alpha(opacity);
        if opacity <= 0.0 || (ink.a <= 0.0 && shadow.is_none() && stroke.is_none()) {
            return;
        }
        let run = &glyphs[range.clone()];
        let modifier = self.style.text_modifier_range.filter(|_| !self.private);
        let effect = self
            .effect
            .filter(|effect| !matches!(effect.effect, TextEffect::Pulse { .. }));
        let origin = self.glide_scale.map_or(self.origin, |scale| {
            self.origin.map(|coord| (coord * scale).round() / scale)
        });
        let delta = [self.origin[0] - origin[0], self.origin[1] - origin[1]];
        if delta != [0.0; 2] {
            out.push_transform(fret_render::Affine2d::translation(delta).matrix());
        }
        let source = if effect.is_none() && modifier.is_none() {
            out.append_glyphs_at(run, origin)
        } else {
            let mut groups = &self.modifier_groups[self
                .modifier_groups
                .partition_point(|group| group.glyphs.end <= range.start)..];
            out.append_modulated_glyphs_at(run, origin, |ordinal| {
                let index = range.start + ordinal;
                let mut sample = GlyphModulation::IDENTITY;
                if let Some(effect) = effect {
                    let (ink, glyph_alpha) = effect.ink(index, glyphs.len(), fill);
                    if matches!(effect.effect, TextEffect::Rainbow { .. }) {
                        sample.color_scale[..3].copy_from_slice(&[
                            ink.r / base.r,
                            ink.g / base.g,
                            ink.b / base.b,
                        ]);
                    }
                    sample.color_scale[3] = glyph_alpha / alpha;
                }
                if let Some(modifier) = modifier {
                    while groups
                        .first()
                        .is_some_and(|group| group.glyphs.end <= index)
                    {
                        groups = &groups[1..];
                    }
                    let position = if self.modifier_groups.is_empty() {
                        match modifier.unit {
                            TextModifierUnit::Char => (index as f32 + 0.5) / glyphs.len() as f32,
                            TextModifierUnit::Line | TextModifierUnit::Word => 0.5,
                        }
                    } else {
                        groups
                            .first()
                            .filter(|group| group.glyphs.contains(&index))
                            .map_or(f32::NAN, |group| group.modifier_position)
                    };
                    sample.color_scale[3] *= modifier.alpha(position);
                }
                (
                    effect.map_or([0.0; 2], |effect| effect.offset(index)),
                    sample,
                )
            })
        };
        let source = match source {
            GlyphRunSource::Text { start, count } if self.private => {
                GlyphRunSource::PrivateText { start, count }
            }
            source => source,
        };
        if let Some(shadow) = shadow {
            out.push_glyph_shadow_pass(source, shadow.color.modulate_alpha(opacity), shadow.offset);
        }
        if let Some(stroke) = stroke {
            out.push_glyph_pass(
                source,
                stroke.color.modulate_alpha(opacity),
                [0.0; 2],
                stroke.width,
            );
        }
        if ink.a > 0.0 {
            out.push_glyph_pass(source, ink, [0.0; 2], 0.0);
        }
        if delta != [0.0; 2] {
            out.push(fret_render::DrawCmd::PopTransform);
        }
    }
}
