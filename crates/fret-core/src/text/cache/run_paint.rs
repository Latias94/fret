use std::{collections::BinaryHeap, ops::Range};

use fret_render::{Color, DrawList, GlyphRunSource, PositionedGlyph, Rect};
use parley::{Affinity, RangedBuilder, StyleProperty, layout::GlyphRun};
use smallvec::SmallVec;

use crate::text::{
    Brush, ResolvedTextStyle, RichText, TextDecoration, TextDecorationLine, TextEffect,
    effect::EffectSample, geometry::DisplayMap, paint_mark, positive_or,
};

pub(super) fn push_default_decoration(
    builder: &mut RangedBuilder<'_, Brush>,
    decoration: TextDecoration,
) {
    let line = decoration.line;
    if line.contains(TextDecorationLine::UNDERLINE) {
        builder.push_default(StyleProperty::Underline(true));
    }
    if line.contains(TextDecorationLine::LINE_THROUGH) {
        builder.push_default(StyleProperty::Strikethrough(true));
    }
    if line.contains(TextDecorationLine::OVERLINE) {
        builder.push_default(StyleProperty::Brush(Brush {
            overline: true,
            ..Brush::default()
        }));
    }
    if let Some(color) = decoration.color {
        let brush = Some(Brush::color(color));
        builder.push_default(StyleProperty::UnderlineBrush(brush));
        builder.push_default(StyleProperty::StrikethroughBrush(brush));
    }
    if let Some(thickness) = decoration.thickness {
        builder.push_default(StyleProperty::UnderlineSize(Some(thickness)));
        builder.push_default(StyleProperty::StrikethroughSize(Some(thickness)));
    }
    if let Some(offset) = decoration.offset {
        builder.push_default(StyleProperty::UnderlineOffset(Some(-offset)));
        builder.push_default(StyleProperty::StrikethroughOffset(Some(offset)));
    }
}

pub(super) fn push_spans(
    builder: &mut RangedBuilder<'_, Brush>,
    rich: &RichText,
    map: Option<&DisplayMap>,
    text_len: usize,
    decoration: TextDecoration,
) {
    let mut paint_ranges = SmallVec::<[(Range<usize>, usize); 4]>::new();
    for (index, span) in rich.spans.iter().enumerate() {
        if rich.text.get(span.range.clone()).is_none_or(str::is_empty) {
            continue;
        }
        let range = map.map_or_else(
            || span.range.clone(),
            |map| {
                map.display_byte(span.range.start, Affinity::Downstream)
                    ..map.display_byte(span.range.end, Affinity::Upstream)
            },
        );
        let range = range.start..range.end.min(text_len);
        if range.is_empty() {
            continue;
        }
        if let Some(family) = &span.font_family {
            builder.push(
                StyleProperty::FontFamily(family.as_str().into()),
                range.clone(),
            );
        }
        if let Some(style) = span.font_style {
            builder.push(style, range.clone());
        }
        if let Some(size) = span.size.filter(|v| v.is_finite() && *v > 0.0) {
            builder.push(StyleProperty::FontSize(size), range.clone());
        }
        if let Some(weight) = span.weight {
            builder.push(weight, range.clone());
        }
        if span.underline {
            builder.push(StyleProperty::Underline(true), range.clone());
        }
        if span.strikethrough {
            builder.push(StyleProperty::Strikethrough(true), range.clone());
        }
        if let Some(color) = span.decoration_color {
            let brush = Some(Brush::color(color));
            builder.push(StyleProperty::UnderlineBrush(brush), range.clone());
            builder.push(StyleProperty::StrikethroughBrush(brush), range.clone());
        }
        if span.color.is_some()
            || span.overline
            || span.decoration_color.is_some()
            || span.background_color.is_some()
        {
            paint_ranges.push((range, index));
        }
    }
    push_span_brushes(builder, rich, &mut paint_ranges, decoration.line);
}

fn push_span_brushes(
    builder: &mut RangedBuilder<'_, Brush>,
    rich: &RichText,
    ranges: &mut [(Range<usize>, usize)],
    lines: TextDecorationLine,
) {
    let default_overline = lines.contains(TextDecorationLine::OVERLINE);
    let brush = |index: usize| {
        let span = &rich.spans[index];
        Brush {
            color: span.color,
            overline: default_overline || span.overline,
            decoration_color: span.decoration_color,
            background_color: span.background_color,
        }
    };
    if let [(range, index)] = ranges {
        builder.push(StyleProperty::Brush(brush(*index)), range.clone());
        return;
    }
    ranges.sort_unstable_by_key(|(range, _)| range.start);
    let mut boundaries: SmallVec<[usize; 8]> = ranges
        .iter()
        .flat_map(|(range, _)| [range.start, range.end])
        .collect();
    boundaries.sort_unstable();
    boundaries.dedup();
    let mut ranges = ranges.iter().peekable();
    let mut fills = BinaryHeap::<(usize, usize)>::new();
    let mut decorations = BinaryHeap::<(usize, usize)>::new();
    let mut backgrounds = BinaryHeap::<(usize, usize)>::new();
    let mut overline_until = 0;
    for pair in boundaries.windows(2) {
        let from = pair[0];
        while let Some((range, index)) = ranges.next_if(|(range, _)| range.start <= from) {
            let styled = brush(*index);
            if styled.color.is_some() {
                fills.push((*index, range.end));
            }
            if styled.decoration_color.is_some() {
                decorations.push((*index, range.end));
            }
            if styled.background_color.is_some() {
                backgrounds.push((*index, range.end));
            }
            if styled.overline {
                overline_until = overline_until.max(range.end);
            }
        }
        let color = active_color(&mut fills, from, |index| rich.spans[index].color);
        let decoration_color = active_color(&mut decorations, from, |index| {
            rich.spans[index].decoration_color
        });
        let background_color = active_color(&mut backgrounds, from, |index| {
            rich.spans[index].background_color
        });
        builder.push(
            StyleProperty::Brush(Brush {
                color,
                overline: default_overline || overline_until > from,
                decoration_color,
                background_color,
            }),
            from..pair[1],
        );
    }
}

