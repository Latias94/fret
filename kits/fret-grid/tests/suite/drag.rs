use fret_base::PoolChange;
use fret_core::{
    DragPreview, InputEvent, NodeId, NodeKind, NodeStyle, PointerButton, PointerId, UiAction,
    UiTree, UiValue,
    input::{DropZone, PointerPhase},
    layout::{LayoutPass, Length, Overflow, ViewportMetrics},
};
use fret_data::{DataStore, parse_blueprint, patch::MountOptions};
use fret_grid::{
    Cell, DATA_GRID_TAG, Grid, GridCategory, GridItem, GridLayout, GridMounts, GridOptions,
    GridSection, GridSlot,
};
use fret_inspector::asset::{AssetId, asset_drag_payload};
use fret_render::{Color, Rect};

const POINTER: PointerId = PointerId::Mouse;
const PRIMARY: PointerButton = PointerButton::Primary;

fn item(key: &str) -> GridItem {
    GridItem {
        key: key.into(),
        value: UiValue::Str(format!("Item {key}").into()),
    }
}

fn responsive(keys: &[&str]) -> Grid {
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

fn keys(grid: &Grid) -> Vec<&str> {
    grid.sections().unwrap()[0]
        .items
        .iter()
        .map(|item| item.key.as_str().unwrap())
        .collect()
}

fn node(grid: &Grid, key: &str) -> NodeId {
    grid.node(&GridSlot::Item(key.into())).unwrap()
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
    let UiAction::DragDrop { source, target, .. } = action else {
        panic!("expected a drop")
    };
    let action = if let Some(source) = source {
        let terminal = actions.next().expect("source drop receipt");
        assert!(
            matches!(&terminal, UiAction::DragEnd { source: from, destination, .. }
            if *from == source && destination.target == target)
        );
        terminal
    } else {
        action
    };
    assert!(actions.next().is_none());
    action
}

fn take_transfer(origin: &mut UiTree, destination: &mut UiTree) -> UiAction {
    let UiAction::DragDrop {
        source: None,
        target,
        ..
    } = take_drop(destination)
    else {
        panic!("expected cross-tree drop");
    };
    origin.flush_drag_events();
    origin
        .drain_actions()
        .find(|action| matches!(action, UiAction::DragEnd { destination, .. } if destination.target == target))
        .expect("source drop receipt for the accepted destination")
}

#[test]
fn responsive_reorder_applies_after_release_and_survives_cancel_and_veto() {
    let mut grid = responsive(&["asset:木", "asset:metal", "asset:tile"]);
    let (mut tree, root) = surface(&mut grid);
    let source = node(&grid, "asset:木");
    let target = node(&grid, "asset:tile");
    assert_eq!(tree.bounds(target), Some(Rect::new(0.0, 20.0, 40.0, 20.0)));
    let at = [35.0, 22.0];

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
            Some(&item("asset:木"))
        );
        assert_eq!(keys(&grid), ["asset:木", "asset:metal", "asset:tile"]);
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
        assert!(matches!(
            tree.drain_actions().collect::<Vec<_>>().as_slice(),
            [UiAction::DragCancel { .. }]
        ));
        assert_eq!(keys(&grid), ["asset:木", "asset:metal", "asset:tile"]);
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
    assert_eq!(keys(&grid), ["asset:metal", "asset:tile", "asset:木"]);
    assert!(!grid.apply_drop(&tree, &action, None).unwrap());
    layout(&mut grid, &mut tree, root);
    assert_eq!(node(&grid, "asset:木"), source);
    assert_eq!(tree.bounds(source), Some(Rect::new(0.0, 20.0, 40.0, 20.0)));
}

#[test]
fn adjacent_local_drop_that_keeps_order_is_not_offered() {
    let mut grid = responsive(&["10", "20", "30"]);
    let (mut tree, root) = surface(&mut grid);
    start_drag(&mut tree, root, [5.0, 10.0]);
    let target = node(&grid, "20");
    let session = tree.drag_session().unwrap();
    assert!(!grid.allows_drop_from(&grid, target, session.payload(), DropZone::Before));
    assert!(grid.allows_drop_from(&grid, target, session.payload(), DropZone::After));
}

