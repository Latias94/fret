use std::sync::Arc;

use fret_core::{
    ActionId, ChangeSource, CommitPolicy, CursorIcon, EventKind, InputEvent, Modifiers, NodeId,
    NodeKind, NodeStyle, PathId, PointerButton, PointerId, PseudoState, UiAction, UiTree,
    Utf16Range, WakeDemand, WriteBinding,
    input::PointerPhase,
    layout::{LayoutPass, Length, Overflow, ViewportMetrics},
    paint::{PaintCache, extract_draw_list},
    text::{RichText, TextEditConfig, TextLayoutCache},
};
use fret_render::{DrawCmd, DrawList, Rect};

fn view(tree: &mut UiTree) -> TextLayoutCache {
    let mut text = TextLayoutCache::new();
    assert_eq!(text.register_font_bytes(font_test_data::AHEM), 1);
    tree.layout(LayoutPass::new(ViewportMetrics::new([340.0, 200.0])).with_text(&mut text, 1.0));
    text
}

fn at(tree: &UiTree, id: NodeId, utf16: usize, text: &mut TextLayoutCache) -> [f32; 2] {
    let rect = tree
        .bounds_for_range_utf16(id, Utf16Range::new(utf16, utf16), text)
        .unwrap();
    [rect.x + 1.0, rect.y + 0.5 * rect.height]
}

fn click(tree: &mut UiTree, surface: NodeId, point: [f32; 2]) {
    for phase in [
        PointerPhase::Down(PointerButton::Primary),
        PointerPhase::Up(PointerButton::Primary),
    ] {
        let _ = tree.dispatch(
            surface,
            phase.at(PointerId::Mouse, point),
            Default::default(),
        );
    }
}

#[test]
fn local_pointer_focus_places_the_caret_under_a_keep_prior_ancestor() {
    use fret_core::FocusOnPointer;

    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let editor = field(&mut tree, "ABCD");
    tree.append_child(root, editor).unwrap();
    let mut text = view(&mut tree);
    tree.set_focus_on_pointer(root, FocusOnPointer::KeepPrior);
    assert!(tree.set_focus_in(root, editor));
    assert!(tree.set_text_selection_utf16(editor, [0; 2]));
    text.refresh_editor(&mut tree, root, editor).unwrap();
    let point = at(&tree, editor, 2, &mut text);
    click(&mut tree, root, point);
    assert_eq!(
        tree.selected_range_utf16(editor),
        Some(Utf16Range::new(0, 0))
    );

    tree.set_focus_on_pointer(editor, FocusOnPointer::Local);
    assert_eq!(tree.focus_on_pointer(editor), FocusOnPointer::Local);
    let _ = tree.tick_caret(1.0);
    click(&mut tree, root, point);
    assert_eq!(tree.focused(), Some(editor));
    assert_eq!(
        tree.selected_range_utf16(editor),
        Some(Utf16Range::new(2, 2))
    );
}

fn field(tree: &mut UiTree, value: &str) -> NodeId {
    let id = tree.spawn(
        NodeKind::Text(value.into()),
        NodeStyle::default().with(|style| {
            style.width = Length::Px(270.0);
            style.height = Length::Px(90.0);
            style.focus_mode = fret_core::FocusMode::All;
        }),
    );
    tree.set_text_input(
        id,
        Some(TextEditConfig::default().with(|config| config.multiline = true)),
    );
    assert!(tree.set_focus_in(id, id));
    id
}

