//! Native Parley text layout and per-node caches for measurement and drawing.

use std::{
    fmt,
    ops::Range,
    sync::{Arc, Mutex},
};

use fret_render::{Color, DrawCmd, DrawList, GlyphKey, PositionedGlyph, Rect};
use parley::fontique::{Collection, Synthesis};
use parley::style::BaselineShift;
use parley::{
    Affinity, BaseDirection, BoundingBox, ContentWidths, Cursor, FontContext, Layout,
    LayoutContext, PositionedLayoutItem, Run, Selection, StyleProperty, TextWrapMode,
};
use rustc_hash::FxHashMap;
use smallvec::SmallVec;
use smol_str::SmolStr;

pub use parley::fontique::Blob;
pub use parley::{
    Alignment, FontData, FontWeight, GenericFamily, InlineBox, InlineBoxKind, VerticalAlign,
};
use unicode_segmentation::UnicodeSegmentation;

use crate::{
    DirtyFlags, NodeId, NodeKind, UiTree,
    behaviors::Interaction,
    input::{ChangeSource, CommitPolicy, EditPhase, KeyCode, KeyStroke, NavDirection},
    layout::{AvailableSpace, DEFAULT_ROOT_FONT_SIZE, Direction, Length},
    semantics::SemanticsFlags,
    tree::{accessors, parse_enum, records},
    value::{UiValue, update, update_str},
};

records! {
    #[derive(Clone, PartialEq)]
    /// Styling over a UTF-8 byte range. Later spans override earlier ones per property.
    pub struct TextSpan {
        pub range: Range<usize>, pub color: Option<Color>, pub weight: Option<FontWeight>, pub size: Option<f32>, pub underline: bool,
    }
    #[derive(Clone, Default, PartialEq)]
    /// In-flow inline boxes occupy a U+FFFC at their UTF-8 byte index.
    pub struct RichText { pub text: SmolStr, pub spans: Vec<TextSpan>, pub inline_boxes: Vec<InlineBox> }
    #[derive(Clone, Copy, Default, PartialEq, Eq, Hash)]
    /// Paragraph direction used for shaping and logical alignment.
    pub enum TextDirection { #[default] Auto, Inherit, Ltr, Rtl, }
    #[derive(Clone, Copy, PartialEq, Eq)]
    /// Host input method purpose for the focused editor.
    pub enum ImePurpose { Normal, Password }
    #[derive(Clone, PartialEq)]
    /// Host IME state with a candidate area in surface-local logical pixels.
    pub struct ImeQuery {
        pub node: NodeId, pub purpose: ImePurpose, pub cursor_area: Rect,
        pub marked_range_utf16: Option<Range<usize>>,
    }
}

#[derive(Debug, Clone, Copy)]
pub enum TextContent<'a> {
    Plain(&'a str),
    Rich(&'a Arc<RichText>),
}
impl<'a> From<&'a str> for TextContent<'a> {
    fn from(text: &'a str) -> Self {
        Self::Plain(text)
    }
}

type Brush = Option<Color>;
type TextLayout = Layout<Brush>;
type GlyphRunPaint = (Range<usize>, Brush, Option<Rect>);

// Declare each field, its default, and any conversion between authored and cached styles.
macro_rules! text_styles {
    ($style:ident, $size:ident, $value:ident, $borrow:lifetime;
        $($(#[$doc:meta])* $field:ident: $ty:ty = $default:expr
            $(=> $borrowed:ty => $view:expr => $owned:expr)?
            $(; $name:literal => $read:expr)?,)+
    ) => {
        /// Text properties that affect shaping or line layout.
        #[derive(Debug, Clone, PartialEq)]
        pub struct TextStyle { $($(#[$doc])* pub $field: $ty,)+ }
        /// Shaping inputs with borrowed strings, resolved direction, and logical pixel size.
        #[derive(Debug, Clone, Copy, PartialEq)]
        pub struct ResolvedTextStyle<$borrow> {
            $(pub $field: text_styles!(@type $ty $(=> $borrowed)?),)+
        }

        static DEFAULT_TEXT_STYLE: TextStyle = TextStyle { $($field: $default,)+ };
        impl Default for TextStyle {
            fn default() -> Self { DEFAULT_TEXT_STYLE.clone() }
        }

        impl TextStyle {
            pub(crate) fn update_property(&mut self, name: &str, $value: &UiValue) -> Option<bool> {
                Some(match (name, $value) {
                    $( $(($name, _) => update(&mut self.$field, $read),)? )+
                    ("font-family", UiValue::Str(value)) => update_str(&mut self.font_family, value),
                    _ => return None,
                })
            }

            fn resolved(&self, $size: f32) -> ResolvedTextStyle<'_> {
                let $style = self;
                ResolvedTextStyle { $($field: text_styles!(@value $style.$field $(=> $view)?),)+ }
            }
        }

        impl ResolvedTextStyle<'_> {
            fn to_cached(self) -> TextStyle {
                let $style = self;
                TextStyle { $($field: text_styles!(@value $style.$field $(=> $owned)?),)+ }
            }
        }
    };
    (@type $ty:ty => $borrowed:ty) => { $borrowed };
    (@type $ty:ty) => { $ty };
    (@value $field:expr => $converted:expr) => { $converted };
    (@value $field:expr) => { $field };
}

text_styles! {
    style, size, value, 'a;
    /// CSS font-family list, in fallback order.
    font_family: SmolStr = SmolStr::new_inline("sans-serif")
        => &'a SmolStr => &style.font_family => style.font_family.clone(),
    /// Font size in logical pixels (`Px`) or relative to the viewport root font (`Rem`).
    font_size: Length = Length::Px(DEFAULT_ROOT_FONT_SIZE) => f32 => size => Length::Px(style.font_size);
        "font-size" => match value {
            UiValue::Length(Length::Rem(size)) if size.is_finite() => Length::Rem(*size),
            _ => Length::Px(value.pixel_scalar()?),
        },
    font_weight: FontWeight = FontWeight::NORMAL; "font-weight" => FontWeight::new(value.pixel_scalar()?),
    /// Enables soft wrapping. Explicit line breaks are always preserved.
    wrap: bool = true; "wrap" => match value { UiValue::Bool(wrap) => *wrap, _ => return None },
    alignment: Alignment = Alignment::Start; "text-align" =>
        parse_enum!(value, Alignment, "start" => Start, "end" => End, "left" => Left,
            "right" => Right, "center" => Center, "justify" => Justify),
    direction: TextDirection = TextDirection::Auto; "text-direction" =>
        parse_enum!(value, TextDirection, "ltr" => Ltr, "rtl" => Rtl, "auto" => Auto, "inherit" => Inherit),
    locale: Option<SmolStr> = None => Option<&'a SmolStr> => style.locale.as_ref() => style.locale.cloned();
        "locale" => match value {
            UiValue::Null => None,
            UiValue::Str(value) => Some(Arc::clone(value).into()),
            _ => return None,
        },
}

impl TextStyle {
    accessors! {
        /// Applies a shaping property from a retained binding.
        pub fn apply_property(&mut self, name: &str, value: &UiValue) -> bool =
            self.update_property(name, value).is_some();
        pub(crate) fn defaulted(style: Option<&Self>) -> &Self = style.unwrap_or(&DEFAULT_TEXT_STYLE);
    }

    /// Resolves shaping inputs against the layout direction, root locale, and root font size.
    pub fn resolve<'a>(
        &'a self,
        direction: Direction,
        locale: Option<&'a SmolStr>,
        root_font_size: f32,
    ) -> ResolvedTextStyle<'a> {
        let font_size = match self.font_size {
            Length::Px(px) => px,
            Length::Rem(rem) => rem * root_font_size,
            _ => 0.0,
        };
        let direction = match (self.direction, direction) {
            (TextDirection::Inherit, Direction::Ltr) => TextDirection::Ltr,
            (TextDirection::Inherit, Direction::Rtl) => TextDirection::Rtl,
            (direction, _) => direction,
        };
        ResolvedTextStyle {
            direction,
            locale: self.locale.as_ref().or(locale),
            ..self.resolved(positive_or(font_size, 0.0))
        }
    }
}

impl ResolvedTextStyle<'_> {
    fn normalized(mut self, scale: f32) -> (Self, f32) {
        self.font_size = positive_or(self.font_size, 0.0);
        (self, positive_or(scale, 1.0))
    }
}

