use fret_core::TransactionSink;
use fret_core::{
    ActiveInputDevice, FocusMode, InputEvent, KeyCode, KeyStroke, Modifiers, NavDirection,
    NodeKind, NodeStyle, Ray3, SeatId, UiTree, WorldUiPanel, WorldUiQuad,
};
use fret_game::{
    inventory::{
        CompareTooltip, GridCell, InventoryFitError, InventoryGrid, InventoryMove,
        InventoryPlaceError, InventoryPlacement, InventoryRotation,
    },
    minimap::{MinimapBoundary, MinimapOrientation, MinimapViewport},
    spatial::{
        MarkerRayDepth, OffscreenIndicator, WorldMarker, WorldMarkerPlacement,
        WorldMarkerProjection, cluster_markers,
    },
};
use fret_render::{ClipPolygon, Rect};

fn cell(column: usize, row: usize) -> GridCell {
    GridCell { row, column }
}

fn key(key: KeyCode) -> InputEvent {
    InputEvent::KeyDown {
        stroke: KeyStroke::logical(key, Modifiers::default()),
        repeat: false,
    }
}

fn gamepad(direction: NavDirection, seat: SeatId) -> InputEvent {
    InputEvent::Navigate {
        direction,
        seat,
        device: ActiveInputDevice::Gamepad,
    }
}

#[derive(Default)]
struct Host {
    moves: Vec<InventoryMove>,
    denied: bool,
}

#[derive(Debug, PartialEq, Eq)]
struct Denied;

impl TransactionSink<InventoryMove> for Host {
    type Receipt = InventoryMove;
    type Rejection = Denied;

    fn apply(&mut self, batch: InventoryMove) -> Result<Self::Receipt, Self::Rejection> {
        self.moves.push(batch);
        if self.denied { Err(Denied) } else { Ok(batch) }
    }
}

#[test]
fn inventory_keyboard_and_gamepad_move_and_rotate_a_multicell_item() {
    let mut grid = InventoryGrid::new(4, 3).unwrap();
    let from = InventoryPlacement::new(cell(1, 0), [2, 1]);
    let single = InventoryPlacement::new(cell(0, 2), [1, 1]);
    grid.set_item(11, from).unwrap();
    grid.set_item(0, single).unwrap();
    let mut host = Host::default();

    for (direction, expected) in [
        (NavDirection::Right, cell(1, 0)),
        (NavDirection::Right, cell(2, 0)),
    ] {
        assert!(
            grid.handle_input(&key(KeyCode::Arrow(direction)), &mut host)
                .unwrap()
        );
        assert_eq!(grid.cursor(), expected);
    }
    let seat = SeatId(4);
    let confirm = InputEvent::Confirm {
        device: ActiveInputDevice::Gamepad,
        seat,
    };
    assert!(grid.handle_input(&confirm, &mut host).unwrap());
    assert_eq!(grid.cursor(), from.anchor);
    assert_eq!(grid.preview().unwrap().placement, from);
    assert!(
        !grid
            .handle_input(&gamepad(NavDirection::DownRight, SeatId(8)), &mut host)
            .unwrap()
    );
    assert!(
        grid.handle_input(&gamepad(NavDirection::Down, seat), &mut host)
            .unwrap()
    );
    assert!(
        grid.handle_input(&gamepad(NavDirection::Right, seat), &mut host)
            .unwrap()
    );
    assert!(
        !grid
            .handle_input(&gamepad(NavDirection::UpLeft, SeatId::PRIMARY), &mut host)
            .unwrap()
    );
    assert_eq!(grid.cursor(), cell(2, 1));
    assert!(grid.handle_input(&confirm, &mut host).unwrap());
    assert_eq!(host.moves.len(), 1);
    assert_eq!(host.moves[0].seat, seat);
    assert_eq!(host.moves[0].from, from);
    assert_eq!(
        host.moves[0].to,
        InventoryPlacement::new(cell(2, 1), [2, 1])
    );
    assert_eq!(grid.occupant(cell(1, 0)), None);
    assert_eq!(grid.occupant(cell(2, 0)), None);
    assert_eq!(grid.occupant(cell(3, 1)), Some(11));

    assert!(grid.handle_input(&key(KeyCode::Enter), &mut host).unwrap());
    assert!(
        grid.handle_input(&key(KeyCode::Character("R".into())), &mut host)
            .unwrap()
    );
    let turned = grid.preview().unwrap();
    assert_eq!(turned.placement.anchor, cell(2, 1));
    assert_eq!(turned.placement.footprint(), [1, 2]);
    assert_eq!(turned.placement.rotation, InventoryRotation::Deg90);
    assert_eq!(turned.fit, Ok(()));
    assert_eq!(grid.placement(11), Some(host.moves[0].to));
    assert_eq!(grid.occupant(cell(2, 2)), None);
    assert_eq!(grid.occupant(cell(3, 1)), Some(11));
    assert_eq!(host.moves.len(), 1);

    assert_eq!(grid.place(&mut host).unwrap(), Some(host.moves[1]));
    assert_ne!(host.moves[0].tx, host.moves[1].tx);
    assert_eq!(grid.placement(11), Some(turned.placement));
    assert_eq!(grid.occupant(cell(2, 1)), Some(11));
    assert_eq!(grid.occupant(cell(2, 2)), Some(11));
    assert_eq!(grid.occupant(cell(3, 1)), None);
    assert_eq!(grid.occupant(single.anchor), Some(0));
    assert_eq!(grid.preview(), None);

    assert!(
        grid.handle_input(&key(KeyCode::Arrow(NavDirection::DownRight)), &mut host)
            .unwrap()
    );
    assert_eq!(grid.cursor(), cell(3, 2));
    assert!(
        !grid
            .handle_input(&gamepad(NavDirection::Down, seat), &mut host)
            .unwrap()
    );
    assert!(
        !grid
            .handle_input(&key(KeyCode::Arrow(NavDirection::Right)), &mut host)
            .unwrap()
    );
    assert_eq!(grid.cursor(), cell(3, 2));
    assert!(
        grid.handle_input(&gamepad(NavDirection::UpLeft, seat), &mut host)
            .unwrap()
    );
    assert_eq!(grid.cursor(), turned.placement.anchor);
}