#[test]
fn pointer_selection_uses_the_current_origin_after_an_ancestor_moves() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let text = tree
        .spawn_child(
            root,
            NodeKind::Text("ABCD".into()),
            NodeStyle::default().with(|style| style.focus_mode = fret_core::FocusMode::All),
        )
        .unwrap();
    tree.set_text_selectable(text, true);
    tree.node_mut(root)
        .and_then(|mut node| node.set_bounds(Rect::new(0.0, 0.0, 120.0, 60.0)))
        .unwrap();
    tree.node_mut(text)
        .and_then(|mut node| node.set_bounds(Rect::new(10.0, 5.0, 90.0, 30.0)))
        .unwrap();
    let local = tree.local_bounds(text).unwrap();
    let mut cache = TextLayoutCache::new();
    assert_eq!(cache.register_font_bytes(font_test_data::AHEM), 1);
    cache.refresh_editor(&mut tree, root, text).unwrap();
    assert_eq!(tree.focused(), None);

    tree.node_mut(root)
        .and_then(|mut node| node.set_bounds(Rect::new(160.0, 10.0, 120.0, 60.0)))
        .unwrap();
    assert_eq!(tree.local_bounds(text), Some(local));
    click(&mut tree, root, [203.0, 24.0]);
    assert_eq!(tree.focused(), Some(text));
    assert_eq!(tree.selected_range_utf16(text), Some(Utf16Range::new(2, 2)));
}

#[test]
fn read_only_text_can_drag_copy_and_autoscroll_until_release() {
    for (multiline, outside) in [(false, [84.0, 9.0]), (true, [8.0, 54.0])] {
        let mut tree = UiTree::new();
        let root = tree.spawn(NodeKind::Box, NodeStyle::default());
        let draft = if multiline { "a b\n" } else { "1234567890" }.repeat(20);
        let id = tree
            .spawn_child(
                root,
                NodeKind::Text(draft.clone().into()),
                NodeStyle::default().with(|style| {
                    style.width = Length::Px(48.0);
                    style.height = Length::Px(26.0);
                    style.focus_mode = fret_core::FocusMode::All;
                }),
            )
            .unwrap();
        tree.set_text_input(
            id,
            Some(TextEditConfig::default().with(|config| config.multiline = multiline)),
        );
        tree.set_pseudo_state(root, PseudoState::READ_ONLY, true);
        let _text = view(&mut tree);

        let mouse = PointerId::Mouse;
        let dispatch = |tree: &mut UiTree, phase: PointerPhase, point| {
            tree.dispatch(root, phase.at(mouse, point), Default::default())
        };
        let start = [2.0, 9.0];
        let _ = dispatch(&mut tree, PointerPhase::Move([0.0; 2]), start);
        assert_eq!(tree.focused(), None);
        assert_eq!(tree.cursor_icon(mouse), CursorIcon::Text);
        assert!(dispatch(&mut tree, PointerPhase::Down(PointerButton::Primary), start).consumed);
        assert_eq!(tree.focused(), Some(id));
        assert!(!tree.is_text_editing(id));
        assert!(dispatch(&mut tree, PointerPhase::Move([32.0; 2]), outside).consumed);
        let first = tree.copy_selection(root).unwrap().len();
        assert!(tree.has_active_animations());
        assert!(tree.tick_animations(0.1));
        let scrolled = tree.copy_selection(root).unwrap().len();
        assert!(scrolled > first, "{multiline}: {first} -> {scrolled}");
        assert!(dispatch(&mut tree, PointerPhase::Up(PointerButton::Primary), outside).consumed);
        assert!(!tree.has_active_animations());
        assert!(!tree.tick_animations(0.1));
        assert_eq!(tree.copy_selection(root), Some(&draft[..scrolled]));
        assert!(!tree.paste_text(root, "x", ChangeSource::Keyboard));
        assert_eq!(tree.text_edit(id).unwrap().draft(), draft);
        assert!(tree.pending_actions().is_empty());
    }
}

