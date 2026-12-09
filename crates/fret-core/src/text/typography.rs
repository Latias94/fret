use std::{num::NonZeroU32, ops::Range};

use parley::{
    WhiteSpaceCollapse,
    layout::{Line, PositionedInlineBox},
};
use smallvec::SmallVec;
use unicode_segmentation::UnicodeSegmentation;

use super::{Brush, LineHeight, TextLayout, geometry::DisplayMap};
use crate::UiValue;

/// Inline overflow behavior for display text.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TextOverflow {
    /// Show up to the configured line limit.
    #[default]
    Clip,
    /// Mark overflowing lines and the last visible line of truncated text with an ellipsis.
    Ellipsis,
    /// Keep both visual ends of the line around an ellipsis.
    MiddleEllipsis,
}

impl TextOverflow {
    pub(super) fn is_ellipsis(self) -> bool {
        self != Self::Clip
    }
}

/// Controls soft wraps, hard breaks, and runs of whitespace.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum WhiteSpace {
    /// Collapses whitespace and allows soft wrapping.
    Normal,
    /// Collapses whitespace and suppresses soft wrapping.
    NoWrap,
    /// Preserves spaces and line breaks and suppresses soft wrapping.
    Pre,
    /// Preserves spaces and line breaks while allowing soft wrapping.
    #[default]
    PreWrap,
    /// Preserves line breaks, collapses other whitespace, and allows soft wrapping.
    PreLine,
}

impl WhiteSpace {
    pub(super) fn wraps(self) -> bool {
        !matches!(self, Self::NoWrap | Self::Pre)
    }

    pub(super) fn collapse(self) -> WhiteSpaceCollapse {
        match self {
            Self::Normal | Self::NoWrap => WhiteSpaceCollapse::Collapse,
            Self::Pre | Self::PreWrap => WhiteSpaceCollapse::Preserve,
            Self::PreLine => WhiteSpaceCollapse::PreserveBreaks,
        }
    }
}

pub(super) fn font_width(value: &UiValue) -> Option<f32> {
    let ratio = match value.as_str() {
        Some("normal") => 1.0,
        Some(value) => value.strip_suffix('%')?.parse::<f32>().ok()? / 100.0,
        None => value.pixel_scalar()?,
    };
    (ratio.is_finite() && ratio > 0.0).then_some(ratio)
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
        UiValue::U64(value) => u32::try_from(*value).ok()?,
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

/// Small tolerance in layout pixels so floating-point scale round-trips
/// (e.g. `(w / 1.5) * 1.5` or Taffy border/padding arithmetic at fractional DPI)
/// never trigger spurious ellipsis on an intrinsic-width label.
const ELLIPSIS_FLOAT_TOLERANCE: f32 = 0.05;

pub(super) fn needs_ellipsis(
    layout: &TextLayout,
    line: Line<'_, Brush>,
    index: usize,
    count: usize,
    width: Option<f32>,
) -> bool {
    width.is_some_and(|width| line_advance(line) > width + ELLIPSIS_FLOAT_TOLERANCE)
        || (index + 1 == count && count < layout.len() && line.text_range().end < layout.text_len())
}

pub(super) fn display_lines<'a>(
    layout: &'a TextLayout,
    (source, map): (&'a str, Option<&'a DisplayMap>),
    limit: Option<NonZeroU32>,
    width: Option<f32>,
    marker_width: Option<f32>,
    overflow: TextOverflow,
) -> impl Iterator<Item = (Line<'a, Brush>, Option<ElidedLine>)> {
    let count = line_count(layout, limit);
    let mut boundaries = None;
    layout
        .lines()
        .take(count)
        .enumerate()
        .map(move |(index, line)| {
            let cut = marker_width
                .filter(|_| needs_ellipsis(layout, line, index, count, width))
                .map(|marker| {
                    let boundaries = boundaries.get_or_insert_with(|| {
                        if source.is_ascii() && !source.contains("\r\n") {
                            SmallVec::new()
                        } else {
                            source
                                .grapheme_indices(true)
                                .map(|(index, _)| index)
                                .chain(std::iter::once(source.len()))
                                .collect::<SmallVec<[usize; 32]>>()
                        }
                    });
                    ElidedLine::new(
                        line,
                        (boundaries, map),
                        width.unwrap_or(f32::MAX),
                        marker,
                        layout.is_rtl(),
                        overflow,
                    )
                });
            (line, cut)
        })
}