#[test]
fn mapped_project_payload_survives_transfer_and_does_not_reorder_the_grid() {
    let mut origin = responsive(&["tile-without-project-id", "2"]);
    let asset = AssetId(u64::MAX);
    origin.set_drag_payload_mapper(move |item| {
        (item.key.as_str() == Some("tile-without-project-id")).then(|| asset_drag_payload(asset))
    });
    let (mut origin_tree, origin_root) = surface(&mut origin);
    let mut target_tree = UiTree::new();
    let target = target_tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Px(80.0);
            style.height = Length::Px(60.0);
        }),
    );
    target_tree.set_drop_target(
        target,
        Some(fret_core::input::DropTarget::new(
            asset_drag_payload(asset).kind,
        )),
    );
    target_tree.layout(LayoutPass::new(ViewportMetrics::new([80.0, 60.0])));

    start_drag(&mut origin_tree, origin_root, [5.0, 5.0]);
    layout(&mut origin, &mut origin_tree, origin_root);
    let session = origin_tree.take_drag_session().unwrap();
    assert_eq!(session.payload(), &asset_drag_payload(asset));
    assert!(origin.drag_item(&session).is_none());
    target_tree
        .resume_drag_session(target, session, [5.0, 5.0])
        .unwrap();
    let _ = target_tree.dispatch(
        target,
        PointerPhase::Up(PRIMARY).at(POINTER, [5.0, 5.0]),
        Default::default(),
    );
    let action = take_drop(&mut target_tree);
    assert!(matches!(
        action,
        UiAction::DragDrop { source: None, ref payload, .. }
            if *payload == asset_drag_payload(asset)
    ));
    assert_eq!(keys(&origin), ["tile-without-project-id", "2"]);
}

#[test]
fn mapped_payload_changes_or_disabling_cancel_local_drags_during_sync() {
    let mut grid = responsive(&["source"]);
    let original = AssetId(41);
    let replacement = AssetId(42);
    grid.set_drag_payload_mapper(move |_| Some(asset_drag_payload(original)));
    let (mut tree, root) = surface(&mut grid);
    let source = node(&grid, "source");
    let point = [5.0, 5.0];

    start_drag(&mut tree, root, point);
    grid.set_drag_payload_mapper(move |_| Some(asset_drag_payload(original)));
    layout(&mut grid, &mut tree, root);
    assert!(tree.drag_source_active(source));
    assert_eq!(
        tree.drag_session().unwrap().payload(),
        &asset_drag_payload(original)
    );
    assert!(tree.pending_actions().is_empty());

    for (retired, next) in [(original, Some(replacement)), (replacement, None)] {
        grid.set_drag_payload_mapper(move |_| next.map(asset_drag_payload));
        layout(&mut grid, &mut tree, root);
        assert!(tree.drag_session().is_none());
        assert!(!tree.drag_source_active(source));
        assert!(tree.layers().paint_order().next().is_none());
        assert!(
            tree.dispatch(
                root,
                PointerPhase::Up(PRIMARY).at(POINTER, point),
                Default::default()
            )
            .consumed
        );
        assert!(
            matches!(tree.drain_actions().collect::<Vec<_>>().as_slice(),
            [UiAction::DragCancel { source: cancelled, payload, .. }]
                if *cancelled == source && *payload == asset_drag_payload(retired))
        );
        if let Some(next) = next {
            start_drag(&mut tree, root, point);
            assert_eq!(
                tree.drag_session().unwrap().payload(),
                &asset_drag_payload(next)
            );
        }
    }
    for (phase, point) in [
        (PointerPhase::Down(PRIMARY), point),
        (PointerPhase::Move([8.0, 0.0]), [13.0, 5.0]),
    ] {
        let _ = tree.dispatch(root, phase.at(POINTER, point), Default::default());
    }
    assert!(tree.drag_session().is_none());
    let _ = tree.dispatch(
        root,
        PointerPhase::Up(PRIMARY).at(POINTER, [13.0, 5.0]),
        Default::default(),
    );
    grid.clear_drag_payload_mapper();
    layout(&mut grid, &mut tree, root);
    start_drag(&mut tree, root, point);
    assert_eq!(
        grid.drag_item(tree.drag_session().unwrap()),
        Some(&item("source"))
    );
}

