use fret_base::{WriteOutcome, WriteRejection};
use fret_core::{
    ActiveInputDevice, EditMode, EditPhase, InputDeviceId, InputEvent, KeyCode, KeyStroke,
    Modifiers, NavDirection, NodeId, PathId, PointerButton, PointerDispatchOptions, PointerId,
    SeatId, UiAction, UiTree, UiValue,
    input::PointerPhase,
    layout::{LayoutPass, ViewportMetrics},
    semantics::{SemanticActionRequest, SemanticsActions, SemanticsFlags},
};
use fret_data::{
    DataStore,
    frame::PublishedAction,
    parse_blueprint,
    patch::{MountOptions, MountedBlueprint},
};
use fret_grid::{DATA_GRID_TAG, GridItem, GridMounts, GridSection, GridSlot, RowKey};

struct MountedGrid {
    tree: UiTree,
    store: DataStore,
    mount: MountedBlueprint,
    grids: GridMounts,
    node: NodeId,
    picked: PathId,
}

impl MountedGrid {
    fn new(props: &str, picked: UiValue) -> Self {
        let selection_type = if matches!(picked, UiValue::List(_)) {
            "List<RowKey>?"
        } else {
            "RowKey?"
        };
        let source = format!(
            r#"@fret(1)
extern picked: {selection_type}
extern readonly allow_many: Bool
action choice() = "choice"
component GridViewport() wraps headless::DataGrid {{
    scroll_view(
        w: 120px,
        h: 24px,
        tile_width: 40px,
        tile_height: 24px,
        axis: .y,
        focusable: true,
        {props}
    ) {{
        on select => emit choice()
    }}
}}
export component Main() {{
    GridViewport()
}}
"#
        );
        let mut store = DataStore::new();
        let path = store.path("picked");
        let multiple = store.path("allow_many");
        assert!(store.set(multiple, true.into()));
        if picked != UiValue::Null {
            assert!(store.set(path, picked));
        }
        let mut tree = UiTree::new();
        let mount = parse_blueprint(&source)
            .unwrap()
            .compile(&[DATA_GRID_TAG])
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
        let node = tree.children(mount.root())[0];
        let mut fixture = Self {
            tree,
            store,
            mount,
            grids: GridMounts::default(),
            node,
            picked: path,
        };
        fixture.sync();
        let grid = fixture.grids.get_mut(node).unwrap();
        grid.set_viewport([120.0, 24.0]).unwrap();
        grid.set_sections(vec![GridSection {
            items: [RowKey::Uint(1), RowKey::Uint(4), RowKey::Uint(7)]
                .map(|key| GridItem {
                    value: key.to_value(),
                    key,
                })
                .into(),
            ..Default::default()
        }])
        .unwrap();
        grid.sync_nodes(&mut fixture.tree, node, &[], |_, _| {})
            .unwrap();
        fixture
            .tree
            .layout(LayoutPass::new(ViewportMetrics::new([120.0, 24.0])));
        fixture
    }

    fn sync(&mut self) {
        let delta = self.mount.take_delta(&mut self.store);
        let errors = self.grids.apply_delta_with_store(
            &mut self.tree,
            &mut self.store,
            Some(&self.mount),
            &delta,
            |_, _| {},
        );
        assert!(errors.is_empty(), "{errors:?}");
    }

    fn publish(&mut self) -> Vec<PublishedAction> {
        let batch = self
            .store
            .publish_frame(&mut self.tree, [&mut self.mount])
            .unwrap();
        self.sync();
        batch.actions
    }

    fn send(&mut self, event: InputEvent) -> bool {
        self.send_on(InputDeviceId::DEFAULT, event)
    }

    fn send_on(&mut self, device: InputDeviceId, event: InputEvent) -> bool {
        let mut response = self.tree.dispatch_with_pointer_options(
            self.mount.root(),
            event.clone(),
            Default::default(),
            PointerDispatchOptions {
                device: Some(device),
                ..Default::default()
            },
        );
        self.grids.handle_selection_input(
            &mut self.tree,
            &mut self.store,
            self.node,
            &event,
            &mut response,
        )
    }

