use fret_a11y::accesskit::{Action, Live, Role};
use fret_base::{Collection, WriteIssue};
use fret_core::{
    ChangeSource, InputEvent, KeyCode, NavDirection, NodeId, PointerButton, PointerId, UiAction,
    Utf16Range, input::PointerPhase, layout::Direction, semantics::SemanticsRole,
};
use fret_data::{UiValue, frame::SettlementOutcome};
use fret_test::{Finder, FretTester};

use super::{
    Projection, accept, center, commit, control, focus, frame, mount, one, part, press, reject, set,
};

const COMBOBOX: &str = r#"@fret(1)

import { light } from "@fret_ui/app/themes/light.fret"

import "@fret_ui/app/components/combobox.fret" as app

extern picked: RowKey?

extern replaced: Bool

export component Main() {
    col(w: 100%, h: 100%, pad: 16px) {
        app::Combobox(
            value <=> picked,
            label: "Species",
            items: replaced ? [
            { id: 3u64, label: "Cedar" }, { id: 4u64, label: "Dogwood" },
        ] : [
            { id: 5u64, label: "First", disabled: true },
            { id: 1u64, label: "Aster" }, { id: 2u64, label: "Birch" },
            { id: 6u64, label: "Last", disabled: true },
        ],
        )
    }
}
"#;

const TAGS: &str = r#"@fret(1)

import { light } from "@fret_ui/app/themes/light.fret"

import "@fret_ui/app/components/combobox.fret" as app

extern picked: List<RowKey>

export component Main() {
    col(w: 100%, h: 100%, pad: 16px) {
        app::TagInput(value <=> picked, items: [{ id: 1u64, label: "Aster" }, { id: 2u64, label: "Birch" }, { id: 3u64, label: "Cedar" }])
    }
}
"#;

fn collection(ui: &FretTester, part: NodeId) -> &Collection {
    ui.base
        .collection(ui.base.part_owner(part).unwrap().control)
        .unwrap()
}

#[track_caller]
fn option(ui: &FretTester, label: &str) -> NodeId {
    one(
        ui,
        Finder::Role(SemanticsRole::Option).and(Finder::Label(label)),
    )
}

#[track_caller]
fn active(ui: &FretTester, editor: NodeId, expected: Option<NodeId>) {
    assert_eq!(ui.tree.focused(), Some(editor));
    assert_eq!(
        ui.tree.semantic_node(editor).unwrap().active_descendant,
        expected
    );
    let native = Projection::new(ui);
    assert_eq!(native.update.focus, native.id(editor));
    assert_eq!(
        native.node(editor).active_descendant(),
        expected.map(|id| native.id(id))
    );
}

fn begin_preedit(ui: &mut FretTester, editor: NodeId) {
    assert!(
        ui.dispatch(InputEvent::ImePreedit {
            text: "🌿葉".into(),
            selection_utf16: Some(Utf16Range::new(2, 3)),
        })
        .consumed
    );
    frame(ui);
    check_preedit(ui, editor);
}

fn check_preedit(ui: &FretTester, editor: NodeId) {
    assert_eq!(
        ui.tree.marked_range_utf16(editor),
        Some(Utf16Range::new(0, 3))
    );
    assert_eq!(
        ui.tree.selected_range_utf16(editor),
        Some(Utf16Range::new(2, 3))
    );
    assert_eq!(ui.tree.text_edit(editor).unwrap().draft(), "🌿葉");
    assert_eq!(collection(ui, editor).inline_input_value(), "🌿葉");
    assert_eq!(collection(ui, editor).filter_query(), "");
}

fn open_combo(ui: &mut FretTester) -> NodeId {
    let trigger = part(ui, "combobox", "trigger");
    Projection::new(ui).invoke(ui, trigger);
    let editor = part(ui, "combobox", "input");
    assert_eq!(ui.tree.focused(), Some(editor));
    assert!(ui.tree.layers().contains(part(ui, "combobox", "content")));
    editor
}

