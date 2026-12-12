mod entries;
mod fallback;
mod features;
mod measured;
mod numeric;
mod prompts;
#[cfg(test)]
mod raster_tests;
mod run_paint;
mod short;
pub use fallback::CjkLocale;

use std::{
    collections::VecDeque,
    fmt,
    hash::{Hash, Hasher},
    ops::Range,
    sync::{Arc, Weak},
};

use entries::Entries;
use fallback::FontRange;
use fret_render::{
    DrawCmd, DrawList, FontResolver, FontScope, FontSource, GlyphKey, PixelSnap, PositionedGlyph,
    Rect,
};
use icu_properties::{CodePointMapData, props::Script};
use measured::{MeasureInput, MeasuredEntry, SingleLineFit};
use numeric::{NumericLine, NumericProfiles};
use parley::fontique::{Collection, CollectionOptions, SourceCache, Synthesis};
use parley::layout::GlyphRun;
use parley::setting::Tag;
use parley::style::BaselineShift;
use parley::{
    BaseDirection, BoundingBox, Cluster, ContentWidths, FontContext, FontVariation, FontVariations,
    FontWidth, LayoutContext, PositionedLayoutItem, RangedBuilder, Run, StyleProperty,
    TextWrapMode,
};
use prompts::{KeycapLabel, paint_inline_prompts};
use run_paint::{GlyphPaint, GlyphRunPaint, PaintSpans};
use rustc_hash::{FxHashMap, FxHasher};
use short::ShortLayouts;
use skrifa::{
    FontRef, MetadataProvider,
    instance::{LocationRef, NormalizedCoord, Size},
};
use smallvec::SmallVec;
use smol_str::SmolStr;
use unicode_segmentation::UnicodeSegmentation;

use super::{
    Alignment, Blob, Brush, FirstLine, FontData, FontFeatureSettings, FontStyle, GenericFamily,
    LineHeight, ResolvedTextStyle, RichSpan, RichSpanHit, RichText, RichToken, SemanticTextRun,
    TextBlock, TextBoxTrim, TextContent, TextDecorationLine, TextDirection, TextLayout,
    TextModifierUnit, TextOverflow, TextPresentation, TextStyle, TextVerticalAlign,
    VisibleCharsMode,
    bidi::BidiMap,
    geometry::{DisplayMap, EditGeometry, EditorView, MaskMap},
    logical_rect, positive_or,
    rich::LayoutSpan,
    semantics::shape_runs,
    typography::{
        VisualGroup, display_lines, line_advance, line_count, needs_ellipsis, visual_groups,
    },
    whitespace::WhiteSpaceMap,
};
use crate::{
    NodeId, RemovalCursor, TreeId, UiTree,
    layout::{AvailableSpace, DEFAULT_ROOT_FONT_SIZE, Length},
    tree::{accessors, records},
};

// A missing width is unbounded. A missing cache key means no lines or glyphs were built.
type WidthKey = Option<u32>;
type LayoutKey = (TreeId, NodeId);
const _: () = assert!(size_of::<LayoutKey>() == 16);

#[derive(Clone, Copy, PartialEq, Eq)]
enum ShapePurpose {
    Display,
    Edit,
    Placeholder,
}

#[derive(Clone, Copy)]
struct PrepareUse {
    shared: bool,
    numeric_width: Option<AvailableSpace>,
}

const DEFAULT_LAYOUT_BUDGET: usize = 8 * 1024 * 1024;
const MAX_PLACEHOLDER_BUDGET: usize = 256 * 1024;
const MEASURE_SCRATCH_BUDGET: usize = 32 * 1024;
const ELLIPSIS: &str = "…";
fn cap_height_ratio(font: &FontRef<'_>, coords: LocationRef<'_>) -> Option<f32> {
    let height = font.metrics(Size::new(1.0), coords).cap_height?;
    (height.is_finite() && height > 0.0).then_some(height)
}

const FALLBACK_CAP_HEIGHT_RATIO: f32 = 0.7;
const FALLBACK_GENERICS: [GenericFamily; 5] = [
    GenericFamily::SystemUi,
    GenericFamily::UiSansSerif,
    GenericFamily::SansSerif,
    GenericFamily::UiMonospace,
    GenericFamily::Monospace,
];

fn install_system_ui_aliases(fonts: &mut Collection) {
    let mono_names: &[&str] = if cfg!(target_os = "macos") {
        &[".SF NS Mono", "SF Mono"]
    } else if cfg!(target_os = "windows") {
        &["Cascadia Mono"]
    } else {
        &[]
    };
    for (generic, fallback, names) in [
        (
            GenericFamily::SystemUi,
            GenericFamily::SansSerif,
            &["SF Pro"][..],
        ),
        (GenericFamily::UiSansSerif, GenericFamily::SystemUi, &[][..]),
        (
            GenericFamily::UiMonospace,
            GenericFamily::Monospace,
            mono_names,
        ),
    ] {
        if fonts.generic_families(generic).next().is_some() {
            continue;
        }
        if let Some(preferred) = names.iter().find_map(|name| fonts.family_id(name)) {
            fonts.append_generic_families(generic, std::iter::once(preferred));
        }
        let fallback_ids: SmallVec<[_; 4]> = fonts.generic_families(fallback).collect();
        fonts.append_generic_families(generic, fallback_ids.into_iter());
    }
}

records! {
    #[derive(Clone)]
    /// Font face and instance selected by Parley for a [`GlyphKey`].
    pub struct GlyphFont {
        /// Font data and face index for the rasterizer.
        pub face: FontData,
        /// OpenType normalized variation coordinates in signed F2DOT14 representation.
        pub normalized_coords: Vec<i16>,
        /// Synthetic emboldening and slant requested by font selection.
        pub synthesis: Synthesis,
        /// Typographic cap height in ems for the selected face and variation instance.
        pub cap_height_ratio: f32,
    }
    #[derive(Default)]
    struct CachedTextLayout {
        font_rev: Option<u64>, text: String, style: TextStyle, layout: Arc<TextLayout>,
        numeric: Option<NumericLine>, canonical_width: Option<f32>,
        presentation: TextPresentation, map: Option<Arc<DisplayMap>>, text_x: [f32; 2],
        explicit_isolates: bool,
        rich: Option<Arc<RichText>>, runs: Vec<GlyphRunPaint>, ellipsis: Option<Arc<TextLayout>>,
        paint_spans: PaintSpans, paint_spans_valid: bool,
        content_widths: Option<ContentWidths>,
        intrinsic_sizes: [Option<MeasuredText>; 2], line_width: Option<WidthKey>, cap_trim: Option<CapTrim>,
        editor_line: Option<EditorLine>,
        glyph_key: Option<(WidthKey, bool)>, glyphs: Vec<PositionedGlyph>,
        reveal_groups: Vec<RevealGroup>, has_reveal_groups: bool,
        modifier_unit: Option<TextModifierUnit>,
        probe: Option<ProbeLayout>, layout_bytes: usize,
        changing_misses: u8,
    }
}

#[derive(Debug)]
struct ProbeLayout {
    layout: Arc<TextLayout>,
    width: WidthKey,
    cap_trim: Option<CapTrim>,
}

fn display_map(
    text: &str,
    style: ResolvedTextStyle<'_>,
    ranges: &[Range<usize>],
    mut retained: Option<Arc<DisplayMap>>,
) -> Option<Arc<DisplayMap>> {
    let mut fresh = WhiteSpaceMap::default();
    let (spaces, retained_isolates) = match retained.as_mut().and_then(Arc::get_mut) {
        Some(DisplayMap::Collapsed { spaces, isolates }) => (spaces, Some(isolates)),
        _ => (&mut fresh, None),
    };
    if !spaces.collapse(text, style.white_space) {
        return BidiMap::for_text(text, style.direction, ranges)
            .map(|map| Arc::new(DisplayMap::Isolates(map)));
    }
    let ranges = ranges
        .iter()
        .map(|range| spaces.display_byte(range.start)..spaces.display_byte(range.end))
        .filter(|range| !range.is_empty())
        .collect::<SmallVec<[_; 4]>>();
    let isolates = BidiMap::for_text(spaces.text(), style.direction, &ranges);
    if let Some(slot) = retained_isolates {
        *slot = isolates;
        retained
    } else {
        Some(Arc::new(DisplayMap::Collapsed {
            spaces: fresh,
            isolates,
        }))
    }
}

#[derive(Debug)]
struct RevealGroup {
    glyphs: Range<usize>,
    source_end: usize,
    x: Range<f32>,
    modifier_position: f32,
}

impl CachedTextLayout {
    accessors! {
        fn matches(&self, text: &str, style: ResolvedTextStyle<'_>, scale: f32, font_rev: u64) -> bool =
            self.font_rev == Some(font_rev) && self.scale() == scale
                && self.style.font_size == Length::Px(style.font_size)
                && self.style.resolved(style.font_size) == style && self.text == text;
        fn width_key(&self, width: Option<f32>, scale: f32) -> WidthKey = {
            let depends_on_width = self.numeric.is_none()
                && (self.style().wraps() || self.style.alignment != Alignment::Start
                    || self.layout.is_rtl() || self.style.text_overflow.is_ellipsis());
            width.map(|width| width * scale).filter(|&width| depends_on_width && width.is_finite()
                && self.canonical_width.is_none_or(|canonical| width < canonical))
                .map(|width| width.max(0.0).to_bits())
        };
    }

    fn scale(&self) -> f32 {
        self.numeric
            .map_or_else(|| self.layout.scale(), |line| line.scale)
    }

    fn height(&self) -> f32 {
        self.numeric.map_or_else(
            || self.layout.height() / self.layout.scale(),
            |line| line.height,
        )
    }

    fn style(&self) -> ResolvedTextStyle<'_> {
        let Length::Px(size) = self.style.font_size else {
            unreachable!("cached font size is resolved")
        };
        self.style.resolved(size)
    }

    fn set_line_width(&mut self, width: WidthKey, cap_trim: Option<CapTrim>) {
        let scale = self.layout.scale();
        self.text_x = self.layout.lines().fold([0.0, 0.0], |[lo, hi], line| {
            let metrics = line.metrics();
            let left = metrics.inline_min_coord + metrics.offset;
            [
                lo.min(left / scale),
                hi.max((left + metrics.advance) / scale),
            ]
        });
        self.line_width = Some(width);
        self.cap_trim = cap_trim;
    }

    fn edit_geometry(&self, content: Rect) -> EditGeometry {
        EditGeometry {
            layout: Arc::clone(&self.layout),
            size: [content.width, content.height],
            font_size: self.style().font_size,
            map: self.map.clone(),
            text_x: self.text_x,
            block: self.block(true),
            single_line: self.presentation.single_line,
            editor_vertical: self
                .editor_line(&self.layout)
                .map(|line| line.edit_vertical(self.layout.scale())),
        }
    }

    fn editor_line(&self, layout: &TextLayout) -> Option<EditorLine> {
        self.editor_line.filter(|_| layout.len() == 1)
    }

    fn block(&self, editing: bool) -> TextBlock {
        if let Some(line) = self.numeric {
            return line
                .measured
                .first_line
                .map_or_else(TextBlock::default, |first| first.block);
        }
        if let Some(line) = self.editor_line(&self.layout) {
            return line.block;
        }
        let limit = self.style.max_lines.filter(|_| !editing);
        text_block(&self.layout, line_count(&self.layout, limit), self.cap_trim)
    }

    fn origin(
        &self,
        align: TextVerticalAlign,
        content: Rect,
        scroll: [f32; 2],
        snap: Option<PixelSnap>,
        editing: bool,
    ) -> [f32; 2] {
        let block = if align == TextVerticalAlign::Top
            && self.cap_trim.is_none()
            && self.editor_line(&self.layout).is_none()
        {
            TextBlock::default()
        } else {
            self.block(editing)
        };
        let clamp_center = editing && !self.presentation.single_line;
        align.origin(content, scroll, snap, block, clamp_center)
    }

    fn local_origin(&self, tree: &UiTree, id: NodeId, content: Rect) -> [f32; 2] {
        let edit = tree.text_edit(id);
        let scroll = edit
            .zip(tree.text_selection_surface(id))
            .map_or([0.0; 2], |(edit, root)| {
                edit.project_scroll(
                    &self.edit_geometry(content),
                    tree.is_text_selection_visible(root, id),
                )
            });
        let align = tree.text_alignment(id, edit, tree.authored_semantics(id));
        self.origin(align, content, scroll, tree.text_snap(id), edit.is_some())
    }

    fn projected_origin(&self, tree: &UiTree, id: NodeId, content: Rect) -> [f32; 2] {
        let edit = tree.text_edit(id);
        let sample = tree.text_projection(id);
        let visible = sample.map_or(content, |sample| tree.content_in_box(id, sample.outer));
        let scroll = edit
            .zip(tree.text_selection_surface(id))
            .map_or([0.0; 2], |(edit, root)| {
                edit.project_scroll(
                    &self.edit_geometry(visible),
                    tree.is_text_selection_visible(root, id),
                )
            });
        let align = tree.text_alignment(id, edit, tree.authored_semantics(id));
        tree.presented_text_origin(id, sample, visible, |bounds, snap| {
            self.origin(align, bounds, scroll, snap, edit.is_some())
        })
    }

