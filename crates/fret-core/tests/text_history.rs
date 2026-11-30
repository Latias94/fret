use fret_core::text::{TextEditConfig, TextLayoutCache};
use fret_core::{
    ChangeSource, CommitPolicy, EditMode, EditPhase, InputEvent, KeyCode, KeyStroke, Modifiers,
    NavDirection, NodeId, NodeKind, NodeStyle, PathId, PhysicalKey, PointerButton, PointerId,
    UiAction, UiTree, Utf16Range, WriteBinding,
};
use fret_render::Rect;

fn field(tree: &mut UiTree, value: &str, multiline: bool) -> NodeId {
    let id = tree.spawn(
        NodeKind::Text(value.into()),
        NodeStyle::default().with(|style| style.focusable = true),
    );
    tree.set_text_input(
        id,
        Some(TextEditConfig::default().with(|config| config.multiline = multiline)),
    );
    id
}

fn key(tree: &mut UiTree, root: NodeId, stroke: KeyStroke) {
    assert!(
        tree.dispatch_input(
            root,
            InputEvent::KeyDown {
                stroke,
                repeat: false,
            },
        )
        .consumed
    );
}

fn press(tree: &mut UiTree, root: NodeId, code: KeyCode) {
    key(tree, root, KeyStroke::logical(code, Modifiers::default()));
}

fn undo(tree: &mut UiTree, root: NodeId) {
    key(
        tree,
        root,
        KeyStroke::logical(KeyCode::Character("z".into()), Modifiers::PRIMARY),
    );
}

fn redo(tree: &mut UiTree, root: NodeId) {
    key(
        tree,
        root,
        KeyStroke::physical(
            PhysicalKey::from_ascii(b'z').unwrap(),
            Modifiers {
                shift: true,
                ..Modifiers::PRIMARY
            },
        ),
    );
}

fn commit(tree: &mut UiTree, root: NodeId, text: &str) {
    assert!(
        tree.dispatch_input(root, InputEvent::TextCommit(text.into()))
            .consumed
    );
}

fn preedit(tree: &mut UiTree, root: NodeId, text: &str) {
    assert!(
        tree.dispatch_input(
            root,
            InputEvent::ImePreedit {
                text: text.into(),
                selection_utf16: Some(Utf16Range::new(0, 0)),
            },
        )
        .consumed
    );
}

fn draft(tree: &UiTree, id: NodeId) -> &str {
    tree.text_edit(id).unwrap().draft()
}

#[test]
fn typing_backspace_and_forward_delete_each_coalesce() {
    let mut tree = UiTree::new();
    let id = field(&mut tree, "", false);
    assert!(tree.set_focus_in(id, id));

    for text in ["a", "é", "👩‍🚀", "b"] {
        commit(&mut tree, id, text);
    }
    undo(&mut tree, id);
    assert_eq!(draft(&tree, id), "");
    redo(&mut tree, id);
    assert_eq!(draft(&tree, id), "aé👩‍🚀b");

    for _ in 0..2 {
        press(&mut tree, id, KeyCode::Backspace);
    }
    assert_eq!(draft(&tree, id), "aé");
    undo(&mut tree, id);
    assert_eq!(draft(&tree, id), "aé👩‍🚀b");
    assert_eq!(tree.text_edit(id).unwrap().caret_utf16(), 8);
    key(
        &mut tree,
        id,
        KeyStroke::logical(
            KeyCode::Character("Y".into()),
            Modifiers {
                ctrl: true,
                ..Modifiers::default()
            },
        ),
    );
    assert_eq!(draft(&tree, id), "aé");

    assert!(tree.set_text_selection_utf16(id, [0; 2]));
    for _ in 0..2 {
        press(&mut tree, id, KeyCode::Delete);
    }
    assert_eq!(draft(&tree, id), "");
    undo(&mut tree, id);
    assert_eq!(draft(&tree, id), "aé");
    assert_eq!(tree.text_edit(id).unwrap().caret_utf16(), 0);
    redo(&mut tree, id);
    assert_eq!(draft(&tree, id), "");
}

#[test]
fn a_move_paste_and_ime_leave_separate_typing_runs() {
    let mut tree = UiTree::new();
    let id = field(&mut tree, "", false);
    assert!(tree.set_focus_in(id, id));
    commit(&mut tree, id, "a");
    commit(&mut tree, id, "b");
    press(&mut tree, id, KeyCode::Arrow(NavDirection::Left));
    press(&mut tree, id, KeyCode::Arrow(NavDirection::Right));
    commit(&mut tree, id, "c");
    assert!(tree.paste_text(id, "贴", ChangeSource::Keyboard));
    commit(&mut tree, id, "d");
    preedit(&mut tree, id, "ni");
    preedit(&mut tree, id, "你");
    preedit(&mut tree, id, "");
    commit(&mut tree, id, "你");
    commit(&mut tree, id, "e");

    for expected in ["abc贴d你", "abc贴d", "abc贴", "abc", "ab", ""] {
        undo(&mut tree, id);
        assert_eq!(draft(&tree, id), expected);
    }
    redo(&mut tree, id);
    commit(&mut tree, id, "x");
    redo(&mut tree, id);
    assert_eq!(draft(&tree, id), "abx");
    undo(&mut tree, id);
    assert_eq!(draft(&tree, id), "ab");
}

