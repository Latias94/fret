use std::time::Duration;

use fret_base::{
    BaseRuntime, CONTROL_TAGS, ControlEvent, ControlInput, NodePool, PartDelta, PoolChange,
    UiSurfaceRuntime, WriterAuthority,
};
use fret_core::{
    ChangeReason, ChangeSource, EditMode, EditPhase, EventKind, FrameClockSample, NodeId, NodeKind,
    SeatId, UiAction, UiTree,
    layout::{Size, ViewportMetrics},
    paint::PaintCache,
    semantics::SemanticsRole,
    text::TextLayoutCache,
};
use fret_data::{
    DataStore, UiValue,
    frame::{AuthoredEdit, SurfaceFrame, SurfaceFrameInput},
    parse_blueprint,
    patch::{MountDelta, MountOptions, patch_blueprint},
};
use fret_render::DrawList;

#[test]
fn pooled_nodes_keep_keys_and_rotate_semantic_identity_on_rebind() {
    let mut tree = UiTree::new();
    let mut pool = NodePool::default();
    pool.reconcile(&mut tree, [1, 2, 2], |_, _| {});
    assert_eq!(pool.len(), 2);
    let stable = pool.get(&2).unwrap();
    let recycled = pool.get(&1).unwrap();
    let old_identity = tree.semantics_id(recycled);
    let mut binds = Vec::new();
    pool.reconcile(&mut tree, [2, 3, 3], |_, change| match change {
        PoolChange::Bind {
            key,
            node,
            previous,
        } => binds.push((*key, node, previous.copied())),
        PoolChange::Remove { .. } => panic!("the leaving slot should be recycled"),
    });
    assert_eq!(pool.get(&2), Some(stable));
    assert_eq!(binds, [(3, recycled, Some(1))]);
    let mut slots: Vec<_> = pool.slots().map(|(&key, node)| (key, node)).collect();
    slots.sort_unstable_by_key(|&(key, _)| key);
    assert_eq!(slots, [(2, stable), (3, recycled)]);
    assert_ne!(tree.semantics_id(recycled), old_identity);
    assert_eq!(
        pool.set_item_semantics(&mut tree, &3, SemanticsRole::ListItem, Some((3, 10)), None),
        Some(recycled)
    );
    assert_eq!(
        tree.authored_semantics(recycled).unwrap().position_in_set,
        Some(4)
    );

    let stable_identity = tree.semantics_id(stable);
    assert!(tree.remove_subtree(recycled));
    let mut removed = false;
    pool.reconcile(&mut tree, [3], |_, change| {
        removed |= matches!(change, PoolChange::Remove { key: &3, node } if node == recycled);
    });
    assert!(removed);
    assert_eq!(pool.slots().collect::<Vec<_>>(), [(&3, stable)]);
    assert_ne!(tree.semantics_id(stable), stable_identity);

    pool.reconcile(&mut tree, [], |_, _| {});
    assert_eq!(pool.slots().count(), 0);
    assert!(tree.kind(stable).is_none());
}