#[test]
fn mapped_payload_changes_and_disabling_revoke_transferred_drags() {
    let original = AssetId(41);
    let payload = asset_drag_payload(original);
    for replacement in [Some(AssetId(42)), None] {
        let mut grid = responsive(&["source"]);
        grid.set_drag_payload_mapper(move |_| Some(asset_drag_payload(original)));
        let (mut origin, root) = surface(&mut grid);
        let mut receiver = UiTree::new();
        let target = receiver.spawn(
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.width = Length::Px(80.0);
                style.height = Length::Px(60.0);
            }),
        );
        receiver.set_drop_target(
            target,
            Some(fret_core::input::DropTarget::new(payload.kind)),
        );
        receiver.layout(LayoutPass::new(ViewportMetrics::new([80.0, 60.0])));
        let point = [5.0, 5.0];
        start_drag(&mut origin, root, point);
        receiver
            .resume_drag_session(target, origin.take_drag_session().unwrap(), point)
            .unwrap();
        let _ = receiver.dispatch(
            target,
            PointerPhase::Move([1.0, 0.0]).at(POINTER, point),
            Default::default(),
        );
        assert_eq!(receiver.drag_over(), Some((target, DropZone::Inside)));

        grid.set_drag_payload_mapper(move |_| Some(asset_drag_payload(original)));
        layout(&mut grid, &mut origin, root);
        assert!(receiver.drag_session().unwrap().is_live());

        grid.set_drag_payload_mapper(move |_| replacement.map(asset_drag_payload));
        layout(&mut grid, &mut origin, root);
        assert!(!receiver.drag_session().unwrap().is_live());
        assert!(receiver.active_transfer_drags().next().is_none());
        let _ = receiver.dispatch(
            target,
            PointerPhase::Up(PRIMARY).at(POINTER, point),
            Default::default(),
        );
        assert!(receiver.drag_session().is_none());
        assert_eq!(receiver.drag_over(), None);
        assert!(receiver.drain_actions().next().is_none());
        assert!(
            matches!(origin.drain_actions().collect::<Vec<_>>().as_slice(),
            [UiAction::DragCancel { source, payload: cancelled, .. }]
                if *source == node(&grid, "source") && *cancelled == payload)
        );
    }
}

#[test]
fn mapped_slot_bind_can_customize_the_preview_and_keep_it_after_a_payload_change() {
    let mut grid = responsive(&["source"]);
    grid.set_drag_payload_mapper(|_| Some(asset_drag_payload(AssetId(41))));
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Px(80.0);
            style.height = Length::Px(60.0);
        }),
    );
    grid.set_viewport([80.0, 60.0]).unwrap();
    let marker = Color::from_srgb8(20, 80, 170, 255);
    grid.sync_nodes(&mut tree, root, &[], |tree, change| {
        if let PoolChange::Bind { node, .. } = change {
            let preview = DragPreview::node(
                Some(NodeKind::Box),
                NodeStyle::default().with(|style| style.background = marker),
            );
            assert!(tree.set_drag_preview(node, Some(preview)));
        }
    })
    .unwrap();
    layout(&mut grid, &mut tree, root);

    for id in [AssetId(41), AssetId(42)] {
        grid.set_drag_payload_mapper(move |_| Some(asset_drag_payload(id)));
        layout(&mut grid, &mut tree, root);
        start_drag(&mut tree, root, [5.0, 5.0]);
        assert_eq!(
            tree.drag_session().unwrap().payload(),
            &asset_drag_payload(id)
        );
        let preview = tree.layers().paint_order().next().unwrap().root;
        assert_eq!(tree.style(preview).unwrap().background, marker);
        let _ = tree.dispatch(
            root,
            InputEvent::PointerCancel { id: POINTER },
            Default::default(),
        );
    }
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
    assert_eq!(origin.drag_item(&session), Some(&item("1")));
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
    let mut origin = responsive(&["1", "2"]);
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
    destination.insert_cell(occupied, item("9")).unwrap();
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
    assert_eq!(keys(&origin), ["1", "2"]);
    assert_eq!(destination.item_at(occupied), Some(&item("9")));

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
    let action = take_transfer(&mut origin_tree, &mut destination_tree);
    destination.insert_cell(stale, item("90")).unwrap();
    assert!(
        !destination
            .apply_drop(&destination_tree, &action, Some(&mut origin))
            .unwrap()
    );
    assert_eq!(keys(&origin), ["1", "2"]);
    assert_eq!(destination.item_at(stale), Some(&item("90")));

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
    let action = take_transfer(&mut origin_tree, &mut destination_tree);
    assert!(
        destination
            .apply_drop(&destination_tree, &action, Some(&mut origin))
            .unwrap()
    );
    assert_eq!(keys(&origin), ["2"]);
    assert_eq!(destination.item_at(empty), Some(&item("1")));
    assert!(origin.selected().is_empty());
    assert!(destination.selected().contains(&"1".into()));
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
    assert_eq!(destination.item_at(occupied), Some(&item("1")));
    assert_eq!(destination.item_at(empty), Some(&item("9")));
}

