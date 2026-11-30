use std::{fmt, ops::Range, sync::Arc};

use fret_render::{
    ClipShape, Corners, DrawCmd, DrawList, FontResolver, FontScope, FontSource, GlyphKey,
    PositionedGlyph, Rect,
};
use parley::fontique::{Collection, CollectionOptions, Synthesis};
use parley::layout::GlyphRun;
use parley::setting::Tag;
use parley::style::BaselineShift;
use parley::{
    BaseDirection, BoundingBox, ContentWidths, FontContext, FontFeature, FontFeatures,
    LayoutContext, PositionedLayoutItem, RangedBuilder, Run, StyleProperty, TextWrapMode,
};
use rustc_hash::FxHashMap;
use smallvec::SmallVec;

use super::{
    Alignment, Blob, Brush, FontData, GenericFamily, GlyphRunPaint, InlineBoxKind,
    ResolvedTextStyle, RichText, SemanticTextRun, TextContent, TextDirection, TextLayout,
    TextOverflow, TextPresentation, TextStyle,
    geometry::MaskMap,
    logical_rect, paint_mark, positive_or,
    semantics::shape_runs,
    typography::{display_lines, line_advance, line_count, needs_ellipsis},
};
use crate::{
    NodeId, NodeKind, RemovalCursor, TreeId, UiTree,
    behaviors::Interaction,
    layout::{AvailableSpace, DEFAULT_ROOT_FONT_SIZE, Length},
    tree::{accessors, records},
};

// A missing width is unbounded. A missing cache key means no lines or glyphs were built.
type WidthKey = Option<u32>;
const ELLIPSIS: &str = "…";
const TABULAR_NUMS: [FontFeature; 1] = [FontFeature::new(Tag::new(b"tnum"), 1)];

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
    pub(super) struct CachedTextLayout {
        font_rev: Option<u64>, text: String, pub(super) style: TextStyle, pub(super) layout: Arc<TextLayout>,
        presentation: TextPresentation, pub(super) mask: Option<Arc<MaskMap>>,
        pub(super) text_x: [f32; 2],
        rich: Option<Arc<RichText>>, runs: Vec<GlyphRunPaint>, ellipsis: Option<Box<TextLayout>>,
        content_widths: Option<ContentWidths>,
        intrinsic_sizes: [Option<(f32, f32)>; 2], line_width: Option<WidthKey>,
        glyph_key: Option<(WidthKey, bool)>, glyphs: Vec<PositionedGlyph>,
    }
}

