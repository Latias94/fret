use std::{iter::Peekable, ops::Range};

use fret_render::Rect;
use parley::layout::BreakReason;
use unicode_segmentation::UnicodeSegmentation;

use super::{TextDirection, TextLayout, geometry::DisplayMap};

/// A directional span of a laid-out line in logical text order.
#[derive(Debug)]
pub struct SemanticTextRun {
    pub bytes: Range<usize>,
    pub line: usize,
    pub bounds: Rect,
    pub direction: TextDirection,
    pub lengths: Vec<u8>,
    pub word_starts: Vec<u8>,
    pub positions: Vec<f32>,
    pub widths: Vec<f32>,
    pub hard_break: bool,
}

struct LineRuns {
    run: SemanticTextRun,
    x: f32,
}

impl LineRuns {
    fn new(line: usize, byte: usize, bounds: Rect, direction: TextDirection) -> Self {
        Self {
            run: SemanticTextRun {
                bytes: byte..byte,
                line,
                bounds,
                direction,
                lengths: Vec::new(),
                word_starts: Vec::new(),
                positions: Vec::new(),
                widths: Vec::new(),
                hard_break: false,
            },
            x: bounds.x,
        }
    }

    fn push(
        &mut self,
        output: &mut Vec<SemanticTextRun>,
        text: &str,
        direction: TextDirection,
        edges: [f32; 2],
        words: &mut Peekable<impl Iterator<Item = usize>>,
    ) {
        let width = (edges[1] - edges[0]).abs();
        if let Ok(length) = u8::try_from(text.len()) {
            self.character(
                output,
                length,
                direction,
                edges[0].min(edges[1]),
                width,
                words,
            );
        } else {
            // A single grapheme can exceed the byte-length field. Keep its geometry on
            // the leading scalar and preserve the remaining bytes at its trailing edge.
            for (i, ch) in text.chars().enumerate() {
                let (x, width) = if i == 0 {
                    (edges[0].min(edges[1]), width)
                } else {
                    (edges[1], 0.0)
                };
                self.character(output, ch.len_utf8() as u8, direction, x, width, words);
            }
        }
        self.x = edges[1];
    }

    fn character(
        &mut self,
        output: &mut Vec<SemanticTextRun>,
        length: u8,
        direction: TextDirection,
        x: f32,
        width: f32,
        words: &mut Peekable<impl Iterator<Item = usize>>,
    ) {
        let byte = self.run.bytes.end;
        if !self.run.lengths.is_empty()
            && (self.run.direction != direction || self.run.lengths.len() == usize::from(u8::MAX))
        {
            self.split(output, direction);
        }
        self.run.direction = direction;
        while words.next_if(|&offset| offset < byte).is_some() {}
        if words.next_if(|&offset| offset == byte).is_some() {
            self.run.word_starts.push(self.run.lengths.len() as u8);
        }
        self.run.bytes.end += usize::from(length);
        self.run.lengths.push(length);
        self.run.positions.push(x);
        self.run.widths.push(width);
    }

    fn split(&mut self, output: &mut Vec<SemanticTextRun>, direction: TextDirection) {
        let next = Self::new(
            self.run.line,
            self.run.bytes.end,
            self.run.bounds,
            direction,
        );
        output.push(std::mem::replace(self, next).finish(false));
    }

    fn fill_gap(
        &mut self,
        output: &mut Vec<SemanticTextRun>,
        value: &str,
        end: usize,
        words: &mut Peekable<impl Iterator<Item = usize>>,
    ) {
        let direction = self.run.direction;
        if self.run.bytes.end < end {
            for grapheme in value[self.run.bytes.end..end].graphemes(true) {
                self.push(output, grapheme, direction, [self.x; 2], words);
            }
        }
    }

