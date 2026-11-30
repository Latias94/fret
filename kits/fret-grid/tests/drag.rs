use fret_core::{
    InputEvent, NodeId, NodeKind, NodeStyle, PointerButton, PointerId, UiAction, UiTree, UiValue,
    input::{DropZone, PointerPhase},
    layout::{LayoutPass, Length, Overflow, ViewportMetrics},
};
use fret_data::{DataStore, parse_blueprint, patch::MountOptions};
use fret_grid::{
    Cell, DATA_GRID_TAG, Grid, GridItem, GridLayout, GridMounts, GridSection, GridSlot,
};
use fret_render::Rect;

const POINTER: PointerId = PointerId::Mouse;
const PRIMARY: PointerButton = PointerButton::Primary;

fn item(key: u32) -> GridItem {
    GridItem {
        key,
        value: UiValue::Str(format!("Item {key}").into()),
    }
}

fn responsive(keys: &[u32]) -> Grid {
    let mut grid = Grid::new(GridLayout::Responsive {
        tile_width: 40.0,
        tile_height: 20.0,
        header_height: 8.0,
    })
    .unwrap();
    grid.set_sections(vec![GridSection {
        items: keys.iter().copied().map(item).collect(),
        ..Default::default()
    }])
    .unwrap();
    grid
}

fn keys(grid: &Grid) -> Vec<u32> {
    grid.sections().unwrap()[0]
        .items
        .iter()
        .map(|item| item.key)
        .collect()
}

fn surface(grid: &mut Grid) -> (UiTree, NodeId) {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            (style.overflow_x, style.overflow_y) = (Overflow::Clip, Overflow::Clip);
            style.width = Length::Px(80.0);
            style.height = Length::Px(60.0);
        }),
    );
    grid.set_viewport([80.0, 60.0]).unwrap();
    layout(grid, &mut tree, root);
    (tree, root)
}

fn layout(grid: &mut Grid, tree: &mut UiTree, root: NodeId) {
    grid.sync_nodes(tree, root, &[], |_, _| {}).unwrap();
    tree.layout(LayoutPass::new(ViewportMetrics::new([80.0, 60.0])));
}

fn start_drag(tree: &mut UiTree, root: NodeId, start: [f32; 2]) {
    assert!(
        tree.dispatch(
            root,
            PointerPhase::Down(PRIMARY).at(POINTER, start),
            Default::default()
        )
        .consumed
    );
    let _ = tree.dispatch(
        root,
        PointerPhase::Move([8.0, 0.0]).at(POINTER, [start[0] + 8.0, start[1]]),
        Default::default(),
    );
    assert!(tree.drag_session().is_some());
}

fn route(tree: &mut UiTree, root: NodeId, destination: &Grid, source: &Grid, event: InputEvent) {
    let _ = tree.dispatch(
        root,
        event,
        fret_core::DispatchOptions {
            drop_allowed: Some(&|_, _, target, payload, zone| {
                destination.allows_drop_from(source, target, payload, zone)
            }),
            ..Default::default()
        },
    );
}

fn take_drop(tree: &mut UiTree) -> UiAction {
    let mut actions = tree.drain_actions();
    let action = actions.next().expect("successful drop");
    assert!(matches!(action, UiAction::DragDrop { .. }));
    assert!(actions.next().is_none());
    action
}

#[test]
fn responsive_reorder_applies_after_release_and_survives_cancel_and_veto() {
    let mut grid = responsive(&[10, 20, 30]);
    let (mut tree, root) = surface(&mut grid);
    let source = grid.node(GridSlot::Item(10)).unwrap();
    let target = grid.node(GridSlot::Item(30)).unwrap();
    assert_eq!(tree.bounds(target), Some(Rect::new(0.0, 20.0, 40.0, 20.0)));
    let at = [5.0, 37.0];

    for cancel in [true, false] {
        start_drag(&mut tree, root, [5.0, 5.0]);
        route(
            &mut tree,
            root,
            &grid,
            &grid,
            PointerPhase::Move([0.0, 32.0]).at(POINTER, at),
        );
        assert_eq!(tree.drag_over(), Some((target, DropZone::After)));
        assert_eq!(
            grid.drag_item(tree.drag_session().unwrap()),
            Some(&item(10))
        );
        assert_eq!(keys(&grid), [10, 20, 30]);
        if cancel {
            let _ = tree.dispatch(
                root,
                InputEvent::PointerCancel { id: POINTER },
                Default::default(),
            );
        } else {
            let _ = tree.dispatch(
                root,
                PointerPhase::Up(PRIMARY).at(POINTER, at),
                fret_core::DispatchOptions {
                    drop_allowed: Some(&|_, _, _, _, _| false),
                    ..Default::default()
                },
            );
        }
        assert!(tree.drain_actions().next().is_none());
        assert_eq!(keys(&grid), [10, 20, 30]);
    }

    start_drag(&mut tree, root, [5.0, 5.0]);
    route(
        &mut tree,
        root,
        &grid,
        &grid,
        PointerPhase::Up(PRIMARY).at(POINTER, at),
    );
    let action = take_drop(&mut tree);
    assert!(grid.apply_drop(&tree, &action, None).unwrap());
    assert_eq!(keys(&grid), [20, 30, 10]);
    assert!(!grid.apply_drop(&tree, &action, None).unwrap());
    layout(&mut grid, &mut tree, root);
    assert_eq!(grid.node(GridSlot::Item(10)), Some(source));
    assert_eq!(tree.bounds(source), Some(Rect::new(0.0, 20.0, 40.0, 20.0)));
}

