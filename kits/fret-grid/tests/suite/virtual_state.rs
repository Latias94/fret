use fret_core::{
    ActiveInputDevice, FocusMode, InputEvent, KeyCode, KeyStroke, Modifiers, NavDirection, NodeId,
    NodeKind, NodeStyle, PointerButton, PointerId, PseudoState, SeatId, UiTree, UiValue,
    input::PointerPhase,
    layout::{LayoutPass, ViewportMetrics},
};
use fret_grid::{
    Cell, Grid, GridCategory, GridItem, GridLayout, GridOptions, GridSection, GridSlot, PoolChange,
    RowKey,
};

fn item(key: &str) -> GridItem {
    GridItem {
        key: key.into(),
        value: UiValue::Str(key.into()),
    }
}

fn fixture() -> (Grid, UiTree, NodeId, NodeId) {
    let mut grid = Grid::new(GridLayout::Matrix {
        row_heights: vec![20.0; 10],
        column_widths: vec![20.0; 10],
    })
    .unwrap();
    grid.set_viewport([20.0; 2]).unwrap();
    grid.set_options(GridOptions {
        overscan: 0,
        ..Default::default()
    });
    grid.insert_cell(Cell::new(0, 0), item("first")).unwrap();
    grid.insert_cell(Cell::new(9, 9), item("last")).unwrap();
    let (mut tree, surface, owner) = tree_with_owner();
    sync(&mut grid, &mut tree, owner);
    (grid, tree, surface, owner)
}

fn tree_with_owner() -> (UiTree, NodeId, NodeId) {
    let mut tree = UiTree::new();
    let surface = tree.spawn(NodeKind::Box, NodeStyle::default());
    let owner = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| style.focus_mode = FocusMode::All),
    );
    tree.append_child(surface, owner).unwrap();
    (tree, surface, owner)
}

fn sync(grid: &mut Grid, tree: &mut UiTree, owner: NodeId) {
    grid.sync_nodes(tree, owner, &[], |_, _| {}).unwrap();
    tree.layout(LayoutPass::new(ViewportMetrics::new([20.0; 2])));
}

fn press(
    grid: &mut Grid,
    tree: &mut UiTree,
    surface: NodeId,
    owner: NodeId,
    key: KeyCode,
    modifiers: Modifiers,
) {
    let event = InputEvent::KeyDown {
        stroke: KeyStroke::logical(key, modifiers),
        repeat: false,
    };
    let mut response = tree.dispatch(surface, event.clone(), Default::default());
    assert!(grid.handle_selection_input(tree, &event, &mut response));
    assert!(response.consumed);
    sync(grid, tree, owner);
}

fn active(tree: &UiTree, owner: NodeId) -> Option<NodeId> {
    tree.semantic_node(owner).unwrap().active_descendant
}

fn assert_cursor(grid: &Grid, tree: &UiTree, owner: NodeId, key: &str) {
    assert_eq!(grid.selection_cursor().and_then(RowKey::as_str), Some(key));
    assert_eq!(
        active(tree, owner).unwrap(),
        grid.node(&GridSlot::Item(key.into())).unwrap()
    );
}

fn assert_selected(grid: &Grid, keys: &[&str]) {
    let mut selected: Vec<_> = grid.selected().iter().filter_map(RowKey::as_str).collect();
    selected.sort_unstable();
    assert_eq!(selected, keys);
}

fn shift() -> Modifiers {
    Modifiers {
        shift: true,
        ..Default::default()
    }
}