    fn click(&mut self, key: RowKey, modifiers: Modifiers) {
        let slot = self
            .grids
            .get(self.node)
            .unwrap()
            .node(&GridSlot::Item(key))
            .unwrap();
        let bounds = self.tree.visual_bounds(slot).unwrap();
        let point = [
            bounds.x + bounds.width / 2.0,
            bounds.y + bounds.height / 2.0,
        ];
        self.tree.set_input_modifiers(modifiers);
        assert!(!self.send(PointerPhase::Down(PointerButton::Primary).at(PointerId::Mouse, point)));
        assert!(self.send(PointerPhase::Up(PointerButton::Primary).at(PointerId::Mouse, point)));
    }

    fn right(&mut self, modifiers: Modifiers) {
        assert!(self.send(InputEvent::KeyDown {
            stroke: KeyStroke::logical(KeyCode::Arrow(NavDirection::Right), modifiers),
            repeat: false,
        }));
    }

    fn space(&mut self) {
        let stroke = KeyStroke::logical(KeyCode::Space, Modifiers::default());
        assert!(self.send(InputEvent::KeyDown {
            stroke: stroke.clone(),
            repeat: false,
        }));
        self.send(InputEvent::KeyUp { stroke });
    }

    fn assert_selection(&self, keys: &[RowKey]) {
        let grid = self.grids.get(self.node).unwrap();
        assert_eq!(grid.selected().len(), keys.len());
        assert!(keys.iter().all(|key| grid.selected().contains(key)));
        for key in [RowKey::Uint(1), RowKey::Uint(4), RowKey::Uint(7)] {
            let slot = grid.node(&GridSlot::Item(key.clone())).unwrap();
            assert_eq!(
                self.tree
                    .semantic_flags(slot)
                    .contains(SemanticsFlags::SELECTED),
                keys.contains(&key),
            );
        }
    }

    fn update(&mut self, value: UiValue) {
        assert!(self.store.set(self.picked, value));
        assert!(self.publish().is_empty());
    }
}

#[test]
fn omitted_and_false_multiple_are_single_select_for_mouse_and_keyboard() {
    for props in ["", "multiple: false"] {
        let mut grid = MountedGrid::new(props, UiValue::Null);
        assert!(!grid.tree.semantic_node(grid.node).unwrap().multiselectable);
        grid.click(RowKey::Uint(1), Modifiers::default());
        grid.assert_selection(&[RowKey::Uint(1)]);
        grid.click(
            RowKey::Uint(4),
            Modifiers {
                ctrl: true,
                ..Default::default()
            },
        );
        grid.assert_selection(&[RowKey::Uint(4)]);
        grid.right(Modifiers {
            shift: true,
            ..Default::default()
        });
        grid.assert_selection(&[RowKey::Uint(4)]);
        grid.space();
        grid.assert_selection(&[RowKey::Uint(7)]);
        assert!(grid.publish().is_empty());
    }
}

#[test]
fn one_way_multiple_selection_sends_one_typed_request_without_optimistic_membership() {
    let initial = UiValue::List([UiValue::U64(4)].into());
    let mut grid = MountedGrid::new("multiple: true,\nselection: picked", initial);
    assert!(grid.tree.semantic_node(grid.node).unwrap().multiselectable);
    grid.assert_selection(&[RowKey::Uint(4)]);
    grid.click(RowKey::Uint(1), Modifiers::default());
    grid.assert_selection(&[RowKey::Uint(4)]);

    let expected = UiValue::List([UiValue::U64(1), UiValue::U64(4)].into());
    let events = grid.publish();
    let [
        PublishedAction {
            action:
                UiAction::Trigger {
                    action,
                    payload: None,
                    tx,
                    ..
                },
            edit: Some(edit),
            ..
        },
    ] = events.as_slice()
    else {
        panic!("expected one selection request, got {events:?}");
    };
    assert_eq!(
        grid.store.action_interner().resolve(*action),
        Some("choice")
    );
    assert_eq!(
        (edit.tx, edit.phase, &edit.mode),
        (
            *tx,
            EditPhase::Commit,
            &EditMode::Absolute(expected.clone())
        )
    );
    grid.update(expected);
    grid.assert_selection(&[RowKey::Uint(1), RowKey::Uint(4)]);
    grid.update(UiValue::List([UiValue::U64(7)].into()));
    grid.assert_selection(&[RowKey::Uint(7)]);
}

