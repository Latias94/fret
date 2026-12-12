use fret_core::layout::{AlignItems, FlexDirection, LayoutPass, Length, ViewportMetrics};
use fret_core::paint::{PaintCache, extract_draw_list};
use fret_core::semantics::{SemanticsFlags, SemanticsNode};
use fret_core::text::{TextEditConfig, TextLayoutCache, TextStyle};
use fret_core::{
    ActionId, ChangeSource, CommitPolicy, EditPhase, ImePurpose, InputEvent, KeyBinding, KeyChord,
    KeyCode, KeyStroke, Modifiers, NavDirection, NodeId, NodeKind, NodeStyle, PathId,
    ShortcutPlatform, UiAction, UiTree, Utf16Range, WriteBinding,
};
use fret_render::{Color, DrawCmd, DrawList, Rect};

#[test]
fn seats_edit_independent_documents_and_blink_on_one_surface() {
    use fret_core::{InputDeviceId, PointerDispatchOptions, SeatId};

    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let second = SeatId(1);
    let device = InputDeviceId(2);
    let mut editors = Vec::new();
    for (seat, initial) in [(SeatId::PRIMARY, "a"), (second, "b")] {
        let node = tree
            .spawn_child(
                root,
                NodeKind::Text(initial.into()),
                NodeStyle::default().with(|style| style.focus_mode = fret_core::FocusMode::All),
            )
            .unwrap();
        tree.set_text_input(
            node,
            Some(TextEditConfig::default().with(|config| {
                config.caret_blink_interval_ms = Some(500);
            })),
        );
        assert!(tree.set_focus_for_seat(root, seat, node));
        editors.push(node);
    }
    tree.set_pointer_device_seat(device, second);
    let dispatch = |tree: &mut UiTree, device, event| {
        tree.dispatch_with_pointer_options(
            root,
            event,
            Default::default(),
            PointerDispatchOptions {
                device,
                ..Default::default()
            },
        )
        .consumed
    };
    assert!(dispatch(
        &mut tree,
        None,
        InputEvent::ImePreedit {
            text: "仮".into(),
            selection_utf16: None
        }
    ));
    assert!(dispatch(
        &mut tree,
        Some(device),
        InputEvent::TextCommit("2".into())
    ));
    assert_eq!(tree.text_edit(editors[0]).unwrap().draft(), "a仮");
    assert_eq!(tree.text_edit(editors[1]).unwrap().draft(), "b2");
    assert!(dispatch(
        &mut tree,
        None,
        InputEvent::TextCommit("1".into())
    ));
    assert_eq!(tree.text_edit(editors[0]).unwrap().draft(), "a1");
    assert!(tree.tick_caret(0.6));
    assert!(dispatch(
        &mut tree,
        Some(device),
        InputEvent::TextCommit("!".into())
    ));
    assert!((tree.caret_redraw_after(root).unwrap() - 0.4).abs() < 0.001);
    tree.clear_focus_for_seat(SeatId::PRIMARY);
    assert_eq!(tree.caret_redraw_after(root), Some(0.5));
    assert!(!tree.is_text_editing(editors[0]));
    assert_eq!(tree.text_edit(editors[1]).unwrap().draft(), "b2!");
}

#[test]
fn same_editor_keeps_its_first_seats_draft_until_blur_and_routes_ime_and_clipboard() {
    use fret_core::{InputDeviceId, PointerDispatchOptions, SeatId};

    let [primary, second, third] = [SeatId::PRIMARY, SeatId(1), SeatId(2)];
    for (owner, waiting) in [(primary, second), (second, third)] {
        let mut tree = UiTree::new();
        let id = editor(&mut tree, "a", false, 180.0, 30.0);
        tree.clear_focus_for_seat(primary);
        tree.set_pointer_device_seat(InputDeviceId(2), second);
        tree.set_pointer_device_seat(InputDeviceId(3), third);
        tree.set_shortcut_platform(ShortcutPlatform::Control);
        assert!(tree.set_focus_for_seat(id, owner, id));
        assert!(tree.set_focus_for_seat(id, waiting, id));
        assert!(tree.is_text_editing(id));
        let dispatch = |tree: &mut UiTree, seat, event| {
            tree.dispatch_with_pointer_options(
                id,
                event,
                Default::default(),
                PointerDispatchOptions {
                    device: match seat {
                        seat if seat == second => Some(InputDeviceId(2)),
                        seat if seat == third => Some(InputDeviceId(3)),
                        _ => None,
                    },
                    ..Default::default()
                },
            )
        };
        let preedit = |text: &str| InputEvent::ImePreedit {
            text: text.into(),
            selection_utf16: None,
        };
        let key = |letter: &str| InputEvent::KeyDown {
            stroke: KeyStroke::logical(
                KeyCode::Character(letter.into()),
                ShortcutPlatform::Control.primary_modifiers(),
            ),
            repeat: false,
        };
        assert_eq!(dispatch(&mut tree, owner, preedit("仮")).seat, owner);
        let mark = tree.marked_range_utf16(id).unwrap();
        let _ = dispatch(&mut tree, waiting, preedit("stale"));
        let _ = dispatch(&mut tree, waiting, InputEvent::TextCommit("wrong".into()));
        let _ = dispatch(&mut tree, waiting, key("a"));
        assert_eq!(tree.text_edit(id).unwrap().draft(), "a仮");
        assert_eq!(tree.marked_range_utf16(id), Some(mark));

        assert!(dispatch(&mut tree, owner, InputEvent::TextCommit("字".into())).consumed);
        assert!(dispatch(&mut tree, owner, key("a")).consumed);
        let copy = dispatch(&mut tree, owner, key("c")).clipboard.unwrap();
        assert_eq!(tree.clipboard_text(copy), Some("a字"));
        assert!(dispatch(&mut tree, waiting, key("v")).clipboard.is_none());
        let stale = dispatch(&mut tree, owner, key("v")).clipboard.unwrap();
        tree.clear_focus_for_seat(owner);
        assert_eq!(tree.focused_for_seat(waiting), Some(id));
        assert!(!tree.apply_clipboard_paste(stale, "wrong"));

        let _ = dispatch(&mut tree, waiting, InputEvent::TextCommit("!".into()));
        let paste = dispatch(&mut tree, waiting, key("v")).clipboard.unwrap();
        assert!(tree.apply_clipboard_paste(paste, "?"));
        assert_eq!(tree.text_edit(id).unwrap().draft(), "a字!?");
    }
}