#[test]
fn combobox_late_receipt_during_ime_keeps_the_popup_editor_and_commit_token() {
    let mut ui = mount(
        COMBOBOX,
        &[("picked", UiValue::Null), ("replaced", false.into())],
    );
    let editor = open_combo(&mut ui);
    let aster = option(&ui, "Aster");
    active(&ui, editor, Some(aster));
    assert!(press(&mut ui, KeyCode::Enter).consumed);
    let write = commit(&mut ui, "picked", UiValue::U64(1));
    assert_eq!(control(&ui, "combobox").accepted_value(), &UiValue::Null);

    begin_preedit(&mut ui, editor);
    let token = ui.tree.capture_ime_commit(editor).unwrap();
    assert!(press(&mut ui, KeyCode::Enter).consumed);
    assert!(ui.take_output().actions.is_empty());
    accept(&mut ui, &write, UiValue::U64(1));
    check_preedit(&ui, editor);
    assert_eq!(ui.tree.capture_ime_commit(editor), Some(token));
    active(&ui, editor, Some(aster));
    assert_eq!(Projection::new(&ui).node(aster).is_selected(), Some(true));

    assert!(ui.dispatch(InputEvent::TextCommit("Birch".into())).consumed);
    frame(&mut ui);
    active(&ui, editor, Some(option(&ui, "Birch")));
    assert_eq!(collection(&ui, editor).filter_query(), "Birch");
    assert_eq!(ui.tree.marked_range_utf16(editor), None);
    assert_eq!(control(&ui, "combobox").accepted_value(), &UiValue::U64(1));
    assert!(ui.take_output().actions.is_empty());
}

#[test]
fn tag_input_late_receipt_adds_a_chip_without_replacing_ime_preedit() {
    let existing = UiValue::List([UiValue::U64(2)].into());
    let picked = UiValue::List([UiValue::U64(2), UiValue::U64(1)].into());
    let mut ui = mount(TAGS, &[("picked", existing.clone())]);
    let editor = part(&ui, "combobox", "input");
    focus(&mut ui, editor);
    assert!(press(&mut ui, KeyCode::Arrow(NavDirection::Down)).consumed);
    let aster = option(&ui, "Aster");
    Projection::new(&ui).invoke(&mut ui, aster);
    let write = commit(&mut ui, "picked", picked.clone());
    assert_eq!(control(&ui, "combobox").accepted_value(), &existing);

    focus(&mut ui, editor);
    begin_preedit(&mut ui, editor);
    let token = ui.tree.capture_ime_commit(editor).unwrap();
    accept(&mut ui, &write, picked.clone());
    check_preedit(&ui, editor);
    assert_eq!(ui.tree.capture_ime_commit(editor), Some(token));
    let remove = one(
        &ui,
        Finder::Role(SemanticsRole::Button).and(Finder::Label("Remove Aster")),
    );
    let native = Projection::new(&ui);
    assert!(native.node(remove).supports_action(Action::Click));
    assert_eq!(native.update.focus, native.id(editor));
    assert_eq!(native.node(aster).is_selected(), Some(true));
    assert!(ui.dispatch(InputEvent::TextCommit("Cedar".into())).consumed);
    frame(&mut ui);
    active(&ui, editor, Some(option(&ui, "Cedar")));
    assert_eq!(control(&ui, "combobox").accepted_value(), &picked);
    assert!(ui.take_output().actions.is_empty());
}

