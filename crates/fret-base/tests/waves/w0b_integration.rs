use std::time::Duration;

use fret_base::{BaseRuntime, CollectionItem, ControlEvent, ControlInput};
use fret_core::{
    ChangeSource, InputEvent, NavDirection, NodeKind, NodeStyle, PointerId, SeatId, UiAction,
    UiTree,
    input::{
        ActiveInputDevice, DragKindId, DragPayload, InputDeviceId, KeyCode, KeyStroke,
        PhysicalSequenceId, PointerButton, PointerPhase, PointerSequenceKey,
    },
};
use fret_data::{DataStore, UiValue, parse_blueprint, patch::MountOptions};

use crate::{
    common::center,
    virtual_viewport::{layout, mount_virtual, window},
};

#[test]
fn portal_window_keeps_the_keyboard_option_and_commits_its_business_key() {
    let (mut runtime, mut tree, mut store, mut mount) = mount_virtual(
        r#"@fret(1)
extern readonly rows: VirtualAdapter<u64>
export component Main() {
    row &host(w: 200px, h: 180px) @portal_host(space: .local, clip: .panel, modal: .local)
    row @portal(to: &host) {
        listbox(key: "list", w: 140px, h: 120px) {
            scroll_view(w: 140px, h: 120px) as export part content {
                for item in @virtual(rows, extent: 40px, capacity: 2, overscan: 0) {
                    row(item_key: item, w: 120px, h: 32px) as export part option
                }
            }
        }
    }
}"#,
    );
    let root = mount.root();
    let list = tree.find_by_key(root, "list").unwrap();
    let id = runtime.control(list).unwrap();
    assert!(
        runtime.set_collection_items_by_key(
            &mut tree,
            id,
            [7_u64, 8, 9]
                .into_iter()
                .map(|key| CollectionItem::new_typed(key, key.to_string()))
                .collect()
        )
    );
    layout(&mut tree);
    assert!(tree.set_focus_in(root, list));
    assert!(runtime.focus_collection_item_by_key(
        &mut tree,
        root,
        id,
        &7_u64.into(),
        SeatId::PRIMARY
    ));
    let active = |tree: &UiTree| tree.semantic_node(list).unwrap().active_descendant;
    let first = active(&tree).unwrap();
    let occupant = tree.occupant_id(first).unwrap();
    assert!(
        runtime
            .stage_collection_window(&tree, &mut mount, id, "rows", window(2, 1..2, 1..2))
            .unwrap()
    );
    assert!(runtime.flush(&mut tree, &mut store, &mut mount).is_err());
    assert_eq!(active(&tree), Some(first));
    assert!(occupant.is_live_in(&tree));
    assert!(
        runtime
            .stage_collection_window(&tree, &mut mount, id, "rows", window(3, 1..2, 0..2))
            .unwrap()
    );
    runtime.flush(&mut tree, &mut store, &mut mount).unwrap();
    layout(&mut tree);
    assert_eq!(active(&tree), Some(first));
    assert!(occupant.is_live_in(&tree));
    runtime.dispatch(
        &mut tree,
        &mut store,
        root,
        InputEvent::KeyDown {
            stroke: KeyStroke::logical(KeyCode::Enter, Default::default()),
            repeat: false,
        },
        Default::default(),
    );
    assert_eq!(
        runtime.state(id).unwrap().accepted_value(),
        &UiValue::U64(7)
    );
    assert!(runtime.focus_collection_item_by_key(
        &mut tree,
        root,
        id,
        &9_u64.into(),
        SeatId::PRIMARY
    ));
    assert_eq!(active(&tree), Some(first));
    assert!(
        runtime
            .stage_collection_window(&tree, &mut mount, id, "rows", window(4, 2..3, 0..3))
            .unwrap()
    );
    runtime.flush(&mut tree, &mut store, &mut mount).unwrap();
    assert!(
        runtime
            .collection(id)
            .unwrap()
            .pending_focus_index(&tree)
            .is_none()
    );
    assert_ne!(active(&tree), Some(first));
}