fn active_color(
    active: &mut BinaryHeap<(usize, usize)>,
    from: usize,
    color: impl FnOnce(usize) -> Option<Color>,
) -> Option<Color> {
    while active.peek().is_some_and(|&(_, end)| end <= from) {
        active.pop();
    }
    active.peek().and_then(|&(index, _)| color(index))
}

#[derive(Debug)]
pub(super) struct GlyphRunPaint {
    pub(super) range: Range<usize>,
    pub(super) color: Option<Color>,
    pub(super) background: Option<(Rect, Color)>,
    marks: SmallVec<[(Rect, Option<Color>); 3]>,
}

impl GlyphRunPaint {
    pub(super) fn new(
        run: &GlyphRun<'_, Brush>,
        range: Range<usize>,
        x: f32,
        width: f32,
        (dy, line_top, line_bottom): (f32, f32, f32),
        scale: f32,
        decoration: TextDecoration,
    ) -> Self {
        let styled = run.style();
        let metrics = run.run().font_metrics();
        let baseline = run.baseline() + dy;
        let mut marks = SmallVec::new();
        let mut mark = |position: f32, size: f32, color| {
            if width > 0.0 && size > 0.0 {
                marks.push((
                    Rect::new(x / scale, position / scale, width / scale, size / scale),
                    color,
                ));
            }
        };
        if let Some(underline) = &styled.underline {
            mark(
                baseline - underline.offset.unwrap_or(metrics.underline_offset),
                underline
                    .size
                    .unwrap_or_else(|| positive_or(metrics.underline_size, scale)),
                underline.brush.color,
            );
        }
        if let Some(strike) = &styled.strikethrough {
            mark(
                baseline - strike.offset.unwrap_or(metrics.strikethrough_offset),
                strike
                    .size
                    .unwrap_or_else(|| positive_or(metrics.strikethrough_size, scale)),
                strike.brush.color,
            );
        }
        if styled.brush.overline {
            mark(
                line_top,
                decoration.thickness.map_or_else(
                    || positive_or(metrics.underline_size, scale),
                    |size| size * scale,
                ),
                styled.brush.decoration_color.or(decoration.color),
            );
        }
        Self {
            range,
            color: styled.brush.color,
            background: styled
                .brush
                .background_color
                .filter(|color| color.a > 0.0)
                .map(|color| {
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
            marks,
        }
    }

    pub(super) fn paint_marks(
        &self,
        out: &mut DrawList,
        origin: [f32; 2],
        fill: Color,
        opacity: f32,
        x: Option<&Range<f32>>,
    ) {
        for &(line, color) in &self.marks {
            let color = color.map_or(fill, |color| color.modulate_alpha(opacity));
            if color.a > 0.0
                && let Some(line) = restrict_x(line, x)
            {
                paint_mark(out, line.translated(origin), color);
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
    pub(super) style: ResolvedTextStyle<'a>,
    pub(super) opacity: f32,
    pub(super) effect: Option<EffectSample>,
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
        let run = &glyphs[range.clone()];
        let Some(effect) = self.effect else {
            self.paint_run(out, run, fill, self.opacity, None);
            return;
        };
        match effect.effect {
            TextEffect::Wave { .. } | TextEffect::Shake { .. } | TextEffect::Jitter { .. } => {
                self.paint_run(out, run, fill, self.opacity, Some((effect, range.start)));
            }
            TextEffect::Pulse { .. } => {
                let (fill, alpha) = effect.ink(range.start, glyphs.len(), fill);
                self.paint_run(out, run, fill, self.opacity * alpha, None);
            }
            TextEffect::Fade { .. } | TextEffect::Rainbow { .. } => {
                for index in range {
                    let (fill, alpha) = effect.ink(index, glyphs.len(), fill);
                    self.paint_run(
                        out,
                        &glyphs[index..=index],
                        fill,
                        self.opacity * alpha,
                        None,
                    );
                }
            }
        }
    }

    fn paint_run(
        &self,
        out: &mut DrawList,
        glyphs: &[PositionedGlyph],
        fill: Color,
        opacity: f32,
        positions: Option<(EffectSample, usize)>,
    ) {
        let shadow = self
            .style
            .shadow
            .filter(|shadow| shadow.color.a > 0.0 && shadow.offset.into_iter().all(f32::is_finite));
        let stroke = self.style.stroke.filter(|stroke| {
            stroke.color.a > 0.0 && stroke.width.is_finite() && stroke.width > 0.0
        });
        let fill = fill.modulate_alpha(opacity);
        if glyphs.is_empty()
            || opacity <= 0.0
            || (fill.a <= 0.0 && shadow.is_none() && stroke.is_none())
        {
            return;
        }
        let source = if let Some((effect, index)) = positions {
            let start = out.glyphs().len() as u32;
            for (ordinal, glyph) in glyphs.iter().enumerate() {
                let [dx, dy] = effect.offset(index + ordinal);
                out.append_glyphs_at(
                    std::slice::from_ref(glyph),
                    [self.origin[0] + dx, self.origin[1] + dy],
                );
            }
            GlyphRunSource::Text {
                start,
                count: glyphs.len() as u32,
            }
        } else {
            out.append_glyphs_at(glyphs, self.origin)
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
        if fill.a > 0.0 {
            out.push_glyph_pass(source, fill, [0.0; 2], 0.0);
        }
    }
}