#[test]
fn history_evicts_old_edits_at_the_entry_and_byte_limits() {
    let mut tree = UiTree::new();
    let id = field(&mut tree, "", false);
    assert!(tree.set_focus_in(id, id));
    for _ in 0..70 {
        assert!(tree.paste_text(id, "a", ChangeSource::Keyboard));
    }
    for _ in 0..70 {
        undo(&mut tree, id);
    }
    assert_eq!(draft(&tree, id), "aaaaaa");

    commit(&mut tree, id, "b");
    let large = "c".repeat(64 * 1024);
    assert!(tree.paste_text(id, &large, ChangeSource::Keyboard));
    undo(&mut tree, id);
    undo(&mut tree, id);
    assert_eq!(draft(&tree, id), "aaaaaab");
    redo(&mut tree, id);

    let oversized = "d".repeat(large.len() + 1);
    assert!(tree.paste_text(id, &oversized, ChangeSource::Keyboard));
    undo(&mut tree, id);
    assert_eq!(draft(&tree, id), format!("aaaaaab{large}{oversized}"));
    commit(&mut tree, id, "e");
    undo(&mut tree, id);
    assert_eq!(draft(&tree, id), format!("aaaaaab{large}{oversized}"));
}

#[test]
fn undo_and_ime_cancel_restore_visual_affinity_at_a_soft_wrap() {
    let mut tree = UiTree::new();
    let id = field(&mut tree, "aa aa aa", true);
    tree.set_bounds(id, Rect::new(0.0, 0.0, 53.0, 100.0));
    assert!(tree.set_focus_in(id, id));
    let mut text = TextLayoutCache::new();
    assert_eq!(text.register_font_bytes(font_test_data::AHEM), 1);
    let _ = tree.ime_query(id, &mut text).unwrap();
    assert!(tree.set_text_selection_utf16(id, [1; 2]));
    press(&mut tree, id, KeyCode::End);
    let caret =
        |tree: &UiTree, text: &mut TextLayoutCache| tree.ime_query(id, text).unwrap().cursor_area;
    let before = caret(&tree, &mut text);
    let offset = tree.text_edit(id).unwrap().caret_utf16();
    assert!(offset > 1);
    assert!(tree.set_text_selection_utf16(id, [offset; 2]));
    assert!(caret(&tree, &mut text).y > before.y);
    assert!(tree.set_text_selection_utf16(id, [1; 2]));
    press(&mut tree, id, KeyCode::End);

    preedit(&mut tree, id, "中");
    press(&mut tree, id, KeyCode::Escape);
    assert_eq!(caret(&tree, &mut text), before);
    commit(&mut tree, id, "x");
    let after = caret(&tree, &mut text);
    undo(&mut tree, id);
    assert_eq!(caret(&tree, &mut text), before);
    redo(&mut tree, id);
    assert_eq!(caret(&tree, &mut text), after);
}

#[test]
fn external_text_replacement_invalidates_only_that_editors_history() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let first = field(&mut tree, "first", false);
    let second = field(&mut tree, "second", false);
    tree.append_child(root, first).unwrap();
    tree.append_child(root, second).unwrap();
    assert!(tree.set_focus_in(root, first));
    commit(&mut tree, root, "a");
    assert!(tree.set_focus_in(root, second));
    commit(&mut tree, root, "b");
    assert!(tree.paste_text(root, "c", ChangeSource::Keyboard));
    undo(&mut tree, root);
    assert_eq!(draft(&tree, second), "secondb");

    tree.set_text(second, "外").unwrap();
    redo(&mut tree, root);
    undo(&mut tree, root);
    assert_eq!(draft(&tree, second), "外");
    commit(&mut tree, root, "d");
    undo(&mut tree, root);
    assert_eq!(draft(&tree, second), "外");
    assert!(tree.set_focus_in(root, first));
    undo(&mut tree, root);
    assert_eq!(draft(&tree, first), "first");
}

fn bind(tree: &mut UiTree, id: NodeId, commit: CommitPolicy) {
    tree.set_write_bindings(
        id,
        &[(
            "value".into(),
            WriteBinding {
                path: PathId(7),
                commit,
            },
        )],
    );
}

fn assert_actions(tree: &mut UiTree, id: NodeId, changes: &[(EditPhase, &str, ChangeSource)]) {
    assert!(
        tree.drain_actions()
            .eq(changes.iter().map(|&(phase, value, source_kind)| {
                UiAction::SetPath {
                    source: id,
                    path: PathId(7),
                    mode: EditMode::Absolute(value.into()),
                    phase,
                    source_kind,
                }
            }))
    );
}

