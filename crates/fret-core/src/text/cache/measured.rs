use std::sync::Arc;

use smallvec::SmallVec;
use smol_str::SmolStr;

use super::{
    AvailableSpace, LayoutKey, Length, MeasuredText, ResolvedTextStyle, TextContent, TextStyle,
    entries::Entries, spilled_bytes,
};

#[derive(Clone, Copy)]
pub(super) struct MeasureInput<'a> {
    pub(super) text: &'a str,
    pub(super) style: ResolvedTextStyle<'a>,
    pub(super) scale: f32,
    font_rev: u64,
}

impl<'a> MeasureInput<'a> {
    /// Callers supply the default public presentation, without an editor or placeholder.
    pub(super) fn new(
        content: TextContent<'a>,
        style: ResolvedTextStyle<'a>,
        scale: f32,
        font_rev: u64,
    ) -> Option<Self> {
        let TextContent::Plain(text) = content else {
            return None;
        };
        if style.visible_chars.is_some()
            || style.visible_ratio.is_some()
            || style.text_effect.is_some()
            || style.text_modifier_range.is_some()
            || !style.inline_token_paints.is_empty()
        {
            return None;
        }
        let (style, scale) = style.normalized(scale);
        Some(Self {
            text,
            style,
            scale,
            font_rev,
        })
    }

    fn matches_style(self, style: &TextStyle) -> bool {
        style.font_size == Length::Px(self.style.font_size)
            && style.resolved(self.style.font_size) == self.style
    }
}

fn style_bytes(style: &TextStyle) -> usize {
    // Charge each resident for a complete stored style even when equal styles share an Arc.
    let font_family = if style.font_family.is_heap_allocated() {
        style.font_family.len()
    } else {
        0
    };
    let locale = style
        .locale
        .as_ref()
        .filter(|locale| locale.is_heap_allocated())
        .map_or(0, SmolStr::len);
    size_of::<TextStyle>()
        + 2 * size_of::<usize>()
        + font_family
        + locale
        + spilled_bytes(&style.font_features)
        + spilled_bytes(&style.font_variations)
}

#[derive(Clone, Copy)]
pub(super) enum SingleLineFit {
    Unwrapped,
    AtLeast(f32),
}

#[derive(Clone, Copy, Default)]
pub(super) struct Metrics {
    pub(super) single_line: Option<(SingleLineFit, MeasuredText)>,
    pub(super) intrinsic: [Option<MeasuredText>; 2],
}

impl Metrics {
    pub(super) fn get(self, width: AvailableSpace, scale: f32) -> Option<MeasuredText> {
        match width {
            AvailableSpace::MinContent => self.intrinsic[0],
            AvailableSpace::MaxContent => self.intrinsic[1],
            AvailableSpace::Definite(width) => {
                let (fit, size) = self.single_line?;
                let width = width * scale;
                (match fit {
                    SingleLineFit::Unwrapped => true,
                    SingleLineFit::AtLeast(min) => !width.is_finite() || width >= min,
                })
                .then_some(size)
            }
        }
    }

    pub(super) fn record(&mut self, width: AvailableSpace, size: MeasuredText) {
        match width {
            AvailableSpace::MinContent => self.intrinsic[0] = Some(size),
            AvailableSpace::MaxContent => self.intrinsic[1] = Some(size),
            AvailableSpace::Definite(_) => {}
        }
    }
}

pub(super) struct MeasuredEntry {
    text: SmallVec<[u8; 24]>,
    style: Arc<TextStyle>,
    font_rev: u64,
    scale: f32,
    pub(super) metrics: Metrics,
}

impl MeasuredEntry {
    pub(super) fn matches(&self, input: MeasureInput<'_>) -> bool {
        self.font_rev == input.font_rev
            && self.scale == input.scale
            && self.text.as_slice() == input.text.as_bytes()
            && input.matches_style(&self.style)
    }