// A missing width is unbounded. A missing cache key means no lines or glyphs were built.
type WidthKey = Option<u32>;

records! {
    #[derive(Clone)]
    /// Font face and instance selected by Parley for a [`GlyphKey`].
    pub struct GlyphFont {
        pub face: FontData,
        /// OpenType normalized variation coordinates in signed F2DOT14 representation.
        pub normalized_coords: Vec<i16>,
        pub synthesis: Synthesis,
    }
    #[derive(Default)]
    struct CachedTextLayout {
        font_rev: Option<u64>, text: String, style: TextStyle, layout: Arc<TextLayout>,
        rich: Option<Arc<RichText>>, runs: Vec<GlyphRunPaint>, inline: Vec<(u64, Rect)>,
        content_widths: Option<ContentWidths>,
        intrinsic_sizes: [Option<(f32, f32)>; 2], line_width: Option<WidthKey>,
        glyph_width: Option<WidthKey>, glyphs: Vec<PositionedGlyph>,
    }
}

impl CachedTextLayout {
    accessors! {
        fn matches(&self, text: &str, style: ResolvedTextStyle<'_>, scale: f32, font_rev: u64) -> bool =
            self.font_rev == Some(font_rev) && self.layout.scale() == scale
                && self.style.font_size == Length::Px(style.font_size)
                && self.style.resolved(style.font_size) == style && self.text == text;
        fn width_key(&self, width: Option<f32>, scale: f32) -> WidthKey = {
            let depends_on_width = self.style.wrap || self.style.alignment != Alignment::Start || self.layout.is_rtl();
            width.map(|width| width * scale).filter(|width| depends_on_width && width.is_finite())
                .map(|width| width.max(0.0).to_bits())
        };
    }

    fn break_lines(&mut self, width: WidthKey) {
        if self.line_width != Some(width) {
            Arc::make_mut(&mut self.layout).break_all_lines(width.map(f32::from_bits));
            self.line_width = Some(width);
        }
    }

    fn measure(&mut self, available_width: AvailableSpace) -> (f32, f32) {
        let scale = self.layout.scale();
        if let AvailableSpace::Definite(width) = available_width {
            self.break_lines(self.width_key(Some(width), scale));
            return (self.layout.width() / scale, self.layout.height() / scale);
        }
        let min_content = available_width == AvailableSpace::MinContent;
        let index = usize::from(!min_content);
        if let Some(size) = self.intrinsic_sizes[index] {
            return size;
        }
        let widths = self
            .content_widths
            .get_or_insert_with(|| self.layout.calculate_content_widths());
        let width = if min_content { widths.min } else { widths.max };
        self.break_lines(self.width_key(min_content.then_some(width), 1.0));
        let size = (width / scale, self.layout.height() / scale);
        self.intrinsic_sizes[index] = Some(size);
        size
    }
}

#[derive(Default)]
struct TextShaper {
    fonts: FontContext,
    scratch: LayoutContext<Brush>,
    font_db_rev: u64,
    by_face: FxHashMap<(u64, u32), SmallVec<[u32; 1]>>,
    // Retain font instances for draw lists extracted before a font reload.
    instances: Vec<GlyphFont>,
}

impl TextShaper {
    fn intern(&mut self, run: &Run<'_, Brush>) -> u32 {
        let face = run.font();
        let coords = run.normalized_coords().iter().map(|coord| coord.to_bits());
        let synthesis = run.synthesis();
        let face_key = (face.data.id(), face.index);
        let ids = self.by_face.entry(face_key).or_default();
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

    fn prepare(
        &mut self,
        entry: &mut CachedTextLayout,
        content: TextContent<'_>,
        style: ResolvedTextStyle<'_>,
        scale: f32,
    ) {
        let (style, scale) = style.normalized(scale);
        let (text, rich) = match content {
            TextContent::Plain(text) => (text, None),
            TextContent::Rich(rich) => (rich.text.as_str(), Some(rich)),
        };
        let same_rich = match (entry.rich.as_ref(), rich) {
            (None, None) => true,
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            _ => false,
        };
        if same_rich && entry.matches(text, style, scale, self.font_db_rev) {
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
        let locale = style.locale.and_then(|locale| locale.parse().ok());
        builder.push_default(StyleProperty::Locale(locale));
        builder.push_default(StyleProperty::FontFamily(style.font_family.as_str().into()));
        builder.push_default(StyleProperty::FontSize(style.font_size));
        builder.push_default(style.font_weight);
        builder.push_default(match style.wrap {
            true => TextWrapMode::Wrap,
            false => TextWrapMode::NoWrap,
        });
        if let Some(rich) = rich {
            for span in &rich.spans {
                if text.get(span.range.clone()).is_none_or(str::is_empty) {
                    continue;
                }
                if let Some(color) = span.color {
                    builder.push(StyleProperty::Brush(Some(color)), span.range.clone());
                }
                if let Some(size) = span.size.filter(|v| v.is_finite() && *v > 0.0) {
                    builder.push(StyleProperty::FontSize(size), span.range.clone());
                }
                if let Some(weight) = span.weight {
                    builder.push(weight, span.range.clone());
                }
                if span.underline {
                    builder.push(StyleProperty::Underline(true), span.range.clone());
                }
            }
            let mut inserted = SmallVec::<[usize; 4]>::new();
            for slot in &rich.inline_boxes {
                let valid = text
                    .get(slot.index..)
                    .is_some_and(|s| s.starts_with('\u{fffc}'))
                    && [slot.width, slot.height]
                        .into_iter()
                        .all(|v| v.is_finite() && v >= 0.0)
                    && slot.baseline.is_none_or(f32::is_finite);
                if valid && !inserted.contains(&slot.index) {
                    inserted.push(slot.index);
                    let mut slot = slot.clone();
                    slot.kind = InlineBoxKind::InFlow;
                    slot.width *= scale;
                    slot.height *= scale;
                    slot.baseline = slot.baseline.map(|v| v * scale);
                    if let BaselineShift::Length(shift) = &mut slot.vertical_align.shift {
                        *shift *= scale;
                    }
                    builder.push_inline_box(slot);
                }
            }
        }
        let layout = Arc::make_mut(&mut entry.layout);
        builder.build_into(layout, text);
        layout.set_alignment(style.alignment, Default::default());

        entry.font_rev = Some(self.font_db_rev);
        entry.rich = rich.cloned();
        text.clone_into(&mut entry.text);
        entry.style = style.to_cached();
        entry.content_widths = None;
        entry.intrinsic_sizes = [None; 2];
        entry.line_width = None;
        entry.glyph_width = None;
    }
}

/// Per-tree text cache. Register application fonts before measuring or drawing text.
///
/// Measurements reuse the native layout. Positioned glyphs are materialized on demand
/// and kept at the drawing width even when later measurements probe other widths.
pub struct TextLayoutCache {
    shaper: TextShaper,
    entries: FxHashMap<NodeId, CachedTextLayout>,
    font_namespace: u64,
}

impl Default for TextLayoutCache {
    fn default() -> Self {
        Self {
            shaper: TextShaper::default(),
            entries: FxHashMap::default(),
            font_namespace: fret_render::next_font_namespace(),
        }
    }
}

impl fmt::Debug for TextLayoutCache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TextLayoutCache")
            .field("font_namespace", &self.font_namespace)
            .field("font_db_rev", &self.shaper.font_db_rev)
            .field("entries", &self.entries.len())
            .field("glyph_fonts", &self.shaper.instances.len())
            .finish()
    }
}

impl TextLayoutCache {
    accessors! {
        /// Shaped line ranges and bounds relative to the layout box, after extraction.
        pub fn semantic_lines(&self, tree: &UiTree, id: NodeId) -> impl Iterator<Item = (Range<usize>, Rect)> = self.entries.get(&id).into_iter().flat_map(move |entry| {
            let (content, _) = tree.text_layout_inputs(id);
            let outer = tree.bounds[id];
            let origin = content.translated([-outer.x, -outer.y]);
            entry.layout.lines().map(move |line| {
                let m = line.metrics();
                let [x0, y0, x1, y1] = [m.inline_min_coord, m.block_min_coord, m.inline_max_coord, m.block_max_coord].map(f64::from);
                let bounds = logical_rect(&entry.layout, origin, BoundingBox::new(x0, y0, x1, y1));
                (line.text_range(), bounds)
            })
        });
        pub fn new() -> Self = Self::default();
        /// Process-unique namespace for the local font IDs issued by this cache.
        pub fn font_namespace(&self) -> u64 = self.font_namespace;
        /// Monotonic revision bumped whenever [`Self::font_collection_mut`] is accessed.
        pub fn font_db_rev(&self) -> u64 = self.shaper.font_db_rev;
        /// Resolves a font id issued by this cache for glyph rasterization.
        pub fn font(&self, font_id: u32) -> Option<&GlyphFont> = self.shaper.instances.get(font_id as usize);
        /// Releases the layout and glyph storage for a removed node.
        pub fn remove(&mut self, node: NodeId) -> () = { self.entries.remove(&node); };
        /// Accesses the font database for registration and fallback configuration.
        /// Existing layouts are invalidated on their next use.
        pub fn font_collection_mut(&mut self) -> &mut Collection = {
            self.shaper.font_db_rev = self.shaper.font_db_rev.checked_add(1).expect("font revisions exhausted");
            &mut self.shaper.fonts.collection
        };
        /// Returns glyphs matching the current text, style, width, scale, and font revision.
        /// [`Self::shape_glyph_runs`] refreshes stale glyphs on demand.
        pub fn glyphs(
            &self, node: NodeId, text: &str, style: ResolvedTextStyle<'_>, max_width: Option<f32>, scale: f32,
        ) -> Option<&[PositionedGlyph]> = {
            let entry = self.entries.get(&node)?;
            let width = entry.width_key(max_width, entry.layout.scale());
            let (style, scale) = style.normalized(scale);
            (entry.glyph_width == Some(width) && entry.rich.is_none()
                && entry.matches(text, style, scale, self.shaper.font_db_rev)).then_some(&entry.glyphs)
        };
        /// Returns the visual-order glyphs for a node at `max_width` in logical pixels.
        ///
        /// Each [`PositionedGlyph`]'s `(x, y)` is the **pen/baseline origin** in logical y-down pixels
        /// relative to the text node's top-left corner (matching `parley::GlyphRun::positioned_glyphs`).
        /// [`GlyphKey::size_px_q4`] uses quantized physical pixel sizes.
        pub fn shape_glyph_runs(
            &mut self, node: NodeId, text: &str, style: ResolvedTextStyle<'_>,
            max_width: Option<f32>, scale: f32,
        ) -> &[PositionedGlyph] = &self.shape(node, text.into(), style, max_width, scale).glyphs;
        /// Inline boxes in text-local logical pixels, from the last extraction.
        pub fn inline_boxes(&self, node: NodeId) -> impl Iterator<Item = (u64, Rect)> + '_ =
            self.entries.get(&node).into_iter().flat_map(|entry| entry.inline.iter().copied());
        pub(crate) fn may_paint(&self, tree: &UiTree, id: NodeId, offset: [f32; 2], clip: Rect, scale: f32) -> bool = {
            let NodeKind::Text(value) = &tree.kinds[id] else { return true; };
            let (bounds, style) = tree.text_layout_inputs(id);
            let y = bounds.y + offset[1];
            let margin = 2.0 * style.font_size.max(DEFAULT_ROOT_FONT_SIZE);
            if y - margin >= clip.y + clip.height { return false; }
            // Above the clip, multiline text may extend below its allocated box.
            let (style, scale) = style.normalized(scale);
            self.entries.get(&id).filter(|entry| {
                entry.matches(value, style, scale, self.font_db_rev())
                    && entry.line_width == Some(entry.width_key(Some(bounds.width), scale))
            }).is_none_or(|entry| y + entry.layout.height() / scale + margin > clip.y)
        };
        pub(crate) fn refresh_clipped_editor(&mut self, tree: &UiTree, root: NodeId, scale: f32) -> () = {
            if let Some(id) = tree.focused() && let Some(edit) = tree.selection_edit(id)
                && tree.can_interact_in(root, id, Interaction::Read)
                && let Some(content) = tree.kinds[id].text_content()
            {
                let (bounds, style) = tree.text_layout_inputs(id);
                edit.set_geometry(self.shape(id, content, style, Some(bounds.width), scale), bounds);
            }
        };
    }