#[test]
fn undo_and_redo_follow_each_binding_commit_policy() {
    use ChangeSource::{Keyboard, Programmatic};
    use EditPhase::{Begin, Commit, Live};

    for policy in [
        CommitPolicy::Change,
        CommitPolicy::Session,
        CommitPolicy::Blur,
        CommitPolicy::Enter,
    ] {
        let mut tree = UiTree::new();
        let id = field(&mut tree, "a", false);
        bind(&mut tree, id, policy);
        assert!(tree.set_focus_in(id, id));
        commit(&mut tree, id, "b");
        commit(&mut tree, id, "c");
        undo(&mut tree, id);
        redo(&mut tree, id);
        match policy {
            CommitPolicy::Change => assert_actions(
                &mut tree,
                id,
                &[
                    (Commit, "ab", Keyboard),
                    (Commit, "abc", Keyboard),
                    (Commit, "a", Keyboard),
                    (Commit, "abc", Keyboard),
                ],
            ),
            CommitPolicy::Session => assert_actions(
                &mut tree,
                id,
                &[
                    (Begin, "a", Keyboard),
                    (Live, "ab", Keyboard),
                    (Live, "abc", Keyboard),
                    (Live, "a", Keyboard),
                    (Live, "abc", Keyboard),
                ],
            ),
            CommitPolicy::Enter | CommitPolicy::Blur => assert_actions(&mut tree, id, &[]),
        }
        if policy == CommitPolicy::Enter {
            press(&mut tree, id, KeyCode::Enter);
            assert_actions(&mut tree, id, &[(Commit, "abc", Keyboard)]);
        } else {
            tree.set_focus(None);
            if policy == CommitPolicy::Change {
                assert_actions(&mut tree, id, &[]);
            } else {
                assert_actions(&mut tree, id, &[(Commit, "abc", Programmatic)]);
            }
        }
    }
}

#[test]
fn pointer_and_programmatic_blur_commit_preedit_after_escape_cancels() {
    use ChangeSource::{Keyboard, Mouse, Programmatic};

    for (policy, pointer, source) in [
        (CommitPolicy::Change, true, Mouse),
        (CommitPolicy::Blur, false, Programmatic),
    ] {
        let mut tree = UiTree::new();
        let root = tree.spawn(NodeKind::Box, NodeStyle::default());
        let id = field(&mut tree, "漢😀字", false);
        let next = field(&mut tree, "", false);
        tree.append_child(root, id).unwrap();
        tree.append_child(root, next).unwrap();
        tree.set_bounds(root, Rect::new(0.0, 0.0, 180.0, 30.0));
        tree.set_bounds(id, Rect::new(0.0, 0.0, 90.0, 30.0));
        tree.set_bounds(next, Rect::new(90.0, 0.0, 90.0, 30.0));
        bind(&mut tree, id, policy);
        assert!(tree.set_focus_in(root, id));
        assert!(tree.set_text_selection_utf16(id, [3, 1]));
        preedit(&mut tree, root, "bei");
        press(&mut tree, root, KeyCode::Escape);
        assert!(tree.is_text_editing(id));
        assert_eq!(tree.marked_range_utf16(id), None);
        assert_eq!(draft(&tree, id), "漢😀字");
        assert_eq!(tree.text_edit(id).unwrap().caret_utf16(), 1);
        assert_actions(&mut tree, id, &[]);

        preedit(&mut tree, root, "bei");
        preedit(&mut tree, root, "北京");
        assert_actions(&mut tree, id, &[]);
        if pointer {
            let _ = tree.dispatch_input(
                root,
                InputEvent::PointerDown {
                    id: PointerId::Mouse,
                    x: 120.0,
                    y: 15.0,
                    button: PointerButton::Primary,
                },
            );
        } else {
            assert!(tree.set_focus_in(root, next));
        }
        assert_eq!(tree.focused(), Some(next));
        assert!(!tree.is_text_editing(id));
        assert_eq!(tree.marked_range_utf16(id), None);
        assert_eq!(draft(&tree, id), "漢北京字");
        assert_actions(&mut tree, id, &[(EditPhase::Commit, "漢北京字", source)]);

        assert!(tree.set_focus_in(root, id));
        undo(&mut tree, root);
        assert_eq!(draft(&tree, id), "漢😀字");
        assert_eq!(tree.selected_range_utf16(id), Some(Utf16Range::new(1, 3)));
        assert_eq!(tree.text_edit(id).unwrap().caret_utf16(), 1);
        if policy == CommitPolicy::Change {
            assert_actions(&mut tree, id, &[(EditPhase::Commit, "漢😀字", Keyboard)]);
        }
    }
}
