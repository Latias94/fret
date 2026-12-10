#![cfg(not(target_arch = "wasm32"))]

use std::time::Duration;

use super::{ExpectedWrite, accept_write, mount_registry_fixture};
use fret_a11y::{
    Accessibility, GraftTarget,
    accesskit::{self, Action, Live, Orientation, Role, Toggled, TreeId, TreeUpdate},
};
use fret_core::{
    ChangeReason, ChangeSource, InputEvent, KeyCode, KeyStroke, NodeId, UiAction, UiValue,
    input::{Modifiers, NavDirection, PointerButton, PointerId, PointerPhase},
    semantics::SemanticsRole,
    text::TextLayoutCache,
};
use fret_data::DataStore;
use fret_test::{Finder, FretTester, check_a11y_invariants};

fn mount(store: DataStore, body: &str) -> FretTester {
    let source = format!(
        r#"
        @fret(1)

        import "@fret-ui/app/index.fret"
        import "@fret-ui/app/themes/light.fret"
        action password_submit() = "password.submit"
        extern selected: String?
        extern query: String
        extern notes: String
        extern dialog_open: Bool = "open"
        extern readonly progress: Number?
        template Main {{
            {body}
        }}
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

#[track_caller]
pub(super) fn access_id(bridge: &Accessibility, id: NodeId) -> accesskit::NodeId {
    bridge.published_id(id).expect("published AccessKit ID")
}

pub(super) fn published<'a>(
    update: &'a TreeUpdate,
    bridge: &Accessibility,
    id: NodeId,
) -> &'a accesskit::Node {
    let id = access_id(bridge, id);
    update
        .nodes
        .iter()
        .find_map(|(key, node)| (*key == id).then_some(node))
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
        box {
            flex-direction: "column"
            button &before {
                key: "before"
                value: "Before"
            }
            RadioGroup(items: options, selected <=> selected, orientation: axis, label: "Quality")
            button &after {
                key: "after"
                value: "After"
            }
            box &pressed_color {
                key: "pressed_color"
                bg: $(accent.subtle)
            }
        }
        "#,
    );
    let group = one(&ui, Finder::Key("radio_options"));
    let label = one(&ui, Finder::Key("radio_group_label"));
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
    assert_eq!(ring_width(&ui, high), 3.0);

    let mut a11y = bridge();
    let initial = project(&mut a11y, &ui);
    let group_node = published(&initial, &a11y, group);
    assert_eq!(group_node.role(), Role::RadioGroup);
    assert_eq!(group_node.orientation(), Some(Orientation::Vertical));
    assert_eq!(group_node.labelled_by(), [access_id(&a11y, label)]);
    assert_eq!(
        published(&initial, &a11y, high).toggled(),
        Some(Toggled::True)
    );
    assert!(published(&initial, &a11y, disabled).is_disabled());

    key(
        &mut ui,
        KeyCode::Arrow(NavDirection::Up),
        Modifiers::default(),
    );
    assert_eq!(ui.tree.focused(), Some(draft));
    accept_write(
        &mut ui,
        group,
        selected,
        "draft",
        ExpectedWrite::Base("high".into()),
        (ChangeSource::Keyboard, ChangeReason::StepKey),
    );
    assert_eq!(
        ui.store.get(selected).and_then(UiValue::as_str),
        Some("draft")
    );
    let updated = project(&mut a11y, &ui);
    assert_eq!(updated.focus, access_id(&a11y, draft));
    assert_eq!(
        published(&updated, &a11y, draft).toggled(),
        Some(Toggled::True)
    );
    assert_eq!(
        published(&updated, &a11y, high).toggled(),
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
    accept_write(
        &mut ui,
        group,
        selected,
        "high",
        ExpectedWrite::Base("draft".into()),
        (ChangeSource::Keyboard, ChangeReason::StepKey),
    );

    let pressed = one(&ui, Finder::Key("pressed_color"));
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
        r#"PasswordInput(label: "Preview password", error: "Password is required", show_submit: true) { on submit => emit password_submit() }"#,
    );
    let input = one(&ui, Finder::Role(SemanticsRole::TextInput));
    let button = one(&ui, Finder::Key("password_submit"));
    let label = one(&ui, Finder::Key("field_label"));
    let error = one(&ui, Finder::Key("field_hint"));
    let error_message = one(&ui, Finder::Key("field_error"));
    assert!(ui.tree.set_focus_in(ui.root(), input));
    assert!(ui.dispatch(InputEvent::TextCommit(SECRET.into())).consumed);
    assert!(ui.tree.set_text_selection_utf16(input, [0, SECRET.len()]));
    assert_eq!(ui.tree.copy_selection(ui.root()), None);

    let mut a11y = bridge();
    let update = project(&mut a11y, &ui);
    let editor = published(&update, &a11y, input);
    assert_eq!(editor.role(), Role::PasswordInput);
    assert_eq!(editor.labelled_by(), [access_id(&a11y, label)]);
    assert_eq!(
        editor.described_by(),
        [access_id(&a11y, error), access_id(&a11y, error_message)]
    );
    assert_eq!(published(&update, &a11y, error_message).role(), Role::Alert);
    assert_eq!(
        published(&update, &a11y, label).value(),
        Some("Preview password")
    );
    assert_eq!(
        published(&update, &a11y, error).value(),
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
    ui.click(&Finder::Key("password_submit"), true).unwrap();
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
    let mut ui = mount(store, r#"SearchInput(query <=> query, match_count: 2)"#);
    let input = one(&ui, Finder::Key("search_input"));
    let clear = one(&ui, Finder::Key("search_clear"));
    let count = one(&ui, Finder::Key("search_match_count"));
    let mut a11y = bridge();
    let update = project(&mut a11y, &ui);
    assert!(published(&update, &a11y, clear).supports_action(Action::Click));
    let count = published(&update, &a11y, count);
    assert_eq!(count.role(), Role::Status);
    assert_eq!(count.live(), Some(Live::Polite));

    ui.click(&Finder::Key("search_clear_hit"), true).unwrap();
    assert_eq!(ui.tree.focused(), Some(input));
    assert_eq!(ui.tree.text_edit(input).unwrap().draft(), "");
    assert_eq!(ui.store.get(query).and_then(UiValue::as_str), Some("png"));
    accept_write(
        &mut ui,
        input,
        query,
        "",
        ExpectedWrite::Native,
        (ChangeSource::Mouse, ChangeReason::Typing),
    );
    assert_eq!(ui.tree.focused(), Some(input));
    assert!(Finder::Key("search_clear").find(&ui.snapshot()).is_empty());
    assert!(ui.dispatch(InputEvent::TextCommit("jpeg".into())).consumed);
    accept_write(
        &mut ui,
        input,
        query,
        "jpeg",
        ExpectedWrite::Native,
        (ChangeSource::Keyboard, ChangeReason::Typing),
    );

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
    accept_write(
        &mut ui,
        input,
        query,
        "",
        ExpectedWrite::Native,
        (ChangeSource::Keyboard, ChangeReason::Typing),
    );
    assert_eq!(ui.tree.focused(), Some(input));
    assert_eq!(ui.tree.text_edit(input).unwrap().draft(), "");
    key(&mut ui, KeyCode::Escape, Modifiers::default());
    assert!(ui.take_output().actions.is_empty());

    assert!(
        ui.dispatch(InputEvent::KeyDown {
            stroke: KeyStroke::logical(KeyCode::Character("w".into()), Modifiers::default()),
            repeat: false,
        })
        .accepts_text
    );
    assert!(ui.dispatch(InputEvent::TextCommit("webp".into())).consumed);
    accept_write(
        &mut ui,
        input,
        query,
        "webp",
        ExpectedWrite::Native,
        (ChangeSource::Keyboard, ChangeReason::Typing),
    );
    let clear = one(&ui, Finder::Key("search_clear"));
    key(&mut ui, KeyCode::Tab, Modifiers::default());
    assert_eq!(ui.tree.focused(), Some(clear));
    key(&mut ui, KeyCode::Enter, Modifiers::default());
    assert_eq!(ui.tree.focused(), Some(input));
    accept_write(
        &mut ui,
        input,
        query,
        "",
        ExpectedWrite::Native,
        (ChangeSource::Keyboard, ChangeReason::Typing),
    );
}

#[test]
fn search_clear_pointer_cancel_preserves_preedit_and_keyboard_space_clears() {
    let mut store = DataStore::new();
    let query = store.path("query");
    assert!(store.set(query, "png".into()));
    let mut ui = mount(
        store,
        r#"SearchInput(query <=> query) { root { width: 240px } }"#,
    );
    let input = one(&ui, Finder::Key("search_input"));
    assert!(ui.tree.set_focus_in(ui.root(), input));
    let clear = one(&ui, Finder::Key("search_clear"));
    let hit = one(&ui, Finder::Key("search_clear_hit"));
    let bounds = ui.tree.visual_bounds(clear).unwrap();
    let point = [
        bounds.x + bounds.width / 2.0,
        bounds.y + bounds.height / 2.0,
    ];
    assert!(
        ui.dispatch(InputEvent::ImePreedit {
            text: "中".into(),
            selection_utf16: None,
        })
        .consumed
    );
    let marked = ui.tree.marked_range_utf16(input);
    assert!(marked.is_some());

    assert_eq!(ui.tree.hit_test(ui.root(), point), Some(hit));
    ui.dispatch(PointerPhase::Down(PointerButton::Primary).at(PointerId::Mouse, point));
    assert_eq!(ui.tree.focused(), Some(input));
    assert_eq!(ui.tree.marked_range_utf16(input), marked);
    ui.dispatch(InputEvent::PointerCancel {
        id: PointerId::Mouse,
    });
    assert_eq!(ui.tree.marked_range_utf16(input), marked);
    assert!(ui.take_output().actions.is_empty());

    ui.click(&Finder::Key("search_clear_hit"), true).unwrap();
    assert_eq!(ui.tree.marked_range_utf16(input), marked);
    assert!(ui.take_output().actions.is_empty());
    key(&mut ui, KeyCode::Escape, Modifiers::default());
    assert_eq!(ui.tree.marked_range_utf16(input), None);
    assert_eq!(ui.tree.text_edit(input).unwrap().draft(), "png");

    key(&mut ui, KeyCode::Tab, Modifiers::default());
    assert_eq!(ui.tree.focused(), Some(clear));
    let stroke = KeyStroke::logical(KeyCode::Space, Modifiers::default());
    ui.dispatch(InputEvent::KeyDown {
        stroke: stroke.clone(),
        repeat: false,
    });
    ui.dispatch(InputEvent::KeyUp { stroke });
    accept_write(
        &mut ui,
        input,
        query,
        "",
        ExpectedWrite::Native,
        (ChangeSource::Keyboard, ChangeReason::Typing),
    );
    assert_eq!(ui.tree.focused(), Some(input));
}

#[test]
fn confirm_dialog_projects_an_alert_dialog_and_default_cancel_writes_closed() {
    let mut store = DataStore::new();
    let open = store.path("open");
    assert!(store.set(open, true.into()));
    let mut ui = mount(
        store,
        r#"ConfirmDialog(open <=> dialog_open, title: "Clear notes?")"#,
    );
    settle(&mut ui);
    let panel = one(&ui, Finder::Key("dialog_panel"));
    let controller = one(&ui, Finder::Key("confirm_dialog"));
    let cancel = one(&ui, Finder::Key("confirm_dialog_cancel"));
    let mut a11y = bridge();
    let update = project(&mut a11y, &ui);
    let dialog = published(&update, &a11y, panel);
    assert_eq!(dialog.role(), Role::AlertDialog);
    assert!(dialog.is_modal());
    assert!(dialog.described_by().is_empty());
    assert!(
        Finder::Key("dialog_description")
            .find(&ui.snapshot())
            .is_empty()
    );
    assert_eq!(ui.tree.focused(), Some(cancel));
    ui.click(&Finder::Key("confirm_dialog_cancel"), true)
        .unwrap();
    accept_write(
        &mut ui,
        controller,
        open,
        false,
        ExpectedWrite::Base(true.into()),
        (ChangeSource::Mouse, ChangeReason::TriggerToggle),
    );
    settle(&mut ui);
    assert_eq!(ui.store.get(open).and_then(UiValue::as_bool), Some(false));
    assert!(
        ui.tree
            .surface_layers(ui.root())
            .all(|layer| layer.root != panel)
    );
}

#[test]
fn alert_dialog_omits_redundant_description_and_keeps_distinct_copy() {
    for (description, expected) in [
        ("", false),
        ("Clear notes?", false),
        ("This removes all notes.", true),
    ] {
        let mut store = DataStore::new();
        let open = store.path("open");
        assert!(store.set(open, true.into()));
        let ui = mount(
            store,
            &format!(
                r#"AlertDialog(open <=> dialog_open, title: "Clear notes?", description: {description:?})"#
            ),
        );
        let panel = one(&ui, Finder::Role(SemanticsRole::AlertDialog));
        let mut a11y = bridge();
        let update = project(&mut a11y, &ui);
        let dialog = published(&update, &a11y, panel);
        assert_eq!(dialog.labelled_by().len(), 1);
        assert_eq!(dialog.described_by().len(), usize::from(expected));
        assert_eq!(
            Finder::Key("alert_dialog_description")
                .find(&ui.snapshot())
                .len(),
            usize::from(expected)
        );
    }
}

#[test]
fn spark_and_capacity_meters_publish_normalized_percentages() {
    let mut ui = mount(
        DataStore::new(),
        r#"
        col {
            SparkBar(label: "Throughput", value: 50, max: 50)
            CapacityMeter(label: "Storage", value: 50, max: 50)
            CapacityMeter(label: "Partial", value: 10, max: 50)
            SparkBar(label: "Unavailable", value: 50, max: 0, value_text: "No capacity")
        }
        "#,
    );
    settle(&mut ui);
    let mut a11y = bridge();
    let update = project(&mut a11y, &ui);
    for (label, percent, reading) in [
        ("Throughput", 100.0, "100%"),
        ("Storage", 100.0, "100%"),
        ("Partial", 20.0, "20%"),
        ("Unavailable", 0.0, "No capacity"),
    ] {
        let id = one(
            &ui,
            Finder::Label(label).and(Finder::Role(SemanticsRole::Meter)),
        );
        let meter = published(&update, &a11y, id);
        assert_eq!(meter.numeric_value(), Some(percent));
        assert_eq!(meter.min_numeric_value(), Some(0.0));
        assert_eq!(meter.max_numeric_value(), Some(100.0));
        assert_eq!(meter.value(), Some(reading));
        assert!(ui.snapshot().nodes.iter().any(|node| matches!(
            ui.tree.kind(node.id),
            Some(fret_core::NodeKind::Text(value)) if value == reading
        )));
    }
}

#[test]
fn progress_and_alerts_publish_numeric_values_and_explicit_live_priority() {
    let mut store = DataStore::new();
    let progress = store.path("progress");
    assert!(store.set(progress, 64.into()));
    let mut ui = mount(
        store,
        r#"
        box {
            flex-direction: "column"
            ProgressBar(label: "Export", value: progress)
            Alert(title: "Export rejected", tone: Danger)
            Alert(title: "Export queued", tone: Info)
        }
        "#,
    );
    let bar = one(&ui, Finder::Key("progress_bar"));
    let danger = one(&ui, Finder::Role(SemanticsRole::Alert));
    let info = one(&ui, Finder::Role(SemanticsRole::Status));
    let mut a11y = bridge();
    let update = project(&mut a11y, &ui);
    let determinate = published(&update, &a11y, bar);
    assert_eq!(determinate.role(), Role::ProgressIndicator);
    assert_eq!(determinate.numeric_value(), Some(64.0));
    assert_eq!(determinate.min_numeric_value(), Some(0.0));
    assert_eq!(determinate.max_numeric_value(), Some(100.0));
    assert!(!determinate.supports_action(Action::SetValue));
    assert_eq!(published(&update, &a11y, danger).role(), Role::Alert);
    assert_eq!(
        published(&update, &a11y, danger).live(),
        Some(Live::Assertive)
    );
    assert_eq!(published(&update, &a11y, info).role(), Role::Status);
    assert_eq!(published(&update, &a11y, info).live(), Some(Live::Polite));

    assert!(ui.store.set(progress, UiValue::Null));
    settle(&mut ui);
    let update = project(&mut a11y, &ui);
    let indeterminate = published(&update, &a11y, bar);
    assert_eq!(indeterminate.role(), Role::ProgressIndicator);
    assert_eq!(indeterminate.numeric_value(), None);
    assert_eq!(indeterminate.label(), Some("Export: In progress"));
}

#[test]
fn text_area_commits_on_blur_and_shows_an_outer_ring_for_pointer_and_keyboard_focus() {
    let mut store = DataStore::new();
    let notes = store.path("notes");
    assert!(store.set(notes, "original".into()));
    let mut ui = mount(
        store,
        r#"
        box {
            flex-direction: "column"
            TextArea(value <=> notes, commit: "blur")
            button &after {
                key: "after"
                value: "After"
            }
        }
        "#,
    );
    let editor = one(&ui, Finder::Key("text_area"));
    let frame = one(&ui, Finder::Key("text_area_frame"));
    let after = one(&ui, Finder::Key("after"));
    ui.click(&Finder::Key("text_area"), true).unwrap();
    ui.pump(Duration::ZERO).unwrap();
    assert_eq!(ui.tree.focused(), Some(editor));
    assert_eq!(ring_width(&ui, frame), 3.0);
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
    accept_write(
        &mut ui,
        editor,
        notes,
        "updated\nnotes",
        ExpectedWrite::Native,
        (ChangeSource::Keyboard, ChangeReason::Blur),
    );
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
    assert_eq!(ring_width(&ui, frame), 3.0);
    assert_eq!(ring_width(&ui, editor), 0.0);
}

#[test]
fn date_field_and_date_time_picker_error_text_is_selectable() {
    let source = r#"
        @fret(1)

        import "@fret-ui/app/components/date_field.fret"
        import "@fret-ui/app/components/date_time_picker.fret"
        import "@fret-ui/app/themes/light.fret"
        template Main {
            col {
                DateField(
                    label: "Release date",
                    view: {
                        value: "2026-04-15",
                        separator: "-",
                        segments: [
                            { key: "year", text: "2026", value: 2026, min: 1900, max: 2100, step: 1, active: true },
                            { key: "month", text: "04", value: 4, min: 1, max: 12, step: 1, active: false },
                            { key: "day", text: "15", value: 15, min: 1, max: 31, step: 1, active: false },
                        ],
                        invalid: true,
                        error: "Release date is out of range",
                    },
                )
                DateTimePicker(
                    label: "Publish window",
                    view: {
                        value: "2026-04-15T09:30",
                        draft: null,
                        date: {
                            value: "2026-04-15",
                            separator: "-",
                            segments: [
                                { key: "year", text: "2026", value: 2026, min: 1900, max: 2100, step: 1, active: true },
                                { key: "month", text: "04", value: 4, min: 1, max: 12, step: 1, active: false },
                                { key: "day", text: "15", value: 15, min: 1, max: 31, step: 1, active: false },
                            ],
                            invalid: false,
                            error: null,
                        },
                        time: {
                            value: "09:30",
                            text: "09:30",
                            segments: [
                                { key: "hour", text: "09", value: 9, min: 0, max: 23, step: 1, active: false },
                                { key: "minute", text: "30", value: 30, min: 0, max: 59, step: 1, active: false },
                            ],
                            slots: [],
                        },
                        calendar: { month: "2026-04", label: "April 2026", weekdays: [], rows: [] },
                        invalid: true,
                        error: "Publish window must be in the future",
                    },
                )
            }
        }
    "#;
    let mut ui = mount_registry_fixture(
        "app",
        "Main",
        source.to_owned(),
        (480.0, 420.0),
        DataStore::new(),
    );
    settle(&mut ui);
    let text_node = |expected: &str| {
        let matches: Vec<NodeId> = ui
            .snapshot()
            .nodes
            .iter()
            .filter_map(|node| {
                matches!(
                    ui.tree.kind(node.id),
                    Some(fret_core::NodeKind::Text(content)) if content.as_str() == expected
                )
                .then_some(node.id)
            })
            .collect();
        let [id] = matches.as_slice() else {
            panic!("expected one text node matching {expected:?}, got {matches:?}");
        };
        *id
    };
    let field_error = text_node("Release date is out of range");
    let picker_error = text_node("Publish window must be in the future");
    let field_label = text_node("Release date");
    assert!(
        ui.tree.is_text_selectable(field_error),
        "DateField error text must be directly selectable"
    );
    assert!(
        ui.tree.is_text_selectable(picker_error),
        "DateTimePicker error text must be directly selectable"
    );
    assert!(
        !ui.tree.is_text_selectable(field_label),
        "DateField label should remain non-selectable"
    );
}