#[test]
fn window_focus_loss_cancels_a_grab_from_any_seat() {
    let mut grid = InventoryGrid::new(4, 3).unwrap();
    let from = InventoryPlacement::new(cell(0, 0), [2, 1]);
    grid.set_item(13, from).unwrap();
    let seat = SeatId(2);
    assert!(grid.pick(seat));
    let mut host = Host::default();
    assert!(
        grid.handle_input(&gamepad(NavDirection::Down, seat), &mut host)
            .unwrap()
    );
    assert!(
        grid.handle_input(&InputEvent::WindowFocus(false), &mut host)
            .unwrap()
    );
    assert_eq!(grid.preview(), None);
    assert_eq!(grid.cursor(), from.anchor);
    assert_eq!(grid.placement(13), Some(from));
    assert!(host.moves.is_empty());
}

#[test]
fn inventory_input_discards_a_grab_when_its_seat_is_reused() {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| style.focus_mode = FocusMode::All),
    );
    tree.node_mut(root)
        .unwrap()
        .set_bounds(Rect::new(0.0, 0.0, 100.0, 100.0))
        .unwrap();
    let seat = SeatId(4);
    assert!(tree.set_focus_for_seat(root, seat, root));

    let mut grid = InventoryGrid::new(4, 3).unwrap();
    let from = InventoryPlacement::new(cell(0, 0), [2, 1]);
    let begin_cursor = cell(1, 0);
    grid.set_item(13, from).unwrap();
    assert!(grid.set_cursor(begin_cursor));
    let mut host = Host::default();
    let confirm = InputEvent::Confirm {
        device: ActiveInputDevice::Gamepad,
        seat,
    };
    let route =
        |tree: &mut UiTree, grid: &mut InventoryGrid, event: &InputEvent, host: &mut Host| {
            let response = tree.dispatch(root, event.clone(), Default::default());
            assert_eq!(response.seat, seat);
            assert_eq!(response.target, Some(root));
            grid.handle_input_in(tree, event, host).unwrap()
        };

    assert!(route(&mut tree, &mut grid, &confirm, &mut host));
    assert!(route(
        &mut tree,
        &mut grid,
        &gamepad(NavDirection::Down, seat),
        &mut host
    ));
    assert_eq!(grid.preview().unwrap().placement.anchor, cell(0, 1));

    tree.retire_input_seat(seat);
    assert!(tree.set_focus_for_seat(root, seat, root));
    assert!(!route(&mut tree, &mut grid, &confirm, &mut host));
    assert_eq!(grid.preview(), None);
    assert_eq!(grid.cursor(), begin_cursor);
    assert_eq!(grid.placement(13), Some(from));
    assert!(host.moves.is_empty());

    assert!(route(&mut tree, &mut grid, &confirm, &mut host));
    assert!(route(
        &mut tree,
        &mut grid,
        &gamepad(NavDirection::DownRight, seat),
        &mut host
    ));
    assert!(route(&mut tree, &mut grid, &confirm, &mut host));
    assert_eq!(host.moves.len(), 1);
    assert_eq!(host.moves[0].seat, seat);
    assert_eq!(host.moves[0].from, from);
    assert_eq!(
        host.moves[0].to,
        InventoryPlacement::new(cell(1, 1), [2, 1])
    );
    assert_eq!(grid.placement(13), Some(host.moves[0].to));
}