#[test]
fn empty_responsive_target_accepts_a_detached_drag_on_its_root() {
    let mut origin = responsive(&["1"]);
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
    let action = take_transfer(&mut origin_tree, &mut target_tree);
    assert!(
        target
            .apply_drop(&target_tree, &action, Some(&mut origin))
            .unwrap()
    );
    assert!(keys(&origin).is_empty());
    assert_eq!(keys(&target), ["1"]);
    assert_eq!((origin.row_count(), target.row_count()), (0, 1));
}

#[test]
fn sibling_mounted_grids_transfer_items_in_one_tree() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let source = r#"@fret(1)

template Transfer {
    box {
        width: 160px
        height: 60px
        flex-direction: "row"
        data_grid &origin {
            tile-width: 40
            tile-height: 20
            width: 80px
            height: 60px
            clip-children: true
        }
        data_grid &destination {
            tile-width: 40
            tile-height: 20
            width: 80px
            height: 60px
            clip-children: true
        }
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
    let errors = grids.apply_delta(&mut tree, &store, Some(&mounted), &delta, |_, _| {});
    assert!(errors.is_empty(), "{errors:?}");

    grids
        .get_mut(origin)
        .unwrap()
        .set_sections(vec![GridSection {
            items: vec![item("1"), item("2")],
            ..Default::default()
        }])
        .unwrap();
    for id in [origin, destination] {
        let grid = grids.get_mut(id).unwrap();
        grid.set_viewport([80.0, 60.0]).unwrap();
        grid.sync_nodes(&mut tree, id, &[], |_, _| {}).unwrap();
    }
    tree.layout(LayoutPass::new(ViewportMetrics::new([160.0, 60.0])));

    let item_node = node(grids.get(origin).unwrap(), "1");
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
        UiAction::DragEnd { source: node, destination: receipt, .. }
            if *node == item_node && tree.parent(receipt.target) == Some(destination)
    ));
    assert!(
        grids
            .apply_drop(&tree, origin, destination, &action)
            .unwrap()
    );
    assert_eq!(keys(grids.get(origin).unwrap()), ["2"]);
    assert_eq!(
        grids.get(destination).unwrap().item(&"1".into()),
        Some(&item("1"))
    );
    assert!(
        !grids
            .apply_drop(&tree, origin, destination, &action)
            .unwrap()
    );
}

#[test]
fn local_scroll_keeps_both_attached_and_detached_drag_sources_alive() {
    for detached in [false, true] {
        let mut grid = responsive(&["drag", "2", "3", "4", "5", "6", "7", "8", "9", "drop"]);
        grid.set_options(GridOptions {
            overscan: 0,
            ..Default::default()
        });
        let (mut tree, root) = surface(&mut grid);
        let source = node(&grid, "drag");
        start_drag(&mut tree, root, [5.0, 5.0]);
        let session = detached.then(|| tree.take_drag_session().unwrap());

        grid.scroll_to([0.0, 100.0]);
        layout(&mut grid, &mut tree, root);
        assert_eq!(node(&grid, "drag"), source);
        assert!(tree.bounds(source).unwrap().y < 0.0);
        if let Some(session) = session {
            tree.resume_drag_session(root, session, [45.0, 55.0])
                .unwrap();
        }
        assert_eq!(
            grid.drag_item(tree.drag_session().unwrap()),
            Some(&item("drag"))
        );

        let at = [45.0, 57.0];
        let target = node(&grid, "drop");
        route(
            &mut tree,
            root,
            &grid,
            &grid,
            PointerPhase::Move([0.0, 0.0]).at(POINTER, at),
        );
        assert_eq!(tree.drag_over(), Some((target, DropZone::Before)));
        route(
            &mut tree,
            root,
            &grid,
            &grid,
            PointerPhase::Up(PRIMARY).at(POINTER, at),
        );
        let action = take_drop(&mut tree);
        assert!(grid.apply_drop(&tree, &action, None).unwrap());
        assert_eq!(
            keys(&grid),
            ["2", "3", "4", "5", "6", "7", "8", "9", "drag", "drop"]
        );
        grid.scroll_to([0.0, 0.0]);
        layout(&mut grid, &mut tree, root);
        assert!(grid.node(&GridSlot::Item("drag".into())).is_none());
    }
}

