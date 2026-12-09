use std::{iter::Peekable, ops::Range};

use fret_render::Rect;
use parley::layout::BreakReason;
use unicode_segmentation::UnicodeSegmentation;

use super::{
    Affinity, Caret, DocRevision, TextDirection, TextLayout, Utf16Range, geometry::DisplayMap,
};
use crate::{NodeId, UiTree};

/// A directional span of a laid-out line in logical text order.
#[derive(Debug)]
pub struct SemanticTextRun {
    /// Half-open source byte range in logical reading order.
    pub bytes: Range<usize>,
    /// Zero-based index of the laid-out line.
    pub line: usize,
    /// Run rectangle in logical pixels relative to the node's layout box.
    pub bounds: Rect,
    /// Resolved reading direction of this run.
    pub direction: TextDirection,
    /// UTF-8 byte lengths in reading order, usually one entry per shaped cluster.
    pub lengths: Vec<u8>,
    /// Indices into `lengths` at which Unicode words start.
    pub word_starts: Vec<u8>,
    /// Logical-pixel offsets from the run's leading edge, corresponding to `lengths`.
    pub positions: Vec<f32>,
    /// Logical-pixel widths corresponding to `lengths`.
    pub widths: Vec<f32>,
    /// Whether this run ends its line at an explicit line break.
    pub hard_break: bool,
}

impl UiTree {
    /// Applies directed UTF-16 selection endpoints from a published editor revision.
    /// The revision also identifies the editor incarnation. Both endpoints must be
    /// grapheme boundaries in the current draft.
    #[must_use]
    pub fn validate_and_apply_text_selection(
        &mut self,
        id: NodeId,
        doc_revision: DocRevision,
        (anchor, anchor_affinity): (usize, Affinity),
        (focus, focus_affinity): (usize, Affinity),
    ) -> bool {
        let units = Utf16Range::new(anchor.min(focus), anchor.max(focus));
        let Some(bytes) = self
            .current_text_edit(id)
            .filter(|edit| edit.doc_revision() == doc_revision)
            .and_then(|edit| edit.utf16_byte_range(units))
        else {
            return false;
        };
        let [anchor, focus] = if anchor <= focus {
            [bytes.start, bytes.end]
        } else {
            [bytes.end, bytes.start]
        };
        self.set_visual_selection(
            id,
            [
                Caret {
                    byte: anchor,
                    affinity: anchor_affinity,
                },
                Caret {
                    byte: focus,
                    affinity: focus_affinity,
                },
            ],
            None,
        )
    }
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
        if let Some(gap) = value.get(self.run.bytes.end..end) {
            for grapheme in gap.graphemes(true) {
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
                if let Some(cluster) = value
                    .get(range.clone())
                    .filter(|cluster| !cluster.is_empty())
                {
                    spans.fill_gap(&mut output, value, range.start, &mut words);
                    if std::mem::take(&mut split) {
                        spans.split(&mut output, direction);
                    }
                    spans.push(&mut output, cluster, direction, edges, &mut words);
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        UiValue,
        text::{TextLayoutCache, edit::tests::editor},
    };

    #[test]
    fn selection_rejects_old_or_invalid_positions_and_keeps_rtl_affinities() {
        let (mut tree, id) = editor("א😀e\u{301}ב");
        let (mut other_tree, other_id) = editor("א😀e\u{301}ב");
        let edit = tree.text_edit(id).unwrap();
        let revision = edit.doc_revision();
        let initial = edit.visual_selection();
        let current = [(5, Affinity::Upstream), (1, Affinity::Downstream)];
        assert!(
            !other_tree
                .validate_and_apply_text_selection(other_id, revision, current[0], current[1])
        );
        for invalid in [2, 4, 7, usize::MAX] {
            assert!(!tree.validate_and_apply_text_selection(
                id,
                revision,
                current[0],
                (invalid, Affinity::Downstream)
            ));
            assert_eq!(tree.text_edit(id).unwrap().visual_selection(), initial);
            assert_eq!(tree.text_edit(id).unwrap().doc_revision(), revision);
        }
        assert!(tree.validate_and_apply_text_selection(id, revision, current[0], current[1]));
        let edit = tree.text_edit(id).unwrap();
        let reversed = [
            Caret {
                byte: 9,
                affinity: Affinity::Upstream,
            },
            Caret {
                byte: 2,
                affinity: Affinity::Downstream,
            },
        ];
        assert_eq!(edit.visual_selection(), reversed);
        assert!(edit.doc_revision() > revision);
        assert!(!tree.validate_and_apply_text_selection(id, revision, current[1], current[0]));
        assert_eq!(tree.text_edit(id).unwrap().visual_selection(), reversed);
        assert!(tree.pending_actions().is_empty());
    }

    #[test]
    fn run_epoch_tracks_reflow_bidi_and_text_with_stable_geometry_refreshes() {
        let value = "שלום 123 e\u{301} 😀";
        let (mut tree, id) = editor(value);
        tree.set_text_input(
            id,
            Some(crate::text::TextEditConfig::default().with(|config| config.multiline = true)),
        );
        let set_width = |tree: &mut UiTree, width| {
            tree.node_mut(id)
                .unwrap()
                .set_bounds(Rect::new(0., 0., width, 100.))
                .unwrap();
        };
        set_width(&mut tree, 300.);
        let mut cache = TextLayoutCache::new();
        assert!(cache.register_font_bytes(ttf_noto_sans::REGULAR) > 0);
        let epoch = |tree: &UiTree| tree.text_edit(id).unwrap().text_run_epoch();
        let revision = tree.text_edit(id).unwrap().doc_revision();
        cache.refresh_editor(&mut tree, id, id).unwrap();
        let wide = epoch(&tree);
        let runs = cache.semantic_runs(&tree, id).unwrap();
        assert!(runs.iter().any(|run| run.direction == TextDirection::Rtl));
        assert!(runs.iter().any(|run| run.direction == TextDirection::Ltr));
        assert_eq!(
            runs.iter()
                .map(|run| &value[run.bytes.clone()])
                .collect::<String>(),
            value
        );
        cache.refresh_editor(&mut tree, id, id).unwrap();
        assert_eq!(epoch(&tree), wide);
        set_width(&mut tree, 42.);
        cache.refresh_editor(&mut tree, id, id).unwrap();
        let narrow = epoch(&tree);
        assert!(narrow > wide);
        assert!(
            cache
                .semantic_runs(&tree, id)
                .unwrap()
                .iter()
                .any(|run| run.line > 0)
        );
        assert!(tree.apply_property(id, "text-direction", &UiValue::from("ltr")));
        assert!(epoch(&tree) > narrow);
        let styled = epoch(&tree);
        assert!(cache.set_bidi_isolates(&mut tree, id, std::slice::from_ref(&(9..12))));
        assert!(epoch(&tree) > styled);
        assert_eq!(tree.text_edit(id).unwrap().doc_revision(), revision);

        let isolated = epoch(&tree);
        assert!(tree.set_text_selection_utf16(id, [0, 0]));
        assert_eq!(epoch(&tree), isolated);
        assert!(tree.paste_text(id, "字", crate::ChangeSource::Keyboard));
        assert!(epoch(&tree) > isolated);
    }
}