#[test]
fn inventory_refresh_and_drop_discard_retired_grabs() {
    let mut tree = UiTree::new();
    let mut grid = InventoryGrid::new(4, 3).unwrap();
    let from = InventoryPlacement::new(cell(0, 0), [2, 1]);
    let seat = SeatId(4);
    grid.set_item(13, from).unwrap();
    let mut host = Host::default();

    for drop_before_refresh in [false, true] {
        assert!(grid.pick_in(&tree, seat));
        assert!(grid.set_cursor(cell(0, 1)));
        assert!(!grid.refresh(&tree));
        assert_eq!(grid.preview().unwrap().fit, Ok(()));
        tree.retire_input_seat(seat);
        if drop_before_refresh {
            assert_eq!(
                grid.place_in(&tree, &mut host),
                Err(InventoryPlaceError::NoGrab)
            );
        } else {
            assert!(grid.refresh(&tree));
        }
        assert_eq!(grid.preview(), None);
        assert_eq!(grid.cursor(), from.anchor);
        assert_eq!(grid.placement(13), Some(from));
        assert!(host.moves.is_empty());
    }
}

#[test]
fn inventory_escape_and_host_rejection_restore_the_exact_begin_cursor_and_placement() {
    let mut grid = InventoryGrid::new(4, 3).unwrap();
    let from = InventoryPlacement::new(cell(0, 0), [2, 1]);
    let begin_cursor = cell(1, 0);
    grid.set_item(13, from).unwrap();
    assert!(grid.set_cursor(begin_cursor));
    let mut host = Host {
        denied: true,
        ..Host::default()
    };

    for terminal in [key(KeyCode::Escape), key(KeyCode::Enter)] {
        assert!(grid.handle_input(&key(KeyCode::Enter), &mut host).unwrap());
        assert_eq!(grid.cursor(), from.anchor);
        assert!(
            grid.handle_input(&key(KeyCode::Character("r".into())), &mut host)
                .unwrap()
        );
        assert!(
            grid.handle_input(&key(KeyCode::Arrow(NavDirection::DownRight)), &mut host)
                .unwrap()
        );
        assert_eq!(grid.cursor(), cell(1, 1));
        assert_eq!(grid.preview().unwrap().fit, Ok(()));
        let result = grid.handle_input(&terminal, &mut host);
        if host.moves.is_empty() {
            assert_eq!(result, Ok(true));
        } else {
            assert_eq!(result, Err(InventoryPlaceError::HostRejected(Denied)));
        }
        assert_eq!(grid.cursor(), begin_cursor);
        assert_eq!(grid.placement(13), Some(from));
        assert_eq!(grid.occupant(from.anchor), Some(13));
        assert_eq!(grid.occupant(begin_cursor), Some(13));
        assert_eq!(grid.occupant(cell(1, 1)), None);
        assert_eq!(grid.occupant(cell(1, 2)), None);
        assert_eq!(grid.preview(), None);
        assert_eq!(grid.place(&mut host), Err(InventoryPlaceError::NoGrab));
    }
    assert_eq!(host.moves.len(), 1);
    assert_eq!(host.moves[0].from, from);
    assert_eq!(host.moves[0].to.anchor, cell(1, 1));
    assert_eq!(host.moves[0].to.rotation, InventoryRotation::Deg90);

    assert!(
        grid.handle_input(&key(KeyCode::GamepadSouth), &mut host)
            .unwrap()
    );
    assert!(
        grid.handle_input(&gamepad(NavDirection::Down, SeatId::PRIMARY), &mut host)
            .unwrap()
    );
    let cancel = InputEvent::Cancel {
        device: ActiveInputDevice::Gamepad,
        seat: SeatId::PRIMARY,
    };
    assert!(grid.handle_input(&cancel, &mut host).unwrap());
    assert_eq!(grid.cursor(), begin_cursor);
    assert_eq!(host.moves.len(), 1);
}

