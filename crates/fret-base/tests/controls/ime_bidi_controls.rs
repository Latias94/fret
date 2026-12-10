//! Exercises IME ownership and Unicode editing through mounted Base controls.
#![forbid(unsafe_code)]

use crate::fixture::find_by_key;

use std::ops::Range;

use fret_base::{
    BaseRuntime, Collection, ControlId, FieldValidationState, TreeRow, TreeViewSkin, WriteRejection,
};
use fret_core::{
    ChangeReason, InputEvent, InputResponse, KeyCode, KeyStroke, Modifiers, NavDirection, NodeId,
    NodeKind, SeatId, UiAction, UiTree, Utf16Range,
    behaviors::DismissReason,
    input::{ClipboardIntent, ShortcutPlatform},
    layout::{LayoutPass, ViewportMetrics},
    text::{Affinity, TextLayoutCache},
};
use fret_data::{DataStore, UiValue, parse_blueprint, patch::MountedBlueprint};

const FAMILY: &str = "👨\u{200d}👩\u{200d}👧\u{200d}👦";
const DEVELOPER: &str = "👩🏽\u{200d}💻";
const GRAPHEMES: &str = "👨\u{200d}👩\u{200d}👧\u{200d}👦👩🏽\u{200d}💻e\u{0301}🦀";
const MIXED: &str = "Hello שלום مرحبا 123";

const COMBO: &str = r#"@fret(1)
export component Main() {
    col(gap: 96px) {
        combobox(key: "combo", multiple: true, w: 500px) {
            text_input(key: "query", w: 500px, h: 32px) as export part input
            col(key: "options", w: 500px) as export part content {
                text("🦀한글", hit: .opaque, selectable: false, key: "hangul", item_key: "ko", h: 24px) as export part option
                text("🦀かな", hit: .opaque, selectable: false, key: "kana", item_key: "ja", h: 24px) as export part option
            }
        }
        button(key: "next", w: 100px, h: 32px)
    }
}
"#;

const PIN: &str = r#"@fret(1)
action completed(String) = "pin.complete"
component CompletingPin() wraps headless::PinInput {
    event complete(String)
    pin_input(key: "pin", @PROPS@) {
        text_input(key: "pin-editor", w: 500px, h: 32px) as export part input
        row {
            text("") as export part slot
            text("") as export part slot
            text("") as export part slot
            text("") as export part slot
            text("") as export part slot
            text("") as export part slot
            text("") as export part slot
            text("") as export part slot
            text("") as export part slot
            text("") as export part slot
        }
    }
}
export component Main() {
    col {
        CompletingPin {
            on complete(code) => emit completed(code)
        }
        button(key: "next", w: 100px, h: 32px)
    }
}
"#;

const NUMBER: &str = r#"@fret(1)
export component Main() {
    drag_number(key: "number", default_value: 12.0) {
        text_input(key: "number-editor", w: 140px, h: 32px) as export part input
        row(key: "handle", w: 40px, h: 24px) as export part handle
    }
}
"#;

const TREE: &str = r#"@fret(1)
action renamed(key: RowKey, label: String) = "tree.rename"
component RenameTree() wraps headless::TreeView {
    event rename(key: RowKey, label: String)
    tree_view(key: "tree", row_height: 32, w: 500px, h: 96px) {
        scroll_view(w: 500px, h: 96px, axis: .y) {
            host_slot(key: "rows") as export part content
        }
    }
}
export component Main() {
    col(gap: 16px) {
        RenameTree {
            on rename(key: row, label: label) => emit renamed(key: row, label: label)
        }
        text_input(key: "next", value: "Other", w: 160px, h: 32px)
    }
}
"#;

const TREE_ROW: &str = r#"@fret(1)
export component RenameRow() {
    state row_key: String = ""
    state label: String = ""
    row(w: 500px, h: 32px) as export part item {
        row(w: 16px, h: 32px) as export part trigger
        text(label, w: 100px)
        text_input(w: 480px, h: 32px) as export part input
    }
}
"#;

const FORM: &str = r#"@fret(1)
action saved() = "form.save"
export component Main() {
    form(key: "form", w: 520px) {
        on submit => emit saved()
        col {
            field(key: "field", required: true) {
                text_input(key: "field-editor", value: "Original", h: 32px) as export part input
                text("", key: "error", h: 24px) as export part error
            }
            row(key: "save", a11y_label: "Save", w: 100px, h: 32px) as export part trigger
        }
    }
}
"#;

struct Ui {
    base: BaseRuntime,
    tree: UiTree,
    store: DataStore,
    mount: MountedBlueprint,
    text: TextLayoutCache,
}

impl Ui {
    fn new(source: &str) -> Self {
        Self::mount(source, DataStore::new())
    }

    fn mount(source: &str, mut store: DataStore) -> Self {
        let mut base = BaseRuntime::default();
        let mut tree = UiTree::new();
        tree.set_shortcut_platform(ShortcutPlatform::Control);
        let _ = tree.advance_gestures(1_000_000_000);
        let mount = base
            .mount(
                &mut tree,
                &mut store,
                parse_blueprint(source).unwrap(),
                "Main",
                Default::default(),
            )
            .unwrap();
        let mut text = TextLayoutCache::new();
        assert!(text.register_font_bytes(ttf_noto_sans::REGULAR) > 0);
        let mut ui = Self {
            base,
            tree,
            store,
            mount,
            text,
        };
        ui.layout();
        ui
    }

