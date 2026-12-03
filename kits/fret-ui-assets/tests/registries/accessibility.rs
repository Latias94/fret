#![cfg(not(target_arch = "wasm32"))]

use std::time::Duration;

use super::mount_registry_fixture;
use fret_a11y::{
    Accessibility, GraftTarget,
    accesskit::{self, Action, Live, Orientation, Role, Toggled, TreeId, TreeUpdate},
};
use fret_core::{
    ChangeSource, EditMode, EditPhase, InputEvent, KeyCode, KeyStroke, NodeId, PathId, UiAction,
    UiValue,
    input::{Modifiers, NavDirection, PointerButton, PointerId, PointerPhase},
    semantics::SemanticsRole,
    text::TextLayoutCache,
};
use fret_data::DataStore;
use fret_test::{Finder, FretTester, check_a11y_invariants};

fn mount(store: DataStore, body: &str) -> FretTester {
    let source = format!(
        r#"
        import "@fret-ui/app/index.fret"
        import "@fret-ui/app/themes/light.fret"
        template Main {{ {body} }}
        "#
    );
    let mut ui = mount_registry_fixture("app", "Main", source, (480.0, 420.0), store);
    settle(&mut ui);
    ui
}

fn settle(ui: &mut FretTester) {
    ui.pump(Duration::from_millis(250)).unwrap();
}

fn one(ui: &FretTester, finder: Finder<'_>) -> NodeId {
    let nodes = finder.find(&ui.snapshot());
    let [id] = nodes.as_slice() else {
        panic!("expected one node for {finder:?}, got {nodes:?}");
    };
    *id
}

fn key(ui: &mut FretTester, key: KeyCode, modifiers: Modifiers) {
    let _ = ui.dispatch(InputEvent::KeyDown {
        stroke: KeyStroke::logical(key, modifiers),
        repeat: false,
    });
}

fn accept_write(ui: &mut FretTester, source: NodeId, path: PathId, expected: impl Into<UiValue>) {
    let output = ui.take_output();
    let commits: Vec<_> = output
        .actions
        .iter()
        .filter(|action| {
            matches!(
                action,
                UiAction::SetPath {
                    phase: EditPhase::Commit,
                    ..
                }
            )
        })
        .collect();
    let [
        action @ UiAction::SetPath {
            source: actual_source,
            path: actual_path,
            mode: EditMode::Absolute(value),
            phase: EditPhase::Commit,
            ..
        },
    ] = commits.as_slice()
    else {
        panic!(
            "expected a single committed write, got {:?}",
            output.actions
        );
    };
    assert_eq!((*actual_source, *actual_path), (source, path));
    assert_eq!(*value, expected.into());
    assert!(ui.store.set(path, value.clone()));
    let revision = ui.store.revision(path).unwrap();
    let acknowledged = ui.acknowledge_base_write(
        action,
        fret_base::WriteOutcome::Accepted {
            canonical: value.clone(),
            revision,
        },
    );
    assert_eq!(acknowledged, output.actions.len() > 1);
    ui.pump(Duration::ZERO).unwrap();
}

pub(super) fn bridge() -> Accessibility {
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    bridge
}

pub(super) fn project(bridge: &mut Accessibility, ui: &FretTester) -> TreeUpdate {
    bridge
        .update(
            &ui.tree,
            ui.root(),
            &mut TextLayoutCache::new(),
            GraftTarget {
                tree_id: TreeId::ROOT,
                scale: 1.0,
            },
        )
        .pop()
        .expect("a native update")
}

pub(super) fn access_id(ui: &FretTester, id: NodeId) -> accesskit::NodeId {
    accesskit::NodeId(ui.tree.semantics_id(id))
}

pub(super) fn published<'a>(
    update: &'a TreeUpdate,
    ui: &FretTester,
    id: NodeId,
) -> &'a accesskit::Node {
    update
        .nodes
        .iter()
        .find_map(|(key, node)| (*key == access_id(ui, id)).then_some(node))
        .expect("published node")
}

fn ring_width(ui: &FretTester, id: NodeId) -> f32 {
    ui.tree
        .style(id)
        .unwrap()
        .decoration
        .map_or(0.0, |decoration| decoration.ring_width)
}