#[test]
fn adjacent_local_drop_that_keeps_order_is_not_offered() {
    let mut grid = responsive(&[10, 20, 30]);
    let (mut tree, root) = surface(&mut grid);
    start_drag(&mut tree, root, [5.0, 10.0]);
    let target = grid.node(GridSlot::Item(20)).unwrap();
    let session = tree.drag_session().unwrap();
    assert!(!grid.allows_drop_from(&grid, target, session.payload(), DropZone::Before));
    assert!(grid.allows_drop_from(&grid, target, session.payload(), DropZone::After));
}

fn start_transfer(
    origin: &Grid,
    tree: &mut UiTree,
    root: NodeId,
    destination: &mut UiTree,
    destination_root: NodeId,
) {
    start_drag(tree, root, [5.0, 5.0]);
    let session = tree.take_drag_session().unwrap();
    assert_eq!(origin.drag_item(&session), Some(&item(1)));
    destination
        .resume_drag_session(destination_root, session, [5.0, 5.0])
        .unwrap();
    let _ = tree.dispatch(
        root,
        PointerPhase::Up(PRIMARY).at(POINTER, [5.0, 5.0]),
        Default::default(),
    );
}

#[test]
fn detached_drag_moves_the_original_item_only_to_a_legal_cell() {
    let mut origin = responsive(&[1, 2]);
    origin.select_marquee([0.0, 0.0], [10.0, 10.0], false);
    let (mut origin_tree, origin_root) = surface(&mut origin);
    let mut destination = Grid::new(GridLayout::Matrix {
        row_heights: vec![20.0; 3],
        column_widths: vec![40.0; 2],
    })
    .unwrap();
    let occupied = Cell::new(0, 0);
    let stale = Cell::new(0, 1);
    let empty = Cell::new(1, 1);
    destination.insert_cell(occupied, item(9)).unwrap();
    let (mut destination_tree, destination_root) = surface(&mut destination);

    start_transfer(
        &origin,
        &mut origin_tree,
        origin_root,
        &mut destination_tree,
        destination_root,
    );
    route(
        &mut destination_tree,
        destination_root,
        &destination,
        &origin,
        PointerPhase::Up(PRIMARY).at(POINTER, [5.0, 5.0]),
    );
    assert!(destination_tree.drain_actions().next().is_none());
    assert_eq!(keys(&origin), [1, 2]);
    assert_eq!(destination.item_at(occupied), Some(&item(9)));

    start_transfer(
        &origin,
        &mut origin_tree,
        origin_root,
        &mut destination_tree,
        destination_root,
    );
    route(
        &mut destination_tree,
        destination_root,
        &destination,
        &origin,
        PointerPhase::Up(PRIMARY).at(POINTER, [45.0, 5.0]),
    );
    let action = take_drop(&mut destination_tree);
    destination.insert_cell(stale, item(90)).unwrap();
    assert!(
        !destination
            .apply_drop(&destination_tree, &action, Some(&mut origin))
            .unwrap()
    );
    assert_eq!(keys(&origin), [1, 2]);
    assert_eq!(destination.item_at(stale), Some(&item(90)));

    start_transfer(
        &origin,
        &mut origin_tree,
        origin_root,
        &mut destination_tree,
        destination_root,
    );
    route(
        &mut destination_tree,
        destination_root,
        &destination,
        &origin,
        PointerPhase::Up(PRIMARY).at(POINTER, [45.0, 25.0]),
    );
    let action = take_drop(&mut destination_tree);
    assert!(matches!(action, UiAction::DragDrop { source: None, .. }));
    assert!(
        destination
            .apply_drop(&destination_tree, &action, Some(&mut origin))
            .unwrap()
    );
    assert_eq!(keys(&origin), [2]);
    assert_eq!(destination.item_at(empty), Some(&item(1)));
    assert!(origin.selected().is_empty());
    assert!(destination.selected().contains(&1));
    assert!(
        !destination
            .apply_drop(&destination_tree, &action, Some(&mut origin))
            .unwrap()
    );

    layout(&mut destination, &mut destination_tree, destination_root);
    start_drag(&mut destination_tree, destination_root, [45.0, 25.0]);
    route(
        &mut destination_tree,
        destination_root,
        &destination,
        &destination,
        PointerPhase::Up(PRIMARY).at(POINTER, [5.0, 5.0]),
    );
    let action = take_drop(&mut destination_tree);
    assert!(
        destination
            .apply_drop(&destination_tree, &action, None)
            .unwrap()
    );
    assert_eq!(destination.item_at(occupied), Some(&item(1)));
    assert_eq!(destination.item_at(empty), Some(&item(9)));
}