#[test]
fn bounded_row_reuse_cancels_drafts_and_hold_timers() {
    let (mut runtime, mut tree, mut store, mut mount) = mount_virtual(
        r#"@fret(1)
extern readonly rows: VirtualAdapter<u64>
action held()
export component Main() {
    scroll_view(key: "viewport", w: 280px, h: 80px) {
        for _item in @virtual(rows, extent: 40px, capacity: 1, overscan: 0) {
            row(w: 280px, h: 80px) {
                drag_number(key: "number", default_value: 7.0, min: 0, max: 100) {
                    text_input(w: 100px, h: 40px) as export part input
                }
                hold_button(key: "hold", hold_duration: 25ms) {
                    on press => emit held()
                    row(key: "trigger", w: 80px, h: 40px) as export part trigger
                }
            }
        }
    }
}"#,
    );
    let root = mount.root();
    let viewport = tree.find_by_key(root, "viewport").unwrap();
    let row = tree.children(viewport)[0];
    let lease = mount.virtual_row_lease(&tree, row).unwrap();
    let number = tree.find_by_key(row, "number").unwrap();
    let hold = tree.find_by_key(row, "hold").unwrap();
    let trigger = tree.find_by_key(row, "trigger").unwrap();
    let id = runtime.control(number).unwrap();
    layout(&mut tree);
    let point = center(&tree, trigger);
    runtime.dispatch(
        &mut tree,
        &mut store,
        root,
        PointerPhase::Down(PointerButton::Primary).at(PointerId::Mouse, point),
        Default::default(),
    );
    let deadline = tree
        .next_gesture_deadline()
        .expect("held pointer arms a timer");
    assert_ne!(tree.state_attr(trigger, "data-state"), Some("idle"));
    assert!(
        runtime
            .handle(
                &mut tree,
                &mut store,
                root,
                ControlInput {
                    target: number,
                    source: ChangeSource::Programmatic,
                    seat: SeatId::PRIMARY,
                    event: ControlEvent::Preview(UiValue::F64(42.0)),
                }
            )
            .is_some()
    );
    assert_eq!(
        runtime.state(id).unwrap().draft_value(),
        Some(&UiValue::F64(42.0))
    );
    mount
        .set_virtual_adapter("rows", window(2, 1..2, 1..2))
        .unwrap();
    runtime.flush(&mut tree, &mut store, &mut mount).unwrap();
    assert_eq!(tree.children(viewport), &[row]);
    assert!(!mount.accepts_virtual_row_lease(&tree, lease));
    assert_eq!(runtime.control(number), Some(id));
    assert!(runtime.state(id).unwrap().draft_value().is_none());
    assert_eq!(
        runtime.state(id).unwrap().accepted_value(),
        &UiValue::F64(7.0)
    );
    assert_eq!(tree.state_attr(trigger, "data-state"), Some("idle"));
    assert!(tree.next_gesture_deadline().is_none());
    assert!(tree.advance_gestures(deadline).is_empty());
    runtime.advance(&mut tree, &mut store, 1, Duration::from_millis(50));
    runtime.dispatch(
        &mut tree,
        &mut store,
        root,
        PointerPhase::Up(PointerButton::Primary).at(PointerId::Mouse, point),
        Default::default(),
    );
    assert!(tree.drain_actions().all(|action| !matches!(action, UiAction::Trigger { source, .. } if source == hold || source == trigger)));
    layout(&mut tree);
    assert_eq!(tree.scroll_limit(viewport)[1], 40.0);
}

