use fret_core::input::{DispatchOptions, KeyCode, KeyStroke, Modifiers};
use fret_core::layout::{FlexDirection, LayoutPass, Length, ViewportMetrics};
use fret_core::semantics::{
    HasPopup, SemanticActionRequest, SemanticsActions as A, SemanticsFlags as F, SemanticsRole as R,
};
use fret_core::{
    ActionId, ActiveInputDevice, ChangeSource, EditMode, EditPhase, InputEvent, InputResponse,
    NavDirection, NodeId, NodeKind, NodeStyle, PathId, PointerButton, PointerId, PseudoState,
    SeatId, Transform2d, UiAction, UiTree,
};
use fret_data::{DataStore, parse_blueprint, patch::MountOptions};
use fret_widgets::primitives::{Dropdown, MenuItem, Primitive, WIDGET_TAGS, Widgets};

struct MenuUi {
    tree: UiTree,
    widgets: Widgets,
    root: NodeId,
    trigger: NodeId,
    popup: NodeId,
    below: NodeId,
    path: PathId,
}

impl MenuUi {
    fn new(items: Vec<MenuItem>, selected: Option<usize>) -> Self {
        let selected = selected.map(|index| items[index].key.clone());
        let mut tree = UiTree::new();
        let mut widgets = Widgets::default();
        let root = tree.spawn(
            NodeKind::Box,
            fixed(300.0, 160.0).with(|style| style.flex_direction = FlexDirection::Column),
        );
        let path = DataStore::new().path("selected");
        let trigger = widgets
            .spawn(
                &mut tree,
                Some(root),
                Primitive::Dropdown(Dropdown {
                    items,
                    selected,
                    path: Some(path),
                }),
                fixed(100.0, 20.0),
            )
            .unwrap();
        let below = widgets
            .spawn(
                &mut tree,
                Some(root),
                Primitive::Button {
                    label: "Next".into(),
                    action: None,
                },
                fixed(100.0, 20.0),
            )
            .unwrap();
        let popup = widgets.dropdown_layer(trigger).unwrap();
        let mut ui = Self {
            tree,
            widgets,
            root,
            trigger,
            popup,
            below,
            path,
        };
        ui.layout();
        assert!(ui.tree.set_focus_in(ui.root, ui.trigger));
        ui
    }

    fn layout(&mut self) {
        self.tree
            .layout(LayoutPass::new(ViewportMetrics::new([300.0, 160.0])));
        self.widgets.sync_layout(&mut self.tree);
    }

    fn send(&mut self, event: InputEvent) -> InputResponse {
        let response = self
            .widgets
            .dispatch(&mut self.tree, self.root, event, Default::default());
        self.layout();
        response
    }

    fn key(&mut self, key: KeyCode) -> InputResponse {
        self.key_with(key, Modifiers::default())
    }

    fn key_with(&mut self, key: KeyCode, modifiers: Modifiers) -> InputResponse {
        self.send(InputEvent::KeyDown {
            stroke: KeyStroke::logical(key, modifiers),
            repeat: false,
        })
    }

    fn click(&mut self, node: NodeId) {
        let rect = self.tree.visual_bounds(node).unwrap();
        self.click_at(rect.x + rect.width * 0.5, rect.y + rect.height * 0.5);
    }

    fn click_at(&mut self, x: f32, y: f32) {
        assert!(
            self.send(InputEvent::PointerDown {
                id: PointerId::Mouse,
                button: PointerButton::Primary,
                point: [x, y]
            })
            .consumed
        );
        assert!(
            self.send(InputEvent::PointerUp {
                id: PointerId::Mouse,
                button: PointerButton::Primary,
                point: [x, y]
            })
            .consumed
        );
    }

    fn hover(&mut self, node: NodeId) -> InputResponse {
        let rect = self.tree.visual_bounds(node).unwrap();
        self.move_to(rect.x + rect.width * 0.5, rect.y + rect.height * 0.5)
    }

    fn move_to(&mut self, x: f32, y: f32) -> InputResponse {
        self.send(InputEvent::PointerMove {
            id: PointerId::Mouse,
            delta: [0.0; 2],
            point: [x, y],
        })
    }

    fn semantic_action(&mut self, target: NodeId, action: A) -> bool {
        let request = SemanticActionRequest::new(&self.tree, target, action, None);
        let handled = self
            .widgets
            .run_semantic_action(&mut self.tree, self.root, request);
        self.layout();
        handled
    }
}