    fn layout(&mut self) {
        self.tree.layout(
            LayoutPass::new(ViewportMetrics::new([640.0, 360.0])).with_text(&mut self.text, 1.0),
        );
    }

    fn node(&self, key: &str) -> NodeId {
        find_by_key(&self.tree, &self.store, &self.mount, self.mount.root(), key)
            .unwrap_or_else(|| panic!("missing {key}"))
    }

    fn control(&self, key: &str) -> ControlId {
        self.base.control(self.node(key)).unwrap()
    }

    fn focus(&mut self, key: &str) -> NodeId {
        let node = self.node(key);
        assert!(
            self.tree.set_focus_in(self.mount.root(), node),
            "focus {key}"
        );
        node
    }

    fn dispatch(&mut self, event: InputEvent) -> InputResponse {
        self.base.dispatch(
            &mut self.tree,
            &mut self.store,
            self.mount.root(),
            event,
            Default::default(),
        )
    }

    fn key(&mut self, key: KeyCode) -> InputResponse {
        let stroke = KeyStroke::logical(key, Modifiers::default());
        let down = self.dispatch(InputEvent::KeyDown {
            stroke: stroke.clone(),
            repeat: false,
        });
        self.dispatch(InputEvent::KeyUp { stroke });
        down
    }

    fn click(&mut self, node: NodeId) -> InputResponse {
        self.layout();
        self.click_at(crate::common::center(&self.tree, node))
    }

    fn click_at(&mut self, point: [f32; 2]) -> InputResponse {
        let [down, up] = crate::common::click_events(point);
        let response = self.dispatch(down);
        self.dispatch(up);
        response
    }

    fn preedit(&mut self, text: &str, selection: Option<Utf16Range>) {
        assert!(
            self.dispatch(InputEvent::ImePreedit {
                text: text.into(),
                selection_utf16: selection,
            })
            .consumed,
            "preedit {text:?}"
        );
    }

    fn commit(&mut self, text: &str) -> InputResponse {
        self.dispatch(InputEvent::TextCommit(text.into()))
    }

    fn paste(&mut self, editor: NodeId, text: &str) {
        let root = self.mount.root();
        let stroke = KeyStroke::logical(
            KeyCode::Character("v".into()),
            Modifiers {
                ctrl: true,
                ..Default::default()
            },
        );
        let event = InputEvent::KeyDown {
            stroke: stroke.clone(),
            repeat: false,
        };
        let snapshot = self.base.capture_input(&self.tree, &event);
        assert!(
            self.base
                .pre_dispatch(
                    &mut self.tree,
                    &mut self.store,
                    root,
                    &event,
                    Default::default(),
                    snapshot
                )
                .is_none()
        );
        let mut response = self.base.dispatch_core_input(
            &mut self.tree,
            &self.store,
            root,
            event.clone().into(),
            Default::default(),
        );
        let request = response.clipboard.take().expect("paste request");
        assert_eq!(request.intent(), ClipboardIntent::Paste);
        assert_eq!(request.target(), editor);
        assert!(
            self.base
                .apply_clipboard_paste(&mut self.tree, request, text)
        );
        self.base.route_host_input(
            &mut self.tree,
            &mut self.store,
            root,
            &event,
            snapshot,
            &mut response,
        );
        self.dispatch(InputEvent::KeyUp { stroke });
    }

    fn flush(&mut self) {
        self.base
            .flush(&mut self.tree, &mut self.store, &mut self.mount)
            .unwrap();
    }

    fn actions(&mut self) -> Vec<UiAction> {
        self.store
            .publish_frame(&mut self.tree, [])
            .unwrap()
            .into_actions()
            .collect()
    }

    fn draft(&self, editor: NodeId) -> &str {
        self.tree.text_edit(editor).unwrap().draft()
    }

    fn assert_selection(&self, editor: NodeId, bytes: Range<usize>, units: Utf16Range) {
        let edit = self.tree.text_edit(editor).unwrap();
        assert_eq!(
            edit.selection(),
            bytes,
            "UTF-8 selection in {:?}",
            edit.draft()
        );
        assert_eq!(
            self.tree.selected_range_utf16(editor),
            Some(units),
            "UTF-16 selection in {:?}",
            edit.draft()
        );
    }

    fn assert_caret(&self, editor: NodeId, byte: usize, unit: usize) {
        self.assert_selection(editor, byte..byte, Utf16Range::new(unit, unit));
    }

    fn select(&mut self, editor: NodeId, from: usize, to: usize) {
        assert!(self.tree.set_text_selection_utf16(editor, [from, to]));
    }

    fn combo(&self) -> &Collection {
        self.base.collection(self.control("combo")).unwrap()
    }

    fn open_combo(&mut self) -> NodeId {
        let combo = self.control("combo");
        assert!(self.base.open_collection(
            &mut self.tree,
            self.mount.root(),
            combo,
            SeatId::PRIMARY
        ));
        self.layout();
        let editor = self.node("query");
        assert_eq!(self.tree.focused(), Some(editor));
        editor
    }

    fn assert_slots(&self, expected: &[&str]) {
        let slots = self
            .base
            .state(self.control("pin"))
            .unwrap()
            .parts()
            .iter()
            .filter(|binding| binding.owner.part.0 == "slot")
            .map(|binding| match self.tree.kind(binding.node).unwrap() {
                NodeKind::Text(text) => text.as_str(),
                kind => panic!("expected PIN slot text, got {kind:?}"),
            });
        assert_eq!(slots.collect::<Vec<_>>(), expected);
    }