#[test]
fn radio_group_tabs_to_the_checked_item_and_arrows_commit_the_next_enabled_item() {
    let mut store = DataStore::new();
    let items = store.path("options");
    let selected = store.path("selected");
    let orientation = store.path("axis");
    let options = [
        ("draft", "Draft", false),
        ("blocked", "Blocked", true),
        ("high", "High", false),
    ]
    .map(|(id, label, disabled)| {
        UiValue::Object(
            [
                ("id".into(), id.into()),
                ("label".into(), label.into()),
                ("disabled".into(), disabled.into()),
            ]
            .into_iter()
            .collect::<std::collections::BTreeMap<_, _>>()
            .into(),
        )
    });
    assert!(store.set(items, UiValue::List(options.into())));
    assert!(store.set(selected, "high".into()));
    assert!(store.set(orientation, "vertical".into()));
    let mut ui = mount(
        store,
        r#"
        box flex-direction=column {
            button id=before "Before"
            use RadioGroup items="{options}" selected="{selected}" orientation="{axis}" label="Quality"
            button id=after "After"
            box id=pressed-color bg=$accent.subtle
        }
        "#,
    );
    let group = one(&ui, Finder::Key("radio-options"));
    let label = one(&ui, Finder::Key("radio-group-label"));
    let [draft, disabled, high] = *Finder::Role(SemanticsRole::RadioButton)
        .find(&ui.snapshot())
        .as_slice()
    else {
        panic!("expected three radios");
    };
    let before = one(&ui, Finder::Key("before"));
    let after = one(&ui, Finder::Key("after"));
    for id in [before, high, after] {
        key(&mut ui, KeyCode::Tab, Modifiers::default());
        assert_eq!(ui.tree.focused(), Some(id));
    }
    key(
        &mut ui,
        KeyCode::Tab,
        Modifiers {
            shift: true,
            ..Default::default()
        },
    );
    assert_eq!(ui.tree.focused(), Some(high));
    ui.pump(Duration::ZERO).unwrap();
    assert_eq!(ring_width(&ui, high), 2.0);

    let mut a11y = bridge();
    let initial = project(&mut a11y, &ui);
    let group_node = published(&initial, &ui, group);
    assert_eq!(group_node.role(), Role::RadioGroup);
    assert_eq!(group_node.orientation(), Some(Orientation::Vertical));
    assert_eq!(group_node.labelled_by(), [access_id(&ui, label)]);
    assert_eq!(
        published(&initial, &ui, high).toggled(),
        Some(Toggled::True)
    );
    assert!(published(&initial, &ui, disabled).is_disabled());

    key(
        &mut ui,
        KeyCode::Arrow(NavDirection::Up),
        Modifiers::default(),
    );
    assert_eq!(ui.tree.focused(), Some(draft));
    accept_write(&mut ui, group, selected, "draft");
    assert_eq!(
        ui.store.get(selected).and_then(UiValue::as_str),
        Some("draft")
    );
    let updated = project(&mut a11y, &ui);
    assert_eq!(updated.focus, access_id(&ui, draft));
    assert_eq!(
        published(&updated, &ui, draft).toggled(),
        Some(Toggled::True)
    );
    assert_eq!(
        published(&updated, &ui, high).toggled(),
        Some(Toggled::False)
    );

    assert!(ui.store.set(orientation, "horizontal".into()));
    settle(&mut ui);
    key(
        &mut ui,
        KeyCode::Arrow(NavDirection::Right),
        Modifiers::default(),
    );
    assert_eq!(ui.tree.focused(), Some(high));
    accept_write(&mut ui, group, selected, "high");

    let pressed = one(&ui, Finder::Key("pressed-color"));
    let bounds = ui.tree.visual_bounds(high).unwrap();
    let point = [
        bounds.x + bounds.width / 2.0,
        bounds.y + bounds.height / 2.0,
    ];
    let _ = ui.dispatch(PointerPhase::Down(PointerButton::Primary).at(PointerId::Mouse, point));
    ui.pump(Duration::ZERO).unwrap();
    assert_eq!(ui.tree.focused(), Some(high));
    assert_eq!(ring_width(&ui, high), 0.0);
    assert_eq!(
        ui.tree.style(high).unwrap().background,
        ui.tree.style(pressed).unwrap().background
    );
    let _ = ui.dispatch(PointerPhase::Up(PointerButton::Primary).at(PointerId::Mouse, point));
}

