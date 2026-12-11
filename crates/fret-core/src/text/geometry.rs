use std::{iter::successors, ops::Range, sync::Arc};

use fret_render::{PixelSnap, Rect};
use parley::{Affinity, BoundingBox, Cursor, Selection};
use slotmap::{SlotMap, SparseSecondaryMap};
use unicode_segmentation::UnicodeSegmentation;

use super::{
    ResolvedTextStyle, TextEditConfig, TextEditState, TextLayout, TextVerticalAlign, WhiteSpace,
    first_line_caret, logical_rect, positive_or, whitespace::WhiteSpaceMap,
};
use crate::{
    NodeId, UiTree,
    semantics::{SemanticsFlags, SemanticsNode, SemanticsRole},
    tree::{NodeLinks, next_identity},
};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct TextPresentation {
    pub(super) mask: Option<char>,
    pub(super) single_line: bool,
    pub(super) optical_control: bool,
    pub(super) editable: bool,
}

impl TextPresentation {
    pub(crate) fn resolve(
        id: NodeId,
        links: &SlotMap<NodeId, NodeLinks>,
        semantics: &SparseSecondaryMap<NodeId, SemanticsNode>,
        own: Option<&SemanticsNode>,
        edit: Option<&TextEditState>,
        has_layout_children: impl FnOnce() -> bool,
    ) -> Self {
        let config = edit.and_then(|edit| edit.config);
        let is_secret = |node: &SemanticsNode| node.flags.contains(SemanticsFlags::SECRET);
        let secret = own.is_some_and(is_secret)
            || !semantics.is_empty()
                && successors(links.get(id).and_then(|link| link.parent), |&node| {
                    links.get(node)?.parent
                })
                .any(|node| semantics.get(node).is_some_and(is_secret));
        let mask = secret.then(|| config.unwrap_or_default().mask);
        let single_line = config.is_some_and(|config| !config.multiline);
        Self {
            mask: mask.map(|ch| {
                if ch.is_control() || ch.is_whitespace() {
                    TextEditConfig::default().mask
                } else {
                    ch
                }
            }),
            single_line,
            optical_control: single_line
                || own.is_some_and(|node| node.role == SemanticsRole::Button)
                    && !has_layout_children(),
            editable: config.is_some() || edit.is_some_and(TextEditState::is_editing),
        }
    }

    pub(crate) fn is_masked(self) -> bool {
        self.mask.is_some()
    }

    pub(super) fn reveal_allowed(self) -> bool {
        !self.editable && !self.is_masked()
    }

    pub(super) fn shaping_style(self, mut style: ResolvedTextStyle<'_>) -> ResolvedTextStyle<'_> {
        style.wrap &= !self.single_line;
        if self.editable {
            style.wrap = style.wraps();
            style.white_space = WhiteSpace::PreWrap;
        }
        style
    }

    pub(super) fn shaping_key(self) -> Self {
        Self {
            editable: false,
            ..self
        }
    }

    pub(crate) fn placeholder<'a>(
        edit: Option<&TextEditState>,
        semantics: Option<&'a SemanticsNode>,
    ) -> Option<&'a str> {
        edit.filter(|edit| edit.config.is_some() && edit.draft().is_empty() && !edit.composing())?;
        semantics?.placeholder.as_deref().filter(|s| !s.is_empty())
    }

    pub(crate) fn layout_placeholder<'a>(
        self,
        edit: Option<&TextEditState>,
        semantics: Option<&'a SemanticsNode>,
    ) -> Option<&'a str> {
        if self.is_masked() {
            // Use the placeholder for intrinsic sizing and baselines at every draft length.
            edit?.config?;
            semantics?.placeholder.as_deref().filter(|s| !s.is_empty())
        } else {
            Self::placeholder(edit, semantics)
        }
    }
}

impl UiTree {
    pub(crate) fn text_presentation(&self, id: NodeId) -> TextPresentation {
        TextPresentation::resolve(
            id,
            &self.links,
            &self.semantics,
            self.authored_semantics(id),
            self.text_edit(id),
            || self.has_layout_children(id),
        )
    }

    /// Overrides placement inside the content box. Clearing the override restores the control default.
    pub fn set_text_vertical_align(
        &mut self,
        id: NodeId,
        align: Option<TextVerticalAlign>,
    ) -> bool {
        if self
            .kind(id)
            .and_then(crate::NodeKind::text_content)
            .is_none()
            || !crate::tree::update_sparse(&mut self.text_alignments, id, align)
        {
            return false;
        }
        self.mark_dirty(
            id,
            crate::DirtyFlags::LAYOUT | crate::DirtyFlags::PAINT | crate::DirtyFlags::A11Y,
        );
        true
    }

    /// Resolves line block alignment from the node's override and its editor or semantic role.
    pub fn text_vertical_align(&self, id: NodeId) -> TextVerticalAlign {
        self.text_alignment(id, self.text_edit(id), self.authored_semantics(id))
    }

