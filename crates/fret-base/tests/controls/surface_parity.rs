use std::time::Duration;

use fret_base::{
    BaseRuntime, CONTROL_TAGS, ControlEvent, ControlInput, NodePool, PartDelta, PoolChange,
    UiSurfaceRuntime, WriterAuthority,
};
use fret_core::{
    ChangeReason, ChangeSource, CoreEditProposal, EditMode, EditPhase, EventKind, FrameClockSample,
    NodeId, NodeKind, SeatId, TransactionId, UiAction, UiTree,
    layout::{Size, ViewportMetrics},
    paint::PaintCache,
    semantics::SemanticsRole,
    text::TextLayoutCache,
};
use fret_data::{
    DataStore, UiValue,
    frame::{AuthoredEdit, SettlementOutcome, SurfaceFrame, SurfaceFrameInput},
    parse_blueprint,
    patch::{
        MountAdmission, MountDelta, MountOptions, MountedBlueprint, ResidentMountCandidate,
        patch_blueprint,
    },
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
        if value == 0 {
            assert!(tree.trigger(show, &EventKind::Click, ChangeSource::Mouse));
        }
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
fn local_proposals_and_open_host_edits_survive_rejected_admission() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut controls = BaseRuntime::default();
    let rows = store.path("rows");
    assert!(store.set(rows, vec![1_i64.into(), 1_i64.into()].into()));
    let host = store.path("host_value");
    assert!(store.set(host, 10.0.into()));
    let mut mount = controls
        .mount(
            &mut tree,
            &mut store,
            parse_blueprint(
                r#"@fret(1)
        extern host_value: Number
        state show: Bool = false
        template Root {
            toggle { key: "toggle"; value <=> show; box @part(trigger) { key: "trigger" } }
            box { key: "host" }
            if (show) { for row in (rows) key (row.self) { text { value: row } } }
        }"#,
            )
            .unwrap(),
            "Root",
            Default::default(),
        )
        .unwrap();
    let surface = mount.root();
    let trigger = tree.find_by_key(surface, "trigger").unwrap();
    let toggle = tree.find_by_key(surface, "toggle").unwrap();
    let control = controls.control(toggle).unwrap();
    let show = mount.module_local_path(&store, toggle, "show").unwrap();
    let source = tree
        .occupant_id(tree.find_by_key(surface, "host").unwrap())
        .unwrap();
    let tx = TransactionId::allocate();
    let origin = tree.surface_origin(surface);
    let queue = |tree: &mut UiTree, phase, delta| {
        let mut proposal = CoreEditProposal::relative(
            tx,
            phase,
            delta,
            ChangeReason::Drag,
            SeatId::PRIMARY,
            origin,
        )
        .with_occupant(source);
        proposal.writer = Some(WriterAuthority::HostPath(host));
        assert!(tree.queue_path_proposal(
            source,
            host,
            None,
            ChangeSource::Mouse,
            proposal,
            phase != EditPhase::Begin
        ));
    };
    let mut text = TextLayoutCache::new();
    let mut paint_cache = PaintCache::default();
    let mut draw_list = DrawList::default();
    let mut deltas = 0;
    let mut publish = |tree: &mut UiTree,
                       store: &mut DataStore,
                       controls: &mut BaseRuntime,
                       mount: &mut MountedBlueprint| {
        UiSurfaceRuntime::new(
            SurfaceFrame {
                tree,
                store,
                text: &mut text,
                paint_cache: &mut paint_cache,
                draw_list: &mut draw_list,
            },
            controls,
        )
        .publish([mount], |_, _, _, _| deltas += 1)
    };

    queue(&mut tree, EditPhase::Begin, 0.0);
    let batch = publish(&mut tree, &mut store, &mut controls, &mut mount).unwrap();
    assert_eq!(batch.actions[0].edit_phase(), Some(EditPhase::Begin));
    let local = controls
        .handle(
            &mut tree,
            &mut store,
            surface,
            ControlInput {
                target: trigger,
                seat: SeatId::PRIMARY,
                source: ChangeSource::Mouse,
                event: ControlEvent::Activate,
            },
        )
        .unwrap();
    queue(&mut tree, EditPhase::Commit, 3.0);
    let revision = store.value_revision();
    assert!(
        publish(&mut tree, &mut store, &mut controls, &mut mount)
            .unwrap_err()
            .to_string()
            .contains("duplicate row key")
    );
    assert_eq!(store.value_revision(), revision);
    assert_eq!(store.get(show), Some(&UiValue::Bool(false)));
    assert_eq!(
        controls.state(control).unwrap().accepted_value(),
        &UiValue::Bool(false)
    );
    assert_eq!(controls.state(control).unwrap().edit_key(), Some(local));

    assert!(store.set(rows, vec![1_i64.into(), 2_i64.into()].into()));
    let batch = publish(&mut tree, &mut store, &mut controls, &mut mount).unwrap();
    assert_eq!(deltas, 1);
    assert_eq!(store.get(show), Some(&UiValue::Bool(true)));
    assert_eq!(
        controls.state(control).unwrap().accepted_value(),
        &UiValue::Bool(true)
    );
    assert_eq!(batch.actions.len(), 1);
    assert!(
        matches!(batch.actions[0].action, UiAction::SetPath { tx: actual, phase: EditPhase::Commit, mode: EditMode::RelativeDelta(delta), .. } if actual == tx && delta == 3.0)
    );
}