fn editor(tree: &mut UiTree, value: &str, multiline: bool, width: f32, height: f32) -> NodeId {
    let id = tree.spawn(
        NodeKind::Text(value.into()),
        NodeStyle::default().with(|style| {
            style.focus_mode = fret_core::FocusMode::All;
            style.width = Length::Px(width);
            style.height = Length::Px(height);
        }),
    );
    tree.set_text_input(
        id,
        Some(TextEditConfig::default().with(|config| config.multiline = multiline)),
    );
    assert!(tree.set_focus_in(id, id));
    id
}

fn solve(tree: &mut UiTree, text: &mut TextLayoutCache) {
    tree.layout(LayoutPass::new(ViewportMetrics::new([340.0, 240.0])).with_text(text, 1.0));
}

fn key(tree: &mut UiTree, root: NodeId, key: KeyCode, modifiers: Modifiers) {
    assert!(
        tree.dispatch(
            root,
            InputEvent::KeyDown {
                stroke: KeyStroke::logical(key, modifiers),
                repeat: false,
            },
            Default::default()
        )
        .consumed
    );
}

fn caret(tree: &UiTree, id: NodeId, text: &mut TextLayoutCache) -> Rect {
    let byte = tree.text_edit(id).unwrap().caret_utf16();
    tree.bounds_for_range_utf16(id, Utf16Range::new(byte, byte), text)
        .unwrap()
}

#[test]
fn redraw_editor_paints_and_clicks_the_same_unscaled_ime_caret() {
    use fret_core::{
        PointerButton, PointerId,
        behaviors::{Curve, TransitionSpec},
    };

    let mut tree = UiTree::new();
    let id = editor(&mut tree, "MMMMMMM", false, 40.0, 30.0);
    let mut text = TextLayoutCache::new();
    assert!(text.register_font_bytes(ttf_noto_sans::REGULAR) > 0);
    solve(&mut tree, &mut text);
    tree.set_layout_transition(
        id,
        Some(TransitionSpec {
            duration: 1.0,
            curve: Curve::Linear,
        }),
    );
    tree.node_mut(id)
        .unwrap()
        .edit_style(|style| style.width = Length::Px(120.0))
        .unwrap();
    solve(&mut tree, &mut text);
    assert!(tree.tick_animations(0.5));
    assert!(tree.set_text_selection_utf16(id, [5, 5]));
    let area = tree.ime_query(id, &mut text).unwrap().cursor_area;
    let position = caret(&tree, id, &mut text);
    assert!((45.0..80.0).contains(&position.x), "{position:?}");
    assert_eq!(area.x, position.x);
    let point = [area.x, area.y + area.height * 0.5];
    assert_eq!(
        tree.char_index_for_point_utf16(id, point, &mut text),
        Some(5)
    );
    let mut out = DrawList::new();
    extract_draw_list(&tree, id, &mut text, &mut PaintCache::new(), 1.0, &mut out);
    assert!(out.commands().iter().any(|cmd| {
        matches!(cmd, DrawCmd::SdfQuad { bounds, .. } if (bounds.x - area.x).abs() < 1.0 && bounds.width <= 1.0)
    }));
    let _ = tree.dispatch(
        id,
        InputEvent::PointerDown {
            id: PointerId::Mouse,
            button: PointerButton::Primary,
            point,
        },
        Default::default(),
    );
    let _ = tree.dispatch(
        id,
        InputEvent::PointerUp {
            id: PointerId::Mouse,
            button: PointerButton::Primary,
            point,
        },
        Default::default(),
    );
    assert_eq!(tree.selected_range_utf16(id), Some(Utf16Range::new(5, 5)));
}

