//! Native Parley text layout and per-node caches for measurement and drawing.

use std::{fmt, hash::BuildHasher, sync::Arc};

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
    NodeId,
    layout::{AvailableSpace, DEFAULT_ROOT_FONT_SIZE, Direction, Length},
    value::{UiValue, update, update_str},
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
    /// Font size in logical pixels (`Px`) or relative to the viewport root font (`Rem`).
    pub font_size: Length,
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
        self.update_property(name, value).is_some()
    }

    pub(crate) fn update_property(&mut self, name: &str, value: &UiValue) -> Option<bool> {
        Some(match (name, value) {
            ("font-family", UiValue::Str(value)) => update_str(&mut self.font_family, value),
            ("locale", UiValue::Null) => update(&mut self.locale, None),
            ("locale", UiValue::Str(value)) => {
                if self.locale.as_deref() == Some(value.as_ref()) {
                    return Some(false);
                }
                self.locale = Some(SmolStr::from(Arc::clone(value)));
                true
            }
            ("wrap", UiValue::Bool(value)) => update(&mut self.wrap, *value),
            ("font-size", UiValue::Length(Length::Rem(size))) if size.is_finite() => {
                update(&mut self.font_size, Length::Rem(*size))
            }
            ("font-size", _) => update(&mut self.font_size, Length::Px(value.pixel_scalar()?)),
            ("font-weight", _) => update(
                &mut self.font_weight,
                FontWeight::new(value.pixel_scalar()?),
            ),
            ("text-align", _) => update(
                &mut self.alignment,
                match value.as_str()? {
                    "start" => Alignment::Start,
                    "end" => Alignment::End,
                    "left" => Alignment::Left,
                    "right" => Alignment::Right,
                    "center" => Alignment::Center,
                    "justify" => Alignment::Justify,
                    _ => return None,
                },
            ),
            ("text-direction", _) => update(
                &mut self.direction,
                match value.as_str()? {
                    "auto" => TextDirection::Auto,
                    "inherit" => TextDirection::Inherit,
                    "ltr" => TextDirection::Ltr,
                    "rtl" => TextDirection::Rtl,
                    _ => return None,
                },
            ),
            _ => return None,
        })
    }

    /// Resolves shaping inputs against the layout direction, root locale, and root font size.
    pub fn resolve<'a>(
        &'a self,
        direction: Direction,
        locale: Option<&'a SmolStr>,
        root_font_size: f32,
    ) -> ResolvedTextStyle<'a> {
        ResolvedTextStyle {
            font_family: &self.font_family,
            font_size: effective_font_size(match self.font_size {
                Length::Px(px) => px,
                Length::Rem(rem) => rem * root_font_size,
                _ => 0.0,
            }),
            font_weight: self.font_weight,
            wrap: self.wrap,
            alignment: self.alignment,
            direction: match (self.direction, direction) {
                (TextDirection::Inherit, Direction::Ltr) => TextDirection::Ltr,
                (TextDirection::Inherit, Direction::Rtl) => TextDirection::Rtl,
                (direction, _) => direction,
            },
            locale: self.locale.as_ref().or(locale),
        }
    }
}

impl Default for TextStyle {
    fn default() -> Self {
        Self {
            font_family: "sans-serif".into(),
            font_size: Length::Px(DEFAULT_ROOT_FONT_SIZE),
            font_weight: FontWeight::NORMAL,
            wrap: true,
            alignment: Alignment::Start,
            direction: TextDirection::Auto,
            locale: None,
        }
    }
}

/// Shaping inputs with borrowed strings, resolved direction, and logical pixel size.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ResolvedTextStyle<'a> {
    pub font_family: &'a SmolStr,
    pub font_size: f32,
    pub font_weight: FontWeight,
    pub wrap: bool,
    pub alignment: Alignment,
    pub direction: TextDirection,
    pub locale: Option<&'a SmolStr>,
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
struct WidthKey(Option<u32>);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TextKey {
    content_hash: u64,
    font_rev: u64,
    scale_bits: u32,
}

impl TextKey {
    fn new(text: &str, style: ResolvedTextStyle<'_>, scale: f32, font_rev: u64) -> Self {
        Self {
            content_hash: FxBuildHasher.hash_one((
                text,
                style.font_family,
                style.font_size.to_bits(),
                style.font_weight.value().to_bits(),
                style.wrap,
                style.alignment as u8,
                style.direction,
                style.locale,
            )),
            font_rev,
            scale_bits: scale.to_bits(),
        }
    }
}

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
    fn matches(&self, text: &str, style: ResolvedTextStyle<'_>, key: TextKey) -> bool {
        self.key == Some(key)
            && self.text == text
            && self.style.font_family == *style.font_family
            && self.style.font_size == Length::Px(style.font_size)
            && self.style.font_weight == style.font_weight
            && self.style.wrap == style.wrap
            && self.style.alignment == style.alignment
            && self.style.direction == style.direction
            && self.style.locale.as_ref() == style.locale
    }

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
    fn prepare(
        &mut self,
        entry: &mut CachedTextLayout,
        text: &str,
        style: ResolvedTextStyle<'_>,
        scale: f32,
    ) {
        let style = ResolvedTextStyle {
            font_size: effective_font_size(style.font_size),
            ..style
        };
        let key = TextKey::new(text, style, scale, self.font_db_rev);
        if entry.matches(text, style, key) {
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
            style.locale.and_then(|locale| locale.parse().ok()),
        ));
        builder.push_default(StyleProperty::FontFamily(FontFamily::from(
            style.font_family.as_str(),
        )));
        builder.push_default(StyleProperty::FontSize(style.font_size));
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
        entry.style = TextStyle {
            font_family: style.font_family.clone(),
            font_size: Length::Px(style.font_size),
            font_weight: style.font_weight,
            wrap: style.wrap,
            alignment: style.alignment,
            direction: style.direction,
            locale: style.locale.cloned(),
        };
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
        style: ResolvedTextStyle<'_>,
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
        style: ResolvedTextStyle<'_>,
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
        style: ResolvedTextStyle<'_>,
        max_width: Option<f32>,
        scale: f32,
    ) -> Option<&[PositionedGlyph]> {
        let entry = self.entries.get(&node)?;
        let style = ResolvedTextStyle {
            font_size: effective_font_size(style.font_size),
            ..style
        };
        let scale = effective_scale(scale);
        if !entry.matches(
            text,
            style,
            TextKey::new(text, style, scale, self.shaper.font_db_rev),
        ) {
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