#[test]
fn reload_rolls_back_when_a_pending_controller_output_fails_admission() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut controls = BaseRuntime::default();
    let rows = store.path("rows");
    assert!(store.set(rows, vec![1_i64.into(), 1_i64.into()].into()));
    let original = r#"@fret(1)
        template Root {
            toggle &toggle { key: "toggle"; box @part(trigger) { key: "trigger" } }
            text { key: "sample"; value: &toggle.value }
        }"#;
    let mut mount = controls
        .mount(
            &mut tree,
            &mut store,
            parse_blueprint(original).unwrap(),
            "Root",
            Default::default(),
        )
        .unwrap();
    let surface = mount.root();
    let toggle = tree.find_by_key(surface, "toggle").unwrap();
    let trigger = tree.find_by_key(surface, "trigger").unwrap();
    let sample = tree.find_by_key(surface, "sample").unwrap();
    let control = controls.control(toggle).unwrap();
    let occupant = tree.occupant_id(toggle);
    let old_module = std::sync::Arc::clone(mount.module());
    controls
        .handle(
            &mut tree,
            &mut store,
            surface,
            ControlInput {
                target: trigger,
                seat: SeatId::PRIMARY,
                source: ChangeSource::Mouse,
                event: ControlEvent::Activate,
            },
        )
        .unwrap();
    assert_eq!(
        controls.state(control).unwrap().accepted_value(),
        &UiValue::Bool(true)
    );
    assert_eq!(tree.kind(sample), Some(&NodeKind::Text("false".into())));
    let revision = store.value_revision();
    let replacement = original.replacen(
        "text { key:",
        r#"if (&toggle.value) {
        for row in (rows) key (row.self) { box { key: row } }
    }
    text { key:"#,
        1,
    );
    let error = controls
        .reload(
            &mut tree,
            &mut store,
            &mut mount,
            parse_blueprint(&replacement).unwrap(),
        )
        .unwrap_err();
    assert!(error.to_string().contains("duplicate row key"), "{error}");
    assert!(std::sync::Arc::ptr_eq(mount.module(), &old_module));
    assert_eq!(store.value_revision(), revision);
    assert_eq!(tree.kind(sample), Some(&NodeKind::Text("false".into())));
    assert_eq!(tree.occupant_id(toggle), occupant);
    assert_eq!(controls.control(toggle), Some(control));
    assert_eq!(
        controls.state(control).unwrap().accepted_value(),
        &UiValue::Bool(true)
    );

    assert!(store.set(rows, vec![1_i64.into(), 2_i64.into()].into()));
    controls
        .reload(
            &mut tree,
            &mut store,
            &mut mount,
            parse_blueprint(&replacement).unwrap(),
        )
        .unwrap();
    assert!(!std::sync::Arc::ptr_eq(mount.module(), &old_module));
    assert_eq!(tree.kind(sample), Some(&NodeKind::Text("true".into())));
}