    fn inline_rects(
        &self,
        editing: bool,
        reveal: Option<usize>,
    ) -> impl Iterator<Item = (u64, Rect)> + '_ {
        let scale = self.layout.scale();
        let limit = self.style.max_lines.filter(|_| !editing);
        let marker = self
            .ellipsis
            .as_deref()
            .filter(|_| !editing)
            .map(TextLayout::width);
        let width = self.line_width.flatten().map(f32::from_bits);
        display_lines(
            &self.layout,
            (&self.text, self.map.as_deref()),
            limit,
            width,
            marker,
            self.style.text_overflow,
        )
        .flat_map(move |(line, cut)| {
            line.items().filter_map(move |item| {
                let PositionedLayoutItem::InlineBox(slot) = item else {
                    return None;
                };
                if let Some(limit) = reveal
                    && self
                        .rich
                        .as_ref()?
                        .inline_boxes
                        .iter()
                        .find(|authored| authored.id == slot.id)?
                        .index
                        >= limit
                {
                    return None;
                }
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
    }

    fn estimated_bytes(&self) -> usize {
        let rich = self.rich.as_ref().map_or(0, |rich| {
            size_of::<RichText>()
                + rich.text.len()
                + rich.spans.capacity() * size_of::<super::TextSpan>()
                + rich.inline_boxes.capacity() * size_of::<super::InlineBox>()
                + rich
                    .spans
                    .iter()
                    .map(|span| {
                        span.font_features.as_ref().map_or(0, spilled_bytes)
                            + span.font_variations.as_ref().map_or(0, spilled_bytes)
                    })
                    .sum::<usize>()
        });
        self.layout_bytes
            .saturating_mul(1 + usize::from(self.probe.is_some()))
            .saturating_add(
                self.text.capacity()
                    + self.glyphs.capacity() * size_of::<PositionedGlyph>()
                    + self.runs.capacity() * size_of::<GlyphRunPaint>()
                    + self.paint_spans.allocated_bytes()
                    + self.reveal_groups.capacity() * size_of::<RevealGroup>()
                    + self.style.font_family.len()
                    + self.style.locale.as_ref().map_or(0, SmolStr::len)
                    + spilled_bytes(&self.style.font_features)
                    + spilled_bytes(&self.style.font_variations)
                    + rich
                    + self.map.as_ref().map_or(0, |map| map.estimated_bytes()),
            )
            .saturating_add(self.ellipsis.as_deref().map_or(0, layout_bytes))
    }
}

fn spilled_bytes<A: smallvec::Array>(values: &SmallVec<A>) -> usize {
    usize::from(values.spilled()) * values.capacity() * size_of::<A::Item>()
}

// A ranged property can introduce two boundaries. Leave room for the first run
// and Parley's separate default style at index zero.
const MAX_STYLE_PUSHES: usize = (u16::MAX as usize - 1) / 2;

struct StyleBudget(usize);

impl StyleBudget {
    fn push<'a>(
        &mut self,
        builder: &mut RangedBuilder<'_, Brush>,
        property: impl Into<StyleProperty<'a, Brush>>,
        range: Range<usize>,
    ) {
        if !range.is_empty()
            && let Some(left) = self.0.checked_sub(1)
        {
            self.0 = left;
            builder.push(property, range);
        }
    }
}

/// Charges for Parley's private shape and line buffers from their source size.
fn layout_bytes(layout: &TextLayout) -> usize {
    (size_of::<TextLayout>() + 2 * size_of::<usize>())
        .saturating_add(layout.text_len().saturating_mul(256))
        .saturating_add(layout.styles().len().saturating_mul(256))
        .saturating_add(layout.inline_boxes().len().saturating_mul(256))
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct CapTrim {
    height: f32,
    trim_descent: bool,
}

#[derive(Debug, Clone, Copy)]
struct EditorLine {
    baseline: f32,
    line_bottom: f32,
    untrimmed_height: f32,
    block: TextBlock,
    content_vertical: [f32; 2],
}

impl EditorLine {
    fn edit_vertical(self, scale: f32) -> [f32; 2] {
        [
            self.content_vertical[0].min(0.0) / scale,
            self.content_vertical[1].max(self.line_bottom) / scale,
        ]
    }
}

fn text_block(layout: &TextLayout, count: usize, trim: Option<CapTrim>) -> TextBlock {
    let last = || count.checked_sub(1).and_then(|index| layout.get(index));
    let untrimmed = if count == layout.len() {
        layout.height()
    } else {
        last().map_or(0.0, |line| line.metrics().block_max_coord)
    };
    let scale = layout.scale();
    let mut block = TextBlock {
        height: untrimmed / scale,
        top_trim: 0.0,
    };
    if let Some(trim) = trim
        && let (Some(first), Some(last)) = (layout.get(0), last())
    {
        let top = (first.metrics().baseline - trim.height).max(0.0);
        let bottom = if trim.trim_descent {
            (untrimmed - last.metrics().baseline).max(0.0)
        } else {
            0.0
        };
        let height = (untrimmed - top - bottom) / scale;
        if height.is_finite() && height > 0.0 && height <= block.height {
            block.height = height;
            block.top_trim = top / scale;
        }
    }
    block
}

#[derive(Clone, Copy, Debug)]
struct MeasuredText {
    size: (f32, f32),
    first_line: Option<FirstLine>,
}

impl MeasuredText {
    fn new(
        layout: &TextLayout,
        width: f32,
        count: usize,
        trim: Option<CapTrim>,
        editor_line: Option<EditorLine>,
    ) -> Self {
        let scale = layout.scale();
        if let Some(line) = editor_line.filter(|_| layout.len() == 1) {
            return Self {
                size: (width / scale, line.block.height),
                first_line: Some(FirstLine {
                    baseline: line.baseline / scale,
                    block: line.block,
                }),
            };
        }
        let block = text_block(layout, count, trim);
        Self {
            size: (width / scale, block.height),
            first_line: layout.get(0).map(|line| FirstLine {
                baseline: line.metrics().baseline / scale,
                block,
            }),
        }
    }
}

#[derive(PartialEq, Eq, Hash)]
struct FontStyleKey {
    family: SmolStr,
    locale: Option<SmolStr>,
    size: u32,
    scale: u32,
    weight: u32,
    font_style: (u8, Option<u32>),
    font_width: u32,
    line_height: (u8, u32),
    letter_spacing: u32,
    word_spacing: u32,
    tabular_nums: bool,
    features: FontFeatureSettings,
    variations: SmallVec<[([u8; 4], u32); 2]>,
    decoration: (
        TextDecorationLine,
        Option<[u32; 4]>,
        Option<u32>,
        Option<u32>,
    ),
    direction: TextDirection,
}

impl FontStyleKey {
    fn new(style: ResolvedTextStyle<'_>, scale: f32) -> Self {
        Self {
            family: style.font_family.clone(),
            locale: style.locale.cloned(),
            size: style.font_size.to_bits(),
            scale: scale.to_bits(),
            weight: style.font_weight.value().to_bits(),
            font_style: match style.font_style {
                FontStyle::Normal => (0, None),
                FontStyle::Italic => (1, None),
                FontStyle::Oblique(angle) => (2, angle.map(f32::to_bits)),
            },
            font_width: style.font_width.to_bits(),
            line_height: match style.line_height {
                LineHeight::MetricsRelative(value) => (0, value.to_bits()),
                LineHeight::FontSizeRelative(value) => (1, value.to_bits()),
                LineHeight::Absolute(value) => (2, value.to_bits()),
            },
            letter_spacing: style.letter_spacing.to_bits(),
            word_spacing: style.word_spacing.to_bits(),
            tabular_nums: style.tabular_nums,
            features: style.font_features.clone(),
            variations: style
                .font_variations
                .iter()
                .map(|&(tag, value)| (tag, value.to_bits()))
                .collect(),
            decoration: (
                style.decoration.line,
                style
                    .decoration
                    .color
                    .map(|color| color.to_array().map(f32::to_bits)),
                style.decoration.thickness.map(f32::to_bits),
                style.decoration.offset.map(f32::to_bits),
            ),
            direction: style.direction,
        }
    }
}

struct ReshapeTrace {
    entries: Vec<LayoutKey>,
    limit: usize,
    overflowed: bool,
}

struct TextShaper {
    #[cfg(test)]
    shapes: usize,
    reshapes: Option<ReshapeTrace>,
    fonts: FontContext,
    fallbacks: fallback::FontFallbacks,
    scratch: LayoutContext<Brush>,
    probe_layout: TextLayout,
    font_db_rev: u64,
    by_face: FxHashMap<u64, SmallVec<[u32; 1]>>,
    instances: Vec<GlyphFont>,
    numeric_profiles: NumericProfiles,
    short_layouts: ShortLayouts,
    ellipses: FxHashMap<FontStyleKey, Weak<TextLayout>>,
    keycaps: VecDeque<KeycapLabel>,
    next_ellipsis_gc: usize,
}

impl TextShaper {
    fn new(system_fonts: bool, short_layouts: ShortLayouts) -> Self {
        let mut collection = Collection::new(CollectionOptions {
            shared: false,
            system_fonts,
        });
        if system_fonts {
            install_system_ui_aliases(&mut collection);
        }
        Self {
            fonts: FontContext {
                collection,
                source_cache: SourceCache::new_shared(),
            },
            scratch: LayoutContext::new(),
            probe_layout: TextLayout::new(),
            fallbacks: Default::default(),
            font_db_rev: 0,
            #[cfg(test)]
            shapes: 0,
            reshapes: None,
            by_face: FxHashMap::default(),
            instances: Vec::new(),
            numeric_profiles: NumericProfiles::default(),
            short_layouts,
            ellipses: FxHashMap::default(),
            keycaps: VecDeque::new(),
            next_ellipsis_gc: 64,
        }
    }

    fn bump_font_revision(&mut self) {
        assert!(self.font_db_rev < u64::MAX, "font revisions exhausted");
        self.font_db_rev += 1;
        self.clear_layouts();
    }

    fn clear_layouts(&mut self) {
        self.ellipses = FxHashMap::default();
        self.numeric_profiles.clear();
        self.short_layouts.clear();
        self.probe_layout.clear();
        self.keycaps.clear();
        self.next_ellipsis_gc = 64;
    }

    /// Release transient font data before an arbitrary collection mutation.
    /// Issued faces and their signatures stay pinned by the resolver. The same blob
    /// and instance can be selected again in a new revision without minting a new ID.
    fn invalidate_font_sources(&mut self) {
        self.fonts.source_cache.prune(0, true);
        self.scratch = LayoutContext::new();
        self.bump_font_revision();
    }

    fn intern(&mut self, run: &Run<'_, Brush>) -> u32 {
        let face = run.font();
        let coords = run.normalized_coords().iter().map(|coord| coord.to_bits());
        let synthesis = run.synthesis();
        let mut hash = FxHasher::default();
        (face.data.id(), face.index).hash(&mut hash);
        run.normalized_coords().len().hash(&mut hash);
        for coord in coords.clone() {
            coord.hash(&mut hash);
        }
        synthesis.embolden().hash(&mut hash);
        synthesis.skew().map(f32::to_bits).hash(&mut hash);
        for (tag, value) in synthesis.variation_settings() {
            tag.hash(&mut hash);
            (if value == 0.0 { 0 } else { value.to_bits() }).hash(&mut hash);
        }
        let ids = self.by_face.entry(hash.finish()).or_default();
        if let Some(id) = ids.iter().copied().find(|&id| {
            let font = &self.instances[id as usize];
            font.face.data.id() == face.data.id()
                && font.face.index == face.index
                && font.synthesis == synthesis
                && font.normalized_coords.iter().copied().eq(coords.clone())
        }) {
            return id;
        }
        assert!(
            self.instances.len() <= u32::MAX as usize,
            "font IDs exhausted"
        );
        let id = self.instances.len() as u32;
        let normalized_coords: Vec<_> = coords.collect();
        let cap_height_ratio = FontRef::from_index(face.data.as_ref(), face.index)
            .ok()
            .and_then(|face| {
                let coords = normalized_coords
                    .iter()
                    .copied()
                    .map(NormalizedCoord::from_bits)
                    .collect::<SmallVec<[NormalizedCoord; 8]>>();
                cap_height_ratio(&face, LocationRef::new(&coords))
            })
            .unwrap_or(FALLBACK_CAP_HEIGHT_RATIO);
        self.instances.push(GlyphFont {
            face: face.clone(),
            normalized_coords,
            synthesis,
            cap_height_ratio,
        });
        ids.push(id);
        id
    }

    fn cap_trim(
        &mut self,
        layout: &TextLayout,
        text: &str,
        style: ResolvedTextStyle<'_>,
        presentation: TextPresentation,
    ) -> Option<CapTrim> {
        let trim_descent = match style.text_box_trim {
            TextBoxTrim::CapAlphabetic => true,
            TextBoxTrim::CapBaseline => false,
            TextBoxTrim::Auto if presentation.optical_control && layout.len() == 1 => true,
            TextBoxTrim::None | TextBoxTrim::Auto => return None,
        };
        let script = CodePointMapData::<Script>::new();
        let anchor = layout.get(0)?.runs().min_by_key(|run| {
            let range = run.text_range();
            let latin = text
                .get(range.clone())
                .is_some_and(|source| source.chars().any(|ch| script.get(ch) == Script::Latin));
            (!latin, range.start)
        });
        let height = anchor.map_or(0.0, |run| {
            let font = self.intern(&run);
            run.font_size() * self.instances[font as usize].cap_height_ratio
        });
        Some(CapTrim {
            height: positive_or(
                height,
                style.font_size * layout.scale() * FALLBACK_CAP_HEIGHT_RATIO,
            ),
            trim_descent,
        })
    }

    fn measure_editor_reference(
        &mut self,
        style: ResolvedTextStyle<'_>,
        scale: f32,
        presentation: TextPresentation,
    ) -> Option<EditorLine> {
        const REFERENCE_CAP: &str = "H";
        let mut layout = std::mem::take(&mut self.probe_layout);
        self.build(&mut layout, REFERENCE_CAP, None, None, style, scale);
        layout.break_all_lines(None);
        let trim = self.cap_trim(&layout, REFERENCE_CAP, style, presentation);
        let metrics = layout.get(0).map(|line| {
            let metrics = line.metrics();
            EditorLine {
                baseline: metrics.baseline,
                line_bottom: metrics.block_max_coord,
                untrimmed_height: layout.height(),
                block: text_block(&layout, 1, trim),
                content_vertical: [
                    metrics.content_block_min_coord,
                    metrics.content_block_max_coord,
                ],
            }
        });
        self.probe_layout = layout;
        metrics
    }

    fn record_reshape(&mut self, key: LayoutKey) {
        #[cfg(test)]
        {
            self.shapes += 1;
        }
        if let Some(reshapes) = &mut self.reshapes {
            if reshapes.entries.len() < reshapes.limit {
                reshapes.entries.push(key);
            } else {
                reshapes.overflowed = true;
            }
        }
    }

    fn builder<'a>(
        &'a mut self,
        text: &'a str,
        style: ResolvedTextStyle<'_>,
        scale: f32,
        regions: &[FontRange<'_>],
        budget: &mut StyleBudget,
    ) -> RangedBuilder<'a, Brush> {
        // Parley quantizes vertical metrics. Glyph advances and pen x remain fractional
        // for the renderer's quarter-pixel x masks, including at fractional surface scales.
        let mut builder = self.font_builder(text, style, scale, regions, budget);
        builder.set_base_direction(match style.direction {
            TextDirection::Auto | TextDirection::Inherit => BaseDirection::Auto,
            TextDirection::Ltr => BaseDirection::Ltr,
            TextDirection::Rtl => BaseDirection::Rtl,
        });
        builder.push_default(StyleProperty::FontSize(style.font_size));
        builder.push_default(style.font_weight);
        builder.push_default(style.font_style);
        builder.push_default(StyleProperty::FontWidth(FontWidth::from_ratio(
            style.font_width,
        )));
        builder.push_default(style.line_height);
        builder.push_default(StyleProperty::LetterSpacing(style.letter_spacing));
        builder.push_default(StyleProperty::WordSpacing(style.word_spacing));
        builder.push_default(StyleProperty::OverflowWrap(style.overflow_wrap));
        builder.push_default(StyleProperty::WordBreak(style.word_break));
        builder.push_default(StyleProperty::WhiteSpaceCollapse(
            style.white_space.collapse(),
        ));
        if !style.font_variations.is_empty() {
            let settings: SmallVec<[FontVariation; 2]> = style
                .font_variations
                .iter()
                .map(|(tag, value)| FontVariation::new(Tag::new(tag), *value))
                .collect();
            builder.push_default(StyleProperty::FontVariations(FontVariations::from(
                settings.as_slice(),
            )));
        }
        builder.push_default(if style.wraps() {
            TextWrapMode::Wrap
        } else {
            TextWrapMode::NoWrap
        });
        builder
    }

    fn prepare_ellipsis(&mut self, key: LayoutKey, entry: &mut CachedTextLayout, width: WidthKey) {
        if !entry.style.text_overflow.is_ellipsis() || entry.ellipsis.is_some() {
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
        let style = entry.style();
        let scale = layout.scale();
        let ellipsis_key = FontStyleKey::new(style, scale);
        if let Some(ellipsis) = self.ellipses.get(&ellipsis_key).and_then(Weak::upgrade) {
            entry.ellipsis = Some(ellipsis);
            return;
        }
        if self.ellipses.len() >= self.next_ellipsis_gc {
            self.ellipses.retain(|_, marker| marker.strong_count() != 0);
            self.next_ellipsis_gc = (2 * self.ellipses.len()).max(64);
        }
        self.record_reshape(key);
        let mut ellipsis = TextLayout::new();
        self.build(&mut ellipsis, ELLIPSIS, None, None, style, scale);
        ellipsis.break_all_lines(None);
        let ellipsis = Arc::new(ellipsis);
        self.ellipses
            .insert(ellipsis_key, Arc::downgrade(&ellipsis));
        entry.ellipsis = Some(ellipsis);
    }

    fn prepare<'a>(
        &mut self,
        key: LayoutKey,
        entry: &mut CachedTextLayout,
        content: TextContent<'_>,
        (style, scale): (ResolvedTextStyle<'_>, f32),
        (presentation, usage): (TextPresentation, PrepareUse),
        isolates: impl FnOnce() -> Option<&'a IsolateSpans>,
    ) -> bool {
        let style = presentation.shaping_style(style);
        let (full_text, rich) = match content {
            TextContent::Plain(text) => (text, None),
            TextContent::Rich(rich) => (rich.text.as_str(), Some(rich)),
        };
        let text = if presentation.reveal_allowed()
            && style.visible_chars_mode == VisibleCharsMode::BeforeShaping
        {
            &full_text[..style.reveal_limit(full_text).unwrap_or(full_text.len())]
        } else {
            full_text
        };
        let plain_public = (usage.shared || usage.numeric_width.is_some())
            && rich.is_none()
            && presentation.reveal_allowed();
        let numeric_width = usage.numeric_width.filter(|_| {
            plain_public
                && presentation == TextPresentation::default()
                && style.visible_chars.is_none()
                && style.visible_ratio.is_none()
                && style.text_modifier_range.is_none()
        });
        let presentation = presentation.shaping_key();
        let (style, scale) = style.normalized(scale);
        let ranges = if presentation.is_masked() {
            &[][..]
        } else {
            isolates()
                .filter(|s| s.source == full_text)
                .map_or(&[][..], |s| &s.ranges)
        };
        let explicit_isolates = !ranges.is_empty();
        let rich = rich.filter(|_| !presentation.is_masked());
        let same_rich = match (entry.rich.as_ref(), rich) {
            (None, None) => true,
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            _ => false,
        };
        let same_shape = same_rich
            || entry
                .rich
                .as_ref()
                .zip(rich)
                .is_some_and(|(a, b)| a.same_shape(b));
        if same_shape
            && entry.presentation == presentation
            && entry.explicit_isolates == explicit_isolates
            && entry.matches(text, style, scale, self.font_db_rev)
            && entry
                .numeric
                .is_none_or(|line| numeric_width.is_some_and(|width| line.fits(style, width)))
        {
            if !same_rich {
                entry.rich = rich.cloned();
                entry.paint_spans_valid = false;
                entry.glyph_key = None;
                return true;
            }
            return false;
        }
        let map = match presentation.mask {
            Some(mask) => Some(Arc::new(DisplayMap::Mask(MaskMap::build(
                text,
                mask,
                presentation.single_line,
            )))),
            None => {
                let clipped;
                let ranges = if text.len() < full_text.len() && !ranges.is_empty() {
                    clipped = ranges
                        .iter()
                        .take_while(|range| range.start < text.len())
                        .map(|range| range.start..range.end.min(text.len()))
                        .collect::<SmallVec<[Range<usize>; 4]>>();
                    clipped.as_slice()
                } else {
                    ranges
                };
                display_map(text, style, ranges, entry.map.take())
            }
        };
        let style_changed = entry.font_rev != Some(self.font_db_rev)
            || entry.scale() != scale
            || entry.style() != style;
        if style_changed {
            entry.ellipsis = None;
        }
        if !presentation.single_line {
            entry.editor_line = None;
        } else if style_changed || entry.editor_line.is_none() {
            entry.editor_line = self.measure_editor_reference(style, scale, presentation);
        }
        let text_changed = entry.font_rev.is_some() && entry.text != text;
        entry.font_rev = Some(self.font_db_rev);
        entry.presentation = presentation;
        entry.explicit_isolates = explicit_isolates;
        entry.rich = rich.cloned();
        entry.paint_spans_valid = false;
        text.clone_into(&mut entry.text);
        entry.style = style.to_cached();
        entry.content_widths = None;
        entry.intrinsic_sizes = [None; 2];
        entry.line_width = None;
        entry.cap_trim = None;
        entry.glyph_key = None;
        entry.has_reveal_groups = false;
        entry.modifier_unit = None;
        entry.probe = None;
        entry.canonical_width = None;
        entry.map = map;
        // Collapsed counters can reuse a proven single line using the display bytes.
        let counter = match entry.map.as_deref() {
            None => Some(text),
            Some(DisplayMap::Collapsed {
                spaces,
                isolates: None,
            }) => Some(spaces.text()),
            _ => None,
        };
        entry.numeric = numeric_width.zip(counter).and_then(|(width, text)| {
            self.prepare_numeric(key, text, style, scale, width, &mut entry.glyphs)
        });
        if let Some(line) = entry.numeric {
            // A numeric entry must not keep the previous content's shape attached to it.
            if entry.layout.text_len() != 0 {
                if let Some(layout) = Arc::get_mut(&mut entry.layout) {
                    layout.clear();
                } else {
                    entry.layout = Arc::default();
                    entry.layout_bytes = 0;
                }
            }
            entry.line_width = Some(None);
            entry.text_x = [0.0, line.measured.size.0];
            entry.cap_trim = line.trim;
            entry.glyph_key = Some((None, false));
            entry.runs.clear();
            entry.reveal_groups.clear();
            entry.ellipsis = None;
            return true;
        }
        let short = (usage.shared && plain_public && entry.map.is_none())
            .then(|| self.short_layouts.slot(text, style, scale))
            .flatten();
        // A node that repeatedly changes to uncached labels keeps exclusive Parley storage;
        // static and toggling short labels continue to share cached layouts.
        let use_short_cache = !text_changed || entry.changing_misses < 2;
        if use_short_cache
            && let Some(layout) =
                short.and_then(|slot| self.short_layouts.get(slot, text, style, scale))
        {
            entry.layout_bytes = layout_bytes(&layout);
            entry.layout = layout;
            self.set_canonical_width(entry);
            return true;
        }
        if text_changed && short.is_some() {
            entry.changing_misses = entry.changing_misses.saturating_add(1);
        }

        self.record_reshape(key);
        if Arc::get_mut(&mut entry.layout).is_none() {
            entry.layout = Arc::default();
            entry.layout_bytes = 0;
        }
        let layout = Arc::make_mut(&mut entry.layout);
        self.build(
            layout,
            entry.map.as_deref().map_or(text, DisplayMap::text),
            rich.map(Arc::as_ref),
            entry.map.as_deref(),
            style,
            scale,
        );
        entry.layout_bytes = entry.layout_bytes.max(layout_bytes(layout));
        if short.is_some()
            || plain_public && style.alignment == Alignment::Start && !layout.is_rtl()
        {
            layout.break_all_lines(None);
            self.set_canonical_width(entry);
            if let Some(slot) = short
                && entry.layout.len() == 1
                && (!text_changed || entry.changing_misses <= 1)
            {
                self.short_layouts.insert(slot, text, style, &entry.layout);
            }
        }
        true
    }

    fn set_canonical_width(&mut self, entry: &mut CachedTextLayout) {
        // A line with negative advances could overflow at a prefix even when its total fits.
        if entry.layout.len() == 1
            && !entry.layout.is_rtl()
            && entry.style.alignment == Alignment::Start
            && entry.layout.full_width().is_finite()
            && entry
                .layout
                .lines()
                .flat_map(|line| line.runs())
                .flat_map(|run| run.clusters())
                .all(|cluster| {
                    cluster.advance() >= 0.0 && cluster.glyphs().all(|glyph| glyph.advance >= 0.0)
                })
        {
            entry.canonical_width = Some(entry.layout.full_width());
        }
        let trim = self.layout_trim(entry, &entry.layout);
        entry.set_line_width(None, trim);
    }

    fn build(
        &mut self,
        layout: &mut TextLayout,
        text: &str,
        rich: Option<&RichText>,
        map: Option<&DisplayMap>,
        style: ResolvedTextStyle<'_>,
        scale: f32,
    ) {
        let spans: SmallVec<[LayoutSpan<'_>; 4]> = rich
            .into_iter()
            .flat_map(|rich| rich.layout_spans(map, text.len()))
            .collect();
        let regions = FontRange::for_text(text.len(), &spans);
        let mut features: SmallVec<[features::FeatureRange; 4]> = regions
            .iter()
            .map(|region| {
                features::FeatureRange::new(region.range.clone(), region.features, style, || {
                    self.feature_family(style, region.features.and(region.family))
                })
            })
            .collect();
        let optical_cap_height = rich
            .filter(|rich| rich.inline_boxes.iter().any(|slot| slot.baseline.is_none()))
            .map(|_| {
                let primary = self.primary_family(style).map(|(font, _)| font);
                let ratio = primary.and_then(|font| {
                    let face = FontRef::from_index(font.blob.as_ref(), font.index).ok()?;
                    let settings = style
                        .font_variations
                        .iter()
                        .map(|(tag, value)| (skrifa::Tag::new(tag), *value));
                    let location = face.axes().location(settings);
                    cap_height_ratio(&face, (&location).into())
                });
                style.font_size * positive_or(ratio.unwrap_or_default(), FALLBACK_CAP_HEIGHT_RATIO)
            });
        for pass in 0..2 {
            let mut budget = StyleBudget(MAX_STYLE_PUSHES);
            let mut builder = self.builder(text, style, scale, &regions, &mut budget);
            for features in &features {
                features.apply(&mut builder, &mut budget);
            }
            run_paint::push_span_metrics(&mut builder, &spans, &mut budget);
            Self::build_layout(
                builder,
                layout,
                (text, rich, map),
                (style, scale),
                optical_cap_height,
            );
            if pass != 0
                || !features::exclude_fallbacks(layout, &mut features, &mut self.fonts.source_cache)
            {
                break;
            }
        }
    }

    fn build_layout(
        mut builder: RangedBuilder<'_, Brush>,
        layout: &mut TextLayout,
        (text, rich, map): (&str, Option<&RichText>, Option<&DisplayMap>),
        (style, scale): (ResolvedTextStyle<'_>, f32),
        optical_cap_height: Option<f32>,
    ) {
        if let Some(direction) = map.and_then(DisplayMap::base_direction) {
            builder.set_base_direction(direction);
        }
        if let Some(rich) = rich {
            if rich.text.contains(RichToken::JOINER) {
                builder.set_line_break_override(Some(&|context| {
                    (context.before == RichToken::JOINER || context.after == RichToken::JOINER)
                        .then_some(false)
                }));
            }
            let mut inserted = SmallVec::<[usize; 4]>::new();
            for slot in &rich.inline_boxes {
                let valid = rich
                    .text
                    .get(slot.index..)
                    .is_some_and(|s| s.starts_with('\u{fffc}'))
                    && [slot.width, slot.height]
                        .into_iter()
                        .all(|v| v.is_finite() && v >= 0.0)
                    && slot.baseline.is_none_or(f32::is_finite);
                if valid && !inserted.contains(&slot.index) {
                    inserted.push(slot.index);
                    let mut slot = slot.clone();
                    if let Some(cap_height) = optical_cap_height
                        && slot.baseline.is_none()
                    {
                        slot.baseline = Some(0.5 * (slot.height + cap_height));
                    }
                    if let Some(map) = map {
                        slot.index = map.display_byte(slot.index, parley::Affinity::Downstream);
                    }
                    if !text
                        .get(slot.index..)
                        .is_some_and(|s| s.starts_with('\u{fffc}'))
                    {
                        continue;
                    }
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
        builder.build_into(layout, text);
        layout.set_alignment(style.alignment, Default::default());
    }

    fn reflow(&mut self, entry: &mut CachedTextLayout, width: WidthKey) {
        if entry.line_width == Some(width) {
            return;
        }
        // Keep one alternate line layout for styled text. Parley reuses its line
        // storage but allocates breaker state each time it computes new breaks.
        let previous_width = entry.line_width.filter(|_| {
            entry
                .rich
                .as_ref()
                .is_some_and(|rich| !rich.spans.is_empty())
        });
        if previous_width.is_none()
            && let Some(layout) = Arc::get_mut(&mut entry.layout)
        {
            layout.break_all_lines(width.map(f32::from_bits));
            let cap_trim = self.layout_trim(entry, &entry.layout);
            entry.set_line_width(width, cap_trim);
            return;
        }
        self.reflow_probe(entry, width);
        let Some(mut probe) = entry.probe.take() else {
            return;
        };
        let cap_trim = probe.cap_trim;
        if let Some(previous_width) = previous_width {
            std::mem::swap(&mut entry.layout, &mut probe.layout);
            probe.width = previous_width;
            probe.cap_trim = entry.cap_trim;
            entry.probe = Some(probe);
        } else {
            entry.layout_bytes = layout_bytes(&probe.layout);
            entry.layout = probe.layout;
        }
        entry.set_line_width(width, cap_trim);
    }

    fn probe<'a>(
        &mut self,
        entry: &'a mut CachedTextLayout,
        width: WidthKey,
    ) -> (&'a TextLayout, Option<CapTrim>) {
        if entry.line_width != Some(width) {
            if entry.glyph_key.is_some() {
                // Keep the last displayed line breaks during Taffy's intrinsic width probes.
                let probe = self.reflow_probe(entry, width);
                return (&probe.layout, probe.cap_trim);
            }
            let Some(layout) = Arc::get_mut(&mut entry.layout) else {
                let probe = self.reflow_probe(entry, width);
                return (&probe.layout, probe.cap_trim);
            };
            layout.break_all_lines(width.map(f32::from_bits));
            let cap_trim = self.layout_trim(entry, &entry.layout);
            entry.set_line_width(width, cap_trim);
        }
        (&entry.layout, entry.cap_trim)
    }

    fn reflow_probe<'a>(
        &mut self,
        entry: &'a mut CachedTextLayout,
        width: WidthKey,
    ) -> &'a ProbeLayout {
        let mut layout = match entry.probe.take() {
            Some(probe) if probe.width == width => return entry.probe.insert(probe),
            Some(probe) => probe.layout,
            None => Arc::clone(&entry.layout),
        };
        Arc::make_mut(&mut layout).break_all_lines(width.map(f32::from_bits));
        let cap_trim = self.layout_trim(entry, &layout);
        entry.probe.insert(ProbeLayout {
            layout,
            width,
            cap_trim,
        })
    }

    fn layout_trim(&mut self, entry: &CachedTextLayout, layout: &TextLayout) -> Option<CapTrim> {
        if entry.editor_line(layout).is_some() {
            None
        } else {
            let text = entry
                .map
                .as_ref()
                .map_or(entry.text.as_str(), |map| map.text());
            self.cap_trim(layout, text, entry.style(), entry.presentation)
        }
    }

    fn measure(&mut self, entry: &mut CachedTextLayout, available: AvailableSpace) -> MeasuredText {
        if let Some(line) = entry.numeric {
            return line.measured;
        }
        let scale = entry.layout.scale();
        let limit = entry.style.max_lines;
        let editor_line = entry.editor_line;
        if let AvailableSpace::Definite(width) = available {
            let width = entry.width_key(Some(width), scale);
            let ellipsis = entry.style.text_overflow.is_ellipsis();
            let (layout, trim) = self.probe(entry, width);
            let count = line_count(layout, limit);
            let mut advance = if count < layout.len() {
                layout
                    .lines()
                    .take(count)
                    .map(line_advance)
                    .fold(0.0, f32::max)
            } else {
                layout.width()
            };
            if let Some(width) = width.filter(|_| ellipsis) {
                advance = advance.min(f32::from_bits(width));
            }
            return MeasuredText::new(layout, advance, count, trim, editor_line);
        }
        let min_content = available == AvailableSpace::MinContent;
        let index = usize::from(!min_content);
        if let Some(size) = entry.intrinsic_sizes[index] {
            return size;
        }
        let widths = entry
            .content_widths
            .get_or_insert_with(|| entry.layout.calculate_content_widths());
        let width = if min_content { widths.min } else { widths.max };
        let key = entry.width_key(min_content.then_some(width), 1.0);
        let (layout, trim) = self.probe(entry, key);
        let width = if min_content {
            width
        } else {
            width.max(layout.width())
        };
        let size = MeasuredText::new(layout, width, line_count(layout, limit), trim, editor_line);
        entry.intrinsic_sizes[index] = Some(size);
        size
    }

    fn measure_single_line(
        &mut self,
        entry: &mut CachedTextLayout,
    ) -> Option<(SingleLineFit, MeasuredText)> {
        let style = entry.style();
        if style.text_overflow.is_ellipsis() {
            return None;
        }
        if let Some(line) = entry.numeric {
            let fit = if !style.wraps() {
                SingleLineFit::Unwrapped
            } else {
                SingleLineFit::AtLeast(line.advance)
            };
            return Some((fit, line.measured));
        }
        let width_independent =
            !style.wraps() && style.alignment == Alignment::Start && !entry.layout.is_rtl();
        let fit = if width_independent {
            SingleLineFit::Unwrapped
        } else {
            SingleLineFit::AtLeast(entry.canonical_width?)
        };
        let (layout, trim) = self.probe(entry, None);
        (layout.len() == 1).then(|| {
            (
                fit,
                MeasuredText::new(layout, layout.width(), 1, trim, None),
            )
        })
    }
}

struct TreeTextInput {
    scale: f32,
    removals: RemovalCursor,
    isolates: FxHashMap<NodeId, IsolateSpans>,
}

struct IsolateSpans {
    source: SmolStr,
    ranges: Box<[Range<usize>]>,
}

/// Shared text cache. Register application fonts before measuring or drawing text.
///
/// Tree operations keep independent entries and raster scales. Plain labels can reuse
/// measured metrics across layout passes. Shaped layouts retain their drawing width
/// and positioned glyphs across measurement probes.
pub struct TextLayoutCache {
    shaper: TextShaper,
    entries: Entries<CachedTextLayout>,
    placeholders: Entries<CachedTextLayout>,
    measured: Entries<MeasuredEntry>,
    measure_scratch: Option<CachedTextLayout>,
    shared_budget: usize,
    trees: FxHashMap<TreeId, TreeTextInput>,
    font_namespace: u64,
}

/// Full text metrics at the node's laid-out width, before display clipping and elision.
#[derive(Debug, Clone, Copy)]
pub struct FullTextMetrics {
    /// Logical width and height, including the active text box trim.
    pub size: [f32; 2],
    /// Number of shaped lines before application of the line limit.
    pub lines: usize,
    /// Maximum number of displayed lines.
    pub max_lines: Option<usize>,
    /// Resolved text overflow policy, including leaf options.
    pub overflow: TextOverflow,
}

impl Default for TextLayoutCache {
    fn default() -> Self {
        Self::with_budget(DEFAULT_LAYOUT_BUDGET)
    }
}

impl fmt::Debug for TextLayoutCache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TextLayoutCache")
            .field("font_namespace", &self.font_namespace)
            .field("font_db_rev", &self.shaper.font_db_rev)
            .field("entries", &self.entries.len())
            .field("measured", &self.measured.len())
            .field("glyph_fonts", &self.shaper.instances.len())
            .finish()
    }
}

impl TextLayoutCache {
    /// Records up to `capacity` Parley shapes by tree and node. Disabled by default.
    /// Placeholder and newly shaped ellipsis runs are attributed to the requesting node.
    pub fn track_reshapes(&mut self, capacity: usize) {
        self.shaper.reshapes = Some(ReshapeTrace {
            entries: Vec::with_capacity(capacity),
            limit: capacity,
            overflowed: false,
        });
    }

    /// Drains the recorded shapes and reports whether the trace dropped any entries.
    pub fn drain_reshapes(&mut self) -> (impl Iterator<Item = (TreeId, NodeId)> + '_, bool) {
        let trace = self.shaper.reshapes.as_mut();
        let mut overflowed = false;
        let entries = trace.map(|trace| {
            overflowed = std::mem::take(&mut trace.overflowed);
            trace.entries.drain(..)
        });
        (entries.into_iter().flatten(), overflowed)
    }

    /// Loads native fonts when the `system-fonts` Cargo feature is enabled.
    #[cfg(all(feature = "system-fonts", not(target_arch = "wasm32")))]
    pub fn with_system_fonts() -> Self {
        Self::with_fonts(true, DEFAULT_LAYOUT_BUDGET)
    }

    /// Starts with the bundled Noto Sans regular face and no OS font discovery.
    #[cfg(feature = "bundled-fonts")]
    pub fn with_bundled_fonts() -> Self {
        let mut cache = Self::new();
        cache.register_font_blob(Blob::new(Arc::new(ttf_noto_sans::REGULAR)));
        cache
    }

    /// Sets the estimated resident text metrics, layout, and glyph budget, in bytes.
    ///
    /// A result larger than the budget is produced on demand but cannot be reused.
    /// Borrowed results can keep that layout alive until the next cache update.
    /// The budget excludes the shaper's scratch space, installed editor snapshots, and
    /// issued font IDs, which remain resolvable for the lifetime of this cache.
    pub fn with_budget(bytes: usize) -> Self {
        Self::with_fonts(false, bytes)
    }

    fn with_fonts(system_fonts: bool, bytes: usize) -> Self {
        let placeholder_bytes = (bytes / 16).min(MAX_PLACEHOLDER_BUDGET);
        let short_layouts = ShortLayouts::new(bytes / 16);
        let shared_budget = bytes - placeholder_bytes - short_layouts.budget();
        // Small caches prioritize keeping their few usable shaped layouts resident.
        let measure_cap = if bytes >= 256 * 1024 { bytes / 4 } else { 0 };
        Self {
            shaper: TextShaper::new(system_fonts, short_layouts),
            entries: Entries::new(shared_budget),
            placeholders: Entries::new(placeholder_bytes),
            measured: Entries::new(measure_cap.saturating_sub(MEASURE_SCRATCH_BUDGET)),
            measure_scratch: None,
            shared_budget,
            trees: FxHashMap::default(),
            font_namespace: fret_render::next_font_namespace(),
        }
    }

    fn sync_entry_budget(&mut self) {
        let scratch = self.measure_scratch.as_ref().map_or(0, |entry| {
            size_of::<CachedTextLayout>() + entry.estimated_bytes()
        });
        let reserved = self.measured.used_bytes().saturating_add(scratch);
        self.entries
            .set_budget(self.shared_budget.saturating_sub(reserved));
    }

    /// Releases cached metrics, shapes, and glyph runs while preserving the font collection,
    /// issued font IDs, and tree text inputs.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.placeholders.clear();
        self.clear_measured();
        self.shaper.clear_layouts();
    }

    fn clear_measured(&mut self) {
        self.measured.clear();
        self.measure_scratch = None;
        self.sync_entry_budget();
    }

    fn bump_font_revision(&mut self) {
        self.clear_measured();
        self.shaper.bump_font_revision();
    }

    pub(crate) fn bind_tree(&mut self, tree: &UiTree, scale: f32) {
        let scale = positive_or(scale, 1.0);
        let id = tree.id();
        if let Some(input) = self.trees.get_mut(&id) {
            input.scale = scale;
            self.prune_removed(tree);
        } else {
            if self.trees.values().any(|input| !input.removals.is_live()) {
                let live = |(owner, _)| {
                    self.trees
                        .get(&owner)
                        .is_none_or(|input| input.removals.is_live())
                };
                self.entries.retain(live);
                self.placeholders.retain(live);
                self.measured.retain(live);
                self.sync_entry_budget();
                self.trees.retain(|_, input| input.removals.is_live());
            }
            self.entries.discard_transient();
            self.placeholders.discard_transient();
            self.trees.insert(
                id,
                TreeTextInput {
                    scale,
                    removals: tree.removal_cursor(),
                    isolates: FxHashMap::default(),
                },
            );
        }
    }

    /// Releases cached layouts and metrics for nodes retired since the previous frame.
    pub fn prune_removed(&mut self, tree: &UiTree) {
        self.entries.discard_transient();
        self.placeholders.discard_transient();
        let owner = tree.id();
        if let Some(input) = self.trees.get_mut(&owner)
            && let Ok(removed) = tree.drain_removals(&mut input.removals)
        {
            for node in removed {
                input.isolates.remove(&node);
                self.entries.remove((owner, node));
                self.placeholders.remove((owner, node));
                self.measured.remove((owner, node));
            }
        } else {
            if let Some(input) = self.trees.get_mut(&owner) {
                input.isolates.retain(|&id, _| tree.kind(id).is_some());
            }
            let live = |(tree_id, id)| owner != tree_id || tree.kind(id).is_some();
            self.entries.retain(live);
            self.placeholders.retain(live);
            self.measured.retain(live);
        }
        self.sync_entry_budget();
    }

    /// Reports whether the current collection has a font family, including caller-loaded fonts.
    pub fn has_fonts(&mut self) -> bool {
        self.shaper.fonts.collection.family_names().next().is_some()
    }

    /// Isolates explicit left-to-right paths or numbers in an RTL paragraph. Ranges are
    /// ordered, disjoint UTF-8 byte ranges in the current source. Edits use automatic
    /// isolation while the source differs. Passing an empty slice restores automatic detection.
    pub fn set_bidi_isolates(
        &mut self,
        tree: &mut UiTree,
        id: NodeId,
        ranges: &[Range<usize>],
    ) -> bool {
        let source = match tree.text_content(id) {
            Some(TextContent::Plain(text)) => text,
            Some(TextContent::Rich(rich)) => rich.text.as_str(),
            _ => return false,
        };
        if ranges
            .iter()
            .any(|r| r.is_empty() || source.get(r.clone()).is_none())
            || ranges.windows(2).any(|pair| pair[0].end > pair[1].start)
        {
            return false;
        }
        let key = (tree.id(), id);
        let previous = self
            .trees
            .get(&key.0)
            .and_then(|input| input.isolates.get(&id));
        if previous.map_or(ranges.is_empty(), |s| {
            s.source.as_str() == source && s.ranges.as_ref() == ranges
        }) {
            return false;
        }
        let source = SmolStr::new(source);
        if !self.trees.contains_key(&key.0) {
            self.bind_tree(tree, 1.0);
        }
        let Some(input) = self.trees.get_mut(&key.0) else {
            return false;
        };
        if ranges.is_empty() {
            input.isolates.remove(&id);
        } else {
            input.isolates.insert(
                id,
                IsolateSpans {
                    source,
                    ranges: ranges.into(),
                },
            );
        }
        self.remove(key);
        if let Some(edit) = tree.text_edits.get_mut(id) {
            edit.invalidate_geometry();
        }
        tree.mark_dirty(
            id,
            crate::DirtyFlags::LAYOUT | crate::DirtyFlags::PAINT | crate::DirtyFlags::A11Y,
        );
        true
    }

    /// Copies and registers fonts as UI, sans-serif, and monospace fallbacks.
    pub fn register_font_bytes(&mut self, bytes: &[u8]) -> usize {
        self.register_font_blob(Blob::new(Arc::new(bytes.to_vec())))
    }

    /// Registers shared font data after existing generic families and returns the accepted face count.
    pub fn register_font_blob(&mut self, data: Blob<u8>) -> usize {
        let fonts = &mut self.shaper.fonts.collection;
        let registered = fonts.register_fonts(data.clone(), None);
        let count = registered.iter().map(|(_, faces)| faces.len()).sum();
        if count == 0 {
            return 0;
        }
        for generic in FALLBACK_GENERICS {
            let mut families = SmallVec::<[_; 4]>::new();
            for id in fonts
                .generic_families(generic)
                .chain(registered.iter().map(|(id, _)| *id))
            {
                if !families.contains(&id) {
                    families.push(id);
                }
            }
            fonts.set_generic_families(generic, families.into_iter());
        }
        let mut color_families: SmallVec<[_; 4]> =
            fonts.generic_families(GenericFamily::Emoji).collect();
        for (family, faces) in registered {
            if !color_families.contains(&family)
                && faces.iter().any(|face| {
                    FontRef::from_index(data.as_ref(), face.index())
                        .is_ok_and(|font| fallback::color_font(&font))
                })
            {
                color_families.push(family);
            }
        }
        if !color_families.is_empty() {
            fonts.set_generic_families(GenericFamily::Emoji, color_families.into_iter());
        }
        self.bump_font_revision();
        count
    }

    fn geometry(
        &mut self,
        tree: &UiTree,
        id: NodeId,
        for_inline_boxes: bool,
    ) -> Option<(&CachedTextLayout, Rect)> {
        let content = tree.text_content(id)?;
        let key = (tree.id(), id);
        let scale = tree
            .text_raster_scale(id)
            .unwrap_or_else(|| self.trees.get(&key.0).map_or(1.0, |input| input.scale));
        if !self.trees.contains_key(&key.0) {
            self.bind_tree(tree, scale);
        }
        let (bounds, style) = tree.text_layout_inputs(id);
        let entry = self.entries.begin(key);
        self.shaper.prepare(
            key,
            entry,
            content,
            (style, scale),
            (
                tree.text_presentation(id),
                PrepareUse {
                    shared: true,
                    numeric_width: None,
                },
            ),
            || self.trees.get(&key.0)?.isolates.get(&key.1),
        );
        let width = entry.width_key(Some(bounds.width), entry.layout.scale());
        self.shaper.reflow(entry, width);
        if for_inline_boxes && entry.rich.is_some() && tree.text_edit(id).is_none() {
            self.shaper.prepare_ellipsis(key, entry, width);
        }
        Some((self.entries.finish(key), bounds))
    }

    pub(super) fn editor_view(
        &mut self,
        tree: &UiTree,
        root: NodeId,
        id: NodeId,
    ) -> Option<EditorView> {
        let edit = tree.text_edit(id)?;
        let (entry, content) = self.geometry(tree, id, false)?;
        let sample = tree.text_projection(id);
        let visible = sample.map_or(content, |sample| tree.content_in_box(id, sample.outer));
        let geometry = entry.edit_geometry(visible);
        let scroll = edit.project_scroll(&geometry, tree.is_text_selection_visible(root, id));
        let align = tree.text_alignment(id, Some(edit), tree.authored_semantics(id));
        let origin = tree.presented_text_origin(id, sample, visible, |bounds, snap| {
            entry.origin(align, bounds, scroll, snap, true)
        });
        self.entries.discard_transient();
        Some(EditorView {
            geometry,
            content: sample.map_or(visible, |sample| {
                tree.content_in_box(id, sample.draw_bounds())
            }),
            origin,
            scroll,
        })
    }

    /// Installs current editor geometry for input after a caller-managed layout.
    ///
    /// Native text layout already does this. Drawing, IME queries, and semantic reads
    /// project current geometry without installing it.
    pub fn refresh_editor(&mut self, tree: &mut UiTree, root: NodeId, id: NodeId) -> Option<()> {
        let EditorView {
            geometry, scroll, ..
        } = self.editor_view(tree, root, id)?;
        if tree.text_edits.get_mut(id)?.set_geometry(geometry, scroll) {
            tree.mark_semantics(id);
        }
        Some(())
    }

    pub(crate) fn reveal_focused_editor(&mut self, tree: &mut UiTree, root: NodeId, id: NodeId) {
        if !tree.is_text_selection_visible(root, id) {
            return;
        }
        let Some(EditorView {
            geometry,
            origin,
            scroll,
            ..
        }) = self.editor_view(tree, root, id)
        else {
            return;
        };
        let Some(edit) = tree.text_edits.get_mut(id) else {
            return;
        };
        let mapping_changed = edit.set_geometry(geometry, scroll);
        let caret = edit.caret_to_reveal(origin);
        if mapping_changed {
            tree.mark_semantics(id);
        }
        if let Some(caret) = caret {
            tree.reveal_in_scroll_ancestors(root, id, caret);
            tree.reconcile_active_pointer_hover();
        }
    }

    /// Measures public text before elision in the same logical units as layout.
    pub fn full_text_metrics(&mut self, tree: &UiTree, id: NodeId) -> Option<FullTextMetrics> {
        let (entry, _) = self.geometry(tree, id, false)?;
        let metrics = (!entry.presentation.is_masked()).then(|| {
            let layout = &entry.layout;
            let (width, height, lines) = entry.numeric.map_or_else(
                || {
                    let lines = layout.len();
                    let width = layout.lines().map(line_advance).fold(0.0, f32::max);
                    (
                        width / layout.scale(),
                        text_block(layout, lines, entry.cap_trim).height,
                        lines,
                    )
                },
                |line| (line.measured.size.0, line.measured.size.1, 1),
            );
            FullTextMetrics {
                size: [width, height],
                lines,
                max_lines: entry.style.max_lines.map(|limit| limit.get() as usize),
                overflow: entry.style.text_overflow,
            }
        });
        self.entries.discard_transient();
        metrics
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
            .filter(|(entry, _)| !entry.presentation.is_masked())
            .map(|(entry, content)| {
                let [x, y] = entry.local_origin(tree, id, content);
                let origin = Rect::new(x - outer.x, y - outer.y, content.width, content.height);
                (entry, origin)
            })
            .into_iter()
            .flat_map(|(entry, origin)| {
                entry.layout.lines().map(move |line| {
                    let m = line.metrics();
                    let (top, bottom) = entry
                        .editor_line(&entry.layout)
                        .map_or((m.block_min_coord, m.block_max_coord), |line| {
                            (0.0, line.line_bottom)
                        });
                    let left = m.inline_min_coord + m.offset;
                    let right = line.items().last().map_or(left, |item| match item {
                        parley::PositionedLayoutItem::GlyphRun(run) => run.offset() + run.advance(),
                        parley::PositionedLayoutItem::InlineBox(inline) => inline.x + inline.width,
                    });
                    let (left, right) = if entry.layout.is_rtl() {
                        (left + m.hanging_advance, right)
                    } else {
                        (left, right - m.hanging_advance)
                    };
                    let [x0, y0, x1, y1] = [left, top, right.max(left), bottom].map(f64::from);
                    let bounds =
                        logical_rect(&entry.layout, origin, BoundingBox::new(x0, y0, x1, y1));
                    let range = line.text_range();
                    (
                        entry
                            .map
                            .as_ref()
                            .map_or_else(|| range.clone(), |map| map.source_range(range.clone())),
                        bounds,
                    )
                })
            })
    }

    /// Full logical text runs with character geometry relative to the node's layout box.
    /// Private text never leaves the text cache through this projection.
    pub fn semantic_runs(&mut self, tree: &UiTree, id: NodeId) -> Option<Vec<SemanticTextRun>> {
        if tree
            .surface_ancestors(id)
            .any(|ancestor| !tree.eligibility(ancestor).is_a11y_projected())
        {
            return None;
        }
        let outer = tree.bounds(id).unwrap_or_default();
        let (entry, content) = self.geometry(tree, id, false)?;
        let local_content = tree.local_content_bounds(id).unwrap_or_else(|| {
            Rect::new(
                content.x - outer.x,
                content.y - outer.y,
                content.width,
                content.height,
            )
        });
        let runs = (!entry.presentation.is_masked()).then(|| {
            let [x, y] = entry.local_origin(tree, id, local_content);
            let origin = Rect::new(x, y, local_content.width, local_content.height);
            shape_runs(
                &entry.text,
                &entry.layout,
                origin,
                entry.map.as_deref(),
                entry
                    .editor_line(&entry.layout)
                    .map(|line| line.content_vertical),
            )
        });
        self.entries.discard_transient();
        runs
    }

    /// Inline box positions relative to the text content origin, in logical pixels.
    pub fn inline_boxes(
        &mut self,
        tree: &UiTree,
        id: NodeId,
    ) -> impl Iterator<Item = (u64, Rect)> + '_ {
        let preserve_text = tree.text_edit(id).is_some();
        let reveal = tree.text_content(id).and_then(|content| {
            after_shape_limit(
                tree.text_layout_inputs(id).1,
                tree.text_presentation(id),
                content.as_str(),
            )
        });
        self.geometry(tree, id, true)
            .filter(|(entry, _)| entry.rich.is_some())
            .into_iter()
            .flat_map(move |(entry, _)| {
                let top_trim = entry.block(preserve_text).top_trim;
                entry
                    .inline_rects(preserve_text, reveal)
                    .map(move |(slot, rect)| (slot, rect.translated([0.0, -top_trim])))
            })
    }

    fn link_at(&mut self, tree: &UiTree, id: NodeId, local_point: [f32; 2]) -> Option<RichSpanHit> {
        let result = (|| {
            if !tree.has_painted_text_branch(id) {
                return None;
            }
            let outer = tree.bounds(id)?;
            let point = [outer.x + local_point[0], outer.y + local_point[1]];
            let [surface_x, surface_y] = tree.node_to_surface(id)?.point(point)?;
            if !tree.clip_in_surface(id)?.contains(surface_x, surface_y) {
                return None;
            }
            let (_, style) = tree.text_layout_inputs(id);
            let presentation = tree.text_presentation(id);
            let (entry, bounds) = self.geometry(tree, id, true)?;
            let rich = entry.rich.as_ref()?;
            let keep_full = tree.text_edit(id).is_some();
            let axes = text_clip_axes(tree, id, bounds, (style, presentation), entry).0;
            if axes != [false; 2]
                && !tree
                    .padding_clip(id, outer, axes)
                    .resolve(tree.text_snap(id))
                    .contains(point)
            {
                return None;
            }
            let [origin_x, origin_y] = entry.projected_origin(tree, id, bounds);
            let scale = entry.layout.scale();
            let [x, y] = [(point[0] - origin_x) * scale, (point[1] - origin_y) * scale];
            let marker = (!keep_full)
                .then(|| entry.ellipsis.as_deref().map(TextLayout::width))
                .flatten();
            let limit = entry.style.max_lines.filter(|_| !keep_full);
            let width = entry.line_width.flatten().map(f32::from_bits);
            let reveal = after_shape_limit(style, presentation, &entry.text);
            for (line, cut) in display_lines(
                &entry.layout,
                (&entry.text, entry.map.as_deref()),
                limit,
                width,
                marker,
                entry.style.text_overflow,
            ) {
                let metrics = line.metrics();
                if y < metrics.block_min_coord || y >= metrics.block_max_coord {
                    continue;
                }
                let (x, shift) = match cut.as_ref() {
                    Some(cut) => cut.parts.iter().find_map(|part| {
                        part.inline
                            .contains(&(x - part.dx))
                            .then_some((x - part.dx, part.dx))
                    })?,
                    None => (x, 0.0),
                };
                let (cluster, _) = Cluster::from_point_exact(&entry.layout, x, y)?;
                let start = cluster.visual_offset()?;
                if !(start..start + cluster.advance()).contains(&x) {
                    return None;
                }
                if let Some(limit) = reveal
                    && entry.map.as_ref().map_or(cluster.text_range().end, |map| {
                        map.source_end(cluster.text_range().end)
                    }) > limit
                {
                    return None;
                }
                let byte = cluster.text_range().start;
                let byte = entry.map.as_ref().map_or(byte, |map| map.source_byte(byte));
                return rich.spans.iter().rev().find_map(|span| {
                    let link_id = span.link_id.as_ref()?;
                    if !span.range.contains(&byte) || rich.text.get(span.range.clone()).is_none() {
                        return None;
                    }
                    Some(RichSpanHit {
                        span: RichSpan {
                            range: span.range.clone(),
                            link_id: link_id.clone(),
                        },
                        bounds: Rect::new(
                            origin_x - outer.x + (start + shift) / scale,
                            origin_y - outer.y + metrics.block_min_coord / scale,
                            cluster.advance() / scale,
                            (metrics.block_max_coord - metrics.block_min_coord) / scale,
                        ),
                    })
                });
            }
            None
        })();
        self.entries.discard_transient();
        result
    }

    accessors! {
        /// Creates a text layout cache using the default entry budget.
        pub fn new() -> Self = Self::default();
        /// Process-unique namespace for the local font IDs issued by this cache.
        pub fn font_namespace(&self) -> u64 = self.font_namespace;
        /// Monotonic revision bumped whenever [`Self::font_collection_mut`] is accessed.
        pub fn font_db_rev(&self) -> u64 = self.shaper.font_db_rev;
        /// Returns the font namespace and revision needed to interpret this cache's glyph keys.
        pub fn font_scope(&self) -> FontScope = FontScope { namespace: self.font_namespace, revision: self.shaper.font_db_rev };
        /// Resolves a font id issued by this cache for glyph rasterization.
        pub fn font(&self, font_id: u32) -> Option<&GlyphFont> = self.shaper.instances.get(font_id as usize);
        /// Releases the retained layout for this exact tree and node.
        pub fn remove(&mut self, key: (TreeId, NodeId)) -> () = {
            self.entries.remove(key);
            self.placeholders.remove(key);
            self.measured.remove(key);
            self.sync_entry_budget();
        };
        /// Accesses the font database for registration and fallback configuration.
        /// Existing layouts are invalidated on their next use.
        pub fn font_collection_mut(&mut self) -> &mut Collection = {
            self.clear_measured();
            self.shaper.invalidate_font_sources();
            &mut self.shaper.fonts.collection
        };
        /// Borrows the font configuration without invalidating any cached layouts.
        pub fn font_collection(&self) -> &Collection = &self.shaper.fonts.collection;
        /// Peeks at glyphs matching the current text, style, width, scale, and font revision.
        /// [`Self::shape_glyph_runs`] refreshes stale glyphs on demand.
        pub fn glyphs(
            &self, key: (TreeId, NodeId), text: &str, style: ResolvedTextStyle<'_>, max_width: Option<f32>, scale: f32,
        ) -> Option<&[PositionedGlyph]> = {
            let entry = self.entries.get(key)?;
            let (style, scale) = style.normalized(scale);
            let available = max_width.map_or(AvailableSpace::MaxContent, AvailableSpace::Definite);
            let width = entry.width_key(max_width, entry.scale());
            (entry.glyph_key == Some((width, false)) && entry.rich.is_none()
                && entry.presentation == TextPresentation::default()
                && entry.numeric.is_none_or(|line| line.fits(style, available))
                && entry.matches(text, style, scale, self.shaper.font_db_rev)).then_some(&entry.glyphs)
        };
        /// Returns the visual-order glyphs for a node at `max_width` in logical pixels.
        ///
        /// Each [`PositionedGlyph`]'s `(x, y)` is the **pen/baseline origin** in logical y-down pixels
        /// relative to the text node's top-left corner (matching `parley::GlyphRun::positioned_glyphs`).
        /// [`GlyphKey::size_px_q4`] uses quantized physical pixel sizes.
        pub fn shape_glyph_runs(
            &mut self, key: (TreeId, NodeId), text: &str, style: ResolvedTextStyle<'_>,
            max_width: Option<f32>, scale: f32,
        ) -> &[PositionedGlyph] = &self.shape(key, text.into(), style, (max_width, scale), TextPresentation::default(), (ShapePurpose::Display, false)).glyphs;
        pub(crate) fn may_paint(&self, tree: &UiTree, (id, outer): (NodeId, Rect), offset: [f32; 2], clip: Rect,
            (scale, root_font_size, snap): (f32, f32, Option<PixelSnap>),
        ) -> bool = {
            let Some(TextContent::Plain(value)) = tree.text_content(id) else { return true; };
            let (bounds, style) = tree.text_layout_inputs_at(id, outer, root_font_size);
            let y = bounds.y + offset[1];
            let margin = 2.0 * style.font_size.max(DEFAULT_ROOT_FONT_SIZE)
                + style.shadow.map_or(0.0, |shadow| shadow.offset[1].abs().max(0.0))
                + style.stroke.map_or(0.0, |stroke| stroke.width.max(0.0) * 0.5)
                + tree.glyph_effect(style).map_or(0.0, |sample| sample.effect.displacement());
            if y - margin >= clip.y + clip.height { return false; }
            // Above the clip, multiline text may extend below its allocated box.
            let raw_presentation = tree.text_presentation(id);
            let (style, scale) = raw_presentation.shaping_style(style).normalized(scale);
            let presentation = raw_presentation.shaping_key();
            let edit = tree.text_edit(id);
            let align = tree.text_alignment(id, edit, tree.authored_semantics(id));
            if let Some(entry) = self.entries.get((tree.id(), id)).filter(|entry| {
                entry.presentation == presentation && entry.matches(value, style, scale, self.font_db_rev())
                    && entry.line_width == Some(entry.width_key(Some(bounds.width), scale))
                    && entry.numeric.is_none_or(|line| line.fits(style, AvailableSpace::Definite(bounds.width)))
            }) {
                let origin = entry.origin(align, bounds, [0.0; 2], snap, edit.is_some());
                return origin[1] + offset[1] + entry.height() + margin > clip.y;
            }
            if raw_presentation == TextPresentation::default()
                && edit.is_none()
                && self.trees.get(&tree.id()).and_then(|input| input.isolates.get(&id)).is_none()
                && let Some(input) = MeasureInput::new(TextContent::Plain(value), style, scale, self.font_db_rev())
                && let Some(measured) = self.measured.get((tree.id(), id)).filter(|entry| entry.matches(input))
                && let Some(size) = measured.metrics.get(AvailableSpace::Definite(bounds.width), input.scale)
            {
                let block = size.first_line.map_or_else(
                    || TextBlock { height: size.size.1, top_trim: 0.0 },
                    |first| first.block,
                );
                let origin = align.origin(bounds, [0.0; 2], snap, block, false);
                return origin[1] + offset[1] + size.size.1 + block.top_trim + margin > clip.y;
            }
            true
        };
    }

    /// Measures a Taffy probe in logical pixels at `scale` physical pixels per logical pixel.
    pub fn measure_intrinsic<'a>(
        &mut self,
        key: (TreeId, NodeId),
        content: impl Into<TextContent<'a>>,
        style: ResolvedTextStyle<'_>,
        available_width: AvailableSpace,
        scale: f32,
    ) -> (f32, f32) {
        let content = content.into();
        if let Some(size) = self.measure_plain(key, content, style, available_width, scale) {
            return size.size;
        }
        self.measure_presented(
            key,
            content,
            style,
            (available_width, scale),
            TextPresentation::default(),
            false,
        )
        .size
    }