#[test]
fn store_readback_reproposes_the_latest_intent_even_if_it_matched_the_old_value() {
    let mut grid = MountedGrid::new("selection: picked", UiValue::U64(7));
    grid.click(RowKey::Uint(1), Modifiers::default());
    let first = grid.publish();
    assert!(matches!(
        first.as_slice(),
        [PublishedAction {
            action: UiAction::Trigger { .. },
            edit: Some(edit),
            ..
        }] if edit.mode == EditMode::Absolute(UiValue::U64(1))
    ));

    grid.click(RowKey::Uint(4), Modifiers::default());
    grid.click(RowKey::Uint(7), Modifiers::default());
    assert!(grid.publish().is_empty());
    grid.assert_selection(&[RowKey::Uint(7)]);
    grid.update(UiValue::U64(1));
    grid.assert_selection(&[RowKey::Uint(1)]);
    let second = grid.publish();
    assert!(matches!(
        second.as_slice(),
        [PublishedAction {
            action: UiAction::Trigger { .. },
            edit: Some(edit),
            ..
        }] if edit.mode == EditMode::Absolute(UiValue::U64(7))
    ));
    grid.update(UiValue::U64(7));
    grid.assert_selection(&[RowKey::Uint(7)]);
    assert!(grid.publish().is_empty());
}

#[test]
fn rejecting_a_controlled_selection_submits_the_latest_queued_intent() {
    let mut grid = MountedGrid::new("selection <=> picked", UiValue::U64(7));
    grid.click(RowKey::Uint(1), Modifiers::default());
    let events = grid.publish();
    let [_, commit] = events.as_slice() else {
        panic!("{events:?}")
    };
    let edit = grid.grids.selection_edit_key(&commit.action).unwrap();
    grid.click(RowKey::Uint(4), Modifiers::default());
    assert!(grid.publish().is_empty());

    assert!(grid.grids.acknowledge_selection_write_with_store(
        &mut grid.tree,
        &mut grid.store,
        grid.node,
        edit,
        WriteOutcome::Rejected(WriteRejection {
            code: "veto".into(),
            message: "Rejected".into()
        }),
    ));
    grid.assert_selection(&[RowKey::Uint(7)]);
    let events = grid.publish();
    let [_, next] = events.as_slice() else {
        panic!("{events:?}")
    };
    assert!(
        matches!(next.action, UiAction::SetPath { phase: EditPhase::Commit, mode: EditMode::Absolute(ref next), .. } if *next == UiValue::U64(4))
    );
    assert_ne!(grid.grids.selection_edit_key(&next.action).unwrap(), edit);
}

#[test]
fn native_click_and_gamepad_confirmation_toggle_like_mouse_activation() {
    let mut grid = MountedGrid::new("multiple: true", UiValue::Null);
    let first = RowKey::Uint(1);
    let last = RowKey::Uint(7);
    let surface = grid.mount.root();
    grid.click(first.clone(), Modifiers::default());
    let node = grid
        .grids
        .get(grid.node)
        .unwrap()
        .node(&GridSlot::Item(last.clone()))
        .unwrap();
    let request = SemanticActionRequest::new(&grid.tree, node, SemanticsActions::ACTIVATE, None);
    assert!(grid.grids.handle_selection_action(
        &mut grid.tree,
        &mut grid.store,
        surface,
        grid.node,
        request
    ));
    grid.assert_selection(&[first.clone(), last]);
    assert!(grid.tree.set_focus_in(surface, grid.node));
    assert!(grid.send(InputEvent::Confirm {
        seat: SeatId::PRIMARY,
        device: ActiveInputDevice::Gamepad
    }));
    grid.assert_selection(std::slice::from_ref(&first));
    let stroke = KeyStroke::logical(KeyCode::GamepadSouth, Modifiers::default());
    assert!(grid.send(InputEvent::KeyDown {
        stroke: stroke.clone(),
        repeat: false
    }));
    assert!(!grid.send(InputEvent::KeyDown {
        stroke,
        repeat: true
    }));
    grid.assert_selection(&[first, RowKey::Uint(7)]);
}