#[test]
fn newly_mounted_controller_outputs_settle_in_one_publication() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut controls = BaseRuntime::default();
    let show = store.key::<bool>("show");
    assert!(store.set_typed(show, false));
    let mut mount = controls
        .mount(
            &mut tree,
            &mut store,
            parse_blueprint(
                r#"@fret(1)
                extern show: Bool
                template Feature {
                    state enabled: Bool = true
                    toggle &flag { value <=> enabled; box @part(trigger) { key: "trigger" } }
                    if (&flag.value) { text("Ready") { key: "ready" } }
                }
                template Root {
                    if (show) { Feature {} }
                }"#,
            )
            .unwrap(),
            "Root",
            Default::default(),
        )
        .unwrap();
    assert!(tree.find_by_key(mount.root(), "ready").is_none());
    assert!(store.set_typed(show, true));
    controls.flush(&mut tree, &mut store, &mut mount).unwrap();
    assert!(tree.find_by_key(mount.root(), "ready").is_some());
    assert!(tree.find_by_key(mount.root(), "trigger").is_some());
}

#[test]
fn independent_mount_registrations_keep_projected_writes_on_the_host() {
    let source = r#"@fret(1)
        struct Row { id: RowKey; enabled: Bool }
        state rows: List<Row> = initial_rows
        template Root {
            for row in (rows) key (row.id) {
                toggle { key: "toggle"; value <=> row.enabled; box @part(trigger) { key: "trigger" } }
            }
        }"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut controls = BaseRuntime::default();
    let initial = store.path("initial_rows");
    let rows = UiValue::from(vec![UiValue::from(std::collections::BTreeMap::from([
        ("id".into(), UiValue::U64(2)),
        ("enabled".into(), UiValue::Bool(false)),
    ]))]);
    assert!(store.set(initial, rows.clone()));
    let mut fixtures = [(); 2].map(|_| {
        let mount = controls
            .mount(
                &mut tree,
                &mut store,
                parse_blueprint(source).unwrap(),
                "Root",
                Default::default(),
            )
            .unwrap();
        let root = mount.root();
        let toggle = tree.find_by_key(root, "toggle").unwrap();
        let trigger = tree.find_by_key(root, "trigger").unwrap();
        let path = mount.module_local_path(&store, toggle, "rows").unwrap();
        let local = mount.write_binding(toggle, "value").unwrap().path;
        assert!(store.register_transactional_row_source(&mount, path));
        (mount, toggle, trigger, path, local)
    });
    let mut text = TextLayoutCache::new();
    let mut paint_cache = PaintCache::default();
    let mut draw_list = DrawList::default();
    for (index, (mount, toggle, trigger, path, local)) in fixtures.iter_mut().enumerate() {
        let writer = WriterAuthority::ProjectedHostPath {
            local: *local,
            host: *path,
        };
        assert_eq!(
            controls.resolve_writer_authority(&tree, &store, tree.occupant_id(*toggle).unwrap()),
            writer
        );
        let key = controls
            .handle(
                &mut tree,
                &mut store,
                mount.root(),
                ControlInput {
                    target: *trigger,
                    seat: SeatId::PRIMARY,
                    source: ChangeSource::Keyboard,
                    event: ControlEvent::Activate,
                },
            )
            .unwrap();
        let batch = if index == 0 {
            store.publish_frame(&mut tree, [&mut *mount]).unwrap()
        } else {
            UiSurfaceRuntime::new(
                SurfaceFrame {
                    tree: &mut tree,
                    store: &mut store,
                    text: &mut text,
                    paint_cache: &mut paint_cache,
                    draw_list: &mut draw_list,
                },
                &mut controls,
            )
            .publish([&mut *mount], |_, _, _, _| {})
            .unwrap()
        };
        assert_eq!(batch.actions.len(), 2);
        for (item, phase) in batch
            .actions
            .iter()
            .zip([EditPhase::Begin, EditPhase::Commit])
        {
            assert_eq!(item.edit_phase(), Some(phase));
            assert_eq!(item.writer, Some(writer));
            assert!(
                matches!(item.action, UiAction::SetPath { tx, path, .. } if tx.0 == key.tx && path == *local)
            );
        }
        assert_eq!(store.get(*path), Some(&rows));
        controls.unmount(&mut tree, &mut store, mount);
    }
}