#[test]
fn inventory_rejects_collisions_and_out_of_bounds_and_can_retry_a_grab() {
    assert!(InventoryGrid::new(0, 3).is_none());
    assert!(InventoryGrid::new(usize::MAX, 2).is_none());
    let mut grid = InventoryGrid::new(3, 3).unwrap();
    let from = InventoryPlacement::new(cell(0, 0), [2, 1]);
    grid.set_item(5, from).unwrap();
    grid.set_item(7, InventoryPlacement::new(cell(1, 1), [1, 1]))
        .unwrap();
    assert_eq!(
        grid.set_item(8, InventoryPlacement::new(cell(1, 0), [1, 1])),
        Err(InventoryFitError::Occupied {
            cell: cell(1, 0),
            item: 5
        })
    );
    assert_eq!(
        grid.set_item(8, InventoryPlacement::new(cell(2, 2), [0, 1])),
        Err(InventoryFitError::EmptyFootprint)
    );
    assert_eq!(
        grid.set_item(8, InventoryPlacement::new(cell(1, 1), [usize::MAX, 1])),
        Err(InventoryFitError::OutOfBounds)
    );
    assert_eq!(grid.placement(8), None);

    let mut host = Host::default();
    assert!(grid.pick(SeatId::PRIMARY));
    assert!(grid.navigate(NavDirection::Down));
    let collision = InventoryFitError::Occupied {
        cell: cell(1, 1),
        item: 7,
    };
    assert_eq!(grid.preview().unwrap().fit, Err(collision));
    assert_eq!(
        grid.place(&mut host),
        Err(InventoryPlaceError::Blocked(collision))
    );
    assert!(grid.set_cursor(cell(2, 0)));
    assert_eq!(
        grid.place(&mut host),
        Err(InventoryPlaceError::Blocked(InventoryFitError::OutOfBounds))
    );
    assert!(host.moves.is_empty());
    assert_eq!(grid.placement(5), Some(from));

    assert!(grid.rotate());
    assert_eq!(grid.preview().unwrap().placement.anchor, cell(2, 0));
    assert_eq!(grid.preview().unwrap().fit, Ok(()));
    assert!(grid.place(&mut host).unwrap().is_some());
    assert_eq!(grid.occupant(cell(2, 0)), Some(5));
    assert_eq!(grid.occupant(cell(2, 1)), Some(5));
    assert_eq!(grid.occupant(cell(1, 1)), Some(7));

    assert!(grid.pick(SeatId::PRIMARY));
    for turn in [
        InventoryRotation::Deg180,
        InventoryRotation::Deg270,
        InventoryRotation::Deg0,
        InventoryRotation::Deg90,
    ] {
        assert!(grid.rotate());
        assert_eq!(grid.preview().unwrap().placement.rotation, turn);
        assert_eq!(grid.cursor(), cell(2, 0));
    }
    assert_eq!(grid.place(&mut host), Ok(None));
    assert_eq!(host.moves.len(), 1);

    assert!(grid.set_cursor(cell(1, 1)));
    assert!(grid.pick(SeatId::PRIMARY));
    assert!(grid.navigate(NavDirection::DownLeft));
    let placed = grid.place(&mut host).unwrap().unwrap();
    assert_eq!(placed.item, 7);
    assert_eq!(grid.occupant(cell(1, 1)), None);
    assert_eq!(grid.occupant(cell(0, 2)), Some(7));

    assert!(grid.pick(SeatId::PRIMARY));
    assert!(grid.navigate(NavDirection::Up));
    assert_eq!(grid.remove_item(7), Some(placed.to));
    assert_eq!(grid.preview(), None);
    assert_eq!(grid.cursor(), cell(0, 2));
    assert_eq!(grid.occupant(cell(0, 2)), None);
}

