use std::time::Duration;

use fret_base::{WriteOutcome, WriteRejection};
use fret_core::{
    ChangeReason, ChangeSource, EditMode, InputEvent, KeyCode, KeyStroke, Modifiers, NavDirection,
    NodeId, PseudoState, UiAction,
    input::EditPhase,
    layout::Direction,
    semantics::{SemanticsFlags, SemanticsRole},
};
use fret_data::{DataStore, UiValue};
use fret_test::{Finder, FretTester};

use super::{ExpectedWrite, accept_write, mount_registry_fixture, package_fixtures::part};

const SELECT: &str = r#"@fret(1)

import { Select, ChoiceItem } from "@fret_ui/app/components/select.fret"
import { AppTokens } from "@fret_ui/app/themes/light.fret"

theme select_density for AppTokens {
    space {
        xs = 5px
        sm = 13px
        lg = 21px
    }
}

extern chosen: RowKey?

extern readonly presets: List<ChoiceItem>

export component Main() {
    col(w: 200px) @theme(apply: select_density) {
        frame(key: "active_option_border", w: 0px, h: 0px, bg: $AppTokens.border.strong)
        Select(label: "Quality", options: presets, value <=> chosen, max_popup_height: 112)
        button &after(key: "after", w: 80px, h: 24px, a11y_label: "After")
    }
}
"#;

const COMBOBOX: &str = r#"@fret(1)

import { Combobox } from "@fret_ui/app/components/combobox.fret"
import { ChoiceItem } from "@fret_ui/app/components/select.fret"

extern chosen: RowKey?

extern readonly presets: List<ChoiceItem>

export component Main() {
    col(w: 200px) {
        Combobox(label: "Quality", items: presets, value <=> chosen)
    }
}
"#;

fn mount(source: &str, store: DataStore) -> FretTester {
    let mut ui = mount_registry_fixture("app", "Main", source.to_owned(), (260.0, 260.0), store);
    ui.pump(Duration::ZERO).unwrap();
    ui
}

fn set_presets<'a>(store: &mut DataStore, rows: impl IntoIterator<Item = (u64, &'a str, bool)>) {
    let list = rows
        .into_iter()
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
        })
        .collect();
    let path = store.path("presets");
    assert!(store.set(path, UiValue::List(list)));
}

fn option(ui: &FretTester, label: &str) -> NodeId {
    let [id] = Finder::Label(label)
        .and(Finder::Role(SemanticsRole::Option))
        .find(&ui.snapshot())
        .try_into()
        .unwrap_or_else(|_| panic!("missing or duplicate option {label}"));
    id
}

fn key(ui: &mut FretTester, key: KeyCode, modifiers: Modifiers) {
    assert!(
        ui.dispatch(InputEvent::KeyDown {
            stroke: KeyStroke::logical(key, modifiers),
            repeat: false,
        })
        .consumed
    );
}

fn open_select(ui: &mut FretTester) {
    key(ui, KeyCode::Arrow(NavDirection::Down), Modifiers::default());
    ui.pump(Duration::ZERO).unwrap();
    ui.pump(Duration::from_millis(120)).unwrap();
}

