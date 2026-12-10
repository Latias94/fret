use fret_core::semantics::SemanticsRole;
use fret_core::{
    InputEvent, KeyCode, KeyStroke, Modifiers, NavDirection, NodeKind, NodeStyle, PointerButton,
    PointerId, PseudoState, UiTree, UiValue,
    input::PointerPhase,
    layout::{LayoutPass, Length, Overflow, ViewportMetrics},
};
use fret_grid::{
    Cell, Grid, GridCategory, GridItem, GridLayout, GridOptions, GridSection, GridSlot, RowKey,
    ScrollAnchor,
};

fn item(key: u32) -> GridItem {
    GridItem {
        key: key.to_string().into(),
        value: UiValue::I64(i64::from(key)),
    }
}

fn responsive() -> Grid {
    let mut grid = Grid::new(GridLayout::Responsive {
        tile_width: 40.0,
        tile_height: 20.0,
        header_height: 8.0,
    })
    .unwrap();
    grid.set_options(GridOptions {
        overscan: 0,
        ..Default::default()
    });
    grid
}

fn section(key: u32, items: impl IntoIterator<Item = u32>) -> GridSection {
    GridSection {
        category: Some(GridCategory {
            key: key.to_string().into(),
            label: format!("Category {key}"),
        }),
        items: items.into_iter().map(item).collect(),
    }
}

#[test]
fn responsive_lanes_reflow_without_changing_item_keys() {
    let mut grid = responsive();
    grid.set_sections(vec![GridSection {
        items: (0..13).map(item).collect(),
        ..Default::default()
    }])
    .unwrap();
    grid.set_viewport([125.0, 40.0]).unwrap();
    grid.scroll_to([30.0, 20.0]);
    let plan = grid.plan(&[]);
    assert_eq!((grid.lanes(), grid.row_count()), (3, 5));
    assert_eq!((plan.visible_rows, plan.visible_columns), (1..3, 0..3));
    assert_eq!(plan.scroll_offset, [0.0, 20.0]);
    assert_eq!(
        plan.tiles
            .iter()
            .map(|tile| tile.slot.clone())
            .collect::<Vec<_>>(),
        (3..9)
            .map(|key| GridSlot::Item(key.to_string().into()))
            .collect::<Vec<_>>()
    );

    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    grid.sync_nodes(&mut tree, root, &[], |_, _| {}).unwrap();
    let key = GridSlot::Item("3".into());
    let stable = grid.node(&key).unwrap();
    let style = tree
        .style(stable)
        .unwrap()
        .with(|style| style.focus_mode = fret_core::FocusMode::All);
    tree.node_mut(stable).unwrap().set_style(style).unwrap();
    tree.set_focus(Some(stable));

    grid.set_viewport([79.0, 40.0]).unwrap();
    assert_eq!((grid.lanes(), grid.row_count()), (1, 13));
    assert_eq!(grid.cell_of(&"3".into()), Some(Cell::new(3, 0)));
    grid.sync_nodes(&mut tree, root, &[Cell::new(3, 0)], |_, _| {})
        .unwrap();
    assert_eq!(grid.node(&key), Some(stable));
    assert_eq!(tree.focused(), Some(stable));
    assert_eq!(grid.scroll_offset(), [0.0, 60.0]);
    assert_eq!(tree.children(root).len(), 2);

    grid.set_viewport([10.0, 40.0]).unwrap();
    assert_eq!(grid.lanes(), 1);
    assert_eq!(grid.plan(&[]).content_size[0], 40.0);
}

#[test]
fn extreme_responsive_viewport_keeps_finite_column_geometry() {
    let mut grid = responsive();
    grid.set_sections(vec![GridSection {
        items: vec![item(7)],
        ..Default::default()
    }])
    .unwrap();
    grid.set_viewport([f64::MAX, 20.0]).unwrap();
    assert!(grid.lanes() < usize::MAX);
    assert_eq!(grid.cell_of(&"7".into()), Some(Cell::new(0, 0)));
    let plan = grid.plan(&[]);
    assert_eq!(plan.tiles.len(), 1);
    assert!(plan.content_size[0].is_finite());
}

