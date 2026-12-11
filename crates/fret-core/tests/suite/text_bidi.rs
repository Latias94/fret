use std::ops::Range;

use fret_core::{
    ChangeSource, DirtyFlags, InputEvent, KeyCode, KeyStroke, Modifiers, NavDirection, NodeId,
    NodeKind, NodeStyle, UiTree, Utf16Range,
    layout::{LayoutPass, Length, ViewportMetrics},
    paint::{PaintCache, extract_draw_list},
    text::{Affinity, TextDirection, TextEditConfig, TextLayoutCache, TextStyle},
};
use fret_render::{DrawList, PositionedGlyph, Rect};

fn editor(tree: &mut UiTree, source: &str) -> NodeId {
    let id = tree.spawn(
        NodeKind::Text(source.into()),
        NodeStyle::default().with(|style| {
            style.focus_mode = fret_core::FocusMode::All;
            style.width = Length::Px(640.0);
            style.height = Length::Px(100.0);
        }),
    );
    tree.set_text_input(
        id,
        Some(TextEditConfig::default().with(|c| c.multiline = true)),
    );
    id
}

fn layout(tree: &mut UiTree) -> TextLayoutCache {
    let mut cache = TextLayoutCache::new();
    for font in [
        ttf_noto_sans::REGULAR,
        font_test_data::NOTOSERIFHEBREW_AUTOHINT_METRICS,
    ] {
        assert!(cache.register_font_bytes(font) > 0);
    }
    tree.layout(LayoutPass::new(ViewportMetrics::new([640.0, 100.0])).with_text(&mut cache, 1.0));
    cache
}

fn bytes(source: &str, part: &str) -> Range<usize> {
    let start = source.find(part).unwrap();
    start..start + part.len()
}

fn utf16(source: &str, part: &str) -> Utf16Range {
    let start = source[..bytes(source, part).start].encode_utf16().count();
    Utf16Range::new(start, start + part.encode_utf16().count())
}

fn bounds(tree: &UiTree, id: NodeId, cache: &mut TextLayoutCache, part: &str) -> Rect {
    let source = tree.text_edit(id).unwrap().draft();
    tree.bounds_for_range_utf16(id, utf16(source, part), cache)
        .unwrap()
}

fn glyphs(tree: &UiTree, id: NodeId, cache: &mut TextLayoutCache) -> Vec<PositionedGlyph> {
    let mut list = DrawList::new();
    extract_draw_list(tree, id, cache, &mut PaintCache::new(), 1.0, &mut list);
    list.glyphs().to_vec()
}

#[test]
fn rich_span_paint_walks_rtl_clusters_in_reverse_source_order() {
    use std::sync::Arc;

    use fret_core::text::{RichText, TextSpan};
    use fret_render::{Color, DrawCmd, GlyphRunSource};

    let text = "בדה";
    let first = Color::from_srgb8(220, 40, 20, 255);
    let last = Color::from_srgb8(20, 60, 230, 255);
    let mut tree = UiTree::new();
    let id = tree.spawn(
        NodeKind::RichText(Arc::new(RichText {
            text: text.into(),
            spans: vec![
                TextSpan {
                    range: bytes(text, "ב"),
                    color: Some(first),
                    ..Default::default()
                },
                TextSpan {
                    range: bytes(text, "ה"),
                    color: Some(last),
                    ..Default::default()
                },
            ],
            ..Default::default()
        })),
        NodeStyle::default().with(|style| style.text_color = Color::WHITE),
    );
    let mut cache = layout(&mut tree);
    let mut list = DrawList::new();
    extract_draw_list(
        &tree,
        id,
        &mut cache,
        &mut PaintCache::new(),
        1.0,
        &mut list,
    );
    let colors: Vec<_> = list
        .commands()
        .iter()
        .filter_map(|cmd| match cmd {
            DrawCmd::GlyphRun {
                source: GlyphRunSource::Text { start, count },
                color,
                ..
            } => Some((*start, *count, *color)),
            _ => None,
        })
        .collect();
    assert_eq!(colors, [(0, 1, last), (1, 1, Color::WHITE), (2, 1, first)]);
    assert_eq!(list.glyphs().len(), 3);
    assert!(list.glyphs().iter().all(|glyph| glyph.key.glyph_id != 0));
}