impl CachedTextLayout {
    accessors! {
        fn matches(&self, text: &str, style: ResolvedTextStyle<'_>, scale: f32, font_rev: u64) -> bool =
            self.font_rev == Some(font_rev) && self.layout.scale() == scale
                && self.style.font_size == Length::Px(style.font_size)
                && self.style.resolved(style.font_size) == style && self.text == text;
        fn width_key(&self, width: Option<f32>, scale: f32) -> WidthKey = {
            let depends_on_width = self.style.wrap || self.style.alignment != Alignment::Start
                || self.layout.is_rtl() || self.style.text_overflow == TextOverflow::Ellipsis;
            width.map(|width| width * scale).filter(|width| depends_on_width && width.is_finite())
                .map(|width| width.max(0.0).to_bits())
        };
    }

    fn break_lines(&mut self, width: WidthKey) {
        if self.line_width != Some(width) {
            Arc::make_mut(&mut self.layout).break_all_lines(width.map(f32::from_bits));
            let scale = self.layout.scale();
            self.text_x = self.layout.lines().fold(
                [0.0, self.layout.full_width() / scale],
                |[lo, hi], line| {
                    let m = line.metrics();
                    [
                        lo.min((m.inline_min_coord + m.offset) / scale),
                        hi.max((m.inline_max_coord + m.offset) / scale),
                    ]
                },
            );
            self.line_width = Some(width);
        }
    }

    fn measure(&mut self, available_width: AvailableSpace) -> (f32, f32) {
        let scale = self.layout.scale();
        if let AvailableSpace::Definite(width) = available_width {
            let width = self.width_key(Some(width), scale);
            self.break_lines(width);
            let count = line_count(&self.layout, self.style.max_lines);
            let mut advance = if count < self.layout.len() {
                self.layout
                    .lines()
                    .take(count)
                    .map(line_advance)
                    .fold(0.0, f32::max)
            } else {
                self.layout.width()
            };
            if let Some(width) =
                width.filter(|_| self.style.text_overflow == TextOverflow::Ellipsis)
            {
                advance = advance.min(f32::from_bits(width));
            }
            return (advance / scale, self.measured_height(count) / scale);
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
        let count = line_count(&self.layout, self.style.max_lines);
        let size = (width / scale, self.measured_height(count) / scale);
        self.intrinsic_sizes[index] = Some(size);
        size
    }

    fn measured_height(&self, count: usize) -> f32 {
        if count == self.layout.len() {
            self.layout.height()
        } else {
            self.layout
                .get(count - 1)
                .map_or(0.0, |line| line.metrics().block_max_coord)
        }
    }
}

struct TextShaper {
    fonts: FontContext,
    scratch: LayoutContext<Brush>,
    font_db_rev: u64,
    by_face: FxHashMap<(u64, u32), SmallVec<[u32; 1]>>,
    // Retain font instances for draw lists extracted before a font reload.
    instances: Vec<GlyphFont>,
}

impl TextShaper {
    fn new(system_fonts: bool) -> Self {
        Self {
            fonts: FontContext {
                collection: Collection::new(CollectionOptions {
                    shared: false,
                    system_fonts,
                }),
                source_cache: Default::default(),
            },
            scratch: LayoutContext::new(),
            font_db_rev: 0,
            by_face: FxHashMap::default(),
            instances: Vec::new(),
        }
    }

    fn bump_font_revision(&mut self) {
        self.font_db_rev = self
            .font_db_rev
            .checked_add(1)
            .expect("font revisions exhausted");
    }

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

    fn builder<'a>(
        &'a mut self,
        text: &'a str,
        style: ResolvedTextStyle<'_>,
        scale: f32,
    ) -> RangedBuilder<'a, Brush> {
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
        builder.push_default(style.font_style);
        builder.push_default(style.line_height);
        builder.push_default(StyleProperty::LetterSpacing(style.letter_spacing));
        if style.tabular_nums {
            builder.push_default(FontFeatures::from(&TABULAR_NUMS));
        }
        builder.push_default(if style.wrap {
            TextWrapMode::Wrap
        } else {
            TextWrapMode::NoWrap
        });
        builder
    }

    fn prepare_ellipsis(&mut self, entry: &mut CachedTextLayout, width: WidthKey) {
        if entry.style.text_overflow != TextOverflow::Ellipsis || entry.ellipsis.is_some() {
            return;
        }
        let layout = &entry.layout;
        let count = line_count(layout, entry.style.max_lines);
        let width = width.map(f32::from_bits);
        if !layout
            .lines()
            .take(count)
            .enumerate()
            .any(|(index, line)| needs_ellipsis(layout, line, index, count, width))
        {
            return;
        }
        let font_size = match entry.style.font_size {
            Length::Px(size) => size,
            _ => unreachable!("cached font size is resolved"),
        };
        let style = entry.style.resolved(font_size);
        let mut ellipsis = Box::new(
            self.builder(ELLIPSIS, style, layout.scale())
                .build(ELLIPSIS),
        );
        ellipsis.break_all_lines(None);
        entry.ellipsis = Some(ellipsis);
    }

