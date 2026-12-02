use fret_core::behaviors::{FocusCause, KeepLifecycle};
use fret_core::input::{KeyCode, KeyStroke, NavDirection};
use fret_core::layout::{Display, FlexDirection, Length};
use fret_core::semantics::{Orientation, SemanticsActions, SemanticsFlags, SemanticsRole};
use fret_core::{
    ActionId, ActiveInputDevice, ChangeSource, EditMode, EditPhase, InputEvent, InputResponse,
    NodeId, NodeKind, NodeStyle, PathId, PseudoState, SeatId, UiAction, UiTree, UiValue,
};
use fret_data::{
    DataStore, parse_blueprint,
    patch::{MountOptions, patch_blueprint},
};
use fret_widgets::WIDGET_TAGS;
use fret_widgets::primitives::{Primitive, Tab, TabActivation, Tabs, Widgets};

fn header(widgets: &Widgets, tabs: NodeId, key: &str) -> NodeId {
    widgets.tab_header(tabs, key).unwrap()
}

fn tabs(tree: &mut UiTree, widgets: &mut Widgets, parent: NodeId, config: Tabs) -> NodeId {
    widgets
        .spawn(
            tree,
            Some(parent),
            Primitive::Tabs(config),
            NodeStyle::default(),
        )
        .unwrap()
}

fn focusable_child(tree: &mut UiTree, parent: NodeId) -> NodeId {
    let id = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| style.focus_mode = fret_core::FocusMode::All),
    );
    tree.append_child(parent, id).unwrap();
    id
}

fn key(widgets: &mut Widgets, tree: &mut UiTree, root: NodeId, key: KeyCode) -> InputResponse {
    widgets.dispatch(
        tree,
        root,
        InputEvent::KeyDown {
            stroke: KeyStroke::logical(key, Default::default()),
            repeat: false,
        },
        Default::default(),
    )
}

#[test]
fn vertical_manual_navigation_moves_focus_until_activation_and_uses_one_tab_stop() {
    let mut tree = UiTree::new();
    let mut widgets = Widgets::default();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let before = focusable_child(&mut tree, root);
    let path = PathId(7);
    let tabs = tabs(
        &mut tree,
        &mut widgets,
        root,
        Tabs {
            items: ["One", "Two", "Three", "Four"]
                .into_iter()
                .map(|label| Tab {
                    key: label.into(),
                    label: label.into(),
                    ..Tab::default()
                })
                .collect(),
            path: Some(path),
            orientation: Orientation::Vertical,
            activation: TabActivation::Manual,
            ..Tabs::default()
        },
    );
    let after = focusable_child(&mut tree, root);
    let [one, two, three, four] =
        ["One", "Two", "Three", "Four"].map(|key| header(&widgets, tabs, key));
    let strip = tree.parent(one).unwrap();
    let semantic = tree.semantic_node(strip).unwrap();
    assert_eq!(semantic.role, SemanticsRole::Tabs);
    assert_eq!(semantic.orientation, Some(Orientation::Vertical));
    assert_eq!(
        tree.style(strip).unwrap().flex_direction,
        FlexDirection::Column
    );
    assert_eq!(tree.style(tabs).unwrap().flex_direction, FlexDirection::Row);
    tree.set_pseudo_state(two, PseudoState::DISABLED, true);

    assert!(tree.set_focus_in(root, before));
    for (stroke, expected) in [
        (KeyCode::Tab, one),
        (KeyCode::Arrow(NavDirection::Down), three),
        (KeyCode::PageDown, four),
        (KeyCode::PageDown, four),
        (KeyCode::Arrow(NavDirection::Down), one),
        (KeyCode::End, four),
        (KeyCode::PageUp, three),
        (KeyCode::Home, one),
        (KeyCode::Arrow(NavDirection::Up), four),
    ] {
        assert!(key(&mut widgets, &mut tree, root, stroke).consumed);
        assert_eq!(tree.focused(), Some(expected));
        assert_eq!(widgets.selected_tab(tabs), Some("One"));
    }
    assert_eq!(tree.focus_cause(), FocusCause::Navigated);
    assert!(tree.pending_actions().is_empty());
    assert!(key(&mut widgets, &mut tree, root, KeyCode::Tab).consumed);
    assert_eq!(tree.focused(), Some(after));
    assert!(tree.set_focus_in(root, four));
    assert!(key(&mut widgets, &mut tree, root, KeyCode::Enter).consumed);
    assert_eq!(widgets.selected_tab(tabs), Some("Four"));
    assert_eq!(
        tree.style(widgets.tab_panel(tabs, "One").unwrap())
            .unwrap()
            .display,
        Display::None
    );
    assert!(tree.semantic_flags(four).contains(SemanticsFlags::SELECTED));
    assert!(!tree.semantic_flags(one).contains(SemanticsFlags::SELECTED));
    assert!(
        matches!(tree.drain_actions().collect::<Vec<_>>().as_slice(), [UiAction::SetPath { source, path: target, mode: EditMode::Absolute(value), phase: EditPhase::Commit, source_kind: ChangeSource::Keyboard, channel: None, .. }] if *source == tabs && *target == path && *value == UiValue::Str("Four".into()))
    );
}

