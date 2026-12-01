use fret_core::{
    ChangeSource, EditMode, EditPhase, InputEvent, KeyCode, KeyStroke, PointerButton, PointerId,
    SeatId, TransactionId, UiAction, UiTree, UiValue,
    input::PointerPhase,
    layout::{LayoutPass, ViewportMetrics},
};
use fret_data::{DataStore, expr::VectorChannel, parse_blueprint, patch::MountOptions};
use fret_widgets::{WIDGET_TAGS, Widgets};

#[test]
fn escape_cancels_a_slider_channel_edit_and_preserves_a_concurrent_host_edit() {
    let source = r#"
        extern model.position vec3
        template Main {
            slider id=y bind:value="{model.position.y}" min=0 max=100 step=1 width=116 height=24 {
                box part=track width=116 height=24 {
                    box part=thumb width=16 height=20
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
        .compile(WIDGET_TAGS)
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
    let mut widgets = Widgets::default();
    let delta = mount.take_delta(&mut store);
    widgets.sync_mount(&mut tree, &store, &mount, &delta);
    widgets.sync_store(&mut tree, &store);
    tree.layout(LayoutPass::new(ViewportMetrics::new([160.0, 48.0])));
    widgets.sync_layout(&mut tree);

    let thumb = widgets.slider_parts(slider).unwrap().thumb;
    let bounds = tree.bounds(thumb).unwrap();
    let start = [
        bounds.x + bounds.width / 2.0,
        bounds.y + bounds.height / 2.0,
    ];
    let pointer =
        |phase: PointerPhase, dx: f32| phase.at(PointerId::Mouse, [start[0] + dx, start[1]]);
    let mut baseline = None;
    let mut transaction = None;
    let mut drain_edit = |tree: &mut UiTree, store: &mut DataStore, expected_phase, expected_y| {
        let actions = store.drain_actions(tree);
        let [
            UiAction::SetPath {
                source,
                path,
                mode,
                phase,
                source_kind,
                seat,
                surface,
                tx,
                channel: Some(channel),
            },
        ] = actions.as_slice()
        else {
            panic!("expected one {expected_phase:?} channel edit, got {actions:?}");
        };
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
        assert_eq!(*mode, EditMode::Absolute(UiValue::F64(expected_y)));

        let latest = store.get(*path).unwrap();
        let component = match phase {
            EditPhase::Begin => {
                assert!(baseline.replace(channel.project(latest).unwrap()).is_none());
                return;
            }
            EditPhase::Live => mode.apply_to(baseline.as_ref().unwrap()).unwrap(),
            EditPhase::Cancel => baseline.take().unwrap(),
            EditPhase::Commit => panic!("expected Escape to cancel the edit"),
        };
        let next = channel.merge(latest, &component).unwrap();
        assert!(store.set(*path, next));
    };

    let down = pointer(PointerPhase::Down(PointerButton::Primary), 0.0);
    assert!(
        widgets
            .dispatch(&mut tree, root, down, Default::default())
            .consumed
    );
    assert_eq!(
        tree.pointer_capture(PointerId::Mouse).unwrap().target,
        slider
    );
    drain_edit(&mut tree, &mut store, EditPhase::Begin, 20.0);
    assert_eq!(store.get(position), Some(&original));

    for (dx, delta, y) in [(15.0, 15.0, 35.0), (40.0, 25.0, 60.0)] {
        let event = pointer(PointerPhase::Move([delta, 0.0]), dx);
        assert!(
            widgets
                .dispatch(&mut tree, root, event, Default::default())
                .consumed
        );
        drain_edit(&mut tree, &mut store, EditPhase::Live, f64::from(y));
        assert_eq!(store.get(position), Some(&UiValue::Vec3([1.0, y, 3.0])));
    }

    let host_edit = VectorChannel::X
        .merge(store.get(position).unwrap(), &UiValue::F64(42.0))
        .unwrap();
    assert!(store.set(position, host_edit));
    mount.flush(&mut tree, &mut store).unwrap();
    let delta = mount.take_delta(&mut store);
    widgets.sync_mount(&mut tree, &store, &mount, &delta);
    widgets.sync_store(&mut tree, &store);
    assert_eq!(store.get(position), Some(&UiValue::Vec3([42.0, 60.0, 3.0])));
    assert_eq!(
        tree.pointer_capture(PointerId::Mouse).unwrap().target,
        slider
    );
    assert!(store.drain_actions(&mut tree).is_empty());

    let escape = InputEvent::KeyDown {
        stroke: KeyStroke::logical(KeyCode::Escape, Default::default()),
        repeat: false,
    };
    assert!(
        widgets
            .dispatch(&mut tree, root, escape, Default::default())
            .consumed
    );
    assert!(tree.pointer_capture(PointerId::Mouse).is_none());
    drain_edit(&mut tree, &mut store, EditPhase::Cancel, 20.0);
    let restored = UiValue::Vec3([42.0, 20.0, 3.0]);
    assert_eq!(store.get(position), Some(&restored));
    assert_eq!(
        tree.semantic_node(slider).unwrap().numeric.unwrap().value,
        20.0
    );

    let up = pointer(PointerPhase::Up(PointerButton::Primary), 40.0);
    let _ = widgets.dispatch(&mut tree, root, up, Default::default());
    assert!(tree.pending_actions().is_empty());
    assert!(store.drain_actions(&mut tree).is_empty());
    assert_eq!(store.get(position), Some(&restored));
}

#[test]
fn removing_a_dragging_slider_delivers_one_cancel_for_the_original_channel() {
    let source = r#"
        extern model.position vec3
        template Main {
            if "{visible}" {
                slider id=y bind:value="{model.position.y}" min=0 max=100 step=1 width=116 height=24 {
                    box part=track width=116 height=24 {
                        box part=thumb width=16 height=20
                    }
                }
            }
        }
    "#;
    let module = parse_blueprint(source)
        .unwrap()
        .compile(WIDGET_TAGS)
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
        let mut widgets = Widgets::default();
        let delta = mount.take_delta(&mut store);
        widgets.sync_mount(&mut tree, &store, &mount, &delta);
        widgets.sync_store(&mut tree, &store);
        tree.layout(LayoutPass::new(ViewportMetrics::new([160.0, 48.0])));
        widgets.sync_layout(&mut tree);

        let thumb = widgets.slider_parts(slider).unwrap().thumb;
        let bounds = tree.bounds(thumb).unwrap();
        let start = [
            bounds.x + bounds.width / 2.0,
            bounds.y + bounds.height / 2.0,
        ];
        let down = PointerPhase::Down(PointerButton::Primary).at(PointerId::Mouse, start);
        assert!(
            widgets
                .dispatch(&mut tree, root, down, Default::default())
                .consumed
        );
        let begin = store.drain_actions(&mut tree);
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
            widgets
                .dispatch(&mut tree, root, moved, Default::default())
                .consumed
        );
        assert!(store.set(position, UiValue::Vec3([42.0, 20.0, 3.0])));
        let unrelated = tree.spawn(fret_core::NodeKind::Box, Default::default());
        let delta = tree.with_input_origin(unrelated, SeatId(9), |tree| {
            if unmount {
                mount.unmount(tree, &mut store)
            } else {
                assert!(store.set(visible, false.into()));
                mount.flush(tree, &mut store).unwrap();
                mount.take_delta(&mut store)
            }
        });
        widgets.sync_mount(&mut tree, &store, &mount, &delta);
        widgets.prune(&mut tree);
        assert!(tree.kind(slider).is_none());
        assert!(tree.pointer_capture(PointerId::Mouse).is_none());

        let actions = store.drain_actions(&mut tree);
        assert_eq!(actions.len(), 2, "{actions:?}");
        for (action, (expected, y)) in actions
            .iter()
            .zip([(EditPhase::Live, 35.0), (EditPhase::Cancel, 20.0)])
        {
            let UiAction::SetPath {
                source,
                path,
                mode,
                phase,
                source_kind,
                seat: origin_seat,
                surface: origin_surface,
                tx: origin_tx,
                channel: Some(VectorChannel::Y),
                ..
            } = action
            else {
                panic!("expected channel edit, got {action:?}");
            };
            assert_eq!(
                (*source, *path, *phase, *source_kind),
                (slider, position, expected, ChangeSource::Mouse)
            );
            assert_eq!(
                (origin_seat, origin_surface, origin_tx),
                (seat, surface, tx)
            );
            assert_eq!(*mode, EditMode::Absolute(UiValue::F64(y)));
        }
        assert!(store.drain_actions(&mut tree).is_empty());
        assert_eq!(store.revision(projected), None);
    }
}