    fn prepare(
        &mut self,
        entry: &mut CachedTextLayout,
        content: TextContent<'_>,
        mut style: ResolvedTextStyle<'_>,
        scale: f32,
        presentation: TextPresentation,
    ) {
        if presentation.single_line {
            style.wrap = false;
        }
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
        if (same_rich || presentation.mask.is_some())
            && entry.presentation == presentation
            && entry.matches(text, style, scale, self.font_db_rev)
        {
            return;
        }
        let masked = presentation
            .mask
            .map(|mask| MaskMap::build(text, mask, presentation.single_line));
        let source = text;
        let text = masked.as_ref().map_or(text, |(visual, _)| visual.as_str());
        let rich = rich.filter(|_| masked.is_none());
        let mut builder = self.builder(text, style, scale);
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
        entry.presentation = presentation;
        entry.mask = masked.map(|(_, offsets)| Arc::new(offsets));
        entry.rich = rich.cloned();
        source.clone_into(&mut entry.text);
        entry.style = style.to_cached();
        entry.content_widths = None;
        entry.intrinsic_sizes = [None; 2];
        entry.line_width = None;
        entry.glyph_key = None;
        entry.ellipsis = None;
    }
}

/// Per-tree text cache. Register application fonts before measuring or drawing text.
///
/// Measurements reuse the native layout. Positioned glyphs are materialized on demand
/// and kept at the drawing width even when later measurements probe other widths.
pub struct TextLayoutCache {
    shaper: TextShaper,
    entries: FxHashMap<NodeId, CachedTextLayout>,
    tree: Option<TreeId>,
    removals: Option<RemovalCursor>,
    scale: f32,
    font_namespace: u64,
}

impl Default for TextLayoutCache {
    fn default() -> Self {
        Self::with_fonts(false)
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
    /// Loads native fonts when the `system-fonts` Cargo feature is enabled.
    #[cfg(feature = "system-fonts")]
    pub fn with_system_fonts() -> Self {
        Self::with_fonts(true)
    }

    fn with_fonts(system_fonts: bool) -> Self {
        Self {
            shaper: TextShaper::new(system_fonts),
            entries: FxHashMap::default(),
            tree: None,
            removals: None,
            scale: 1.0,
            font_namespace: fret_render::next_font_namespace(),
        }
    }

    pub(crate) fn bind_tree(&mut self, tree: &UiTree, scale: f32) {
        if self
            .tree
            .replace(tree.id())
            .is_some_and(|previous| previous != tree.id())
        {
            self.entries.clear();
            self.removals = None;
        }
        self.scale = positive_or(scale, 1.0);
        self.prune_removed(tree);
        self.removals.get_or_insert_with(|| tree.removal_cursor());
    }

    /// Releases cached layouts for nodes retired since the previous frame.
    pub fn prune_removed(&mut self, tree: &UiTree) {
        if let Some(cursor) = &mut self.removals {
            match tree.drain_removals(cursor) {
                Ok(removed) => {
                    for node in removed {
                        self.entries.remove(&node);
                    }
                }
                Err(_) => self.entries.retain(|id, _| tree.kind(*id).is_some()),
            }
        }
    }

    /// Registers bundled fonts as sans-serif fallbacks and returns the number of accepted faces.
    pub fn register_font_bytes(&mut self, bytes: &[u8]) -> usize {
        let fonts = &mut self.shaper.fonts.collection;
        let registered = fonts.register_fonts(Blob::new(Arc::new(bytes.to_vec())), None);
        let count = registered.iter().map(|(_, faces)| faces.len()).sum();
        if count == 0 {
            return 0;
        }
        let families: SmallVec<[_; 4]> = registered
            .iter()
            .map(|(id, _)| *id)
            .filter(|id| {
                !fonts
                    .generic_families(GenericFamily::SansSerif)
                    .any(|known| known == *id)
            })
            .collect();
        fonts.append_generic_families(GenericFamily::SansSerif, families.into_iter());
        self.shaper.bump_font_revision();
        count
    }

    fn geometry(
        &mut self,
        tree: &UiTree,
        id: NodeId,
        for_inline_boxes: bool,
    ) -> Option<(&CachedTextLayout, Rect)> {
        let content = tree.kind(id)?.text_content()?;
        match self.tree {
            Some(owner) if owner != tree.id() => return None,
            None => self.bind_tree(tree, 1.0),
            _ => {}
        }
        let (bounds, style) = tree.text_layout_inputs(id);
        let entry = self.entries.entry(id).or_default();
        self.shaper.prepare(
            entry,
            content,
            style,
            self.scale,
            tree.text_presentation(id),
        );
        let width = entry.width_key(Some(bounds.width), entry.layout.scale());
        entry.break_lines(width);
        if for_inline_boxes && entry.rich.is_some() && tree.text_edit(id).is_none() {
            self.shaper.prepare_ellipsis(entry, width);
        }
        Some((entry, bounds))
    }

    pub(crate) fn refresh_editor(&mut self, tree: &UiTree, root: NodeId, id: NodeId) -> Option<()> {
        let edit = tree.text_edit(id)?;
        let (entry, bounds) = self.geometry(tree, id, false)?;
        edit.set_geometry(entry, bounds, tree.text_selection_visible(root, id));
        Some(())
    }

    pub(crate) fn reveal_focused_editor(&mut self, tree: &mut UiTree, root: NodeId, id: NodeId) {
        if !tree.can_interact_in(root, id, Interaction::Read) || tree.selection_edit(id).is_none() {
            return;
        }
        let _ = self.refresh_editor(tree, root, id);
        if let Some(caret) = tree.text_edit(id).and_then(|edit| edit.caret_to_reveal()) {
            tree.reveal_in_scroll_ancestors(root, id, caret);
            tree.reconcile_active_pointer_hover();
        }
    }

    /// Full text line byte ranges and bounds relative to the node's layout box.
    /// Display elision preserves the source ranges and line geometry for assistive technology.
    pub fn semantic_lines(
        &mut self,
        tree: &UiTree,
        id: NodeId,
    ) -> impl Iterator<Item = (Range<usize>, Rect)> + '_ {
        let outer = tree.bounds(id).unwrap_or_default();
        self.geometry(tree, id, false)
            .into_iter()
            .filter(|(entry, _)| entry.mask.is_none())
            .flat_map(move |(entry, content)| {
                let origin = content.translated([-outer.x, -outer.y]);
                entry.layout.lines().map(move |line| {
                    let m = line.metrics();
                    let [x0, y0, x1, y1] = [
                        m.inline_min_coord,
                        m.block_min_coord,
                        m.inline_max_coord,
                        m.block_max_coord,
                    ]
                    .map(f64::from);
                    let bounds =
                        logical_rect(&entry.layout, origin, BoundingBox::new(x0, y0, x1, y1));
                    (line.text_range(), bounds)
                })
            })
    }