#[test]
fn option_checkmarks_follow_the_receipt_before_host_readback() {
    for source in [SELECT, COMBOBOX] {
        let source = source
            .replace(
                "extern chosen: RowKey?",
                "extern chosen: RowKey?\nextern open: Bool?",
            )
            .replace("value <=> chosen", "open <=> open, value <=> chosen");
        let mut store = DataStore::new();
        let open = store.path("open");
        assert!(store.set(open, true.into()));
        let chosen = store.path("chosen");
        assert!(store.set(chosen, 1u64.into()));
        set_presets(&mut store, [(1u64, "Draft", false), (2u64, "High", false)]);
        let mut ui = mount(&source, store);
        ui.pump(Duration::from_millis(120)).unwrap();
        let check = |ui: &FretTester, label| {
            let row = option(ui, label);
            let [_, mark] = ui.tree.children(row).try_into().unwrap();
            mark
        };
        let old = check(&ui, "Draft");
        let new = check(&ui, "High");
        let opacity = |ui: &FretTester, node| ui.tree.style(node).unwrap().opacity;
        assert_eq!((opacity(&ui, old), opacity(&ui, new)), (1.0, 0.0));
        ui.click(
            &Finder::Role(SemanticsRole::Option).and(Finder::Label("High")),
            true,
        )
        .unwrap();
        let output = ui.take_output();
        let write = output
            .actions
            .iter()
            .find(|action| {
                matches!(action, UiAction::SetPath {
            path, phase: EditPhase::Commit, mode: EditMode::Absolute(value), ..
        } if *path == chosen && value.as_u64() == Some(2u64))
            })
            .unwrap();
        let revision = ui.store.revision(chosen).unwrap() + 1;
        assert!(ui.acknowledge_base_write(
            write,
            WriteOutcome::Accepted {
                canonical: 2u64.into(),
                revision,
            }
        ));
        ui.pump(Duration::ZERO).unwrap();
        assert_eq!(ui.store.get(chosen).and_then(UiValue::as_u64), Some(1u64));
        assert_eq!((opacity(&ui, old), opacity(&ui, new)), (0.0, 1.0));
    }
}

fn assert_select_exiting(ui: &FretTester, trigger: NodeId, popup: NodeId) {
    assert!(ui.tree.layers().contains(popup));
    assert!(ui.tree.pseudo_state(popup).contains(PseudoState::EXITING));
    assert_select_closed(ui, trigger, popup);
}

fn assert_select_closed(ui: &FretTester, trigger: NodeId, popup: NodeId) {
    assert!(
        ui.tree
            .semantic_flags(popup)
            .contains(SemanticsFlags::HIDDEN)
    );
    assert!(
        !ui.tree
            .semantic_flags(trigger)
            .contains(SemanticsFlags::EXPANDED)
    );
    assert_eq!(ui.tree.focused(), Some(trigger));
}