#[test]
fn controlled_combobox_remembers_the_opening_arrow_across_a_delayed_receipt() {
    let source = COMBOBOX
        .replace(
            "extern replaced: Bool",
            "extern replaced: Bool\nextern shown: Bool?",
        )
        .replace(
            "app::Combobox(
",
            "app::Combobox(open <=> shown,
",
        );
    for (opening, ignored, expected) in [
        (NavDirection::Up, NavDirection::Down, "Birch"),
        (NavDirection::Down, NavDirection::Up, "Aster"),
    ] {
        let mut ui = mount(
            &source,
            &[
                ("picked", UiValue::Null),
                ("replaced", false.into()),
                ("shown", false.into()),
            ],
        );
        let trigger = part(&ui, "combobox", "trigger");
        let panel = part(&ui, "combobox", "content");
        focus(&mut ui, trigger);
        let stroke = |direction| {
            fret_core::KeyStroke::logical(KeyCode::Arrow(direction), Default::default())
        };
        // Both inputs arrive before the next frame and the host answers on a later one.
        for direction in [opening, ignored] {
            ui.dispatch(InputEvent::KeyDown {
                stroke: stroke(direction),
                repeat: false,
            });
            ui.dispatch(InputEvent::KeyUp {
                stroke: stroke(direction),
            });
        }
        frame(&mut ui);
        let request = commit(&mut ui, "shown", true.into());
        let UiAction::SetPath {
            source,
            tx,
            source_kind: ChangeSource::Keyboard,
            ..
        } = request
        else {
            panic!("controlled open must originate from keyboard navigation");
        };
        assert!(!ui.tree.layers().contains(panel));
        assert_eq!(ui.tree.focused(), Some(trigger));
        let path = ui.store.path("shown");
        assert!(ui.store.set(path, true.into()));
        let revision = ui.store.revision(path).unwrap();
        assert!(ui.base.settle_collection_open_request(
            &ui.tree,
            ui.tree.occupant_id(source).unwrap(),
            tx,
            SettlementOutcome::Applied { revision },
        ));
        frame(&mut ui);
        assert!(ui.tree.layers().contains(panel));
        active(
            &ui,
            part(&ui, "combobox", "input"),
            Some(option(&ui, expected)),
        );
        assert!(ui.take_output().actions.is_empty());
    }
}

#[test]
fn combobox_replaces_remote_rows_mid_preedit_and_commits_only_the_new_query() {
    let mut ui = mount(
        COMBOBOX,
        &[("picked", UiValue::Null), ("replaced", false.into())],
    );
    let editor = open_combo(&mut ui);
    let panel = part(&ui, "combobox", "content");
    let retired = option(&ui, "Aster");
    begin_preedit(&mut ui, editor);
    let token = ui.tree.capture_ime_commit(editor).unwrap();
    set(&mut ui, "replaced", true);
    assert!(ui.tree.kind(retired).is_none());
    check_preedit(&ui, editor);
    assert_eq!(ui.tree.capture_ime_commit(editor), Some(token));
    assert_eq!(ui.tree.focused(), Some(editor));
    assert!(ui.take_output().actions.is_empty());

    assert!(
        ui.dispatch(InputEvent::TextCommit("Dogwood".into()))
            .consumed
    );
    frame(&mut ui);
    let dogwood = option(&ui, "Dogwood");
    active(&ui, editor, Some(dogwood));
    assert_eq!(collection(&ui, editor).filter_query(), "Dogwood");
    assert_eq!(ui.tree.marked_range_utf16(editor), None);
    Projection::new(&ui).invoke(&mut ui, dogwood);
    let write = commit(&mut ui, "picked", UiValue::U64(4));
    accept(&mut ui, &write, UiValue::U64(4));
    ui.pump_until_settled().unwrap();
    assert!(!ui.tree.layers().contains(panel));
    assert_eq!(ui.tree.focused(), Some(part(&ui, "combobox", "trigger")));
}