#[test]
fn drag_selection_scrolls_the_outer_viewport_past_its_edge_band() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Px(100.0);
            style.height = Length::Px(70.0);
            style.overflow_y = Overflow::Scroll;
        }),
    );
    let editor = tree
        .spawn_child(
            root,
            NodeKind::Text("line\n".repeat(16).into()),
            NodeStyle::default().with(|style| {
                style.height = Length::Px(320.0);
                style.flex_shrink = 0.0;
                style.focus_mode = fret_core::FocusMode::All;
            }),
        )
        .unwrap();
    tree.set_text_selectable(editor, true);
    let _text = view(&mut tree);
    let button = PointerButton::Primary;
    let send = |tree: &mut UiTree, phase: PointerPhase, point| {
        tree.dispatch(root, phase.at(PointerId::Mouse, point), Default::default())
    };
    assert!(send(&mut tree, PointerPhase::Down(button), [4.0, 9.0]).consumed);
    assert!(send(&mut tree, PointerPhase::Move([0.0, 111.0]), [4.0, 120.0]).consumed);
    assert!(tree.has_active_animations());
    assert!(tree.tick_animations(0.05));
    let first = tree.scroll_offset(root)[1];
    assert!(first > 0.0);
    assert!(tree.tick_animations(0.05));
    assert!(tree.scroll_offset(root)[1] > first);
    assert!(send(&mut tree, PointerPhase::Up(button), [4.0, 120.0]).consumed);
    assert!(!tree.has_active_animations());
}

#[test]
fn double_and_triple_click_select_a_word_and_hard_line_and_shift_extends() {
    let mut tree = UiTree::new();
    let id = field(&mut tree, "alpha beta z\nsecond line");
    tree.set_event_actions(id, &[(EventKind::DoubleClick, ActionId(7))]);
    let mut text = view(&mut tree);
    let point = at(&tree, id, 7, &mut text);
    click(&mut tree, id, point);
    assert_eq!(tree.selected_range_utf16(id), Some(Utf16Range::new(7, 7)));
    assert!(tree.pending_actions().is_empty());
    let _ = tree.tick_caret(0.2);
    click(&mut tree, id, point);
    assert_eq!(tree.copy_selection(id), Some("beta"));
    assert!(matches!(
        tree.drain_actions().collect::<Vec<_>>().as_slice(),
        [UiAction::Trigger {
            action: ActionId(7),
            ..
        }]
    ));
    let _ = tree.tick_caret(0.2);
    click(&mut tree, id, point);
    assert_eq!(tree.copy_selection(id), Some("alpha beta z"));
    assert!(tree.pending_actions().is_empty());

    tree.set_input_modifiers(Modifiers {
        shift: true,
        ..Default::default()
    });
    let end = at(&tree, id, 19, &mut text);
    click(&mut tree, id, end);
    assert_eq!(tree.selected_range_utf16(id), Some(Utf16Range::new(0, 19)));
}

#[test]
fn double_click_requires_a_completed_click_within_time_distance_and_target() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let row = tree
        .spawn_child(root, NodeKind::Box, NodeStyle::default())
        .unwrap();
    let other = tree
        .spawn_child(root, NodeKind::Box, NodeStyle::default())
        .unwrap();
    tree.node_mut(row)
        .and_then(|mut node| node.set_bounds(Rect::new(0.0, 0.0, 90.0, 20.0)))
        .unwrap();
    tree.node_mut(other)
        .and_then(|mut node| node.set_bounds(Rect::new(0.0, 20.0, 90.0, 20.0)))
        .unwrap();
    tree.set_event_actions(row, &[(EventKind::DoubleClick, ActionId(22))]);
    click(&mut tree, root, [2.0, 10.0]);
    let _ = tree.tick_caret(0.6);
    click(&mut tree, root, [2.0, 10.0]);
    click(&mut tree, root, [14.0, 10.0]);
    click(&mut tree, root, [14.0, 30.0]);
    click(&mut tree, root, [14.0, 10.0]);
    let down = PointerPhase::Down(PointerButton::Primary);
    let _ = tree.dispatch(
        root,
        down.at(PointerId::Mouse, [14.0, 10.0]),
        Default::default(),
    );
    let _ = tree.dispatch(
        root,
        InputEvent::PointerCancel {
            id: PointerId::Mouse,
        },
        Default::default(),
    );
    assert!(tree.pending_actions().is_empty());
    click(&mut tree, root, [14.0, 10.0]);
    click(&mut tree, root, [15.0, 10.0]);
    assert!(
        matches!(tree.pending_actions(), [UiAction::Trigger { source, action: ActionId(22), .. }] if *source == row)
    );
}

