use std::{ops::Range, sync::Arc, time::Duration};

use fret_base::{BaseRuntime, CollectionItem, ControlEvent, ControlInput, VIRTUAL_ROW_RESET};
use fret_core::{
    ChangeSource, InputEvent, NavDirection, NodeId, NodeKind, NodeStyle, PointerId, SeatId,
    UiAction, UiTree,
    input::{
        ActiveInputDevice, DragKindId, DragPayload, InputDeviceId, KeyCode, KeyStroke,
        PhysicalSequenceId, PointerButton, PointerPhase, PointerSequenceKey,
    },
    layout::{LayoutPass, ViewportMetrics},
};
use fret_data::{
    DataStore, UiValue, ValueKey, parse_blueprint,
    patch::{
        CustomTagSpec, MountOptions, MountedBlueprint, VirtualAdapterError, VirtualAdapters,
        VirtualAxis, VirtualAxisSize, VirtualAxisWindow, VirtualKeyOracle, VirtualRevision,
        VirtualWindowItem, VirtualWindowSnapshot,
    },
    schema::{AdapterDescriptor, AdapterTopology},
};

#[derive(Debug)]
struct Keys(VirtualRevision);

impl VirtualKeyOracle for Keys {
    fn revision(&self) -> VirtualRevision {
        self.0
    }

    fn key_at(
        &self,
        revision: VirtualRevision,
        axis: VirtualAxis,
        index: usize,
    ) -> Result<Option<ValueKey>, VirtualAdapterError> {
        assert_eq!((revision, axis), (self.0, VirtualAxis::Row));
        Ok([7, 8, 9].get(index).copied().map(ValueKey::U64))
    }

    fn index_of(
        &self,
        revision: VirtualRevision,
        axis: VirtualAxis,
        key: &ValueKey,
    ) -> Result<Option<usize>, VirtualAdapterError> {
        assert_eq!((revision, axis), (self.0, VirtualAxis::Row));
        Ok([7, 8, 9]
            .iter()
            .position(|&value| ValueKey::U64(value) == *key))
    }
}

fn window(revision: u64, visible: Range<usize>, payloads: Range<usize>) -> VirtualWindowSnapshot {
    let revision = VirtualRevision {
        generation: 1,
        revision,
    };
    VirtualWindowSnapshot::new(
        revision,
        Arc::new(Keys(revision)),
        VirtualAxisWindow {
            count: 3,
            visible,
            sticky: vec![],
            pinned: vec![],
            sizes: VirtualAxisSize::Fixed(40.0),
        },
        None,
        payloads.map(|row| VirtualWindowItem {
            row,
            column: None,
            value: UiValue::U64(row as u64 + 7),
            fields: vec![],
        }),
    )
    .unwrap()
}

fn viewport(topology: AdapterTopology, capacity: u32) -> AdapterDescriptor {
    AdapterDescriptor {
        id: "test.rows".into(),
        viewport: "root".into(),
        topology,
        dimensions: 1,
        capacity,
        row_type: Some("U64".into()),
        cell_type: None,
        writable_fields: Default::default(),
        reset: VIRTUAL_ROW_RESET.id.into(),
        lease: "test.rows.lease".into(),
    }
}

fn mount_virtual(
    source: &str,
    descriptor: fn() -> Vec<AdapterDescriptor>,
) -> (BaseRuntime, UiTree, DataStore, MountedBlueprint) {
    let mut tags = fret_base::CONTROL_TAGS.to_vec();
    tags.push(
        CustomTagSpec::new("test_viewport", &[])
            .with_adapters(descriptor)
            .with_projected_contract("test", 1),
    );
    let program = parse_blueprint(source).unwrap().compile(&tags).unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut adapters = VirtualAdapters::default();
    adapters.insert("test.rows", window(1, 0..1, 0..1)).unwrap();
    let mut mount = program
        .mount_with_virtual_adapters(
            &mut tree,
            &mut store,
            "Main",
            MountOptions {
                track_changes: true,
                ..Default::default()
            },
            adapters,
        )
        .unwrap();
    let mut runtime = BaseRuntime::default();
    runtime.attach(&mut tree, &mut store, &mount).unwrap();
    runtime.flush(&mut tree, &mut store, &mut mount).unwrap();
    (runtime, tree, store, mount)
}

