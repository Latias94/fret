//! Native Parley text layout and per-node caches for measurement and drawing.

use std::{borrow::Cow, fmt, hash::BuildHasher};

use fret_render::{GlyphKey, PositionedGlyph};
use parley::fontique::{Collection, Synthesis};
use parley::{
    BaseDirection, ContentWidths, FontContext, FontFamily, Layout, LayoutContext,
    PositionedLayoutItem, Run, StyleProperty, TextWrapMode,
};
use rustc_hash::{FxBuildHasher, FxHashMap};
use smallvec::SmallVec;
use smol_str::SmolStr;

pub use parley::fontique::Blob;
pub use parley::{Alignment, FontData, FontWeight, GenericFamily};

use crate::{
    NodeId, UiValue,
    layout::{AvailableSpace, Direction},
};

/// Paragraph direction used for shaping and logical alignment.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum TextDirection {
    #[default]
    Auto,
    Inherit,
    Ltr,
    Rtl,
}

/// Text properties that affect shaping or line layout.
#[derive(Debug, Clone, PartialEq)]
pub struct TextStyle {
    /// CSS font-family list, in fallback order.
    pub font_family: SmolStr,
    /// Font size in logical pixels.
    pub font_size: f32,
    pub font_weight: FontWeight,
    /// Enables soft wrapping. Explicit line breaks are always preserved.
    pub wrap: bool,
    pub alignment: Alignment,
    pub direction: TextDirection,
    pub locale: Option<SmolStr>,
}

impl TextStyle {
    /// Applies a shaping property from a retained binding.
    pub fn apply_property(&mut self, name: &str, value: &UiValue) -> bool {
        match (name, value) {
            ("font-family", UiValue::Str(value)) => self.font_family = SmolStr::new(value),
            ("locale", UiValue::Str(value)) => self.locale = Some(SmolStr::new(value)),
            ("wrap", UiValue::Bool(value)) => self.wrap = *value,
            ("font-size", value) if value.pixel_scalar().is_some() => {
                self.font_size = value.pixel_scalar().unwrap_or_default()
            }
            ("font-weight", value) if value.pixel_scalar().is_some() => {
                self.font_weight = FontWeight::new(value.pixel_scalar().unwrap_or_default())
            }
            ("text-align", _) => {
                self.alignment = match value.as_str().unwrap_or_default() {
                    "start" => Alignment::Start,
                    "end" => Alignment::End,
                    "left" => Alignment::Left,
                    "right" => Alignment::Right,
                    "center" => Alignment::Center,
                    "justify" => Alignment::Justify,
                    _ => return false,
                }
            }
            ("text-direction", _) => {
                self.direction = match value.as_str().unwrap_or_default() {
                    "auto" => TextDirection::Auto,
                    "inherit" => TextDirection::Inherit,
                    "ltr" => TextDirection::Ltr,
                    "rtl" => TextDirection::Rtl,
                    _ => return false,
                }
            }
            _ => return false,
        }
        true
    }
}

impl Default for TextStyle {
    fn default() -> Self {
        Self {
            font_family: "sans-serif".into(),
            font_size: 16.0,
            font_weight: FontWeight::NORMAL,
            wrap: true,
            alignment: Alignment::Start,
            direction: TextDirection::Auto,
            locale: None,
        }
    }
}

pub(crate) fn resolve_text_style<'a>(
    style: &'a TextStyle,
    direction: Direction,
    locale: Option<&SmolStr>,
) -> Cow<'a, TextStyle> {
    if style.direction != TextDirection::Inherit && (style.locale.is_some() || locale.is_none()) {
        return Cow::Borrowed(style);
    }
    let mut style = style.clone();
    if style.direction == TextDirection::Inherit {
        style.direction = match direction {
            Direction::Ltr => TextDirection::Ltr,
            Direction::Rtl => TextDirection::Rtl,
        };
    }
    if style.locale.is_none() {
        style.locale = locale.cloned();
    }
    Cow::Owned(style)
}

/// Font face and instance selected by Parley for a [`GlyphKey`].
#[derive(Debug, Clone)]
pub struct GlyphFont {
    pub face: FontData,
    /// OpenType normalized variation coordinates in signed F2DOT14 representation.
    pub normalized_coords: Vec<i16>,
    pub synthesis: Synthesis,
}