    pub(crate) fn text_alignment(
        &self,
        id: NodeId,
        edit: Option<&TextEditState>,
        semantic: Option<&SemanticsNode>,
    ) -> TextVerticalAlign {
        TextVerticalAlign::resolve(self.text_alignments.get(id), edit, || {
            semantic.is_some_and(|s| s.role == crate::semantics::SemanticsRole::Button)
                && !self.has_layout_children(id)
        })
    }

    pub(crate) fn text_snap(&self, id: NodeId) -> Option<PixelSnap> {
        self.space_snap(id, self.content_to_surface(id)?)
    }

    pub(super) fn text_projection(&self, id: NodeId) -> Option<crate::spatial::ProjectedBox> {
        if !self.motion.flips.running() && !self.has_translation_motion() {
            return None;
        }
        self.projected_surface_box(
            id,
            crate::spatial::ProjectionDomain::Content,
            self.screen_snap(id),
        )
        .map(|(sample, _)| sample)
    }

    pub(super) fn presented_text_origin(
        &self,
        id: NodeId,
        sample: Option<crate::spatial::ProjectedBox>,
        content: Rect,
        origin: impl Fn(Rect, Option<PixelSnap>) -> [f32; 2],
    ) -> [f32; 2] {
        let Some(sample) = sample else {
            return origin(content, self.text_snap(id));
        };
        let Some(glide) = sample.glide else {
            return origin(content, sample.snap);
        };
        let pen = |bounds| {
            let [x, y] = origin(self.content_in_box(id, bounds), None);
            Rect::new(x, y, 1.0, 1.0)
        };
        let current = glide.rect(pen(sample.outer), sample.endpoints.map(pen));
        [current.x, current.y]
    }
}

impl TextVerticalAlign {
    pub(crate) fn resolve(
        authored: Option<&Self>,
        edit: Option<&TextEditState>,
        is_leaf_button: impl FnOnce() -> bool,
    ) -> Self {
        authored.copied().unwrap_or_else(|| {
            if edit
                .and_then(TextEditState::config)
                .is_some_and(|config| !config.multiline)
                || is_leaf_button()
            {
                Self::Center
            } else {
                Self::Top
            }
        })
    }