    fn start_rename(&mut self) -> NodeId {
        let id = self.control("tree");
        self.base
            .set_tree_view_rows(
                &mut self.tree,
                &mut self.store,
                id,
                [TreeRow::new("target", "🦀Old")],
            )
            .unwrap();
        let module = parse_blueprint(TREE_ROW).unwrap().compile(&[]).unwrap();
        self.base
            .set_tree_view_skin(
                &mut self.tree,
                &mut self.store,
                &self.mount,
                id,
                TreeViewSkin::new(module, "RenameRow", 2).with_overscan(0),
            )
            .unwrap();
        self.layout();
        let tree = self.focus("tree");
        assert!(self.key(KeyCode::Function(2)).consumed);
        let editor = self.tree.focused().unwrap();
        assert_ne!(editor, tree);
        assert_eq!(self.draft(editor), "🦀Old");
        self.assert_selection(editor, 0..7, Utf16Range::new(0, 5));
        editor
    }

    fn assert_rename(&mut self, editor: NodeId, label: &str) {
        let actions = self.actions();
        let [
            UiAction::Trigger {
                action,
                source,
                payload: Some(UiValue::Object(fields)),
                ..
            },
        ] = actions.as_slice()
        else {
            panic!("expected one rename request, got {actions:?}");
        };
        assert_eq!(
            self.store.action_interner().resolve(*action),
            Some("tree.rename")
        );
        assert_eq!(*source, editor);
        assert_eq!(fields.get("key").and_then(UiValue::as_str), Some("target"));
        assert_eq!(fields.get("label").and_then(UiValue::as_str), Some(label));
    }
}

#[test]
fn combobox_escape_cancels_hangul_before_dismissing_the_popup() {
    let mut ui = Ui::new(COMBO);
    let editor = ui.open_combo();
    ui.preedit("한글", Some(Utf16Range::new(1, 2)));
    assert_eq!(ui.combo().inline_input_value(), "한글");
    assert_eq!(ui.combo().filter_query(), "");
    assert_eq!(
        ui.tree.marked_range_utf16(editor),
        Some(Utf16Range::new(0, 2))
    );
    ui.assert_selection(editor, 3..6, Utf16Range::new(1, 2));

    let escape = ui.key(KeyCode::Escape);
    assert!(escape.consumed && escape.ime_owned, "{escape:?}");
    assert!(ui.combo().open_state(&ui.tree).presented);
    assert_eq!(ui.tree.focused(), Some(editor));
    assert_eq!(ui.tree.marked_range_utf16(editor), None);
    assert_eq!(ui.combo().inline_input_value(), "");
    ui.assert_caret(editor, 0, 0);
    assert!(ui.tree.drain_dismiss_attempts().next().is_none());

    let escape = ui.key(KeyCode::Escape);
    assert!(escape.consumed && !escape.ime_owned, "{escape:?}");
    let attempt = ui
        .tree
        .drain_dismiss_attempts()
        .next()
        .expect("Escape after composition must request popup dismissal");
    assert_eq!(
        (attempt.root, attempt.reason),
        (ui.node("options"), DismissReason::Escape)
    );
    assert!(
        ui.base
            .dismiss_attempt(&mut ui.tree, &mut ui.store, attempt)
    );
    assert!(!ui.combo().open_state(&ui.tree).presented);
    assert!(ui.actions().is_empty());
}

#[test]
fn combobox_escape_after_composition_dismisses_popup_with_an_edited_query() {
    let mut ui = Ui::new(COMBO);
    let editor = ui.open_combo();
    assert!(ui.commit("🦀").consumed);
    ui.preedit("한글", None);

    let escape = ui.key(KeyCode::Escape);
    assert!(escape.consumed && escape.ime_owned, "{escape:?}");
    assert_eq!(ui.draft(editor), "🦀");
    assert_eq!(ui.tree.marked_range_utf16(editor), None);
    assert!(ui.combo().open_state(&ui.tree).presented);
    assert!(ui.tree.drain_dismiss_attempts().next().is_none());

    let escape = ui.key(KeyCode::Escape);
    assert!(escape.consumed && !escape.ime_owned, "{escape:?}");
    let attempt = ui.tree.drain_dismiss_attempts().next();
    assert_eq!(
        attempt.map(|attempt| (attempt.root, attempt.reason)),
        Some((ui.node("options"), DismissReason::Escape)),
        "popup presented: {}, editor: {:?}, filter: {:?}",
        ui.combo().open_state(&ui.tree).presented,
        ui.draft(editor),
        ui.combo().filter_query()
    );
    assert!(
        ui.base
            .dismiss_attempt(&mut ui.tree, &mut ui.store, attempt.unwrap())
    );
    assert!(!ui.combo().open_state(&ui.tree).presented);
}