#[test]
fn interleaved_shift_navigation_uses_each_seats_own_range() {
    let (mut tree, surface, owner) = tree_with_owner();
    let mut grid = Grid::new(GridLayout::Matrix {
        row_heights: vec![20.0; 5],
        column_widths: vec![20.0],
    })
    .unwrap();
    grid.set_viewport([20.0; 2]).unwrap();
    for (row, key) in ["a", "b", "c", "d", "e"].into_iter().enumerate() {
        grid.insert_cell(Cell::new(row, 0), item(key)).unwrap();
    }
    sync(&mut grid, &mut tree, owner);
    let primary = SeatId::PRIMARY;
    let second = SeatId(1);
    assert!(tree.set_focus_for_seat(surface, primary, owner));
    assert!(tree.set_focus_for_seat(surface, second, owner));
    let navigate = |grid: &mut Grid, tree: &mut UiTree, seat, direction, modifiers| {
        tree.set_input_modifiers(modifiers);
        let event = InputEvent::Navigate {
            direction,
            seat,
            device: ActiveInputDevice::Keyboard,
        };
        let mut response = tree.dispatch(surface, event.clone(), Default::default());
        assert!(grid.handle_selection_input(tree, &event, &mut response));
        assert!(response.consumed);
        sync(grid, tree, owner);
        assert_eq!(tree.focused_for_seat(seat), Some(owner));
    };
    use NavDirection::{Down, Up};
    for seat in [primary, primary, second, second, second, second, second] {
        navigate(&mut grid, &mut tree, seat, Down, Modifiers::default());
    }
    for (seat, direction, expected, heads) in [
        (primary, Down, &["b", "c"][..], ["c", "e"]),
        (second, Up, &["d", "e"][..], ["c", "d"]),
        (primary, Down, &["b", "c", "d"][..], ["d", "d"]),
        (second, Down, &["e"][..], ["d", "e"]),
        (primary, Up, &["b", "c"][..], ["c", "e"]),
    ] {
        navigate(&mut grid, &mut tree, seat, direction, shift());
        assert_selected(&grid, expected);
        for ((seat, anchor), head) in [(primary, "b"), (second, "e")].into_iter().zip(heads) {
            let cursor = grid.selected().cursor(seat).unwrap();
            assert_eq!(
                (
                    cursor.anchor.as_ref().and_then(RowKey::as_str),
                    cursor.range_head.as_ref().and_then(RowKey::as_str)
                ),
                (Some(anchor), Some(head))
            );
        }
    }
}

#[test]
fn shift_range_uses_live_disabled_state_and_reanchors_in_presentation_order() {
    let (mut tree, surface, owner) = tree_with_owner();
    let mut grid = Grid::new(GridLayout::Matrix {
        row_heights: vec![20.0],
        column_widths: vec![20.0; 4],
    })
    .unwrap();
    grid.set_viewport([80.0, 20.0]).unwrap();
    for (col, key) in ["a", "b", "c", "0"].into_iter().enumerate() {
        grid.insert_cell(Cell::new(0, col), item(key)).unwrap();
    }
    sync(&mut grid, &mut tree, owner);
    assert!(tree.set_focus_in(surface, owner));
    assert!(grid.select_item(&"a".into(), Modifiers::default()));
    let b = grid.node(&GridSlot::Item("b".into())).unwrap();
    tree.set_pseudo_state(b, PseudoState::DISABLED, true);
    let right = KeyCode::Arrow(NavDirection::Right);
    press(&mut grid, &mut tree, surface, owner, right.clone(), shift());
    assert_cursor(&grid, &tree, owner, "c");
    assert_selected(&grid, &["a", "c"]);

    tree.set_pseudo_state(b, PseudoState::DISABLED, false);
    assert!(grid.select_item(&"b".into(), Modifiers::default()));
    tree.set_pseudo_state(b, PseudoState::DISABLED, true);
    press(&mut grid, &mut tree, surface, owner, right.clone(), shift());
    assert_selected(&grid, &["c"]);
    assert_eq!(
        grid.selected()
            .cursor(SeatId::PRIMARY)
            .unwrap()
            .anchor
            .as_ref()
            .and_then(RowKey::as_str),
        Some("c")
    );
    tree.set_pseudo_state(b, PseudoState::DISABLED, false);
    press(&mut grid, &mut tree, surface, owner, right, shift());
    assert_selected(&grid, &["0", "c"]);

    assert!(grid.select_item(&"b".into(), Modifiers::default()));
    assert!(grid.select_item(&"0".into(), shift()));
    grid.remove_cell(Cell::new(0, 1)).unwrap();
    assert_eq!(
        grid.selected()
            .cursor(SeatId::PRIMARY)
            .unwrap()
            .anchor
            .as_ref()
            .and_then(RowKey::as_str),
        Some("c")
    );
    assert!(grid.select_item(&"0".into(), shift()));
    assert_selected(&grid, &["0", "c"]);
}