#[test]
fn rich_prose_can_drag_and_copy_selection_without_entering_an_edit_session() {
    let mut tree = UiTree::new();
    let source = Arc::new(RichText {
        text: "rich prose".into(),
        ..Default::default()
    });
    let root = tree.spawn(
        NodeKind::RichText(source.clone()),
        NodeStyle::default().with(|style| style.focus_mode = fret_core::FocusMode::Click),
    );
    tree.set_text_selectable(root, true);
    let mut text = view(&mut tree);
    let start = at(&tree, root, 0, &mut text);
    let end = at(&tree, root, 4, &mut text);
    for (phase, point) in [
        (PointerPhase::Down(PointerButton::Primary), start),
        (PointerPhase::Move([end[0] - start[0], 0.0]), end),
        (PointerPhase::Up(PointerButton::Primary), end),
    ] {
        let _ = tree.dispatch(root, phase.at(PointerId::Mouse, point), Default::default());
    }
    assert_eq!(tree.focused(), Some(root));
    assert_eq!(tree.copy_selection(root), Some("rich"));
    assert!(!tree.paste_text(root, "replacement", ChangeSource::Keyboard));
    assert!(tree.cut_selection(root, ChangeSource::Keyboard).is_none());
    assert!(
        !tree
            .dispatch(root, InputEvent::TextCommit("z".into()), Default::default())
            .consumed
    );
    tree.set_text_editing(root, true);
    assert!(!tree.is_text_editing(root));
    assert_eq!(tree.kind(root), Some(&NodeKind::RichText(source)));
}

fn has_mark(tree: &UiTree, root: NodeId, text: &mut TextLayoutCache, alpha: f32) -> bool {
    let mut list = DrawList::new();
    extract_draw_list(tree, root, text, &mut PaintCache::new(), 1.0, &mut list);
    list.commands()
        .iter()
        .any(|cmd| matches!(cmd, DrawCmd::SdfQuad { fill, .. } if fill.a == alpha))
}

#[test]
fn focus_selection_applies_on_first_click_and_can_remain_painted_after_blur() {
    let defaults = TextEditConfig::default();
    assert!(!defaults.select_all_on_focus);
    assert!(defaults.deselect_on_focus_loss);
    assert_eq!(defaults.max_length, None);
    assert!(!defaults.middle_mouse_paste);
    assert_eq!(defaults.caret_blink_interval_ms, Some(530));
    for deselect in [true, false] {
        let mut tree = UiTree::new();
        let id = field(&mut tree, "ABC");
        tree.set_focus(None);
        tree.set_text_input(
            id,
            Some(defaults.with(|config| {
                config.select_all_on_focus = true;
                config.deselect_on_focus_loss = deselect;
            })),
        );
        let mut cache = view(&mut tree);
        let point = at(&tree, id, 1, &mut cache);
        click(&mut tree, id, point);
        assert_eq!(tree.copy_selection(id), Some("ABC"));
        assert!(has_mark(&tree, id, &mut cache, 0.25));
        tree.set_focus(None);
        assert_eq!(
            tree.selected_range_utf16(id),
            Some(Utf16Range::new(if deselect { 3 } else { 0 }, 3))
        );
        assert_eq!(has_mark(&tree, id, &mut cache, 0.12), !deselect);
        assert!(!has_mark(&tree, id, &mut cache, 1.0));
        assert!(tree.caret_redraw_after(id).is_none());
    }
}

#[test]
fn custom_caret_intervals_respect_solid_none_and_zero() {
    for interval in [None, Some(0), Some(125)] {
        let mut tree = UiTree::new();
        let id = field(&mut tree, "ABC");
        tree.set_text_input(
            id,
            Some(
                TextEditConfig::default().with(|config| config.caret_blink_interval_ms = interval),
            ),
        );
        let mut cache = view(&mut tree);
        assert!(has_mark(&tree, id, &mut cache, 1.0));
        let blinks = interval == Some(125);
        assert_eq!(tree.caret_redraw_after(id), blinks.then_some(0.125));
        let now = 1_000_000_000;
        let expected = if blinks {
            WakeDemand::OneShotDeadline {
                deadline_ns: now + 125_000_000,
            }
        } else {
            WakeDemand::Parked
        };
        assert_eq!(tree.surface_wake_demand(id, now).demand, expected);
        assert_eq!(tree.tick_caret(0.125), blinks);
        assert_eq!(has_mark(&tree, id, &mut cache, 1.0), !blinks);
    }
}