    fn measure_plain(
        &mut self,
        key: LayoutKey,
        content: TextContent<'_>,
        style: ResolvedTextStyle<'_>,
        available_width: AvailableSpace,
        scale: f32,
    ) -> Option<MeasuredText> {
        if self.measured.budget() == 0 {
            return None;
        }
        let isolates = self
            .trees
            .get(&key.0)
            .and_then(|input| input.isolates.get(&key.1));
        let input = MeasureInput::new(content, style, scale, self.font_db_rev())
            .filter(|_| isolates.is_none());
        let Some(input) = input else {
            self.entries.discard_transient();
            if self.measured.remove(key).is_some() {
                self.sync_entry_budget();
            }
            return None;
        };
        let mut metrics = self
            .measured
            .get(key)
            .filter(|entry| entry.matches(input))
            .map_or_else(Default::default, |entry| entry.metrics);
        if let Some(size) = metrics.get(available_width, input.scale) {
            self.entries.discard_transient();
            self.measured.touch(key);
            return Some(size);
        }

        let resident = self.entries.get(key).is_some();
        let entry = if resident {
            self.entries.begin(key)
        } else {
            self.entries.discard_transient();
            self.measure_scratch.get_or_insert_with(Default::default)
        };
        self.shaper.prepare(
            key,
            entry,
            content,
            (input.style, input.scale),
            (
                TextPresentation::default(),
                PrepareUse {
                    shared: resident,
                    numeric_width: Some(available_width),
                },
            ),
            || None,
        );
        if metrics.single_line.is_none() {
            metrics.single_line = self.shaper.measure_single_line(entry);
        }
        let size = self.shaper.measure(entry, available_width);
        metrics.record(available_width, size);
        let stored =
            if metrics.single_line.is_some() || metrics.intrinsic.iter().any(Option::is_some) {
                MeasuredEntry::store(&mut self.measured, key, input, metrics)
            } else {
                self.measured.remove(key);
                false
            };
        let reusable = stored && metrics.get(available_width, input.scale).is_some();
        if resident {
            self.sync_entry_budget();
            self.entries.finish(key);
            self.entries.discard_transient();
        } else if !reusable {
            // Width-sensitive or rejected probes keep their normal shape and alternate line layout.
            if let Some(entry) = self.measure_scratch.take() {
                self.sync_entry_budget();
                let bytes = entry.estimated_bytes();
                self.entries.insert(key, entry, bytes);
            } else {
                self.sync_entry_budget();
            }
        } else {
            if entry.estimated_bytes() > MEASURE_SCRATCH_BUDGET - size_of::<CachedTextLayout>() {
                self.measure_scratch = None;
            }
            self.sync_entry_budget();
        }
        Some(size)
    }