    /// Measures a Taffy probe in logical pixels at `scale` physical pixels per logical pixel.
    pub fn measure_intrinsic<'a>(
        &mut self,
        node: NodeId,
        content: impl Into<TextContent<'a>>,
        style: ResolvedTextStyle<'_>,
        available_width: AvailableSpace,
        scale: f32,
    ) -> (f32, f32) {
        let entry = self.entries.entry(node).or_default();
        self.shaper.prepare(entry, content.into(), style, scale);
        entry.measure(available_width)
    }

    fn shape(
        &mut self,
        node: NodeId,
        content: TextContent<'_>,
        style: ResolvedTextStyle<'_>,
        max_width: Option<f32>,
        scale: f32,
    ) -> &mut CachedTextLayout {
        let entry = self.entries.entry(node).or_default();
        self.shaper.prepare(entry, content, style, scale);
        let scale = entry.layout.scale();
        let width = entry.width_key(max_width, scale);
        entry.break_lines(width);
        if entry.glyph_width == Some(width) {
            return entry;
        }
        entry.glyphs.clear();
        entry.runs.clear();
        entry.inline.clear();
        for item in entry.layout.lines().flat_map(|line| line.items()) {
            let glyph_run = match item {
                PositionedLayoutItem::GlyphRun(run) => run,
                PositionedLayoutItem::InlineBox(slot) => {
                    let [x, y, width, height] =
                        [slot.x, slot.y, slot.width, slot.height].map(|v| v / scale);
                    entry.inline.push((slot.id, Rect::new(x, y, width, height)));
                    continue;
                }
            };
            let run = glyph_run.run();
            let font_id = self.shaper.intern(run);
            let size_px_q4 = (run.font_size() * 16.0).round() as u16;
            let start = entry.glyphs.len();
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
            if entry.rich.is_some() {
                let styled = glyph_run.style();
                let underline = styled.underline.as_ref().map(|line| {
                    let x = glyph_run.offset() / scale;
                    let y = (glyph_run.baseline() - line.offset.unwrap_or(-scale)) / scale;
                    Rect::new(
                        x,
                        y,
                        glyph_run.advance() / scale,
                        line.size.unwrap_or(scale) / scale,
                    )
                });
                entry
                    .runs
                    .push((start..entry.glyphs.len(), styled.brush, underline));
            }
        }
        entry.glyph_width = Some(width);
        entry
    }