#[test]
fn middle_button_paste_requires_opt_in_and_the_same_editor() {
    let mut tree = UiTree::new();
    let id = field(&mut tree, "AB");
    let mut cache = view(&mut tree);
    let point = at(&tree, id, 1, &mut cache);
    let pointer = |tree: &mut UiTree, phase: PointerPhase| {
        tree.dispatch(id, phase.at(PointerId::Mouse, point), Default::default())
    };
    let down = PointerPhase::Down(PointerButton::Middle);
    let up = PointerPhase::Up(PointerButton::Middle);
    assert_eq!(pointer(&mut tree, down).primary_paste, None);
    let _ = pointer(&mut tree, up);
    tree.set_text_input(
        id,
        Some(TextEditConfig::default().with(|config| {
            config.middle_mouse_paste = true;
            config.max_length = Some(3);
        })),
    );
    cache.refresh_editor(&mut tree, id, id).unwrap();
    let request = pointer(&mut tree, down);
    assert!(request.consumed);
    assert_eq!(request.primary_paste, Some(id));
    assert_eq!(tree.selected_range_utf16(id), Some(Utf16Range::new(1, 1)));
    assert!(tree.paste_primary_selection(id, id, "😀X"));
    assert_eq!(tree.text_edit(id).unwrap().draft(), "A😀B");
    let _ = pointer(&mut tree, up);
    tree.set_focus(None);
    assert!(!tree.paste_primary_selection(id, id, "stale"));
}

#[test]
fn os_blur_keeps_the_session_and_paints_an_inactive_selection() {
    let mut tree = UiTree::new();
    let root = field(&mut tree, "before");
    tree.set_write_bindings(
        root,
        &[(
            "value".into(),
            WriteBinding {
                path: PathId(3),
                commit: CommitPolicy::Blur,
            },
        )],
    );
    assert!(tree.paste_text(root, " draft", ChangeSource::Keyboard));
    assert!(tree.set_text_selection_utf16(root, [7, 12]));
    let mut text = view(&mut tree);
    assert!(has_mark(&tree, root, &mut text, 0.25));
    let _ = tree.dispatch(root, InputEvent::WindowFocus(false), Default::default());
    assert!(!tree.window_has_focus(root));
    assert!(tree.is_text_editing(root));
    assert_eq!(tree.focused(), Some(root));
    assert_eq!(tree.copy_selection(root), Some("draft"));
    assert!(tree.ime_query(root, &mut text).is_none());
    assert!(tree.pending_actions().is_empty());
    assert!(has_mark(&tree, root, &mut text, 0.12));
    assert!(!has_mark(&tree, root, &mut text, 0.25));
    let _ = tree.dispatch(root, InputEvent::WindowFocus(true), Default::default());
    assert!(tree.window_has_focus(root));
    assert_eq!(tree.copy_selection(root), Some("draft"));
    assert!(has_mark(&tree, root, &mut text, 0.25));
    assert!(tree.ime_query(root, &mut text).is_some());
}

#[test]
fn virtual_caret_clock_blinks_resets_on_edits_and_respects_reduced_motion() {
    let mut tree = UiTree::new();
    let root = field(&mut tree, "a");
    let mut text = view(&mut tree);
    assert!(has_mark(&tree, root, &mut text, 1.0));
    assert!(tree.caret_redraw_after(root).is_some());
    assert!(!tree.tick_caret(0.3));
    assert!(tree.tick_caret(0.25));
    assert!(!has_mark(&tree, root, &mut text, 1.0));
    assert!(
        tree.dispatch(root, InputEvent::TextCommit("b".into()), Default::default())
            .consumed
    );
    assert!(has_mark(&tree, root, &mut text, 1.0));
    assert!(tree.tick_caret(0.55));
    tree.set_reduced_motion(true);
    assert!(tree.caret_redraw_after(root).is_none());
    assert!(!tree.tick_caret(80.0));
    assert!(has_mark(&tree, root, &mut text, 1.0));
    let _ = tree.dispatch(root, InputEvent::WindowFocus(false), Default::default());
    assert!(!has_mark(&tree, root, &mut text, 1.0));
}

