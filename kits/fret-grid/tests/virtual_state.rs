use fret_core::{
    FocusMode, NodeId, NodeKind, NodeStyle, SeatId, UiTree, UiValue,
    layout::{LayoutPass, ViewportMetrics},
};
use fret_grid::{Cell, Grid, GridItem, GridLayout, GridOptions, GridSlot, PoolChange};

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
    let mut tree = UiTree::new();
    let surface = tree.spawn(NodeKind::Box, NodeStyle::default());
    let owner = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| style.focus_mode = FocusMode::All),
    );
    tree.append_child(surface, owner).unwrap();
    sync(&mut grid, &mut tree, owner);
    (grid, tree, surface, owner)
}

fn sync(grid: &mut Grid, tree: &mut UiTree, owner: NodeId) {
    grid.sync_nodes(tree, owner, &[], |_, _| {}).unwrap();
    tree.layout(LayoutPass::new(ViewportMetrics::new([20.0; 2])));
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
        assert!(grid.focus_item(&mut tree, surface, SeatId::PRIMARY, "first"));
        assert!(grid.focus_item(&mut tree, surface, other, "last"));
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
        assert_eq!(
            tree.focused(),
            grid.node(&GridSlot::Item("first".into())),
            "{operations:?}"
        );
        if expected_other.is_none() {
            sync(&mut grid, &mut tree, owner);
            grid.settle_focus(&mut tree);
            assert_eq!(grid.scroll_offset(), [180.0, 180.0]);
        }
        assert_eq!(
            tree.focused_for_seat(other),
            expected_other.or_else(|| grid.node(&GridSlot::Item("last".into()))),
            "{operations:?}"
        );
    }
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