#[test]
fn shift_range_skips_a_disabled_recycled_cell_until_it_is_enabled() {
    let (mut tree, surface, owner) = tree_with_owner();
    let mut grid = Grid::new(GridLayout::Matrix {
        row_heights: vec![20.0; 3],
        column_widths: vec![20.0],
    })
    .unwrap();
    grid.set_viewport([20.0; 2]).unwrap();
    grid.set_options(GridOptions {
        overscan: 0,
        ..Default::default()
    });
    for (row, key) in ["a", "b", "c"].into_iter().enumerate() {
        grid.insert_cell(Cell::new(row, 0), item(key)).unwrap();
    }
    let show = |grid: &mut Grid, tree: &mut UiTree, offset| {
        grid.scroll_to([0.0, offset]);
        grid.sync_nodes(tree, owner, &[], |tree, change| {
            if let PoolChange::Bind { node, .. } = change {
                tree.set_pseudo_state(node, PseudoState::DISABLED, false);
            }
        })
        .unwrap();
        tree.layout(LayoutPass::new(ViewportMetrics::new([20.0; 2])));
    };
    let middle = GridSlot::Item("b".into());
    for (disabled, head, selected) in [(true, "c", ["a", "c"]), (false, "b", ["a", "b"])] {
        show(&mut grid, &mut tree, 20.0);
        tree.set_pseudo_state(grid.node(&middle).unwrap(), PseudoState::DISABLED, disabled);
        for key in [KeyCode::PageDown, KeyCode::Arrow(NavDirection::Down)] {
            show(&mut grid, &mut tree, 0.0);
            assert!(grid.node(&middle).is_none());
            assert!(tree.set_focus_in(surface, owner));
            assert!(grid.select_item(&"a".into(), Modifiers::default()));
            press(&mut grid, &mut tree, surface, owner, key, shift());
            assert_selected(&grid, &selected);
            assert_cursor(&grid, &tree, owner, head);
        }
    }
}

#[test]
fn tab_edges_pages_and_space_use_the_logical_matrix() {
    let (mut grid, mut tree, surface, owner) = fixture();
    for (row, column, key) in [
        (0, 3, "first-end"),
        (1, 2, "page-one"),
        (3, 3, "page-two"),
        (9, 2, "last-start"),
    ] {
        grid.insert_cell(Cell::new(row, column), item(key)).unwrap();
    }
    grid.set_viewport([40.0; 2]).unwrap();
    sync(&mut grid, &mut tree, owner);
    let plain = Modifiers::default();
    let ctrl = Modifiers {
        ctrl: true,
        ..plain
    };
    for (key, modifiers, cursor) in [
        (KeyCode::Tab, plain, "first"),
        (KeyCode::End, plain, "first-end"),
        (KeyCode::Home, plain, "first"),
        (KeyCode::End, ctrl, "last"),
        (KeyCode::Home, plain, "last-start"),
        (KeyCode::Home, ctrl, "first"),
        (KeyCode::Space, plain, "first"),
        (KeyCode::PageDown, plain, "page-two"),
        (KeyCode::PageUp, plain, "page-one"),
    ] {
        press(&mut grid, &mut tree, surface, owner, key.clone(), modifiers);
        assert_eq!(tree.focused(), Some(owner));
        assert_cursor(&grid, &tree, owner, cursor);
        match (key, modifiers.ctrl) {
            (KeyCode::Tab, _) => assert!(grid.selected().is_empty()),
            (KeyCode::End, true) => assert!(grid.selected().contains(&"first".into())),
            (KeyCode::Home, true) => assert!(grid.selected().contains(&"last-start".into())),
            _ => assert!(grid.selected().contains(&cursor.into())),
        }
    }
    press(&mut grid, &mut tree, surface, owner, KeyCode::Space, ctrl);
    assert_cursor(&grid, &tree, owner, "page-one");
    assert!(grid.selected().is_empty());
}