    pub(crate) fn paint(
        &mut self,
        tree: &UiTree,
        id: NodeId,
        content: TextContent<'_>,
        scale: f32,
        opacity: f32,
        out: &mut DrawList,
    ) {
        let (bounds, style) = tree.text_layout_inputs(id);
        let entry = self.shape(id, content, style, Some(bounds.width), scale);
        let color = tree.styles[id].text_color.modulate_alpha(opacity);
        let origin = (bounds.x, bounds.y);
        if let Some(edit) = tree.text_edit(id) {
            let show_selection = edit.is_editing()
                || tree.focused() == Some(id)
                    && tree.selection_edit(id).is_some()
                    && tree.can_interact_in(tree.interaction_root(id), id, Interaction::Read);
            edit.paint(entry, bounds, color, show_selection, out);
        }
        if entry.runs.is_empty() && !entry.glyphs.is_empty() && color.a > 0.0 {
            out.push_glyph_run_at(&entry.glyphs, color, origin);
        }
        for (range, brush, underline) in &entry.runs {
            let color = brush.map_or(color, |brush| brush.modulate_alpha(opacity));
            if color.a <= 0.0 {
                continue;
            }
            out.push_glyph_run_at(&entry.glyphs[range.clone()], color, origin);
            if let Some(mut line) = *underline {
                line.x += bounds.x;
                line.y += bounds.y;
                paint_mark(out, line, color);
            }
        }
    }
}