#[test]
fn surface_clock_advances_once_and_removed_mounts_deliver_final_deltas() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut controls = BaseRuntime::default();
    let mut text = TextLayoutCache::new();
    let mut paint_cache = PaintCache::default();
    let mut draw_list = DrawList::default();
    let source = r#"
        @fret(1)

        template Root {
            toggle &toggle { key: "toggle";
                box @part(trigger) {
                    width: 32px
                    height: 20px
                }
            }
        }
    "#;
    let mut mount = controls
        .mount(
            &mut tree,
            &mut store,
            parse_blueprint(source).unwrap(),
            "Root",
            Default::default(),
        )
        .unwrap();
    let mut other = controls
        .mount(
            &mut tree,
            &mut store,
            parse_blueprint(source).unwrap(),
            "Root",
            Default::default(),
        )
        .unwrap();
    let root = mount.root();
    let retired = other.root();
    let toggle = tree.find_by_key(retired, "toggle").unwrap();
    let id = controls.control(toggle).unwrap();
    let input = SurfaceFrameInput::new(root, ViewportMetrics::new([240.0, 160.0]), 1.0, 0.016);
    let mut runtime = UiSurfaceRuntime::new(
        SurfaceFrame {
            tree: &mut tree,
            store: &mut store,
            text: &mut text,
            paint_cache: &mut paint_cache,
            draw_list: &mut draw_list,
        },
        &mut controls,
    );
    runtime.advance(Duration::from_millis(16));
    assert!(runtime.frame.tree.remove_subtree(retired));
    let mut removed = Vec::new();
    let result = runtime
        .step_with_mount_deltas(input, [&mut mount, &mut other], |_, _, mount, delta| {
            assert_eq!(mount.root(), NodeId::default());
            removed.extend_from_slice(&delta.removed);
        })
        .unwrap();
    assert!(result.repainted);
    assert_eq!(controls.frame_counter(), 1);
    assert!(controls.state(id).is_none());
    assert!(removed.contains(&toggle));
    assert_eq!(other.root(), NodeId::default());

    let runtime = UiSurfaceRuntime::new(
        SurfaceFrame {
            tree: &mut tree,
            store: &mut store,
            text: &mut text,
            paint_cache: &mut paint_cache,
            draw_list: &mut draw_list,
        },
        &mut controls,
    );
    runtime
        .step_with_measure(input, [&mut mount], |_, _, _, _, _| Size::ZERO)
        .unwrap();
    assert_eq!(controls.frame_counter(), 2);
}

#[test]
fn attaching_an_undrained_mount_retires_controls_when_its_root_is_removed() {
    let blueprint = parse_blueprint(
        r#"@fret(1)
template Root { toggle &toggle { key: "toggle"; box &trigger @part(trigger) { key: "trigger" } } }"#,
    )
    .unwrap()
    .compile(CONTROL_TAGS)
    .unwrap();
    for use_surface_frame in [false, true] {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let mut controls = BaseRuntime::default();
        let mut mount = blueprint
            .mount(
                &mut tree,
                &mut store,
                "Root",
                MountOptions {
                    track_changes: true,
                    ..Default::default()
                },
            )
            .unwrap();
        controls.attach(&mut tree, &mut store, &mount).unwrap();
        let toggle = tree.find_by_key(mount.root(), "toggle").unwrap();
        let trigger = tree.find_by_key(mount.root(), "trigger").unwrap();
        let id = controls.control(toggle).unwrap();
        assert!(controls.part_owner(trigger).is_some());
        assert!(tree.remove_subtree(mount.root()));
        let mut removed = Vec::new();
        if use_surface_frame {
            // Another controller can retire the mount and receive its final authored delta first.
            removed.extend(mount.unmount(&mut tree, &mut store).removed);
        }
        let receive = |_: &mut UiTree,
                       _: &DataStore,
                       _: &fret_data::patch::MountedBlueprint,
                       delta: &fret_data::patch::MountDelta| {
            removed.extend_from_slice(&delta.removed);
        };
        if use_surface_frame {
            let root = tree.spawn(NodeKind::Box, Default::default());
            UiSurfaceRuntime::new(
                SurfaceFrame {
                    tree: &mut tree,
                    store: &mut store,
                    text: &mut TextLayoutCache::new(),
                    paint_cache: &mut PaintCache::default(),
                    draw_list: &mut DrawList::default(),
                },
                &mut controls,
            )
            .step_with_mount_deltas(
                SurfaceFrameInput::new(root, ViewportMetrics::new([240.0, 160.0]), 1.0, 0.0),
                [&mut mount],
                receive,
            )
            .unwrap();
        } else {
            controls
                .flush_with_mount_deltas(&mut tree, &mut store, &mut mount, receive)
                .unwrap();
        }
        assert_eq!(mount.root(), NodeId::default());
        assert_eq!(removed, [toggle]);
        assert!(!removed.contains(&trigger), "{removed:?}");
        assert!(controls.part_owner(trigger).is_none());
        assert!(controls.control(toggle).is_none());
        assert!(controls.state(id).is_none());
    }
}