    fn measure_presented(
        &mut self,
        key: LayoutKey,
        content: TextContent<'_>,
        style: ResolvedTextStyle<'_>,
        (available_width, scale): (AvailableSpace, f32),
        presentation: TextPresentation,
        placeholder: bool,
    ) -> MeasuredText {
        let entries = if placeholder {
            &mut self.placeholders
        } else {
            &mut self.entries
        };
        let entry = entries.begin(key);
        let usage = PrepareUse {
            shared: !placeholder,
            numeric_width: (!placeholder).then_some(available_width),
        };
        self.shaper.prepare(
            key,
            entry,
            content,
            (style, scale),
            (presentation, usage),
            || {
                if placeholder {
                    None
                } else {
                    self.trees.get(&key.0)?.isolates.get(&key.1)
                }
            },
        );
        let size = self.shaper.measure(entry, available_width);
        entries.finish(key);
        entries.discard_transient();
        size
    }

    pub(crate) fn measure_leaf(
        &mut self,
        key: LayoutKey,
        content: TextContent<'_>,
        style: ResolvedTextStyle<'_>,
        (width, scale): (AvailableSpace, f32),
        (presentation, placeholder, has_editor): (TextPresentation, Option<&str>, bool),
    ) -> ((f32, f32), Option<FirstLine>) {
        if !has_editor && placeholder.is_none() && presentation == TextPresentation::default() {
            if let Some(size) = self.measure_plain(key, content, style, width, scale) {
                return (size.size, size.first_line);
            }
        } else if self.measured.remove(key).is_some() {
            self.sync_entry_budget();
        }
        if presentation.is_masked() {
            // Intrinsic layout depends on public editor metrics and the authored hint.
            // Keep this probe in the placeholder cache so it leaves the editor geometry intact.
            let baseline = self.measure_presented(
                key,
                placeholder.unwrap_or_default().into(),
                style,
                (width, scale),
                TextPresentation {
                    mask: None,
                    ..presentation
                },
                true,
            );
            return (baseline.size, baseline.first_line);
        }
        let draft =
            self.measure_presented(key, content, style, (width, scale), presentation, false);
        let Some(hint) = placeholder else {
            return (draft.size, draft.first_line);
        };
        let hint = self.measure_presented(
            key,
            hint.into(),
            style,
            (width, scale),
            TextPresentation {
                mask: None,
                ..presentation
            },
            true,
        );
        (
            (hint.size.0.max(draft.size.0), hint.size.1.max(draft.size.1)),
            hint.first_line.or(draft.first_line),
        )
    }