records! {
    #[derive()]
    struct Composition { marked: Range<usize>, replaced: String, selection: [usize; 2] }
    #[derive(Default)]
    /// Sparse editor state. Offsets in the draft are UTF-8 byte indices.
    pub struct TextEditState {
        enabled: bool, draft: SmolStr, original: Option<SmolStr>, selection: [usize; 2],
        composition: Option<Composition>, published: bool, geometry: Mutex<Option<(Arc<TextLayout>, Rect, f32)>>,
    }
}
impl TextEditState {
    accessors! {
        pub(crate) fn sync(&mut self, text: SmolStr) -> () = {
            self.selection = [text.len(); 2];
            self.draft = text;
            *self.geometry.get_mut().expect("text geometry") = None;
        };
        pub fn draft(&self) -> &str = self.draft.as_str();
        pub fn is_editing(&self) -> bool = self.original.is_some();
        pub fn caret(&self) -> usize = self.selection[1];
        pub fn caret_utf16(&self) -> usize = self.utf16_offset(self.caret());
        pub fn selection(&self) -> Range<usize> = self.selection[0].min(self.caret())..self.selection[0].max(self.caret());
        pub(crate) fn composing(&self) -> bool = self.composition.is_some();
        fn marked_range(&self) -> Option<Range<usize>> = Some(self.composition.as_ref()?.marked.clone());
        fn utf16_byte_range(&self, range: Range<usize>) -> Option<Range<usize>> = byte_range(&self.draft, range);
        fn utf16_offset(&self, byte: usize) -> usize = self.draft[..byte].encode_utf16().count();
        fn to_utf16(&self, range: Range<usize>) -> Range<usize> = self.utf16_offset(range.start)..self.utf16_offset(range.end);
        fn geometry<T>(&self, f: impl FnOnce(&TextLayout, Rect, f32) -> T) -> Option<T> = {
            let geometry = self.geometry.lock().ok()?;
            let (layout, bounds, font_size) = geometry.as_ref()?;
            Some(f(layout, *bounds, *font_size))
        };
        fn range_bounds(&self, range: Range<usize>) -> Option<Rect> = self.geometry(|layout, bounds, font_size| {
            let selection = selection_at(layout, [range.start, range.end]);
            let mut rect = None;
            selection.geometry_with(layout, |r, _| {
                rect = Some(rect.map_or(r, |prev: BoundingBox| prev.union(r)));
            });
            rect.map_or_else(|| caret_rect(layout, bounds, selection, font_size), |r| logical_rect(layout, bounds, r))
        });
    }
    fn replace(&mut self, range: Range<usize>, text: &str) {
        let end = range.start + text.len();
        let mut draft = self.draft.to_string();
        draft.replace_range(range, text);
        self.sync(draft.into());
        self.selection = [end; 2];
    }
    fn clear_mark(&mut self) -> bool {
        let Some(mark) = self.composition.take() else {
            return false;
        };
        self.replace(mark.marked, &mark.replaced);
        self.selection = mark.selection;
        true
    }
    fn set_geometry(&self, text: &CachedTextLayout, bounds: Rect) -> f32 {
        let Length::Px(font_size) = text.style.font_size else {
            unreachable!("cached font size is resolved")
        };
        *self.geometry.lock().expect("text geometry") =
            Some((text.layout.clone(), bounds, font_size));
        font_size
    }
    fn paint(
        &self,
        text: &CachedTextLayout,
        bounds: Rect,
        color: Color,
        show_selection: bool,
        out: &mut DrawList,
    ) {
        let font_size = self.set_geometry(text, bounds);
        if !show_selection || color.a <= 0.0 {
            return;
        }
        let layout = &text.layout;
        let rect = |box_| logical_rect(layout, bounds, box_);
        let selection = selection_at(layout, self.selection);
        selection.geometry_with(layout, |r, _| {
            paint_mark(out, rect(r), color.modulate_alpha(0.25))
        });
        if let Some(mark) = &self.composition {
            selection_at(layout, [mark.marked.start, mark.marked.end]).geometry_with(
                layout,
                |r, _| {
                    let mut r = rect(r);
                    r.y += r.height - 1.0;
                    r.height = 1.0;
                    paint_mark(out, r, color);
                },
            );
        }
        if selection.is_collapsed() {
            paint_mark(out, caret_rect(layout, bounds, selection, font_size), color);
        }
    }
}