fn layout(tree: &mut UiTree) {
    tree.layout(LayoutPass::new(ViewportMetrics::new([320.0, 240.0])));
}

fn center(tree: &UiTree, node: NodeId) -> [f32; 2] {
    let rect = tree.visual_bounds(node).unwrap();
    [rect.x + rect.width / 2.0, rect.y + rect.height / 2.0]
}

#[test]
fn portal_window_keeps_the_keyboard_option_and_commits_its_business_key() {
    let (mut runtime, mut tree, mut store, mut mount) = mount_virtual(
        r#"@fret(1)
    template Main {
        box &host @portal-host(space: local, clip: panel, modal: local) { width: 200px; height: 180px; }
        box @portal(to: &host) {
            listbox { key: "list"; width: 140px; height: 120px;
                test_viewport @part(content) @virtual(adapter: "test.rows") {
                    for row @virtual(adapter: "test.rows", capacity: 2) {
                        box @part(option) { item-key: row; width: 120px; height: 32px; }
                    }
                }
            }
        }
    }"#,
        || vec![viewport(AdapterTopology::Fixed, 2)],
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
            .stage_collection_window(&tree, &mut mount, id, "test.rows", window(2, 1..2, 1..2))
            .unwrap()
    );
    assert!(runtime.flush(&mut tree, &mut store, &mut mount).is_err());
    assert_eq!(active(&tree), Some(first));
    assert!(occupant.is_live_in(&tree));
    assert!(
        runtime
            .stage_collection_window(&tree, &mut mount, id, "test.rows", window(3, 1..2, 0..2))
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
            .stage_collection_window(&tree, &mut mount, id, "test.rows", window(4, 2..3, 0..3))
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
    action held()
    template Main {
        test_viewport @virtual(adapter: "test.rows") { key: "viewport";
            for row @virtual(adapter: "test.rows", capacity: 1) {
                box { width: 280px; height: 80px; flex-direction: "row";
                    drag_number { key: "number"; default-value: 7.0; min: 0; max: 100;
                        text_input @part(input) { width: 100px; height: 40px; }
                    }
                    hold_button { key: "hold"; hold-duration: 25ms; on press => emit held();
                        box @part(trigger) { key: "trigger"; width: 80px; height: 40px; }
                    }
                }
            }
        }
    }"#,
        || vec![viewport(AdapterTopology::Bounded, 1)],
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
        .set_virtual_adapter("test.rows", window(2, 1..2, 1..2))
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
}

#[test]
fn authored_seat_scopes_rebind_and_expire_with_the_seat_or_mount() {
    let mut runtime = BaseRuntime::default();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let source = r#"@fret(1)
        template Main @input-seat(hud) { box @input-seat(player) { key: "player"; } }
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
    assert_eq!(tree.seat_default_scope(SeatId(1)), Some(root));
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
    assert_eq!(tree.seat_default_scope(SeatId(1)), Some(other.root()));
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
        template Main {
          col { width: 120px; height: 120px;
            listbox { key: "list"; width: 100px; height: 40px;
                box @part(option) { item-key: "only"; width: 100px; height: 30px; }
            }
            button { key: "next"; focus-mode: "all"; width: 100px; height: 40px; }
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
        template Main {
          col { width: 120px; height: 120px;
            box { key: "source"; width: 100px; height: 30px; }
            popover { spring-load-delay: 25;
                box @part(trigger) { key: "target"; width: 100px; height: 40px; }
                box @part(content) { key: "popup"; width: 100px; height: 40px; }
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