#[test]
fn automatic_gamepad_navigation_moves_the_originating_seat_and_selects() {
    let mut tree = UiTree::new();
    let mut widgets = Widgets::default();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let path = PathId(19);
    let tabs = tabs(
        &mut tree,
        &mut widgets,
        root,
        Tabs {
            items: ["One", "Two"]
                .into_iter()
                .map(|label| Tab {
                    key: label.into(),
                    label: label.into(),
                    ..Tab::default()
                })
                .collect(),
            path: Some(path),
            ..Tabs::default()
        },
    );
    let [one, two] = ["One", "Two"].map(|key| header(&widgets, tabs, key));
    let seat = SeatId(2);
    assert!(tree.set_focus_in(root, one));
    assert!(tree.set_focus_for_seat(root, seat, one));
    let response = widgets.dispatch(
        &mut tree,
        root,
        InputEvent::Navigate {
            direction: NavDirection::Right,
            device: ActiveInputDevice::Gamepad,
            seat,
        },
        Default::default(),
    );
    assert!(response.consumed);
    assert_eq!(tree.focused_for_seat(seat), Some(two));
    assert_eq!(tree.focused(), Some(one));
    assert_eq!(widgets.selected_tab(tabs), Some("Two"));
    let origin = tree.surface_origin(root);
    assert!(
        matches!(tree.drain_actions().collect::<Vec<_>>().as_slice(), [UiAction::SetPath { source, path: target, mode: EditMode::Absolute(value), phase: EditPhase::Commit, source_kind: ChangeSource::Gamepad, seat: originating_seat, surface, channel: None, .. }] if *source == tabs && *target == path && *value == UiValue::Str("Two".into()) && *originating_seat == seat && *surface == origin)
    );
}

#[test]
fn closing_selected_tab_hands_off_header_and_panel_focus_and_reindexes_semantics() {
    let mut tree = UiTree::new();
    let mut widgets = Widgets::default();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let path = PathId(27);
    let tabs = tabs(
        &mut tree,
        &mut widgets,
        root,
        Tabs {
            items: [
                KeepLifecycle::Keep,
                KeepLifecycle::Release,
                KeepLifecycle::Destroy,
                KeepLifecycle::Keep,
            ]
            .into_iter()
            .enumerate()
            .map(|(index, lifecycle)| Tab {
                key: (index + 1).to_string().into(),
                label: format!("Tab {}", index + 1).into(),
                lifecycle,
                closable: index < 3,
            })
            .collect(),
            selected: Some("2".into()),
            path: Some(path),
            ..Tabs::default()
        },
    );
    let [one, two, three, four] = ["1", "2", "3", "4"].map(|key| header(&widgets, tabs, key));
    let old_panel = widgets.tab_panel(tabs, "2").unwrap();
    let field = focusable_child(&mut tree, old_panel);
    let seat = SeatId(1);
    assert!(tree.set_focus_in(root, two));
    assert!(tree.set_focus_for_seat(root, seat, field));
    assert!(widgets.tab_panel(tabs, "3").is_none());

    assert!(key(&mut widgets, &mut tree, root, KeyCode::Delete).consumed);
    assert_eq!(tree.focused(), Some(three));
    assert_eq!(tree.focused_for_seat(seat), Some(three));
    assert!(tree.kind(two).is_none());
    assert!(tree.kind(old_panel).is_none());
    assert_eq!(widgets.selected_tab(tabs), Some("3"));
    let new_panel = widgets.tab_panel(tabs, "3").unwrap();
    let tab = tree.semantic_node(three).unwrap();
    assert_eq!(tab.role, SemanticsRole::Tab);
    assert!(tab.flags.contains(SemanticsFlags::SELECTED));
    assert!(tab.actions.contains(SemanticsActions::ACTIVATE));
    assert_eq!((tab.position_in_set, tab.size_of_set), (Some(2), Some(3)));
    assert_eq!(tab.controls, [new_panel]);
    let panel = tree.semantic_node(new_panel).unwrap();
    assert_eq!(panel.role, SemanticsRole::TabPanel);
    assert_eq!(panel.labelled_by, Some(three));
    assert!(
        matches!(tree.drain_actions().collect::<Vec<_>>().as_slice(), [UiAction::SetPath { source, path: target, mode: EditMode::Absolute(value), phase: EditPhase::Commit, source_kind: ChangeSource::Keyboard, channel: None, .. }] if *source == tabs && *target == path && *value == UiValue::Str("3".into()))
    );

    assert!(widgets.close_tab(&mut tree, tabs, "1"));
    assert!(tree.kind(one).is_none());
    assert_eq!(widgets.selected_tab(tabs), Some("3"));
    assert_eq!(tree.focused(), Some(three));
    assert_eq!(header(&widgets, tabs, "4"), four);
    assert!(tree.pending_actions().is_empty());
    assert!(!widgets.close_tab(&mut tree, tabs, "4"));
    assert!(tree.set_focus_in(root, four));
    let _ = key(&mut widgets, &mut tree, root, KeyCode::Delete);
    assert_eq!(tree.focused(), Some(four));
    assert_eq!(header(&widgets, tabs, "4"), four);
    assert!(tree.pending_actions().is_empty());
}