#[test]
fn keyboard_reorder_checks_edit_eligibility_of_matrix_endpoints_and_group_members() {
    let (mut grid, mut tree, surface, owner) = fixture();
    grid.set_viewport([20.0, 80.0]).unwrap();
    for (row, key) in [(1, "middle"), (2, "target")] {
        grid.insert_cell(Cell::new(row, 0), item(key)).unwrap();
    }
    sync(&mut grid, &mut tree, owner);
    assert!(tree.set_focus_in(surface, owner));
    let first = RowKey::from("first");
    let middle = RowKey::from("middle");
    let target = RowKey::from("target");
    let alt_down = || InputEvent::KeyDown {
        stroke: KeyStroke::logical(
            KeyCode::Arrow(NavDirection::Down),
            Modifiers {
                alt: true,
                ..Default::default()
            },
        ),
        repeat: false,
    };
    let route = |grid: &mut Grid, tree: &mut UiTree| {
        let event = alt_down();
        let mut response = tree.dispatch(surface, event.clone(), Default::default());
        grid.handle_selection_input(tree, &event, &mut response)
    };
    assert!(grid.select_item(&first, Modifiers::default()));
    assert!(
        tree.node_mut(owner)
            .unwrap()
            .apply_property("read-only", &true.into())
    );
    assert!(!route(&mut grid, &mut tree));
    assert!(
        tree.node_mut(owner)
            .unwrap()
            .apply_property("read-only", &false.into())
    );
    let slot = |grid: &Grid, key: &RowKey| grid.node(&GridSlot::Item(key.clone())).unwrap();
    let middle_node = slot(&grid, &middle);
    tree.set_pseudo_state(middle_node, PseudoState::DISABLED, true);
    assert!(!route(&mut grid, &mut tree));
    tree.set_pseudo_state(middle_node, PseudoState::DISABLED, false);
    let first_node = slot(&grid, &first);
    tree.set_pseudo_state(first_node, PseudoState::DISABLED, true);
    assert!(!route(&mut grid, &mut tree));
    assert_eq!(grid.cell_of(&first), Some(Cell::new(0, 0)));
    assert_eq!(grid.cell_of(&middle), Some(Cell::new(1, 0)));
    assert_eq!(grid.cell_of(&target), Some(Cell::new(2, 0)));
    tree.set_pseudo_state(first_node, PseudoState::DISABLED, false);
    assert!(route(&mut grid, &mut tree));
    assert_eq!(grid.cell_of(&first), Some(Cell::new(1, 0)));
    assert_eq!(grid.cell_of(&middle), Some(Cell::new(0, 0)));

    grid.detach_nodes(&mut tree, |_, _| {});
    let mut grid = Grid::new(GridLayout::Responsive {
        tile_width: 20.0,
        tile_height: 20.0,
        header_height: 10.0,
    })
    .unwrap();
    grid.set_viewport([20.0, 80.0]).unwrap();
    grid.set_sections(vec![GridSection {
        category: None,
        items: ["first", "middle", "target"].map(item).into(),
    }])
    .unwrap();
    sync(&mut grid, &mut tree, owner);
    assert!(grid.select_item(&first, Modifiers::default()));
    assert!(grid.select_item(
        &middle,
        Modifiers {
            ctrl: true,
            ..Default::default()
        }
    ));
    assert!(grid.selected().contains(&first));
    let first_node = slot(&grid, &first);
    tree.set_pseudo_state(first_node, PseudoState::DISABLED, true);
    assert!(!route(&mut grid, &mut tree));
    assert_eq!(grid.cell_of(&target), Some(Cell::new(2, 0)));
    tree.set_pseudo_state(first_node, PseudoState::DISABLED, false);
    assert!(route(&mut grid, &mut tree));
    assert_eq!(grid.cell_of(&target), Some(Cell::new(0, 0)));
}

#[test]
fn responsive_edges_and_pages_skip_headers_and_keep_the_desired_column() {
    let (mut tree, surface, owner) = tree_with_owner();
    let mut grid = Grid::new(GridLayout::Responsive {
        tile_width: 20.0,
        tile_height: 20.0,
        header_height: 10.0,
    })
    .unwrap();
    grid.set_viewport([60.0, 30.0]).unwrap();
    grid.set_sections(
        [
            ("one", &["a", "b", "c"][..]),
            ("empty", &[][..]),
            ("two", &["d"][..]),
            ("three", &["e", "f", "g"][..]),
        ]
        .map(|(key, keys)| GridSection {
            category: Some(GridCategory {
                key: key.into(),
                label: key.into(),
            }),
            items: keys.iter().map(|key| item(key)).collect(),
        })
        .into(),
    )
    .unwrap();
    sync(&mut grid, &mut tree, owner);
    for (key, cursor) in [
        (KeyCode::Tab, "a"),
        (KeyCode::End, "c"),
        (KeyCode::PageUp, "c"),
        (KeyCode::PageDown, "d"),
        (KeyCode::PageDown, "g"),
        (KeyCode::Home, "e"),
    ] {
        press(
            &mut grid,
            &mut tree,
            surface,
            owner,
            key,
            Modifiers::default(),
        );
        assert_cursor(&grid, &tree, owner, cursor);
    }
}