#[test]
fn length_limit_counts_scalars_after_selection_replacement_on_all_input_paths() {
    let mut tree = UiTree::new();
    let id = editor(&mut tree, "a", false, 180.0, 30.0);
    tree.set_text_input(
        id,
        Some(TextEditConfig::default().with(|config| config.max_length = Some(3))),
    );
    let commit = |tree: &mut UiTree, value: &str| {
        assert!(
            tree.dispatch(id, InputEvent::TextCommit(value.into()), Default::default())
                .consumed
        );
    };
    let expect = |tree: &UiTree, value| {
        let draft = tree.text_edit(id).unwrap().draft();
        assert_eq!(draft, value);
        assert_eq!(draft.chars().count(), 3);
    };
    commit(&mut tree, "💖e\u{301}");
    expect(&tree, "a💖e");
    assert!(tree.paste_text(id, "Z", ChangeSource::Keyboard));
    expect(&tree, "a💖e");

    assert!(tree.set_text_selection_utf16(id, [1, 4]));
    assert!(tree.paste_text(id, "æ😊🤔", ChangeSource::Keyboard));
    expect(&tree, "aæ😊");

    assert!(tree.set_text_selection_utf16(id, [1, 4]));
    assert!(
        tree.dispatch(
            id,
            InputEvent::ImePreedit {
                text: "\n中😀界".into(),
                selection_utf16: Some(Utf16Range::new(4, 5)),
            },
            Default::default()
        )
        .consumed
    );
    expect(&tree, "a中😀");
    assert_eq!(tree.marked_range_utf16(id), Some(Utf16Range::new(1, 4)));
    assert_eq!(tree.selected_range_utf16(id), Some(Utf16Range::new(4, 4)));
    commit(&mut tree, "\n文💡界");
    expect(&tree, "a文💡");
    assert_eq!(tree.marked_range_utf16(id), None);
    assert!(tree.replace_text_in_range_utf16(
        id,
        id,
        Utf16Range::new(1, 4),
        "日本語",
        ChangeSource::Keyboard
    ));
    expect(&tree, "a日本");
}

#[test]
fn focused_editors_publish_each_ime_purpose_and_secret_takes_precedence() {
    let mut tree = UiTree::new();
    let id = editor(&mut tree, "AB", false, 120.0, 30.0);
    let mut cache = TextLayoutCache::new();
    assert_eq!(cache.register_font_bytes(font_test_data::AHEM), 1);
    solve(&mut tree, &mut cache);
    for purpose in [
        ImePurpose::Normal,
        ImePurpose::Number,
        ImePurpose::Decimal,
        ImePurpose::Email,
        ImePurpose::Url,
        ImePurpose::Phone,
        ImePurpose::Search,
    ] {
        tree.set_text_input(
            id,
            Some(TextEditConfig::default().with(|config| config.ime_purpose = purpose)),
        );
        assert_eq!(tree.ime_query(id, &mut cache).unwrap().purpose, purpose);
    }
    tree.node_mut(id)
        .unwrap()
        .set_semantics(Some(
            SemanticsNode::default().with(|node| node.flags = SemanticsFlags::SECRET),
        ))
        .unwrap();
    assert_eq!(
        tree.ime_query(id, &mut cache).unwrap().purpose,
        ImePurpose::Password
    );
}

#[test]
fn editor_colors_reach_caret_selection_and_placeholder_paint() {
    let mut tree = UiTree::new();
    let id = editor(&mut tree, "", false, 120.0, 30.0);
    let caret = Color::from_srgb8(230, 40, 80, 255);
    let selection = Color::from_srgb8(20, 180, 75, 150);
    let placeholder = Color::from_srgb8(30, 100, 195, 215);
    tree.node_mut(id)
        .unwrap()
        .set_text_style(Some(TextStyle::default().with(|style| {
            style.caret_color = Some(caret);
            style.selection_color = Some(selection);
            style.placeholder_color = Some(placeholder);
        })))
        .unwrap();
    assert!(tree.set_text_placeholder(id, Some("hint".into())));
    let mut cache = TextLayoutCache::new();
    assert_eq!(cache.register_font_bytes(font_test_data::AHEM), 1);
    solve(&mut tree, &mut cache);
    let mut paint = PaintCache::new();
    let mut out = DrawList::new();
    extract_draw_list(&tree, id, &mut cache, &mut paint, 1.0, &mut out);
    assert!(out.commands().iter().any(
        |command| matches!(command, DrawCmd::GlyphRun { color, .. } if *color == placeholder)
    ));
    assert!(
        out.commands()
            .iter()
            .any(|command| matches!(command, DrawCmd::SdfQuad { fill, .. } if *fill == caret))
    );

    assert!(tree.paste_text(id, "text", ChangeSource::Keyboard));
    assert!(tree.set_text_selection_utf16(id, [0, 2]));
    solve(&mut tree, &mut cache);
    extract_draw_list(&tree, id, &mut cache, &mut paint, 1.0, &mut out);
    assert!(
        out.commands()
            .iter()
            .any(|command| matches!(command, DrawCmd::SdfQuad { fill, .. } if *fill == selection))
    );
    assert!(
        !out.commands()
            .iter()
            .any(|command| matches!(command, DrawCmd::SdfQuad { fill, .. } if *fill == caret))
    );
}