fn assert_tooltip_fits(tooltip: CompareTooltip, anchor: Rect, viewport: Rect) {
    let [a, b] = [tooltip.primary, tooltip.comparison];
    assert_eq!(a.y, b.y);
    assert!(a.x + a.width <= b.x);
    for card in [a, b] {
        assert!(viewport.contains(card.x, card.y));
        assert!(viewport.contains(card.x + card.width, card.y + card.height));
        assert!(card.intersection(anchor).is_none());
    }
}

#[test]
fn compare_tooltip_flips_both_axes_and_keeps_cards_side_by_side() {
    use fret_core::behaviors::PlacementSide;

    let viewport = Rect::new(10.0, 20.0, 200.0, 120.0);
    let primary = [38.0, 30.0];
    let comparison = [50.0, 42.0];
    let gap = 4.0;
    let anchor = Rect::new(30.0, 36.0, 12.0, 14.0);
    let preferred = CompareTooltip::place(anchor, viewport, primary, comparison, gap).unwrap();
    assert_eq!(preferred.side, PlacementSide::Right);
    assert_eq!(preferred.primary, Rect::new(46.0, 36.0, 38.0, 30.0));
    assert_tooltip_fits(preferred, anchor, viewport);

    let anchor = Rect::new(195.0, 118.0, 10.0, 18.0);
    let flipped = CompareTooltip::place(anchor, viewport, primary, comparison, gap).unwrap();
    assert_eq!(flipped.side, PlacementSide::Left);
    assert_eq!(flipped.primary, Rect::new(99.0, 94.0, 38.0, 30.0));
    assert_eq!(flipped.comparison, Rect::new(141.0, 94.0, 50.0, 42.0));
    assert_tooltip_fits(flipped, anchor, viewport);

    let anchor = Rect::new(96.0, 104.0, 26.0, 24.0);
    let above = CompareTooltip::place(anchor, viewport, primary, comparison, gap).unwrap();
    assert_eq!(above.side, PlacementSide::Above);
    assert_eq!(above.primary.y + 42.0 + gap, anchor.y);
    assert_tooltip_fits(above, anchor, viewport);
}

#[test]
fn compare_tooltip_reports_no_fit_without_overlap_or_resizing() {
    let viewport = Rect::new(0.0, 0.0, 100.0, 100.0);
    for anchor in [
        Rect::new(35.0, 35.0, 30.0, 30.0),
        Rect::new(100.0, 0.0, 10.0, 10.0),
        Rect::new(f32::NAN, 0.0, 10.0, 10.0),
    ] {
        assert!(CompareTooltip::place(anchor, viewport, [40.0; 2], [40.0; 2], 2.0).is_none());
    }
    let anchor = Rect::new(5.0, 5.0, 10.0, 10.0);
    assert!(CompareTooltip::place(anchor, viewport, [60.0; 2], [60.0; 2], 1.0).is_none());
    assert!(CompareTooltip::place(anchor, viewport, [0.0, 20.0], [20.0; 2], 1.0).is_none());
    assert!(CompareTooltip::place(anchor, viewport, [20.0; 2], [20.0; 2], -1.0).is_none());
}

fn assert_close(actual: f32, expected: f32) {
    assert!((actual - expected).abs() < 1e-4, "{actual} != {expected}");
}

fn assert_point(actual: [f32; 2], expected: [f32; 2]) {
    for (a, b) in actual.into_iter().zip(expected) {
        assert_close(a, b);
    }
}

const PERSPECTIVE: [[f32; 4]; 4] = [
    [1.0, 0.0, 0.0, 0.0],
    [0.0, 2.0, 0.0, 0.0],
    [0.0, 0.0, 0.0, -1.0],
    [0.0, 0.0, 1.0, 0.0],
];