#[test]
fn authored_seat_scopes_rebind_and_expire_with_the_seat_or_mount() {
    let mut runtime = BaseRuntime::default();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let source = r#"@fret(1)
export component Main() {
    col &hud @input_seat(.hud) {
        row(key: "player") @input_seat(.player)
    }
}
    "#;
    let options = || MountOptions {
        input_roles: vec![("hud".into(), SeatId(1)), ("player".into(), SeatId(2))],
        ..Default::default()
    };
    let mut mount = runtime
        .mount(
            &mut tree,
            &mut store,
            parse_blueprint(source).unwrap(),
            "Main",
            options(),
        )
        .unwrap();
    let root = mount.root();
    let player = tree.find_by_key(root, "player").unwrap();
    assert_eq!(tree.seat_default_scope(SeatId(1)), mount.named_node("hud"));
    assert_eq!(tree.seat_default_scope(SeatId(2)), Some(player));
    let mut other = runtime
        .mount(
            &mut tree,
            &mut store,
            parse_blueprint(source).unwrap(),
            "Main",
            options(),
        )
        .unwrap();
    let other_player = tree.find_by_key(other.root(), "player").unwrap();
    assert_eq!(tree.seat_default_scope(SeatId(2)), Some(player));
    mount
        .set_input_role(&tree, &mut store, "player", SeatId(3))
        .unwrap();
    runtime.flush(&mut tree, &mut store, &mut mount).unwrap();
    assert_eq!(tree.seat_default_scope(SeatId(2)), Some(other_player));
    assert_eq!(tree.seat_default_scope(SeatId(3)), Some(player));
    tree.retire_input_seat(SeatId(3));
    runtime.flush(&mut tree, &mut store, &mut mount).unwrap();
    assert_eq!(tree.seat_default_scope(SeatId(3)), None);
    mount
        .set_input_role(&tree, &mut store, "player", SeatId(3))
        .unwrap();
    runtime.flush(&mut tree, &mut store, &mut mount).unwrap();
    assert_eq!(tree.seat_default_scope(SeatId(3)), Some(player));
    runtime.unmount(&mut tree, &mut store, &mut mount);
    assert_eq!(tree.seat_default_scope(SeatId(1)), other.named_node("hud"));
    assert_eq!(tree.seat_default_scope(SeatId(3)), None);
    runtime.unmount(&mut tree, &mut store, &mut other);
    assert_eq!(tree.seat_default_scope(SeatId(2)), None);
}

#[test]
fn collection_boundary_continues_after_layout() {
    let mut runtime = BaseRuntime::default();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = runtime
        .mount(
            &mut tree,
            &mut store,
            parse_blueprint(
                r#"@fret(1)
export component Main() {
    col(w: 120px, h: 120px) {
        listbox(key: "list", w: 100px, h: 40px) {
            row(item_key: "only", w: 100px, h: 30px) as export part option
        }
        button(key: "next", focus_mode: .all, w: 100px, h: 40px)
    }
}
    "#,
            )
            .unwrap(),
            "Main",
            Default::default(),
        )
        .unwrap();
    let root = mount.root();
    let list = tree.find_by_key(root, "list").unwrap();
    let next = tree.find_by_key(root, "next").unwrap();
    layout(&mut tree);
    assert!(tree.set_focus_in(root, list));
    let spacer = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.append_child(root, spacer).unwrap();
    runtime.dispatch(
        &mut tree,
        &mut store,
        root,
        InputEvent::Navigate {
            seat: SeatId::PRIMARY,
            direction: NavDirection::Down,
            device: ActiveInputDevice::Gamepad,
        },
        Default::default(),
    );
    assert!(tree.nav_continuation(root, SeatId::PRIMARY).is_some());
    layout(&mut tree);
    assert_eq!(tree.focused(), Some(next));
    assert!(tree.nav_continuation(root, SeatId::PRIMARY).is_none());
}