#[test]
fn automatic_literals_have_the_visual_order_of_authored_isolates_and_source_semantics() {
    let source = "בד 🦀 /x/y -12.5 דב\nדב +7";
    let reference = "בד 🦀 \u{2066}/x/y\u{2069} \u{2066}-12.5\u{2069} דב\nדב \u{2066}+7\u{2069}";
    let mut tree = UiTree::new();
    let field = editor(&mut tree, source);
    let authored = editor(&mut tree, reference);
    assert!(tree.set_focus_in(field, field));
    let mut cache = layout(&mut tree);

    let actual = glyphs(&tree, field, &mut cache);
    assert!(!actual.is_empty());
    assert_eq!(actual, glyphs(&tree, authored, &mut cache));
    let path = bounds(&tree, field, &mut cache, "/x/y");
    let number = bounds(&tree, field, &mut cache, "-12.5");
    assert!(number.x + number.width <= path.x);
    for (left, right) in [("/", "x"), ("-", "1"), (".", "5")] {
        assert!(
            bounds(&tree, field, &mut cache, left).x < bounds(&tree, field, &mut cache, right).x
        );
    }

    // Probe the interior of each side of the glyph, including both ends of the isolates.
    for part in ["/", "y", "-", "5", "+", "7"] {
        let rect = bounds(&tree, field, &mut cache, part);
        let range = utf16(source, part);
        assert!(rect.width > 0.0 && rect.height > 0.0);
        for (fraction, index) in [(0.25, range.start), (0.75, range.end)] {
            let point = [rect.x + fraction * rect.width, rect.y + 0.5 * rect.height];
            assert_eq!(
                tree.char_index_for_point_utf16(field, point, &mut cache),
                Some(index),
                "{part}"
            );
        }
    }

    let source_path = utf16(source, "/x/y");
    let display_path = utf16(reference, "/x/y");
    for (source_index, display_index, affinity) in [
        (
            source_path.start,
            display_path.start - 1,
            Affinity::Upstream,
        ),
        (source_path.start, display_path.start, Affinity::Downstream),
        (source_path.end, display_path.end, Affinity::Upstream),
        (source_path.end, display_path.end + 1, Affinity::Downstream),
    ] {
        let mut caret = |id, index| {
            assert!(tree.set_visual_text_selection_utf16(id, [(index, affinity); 2]));
            tree.bounds_for_range_utf16(id, Utf16Range::new(index, index), &mut cache)
                .unwrap()
        };
        let projected = caret(field, source_index);
        assert_eq!(projected, caret(authored, display_index));
        assert_eq!(
            tree.ime_query(field, &mut cache).unwrap().cursor_area,
            projected
        );
    }

    let next_line = source.find('\n').unwrap() + 1;
    let lines: Vec<_> = cache.semantic_lines(&tree, field).map(|(r, _)| r).collect();
    assert_eq!(lines, [0..next_line, next_line..source.len()]);
    let runs = cache.semantic_runs(&tree, field).unwrap();
    let mut byte = 0;
    for run in &runs {
        assert_eq!(run.bytes.start, byte);
        let slice = &source[run.bytes.clone()];
        assert!(!slice.is_empty());
        assert!(
            run.lengths
                .iter()
                .map(|&len| usize::from(len))
                .eq(slice.chars().map(char::len_utf8))
        );
        assert_eq!(run.lengths.len(), run.positions.len());
        assert_eq!(run.lengths.len(), run.widths.len());
        for (part, direction) in [
            ("בד", TextDirection::Rtl),
            ("/x/y", TextDirection::Ltr),
            ("-12.5", TextDirection::Ltr),
            ("+7", TextDirection::Ltr),
        ] {
            let span = bytes(source, part);
            if span.start < run.bytes.end && run.bytes.start < span.end {
                assert_eq!(run.direction, direction, "{slice:?}");
            }
        }
        byte = run.bytes.end;
    }
    assert_eq!(byte, source.len());
    assert_eq!(tree.text_edit(field).unwrap().draft(), source);
    assert_eq!(tree.kind(field), Some(&NodeKind::Text(source.into())));
}

#[test]
fn isolating_the_first_strong_character_keeps_auto_start_alignment() {
    let source = "/בד/42";
    let mut tree = UiTree::new();
    let field = editor(&mut tree, source);
    let reference = editor(&mut tree, "\u{2066}/בד/42\u{2069}");
    tree.node_mut(reference)
        .and_then(|mut node| {
            node.set_text_style(Some(
                TextStyle::default().with(|s| s.direction = TextDirection::Rtl),
            ))
        })
        .unwrap();
    let mut cache = layout(&mut tree);
    let path = bounds(&tree, field, &mut cache, source);
    assert!(path.x > tree.bounds(field).unwrap().width / 2.0 && path.width > 0.0);
    assert_eq!(
        glyphs(&tree, field, &mut cache),
        glyphs(&tree, reference, &mut cache)
    );
}