fn fixed(width: f32, height: f32) -> NodeStyle {
    NodeStyle::default().with(|style| {
        style.width = Length::Px(width);
        style.height = Length::Px(height);
        style.flex_shrink = 0.0;
    })
}

#[test]
fn closed_arrow_and_alt_arrow_open_a_single_tab_stop() {
    use KeyCode::{Arrow, End, Escape, Home, Tab};
    use NavDirection::{Down, Up};

    let mut ui = MenuUi::new(
        vec![
            MenuItem::option("Unavailable").with_disabled(true),
            MenuItem::option("Apple"),
            MenuItem::option("Apricot"),
            MenuItem::option("Banana"),
        ],
        Some(2),
    );
    let [_, first, chosen, last]: [NodeId; 4] = ui.tree.children(ui.popup).try_into().unwrap();
    assert!(ui.key(Arrow(Up)).consumed);
    assert_eq!(ui.tree.focused(), Some(last));
    let open = ui.tree.semantic_node(ui.trigger).unwrap();
    assert_eq!(open.role, R::ComboBox);
    assert_eq!(open.has_popup, Some(HasPopup::ListBox));
    assert_eq!(open.active_descendant, Some(last));
    assert_eq!(open.value.as_deref(), Some("Apricot"));
    assert!(ui.key(Escape).consumed);
    assert_eq!(ui.tree.focused(), Some(ui.trigger));

    assert!(ui.key(Arrow(Down)).consumed);
    assert_eq!(ui.tree.focused(), Some(first));
    assert!(ui.key(End).consumed);
    assert_eq!(ui.tree.focused(), Some(last));
    assert!(ui.key(Arrow(Down)).consumed);
    assert_eq!(ui.tree.focused(), Some(first));
    assert!(ui.key(Arrow(Up)).consumed);
    assert_eq!(ui.tree.focused(), Some(last));
    assert!(ui.key(Home).consumed);
    assert_eq!(ui.tree.focused(), Some(first));
    assert!(ui.key(Tab).consumed);
    assert!(
        ui.key_with(
            Tab,
            Modifiers {
                shift: true,
                ..Default::default()
            }
        )
        .consumed
    );
    assert_eq!(ui.tree.focused(), Some(first));
    assert!(ui.key(Escape).consumed);
    assert!(ui.key(Tab).consumed);
    assert_eq!(ui.tree.focused(), Some(ui.below));

    assert!(ui.tree.set_focus_in(ui.root, ui.trigger));
    let alt = Modifiers {
        alt: true,
        ..Default::default()
    };
    assert!(ui.key_with(Arrow(Down), alt).consumed);
    assert_eq!(ui.tree.focused(), Some(chosen));
    assert!(ui.key_with(Arrow(Up), alt).consumed);
    assert_eq!(ui.tree.focused(), Some(ui.trigger));
    assert!(!ui.tree.layers().contains(ui.popup));
    assert!(ui.tree.pending_actions().is_empty());
}

#[test]
fn typeahead_searches_the_open_level_and_restarts_after_a_pause() {
    let mut ui = MenuUi::new(
        vec![
            MenuItem::option("Cherry"),
            MenuItem::option("Cranberry"),
            MenuItem::option("Currant"),
            MenuItem::option("Kiwi").with_disabled(true),
            MenuItem::option("Kiwano"),
        ],
        None,
    );
    let [cherry, cranberry, currant, _, kiwano]: [NodeId; 5] =
        ui.tree.children(ui.popup).try_into().unwrap();
    assert!(ui.key(KeyCode::Character("c".into())).consumed);
    assert_eq!(ui.tree.focused(), Some(cherry));
    assert!(ui.key(KeyCode::Character("c".into())).consumed);
    assert_eq!(ui.tree.focused(), Some(cranberry));
    assert!(ui.key(KeyCode::Character("c".into())).consumed);
    assert_eq!(ui.tree.focused(), Some(currant));
    let _ = ui.tree.tick_caret(1.0);
    assert!(ui.key(KeyCode::Character("C".into())).consumed);
    assert!(ui.key(KeyCode::Character("h".into())).consumed);
    assert_eq!(ui.tree.focused(), Some(cherry));
    let _ = ui.tree.tick_caret(1.0);
    assert!(ui.key(KeyCode::Character("k".into())).consumed);
    assert_eq!(ui.tree.focused(), Some(kiwano));
    assert!(ui.tree.pending_actions().is_empty());
}