#[test]
fn select_aligns_labels_with_custom_density_and_skips_unavailable_options() {
    for (locale, direction) in [("en", Direction::Ltr), ("ar", Direction::Rtl)] {
        let mut store = DataStore::new();
        store.set_system_locale(Some(locale), direction);
        let chosen = store.path("chosen");
        assert!(store.set(chosen, 3u64.into()));
        set_presets(
            &mut store,
            [
                (3u64, "Balanced", false),
                (4u64, "Disabled", true),
                (1u64, "Draft", false),
                (5u64, "Fast", false),
                (6u64, "Slow", false),
                (2u64, "High", false),
            ],
        );
        let mut ui = mount(SELECT, store);
        let trigger = part(&ui, "trigger");
        let caption = part(&ui, "value_label");
        let popup = part(&ui, "content");
        let [viewport] = *ui.tree.children(popup) else {
            panic!("select content must contain its viewport");
        };
        assert!(ui.tree.set_focus_in(ui.root(), trigger));
        open_select(&mut ui);
        let balanced = option(&ui, "Balanced");
        assert_eq!(ui.tree.focused(), Some(trigger));
        assert_eq!(
            ui.tree.semantic_node(trigger).unwrap().active_descendant,
            Some(balanced)
        );
        assert!(ui.tree.scroll_limit(viewport)[1] > 0.0);
        assert_eq!(
            ui.tree.visual_bounds(trigger).unwrap().width,
            ui.tree.layer_placement(popup).unwrap().bounds.width
        );
        let start = |node| {
            let bounds = ui.tree.visual_bounds(node).unwrap();
            match direction {
                Direction::Ltr => bounds.x,
                Direction::Rtl => bounds.x + bounds.width,
            }
        };
        let row_text = ui.tree.children(balanced)[0];
        assert!(
            (start(caption) - start(row_text)).abs() <= 1.0,
            "{direction:?}: trigger label at {}, option label at {}",
            start(caption),
            start(row_text)
        );
        assert_eq!(
            ui.tree.text_content(caption).map(|text| text.as_str()),
            Some("Balanced")
        );
        let disabled = option(&ui, "Disabled");
        assert!(
            ui.tree
                .semantic_flags(disabled)
                .contains(SemanticsFlags::DISABLED)
        );
        let draft = option(&ui, "Draft");
        let border = ui
            .tree
            .find_by_key(ui.root(), "active_option_border")
            .unwrap();
        let expected_border = ui.tree.style(border).unwrap().background;
        let active_border = |ui: &FretTester, node| ui.tree.style(node).unwrap().border_color;
        assert_ne!(active_border(&ui, draft), expected_border);
        key(
            &mut ui,
            KeyCode::Arrow(NavDirection::Down),
            Modifiers::default(),
        );
        assert_eq!(
            ui.tree.semantic_node(trigger).unwrap().active_descendant,
            Some(draft)
        );
        ui.pump(Duration::ZERO).unwrap();
        assert_eq!(active_border(&ui, draft), expected_border);
        key(
            &mut ui,
            KeyCode::Character("h".into()),
            Modifiers::default(),
        );
        let high = option(&ui, "High");
        assert_eq!(
            ui.tree.semantic_node(trigger).unwrap().active_descendant,
            Some(high)
        );
        ui.pump(Duration::ZERO).unwrap();
        assert_ne!(active_border(&ui, draft), expected_border);
        assert_eq!(active_border(&ui, high), expected_border);
        assert_eq!(ui.tree.focused(), Some(trigger));
        assert_eq!(ui.store.get(chosen).and_then(UiValue::as_u64), Some(3u64));
        assert!(ui.tree.scroll_offset(viewport)[1] > 0.0);
        key(&mut ui, KeyCode::Escape, Modifiers::default());
        assert_select_exiting(&ui, trigger, popup);
        open_select(&mut ui);
        assert_eq!(ui.tree.focused(), Some(trigger));
        assert_eq!(
            ui.tree.semantic_node(trigger).unwrap().active_descendant,
            Some(balanced)
        );
        key(&mut ui, KeyCode::Escape, Modifiers::default());
        assert_select_exiting(&ui, trigger, popup);
        ui.pump(Duration::from_millis(120)).unwrap();
        assert!(!ui.tree.layers().contains(popup));
        assert_eq!(ui.tree.focused(), Some(trigger));
        key(&mut ui, KeyCode::Tab, Modifiers::default());
        assert_eq!(
            ui.tree.focused(),
            Some(ui.tree.find_by_key(ui.root(), "after").unwrap())
        );
    }
}