#[test]
fn shift_arrows_select_the_signed_decimal_in_its_visual_order() {
    let source = "בד -12.5 דב";
    let mut tree = UiTree::new();
    let field = editor(&mut tree, source);
    assert!(tree.set_focus_in(field, field));
    let mut cache = layout(&mut tree);
    cache.refresh_editor(&mut tree, field, field).unwrap();
    let number = utf16(source, "-12.5");
    for (direction, index, affinity, selections) in [
        (
            NavDirection::Right,
            number.start,
            Affinity::Downstream,
            ["-", "-1", "-12", "-12.", "-12.5"],
        ),
        (
            NavDirection::Left,
            number.end,
            Affinity::Upstream,
            ["5", ".5", "2.5", "12.5", "-12.5"],
        ),
    ] {
        assert!(tree.set_visual_text_selection_utf16(field, [(index, affinity); 2]));
        for expected in selections {
            let stroke = KeyStroke::logical(
                KeyCode::Arrow(direction),
                Modifiers {
                    shift: true,
                    ..Default::default()
                },
            );
            assert!(
                tree.dispatch(
                    field,
                    InputEvent::KeyDown {
                        stroke,
                        repeat: false
                    },
                    Default::default()
                )
                .consumed
            );
            assert_eq!(tree.copy_selection(field), Some(expected));
        }
        assert_eq!(tree.selected_range_utf16(field), Some(number));
    }
}

#[test]
fn explicit_path_updates_a_warm_layout_and_selection_stays_in_utf16_source_units() {
    let source = "בד 🦀 /a [# -7] דב";
    let path = "/a [# -7]";
    let range = bytes(source, path);
    let units = utf16(source, path);
    assert_ne!(range.start, units.start);
    let mut tree = UiTree::new();
    let field = editor(&mut tree, source);
    assert!(tree.set_focus_in(field, field));
    let mut cache = layout(&mut tree);
    let slash_precedes_sign = |tree: &UiTree, cache: &mut TextLayoutCache| {
        bounds(tree, field, cache, "/").x < bounds(tree, field, cache, "-").x
    };
    assert!(!slash_precedes_sign(&tree, &mut cache));

    tree.clear_dirty();
    assert!(cache.set_bidi_isolates(&mut tree, field, std::slice::from_ref(&range)));
    assert!(
        tree.dirty_flags(field)
            .contains(DirtyFlags::LAYOUT | DirtyFlags::PAINT | DirtyFlags::A11Y)
    );
    assert!(slash_precedes_sign(&tree, &mut cache));
    assert!(tree.set_visual_text_selection_utf16(
        field,
        [
            (units.end, Affinity::Upstream),
            (units.start, Affinity::Downstream)
        ]
    ));
    let selection = tree.text_edit(field).unwrap().visual_selection();
    assert_eq!(
        selection.map(|caret| (caret.byte, caret.affinity)),
        [
            (range.end, Affinity::Upstream),
            (range.start, Affinity::Downstream)
        ]
    );
    assert_eq!(tree.selected_range_utf16(field), Some(units));
    assert_eq!(tree.text_for_range_utf16(field, units), Some(path));
    assert_eq!(tree.copy_selection(field), Some(path));

    let crab = utf16(source, "🦀");
    assert_eq!(tree.text_for_range_utf16(field, crab), Some("🦀"));
    assert!(
        tree.text_for_range_utf16(field, Utf16Range::new(crab.start + 1, crab.end))
            .is_none()
    );
    let runs = cache.semantic_runs(&tree, field).unwrap();
    let projected: String = runs.iter().map(|r| &source[r.bytes.clone()]).collect();
    assert_eq!(projected, source);

    assert!(cache.set_bidi_isolates(&mut tree, field, &[]));
    assert!(!slash_precedes_sign(&tree, &mut cache));
    assert_eq!(tree.copy_selection(field), Some(path));
    assert!(cache.set_bidi_isolates(&mut tree, field, std::slice::from_ref(&range)));
    assert!(slash_precedes_sign(&tree, &mut cache));

    // All previous byte boundaries are still valid in this new draft.
    assert!(tree.replace_text_in_range_utf16(
        field,
        field,
        utf16(source, "a"),
        "b",
        ChangeSource::Programmatic
    ));
    assert_eq!(tree.text_edit(field).unwrap().draft(), "בד 🦀 /b [# -7] דב");
    assert!(!slash_precedes_sign(&tree, &mut cache));
}