#[test]
fn secret_intrinsic_width_preserves_sibling_layout_and_hit_positions() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.flex_direction = FlexDirection::Row;
            style.gap = Length::Px(8.0);
            style.align_items = AlignItems::START;
        }),
    );
    let input = tree
        .spawn_child(
            root,
            NodeKind::Text("".into()),
            NodeStyle::default().with(|style| {
                style.flex_shrink = 0.0;
            }),
        )
        .unwrap();
    let sibling = tree
        .spawn_child(
            root,
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.width = Length::Px(40.0);
                style.height = Length::Px(24.0);
            }),
        )
        .unwrap();
    tree.set_text_input(input, Some(TextEditConfig::default()));
    tree.node_mut(input)
        .unwrap()
        .set_semantics(Some(
            SemanticsNode::default().with(|node| node.flags = SemanticsFlags::SECRET),
        ))
        .unwrap();
    let mut text = TextLayoutCache::new();
    assert_eq!(text.register_font_bytes(ttf_noto_sans::REGULAR), 1);
    let mut without_hint = None;
    for hint in [None, Some("Enter your password".into())] {
        tree.set_text_placeholder(input, hint);
        tree.set_text_authoritative(input, "").unwrap();
        solve(&mut tree, &mut text);
        let input_box = tree.visual_bounds(input).unwrap();
        let sibling_box = tree.visual_bounds(sibling).unwrap();
        let hit = [sibling_box.x + 1.0, sibling_box.y + 1.0];
        assert_eq!(tree.hit_test(root, hit), Some(sibling));
        assert!(input_box.height > 0.0);
        if let Some(width) = without_hint.replace(input_box.width) {
            assert!(
                input_box.width > width,
                "the placeholder supplies an intrinsic width"
            );
        }
        for value in [
            "",
            "x",
            "a long password that fills the editor",
            "a\u{301}\u{327}",
        ] {
            tree.set_text_authoritative(input, value).unwrap();
            solve(&mut tree, &mut text);
            assert_eq!(tree.visual_bounds(input), Some(input_box), "{value:?}");
            assert_eq!(tree.visual_bounds(sibling), Some(sibling_box), "{value:?}");
            assert_eq!(tree.hit_test(root, hit), Some(sibling), "{value:?}");
        }
    }

    tree.node_mut(input).unwrap().set_semantics(None).unwrap();
    tree.set_text_authoritative(input, "").unwrap();
    solve(&mut tree, &mut text);
    let x = tree.visual_bounds(sibling).unwrap().x;
    tree.set_text_authoritative(input, "a long public value that fills the editor")
        .unwrap();
    solve(&mut tree, &mut text);
    assert!(tree.visual_bounds(sibling).unwrap().x > x);
}

#[test]
fn secret_glyphs_and_utf16_geometry_use_the_same_grapheme_map() {
    let mut tree = UiTree::new();
    let field = editor(&mut tree, "Ae\u{301}💖Z", false, 160.0, 50.0);
    let mut text = TextLayoutCache::new();
    assert!(text.register_font_bytes(ttf_noto_sans::REGULAR) > 0);
    let mut draw = DrawList::new();
    solve(&mut tree, &mut text);
    extract_draw_list(
        &tree,
        field,
        &mut text,
        &mut PaintCache::new(),
        1.0,
        &mut draw,
    );
    let unmasked_first = draw.glyphs()[0].key;

    let sample = editor(&mut tree, "●●●●", false, 160.0, 50.0);
    solve(&mut tree, &mut text);
    extract_draw_list(
        &tree,
        sample,
        &mut text,
        &mut PaintCache::new(),
        1.0,
        &mut draw,
    );
    let expected: Vec<_> = draw.glyphs().iter().map(|glyph| glyph.key).collect();
    assert_eq!(expected.len(), 4);
    assert_ne!(expected[0], unmasked_first);
    assert_ne!(expected[0].glyph_id, 0);

    tree.node_mut(field)
        .and_then(|mut node| {
            node.set_semantics(Some(
                SemanticsNode::default().with(|node| node.flags = SemanticsFlags::SECRET),
            ))
        })
        .unwrap();
    assert!(tree.set_focus_in(field, field));
    solve(&mut tree, &mut text);
    extract_draw_list(
        &tree,
        field,
        &mut text,
        &mut PaintCache::new(),
        1.0,
        &mut draw,
    );
    assert!(draw.glyphs().iter().map(|glyph| glyph.key).eq(expected));
    assert_eq!(tree.text_edit(field).unwrap().draft(), "Ae\u{301}💖Z");

    let mut last_x = -1.0;
    for utf16 in [0, 1, 3, 5, 6] {
        assert!(tree.set_text_selection_utf16(field, [utf16; 2]));
        let at = caret(&tree, field, &mut text);
        assert!(at.x > last_x);
        last_x = at.x;
        let point = [at.x, at.y + at.height * 0.5];
        assert_eq!(
            tree.char_index_for_point_utf16(field, point, &mut text),
            Some(utf16)
        );
        assert_eq!(tree.ime_query(field, &mut text).unwrap().cursor_area, at);
    }
    assert!(tree.set_text_selection_utf16(field, [1, 5]));
    assert!(tree.copy_selection(field).is_none());
    extract_draw_list(
        &tree,
        field,
        &mut text,
        &mut PaintCache::new(),
        1.0,
        &mut draw,
    );
    let expected = tree
        .bounds_for_range_utf16(field, Utf16Range::new(1, 5), &mut text)
        .unwrap();
    assert!(draw.commands().iter().any(|cmd| matches!(cmd, DrawCmd::SdfQuad { bounds, fill, .. } if *bounds == expected && fill.a == 0.25)));
}

