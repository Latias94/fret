use std::{fmt, ops::Range, sync::Arc};

use fret_render::{
    DrawCmd, DrawList, FontResolver, FontScope, FontSource, GlyphKey, PositionedGlyph, Rect,
};
use parley::fontique::{Collection, CollectionOptions, Synthesis};
use parley::style::BaselineShift;
use parley::{
    BaseDirection, BoundingBox, ContentWidths, FontContext, LayoutContext, PositionedLayoutItem,
    Run, StyleProperty, TextWrapMode,
};
use rustc_hash::FxHashMap;
use smallvec::SmallVec;
use unicode_segmentation::UnicodeSegmentation;

use super::{
    Alignment, Blob, Brush, FontData, GenericFamily, GlyphRunPaint, InlineBoxKind,
    ResolvedTextStyle, RichText, TextContent, TextDirection, TextLayout, TextPresentation,
    TextStyle, geometry::MaskMap, logical_rect, paint_mark, positive_or,
};
use crate::{
    NodeId, NodeKind, RemovalCursor, TreeId, UiTree,
    behaviors::Interaction,
    layout::{AvailableSpace, DEFAULT_ROOT_FONT_SIZE, Length},
    tree::{accessors, records},
};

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
    pub(super) struct CachedTextLayout {
        font_rev: Option<u64>, text: String, pub(super) style: TextStyle, pub(super) layout: Arc<TextLayout>,
        presentation: TextPresentation, pub(super) mask: Option<Arc<MaskMap>>,
        pub(super) text_x: [f32; 2],
        rich: Option<Arc<RichText>>, runs: Vec<GlyphRunPaint>,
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
            let scale = self.layout.scale();
            self.text_x = self.layout.lines().fold(
                [0.0, self.layout.full_width() / scale],
                |[lo, hi], line| {
                    let m = line.metrics();
                    [
                        lo.min(m.inline_min_coord / scale),
                        hi.max(m.inline_max_coord / scale),
                    ]
                },
            );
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
        entry.presentation = presentation;
        entry.mask = masked.map(|(_, offsets)| Arc::new(offsets));
        entry.rich = rich.cloned();
        source.clone_into(&mut entry.text);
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

    fn geometry(&mut self, tree: &UiTree, id: NodeId) -> Option<(&CachedTextLayout, Rect)> {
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
        entry.break_lines(entry.width_key(Some(bounds.width), entry.layout.scale()));
        Some((entry, bounds))
    }

    pub(super) fn refresh_editor(&mut self, tree: &UiTree, id: NodeId) -> Option<()> {
        let edit = tree.text_edit(id)?;
        let (entry, bounds) = self.geometry(tree, id)?;
        edit.set_geometry(
            entry,
            bounds,
            tree.focused() == Some(id) && tree.selection_edit(id).is_some(),
        );
        Some(())
    }

    pub(crate) fn reveal_focused_editor(&mut self, tree: &mut UiTree, root: NodeId, id: NodeId) {
        if !tree.can_interact_in(root, id, Interaction::Read) || tree.selection_edit(id).is_none() {
            return;
        }
        let _ = self.refresh_editor(tree, id);
        if let Some(caret) = tree.text_edit(id).and_then(|edit| edit.caret_to_reveal()) {
            tree.reveal_in_scroll_ancestors(root, id, caret);
            tree.reconcile_active_pointer_hover();
        }
    }

    /// Shaped line byte ranges and bounds relative to the node's layout box.
    pub fn semantic_lines(
        &mut self,
        tree: &UiTree,
        id: NodeId,
    ) -> impl Iterator<Item = (Range<usize>, Rect)> + '_ {
        let outer = tree.bounds(id).unwrap_or_default();
        self.geometry(tree, id)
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

    /// Inline box positions relative to the text content origin, in logical pixels.
    pub fn inline_boxes(
        &mut self,
        tree: &UiTree,
        id: NodeId,
    ) -> impl Iterator<Item = (u64, Rect)> + '_ {
        self.geometry(tree, id)
            .filter(|(entry, _)| entry.rich.is_some())
            .into_iter()
            .flat_map(|(entry, _)| {
                let scale = entry.layout.scale();
                entry
                    .layout
                    .lines()
                    .flat_map(|line| line.items())
                    .filter_map(move |item| match item {
                        PositionedLayoutItem::InlineBox(slot) => Some((
                            slot.id,
                            Rect::new(
                                slot.x / scale,
                                slot.y / scale,
                                slot.width / scale,
                                slot.height / scale,
                            ),
                        )),
                        _ => None,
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
            (entry.glyph_width == Some(width) && entry.rich.is_none()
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
        ) -> &[PositionedGlyph] = &self.shape(node, text.into(), style, max_width, scale, TextPresentation::default()).glyphs;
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
                let _ = self.refresh_editor(tree, id);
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
        max_width: Option<f32>,
        scale: f32,
        presentation: TextPresentation,
    ) -> &mut CachedTextLayout {
        let entry = self.entries.entry(node).or_default();
        self.shaper
            .prepare(entry, content, style, scale, presentation);
        let scale = entry.layout.scale();
        let width = entry.width_key(max_width, scale);
        entry.break_lines(width);
        if entry.glyph_width == Some(width) {
            return entry;
        }
        entry.glyphs.clear();
        entry.runs.clear();
        for item in entry.layout.lines().flat_map(|line| line.items()) {
            let glyph_run = match item {
                PositionedLayoutItem::GlyphRun(run) => run,
                PositionedLayoutItem::InlineBox(_) => continue,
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
        root: NodeId,
        id: NodeId,
        (content, scale): (TextContent<'_>, f32),
        opacity: f32,
        out: &mut DrawList,
    ) {
        let (bounds, style) = tree.text_layout_inputs(id);
        let presentation = tree.text_presentation(id);
        let entry = self.shape(id, content, style, Some(bounds.width), scale, presentation);
        let color = tree.styles[id].text_color.modulate_alpha(opacity);
        let edit = tree.text_edit(id);
        let show_selection = edit.is_some_and(|edit| {
            edit.is_editing() || tree.focused() == Some(id) && tree.selection_edit(id).is_some()
        }) && tree.can_interact_in(root, id, Interaction::Read);
        let [sx, sy] = edit.map_or([0.0; 2], |edit| {
            edit.set_geometry(entry, bounds, show_selection)
        });
        let origin = (bounds.x - sx, bounds.y - sy);
        let editor_overflow = edit.is_some_and(|edit| {
            (edit.config().is_some() || show_selection)
                && ([sx, sy] != [0.0; 2]
                    || entry.layout.full_width() / entry.layout.scale() > bounds.width
                    || entry.layout.height() / entry.layout.scale() > bounds.height)
        });
        if editor_overflow {
            out.push(DrawCmd::PushClip(bounds));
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
        if editor_overflow {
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
