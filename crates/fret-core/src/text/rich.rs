use std::{collections::BinaryHeap, ops::Range, sync::Arc};

use fret_render::{Color, Rect, TextureId, UvRect};
use parley::Affinity;
use smallvec::SmallVec;
use smol_str::SmolStr;

use super::{
    FontFeatureSettings, FontStyle, FontVariationSettings, FontWeight, InlineBox, RichText,
    TextSpan, geometry::DisplayMap,
};
use crate::{DirtyFlags, NodeId, NodeKind, UiTree};

#[derive(PartialEq)]
pub(super) struct LayoutSpan<'a> {
    pub range: Range<usize>,
    pub family: Option<&'a str>,
    pub style: Option<FontStyle>,
    pub size: Option<f32>,
    pub letter_spacing: Option<f32>,
    pub weight: Option<FontWeight>,
    pub variations: Option<&'a FontVariationSettings>,
    pub features: Option<&'a FontFeatureSettings>,
}

impl RichText {
    pub(super) fn spans_in_display<'a>(
        &'a self,
        map: Option<&DisplayMap>,
        len: usize,
    ) -> impl Iterator<Item = (Range<usize>, &'a TextSpan)> {
        self.spans.iter().filter_map(move |span| {
            self.text.get(span.range.clone())?;
            if span.range.is_empty() {
                return None;
            }
            let range = map.map_or_else(
                || span.range.clone(),
                |map| {
                    map.display_byte(span.range.start, Affinity::Downstream)
                        ..map.display_byte(span.range.end, Affinity::Upstream)
                },
            );
            let range = range.start..range.end.min(len);
            (!range.is_empty()).then_some((range, span))
        })
    }

    pub(super) fn layout_spans<'a>(
        &'a self,
        map: Option<&DisplayMap>,
        len: usize,
    ) -> impl Iterator<Item = LayoutSpan<'a>> {
        self.spans_in_display(map, len).filter_map(|(range, span)| {
            let shape = LayoutSpan {
                range,
                family: span.font_family.as_deref(),
                style: span.font_style,
                size: span.size.filter(|size| size.is_finite() && *size > 0.0),
                letter_spacing: span.letter_spacing.filter(|spacing| spacing.is_finite()),
                weight: span.weight,
                variations: span.font_variations.as_ref(),
                features: span.font_features.as_ref(),
            };
            (shape.family.is_some()
                || shape.style.is_some()
                || shape.size.is_some()
                || shape.letter_spacing.is_some()
                || shape.weight.is_some()
                || shape.variations.is_some()
                || shape.features.is_some())
            .then_some(shape)
        })
    }

    pub(super) fn same_shape(&self, other: &Self) -> bool {
        self.inline_boxes == other.inline_boxes
            && self
                .layout_spans(None, self.text.len())
                .eq(other.layout_spans(None, other.text.len()))
    }
}