#[test]
fn external_combobox_selection_preserves_the_independent_query_preedit() {
    let mut store = DataStore::new();
    let selected = store.path("selected");
    assert!(store.set(selected, UiValue::List(Vec::new().into())));
    let source = COMBO
        .replace(
            "export component Main()",
            "extern selected: List<String>\nexport component Main()",
        )
        .replace("multiple: true,", "multiple: true, value <=> selected,");
    let mut ui = Ui::mount(&source, store);
    let editor = ui.open_combo();
    assert!(ui.commit("🦀").consumed);
    ui.preedit("한글", Some(Utf16Range::new(1, 2)));

    let host_selection = UiValue::List([UiValue::from("ja")].into());
    assert!(ui.store.set(selected, host_selection.clone()));
    ui.flush();
    assert_eq!(
        ui.base.state(ui.control("combo")).unwrap().accepted_value(),
        &host_selection
    );
    assert_eq!(ui.combo().filter_query(), "🦀");
    assert_eq!(ui.combo().inline_input_value(), "🦀한글");
    assert_eq!(ui.tree.focused(), Some(editor));
    assert_eq!(
        ui.tree.marked_range_utf16(editor),
        Some(Utf16Range::new(2, 4))
    );
    ui.assert_selection(editor, 7..10, Utf16Range::new(3, 4));

    assert!(ui.commit("한글").consumed);
    assert_eq!(ui.combo().filter_query(), "🦀한글");
    assert_eq!(ui.store.get(selected), Some(&host_selection));
    assert!(ui.actions().is_empty());
}

#[test]
fn combobox_click_inside_preedit_keeps_the_mark_and_commit_range() {
    let mut ui = Ui::new(COMBO);
    let editor = ui.open_combo();
    assert!(ui.commit("🦀").consumed);
    let selection = Utf16Range::new(3, 4);
    ui.preedit("한글", Some(Utf16Range::new(1, 2)));
    ui.layout();
    let first = ui
        .tree
        .bounds_for_range_utf16(editor, Utf16Range::new(2, 3), &mut ui.text)
        .unwrap();
    assert!(first.width > 0.0 && first.height > 0.0);
    let point = [first.x + first.width * 0.25, first.y + first.height * 0.5];
    assert_eq!(
        ui.tree
            .char_index_for_point_utf16(editor, point, &mut ui.text),
        Some(2)
    );
    assert_eq!(ui.click_at(point).target, Some(editor));
    assert_eq!(ui.tree.focused(), Some(editor));
    assert_eq!(
        ui.tree.marked_range_utf16(editor),
        Some(Utf16Range::new(2, 4))
    );
    ui.assert_selection(editor, 7..10, selection);
    assert_eq!(ui.combo().filter_query(), "🦀");

    assert!(ui.commit("한글").consumed);
    assert_eq!(ui.tree.marked_range_utf16(editor), None);
    assert_eq!(ui.draft(editor), "🦀한글");
    assert_eq!(ui.combo().filter_query(), "🦀한글");
    ui.assert_caret(editor, 10, 4);
}

#[test]
fn combobox_option_click_cannot_select_while_the_query_is_composing() {
    let mut ui = Ui::new(COMBO);
    let editor = ui.open_combo();
    let hangul = ui.node("hangul");
    let combo = ui.control("combo");
    assert!(ui.commit("🦀").consumed);
    ui.preedit("한글", None);
    assert_eq!(ui.click(hangul).target, Some(hangul));
    assert_eq!(ui.tree.focused(), Some(editor));
    assert_eq!(
        ui.tree.marked_range_utf16(editor),
        Some(Utf16Range::new(2, 4))
    );
    assert!(
        ui.base
            .state(combo)
            .unwrap()
            .accepted_value()
            .as_list()
            .unwrap()
            .is_empty()
    );
    assert!(ui.actions().is_empty());

    assert!(ui.commit("한글").consumed);
    assert_eq!(
        ui.tree.state_attr(ui.node("combo"), "data-count"),
        Some("1")
    );
    assert_eq!(ui.click(hangul).target, Some(hangul));
    assert_eq!(
        ui.base.state(combo).unwrap().accepted_value().as_list(),
        Some([UiValue::from("ko")].as_slice())
    );
}

#[test]
fn combobox_paste_and_delete_keep_extended_graphemes_and_filter_in_sync() {
    let mut ui = Ui::new(COMBO);
    let editor = ui.open_combo();
    ui.paste(editor, GRAPHEMES);
    assert_eq!(ui.draft(editor), GRAPHEMES);
    assert_eq!(ui.combo().filter_query(), GRAPHEMES);
    ui.assert_caret(editor, 47, 22);
    assert_eq!(
        ui.tree
            .text_for_range_utf16(editor, Utf16Range::new(20, 22)),
        Some("🦀")
    );
    assert_eq!(
        ui.tree
            .text_for_range_utf16(editor, Utf16Range::new(21, 22)),
        None
    );
    assert!(!ui.tree.set_text_selection_utf16(editor, [19, 19]));
    assert!(!ui.tree.set_text_selection_utf16(editor, [21, 21]));

    // With layout installed, arrows and deletion must still step by whole graphemes.
    for (key, byte, unit, remaining) in [
        (KeyCode::Arrow(NavDirection::Left), 43, 20, GRAPHEMES),
        (
            KeyCode::Delete,
            43,
            20,
            "👨\u{200d}👩\u{200d}👧\u{200d}👦👩🏽\u{200d}💻e\u{301}",
        ),
        (
            KeyCode::Backspace,
            40,
            18,
            "👨\u{200d}👩\u{200d}👧\u{200d}👦👩🏽\u{200d}💻",
        ),
        (
            KeyCode::Arrow(NavDirection::Left),
            25,
            11,
            "👨\u{200d}👩\u{200d}👧\u{200d}👦👩🏽\u{200d}💻",
        ),
        (KeyCode::Delete, 25, 11, FAMILY),
        (KeyCode::Backspace, 0, 0, ""),
    ] {
        ui.layout();
        assert!(ui.key(key).consumed);
        assert_eq!(ui.draft(editor), remaining);
        ui.assert_caret(editor, byte, unit);
        assert_eq!(ui.combo().filter_query(), remaining);
    }
}

