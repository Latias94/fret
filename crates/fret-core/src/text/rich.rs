use std::{ops::Range, sync::Arc};

use fret_render::{Color, Rect, TextureId, UvRect};
use smol_str::SmolStr;

use super::{InlineBox, RichText};
use crate::{DirtyFlags, NodeId, NodeKind, UiTree};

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
        let style = self.text_styles.entry(id).expect("live node").or_default();
        let paints = style.inline_token_paints.as_deref().unwrap_or_default();
        if let Some(index) = paints.iter().position(|paint| paint.slot == slot) {
            if paints[index].visual == visual {
                return false;
            }
            Arc::make_mut(
                style
                    .inline_token_paints
                    .as_mut()
                    .expect("paint slot exists"),
            )[index]
                .visual = visual;
        } else {
            let mut paints = paints.to_vec();
            paints.push(RichTokenPaint { slot, visual });
            style.inline_token_paints = Some(paints.into());
        }
        self.mark_dirty(id, DirtyFlags::PAINT);
        true
    }
}