#[test]
fn page_navigation_moves_by_the_popup_viewport_and_reveals_the_active_row() {
    let items = (0..40)
        .map(|i| MenuItem::option(format!("Item {i}")))
        .collect();
    let mut ui = MenuUi::new(items, None);
    let rows = ui.tree.children(ui.popup).to_vec();
    assert!(ui.key(KeyCode::Arrow(NavDirection::Down)).consumed);
    let popup = ui.tree.bounds(ui.popup).unwrap();
    let row = ui.tree.bounds(rows[0]).unwrap();
    let page = (popup.height / row.height).ceil() as usize;
    assert!(page > 1 && page < rows.len());
    assert!(ui.key(KeyCode::PageDown).consumed);
    assert_eq!(ui.tree.focused(), Some(rows[page]));
    assert!(ui.tree.scroll_offset(ui.popup)[1] > 0.0);
    assert!(ui.key(KeyCode::PageUp).consumed);
    assert_eq!(ui.tree.focused(), Some(rows[0]));
    assert_eq!(ui.tree.scroll_offset(ui.popup)[1], 0.0);

    assert!(ui.key(KeyCode::Escape).consumed);
    assert!(ui.key(KeyCode::Arrow(NavDirection::Up)).consumed);
    let last = *rows.last().unwrap();
    assert_eq!(ui.tree.focused(), Some(last));
    let popup = ui.tree.visual_bounds(ui.popup).unwrap();
    let row = ui.tree.visual_bounds(last).unwrap();
    assert_eq!(row.intersection(popup), Some(row));

    assert!(ui.tree.set_scroll_offset(ui.popup, [0.0; 2]));
    ui.layout();
    assert_eq!(ui.tree.scroll_offset(ui.popup), [0.0; 2]);
}

#[test]
fn rich_menu_preserves_focus_over_inert_rows_and_toggles_checks_in_place() {
    let mut ui = MenuUi::new(
        vec![
            MenuItem::option("Unavailable").with_disabled(true),
            MenuItem::separator(),
            MenuItem::checkable("Pinned", false),
            MenuItem::option("Ready"),
        ],
        Some(3),
    );
    let [disabled, separator, check, selected]: [NodeId; 4] =
        ui.tree.children(ui.popup).try_into().unwrap();
    assert!(ui.semantic_action(ui.trigger, A::EXPAND));
    let trigger = ui.tree.semantic_node(ui.trigger).unwrap();
    assert_eq!(trigger.role, R::Button);
    assert_eq!(trigger.has_popup, Some(HasPopup::Menu));
    assert_eq!(trigger.controls, [ui.popup]);
    let popup = ui.tree.semantic_node(ui.popup).unwrap();
    assert_eq!((popup.role, popup.size_of_set), (R::Menu, Some(3)));
    let sep = ui.tree.semantic_node(separator).unwrap();
    assert_eq!(sep.role, R::Separator);
    assert_eq!(sep.position_in_set, None);
    let item = ui.tree.semantic_node(check).unwrap();
    assert_eq!(
        (item.role, item.position_in_set),
        (R::MenuItemCheckBox, Some(2))
    );
    assert_eq!(ui.tree.focused(), Some(selected));
    assert!(!ui.semantic_action(disabled, A::ACTIVATE));
    ui.click(disabled);
    ui.click(separator);
    assert_eq!(ui.tree.focused(), Some(selected));
    assert!(ui.tree.pending_actions().is_empty());

    ui.click(check);
    assert!(ui.tree.layers().contains(ui.popup));
    assert_eq!(ui.tree.focused(), Some(check));
    assert_eq!(
        ui.tree.semantic_node(ui.popup).unwrap().active_descendant,
        Some(check)
    );
    assert!(ui.tree.semantic_flags(check).contains(F::CHECKED));
    assert!(ui.key(KeyCode::Space).consumed);
    assert!(!ui.tree.semantic_flags(check).contains(F::CHECKED));
    assert!(ui.semantic_action(check, A::ACTIVATE));
    assert!(ui.tree.semantic_flags(check).contains(F::CHECKED));
    assert_eq!(
        ui.tree.semantic_node(ui.trigger).unwrap().value.as_deref(),
        Some("Ready")
    );
    assert!(ui.tree.pending_actions().is_empty());
    assert!(ui.semantic_action(ui.trigger, A::COLLAPSE));
    assert_eq!(ui.tree.focused(), Some(ui.trigger));
    assert!(!ui.tree.layers().contains(ui.popup));
}