#[test]
fn disabled_background_and_non_primary_presses_break_double_click_sequences() {
    use fret_core::PointerFilter;
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|s| s.pointer_filter = PointerFilter::IgnoreSelf),
    );
    let row = tree
        .spawn_child(root, NodeKind::Box, NodeStyle::default())
        .unwrap();
    let disabled = tree
        .spawn_child(root, NodeKind::Box, NodeStyle::default())
        .unwrap();
    tree.set_pseudo_state(disabled, PseudoState::DISABLED, true);
    tree.node_mut(row)
        .and_then(|mut node| node.set_bounds(Rect::new(0.0, 0.0, 20.0, 20.0)))
        .unwrap();
    tree.node_mut(disabled)
        .and_then(|mut node| node.set_bounds(Rect::new(21.0, 0.0, 20.0, 20.0)))
        .unwrap();
    tree.set_event_actions(row, &[(EventKind::DoubleClick, ActionId(6))]);
    for (button, point, shift) in [
        (PointerButton::Primary, [22.0, 5.0], false),
        (PointerButton::Primary, [20.5, 5.0], false),
        (PointerButton::Secondary, [19.0, 5.0], false),
        (PointerButton::Middle, [19.0, 5.0], false),
        (PointerButton::Primary, [19.0, 5.0], true),
    ] {
        let _ = tree.tick_caret(1.0);
        click(&mut tree, root, [19.0, 5.0]);
        tree.set_input_modifiers(Modifiers {
            shift,
            ..Default::default()
        });
        for phase in [PointerPhase::Down(button), PointerPhase::Up(button)] {
            let _ = tree.dispatch(root, phase.at(PointerId::Mouse, point), Default::default());
        }
        tree.set_input_modifiers(Modifiers::default());
        click(&mut tree, root, [19.0, 5.0]);
        assert!(
            tree.drain_actions().collect::<Vec<_>>().is_empty(),
            "{button:?}, {point:?}, {shift}"
        );
    }
    click(&mut tree, root, [19.0, 5.0]);
    assert!(matches!(
        tree.pending_actions(),
        [UiAction::Trigger {
            action: ActionId(6),
            ..
        }]
    ));
}