/// Interns Parley font instances into monotonic `font_id`s.
///
/// IDs are intentionally append-only across `font_collection_mut()` reloads so previously issued
/// `GlyphKey`s cannot silently alias a different font face inside downstream GPU glyph atlases.
#[derive(Debug, Default)]
struct GlyphFonts {
    by_face: FxHashMap<(u64, u32), SmallVec<[u32; 1]>>,
    instances: Vec<GlyphFont>,
}

impl GlyphFonts {
    fn intern(&mut self, run: &Run<'_, ()>) -> u32 {
        let face = run.font();
        let coords = run.normalized_coords().iter().map(|coord| coord.to_bits());
        let synthesis = run.synthesis();
        let ids = self
            .by_face
            .entry((face.data.id(), face.index))
            .or_default();
        if let Some(id) = ids.iter().copied().find(|&id| {
            let font = &self.instances[id as usize];
            font.synthesis == synthesis && font.normalized_coords.iter().copied().eq(coords.clone())
        }) {
            return id;
        }

        let id = self.instances.len() as u32;
        self.instances.push(GlyphFont {
            face: face.clone(),
            normalized_coords: coords.collect(),
            synthesis,
        });
        ids.push(id);
        id
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TextKey {
    text_hash: u64,
    style_hash: u64,
    font_db_rev: u64,
    scale_bits: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct WidthKey(Option<u32>);

#[derive(Debug, Default)]
struct CachedTextLayout {
    key: Option<TextKey>,
    text: String,
    style: TextStyle,
    layout: Layout<()>,
    content_widths: Option<ContentWidths>,
    min_content_size: Option<(f32, f32)>,
    max_content_size: Option<(f32, f32)>,
    line_width: Option<WidthKey>,
    glyph_width: Option<WidthKey>,
    glyphs: Vec<PositionedGlyph>,
}

impl CachedTextLayout {
    fn width_key(&self, physical_width: Option<f32>) -> WidthKey {
        if !self.style.wrap && self.style.alignment == Alignment::Start && !self.layout.is_rtl() {
            return WidthKey(None);
        }
        WidthKey(
            physical_width
                .filter(|width| width.is_finite())
                .map(|width| width.max(0.0).to_bits()),
        )
    }

    fn break_lines(&mut self, width: WidthKey) {
        if self.line_width != Some(width) {
            self.layout
                .set_alignment(self.style.alignment, Default::default());
            self.layout.break_all_lines(width.0.map(f32::from_bits));
            self.line_width = Some(width);
        }
    }

    fn content_widths(&mut self) -> ContentWidths {
        *self
            .content_widths
            .get_or_insert_with(|| self.layout.calculate_content_widths())
    }

    fn measure(&mut self, available_width: AvailableSpace, scale: f32) -> (f32, f32) {
        let (limit, intrinsic_width) = match available_width {
            AvailableSpace::Definite(width) => (Some(width * scale), None),
            AvailableSpace::MinContent => {
                if let Some(size) = self.min_content_size {
                    return size;
                }
                let width = self.content_widths().min;
                (Some(width), Some(width))
            }
            AvailableSpace::MaxContent => {
                if let Some(size) = self.max_content_size {
                    return size;
                }
                (None, Some(self.content_widths().max))
            }
        };
        self.break_lines(self.width_key(limit));
        let size = (
            intrinsic_width.unwrap_or(self.layout.width()) / scale,
            self.layout.height() / scale,
        );
        match available_width {
            AvailableSpace::MinContent => self.min_content_size = Some(size),
            AvailableSpace::MaxContent => self.max_content_size = Some(size),
            AvailableSpace::Definite(_) => {}
        }
        size
    }
}

#[derive(Default)]
struct TextShaper {
    fonts: FontContext,
    scratch: LayoutContext<()>,
    font_db_rev: u64,
}

impl TextShaper {
    fn prepare(&mut self, entry: &mut CachedTextLayout, text: &str, style: &TextStyle, scale: f32) {
        let font_size = effective_font_size(style.font_size);
        let key = TextKey {
            text_hash: FxBuildHasher.hash_one(text),
            style_hash: FxBuildHasher.hash_one((
                &style.font_family,
                font_size.to_bits(),
                style.font_weight.value().to_bits(),
                style.wrap,
                style.alignment as u8,
                style.direction,
                &style.locale,
            )),
            font_db_rev: self.font_db_rev,
            scale_bits: scale.to_bits(),
        };
        if entry.key == Some(key)
            && entry.text == text
            && entry.style.font_family == style.font_family
            && effective_font_size(entry.style.font_size).to_bits() == font_size.to_bits()
            && entry.style.font_weight == style.font_weight
            && entry.style.wrap == style.wrap
            && entry.style.alignment == style.alignment
            && entry.style.direction == style.direction
            && entry.style.locale == style.locale
        {
            return;
        }

        let mut builder = self
            .scratch
            .ranged_builder(&mut self.fonts, text, scale, true);
        builder.set_base_direction(match style.direction {
            TextDirection::Auto | TextDirection::Inherit => BaseDirection::Auto,
            TextDirection::Ltr => BaseDirection::Ltr,
            TextDirection::Rtl => BaseDirection::Rtl,
        });
        builder.push_default(StyleProperty::Locale(
            style
                .locale
                .as_deref()
                .and_then(|locale| locale.parse().ok()),
        ));
        builder.push_default(StyleProperty::FontFamily(FontFamily::from(
            style.font_family.as_str(),
        )));
        builder.push_default(StyleProperty::FontSize(font_size));
        builder.push_default(StyleProperty::FontWeight(style.font_weight));
        builder.push_default(StyleProperty::TextWrapMode(if style.wrap {
            TextWrapMode::Wrap
        } else {
            TextWrapMode::NoWrap
        }));
        builder.build_into(&mut entry.layout, text);

        entry.key = Some(key);
        entry.text.clear();
        entry.text.push_str(text);
        entry.style.clone_from(style);
        entry.style.font_size = font_size;
        entry.content_widths = None;
        entry.min_content_size = None;
        entry.max_content_size = None;
        entry.line_width = None;
        entry.glyph_width = None;
        entry.glyphs.clear();
    }
}

/// Per-tree text cache. Register application fonts before measuring or drawing text.
///
/// Measurements reuse the native layout. Positioned glyphs are materialized on demand
/// and kept at the drawing width even when later measurements probe other widths.
#[derive(Default)]
pub struct TextLayoutCache {
    shaper: TextShaper,
    entries: FxHashMap<NodeId, CachedTextLayout>,
    glyph_fonts: GlyphFonts,
}

impl fmt::Debug for TextLayoutCache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TextLayoutCache")
            .field("font_db_rev", &self.shaper.font_db_rev)
            .field("entries", &self.entries.len())
            .field("glyph_fonts", &self.glyph_fonts.instances.len())
            .finish()
    }
}

impl TextLayoutCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// Accesses the font database for registration and fallback configuration.
    /// Existing layouts are invalidated on their next use.
    pub fn font_collection_mut(&mut self) -> &mut Collection {
        self.shaper.font_db_rev = self.shaper.font_db_rev.wrapping_add(1);
        &mut self.shaper.fonts.collection
    }