    pub(super) fn store(
        entries: &mut Entries<Self>,
        key: LayoutKey,
        input: MeasureInput<'_>,
        metrics: Metrics,
    ) -> bool {
        if let Some(entry) = entries.get_mut(key).filter(|entry| entry.matches(input)) {
            entry.metrics = metrics;
            entries.touch(key);
            return true;
        }
        let previous = entries.remove(key);
        let style = previous
            .as_ref()
            .filter(|entry| input.matches_style(&entry.style))
            .or_else(|| {
                entries
                    .newest()
                    .filter(|entry| input.matches_style(&entry.style))
            })
            .map_or_else(
                || Arc::new(input.style.to_cached()),
                |entry| Arc::clone(&entry.style),
            );
        // Reuse spilled text storage when a warmed label changes its value every frame.
        let mut text = previous.map_or_else(SmallVec::new, |entry| entry.text);
        text.clear();
        text.extend_from_slice(input.text.as_bytes());
        let payload_bytes = style_bytes(&style).saturating_add(spilled_bytes(&text));
        entries.insert(
            key,
            Self {
                text,
                style,
                font_rev: input.font_rev,
                scale: input.scale,
                metrics,
            },
            payload_bytes,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        NodeKind, NodeStyle, UiTree,
        text::{
            Alignment, RichText, TextBoxTrim, TextDirection, TextOverflow, TextPresentation,
            WhiteSpace,
            cache::{CachedTextLayout, PrepareUse, TextLayoutCache},
        },
    };

    const LABEL: &str = "The quick brown fox crosses the quiet field under a cloudless sky.";

    fn cache(bytes: usize) -> TextLayoutCache {
        let mut cache = TextLayoutCache::with_budget(bytes);
        assert_eq!(cache.register_font_bytes(ttf_noto_sans::REGULAR), 1);
        cache
    }

    #[test]
    fn compact_metrics_match_direct_parley_at_intrinsic_and_wrapping_widths() {
        let mut actual = cache(8 * 1024 * 1024);
        let mut parley = cache(0);
        let mut tree = UiTree::new();
        let id = tree.spawn(NodeKind::Text(LABEL.into()), NodeStyle::default());
        let key = (tree.id(), id);
        let with = |edit: fn(&mut TextStyle)| TextStyle::default().with(edit);
        let cases = [
            (LABEL, TextStyle::default()),
            (
                LABEL,
                with(|style| style.text_box_trim = TextBoxTrim::CapBaseline),
            ),
            (LABEL, with(|style| style.letter_spacing = -10.0)),
            (LABEL, with(|style| style.alignment = Alignment::Center)),
            (LABEL, with(|style| style.alignment = Alignment::End)),
            (
                LABEL,
                with(|style| style.text_overflow = TextOverflow::Ellipsis),
            ),
            (
                "البداية 12 النهاية",
                with(|style| style.direction = TextDirection::Rtl),
            ),
            (
                "البداية 12 النهاية",
                with(|style| {
                    style.direction = TextDirection::Rtl;
                    style.wrap = false;
                }),
            ),
            (
                "a line with trailing spaces   ",
                with(|style| style.white_space = WhiteSpace::PreWrap),
            ),
            (
                "a hard break\nends the line",
                with(|style| style.wrap = false),
            ),
            (
                "a soft hy\u{ad}phen can change the wrap",
                TextStyle::default(),
            ),
        ];
        for (text, style) in cases {
            for scale in [1.0, 1.25, 2.0] {
                let (style, _) = style.resolved(15.0).normalized(scale);
                let mut entry = CachedTextLayout::default();
                parley.shaper.prepare(
                    key,
                    &mut entry,
                    text.into(),
                    (style, scale),
                    (
                        TextPresentation::default(),
                        PrepareUse {
                            shared: false,
                            numeric_width: None,
                        },
                    ),
                    || None,
                );
                let full = parley.shaper.probe(&mut entry, None).0.full_width() / scale;
                let widths = [
                    AvailableSpace::MinContent,
                    AvailableSpace::MaxContent,
                    AvailableSpace::Definite(full + 128.0),
                    AvailableSpace::Definite(full),
                    AvailableSpace::Definite(full * 0.99),
                    AvailableSpace::Definite(full * 0.30),
                    AvailableSpace::Definite(0.0),
                    AvailableSpace::Definite(full + 32.0),
                ];
                for width in widths.into_iter().cycle().take(2 * widths.len()) {
                    let expected = parley.shaper.measure(&mut entry, width);
                    let (size, first_line) = actual.measure_leaf(
                        key,
                        text.into(),
                        style,
                        (width, scale),
                        (TextPresentation::default(), None, false),
                    );
                    let context = (text, style.alignment, style.direction, width, scale);
                    assert_eq!(size, expected.size, "{context:?}");
                    let line = |line: crate::text::FirstLine| {
                        [line.baseline, line.block.height, line.block.top_trim]
                    };
                    assert_eq!(
                        first_line.map(line),
                        expected.first_line.map(line),
                        "{context:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn long_single_line_metrics_hit_without_heavy_residency_or_allocations() {
        let mut cache = cache(8 * 1024 * 1024);
        let mut tree = UiTree::new();
        let id = tree.spawn(NodeKind::Text(LABEL.into()), NodeStyle::default());
        let key = (tree.id(), id);
        let style = TextStyle::default();
        let style = style.resolved(14.0);
        let wide = AvailableSpace::Definite(1_200.0);
        let size = cache.measure_intrinsic(key, LABEL, style, wide, 1.0);
        let entry = cache.measured.get(key).unwrap();
        assert!(LABEL.len() > 64);
        let Some((SingleLineFit::AtLeast(canonical), _)) = entry.metrics.single_line else {
            panic!("missing canonical width");
        };
        assert!(canonical > 0.0);
        assert!(cache.entries.get(key).is_none());

        let intrinsic = [AvailableSpace::MinContent, AvailableSpace::MaxContent].map(|width| {
            (
                width,
                cache.measure_intrinsic(key, LABEL, style, width, 1.0),
            )
        });
        let allocations = allocation_counter::measure(|| {
            for i in 0..128 {
                let width = AvailableSpace::Definite(canonical + i as f32);
                assert_eq!(cache.measure_intrinsic(key, LABEL, style, width, 1.0), size);
                for (width, expected) in intrinsic {
                    assert_eq!(
                        cache.measure_intrinsic(key, LABEL, style, width, 1.0),
                        expected
                    );
                }
            }
        });
        assert_eq!((allocations.bytes_total, allocations.count_total), (0, 0));
        assert!(cache.entries.get(key).is_none());
    }

    #[test]
    fn compact_metrics_verify_edits_style_scale_and_font_revision() {
        let mut actual = cache(8 * 1024 * 1024);
        let mut fresh = cache(0);
        let mut tree = UiTree::new();
        let id = tree.spawn(NodeKind::Text(LABEL.into()), NodeStyle::default());
        let key = (tree.id(), id);
        let style = TextStyle::default();
        let large = TextStyle::default().with(|style| style.font_size = Length::Px(28.0));
        let width = AvailableSpace::Definite(640.0);
        let alternate = "edited text has different metrics";
        let scenarios = [
            (LABEL, style.resolved(14.0), 1.0),
            (alternate, style.resolved(14.0), 1.0),
            (alternate, large.resolved(28.0), 1.0),
            (alternate, large.resolved(28.0), 1.25),
        ];
        for (label, style, scale) in scenarios {
            tree.set_text_authoritative(id, label).unwrap();
            assert_eq!(
                actual.measure_intrinsic(key, label, style, width, scale),
                fresh.measure_intrinsic(key, label, style, width, scale),
            );
            assert!(actual.measured.get(key).is_some());
        }
        let before = actual.font_db_rev();
        for cache in [&mut actual, &mut fresh] {
            cache.font_collection_mut().clear();
            assert_eq!(cache.register_font_bytes(font_test_data::AHEM), 1);
        }
        assert_ne!(actual.font_db_rev(), before);
        assert!(actual.measured.get(key).is_none());
        let (_, style, scale) = scenarios[1];
        assert_eq!(
            actual.measure_intrinsic(key, alternate, style, width, scale),
            fresh.measure_intrinsic(key, alternate, style, width, scale),
        );
        assert!(actual.measured.get(key).is_some());

        let rich = Arc::new(RichText {
            text: "\u{fffc} edited text has different metrics".into(),
            spans: Vec::new(),
            inline_boxes: vec![crate::text::InlineBox {
                id: 5,
                index: 0,
                width: 12.0,
                height: 20.0,
                baseline: None,
                vertical_align: Default::default(),
            }],
        });
        let content = TextContent::Rich(&rich);
        assert_eq!(
            actual.measure_intrinsic(key, content, style, width, scale),
            fresh.measure_intrinsic(key, content, style, width, scale),
        );
        assert!(actual.measured.get(key).is_none());

        actual.measure_intrinsic(key, alternate, style, width, scale);
        assert!(actual.measured.get(key).is_some());
        let editor = (TextPresentation::default(), Some("placeholder"), true);
        let with_editor = |cache: &mut TextLayoutCache| {
            cache
                .measure_leaf(key, "".into(), style, (width, scale), editor)
                .0
        };
        assert_eq!(with_editor(&mut actual), with_editor(&mut fresh));
        assert!(actual.measured.get(key).is_none());
        actual.measure_intrinsic(key, alternate, style, width, scale);
        actual.clear();
        assert_eq!(actual.measured.len(), 0);
        assert!(actual.measure_scratch.is_none());
    }

    #[test]
    fn measured_entries_are_pruned_after_regular_and_lagged_removals() {
        let mut tree = UiTree::new();
        let mut cache = cache(8 * 1024 * 1024);
        cache.bind_tree(&tree, 1.0);
        let style = TextStyle::default();
        let [first, lagged, live] = [(); 3].map(|_| {
            let id = tree.spawn(NodeKind::Text(LABEL.into()), NodeStyle::default());
            let key = (tree.id(), id);
            cache.measure_intrinsic(
                key,
                LABEL,
                style.resolved(14.0),
                AvailableSpace::MaxContent,
                1.0,
            );
            assert!(cache.measured.get(key).is_some());
            id
        });
        assert!(tree.remove_subtree(first));
        cache.prune_removed(&tree);
        assert!(cache.measured.get((tree.id(), first)).is_none());

        assert!(tree.remove_subtree(lagged));
        let mut cursor = tree.removal_cursor();
        for _ in 0..4_100 {
            let id = tree.spawn(NodeKind::Box, NodeStyle::default());
            assert!(tree.remove_subtree(id));
        }
        assert!(tree.drain_removals(&mut cursor).is_err());
        cache.prune_removed(&tree);
        assert!(cache.measured.get((tree.id(), lagged)).is_none());
        assert!(cache.measured.get((tree.id(), live)).is_some());
    }

    #[test]
    fn tiny_budgets_keep_transient_results_with_exact_metrics() {
        let mut tree = UiTree::new();
        let key = (
            tree.id(),
            tree.spawn(NodeKind::Text(LABEL.into()), NodeStyle::default()),
        );
        let style = TextStyle::default();
        let style = style.resolved(16.0);
        let mut reference = cache(8 * 1024 * 1024);
        for bytes in [0, 64, 4096] {
            let mut small = cache(bytes);
            for width in [
                AvailableSpace::MinContent,
                AvailableSpace::Definite(110.0),
                AvailableSpace::MaxContent,
            ] {
                assert_eq!(
                    small.measure_intrinsic(key, LABEL, style, width, 1.0),
                    reference.measure_intrinsic(key, LABEL, style, width, 1.0),
                );
            }
            assert_eq!(small.measured.len(), 0);
            assert!(small.measure_scratch.is_none());
        }
    }

    #[test]
    fn unwrapped_aligned_trailing_space_matches_cold_parley_when_narrowing() {
        let mut warm = cache(8 * 1024 * 1024);
        let mut cold = cache(0);
        let mut tree = UiTree::new();
        let with = |edit: fn(&mut TextStyle)| TextStyle::default().with(edit);
        let cases = [
            with(|s| {
                s.white_space = WhiteSpace::Pre;
                s.alignment = Alignment::Center;
            }),
            with(|s| {
                s.white_space = WhiteSpace::Pre;
                s.alignment = Alignment::End;
            }),
            with(|s| {
                s.white_space = WhiteSpace::PreWrap;
                s.wrap = false;
                s.alignment = Alignment::Center;
            }),
            with(|s| {
                s.white_space = WhiteSpace::PreWrap;
                s.wrap = false;
                s.alignment = Alignment::End;
            }),
        ];
        for style in cases {
            let resolved = style.resolved(16.0);
            let id = tree.spawn(NodeKind::Text("A ".into()), NodeStyle::default());
            let key = (tree.id(), id);
            let a_width = cold
                .measure_intrinsic(key, "A", resolved, AvailableSpace::MaxContent, 1.0)
                .0;
            let a_space_width = cold
                .measure_intrinsic(key, "A ", resolved, AvailableSpace::MaxContent, 1.0)
                .0;
            assert!(a_space_width > a_width);
            let narrow = (a_width + a_space_width) * 0.5;
            for width in [
                AvailableSpace::Definite(200.0),
                AvailableSpace::Definite(narrow),
                AvailableSpace::Definite(narrow),
            ] {
                assert_eq!(
                    warm.measure_intrinsic(key, "A ", resolved, width, 1.0),
                    cold.measure_intrinsic(key, "A ", resolved, width, 1.0),
                    "width={width:?}, style={style:?}",
                );
            }
        }
    }

    #[test]
    fn compact_hit_releases_stale_transient_and_rejected_entry_falls_back_to_main_lru() {
        let mut cache = cache(256 * 1024);
        let mut tree = UiTree::new();
        let short = tree.spawn(NodeKind::Text("short".into()), NodeStyle::default());
        let huge_text = "A".repeat(4_096);
        let huge = tree.spawn(
            NodeKind::Text(huge_text.as_str().into()),
            NodeStyle::default(),
        );
        let style = TextStyle::default();
        let resolved = style.resolved(16.0);

        // Warm compact entry for short label.
        cache.measure_intrinsic(
            (tree.id(), short),
            "short",
            resolved,
            AvailableSpace::Definite(200.0),
            1.0,
        );
        // Shape oversized label into main tier transient slot.
        let _ = cache.shape_glyph_runs((tree.id(), huge), huge_text.as_str(), resolved, None, 1.0);
        assert!(cache.entries.just_finished((tree.id(), huge)).is_some());
        // A compact hit must drop the expired transient layout.
        cache.measure_intrinsic(
            (tree.id(), short),
            "short",
            resolved,
            AvailableSpace::Definite(200.0),
            1.0,
        );
        assert!(cache.entries.just_finished((tree.id(), huge)).is_none());

        // A collapsed-whitespace text whose raw bytes exceed compact budget (32 KiB)
        // must fall back to the main shaped LRU instead of reshaping every probe.
        let normal = TextStyle::default().with(|s| s.white_space = WhiteSpace::Normal);
        let normal_resolved = normal.resolved(16.0);
        let mut padded = String::with_capacity(40_961);
        padded.push('A');
        padded.extend(std::iter::repeat_n(' ', 40_960));
        let padded_node = tree.spawn(NodeKind::Text(padded.as_str().into()), NodeStyle::default());
        let key = (tree.id(), padded_node);
        cache.track_reshapes(16);
        cache.measure_intrinsic(
            key,
            padded.as_str(),
            normal_resolved,
            AvailableSpace::Definite(1_024.0),
            1.0,
        );
        let first_reshapes = cache.drain_reshapes().0.count();
        assert_eq!(first_reshapes, 1);
        assert!(cache.measured.get(key).is_none());
        assert!(cache.entries.get(key).is_some());
        cache.measure_intrinsic(
            key,
            padded.as_str(),
            normal_resolved,
            AvailableSpace::Definite(1_024.0),
            1.0,
        );
        assert_eq!(cache.drain_reshapes().0.count(), 0);
    }

    #[test]
    fn wrapping_working_set_uses_full_shared_budget_when_measured_is_empty() {
        let cache = cache(8 * 1024 * 1024);
        assert_eq!(cache.entries.budget(), cache.shared_budget);
        assert!(cache.entries.budget() > 6 * 1024 * 1024);
    }

    #[test]
    fn compact_measured_text_above_clip_culls_without_promoting_to_display_lru() {
        use crate::{
            layout::{FlexDirection, LayoutPass, Overflow, ViewportMetrics},
            paint::{PaintCache, extract_draw_list},
        };
        use fret_render::{Color, DrawList};

        let mut tree = UiTree::new();
        let scroller = tree.spawn(
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.width = Length::Px(120.0);
                style.height = Length::Px(40.0);
                style.flex_direction = FlexDirection::Column;
                style.overflow_y = Overflow::Scroll;
            }),
        );
        let row = NodeStyle::default().with(|style| {
            style.width = Length::Px(120.0);
            style.height = Length::Px(40.0);
            style.flex_shrink = 0.0;
            style.text_color = Color::WHITE;
        });
        let first = tree
            .spawn_child(
                scroller,
                NodeKind::Text("Above viewport".into()),
                row.clone(),
            )
            .unwrap();
        let spacer = tree
            .spawn_child(
                scroller,
                NodeKind::Box,
                NodeStyle::default().with(|style| {
                    style.width = Length::Px(120.0);
                    style.height = Length::Px(120.0);
                    style.flex_shrink = 0.0;
                }),
            )
            .unwrap();
        let visible = tree
            .spawn_child(scroller, NodeKind::Text("Visible".into()), row)
            .unwrap();
        let _ = spacer;
        let mut text = cache(8 * 1024 * 1024);
        tree.layout(LayoutPass::new(ViewportMetrics::new([120.0, 40.0])).with_text(&mut text, 1.0));
        assert!(text.measured.get((tree.id(), first)).is_some());
        assert!(text.entries.get((tree.id(), first)).is_none());

        assert!(tree.set_scroll_offset(scroller, [0.0, 160.0]));
        let mut draw = DrawList::new();
        extract_draw_list(
            &tree,
            scroller,
            &mut text,
            &mut PaintCache::new(),
            1.0,
            &mut draw,
        );
        assert!(
            text.entries.get((tree.id(), first)).is_none(),
            "culled compact-measured label above the scroll clip must not promote to display LRU"
        );
        assert!(
            text.entries.get((tree.id(), visible)).is_some(),
            "visible label must still paint and promote"
        );
        assert!(!draw.glyphs().is_empty());
    }
}