    pub(crate) fn origin(
        self,
        content: Rect,
        scroll: [f32; 2],
        snap: Option<PixelSnap>,
        block: TextBlock,
        clamp_center: bool,
    ) -> [f32; 2] {
        let free = content.height - block.height;
        let offset = match self {
            Self::Top => 0.0,
            Self::Center => {
                if clamp_center {
                    free.max(0.0) * 0.5
                } else {
                    free * 0.5
                }
            }
            Self::Bottom => free.max(0.0),
        };
        let x = content.x - scroll[0];
        let y = content.y + offset - block.top_trim - scroll[1];
        snap.map_or([x, y], |snap| {
            // PixelSnap projects the leading edge even for a caret in an empty content box.
            let point = snap.rect(Rect::new(x, y, 1.0, 1.0));
            [point.x, point.y]
        })
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct TextBlock {
    pub(crate) height: f32,
    pub(crate) top_trim: f32,
}

#[derive(Debug)]
pub(super) enum DisplayMap {
    Mask(MaskMap),
    Isolates(super::bidi::BidiMap),
    Collapsed {
        spaces: WhiteSpaceMap,
        isolates: Option<super::bidi::BidiMap>,
    },
}

impl DisplayMap {
    pub(super) fn text(&self) -> &str {
        match self {
            Self::Mask(m) => m.text(),
            Self::Isolates(m) => m.text(),
            Self::Collapsed { spaces, isolates } => isolates
                .as_ref()
                .map_or_else(|| spaces.text(), |map| map.text()),
        }
    }

    pub(super) fn base_direction(&self) -> Option<parley::BaseDirection> {
        match self {
            Self::Isolates(map) => Some(map.base_direction()),
            Self::Collapsed { isolates, .. } => isolates.as_ref().map(|map| map.base_direction()),
            Self::Mask(_) => None,
        }
    }

    pub(super) fn estimated_bytes(&self) -> usize {
        match self {
            Self::Mask(m) => m.estimated_bytes(),
            Self::Isolates(m) => m.estimated_bytes(),
            Self::Collapsed { spaces, isolates } => {
                spaces.estimated_bytes() + isolates.as_ref().map_or(0, |map| map.estimated_bytes())
            }
        }
    }

    pub(super) fn display_byte(&self, source: usize, affinity: Affinity) -> usize {
        match self {
            Self::Mask(m) => m.map(source, 0),
            Self::Isolates(m) => m.display_byte(source, affinity),
            Self::Collapsed { spaces, isolates } => {
                let source = spaces.display_byte(source);
                isolates
                    .as_ref()
                    .map_or(source, |map| map.display_byte(source, affinity))
            }
        }
    }

    pub(super) fn source_byte(&self, display: usize) -> usize {
        self.source_boundary(display, Affinity::Downstream)
    }

    pub(super) fn source_end(&self, display: usize) -> usize {
        self.source_boundary(display, Affinity::Upstream)
    }

    fn source_boundary(&self, display: usize, affinity: Affinity) -> usize {
        match self {
            Self::Mask(m) => m.map(display, 1),
            Self::Isolates(m) => m.source_byte(display),
            Self::Collapsed { spaces, isolates } => spaces.source_byte(
                isolates
                    .as_ref()
                    .map_or(display, |map| map.source_byte(display)),
                affinity,
            ),
        }
    }

    pub(super) fn source_range(&self, display: Range<usize>) -> Range<usize> {
        self.source_byte(display.start)..self.source_byte(display.end)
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

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
/// A UTF-8 text position and the visual side it belongs to at an ambiguous boundary.
pub struct Caret {
    /// UTF-8 byte offset in the source text.
    pub byte: usize,
    /// Visual side of the offset at a wrap or bidirectional boundary.
    pub affinity: Affinity,
}

#[derive(Debug)]
pub(super) struct EditGeometry {
    pub(super) layout: Arc<TextLayout>,
    pub(super) size: [f32; 2],
    pub(super) font_size: f32,
    pub(super) map: Option<Arc<DisplayMap>>,
    pub(super) text_x: [f32; 2],
    pub(super) block: TextBlock,
    pub(super) single_line: bool,
    pub(super) editor_vertical: Option<[f32; 2]>,
}

pub(super) struct EditorView {
    pub(super) geometry: EditGeometry,
    pub(super) content: Rect,
    pub(super) origin: [f32; 2],
    pub(super) scroll: [f32; 2],
}

impl TextEditState {
    pub(super) fn set_geometry(&mut self, geometry: EditGeometry, scroll: [f32; 2]) -> bool {
        let mapping_changed = self
            .viewport
            .geometry
            .as_ref()
            .is_none_or(|old| !old.shares_run_mapping(&geometry));
        if mapping_changed {
            self.text_run_epoch = next_identity();
        }
        self.viewport.geometry = Some(geometry);
        self.viewport.edit_scroll = scroll;
        mapping_changed
    }
}

impl EditGeometry {
    fn shares_run_mapping(&self, other: &Self) -> bool {
        // The cache replaces shared layouts when reshaping or reflowing them.
        Arc::ptr_eq(&self.layout, &other.layout)
            && match (&self.map, &other.map) {
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                (None, None) => true,
                _ => false,
            }
    }

    pub(super) fn masked(&self) -> bool {
        matches!(self.map.as_deref(), Some(DisplayMap::Mask(_)))
    }

    pub(super) fn selection(&self, bytes: [usize; 2], affinities: [Affinity; 2]) -> Selection {
        let [anchor, focus] = std::array::from_fn(|i| {
            let byte = self
                .map
                .as_ref()
                .map_or(bytes[i], |map| map.display_byte(bytes[i], affinities[i]));
            Cursor::from_byte_index(&self.layout, byte, affinities[i])
        });
        Selection::new(anchor, focus)
    }

    pub(super) fn logical(&self, cursor: Cursor) -> Caret {
        let byte = self
            .map
            .as_ref()
            .map_or(cursor.index(), |map| map.source_byte(cursor.index()));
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
        let mut rect = logical_rect(&self.layout, Rect::default(), bounds);
        if let Some([top, bottom]) = self.editor_vertical {
            rect.y = top;
            rect.height = bottom - top;
        }
        rect
    }

    pub(super) fn height(&self) -> f32 {
        self.block.height
    }

    pub(super) fn scroll_by(&self, scroll: [f32; 2], delta: [f32; 2]) -> [f32; 2] {
        let [left, right] = self.text_x;
        [
            (scroll[0] + delta[0]).clamp(left.min(0.0), (right + 1.0 - self.size[0]).max(0.0)),
            if self.single_line {
                0.0
            } else {
                (scroll[1] + delta[1]).clamp(0.0, (self.height() - self.size[1]).max(0.0))
            },
        ]
    }

    pub(super) fn reveal(&self, cursor: Cursor, scroll: [f32; 2], size: [f32; 2]) -> [f32; 2] {
        let caret = self.caret_rect(cursor);
        let caret_top = (caret.y - self.block.top_trim).clamp(0.0, self.block.height);
        let caret_bottom =
            (caret.y + caret.height - self.block.top_trim).clamp(caret_top, self.block.height);
        let axes = [
            (caret.x, caret.width, size[0], self.text_x),
            (
                caret_top,
                caret_bottom - caret_top,
                size[1],
                [0.0, self.block.height],
            ),
        ];
        std::array::from_fn(|i| {
            if i == 1 && self.single_line {
                return 0.0;
            }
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