#[test]
fn nested_mount_keeps_its_parts_when_the_parent_rebinds_and_removes_a_control() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut controls = BaseRuntime::default();
    let parent_source = r#"@fret(1)
        template Root {
            toggle &toggle { key: "parent"
                box &wrapper @part(trigger) { key: "wrapper"; host_slot &nested { key: "nested" } }
                box &alternate { key: "alternate" }
            }
            host_slot &survivor { key: "survivor" }
        }"#;
    let mut parent = controls
        .mount(
            &mut tree,
            &mut store,
            parse_blueprint(parent_source).unwrap(),
            "Root",
            Default::default(),
        )
        .unwrap();
    let child = controls
        .mount(
            &mut tree,
            &mut store,
            parse_blueprint(
                r#"@fret(1)
                template Root { toggle &child { key: "child"
                    box @part(trigger) { key: "child-trigger" }
                } }"#,
            )
            .unwrap(),
            "Root",
            Default::default(),
        )
        .unwrap();
    tree.append_child(parent.host_slot("nested").unwrap(), child.root())
        .unwrap();

    let root = tree.find_by_key(parent.root(), "parent").unwrap();
    let wrapper = tree.find_by_key(parent.root(), "wrapper").unwrap();
    let alternate = tree.find_by_key(parent.root(), "alternate").unwrap();
    let child_root = tree.find_by_key(child.root(), "child").unwrap();
    let child_trigger = tree.find_by_key(child.root(), "child-trigger").unwrap();
    let child_id = controls.control(child_root).unwrap();
    let child_owner = controls.part_owner(child_trigger).unwrap();
    let parent_id = controls.control(root).unwrap();
    let toggle = CONTROL_TAGS.iter().find(|tag| tag.tag == "toggle").unwrap();
    let mut parts = fret_base::MountedParts::new(&tree, &parent, root, toggle);
    let projector = fret_base::ControlProjector::new(&mut tree);
    controls.take_delta();

    patch_blueprint(
        &mut tree,
        &mut store,
        &mut parent,
        parse_blueprint(
            &parent_source
                .replace("box &wrapper @part(trigger)", "box &wrapper")
                .replace("box &alternate", "box &alternate @part(trigger)"),
        )
        .unwrap(),
    )
    .unwrap();
    let delta = parent.take_delta(&mut store);
    assert!(delta.parts_changed.contains(&wrapper));
    assert!(parts.sync(&mut tree, &parent, &delta, &projector));
    controls.reconcile(&mut tree, &mut store, &parent, &delta);
    assert_eq!(parts.part(fret_base::PartId("trigger")), Some(alternate));
    assert_eq!(controls.part_owner(child_trigger), Some(child_owner));

    // A parent delta can revisit a retained boundary and its descendants.
    controls.reconcile(
        &mut tree,
        &mut store,
        &parent,
        &MountDelta {
            parts_changed: vec![root, wrapper],
            ..Default::default()
        },
    );
    assert_eq!(controls.control(child_root), Some(child_id));
    assert_eq!(controls.part_owner(child_trigger), Some(child_owner));
    assert!(!controls.take_delta().parts.iter().any(|part| match part {
        PartDelta::Added(binding) | PartDelta::Removed(binding) => binding.node == child_trigger,
        PartDelta::Retargeted { previous, current } =>
            [previous.node, current.node].contains(&child_trigger),
    }));

    let survivor = parent.host_slot("survivor").unwrap();
    tree.append_child(survivor, child.root()).unwrap();
    controls
        .reload(
            &mut tree,
            &mut store,
            &mut parent,
            parse_blueprint(
                "@fret(1)\ntemplate Root { host_slot &survivor { key: \"survivor\" } }",
            )
            .unwrap(),
        )
        .unwrap();
    assert!(controls.state(parent_id).is_none());
    assert_eq!(tree.parent(child.root()), Some(survivor));
    assert_eq!(controls.control(child_root), Some(child_id));
    assert_eq!(controls.part_owner(child_trigger), Some(child_owner));
}