#[test]
fn world_marker_uses_column_major_reverse_z_and_host_ray_parameters() {
    let viewport = Rect::new(10.0, 20.0, 200.0, 100.0);
    let safe = Rect::new(30.0, 35.0, 160.0, 70.0);
    let mut view_projection = PERSPECTIVE;
    view_projection[3][0] = 0.5;
    view_projection[3][1] = 0.5;
    let marker = WorldMarker {
        id: 10,
        position: [0.5, 0.25, -2.0],
    };
    let projection = marker
        .project(&view_projection, viewport, safe, None)
        .unwrap();
    assert_eq!(projection.id, marker.id);
    assert_eq!(
        projection.placement,
        WorldMarkerPlacement::Onscreen([160.0, 45.0])
    );
    assert!(!projection.occluded);

    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, Default::default());
    let ray = Ray3 {
        origin: [0.0; 3],
        dir: [0.0, 0.0, 2.0],
    };
    for (marker_t, scene_t, expected) in [
        (12.0, Some(6.0), true),
        (12.0, Some(12.0), true),
        (12.0, Some(12.01), false),
        (12.0, None, false),
        (12.0, Some(-1.0), false),
        (12.0, Some(f32::NAN), false),
        (12.0, Some(f32::INFINITY), false),
        (f32::NAN, Some(1.0), false),
        (f32::INFINITY, Some(1.0), false),
        (-12.0, Some(1.0), false),
    ] {
        let depth = Some(MarkerRayDepth { marker_t, scene_t });
        let actual = marker
            .project(&view_projection, viewport, safe, depth)
            .unwrap();
        assert_eq!(actual.occluded, expected);
        assert_eq!(actual.placement, projection.placement);

        let panel = WorldUiPanel {
            id: (),
            quad: WorldUiQuad {
                origin: [0.0, 0.0, marker_t * ray.dir[2]],
                right: [1.0, 0.0, 0.0],
                down: [0.0, -1.0, 0.0],
                width_px: 10.0,
                height_px: 10.0,
                pixels_per_unit: 1.0,
            },
            cull: None,
        };
        let _ = panel.project_occlusion(&mut tree, root, ray, scene_t);
        assert_eq!(
            tree.state_attr(root, "data-occluded"),
            expected.then_some("true")
        );
    }
}

#[test]
fn world_marker_clamps_offscreen_and_behind_camera_points_to_the_safe_ellipse() {
    let viewport = Rect::new(10.0, 20.0, 200.0, 100.0);
    let safe = Rect::new(30.0, 50.0, 120.0, 50.0);
    let offscreen = |position| {
        let marker = WorldMarker { id: 1, position };
        let projection = marker.project(&PERSPECTIVE, viewport, safe, None).unwrap();
        let WorldMarkerPlacement::Offscreen(indicator) = projection.placement else {
            panic!("expected an edge indicator, got {projection:?}");
        };
        let OffscreenIndicator {
            position: [x, y],
            angle_rad,
            ..
        } = indicator;
        assert!(safe.contains(x, y));
        assert_close(
            ((x - 90.0) / 60.0).powi(2) + ((y - 75.0) / 25.0).powi(2),
            1.0,
        );
        assert_close((y - 75.0).atan2(x - 90.0), angle_rad);
        indicator
    };
    let front = offscreen([3.0, 1.0, -2.0]);
    assert!(!front.behind_camera);
    assert!(front.position[0] > 90.0 && front.position[1] < 75.0);
    for z in [0.0, -0.0, 2.0] {
        let behind = offscreen([3.0, 1.0, z]);
        assert!(behind.behind_camera);
        assert_eq!(front.position, behind.position);
        assert_eq!(front.angle_rad, behind.angle_rad);
    }
    let right = offscreen([3.0, 0.0, -2.0]);
    assert_eq!(right.position, [150.0, 75.0]);
    assert_eq!(right.angle_rad, 0.0);
    let axial = offscreen([0.0; 3]);
    assert_eq!(axial.position, [90.0, 100.0]);
    assert!(axial.behind_camera);
    let before_near = offscreen([0.0, 0.0, -0.5]);
    assert!(!before_near.behind_camera);
    assert_eq!(before_near.position, axial.position);

    let marker = WorldMarker {
        id: 1,
        position: [0.0, 0.0, -3.0],
    };
    let mut invalid = PERSPECTIVE;
    invalid[3][2] = f32::INFINITY;
    assert!(marker.project(&invalid, viewport, safe, None).is_none());
    let invalid = WorldMarker {
        position: [f32::NAN, 0.0, 0.0],
        ..marker
    };
    assert!(
        invalid
            .project(&PERSPECTIVE, viewport, safe, None)
            .is_none()
    );
    assert!(
        marker
            .project(
                &PERSPECTIVE,
                viewport,
                Rect::new(50.0, 50.0, 0.0, 50.0),
                None
            )
            .is_none()
    );
    assert!(
        marker
            .project(
                &PERSPECTIVE,
                viewport,
                Rect::new(0.0, 0.0, 40.0, 40.0),
                None
            )
            .is_none()
    );
}