/// Sweeps source ranges once, retaining the latest active declaration for each property.
pub(super) fn span_segments<'a, T: 'a, const N: usize>(
    spans: impl Iterator<Item = (Range<usize>, &'a T)>,
    properties: impl Fn(&T) -> [bool; N],
    mut segment: impl FnMut(Range<usize>, [Option<&'a T>; N]),
) {
    let mut spans: SmallVec<[_; 8]> = spans
        .enumerate()
        .filter_map(|(index, (range, span))| {
            let present = properties(span);
            present
                .contains(&true)
                .then_some((range, index, span, present))
        })
        .collect();
    let mut edges: SmallVec<[usize; 16]> = spans
        .iter()
        .flat_map(|(range, ..)| [range.start, range.end])
        .collect();
    edges.sort_unstable();
    edges.dedup();
    spans.sort_unstable_by_key(|(range, ..)| range.start);
    let spans_by_index = spans;
    let mut spans = spans_by_index.iter().peekable();
    let mut active: [BinaryHeap<(usize, usize, usize)>; N] =
        std::array::from_fn(|_| BinaryHeap::new());
    // Heap entries carry the original author order and the sorted span index.
    let mut sorted = 0;
    for pair in edges.windows(2) {
        let byte = pair[0];
        while let Some((range, index, _, present)) =
            spans.next_if(|(range, ..)| range.start <= byte)
        {
            for (heap, present) in active.iter_mut().zip(present) {
                if *present {
                    heap.push((*index, range.end, sorted));
                }
            }
            sorted += 1;
        }
        segment(
            byte..pair[1],
            active.each_mut().map(|heap| {
                while heap.peek().is_some_and(|&(_, end, _)| end <= byte) {
                    heap.pop();
                }
                heap.peek().map(|&(_, _, slot)| spans_by_index[slot].2)
            }),
        );
    }
}

/// A localized prompt slot. Its identity and dimensions belong to the layout;
/// its atlas region or keycap caption can change independently.
#[derive(Debug, Clone, PartialEq)]
pub struct RichToken {
    id: u64,
    size: [f32; 2],
    alt: SmolStr,
}

impl RichToken {
    /// Unicode object replacement character that occupies the inline box.
    pub const PLACEHOLDER: char = '\u{fffc}';
    /// Word joiner placed on both sides of the replacement character.
    pub const JOINER: char = '\u{2060}';
    const JOINED_SLOT: &str = "\u{2060}\u{fffc}\u{2060}";

    /// Creates a slot with positive finite dimensions in logical pixels and a nonblank
    /// accessible label. Labels cannot contain the reserved placeholder or joiner.
    pub fn new(id: u64, size: [f32; 2], alt: SmolStr) -> Option<Self> {
        (size
            .into_iter()
            .all(|extent| extent.is_finite() && extent > 0.0)
            && !alt.trim().is_empty()
            && !alt.contains([Self::PLACEHOLDER, Self::JOINER]))
        .then_some(Self { id, size, alt })
    }

    /// Borrows the localized text that represents the token in the semantic string.
    pub fn alt(&self) -> &str {
        &self.alt
    }

    /// Layout geometry for the replacement character at `index`.
    pub fn inline_box(&self, index: usize) -> InlineBox {
        InlineBox {
            id: self.id,
            index,
            width: self.size[0],
            height: self.size[1],
            baseline: None,
            vertical_align: Default::default(),
        }
    }

    /// Appends a prompt to both the layout and semantic strings in reading order.
    pub fn append(&self, rich: &mut RichText, semantic: &mut String) {
        let index = rich.text.len() + Self::JOINER.len_utf8();
        rich.text = smol_str::format_smolstr!("{}{slot}", rich.text, slot = Self::JOINED_SLOT);
        rich.inline_boxes.push(self.inline_box(index));
        semantic.push_str(self.alt());
    }
}

/// Controls horizontal mirroring of a prompt sprite in right-to-left paragraphs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum MirrorPolicy {
    /// Uses the atlas region as supplied.
    #[default]
    None,
    /// Flips the sprite for a right-to-left paragraph.
    Directional,
}

/// Optional progress sweep over a prompt, sampling a transparent ring from an atlas.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HoldAction {
    /// Atlas texture containing the transparent progress ring.
    pub texture: TextureId,
    /// Normalized subregion for the ring image.
    pub uv: UvRect,
    /// Color multiplied into the sampled ring.
    pub tint: Color,
    /// Completed fraction of the sweep, clamped to `0..=1` for paint.
    pub progress: f32,
}

/// Paint data for a slot, in its existing layout bounds.
#[derive(Debug, Clone, PartialEq)]
pub enum RichTokenVisual {
    /// Paints an atlas sprite inside the measured slot.
    Sprite {
        /// Texture containing the prompt image.
        texture: TextureId,
        /// Normalized subregion for the prompt image.
        uv: UvRect,
        /// Color multiplied into the prompt image.
        tint: Color,
        /// Whether the image is reflected for right-to-left text.
        mirror: MirrorPolicy,
        /// Optional progress sweep painted over the sprite.
        hold: Option<HoldAction>,
    },
    /// Paints a keycap with a text label in the slot.
    Keycap {
        /// Label shaped within the keycap bounds.
        caption: SmolStr,
        /// Background fill of the keycap.
        fill: Color,
        /// Foreground color of the label.
        ink: Color,
    },
}

/// Paint data associated with a rich-text inline slot by its retained ID.
#[derive(Debug, Clone, PartialEq)]
pub struct RichTokenPaint {
    /// ID matching the inline box in the source layout.
    pub slot: u64,
    /// Frame paint for the existing slot bounds.
    pub visual: RichTokenVisual,
}

/// A link projected from a styled text span, resolved to a logical source range.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RichSpan {
    /// Half-open UTF-8 source range of the link.
    pub range: Range<usize>,
    /// Link identifier from the authored span.
    pub link_id: SmolStr,
}

/// A hit on a rich-text link with geometry for the shaped fragment.
#[derive(Debug, Clone, PartialEq)]
pub struct RichSpanHit {
    /// Logical link identity and source range.
    pub span: RichSpan,
    /// Shaped cluster bounds in node-local logical pixels, suitable as a tooltip anchor.
    pub bounds: Rect,
}

impl RichSpanHit {
    /// Projects the hit rectangle into the surface's logical coordinates for overlay placement.
    pub fn surface_bounds(&self, tree: &UiTree, node: NodeId) -> Option<Rect> {
        let bounds = tree.bounds(node)?;
        tree.node_to_surface(node)?
            .bounds(self.bounds.translated([bounds.x, bounds.y]))
    }
}

impl UiTree {
    /// Replaces paint for one slot. The `RichText` instance and its measured geometry stay live.
    /// To change the slot's dimensions, replace the `RichText` instead.
    pub fn set_rich_token_visual(
        &mut self,
        id: NodeId,
        slot: u64,
        visual: RichTokenVisual,
    ) -> bool {
        if !matches!(self.kind(id), Some(NodeKind::RichText(rich))
            if rich.inline_boxes.iter().any(|inline| inline.id == slot))
        {
            return false;
        }
        let Some(entry) = self.text_styles.entry(id) else {
            return false;
        };
        let style = entry.or_default();
        let paints = style.inline_token_paints.as_deref().unwrap_or_default();
        if let Some(index) = paints.iter().position(|paint| paint.slot == slot) {
            if paints[index].visual == visual {
                return false;
            }
            if let Some(paints) = &mut style.inline_token_paints {
                Arc::make_mut(paints)[index].visual = visual;
            }
        } else {
            let mut paints = paints.to_vec();
            paints.push(RichTokenPaint { slot, visual });
            style.inline_token_paints = Some(paints.into());
        }
        self.mark_dirty(id, DirtyFlags::PAINT);
        true
    }
}