#[test]
fn two_way_single_selection_uses_only_one_host_transaction_and_requires_its_receipt() {
    let mut grid = MountedGrid::new("multiple: false,\nselection <=> picked", UiValue::U64(7));
    grid.assert_selection(&[RowKey::Uint(7)]);
    grid.click(RowKey::Uint(1), Modifiers::default());
    grid.assert_selection(&[RowKey::Uint(7)]);
    let events = grid.publish();
    let [begin, commit] = events.as_slice() else {
        panic!("expected Begin and one Commit, got {events:?}");
    };
    let key = grid.grids.selection_edit_key(&commit.action).unwrap();
    for (event, phase, value) in [
        (begin, EditPhase::Begin, UiValue::U64(7)),
        (commit, EditPhase::Commit, UiValue::U64(1)),
    ] {
        assert!(matches!(
            event.action,
            UiAction::SetPath { source, path, phase: actual, mode: EditMode::Absolute(ref next), tx, .. }
                if source == grid.node && path == grid.picked && actual == phase && *next == value && tx.0 == key.tx
        ));
    }
    grid.update(UiValue::U64(1));
    grid.assert_selection(&[RowKey::Uint(7)]);
    let outcome = WriteOutcome::Accepted {
        canonical: UiValue::U64(1),
        revision: grid.store.revision(grid.picked).unwrap(),
    };
    assert!(grid.grids.acknowledge_selection_write(
        &mut grid.tree,
        grid.node,
        key,
        outcome.clone()
    ));
    assert!(
        !grid
            .grids
            .acknowledge_selection_write(&mut grid.tree, grid.node, key, outcome)
    );
    grid.assert_selection(&[RowKey::Uint(1)]);
    grid.right(Modifiers::default());
    assert!(grid.publish().is_empty());
    grid.space();
    let events = grid.publish();
    let [_, commit] = events.as_slice() else {
        panic!("expected one keyboard transaction, got {events:?}");
    };
    assert!(matches!(
        commit.action,
        UiAction::SetPath { phase: EditPhase::Commit, mode: EditMode::Absolute(ref value), .. }
            if *value == UiValue::U64(4)
    ));
    let key = grid.grids.selection_edit_key(&commit.action).unwrap();
    assert!(grid.grids.acknowledge_selection_write(
        &mut grid.tree,
        grid.node,
        key,
        WriteOutcome::Rejected(WriteRejection {
            code: "veto".into(),
            message: "Not selected".into()
        })
    ));
    grid.assert_selection(&[RowKey::Uint(1)]);
    grid.click(RowKey::Uint(4), Modifiers::default());
    assert_eq!(grid.publish().len(), 2);
}