impl UiTree {
    accessors! {
        /// Enables editing on focus for a plain-text node.
        pub fn set_text_input(&mut self, id: NodeId, enabled: bool) -> () = {
            if self.is_text_input(id) == enabled { return; }
            if enabled {
                let Some(edit) = self.text_state_mut(id) else { return; };
                edit.enabled = true;
                if self.focused() == Some(id) { self.focus_text(self.interaction_root(id), id); }
            } else {
                self.set_text_editing(id, false);
                self.text_edits.remove(id);
            }
            self.mark_semantics(id);
        };
        fn text_state_mut(&mut self, id: NodeId) -> Option<&mut TextEditState> = {
            let NodeKind::Text(text) = self.kinds.get(id)? else { return None; };
            Some(self.text_edits.entry(id)?.or_insert_with(|| TextEditState {
                draft: text.clone(), selection: [text.len(); 2], ..Default::default()
            }))
        };
        pub fn cancel_text_editing(&mut self, id: NodeId) -> bool = self.finish_text(id, None, ChangeSource::Programmatic);
        pub(crate) fn is_text_input(&self, id: NodeId) -> bool = self.text_edit(id).is_some_and(|edit| edit.enabled);
        pub(crate) fn focus_text(&mut self, root: NodeId, id: NodeId) -> bool = self.is_text_input(id) && self.begin_text(root, id);
    }
    pub fn set_text_editing(&mut self, id: NodeId, editing: bool) {
        if !editing {
            let source = self.active_input_device().source();
            self.finish_text(id, Some(CommitPolicy::Blur), source);
        } else {
            self.begin_text(self.interaction_root(id), id);
        }
    }
    pub(crate) fn finish_text(
        &mut self,
        id: NodeId,
        commit: Option<CommitPolicy>,
        source: ChangeSource,
    ) -> bool {
        let binding = self.write_binding(id, "value");
        let discard = commit.is_none()
            || commit == Some(CommitPolicy::Blur)
                && binding.is_some_and(|b| b.commit == CommitPolicy::Enter);
        let Some(edit) = self.text_edits.get_mut(id) else {
            return false;
        };
        let Some(original) = edit.original.take() else {
            return false;
        };
        edit.clear_mark();
        let changed = edit.draft != original;
        if discard {
            edit.sync(original);
        }
        let (enabled, published) = (edit.enabled, std::mem::take(&mut edit.published));
        self.sync_text_draft(id);
        if let Some(binding) = binding.filter(|b| published || changed && commit == Some(b.commit))
        {
            let phase = if discard {
                EditPhase::Cancel
            } else {
                EditPhase::Commit
            };
            let draft = self.text_edits[id].draft.clone();
            self.text_action(id, binding, phase, source, draft);
        }
        if !enabled {
            self.text_edits.remove(id);
        }
        self.finished_editing.insert(id);
        self.reset_key_chord();
        true
    }
    accessors! {
        fn begin_text(&mut self, root: NodeId, id: NodeId) -> bool = {
            if !self.can_interact_in(root, id, Interaction::Edit) { return false; }
            let Some(edit) = self.text_state_mut(id) else { return false; };
            if !edit.is_editing() {
                edit.original = Some(edit.draft.clone());
                self.mark_dirty(id, DirtyFlags::PAINT | DirtyFlags::A11Y);
            }
            true
        };
        fn text_action(&mut self, id: NodeId, binding: crate::WriteBinding, phase: EditPhase, source: ChangeSource, text: SmolStr) -> () =
            self.emit_action(binding.action(id, UiValue::Str(text.into()), phase, source));
        fn publish_text_draft(&mut self, id: NodeId, binding: crate::WriteBinding, source: ChangeSource) -> () = {
            use CommitPolicy::{Change, Session};
            let edit = &mut self.text_edits[id];
            let draft = edit.draft.clone();
            match binding.commit {
                Change => { edit.original = Some(draft.clone()); self.text_action(id, binding, EditPhase::Commit, source, draft); }
                Session => {
                    if !std::mem::replace(&mut edit.published, true) && let Some(base) = edit.original.clone() {
                        self.text_action(id, binding, EditPhase::Begin, source, base);
                    }
                    self.text_action(id, binding, EditPhase::Live, source, draft);
                }
                _ => {}
            }
        };
    }
    fn sync_text_draft(&mut self, id: NodeId) {
        let text = self.text_edits[id].draft.clone();
        let changed = update(&mut self.kinds[id], NodeKind::Text(text));
        let mut dirty = DirtyFlags::PAINT | DirtyFlags::A11Y;
        dirty.set(DirtyFlags::LAYOUT, changed);
        self.mark_dirty(id, dirty);
    }
    /// Sets or clears the composition. The cursor range is UTF-16 relative to `text`.
    pub(crate) fn preedit_text(
        &mut self,
        id: NodeId,
        text: &str,
        selected: Option<Range<usize>>,
    ) -> bool {
        if !self.can_interact_in(self.interaction_root(id), id, Interaction::Edit) {
            return false;
        }
        let Some(edit) = self.text_edits.get_mut(id).filter(|edit| edit.is_editing()) else {
            return false;
        };
        if text.is_empty() {
            if !edit.clear_mark() {
                return false;
            }
        } else {
            let mut mark = edit.composition.take().unwrap_or_else(|| {
                let marked = edit.selection();
                let replaced = edit.draft[marked.clone()].to_owned();
                Composition {
                    marked,
                    replaced,
                    selection: edit.selection,
                }
            });
            let start = mark.marked.start;
            edit.replace(mark.marked, text);
            mark.marked = start..start + text.len();
            if let Some(range) = selected.and_then(|range| byte_range(text, range)) {
                edit.selection = [start + range.start, start + range.end];
            }
            edit.composition = Some(mark);
        }
        self.sync_text_draft(id);
        true
    }
    accessors! {
        fn active_text_edit(&self, id: NodeId) -> Option<&TextEditState> = self.text_edit(id).filter(|edit| edit.is_editing());
        pub(crate) fn selection_edit(&self, id: NodeId) -> Option<&TextEditState> = self.text_edit(id).filter(|edit|
            edit.is_editing() || edit.enabled && self.semantic_flags(id).contains(SemanticsFlags::READ_ONLY));
        fn secret_text(&self, id: NodeId) -> bool = self.semantic_flags(id).contains(SemanticsFlags::SECRET);
        fn replace_draft(&mut self, root: NodeId, id: NodeId, range: Range<usize>, text: &str, source: ChangeSource) -> bool = {
            if !self.can_interact_in(root, id, Interaction::Edit) { return false; }
            let edit = &mut self.text_edits[id];
            let base = edit.composition.take();
            let previous = base.as_ref().map_or(&edit.draft[range.clone()], |mark| &mark.replaced);
            let changed = previous != text;
            edit.replace(range, text);
            self.sync_text_draft(id);
            if changed && let Some(binding) = self.write_binding(id, "value") {
                self.publish_text_draft(id, binding, source);
            }
            true
        };
        pub(crate) fn commit_text(&mut self, id: NodeId, text: &str, source: ChangeSource) -> bool =
            self.active_text_edit(id).map(|edit| edit.marked_range().unwrap_or_else(|| edit.selection()))
                .is_some_and(|range| self.replace_draft(self.interaction_root(id), id, range, text, source));
        /// Returns IME state for the focused editor. Geometry uses the latest text extraction.
        pub fn ime_query(&self, root: NodeId) -> Option<ImeQuery> = {
            let node = self.focused()?;
            if !self.can_interact_in(root, node, Interaction::Edit) { return None; }
            let edit = self.active_text_edit(node)?;
            let marked = edit.marked_range();
            let caret = edit.caret();
            let (content, style) = self.text_layout_inputs(node);
            let world = self.node_to_surface(node)?;
            let candidate = edit.range_bounds(marked.clone().unwrap_or(caret..caret))
                .unwrap_or_else(|| first_line_caret(content, style.font_size));
            let mut cursor_area = clip_cursor_area(world.bounds(candidate), world.bounds(content));
            let transformed = self.has_visual_transforms();
            for parent in self.ancestors(node).skip(1).filter(|&id| self.styles[id].clips_children()) {
                let clip = if transformed { self.visual_bounds(parent)? } else { self.bounds[parent] };
                cursor_area = clip_cursor_area(cursor_area, clip);
            }
            let purpose = if self.secret_text(node) { ImePurpose::Password } else { ImePurpose::Normal };
            Some(ImeQuery { node, purpose, cursor_area, marked_range_utf16: marked.map(|range| edit.to_utf16(range)) })
        };
        fn clipboard_selection(&self, root: NodeId) -> Option<(NodeId, Range<usize>, &str)> = {
            let id = self.focused()?;
            if !self.can_interact_in(root, id, Interaction::Read) { return None; }
            let edit = self.selection_edit(id).filter(|edit| !edit.composing())?;
            let range = edit.selection();
            if range.is_empty() || self.secret_text(id) { return None; }
            Some((id, range.clone(), edit.draft.get(range)?))
        };
        /// Borrows selected text without exporting secrets or active preedit.
        pub fn copy_selection(&self, root: NodeId) -> Option<&str> = self.clipboard_selection(root).map(|(_, _, text)| text);
        /// Cuts the selection through the binding commit path when copying is allowed.
        pub fn cut_selection(&mut self, root: NodeId, source: ChangeSource) -> Option<String> = {
            let (id, range, text) = self.clipboard_selection(root)?;
            let text = text.to_owned();
            self.replace_draft(root, id, range, "", source).then_some(text)
        };
        /// Replaces the focused selection, including in password editors, outside preedit.
        pub fn paste_text(&mut self, root: NodeId, text: &str, source: ChangeSource) -> bool = {
            let Some(id) = self.focused() else { return false; };
            let Some(range) = self.active_text_edit(id).filter(|edit| !edit.composing()).map(TextEditState::selection) else { return false; };
            self.replace_draft(root, id, range, text, source)
        };
        pub fn selected_range_utf16(&self, id: NodeId) -> Option<Range<usize>> = {
            let edit = self.text_edit(id)?;
            Some(edit.to_utf16(edit.selection()))
        };
        pub fn marked_range_utf16(&self, id: NodeId) -> Option<Range<usize>> = {
            let edit = self.text_edit(id)?;
            Some(edit.to_utf16(edit.marked_range()?))
        };
        pub fn text_for_range(&self, id: NodeId, range: Range<usize>) -> Option<&str> = {
            let edit = self.text_edit(id)?;
            edit.draft.get(edit.utf16_byte_range(range)?)
        };
        /// Returns a UTF-16 caret index at a surface-space point after text extraction.
        pub fn char_index_for_point(&self, id: NodeId, point: [f32; 2]) -> Option<usize> = {
            let edit = self.text_edit(id)?;
            Some(edit.utf16_offset(self.text_byte_at(id, edit, point)?))
        };
        /// Sets the anchor and focus in UTF-16 order, including backwards selections.
        pub fn set_text_selection_utf16(&mut self, id: NodeId, [anchor, focus]: [usize; 2]) -> bool = {
            let range = anchor.min(focus)..anchor.max(focus);
            let Some(bytes) = self.text_edit(id).and_then(|edit| edit.utf16_byte_range(range)) else { return false; };
            let selection = if anchor <= focus { [bytes.start, bytes.end] } else { [bytes.end, bytes.start] };
            self.set_text_selection(id, selection);
            true
        };
        fn set_text_selection(&mut self, id: NodeId, selection: [usize; 2]) -> () = {
            if update(&mut self.text_edits[id].selection, selection) {
                self.mark_dirty(id, DirtyFlags::PAINT | DirtyFlags::A11Y);
            }
        };
        pub fn replace_text_in_range_utf16(&mut self, root: NodeId, id: NodeId, range: Range<usize>, text: &str, source: ChangeSource) -> bool = {
            let range = self.active_text_edit(id).and_then(|edit| {
                edit.utf16_byte_range(range).filter(|range| edit.marked_range()
                    .is_none_or(|marked| source == ChangeSource::Keyboard && marked == *range))
            });
            range.is_some_and(|range| self.replace_draft(root, id, range, text, source))
        };
        /// Returns surface-space geometry for IME candidate placement after text extraction.
        pub fn bounds_for_range(&self, id: NodeId, range: Range<usize>) -> Option<Rect> = {
            let edit = self.text_edit(id)?;
            let area = edit.range_bounds(edit.utf16_byte_range(range)?)?;
            Some(self.node_to_surface(id)?.bounds(area))
        };
    }
    /// Applies a native accessibility text edit through the same binding commit path as IME.
    pub fn edit_semantic_text(
        &mut self,
        root: NodeId,
        id: NodeId,
        range: Range<usize>,
        replacement: &str,
    ) -> bool {
        use crate::semantics::SemanticsActions as A;
        if !self.semantic_action_allowed(root, id, A::EDIT_TEXT) {
            return false;
        }
        let Some(range) = self
            .text_edit(id)
            .filter(|edit| !edit.composing())
            .and_then(|edit| edit.utf16_byte_range(range))
        else {
            return false;
        };
        let source = ChangeSource::Programmatic;
        if !self.begin_text(root, id) || !self.replace_draft(root, id, range, replacement, source) {
            return false;
        }
        let commit = self
            .write_binding(id, "value")
            .map_or(CommitPolicy::Blur, |binding| binding.commit);
        self.finish_text(id, Some(commit), source);
        if self.focused() == Some(id) {
            self.focus_text(root, id);
        }
        true
    }
    fn text_byte_at(&self, id: NodeId, edit: &TextEditState, point: [f32; 2]) -> Option<usize> {
        let [x, y] = self.node_inverse(id)?.point(point);
        edit.geometry(|layout, bounds, _| {
            let scale = layout.scale();
            let cursor = Cursor::from_point(layout, (x - bounds.x) * scale, (y - bounds.y) * scale);
            grapheme_floor(&edit.draft, cursor.index())
        })
    }
    pub(crate) fn select_text_at(
        &mut self,
        root: NodeId,
        id: NodeId,
        point: [f32; 2],
        extend: bool,
    ) -> bool {
        if self.focused() != Some(id) || !self.can_interact_in(root, id, Interaction::Read) {
            return false;
        }
        let Some(edit) = self.selection_edit(id).filter(|edit| !edit.composing()) else {
            return false;
        };
        let caret = self.text_byte_at(id, edit, point).unwrap_or(edit.caret());
        self.set_text_selection(id, [if extend { edit.selection[0] } else { caret }, caret]);
        true
    }
    pub(crate) fn edit_text_key(&mut self, id: NodeId, stroke: &KeyStroke) -> bool {
        use KeyCode::{Arrow, Backspace, Character, Delete, End, Enter, Home};
        use NavDirection::{Left, Right, Up};
        let Some(edit) = self.selection_edit(id) else {
            return false;
        };
        let text = edit.draft();
        let caret = edit.caret();
        let mods = stroke.modifiers;
        let word = mods.ctrl || mods.alt;
        let source = ChangeSource::Keyboard;
        let next = match &stroke.key {
            Character(a) if (mods.ctrl || mods.meta) && a.eq_ignore_ascii_case("a") => {
                self.set_text_selection(id, [0, text.len()]);
                return true;
            }
            Enter if edit.is_editing() => {
                return self
                    .write_binding(id, "value")
                    .is_some_and(|b| b.commit == CommitPolicy::Blur)
                    || self.finish_text(id, Some(CommitPolicy::Enter), source);
            }
            Backspace | Delete if edit.is_editing() => {
                let mut range = edit.selection();
                if range.is_empty() {
                    let other = step_text(text, caret, stroke.key == Backspace, word);
                    range = other.min(caret)..other.max(caret);
                }
                return self.replace_draft(self.interaction_root(id), id, range, "", source);
            }
            Arrow(dir @ (Left | Right)) if !mods.meta => {
                let reversed = *dir == Left;
                let range = edit.selection();
                if !word && !mods.shift && !range.is_empty() {
                    if reversed { range.start } else { range.end }
                } else {
                    step_text(text, caret, reversed, word)
                }
            }
            Home | End | Arrow(_) => edit
                .geometry(|layout, _, _| {
                    let selection = selection_at(layout, edit.selection);
                    match stroke.key {
                        Home | Arrow(Left) => selection.line_start(layout, mods.shift),
                        End | Arrow(Right) => selection.line_end(layout, mods.shift),
                        Arrow(Up) => selection.previous_line(layout, mods.shift),
                        _ => selection.next_line(layout, mods.shift),
                    }
                    .focus()
                    .index()
                })
                .unwrap_or_else(|| match stroke.key {
                    Home | Arrow(Left) => text[..caret].rfind('\n').map_or(0, |i| i + 1),
                    End | Arrow(Right) => {
                        text[caret..].find('\n').map_or(text.len(), |i| caret + i)
                    }
                    _ => caret,
                }),
            _ => return false,
        };
        let next = grapheme_floor(text, next);
        let anchor = if mods.shift { edit.selection[0] } else { next };
        self.set_text_selection(id, [anchor, next]);
        true
    }
}