#[test]
fn authored_request_settles_only_from_its_canonical_readback() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut controls = BaseRuntime::default();
    let mut mount = controls
        .mount(
            &mut tree,
            &mut store,
            parse_blueprint(
                r#"@fret(1)
        state flag: Bool = false
        state unrelated: Bool = false
        template Root {
            toggle { key: "ok"; value: flag; box @part(trigger) { key: "accept" }
                on change(next) => set flag = next
            }
            toggle { key: "bad"; value: false; box @part(trigger) { key: "reject" }
                on change(next) => set unrelated = next
            }
        }"#,
            )
            .unwrap(),
            "Root",
            Default::default(),
        )
        .unwrap();
    let root = mount.root();
    let mut text = TextLayoutCache::new();
    let mut paint_cache = PaintCache::default();
    let mut draw_list = DrawList::default();
    for (control, trigger, applied) in [("ok", "accept", true), ("bad", "reject", false)] {
        let node = tree.find_by_key(root, control).unwrap();
        let target = tree.find_by_key(root, trigger).unwrap();
        let id = controls.control(node).unwrap();
        let key = controls
            .handle(
                &mut tree,
                &mut store,
                root,
                ControlInput {
                    target,
                    seat: SeatId::PRIMARY,
                    source: ChangeSource::Mouse,
                    event: ControlEvent::Activate,
                },
            )
            .unwrap();
        let batch = UiSurfaceRuntime::new(
            SurfaceFrame {
                tree: &mut tree,
                store: &mut store,
                text: &mut text,
                paint_cache: &mut paint_cache,
                draw_list: &mut draw_list,
            },
            &mut controls,
        )
        .publish([&mut mount], |_, _, _, _| {})
        .unwrap();
        let [receipt] = batch.settlements.as_slice() else {
            panic!("expected one receipt: {batch:?}");
        };
        assert_eq!(receipt.tx.0, key.tx);
        assert_eq!(receipt.occupant.node, node);
        assert!(if applied {
            matches!(receipt.outcome, SettlementOutcome::Applied { .. })
        } else {
            receipt.outcome == SettlementOutcome::Rejected
        });
        let state = controls.state(id).unwrap();
        assert_eq!(state.accepted_value(), &UiValue::Bool(applied));
        assert_eq!(state.issue().is_none(), applied);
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
                let mut input =
                    SurfaceFrameInput::new(root, ViewportMetrics::new([24.0; 2]), 1.0, dt_seconds)
                        .with_frame_epoch(epoch);
                if explicit_sample {
                    input = input.with_clock(FrameClockSample {
                        frame_epoch: epoch,
                        dt_seconds,
                        monotonic_ns: epoch * 125_000_000,
                    });
                }
                let base_before = runtime.controls.frame_counter();
                let core_before = runtime.frame.tree.motion_time();
                runtime.refresh_for_input(input, []).unwrap();
                assert_eq!(runtime.controls.frame_counter(), base_before);
                assert_eq!(runtime.frame.tree.motion_time(), core_before);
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
fn input_refresh_buffers_earlier_authored_reads_before_local_edits() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut controls = BaseRuntime::default();
    let mut mount = controls
        .mount(
            &mut tree,
            &mut store,
            parse_blueprint(
                r#"@fret(1)
                action observe(Bool)
                state flag: Bool = false
                template Root {
                    button { key: "observe"; on click => emit observe(flag) }
                    toggle { key: "toggle"; value <=> flag; box @part(trigger) { key: "change" } }
                }"#,
            )
            .unwrap(),
            "Root",
            Default::default(),
        )
        .unwrap();
    let root = mount.root();
    let observer = tree.find_by_key(root, "observe").unwrap();
    let change = tree.find_by_key(root, "change").unwrap();
    let flag = mount.module_local_path(&store, observer, "flag").unwrap();
    assert!(tree.trigger(observer, &EventKind::Click, ChangeSource::Mouse));
    assert!(
        controls
            .handle(
                &mut tree,
                &mut store,
                root,
                ControlInput {
                    target: change,
                    seat: SeatId::PRIMARY,
                    source: ChangeSource::Mouse,
                    event: ControlEvent::Activate,
                },
            )
            .is_some()
    );
    let mut text = TextLayoutCache::new();
    let mut paint_cache = PaintCache::default();
    let mut draw_list = DrawList::default();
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
    let input = SurfaceFrameInput::new(root, ViewportMetrics::new([100.0; 2]), 1.0, 0.0);
    runtime.refresh_for_input(input, [&mut mount]).unwrap();
    assert_eq!(runtime.frame.store.get(flag), Some(&UiValue::Bool(true)));
    assert!(
        runtime
            .frame
            .tree
            .trigger(observer, &EventKind::Click, ChangeSource::Mouse)
    );
    let actions: Vec<_> = runtime
        .publish([&mut mount], |_, _, _, _| {})
        .unwrap()
        .into_actions()
        .collect();
    assert!(
        matches!(
            actions.as_slice(),
            [
                UiAction::Trigger {
                    payload: Some(UiValue::Bool(false)),
                    ..
                },
                UiAction::Trigger {
                    payload: Some(UiValue::Bool(true)),
                    ..
                },
            ]
        ),
        "{actions:?}"
    );
    assert!(
        runtime
            .publish([&mut mount], |_, _, _, _| {})
            .unwrap()
            .actions
            .is_empty()
    );
}