#[test]
fn native_item_activation_settles_one_write_and_rejects_a_recycled_target() {
    let mut grid = MountedGrid::new("selection <=> picked", UiValue::U64(7));
    let surface = grid.mount.root();
    let target = grid
        .grids
        .get(grid.node)
        .unwrap()
        .node(&GridSlot::Item(RowKey::Uint(1)))
        .unwrap();
    let action = SemanticActionRequest::new(&grid.tree, target, SemanticsActions::ACTIVATE, None);
    assert!(
        grid.tree
            .semantic_action_allowed(surface, target, action.action)
    );
    assert!(grid.grids.handle_selection_action(
        &mut grid.tree,
        &mut grid.store,
        surface,
        grid.node,
        action
    ));
    grid.assert_selection(&[RowKey::Uint(7)]);
    let events = grid.publish();
    let [_, commit] = events.as_slice() else {
        panic!("expected Begin and Commit, got {events:?}");
    };
    assert!(matches!(
        commit.action,
        UiAction::SetPath {
            phase: EditPhase::Commit,
            mode: EditMode::Absolute(UiValue::U64(1)),
            ..
        }
    ));
    let key = grid.grids.selection_edit_key(&commit.action).unwrap();
    grid.update(UiValue::U64(1));
    let revision = grid.store.revision(grid.picked).unwrap();
    assert!(grid.grids.acknowledge_selection_write(
        &mut grid.tree,
        grid.node,
        key,
        WriteOutcome::Accepted {
            canonical: UiValue::U64(1),
            revision,
        }
    ));
    grid.assert_selection(&[RowKey::Uint(1)]);

    let model = grid.grids.get_mut(grid.node).unwrap();
    let replacement = RowKey::Uint(10);
    model
        .set_sections(vec![GridSection {
            items: [replacement.clone(), RowKey::Uint(4), RowKey::Uint(7)]
                .map(|key| GridItem {
                    value: key.to_value(),
                    key,
                })
                .into(),
            ..Default::default()
        }])
        .unwrap();
    model
        .sync_nodes(&mut grid.tree, grid.node, &[], |_, _| {})
        .unwrap();
    grid.tree
        .layout(LayoutPass::new(ViewportMetrics::new([120.0, 24.0])));
    assert_eq!(model.node(&GridSlot::Item(replacement)), Some(target));
    assert_ne!(grid.tree.semantics_id(target), action.semantics_id);
    assert!(!grid.grids.handle_selection_action(
        &mut grid.tree,
        &mut grid.store,
        surface,
        grid.node,
        action
    ));
    assert!(grid.publish().is_empty());
}

#[test]
fn canonical_selection_receipts_settle_typed_membership_and_range_anchor() {
    let first = RowKey::Uint(1);
    let middle = RowKey::Uint(4);
    let last = RowKey::Uint(7);
    for (canonical, expected_anchor) in [
        (vec![last.to_value(), first.to_value()], &last),
        (vec![middle.to_value(), first.to_value()], &middle),
    ] {
        let mut fixture = MountedGrid::new(
            "multiple: true,\nselection <=> picked",
            UiValue::List([first.to_value()].into()),
        );
        fixture.click(
            last.clone(),
            Modifiers {
                ctrl: true,
                ..Default::default()
            },
        );
        let events = fixture.publish();
        let [_, commit] = events.as_slice() else {
            panic!("expected a committed selection, got {events:?}");
        };
        let edit = fixture.grids.selection_edit_key(&commit.action).unwrap();
        let canonical = UiValue::List(canonical.into());
        fixture.update(canonical.clone());
        assert!(fixture.grids.acknowledge_selection_write(
            &mut fixture.tree,
            fixture.node,
            edit,
            WriteOutcome::Accepted {
                canonical,
                revision: fixture.store.revision(fixture.picked).unwrap()
            },
        ));
        fixture.assert_selection(&[first.clone(), expected_anchor.clone()]);
        let grid = fixture.grids.get(fixture.node).unwrap();
        let cursor = grid.selected().cursor(SeatId::PRIMARY).unwrap();
        assert_eq!(cursor.anchor.as_ref(), Some(expected_anchor));
        assert_eq!(cursor.range_head.as_ref(), Some(expected_anchor));
    }
}

#[test]
fn changing_multiple_retires_the_pending_write_and_limits_host_readback() {
    let initial = UiValue::List([UiValue::U64(1), UiValue::U64(4)].into());
    let mut grid = MountedGrid::new("multiple: allow_many,\nselection <=> picked", initial);
    grid.click(RowKey::Uint(7), Modifiers::default());
    let events = grid.publish();
    let [_, commit] = events.as_slice() else {
        panic!("expected a multiple-selection transaction, got {events:?}");
    };
    assert!(grid.grids.selection_edit_key(&commit.action).is_some());
    grid.click(RowKey::Uint(4), Modifiers::default());
    assert!(grid.publish().is_empty());
    let multiple = grid.store.path("allow_many");
    assert!(grid.store.set(multiple, false.into()));
    assert!(grid.publish().is_empty());
    grid.assert_selection(&[RowKey::Uint(1)]);
    assert!(grid.grids.selection_edit_key(&commit.action).is_none());

    grid.click(RowKey::Uint(7), Modifiers::default());
    let events = grid.publish();
    assert!(matches!(events.as_slice(), [_, commit] if matches!(
        commit.action,
        UiAction::SetPath { phase: EditPhase::Commit, mode: EditMode::Absolute(UiValue::List(ref keys)), .. }
            if keys.as_ref() == [UiValue::U64(7)]
    )));
}