#[test]
fn password_enter_and_button_send_the_same_intent_with_public_label_and_error() {
    const SECRET: &str = "F6a-private-draft";
    let mut ui = mount(
        DataStore::new(),
        r#"use PasswordInput label="Preview password" error="Password is required" on_submit="password.submit";"#,
    );
    let input = one(&ui, Finder::Role(SemanticsRole::TextInput));
    let button = one(&ui, Finder::Key("password-submit"));
    let label = one(&ui, Finder::Key("field-label"));
    let error = one(&ui, Finder::Key("field-hint"));
    assert!(ui.tree.set_focus_in(ui.root(), input));
    assert!(ui.dispatch(InputEvent::TextCommit(SECRET.into())).consumed);
    assert!(ui.tree.set_text_selection_utf16(input, [0, SECRET.len()]));
    assert_eq!(ui.tree.copy_selection(ui.root()), None);

    let update = project(&mut bridge(), &ui);
    let editor = published(&update, &ui, input);
    assert_eq!(editor.role(), Role::PasswordInput);
    assert_eq!(editor.labelled_by(), [access_id(&ui, label)]);
    assert_eq!(editor.described_by(), [access_id(&ui, error)]);
    assert_eq!(
        published(&update, &ui, label).value(),
        Some("Preview password")
    );
    assert_eq!(
        published(&update, &ui, error).value(),
        Some("Password is required")
    );
    assert_eq!(editor.invalid(), Some(accesskit::Invalid::True));
    assert!(
        editor.value().is_none()
            && editor.children().is_empty()
            && editor.text_selection().is_none()
    );
    assert!(!editor.supports_action(Action::SetValue));
    assert!(!format!("{update:?}").contains(SECRET));
    assert!(!format!("{:?}", ui.snapshot()).contains(SECRET));
    check_a11y_invariants(&ui.snapshot()).unwrap();
    assert!(ui.take_output().actions.is_empty());

    key(&mut ui, KeyCode::Enter, Modifiers::default());
    let keyboard = ui.take_output();
    ui.click(&Finder::Key("password-submit"), true).unwrap();
    let pointer = ui.take_output();
    for (output, node, kind) in [
        (keyboard, input, ChangeSource::Keyboard),
        (pointer, button, ChangeSource::Mouse),
    ] {
        assert!(matches!(output.actions.as_slice(),
            [UiAction::Trigger { action, source, source_kind, payload: None, .. }]
                if *source == node && *source_kind == kind
                    && ui.store.action_interner().resolve(*action) == Some("password.submit")));
    }
    assert_eq!(ui.tree.text_edit(input).unwrap().draft(), SECRET);
}