fn byte_range(text: &str, range: Range<usize>) -> Option<Range<usize>> {
    let (mut start, mut units) = (None, 0);
    for (byte, ch) in text.char_indices().chain([(text.len(), '\0')]) {
        if units == range.start {
            start = Some(byte);
        }
        if units >= range.end {
            return (units == range.end).then_some(start?..byte);
        }
        units += ch.len_utf16();
    }
    None
}
fn grapheme_floor(text: &str, index: usize) -> usize {
    if index >= text.len() {
        return text.len();
    }
    text.grapheme_indices(true)
        .rfind(|(i, _)| *i <= index)
        .map_or(0, |(i, _)| i)
}
fn step_text(text: &str, caret: usize, backwards: bool, word: bool) -> usize {
    let mut words = text.unicode_word_indices();
    let mut clusters = text.grapheme_indices(true);
    let next = match (word, backwards) {
        (true, true) => words.rfind(|(i, _)| *i < caret).map(|(i, _)| i),
        (true, false) => words.map(|(i, word)| i + word.len()).find(|&i| i > caret),
        (false, true) => clusters.rfind(|(i, _)| *i < caret).map(|(i, _)| i),
        (false, false) => clusters.find(|(i, _)| *i > caret).map(|(i, _)| i),
    };
    next.unwrap_or(if backwards { 0 } else { text.len() })
}
accessors! {
    fn positive_or(value: f32, fallback: f32) -> f32 =
        if value.is_finite() && value > 0.0 { value } else { fallback };
    fn first_line_caret(bounds: Rect, font_size: f32) -> Rect = Rect::new(bounds.x, bounds.y, 1.0, font_size);
    fn caret_rect(layout: &TextLayout, bounds: Rect, selection: Selection, font_size: f32) -> Rect = {
        let caret = selection.focus().geometry(layout, layout.scale());
        let rect = logical_rect(layout, bounds, caret);
        if rect.width > 0.0 { Rect { height: positive_or(rect.height, font_size), ..rect } }
        else { first_line_caret(bounds, font_size) }
    };
    fn clip_cursor_area(rect: Rect, clip: Rect) -> Rect = {
        let axis = |start: f32, length: f32, lower: f32, upper: f32| {
            let clipped_start = start.max(lower).min(upper);
            (clipped_start, ((start + length).min(upper) - clipped_start).max(0.0))
        };
        let (x, width) = axis(rect.x, rect.width, clip.x, clip.x + clip.width);
        let (y, height) = axis(rect.y, rect.height, clip.y, clip.y + clip.height);
        Rect::new(x, y, width, height)
    };
    fn selection_at(layout: &TextLayout, [anchor, focus]: [usize; 2]) -> Selection = {
        let cursor = |index| Cursor::from_byte_index(layout, index, Affinity::Downstream);
        Selection::new(cursor(anchor), cursor(focus))
    };
    fn logical_rect(layout: &TextLayout, bounds: Rect, r: BoundingBox) -> Rect = {
        let scale = layout.scale();
        Rect::new(
            bounds.x + r.x0 as f32 / scale, bounds.y + r.y0 as f32 / scale,
            (r.x1 - r.x0) as f32 / scale, (r.y1 - r.y0) as f32 / scale,
        )
    };
    fn paint_mark(out: &mut DrawList, bounds: Rect, fill: Color) -> () = out.push(DrawCmd::SdfQuad {
        bounds, fill, border_color: Color::TRANSPARENT, border_width: Default::default(),
        corners: Default::default(), shadow_blur: 0.0, opacity: 1.0,
    });
}
records! {
    #[derive()]
    pub struct SemanticTextRun {
        pub bytes: Range<usize>, pub line: usize, pub lengths: Vec<u8>, pub word_starts: Vec<u8>,
    }
}