#[test]
fn popover_spring_load_opens_once_for_a_live_drag() {
    let mut runtime = BaseRuntime::default();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = runtime
        .mount(
            &mut tree,
            &mut store,
            parse_blueprint(
                r#"@fret(1)
export component Main() {
    col(w: 120px, h: 120px) {
        row(key: "source", w: 100px, h: 30px)
        popover(spring_load_delay: 25) {
            row(key: "target", w: 100px, h: 40px) as export part trigger
            row(key: "popup", w: 100px, h: 40px) as export part content
        }
    }
}
    "#,
            )
            .unwrap(),
            "Main",
            Default::default(),
        )
        .unwrap();
    let root = mount.root();
    let source = tree.find_by_key(root, "source").unwrap();
    let target = tree.find_by_key(root, "target").unwrap();
    let popup = mount
        .live_nodes()
        .find(|&node| tree.key(node) == Some("popup"))
        .unwrap();
    layout(&mut tree);
    tree.set_drag_source(source, Some(DragPayload::new(DragKindId(1), 9)));
    tree.sample_frame_time(10_000_000);
    let key = PointerSequenceKey {
        device: InputDeviceId(9),
        pointer: PointerId::Mouse,
        button: PointerButton::Primary,
        sequence: PhysicalSequenceId(1),
    };
    let gesture = tree
        .begin_pointer_sequence(root, SeatId::PRIMARY, key, [10.0; 2], 1)
        .unwrap();
    tree.register_transfer_drag_candidate(gesture, source, 1, 6.0, false)
        .unwrap();
    assert!(tree.seal_pointer_sequence(gesture).is_empty());
    let _ = tree.advance_pointer_sequence(key, [20.0, 10.0], 2);
    let point = center(&tree, target);
    let _ = tree.dispatch_transfer_drag(
        root,
        key,
        PointerPhase::Move([0.0; 2]),
        point,
        Default::default(),
    );
    assert!(
        tree.surface_wake_snapshot(root, tree.frame_monotonic_ns())
            .unwrap()
            .sources
            .iter()
            .any(|source| source.reason == fret_core::WakeReason::SpringLoad)
    );
    for (frame, ms) in [(1, 34), (2, 35), (3, 60)] {
        tree.sample_frame_time(ms * 1_000_000);
        let _ = tree.tick_animations(0.0);
        runtime.advance(&mut tree, &mut store, frame, Duration::ZERO);
        assert_eq!(tree.layer_surface(popup), (frame > 1).then_some(root));
        assert!(tree.take_spring_load(root).is_none());
    }
}

#[test]
fn authored_virtual_recycled_row_restores_visibility_and_settles_pending_reveal() {
    let (mut runtime, mut tree, mut store, mut mount) = mount_virtual(
        r#"@fret(1)
extern readonly rows: VirtualAdapter<u64>
export component Main() {
    listbox(key: "list", w: 140px, h: 120px) {
        scroll_view(w: 140px, h: 120px) as export part content {
            for item in @virtual(rows, extent: 40px, capacity: 2, overscan: 0) {
                row(item_key: item, w: 120px, h: 32px) as export part option
            }
        }
    }
}"#,
    );
    let root = mount.root();
    let list = tree.find_by_key(root, "list").unwrap();
    let id = runtime.control(list).unwrap();
    let make_items = |keys: &[u64]| {
        keys.iter()
            .map(|&key| CollectionItem::new_typed(key, key.to_string()))
            .collect()
    };
    assert!(runtime.set_collection_items_by_key(&mut tree, id, make_items(&[7, 8, 9])));
    layout(&mut tree);
    assert!(tree.set_focus_in(root, list));

    // Filter out key 7 so its authored virtual row is hidden while still owned by the control.
    assert!(runtime.set_collection_items_by_key(&mut tree, id, make_items(&[8, 9])));
    assert!(runtime.focus_collection_item_by_key(
        &mut tree,
        root,
        id,
        &9_u64.into(),
        SeatId::PRIMARY
    ));
    assert_eq!(
        runtime.collection(id).unwrap().pending_focus_index(&tree),
        Some(1)
    );

    // Reconcile the virtual window so the retired hidden slot is recycled in-place for key 9.
    mount
        .set_virtual_adapter("rows", window(2, 1..3, 1..3))
        .unwrap();
    runtime.flush(&mut tree, &mut store, &mut mount).unwrap();
    layout(&mut tree);

    assert_eq!(
        runtime.collection(id).unwrap().pending_focus_index(&tree),
        None
    );
    let active = tree
        .semantic_node(list)
        .and_then(|node| node.active_descendant)
        .expect("recycled row settled as active descendant");
    assert!(tree.is_available(active));
    assert!(runtime.part_owner(active).is_some());
    assert_eq!(runtime.collection(id).unwrap().active_index(), Some(1));
}