#[test]
fn bound_marquee_commits_offscreen_keys_and_settles_host_readback() {
    let mut fixture = MountedGrid::new(
        "multiple: true,\nselection <=> picked,\noverscan: 0",
        UiValue::List([UiValue::U64(7)].into()),
    );
    let items = (0..12)
        .map(|key| GridItem {
            key: RowKey::Uint(key),
            value: UiValue::U64(key),
        })
        .collect();
    let grid = fixture.grids.get_mut(fixture.node).unwrap();
    grid.set_sections(vec![GridSection {
        items,
        ..Default::default()
    }])
    .unwrap();
    grid.sync_nodes(&mut fixture.tree, fixture.node, &[], |_, _| {})
        .unwrap();
    assert!(grid.node(&GridSlot::Item(RowKey::Uint(9))).is_none());

    let expected = UiValue::List([1, 4, 7, 10].map(UiValue::U64).into());
    assert!(fixture.grids.select_marquee(
        &mut fixture.tree,
        &mut fixture.store,
        fixture.node,
        [40.0, 0.0],
        [80.0, 96.0],
        false,
    ));
    let selected = fixture.grids.get(fixture.node).unwrap().selected();
    assert!(selected.contains(&RowKey::Uint(7)));
    assert_eq!(selected.len(), 1);
    let actions = fixture.publish();
    let [begin, commit] = actions.as_slice() else {
        panic!("expected one selection transaction: {actions:?}")
    };
    let key = fixture.grids.selection_edit_key(&commit.action).unwrap();
    for (event, expected_phase, value) in [
        (
            begin,
            EditPhase::Begin,
            UiValue::List([UiValue::U64(7)].into()),
        ),
        (commit, EditPhase::Commit, expected.clone()),
    ] {
        assert!(
            matches!(event.action, UiAction::SetPath { source, path, phase, mode: EditMode::Absolute(ref next), tx, .. }
            if source == fixture.node && path == fixture.picked && phase == expected_phase && *next == value && tx.0 == key.tx)
        );
    }
    fixture.update(expected.clone());
    assert!(fixture.grids.acknowledge_selection_write(
        &mut fixture.tree,
        fixture.node,
        key,
        WriteOutcome::Accepted {
            canonical: expected,
            revision: fixture.store.revision(fixture.picked).unwrap()
        },
    ));
    let selected = fixture.grids.get(fixture.node).unwrap().selected();
    assert_eq!(selected.len(), 4);
    assert!(
        [1, 4, 7, 10]
            .iter()
            .all(|key| selected.contains(&RowKey::Uint(*key)))
    );
    assert_eq!(
        selected.cursor(SeatId::PRIMARY).unwrap().range_head,
        Some(RowKey::Uint(10))
    );
}