#[test]
fn nested_menu_routes_gamepad_and_pointer_and_closes_the_group_on_commit() {
    let mut ui = MenuUi::new(
        vec![
            MenuItem::submenu("First", vec![MenuItem::option("Leaf A")]),
            MenuItem::submenu("Second", vec![MenuItem::option("Leaf B")]),
        ],
        None,
    );
    let [first, second]: [NodeId; 2] = ui.tree.children(ui.popup).try_into().unwrap();
    let first_popup = ui.tree.semantic_node(first).unwrap().controls[0];
    let second_popup = ui.tree.semantic_node(second).unwrap().controls[0];
    let first_leaf = ui.tree.children(first_popup)[0];
    let second_leaf = ui.tree.children(second_popup)[0];
    let gamepad = ActiveInputDevice::Gamepad;
    let seat = SeatId::PRIMARY;
    let nav = |direction| InputEvent::Navigate {
        direction,
        device: gamepad,
        seat,
    };

    assert!(ui.send(nav(NavDirection::Down)).consumed);
    assert_eq!(ui.tree.focused(), Some(ui.below));
    assert!(!ui.tree.layers().contains(ui.popup));
    assert!(ui.send(nav(NavDirection::Up)).consumed);
    assert_eq!(ui.tree.focused(), Some(ui.trigger));
    assert!(
        ui.send(InputEvent::Confirm {
            device: gamepad,
            seat
        })
        .consumed
    );
    assert_eq!(ui.tree.focused(), Some(first));
    assert!(ui.send(nav(NavDirection::Up)).consumed);
    assert_eq!(ui.tree.focused(), Some(second));
    assert!(ui.send(nav(NavDirection::Down)).consumed);
    assert_eq!(ui.tree.focused(), Some(first));
    assert!(ui.send(nav(NavDirection::Right)).consumed);
    assert!(ui.tree.layers().contains(first_popup));
    assert!(ui.tree.semantic_flags(first).contains(F::EXPANDED));
    assert_eq!(ui.tree.focused(), Some(first_leaf));
    assert!(ui.send(nav(NavDirection::Left)).consumed);
    assert_eq!(ui.tree.focused(), Some(first));
    assert!(!ui.tree.layers().contains(first_popup));
    assert!(!ui.tree.semantic_flags(first).contains(F::EXPANDED));

    assert!(ui.semantic_action(first, A::EXPAND));
    assert!(ui.semantic_action(ui.trigger, A::COLLAPSE));
    assert!(!ui.tree.layers().contains(first_popup));
    assert!(!ui.tree.layers().contains(ui.popup));
    assert!(ui.semantic_action(ui.trigger, A::EXPAND));
    assert!(ui.semantic_action(first, A::EXPAND));
    ui.click(second);
    assert!(!ui.tree.layers().contains(first_popup));
    assert!(ui.tree.layers().contains(second_popup));
    assert_eq!(ui.tree.focused(), Some(second_leaf));
    assert!(ui.key(KeyCode::Escape).consumed);
    assert_eq!(ui.tree.focused(), Some(second));
    assert!(!ui.tree.layers().contains(second_popup));
    assert!(ui.tree.layers().contains(ui.popup));

    ui.click(second);
    ui.click(second_leaf);
    assert!(!ui.tree.layers().contains(second_popup));
    assert!(!ui.tree.layers().contains(ui.popup));
    assert_eq!(ui.tree.focused(), Some(ui.trigger));
    assert!(matches!(
        ui.tree.pending_actions(),
        [UiAction::SetPath { source, path, mode: EditMode::Absolute(value), phase: EditPhase::Commit, source_kind: ChangeSource::Mouse, .. }]
        if *source == ui.trigger && *path == ui.path && value.as_str() == Some("Leaf B")
    ));
    assert_eq!(
        ui.tree.semantic_node(ui.trigger).unwrap().value.as_deref(),
        Some("Leaf B")
    );

    ui.tree.drain_actions().for_each(drop);
    ui.click(ui.trigger);
    assert_eq!(ui.tree.focused(), Some(second));
    ui.click(second);
    ui.click_at(275.0, 130.0);
    assert!(!ui.tree.layers().contains(second_popup));
    assert!(!ui.tree.layers().contains(ui.popup));
    assert_eq!(ui.tree.focused(), Some(ui.trigger));
    assert!(ui.tree.pending_actions().is_empty());
}