#[test]
fn closing_at_the_end_prefers_the_previous_tab_then_recovers_outside_the_list() {
    let mut tree = UiTree::new();
    let mut widgets = Widgets::default();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let outside = focusable_child(&mut tree, root);
    let tabs = tabs(
        &mut tree,
        &mut widgets,
        root,
        Tabs {
            items: ["First", "Last"]
                .into_iter()
                .map(|label| Tab {
                    key: label.into(),
                    label: label.into(),
                    closable: true,
                    ..Tab::default()
                })
                .collect(),
            selected: Some("Last".into()),
            path: Some(PathId(10)),
            ..Tabs::default()
        },
    );
    let [first, last] = ["First", "Last"].map(|key| header(&widgets, tabs, key));
    assert_eq!(widgets.selected_tab(tabs), Some("Last"));
    assert!(tree.set_focus_in(root, last));
    assert!(widgets.close_tab(&mut tree, tabs, "Last"));
    assert_eq!(widgets.selected_tab(tabs), Some("First"));
    assert_eq!(tree.focused(), Some(first));
    drop(tree.drain_actions());

    assert!(widgets.close_tab(&mut tree, tabs, "First"));
    assert_eq!(widgets.selected_tab(tabs), None);
    assert_eq!(tree.focused(), Some(outside));
    assert_eq!(widgets.tab_header(tabs, "First"), None);
    assert!(
        matches!(tree.drain_actions().collect::<Vec<_>>().as_slice(), [UiAction::SetPath { source, path: target, mode: EditMode::Absolute(value), phase: EditPhase::Commit, source_kind: ChangeSource::Programmatic, channel: None, .. }] if *source == tabs && *target == PathId(10) && *value == UiValue::Null)
    );
}

#[test]
fn closing_the_only_enabled_tab_clears_selection_and_restores_each_seat_outside_the_strip() {
    let mut tree = UiTree::new();
    let mut widgets = Widgets::default();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let path = PathId(31);
    let tabs = tabs(
        &mut tree,
        &mut widgets,
        root,
        Tabs {
            items: ["Disabled", "Current", "Hidden"]
                .into_iter()
                .map(|label| Tab {
                    key: label.into(),
                    label: label.into(),
                    closable: label == "Current",
                    ..Tab::default()
                })
                .collect(),
            selected: Some("Current".into()),
            path: Some(path),
            ..Tabs::default()
        },
    );
    let outside = focusable_child(&mut tree, root);
    let [disabled, current, hidden] =
        ["Disabled", "Current", "Hidden"].map(|key| header(&widgets, tabs, key));
    tree.set_pseudo_state(disabled, PseudoState::DISABLED, true);
    tree.node_mut(hidden)
        .and_then(|mut node| node.edit_style(|style| style.display = Display::None))
        .unwrap();
    let panel = widgets.tab_panel(tabs, "Current").unwrap();
    let field = focusable_child(&mut tree, panel);
    let secondary = SeatId(2);
    assert!(tree.set_focus_in(root, current));
    assert!(tree.set_focus_for_seat(root, secondary, field));

    assert!(key(&mut widgets, &mut tree, root, KeyCode::Delete).consumed);
    assert_eq!(widgets.selected_tab(tabs), None);
    assert!(tree.kind(panel).is_none());
    for (key, header) in [("Disabled", disabled), ("Hidden", hidden)] {
        assert!(
            !tree
                .semantic_flags(header)
                .contains(SemanticsFlags::SELECTED)
        );
        assert_eq!(
            tree.style(widgets.tab_panel(tabs, key).unwrap())
                .unwrap()
                .display,
            Display::None
        );
    }
    assert_eq!(tree.focused_for_seat(secondary), Some(outside));
    assert_eq!(tree.focused(), Some(outside));
    assert_eq!(tree.focus_cause(), FocusCause::Restored);
    assert!(
        matches!(tree.drain_actions().collect::<Vec<_>>().as_slice(), [UiAction::SetPath { source, path: target, mode: EditMode::Absolute(value), phase: EditPhase::Commit, source_kind: ChangeSource::Keyboard, channel: None, .. }] if *source == tabs && *target == path && *value == UiValue::Null)
    );
}