#[test]
fn recycled_slot_revokes_a_detached_drag_even_when_its_key_returns() {
    let mut grid = responsive(&["drag"]);
    let (mut tree, root) = surface(&mut grid);
    let source = node(&grid, "drag");
    start_drag(&mut tree, root, [5.0, 5.0]);
    let session = tree.take_drag_session().unwrap();
    assert_eq!(grid.drag_item(&session), Some(&item("drag")));

    for key in ["replacement", "drag"] {
        grid.set_sections(vec![GridSection {
            items: vec![item(key)],
            ..Default::default()
        }])
        .unwrap();
        layout(&mut grid, &mut tree, root);
        assert_eq!(node(&grid, key), source);
        assert!(!session.is_live());
        assert!(grid.drag_item(&session).is_none());
    }
    assert!(tree.resume_drag_session(root, session, [5.0, 5.0]).is_err());
    tree.flush_drag_events();
    assert!(matches!(
        tree.drain_actions().collect::<Vec<_>>().as_slice(),
        [UiAction::DragCancel { source: node, .. }] if *node == source
    ));
}

#[test]
fn accepted_drop_resolves_its_source_after_the_slot_has_recycled() {
    let mut grid = responsive(&["drag", "2", "3", "4", "5", "6", "7", "8", "9", "drop"]);
    grid.set_options(GridOptions {
        overscan: 0,
        ..Default::default()
    });
    let (mut tree, root) = surface(&mut grid);
    start_drag(&mut tree, root, [5.0, 5.0]);
    grid.scroll_to([0.0, 100.0]);
    layout(&mut grid, &mut tree, root);
    route(
        &mut tree,
        root,
        &grid,
        &grid,
        PointerPhase::Up(PRIMARY).at(POINTER, [75.0, 45.0]),
    );
    let action = take_drop(&mut tree);
    layout(&mut grid, &mut tree, root);
    assert!(grid.node(&GridSlot::Item("drag".into())).is_none());
    assert!(grid.apply_drop(&tree, &action, None).unwrap());
    assert_eq!(keys(&grid).last(), Some(&"drag"));
}

#[test]
fn accepted_drop_does_not_move_a_same_key_replacement_at_the_source() {
    let mut grid = responsive(&["source", "target"]);
    let (mut tree, root) = surface(&mut grid);
    start_drag(&mut tree, root, [5.0, 5.0]);
    route(
        &mut tree,
        root,
        &grid,
        &grid,
        PointerPhase::Up(PRIMARY).at(POINTER, [75.0, 5.0]),
    );
    let action = take_drop(&mut tree);
    grid.set_sections(vec![GridSection {
        items: vec![item("target")],
        ..Default::default()
    }])
    .unwrap();
    grid.set_sections(vec![GridSection {
        items: ["source", "target"].map(item).into(),
        ..Default::default()
    }])
    .unwrap();
    assert!(!grid.apply_drop(&tree, &action, None).unwrap());
    assert_eq!(keys(&grid), ["source", "target"]);
}

#[test]
fn accepted_drop_does_not_follow_a_recycled_target_slot() {
    let mut grid = responsive(&["source", "target", "replacement"]);
    let (mut tree, root) = surface(&mut grid);
    let target = node(&grid, "target");
    let identity = tree.semantics_id(target);
    start_drag(&mut tree, root, [5.0, 5.0]);
    route(
        &mut tree,
        root,
        &grid,
        &grid,
        PointerPhase::Up(PRIMARY).at(POINTER, [75.0, 5.0]),
    );
    let action = take_drop(&mut tree);

    grid.set_sections(vec![GridSection {
        items: ["source", "new-target", "replacement"].map(item).into(),
        ..Default::default()
    }])
    .unwrap();
    layout(&mut grid, &mut tree, root);
    assert_eq!(node(&grid, "new-target"), target);
    assert_ne!(tree.semantics_id(target), identity);
    assert!(!grid.apply_drop(&tree, &action, None).unwrap());
    assert_eq!(keys(&grid), ["source", "new-target", "replacement"]);

    grid.set_sections(vec![GridSection {
        items: ["source", "target", "replacement"].map(item).into(),
        ..Default::default()
    }])
    .unwrap();
    layout(&mut grid, &mut tree, root);
    assert_eq!(node(&grid, "target"), target);
    assert!(!grid.apply_drop(&tree, &action, None).unwrap());
    assert_eq!(keys(&grid), ["source", "target", "replacement"]);
}