#[test]
fn clicking_a_hover_opened_submenu_keeps_it_open_for_selection() {
    let mut ui = MenuUi::new(
        vec![MenuItem::submenu("More", vec![MenuItem::option("Leaf")])],
        None,
    );
    let anchor = ui.tree.children(ui.popup)[0];
    let child = ui.tree.children(anchor)[0];
    let leaf = ui.tree.children(child)[0];

    ui.click(ui.trigger);
    assert_eq!(ui.hover(anchor).target, Some(anchor));
    assert!(ui.tree.layers().contains(child));
    assert_eq!(ui.tree.focused(), Some(leaf));
    ui.click(anchor);
    assert!(ui.tree.layers().contains(child));
    assert!(ui.tree.semantic_flags(anchor).contains(F::EXPANDED));
    assert_eq!(ui.tree.focused(), Some(leaf));
    assert!(ui.tree.pending_actions().is_empty());

    ui.click(leaf);
    assert!(!ui.tree.layers().contains(child));
    assert!(!ui.tree.layers().contains(ui.popup));
    assert!(matches!(
        ui.tree.pending_actions(),
        [UiAction::SetPath { source, path, mode: EditMode::Absolute(value), phase: EditPhase::Commit, source_kind: ChangeSource::Mouse, .. }]
        if *source == ui.trigger && *path == ui.path && value.as_str() == Some("Leaf")
    ));

    ui.click(ui.trigger);
    ui.click(anchor);
    assert!(ui.tree.layers().contains(child));
    ui.click(anchor);
    assert!(!ui.tree.layers().contains(child));
    assert!(ui.tree.layers().contains(ui.popup));
}

#[test]
fn hovering_menu_siblings_switches_or_closes_the_nested_branch() {
    let mut ui = MenuUi::new(
        vec![
            MenuItem::submenu(
                "First",
                vec![MenuItem::submenu(
                    "Deeper",
                    vec![MenuItem::option("Leaf A")],
                )],
            ),
            MenuItem::submenu("Disabled", vec![MenuItem::option("Leaf B")]).with_disabled(true),
            MenuItem::submenu("Second", vec![MenuItem::option("Leaf C")]),
            MenuItem::option("Plain"),
        ],
        None,
    );
    let [first, disabled, second, plain]: [NodeId; 4] =
        ui.tree.children(ui.popup).try_into().unwrap();
    let first_popup = ui.tree.children(first)[0];
    let disabled_popup = ui.tree.children(disabled)[0];
    let second_popup = ui.tree.children(second)[0];
    let deeper = ui.tree.children(first_popup)[0];
    let deeper_popup = ui.tree.children(deeper)[0];

    assert!(ui.key(KeyCode::Arrow(NavDirection::Down)).consumed);
    assert_eq!(ui.hover(first).target, Some(first));
    assert!(ui.tree.layers().contains(first_popup));
    assert_eq!(ui.hover(deeper).target, Some(deeper));
    assert!(ui.tree.layers().contains(deeper_popup));
    assert!(ui.tree.semantic_flags(deeper).contains(F::EXPANDED));

    assert_eq!(ui.hover(disabled).target, Some(disabled));
    assert!(!ui.tree.layers().contains(disabled_popup));
    assert!(ui.tree.layers().contains(deeper_popup));
    assert_eq!(ui.hover(second).target, Some(second));
    assert!(ui.tree.layers().contains(second_popup));
    assert!(!ui.tree.layers().contains(first_popup));
    assert!(!ui.tree.layers().contains(deeper_popup));
    assert!(!ui.tree.semantic_flags(first).contains(F::EXPANDED));
    assert!(!ui.tree.semantic_flags(deeper).contains(F::EXPANDED));

    assert_eq!(ui.hover(plain).target, Some(plain));
    assert!(!ui.tree.layers().contains(second_popup));
    assert!(ui.tree.layers().contains(ui.popup));
    assert!(ui.tree.pending_actions().is_empty());
}