#[test]
fn selectable_text_clicks_before_paint_and_leaves_global_navigation_available() {
    use fret_core::{
        ActiveInputDevice, KeyCode, KeyStroke, NavDirection, SeatId,
        input::{KeyBinding, KeyChord},
        layout::{FlexDirection, Overflow},
    };
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|s| {
            s.width = Length::Px(160.0);
            s.height = Length::Px(50.0);
            s.overflow_y = Overflow::Scroll;
            s.flex_direction = FlexDirection::Column;
        }),
    );
    let id = tree
        .spawn_child(
            root,
            NodeKind::Text("Read this".into()),
            NodeStyle::default().with(|s| {
                s.focus_mode = fret_core::FocusMode::Click;
                s.height = Length::Px(25.0);
                s.flex_shrink = 0.0;
            }),
        )
        .unwrap();
    let next = tree
        .spawn_child(
            root,
            NodeKind::Box,
            NodeStyle::default().with(|s| {
                s.height = Length::Px(120.0);
                s.flex_shrink = 0.0;
                s.focus_mode = fret_core::FocusMode::All;
            }),
        )
        .unwrap();
    tree.set_click_action(root, Some(ActionId(7)));
    let command = KeyStroke::logical(KeyCode::Character("k".into()), Modifiers::default());
    tree.keymap_mut().bind(KeyBinding {
        when: None,
        args: None,
        chord: KeyChord::single(command.clone()),
        context: None,
        action: ActionId(9),
        layer: 0,
        allow_in_text_input: false,
        repeat: false,
        route: Default::default(),
    });
    let mut text = view(&mut tree);
    tree.clear_dirty();
    tree.set_text_selectable(id, true);
    tree.layout(LayoutPass::new(ViewportMetrics::new([340.0, 200.0])).with_text(&mut text, 1.0));
    tree.set_input_modifiers(Modifiers {
        shift: true,
        ..Default::default()
    });
    click(&mut tree, root, [16.0, 9.0]);
    assert_eq!(tree.focused(), Some(id));
    assert_eq!(tree.selected_range_utf16(id), Some(Utf16Range::new(1, 1)));
    assert!(
        tree.pending_actions().is_empty(),
        "selection owns the pointer activation"
    );
    assert!(
        tree.dispatch(
            root,
            InputEvent::KeyDown {
                stroke: command,
                repeat: false
            },
            Default::default()
        )
        .consumed
    );
    assert!(matches!(
        tree.drain_actions().collect::<Vec<_>>().as_slice(),
        [UiAction::Trigger {
            action: ActionId(9),
            ..
        }]
    ));
    assert!(
        tree.dispatch(
            root,
            InputEvent::KeyDown {
                stroke: KeyStroke::logical(KeyCode::PageDown, Modifiers::default()),
                repeat: false
            },
            Default::default()
        )
        .consumed
    );
    assert!(tree.scroll_offset(root)[1] > 0.0);
    assert!(tree.set_scroll_offset(root, [0.0; 2]));
    assert!(tree.set_text_selection_utf16(id, [0, 4]));
    assert!(
        tree.dispatch(
            root,
            InputEvent::Navigate {
                direction: NavDirection::Down,
                device: ActiveInputDevice::Gamepad,
                seat: SeatId::PRIMARY
            },
            Default::default()
        )
        .consumed
    );
    assert_eq!(tree.focused(), Some(next));
    let selection = tree.selected_range_utf16(id).unwrap();
    assert_eq!(selection.start, selection.end);
}

#[test]
fn shift_home_and_end_extend_text_before_scrolling_the_ancestor() {
    use fret_core::{KeyCode, KeyStroke, layout::Overflow};

    for editing in [false, true] {
        let mut tree = UiTree::new();
        let root = tree.spawn(
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.width = Length::Px(160.0);
                style.height = Length::Px(40.0);
                style.overflow_x = Overflow::Scroll;
            }),
        );
        let prose = tree
            .spawn_child(
                root,
                NodeKind::Text("Read this".into()),
                NodeStyle::default().with(|style| {
                    style.width = Length::Px(260.0);
                    style.flex_shrink = 0.0;
                    style.focus_mode = if editing {
                        fret_core::FocusMode::All
                    } else {
                        fret_core::FocusMode::Click
                    };
                }),
            )
            .unwrap();
        if editing {
            tree.set_text_input(prose, Some(TextEditConfig::default()));
        } else {
            tree.set_text_selectable(prose, true);
        }
        let _text = view(&mut tree);
        assert!(tree.set_focus_in(root, prose));
        assert_eq!(tree.is_text_editing(prose), editing);
        assert!(tree.set_scroll_offset(root, [32.0, 0.0]));
        let press = |tree: &mut UiTree, key, shift| {
            assert!(
                tree.dispatch(
                    root,
                    InputEvent::KeyDown {
                        stroke: KeyStroke::logical(
                            key,
                            Modifiers {
                                shift,
                                ..Default::default()
                            },
                        ),
                        repeat: false,
                    },
                    Default::default()
                )
                .consumed
            );
        };
        for (key, selection) in [(KeyCode::Home, "Read"), (KeyCode::End, " this")] {
            assert!(tree.set_text_selection_utf16(prose, [4; 2]));
            press(&mut tree, key, true);
            assert_eq!(tree.copy_selection(root), Some(selection));
            assert_eq!(tree.scroll_offset(root), [32.0, 0.0]);
        }
        if !editing {
            press(&mut tree, KeyCode::Home, false);
            assert_eq!(tree.scroll_offset(root), [0.0; 2]);
            assert_eq!(tree.copy_selection(root), Some(" this"));
        }
    }
}