#[test]
fn delayed_drop_rejects_same_key_responsive_aba_but_allows_content_refresh() {
    for replace in [false, true] {
        let mut grid = responsive(&["source", "target"]);
        let (mut tree, root) = surface(&mut grid);
        start_drag(&mut tree, root, [5.0, 5.0]);
        route(
            &mut tree,
            root,
            &grid,
            &grid,
            PointerPhase::Up(PRIMARY).at(POINTER, [75.0, 5.0]),
        );
        let drop = take_drop(&mut tree);
        if replace {
            grid.set_sections(vec![GridSection {
                items: vec![item("source")],
                ..Default::default()
            }])
            .unwrap();
        }
        grid.set_sections(vec![GridSection {
            items: vec![
                item("source"),
                GridItem {
                    value: "Refreshed".into(),
                    ..item("target")
                },
            ],
            ..Default::default()
        }])
        .unwrap();
        assert_eq!(grid.apply_drop(&tree, &drop, None).unwrap(), !replace);
        if replace {
            layout(&mut grid, &mut tree, root);
            assert!(!grid.apply_drop(&tree, &drop, None).unwrap());
        }
    }
}

#[test]
fn delayed_drop_rejects_same_key_matrix_aba() {
    let mut grid = Grid::new(GridLayout::Matrix {
        row_heights: vec![20.0],
        column_widths: vec![40.0; 2],
    })
    .unwrap();
    let target = Cell::new(0, 1);
    grid.insert_cell(Cell::new(0, 0), item("source")).unwrap();
    grid.insert_cell(target, item("target")).unwrap();
    let (mut tree, root) = surface(&mut grid);
    start_drag(&mut tree, root, [5.0, 5.0]);
    route(
        &mut tree,
        root,
        &grid,
        &grid,
        PointerPhase::Up(PRIMARY).at(POINTER, [65.0, 5.0]),
    );
    let drop = take_drop(&mut tree);
    let same = grid.remove_cell(target).unwrap();
    grid.insert_cell(target, same).unwrap();
    assert!(!grid.apply_drop(&tree, &drop, None).unwrap());
    layout(&mut grid, &mut tree, root);
    assert!(!grid.apply_drop(&tree, &drop, None).unwrap());
}

#[test]
fn empty_root_drop_generation_retires_the_receipt_without_rebinding_visible_rows() {
    let mut origin = responsive(&["1"]);
    let mut destination = responsive(&[]);
    let section = |items| GridSection {
        category: Some(GridCategory {
            key: "category".into(),
            label: "Category".into(),
        }),
        items,
    };
    destination.set_sections(vec![section(vec![])]).unwrap();
    let (mut origin_tree, origin_root) = surface(&mut origin);
    let (mut destination_tree, destination_root) = surface(&mut destination);
    let header = destination
        .node(&GridSlot::Header("category".into()))
        .unwrap();
    let credential = |tree: &UiTree, node| (tree.occupant_id(node), tree.semantics_id(node));
    let root_identity = credential(&destination_tree, destination_root);
    let header_identity = credential(&destination_tree, header);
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
        PointerPhase::Up(PRIMARY).at(POINTER, [65.0, 35.0]),
    );
    let drop = take_transfer(&mut origin_tree, &mut destination_tree);
    destination
        .set_sections(vec![section(vec![item("temporary")])])
        .unwrap();
    destination.set_sections(vec![section(vec![])]).unwrap();
    assert!(
        !destination
            .apply_drop(&destination_tree, &drop, Some(&mut origin))
            .unwrap()
    );
    layout(&mut destination, &mut destination_tree, destination_root);
    assert_eq!(
        credential(&destination_tree, destination_root),
        root_identity
    );
    assert_eq!(credential(&destination_tree, header), header_identity);
    assert!(
        !destination
            .apply_drop(&destination_tree, &drop, Some(&mut origin))
            .unwrap()
    );
    let UiAction::DragEnd { destination, .. } = &drop else {
        panic!("expected a source drop receipt");
    };
    assert!(!destination.is_valid_in(&destination_tree));
}