#[test]
fn passive_recycling_preserves_the_cursor_and_restores_the_active_descendant() {
    let (mut grid, mut tree, surface, owner) = fixture();
    grid.insert_cell(Cell::new(1, 0), item("next")).unwrap();
    assert!(grid.focus_item(&mut tree, surface, SeatId::PRIMARY, &"first".into()));
    sync(&mut grid, &mut tree, owner);
    grid.settle_focus(&mut tree);
    let first = grid.node(&GridSlot::Item("first".into())).unwrap();
    let identity = tree.semantics_id(first);
    let original = tree.occupant_id(first).unwrap();
    assert_eq!(tree.focused(), Some(owner));
    assert_cursor(&grid, &tree, owner, "first");

    let pointer = PointerId::Mouse;
    let down = PointerPhase::Down(PointerButton::Primary).at(pointer, [5.0; 2]);
    let up = PointerPhase::Up(PointerButton::Primary).at(pointer, [5.0; 2]);
    let mut response = tree.dispatch(surface, down.clone(), Default::default());
    assert!(!grid.handle_selection_input(&mut tree, &down, &mut response));
    let mut stale = tree.dispatch(surface, up.clone(), Default::default());
    assert_eq!(tree.input_activation(), Some(first));

    grid.scroll_to([180.0; 2]);
    sync(&mut grid, &mut tree, owner);
    let recycled = grid.node(&GridSlot::Item("last".into())).unwrap();
    assert_eq!(recycled, first);
    assert_ne!(tree.semantics_id(recycled), identity);
    assert!(!original.is_live_in(&tree));
    assert_eq!(
        grid.selection_cursor().and_then(RowKey::as_str),
        Some("first")
    );
    assert_eq!(grid.scroll_offset(), [180.0; 2]);
    assert_eq!(active(&tree, owner), None);
    assert_eq!(tree.focused(), Some(owner));

    grid.scroll_to([0.0; 2]);
    sync(&mut grid, &mut tree, owner);
    assert_cursor(&grid, &tree, owner, "first");
    assert_eq!(active(&tree, owner), Some(first));
    assert_ne!(tree.semantics_id(first), identity);
    assert!(!original.is_live_in(&tree));
    assert_eq!(tree.focused(), Some(owner));
    assert!(!grid.handle_selection_input(&mut tree, &up, &mut stale));
    assert!(grid.selected().is_empty());

    grid.scroll_to([180.0; 2]);
    sync(&mut grid, &mut tree, owner);
    assert_eq!(active(&tree, owner), None);
    press(
        &mut grid,
        &mut tree,
        surface,
        owner,
        KeyCode::Arrow(NavDirection::Down),
        Modifiers::default(),
    );
    assert_cursor(&grid, &tree, owner, "next");
    assert_eq!(grid.scroll_offset(), [0.0, 20.0]);
    assert_eq!(tree.focused(), Some(owner));
}

#[test]
fn passive_scroll_does_not_reveal_or_settle_a_stale_focus_request() {
    let (mut grid, mut tree, surface, owner) = fixture();
    let slot = GridSlot::Item("first".into());
    let original = tree.occupant_id(grid.node(&slot).unwrap()).unwrap();
    assert!(grid.focus_item(&mut tree, surface, SeatId::PRIMARY, &"first".into()));
    grid.sync_nodes(&mut tree, owner, &[], |_, _| {}).unwrap();
    grid.scroll_to([180.0; 2]);
    sync(&mut grid, &mut tree, owner);
    assert_eq!(grid.scroll_offset(), [180.0; 2]);
    assert_eq!(
        grid.node(&GridSlot::Item("last".into())),
        Some(original.node)
    );
    assert_eq!(active(&tree, owner), None);

    grid.scroll_to([0.0; 2]);
    sync(&mut grid, &mut tree, owner);
    grid.settle_focus(&mut tree);
    assert_eq!(grid.node(&slot), Some(original.node));
    assert!(!original.is_live_in(&tree));
    assert_eq!(tree.focused(), Some(owner));
    assert_eq!(grid.selection_cursor(), None);
    assert_eq!(active(&tree, owner), None);
}

#[derive(Clone, Copy, Debug)]
enum UiOp {
    ReinsertLast,
    FocusOutside,
    Sync,
}

#[test]
fn focus_requests_are_isolated_across_seats_and_cancel_on_aba_or_user_focus() {
    for operations in [
        &[UiOp::Sync][..],
        &[UiOp::ReinsertLast, UiOp::Sync],
        &[UiOp::Sync, UiOp::FocusOutside],
        &[UiOp::ReinsertLast, UiOp::FocusOutside, UiOp::Sync],
    ] {
        let (mut grid, mut tree, surface, owner) = fixture();
        let other = SeatId(1);
        let outside = tree.spawn(
            NodeKind::Box,
            NodeStyle::default().with(|style| style.focus_mode = FocusMode::All),
        );
        tree.append_child(surface, outside).unwrap();
        assert!(grid.focus_item(&mut tree, surface, SeatId::PRIMARY, &"first".into()));
        assert!(grid.focus_item(&mut tree, surface, other, &"last".into()));
        assert_eq!(tree.focused_for_seat(other), Some(owner));
        let mut expected_other = None;
        for op in operations {
            match op {
                UiOp::ReinsertLast => {
                    grid.remove_cell(Cell::new(9, 9)).unwrap();
                    grid.insert_cell(Cell::new(9, 9), item("last")).unwrap();
                    expected_other = Some(owner);
                }
                UiOp::FocusOutside => {
                    assert!(tree.set_focus_for_seat(surface, other, outside));
                    expected_other = Some(outside);
                }
                UiOp::Sync => sync(&mut grid, &mut tree, owner),
            }
        }
        grid.settle_focus(&mut tree);
        if expected_other.is_none() {
            assert_eq!(tree.focused_for_seat(other), Some(owner));
        }
        assert_eq!(grid.scroll_offset(), [0.0, 0.0]);
        assert_eq!(tree.focused(), Some(owner), "{operations:?}");
        assert_cursor(&grid, &tree, owner, "first");
        if expected_other.is_none() {
            sync(&mut grid, &mut tree, owner);
            grid.settle_focus(&mut tree);
            assert_eq!(grid.scroll_offset(), [180.0, 180.0]);
        }
        assert_eq!(
            tree.focused_for_seat(other),
            expected_other.or(Some(owner)),
            "{operations:?}"
        );
    }
}

