use fret_core::behaviors::{FocusCause, KeepLifecycle};
use fret_core::input::{KeyCode, KeyStroke, NavDirection};
use fret_core::layout::{Display, FlexDirection};
use fret_core::semantics::{Orientation, SemanticsActions, SemanticsFlags, SemanticsRole};
use fret_core::{
    ActiveInputDevice, ChangeSource, EditMode, EditPhase, InputEvent, InputResponse, NodeId,
    NodeKind, NodeStyle, PathId, PseudoState, SeatId, UiAction, UiTree, UiValue,
};
use fret_widgets::primitives::{Primitive, Tab, TabActivation, Tabs, Widgets};

fn header(widgets: &Widgets, tabs: NodeId, index: usize) -> NodeId {
    widgets.tab_header(tabs, index).unwrap()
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
        NodeStyle::default().with(|style| style.focusable = true),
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
    let [one, two, three, four] = std::array::from_fn(|i| header(&widgets, tabs, i));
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
        assert_eq!(widgets.selected_tab(tabs), Some(0));
    }
    assert_eq!(tree.focus_cause(), FocusCause::Navigated);
    assert!(tree.pending_actions().is_empty());
    assert!(key(&mut widgets, &mut tree, root, KeyCode::Tab).consumed);
    assert_eq!(tree.focused(), Some(after));
    assert!(tree.set_focus_in(root, four));
    assert!(key(&mut widgets, &mut tree, root, KeyCode::Enter).consumed);
    assert_eq!(widgets.selected_tab(tabs), Some(3));
    assert_eq!(
        tree.style(widgets.tab_panel(tabs, 0).unwrap())
            .unwrap()
            .display,
        Display::None
    );
    assert!(tree.semantic_flags(four).contains(SemanticsFlags::SELECTED));
    assert!(!tree.semantic_flags(one).contains(SemanticsFlags::SELECTED));
    assert_eq!(
        tree.drain_actions().collect::<Vec<_>>(),
        [UiAction::SetPath {
            source: tabs,
            path,
            mode: EditMode::Absolute(UiValue::I64(3)),
            phase: EditPhase::Commit,
            source_kind: ChangeSource::Keyboard,
        }]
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
                    label: label.into(),
                    ..Tab::default()
                })
                .collect(),
            path: Some(path),
            ..Tabs::default()
        },
    );
    let [one, two] = std::array::from_fn(|i| header(&widgets, tabs, i));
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
    assert_eq!(widgets.selected_tab(tabs), Some(1));
    assert_eq!(
        tree.drain_actions().collect::<Vec<_>>(),
        [UiAction::SetPath {
            source: tabs,
            path,
            mode: EditMode::Absolute(UiValue::I64(1)),
            phase: EditPhase::Commit,
            source_kind: ChangeSource::Gamepad,
        }]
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
                label: format!("Tab {}", index + 1).into(),
                lifecycle,
                closable: index < 3,
            })
            .collect(),
            selected: 1,
            path: Some(path),
            ..Tabs::default()
        },
    );
    let [one, two, three, four] = std::array::from_fn(|i| header(&widgets, tabs, i));
    let old_panel = widgets.tab_panel(tabs, 1).unwrap();
    let field = focusable_child(&mut tree, old_panel);
    let seat = SeatId(1);
    assert!(tree.set_focus_in(root, two));
    assert!(tree.set_focus_for_seat(root, seat, field));
    assert!(widgets.tab_panel(tabs, 2).is_none());

    assert!(key(&mut widgets, &mut tree, root, KeyCode::Delete).consumed);
    assert_eq!(tree.focused(), Some(three));
    assert_eq!(tree.focused_for_seat(seat), Some(three));
    assert!(tree.kind(two).is_none());
    assert!(tree.kind(old_panel).is_none());
    assert_eq!(widgets.selected_tab(tabs), Some(1));
    let new_panel = widgets.tab_panel(tabs, 1).unwrap();
    let tab = tree.semantic_node(three).unwrap();
    assert_eq!(tab.role, SemanticsRole::Tab);
    assert!(tab.flags.contains(SemanticsFlags::SELECTED));
    assert!(tab.actions.contains(SemanticsActions::ACTIVATE));
    assert_eq!((tab.position_in_set, tab.size_of_set), (Some(2), Some(3)));
    assert_eq!(tab.controls, [new_panel]);
    let panel = tree.semantic_node(new_panel).unwrap();
    assert_eq!(panel.role, SemanticsRole::TabPanel);
    assert_eq!(panel.labelled_by, Some(three));
    assert_eq!(
        tree.drain_actions().collect::<Vec<_>>(),
        [UiAction::SetPath {
            source: tabs,
            path,
            mode: EditMode::Absolute(UiValue::I64(1)),
            phase: EditPhase::Commit,
            source_kind: ChangeSource::Keyboard,
        }]
    );

    assert!(widgets.close_tab(&mut tree, tabs, 0));
    assert!(tree.kind(one).is_none());
    assert_eq!(widgets.selected_tab(tabs), Some(0));
    assert_eq!(tree.focused(), Some(three));
    assert_eq!(header(&widgets, tabs, 1), four);
    assert_eq!(
        tree.drain_actions().collect::<Vec<_>>(),
        [UiAction::SetPath {
            source: tabs,
            path,
            mode: EditMode::Absolute(UiValue::I64(0)),
            phase: EditPhase::Commit,
            source_kind: ChangeSource::Programmatic,
        }]
    );
    assert!(!widgets.close_tab(&mut tree, tabs, 1));
    assert!(tree.set_focus_in(root, four));
    let _ = key(&mut widgets, &mut tree, root, KeyCode::Delete);
    assert_eq!(tree.focused(), Some(four));
    assert_eq!(header(&widgets, tabs, 1), four);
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
                    label: label.into(),
                    closable: true,
                    ..Tab::default()
                })
                .collect(),
            selected: usize::MAX,
            path: Some(PathId(10)),
            ..Tabs::default()
        },
    );
    let [first, last] = std::array::from_fn(|i| header(&widgets, tabs, i));
    assert_eq!(widgets.selected_tab(tabs), Some(1));
    assert!(tree.set_focus_in(root, last));
    assert!(widgets.close_tab(&mut tree, tabs, 1));
    assert_eq!(widgets.selected_tab(tabs), Some(0));
    assert_eq!(tree.focused(), Some(first));
    drop(tree.drain_actions());

    assert!(widgets.close_tab(&mut tree, tabs, 0));
    assert_eq!(widgets.selected_tab(tabs), None);
    assert_eq!(tree.focused(), Some(outside));
    assert_eq!(widgets.tab_header(tabs, 0), None);
    assert_eq!(
        tree.drain_actions().collect::<Vec<_>>(),
        [UiAction::SetPath {
            source: tabs,
            path: PathId(10),
            mode: EditMode::Absolute(UiValue::Null),
            phase: EditPhase::Commit,
            source_kind: ChangeSource::Programmatic,
        }]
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
                    label: label.into(),
                    closable: label == "Current",
                    ..Tab::default()
                })
                .collect(),
            selected: 1,
            path: Some(path),
            ..Tabs::default()
        },
    );
    let outside = focusable_child(&mut tree, root);
    let [disabled, current, hidden] = std::array::from_fn(|i| header(&widgets, tabs, i));
    tree.set_pseudo_state(disabled, PseudoState::DISABLED, true);
    tree.node_mut(hidden)
        .and_then(|mut node| node.edit_style(|style| style.display = Display::None))
        .unwrap();
    let panel = widgets.tab_panel(tabs, 1).unwrap();
    let field = focusable_child(&mut tree, panel);
    let secondary = SeatId(2);
    assert!(tree.set_focus_in(root, current));
    assert!(tree.set_focus_for_seat(root, secondary, field));

    assert!(key(&mut widgets, &mut tree, root, KeyCode::Delete).consumed);
    assert_eq!(widgets.selected_tab(tabs), None);
    assert!(tree.kind(panel).is_none());
    for (index, header) in [disabled, hidden].into_iter().enumerate() {
        assert!(
            !tree
                .semantic_flags(header)
                .contains(SemanticsFlags::SELECTED)
        );
        assert_eq!(
            tree.style(widgets.tab_panel(tabs, index).unwrap())
                .unwrap()
                .display,
            Display::None
        );
    }
    assert_eq!(tree.focused_for_seat(secondary), Some(outside));
    assert_eq!(tree.focused(), Some(outside));
    assert_eq!(tree.focus_cause(), FocusCause::Restored);
    assert_eq!(
        tree.drain_actions().collect::<Vec<_>>(),
        [UiAction::SetPath {
            source: tabs,
            path,
            mode: EditMode::Absolute(UiValue::Null),
            phase: EditPhase::Commit,
            source_kind: ChangeSource::Keyboard,
        }]
    );
}