#[test]
fn removing_a_matrix_cell_drops_its_key_and_selection() {
    let mut grid = Grid::new(GridLayout::Matrix {
        row_heights: vec![10.0],
        column_widths: vec![10.0; 2],
    })
    .unwrap();
    let left = Cell::new(0, 0);
    let right = Cell::new(0, 1);
    grid.insert_cell(left, item(1)).unwrap();
    grid.insert_cell(right, item(2)).unwrap();
    grid.select_marquee([0.0, 0.0], [20.0, 10.0], false);
    assert_eq!(grid.remove_cell(left), Some(item(1)));
    assert_eq!(grid.remove_cell(left), None);
    assert_eq!(grid.item(&"1".into()), None);
    assert_eq!(grid.cell_of(&"1".into()), None);
    assert_selected(&grid, &["2"]);
    grid.insert_cell(left, item(1)).unwrap();
    grid.clear_selection();
    assert!(grid.selected().is_empty());
    assert_eq!(grid.item_at(left), Some(&item(1)));
}

#[test]
fn sparse_matrix_virtualizes_both_axes_and_keeps_only_the_pinned_cell() {
    const ROWS: usize = 1_000_000;
    let mut grid = Grid::new(GridLayout::Matrix {
        row_heights: vec![10.0; ROWS],
        column_widths: vec![8.0; 200],
    })
    .unwrap();
    grid.set_options(GridOptions {
        overscan: 0,
        ..Default::default()
    });
    grid.resize_row(50_000, 15.0).unwrap();
    grid.resize_column(100, 9.0).unwrap();
    grid.set_viewport([15.0, 20.0]).unwrap();
    grid.scroll_to([800.0, 500_000.0]);
    let pin = Cell::new(ROWS - 1, 199);
    grid.insert_cell(pin, item(1)).unwrap();

    let plan = grid.plan(&[]);
    assert_eq!(
        (plan.visible_rows, plan.visible_columns),
        (50_000..50_002, 100..102)
    );
    assert_eq!(plan.tiles.len(), 4);
    assert_eq!(plan.tiles[0].rect.width, 9.0);
    assert_eq!(plan.tiles[0].rect.height, 15.0);

    assert_eq!(grid.resize_row(0, 25.0).unwrap(), 15.0);
    assert_eq!(grid.resize_column(0, 12.0).unwrap(), 4.0);
    assert_eq!(grid.scroll_offset(), [804.0, 500_015.0]);
    let plan = grid.plan(&[pin, pin, Cell::new(ROWS, 0)]);
    assert_eq!(
        (plan.visible_rows, plan.visible_columns),
        (50_000..50_002, 100..102)
    );
    assert_eq!(plan.tiles.len(), 5);
    assert_eq!(
        (plan.tiles[4].cell, &plan.tiles[4].slot),
        (pin, &GridSlot::Item("1".into()))
    );
    assert_eq!((plan.tiles[0].rect.x, plan.tiles[0].rect.y), (0.0, 0.0));

    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    for scroll in [[0.0, 0.0], [804.0, 500_015.0], [1_000.0, 9_600_000.0]] {
        grid.scroll_to(scroll);
        let plan = grid.sync_nodes(&mut tree, root, &[pin], |_, _| {}).unwrap();
        assert!(tree.children(root).len() <= 7);
        let pinned = grid.node(&GridSlot::Item("1".into())).unwrap();
        let sem = tree.semantic_node(pinned).unwrap();
        assert_eq!(
            (sem.role, sem.position_in_set, sem.size_of_set),
            (SemanticsRole::GridCell, Some(200), None)
        );
        let row = tree.parent(pinned).unwrap();
        assert_eq!(tree.parent(row), Some(root));
        let semantic_row = tree.semantic_node(row).unwrap();
        assert_eq!(semantic_row.role, SemanticsRole::Row);
        assert_eq!(semantic_row.position_in_set, Some(ROWS));
        let first = grid.node(&plan.tiles[0].slot).unwrap();
        let sem = tree.semantic_node(first).unwrap();
        assert_eq!(sem.role, SemanticsRole::GridCell);
        if scroll == [804.0, 500_015.0] {
            assert_eq!(sem.position_in_set, Some(101));
        }
        assert!(
            tree.children(root)
                .iter()
                .map(|&row| tree.semantic_node(row).unwrap().position_in_set)
                .is_sorted()
        );
    }
    let sem = tree.semantic_node(root).unwrap();
    assert_eq!(
        (sem.role, sem.size_of_set),
        (SemanticsRole::Grid, Some(ROWS))
    );
}