    fn shape(
        &mut self,
        key: LayoutKey,
        content: TextContent<'_>,
        style: ResolvedTextStyle<'_>,
        (max_width, scale): (Option<f32>, f32),
        presentation: TextPresentation,
        (purpose, track_reveal): (ShapePurpose, bool),
    ) -> &CachedTextLayout {
        let placeholder = purpose == ShapePurpose::Placeholder;
        if (purpose != ShapePurpose::Display
            || presentation != TextPresentation::default()
            || matches!(content, TextContent::Rich(_)))
            && self.measured.remove(key).is_some()
        {
            self.sync_entry_budget();
        }
        let entries = if placeholder {
            &mut self.placeholders
        } else {
            &mut self.entries
        };
        let entry = entries.begin(key);
        let usage = PrepareUse {
            shared: purpose == ShapePurpose::Display,
            numeric_width: (purpose == ShapePurpose::Display && !track_reveal)
                .then(|| max_width.map_or(AvailableSpace::MaxContent, AvailableSpace::Definite)),
        };
        let updated = self.shaper.prepare(
            key,
            entry,
            content,
            (style, scale),
            (presentation, usage),
            || {
                if placeholder {
                    None
                } else {
                    self.trees.get(&key.0)?.isolates.get(&key.1)
                }
            },
        );
        let scale = entry.scale();
        let modifier_unit = style
            .text_modifier_range
            .map(|modifier| modifier.unit)
            .filter(|_| !presentation.is_masked());
        let width = entry.width_key(max_width, scale);
        let preserve_text = purpose == ShapePurpose::Edit
            && (entry.style.max_lines.is_some() || entry.style.text_overflow.is_ellipsis());
        let glyph_key = (width, preserve_text);
        let track_groups = track_reveal || modifier_unit.is_some();
        let reuse_glyphs = entry.glyph_key == Some(glyph_key)
            && (entry.numeric.is_some()
                || (!track_groups || entry.has_reveal_groups)
                    && entry.modifier_unit == modifier_unit);
        if !updated && entry.line_width == Some(width) && reuse_glyphs {
            return entries.finish_reused(key);
        }
        self.shaper.reflow(entry, width);
        if reuse_glyphs {
            return entries.finish(key);
        }
        if !preserve_text {
            self.shaper.prepare_ellipsis(key, entry, width);
        }
        entry.glyphs.clear();
        entry.runs.clear();
        entry.reveal_groups.clear();
        let decoration = entry.style.decoration;
        if !entry.paint_spans_valid {
            entry.paint_spans.rebuild(
                entry.rich.as_deref(),
                entry.map.as_deref(),
                entry.layout.text_len(),
            );
            entry.paint_spans_valid = true;
        }
        let paint_spans = &entry.paint_spans;
        let styled = !paint_spans.is_empty() || !decoration.line.is_empty();
        let track_clusters = track_groups || !paint_spans.is_empty();
        let editor_line = entry.editor_line(&entry.layout);
        let units = ModifierUnits::new(modifier_unit, &entry.text, entry.layout.lines().count());
        let mut append = |glyph_run: GlyphRun<'_, Brush>,
                          range: Range<usize>,
                          [dx, dy]: [f32; 2],
                          block: [f32; 2],
                          (groups, prior, marker_source, line): (
            &[VisualGroup],
            usize,
            Option<usize>,
            usize,
        )| {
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
            let mut x = glyph_run.offset() + skipped + dx;
            let left = x;
            let mut append_span = |count, span| {
                let first = entry.glyphs.len();
                let mut advance = 0.0;
                entry
                    .glyphs
                    .extend(glyphs.by_ref().take(count).map(|glyph| {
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
                if styled && first < entry.glyphs.len() {
                    entry.runs.push(GlyphRunPaint::new(
                        &glyph_run,
                        first..entry.glyphs.len(),
                        [x, advance],
                        [dy, block[0], block[1]],
                        scale,
                        (decoration, span),
                    ));
                }
                x += advance;
            };
            if marker_source.is_some() || paint_spans.is_empty() {
                append_span(range.len(), Default::default());
            } else {
                paint_spans.split(groups, prior + range.start..prior + range.end, append_span);
            }
            if track_groups && start != entry.glyphs.len() {
                if let Some(marker_source) = marker_source {
                    entry.reveal_groups.push(RevealGroup {
                        glyphs: start..entry.glyphs.len(),
                        source_end: marker_source,
                        x: left / scale..x / scale,
                        modifier_position: units.position(marker_source.saturating_sub(1), line),
                    });
                } else {
                    let first = prior + range.start;
                    let end = first + entry.glyphs.len() - start;
                    let index = groups.partition_point(|group| group.glyphs.end <= first);
                    for group in groups[index..]
                        .iter()
                        .take_while(|group| group.glyphs.start < end)
                    {
                        let source_start = entry
                            .map
                            .as_ref()
                            .map_or(group.text.start, |map| map.source_byte(group.text.start));
                        entry.reveal_groups.push(RevealGroup {
                            glyphs: start + group.glyphs.start.saturating_sub(first)
                                ..start + group.glyphs.end.min(end) - first,
                            source_end: entry
                                .map
                                .as_ref()
                                .map_or(group.text.end, |map| map.source_end(group.text.end)),
                            x: (group.x.start + dx) / scale..(group.x.end + dx) / scale,
                            modifier_position: units.position(source_start, line),
                        });
                    }
                }
            }
        };
        let (limit, ellipsis) = if preserve_text {
            (None, None)
        } else {
            (entry.style.max_lines, entry.ellipsis.as_deref())
        };
        let mut groups = SmallVec::<[VisualGroup; 32]>::new();
        for (line_index, (line, cut)) in display_lines(
            &entry.layout,
            (&entry.text, entry.map.as_deref()),
            limit,
            width.map(f32::from_bits),
            ellipsis.map(TextLayout::width),
            entry.style.text_overflow,
        )
        .enumerate()
        {
            if track_clusters {
                groups.clear();
                groups.extend(visual_groups(line).filter(|group| !group.glyphs.is_empty()));
            }
            let metrics = line.metrics();
            let baseline = editor_line.map_or(metrics.baseline, |line| line.baseline);
            let dy = editor_line.map_or(0.0, |_| baseline - metrics.baseline);
            let marker = cut.as_ref().and_then(|cut| {
                let x = cut.marker_x?;
                let marker_line = ellipsis?.get(0)?;
                let y = baseline - marker_line.metrics().baseline;
                marker_line.items().find_map(|item| match item {
                    PositionedLayoutItem::GlyphRun(run) => Some((run, 0..usize::MAX, [x, y])),
                    PositionedLayoutItem::InlineBox(_) => None,
                })
            });
            let block = editor_line.map_or(
                [
                    metrics.content_block_min_coord,
                    metrics.content_block_max_coord,
                ],
                |line| line.content_vertical,
            );
            if let Some(cut) = cut {
                let marker_source = line.text_range().end;
                let marker_source = entry
                    .map
                    .as_ref()
                    .map_or(marker_source, |map| map.source_end(marker_source));
                for (index, part) in cut.parts.iter().enumerate() {
                    if index == 1
                        && let Some((run, range, offset)) = marker.clone()
                    {
                        append(
                            run,
                            range,
                            offset,
                            block,
                            (&[], 0, Some(marker_source), line_index),
                        );
                    }
                    if part.glyphs.is_empty() {
                        continue;
                    }
                    let mut prior = 0;
                    for item in line.items() {
                        let PositionedLayoutItem::GlyphRun(run) = item else {
                            continue;
                        };
                        let count = run.glyphs().count();
                        let range = part.glyph_range(prior, count);
                        if !range.is_empty() {
                            append(
                                run,
                                range,
                                [part.dx, dy],
                                block,
                                (&groups, prior, None, line_index),
                            );
                        }
                        prior += count;
                    }
                }
            } else {
                let mut prior = 0;
                for item in line.items() {
                    if let PositionedLayoutItem::GlyphRun(run) = item {
                        let count = if track_clusters {
                            run.glyphs().count()
                        } else {
                            0
                        };
                        append(
                            run,
                            0..if track_clusters { count } else { usize::MAX },
                            [0.0, dy],
                            block,
                            (&groups, prior, None, line_index),
                        );
                        prior += count;
                    }
                }
            }
        }
        entry.glyph_key = Some(glyph_key);
        entry.has_reveal_groups = track_groups;
        entry.modifier_unit = modifier_unit;
        entries.finish(key)
    }

    pub(crate) fn paint(
        &mut self,
        tree: &UiTree,
        root: NodeId,
        (id, outer, sample): (NodeId, Rect, Option<crate::spatial::ProjectedBox>),
        (content, scale, root_font_size, snap): (TextContent<'_>, f32, f32, Option<PixelSnap>),
        opacity: f32,
        out: &mut DrawList,
    ) {
        let (bounds, style) = tree.text_layout_inputs_at(id, outer, root_font_size);
        let visible = sample.map_or(bounds, |sample| {
            if sample.outer == outer {
                bounds
            } else {
                tree.content_in_box(id, sample.outer)
            }
        });
        let origin_for = |entry: &CachedTextLayout, scroll, editing, align| {
            if sample.is_none() {
                entry.origin(align, visible, scroll, snap, editing)
            } else {
                tree.presented_text_origin(id, sample, visible, |bounds, snap| {
                    entry.origin(align, bounds, scroll, snap, editing)
                })
            }
        };
        let glide_scale = sample.and_then(|sample| sample.glide).map(|_| scale);
        let edit = tree.text_edit(id);
        let semantic = tree.authored_semantics(id);
        let presentation =
            TextPresentation::resolve(id, &tree.links, &tree.semantics, semantic, edit, || {
                tree.has_layout_children(id)
            });
        let align = tree.text_alignment(id, edit, semantic);
        let fill = tree.node_foreground(id);
        let effect = tree.glyph_effect(style);
        let reveal = after_shape_limit(
            style,
            presentation,
            match content {
                TextContent::Plain(text) => text,
                TextContent::Rich(rich) => &rich.text,
            },
        );
        let entry = self.shape(
            (tree.id(), id),
            content,
            style,
            (Some(bounds.width), scale),
            presentation,
            (
                if edit.is_some() {
                    ShapePurpose::Edit
                } else {
                    ShapePurpose::Display
                },
                reveal.is_some(),
            ),
        );
        let (axes, clip_y, edit_overflow) =
            text_clip_axes(tree, id, visible, (style, presentation), entry);
        if edit.is_none()
            && axes == [false; 2]
            && entry.runs.is_empty()
            && reveal.is_none()
            && style.inline_token_paints.is_empty()
        {
            let origin = origin_for(entry, [0.0; 2], false, align);
            GlyphPaint {
                origin,
                glide_scale,
                style,
                opacity,
                effect,
                modifier_groups: &entry.reveal_groups,
                private: presentation.is_masked(),
            }
            .paint(out, &entry.glyphs, 0..entry.glyphs.len(), fill);
            self.entries.discard_transient();
            return;
        }
        let focused = edit.is_some() && tree.is_text_selection_visible(root, id);
        let selection_geometry = edit
            .filter(|edit| {
                focused
                    || (!edit.selection().is_empty()
                        && edit
                            .config()
                            .is_some_and(|config| !config.deselect_on_focus_loss))
            })
            .map(|edit| {
                let geometry = entry.edit_geometry(visible);
                let scroll = edit.project_scroll(&geometry, focused);
                (edit, geometry, scroll)
            });
        let [sx, sy] = selection_geometry
            .as_ref()
            .map_or([0.0; 2], |(_, _, scroll)| *scroll);
        let origin = origin_for(entry, [sx, sy], edit.is_some(), align);
        let placeholder = TextPresentation::placeholder(edit, semantic);
        let content_overflow =
            placeholder.is_some() || edit_overflow || presentation.editable && [sx, sy] != [0.0; 2];
        let clip_outer = sample.map_or(outer, |sample| sample.outer);
        let sample_clip = |shape| sample.map_or(shape, |sample| sample.clip(shape));
        let outer_clip =
            (axes != [false; 2]).then(|| sample_clip(tree.padding_clip(id, clip_outer, axes)));
        if let Some(shape) = outer_clip {
            out.push(DrawCmd::PushClip(fret_render::ClipShape::Box(shape)));
        }
        let content_clip = content_overflow
            .then(|| tree.text_content_clip(id, clip_outer, [true, clip_y]))
            .flatten()
            .map(sample_clip);
        if let Some(shape) = content_clip {
            out.push(DrawCmd::PushClip(fret_render::ClipShape::Box(shape)));
        }
        let paint_selection = |out: &mut DrawList| {
            let Some((edit, geometry, _)) = &selection_geometry else {
                return;
            };
            let active = focused && tree.window_has_focus(root);
            edit.paint(
                (geometry, origin),
                (
                    style.caret_color.unwrap_or(fill).modulate_alpha(opacity),
                    style
                        .selection_color
                        .map_or_else(
                            || fill.modulate_alpha(if active { 0.25 } else { 0.12 }),
                            |color| color.modulate_alpha(if active { 1.0 } else { 0.48 }),
                        )
                        .modulate_alpha(opacity),
                ),
                focused && tree.caret_is_visible(root, id),
                out,
            );
        };
        if placeholder.is_none() {
            paint_selection(out);
        }
        paint_entry(
            out,
            entry,
            GlyphPaint {
                origin,
                glide_scale,
                style,
                opacity,
                effect,
                modifier_groups: &entry.reveal_groups,
                private: presentation.is_masked(),
            },
            fill,
            reveal,
        );
        if !style.inline_token_paints.is_empty()
            && !presentation.is_masked()
            && let Some(entry) = self.entries.just_finished((tree.id(), id))
        {
            paint_inline_prompts(
                &mut self.shaper,
                entry,
                out,
                style,
                origin,
                opacity,
                (edit.is_some(), reveal),
            );
        }
        if let Some(hint) = placeholder {
            let hint = self.shape(
                (tree.id(), id),
                hint.into(),
                style,
                (Some(bounds.width), scale),
                TextPresentation {
                    mask: None,
                    ..presentation
                },
                (ShapePurpose::Placeholder, false),
            );
            let origin = origin_for(hint, [sx, sy], false, align);
            let (hint_fill, hint_opacity) = style
                .placeholder_color
                .map_or((fill, opacity * 0.55), |color| (color, opacity));
            paint_entry(
                out,
                hint,
                GlyphPaint {
                    origin,
                    glide_scale,
                    style,
                    opacity: hint_opacity,
                    effect,
                    modifier_groups: &hint.reveal_groups,
                    private: presentation.is_masked(),
                },
                hint_fill,
                None,
            );
            self.placeholders.discard_transient();
            paint_selection(out);
        }
        if content_clip.is_some() {
            out.push(DrawCmd::PopClip);
        }
        if outer_clip.is_some() {
            out.push(DrawCmd::PopClip);
        }
        self.entries.discard_transient();
    }
}

struct ModifierUnits {
    ranges: SmallVec<[Range<usize>; 32]>,
    lines: Option<usize>,
}

impl ModifierUnits {
    fn new(unit: Option<TextModifierUnit>, text: &str, line_count: usize) -> Self {
        let mut ranges = SmallVec::new();
        match unit {
            Some(TextModifierUnit::Char) => ranges.extend(
                text.grapheme_indices(true)
                    .map(|(byte, cluster)| byte..byte + cluster.len()),
            ),
            Some(TextModifierUnit::Word) => ranges.extend(
                text.unicode_word_indices()
                    .map(|(byte, word)| byte..byte + word.len()),
            ),
            _ => {}
        }
        Self {
            ranges,
            lines: (unit == Some(TextModifierUnit::Line)).then_some(line_count),
        }
    }

    fn position(&self, byte: usize, line: usize) -> f32 {
        if let Some(count) = self.lines {
            return (line as f32 + 0.5) / count.max(1) as f32;
        }
        let unit = self.ranges.partition_point(|range| range.end <= byte);
        if self
            .ranges
            .get(unit)
            .is_some_and(|range| range.contains(&byte))
        {
            (unit as f32 + 0.5) / self.ranges.len() as f32
        } else {
            f32::NAN
        }
    }
}

impl UiTree {
    /// Returns the topmost link span covering a point relative to the node's layout box.
    ///
    /// Coordinates are logical pixels before the node's visual transform.
    pub fn text_link_at(
        &self,
        id: NodeId,
        local_point: [f32; 2],
        cache: &mut TextLayoutCache,
    ) -> Option<SmolStr> {
        self.hit_test_rich_span(id, local_point, cache)
            .map(|hit| hit.span.link_id)
    }

    /// Hits a shaped glossary span in the node's logical coordinates before its visual transform.
    pub fn hit_test_rich_span(
        &self,
        id: NodeId,
        point: [f32; 2],
        cache: &mut TextLayoutCache,
    ) -> Option<RichSpanHit> {
        cache.link_at(self, id, point)
    }
}

fn after_shape_limit(
    style: ResolvedTextStyle<'_>,
    presentation: TextPresentation,
    text: &str,
) -> Option<usize> {
    if presentation.reveal_allowed() && style.visible_chars_mode == VisibleCharsMode::AfterShaping {
        style.reveal_limit(text)
    } else {
        None
    }
}

fn text_clip_axes(
    tree: &UiTree,
    id: NodeId,
    bounds: Rect,
    (style, presentation): (ResolvedTextStyle<'_>, TextPresentation),
    entry: &CachedTextLayout,
) -> ([bool; 2], bool, bool) {
    let mut axes = tree.styles.clip_axes(id);
    let editor_line = entry.editor_line(&entry.layout);
    let scale = entry.scale();
    let full_width = entry
        .numeric
        .map_or_else(|| entry.layout.full_width(), |line| line.advance);
    let horizontal_overflow = entry.ellipsis.is_some() || full_width / scale > bounds.width;
    let untrimmed_height =
        editor_line.map_or_else(|| entry.height(), |line| line.untrimmed_height / scale);
    let trimmed = editor_line.map_or(entry.cap_trim.is_some(), |line| {
        line.block.height < untrimmed_height
    });
    let vertical_overflow = if trimmed {
        entry.block(tree.text_edit(id).is_some()).height > bounds.height
    } else {
        untrimmed_height > bounds.height
    };
    let overflow = horizontal_overflow || vertical_overflow;
    let trim_exposes_ink = trimmed && !vertical_overflow && untrimmed_height > bounds.height;
    let clip_y = !entry.presentation.single_line || !trim_exposes_ink;
    let edit_viewport = presentation.editable;
    if edit_viewport {
        axes[0] = true;
        axes[1] |= clip_y;
    } else if axes == [false; 2]
        && overflow
        && (style.max_lines.is_some()
            || (!style.wraps() || style.text_overflow.is_ellipsis())
                && (entry.numeric.is_some() || line_count(&entry.layout, None) == 1))
    {
        axes = [true, !trimmed || vertical_overflow];
    }
    (axes, clip_y, edit_viewport && overflow)
}

fn paint_entry(
    out: &mut DrawList,
    entry: &CachedTextLayout,
    glyph_paint: GlyphPaint<'_>,
    fill: fret_render::Color,
    reveal: Option<usize>,
) {
    if entry.runs.is_empty() {
        for (range, _) in visible_glyphs(entry, 0..entry.glyphs.len(), reveal) {
            glyph_paint.paint(out, &entry.glyphs, range, fill);
        }
    }
    for run in &entry.runs {
        if let Some((rect, color)) = run.background {
            for (_, x) in visible_glyphs(entry, run.range.clone(), reveal) {
                if let Some(rect) = run_paint::restrict_x(rect, x.as_ref()) {
                    super::paint_mark(
                        out,
                        rect.translated(glyph_paint.origin),
                        color.modulate_alpha(glyph_paint.opacity),
                    );
                }
            }
        }
    }
    for run in &entry.runs {
        let fill = run.color.unwrap_or(fill);
        for (range, x) in visible_glyphs(entry, run.range.clone(), reveal) {
            glyph_paint.paint(out, &entry.glyphs, range, fill);
            run.paint_marks(
                out,
                glyph_paint.origin,
                (fill, glyph_paint.style.decoration.color),
                glyph_paint.opacity,
                x.as_ref(),
            );
        }
    }
}

fn visible_glyphs(
    entry: &CachedTextLayout,
    range: Range<usize>,
    reveal: Option<usize>,
) -> impl Iterator<Item = (Range<usize>, Option<Range<f32>>)> + '_ {
    let mut whole = reveal.is_none().then_some((range.clone(), None));
    let start = reveal.map_or(0, |_| {
        entry
            .reveal_groups
            .partition_point(|group| group.glyphs.end <= range.start)
    });
    let mut groups = entry.reveal_groups[start..]
        .iter()
        .take_while(move |group| group.glyphs.start < range.end)
        .filter(move |group| reveal.is_some_and(|limit| group.source_end <= limit))
        .peekable();
    std::iter::from_fn(move || {
        if let Some(whole) = whole.take() {
            return Some(whole);
        }
        reveal?;
        let first = groups.next()?;
        let mut end = first.glyphs.end;
        let mut x = first.x.clone();
        while let Some(group) = groups.next_if(|group| group.glyphs.start == end) {
            end = group.glyphs.end;
            x.start = x.start.min(group.x.start);
            x.end = x.end.max(group.x.end);
        }
        Some((
            first.glyphs.start.max(range.start)..end.min(range.end),
            Some(x),
        ))
    })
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
    use crate::text::TextOverflow;
    use crate::{
        NodeKind, NodeStyle,
        layout::{LayoutPass, ViewportMetrics},
        paint::{PaintCache, extract_draw_list},
    };

    const INTER: &[u8] =
        include_bytes!("../../../../registries/fret-ui-app/fonts/InterVariable.ttf");
    const JETBRAINS_MONO: &[u8] =
        include_bytes!("../../../../registries/fret-ui-app/fonts/JetBrainsMonoVariable.ttf");

    const INTER_VARIABLE: &[u8] =
        include_bytes!("../../../../registries/fret-ui-app/fonts/InterVariable.ttf");

    #[test]
    fn before_shaping_rebuilds_explicit_isolates_when_the_hidden_suffix_changes() {
        let mut tree = UiTree::new();
        let mut cache = TextLayoutCache::new();
        let original = Arc::new(RichText {
            text: "א-12 ב one".into(),
            ..Default::default()
        });
        let changed = Arc::new(RichText {
            text: "א-12 ב two".into(),
            ..Default::default()
        });
        let id = tree.spawn(NodeKind::RichText(original.clone()), NodeStyle::default());
        assert!(cache.set_bidi_isolates(&mut tree, id, std::slice::from_ref(&(0..'א'.len_utf8()))));
        let style = TextStyle::default().with(|style| {
            style.visible_chars_mode = VisibleCharsMode::BeforeShaping;
            style.visible_chars = Some(6);
        });
        let shape = |cache: &mut TextLayoutCache, rich| {
            let entry = cache.shape(
                (tree.id(), id),
                TextContent::Rich(rich),
                style.resolved(16.0),
                (None, 1.0),
                TextPresentation::default(),
                (ShapePurpose::Display, false),
            );
            let display = entry
                .map
                .as_deref()
                .map_or(entry.text.as_str(), DisplayMap::text);
            (entry.explicit_isolates, display.to_owned())
        };
        let explicit = shape(&mut cache, &original);
        assert!(explicit.0);
        let automatic = shape(&mut cache, &changed);
        assert!(!automatic.0);
        assert_ne!(automatic.1, explicit.1);
        assert_eq!(automatic, shape(&mut TextLayoutCache::new(), &changed));
        assert_eq!(shape(&mut cache, &original), explicit);
    }

    #[test]
    fn warmed_rich_reflows_reuse_the_paint_span_index_without_allocations() {
        let mut cache = TextLayoutCache::new();
        cache.register_font_bytes(font_test_data::AHEM);
        let mut tree = UiTree::new();
        let rich = Arc::new(RichText {
            text: "ab cd ef gh ij kl mn op qr st uv wx".into(),
            spans: (0..12)
                .map(|i| super::super::TextSpan {
                    range: i * 3..i * 3 + 2,
                    color: Some(if i % 2 == 0 {
                        fret_render::Color::WHITE
                    } else {
                        fret_render::Color::BLACK
                    }),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        });
        let id = tree.spawn(NodeKind::RichText(rich.clone()), NodeStyle::default());
        let style = TextStyle::default();
        let shape = |cache: &mut TextLayoutCache, width| {
            let entry = cache.shape(
                (tree.id(), id),
                TextContent::Rich(&rich),
                style.resolved(14.0),
                (Some(width), 1.0),
                TextPresentation::default(),
                (ShapePurpose::Display, false),
            );
            assert!(entry.runs.len() >= 12);
            entry.layout.lines().count()
        };
        for _ in 0..4 {
            assert_ne!(shape(&mut cache, 62.0), shape(&mut cache, 114.0));
        }
        let allocation = allocation_counter::measure(|| {
            for _ in 0..8 {
                assert_ne!(shape(&mut cache, 62.0), shape(&mut cache, 114.0));
            }
        });
        assert_eq!((allocation.count_total, allocation.bytes_total), (0, 0));
    }

    #[test]
    fn warmed_changing_emoji_labels_reuse_spilled_routes_without_allocations() {
        let mut cache = TextLayoutCache::new();
        cache.register_font_bytes(font_test_data::AHEM);
        cache.register_font_bytes(font_test_data::CBDT);
        let mut tree = UiTree::new();
        let id = tree.spawn(NodeKind::Text(Default::default()), NodeStyle::default());
        let style = TextStyle::default().with(|style| style.wrap = false);
        let labels = ['a', 'b', 'c', 'd'].map(|ch| format!("{ch}😀").repeat(14));
        let frame = |cache: &mut TextLayoutCache, label: &str| {
            let glyphs =
                cache.shape_glyph_runs((tree.id(), id), label, style.resolved(14.0), None, 1.0);
            assert_eq!(glyphs.len(), 28);
            assert_ne!(glyphs[0].key.font_id, glyphs[1].key.font_id);
        };
        for label in labels.iter().cycle().take(16) {
            frame(&mut cache, label);
        }
        let mut sample = TextLayout::new();
        let style_at_size = style.resolved(14.0);
        for label in labels.iter().cycle().take(16) {
            cache
                .shaper
                .build(&mut sample, label, None, None, style_at_size, 1.0);
            sample.break_all_lines(None);
        }
        let shaping = allocation_counter::measure(|| {
            for label in labels.iter().cycle().take(16) {
                cache
                    .shaper
                    .build(&mut sample, label, None, None, style_at_size, 1.0);
            }
        });
        assert_eq!((shaping.count_total, shaping.bytes_total), (0, 0));
        // Parley's line breaker owns temporary vectors even when all shaping storage is warm.
        let with_breaking = allocation_counter::measure(|| {
            for label in labels.iter().cycle().take(16) {
                cache
                    .shaper
                    .build(&mut sample, label, None, None, style_at_size, 1.0);
                sample.break_all_lines(None);
            }
        });
        let shapes = cache.shaper.shapes;
        let allocations = allocation_counter::measure(|| {
            for label in labels.iter().cycle().take(16) {
                frame(&mut cache, label);
            }
        });
        assert_eq!(cache.shaper.shapes - shapes, 16);
        assert_eq!(
            (allocations.count_total, allocations.bytes_total),
            (with_breaking.count_total, with_breaking.bytes_total)
        );
    }

    #[test]
    fn proportional_hud_formats_match_parley_and_reuse_proven_subsets() {
        let mut cache = TextLayoutCache::new();
        let mut parley = TextLayoutCache::new();
        for cache in [&mut cache, &mut parley] {
            assert_eq!(cache.register_font_bytes(ttf_noto_sans::REGULAR), 1);
        }
        let mut tree = UiTree::new();
        let id = tree.spawn(NodeKind::Text("".into()), NodeStyle::default());
        let key = (tree.id(), id);
        let style = TextStyle::default().with(|style| style.wrap = false);
        let shape = |cache: &mut TextLayoutCache, value, full| {
            let entry = cache.shape(
                key,
                TextContent::Plain(value),
                style.resolved(12.0),
                (None, 1.5),
                TextPresentation::default(),
                (ShapePurpose::Display, full),
            );
            (entry.numeric.is_some(), entry.glyphs.clone())
        };
        for value in ["-9,876!", "+50%", "x12", "42 fps"] {
            let (numeric, actual) = shape(&mut cache, value, false);
            assert!(numeric, "{value}");
            assert_eq!(actual, shape(&mut parley, value, true).1, "{value}");
        }
        let probes = cache.shaper.shapes;
        for value in [
            "1234!", "1,234", "-999", "123", "50%", "42", "11", "00", "1,111!",
        ] {
            let (numeric, actual) = shape(&mut cache, value, false);
            assert!(numeric, "{value}");
            assert_eq!(actual, shape(&mut parley, value, true).1, "{value}");
        }
        assert_eq!(cache.shaper.shapes, probes);

        // Noto Sans kerns To, so the label must keep its Parley position data.
        let (numeric, actual) = shape(&mut cache, "1To", false);
        assert!(!numeric);
        assert_eq!(actual, shape(&mut parley, "1To", true).1);
    }

    #[test]
    fn tnum_and_proportional_counters_match_parley_bypass_on_inter() {
        let mut cache = TextLayoutCache::new();
        let mut parley = TextLayoutCache::new();
        for cache in [&mut cache, &mut parley] {
            assert_eq!(cache.register_font_bytes(INTER_VARIABLE), 1);
        }
        let mut tree = UiTree::new();
        let id = tree.spawn(NodeKind::Text("".into()), NodeStyle::default());
        let key = (tree.id(), id);
        for tabular_nums in [false, true] {
            let style = TextStyle::default().with(|style| {
                style.wrap = false;
                style.tabular_nums = tabular_nums;
                style.line_height = LineHeight::FontSizeRelative(1.4);
                style.text_box_trim = TextBoxTrim::CapBaseline;
            });
            for value in ["11.11", "88.88", "-1,234!", "+90%"] {
                let actual = cache.shape(
                    key,
                    TextContent::Plain(value),
                    style.resolved(14.0),
                    (None, 1.5),
                    TextPresentation::default(),
                    (ShapePurpose::Display, false),
                );
                let expected = parley.shape(
                    key,
                    TextContent::Plain(value),
                    style.resolved(14.0),
                    (None, 1.5),
                    TextPresentation::default(),
                    (ShapePurpose::Display, true),
                );
                assert_eq!(
                    actual.glyphs, expected.glyphs,
                    "tnum={tabular_nums} {value}"
                );
                assert_eq!(
                    actual.cap_trim, expected.cap_trim,
                    "tnum={tabular_nums} {value}"
                );
                assert_eq!(
                    cache.measure_intrinsic(
                        key,
                        value,
                        style.resolved(14.0),
                        AvailableSpace::MaxContent,
                        1.5
                    ),
                    parley.measure_intrinsic(
                        key,
                        value,
                        style.resolved(14.0),
                        AvailableSpace::MaxContent,
                        1.5
                    ),
                    "tnum={tabular_nums} {value}"
                );
            }
        }
    }

    #[test]
    fn toggling_short_labels_keep_shared_shaping_across_nodes() {
        let mut cache = TextLayoutCache::new();
        assert_eq!(cache.register_font_bytes(ttf_noto_sans::REGULAR), 1);
        let mut tree = UiTree::new();
        let keys: Vec<_> = (0..8)
            .map(|_| {
                let id = tree.spawn(NodeKind::Text("".into()), NodeStyle::default());
                (tree.id(), id)
            })
            .collect();
        let style = TextStyle::default().with(|style| style.wrap = false);
        let shape_all = |cache: &mut TextLayoutCache, value| {
            for &key in &keys {
                let entry = cache.shape(
                    key,
                    TextContent::Plain(value),
                    style.resolved(12.0),
                    (None, 1.0),
                    TextPresentation::default(),
                    (ShapePurpose::Display, false),
                );
                assert!(entry.numeric.is_none());
            }
        };
        shape_all(&mut cache, "On");
        shape_all(&mut cache, "Off");
        let shapes_after_warm = cache.shaper.shapes;
        for _ in 0..4 {
            shape_all(&mut cache, "On");
            shape_all(&mut cache, "Off");
        }
        assert_eq!(cache.shaper.shapes, shapes_after_warm);
    }

    #[test]
    fn changing_kerned_labels_reuse_their_parley_layout_storage() {
        let mut cache = TextLayoutCache::new();
        assert_eq!(cache.register_font_bytes(ttf_noto_sans::REGULAR), 1);
        let mut tree = UiTree::new();
        let id = tree.spawn(NodeKind::Text("".into()), NodeStyle::default());
        let key = (tree.id(), id);
        let style = TextStyle::default().with(|style| style.wrap = false);
        let mut shape = |value| {
            let entry = cache.shape(
                key,
                TextContent::Plain(value),
                style.resolved(12.0),
                (None, 1.0),
                TextPresentation::default(),
                (ShapePurpose::Display, false),
            );
            assert!(entry.numeric.is_none());
            assert_eq!(entry.glyphs.len(), 3);
            Arc::as_ptr(&entry.layout)
        };
        shape("1To");
        shape("2To");
        let retained = shape("3To");
        for value in ["4To", "1To", "2To", "1To", "5To"] {
            assert_eq!(shape(value), retained);
        }
    }

    #[test]
    fn inter_vertical_auto_hinting_concentrates_horizontal_ink_without_changing_advances() {
        use fret_render::{
            Affine2d,
            raster::{GlyphRaster, GlyphRasterizer, MAX_MASK_EXTENT, RasterImage},
        };
        use skrifa::Tag;

        let mut cache = TextLayoutCache::new();
        assert_eq!(cache.register_font_bytes(INTER), 1);
        let mut tree = UiTree::new();
        let node = tree.spawn(NodeKind::Text("".into()), NodeStyle::default());
        let key = (tree.id(), node);
        let style = TextStyle::default().with(|style| style.font_family = "Inter Variable".into());
        let face = FontRef::from_index(INTER, 0).unwrap();
        for tag in [*b"fpgm", *b"prep", *b"cvt "] {
            assert!(face.table_data(Tag::new(&tag)).is_none());
        }

        let strongest_row = |image: &RasterImage| {
            let width = image.placement.width as usize;
            image
                .data
                .chunks_exact(width)
                .take(3)
                .map(|row| {
                    row[1..width - 1]
                        .iter()
                        .map(|&alpha| u32::from(alpha))
                        .sum::<u32>()
                })
                .max()
                .unwrap() as f32
                / (width - 2) as f32
        };
        let mut rasterizer = GlyphRasterizer::default();
        for ppem in [12.0, 14.0] {
            let glyphs: Vec<_> = cache
                .shape_glyph_runs(key, "TTT", style.resolved(ppem), None, 1.0)
                .to_vec();
            let dpr_two = cache.shape_glyph_runs(key, "TTT", style.resolved(ppem * 0.5), None, 2.0);
            for (hinted, unhinted) in glyphs.iter().zip(dpr_two) {
                assert_eq!(hinted.key, unhinted.key);
                assert_eq!(hinted.x, unhinted.x * 2.0, "advance at {ppem}px");
            }
            let font = cache.resolve_font(glyphs[0].key.font_id).unwrap();
            let place = |scale| {
                GlyphRaster::screen(scale, Affine2d::IDENTITY)
                    .unwrap()
                    .placement(glyphs[0], 0.0)
                    .unwrap()
                    .variant
            };
            let variant = place(1.0);
            assert!(variant.hint_mode);
            assert!(!place(2.0).hint_mode);
            let mut hinted = RasterImage::new();
            let bitmap = rasterizer
                .scale(cache.font_scope(), font, variant, MAX_MASK_EXTENT)
                .unwrap()
                .render_into(&mut hinted)
                .unwrap();
            assert!(!bitmap.hint_independent);
            let mut unhinted = RasterImage::new();
            rasterizer
                .scale(
                    cache.font_scope(),
                    font,
                    variant.unhinted(),
                    MAX_MASK_EXTENT,
                )
                .unwrap()
                .render_into(&mut unhinted)
                .unwrap();
            let aligned = strongest_row(&hinted);
            let original = strongest_row(&unhinted);
            println!("{ppem}px Inter T top-stem coverage: {original:.2} → {aligned:.2} of 255");
            assert!(
                aligned >= 254.0 && aligned > original + 4.0,
                "{ppem}px: {aligned} vs {original}"
            );
        }
    }

    #[test]
    fn cap_trim_keeps_the_latin_baseline_with_cjk_fallback_on_either_side() {
        let mut cache = TextLayoutCache::new();
        let cjk = include_bytes!("../../../fret-wgpu/tests/fixtures/atlas_cjk.otf");
        assert_eq!(cache.register_font_bytes(INTER), 1);
        assert_eq!(cache.register_font_bytes(cjk), 1);
        let mut tree = UiTree::new();
        let node = tree.spawn(NodeKind::Text("".into()), NodeStyle::default());
        let style = TextStyle::default().with(|style| {
            style.font_family = "Inter Variable, Fret Atlas CJK".into();
            style.text_box_trim = TextBoxTrim::CapAlphabetic;
        });
        let baseline = |cache: &mut TextLayoutCache, text: &str| {
            let entry = cache.shape(
                (tree.id(), node),
                text.into(),
                style.resolved(24.0),
                (None, 1.0),
                TextPresentation::default(),
                (ShapePurpose::Display, false),
            );
            let origin = entry.origin(
                TextVerticalAlign::Top,
                Rect::default(),
                [0.0; 2],
                None,
                false,
            );
            let latin_index = usize::from(text.starts_with('一'));
            (
                entry.glyphs[latin_index].key,
                origin[1] + entry.glyphs[latin_index].y,
            )
        };
        let (latin, expected) = baseline(&mut cache, "Hgj");
        for text in ["一Hgj", "Hgj一"] {
            let (glyph, actual) = baseline(&mut cache, text);
            assert_eq!(glyph, latin, "{text}");
            assert!(
                (actual - expected).abs() < 0.001,
                "{text}: {actual} vs {expected}"
            );
        }
    }

    #[test]
    fn stylistic_features_stop_at_the_resolved_family_boundary() {
        let mut cache = TextLayoutCache::new();
        assert_eq!(cache.register_font_bytes(INTER), 1);
        assert_eq!(cache.register_font_bytes(JETBRAINS_MONO), 1);
        let mut tree = UiTree::new();
        let node = tree.spawn(NodeKind::Text("".into()), NodeStyle::default());
        for (tag, text) in [(*b"cv02", "t④"), (*b"ss01", "k④")] {
            // JetBrains Mono has no circled four. Both fonts assign meanings to these tags.
            let mut style = TextStyle::default().with(|style| {
                style.font_family = "Missing Family, JetBrains Mono, Inter Variable".into();
            });
            let shape = |cache: &mut TextLayoutCache, style: &TextStyle| {
                cache
                    .shape_glyph_runs((tree.id(), node), text, style.resolved(16.0), None, 1.0)
                    .iter()
                    .map(|glyph| glyph.key)
                    .collect::<Vec<_>>()
            };
            let plain = shape(&mut cache, &style);
            assert_eq!(plain.len(), 2);
            assert_eq!(
                cache.font(plain[0].font_id).unwrap().face.data.as_ref(),
                JETBRAINS_MONO
            );
            assert_eq!(
                cache.font(plain[1].font_id).unwrap().face.data.as_ref(),
                INTER
            );
            style.font_features.push((tag, 1));
            let mono_primary = shape(&mut cache, &style);
            assert_ne!(mono_primary[0].glyph_id, plain[0].glyph_id, "{tag:?}");
            assert_eq!(mono_primary[1], plain[1], "{tag:?}");

            style.font_family = "Inter Variable, JetBrains Mono".into();
            let rich = Arc::new(RichText {
                text: text.into(),
                spans: vec![crate::text::TextSpan {
                    range: 0..1,
                    font_family: Some("JetBrains Mono".into()),
                    ..Default::default()
                }],
                inline_boxes: Vec::new(),
            });
            let entry = cache.shape(
                (tree.id(), node),
                TextContent::Rich(&rich),
                style.resolved(16.0),
                (None, 1.0),
                TextPresentation::default(),
                (ShapePurpose::Display, false),
            );
            assert_eq!(entry.glyphs[0].key, plain[0], "{tag:?}");
            assert_ne!(entry.glyphs[1].key.glyph_id, plain[1].glyph_id, "{tag:?}");
        }
    }

    #[test]
    fn lagged_removals_prune_text_placeholders_and_isolates() {
        let mut tree = UiTree::new();
        let mut text = TextLayoutCache::new();
        text.register_font_bytes(font_test_data::AHEM);
        let [retired, kept] = [(); 2].map(|_| {
            let node = tree.spawn(NodeKind::Text("label".into()), NodeStyle::default());
            assert!(text.set_bidi_isolates(&mut tree, node, std::slice::from_ref(&(0..5))));
            let key = (tree.id(), node);
            let style = TextStyle::default();
            text.shape_glyph_runs(key, "label", style.resolved(16.0), None, 1.0);
            text.shape(
                key,
                "hint".into(),
                style.resolved(16.0),
                (None, 1.0),
                TextPresentation::default(),
                (ShapePurpose::Placeholder, false),
            );
            assert!(text.entries.get(key).is_some());
            assert!(text.placeholders.get(key).is_some());
            node
        });
        let mut probe = tree.removal_cursor();
        assert!(tree.remove_subtree(retired));
        for _ in 0..4_100 {
            let node = tree.spawn(NodeKind::Box, NodeStyle::default());
            assert!(tree.remove_subtree(node));
        }
        assert!(tree.drain_removals(&mut probe).is_err());
        text.prune_removed(&tree);
        let isolates = &text.trees[&tree.id()].isolates;
        assert!(text.entries.get((tree.id(), retired)).is_none());
        assert!(text.placeholders.get((tree.id(), retired)).is_none());
        assert!(!isolates.contains_key(&retired));
        assert!(text.entries.get((tree.id(), kept)).is_some());
        assert!(text.placeholders.get((tree.id(), kept)).is_some());
        assert!(isolates.contains_key(&kept));
    }

    #[test]
    fn registered_fonts_shape_ui_and_monospace_stacks_without_system_fonts() {
        let mut cache = TextLayoutCache::new();
        assert_eq!(cache.register_font_bytes(font_test_data::AHEM), 1);
        for family in [
            "system-ui",
            "ui-sans-serif",
            "sans-serif",
            "ui-monospace",
            "monospace",
            "system-ui, sans-serif",
            "ui-monospace, monospace",
        ] {
            let mut tree = UiTree::new();
            let node = tree.spawn(NodeKind::Text("0.67".into()), NodeStyle::default());
            assert_eq!(
                tree.apply_property(node, "font-family", &family.into()),
                family != "sans-serif",
                "{family}"
            );
            tree.layout(
                LayoutPass::new(ViewportMetrics::new([100.0, 24.0])).with_text(&mut cache, 1.0),
            );
            let mut list = DrawList::new();
            extract_draw_list(
                &tree,
                node,
                &mut cache,
                &mut PaintCache::new(),
                1.0,
                &mut list,
            );
            assert_eq!(list.glyphs().len(), 4, "{family}");
            for glyph in list.glyphs() {
                assert_ne!(glyph.key.glyph_id, 0, "{family}");
                assert_eq!(
                    cache.font(glyph.key.font_id).unwrap().face.data.data(),
                    font_test_data::AHEM
                );
            }
        }
    }

    #[cfg(all(feature = "system-fonts", not(target_arch = "wasm32")))]
    #[test]
    fn bundled_fallback_preserves_system_generic_priority() {
        let mut cache = TextLayoutCache::with_system_fonts();
        let fonts = &mut cache.shaper.fonts.collection;
        let before = FALLBACK_GENERICS.map(|genre| fonts.generic_families(genre).next());
        let native_mono = if cfg!(target_os = "macos") {
            fonts
                .family_id(".SF NS Mono")
                .or_else(|| fonts.family_id("SF Mono"))
        } else if cfg!(target_os = "windows") {
            fonts.family_id("Cascadia Mono")
        } else {
            None
        };
        if let Some(native_mono) = native_mono {
            assert_eq!(
                fonts.generic_families(GenericFamily::UiMonospace).next(),
                Some(native_mono)
            );
        }
        assert_eq!(cache.register_font_bytes(font_test_data::AHEM), 1);
        let fonts = &mut cache.shaper.fonts.collection;
        let fallback = fonts.family_id("Ahem").unwrap();
        for (genre, first) in FALLBACK_GENERICS.into_iter().zip(before) {
            assert_eq!(
                fonts.generic_families(genre).next(),
                first.or(Some(fallback))
            );
            assert!(fonts.generic_families(genre).any(|id| id == fallback));
        }
    }

    #[test]
    fn an_unfocused_editable_text_leaf_pushes_its_padding_clip_even_when_the_draft_fits() {
        use fret_render::{BorderWidths, ClipShape};

        let mut tree = UiTree::new();
        let field = tree.spawn(
            NodeKind::Text("1".into()),
            NodeStyle::default().with(|style| {
                style.width = Length::Px(54.0);
                style.height = Length::Px(24.0);
                style.border_width = 2.0;
            }),
        );
        tree.set_text_input(field, Some(Default::default()));
        let mut cache = TextLayoutCache::new();
        cache.register_font_bytes(font_test_data::AHEM);
        tree.layout(
            LayoutPass::new(ViewportMetrics::new([100.0, 24.0])).with_text(&mut cache, 1.0),
        );
        let bounds = tree.bounds(field).unwrap();
        let expected = ClipShape::padding_box(
            bounds,
            Default::default(),
            BorderWidths::all(2.0),
            [true; 2],
        );
        let mut list = DrawList::new();
        extract_draw_list(
            &tree,
            field,
            &mut cache,
            &mut PaintCache::new(),
            1.0,
            &mut list,
        );
        assert!(matches!(
            list.commands(),
            [DrawCmd::PushClip(clip), DrawCmd::GlyphRun { .. }, DrawCmd::PopClip] if *clip == expected
        ));
    }

    #[test]
    fn resizing_height_and_changing_vertical_align_reuse_draft_and_placeholder_shapes() {
        use crate::layout::{LayoutPass, ViewportMetrics};
        use crate::text::TextVerticalAlign;
        let mut tree = UiTree::new();
        let field = tree.spawn(
            NodeKind::Text("".into()),
            NodeStyle::default().with(|style| {
                style.width = Length::Px(110.0);
                style.height = Length::Px(42.0);
                style.focus_mode = crate::FocusMode::All;
            }),
        );
        tree.set_text_input(field, Some(Default::default()));
        tree.set_text_placeholder(field, Some("hint".into()));
        assert!(tree.set_focus_in(field, field));
        let mut cache = TextLayoutCache::new();
        cache.register_font_bytes(font_test_data::AHEM);
        let mut list = DrawList::new();
        let mut paint = PaintCache::new();
        let mut frame = |tree: &mut UiTree, cache: &mut TextLayoutCache| {
            tree.layout(
                LayoutPass::new(ViewportMetrics::new([180.0, 180.0])).with_text(cache, 1.5),
            );
            extract_draw_list(tree, field, cache, &mut paint, 1.5, &mut list);
            (
                list.glyphs()[0].y,
                tree.ime_query(field, cache).unwrap().cursor_area.y,
            )
        };
        let (glyph, caret) = frame(&mut tree, &mut cache);
        let shapes = cache.shaper.shapes;
        assert_eq!(shapes, 2);
        tree.style_mut(field, |style| style.height = Length::Px(74.0))
            .unwrap();
        let (next_glyph, next_caret) = frame(&mut tree, &mut cache);
        assert!((next_glyph - glyph - 16.0).abs() < 0.001);
        assert!((next_caret - caret - 16.0).abs() < 0.001);
        assert!(tree.set_text_vertical_align(field, Some(TextVerticalAlign::Bottom)));
        let (bottom, _) = frame(&mut tree, &mut cache);
        assert!(bottom > next_glyph);
        assert_eq!(cache.shaper.shapes, shapes);
        assert!(tree.paste_text(field, "AA AA", crate::ChangeSource::Keyboard));
        frame(&mut tree, &mut cache);
        let shapes = cache.shaper.shapes;
        tree.style_mut(field, |style| style.height = Length::Px(8.0))
            .unwrap();
        let (_, overflow_y) = frame(&mut tree, &mut cache);
        // The optical box can fit while the full-height caret is clipped to the control.
        assert_eq!(overflow_y, 0.0);
        assert_eq!(cache.shaper.shapes, shapes);
    }

    #[test]
    fn a_shared_cache_reads_two_trees_with_colliding_node_ids() {
        let mut first = UiTree::new();
        let mut second = UiTree::new();
        let left = first.spawn(NodeKind::Text("first".into()), NodeStyle::default());
        let right = second.spawn(NodeKind::Text("second".into()), NodeStyle::default());
        assert_eq!(left, right);
        for (tree, id) in [(&mut first, left), (&mut second, right)] {
            tree.set_bounds(id, Rect::new(0.0, 0.0, 200.0, 40.0));
        }
        let mut cache = TextLayoutCache::new();
        assert_eq!(cache.register_font_bytes(font_test_data::AHEM), 1);
        cache.bind_tree(&first, 1.0);
        cache.bind_tree(&second, 2.0);

        let sources = |cache: &mut TextLayoutCache, tree: &UiTree, id, value: &str| {
            cache
                .semantic_runs(tree, id)
                .unwrap()
                .into_iter()
                .map(|run| &value[run.bytes])
                .collect::<String>()
        };
        assert_eq!(sources(&mut cache, &first, left, "first"), "first");
        assert_eq!(sources(&mut cache, &second, right, "second"), "second");
        assert_eq!(sources(&mut cache, &first, left, "first"), "first");
        let left_entry = cache.entries.get((first.id(), left)).unwrap();
        let right_entry = cache.entries.get((second.id(), right)).unwrap();
        assert_eq!(
            (left_entry.layout.scale(), right_entry.layout.scale()),
            (1.0, 2.0)
        );
        assert_eq!(left_entry.layout.width(), 5.0 * 16.0);
        assert_eq!(right_entry.layout.width(), 6.0 * 32.0);
        let mut draw = DrawList::new();
        let mut paint = PaintCache::new();
        extract_draw_list(&first, left, &mut cache, &mut paint, 1.0, &mut draw);
        assert_eq!(draw.glyphs().len(), 5);
        let left_glyph = draw.glyphs()[0].key;
        extract_draw_list(&second, right, &mut cache, &mut paint, 2.0, &mut draw);
        assert_eq!(draw.glyphs().len(), 6);
        assert_ne!(draw.glyphs()[0].key.glyph_id, left_glyph.glyph_id);
        assert_eq!(draw.glyphs()[0].key.size_px_q4, 2 * left_glyph.size_px_q4);
        assert!(first.remove_subtree(left));
        cache.prune_removed(&first);
        assert!(cache.entries.get((first.id(), left)).is_none());
        assert!(cache.entries.get((second.id(), right)).is_some());
    }

    #[test]
    fn binding_a_new_tree_releases_retired_private_text_and_placeholders() {
        use crate::semantics::{SemanticsFlags, SemanticsNode};
        use fret_render::GlyphRunSource;

        let mut cache = TextLayoutCache::new();
        assert_eq!(cache.register_font_bytes(font_test_data::AHEM), 1);
        let mut paint = PaintCache::new();
        let mut draw = DrawList::new();
        let mut tree = UiTree::new();
        let field = tree.spawn(NodeKind::Text("".into()), NodeStyle::default());
        let key = (tree.id(), field);
        tree.set_text_input(field, Some(Default::default()));
        tree.node_mut(field)
            .unwrap()
            .set_semantics(Some(SemanticsNode::default().with(|node| {
                node.flags = SemanticsFlags::SECRET;
            })))
            .unwrap();
        assert!(tree.set_text_placeholder(field, Some("Private hint".into())));
        tree.set_bounds(field, Rect::new(0.0, 0.0, 220.0, 40.0));
        extract_draw_list(&tree, field, &mut cache, &mut paint, 1.0, &mut draw);
        assert!(draw.commands().iter().any(|command| matches!(
            command,
            DrawCmd::GlyphRun {
                source: GlyphRunSource::PrivateText { .. },
                ..
            }
        )));
        let hint = Arc::downgrade(&cache.placeholders.get(key).unwrap().layout);

        tree.set_text_authoritative(field, "Retired draft").unwrap();
        extract_draw_list(&tree, field, &mut cache, &mut paint, 1.0, &mut draw);
        let draft = Arc::downgrade(&cache.entries.get(key).unwrap().layout);
        drop(tree);
        let mut new_tree = UiTree::new();
        let public = new_tree.spawn(NodeKind::Text("Public label".into()), NodeStyle::default());
        assert_eq!(public, field);
        new_tree.set_bounds(public, Rect::new(0.0, 0.0, 220.0, 40.0));
        extract_draw_list(&new_tree, public, &mut cache, &mut paint, 1.0, &mut draw);
        assert!(hint.upgrade().is_none());
        assert!(draft.upgrade().is_none());
        assert!(cache.placeholders.get(key).is_none());
        assert!(cache.entries.get(key).is_none());
        assert!(!cache.trees.contains_key(&key.0));
    }

    #[test]
    fn byte_budget_evicts_the_oldest_layout_and_preserves_draw_list_fonts() {
        let mut first = UiTree::new();
        let mut second = UiTree::new();
        let value = "A".repeat(80);
        let left = first.spawn(NodeKind::Text(value.clone().into()), NodeStyle::default());
        let right = second.spawn(NodeKind::Text(value.clone().into()), NodeStyle::default());
        let third = second.spawn(NodeKind::Text(value.clone().into()), NodeStyle::default());
        assert_eq!(left, right);
        for (tree, id) in [(&mut first, left), (&mut second, right)] {
            tree.set_bounds(id, Rect::new(0.0, 0.0, 1_400.0, 40.0));
        }
        let mut cache = TextLayoutCache::with_budget(52 * 1024);
        assert!(!cache.has_fonts());
        assert_eq!(cache.register_font_bytes(font_test_data::AHEM), 1);
        assert!(cache.has_fonts());
        let mut paint = PaintCache::new();
        let mut left_list = DrawList::new();
        let mut right_list = DrawList::new();
        extract_draw_list(&first, left, &mut cache, &mut paint, 1.0, &mut left_list);
        extract_draw_list(&second, right, &mut cache, &mut paint, 2.0, &mut right_list);
        assert_eq!(cache.entries.len(), 2);
        let font_id = left_list.glyphs()[0].key.font_id;
        assert_eq!(right_list.glyphs()[0].key.font_id, font_id);
        assert_eq!(left_list.font_scope(), right_list.font_scope());
        assert_ne!(
            left_list.font_scope().namespace,
            TextLayoutCache::new().font_namespace()
        );

        let style = TextStyle::default();
        let style = style.resolve(crate::layout::Direction::Ltr, None, 16.0);
        let _ = cache.semantic_runs(&first, left).unwrap();
        let right = (second.id(), right);
        let third = (second.id(), third);
        assert_eq!(
            cache
                .shape_glyph_runs(third, &value, style, None, 1.0)
                .len(),
            80
        );
        assert!(cache.entries.get((first.id(), left)).is_some());
        assert!(cache.entries.get(right).is_none());
        assert!(cache.entries.get(third).is_some());

        let huge = "A".repeat(512);
        assert_eq!(
            cache.shape_glyph_runs(right, &huge, style, None, 1.0).len(),
            512
        );
        assert!(cache.glyphs(right, &huge, style, None, 1.0).is_none());
        assert_eq!(cache.entries.len(), 2);
        assert!(first.remove_subtree(left));
        cache.prune_removed(&first);
        assert!(cache.entries.get((first.id(), left)).is_none());
        assert!(cache.entries.get(third).is_some());

        assert_eq!(cache.shaper.instances.len(), 1);
        cache.font_collection_mut().clear();
        assert!(!cache.has_fonts());
        assert_ne!(cache.font_scope(), left_list.font_scope());
        for list in [&left_list, &right_list] {
            let source = cache.resolve_font(list.glyphs()[0].key.font_id).unwrap();
            assert_eq!(source.data, font_test_data::AHEM);
        }
    }

    #[test]
    fn reusing_a_registered_blob_keeps_issued_ids_and_drops_unissued_fonts() {
        let mut tree = UiTree::new();
        let node = tree.spawn(NodeKind::Text("A".into()), NodeStyle::default());
        let key = (tree.id(), node);
        let mut cache = TextLayoutCache::with_budget(0);
        let font = Blob::new(Arc::new(font_test_data::AHEM));
        let temporary = Blob::new(Arc::new(font_test_data::AHEM));
        let unused = temporary.downgrade();
        let register = |cache: &mut TextLayoutCache, blob| {
            let fonts = cache.font_collection_mut();
            fonts.clear();
            let families = fonts.register_fonts(blob, None);
            assert_eq!(families.len(), 1);
            fonts.set_generic_families(
                GenericFamily::SansSerif,
                families.into_iter().map(|(id, _)| id),
            );
        };
        let style = TextStyle::default();
        let style = style.resolved(16.0);

        register(&mut cache, font.clone());
        let glyph = cache.shape_glyph_runs(key, "A", style, None, 1.0)[0];
        let scope = cache.font_scope();
        register(&mut cache, temporary);
        assert_eq!(
            cache
                .measure_intrinsic(key, "AA", style, AvailableSpace::MaxContent, 1.0)
                .0,
            32.0
        );
        assert!(unused.upgrade().is_some());
        register(&mut cache, font);
        assert!(unused.upgrade().is_none());
        assert_eq!(cache.shape_glyph_runs(key, "A", style, None, 1.0), [glyph]);
        assert_eq!(cache.font_scope().namespace, scope.namespace);
        assert!(cache.font_scope().revision > scope.revision);
        assert_eq!(cache.shaper.instances.len(), 1);
    }

    #[test]
    fn overflowing_labels_share_one_marker_per_shape_style_and_font_revision() {
        let mut cache = TextLayoutCache::new();
        assert_eq!(cache.register_font_bytes(font_test_data::AHEM), 1);
        let mut left_tree = UiTree::new();
        let mut right_tree = UiTree::new();
        let left = left_tree.spawn(NodeKind::Text("ABCDE".into()), NodeStyle::default());
        let right = right_tree.spawn(NodeKind::Text("123456".into()), NodeStyle::default());
        let style = TextStyle::default().with(|style| {
            style.wrap = false;
            style.text_overflow = TextOverflow::Ellipsis;
        });
        let left = (left_tree.id(), left);
        let right = (right_tree.id(), right);
        let shape = |cache: &mut TextLayoutCache, key, value, size, scale| {
            let style = style.resolved(size);
            let entry = cache.shape(
                key,
                TextContent::Plain(value),
                style,
                (Some(50.0), scale),
                TextPresentation::default(),
                (ShapePurpose::Display, false),
            );
            (
                entry.ellipsis.clone().unwrap(),
                entry.glyphs.last().unwrap().key,
            )
        };
        let (first, first_key) = shape(&mut cache, left, "ABCDE", 16.0, 1.0);
        let (shared, shared_key) = shape(&mut cache, right, "123456", 16.0, 1.0);
        assert!(Arc::ptr_eq(&first, &shared));
        assert_eq!(first_key, shared_key);
        assert_eq!(first.width(), 16.0);
        let (scaled, scaled_key) = shape(&mut cache, right, "123456", 16.0, 2.0);
        assert!(!Arc::ptr_eq(&first, &scaled));
        assert_eq!(scaled.width(), 32.0);
        assert_eq!(first_key.font_id, scaled_key.font_id);
        assert_ne!(first_key.size_px_q4, scaled_key.size_px_q4);

        let _ = cache.font_collection_mut();
        let (fresh, _) = shape(&mut cache, left, "ABCDE", 16.0, 1.0);
        assert!(!Arc::ptr_eq(&first, &fresh));
    }

    #[test]
    fn semantic_ime_and_paint_preview_but_do_not_install_editor_scroll() {
        let mut tree = UiTree::new();
        let id = tree.spawn(
            NodeKind::Text("abcdefghij".into()),
            NodeStyle::default().with(|style| style.focus_mode = crate::FocusMode::All),
        );
        tree.set_text_input(id, Some(Default::default()));
        assert!(tree.set_focus_in(id, id));
        assert!(tree.set_text_selection_utf16(id, [0; 2]));
        tree.set_bounds(id, Rect::new(0.0, 0.0, 40.0, 30.0));
        let mut cache = TextLayoutCache::new();
        assert_eq!(cache.register_font_bytes(font_test_data::AHEM), 1);
        cache.refresh_editor(&mut tree, id, id).unwrap();
        let before = tree
            .text_edit(id)
            .unwrap()
            .geometry(|geometry, scroll| (Arc::clone(&geometry.layout), scroll))
            .unwrap();
        assert_eq!(before.1, [0.0; 2]);
        assert!(tree.set_text_selection_utf16(id, [10; 2]));

        let runs = cache.semantic_runs(&tree, id).unwrap();
        assert!(runs[0].bounds.x < -100.0);
        let ime = tree.ime_query(id, &mut cache).unwrap();
        assert!(ime.cursor_area.x > 30.0 && ime.cursor_area.x <= 40.0);
        let mut draw = DrawList::new();
        extract_draw_list(
            &tree,
            id,
            &mut cache,
            &mut PaintCache::new(),
            1.0,
            &mut draw,
        );
        assert!(draw.glyphs()[0].x < -100.0);

        let edit = tree.text_edit(id).unwrap();
        edit.geometry(|geometry, scroll| {
            assert!(Arc::ptr_eq(&before.0, &geometry.layout));
            assert_eq!(scroll, before.1);
        })
        .unwrap();
        cache.refresh_editor(&mut tree, id, id).unwrap();
        tree.text_edit(id)
            .unwrap()
            .geometry(|_, scroll| assert!(scroll[0] > 100.0))
            .unwrap();
    }

    #[test]
    fn definite_measurement_probes_leave_the_installed_editor_layout_alone() {
        let mut tree = UiTree::new();
        let value = "AA AA AA";
        let id = tree.spawn(NodeKind::Text(value.into()), NodeStyle::default());
        tree.set_bounds(id, Rect::new(0.0, 0.0, 40.0, 80.0));
        tree.set_text_input(
            id,
            Some(super::super::TextEditConfig::default().with(|config| config.multiline = true)),
        );
        let mut cache = TextLayoutCache::new();
        assert_eq!(cache.register_font_bytes(font_test_data::AHEM), 1);
        cache.bind_tree(&tree, 1.0);
        cache.refresh_editor(&mut tree, id, id).unwrap();
        let installed = tree
            .text_edit(id)
            .unwrap()
            .geometry(|geometry, _| Arc::clone(&geometry.layout))
            .unwrap();
        assert_eq!(installed.len(), 3);
        let (width, height) = cache.measure_intrinsic(
            (tree.id(), id),
            value,
            TextStyle::default().resolved(16.0),
            AvailableSpace::Definite(160.0),
            1.0,
        );
        assert_eq!((width, height), (128.0, installed.height() / 3.0));
        let entry = cache.entries.get((tree.id(), id)).unwrap();
        assert!(Arc::ptr_eq(&installed, &entry.layout));
        assert_eq!(entry.layout.len(), 3);
    }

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
            (tree.id(), id),
            value.into(),
            style.resolve(crate::layout::Direction::Rtl, None, 16.0),
            (Some(34.0), 1.0),
            TextPresentation::default(),
            (ShapePurpose::Display, false),
        );
        let first = entry.glyphs.first().unwrap();
        assert!(first.x < -20.0);
        assert!((entry.text_x[0] - first.x).abs() < 0.01);
    }

    #[test]
    fn intrinsic_ellipsis_labels_do_not_spuriously_elide_at_fractional_dpi() {
        let mut tree = UiTree::new();
        let mut cache = TextLayoutCache::new();
        assert_eq!(cache.register_font_bytes(font_test_data::AHEM), 1);
        let style = TextStyle::default().with(|style| {
            style.wrap = false;
            style.text_overflow = TextOverflow::Ellipsis;
        });
        for scale in [1.0_f32, 1.25, 1.5, 1.75, 2.0] {
            for label in ["File", "Edit", "View", "Help", "Assets"] {
                let id = tree.spawn(NodeKind::Text(label.into()), NodeStyle::default());
                let resolved = style.resolved(12.0);
                let (width, _) = cache.measure_intrinsic(
                    (tree.id(), id),
                    label,
                    resolved,
                    AvailableSpace::MaxContent,
                    scale,
                );
                // Simulate Taffy border/padding arithmetic rounding down by a few ULPs.
                let rounded_width = (width + 18.0) - 18.0;
                let entry = cache.shape(
                    (tree.id(), id),
                    TextContent::Plain(label),
                    resolved,
                    (Some(rounded_width), scale),
                    TextPresentation::default(),
                    (ShapePurpose::Display, false),
                );
                assert_eq!(
                    entry.glyphs.len(),
                    label.len(),
                    "label `{label}` at scale {scale} spuriously elided at intrinsic width {rounded_width}"
                );
            }
        }
    }
}