#[test]
fn surface_publication_rolls_back_earlier_mounts_and_releases_deltas_together() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut controls = BaseRuntime::default();
    let divisor = store.key::<i64>("divisor");
    let host = store.key::<i64>("host");
    assert!(store.set_typed(divisor, 1));
    assert!(store.set_typed(host, 0));
    let mut first = controls
        .mount(
            &mut tree,
            &mut store,
            parse_blueprint(
                r#"@fret(1)
                extern host: Int
                state visible: Bool = false
                template Root {
                    button { key: "show"; on click => { set visible = true; emit write_intent(host, 1); } }
                    if (visible) { box { key: "first" } }
                }"#,
            )
            .unwrap(),
            "Root",
            Default::default(),
        )
        .unwrap();
    let mut second = controls
        .mount(
            &mut tree,
            &mut store,
            parse_blueprint(
                r#"@fret(1)
                extern readonly divisor: Int
                template Root { if (1 / divisor > 0) { box { key: "second" } } }"#,
            )
            .unwrap(),
            "Root",
            Default::default(),
        )
        .unwrap();
    let [a, b] = [first.root(), second.root()];
    let show = tree.find_by_key(a, "show").unwrap();
    let visible = first.module_local_path(&store, show, "visible").unwrap();
    let initial_nodes = tree.len();
    let mut text = TextLayoutCache::new();
    let mut paint_cache = PaintCache::default();
    let mut draw_list = DrawList::default();

    for value in [0, -1] {
        assert!(store.set_typed(divisor, value));
        assert!(tree.trigger(show, &EventKind::Click, ChangeSource::Mouse));
        let revision = store.value_revision();
        let mut runtime = UiSurfaceRuntime::new(
            SurfaceFrame {
                tree: &mut tree,
                store: &mut store,
                text: &mut text,
                paint_cache: &mut paint_cache,
                draw_list: &mut draw_list,
            },
            &mut controls,
        );
        let mut delivered = Vec::new();
        let batch = runtime.publish([&mut first, &mut second], |tree, store, mount, _| {
            assert_eq!(store.publication_stage(), None);
            assert!(tree.find_by_key(a, "first").is_some());
            assert!(tree.find_by_key(b, "second").is_none());
            delivered.push(mount.root());
        });
        if value == 0 {
            assert!(batch.unwrap_err().to_string().contains("zero"));
            assert!(delivered.is_empty());
            assert_eq!(tree.len(), initial_nodes);
            assert!(tree.find_by_key(a, "first").is_none());
            assert!(tree.find_by_key(b, "second").is_some());
            assert_eq!(store.value_revision(), revision);
            assert_eq!(
                store.get(visible).and_then(|value| value.as_bool()),
                Some(false)
            );
            assert!(tree.pending_actions().is_empty());
        } else {
            let batch = batch.unwrap();
            assert_eq!(batch.actions.len(), 1);
            assert_eq!(delivered, [a, b]);
        }
    }
}