#[test]
fn select_falls_back_when_the_controlled_key_is_disabled_or_removed() {
    let mut store = DataStore::new();
    let chosen = store.path("chosen");
    assert!(store.set(chosen, 2u64.into()));
    let blocked = (7u64, "Blocked", true);
    let fresh = (3u64, "Balanced", false);
    set_presets(&mut store, [blocked, fresh, (2u64, "High", false)]);
    let mut ui = mount(SELECT, store);
    let trigger = part(&ui, "trigger");
    let label = part(&ui, "value_label");
    let popup = part(&ui, "content");
    assert_eq!(
        ui.tree.text_content(label).map(|text| text.as_str()),
        Some("High")
    );
    assert_eq!(
        ui.tree.semantic_node(trigger).unwrap().described_by,
        Some(label)
    );
    assert!(ui.tree.set_focus_in(ui.root(), trigger));
    for rows in [
        vec![blocked, fresh, (2u64, "High", true)],
        vec![blocked, fresh],
    ] {
        set_presets(&mut ui.store, rows);
        ui.pump(Duration::ZERO).unwrap();
        assert_eq!(ui.store.get(chosen).and_then(UiValue::as_u64), Some(2u64));
        open_select(&mut ui);
        let fallback = option(&ui, "Balanced");
        assert_eq!(ui.tree.focused(), Some(trigger));
        assert_eq!(
            ui.tree.semantic_node(trigger).unwrap().active_descendant,
            Some(fallback)
        );
        assert!(
            !ui.tree
                .semantic_flags(fallback)
                .contains(SemanticsFlags::DISABLED)
        );
        key(&mut ui, KeyCode::Escape, Modifiers::default());
        assert_eq!(ui.tree.focused(), Some(trigger));
        assert!(ui.take_output().actions.is_empty());
        ui.pump(Duration::from_millis(120)).unwrap();
    }
    open_select(&mut ui);
    key(&mut ui, KeyCode::Enter, Modifiers::default());
    let mount = ui.mounted().unwrap();
    let control = mount
        .live_nodes()
        .find(|&node| mount.tag(node) == Some("select"))
        .unwrap();
    accept_write(
        &mut ui,
        control,
        chosen,
        3u64,
        ExpectedWrite::Base(2u64.into()),
        (ChangeSource::Keyboard, ChangeReason::StepKey),
    );
    assert!(
        ui.tree
            .semantic_flags(popup)
            .contains(SemanticsFlags::HIDDEN)
    );
    assert_eq!(ui.tree.focused(), Some(trigger));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn select_projects_and_handles_native_accesskit_expansion() {
    use fret_a11y::{
        Accessibility, ActionResult, GraftTarget,
        accesskit::{Action, ActionRequest, HasPopup, Role, TreeId},
    };
    use fret_core::text::TextLayoutCache;

    let mut store = DataStore::new();
    let chosen = store.path("chosen");
    assert!(store.set(chosen, 2u64.into()));
    set_presets(&mut store, [(2u64, "High", false)]);
    let mut ui = mount(SELECT, store);
    let root = ui.root();
    let trigger = part(&ui, "trigger");
    let popup = part(&ui, "content");
    let mut a11y = Accessibility::default();
    a11y.set_active(true);
    let mut text = TextLayoutCache::new();
    let target = GraftTarget {
        tree_id: TreeId::ROOT,
        scale: 1.0,
    };
    for expanded in [false, true] {
        let action = Action::Click;
        let projected = a11y.update(&ui.tree, root, &mut text, target);
        let trigger_id = a11y.published_id(trigger).unwrap();
        let projected_node = |id| {
            projected
                .iter()
                .flat_map(|update| &update.nodes)
                .find_map(|(key, node)| (*key == id).then_some(node))
                .unwrap()
        };
        let node = projected_node(trigger_id);
        assert_eq!(node.role(), Role::ComboBox);
        assert_eq!(node.has_popup(), Some(HasPopup::Listbox));
        assert_eq!(
            node.described_by(),
            &[a11y.published_id(part(&ui, "value_label")).unwrap()]
        );
        assert_eq!(node.is_expanded(), Some(expanded));
        assert!(node.supports_action(action));
        if expanded {
            let popup_id = a11y.published_id(popup).unwrap();
            assert_eq!(node.controls(), &[popup_id]);
            assert_eq!(projected_node(popup_id).role(), Role::ListBox);
            assert_eq!(
                node.active_descendant(),
                Some(a11y.published_id(option(&ui, "High")).unwrap())
            );
        }
        let ActionResult::Widget(request) = a11y.action(
            &mut ui.tree,
            ActionRequest {
                action,
                target_tree: TreeId::ROOT,
                target_node: trigger_id,
                data: None,
            },
        ) else {
            panic!("native select action was unavailable");
        };
        assert!(ui.run_semantic_action(request));
        if expanded {
            assert_select_closed(&ui, trigger, popup);
            let delta = a11y.update(&ui.tree, root, &mut text, target);
            assert!(a11y.published_id(popup).is_none());
            let collapsed = delta
                .iter()
                .flat_map(|update| &update.nodes)
                .find_map(|(key, node)| (*key == trigger_id).then_some(node))
                .unwrap();
            assert_eq!(collapsed.is_expanded(), Some(false));
            assert!(collapsed.controls().is_empty());
            assert!(collapsed.supports_action(Action::Click));
        }
        ui.pump(Duration::ZERO).unwrap();
        ui.pump(Duration::from_millis(120)).unwrap();
        assert_eq!(ui.tree.layers().contains(popup), !expanded);
    }

    open_select(&mut ui);
    ui.tree.set_reduced_motion(true);
    key(&mut ui, KeyCode::Escape, Modifiers::default());
    assert!(!ui.tree.layers().contains(popup));
    assert!(!ui.tree.pseudo_state(popup).contains(PseudoState::EXITING));
    assert_eq!(ui.tree.focused(), Some(trigger));
}

#[test]
fn combobox_filters_once_and_keyboard_selects_the_first_enabled_match() {
    let mut store = DataStore::new();
    let chosen = store.path("chosen");
    assert!(store.set(chosen, 1u64.into()));
    set_presets(
        &mut store,
        [
            (1u64, "Draft", false),
            (7u64, "High (unavailable)", true),
            (2u64, "High", false),
            (8u64, "Very high", false),
        ],
    );
    let mut ui = mount(COMBOBOX, store);
    let popup = part(&ui, "content");
    let search = part(&ui, "input");
    let trigger = part(&ui, "trigger");
    ui.click(
        &Finder::Label("Quality").and(Finder::Role(SemanticsRole::ComboBox)),
        true,
    )
    .unwrap();
    ui.pump(Duration::from_millis(120)).unwrap();
    assert_eq!(ui.tree.focused(), Some(search));

    assert!(ui.dispatch(InputEvent::TextCommit("zzz".into())).consumed);
    ui.pump(Duration::ZERO).unwrap();
    assert!(
        Finder::Role(SemanticsRole::Option)
            .find(&ui.snapshot())
            .is_empty()
    );
    let empty = part(&ui, "empty");
    assert!(ui.tree.is_painted(empty));
    assert!(ui.tree.set_text_selection_utf16(search, [0, 3]));
    assert!(
        ui.dispatch(InputEvent::TextCommit(" HIGH ".into()))
            .consumed
    );
    ui.pump(Duration::ZERO).unwrap();
    assert!(!ui.tree.is_painted(empty));
    assert_eq!(
        Finder::Role(SemanticsRole::Option)
            .find(&ui.snapshot())
            .len(),
        3
    );
    let high = option(&ui, "High");
    let very_high = option(&ui, "Very high");
    assert_eq!(
        ui.tree.semantic_node(search).unwrap().active_descendant,
        Some(high)
    );

    assert!(
        ui.dispatch(InputEvent::ImePreedit {
            text: "あ".into(),
            selection_utf16: None
        })
        .consumed
    );
    assert!(ui.tree.marked_range_utf16(search).is_some());
    key(
        &mut ui,
        KeyCode::Arrow(NavDirection::Down),
        Modifiers::default(),
    );
    assert_eq!(ui.tree.focused(), Some(search));
    key(&mut ui, KeyCode::Escape, Modifiers::default());
    assert!(ui.tree.marked_range_utf16(search).is_none());
    assert!(ui.tree.layers().contains(popup));

    key(
        &mut ui,
        KeyCode::Arrow(NavDirection::Down),
        Modifiers {
            shift: true,
            ..Default::default()
        },
    );
    assert_eq!(ui.tree.focused(), Some(search));
    assert_eq!(
        ui.tree.semantic_node(search).unwrap().active_descendant,
        Some(high)
    );
    key(
        &mut ui,
        KeyCode::Arrow(NavDirection::Down),
        Modifiers::default(),
    );
    assert_eq!(ui.tree.focused(), Some(search));
    assert_eq!(
        ui.tree.semantic_node(search).unwrap().active_descendant,
        Some(very_high)
    );
    key(
        &mut ui,
        KeyCode::Arrow(NavDirection::Up),
        Modifiers::default(),
    );
    assert_eq!(ui.tree.focused(), Some(search));
    assert_eq!(
        ui.tree.semantic_node(search).unwrap().active_descendant,
        Some(high)
    );
    key(&mut ui, KeyCode::Enter, Modifiers::default());
    assert!(ui.tree.layers().contains(popup));
    assert!(!ui.tree.pseudo_state(popup).contains(PseudoState::EXITING));
    let actions = ui.take_output().actions;
    let host_edits: Vec<_> = actions
        .iter()
        .filter(|action| matches!(action, UiAction::SetPath { path, .. } if *path == chosen))
        .collect();
    let [
        UiAction::SetPath {
            phase: EditPhase::Begin,
            ..
        },
        commit @ UiAction::SetPath {
            mode: EditMode::Absolute(value),
            phase: EditPhase::Commit,
            ..
        },
    ] = host_edits.as_slice()
    else {
        panic!("expected a begin and commit on the host path");
    };
    assert_eq!(value.as_u64(), Some(2u64));
    assert!(ui.acknowledge_base_write(
        commit,
        WriteOutcome::Rejected(WriteRejection {
            code: "rejected".into(),
            message: "Try again".into(),
        })
    ));
    assert!(ui.tree.layers().contains(popup));
    assert_eq!(ui.tree.state_attr(search, "data-query"), Some(" HIGH "));
    assert_eq!(ui.tree.focused(), Some(search));
    assert_eq!(
        ui.tree.semantic_node(search).unwrap().active_descendant,
        Some(high)
    );
    key(&mut ui, KeyCode::Enter, Modifiers::default());
    let actions = ui.take_output().actions;
    let commit = actions
        .iter()
        .find(|action| {
            matches!(action, UiAction::SetPath {
        path, mode: EditMode::Absolute(value), phase: EditPhase::Commit, ..
    } if *path == chosen && value.as_u64() == Some(2u64))
        })
        .unwrap();
    assert!(ui.store.set(chosen, 2u64.into()));
    let revision = ui.store.revision(chosen).unwrap();
    assert!(ui.acknowledge_base_write(
        commit,
        WriteOutcome::Accepted {
            canonical: 2u64.into(),
            revision,
        }
    ));
    // Publish the local open-channel write at the receipt's timestamp.
    ui.pump(Duration::ZERO).unwrap();
    assert!(ui.tree.pseudo_state(popup).contains(PseudoState::EXITING));
    ui.pump(Duration::from_millis(120)).unwrap();
    assert!(!ui.tree.layers().contains(popup));
    assert_eq!(ui.tree.focused(), Some(trigger));

    let unavailable: Vec<_> = (0..20).map(|i| format!("Unavailable {i}")).collect();
    set_presets(
        &mut ui.store,
        unavailable
            .iter()
            .enumerate()
            .map(|(index, label)| (10 + index as u64, label.as_str(), true)),
    );
    ui.pump(Duration::ZERO).unwrap();
    ui.click(
        &Finder::Label("Quality").and(Finder::Role(SemanticsRole::ComboBox)),
        true,
    )
    .unwrap();
    ui.pump(Duration::from_millis(120)).unwrap();
    let [popup_input, viewport] = *ui.tree.children(popup) else {
        panic!("combobox content must contain its search input and results viewport");
    };
    assert_eq!(popup_input, search);
    assert!(ui.tree.scroll_limit(viewport)[1] > 0.0);
    key(
        &mut ui,
        KeyCode::Arrow(NavDirection::Down),
        Modifiers::default(),
    );
    assert_eq!(ui.tree.focused(), Some(search));
}
