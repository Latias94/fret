use fret_core::semantics::SemanticsRole;
use fret_core::{NodeKind, NodeStyle, PseudoState, UiTree, UiValue};
use fret_grid::{
    Cell, Grid, GridCategory, GridItem, GridLayout, GridOptions, GridSection, GridSlot,
    ScrollAnchor,
};

fn item(key: u32) -> GridItem {
    GridItem {
        key,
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
            key,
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
        plan.tiles.iter().map(|tile| tile.slot).collect::<Vec<_>>(),
        (3..9).map(GridSlot::Item).collect::<Vec<_>>()
    );

    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    grid.sync_nodes(&mut tree, root, &[], |_, _| {}).unwrap();
    let key = GridSlot::Item(3);
    let stable = grid.node(key).unwrap();
    tree.set_focus(Some(stable));

    grid.set_viewport([79.0, 40.0]).unwrap();
    assert_eq!((grid.lanes(), grid.row_count()), (1, 13));
    assert_eq!(grid.cell_of(3), Some(Cell::new(3, 0)));
    grid.sync_nodes(&mut tree, root, &[Cell::new(3, 0)], |_, _| {})
        .unwrap();
    assert_eq!(grid.node(key), Some(stable));
    assert_eq!(tree.focused(), Some(stable));
    assert_eq!(tree.children(root).len(), 3);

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
    assert_eq!(grid.cell_of(7), Some(Cell::new(0, 0)));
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
    assert_eq!(grid.item(1), None);
    assert_eq!(grid.cell_of(1), None);
    assert_eq!(grid.selected().iter().copied().collect::<Vec<_>>(), [2]);
    grid.insert_cell(left, item(1)).unwrap();
    grid.clear_selection();
    assert!(grid.selected().is_empty());
    assert_eq!(grid.item_at(left), Some(&item(1)));
}

#[test]
fn sparse_matrix_virtualizes_both_axes_and_keeps_only_the_pinned_cell() {
    let mut grid = Grid::new(GridLayout::Matrix {
        row_heights: vec![10.0; 100_000],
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
    let pin = Cell::new(99_999, 199);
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
    let plan = grid.plan(&[pin, pin, Cell::new(100_000, 0)]);
    assert_eq!(
        (plan.visible_rows, plan.visible_columns),
        (50_000..50_002, 100..102)
    );
    assert_eq!(plan.tiles.len(), 5);
    assert_eq!(
        (plan.tiles[4].cell, plan.tiles[4].slot),
        (pin, GridSlot::Item(1))
    );
    assert_eq!((plan.tiles[0].rect.x, plan.tiles[0].rect.y), (0.0, 0.0));

    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    for scroll in [[0.0, 0.0], [804.0, 500_015.0], [1_000.0, 960_000.0]] {
        grid.scroll_to(scroll);
        let plan = grid.sync_nodes(&mut tree, root, &[pin], |_, _| {}).unwrap();
        assert!(tree.children(root).len() <= 7);
        let pinned = grid.node(GridSlot::Item(1)).unwrap();
        let sem = tree.semantic_node(pinned).unwrap();
        assert_eq!(
            (sem.role, sem.position_in_set, sem.size_of_set),
            (SemanticsRole::Option, Some(20_000_000), None)
        );
        let first = grid.node(plan.tiles[0].slot).unwrap();
        let sem = tree.semantic_node(first).unwrap();
        assert_eq!(sem.role, SemanticsRole::Option);
        if scroll == [804.0, 500_015.0] {
            assert_eq!(sem.position_in_set, Some(10_000_101));
        }
    }
    let sem = tree.semantic_node(root).unwrap();
    assert_eq!(
        (sem.role, sem.size_of_set),
        (SemanticsRole::ListBox, Some(20_000_000))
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
fn sticky_header_pushes_off_and_retains_its_keyed_node() {
    let mut grid = responsive();
    grid.set_sections(vec![section(100, 1..=3), section(200, 5..=6)])
        .unwrap();
    grid.set_viewport([80.0, 20.0]).unwrap();
    grid.scroll_to([0.0, 44.0]);
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let plan = grid.sync_nodes(&mut tree, root, &[], |_, _| {}).unwrap();
    assert_eq!(plan.sticky, Some(100));
    assert_eq!(plan.visible_rows, 2..5);
    let tile = plan.tiles.last().unwrap();
    assert_eq!(
        (tile.slot, tile.rect.y, tile.rect.width),
        (GridSlot::Header(100), -4.0, 80.0)
    );
    assert_eq!(
        tree.children(root).last().copied(),
        grid.node(GridSlot::Header(100))
    );
    let next = grid.node(GridSlot::Header(200)).unwrap();

    grid.scroll_to([0.0, 48.0]);
    let plan = grid.sync_nodes(&mut tree, root, &[], |_, _| {}).unwrap();
    assert_eq!(plan.sticky, Some(200));
    assert_eq!(plan.tiles.last().unwrap().rect.y, 0.0);
    assert_eq!(grid.node(GridSlot::Header(200)), Some(next));
    assert_eq!(tree.children(root).last().copied(), Some(next));
    let sem = tree.semantic_node(next).unwrap();
    assert_eq!(
        (sem.role, sem.position_in_set, sem.size_of_set),
        (SemanticsRole::Text, None, None)
    );
    let item = grid.node(GridSlot::Item(5)).unwrap();
    let sem = tree.semantic_node(item).unwrap();
    assert_eq!(
        (sem.role, sem.position_in_set, sem.size_of_set),
        (SemanticsRole::Option, Some(4), None)
    );
    assert_eq!(tree.semantic_node(root).unwrap().size_of_set, Some(5));

    grid.set_sections(vec![section(100, 1..=4), section(200, 5..=6)])
        .unwrap();
    grid.sync_nodes(&mut tree, root, &[], |_, _| {}).unwrap();
    assert_eq!(grid.node(GridSlot::Item(5)), Some(item));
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
    assert_eq!(grid.selected().iter().copied().collect::<Vec<_>>(), [2, 3]);
    grid.select_marquee([30.0, 50.0], [31.0, 60.0], true);
    assert_eq!(
        grid.selected().iter().copied().collect::<Vec<_>>(),
        [2, 3, 4]
    );

    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    grid.sync_nodes(&mut tree, root, &[], |_, _| {}).unwrap();
    let focused = grid.node(GridSlot::Item(1)).unwrap();
    assert!(!tree.pseudo_state(focused).contains(PseudoState::SELECTED));
    tree.set_focus(Some(focused));
    grid.scroll_to([10.0, 0.0]);
    grid.sync_nodes(&mut tree, root, &[], |_, _| {}).unwrap();
    let node = grid.node(GridSlot::Item(2)).unwrap();
    assert_eq!(node, focused);
    assert_eq!(tree.focused(), None);
    assert!(tree.pseudo_state(node).contains(PseudoState::SELECTED));
}