#[test]
fn shared_tree_clocks_advance_once_per_epoch_after_input_refresh() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut controls = BaseRuntime::default();
    let mut text = TextLayoutCache::new();
    let mut paint_cache = PaintCache::default();
    let mut draw_list = DrawList::default();
    let roots = [(); 2].map(|_| tree.spawn(NodeKind::Box, Default::default()));

    for explicit_sample in [true, false] {
        let starting_frame = controls.frame_counter();
        for (offset, dt_seconds) in [(0, 0.0), (1, 0.125)] {
            let epoch = starting_frame + offset + 1;
            let before = tree.motion_time();
            for root in roots {
                let mut runtime = UiSurfaceRuntime::new(
                    SurfaceFrame {
                        tree: &mut tree,
                        store: &mut store,
                        text: &mut text,
                        paint_cache: &mut paint_cache,
                        draw_list: &mut draw_list,
                    },
                    &mut controls,
                );
                let input =
                    SurfaceFrameInput::new(root, ViewportMetrics::new([24.0; 2]), 1.0, dt_seconds)
                        .with_frame_epoch(epoch);
                let base_before = runtime.controls.frame_counter();
                let core_before = runtime.frame.tree.motion_time();
                runtime.refresh_for_input(input, []).unwrap();
                assert_eq!(runtime.controls.frame_counter(), base_before);
                assert_eq!(runtime.frame.tree.motion_time(), core_before);
                if explicit_sample {
                    runtime = runtime.with_clock(FrameClockSample {
                        frame_epoch: epoch,
                        dt_seconds,
                        monotonic_ns: epoch * 125_000_000,
                    });
                }
                runtime.step(input, []).unwrap();
                assert_eq!(controls.frame_counter(), epoch);
                assert_eq!(
                    tree.motion_time() - before,
                    Duration::from_secs_f32(dt_seconds)
                );
            }
        }
    }
}

#[test]
fn mounted_request_preserves_the_skin_payload_and_drops_a_retired_part_edit() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut controls = BaseRuntime::default();
    let mut mount = controls
        .mount(
            &mut tree,
            &mut store,
            parse_blueprint(
                r#"@fret(1)
                action changed(Bool) = "changed"
                template Root {
                    toggle { key: "toggle"; value: false
                        box @part(trigger) { key: "trigger" }
                        on change(next) => emit changed(next)
                    }
                }"#,
            )
            .unwrap(),
            "Root",
            Default::default(),
        )
        .unwrap();
    let surface = mount.root();
    let root = tree.find_by_key(surface, "toggle").unwrap();
    let target = tree.find_by_key(surface, "trigger").unwrap();
    let id = controls.control(root).unwrap();
    assert_eq!(
        controls.resolve_writer_authority(&tree, &store, tree.occupant_id(root).unwrap()),
        WriterAuthority::ControlledRequest
    );

    let mut text = TextLayoutCache::new();
    let mut paint_cache = PaintCache::default();
    let mut draw_list = DrawList::default();
    for recycle in [true, false] {
        let key = controls
            .handle(
                &mut tree,
                &mut store,
                surface,
                ControlInput {
                    target,
                    seat: SeatId::PRIMARY,
                    source: ChangeSource::Mouse,
                    event: ControlEvent::Activate,
                },
            )
            .unwrap();
        assert_eq!(
            controls.state(id).unwrap().edit_baseline(key),
            Some(&UiValue::Bool(false))
        );
        if recycle {
            tree.retire_occupant(target).unwrap();
        }
        let mut runtime = UiSurfaceRuntime::new(
            SurfaceFrame {
                tree: &mut tree,
                store: &mut store,
                text: &mut text,
                paint_cache: &mut paint_cache,
                draw_list: &mut draw_list,
            },
            &mut controls,
        );
        let batch = runtime.publish([&mut mount], |_, _, _, _| {}).unwrap();
        if recycle {
            assert!(batch.actions.is_empty());
            assert!(runtime.controls.state(id).unwrap().edit_key().is_none());
        } else {
            let [output] = batch.actions.as_slice() else {
                panic!("expected one mounted request");
            };
            assert!(matches!(
                output.action,
                UiAction::Trigger { payload: Some(UiValue::Bool(true)), tx, .. } if tx.0 == key.tx
            ));
            assert!(matches!(output.edit, Some(AuthoredEdit {
                mode: EditMode::Absolute(UiValue::Bool(true)),
                phase: EditPhase::Commit,
                reason: ChangeReason::TriggerToggle,
                tx,
            }) if tx.0 == key.tx));
        }
    }
}