#[test]
fn pointer_marquee_ignores_another_mouse_and_another_seats_cancel() {
    let initial = UiValue::List([UiValue::U64(1)].into());
    let mut fixture = MountedGrid::new("multiple: true,\nselection <=> picked", initial);
    let grid = fixture.grids.get_mut(fixture.node).unwrap();
    grid.set_drag_payload_mapper(|_| None);
    grid.sync_nodes(&mut fixture.tree, fixture.node, &[], |_, _| {})
        .unwrap();
    fixture
        .tree
        .layout(LayoutPass::new(ViewportMetrics::new([120.0, 24.0])));
    let owner = InputDeviceId(11);
    let other = InputDeviceId(12);
    let seat = SeatId(2);
    let other_seat = SeatId(3);
    fixture.tree.set_pointer_device_seat(owner, seat);
    fixture.tree.set_pointer_device_seat(other, other_seat);
    let id = PointerId::Mouse;
    let button = PointerButton::Primary;
    let down = PointerPhase::Down(button).at(id, [42.0, 2.0]);
    assert!(!fixture.send_on(owner, down));
    assert!(!fixture.send_on(other, PointerPhase::Move([40.0, 20.0]).at(id, [82.0, 22.0])));
    assert!(fixture.send_on(owner, PointerPhase::Move([40.0, 20.0]).at(id, [82.0, 22.0])));
    let capture = fixture.tree.pointer_capture_for_device(owner, id).unwrap();
    for event in [
        PointerPhase::Move([10.0, 10.0]).at(id, [10.0, 10.0]),
        PointerPhase::Up(button).at(id, [10.0, 10.0]),
        InputEvent::PointerCancel { id },
        InputEvent::Cancel {
            device: ActiveInputDevice::Gamepad,
            seat: other_seat,
        },
    ] {
        assert!(!fixture.send_on(other, event));
        assert_eq!(
            fixture.tree.pointer_capture_for_device(owner, id),
            Some(capture)
        );
        assert!(fixture.publish().is_empty());
    }
    assert!(fixture.send_on(owner, PointerPhase::Move([6.0, 0.0]).at(id, [88.0, 22.0])));
    let release = PointerPhase::Up(button).at(id, [88.0, 22.0]);
    assert!(fixture.send_on(owner, release.clone()));
    assert!(fixture.tree.pointer_capture_for_device(owner, id).is_none());
    assert!(fixture.tree.kind(capture.target).is_none());
    let actions = fixture.publish();
    let [begin, commit] = actions.as_slice() else {
        panic!("expected one selection transaction: {actions:?}");
    };
    let key = fixture.grids.selection_edit_key(&commit.action).unwrap();
    let grid = fixture.grids.get(fixture.node).unwrap();
    assert!(grid.selection_cursor_for_seat(seat).is_some());
    assert!(grid.selection_cursor_for_seat(other_seat).is_none());
    for (entry, phase) in [(begin, EditPhase::Begin), (commit, EditPhase::Commit)] {
        assert!(
            matches!(entry.action, UiAction::SetPath { tx, seat: owner, phase: actual, .. }
            if tx.0 == key.tx && owner == key.seat && actual == phase)
        );
    }
    assert!(!fixture.send_on(owner, release));
    assert!(fixture.publish().is_empty());
}

#[test]
fn retired_seats_late_marquee_release_does_not_commit_selection() {
    let mut fixture = MountedGrid::new(
        "multiple: true,\nselection <=> picked",
        UiValue::List([UiValue::U64(1)].into()),
    );
    let grid = fixture.grids.get_mut(fixture.node).unwrap();
    grid.set_drag_payload_mapper(|_| None);
    grid.sync_nodes(&mut fixture.tree, fixture.node, &[], |_, _| {})
        .unwrap();
    fixture
        .tree
        .layout(LayoutPass::new(ViewportMetrics::new([120.0, 24.0])));

    let device = InputDeviceId(11);
    let seat = SeatId(2);
    let id = PointerId::Mouse;
    let button = PointerButton::Primary;
    fixture.tree.set_pointer_device_seat(device, seat);
    assert!(!fixture.send_on(device, PointerPhase::Down(button).at(id, [42.0, 2.0])));
    assert!(fixture.send_on(
        device,
        PointerPhase::Move([40.0, 20.0]).at(id, [82.0, 22.0])
    ));
    let capture = fixture.tree.pointer_capture_for_device(device, id).unwrap();
    let preview = fixture
        .grids
        .get(fixture.node)
        .unwrap()
        .node(&GridSlot::Item(RowKey::Uint(4)))
        .unwrap();
    assert!(
        fixture
            .tree
            .pseudo_state(preview)
            .contains(fret_core::PseudoState::SELECTED)
    );
    assert!(fixture.publish().is_empty());

    fixture.tree.retire_input_seat(seat);
    fixture.tree.set_pointer_device_seat(device, seat);
    assert!(fixture.send_on(device, PointerPhase::Up(button).at(id, [82.0, 22.0])));
    assert!(fixture.publish().is_empty());
    fixture.assert_selection(&[RowKey::Uint(1)]);
    assert!(
        !fixture
            .tree
            .pseudo_state(preview)
            .contains(fret_core::PseudoState::SELECTED)
    );
    assert!(
        fixture
            .tree
            .pointer_capture_for_device(device, id)
            .is_none()
    );
    assert!(fixture.tree.kind(capture.target).is_none());
}