    fn finish(self, hard_break: bool) -> SemanticTextRun {
        let mut run = self.run;
        if !run.positions.is_empty() {
            let (left, right) = run.positions.iter().zip(&run.widths).fold(
                (f32::INFINITY, f32::NEG_INFINITY),
                |(left, right), (&x, &width)| (left.min(x), right.max(x + width)),
            );
            run.bounds.x = left;
            run.bounds.width = right - left;
            for (x, &width) in run.positions.iter_mut().zip(&run.widths) {
                *x = if run.direction == TextDirection::Rtl {
                    right - (*x + width)
                } else {
                    *x - left
                };
            }
        }
        run.hard_break = hard_break;
        run
    }
}

fn direction(rtl: bool) -> TextDirection {
    if rtl {
        TextDirection::Rtl
    } else {
        TextDirection::Ltr
    }
}

pub(super) fn shape_runs(
    value: &str,
    layout: &TextLayout,
    origin: Rect,
    map: Option<&DisplayMap>,
    editor_vertical: Option<[f32; 2]>,
) -> Vec<SemanticTextRun> {
    let scale = layout.scale();
    let mut words = value
        .unicode_word_indices()
        .map(|(byte, _)| byte)
        .peekable();
    let mut output = Vec::new();
    let mut visual_runs = Vec::new();
    let mut byte = 0;
    for (index, line) in layout.lines().enumerate() {
        let m = line.metrics();
        let x = m.inline_min_coord + m.offset;
        let [top, bottom] =
            editor_vertical.unwrap_or([m.content_block_min_coord, m.content_block_max_coord]);
        let bounds = Rect::new(
            origin.x + x / scale,
            origin.y + top / scale,
            0.0,
            (bottom - top) / scale,
        );
        let mut spans = LineRuns::new(index, byte, bounds, direction(layout.is_rtl()));
        let mut pen = x;
        for (visual_index, run) in line.runs().enumerate() {
            let next = pen + run.advance();
            visual_runs.push((run, [pen, next], visual_index));
            pen = next;
        }
        visual_runs.sort_by_key(|(run, _, _)| run.text_range().start);
        let mut previous_visual = None;
        for (run, [left, right], visual_index) in visual_runs.drain(..) {
            let rtl = run.is_rtl();
            let direction = direction(rtl);
            // A logical neighbor may be separated by other text after Parley's BiDi reorder.
            let adjacent = if rtl {
                Some(visual_index + 1)
            } else {
                visual_index.checked_sub(1)
            };
            let mut split = previous_visual.is_some() && previous_visual != adjacent;
            let mut pen = if rtl { right } else { left };
            for cluster in run.clusters() {
                let mut range = cluster.text_range();
                if let Some(map) = map {
                    range = map.source_range(range);
                }
                let advance = cluster.advance();
                let next = if rtl { pen - advance } else { pen + advance };
                let edges = [pen, next].map(|x| origin.x + x / scale);
                range.start = range.start.max(spans.run.bytes.end);
                if !range.is_empty() {
                    spans.fill_gap(&mut output, value, range.start, &mut words);
                    if std::mem::take(&mut split) {
                        spans.split(&mut output, direction);
                    }
                    spans.push(&mut output, &value[range], direction, edges, &mut words);
                    previous_visual = Some(visual_index);
                }
                pen = next;
            }
        }
        let end = if index + 1 == layout.len() {
            value.len()
        } else {
            let end = line.text_range().end;
            map.map_or(end, |map| map.source_byte(end))
        };
        spans.fill_gap(&mut output, value, end, &mut words);
        byte = spans.run.bytes.end;
        output.push(spans.finish(line.break_reason() == BreakReason::Explicit));
    }
    if output.is_empty() {
        let bounds = Rect::new(origin.x, origin.y, 0.0, origin.height);
        let mut spans = LineRuns::new(0, 0, bounds, direction(layout.is_rtl()));
        spans.fill_gap(&mut output, value, value.len(), &mut words);
        output.push(spans.finish(false));
    }
    output
}