#[test]
fn combobox_enter_neither_selects_nor_reannounces_empty_or_disabled_results() {
    for (query, result_count) in [
        ("zzq", "0 results available"),
        ("First", "1 result available"),
    ] {
        let mut ui = mount(
            COMBOBOX,
            &[("picked", UiValue::Null), ("replaced", false.into())],
        );
        let editor = open_combo(&mut ui);
        let mut announcements = ui.tree.subscribe_a11y_announcements(ui.root());
        assert!(ui.dispatch(InputEvent::TextCommit(query.into())).consumed);
        frame(&mut ui);
        let messages = announcements.pull(&ui.tree);
        assert_eq!(messages.len(), 1, "query {query}");
        assert_eq!(messages[0].text, result_count);
        active(&ui, editor, None);
        let native = Projection::new(&ui);
        if query == "zzq" {
            let empty = native.node(part(&ui, "combobox", "empty"));
            assert_eq!(
                (empty.role(), empty.live()),
                (Role::Status, Some(Live::Polite))
            );
        } else {
            let disabled = native.node(option(&ui, "First"));
            assert!(disabled.is_disabled());
            assert!(!disabled.supports_action(Action::Click));
        }
        press(&mut ui, KeyCode::Enter);
        assert!(ui.tree.layers().contains(part(&ui, "combobox", "content")));
        active(&ui, editor, None);
        assert!(announcements.pull(&ui.tree).is_empty());
        assert!(ui.take_output().actions.is_empty());
        assert_eq!(control(&ui, "combobox").accepted_value(), &UiValue::Null);
    }
}

#[test]
fn rtl_autocomplete_preserves_string_commits_and_ime_across_host_receipts() {
    let mut ui = mount(
        r#"@fret(1)

import { light } from "@fret_ui/app/themes/light.fret"

import { Autocomplete } from "@fret_ui/app/components/combobox.fret"

extern picked: String

export component Main() {
    col(w: 100%, h: 100%, pad: 16px) {
        Autocomplete(
            value <=> picked,
            label: "Species",
            options: [
                { id: 1u64, label: "Aster", value: "Aster" },
                { id: 2u64, label: "Birch", value: "Birch", disabled: true },
            ],
        )
    }
}
"#,
        &[("picked", "".into())],
    );
    ui.store.set_system_locale(Some("ar"), Direction::Rtl);
    frame(&mut ui);
    let editor = part(&ui, "autocomplete", "input");
    let popup = part(&ui, "autocomplete", "content");
    press(&mut ui, KeyCode::Tab);
    assert_eq!(ui.tree.focused(), Some(editor));
    assert!(ui.tree.resolved_layout_direction(editor).is_rtl());
    assert!(press(&mut ui, KeyCode::Arrow(NavDirection::Down)).consumed);
    let aster = option(&ui, "Aster");
    let birch = option(&ui, "Birch");
    let native = Projection::new(&ui);
    assert!(native.node(birch).is_disabled());
    assert!(!native.node(birch).supports_action(Action::Click));
    active(&ui, editor, Some(aster));
    let click = |ui: &mut FretTester, target| {
        let point = center(ui, target);
        for phase in [
            PointerPhase::Move([0.0; 2]),
            PointerPhase::Down(PointerButton::Primary),
            PointerPhase::Up(PointerButton::Primary),
        ] {
            ui.dispatch(phase.at(PointerId::Mouse, point));
        }
        frame(ui);
    };
    click(&mut ui, birch);
    assert!(ui.take_output().actions.is_empty());
    active(&ui, editor, Some(aster));

    for accepted in [false, true] {
        click(&mut ui, aster);
        let write = commit(&mut ui, "picked", UiValue::from("Aster"));
        assert!(matches!(
            write,
            UiAction::SetPath {
                source_kind: ChangeSource::Mouse,
                ..
            }
        ));
        assert_eq!(
            control(&ui, "autocomplete").accepted_value().as_str(),
            Some("")
        );
        begin_preedit(&mut ui, editor);
        let token = ui.tree.capture_ime_commit(editor).unwrap();
        assert!(press(&mut ui, KeyCode::Enter).consumed);
        assert!(ui.take_output().actions.is_empty());
        active(&ui, editor, Some(aster));
        if accepted {
            accept(&mut ui, &write, UiValue::from("Aster"));
            assert_eq!(
                control(&ui, "autocomplete").accepted_value(),
                &UiValue::from("Aster")
            );
        } else {
            reject(&mut ui, &write);
            assert!(matches!(
                control(&ui, "autocomplete").issue(),
                Some(WriteIssue::Rejected(_))
            ));
            assert_eq!(
                control(&ui, "autocomplete").accepted_value().as_str(),
                Some("")
            );
        }
        assert!(ui.tree.layers().contains(popup));
        active(&ui, editor, Some(aster));
        assert_eq!(
            Projection::new(&ui).node(aster).is_selected(),
            Some(accepted)
        );
        check_preedit(&ui, editor);
        assert_eq!(ui.tree.capture_ime_commit(editor), Some(token));
        assert!(
            ui.dispatch(InputEvent::ImePreedit {
                text: "".into(),
                selection_utf16: None
            })
            .consumed
        );
        frame(&mut ui);
        assert_eq!(ui.tree.marked_range_utf16(editor), None);
        assert!(ui.take_output().actions.is_empty());
    }

    assert!(
        ui.dispatch(InputEvent::TextCommit("Local draft".into()))
            .consumed
    );
    frame(&mut ui);
    active(&ui, editor, None);
    assert_eq!(collection(&ui, editor).filter_query(), "Local draft");
    assert!(press(&mut ui, KeyCode::Enter).consumed);
    let write = commit(&mut ui, "picked", "Local draft".into());
    assert!(matches!(
        write,
        UiAction::SetPath {
            source_kind: ChangeSource::Keyboard,
            ..
        }
    ));
    frame(&mut ui);
    active(&ui, editor, None);
    assert_eq!(
        control(&ui, "autocomplete").accepted_value(),
        &UiValue::from("Aster")
    );
    accept(&mut ui, &write, "Local draft".into());
    ui.pump_until_settled().unwrap();
    active(&ui, editor, None);
    assert_eq!(
        control(&ui, "autocomplete").accepted_value().as_str(),
        Some("Local draft")
    );
    assert_eq!(ui.tree.text_edit(editor).unwrap().draft(), "Local draft");
    assert!(!ui.tree.layers().contains(popup));
    assert!(ui.take_output().actions.is_empty());
}