#[test]
fn search_clear_returns_focus_and_escape_gives_ime_first_refusal() {
    let mut store = DataStore::new();
    let query = store.path("query");
    assert!(store.set(query, "png".into()));
    let mut ui = mount(store, r#"use SearchInput query="{query}" match_count=2;"#);
    let input = one(&ui, Finder::Key("search-input"));
    let clear = one(&ui, Finder::Key("search-clear"));
    let count = one(&ui, Finder::Key("search-match-count"));
    let update = project(&mut bridge(), &ui);
    assert!(published(&update, &ui, clear).supports_action(Action::Click));
    let count = published(&update, &ui, count);
    assert_eq!(count.role(), Role::Status);
    assert_eq!(count.live(), Some(Live::Polite));

    ui.click(&Finder::Key("search-clear"), true).unwrap();
    assert_eq!(ui.tree.focused(), Some(input));
    assert_eq!(ui.tree.text_edit(input).unwrap().draft(), "");
    assert_eq!(ui.store.get(query).and_then(UiValue::as_str), Some("png"));
    accept_write(&mut ui, input, query, "");
    assert_eq!(ui.tree.focused(), Some(input));
    assert!(Finder::Key("search-clear").find(&ui.snapshot()).is_empty());
    assert!(ui.dispatch(InputEvent::TextCommit("jpeg".into())).consumed);
    accept_write(&mut ui, input, query, "jpeg");

    assert!(
        ui.dispatch(InputEvent::ImePreedit {
            text: "中".into(),
            selection_utf16: None
        })
        .consumed
    );
    key(&mut ui, KeyCode::Escape, Modifiers::default());
    assert!(ui.take_output().actions.is_empty());
    assert_eq!(ui.tree.text_edit(input).unwrap().draft(), "jpeg");
    key(&mut ui, KeyCode::Escape, Modifiers::default());
    accept_write(&mut ui, input, query, "");
    assert_eq!(ui.tree.focused(), Some(input));
    assert_eq!(ui.tree.text_edit(input).unwrap().draft(), "");
    key(&mut ui, KeyCode::Escape, Modifiers::default());
    assert!(ui.take_output().actions.is_empty());

    assert!(ui.dispatch(InputEvent::TextCommit("webp".into())).consumed);
    accept_write(&mut ui, input, query, "webp");
    let clear = one(&ui, Finder::Key("search-clear"));
    key(&mut ui, KeyCode::Tab, Modifiers::default());
    assert_eq!(ui.tree.focused(), Some(clear));
    key(&mut ui, KeyCode::Enter, Modifiers::default());
    assert_eq!(ui.tree.focused(), Some(input));
    accept_write(&mut ui, input, query, "");
}

#[test]
fn confirm_dialog_projects_an_alert_dialog_and_default_cancel_writes_closed() {
    let mut store = DataStore::new();
    let open = store.path("open");
    assert!(store.set(open, true.into()));
    let mut ui = mount(
        store,
        r#"use ConfirmDialog open="{open}" title="Clear notes?";"#,
    );
    settle(&mut ui);
    let panel = one(&ui, Finder::Key("dialog-panel"));
    let cancel = one(&ui, Finder::Key("confirm-dialog-cancel"));
    let update = project(&mut bridge(), &ui);
    let dialog = published(&update, &ui, panel);
    assert_eq!(dialog.role(), Role::AlertDialog);
    assert!(dialog.is_modal());
    assert_eq!(ui.tree.focused(), Some(cancel));
    ui.click(&Finder::Key("confirm-dialog-cancel"), true)
        .unwrap();
    accept_write(&mut ui, cancel, open, false);
    settle(&mut ui);
    assert_eq!(ui.store.get(open).and_then(UiValue::as_bool), Some(false));
    assert!(
        ui.tree
            .surface_layers(ui.root())
            .all(|layer| layer.root != panel)
    );
}

#[test]
fn progress_and_alerts_publish_numeric_values_and_explicit_live_priority() {
    let mut store = DataStore::new();
    let progress = store.path("progress");
    assert!(store.set(progress, 64.into()));
    let mut ui = mount(
        store,
        r#"
        box flex-direction=column {
            use ProgressBar label="Export" value="{progress}"
            use Alert title="Export rejected" tone=danger test-id=danger
            use Alert title="Export queued" tone=info test-id=info
        }
        "#,
    );
    let bar = one(&ui, Finder::Key("progress-bar"));
    let danger = one(&ui, Finder::TestId("danger"));
    let info = one(&ui, Finder::TestId("info"));
    let mut a11y = bridge();
    let update = project(&mut a11y, &ui);
    let determinate = published(&update, &ui, bar);
    assert_eq!(determinate.role(), Role::ProgressIndicator);
    assert_eq!(determinate.numeric_value(), Some(64.0));
    assert_eq!(determinate.min_numeric_value(), Some(0.0));
    assert_eq!(determinate.max_numeric_value(), Some(100.0));
    assert!(!determinate.supports_action(Action::SetValue));
    assert_eq!(published(&update, &ui, danger).role(), Role::Alert);
    assert_eq!(
        published(&update, &ui, danger).live(),
        Some(Live::Assertive)
    );
    assert_eq!(published(&update, &ui, info).role(), Role::Status);
    assert_eq!(published(&update, &ui, info).live(), Some(Live::Polite));

    assert!(ui.store.set(progress, UiValue::Null));
    settle(&mut ui);
    let update = project(&mut a11y, &ui);
    let indeterminate = published(&update, &ui, bar);
    assert_eq!(indeterminate.role(), Role::ProgressIndicator);
    assert_eq!(indeterminate.numeric_value(), None);
    assert_eq!(indeterminate.label(), Some("Export: In progress"));
}

#[test]
fn text_area_commits_on_blur_and_shows_a_ring_only_for_keyboard_focus() {
    let mut store = DataStore::new();
    let notes = store.path("notes");
    assert!(store.set(notes, "original".into()));
    let mut ui = mount(
        store,
        r#"
        box flex-direction=column {
            use TextArea value="{notes}" commit=blur
            button id=after "After"
        }
        "#,
    );
    let editor = one(&ui, Finder::Key("text-area"));
    let frame = one(&ui, Finder::Key("text-area-frame"));
    let after = one(&ui, Finder::Key("after"));
    ui.click(&Finder::Key("text-area"), true).unwrap();
    ui.pump(Duration::ZERO).unwrap();
    assert_eq!(ui.tree.focused(), Some(editor));
    assert_eq!(ring_width(&ui, frame), 0.0);
    assert_eq!(ring_width(&ui, editor), 0.0);
    assert!(
        ui.tree
            .set_text_selection_utf16(editor, [0, "original".len()])
    );
    assert!(
        ui.dispatch(InputEvent::TextCommit("updated\nnotes".into()))
            .consumed
    );
    assert_eq!(ui.tree.text_edit(editor).unwrap().draft(), "updated\nnotes");
    assert!(ui.take_output().actions.is_empty());
    assert_eq!(
        ui.store.get(notes).and_then(UiValue::as_str),
        Some("original")
    );

    key(&mut ui, KeyCode::Tab, Modifiers::default());
    assert_eq!(ui.tree.focused(), Some(after));
    accept_write(&mut ui, editor, notes, "updated\nnotes");
    key(
        &mut ui,
        KeyCode::Tab,
        Modifiers {
            shift: true,
            ..Default::default()
        },
    );
    ui.pump(Duration::ZERO).unwrap();
    assert_eq!(ui.tree.focused(), Some(editor));
    assert_eq!(ring_width(&ui, editor), 2.0);
}