#[test]
fn keyed_updates_keep_parts_and_close_requests_wait_for_explicit_acceptance() {
    let mut tree = UiTree::new();
    let mut widgets = Widgets::default();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let items = |keys: &[&str]| {
        keys.iter()
            .map(|&key| Tab {
                key: key.into(),
                label: "Duplicate label".into(),
                closable: true,
                ..Tab::default()
            })
            .collect::<Vec<_>>()
    };
    let tabs = tabs(
        &mut tree,
        &mut widgets,
        root,
        Tabs {
            items: items(&["first", "neighbor", "current"]),
            on_close: Some(ActionId(17)),
            path: Some(PathId(9)),
            ..Tabs::default()
        },
    );
    let first = widgets.tab_parts(tabs, "first").unwrap();
    let current = widgets.tab_parts(tabs, "current").unwrap();
    let panel = current.panel.unwrap();
    tree.node_mut(panel)
        .unwrap()
        .edit_style(|style| {
            style.width = Length::Px(242.0);
        })
        .unwrap();
    let field = focusable_child(&mut tree, panel);
    assert!(tree.set_focus_in(root, current.header));
    assert!(key(&mut widgets, &mut tree, root, KeyCode::Enter).consumed);
    assert!(tree.set_focus_for_seat(root, SeatId(1), field));
    drop(tree.drain_actions());
    widgets
        .set_tabs_items(
            &mut tree,
            tabs,
            items(&["current", "neighbor", "first", "added"]),
        )
        .unwrap();
    assert_eq!(widgets.tab_parts(tabs, "current"), Some(current));
    assert_eq!(widgets.tab_parts(tabs, "first"), Some(first));
    assert_eq!(tree.style(panel).unwrap().width, Length::Px(242.0));
    assert_eq!(tree.focused_for_seat(SeatId(1)), Some(field));
    assert_eq!(
        tree.semantic_node(current.header).unwrap().position_in_set,
        Some(1)
    );
    assert!(tree.pending_actions().is_empty());

    assert!(key(&mut widgets, &mut tree, root, KeyCode::Delete).consumed);
    assert!(matches!(
        tree.drain_actions().collect::<Vec<_>>().as_slice(),
        [UiAction::Trigger {
            source,
            action: ActionId(17),
            payload: Some(UiValue::Str(key)),
            source_kind: ChangeSource::Keyboard,
            ..
        }] if *source == tabs && key.as_ref() == "current"
    ));
    assert_eq!(widgets.selected_tab(tabs), Some("current"));
    assert_eq!(tree.focused(), Some(current.header));
    assert!(tree.kind(field).is_some());

    assert!(widgets.close_tab(&mut tree, tabs, "current"));
    assert_eq!(widgets.selected_tab(tabs), Some("first"));
    assert_eq!(tree.focused(), Some(first.header));
    assert_eq!(tree.focused_for_seat(SeatId(1)), Some(first.header));
    assert!(tree.kind(panel).is_none());
    assert!(
        matches!(tree.drain_actions().collect::<Vec<_>>().as_slice(), [UiAction::SetPath { source, path: target, mode: EditMode::Absolute(value), phase: EditPhase::Commit, source_kind: ChangeSource::Programmatic, channel: None, .. }] if *source == tabs && *target == PathId(9) && *value == UiValue::Str("first".into()))
    );
}