#[test]
fn long_single_line_input_clips_glyphs_and_reveals_its_caret_at_both_edges() {
    let mut tree = UiTree::new();
    let field = editor(&mut tree, "", false, 100.0, 25.0);
    let mut text = TextLayoutCache::new();
    assert_eq!(text.register_font_bytes(font_test_data::AHEM), 1);
    for _ in 0..80 {
        assert!(
            tree.dispatch(
                field,
                InputEvent::TextCommit("x".into()),
                Default::default()
            )
            .consumed
        );
    }
    solve(&mut tree, &mut text);
    assert_eq!(tree.text_edit(field).unwrap().draft().len(), 80);
    let end = caret(&tree, field, &mut text);
    assert!(end.x > 95.0 && end.x + end.width <= 100.0);
    let mut draw = DrawList::new();
    extract_draw_list(
        &tree,
        field,
        &mut text,
        &mut PaintCache::new(),
        1.0,
        &mut draw,
    );
    assert!(
        matches!(draw.commands().first(), Some(DrawCmd::PushClip(fret_render::ClipShape::Box(clip))) if clip.bounds == tree.bounds(field).unwrap())
    );
    assert!(draw.glyphs()[0].x < -100.0);

    key(&mut tree, field, KeyCode::Home, Modifiers::default());
    assert_eq!(tree.text_edit(field).unwrap().caret(), 0);
    assert_eq!(caret(&tree, field, &mut text).x, 0.0);
    assert!(tree.paste_text(field, "one\r\ntwo\nthree\r", ChangeSource::Keyboard));
    assert!(
        tree.text_edit(field)
            .unwrap()
            .draft()
            .starts_with("onetwothree")
    );
}

#[test]
fn switching_an_overflowing_editor_to_rtl_clamps_stale_rightward_pan() {
    use fret_core::text::{TextDirection, TextStyle};

    let mut tree = UiTree::new();
    let field = editor(&mut tree, "ABCDEFGHIJKL", false, 40.0, 30.0);
    let mut text = TextLayoutCache::new();
    assert_eq!(text.register_font_bytes(font_test_data::AHEM), 1);
    assert!(tree.set_text_selection_utf16(field, [12; 2]));
    solve(&mut tree, &mut text);
    let mut paint = PaintCache::new();
    let mut draw = DrawList::new();
    extract_draw_list(&tree, field, &mut text, &mut paint, 1.0, &mut draw);
    assert!(draw.glyphs()[0].x < -100.0);

    tree.node_mut(field)
        .and_then(|mut node| {
            node.set_text_style(Some(
                TextStyle::default().with(|style| style.direction = TextDirection::Rtl),
            ))
        })
        .unwrap();
    assert!(tree.set_text_selection_utf16(field, [11; 2]));
    solve(&mut tree, &mut text);
    extract_draw_list(&tree, field, &mut text, &mut paint, 1.0, &mut draw);

    assert_eq!(draw.glyphs().last().unwrap().x, 24.0);
    assert_eq!(caret(&tree, field, &mut text).x, 24.0);
}

#[test]
fn visual_arrows_cross_hebrew_and_arabic_in_screen_order() {
    let mut tree = UiTree::new();
    let mut text = TextLayoutCache::new();
    for font in [
        font_test_data::AHEM,
        font_test_data::NOTOSERIFHEBREW_AUTOHINT_METRICS,
    ] {
        assert!(text.register_font_bytes(font) > 0);
    }
    for value in ["ABC אבג", "ABC سلام"] {
        let field = editor(&mut tree, value, false, 200.0, 36.0);
        solve(&mut tree, &mut text);
        let full = value.encode_utf16().count();
        assert!(tree.set_text_selection_utf16(field, [full; 2]));
        let left = caret(&tree, field, &mut text);
        key(
            &mut tree,
            field,
            KeyCode::Arrow(NavDirection::Right),
            Modifiers::default(),
        );
        let right = caret(&tree, field, &mut text);
        assert!(
            right.x > left.x && tree.text_edit(field).unwrap().caret_utf16() < full,
            "{value}"
        );
        key(
            &mut tree,
            field,
            KeyCode::Arrow(NavDirection::Left),
            Modifiers::default(),
        );
        assert_eq!(caret(&tree, field, &mut text), left);
    }
}