#[test]
fn drag_of_selected_item_moves_the_ordered_selection_once() {
    let mut grid = responsive(&["one:", "two", "three", "four", "five"]);
    assert!(grid.select_item(&"three".into(), Default::default()));
    assert!(grid.select_item(&"one:".into(), fret_core::Modifiers::PRIMARY));
    let (mut tree, root) = surface(&mut grid);
    start_drag(&mut tree, root, [5.0, 5.0]);
    assert_eq!(
        grid.drag_item(tree.drag_session().unwrap()),
        Some(&item("one:"))
    );
    route(
        &mut tree,
        root,
        &grid,
        &grid,
        PointerPhase::Up(PRIMARY).at(POINTER, [35.0, 45.0]),
    );
    let action = take_drop(&mut tree);
    assert!(grid.apply_drop(&tree, &action, None).unwrap());
    assert_eq!(keys(&grid), ["two", "four", "five", "one:", "three"]);
    assert!(!grid.apply_drop(&tree, &action, None).unwrap());
}

#[test]
fn grid_spring_hover_fires_once_and_retracts_its_deadline_on_leave() {
    use fret_core::{SpringLoad, WakeDemand, WakeReason};
    use std::time::Duration;

    let category = GridCategory {
        key: "band".into(),
        label: "Band".into(),
    };
    let mut grid = responsive(&[]);
    grid.set_sections(vec![GridSection {
        category: Some(category),
        items: ["source", "folder"].map(item).into(),
    }])
    .unwrap();
    let folder = GridSlot::Item("folder".into());
    let band = GridSlot::Header("band".into());
    for target in [&folder, &band] {
        assert!(grid.set_spring_load(
            target.clone(),
            Some(SpringLoad {
                dwell: Duration::from_millis(25)
            })
        ));
    }
    let (mut tree, root) = surface(&mut grid);
    let wake = |tree: &UiTree| {
        tree.surface_wake_snapshot(root, tree.frame_monotonic_ns())
            .unwrap()
            .sources
            .into_iter()
            .find(|source| source.reason == WakeReason::SpringLoad)
            .map(|source| source.demand)
    };
    let tick = |tree: &mut UiTree, ms: u64| {
        tree.sample_frame_time(ms * 1_000_000);
        let _ = tree.tick_animations(0.0);
    };
    let hover = |tree: &mut UiTree, point| {
        let _ = tree.dispatch(
            root,
            PointerPhase::Move([0.0; 2]).at(POINTER, point),
            Default::default(),
        );
    };
    let folder_point = [60.0, 15.0];
    let band_point = [60.0, 5.0];
    tick(&mut tree, 100);
    hover(&mut tree, folder_point);
    assert_eq!(wake(&tree), None);
    start_drag(&mut tree, root, [5.0, 15.0]);
    let drag = tree.drag_session().unwrap().identity();
    hover(&mut tree, folder_point);
    assert_eq!(
        wake(&tree),
        Some(WakeDemand::OneShotDeadline {
            deadline_ns: 125_000_000
        })
    );
    tick(&mut tree, 124);
    assert!(grid.take_spring_load(&mut tree).is_none());
    tick(&mut tree, 125);
    let (slot, event) = grid.take_spring_load(&mut tree).unwrap();
    assert_eq!(slot, folder);
    assert_eq!(event.drag_id, drag);
    assert_eq!(event.target.node, grid.node(&slot).unwrap());
    assert_eq!(wake(&tree), None);
    hover(&mut tree, folder_point);
    tick(&mut tree, 150);
    assert!(grid.take_spring_load(&mut tree).is_none());
    hover(&mut tree, band_point);
    assert_eq!(
        wake(&tree),
        Some(WakeDemand::OneShotDeadline {
            deadline_ns: 175_000_000
        })
    );
    hover(&mut tree, [60.0, 50.0]);
    assert_eq!(wake(&tree), None);
    tick(&mut tree, 200);
    assert!(grid.take_spring_load(&mut tree).is_none());
    hover(&mut tree, band_point);
    tick(&mut tree, 225);
    assert_eq!(grid.take_spring_load(&mut tree).unwrap().0, band);
}