#[test]
fn empty_responsive_target_accepts_a_detached_drag_on_its_root() {
    let mut origin = responsive(&[1]);
    let (mut origin_tree, origin_root) = surface(&mut origin);
    let mut target = responsive(&[]);
    let (mut target_tree, target_root) = surface(&mut target);
    start_transfer(
        &origin,
        &mut origin_tree,
        origin_root,
        &mut target_tree,
        target_root,
    );
    route(
        &mut target_tree,
        target_root,
        &target,
        &origin,
        PointerPhase::Up(PRIMARY).at(POINTER, [5.0, 5.0]),
    );
    let action = take_drop(&mut target_tree);
    assert!(
        target
            .apply_drop(&target_tree, &action, Some(&mut origin))
            .unwrap()
    );
    assert!(keys(&origin).is_empty());
    assert_eq!(keys(&target), [1]);
    assert_eq!((origin.row_count(), target.row_count()), (0, 1));
}

#[test]
fn sibling_mounted_grids_transfer_items_in_one_tree() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let source = r#"
        template Transfer {
            box width=160 height=60 flex-direction=row {
                data_grid id=origin tile-width=40 tile-height=20 width=80 height=60 overflow=clip
                data_grid id=destination tile-width=40 tile-height=20 width=80 height=60 overflow=clip
            }
        }
    "#;
    let mounted = parse_blueprint(source)
        .unwrap()
        .compile(&[DATA_GRID_TAG])
        .unwrap()
        .mount(
            &mut tree,
            &mut store,
            "Transfer",
            MountOptions {
                track_changes: true,
                ..Default::default()
            },
        )
        .unwrap();
    let root = mounted.root();
    let container = tree.children(root)[0];
    let origin = tree.children(container)[0];
    let destination = tree.children(container)[1];
    let mut grids = GridMounts::default();
    let delta = mounted.take_delta(&mut store);
    let errors = grids.apply_delta(&mut tree, &store, &mounted, &delta, |_, _| {});
    assert!(errors.is_empty(), "{errors:?}");

    grids
        .get_mut(origin)
        .unwrap()
        .set_sections(vec![GridSection {
            items: vec![item(1), item(2)],
            ..Default::default()
        }])
        .unwrap();
    for id in [origin, destination] {
        let grid = grids.get_mut(id).unwrap();
        grid.set_viewport([80.0, 60.0]).unwrap();
        grid.sync_nodes(&mut tree, id, &[], |_, _| {}).unwrap();
    }
    tree.layout(LayoutPass::new(ViewportMetrics::new([160.0, 60.0])));

    let item_node = grids.get(origin).unwrap().node(GridSlot::Item(1)).unwrap();
    let from = tree.visual_bounds(item_node).unwrap();
    let to = tree.visual_bounds(destination).unwrap();
    start_drag(&mut tree, root, [from.x + 5.0, from.y + 5.0]);
    route(
        &mut tree,
        root,
        grids.get(destination).unwrap(),
        grids.get(origin).unwrap(),
        PointerPhase::Up(PRIMARY).at(POINTER, [to.x + 5.0, to.y + 5.0]),
    );
    let action = take_drop(&mut tree);
    assert!(matches!(
        &action,
        UiAction::DragDrop { source: Some(node), target, .. }
            if *node == item_node && *target == destination
    ));
    assert!(
        grids
            .apply_drop(&tree, origin, destination, &action)
            .unwrap()
    );
    assert_eq!(keys(grids.get(origin).unwrap()), [2]);
    assert_eq!(grids.get(destination).unwrap().item(1), Some(&item(1)));
    assert!(
        !grids
            .apply_drop(&tree, origin, destination, &action)
            .unwrap()
    );
}