const SELECT: &str = r#"@fret(1)

import { light } from "@fret_ui/app/themes/light.fret"

import "@fret_ui/app/components/select.fret" as app

extern picked: RowKey?

extern locked: Bool

export component Main() {
    col(w: 100%, h: 100%, pad: 16px) {
        app::Select(
            value <=> picked,
            label: "Species",
            options: [
            { id: 1u64, label: "Aster" }, { id: 2u64, label: "Birch", disabled: locked },
            { id: 3u64, label: "Cedar" },
        ],
        )
    }
}
"#;

#[test]
fn select_keeps_a_disabled_selection_and_its_checkmark_while_navigation_skips_it() {
    let mut ui = mount(
        SELECT,
        &[("picked", UiValue::U64(2)), ("locked", false.into())],
    );
    let trigger = part(&ui, "select", "trigger");
    Projection::new(&ui).invoke(&mut ui, trigger);
    let birch = option(&ui, "Birch");
    let aster = option(&ui, "Aster");
    let cedar = option(&ui, "Cedar");
    active(&ui, trigger, Some(birch));
    let contents = ui.tree.children(birch).to_vec();
    let aster_contents = ui.tree.children(aster).to_vec();
    assert_eq!(
        contents.len(),
        2,
        "selected option renders its label and checkmark container"
    );
    assert_eq!(
        aster_contents.len(),
        2,
        "unselected option keeps stable label + checkmark structure without DOM churn"
    );
    let birch_check = contents[1];
    let aster_check = aster_contents[1];
    assert!(
        ui.tree
            .pseudo_state(birch)
            .contains(fret_core::PseudoState::SELECTED)
    );
    assert_eq!(ui.tree.style(birch_check).unwrap().opacity, 1.0);
    assert!(
        !ui.tree
            .pseudo_state(aster)
            .contains(fret_core::PseudoState::SELECTED)
    );
    assert_eq!(ui.tree.style(aster_check).unwrap().opacity, 0.0);

    set(&mut ui, "locked", true);
    assert!(
        ui.tree.is_painted(birch),
        "disabling the selected row hid it: row={:?}, trigger={:?}, overlay={:?}",
        ui.tree.semantic_flags(birch),
        ui.tree.semantic_flags(trigger),
        collection(&ui, trigger).open_state(&ui.tree)
    );
    let found = Finder::Role(SemanticsRole::Option)
        .and(Finder::Label("Birch"))
        .find(&ui.snapshot());
    assert_eq!(
        found,
        [birch],
        "selected option semantics after the change: {:?}",
        ui.tree.semantic_node(birch)
    );
    assert_eq!(ui.tree.children(birch), contents);
    assert!(
        ui.tree
            .pseudo_state(birch)
            .contains(fret_core::PseudoState::SELECTED)
    );
    assert_eq!(ui.tree.style(birch_check).unwrap().opacity, 1.0);
    let native = Projection::new(&ui);
    assert_eq!(native.node(birch).is_selected(), Some(true));
    assert!(native.node(birch).is_disabled());
    assert!(!native.node(birch).supports_action(Action::Click));
    assert_eq!(ui.tree.state_attr(birch, "data-selected"), Some("true"));
    assert!(
        matches!(ui.tree.text_content(part(&ui, "select", "value_label")), Some(fret_core::text::TextContent::Plain(text)) if text == "Birch")
    );
    press(&mut ui, KeyCode::Home);
    active(&ui, trigger, Some(aster));
    press(&mut ui, KeyCode::Arrow(NavDirection::Down));
    active(&ui, trigger, Some(cedar));
    assert!(ui.take_output().actions.is_empty());

    set(&mut ui, "locked", false);
    press(&mut ui, KeyCode::Arrow(NavDirection::Up));
    active(&ui, trigger, Some(birch));
    assert!(
        Projection::new(&ui)
            .node(birch)
            .supports_action(Action::Click)
    );
    assert_eq!(control(&ui, "select").accepted_value(), &UiValue::U64(2));
}