    /// Monotonic revision bumped whenever [`Self::font_collection_mut`] is accessed.
    pub fn font_db_rev(&self) -> u64 {
        self.shaper.font_db_rev
    }

    /// Measures `(width, height)` in logical pixels for a Taffy probe.
    /// `scale` is the number of physical pixels per logical pixel.
    pub fn measure_intrinsic(
        &mut self,
        node: NodeId,
        text: &str,
        style: &TextStyle,
        available_width: AvailableSpace,
        scale: f32,
    ) -> (f32, f32) {
        let scale = effective_scale(scale);
        let entry = self.entries.entry(node).or_default();
        self.shaper.prepare(entry, text, style, scale);
        entry.measure(available_width, scale)
    }

    /// Returns the visual-order glyphs for a node at `max_width` in logical pixels.
    ///
    /// Each [`PositionedGlyph`]'s `(x, y)` is the **pen/baseline origin** in logical y-down pixels
    /// relative to the text node's top-left corner (matching `parley::GlyphRun::positioned_glyphs`).
    /// [`GlyphKey::size_px_q4`] uses quantized physical pixel sizes.
    pub fn shape_glyph_runs(
        &mut self,
        node: NodeId,
        text: &str,
        style: &TextStyle,
        max_width: Option<f32>,
        scale: f32,
    ) -> &[PositionedGlyph] {
        let scale = effective_scale(scale);
        let entry = self.entries.entry(node).or_default();
        self.shaper.prepare(entry, text, style, scale);
        let width = entry.width_key(max_width.map(|width| width * scale));
        if entry.glyph_width != Some(width) {
            entry.break_lines(width);
            entry.glyphs.clear();
            for item in entry.layout.lines().flat_map(|line| line.items()) {
                let PositionedLayoutItem::GlyphRun(glyph_run) = item else {
                    continue;
                };
                let run = glyph_run.run();
                let font_id = self.glyph_fonts.intern(run);
                let size_px_q4 = (run.font_size() * 16.0)
                    .round()
                    .clamp(0.0, f32::from(u16::MAX)) as u16;
                entry
                    .glyphs
                    .extend(glyph_run.positioned_glyphs().map(|glyph| PositionedGlyph {
                        key: GlyphKey {
                            font_id,
                            glyph_id: u16::try_from(glyph.id).unwrap_or(0),
                            size_px_q4,
                        },
                        x: glyph.x / scale,
                        y: glyph.y / scale,
                    }));
            }
            entry.glyph_width = Some(width);
        }
        &entry.glyphs
    }

