use std::sync::Arc;

use fret_core::{
    ActionId, ChangeSource, CommitPolicy, EventKind, InputEvent, Modifiers, NodeId, NodeKind,
    NodeStyle, PathId, PointerButton, PointerId, UiAction, UiTree, Utf16Range, WriteBinding,
    input::PointerPhase,
    layout::{Length, ViewportMetrics, layout_tree_with_text},
    paint::extract_draw_list,
    text::{RichText, TextEditConfig, TextLayoutCache},
};
use fret_render::{DrawCmd, DrawList, Rect};

fn view(tree: &mut UiTree) -> TextLayoutCache {
    let mut text = TextLayoutCache::new();
    assert_eq!(text.register_font_bytes(font_test_data::AHEM), 1);
    layout_tree_with_text(tree, ViewportMetrics::new((340.0, 200.0)), &mut text, 1.0);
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
        let _ = tree.dispatch_input(surface, phase.at(PointerId::Mouse, point));
    }
}

fn field(tree: &mut UiTree, value: &str) -> NodeId {
    let id = tree.spawn(
        NodeKind::Text(value.into()),
        NodeStyle::default().with(|style| {
            style.width = Length::Px(270.0);
            style.height = Length::Px(90.0);
            style.focusable = true;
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
        tree.take_actions().as_slice(),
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
    tree.set_bounds(row, Rect::new(0.0, 0.0, 90.0, 20.0));
    tree.set_bounds(other, Rect::new(0.0, 20.0, 90.0, 20.0));
    tree.set_event_actions(row, &[(EventKind::DoubleClick, ActionId(22))]);
    click(&mut tree, root, [2.0, 10.0]);
    let _ = tree.tick_caret(0.6);
    click(&mut tree, root, [2.0, 10.0]);
    click(&mut tree, root, [14.0, 10.0]);
    click(&mut tree, root, [14.0, 30.0]);
    click(&mut tree, root, [14.0, 10.0]);
    let down = PointerPhase::Down(PointerButton::Primary);
    let _ = tree.dispatch_input(root, down.at(PointerId::Mouse, [14.0, 10.0]));
    let _ = tree.dispatch_input(
        root,
        InputEvent::PointerCancel {
            id: PointerId::Mouse,
        },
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
    let root = tree.spawn(NodeKind::RichText(source.clone()), NodeStyle::default());
    tree.set_text_selectable(root, true);
    let mut text = view(&mut tree);
    let start = at(&tree, root, 0, &mut text);
    let end = at(&tree, root, 4, &mut text);
    for (phase, point) in [
        (PointerPhase::Down(PointerButton::Primary), start),
        (PointerPhase::Move([end[0] - start[0], 0.0]), end),
        (PointerPhase::Up(PointerButton::Primary), end),
    ] {
        let _ = tree.dispatch_input(root, phase.at(PointerId::Mouse, point));
    }
    assert_eq!(tree.focused(), Some(root));
    assert_eq!(tree.copy_selection(root), Some("rich"));
    assert!(!tree.paste_text(root, "replacement", ChangeSource::Keyboard));
    assert!(tree.cut_selection(root, ChangeSource::Keyboard).is_none());
    assert!(
        !tree
            .dispatch_input(root, InputEvent::TextCommit("z".into()))
            .consumed
    );
    tree.set_text_editing(root, true);
    assert!(!tree.is_text_editing(root));
    assert_eq!(tree.kind(root), Some(&NodeKind::RichText(source)));
}

fn has_mark(tree: &UiTree, root: NodeId, text: &mut TextLayoutCache, alpha: f32) -> bool {
    let mut list = DrawList::new();
    extract_draw_list(tree, root, text, 1.0, &mut list);
    list.commands()
        .iter()
        .any(|cmd| matches!(cmd, DrawCmd::SdfQuad { fill, .. } if fill.a == alpha))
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
    let _ = tree.dispatch_input(root, InputEvent::WindowFocus(false));
    assert!(!tree.window_has_focus(root));
    assert!(tree.is_text_editing(root));
    assert_eq!(tree.focused(), Some(root));
    assert_eq!(tree.copy_selection(root), Some("draft"));
    assert!(tree.ime_query(root, &mut text).is_none());
    assert!(tree.pending_actions().is_empty());
    assert!(has_mark(&tree, root, &mut text, 0.12));
    assert!(!has_mark(&tree, root, &mut text, 0.25));
    let _ = tree.dispatch_input(root, InputEvent::WindowFocus(true));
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
        tree.dispatch_input(root, InputEvent::TextCommit("b".into()))
            .consumed
    );
    assert!(has_mark(&tree, root, &mut text, 1.0));
    assert!(tree.tick_caret(0.55));
    tree.set_reduced_motion(true);
    assert!(tree.caret_redraw_after(root).is_none());
    assert!(!tree.tick_caret(80.0));
    assert!(has_mark(&tree, root, &mut text, 1.0));
    let _ = tree.dispatch_input(root, InputEvent::WindowFocus(false));
    assert!(!has_mark(&tree, root, &mut text, 1.0));
}