#[derive(Default)]
pub(super) struct RetainedLinePart {
    pub(super) glyphs: Range<usize>,
    pub(super) inline: Range<f32>,
    pub(super) dx: f32,
}

impl RetainedLinePart {
    pub(super) fn glyph_range(&self, prior: usize, count: usize) -> Range<usize> {
        self.glyphs.start.saturating_sub(prior).min(count)
            ..self.glyphs.end.saturating_sub(prior).min(count)
    }

    fn box_x(&self, slot: &PositionedInlineBox) -> Option<f32> {
        (!self.inline.is_empty()
            && slot.x >= self.inline.start
            && slot.x + slot.width <= self.inline.end)
            .then_some(slot.x + self.dx)
    }
}

/// Two retained segments in Parley's visual order, anchored on the original baseline.
pub(super) struct ElidedLine {
    pub(super) parts: [RetainedLinePart; 2],
    pub(super) marker_x: Option<f32>,
}

impl ElidedLine {
    fn new(
        line: Line<'_, Brush>,
        source: (&[usize], Option<&DisplayMap>),
        width: f32,
        marker: f32,
        rtl: bool,
        overflow: TextOverflow,
    ) -> Self {
        if width < marker {
            return Self {
                parts: Default::default(),
                marker_x: None,
            };
        }

        let edges = grapheme_edges(line, source);
        let start = edges[0].x;
        let end = edges[edges.len() - 1].x;
        let hanging = line.metrics().hanging_advance;
        let first = if rtl {
            edges
                .iter()
                .position(|edge| edge.x >= start + hanging - 0.001)
                .unwrap_or(0)
        } else {
            0
        };
        let last = if rtl {
            edges.len() - 1
        } else {
            edges
                .iter()
                .rposition(|edge| edge.x <= end - hanging + 0.001)
                .unwrap_or(0)
        };
        let edges = &edges[first..=last];
        let start = edges[0].x;
        let end = edges[edges.len() - 1].x;
        let budget = width - marker;
        let prefix_to = |budget, until| {
            edges[..=until]
                .iter()
                .rposition(|edge| edge.x - start <= budget)
                .unwrap_or(0)
        };
        let suffix_from = |budget, from| {
            edges[from..]
                .iter()
                .position(|edge| end - edge.x <= budget)
                .map_or(edges.len() - 1, |edge| from + edge)
        };
        let end_index = edges.len() - 1;
        let (prefix, suffix) = match (overflow, rtl) {
            (TextOverflow::MiddleEllipsis, false) => {
                let prefix = prefix_to(budget * 0.5, end_index);
                let suffix = suffix_from(budget - (edges[prefix].x - start), prefix);
                (prefix_to(budget - (end - edges[suffix].x), suffix), suffix)
            }
            (TextOverflow::MiddleEllipsis, true) => {
                let suffix = suffix_from(budget * 0.5, 0);
                let prefix = prefix_to(budget - (end - edges[suffix].x), suffix);
                (
                    prefix,
                    suffix_from(budget - (edges[prefix].x - start), prefix),
                )
            }
            (_, false) => (prefix_to(budget, end_index), end_index),
            (_, true) => (0, suffix_from(budget, 0)),
        };
        let (prefix, suffix) = (&edges[prefix], &edges[suffix]);
        let painted_width = (prefix.x - start) + marker + (end - suffix.x);
        let left = if rtl { end - painted_width } else { start };
        let left = left.clamp(0.0, (width - painted_width).max(0.0));
        let marker_x = left + prefix.x - start;
        Self {
            parts: [
                RetainedLinePart {
                    glyphs: edges[0].glyphs..prefix.glyphs,
                    inline: start..prefix.x,
                    dx: left - start,
                },
                RetainedLinePart {
                    glyphs: suffix.glyphs..edges[end_index].glyphs,
                    inline: suffix.x..end,
                    dx: marker_x + marker - suffix.x,
                },
            ],
            marker_x: Some(marker_x),
        }
    }