#[test]
fn combobox_bidi_arrow_moves_visually_and_delete_uses_the_logical_successor() {
    let mut ui = Ui::new(COMBO);
    assert_eq!(
        ui.text
            .register_font_bytes(include_bytes!("../../../../examples/NotoSansHebrew.ttf")),
        1
    );
    let editor = ui.open_combo();
    ui.paste(editor, MIXED);
    assert_eq!(ui.draft(editor), MIXED);
    assert_eq!(ui.combo().filter_query(), MIXED);
    ui.layout();
    let root = ui.mount.root();
    // A step to the right decreases the logical offset in Hebrew and increases it in the digits.
    for (unit, byte, right_unit, right_byte) in [(8, 10, 7, 8), (18, 27, 19, 28)] {
        assert!(
            ui.tree
                .set_visual_text_selection_utf16(editor, [(unit, Affinity::Downstream); 2])
        );
        ui.assert_caret(editor, byte, unit);
        let left = ui.tree.ime_query(root, &mut ui.text).unwrap().cursor_area.x;
        assert!(ui.key(KeyCode::Arrow(NavDirection::Right)).consumed);
        ui.assert_caret(editor, right_byte, right_unit);
        let right = ui.tree.ime_query(root, &mut ui.text).unwrap().cursor_area.x;
        assert!(left < right, "visual right moved from {left} to {right}");
        assert!(ui.key(KeyCode::Arrow(NavDirection::Left)).consumed);
        ui.assert_caret(editor, byte, unit);
        assert_eq!(
            ui.tree.ime_query(root, &mut ui.text).unwrap().cursor_area.x,
            left
        );
    }

    ui.select(editor, 8, 8);
    assert!(ui.key(KeyCode::Delete).consumed);
    assert_eq!(ui.draft(editor), "Hello שלם مرحبا 123");
    assert_eq!(ui.combo().filter_query(), "Hello שלם مرحبا 123");
    ui.assert_caret(editor, 10, 8);
}

#[test]
fn pin_tab_is_ime_owned_until_kana_commits() {
    let mut ui = Ui::new(&PIN.replace(
        "@PROPS@",
        r#"length: 3, pattern: "any", default_value: "🦀""#,
    ));
    let editor = ui.focus("pin-editor");
    let pin = ui.control("pin");
    ui.select(editor, 2, 2);
    ui.preedit("かな", Some(Utf16Range::new(1, 2)));
    let tab = ui.key(KeyCode::Tab);
    assert!(tab.consumed && tab.ime_owned, "{tab:?}");
    assert_eq!(ui.tree.focused(), Some(editor));
    assert_eq!(
        ui.tree.marked_range_utf16(editor),
        Some(Utf16Range::new(2, 4))
    );
    ui.assert_selection(editor, 7..10, Utf16Range::new(3, 4));
    assert_eq!(
        ui.base.state(pin).unwrap().accepted_value().as_str(),
        Some("🦀")
    );
    assert!(ui.actions().is_empty());

    assert!(ui.commit("かな").consumed);
    assert_eq!(ui.tree.marked_range_utf16(editor), None);
    assert_eq!(ui.draft(editor), "🦀かな");
    ui.assert_caret(editor, 10, 4);
    assert_eq!(
        ui.base.state(pin).unwrap().accepted_value().as_str(),
        Some("🦀かな")
    );
    assert_eq!(
        ui.base.state(pin).unwrap().reason(),
        ChangeReason::ImeCommit
    );
    ui.assert_slots(&["🦀", "か", "な", "", "", "", "", "", "", ""]);
    let actions = ui.actions();
    assert!(
        matches!(actions.as_slice(), [UiAction::Trigger { action, payload: Some(value), .. }]
        if ui.store.action_interner().resolve(*action) == Some("pin.complete") && value.as_str() == Some("🦀かな")),
        "{actions:?}"
    );
    assert!(!ui.key(KeyCode::Tab).ime_owned);
    assert_eq!(ui.tree.focused(), Some(ui.node("next")));
}