#[test]
fn focus_reveal_clears_the_sticky_header_in_one_scroll() {
    let (mut tree, surface, owner) = tree_with_owner();
    let mut grid = Grid::new(GridLayout::Responsive {
        tile_width: 20.0,
        tile_height: 20.0,
        header_height: 20.0,
    })
    .unwrap();
    grid.set_viewport([20.0, 60.0]).unwrap();
    grid.set_options(GridOptions {
        overscan: 0,
        ..Default::default()
    });
    grid.set_sections(vec![GridSection {
        category: Some(GridCategory {
            key: "header".into(),
            label: "Header".into(),
        }),
        items: ["a", "b", "c", "d", "e", "f", "g", "h"].map(item).into(),
    }])
    .unwrap();
    grid.scroll_to([0.0, 80.0]);
    sync(&mut grid, &mut tree, owner);
    assert!(grid.focus_item(&mut tree, surface, SeatId::PRIMARY, &"d".into()));
    assert_eq!(grid.scroll_offset(), [0.0, 60.0]);
    let plan = grid.sync_nodes(&mut tree, owner, &[], |_, _| {}).unwrap();
    assert_eq!(plan.scroll_offset, [0.0, 60.0]);
    let d = grid.node(&GridSlot::Item("d".into())).unwrap();
    assert_eq!(active(&tree, owner), None);
    tree.layout(LayoutPass::new(ViewportMetrics::new([20.0, 60.0])));
    grid.settle_focus(&mut tree);
    assert_eq!(tree.focused(), Some(owner));
    assert_eq!(active(&tree, owner), Some(d));
    assert_eq!(tree.bounds(d).unwrap().y, 20.0);
}

#[test]
fn shrinking_and_canceling_a_marquee_preserves_pre_gesture_selection() {
    let (mut grid, mut tree, _, owner) = fixture();
    grid.insert_cell(Cell::new(0, 1), item("next")).unwrap();
    grid.insert_cell(Cell::new(0, 2), item("third")).unwrap();
    grid.set_viewport([60.0, 20.0]).unwrap();
    sync(&mut grid, &mut tree, owner);
    assert!(grid.select_item(&"first".into(), Modifiers::default()));
    let seat = SeatId::PRIMARY;
    let second = SeatId(1);
    grid.preview_marquee(&tree, seat, [0.0, 0.0], [60.0, 20.0]);
    assert_selected(&grid, &["first", "next", "third"]);

    grid.preview_marquee(&tree, seat, [0.0, 0.0], [40.0, 20.0]);
    assert_selected(&grid, &["first", "next"]);
    grid.preview_marquee(&tree, second, [20.0, 0.0], [40.0, 20.0]);
    grid.preview_marquee(&tree, seat, [0.0; 2], [0.0; 2]);
    assert_selected(&grid, &["first", "next"]);
    grid.cancel_marquee(second);
    assert_selected(&grid, &["first"]);
    assert_eq!(
        grid.selection_cursor().and_then(RowKey::as_str),
        Some("first")
    );
    assert_eq!(
        grid.selected()
            .cursor(seat)
            .unwrap()
            .anchor
            .as_ref()
            .and_then(RowKey::as_str),
        Some("first")
    );

    grid.preview_marquee(&tree, seat, [20.0, 0.0], [40.0, 20.0]);
    grid.finish_marquee(seat);
    grid.preview_marquee(&tree, seat, [40.0, 0.0], [60.0, 20.0]);
    grid.cancel_marquee(seat);
    assert_selected(&grid, &["first", "next"]);
}