    /// Full logical text runs with character geometry relative to the node's layout box.
    /// Private text never leaves the text cache through this projection.
    pub fn semantic_runs(&mut self, tree: &UiTree, id: NodeId) -> Option<Vec<SemanticTextRun>> {
        let outer = tree.bounds(id).unwrap_or_default();
        let (entry, content) = self.geometry(tree, id, false)?;
        if entry.mask.is_some() {
            return None;
        }
        let [sx, sy] = tree.text_edit(id).map_or([0.0; 2], |edit| {
            let reveal = tree.focused() == Some(id) && tree.selection_edit(id).is_some();
            edit.set_geometry(entry, content, reveal)
        });
        let origin = content.translated([-outer.x - sx, -outer.y - sy]);
        Some(shape_runs(&entry.text, &entry.layout, origin))
    }

    /// Inline box positions relative to the text content origin, in logical pixels.
    pub fn inline_boxes(
        &mut self,
        tree: &UiTree,
        id: NodeId,
    ) -> impl Iterator<Item = (u64, Rect)> + '_ {
        let preserve_text = tree.text_edit(id).is_some();
        self.geometry(tree, id, true)
            .filter(|(entry, _)| entry.rich.is_some())
            .into_iter()
            .flat_map(move |(entry, _)| {
                let scale = entry.layout.scale();
                let limit = if preserve_text {
                    None
                } else {
                    entry.style.max_lines
                };
                let marker = if preserve_text {
                    None
                } else {
                    entry.ellipsis.as_deref().map(TextLayout::width)
                };
                let width = entry.line_width.flatten().map(f32::from_bits);
                display_lines(&entry.layout, limit, width, marker).flat_map(move |(line, cut)| {
                    line.items().filter_map(move |item| {
                        let PositionedLayoutItem::InlineBox(slot) = item else {
                            return None;
                        };
                        let x = cut.as_ref().map_or(Some(slot.x), |cut| cut.box_x(&slot))?;
                        Some((
                            slot.id,
                            Rect::new(
                                x / scale,
                                slot.y / scale,
                                slot.width / scale,
                                slot.height / scale,
                            ),
                        ))
                    })
                })
            })
    }

    accessors! {
        pub fn new() -> Self = Self::default();
        /// Process-unique namespace for the local font IDs issued by this cache.
        pub fn font_namespace(&self) -> u64 = self.font_namespace;
        /// Monotonic revision bumped whenever [`Self::font_collection_mut`] is accessed.
        pub fn font_db_rev(&self) -> u64 = self.shaper.font_db_rev;
        pub fn font_scope(&self) -> FontScope = FontScope { namespace: self.font_namespace, revision: self.shaper.font_db_rev };
        /// Resolves a font id issued by this cache for glyph rasterization.
        pub fn font(&self, font_id: u32) -> Option<&GlyphFont> = self.shaper.instances.get(font_id as usize);
        /// Releases the layout and glyph storage for a removed node.
        pub fn remove(&mut self, node: NodeId) -> () = { self.entries.remove(&node); };
        /// Accesses the font database for registration and fallback configuration.
        /// Existing layouts are invalidated on their next use.
        pub fn font_collection_mut(&mut self) -> &mut Collection = {
            self.shaper.bump_font_revision();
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
            (entry.glyph_key == Some((width, false)) && entry.rich.is_none()
                && entry.presentation == TextPresentation::default()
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
        ) -> &[PositionedGlyph] = &self.shape(node, text.into(), style, (max_width, scale), TextPresentation::default(), false).glyphs;
        pub(crate) fn may_paint(&self, tree: &UiTree, id: NodeId, offset: [f32; 2], clip: Rect, scale: f32) -> bool = {
            let NodeKind::Text(value) = &tree.kinds[id] else { return true; };
            let (bounds, style) = tree.text_layout_inputs(id);
            let y = bounds.y + offset[1];
            let margin = 2.0 * style.font_size.max(DEFAULT_ROOT_FONT_SIZE);
            if y - margin >= clip.y + clip.height { return false; }
            // Above the clip, multiline text may extend below its allocated box.
            let presentation = tree.text_presentation(id);
            let (mut style, scale) = style.normalized(scale);
            style.wrap &= !presentation.single_line;
            self.entries.get(&id).filter(|entry| {
                entry.presentation == presentation && entry.matches(value, style, scale, self.font_db_rev())
                    && entry.line_width == Some(entry.width_key(Some(bounds.width), scale))
            }).is_none_or(|entry| y + entry.layout.height() / scale + margin > clip.y)
        };
        pub(crate) fn refresh_focused_editor(&mut self, tree: &UiTree, root: NodeId) -> () = {
            if let Some(id) = tree.focused() && tree.selection_edit(id).is_some()
                && tree.can_interact_in(root, id, Interaction::Read)
            {
                let _ = self.refresh_editor(tree, root, id);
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
        self.measure_presented(
            node,
            content.into(),
            style,
            available_width,
            scale,
            TextPresentation::default(),
        )
    }

    pub(crate) fn measure_presented(
        &mut self,
        node: NodeId,
        content: TextContent<'_>,
        style: ResolvedTextStyle<'_>,
        available_width: AvailableSpace,
        scale: f32,
        presentation: TextPresentation,
    ) -> (f32, f32) {
        let entry = self.entries.entry(node).or_default();
        self.shaper
            .prepare(entry, content, style, scale, presentation);
        entry.measure(available_width)
    }

    fn shape(
        &mut self,
        node: NodeId,
        content: TextContent<'_>,
        style: ResolvedTextStyle<'_>,
        (max_width, scale): (Option<f32>, f32),
        presentation: TextPresentation,
        preserve_text: bool,
    ) -> &mut CachedTextLayout {
        let entry = self.entries.entry(node).or_default();
        self.shaper
            .prepare(entry, content, style, scale, presentation);
        let scale = entry.layout.scale();
        let width = entry.width_key(max_width, scale);
        entry.break_lines(width);
        let preserve_text = preserve_text
            && (entry.style.max_lines.is_some()
                || entry.style.text_overflow == TextOverflow::Ellipsis);
        let glyph_key = (width, preserve_text);
        if entry.glyph_key == Some(glyph_key) {
            return entry;
        }
        if !preserve_text {
            self.shaper.prepare_ellipsis(entry, width);
        }
        entry.glyphs.clear();
        entry.runs.clear();
        let mut append = |glyph_run: GlyphRun<'_, Brush>,
                          range: Range<usize>,
                          [dx, dy]: [f32; 2]| {
            let run = glyph_run.run();
            let font_id = self.shaper.intern(run);
            let size_px_q4 = (run.font_size() * 16.0).round() as u16;
            let start = entry.glyphs.len();
            let mut glyphs = glyph_run.positioned_glyphs();
            let skipped = glyphs
                .by_ref()
                .take(range.start)
                .map(|glyph| glyph.advance)
                .sum::<f32>();
            let mut advance = 0.0;
            entry.glyphs.extend(glyphs.take(range.len()).map(|glyph| {
                advance += glyph.advance;
                PositionedGlyph {
                    key: GlyphKey {
                        font_id,
                        glyph_id: u16::try_from(glyph.id).unwrap_or(0),
                        size_px_q4,
                    },
                    x: (glyph.x + dx) / scale,
                    y: (glyph.y + dy) / scale,
                }
            }));
            if entry.rich.is_some() {
                let styled = glyph_run.style();
                let underline = styled.underline.as_ref().map(|decoration| {
                    Rect::new(
                        (glyph_run.offset() + skipped + dx) / scale,
                        (glyph_run.baseline() + dy - decoration.offset.unwrap_or(-scale)) / scale,
                        advance / scale,
                        decoration.size.unwrap_or(scale) / scale,
                    )
                });
                entry
                    .runs
                    .push((start..entry.glyphs.len(), styled.brush, underline));
            }
        };
        let (limit, ellipsis) = if preserve_text {
            (None, None)
        } else {
            (entry.style.max_lines, entry.ellipsis.as_deref())
        };
        let rtl = entry.layout.is_rtl();
        for (line, cut) in display_lines(
            &entry.layout,
            limit,
            width.map(f32::from_bits),
            ellipsis.map(TextLayout::width),
        ) {
            let marker = cut.as_ref().and_then(|cut| {
                let x = cut.marker_x?;
                let marker_line = ellipsis?.get(0)?;
                let y = line.metrics().baseline - marker_line.metrics().baseline;
                marker_line.items().find_map(|item| match item {
                    PositionedLayoutItem::GlyphRun(run) => Some((run, 0..usize::MAX, [x, y])),
                    PositionedLayoutItem::InlineBox(_) => None,
                })
            });
            let (prefix, suffix) = if rtl { (marker, None) } else { (None, marker) };
            let mut prior = 0;
            let items = line.items().filter_map(|item| {
                let PositionedLayoutItem::GlyphRun(run) = item else {
                    return None;
                };
                let (range, dx) = cut.as_ref().map_or((0..usize::MAX, 0.0), |cut| {
                    (
                        cut.glyph_range(&mut prior, run.glyphs().count()),
                        cut.offset_x,
                    )
                });
                (!range.is_empty()).then_some((run, range, [dx, 0.0]))
            });
            for (run, range, offset) in prefix.into_iter().chain(items).chain(suffix) {
                append(run, range, offset);
            }
        }
        entry.glyph_key = Some(glyph_key);
        entry
    }

    pub(crate) fn paint(
        &mut self,
        tree: &UiTree,
        root: NodeId,
        id: NodeId,
        (content, scale): (TextContent<'_>, f32),
        opacity: f32,
        out: &mut DrawList,
    ) {
        let (bounds, style) = tree.text_layout_inputs(id);
        let presentation = tree.text_presentation(id);
        let edit = tree.text_edit(id);
        let entry = self.shape(
            id,
            content,
            style,
            (Some(bounds.width), scale),
            presentation,
            edit.is_some(),
        );
        let color = tree.styles.visual[id].text_color.modulate_alpha(opacity);
        let show_selection = tree.text_selection_visible(root, id);
        let [sx, sy] = edit.map_or([0.0; 2], |edit| {
            edit.set_geometry(entry, bounds, show_selection)
        });
        let origin = (bounds.x - sx, bounds.y - sy);
        let overflow_styled =
            style.max_lines.is_some() || style.text_overflow == TextOverflow::Ellipsis;
        let editor_overflow = edit.is_some_and(|edit| {
            (edit.config().is_some() || show_selection || overflow_styled)
                && ([sx, sy] != [0.0; 2]
                    || entry.layout.full_width() / entry.layout.scale() > bounds.width
                    || entry.layout.height() / entry.layout.scale() > bounds.height)
        });
        let corners = tree.styles.visual[id].corners;
        let axes = tree.styles.flags[id].clip_axes();
        let outer_clip = if editor_overflow {
            (corners != Corners::default()).then(|| ClipShape::new(tree.bounds[id], corners))
        } else {
            axes.into_iter()
                .any(|axis| axis)
                .then(|| crate::paint::overflow_clip(tree.bounds[id], corners, axes))
        };
        if let Some(shape) = outer_clip {
            out.push(DrawCmd::PushClip(shape));
        }
        let clip_content = editor_overflow && outer_clip.is_none_or(|shape| shape.bounds != bounds);
        if clip_content {
            out.push(DrawCmd::PushClip(ClipShape::rect(bounds)));
        }
        if let Some(edit) = edit.filter(|_| show_selection) {
            let alpha = if tree.window_has_focus(root) {
                0.25
            } else {
                0.12
            };
            edit.paint(color, alpha, tree.caret_is_visible(root, id), out);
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
                line.x += origin.0;
                line.y += origin.1;
                paint_mark(out, line, color);
            }
        }
        if clip_content {
            out.push(DrawCmd::PopClip);
        }
        if outer_clip.is_some() {
            out.push(DrawCmd::PopClip);
        }
    }
}

impl FontResolver for TextLayoutCache {
    fn resolve_font(&self, id: u32) -> Option<FontSource<'_>> {
        let font = self.font(id)?;
        Some(FontSource {
            data: font.face.data.data(),
            index: font.face.index,
            normalized_coords: &font.normalized_coords,
            embolden: font.synthesis.embolden(),
            skew_degrees: font.synthesis.skew(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{NodeKind, NodeStyle};

    #[test]
    fn overflowing_rtl_lines_include_their_negative_alignment_offset_in_the_scroll_range() {
        let mut tree = UiTree::new();
        let value = "אבגדאבגדאבגד";
        let id = tree.spawn(NodeKind::Text(value.into()), NodeStyle::default());
        let mut cache = TextLayoutCache::new();
        assert_eq!(
            cache.register_font_bytes(font_test_data::NOTOSERIFHEBREW_AUTOHINT_METRICS),
            1
        );
        let style = super::super::TextStyle::default().with(|style| {
            style.wrap = false;
            style.alignment = Alignment::Right;
        });
        let entry = cache.shape(
            id,
            value.into(),
            style.resolve(crate::layout::Direction::Rtl, None, 16.0),
            (Some(34.0), 1.0),
            TextPresentation::default(),
            false,
        );
        let first = entry.glyphs.first().unwrap();
        assert!(first.x < -20.0);
        assert!((entry.text_x[0] - first.x).abs() < 0.01);
    }
}