#[test]
fn marker_clustering_is_transitive_and_uses_stable_sorted_ids() {
    let projection = |id, point| WorldMarkerProjection {
        id,
        placement: WorldMarkerPlacement::Onscreen(point),
        occluded: false,
    };
    let mut points = [
        projection(5, [0.0, 0.0]),
        projection(3, [4.0, 0.0]),
        projection(7, [8.0, 0.0]),
        projection(2, [8.0, 8.0]),
        projection(4, [11.0, 11.0]),
    ];
    let clustered = cluster_markers(&points, 4.0).unwrap();
    assert_eq!(
        clustered.iter().map(|group| group.id).collect::<Vec<_>>(),
        [2, 3, 4]
    );
    assert_eq!(&clustered[1].members[..], [3, 5, 7]);
    assert_eq!(clustered[1].position, [4.0, 0.0]);
    points.rotate_left(2);
    points.reverse();
    assert_eq!(cluster_markers(&points, 4.0).unwrap(), clustered);
    assert!(cluster_markers(&points, f32::NAN).is_none());
    assert!(cluster_markers(&[points[0], points[0]], 4.0).is_none());
    assert!(cluster_markers(&[projection(8, [0.0, f32::INFINITY])], 4.0).is_none());
    let overlapping = [points[0], projection(8, points[0].position())];
    let merged = cluster_markers(&overlapping, 0.0).unwrap();
    assert_eq!(merged.len(), 1);
    assert_eq!(merged[0].id, points[0].id);
    assert_eq!(&merged[0].members[..], [points[0].id, 8]);
}

#[test]
fn minimap_camera_rotation_counter_rotates_icons_and_pins_to_circle() {
    let yaw = std::f32::consts::FRAC_PI_2;
    let boundary = MinimapBoundary::Circle { radius: 10.0 };
    let north = MinimapViewport::new(
        [20.0, 30.0],
        boundary.clone(),
        MinimapOrientation::NorthLocked,
    )
    .unwrap();
    let camera =
        MinimapViewport::new([20.0, 30.0], boundary, MinimapOrientation::CameraRotated).unwrap();
    let north_icon = north.project_icon([4.0, 0.0], yaw).unwrap();
    assert_eq!(north.map_rotation_rad(yaw), Some(0.0));
    assert_eq!(north_icon.position, [24.0, 30.0]);
    assert_eq!(north_icon.counter_rotation_rad, 0.0);
    assert!(!north_icon.clamped);

    let camera_icon = camera.project_icon([4.0, 0.0], yaw).unwrap();
    assert_eq!(camera.map_rotation_rad(yaw), Some(-yaw));
    assert_eq!(camera_icon.counter_rotation_rad, yaw);
    assert_point(camera_icon.position, [20.0, 26.0]);
    assert!(!camera_icon.clamped);
    let outside = camera.project_icon([f32::MAX, 0.0], yaw).unwrap();
    assert_point(outside.position, [20.0, 20.0]);
    assert!(outside.clamped);
    assert!(!camera.project_icon([10.0, 0.0], yaw).unwrap().clamped);
    assert_eq!(
        camera.project_icon([0.0, 0.0], yaw).unwrap().position,
        [20.0, 30.0]
    );
    assert!(camera.project_icon([0.0, 0.0], f32::NAN).is_none());
    assert!(camera.project_icon([f32::INFINITY, 0.0], yaw).is_none());
    for radius in [0.0, -1.0, f32::NAN, f32::INFINITY] {
        assert!(
            MinimapViewport::new(
                [20.0, 30.0],
                MinimapBoundary::Circle { radius },
                MinimapOrientation::NorthLocked
            )
            .is_none()
        );
    }
    assert!(
        MinimapViewport::new(
            [f32::NAN, 0.0],
            MinimapBoundary::Circle { radius: 10.0 },
            MinimapOrientation::NorthLocked
        )
        .is_none()
    );
}