#[test]
fn fractional_bands_and_tail_anchor_survive_repeated_large_resizes() {
    let mut grid = Grid::new(GridLayout::Matrix {
        row_heights: vec![3.0, 1e30, 1.25, 7.5, 2.0],
        column_widths: vec![0.5, 3.25],
    })
    .unwrap();
    grid.set_viewport([3.75, 5.25]).unwrap();
    grid.set_options(GridOptions {
        overscan: 0,
        anchors: [ScrollAnchor::Start, ScrollAnchor::End],
        ..Default::default()
    });
    for _ in 0..32 {
        grid.resize_row(1, 2.5).unwrap();
        assert_eq!(grid.content_size(), [3.75, 16.25]);
        grid.resize_row(1, 1e30).unwrap();
    }
    grid.resize_row(1, 2.5).unwrap();
    grid.scroll_to([0.0, 100.0]);
    assert_eq!(grid.scroll_offset()[1], 11.0);
    assert_eq!(grid.resize_row(3, 10.75).unwrap(), 3.25);
    assert_eq!(grid.scroll_offset()[1], 14.25);
    let plan = grid.plan(&[]);
    assert_eq!(plan.visible_rows, 3..5);
    assert_eq!(plan.tiles[0].rect.y, -7.5);
    assert_eq!(plan.tiles[0].rect.height, 10.75);
}

#[test]
fn sticky_header_pushes_off_above_slots_but_below_skin_overlays() {
    let mut grid = responsive();
    grid.set_sections(vec![section(100, 1..=3), section(200, 5..=6)])
        .unwrap();
    grid.set_viewport([80.0, 20.0]).unwrap();
    grid.scroll_to([0.0, 44.0]);
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let marquee = tree
        .spawn_child(root, NodeKind::Box, NodeStyle::default())
        .unwrap();
    let scrollbar = tree
        .spawn_child(root, NodeKind::Box, NodeStyle::default())
        .unwrap();
    let plan = grid.sync_nodes(&mut tree, root, &[], |_, _| {}).unwrap();
    assert_eq!(plan.sticky.as_ref().and_then(RowKey::as_str), Some("100"));
    assert_eq!(plan.visible_rows, 2..5);
    let tile = plan.tiles.last().unwrap();
    assert_eq!(
        (&tile.slot, tile.rect.y, tile.rect.width),
        (&GridSlot::Header("100".into()), -4.0, 80.0)
    );
    let sticky = grid.node(&GridSlot::Header("100".into())).unwrap();
    assert!(tree.children(root).ends_with(&[sticky, marquee, scrollbar]));
    let next = grid.node(&GridSlot::Header("200".into())).unwrap();

    grid.scroll_to([0.0, 48.0]);
    let plan = grid.sync_nodes(&mut tree, root, &[], |_, _| {}).unwrap();
    assert_eq!(plan.sticky.as_ref().and_then(RowKey::as_str), Some("200"));
    assert_eq!(plan.tiles.last().unwrap().rect.y, 0.0);
    assert_eq!(grid.node(&GridSlot::Header("200".into())), Some(next));
    assert!(tree.children(root).ends_with(&[next, marquee, scrollbar]));
    let sem = tree.semantic_node(next).unwrap();
    assert_eq!(
        (sem.role, sem.position_in_set, sem.size_of_set),
        (SemanticsRole::Text, None, None)
    );
    let item = grid.node(&GridSlot::Item("5".into())).unwrap();
    let sem = tree.semantic_node(item).unwrap();
    assert_eq!(
        (sem.role, sem.position_in_set, sem.size_of_set),
        (SemanticsRole::Option, Some(4), None)
    );
    assert_eq!(tree.semantic_node(root).unwrap().size_of_set, Some(5));

    grid.set_sections(vec![section(100, 1..=4), section(200, 5..=6)])
        .unwrap();
    grid.sync_nodes(&mut tree, root, &[], |_, _| {}).unwrap();
    assert_eq!(grid.node(&GridSlot::Item("5".into())), Some(item));
    let sem = tree.semantic_node(item).unwrap();
    assert_eq!((sem.position_in_set, sem.size_of_set), (Some(5), None));
    assert_eq!(tree.semantic_node(root).unwrap().size_of_set, Some(6));

    grid.set_options(GridOptions {
        sticky_headers: false,
        ..grid.options()
    });
    assert_eq!(grid.plan(&[]).sticky, None);
}