    pub(super) fn box_x(&self, slot: &PositionedInlineBox) -> Option<f32> {
        self.parts.iter().find_map(|part| part.box_x(slot))
    }
}

#[derive(Default)]
struct LineEdge {
    x: f32,
    glyphs: usize,
    blocked_until: usize,
}

fn grapheme_edges(
    line: Line<'_, Brush>,
    (boundaries, map): (&[usize], Option<&DisplayMap>),
) -> SmallVec<[LineEdge; 32]> {
    let mut edges = SmallVec::<[LineEdge; 32]>::new();
    edges.push(LineEdge {
        x: line.metrics().inline_min_coord + line.metrics().offset,
        ..Default::default()
    });
    let mut fragments = SmallVec::<[(usize, usize); 8]>::new();
    for group in visual_groups(line) {
        let edge = edges.len();
        edges.push(LineEdge {
            x: group.x.end,
            glyphs: group.glyphs.end,
            ..Default::default()
        });
        if !boundaries.is_empty() {
            let text = map.map_or(group.text.clone(), |map| {
                map.source_byte(group.text.start)..map.source_end(group.text.end)
            });
            if !text.is_empty() {
                for byte in [text.start, text.end] {
                    if let Err(grapheme) = boundaries.binary_search(&byte) {
                        fragments.push((grapheme, edge));
                    }
                }
            }
        }
    }
    if !fragments.is_empty() {
        fragments.sort_unstable();
        for parts in fragments.chunk_by(|left, right| left.0 == right.0) {
            let first = parts[0].1;
            let last = parts[parts.len() - 1].1;
            edges[first].blocked_until = edges[first].blocked_until.max(last);
        }
        let mut blocked_until = 0;
        let mut index = 0;
        edges.retain(|edge| {
            blocked_until = blocked_until.max(edge.blocked_until);
            let keep = index >= blocked_until;
            index += 1;
            keep
        });
    }
    edges
}

pub(super) struct VisualGroup {
    pub(super) x: Range<f32>,
    pub(super) glyphs: Range<usize>,
    pub(super) text: Range<usize>,
}

/// Walk shaped clusters in visual order, keeping each ligature together.
pub(super) fn visual_groups(line: Line<'_, Brush>) -> impl Iterator<Item = VisualGroup> + '_ {
    let mut x = line.metrics().inline_min_coord + line.metrics().offset;
    let mut glyphs = 0;
    line.runs()
        .flat_map(|run| {
            let rtl = run.is_rtl();
            let mut clusters = run.visual_clusters().peekable();
            std::iter::from_fn(move || {
                let mut cluster = clusters.next()?;
                let mut text = cluster.text_range();
                let mut advance = 0.0;
                let mut count = 0;
                loop {
                    advance += cluster.advance();
                    count += cluster.glyphs().count();
                    let joined = if rtl {
                        cluster.is_ligature_continuation()
                    } else {
                        clusters
                            .peek()
                            .is_some_and(|next| next.is_ligature_continuation())
                    };
                    if !joined {
                        break;
                    }
                    let Some(next) = clusters.next() else { break };
                    cluster = next;
                    let bytes = cluster.text_range();
                    text = text.start.min(bytes.start)..text.end.max(bytes.end);
                }
                Some((advance, count, text))
            })
        })
        .map(move |(advance, count, text)| {
            let group = VisualGroup {
                x: x..x + advance,
                glyphs: glyphs..glyphs + count,
                text,
            };
            x += advance;
            glyphs += count;
            group
        })
}