#[test]
fn editing_reveals_the_caret_inside_an_outer_scroll_view() {
    use fret_core::layout::{FlexDirection, Overflow};
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Px(100.0);
            style.height = Length::Px(35.0);
            (style.overflow_x, style.overflow_y) = (Overflow::Scroll, Overflow::Scroll);
            style.flex_direction = FlexDirection::Column;
        }),
    );
    let input = editor(
        &mut tree,
        "one\ntwo\nthree\nfour\nfive\nlast",
        true,
        100.0,
        132.0,
    );
    tree.node_mut(input)
        .and_then(|mut node| node.edit_style(|style| style.flex_shrink = 0.0))
        .unwrap();
    tree.append_child(root, input).unwrap();
    assert!(tree.set_focus_in(root, input));
    assert!(tree.set_text_selection_utf16(input, [0; 2]));
    let mut text = TextLayoutCache::new();
    assert_eq!(text.register_font_bytes(font_test_data::AHEM), 1);
    solve(&mut tree, &mut text);
    assert_eq!(tree.scroll_offset(root), [0.0; 2]);
    key(
        &mut tree,
        root,
        KeyCode::End,
        Modifiers {
            ctrl: true,
            ..Default::default()
        },
    );
    solve(&mut tree, &mut text);
    let point = caret(&tree, input, &mut text);
    assert!(point.y >= 0.0 && point.y + point.height <= 35.1);
    assert!(tree.scroll_offset(root)[1] > 45.0);
}

fn bind_shortcut(tree: &mut UiTree, key: KeyCode, modifiers: Modifiers) {
    tree.keymap_mut().bind(KeyBinding {
        when: None,
        args: None,
        chord: KeyChord::single(KeyStroke::logical(key, modifiers)),
        context: None,
        action: ActionId(9),
        layer: 0,
        allow_in_text_input: true,
        repeat: true,
        route: Default::default(),
    });
}

#[test]
fn runtime_primary_selects_all_before_the_global_keymap() {
    let mut tree = UiTree::new();
    let input = editor(&mut tree, "abc", false, 190.0, 40.0);
    let select_all = KeyCode::Character("a".into());
    for platform in [ShortcutPlatform::MacOs, ShortcutPlatform::Control] {
        bind_shortcut(&mut tree, select_all.clone(), platform.primary_modifiers());
    }
    for platform in [ShortcutPlatform::MacOs, ShortcutPlatform::Control] {
        tree.set_shortcut_platform(platform);
        assert!(tree.set_text_selection_utf16(input, [1; 2]));
        key(
            &mut tree,
            input,
            select_all.clone(),
            platform.primary_modifiers(),
        );
        assert_eq!(
            tree.selected_range_utf16(input),
            Some(Utf16Range::new(0, 3))
        );
        assert!(tree.pending_actions().is_empty());
    }
}

#[test]
fn command_backspace_removes_only_the_prefix_of_the_visual_line() {
    let mut tree = UiTree::new();
    tree.set_shortcut_platform(ShortcutPlatform::MacOs);
    let input = editor(&mut tree, "one\ntwo three", true, 190.0, 80.0);
    let mut text = TextLayoutCache::new();
    assert_eq!(text.register_font_bytes(font_test_data::AHEM), 1);
    solve(&mut tree, &mut text);
    let command = tree.shortcut_platform().primary_modifiers();
    bind_shortcut(&mut tree, KeyCode::Backspace, command);
    assert!(tree.set_text_selection_utf16(input, [8; 2]));
    key(&mut tree, input, KeyCode::Backspace, command);
    assert_eq!(tree.text_edit(input).unwrap().draft(), "one\nthree");
    assert!(tree.pending_actions().is_empty());
}