// The official Select has no close_on_select parameter. The Base port is exercised directly.
const PERSISTENT_SELECT: &str = r#"@fret(1)

extern picked: String?

export component Main() {
    col(w: 100%, h: 100%, pad: 16px) {
        select(value <=> picked, close_on_select: false) {
            button(a11y_label: "Species", w: 160px, h: 28px) as part trigger
            col(w: 160px) as part content {
                text("Aster", item_key: "aster", h: 28px) as part option
                text("Birch", item_key: "birch", h: 28px) as part option
            }
        }
    }
}
"#;

#[test]
fn select_keep_open_preserves_authority_on_same_value_veto_and_acceptance() {
    let mut ui = mount(PERSISTENT_SELECT, &[("picked", "aster".into())]);
    let trigger = part(&ui, "select", "trigger");
    let panel = part(&ui, "select", "content");
    focus(&mut ui, trigger);
    press(&mut ui, KeyCode::Enter);
    let aster = option(&ui, "Aster");
    let birch = option(&ui, "Birch");
    press(&mut ui, KeyCode::Enter);
    assert!(ui.take_output().actions.is_empty());
    active(&ui, trigger, Some(aster));
    press(&mut ui, KeyCode::Arrow(NavDirection::Down));
    press(&mut ui, KeyCode::Enter);
    let veto = commit(&mut ui, "picked", "birch".into());
    reject(&mut ui, &veto);
    assert!(matches!(
        control(&ui, "select").issue(),
        Some(WriteIssue::Rejected(_))
    ));
    active(&ui, trigger, Some(birch));
    let native = Projection::new(&ui);
    assert_eq!(native.node(aster).is_selected(), Some(true));
    assert_eq!(native.node(birch).is_selected(), Some(false));

    press(&mut ui, KeyCode::Enter);
    let approved = commit(&mut ui, "picked", "birch".into());
    accept(&mut ui, &approved, "birch".into());
    assert!(ui.tree.layers().contains(panel));
    active(&ui, trigger, Some(birch));
    let native = Projection::new(&ui);
    assert_eq!(native.node(aster).is_selected(), Some(false));
    assert_eq!(native.node(birch).is_selected(), Some(true));
    press(&mut ui, KeyCode::Enter);
    assert!(ui.take_output().actions.is_empty());
    assert!(ui.tree.layers().contains(panel));
}
