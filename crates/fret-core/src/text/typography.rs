use std::{num::NonZeroU32, ops::Range};

use parley::layout::{Line, PositionedInlineBox};

use super::{Brush, LineHeight, TextLayout};
use crate::UiValue;

/// Inline overflow behavior for display text.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TextOverflow {
    /// Show up to the configured line limit.
    #[default]
    Clip,
    /// Mark overflowing lines and the last visible line of truncated text with an ellipsis.
    Ellipsis,
}

pub(super) fn line_height(value: &UiValue) -> Option<LineHeight> {
    if *value == UiValue::Null || value.as_str() == Some("normal") {
        return Some(LineHeight::NORMAL);
    }
    if let Some(multiplier) = value.as_str().and_then(|s| s.strip_suffix('x')) {
        let multiplier: f32 = multiplier.parse().ok()?;
        return (multiplier.is_finite() && multiplier >= 0.0)
            .then_some(LineHeight::FontSizeRelative(multiplier));
    }
    let px = value.pixel_scalar()?;
    (px >= 0.0).then_some(LineHeight::Absolute(px))
}

pub(super) fn normalize_line_height(height: LineHeight) -> LineHeight {
    let value = match height {
        LineHeight::Absolute(value)
        | LineHeight::FontSizeRelative(value)
        | LineHeight::MetricsRelative(value) => value,
    };
    if value.is_finite() && value >= 0.0 {
        height
    } else {
        LineHeight::NORMAL
    }
}

pub(super) fn max_lines(value: &UiValue) -> Option<Option<NonZeroU32>> {
    let count = match value {
        UiValue::I64(value) => u32::try_from(*value).ok()?,
        UiValue::F64(value)
            if (1.0..=f64::from(u32::MAX)).contains(value) && value.fract() == 0.0 =>
        {
            *value as u32
        }
        UiValue::Null => return Some(None),
        UiValue::Str(value) if value.as_ref() == "none" => return Some(None),
        _ => return None,
    };
    Some(Some(NonZeroU32::new(count)?))
}

pub(super) fn line_count(layout: &TextLayout, limit: Option<NonZeroU32>) -> usize {
    layout
        .len()
        .min(limit.map_or(usize::MAX, |limit| limit.get() as usize))
}

pub(super) fn line_advance(line: Line<'_, Brush>) -> f32 {
    let metrics = line.metrics();
    metrics.advance - metrics.hanging_advance
}

pub(super) fn needs_ellipsis(
    layout: &TextLayout,
    line: Line<'_, Brush>,
    index: usize,
    count: usize,
    width: Option<f32>,
) -> bool {
    width.is_some_and(|width| line_advance(line) > width)
        || (index + 1 == count && count < layout.len() && line.text_range().end < layout.text_len())
}

pub(super) fn display_lines(
    layout: &TextLayout,
    limit: Option<NonZeroU32>,
    width: Option<f32>,
    marker_width: Option<f32>,
) -> impl Iterator<Item = (Line<'_, Brush>, Option<ElidedLine>)> {
    let count = line_count(layout, limit);
    layout
        .lines()
        .take(count)
        .enumerate()
        .map(move |(index, line)| {
            let cut = marker_width
                .filter(|_| needs_ellipsis(layout, line, index, count, width))
                .map(|marker| {
                    ElidedLine::new(line, width.unwrap_or(f32::MAX), marker, layout.is_rtl())
                });
            (line, cut)
        })
}

/// A cut in Parley's visual order, anchored on the line's original baseline.
pub(super) struct ElidedLine {
    glyphs: Range<usize>,
    inline: Range<f32>,
    pub(super) offset_x: f32,
    pub(super) marker_x: Option<f32>,
}

impl ElidedLine {
    fn new(line: Line<'_, Brush>, width: f32, marker: f32, rtl: bool) -> Self {
        if width < marker {
            return Self {
                glyphs: 0..0,
                inline: 0.0..0.0,
                offset_x: 0.0,
                marker_x: None,
            };
        }
        let metrics = line.metrics();
        let start = metrics.inline_min_coord + metrics.offset;
        let end = start + line.runs().map(|run| run.advance()).sum::<f32>();
        let hanging = metrics.hanging_advance;
        let budget = width - marker;
        let target = if rtl {
            (end - budget).max(start + hanging)
        } else {
            (start + budget).min(end - hanging)
        };
        let (cut, glyphs) = visual_cut(line, start, target, rtl);
        let (glyphs, inline, marker_x, left, right) = if rtl {
            (
                glyphs..usize::MAX,
                cut..end,
                cut - marker,
                cut - marker,
                end,
            )
        } else {
            (0..glyphs, start..cut, cut, start, cut + marker)
        };
        // Preserve the native alignment offset when the marker fits at that position.
        let offset_x = (-left).max(0.0) + (width - right).min(0.0);
        Self {
            glyphs,
            inline,
            offset_x,
            marker_x: Some(marker_x + offset_x),
        }
    }

    pub(super) fn glyph_range(&self, prior: &mut usize, count: usize) -> Range<usize> {
        let start = *prior;
        *prior += count;
        self.glyphs.start.saturating_sub(start).min(count)
            ..self.glyphs.end.saturating_sub(start).min(count)
    }

    pub(super) fn box_x(&self, slot: &PositionedInlineBox) -> Option<f32> {
        let _ = self.marker_x?;
        (slot.x >= self.inline.start && slot.x + slot.width <= self.inline.end)
            .then_some(slot.x + self.offset_x)
    }
}

/// Select a boundary between complete shaped groups without reordering mixed-direction runs.
fn visual_cut(line: Line<'_, Brush>, start: f32, target: f32, rtl: bool) -> (f32, usize) {
    let mut x = start;
    let mut glyphs = 0;
    let mut cut = (x, glyphs);
    if rtl && x >= target {
        return cut;
    }
    for run in line.runs() {
        let mut clusters = run.visual_clusters().peekable();
        while let Some(cluster) = clusters.next() {
            x += cluster.advance();
            glyphs += cluster.glyphs().count();
            // The glyphs for a ligature belong to its logically first grapheme.
            let boundary = if run.is_rtl() {
                !cluster.is_ligature_continuation()
            } else {
                clusters
                    .peek()
                    .is_none_or(|next| !next.is_ligature_continuation())
            };
            if boundary {
                if rtl && x >= target {
                    return (x, glyphs);
                }
                if !rtl && x > target {
                    return cut;
                }
                cut = (x, glyphs);
            }
        }
    }
    cut
}