#[test]
fn pin_any_paste_distributes_and_truncates_by_scalar() {
    let mut ui = Ui::new(&PIN.replace("@PROPS@", r#"length: 10, pattern: "any""#));
    let editor = ui.focus("pin-editor");
    let pin = ui.control("pin");
    ui.paste(editor, GRAPHEMES);
    // Ten slots hold the seven family scalars and the first three scalars of the next emoji.
    let expected = "👨\u{200d}👩\u{200d}👧\u{200d}👦👩🏽\u{200d}";
    assert_eq!(ui.draft(editor), expected);
    assert_eq!(
        ui.base.state(pin).unwrap().accepted_value().as_str(),
        Some(expected)
    );
    ui.assert_caret(editor, 36, 16);
    ui.assert_slots(&[
        "👨", "\u{200d}", "👩", "\u{200d}", "👧", "\u{200d}", "👦", "👩", "🏽", "\u{200d}",
    ]);

    ui.layout();
    assert!(ui.key(KeyCode::Backspace).consumed);
    assert_eq!(ui.draft(editor), FAMILY);
    assert_eq!(
        ui.base.state(pin).unwrap().accepted_value().as_str(),
        Some(FAMILY)
    );
    ui.assert_caret(editor, 25, 11);
    ui.assert_slots(&[
        "👨", "\u{200d}", "👩", "\u{200d}", "👧", "\u{200d}", "👦", "", "", "",
    ]);
    ui.layout();
    assert!(ui.key(KeyCode::Arrow(NavDirection::Left)).consumed);
    ui.assert_caret(editor, 0, 0);
    assert!(ui.key(KeyCode::Delete).consumed);
    assert_eq!(ui.draft(editor), "");
    assert_eq!(
        ui.base.state(pin).unwrap().accepted_value().as_str(),
        Some("")
    );
    ui.assert_slots(&[""; 10]);
}

#[test]
fn pin_numeric_paste_applies_ascii_filter_before_slot_limit() {
    let mut ui = Ui::new(&PIN.replace("@PROPS@", r#"length: 4, pattern: "numeric""#));
    let editor = ui.focus("pin-editor");
    ui.paste(editor, &format!("{GRAPHEMES} A אבג سلام 1٢2٣3４45"));
    assert_eq!(ui.draft(editor), "1234");
    assert_eq!(
        ui.base
            .state(ui.control("pin"))
            .unwrap()
            .accepted_value()
            .as_str(),
        Some("1234")
    );
    ui.assert_caret(editor, 4, 4);
    ui.assert_slots(&["1", "2", "3", "4", "", "", "", "", "", ""]);
}

#[test]
fn external_pin_value_adopts_matching_preedit_and_invalidates_its_commit() {
    let mut store = DataStore::new();
    let code = store.path("code");
    assert!(store.set(code, UiValue::from("🦀")));
    let source = PIN
        .replace(
            "export component Main()",
            "extern code: String\nexport component Main()",
        )
        .replace(
            "@PROPS@",
            r#"length: 4, pattern: "any", value <=> code using .change"#,
        );
    let mut ui = Ui::mount(&source, store);
    let editor = ui.focus("pin-editor");
    ui.select(editor, 2, 2);
    ui.preedit("かな", None);
    assert_eq!(ui.draft(editor), "🦀かな");
    assert_eq!(
        ui.tree.marked_range_utf16(editor),
        Some(Utf16Range::new(2, 4))
    );

    assert!(ui.store.set(code, UiValue::from("🦀かな")));
    ui.flush();
    assert_eq!(ui.tree.marked_range_utf16(editor), None);
    assert_eq!(ui.draft(editor), "🦀かな");
    ui.assert_caret(editor, 4, 2);
    ui.assert_slots(&["🦀", "か", "な", "", "", "", "", "", "", ""]);
    assert!(!ui.commit("な").consumed);
    assert_eq!(ui.draft(editor), "🦀かな");
    assert_eq!(
        ui.base
            .state(ui.control("pin"))
            .unwrap()
            .accepted_value()
            .as_str(),
        Some("🦀かな")
    );
    assert_eq!(ui.store.get(code).and_then(UiValue::as_str), Some("🦀かな"));
    assert!(ui.actions().is_empty());
}

#[test]
fn drag_number_keeps_preedit_through_handle_press_then_commits_ascii_number() {
    let mut ui = Ui::new(NUMBER);
    let editor = ui.focus("number-editor");
    let number = ui.control("number");
    ui.tree.set_text_editing(editor, true);
    ui.select(editor, 1, 2);
    ui.preedit("９", Some(Utf16Range::new(0, 1)));
    ui.assert_selection(editor, 1..4, Utf16Range::new(1, 2));
    assert!(ui.click(ui.node("handle")).consumed);
    assert_eq!(ui.tree.focused(), Some(editor));
    assert_eq!(
        ui.tree.marked_range_utf16(editor),
        Some(Utf16Range::new(1, 2))
    );
    assert_eq!(
        ui.base.state(number).unwrap().accepted_value(),
        &UiValue::F64(12.0)
    );
    assert!(ui.base.state(number).unwrap().edit_key().is_none());
    assert!(ui.actions().is_empty());

    assert!(ui.commit("9").consumed);
    assert_eq!(ui.tree.marked_range_utf16(editor), None);
    assert_eq!(ui.draft(editor), "19");
    ui.assert_caret(editor, 2, 2);
    assert_eq!(ui.base.state(number).unwrap().draft_text(), Some("19"));
    ui.tree.finish_ime_key_sequence(ui.mount.root());
    assert!(ui.key(KeyCode::Enter).consumed);
    assert_eq!(
        ui.base.state(number).unwrap().accepted_value(),
        &UiValue::F64(19.0)
    );
    assert_eq!(
        ui.base.state(number).unwrap().reason(),
        ChangeReason::ImeCommit
    );
}

#[test]
fn external_drag_number_value_is_shown_after_cancelling_preedit() {
    let mut store = DataStore::new();
    let amount = store.path("amount");
    assert!(store.set(amount, UiValue::F64(12.0)));
    let source = NUMBER
        .replace(
            "export component Main()",
            "extern amount: Number\nexport component Main()",
        )
        .replace("default_value: 12.0", "value <=> amount");
    let mut ui = Ui::mount(&source, store);
    let editor = ui.focus("number-editor");
    ui.tree.set_text_editing(editor, true);
    ui.select(editor, 1, 2);
    ui.preedit("かな", None);
    assert_eq!(ui.draft(editor), "1かな");
    assert!(ui.actions().is_empty());

    assert!(ui.store.set(amount, UiValue::F64(34.0)));
    ui.flush();
    assert_eq!(
        ui.base
            .state(ui.control("number"))
            .unwrap()
            .accepted_value(),
        &UiValue::F64(34.0)
    );
    assert_eq!(
        ui.tree.marked_range_utf16(editor),
        Some(Utf16Range::new(1, 3))
    );
    assert_eq!(ui.draft(editor), "1かな");
    assert!(ui.actions().is_empty());

    let escape = ui.key(KeyCode::Escape);
    assert!(escape.consumed && escape.ime_owned, "{escape:?}");
    assert_eq!(ui.tree.marked_range_utf16(editor), None);
    assert_eq!(ui.draft(editor), "34");
    assert!(!ui.commit("かな").consumed);
    assert_eq!(ui.draft(editor), "34");
    assert_eq!(ui.store.get(amount), Some(&UiValue::F64(34.0)));
    assert!(ui.actions().is_empty());
}

#[test]
fn tree_escape_cancels_preedit_before_cancelling_the_rename() {
    let mut ui = Ui::new(TREE);
    let editor = ui.start_rename();
    ui.preedit("zhong'wen", None);
    assert_eq!(
        ui.tree.marked_range_utf16(editor),
        Some(Utf16Range::new(0, 9))
    );
    let escape = ui.key(KeyCode::Escape);
    assert!(escape.consumed && escape.ime_owned, "{escape:?}");
    assert_eq!(ui.tree.focused(), Some(editor));
    assert!(ui.tree.is_text_editing(editor));
    assert_eq!(ui.tree.marked_range_utf16(editor), None);
    assert_eq!(ui.draft(editor), "🦀Old");
    ui.assert_selection(editor, 0..7, Utf16Range::new(0, 5));
    assert!(ui.actions().is_empty());

    assert!(!ui.key(KeyCode::Escape).ime_owned);
    assert_eq!(ui.tree.focused(), Some(ui.node("tree")));
    assert!(ui.actions().is_empty());
}

#[test]
fn tree_rename_on_focus_loss_emits_the_committed_pinyin_conversion_once() {
    let mut ui = Ui::new(TREE);
    let editor = ui.start_rename();
    ui.select(editor, 2, 5);
    ui.preedit("zhong'wen", Some(Utf16Range::new(6, 9)));
    assert_eq!(ui.draft(editor), "🦀zhong'wen");
    assert_eq!(
        ui.tree.marked_range_utf16(editor),
        Some(Utf16Range::new(2, 11))
    );
    ui.assert_selection(editor, 10..13, Utf16Range::new(8, 11));
    assert!(ui.actions().is_empty());

    assert!(ui.commit("中文").consumed);
    assert_eq!(ui.tree.marked_range_utf16(editor), None);
    assert_eq!(ui.draft(editor), "🦀中文");
    ui.assert_caret(editor, 10, 4);
    assert_eq!(
        ui.tree.text_for_range_utf16(editor, Utf16Range::new(2, 4)),
        Some("中文")
    );
    assert!(ui.actions().is_empty());

    let next = ui.node("next");
    assert_eq!(ui.click(next).target, Some(next));
    assert_eq!(ui.tree.focused(), Some(next));
    ui.assert_rename(editor, "🦀中文");
    ui.flush();
    assert!(ui.actions().is_empty());
}

#[test]
fn tree_window_blur_cancels_rename_and_discards_the_late_ime_commit() {
    let mut ui = Ui::new(TREE);
    let editor = ui.start_rename();
    ui.preedit("zhong'wen", None);
    ui.dispatch(InputEvent::WindowFocus(false));
    assert!(!ui.tree.window_has_focus(ui.mount.root()));
    assert_eq!(ui.tree.marked_range_utf16(editor), None);
    assert!(!ui.tree.is_text_editing(editor));
    assert!(ui.actions().is_empty());

    ui.dispatch(InputEvent::WindowFocus(true));
    let next = ui.focus("next");
    assert!(!ui.commit("中文").consumed);
    assert_eq!(ui.draft(next), "Other");
    assert!(ui.actions().is_empty());
}

#[test]
fn host_tree_label_replacement_rejects_the_rename_from_the_old_model_version() {
    let mut ui = Ui::new(TREE);
    let editor = ui.start_rename();
    let tree = ui.control("tree");
    let key = "target".into();
    let view = ui.base.tree_view(tree).unwrap();
    let path = view.row_path(&key, "label").unwrap();
    let slot = view.slot_token(&key).unwrap();
    ui.preedit("zhong'wen", None);

    ui.base
        .set_tree_view_rows(
            &mut ui.tree,
            &mut ui.store,
            tree,
            [TreeRow::new("target", "🦀新的")],
        )
        .unwrap();
    assert_eq!(ui.store.get(path).and_then(UiValue::as_str), Some("🦀新的"));
    assert_eq!(
        ui.base.tree_view(tree).unwrap().slot_token(&key),
        Some(slot)
    );
    assert_eq!(
        ui.tree.marked_range_utf16(editor),
        Some(Utf16Range::new(0, 9))
    );
    assert!(ui.commit("中文").consumed);
    assert_eq!(ui.draft(editor), "中文");
    ui.assert_caret(editor, 6, 2);
    ui.tree.finish_ime_key_sequence(ui.mount.root());
    assert!(ui.key(KeyCode::Enter).consumed);
    assert!(ui.actions().is_empty(), "rename from the superseded label");

    assert!(ui.key(KeyCode::Function(2)).consumed);
    assert_eq!(ui.tree.focused(), Some(editor));
    assert_eq!(ui.draft(editor), "🦀新的");
    ui.assert_selection(editor, 0..10, Utf16Range::new(0, 4));
}

#[test]
fn tree_rename_paste_preserves_graphemes_and_mixed_direction_label_in_logical_order() {
    let mut ui = Ui::new(TREE);
    let editor = ui.start_rename();
    let label = format!("{GRAPHEMES} {MIXED}");
    ui.paste(editor, &label);
    assert_eq!(ui.draft(editor), label);
    ui.assert_caret(editor, 77, 43);

    ui.select(editor, 20, 20);
    ui.layout();
    assert!(ui.key(KeyCode::Arrow(NavDirection::Left)).consumed);
    ui.assert_caret(editor, 40, 18);
    assert!(ui.key(KeyCode::Delete).consumed);
    let label = format!("{FAMILY}{DEVELOPER}🦀 {MIXED}");
    assert_eq!(ui.draft(editor), label);
    ui.assert_caret(editor, 40, 18);
    assert!(ui.key(KeyCode::Enter).consumed);
    ui.assert_rename(editor, &label);
    assert_eq!(ui.tree.focused(), Some(ui.node("tree")));
}

#[test]
fn external_field_write_retires_preedit_and_its_validation_receipt() {
    let mut store = DataStore::new();
    let title = store.path("title");
    assert!(store.set(title, UiValue::from("🦀Old")));
    let source = FORM
        .replace("action saved()", "extern title: String\naction saved()")
        .replace(
            "required: true",
            "required: true, value <=> title using .enter",
        )
        .replace(r#", value: "Original""#, "");
    let mut ui = Ui::mount(&source, store);
    let editor = ui.focus("field-editor");
    let field = ui.control("field");
    let pending = ui.base.begin_field_validation(&mut ui.tree, field).unwrap();
    ui.select(editor, 2, 5);
    ui.preedit("かな", None);
    assert_eq!(ui.draft(editor), "🦀かな");
    assert_eq!(
        ui.tree.marked_range_utf16(editor),
        Some(Utf16Range::new(2, 4))
    );
    assert_eq!(
        ui.base.field_validation_state(field),
        Some(&FieldValidationState::Pending(pending))
    );
    assert_eq!(ui.store.get(title).and_then(UiValue::as_str), Some("🦀Old"));

    assert!(ui.store.set(title, UiValue::from("🦀外")));
    ui.flush();
    assert_eq!(ui.tree.marked_range_utf16(editor), None);
    assert_eq!(ui.draft(editor), "🦀外");
    assert!(
        !ui.base
            .resolve_field_validation(&mut ui.tree, pending, Ok(()))
    );
    assert!(!ui.commit("かな").consumed);
    assert_eq!(ui.draft(editor), "🦀外");
    assert!(ui.actions().is_empty());
}

#[test]
fn pasted_unicode_invalidates_the_old_field_receipt_and_validation_gates_form_submit() {
    let mut ui = Ui::new(FORM);
    let editor = ui.focus("field-editor");
    let field = ui.control("field");
    let save = ui.node("save");
    let pending = ui.base.begin_field_validation(&mut ui.tree, field).unwrap();
    ui.select(editor, 0, 8);
    ui.paste(editor, &format!("{GRAPHEMES}\r\n {MIXED}"));
    assert_eq!(ui.draft(editor), format!("{GRAPHEMES} {MIXED}"));
    ui.assert_caret(editor, 77, 43);
    assert!(
        !ui.base
            .resolve_field_validation(&mut ui.tree, pending, Ok(()))
    );
    ui.select(editor, 20, 20);
    ui.layout();
    assert!(ui.key(KeyCode::Backspace).consumed);
    assert_eq!(ui.draft(editor), format!("{FAMILY}{DEVELOPER}🦀 {MIXED}"));
    ui.assert_caret(editor, 40, 18);

    let pending = ui.base.begin_field_validation(&mut ui.tree, field).unwrap();
    assert_eq!(
        ui.tree.state_attr(ui.node("form"), "data-validating"),
        Some("true")
    );
    assert_eq!(ui.click(save).target, Some(save));
    assert!(ui.actions().is_empty());
    let issue = WriteRejection {
        code: "duplicate".into(),
        message: "Name already exists".into(),
    };
    assert!(
        ui.base
            .resolve_field_validation(&mut ui.tree, pending, Err(issue.clone()))
    );
    assert_eq!(
        ui.base.field_validation_state(field),
        Some(&FieldValidationState::Invalid(issue))
    );
    assert!(
        matches!(ui.tree.text_content(ui.node("error")), Some(fret_core::text::TextContent::Plain(text)) if text == "Name already exists")
    );
    ui.click(save);
    assert!(ui.actions().is_empty());

    let pending = ui.base.begin_field_validation(&mut ui.tree, field).unwrap();
    assert!(
        ui.base
            .resolve_field_validation(&mut ui.tree, pending, Ok(()))
    );
    assert_eq!(
        ui.base.field_validation_state(field),
        Some(&FieldValidationState::Valid)
    );
    ui.click(save);
    let actions = ui.actions();
    assert!(
        matches!(actions.as_slice(), [UiAction::Trigger { action, .. }]
        if ui.store.action_interner().resolve(*action) == Some("form.save")),
        "{actions:?}"
    );
}