#[test]
fn diagonal_hover_uses_the_core_safe_triangle_instead_of_the_raw_sibling_hit() {
    let mut ui = MenuUi::new(
        vec![
            MenuItem::submenu(
                "More",
                vec![
                    MenuItem::option("A"),
                    MenuItem::option("B"),
                    MenuItem::option("C"),
                ],
            ),
            MenuItem::option("Sibling"),
        ],
        None,
    );
    let [anchor, sibling]: [NodeId; 2] = ui.tree.children(ui.popup).try_into().unwrap();
    let child = ui.tree.children(anchor)[0];
    assert!(ui.key(KeyCode::Arrow(NavDirection::Down)).consumed);
    assert!(ui.key(KeyCode::Arrow(NavDirection::Right)).consumed);
    assert_eq!(ui.hover(anchor).target, Some(anchor));

    let rect = ui.tree.visual_bounds(sibling).unwrap();
    let (x, y) = (rect.x + rect.width * 0.9, rect.y + rect.height * 0.25);
    assert_eq!(ui.tree.hit_test(ui.root, [x, y]), Some(sibling));
    assert_eq!(ui.move_to(x, y).target, Some(anchor));
    assert!(ui.tree.layers().contains(child));

    let leaf = ui.tree.children(child)[1];
    assert_eq!(ui.hover(leaf).target, Some(leaf));
    assert!(ui.tree.layers().contains(child));
    assert_eq!(ui.hover(sibling).target, Some(sibling));
    assert!(!ui.tree.layers().contains(child));
}

#[test]
fn submenu_corridor_uses_the_exit_point_and_retargets_after_pointer_rest() {
    let mut ui = MenuUi::new(
        vec![
            MenuItem::submenu(
                "More",
                vec![
                    MenuItem::option("A"),
                    MenuItem::option("B"),
                    MenuItem::option("C"),
                ],
            ),
            MenuItem::option("Sibling"),
        ],
        None,
    );
    let [anchor, sibling]: [NodeId; 2] = ui.tree.children(ui.popup).try_into().unwrap();
    let child = ui.tree.children(anchor)[0];
    let leaf = ui.tree.children(child)[0];
    ui.click(ui.trigger);
    assert_eq!(ui.hover(anchor).target, Some(anchor));
    assert_eq!(ui.tree.focused(), Some(leaf));

    let trigger = ui.tree.visual_bounds(anchor).unwrap();
    let submenu = ui.tree.visual_bounds(child).unwrap();
    let exit = [
        trigger.x + trigger.width * 0.32,
        trigger.y + trigger.height - 0.5,
    ];
    assert_eq!(ui.move_to(exit[0], exit[1]).target, Some(anchor));
    // Cross the sibling before the old center apex and just outside the unpadded triangle.
    let point = [
        exit[0] + (submenu.x - exit[0]) * 0.2,
        exit[1] + (submenu.y + submenu.height + 8.0 - exit[1]) * 0.2 - 0.65,
    ];
    assert_eq!(ui.tree.hit_test(ui.root, point), Some(sibling));
    assert_eq!(ui.move_to(point[0], point[1]).target, Some(anchor));
    assert!(ui.tree.has_active_animations());
    assert_eq!(ui.tree.focused(), Some(leaf));

    let _ = ui.tree.tick_animations(0.29);
    ui.layout();
    assert!(ui.tree.layers().contains(child));
    assert_eq!(ui.move_to(point[0] - 0.5, point[1]).target, Some(anchor));
    let _ = ui.tree.tick_animations(0.011);
    ui.layout();
    assert!(!ui.tree.layers().contains(child));
    assert_eq!(ui.tree.focused(), Some(sibling));
    assert_eq!(
        ui.tree.semantic_node(ui.popup).unwrap().active_descendant,
        Some(sibling)
    );
    assert!(ui.tree.pending_actions().is_empty());
}