#[test]
fn marquee_uses_half_open_intersection_and_keeps_keys_offscreen() {
    let mut grid = Grid::new(GridLayout::Matrix {
        row_heights: vec![20.0, 30.0, 10.0],
        column_widths: vec![10.0, 20.0, 30.0],
    })
    .unwrap();
    grid.set_options(GridOptions {
        overscan: 0,
        ..Default::default()
    });
    grid.set_viewport([10.0, 20.0]).unwrap();
    for (row, column, key) in [(0, 0, 1), (0, 1, 2), (1, 1, 3), (2, 2, 4)] {
        grid.insert_cell(Cell::new(row, column), item(key)).unwrap();
    }
    grid.select_marquee([30.0, 50.0], [10.0, 0.0], false);
    assert_selected(&grid, &["2", "3"]);
    grid.select_marquee([30.0, 50.0], [31.0, 60.0], true);
    assert_selected(&grid, &["2", "3", "4"]);

    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    grid.sync_nodes(&mut tree, root, &[], |_, _| {}).unwrap();
    let focused = grid.node(&GridSlot::Item("1".into())).unwrap();
    tree.set_control_focus_mode(focused, Some(fret_core::FocusMode::Accessibility));
    assert!(!tree.pseudo_state(focused).contains(PseudoState::SELECTED));
    tree.set_focus(Some(focused));
    grid.scroll_to([10.0, 0.0]);
    grid.sync_nodes(&mut tree, root, &[], |_, _| {}).unwrap();
    let node = grid.node(&GridSlot::Item("2".into())).unwrap();
    assert_eq!(node, focused);
    assert_eq!(tree.focused(), Some(root));
    assert!(tree.pseudo_state(node).contains(PseudoState::SELECTED));
}

#[test]
fn vertical_navigation_recovers_the_desired_column_on_short_rows() {
    let mut grid = responsive();
    grid.set_sections(vec![section(10, [1, 2, 3, 4]), section(20, [5, 6, 7])])
        .unwrap();
    grid.set_viewport([120.0, 20.0]).unwrap();
    assert!(grid.select_item(&"3".into(), Default::default()));
    assert_eq!(
        grid.move_selection(NavDirection::Down, Default::default())
            .and_then(RowKey::as_str),
        Some("4")
    );
    assert_eq!(
        grid.move_selection(NavDirection::Down, Default::default())
            .and_then(RowKey::as_str),
        Some("7")
    );
    assert_eq!(
        grid.move_selection(NavDirection::Up, Default::default())
            .and_then(RowKey::as_str),
        Some("4")
    );
    assert_eq!(
        grid.move_selection(NavDirection::Up, Default::default())
            .and_then(RowKey::as_str),
        Some("3")
    );
}

fn assert_selected(grid: &Grid, keys: &[&str]) {
    assert_eq!(grid.selected().len(), keys.len());
    for key in keys {
        assert!(
            grid.selected().contains(&(*key).into()),
            "missing selected key {key}"
        );
    }
}

#[test]
fn modifier_selection_survives_reflow_and_extends_through_offscreen_sections() {
    let mut grid = responsive();
    grid.set_sections(vec![
        section(10, [1, 2, 3]),
        section(20, []),
        section(30, [4, 5]),
    ])
    .unwrap();
    grid.set_viewport([80.0, 28.0]).unwrap();
    let shift = Modifiers {
        shift: true,
        ..Default::default()
    };
    let ctrl = Modifiers {
        ctrl: true,
        ..Default::default()
    };

    assert!(grid.select_item(&"2".into(), Default::default()));
    assert!(grid.select_item(&"4".into(), ctrl));
    assert!(grid.select_item(&"4".into(), ctrl));
    assert_eq!(
        grid.selected()
            .cursor(fret_core::SeatId::PRIMARY)
            .and_then(|cursor| cursor.anchor.as_ref())
            .and_then(RowKey::as_str),
        Some("4")
    );
    assert_selected(&grid, &["2"]);
    assert!(!grid.select_item(&"30".into(), shift));
    assert!(grid.select_item(&"2".into(), shift));
    assert_selected(&grid, &["2", "3", "4"]);

    grid.set_viewport([40.0, 28.0]).unwrap();
    grid.set_sections(vec![section(10, [1, 2, 3]), section(30, [4, 5, 6])])
        .unwrap();
    assert_selected(&grid, &["2", "3", "4"]);
    assert_eq!(
        grid.move_selection(NavDirection::Down, shift)
            .and_then(RowKey::as_str),
        Some("3")
    );
    assert_selected(&grid, &["3", "4"]);
    let plan = grid.plan(&[]);
    let tile = plan
        .tiles
        .iter()
        .find(|tile| tile.slot == GridSlot::Item("3".into()))
        .unwrap();
    assert_eq!(tile.rect.y, 8.0);

    grid.set_sections(vec![section(10, [1, 2]), section(30, [5, 6])])
        .unwrap();
    assert!(grid.selected().is_empty());
    assert_eq!(
        grid.selected()
            .cursor(fret_core::SeatId::PRIMARY)
            .and_then(|cursor| cursor.anchor.as_ref())
            .and_then(RowKey::as_str),
        Some("5")
    );
    assert!(grid.selection_cursor().is_none());
}