#[test]
fn single_mount_reload_cannot_publish_unadmitted_peer_structure() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut controls = BaseRuntime::default();
    let rows = store.path("rows");
    assert!(store.set(rows, vec![1_i64.into(), 1_i64.into()].into()));
    let first = |text| parse_blueprint(text).unwrap();
    let mut first_mount = controls
        .mount(
            &mut tree,
            &mut store,
            first("@fret(1)\ntemplate Root { text { value: \"original\" } }"),
            "Root",
            Default::default(),
        )
        .unwrap();
    let mut peer = controls
        .mount(
            &mut tree,
            &mut store,
            parse_blueprint(
                r#"@fret(1)
                state show: Bool = false
                template Root {
                    toggle { key: "toggle"; value <=> show; box @part(trigger) { key: "change" } }
                    if (show) { for row in (rows) key (row.self) { text { value: row } } }
                }"#,
            )
            .unwrap(),
            "Root",
            Default::default(),
        )
        .unwrap();
    let peer_root = peer.root();
    let change = tree.find_by_key(peer_root, "change").unwrap();
    let show = peer.module_local_path(&store, change, "show").unwrap();
    assert!(
        controls
            .handle(
                &mut tree,
                &mut store,
                peer_root,
                ControlInput {
                    target: change,
                    seat: SeatId::PRIMARY,
                    source: ChangeSource::Mouse,
                    event: ControlEvent::Activate,
                }
            )
            .is_some()
    );
    let replacement = "@fret(1)\ntemplate Root { text { value: \"replacement\" } }";
    let before = store.value_revision();
    assert!(
        controls
            .reload(&mut tree, &mut store, &mut first_mount, first(replacement))
            .is_err()
    );
    assert_eq!(store.value_revision(), before);
    assert_eq!(store.get(show), Some(&UiValue::Bool(false)));
    assert_eq!(
        tree.kind(tree.children(first_mount.root())[0]),
        Some(&NodeKind::Text("original".into()))
    );
    assert!(
        controls
            .flush(&mut tree, &mut store, &mut peer)
            .unwrap_err()
            .to_string()
            .contains("duplicate row key")
    );

    struct NoKit;
    impl MountAdmission for NoKit {
        fn prepare(
            &mut self,
            _: &UiTree,
            _: &mut DataStore,
            _: &MountedBlueprint,
            _: &ResidentMountCandidate<'_>,
        ) -> Result<(), fret_data::BlueprintError> {
            Ok(())
        }
        fn commit(&mut self, _: &mut UiTree, _: &DataStore, _: &MountedBlueprint, _: &MountDelta) {}
    }
    assert!(store.set(rows, vec![1_i64.into(), 2_i64.into()].into()));
    controls
        .reload_with_mount_admission(
            &mut tree,
            &mut store,
            &mut first_mount,
            first(replacement),
            [&mut peer],
            &mut NoKit,
        )
        .unwrap();
    assert_eq!(store.get(show), Some(&UiValue::Bool(true)));
}