#[test]
fn an_active_cell_editor_pins_both_axes_until_blur() {
    let (mut grid, mut tree, surface, owner) = fixture();
    let slot = GridSlot::Item("first".into());
    let cell = grid.node(&slot).unwrap();
    let id = tree.semantics_id(cell);
    let editor = tree.spawn(
        NodeKind::Text("draft".into()),
        NodeStyle::default().with(|style| style.focus_mode = FocusMode::All),
    );
    tree.append_child(cell, editor).unwrap();
    tree.set_text_input(editor, Some(Default::default()));
    assert!(tree.set_focus_in(surface, editor));
    assert!(tree.is_text_editing(editor));
    grid.scroll_to([180.0; 2]);
    sync(&mut grid, &mut tree, owner);
    assert_eq!(grid.node(&slot), Some(cell));
    assert_eq!(tree.semantics_id(cell), id);
    assert_eq!(tree.focused(), Some(editor));

    assert!(tree.set_focus_in(surface, owner));
    sync(&mut grid, &mut tree, owner);
    assert!(grid.node(&slot).is_none());
}

#[test]
fn content_revision_refreshes_resident_slot_without_changing_identity() {
    let (mut grid, mut tree, _, owner) = fixture();
    let slot = GridSlot::Item("first".into());
    let node = grid.node(&slot).unwrap();
    let identity = tree.semantics_id(node);
    grid.invalidate_content();
    let mut refreshed = None;
    grid.sync_nodes(&mut tree, owner, &[], |_, change| {
        if let PoolChange::Bind {
            key,
            node,
            previous: Some(previous),
        } = change
            && key == previous
        {
            refreshed = Some(node);
        }
    })
    .unwrap();
    assert_eq!(refreshed, Some(node));
    assert_eq!(grid.node(&slot), Some(node));
    assert_eq!(tree.semantics_id(node), identity);
}

#[test]
fn gamepad_navigates_virtual_cells_and_exits_each_outer_edge() {
    use fret_core::layout::{EdgeInsets, Length, Overflow, Position};

    for (direction, middle, edge, sibling_point) in [
        (
            NavDirection::Up,
            Cell::new(1, 2),
            Cell::new(0, 2),
            [40.0, 5.0],
        ),
        (
            NavDirection::Down,
            Cell::new(3, 2),
            Cell::new(4, 2),
            [40.0, 75.0],
        ),
        (
            NavDirection::Left,
            Cell::new(2, 1),
            Cell::new(2, 0),
            [5.0, 40.0],
        ),
        (
            NavDirection::Right,
            Cell::new(2, 3),
            Cell::new(2, 4),
            [75.0, 40.0],
        ),
    ] {
        let mut tree = UiTree::new();
        let surface = tree.spawn(NodeKind::Box, NodeStyle::default());
        let box_at = |[x, y]: [f32; 2], size: f32| {
            NodeStyle::default().with(|style| {
                style.width = Length::Px(size);
                style.height = Length::Px(size);
                style.position = Position::Absolute;
                style.inset = EdgeInsets {
                    left: Some(Length::Px(x)),
                    top: Length::Px(y),
                    ..Default::default()
                };
                style.focus_mode = FocusMode::All;
                style.overflow_x = Overflow::Clip;
                style.overflow_y = Overflow::Clip;
            })
        };
        let owner = tree
            .spawn_child(surface, NodeKind::Box, box_at([20.0; 2], 40.0))
            .unwrap();
        let sibling = tree
            .spawn_child(surface, NodeKind::Box, box_at(sibling_point, 10.0))
            .unwrap();
        let mut grid = Grid::new(GridLayout::Matrix {
            row_heights: vec![20.0; 5],
            column_widths: vec![20.0; 5],
        })
        .unwrap();
        grid.set_viewport([40.0; 2]).unwrap();
        grid.set_options(GridOptions {
            overscan: 0,
            ..Default::default()
        });
        let start = Cell::new(2, 2);
        for (cell, key) in [(start, "start"), (middle, "middle"), (edge, "edge")] {
            grid.insert_cell(cell, item(key)).unwrap();
        }
        grid.scroll_to(
            if matches!(direction, NavDirection::Up | NavDirection::Left) {
                [20.0; 2]
            } else {
                [40.0; 2]
            },
        );
        assert!(grid.select_item(&"start".into(), Modifiers::default()));
        let sync = |grid: &mut Grid, tree: &mut UiTree| {
            grid.sync_nodes(tree, owner, &[], |_, _| {}).unwrap();
            tree.layout(LayoutPass::new(ViewportMetrics::new([100.0; 2])));
            grid.settle_focus(tree);
        };
        sync(&mut grid, &mut tree);
        let seat = SeatId::PRIMARY;
        assert!(tree.set_focus_for_seat(surface, seat, owner));
        assert!(grid.node(&GridSlot::Item("middle".into())).is_some());
        assert!(grid.node(&GridSlot::Item("edge".into())).is_none());
        let event = InputEvent::Navigate {
            direction,
            device: ActiveInputDevice::Gamepad,
            seat,
        };
        for expected in ["middle", "edge"] {
            let mut response = tree.dispatch(surface, event.clone(), Default::default());
            assert!(grid.handle_selection_input(&mut tree, &event, &mut response));
            assert!(response.consumed);
            sync(&mut grid, &mut tree);
            assert_cursor(&grid, &tree, owner, expected);
            assert_eq!(tree.focused(), Some(owner));
        }
        let mut response = tree.dispatch(surface, event.clone(), Default::default());
        assert!(grid.handle_selection_input(&mut tree, &event, &mut response));
        sync(&mut grid, &mut tree);
        assert_eq!(tree.focused(), Some(sibling), "{direction:?}");
        assert!(tree.nav_continuation(surface, seat).is_none());
    }
}

