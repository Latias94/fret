use fret_base::{BaseRuntime, CONTROL_TAGS, PartId};
use fret_core::{
    ChangeSource, EditMode, EditPhase, InputEvent, KeyCode, KeyStroke, PointerButton, PointerId,
    SeatId, TransactionId, UiAction, UiTree, UiValue,
    input::PointerPhase,
    layout::{LayoutPass, ViewportMetrics},
};
use fret_data::{DataStore, expr::VectorChannel, parse_blueprint, patch::MountOptions};

#[test]
fn mounted_local_aliases_lease_one_channel_and_settle_independent_channels() {
    use fret_base::{ControlEvent, ControlInput};
    use fret_data::frame::SettlementOutcome;

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut controls = BaseRuntime::default();
    let initial = store.path("initial_point");
    assert!(store.set(initial, UiValue::Vec2([1.0, 2.0])));
    let mut mount = controls.mount(&mut tree, &mut store, parse_blueprint(r#"
        @fret(1)
        state point: Vec2 = initial_point
        template Main {
            drag_number { key: "x"; value <=> point.x; text_input @part(input) { key: "first" } }
            drag_number { key: "alias"; value <=> point.x; text_input @part(input) { key: "second" } }
            drag_number { key: "y"; value <=> point.y; text_input @part(input) { key: "third" } }
        }
    "#).unwrap(), "Main", Default::default()).unwrap();
    let root = mount.root();
    let point = mount
        .module_local_path(&store, tree.find_by_key(root, "x").unwrap(), "point")
        .unwrap();
    let [first, second, third] =
        ["first", "second", "third"].map(|key| tree.find_by_key(root, key).unwrap());
    let input =
        |controls: &mut BaseRuntime, tree: &mut UiTree, store: &mut DataStore, target, event| {
            controls
                .handle(
                    tree,
                    store,
                    root,
                    ControlInput {
                        target,
                        seat: SeatId::PRIMARY,
                        source: ChangeSource::Keyboard,
                        event,
                    },
                )
                .unwrap()
        };
    let [owner, alias, independent] = [first, second, third].map(|target| {
        input(
            &mut controls,
            &mut tree,
            &mut store,
            target,
            ControlEvent::Begin,
        )
    });
    assert!(
        store
            .publish_frame(&mut tree, [&mut mount])
            .unwrap()
            .actions
            .is_empty()
    );
    for (target, value) in [(second, 55.0), (third, 24.0), (first, 16.0)] {
        input(
            &mut controls,
            &mut tree,
            &mut store,
            target,
            ControlEvent::Commit(UiValue::F64(value)),
        );
    }
    assert_eq!(store.get(point), Some(&UiValue::Vec2([1.0, 2.0])));
    let batch = store.publish_frame(&mut tree, [&mut mount]).unwrap();
    assert!(batch.actions.is_empty());
    let [rejected, y, x] = batch.settlements.as_slice() else {
        panic!("{batch:?}")
    };
    assert_eq!(
        [rejected.tx.0, y.tx.0, x.tx.0],
        [alias.tx, independent.tx, owner.tx]
    );
    assert_eq!(rejected.outcome, SettlementOutcome::Superseded);
    assert!(matches!(y.outcome, SettlementOutcome::Applied { .. }));
    assert!(matches!(x.outcome, SettlementOutcome::Applied { .. }));
    assert_eq!(store.get(point), Some(&UiValue::Vec2([16.0, 24.0])));
    controls.flush(&mut tree, &mut store, &mut mount).unwrap();
    assert!(controls.state(owner.control).unwrap().edit_key().is_none());
    assert!(
        controls
            .state(independent.control)
            .unwrap()
            .edit_key()
            .is_none()
    );
    assert!(controls.state(alias.control).unwrap().issue().is_some());
}

#[test]
fn escape_cancels_a_slider_channel_edit_and_preserves_a_concurrent_host_edit() {
    let source = r#"
        @fret(1)

        extern model_position: Vec3 = "model.position"
        template Main {
            slider &y { key: "y";
                value <=> model_position.y
                min: 0
                max: 100
                step: 1
                width: 116px
                height: 24px
                box @part(track) {
                    width: 116px
                    height: 24px
                    box @part(thumb) {
                        width: 16px
                        height: 20px
                    }
                }
            }
        }
    "#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let position = store.path("model.position");
    let original = UiValue::Vec3([1.0, 20.0, 3.0]);
    assert!(store.set(position, original.clone()));
    let mut mount = parse_blueprint(source)
        .unwrap()
        .compile(CONTROL_TAGS)
        .unwrap()
        .mount(
            &mut tree,
            &mut store,
            "Main",
            MountOptions {
                track_changes: true,
                ..MountOptions::default()
            },
        )
        .unwrap();
    let root = mount.root();
    let slider = tree.find_by_key(root, "y").unwrap();
    let mut controls = BaseRuntime::default();
    controls.attach(&mut tree, &mut store, &mount).unwrap();
    let _ = mount.take_delta(&mut store);
    tree.layout(LayoutPass::new(ViewportMetrics::new([160.0, 48.0])));
    controls.sync_range_layout(&mut tree);

    let thumb = controls
        .state(controls.control(slider).unwrap())
        .unwrap()
        .part(PartId("thumb"))
        .unwrap();
    let bounds = tree.visual_bounds(thumb).unwrap();
    let start = [
        bounds.x + bounds.width / 2.0,
        bounds.y + bounds.height / 2.0,
    ];
    let pointer =
        |phase: PointerPhase, dx: f32| phase.at(PointerId::Mouse, [start[0] + dx, start[1]]);
    let mut transaction = None;
    let mut drain_edit =
        |tree: &mut UiTree, store: &mut DataStore, expected_phase, expected_value| {
            let actions = store
                .publish_frame(tree, [])
                .unwrap()
                .into_actions()
                .collect::<Vec<_>>();
            let [
                UiAction::SetPath {
                    source,
                    path,
                    mode,
                    phase,
                    reason,
                    source_kind,
                    seat,
                    surface,
                    tx,
                    channel: Some(channel),
                    ..
                },
            ] = actions.as_slice()
            else {
                panic!("expected one {expected_phase:?} channel edit, got {actions:?}");
            };
            if expected_phase == EditPhase::Cancel {
                assert_eq!(*reason, fret_core::ChangeReason::Escape);
            }
            assert_eq!(
                (*source, *path, *channel),
                (slider, position, VectorChannel::Y)
            );
            assert_eq!(
                (*source_kind, *seat, *surface),
                (
                    ChangeSource::Mouse,
                    SeatId::PRIMARY,
                    tree.surface_origin(root)
                )
            );
            assert_ne!(*tx, TransactionId(0));
            assert_eq!(*tx, *transaction.get_or_insert(*tx));
            assert_eq!(*phase, expected_phase);
            assert_eq!(*mode, EditMode::Absolute(expected_value));
        };

    let down = pointer(PointerPhase::Down(PointerButton::Primary), 0.0);
    assert!(
        controls
            .dispatch(&mut tree, &mut store, root, down, Default::default())
            .consumed
    );
    assert_eq!(
        tree.pointer_capture(PointerId::Mouse).unwrap().target,
        thumb
    );
    drain_edit(&mut tree, &mut store, EditPhase::Begin, UiValue::F64(20.0));
    assert_eq!(store.get(position), Some(&original));

    for (dx, delta, y) in [(15.0, 15.0, 35.0), (40.0, 25.0, 60.0)] {
        let event = pointer(PointerPhase::Move([delta, 0.0]), dx);
        assert!(
            controls
                .dispatch(&mut tree, &mut store, root, event, Default::default())
                .consumed
        );
        let draft = controls.state(controls.control(slider).unwrap()).unwrap();
        assert_eq!(draft.draft_value(), Some(&UiValue::F64(y)));
        drain_edit(&mut tree, &mut store, EditPhase::Live, UiValue::F64(y));
        assert_eq!(store.get(position), Some(&original));
    }

    let host_edit = VectorChannel::X
        .merge(store.get(position).unwrap(), &UiValue::F64(42.0))
        .unwrap();
    assert!(store.set(position, host_edit));
    controls.flush(&mut tree, &mut store, &mut mount).unwrap();
    assert_eq!(store.get(position), Some(&UiValue::Vec3([42.0, 20.0, 3.0])));
    assert_eq!(
        tree.pointer_capture(PointerId::Mouse).unwrap().target,
        thumb
    );
    assert!(
        store
            .publish_frame(&mut tree, [])
            .unwrap()
            .actions
            .is_empty()
    );

    let escape = InputEvent::KeyDown {
        stroke: KeyStroke::logical(KeyCode::Escape, Default::default()),
        repeat: false,
    };
    assert!(
        controls
            .dispatch(&mut tree, &mut store, root, escape, Default::default())
            .consumed
    );
    assert!(tree.pointer_capture(PointerId::Mouse).is_none());
    drain_edit(&mut tree, &mut store, EditPhase::Cancel, UiValue::Null);
    let restored = UiValue::Vec3([42.0, 20.0, 3.0]);
    assert_eq!(store.get(position), Some(&restored));
    assert_eq!(
        tree.semantic_node(thumb).unwrap().numeric.unwrap().value,
        20.0
    );

    let up = pointer(PointerPhase::Up(PointerButton::Primary), 40.0);
    let _ = controls.dispatch(&mut tree, &mut store, root, up, Default::default());
    assert!(tree.pending_actions().is_empty());
    assert!(
        store
            .publish_frame(&mut tree, [])
            .unwrap()
            .actions
            .is_empty()
    );
    assert_eq!(store.get(position), Some(&restored));
}

#[test]
fn removing_a_dragging_slider_delivers_one_cancel_for_the_original_channel() {
    let source = r#"
        @fret(1)

        extern model_position: Vec3 = "model.position"
        template Main {
            if (visible) {
                slider &y { key: "y";
                    value <=> model_position.y
                    min: 0
                    max: 100
                    step: 1
                    width: 116px
                    height: 24px
                    box @part(track) {
                        width: 116px
                        height: 24px
                        box @part(thumb) {
                            width: 16px
                            height: 20px
                        }
                    }
                }
            }
        }
    "#;
    let module = parse_blueprint(source)
        .unwrap()
        .compile(CONTROL_TAGS)
        .unwrap();
    for unmount in [false, true] {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let position = store.path("model.position");
        let visible = store.path("visible");
        assert!(store.set(position, UiValue::Vec3([1.0, 20.0, 3.0])));
        assert!(store.set(visible, true.into()));
        let mut mount = module
            .mount(
                &mut tree,
                &mut store,
                "Main",
                MountOptions {
                    track_changes: true,
                    ..MountOptions::default()
                },
            )
            .unwrap();
        let root = mount.root();
        let slider = tree.find_by_key(root, "y").unwrap();
        let projected = mount.write_binding(slider, "value").unwrap().path;
        let mut controls = BaseRuntime::default();
        controls.attach(&mut tree, &mut store, &mount).unwrap();
        let _ = mount.take_delta(&mut store);
        tree.layout(LayoutPass::new(ViewportMetrics::new([160.0, 48.0])));
        controls.sync_range_layout(&mut tree);

        let thumb = controls
            .state(controls.control(slider).unwrap())
            .unwrap()
            .part(PartId("thumb"))
            .unwrap();
        let bounds = tree.visual_bounds(thumb).unwrap();
        let start = [
            bounds.x + bounds.width / 2.0,
            bounds.y + bounds.height / 2.0,
        ];
        let down = PointerPhase::Down(PointerButton::Primary).at(PointerId::Mouse, start);
        assert!(
            controls
                .dispatch(&mut tree, &mut store, root, down, Default::default())
                .consumed
        );
        let begin = store
            .publish_frame(&mut tree, [])
            .unwrap()
            .into_actions()
            .collect::<Vec<_>>();
        let [
            UiAction::SetPath {
                path,
                channel: Some(VectorChannel::Y),
                phase: EditPhase::Begin,
                seat,
                surface,
                tx,
                ..
            },
        ] = begin.as_slice()
        else {
            panic!("expected one channel begin, got {begin:?}");
        };
        assert_eq!(
            (*path, *seat, *surface),
            (position, SeatId::PRIMARY, tree.surface_origin(root))
        );

        let moved =
            PointerPhase::Move([15.0, 0.0]).at(PointerId::Mouse, [start[0] + 15.0, start[1]]);
        assert!(
            controls
                .dispatch(&mut tree, &mut store, root, moved, Default::default())
                .consumed
        );
        assert!(store.set(position, UiValue::Vec3([42.0, 20.0, 3.0])));
        let unrelated = tree.spawn(fret_core::NodeKind::Box, Default::default());
        tree.with_input_origin(unrelated, SeatId(9), |tree| {
            if unmount {
                controls.unmount(tree, &mut store, &mut mount);
            } else {
                assert!(store.set(visible, false.into()));
                controls.flush(tree, &mut store, &mut mount).unwrap();
            }
        });
        assert!(tree.kind(slider).is_none());
        assert!(tree.pointer_capture(PointerId::Mouse).is_none());

        let actions = store
            .publish_frame(&mut tree, [])
            .unwrap()
            .into_actions()
            .collect::<Vec<_>>();
        let [
            UiAction::SetPath {
                source,
                path,
                mode,
                phase: EditPhase::Cancel,
                source_kind,
                seat: origin_seat,
                surface: origin_surface,
                tx: origin_tx,
                channel: Some(VectorChannel::Y),
                ..
            },
        ] = actions.as_slice()
        else {
            panic!("expected one channel cancellation, got {actions:?}");
        };
        assert_eq!(
            (*source, *path, *source_kind),
            (slider, position, ChangeSource::Mouse)
        );
        assert_eq!(
            (origin_seat, origin_surface, origin_tx),
            (seat, surface, tx)
        );
        assert_eq!(*mode, EditMode::Absolute(UiValue::Null));
        assert_eq!(store.get(position), Some(&UiValue::Vec3([42.0, 20.0, 3.0])));
        assert!(
            store
                .publish_frame(&mut tree, [])
                .unwrap()
                .actions
                .is_empty()
        );
        assert_eq!(store.revision(projected), None);
    }
}