#[test]
fn root_menu_corridor_preserves_diagonal_entry_and_horizontal_bar_switching() {
    let mut ui = MenuUi::new(vec![MenuItem::option("Open")], None);
    let edit = ui
        .widgets
        .spawn(
            &mut ui.tree,
            Some(ui.root),
            Primitive::Dropdown(Dropdown {
                items: vec![MenuItem::option("Undo")],
                selected: None,
                path: None,
            }),
            fixed(80.0, 20.0),
        )
        .unwrap();
    assert!(ui.widgets.set_menu_bar_group(ui.trigger, Some("main")));
    assert!(ui.widgets.set_menu_bar_group(edit, Some("main")));
    ui.tree
        .node_mut(ui.root)
        .unwrap()
        .edit_style(|style| style.flex_direction = FlexDirection::Row)
        .unwrap();
    ui.tree
        .reorder_children(ui.root, &[ui.trigger, edit, ui.below])
        .unwrap();
    ui.layout();
    ui.click(ui.trigger);

    let mut layer = ui.tree.layers().top_overlay(ui.root).unwrap();
    assert_eq!(layer.root, ui.popup);
    layer.placement.as_mut().unwrap().gap = 24.0;
    assert!(ui.tree.update_open_layer(ui.root, layer).unwrap());
    ui.layout();

    let anchor = ui.tree.visual_bounds(ui.trigger).unwrap();
    let popup = ui.tree.visual_bounds(ui.popup).unwrap();
    let aim = [anchor.x + 30.0, anchor.y + anchor.height - 1.0];
    let gap = [aim[0] + 18.0, aim[1].midpoint(popup.y)];
    ui.move_to(aim[0], aim[1]);
    assert_eq!(ui.tree.hit_test(ui.root, gap), None);
    assert_eq!(ui.move_to(gap[0], gap[1]).target, Some(ui.trigger));
    assert!(
        ui.tree
            .pseudo_state(ui.trigger)
            .contains(PseudoState::HOVERED)
    );
    let item = ui.tree.children(ui.popup)[0];
    assert_eq!(ui.hover(item).target, Some(item));
    assert!(ui.tree.pseudo_state(item).contains(PseudoState::HOVERED));
    assert!(
        !ui.tree
            .pseudo_state(ui.trigger)
            .contains(PseudoState::HOVERED)
    );

    ui.move_to(aim[0], aim[1]);
    let edit_bounds = ui.tree.visual_bounds(edit).unwrap();
    assert!(ui.move_to(edit_bounds.x + 12.0, aim[1]).consumed);
    let edit_popup = ui.widgets.dropdown_layer(edit).unwrap();
    assert!(!ui.tree.layers().contains(ui.popup));
    assert!(ui.tree.layers().contains(edit_popup));
}

#[test]
fn open_menu_switches_directly_to_a_hovered_trigger_in_the_same_bar() {
    let mut ui = MenuUi::new(
        vec![MenuItem::submenu("More", vec![MenuItem::option("First")])],
        None,
    );
    let [edit, tools] = ["Edit", "Tools"].map(|label| {
        ui.widgets
            .spawn(
                &mut ui.tree,
                Some(ui.root),
                Primitive::Dropdown(Dropdown {
                    items: vec![MenuItem::option(label)],
                    selected: None,
                    path: Some(ui.path),
                }),
                fixed(80.0, 20.0),
            )
            .unwrap()
    });
    ui.tree
        .node_mut(ui.root)
        .unwrap()
        .edit_style(|style| style.flex_direction = FlexDirection::Row)
        .unwrap();
    ui.tree
        .reorder_children(ui.root, &[ui.trigger, edit, tools, ui.below])
        .unwrap();
    assert!(ui.widgets.set_menu_bar_group(ui.trigger, Some("main")));
    assert!(ui.widgets.set_menu_bar_group(edit, Some("main")));
    assert!(ui.widgets.set_menu_bar_group(tools, Some("other")));
    let edit_popup = ui.widgets.dropdown_layer(edit).unwrap();
    let tools_popup = ui.widgets.dropdown_layer(tools).unwrap();
    ui.layout();

    assert_eq!(ui.hover(edit).target, Some(edit));
    assert!(!ui.tree.layers().contains(edit_popup));
    ui.click(ui.trigger);
    let more = ui.tree.children(ui.popup)[0];
    let nested = ui.tree.children(more)[0];
    ui.hover(more);
    assert!(ui.tree.layers().contains(nested));

    let bounds = ui.tree.visual_bounds(edit).unwrap();
    let leaf = ui.tree.children(nested)[0];
    let leaf_bounds = ui.tree.visual_bounds(leaf).unwrap();
    ui.tree
        .node_mut(nested)
        .unwrap()
        .set_transform(Transform2d {
            translate: [bounds.x - leaf_bounds.x, bounds.y - leaf_bounds.y],
            ..Default::default()
        })
        .unwrap();
    ui.tree.reconcile_active_pointer_hover();
    assert_eq!(ui.hover(edit).target, Some(leaf));
    assert!(ui.tree.layers().contains(nested));
    assert!(!ui.tree.layers().contains(edit_popup));
    ui.tree
        .node_mut(nested)
        .unwrap()
        .set_transform(Transform2d::default())
        .unwrap();
    ui.tree.reconcile_active_pointer_hover();

    assert!(ui.hover(tools).consumed);
    assert!(ui.tree.layers().contains(nested));
    assert!(!ui.tree.layers().contains(tools_popup));
    let options = DispatchOptions {
        hit_filter: Some(&|node, _| node != edit),
        ..Default::default()
    };
    let _ = ui.widgets.dispatch(
        &mut ui.tree,
        ui.root,
        InputEvent::PointerMove {
            id: PointerId::Mouse,
            point: [
                bounds.x + bounds.width * 0.5,
                bounds.y + bounds.height * 0.5,
            ],
            delta: [-8.0, 0.0],
        },
        options,
    );
    assert!(ui.tree.layers().contains(nested));
    assert!(!ui.tree.layers().contains(edit_popup));

    assert!(ui.hover(edit).consumed);
    assert!(!ui.tree.layers().contains(ui.popup));
    assert!(!ui.tree.layers().contains(nested));
    assert!(ui.tree.layers().contains(edit_popup));
    assert_eq!(
        ui.tree.focused(),
        ui.tree.children(edit_popup).first().copied()
    );
    assert!(!ui.tree.semantic_flags(ui.trigger).contains(F::EXPANDED));
    assert!(ui.tree.semantic_flags(edit).contains(F::EXPANDED));
    assert!(ui.tree.pending_actions().is_empty());

    assert!(ui.key(KeyCode::Escape).consumed);
    assert!(!ui.tree.layers().contains(edit_popup));
    assert_eq!(ui.tree.focused(), Some(edit));
}