#[test]
fn caret_blink_requires_a_readable_focused_target() {
    use fret_core::{NodeKind, NodeStyle, PseudoState};
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let input = field(&mut tree, "abc");
    tree.append_child(root, input).unwrap();
    assert!(tree.set_focus_in(root, input));
    assert!(tree.caret_redraw_after(root).is_some());
    tree.set_pseudo_state(root, PseudoState::DISABLED, true);
    assert_eq!(tree.caret_redraw_after(root), None);
    assert!(!tree.tick_caret(0.55));
}

#[test]
fn visual_arrow_skips_an_internal_caret_in_a_styled_grapheme() {
    use fret_core::{KeyCode, KeyStroke, NavDirection, text::TextSpan};
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::RichText(Arc::new(RichText {
            text: "e\u{301}Z".into(),
            spans: vec![TextSpan {
                range: 1..3,
                size: Some(30.0),
                color: None,
                weight: None,
                underline: false,
                ..Default::default()
            }],
            ..Default::default()
        })),
        NodeStyle::default().with(|style| style.focus_mode = fret_core::FocusMode::Click),
    );
    tree.set_text_selectable(root, true);
    assert!(tree.set_focus_in(root, root));
    assert!(tree.set_text_selection_utf16(root, [0; 2]));
    let _text = view(&mut tree);
    let move_right = InputEvent::KeyDown {
        stroke: KeyStroke::logical(
            KeyCode::Arrow(NavDirection::Right),
            Modifiers {
                shift: true,
                ..Default::default()
            },
        ),
        repeat: false,
    };
    assert!(tree.dispatch(root, move_right, Default::default()).consumed);
    assert_eq!(tree.copy_selection(root), Some("e\u{301}"));
}

#[test]
fn readonly_shift_click_preserves_keyboard_selection_anchor() {
    use fret_core::{KeyCode, KeyStroke, NavDirection, PseudoState};

    let mut tree = UiTree::new();
    let input = field(&mut tree, "hello world");
    tree.set_pseudo_state(input, PseudoState::READ_ONLY, true);
    let _text = view(&mut tree);
    assert!(tree.set_focus_in(input, input));
    assert!(!tree.is_text_editing(input));

    // Establish keyboard selection from byte 0 via Home + Shift+Right.
    let home = InputEvent::KeyDown {
        stroke: KeyStroke::logical(KeyCode::Home, Modifiers::default()),
        repeat: false,
    };
    assert!(tree.dispatch(input, home, Default::default()).consumed);
    let shift_right = InputEvent::KeyDown {
        stroke: KeyStroke::logical(
            KeyCode::Arrow(NavDirection::Right),
            Modifiers {
                shift: true,
                ..Default::default()
            },
        ),
        repeat: false,
    };
    assert!(
        tree.dispatch(input, shift_right, Default::default())
            .consumed
    );
    assert_eq!(tree.copy_selection(input), Some("h"));

    // Shift+Click near the end of the text must extend from the keyboard anchor (0), not collapse!
    let _ = tree.dispatch(
        input,
        InputEvent::KeyDown {
            stroke: KeyStroke::logical(
                KeyCode::Modifier,
                Modifiers {
                    shift: true,
                    ..Default::default()
                },
            ),
            repeat: false,
        },
        Default::default(),
    );
    let end_point = [190.0, 14.0];
    let _ = tree.dispatch(
        input,
        InputEvent::PointerDown {
            id: PointerId::Mouse,
            button: PointerButton::Primary,
            point: end_point,
        },
        Default::default(),
    );
    let _ = tree.dispatch(
        input,
        InputEvent::PointerUp {
            id: PointerId::Mouse,
            button: PointerButton::Primary,
            point: end_point,
        },
        Default::default(),
    );
    assert_eq!(tree.copy_selection(input), Some("hello world"));
}