#[test]
fn grid_typeahead_restarts_when_the_seat_is_reused() {
    let mut fixture = MountedGrid::new("", UiValue::Null);
    let grid = fixture.grids.get_mut(fixture.node).unwrap();
    grid.set_sections(vec![GridSection {
        items: ["Amber", "Abacus", "Blue"]
            .map(|label| GridItem {
                key: RowKey::from(label),
                value: label.into(),
            })
            .into(),
        ..Default::default()
    }])
    .unwrap();
    grid.sync_nodes(&mut fixture.tree, fixture.node, &[], |_, _| {})
        .unwrap();
    fixture
        .tree
        .layout(LayoutPass::new(ViewportMetrics::new([120.0, 24.0])));
    let cursor = |fixture: &MountedGrid| {
        fixture
            .grids
            .get(fixture.node)
            .unwrap()
            .selection_cursor()
            .cloned()
    };

    assert!(
        fixture
            .tree
            .set_focus_in(fixture.mount.root(), fixture.node)
    );
    assert!(fixture.send(InputEvent::TextCommit("a".into())));
    assert_eq!(cursor(&fixture), Some(RowKey::from("Amber")));

    fixture.tree.retire_input_seat(SeatId::PRIMARY);
    assert!(
        fixture
            .tree
            .set_focus_in(fixture.mount.root(), fixture.node)
    );
    assert!(fixture.send(InputEvent::TextCommit("b".into())));
    assert_eq!(cursor(&fixture), Some(RowKey::from("Blue")));
}

#[test]
fn bound_pointer_marquee_cancels_without_a_host_write() {
    use fret_core::PseudoState;

    for cancel in [
        InputEvent::KeyDown {
            stroke: KeyStroke::logical(KeyCode::Escape, Modifiers::default()),
            repeat: false,
        },
        InputEvent::PointerCancel {
            id: PointerId::Mouse,
        },
    ] {
        let mut fixture = MountedGrid::new(
            "multiple: true,\nselection <=> picked",
            UiValue::List([UiValue::U64(1)].into()),
        );
        let grid = fixture.grids.get_mut(fixture.node).unwrap();
        grid.set_drag_payload_mapper(|_| None);
        grid.sync_nodes(&mut fixture.tree, fixture.node, &[], |_, _| {})
            .unwrap();
        fixture
            .tree
            .layout(LayoutPass::new(ViewportMetrics::new([120.0, 24.0])));
        let target = fixture
            .grids
            .get(fixture.node)
            .unwrap()
            .node(&GridSlot::Item(RowKey::Uint(4)))
            .unwrap();
        assert!(
            !fixture
                .send(PointerPhase::Down(PointerButton::Primary).at(PointerId::Mouse, [42.0, 2.0]))
        );
        assert!(fixture.send(PointerPhase::Move([40.0, 20.0]).at(PointerId::Mouse, [82.0, 22.0])));
        assert!(
            fixture
                .tree
                .pseudo_state(target)
                .contains(PseudoState::SELECTED)
        );
        assert!(fixture.publish().is_empty());
        assert!(fixture.send(cancel));
        assert!(fixture.tree.pointer_capture(PointerId::Mouse).is_none());
        assert!(
            !fixture
                .tree
                .pseudo_state(target)
                .contains(PseudoState::SELECTED)
        );
        fixture.send(PointerPhase::Up(PointerButton::Primary).at(PointerId::Mouse, [82.0, 22.0]));
        assert!(fixture.publish().is_empty());
        fixture.assert_selection(&[RowKey::Uint(1)]);
    }
}