#[test]
fn kit_admission_failure_preserves_live_bindings_and_source() {
    #[derive(Default)]
    struct Kit {
        slot: Option<NodeId>,
        commits: usize,
    }
    impl MountAdmission for Kit {
        fn prepare(
            &mut self,
            tree: &UiTree,
            store: &mut DataStore,
            mount: &MountedBlueprint,
            candidate: &ResidentMountCandidate<'_>,
        ) -> Result<(), fret_data::BlueprintError> {
            let mut keys = std::collections::HashSet::new();
            for control in candidate.controllers(tree, "toggle") {
                for part in control
                    .owned_parts(tree, mount)
                    .filter(|part| part.is_part("trigger"))
                {
                    let key = part
                        .property(store, "item-key")
                        .and_then(|value| value.as_str()?.parse::<usize>().ok());
                    if !key.is_some_and(|key| keys.insert(key)) {
                        return Err(fret_data::BlueprintError::new(
                            part.span(),
                            "kit requires a unique numeric slot key",
                        ));
                    }
                }
            }
            Ok(())
        }
        fn commit(
            &mut self,
            tree: &mut UiTree,
            _: &DataStore,
            mount: &MountedBlueprint,
            _: &MountDelta,
        ) {
            self.commits += 1;
            self.slot = tree.find_by_key(mount.root(), "slot");
        }
    }
    let blueprint = |key: &str| {
        parse_blueprint(&format!(r#"@fret(1)
        template Root {{ toggle {{ key: "owner"; box @part(trigger) {{ key: "slot"; item-key: "{key}" }} }} }}"#)).unwrap()
    };
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut controls = BaseRuntime::default();
    let mut mount = controls
        .mount(
            &mut tree,
            &mut store,
            blueprint("0"),
            "Root",
            Default::default(),
        )
        .unwrap();
    let slot = tree.find_by_key(mount.root(), "slot").unwrap();
    let occupant = tree.occupant_id(slot);
    let original = std::sync::Arc::clone(mount.module());
    let mut kit = Kit {
        slot: Some(slot),
        ..Default::default()
    };
    let error = controls
        .reload_with_mount_admission(
            &mut tree,
            &mut store,
            &mut mount,
            blueprint("bad"),
            [],
            &mut kit,
        )
        .unwrap_err();
    assert!(error.to_string().contains("unique numeric slot key"));
    assert_eq!(kit.commits, 0);
    assert_eq!(kit.slot, Some(slot));
    assert!(std::sync::Arc::ptr_eq(mount.module(), &original));
    assert_eq!(tree.occupant_id(slot), occupant);
    assert!(controls.part_owner(slot).is_some());
    controls
        .reload_with_mount_admission(
            &mut tree,
            &mut store,
            &mut mount,
            blueprint("1"),
            [],
            &mut kit,
        )
        .unwrap();
    assert_eq!(kit.commits, 1);
    assert_eq!(kit.slot, Some(slot));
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