#[test]
fn authored_tabs_keep_layout_and_identity_across_reorder_and_store_sync() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut widgets = Widgets::default();
    let selected = store.path("active");
    assert!(store.set(selected, UiValue::Str("a".into())));
    let header_a = r#"text "Same" id="a-tab" part="tab" item-key="a" width=64"#;
    let header_b = r#"box id="b-tab" part="tab" item-key="b" width=88 {
        text "Close" id="b-close" part="close" width=18 height=12
    }"#;
    let source = |headers: [&str; 2], width| {
        parse_blueprint(&format!(
            r#"
            action "ui.close"
            template Main {{
                tabs bind:value="{{active}}" on-close="ui.close" gap=7 flex-direction="column" {{
                    box id="strip" part="strip" gap=9 {{
                        {}
                        {}
                    }}
                    box id="content" flex-direction="column" {{
                        box id="a-panel" part="panel" item-key="a" width=91 height=29 display="grid"
                        box id="b-panel" part="panel" item-key="b" width={width} display="grid"
                    }}
                }}
            }}
        "#,
            headers[0], headers[1]
        ))
        .unwrap()
    };
    let mut mounted = source([header_a, header_b], 143)
        .compile(WIDGET_TAGS)
        .unwrap()
        .mount(
            &mut tree,
            &mut store,
            "Main",
            MountOptions {
                track_changes: true,
                ..Default::default()
            },
        )
        .unwrap();
    let root = mounted.root();
    let tabs = tree.children(root)[0];
    let delta = mounted.take_delta(&mut store);
    widgets.sync_mount(&mut tree, &store, &mounted, &delta);
    let first = widgets.tab_parts(tabs, "a").unwrap();
    let second = widgets.tab_parts(tabs, "b").unwrap();
    let strip = widgets.tabs_parts(tabs).unwrap().strip;
    let [first_panel, second_panel] = [first.panel.unwrap(), second.panel.unwrap()];
    let container = tree.parent(second_panel).unwrap();
    assert_ne!(container, tabs);
    assert_eq!(tree.style(first_panel).unwrap().display, Display::Grid);
    assert_eq!(tree.style(second_panel).unwrap().display, Display::None);

    patch_blueprint(
        &mut tree,
        &mut store,
        &mut mounted,
        source([header_b, header_a], 174),
    )
    .unwrap();
    let delta = mounted.take_delta(&mut store);
    widgets.sync_mount(&mut tree, &store, &mounted, &delta);
    assert_eq!(tree.children(strip), [second.header, first.header]);
    assert_eq!(widgets.tab_parts(tabs, "a"), Some(first));
    assert_eq!(widgets.tab_parts(tabs, "b"), Some(second));
    assert_eq!(
        tree.semantic_node(second.header).unwrap().position_in_set,
        Some(1)
    );
    assert_eq!(tree.style(strip).unwrap().gap, Length::Px(9.0));
    assert_eq!(
        tree.style(tabs).unwrap().flex_direction,
        FlexDirection::Column
    );
    assert_eq!(tree.style(second_panel).unwrap().width, Length::Px(174.0));
    assert_eq!(tree.parent(second_panel), Some(container));

    assert!(store.set(selected, UiValue::Str("b".into())));
    widgets.sync_store(&mut tree, &store);
    assert_eq!(widgets.selected_tab(tabs), Some("b"));
    assert_eq!(tree.style(first_panel).unwrap().display, Display::None);
    assert_eq!(tree.style(second_panel).unwrap().display, Display::Grid);
    assert!(tree.pending_actions().is_empty());
    assert!(tree.set_focus_in(root, second.header));
    assert!(key(&mut widgets, &mut tree, root, KeyCode::Delete).consumed);
    let actions: Vec<_> = tree.drain_actions().collect();
    let [
        UiAction::Trigger {
            source,
            action,
            payload,
            source_kind,
            ..
        },
    ] = actions.as_slice()
    else {
        panic!("expected the authored close request");
    };
    assert_eq!(*source, tabs);
    assert_eq!(store.action_interner().resolve(*action), Some("ui.close"));
    assert_eq!(*payload, Some(UiValue::Str("b".into())));
    assert_eq!(*source_kind, ChangeSource::Keyboard);
    assert_eq!(widgets.tab_parts(tabs, "b"), Some(second));
    assert!(widgets.close_tab(&mut tree, tabs, "b"));
    assert_eq!(widgets.selected_tab(tabs), Some("a"));
    assert!(!widgets.set_value(&mut tree, tabs, UiValue::Str("b".into())));
    assert_eq!(widgets.selected_tab(tabs), Some("a"));
    assert_eq!(tree.style(second_panel).unwrap().display, Display::None);
    assert_eq!(tree.style(second_panel).unwrap().width, Length::Px(174.0));
    assert_eq!(tree.parent(second_panel), Some(container));
    assert_eq!(mounted.check_ownership(&tree).count(), 0);
}