#[test]
fn minimap_clamps_rays_to_a_valid_convex_polygon_in_either_winding() {
    let mut vertices = [[2.0, 4.0], [18.0, 4.0], [18.0, 16.0], [2.0, 16.0]];
    for _ in 0..2 {
        let polygon = ClipPolygon::new(&vertices).unwrap();
        let north = MinimapViewport::new(
            [10.0, 10.0],
            MinimapBoundary::ConvexPolygon(polygon.clone()),
            MinimapOrientation::NorthLocked,
        )
        .unwrap();
        let interior = north.project_icon([3.0, -2.0], f32::NAN).unwrap();
        assert_eq!(interior.position, [13.0, 8.0]);
        assert!(!interior.clamped);

        let edge = north.project_icon([40.0, 10.0], 0.0).unwrap();
        assert_eq!(edge.position, [18.0, 12.0]);
        assert!(edge.clamped);
        assert!(polygon.contour().contains(edge.position));
        let vertex = north.project_icon([-40.0, 30.0], 0.0).unwrap();
        assert_eq!(vertex.position, [2.0, 16.0]);
        assert!(vertex.clamped);

        let camera = MinimapViewport::new(
            [10.0, 10.0],
            MinimapBoundary::ConvexPolygon(polygon.clone()),
            MinimapOrientation::CameraRotated,
        )
        .unwrap();
        let yaw = std::f32::consts::FRAC_PI_2;
        let rotated = camera.project_icon([20.0, 0.0], yaw).unwrap();
        assert_point(rotated.position, [10.0, 4.0]);
        assert_eq!(rotated.counter_rotation_rad, yaw);
        assert!(rotated.clamped);

        for invalid_center in [[0.0, 0.0], [18.0, 10.0]] {
            assert!(
                MinimapViewport::new(
                    invalid_center,
                    MinimapBoundary::ConvexPolygon(polygon.clone()),
                    MinimapOrientation::NorthLocked
                )
                .is_none()
            );
        }
        vertices.reverse();
    }
    for invalid in [
        [[0.0, 0.0], [4.0, 4.0], [4.0, 0.0], [0.0, 4.0]],
        [[0.0, 0.0], [4.0, 0.0], [1.0, 1.0], [0.0, 4.0]],
        [[0.0, 0.0], [4.0, 0.0], [4.0, 0.0], [0.0, 4.0]],
        [[0.0, 0.0], [4.0, 0.0], [4.0, 4.0], [f32::NAN, 4.0]],
    ] {
        assert!(ClipPolygon::new(&invalid).is_none());
    }
}

#[test]
fn minimap_rounds_clamped_icons_inside_the_visible_boundary() {
    let center = [10.0, 70.0 / 3.0];
    let polygon = ClipPolygon::new(&[[0.0, 0.0], [30.0, 0.0], [0.0, 70.0]]).unwrap();
    let map = MinimapViewport::new(
        center,
        MinimapBoundary::ConvexPolygon(polygon.clone()),
        MinimapOrientation::NorthLocked,
    )
    .unwrap();
    let icon = map.project_icon([3.0, 43.0], 0.0).unwrap();
    assert!(icon.clamped);
    assert!(polygon.contour().contains(icon.position));
    assert_point(icon.position, [11.4, 43.4]);

    let circle = MinimapViewport::new(
        [20.0, 30.0],
        MinimapBoundary::Circle { radius: 10.0 },
        MinimapOrientation::NorthLocked,
    )
    .unwrap();
    let icon = circle.project_icon([10.0, 10.0], 0.0).unwrap();
    let [x, y] = icon.position.map(f64::from);
    assert!(icon.clamped);
    assert!((x - 20.0).hypot(y - 30.0) <= 10.0);
    let diagonal = 10.0 / 2.0_f32.sqrt();
    assert_point(icon.position, [20.0 + diagonal, 30.0 + diagonal]);
}