#[test]
fn arrows_skip_sparse_matrix_gaps_and_reveal_on_both_axes() {
    let mut grid = Grid::new(GridLayout::Matrix {
        row_heights: vec![10.0; 10],
        column_widths: vec![10.0; 8],
    })
    .unwrap();
    for (row, column, key) in [(0, 0, 1), (0, 5, 2), (4, 2, 3), (4, 6, 4), (9, 3, 5)] {
        grid.insert_cell(Cell::new(row, column), item(key)).unwrap();
    }
    grid.set_viewport([10.0, 10.0]).unwrap();
    assert!(grid.select_item(&"1".into(), Default::default()));
    assert_eq!(
        grid.move_selection(NavDirection::Right, Default::default())
            .and_then(RowKey::as_str),
        Some("2")
    );
    assert_eq!(grid.scroll_offset(), [50.0, 0.0]);
    assert_selected(&grid, &["2"]);

    let ctrl = Modifiers {
        ctrl: true,
        ..Default::default()
    };
    assert_eq!(
        grid.move_selection(NavDirection::Down, ctrl)
            .and_then(RowKey::as_str),
        Some("4")
    );
    assert_selected(&grid, &["2"]);
    assert_eq!(grid.scroll_offset(), [60.0, 40.0]);
    let shift = Modifiers {
        shift: true,
        ..Default::default()
    };
    assert_eq!(
        grid.move_selection(NavDirection::Down, shift)
            .and_then(RowKey::as_str),
        Some("5")
    );
    assert_eq!(grid.scroll_offset(), [30.0, 90.0]);
    assert_selected(&grid, &["2", "3", "4", "5"]);
    assert!(grid.move_selection(NavDirection::Down, shift).is_none());
    assert_selected(&grid, &["2", "3", "4", "5"]);
}

#[test]
fn selection_uses_dispatched_clicks_and_arrows_without_realizing_the_range() {
    let mut grid = responsive();
    grid.set_sections(vec![GridSection {
        items: (1..=8).map(item).collect(),
        ..Default::default()
    }])
    .unwrap();
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Px(80.0);
            style.height = Length::Px(20.0);
            style.focus_mode = fret_core::FocusMode::All;
            style.overflow_x = Overflow::Clip;
            style.overflow_y = Overflow::Clip;
        }),
    );
    grid.set_viewport([80.0, 20.0]).unwrap();
    grid.sync_nodes(&mut tree, root, &[], |_, _| {}).unwrap();
    tree.layout(LayoutPass::new(ViewportMetrics::new([80.0, 20.0])));

    let mut click = |grid: &mut Grid, point, modifiers| {
        tree.set_input_modifiers(modifiers);
        let down = PointerPhase::Down(PointerButton::Primary).at(PointerId::Mouse, point);
        let up = PointerPhase::Up(PointerButton::Primary).at(PointerId::Mouse, point);
        let mut response = tree.dispatch(root, down.clone(), Default::default());
        assert!(!grid.handle_selection_input(&mut tree, &down, &mut response));
        let mut response = tree.dispatch(root, up.clone(), Default::default());
        assert!(grid.handle_selection_input(&mut tree, &up, &mut response));
    };
    click(&mut grid, [5.0, 5.0], Modifiers::default());
    click(&mut grid, [45.0, 5.0], Modifiers::PRIMARY);
    assert_selected(&grid, &["1", "2"]);
    assert_eq!(tree.focused(), Some(root));

    let arrow = InputEvent::KeyDown {
        stroke: KeyStroke::logical(
            KeyCode::Arrow(NavDirection::Down),
            Modifiers {
                shift: true,
                ..Default::default()
            },
        ),
        repeat: false,
    };
    let mut response = tree.dispatch(root, arrow.clone(), Default::default());
    assert_eq!(tree.input_control_key(), Some(root));
    assert!(grid.handle_selection_input(&mut tree, &arrow, &mut response));
    assert_selected(&grid, &["2", "3", "4"]);
    assert_eq!(grid.scroll_offset(), [0.0, 20.0]);
    assert!(grid.node(&GridSlot::Item("4".into())).is_none());
    grid.sync_nodes(&mut tree, root, &[], |_, _| {}).unwrap();
    let selected = grid.node(&GridSlot::Item("4".into())).unwrap();
    assert!(tree.pseudo_state(selected).contains(PseudoState::SELECTED));
    assert_eq!(tree.children(root).len(), 2);
    assert_eq!(tree.focused(), Some(root));
}