    /// Returns cached glyphs only if they still match the current `text`, `style`, `max_width`,
    /// `scale`, and font database revision. Prefer [`Self::shape_glyph_runs`] when mutable access
    /// is available so fixed-size nodes refresh on demand.
    pub fn glyphs(
        &self,
        node: NodeId,
        text: &str,
        style: &TextStyle,
        max_width: Option<f32>,
        scale: f32,
    ) -> Option<&[PositionedGlyph]> {
        let entry = self.entries.get(&node)?;
        let scale = effective_scale(scale);
        let font_size = effective_font_size(style.font_size);
        let key = entry.key?;
        if key.font_db_rev != self.shaper.font_db_rev
            || key.scale_bits != scale.to_bits()
            || entry.text != text
            || entry.style.font_family != style.font_family
            || effective_font_size(entry.style.font_size).to_bits() != font_size.to_bits()
            || entry.style.font_weight != style.font_weight
            || entry.style.wrap != style.wrap
            || entry.style.alignment != style.alignment
            || entry.style.direction != style.direction
            || entry.style.locale != style.locale
        {
            return None;
        }
        let width = entry.width_key(max_width.map(|w| w * scale));
        (entry.glyph_width == Some(width)).then_some(entry.glyphs.as_slice())
    }

    /// Resolves a font id issued by this cache for glyph rasterization.
    pub fn font(&self, font_id: u32) -> Option<&GlyphFont> {
        self.glyph_fonts.instances.get(font_id as usize)
    }

    /// Releases the layout and glyph storage for a removed node.
    pub fn remove(&mut self, node: NodeId) {
        self.entries.remove(&node);
    }
}

fn effective_scale(scale: f32) -> f32 {
    if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    }
}