#[test]
fn cocoa_movement_and_deletion_use_the_editor_before_global_shortcuts() {
    let mut tree = UiTree::new();
    tree.set_shortcut_platform(ShortcutPlatform::MacOs);
    let input = editor(&mut tree, "one\ntwo three", true, 190.0, 80.0);
    let option = Modifiers {
        alt: true,
        ..Modifiers::default()
    };
    let command = tree.shortcut_platform().primary_modifiers();
    let ctrl = ShortcutPlatform::Control.primary_modifiers();
    let left = KeyCode::Arrow(NavDirection::Left);
    let right = KeyCode::Arrow(NavDirection::Right);
    bind_shortcut(&mut tree, left.clone(), option);
    bind_shortcut(&mut tree, right.clone(), command);
    for letter in ["a", "b", "d", "e", "f", "h", "k", "n", "p"] {
        bind_shortcut(&mut tree, KeyCode::Character(letter.into()), ctrl);
    }
    let mut text = TextLayoutCache::new();
    assert_eq!(text.register_font_bytes(font_test_data::AHEM), 1);
    solve(&mut tree, &mut text);

    let caret = |tree: &UiTree| tree.text_edit(input).unwrap().caret();
    assert!(tree.set_text_selection_utf16(input, [9; 2]));
    key(&mut tree, input, left, option);
    assert_eq!(caret(&tree), 8);
    key(&mut tree, input, right, command);
    assert_eq!(caret(&tree), 13);

    let cocoa = |tree: &mut UiTree, letter: &str| {
        key(tree, input, KeyCode::Character(letter.into()), ctrl);
    };
    for (letter, offset) in [("a", 4), ("f", 5), ("p", 1), ("n", 5), ("b", 4), ("e", 13)] {
        cocoa(&mut tree, letter);
        assert_eq!(caret(&tree), offset, "Ctrl+{letter}");
    }
    cocoa(&mut tree, "h");
    assert_eq!(tree.text_edit(input).unwrap().draft(), "one\ntwo thre");
    assert!(tree.set_text_selection_utf16(input, [8; 2]));
    cocoa(&mut tree, "d");
    assert_eq!(tree.text_edit(input).unwrap().draft(), "one\ntwo hre");
    cocoa(&mut tree, "k");
    assert_eq!(tree.text_edit(input).unwrap().draft(), "one\ntwo ");
    assert!(tree.pending_actions().is_empty());
}

#[test]
fn multiline_visual_end_preserves_upstream_affinity_at_a_wrap() {
    let mut tree = UiTree::new();
    let field = editor(&mut tree, "aa aa aa", true, 53.0, 100.0);
    let mut text = TextLayoutCache::new();
    assert_eq!(text.register_font_bytes(font_test_data::AHEM), 1);
    solve(&mut tree, &mut text);
    let lines: Vec<_> = text.semantic_lines(&tree, field).collect();
    assert!(lines.len() > 1);
    assert!(tree.set_text_selection_utf16(field, [1; 2]));
    key(&mut tree, field, KeyCode::End, Modifiers::default());
    assert_eq!(tree.text_edit(field).unwrap().caret(), lines[0].0.end);
    let position = caret(&tree, field, &mut text);
    assert!(position.y < lines[1].1.y);
    assert_eq!(
        tree.ime_query(field, &mut text).unwrap().cursor_area,
        position
    );
}

#[test]
fn multiline_navigation_keeps_column_across_empty_lines_and_pages() {
    let mut tree = UiTree::new();
    let field = editor(
        &mut tree,
        "ABCD\n\nWXYZ\n1234\nZYXW\nABCD\nQRST",
        true,
        100.0,
        65.0,
    );
    let mut text = TextLayoutCache::new();
    assert_eq!(text.register_font_bytes(font_test_data::AHEM), 1);
    solve(&mut tree, &mut text);
    assert!(tree.set_text_selection_utf16(field, [3; 2]));
    let x = caret(&tree, field, &mut text).x;
    for expected in [5, 9] {
        key(
            &mut tree,
            field,
            KeyCode::Arrow(NavDirection::Down),
            Modifiers::default(),
        );
        assert_eq!(tree.text_edit(field).unwrap().caret(), expected);
    }
    assert_eq!(caret(&tree, field, &mut text).x, x);
    for expected in [5, 3] {
        key(
            &mut tree,
            field,
            KeyCode::Arrow(NavDirection::Up),
            Modifiers::default(),
        );
        assert_eq!(tree.text_edit(field).unwrap().caret(), expected);
    }
    for _ in 0..2 {
        key(&mut tree, field, KeyCode::PageDown, Modifiers::default());
    }
    let end_page = tree.text_edit(field).unwrap().caret();
    assert!(end_page > 16);
    let visible = caret(&tree, field, &mut text);
    assert_eq!(visible.x, x);
    assert!(visible.y + visible.height <= 65.0);
    key(&mut tree, field, KeyCode::PageUp, Modifiers::default());
    assert!(tree.text_edit(field).unwrap().caret() < end_page);
    let ctrl = Modifiers {
        ctrl: true,
        ..Default::default()
    };
    key(&mut tree, field, KeyCode::Home, ctrl);
    assert_eq!(tree.text_edit(field).unwrap().caret(), 0);
    key(&mut tree, field, KeyCode::End, ctrl);
    assert_eq!(
        tree.text_edit(field).unwrap().caret(),
        tree.text_edit(field).unwrap().draft().len()
    );
}