#[test]
fn pointer_marquee_keeps_extending_across_both_virtual_axes_on_frame_ticks() {
    use fret_core::layout::{Length, Overflow};

    let mut grid = Grid::new(GridLayout::Matrix {
        row_heights: vec![20.0; 20],
        column_widths: vec![20.0; 20],
    })
    .unwrap();
    grid.set_viewport([60.0; 2]).unwrap();
    grid.set_options(GridOptions {
        overscan: 0,
        ..Default::default()
    });
    for (cell, key) in [
        (Cell::new(1, 1), "near"),
        (Cell::new(5, 5), "far"),
        (Cell::new(19, 19), "last"),
    ] {
        grid.insert_cell(cell, item(key)).unwrap();
    }
    let mut tree = UiTree::new();
    let owner = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Px(60.0);
            style.height = Length::Px(60.0);
            style.overflow_x = Overflow::Clip;
            style.overflow_y = Overflow::Clip;
        }),
    );
    let sync = |grid: &mut Grid, tree: &mut UiTree| {
        grid.sync_nodes(tree, owner, &[], |_, _| {}).unwrap();
        tree.layout(LayoutPass::new(ViewportMetrics::new([60.0; 2])));
    };
    let send = |grid: &mut Grid, tree: &mut UiTree, event: InputEvent| {
        let mut response = tree.dispatch(owner, event.clone(), Default::default());
        grid.handle_selection_input(tree, &event, &mut response)
    };
    sync(&mut grid, &mut tree);
    assert!(grid.node(&GridSlot::Item("far".into())).is_none());
    let pointer = PointerId::Mouse;
    let primary = PointerButton::Primary;
    assert!(!send(
        &mut grid,
        &mut tree,
        PointerPhase::Down(primary).at(pointer, [5.0; 2])
    ));
    assert!(send(
        &mut grid,
        &mut tree,
        PointerPhase::Move([60.0; 2]).at(pointer, [65.0; 2])
    ));
    sync(&mut grid, &mut tree);
    sync(&mut grid, &mut tree);
    let scroll = tree.pointer_capture(pointer).unwrap().target;
    assert_eq!(tree.scroll_limit(scroll), [340.0; 2]);
    for _ in 0..4 {
        let _ = tree.tick_animations(0.025);
        sync(&mut grid, &mut tree);
    }
    assert!(grid.scroll_offset().iter().all(|&offset| offset > 60.0));
    assert!(grid.node(&GridSlot::Item("near".into())).is_none());
    let far = grid.node(&GridSlot::Item("far".into())).unwrap();
    assert!(tree.pseudo_state(far).contains(PseudoState::SELECTED));
    assert!(send(
        &mut grid,
        &mut tree,
        PointerPhase::Move([55.0; 2]).at(pointer, [120.0; 2])
    ));
    let previous = grid.scroll_offset();
    let _ = tree.tick_animations(0.025);
    sync(&mut grid, &mut tree);
    assert!(grid.scroll_offset()[0] > previous[0] && grid.scroll_offset()[1] > previous[1]);
    assert!(send(
        &mut grid,
        &mut tree,
        PointerPhase::Up(primary).at(pointer, [120.0; 2])
    ));
    assert_selected(&grid, &["far", "near"]);
    assert!(tree.pointer_capture(pointer).is_none());
    assert!(tree.kind(scroll).is_none());
}
