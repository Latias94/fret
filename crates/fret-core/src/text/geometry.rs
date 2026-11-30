use std::{iter::successors, sync::Arc};

use fret_render::Rect;
use parley::{Affinity, BoundingBox, Cursor, Selection};
use slotmap::{SlotMap, SparseSecondaryMap};
use unicode_segmentation::UnicodeSegmentation;

use super::{
    TextEditConfig, TextEditState, TextLayout, first_line_caret, logical_rect, positive_or,
};
use crate::{
    NodeId, UiTree,
    semantics::{SemanticsFlags, SemanticsNode},
    tree::NodeLinks,
};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct TextPresentation {
    pub(super) mask: Option<char>,
    pub(super) single_line: bool,
}

impl TextPresentation {
    pub(crate) fn resolve(
        id: NodeId,
        links: &SlotMap<NodeId, NodeLinks>,
        semantics: &SparseSecondaryMap<NodeId, SemanticsNode>,
        edits: &SparseSecondaryMap<NodeId, TextEditState>,
    ) -> Self {
        let config = edits.get(id).and_then(|edit| edit.config);
        let secret = !semantics.is_empty()
            && successors(Some(id), |&node| links.get(node)?.parent).any(|node| {
                semantics
                    .get(node)
                    .is_some_and(|sem| sem.flags.contains(SemanticsFlags::SECRET))
            });
        let mask = secret.then(|| config.unwrap_or_default().mask);
        Self {
            mask: mask.map(|ch| {
                if ch.is_control() || ch.is_whitespace() {
                    TextEditConfig::default().mask
                } else {
                    ch
                }
            }),
            single_line: config.is_some_and(|config| !config.multiline),
        }
    }

    pub(crate) fn is_masked(self) -> bool {
        self.mask.is_some()
    }
}

impl UiTree {
    pub(crate) fn text_presentation(&self, id: NodeId) -> TextPresentation {
        TextPresentation::resolve(id, &self.links, &self.semantics, &self.text_edits)
    }
}

#[derive(Debug)]
pub(super) struct MaskMap {
    text: String,
    offsets: Vec<[usize; 2]>,
}

impl MaskMap {
    pub(super) fn build(text: &str, mask: char, single_line: bool) -> Self {
        let mut visual = String::new();
        let mut offsets = Vec::new();
        for (byte, grapheme) in text.grapheme_indices(true) {
            offsets.push([byte, visual.len()]);
            if !single_line && matches!(grapheme, "\n" | "\r" | "\r\n") {
                visual.push('\n');
            } else {
                visual.push(mask);
            }
        }
        offsets.push([text.len(), visual.len()]);
        Self {
            text: visual,
            offsets,
        }
    }

    pub(super) fn text(&self) -> &str {
        &self.text
    }

    pub(super) fn estimated_bytes(&self) -> usize {
        size_of::<Self>() + self.text.capacity() + self.offsets.capacity() * size_of::<[usize; 2]>()
    }

    fn map(&self, byte: usize, from: usize) -> usize {
        let index = self
            .offsets
            .partition_point(|offset| offset[from] <= byte)
            .saturating_sub(1);
        self.offsets[index][1 - from]
    }
}

#[derive(Debug, Default)]
pub(super) struct EditViewport {
    pub(super) geometry: Option<EditGeometry>,
    pub(super) edit_scroll: [f32; 2],
    pub(super) last_reveal: Option<(Rect, [usize; 2], [Affinity; 2])>,
}

#[derive(Debug, Clone, Copy, Default)]
/// A UTF-8 text position and the visual side it belongs to at an ambiguous boundary.
pub struct Caret {
    pub byte: usize,
    pub affinity: Affinity,
}

#[derive(Debug)]
pub(super) struct EditGeometry {
    pub(super) layout: Arc<TextLayout>,
    pub(super) size: [f32; 2],
    pub(super) font_size: f32,
    pub(super) mask: Option<Arc<MaskMap>>,
    pub(super) text_x: [f32; 2],
}

impl EditGeometry {
    pub(super) fn selection(&self, bytes: [usize; 2], affinities: [Affinity; 2]) -> Selection {
        let [anchor, focus] = std::array::from_fn(|i| {
            let byte = self
                .mask
                .as_ref()
                .map_or(bytes[i], |map| map.map(bytes[i], 0));
            Cursor::from_byte_index(&self.layout, byte, affinities[i])
        });
        Selection::new(anchor, focus)
    }

    pub(super) fn logical(&self, cursor: Cursor) -> Caret {
        let byte = self
            .mask
            .as_ref()
            .map_or(cursor.index(), |map| map.map(cursor.index(), 1));
        Caret {
            byte,
            affinity: cursor.affinity(),
        }
    }

    pub(super) fn caret_rect(&self, cursor: Cursor) -> Rect {
        let r = self.rect(cursor.geometry(&self.layout, self.layout.scale()));
        if r.width > 0.0 {
            Rect {
                height: positive_or(r.height, self.font_size),
                ..r
            }
        } else {
            first_line_caret(Rect::default(), self.font_size)
        }
    }

    pub(super) fn rect(&self, bounds: BoundingBox) -> Rect {
        logical_rect(&self.layout, Rect::default(), bounds)
    }

    pub(super) fn visual_point(&self, point: [f32; 2], scroll: [f32; 2]) -> [f32; 2] {
        let scale = self.layout.scale();
        std::array::from_fn(|axis| (point[axis] + scroll[axis]) * scale)
    }

    pub(super) fn reveal(&self, cursor: Cursor, scroll: [f32; 2]) -> [f32; 2] {
        let caret = self.caret_rect(cursor);
        let scale = self.layout.scale();
        let axes = [
            (caret.x, caret.width, self.size[0], self.text_x),
            (
                caret.y,
                caret.height,
                self.size[1],
                [0.0, self.layout.height() / scale],
            ),
        ];
        std::array::from_fn(|i| {
            let (start, size, view, [lo, hi]) = axes[i];
            let end = start + size;
            let offset = if start < scroll[i] || size > view {
                start
            } else {
                scroll[i].max(end - view)
            };
            offset.clamp(lo.min(start).min(0.0), (hi.max(end) - view).max(0.0))
        })
    }
}