#[test]
fn authored_dropdown_applies_popup_placement_size_when_hover_switching() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut widgets = Widgets::default();
    let mut mount = parse_blueprint(
        r#"
        template Main {
            box id=bar width=300 height=160 gap=6 {
                menu id=file menu-group=editor {
                    button "File" part=trigger id=file-trigger width=60 height=20
                    box part=popup id=file-popup width=50 {
                        box part=option aria-label=New width=45 height=20
                    }
                }
                dropdown id=edit menu-group=editor {
                    button "Edit" part=trigger id=edit-trigger width=80 height=20
                    box part=popup id=edit-popup width=40 placement-size=match-anchor-width {
                        box part=option id=copy value=copy aria-label=Copy width=36 height=20
                    }
                }
            }
        }
    "#,
    )
    .unwrap()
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
    mount.flush(&mut tree, &mut store).unwrap();
    let delta = mount.take_delta(&mut store);
    widgets.sync_mount(&mut tree, &store, &mount, &delta);
    let root = mount.root();
    let trigger = tree.find_by_key(root, "file-trigger").unwrap();
    let popup = tree.find_by_key(root, "file-popup").unwrap();
    let edit = tree.find_by_key(root, "edit-trigger").unwrap();
    let edit_popup = tree.find_by_key(root, "edit-popup").unwrap();
    let copy = tree.find_by_key(root, "copy").unwrap();
    let mut ui = MenuUi {
        tree,
        widgets,
        root,
        trigger,
        popup,
        below: edit,
        path: store.path("unused"),
    };
    ui.layout();
    ui.click(trigger);
    assert!(ui.tree.layers().contains(popup));
    assert!(ui.hover(edit).consumed);
    assert!(!ui.tree.layers().contains(popup));
    assert!(ui.tree.layers().contains(edit_popup));
    assert_eq!(ui.tree.visual_bounds(edit_popup).unwrap().width, 80.0);
    assert_eq!(ui.tree.focused(), Some(copy));
}

#[test]
fn menu_item_action_keeps_the_invoking_seat_and_the_presenting_surface() {
    let mut item = MenuItem::option("Copy");
    let action = ActionId(19);
    item.action = Some(action);
    let mut ui = MenuUi::new(vec![item], None);
    let seat = SeatId(2);
    let row = ui.tree.children(ui.popup)[0];
    assert!(ui.tree.set_focus_for_seat(ui.root, seat, ui.trigger));
    let confirm = || InputEvent::Confirm {
        device: ActiveInputDevice::Gamepad,
        seat,
    };
    assert!(ui.send(confirm()).consumed);
    assert_eq!(ui.tree.focused_for_seat(seat), Some(row));
    assert!(ui.send(confirm()).consumed);

    assert!(ui.tree.pending_actions().iter().any(|event| matches!(event,
        UiAction::Trigger {
            source, action: fired, source_kind: ChangeSource::Gamepad, seat: origin, surface, ..
        } if *source == row && *fired == action && *origin == seat && *surface == ui.tree.surface_origin(ui.root)
    )));
}