fn effective_font_size(size: f32) -> f32 {
    if size.is_finite() && size > 0.0 {
        size
    } else {
        0.0
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use font_test_data::{AHEM, NOTOSERIFHEBREW_AUTOHINT_METRICS};

    use super::*;
    use crate::layout::{Length, Size, ViewportMetrics, layout_tree};
    use crate::{NodeKind, NodeStyle, UiTree};

    fn register_ahem(cache: &mut TextLayoutCache) {
        let fonts = cache.font_collection_mut();
        let families = fonts.register_fonts(Blob::new(Arc::new(AHEM)), None);
        fonts.set_generic_families(
            GenericFamily::SansSerif,
            families.into_iter().map(|(id, _)| id),
        );
    }

    fn setup() -> (TextLayoutCache, NodeId, TextStyle) {
        let mut cache = TextLayoutCache::new();
        register_ahem(&mut cache);
        let node = UiTree::new().spawn(NodeKind::Text("".into()), NodeStyle::default());
        (cache, node, TextStyle::default())
    }

    #[test]
    fn rtl_nowrap_start_aligns_against_each_requested_width() {
        let (mut cache, node, mut style) = setup();
        style.wrap = false;
        style.direction = TextDirection::Rtl;
        style.locale = Some("ar-SA".into());
        let narrow = cache.shape_glyph_runs(node, "A", &style, Some(40.0), 1.0)[0];
        assert!(cache.glyphs(node, "A", &style, Some(80.0), 1.0).is_none());
        let wide = cache.shape_glyph_runs(node, "A", &style, Some(80.0), 1.0)[0];
        assert_eq!(wide.x - narrow.x, 40.0);
        assert_eq!(wide.key, narrow.key);
        style.locale = Some("he".into());
        assert!(cache.glyphs(node, "A", &style, Some(80.0), 1.0).is_none());
    }

    #[test]
    fn intrinsic_measurement_wraps_without_allocating_positioned_glyphs() {
        let text = "AA AA AA";
        let mut tree = UiTree::new();
        let node = tree.spawn(
            NodeKind::Text(text.into()),
            NodeStyle {
                width: Length::Px(40.0),
                ..Default::default()
            },
        );
        let mut cache = TextLayoutCache::new();
        register_ahem(&mut cache);
        let style = TextStyle::default();
        let min = cache.measure_intrinsic(node, text, &style, AvailableSpace::MinContent, 1.0);
        let max = cache.measure_intrinsic(node, text, &style, AvailableSpace::MaxContent, 1.0);
        assert_eq!(min.0, 32.0);
        assert_eq!(max.0, 128.0);
        assert!(min.1 > max.1 && max.1 > 0.0);

        layout_tree(
            &mut tree,
            ViewportMetrics::new((100.0, 100.0)),
            |id, kind, _, known, available| {
                let NodeKind::Text(text) = kind else {
                    return Size::ZERO;
                };
                let probe = known
                    .width
                    .map(AvailableSpace::Definite)
                    .unwrap_or(available.width);
                let (width, height) = cache.measure_intrinsic(id, text, &style, probe, 1.0);
                Size { width, height }
            },
        );
        let bounds = tree.bounds(node).unwrap();
        assert_eq!((bounds.width, bounds.height), (40.0, min.1));
        assert_eq!(cache.entries[&node].glyphs.capacity(), 0);
        assert!(cache.glyphs(node, text, &style, Some(40.0), 1.0).is_none());

        let glyphs = cache.shape_glyph_runs(node, text, &style, Some(40.0), 1.0);
        assert!(glyphs.iter().any(|glyph| glyph.y > glyphs[0].y));
    }

    #[test]
    fn same_text_and_width_reuse_glyphs_after_a_different_measurement() {
        let (mut cache, node, style) = setup();
        let text = "AA AA";
        let first = cache
            .shape_glyph_runs(node, text, &style, Some(40.0), 1.0)
            .to_vec();
        cache.measure_intrinsic(node, text, &style, AvailableSpace::MaxContent, 1.0);
        assert_eq!(cache.entries[&node].layout.len(), 1);
        assert_eq!(
            cache.shape_glyph_runs(node, text, &style, Some(40.0), 1.0),
            first
        );
        assert_eq!(cache.entries[&node].layout.len(), 1);
        assert_eq!(
            cache.glyphs(node, text, &style, Some(40.0), 1.0),
            Some(first.as_slice())
        );
    }

    #[test]
    fn nowrap_reuses_start_alignment_and_preserves_width_for_centering() {
        let (mut cache, node, mut style) = setup();
        style.wrap = false;
        let text = "AA AA\nAA";
        let start = cache
            .shape_glyph_runs(node, text, &style, Some(40.0), 1.0)
            .to_vec();
        assert_eq!(cache.entries[&node].layout.len(), 2);
        assert_eq!(
            cache.shape_glyph_runs(node, text, &style, Some(160.0), 1.0),
            start
        );
        assert_eq!(cache.entries[&node].glyph_width, Some(WidthKey(None)));

        style.alignment = Alignment::Center;
        let x = cache.shape_glyph_runs(node, text, &style, Some(100.0), 1.0)[0].x;
        let wider_x = cache.shape_glyph_runs(node, text, &style, Some(140.0), 1.0)[0].x;
        assert_eq!(wider_x - x, 20.0);
        assert_eq!(cache.entries[&node].layout.len(), 2);
    }

    #[test]
    fn text_style_scale_and_font_updates_invalidate_cached_glyphs() {
        let (mut cache, node, mut style) = setup();
        let old = cache.shape_glyph_runs(node, "A", &style, None, 1.0)[0];
        assert_eq!(old.key.size_px_q4, 16 * 16);
        assert!(cache.font(old.key.font_id).is_some());

        let glyphs = cache.shape_glyph_runs(node, "AA", &style, None, 1.0);
        assert_eq!(glyphs.len(), 2);
        let logical_x = glyphs[1].x;
        let glyphs = cache.shape_glyph_runs(node, "AA", &style, None, 2.0);
        assert_eq!(glyphs[0].key.size_px_q4, 32 * 16);
        assert_eq!(glyphs[1].x, logical_x);

        style.font_size = 20.0;
        assert_eq!(
            cache
                .measure_intrinsic(node, "AA", &style, AvailableSpace::MaxContent, 1.0)
                .0,
            40.0
        );
        assert!(cache.glyphs(node, "AA", &style, None, 1.0).is_none());
        let prior_font = cache.shape_glyph_runs(node, "AA", &style, None, 1.0)[0]
            .key
            .font_id;
        let rev_before = cache.font_db_rev();
        cache.font_collection_mut().clear();
        assert_ne!(cache.font_db_rev(), rev_before);
        register_ahem(&mut cache);
        assert!(cache.glyphs(node, "AA", &style, None, 1.0).is_none());
        let new_font = cache.shape_glyph_runs(node, "AA", &style, None, 1.0)[0]
            .key
            .font_id;
        assert_ne!(new_font, prior_font);
        cache.remove(node);
        assert!(cache.glyphs(node, "AA", &style, None, 1.0).is_none());
    }

    #[test]
    fn fixed_size_text_edit_never_returns_stale_glyphs() {
        let (mut cache, node, style) = setup();
        let shaped = cache
            .shape_glyph_runs(node, "HP: 100", &style, Some(120.0), 1.0)
            .to_vec();
        assert_eq!(
            cache.glyphs(node, "HP: 100", &style, Some(120.0), 1.0),
            Some(shaped.as_slice())
        );
        // Without running layout/measure again, a changed text string must not hit stale glyphs.
        assert!(
            cache
                .glyphs(node, "HP: 95", &style, Some(120.0), 1.0)
                .is_none()
        );
        let updated = cache.shape_glyph_runs(node, "HP: 95", &style, Some(120.0), 1.0);
        assert_eq!(updated.len(), 6);
    }

    #[test]
    fn mixed_direction_glyphs_use_the_selected_fallback_face_in_visual_order() {
        let (mut cache, node, mut style) = setup();
        let hebrew = Blob::new(Arc::new(NOTOSERIFHEBREW_AUTOHINT_METRICS));
        let hebrew_id = hebrew.id();
        let fonts = cache.font_collection_mut();
        fonts.register_fonts(hebrew, None);
        style.font_family = "sans-serif, 'Noto Serif Hebrew'".into();

        let bet = cache.shape_glyph_runs(node, "ב", &style, None, 1.0)[0].key;
        let dalet = cache.shape_glyph_runs(node, "ד", &style, None, 1.0)[0].key;
        let glyphs = cache.shape_glyph_runs(node, "A בד", &style, None, 1.0);
        assert_eq!(glyphs[glyphs.len() - 2].key, dalet);
        assert_eq!(glyphs[glyphs.len() - 1].key, bet);
        assert_ne!(glyphs[0].key.font_id, bet.font_id);
        assert_eq!(cache.font(bet.font_id).unwrap().face.data.id(), hebrew_id);
    }
}