/// Divides shaped lines into runs whose character indices, including the end, fit in a byte.
pub fn semantic_text_runs(value: &str, lines: &[(Range<usize>, Rect)]) -> Vec<SemanticTextRun> {
    let mut clusters = Vec::new();
    for (offset, text) in value.grapheme_indices(true) {
        if let Ok(length) = u8::try_from(text.len()) {
            clusters.push((offset, length));
        } else {
            clusters.extend(
                text.char_indices()
                    .map(|(i, ch)| (offset + i, ch.len_utf8() as u8)),
            );
        }
    }
    let mut words = value
        .unicode_word_indices()
        .map(|(offset, _)| offset)
        .peekable();
    let (mut remaining, mut end) = (clusters.as_slice(), 0);
    let mut runs = Vec::new();
    for (line, (range, _)) in lines.iter().enumerate() {
        let limit = lines.get(line + 1).map_or(value.len(), |_| range.end);
        let (clusters, rest) =
            remaining.split_at(remaining.partition_point(|&(byte, _)| byte < limit));
        remaining = rest;
        for chunk in clusters
            .chunks(usize::from(u8::MAX))
            .chain((clusters.is_empty() && rest.is_empty()).then_some(clusters))
        {
            let start = end;
            end = chunk
                .last()
                .map_or(start, |&(byte, len)| byte + usize::from(len));
            let word_starts = std::iter::from_fn(|| words.next_if(|&byte| byte < end))
                .filter_map(|byte| {
                    chunk
                        .binary_search_by_key(&byte, |&(offset, _)| offset)
                        .ok()
                })
                .map(|index| index as u8)
                .collect();
            let lengths = chunk.iter().map(|&(_, len)| len).collect();
            runs.push(SemanticTextRun {
                bytes: start..end,
                line,
                lengths,
                word_starts,
            });
        }
    }
    runs
}