#[test]
fn multiline_enter_inserts_and_primary_enter_can_submit() {
    let mut tree = UiTree::new();
    let field = editor(&mut tree, "one", true, 100.0, 60.0);
    tree.set_text_input(
        field,
        Some(TextEditConfig::default().with(|config| {
            config.multiline = true;
            config.submit_on_primary_enter = true;
        })),
    );
    tree.set_write_bindings(
        field,
        &[(
            "value".into(),
            WriteBinding {
                path: PathId(1),
                commit: CommitPolicy::Enter,
            },
        )],
    );
    key(&mut tree, field, KeyCode::Enter, Modifiers::default());
    assert!(tree.paste_text(field, "two", ChangeSource::Keyboard));
    assert_eq!(tree.text_edit(field).unwrap().draft(), "one\ntwo");
    assert!(tree.pending_actions().is_empty());
    key(&mut tree, field, KeyCode::Enter, Modifiers::PRIMARY);
    assert!(
        matches!(tree.pending_actions(), [UiAction::SetPath { mode: fret_core::EditMode::Absolute(value), phase: EditPhase::Commit, .. }] if value.as_str() == Some("one\ntwo"))
    );
}

#[test]
fn semantic_runs_require_projected_ancestors() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let field = tree
        .spawn_child(root, NodeKind::Text("Text".into()), NodeStyle::default())
        .unwrap();
    let mut text = TextLayoutCache::new();
    assert_eq!(text.register_font_bytes(font_test_data::AHEM), 1);
    solve(&mut tree, &mut text);
    for flag in [SemanticsFlags::HIDDEN, SemanticsFlags::DEBUG_OVERLAY] {
        assert_eq!(text.semantic_runs(&tree, field).unwrap()[0].bytes, 0..4);
        tree.node_mut(root)
            .and_then(|mut node| {
                node.set_semantics(Some(
                    SemanticsNode::default().with(|node| node.flags = flag),
                ))
            })
            .unwrap();
        assert!(text.semantic_runs(&tree, field).is_none(), "{flag:?}");
        tree.node_mut(root)
            .and_then(|mut node| node.set_semantics(None))
            .unwrap();
    }
}

#[test]
fn inactive_text_sessions_share_unscrolled_paint_and_semantic_geometry() {
    let mut tree = UiTree::new();
    let input = editor(&mut tree, "abcdefghij", false, 40.0, 30.0);
    let other = editor(&mut tree, "next", false, 40.0, 30.0);
    assert_eq!(tree.focused(), Some(other));
    tree.set_text_editing(input, true);
    assert!(tree.set_text_selection_utf16(input, [10; 2]));
    let mut text = TextLayoutCache::new();
    assert_eq!(text.register_font_bytes(font_test_data::AHEM), 1);
    solve(&mut tree, &mut text);
    let mut list = DrawList::new();
    extract_draw_list(
        &tree,
        input,
        &mut text,
        &mut PaintCache::new(),
        1.0,
        &mut list,
    );
    assert_eq!(list.glyphs()[0].x, 0.0);
    assert!(caret(&tree, input, &mut text).x > 100.0);
    assert!(tree.set_focus_in(input, input));
    extract_draw_list(
        &tree,
        input,
        &mut text,
        &mut PaintCache::new(),
        1.0,
        &mut list,
    );
    assert!(list.glyphs()[0].x < -100.0);
    assert!(caret(&tree, input, &mut text).x <= 40.0);
}

#[test]
fn escaped_text_input_does_not_reopen_or_claim_clipboard_before_keymap() {
    use fret_core::{ActionId, KeyBinding, KeyChord, UiAction};

    let mut tree = UiTree::new();
    let input = editor(&mut tree, "hi", false, 180.0, 30.0);
    tree.set_shortcut_platform(ShortcutPlatform::Control);
    let _ = key(&mut tree, input, KeyCode::Escape, Modifiers::default());
    assert_eq!(tree.focused(), Some(input));
    assert!(!tree.is_text_editing(input));

    for (index, letter) in ["c", "x", "v"].into_iter().enumerate() {
        let action = ActionId(index as u32 + 10);
        let stroke = KeyStroke::logical(
            KeyCode::Character(letter.into()),
            ShortcutPlatform::Control.primary_modifiers(),
        );
        tree.keymap_mut().bind(KeyBinding {
            when: None,
            args: None,
            chord: KeyChord::single(stroke.clone()),
            context: None,
            action,
            layer: 0,
            allow_in_text_input: false,
            repeat: false,
            route: Default::default(),
        });
        let response = tree.dispatch(
            input,
            InputEvent::KeyDown {
                stroke,
                repeat: false,
            },
            Default::default(),
        );
        assert!(
            response.clipboard.is_none(),
            "inactive editor requested clipboard on Primary+{letter}"
        );
        assert!(
            !tree.is_text_editing(input),
            "Primary+{letter} reopened an escaped editor"
        );
        assert!(
            matches!(
                tree.drain_actions().next(),
                Some(UiAction::Trigger { action: actual, .. }) if actual == action
            ),
            "Primary+{letter} should reach the keymap"
        );
    }

    // Plain typing still resumes editing after Escape.
    let _ = tree.dispatch(
        input,
        InputEvent::TextCommit("!".into()),
        Default::default(),
    );
    assert!(tree.is_text_editing(input));
}
