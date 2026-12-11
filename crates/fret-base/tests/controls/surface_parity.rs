use crate::fixture::find_by_key;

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
    BlueprintDraft, DataStore, MountId, SandboxPolicy, UiValue,
    frame::{AuthoredEdit, SettlementOutcome, SurfaceFrame, SurfaceFrameInput},
    parse_blueprint,
    patch::{MountAdmission, MountDelta, MountOptions, MountedBlueprint, ResidentMountCandidate},
};
use fret_render::DrawList;

fn mount_with_node_budget(
    tree: &mut UiTree,
    store: &mut DataStore,
    controls: &mut BaseRuntime,
    source: &str,
    readable_paths: &[&str],
    writable_paths: &[&str],
) -> MountedBlueprint {
    let namespace = MountId("mod.limited".into());
    let mut policy = SandboxPolicy::for_mount(namespace.clone());
    policy.limits.max_nodes = 8;
    for &path in readable_paths {
        policy.allow_read(path);
    }
    for &path in writable_paths {
        policy.allow_write(path);
    }
    let mut mount = BlueprintDraft::new(parse_blueprint(source).unwrap())
        .mount_with_tags(
            tree,
            store,
            "Root",
            MountOptions {
                namespace: Some(namespace),
                track_changes: true,
                ..Default::default()
            },
            &policy,
            CONTROL_TAGS,
        )
        .unwrap();
    controls.attach(tree, store, &mount).unwrap();
    let _ = mount.take_delta(store);
    controls.flush(tree, store, &mut mount).unwrap();
    mount
}

fn overflowing_rows() -> UiValue {
    UiValue::from((1..=9).map(UiValue::I64).collect::<Vec<_>>())
}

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
export component Root() {
    toggle &toggle(key: "toggle") {
        row(w: 32px, h: 20px) as export part trigger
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
    let toggle = find_by_key(&tree, &store, &other, retired, "toggle").unwrap();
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
export component Root() {
    toggle &toggle(key: "toggle") { row &trigger(key: "trigger") as export part trigger }
}"#,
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
        let toggle = find_by_key(&tree, &store, &mount, mount.root(), "toggle").unwrap();
        let trigger = find_by_key(&tree, &store, &mount, mount.root(), "trigger").unwrap();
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
export component Root() {
    toggle &toggle(key: "parent") {
        row &wrapper(key: "wrapper") as export part trigger { host_slot &nested(key: "nested") }
        row &alternate(key: "alternate")
    }
    host_slot &survivor(key: "survivor")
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
export component Root() {
    toggle &child(key: "child") {
        row(key: "child-trigger") as export part trigger
    }
}"#,
            )
            .unwrap(),
            "Root",
            Default::default(),
        )
        .unwrap();
    tree.append_child(parent.host_slot("nested").unwrap(), child.root())
        .unwrap();

    let root = find_by_key(&tree, &store, &parent, parent.root(), "parent").unwrap();
    let wrapper = find_by_key(&tree, &store, &parent, parent.root(), "wrapper").unwrap();
    let alternate = find_by_key(&tree, &store, &parent, parent.root(), "alternate").unwrap();
    let child_root = find_by_key(&tree, &store, &child, child.root(), "child").unwrap();
    let child_trigger = find_by_key(&tree, &store, &child, child.root(), "child-trigger").unwrap();
    let child_id = controls.control(child_root).unwrap();
    let child_owner = controls.part_owner(child_trigger).unwrap();
    let parent_id = controls.control(root).unwrap();
    let toggle = CONTROL_TAGS.iter().find(|tag| tag.tag == "toggle").unwrap();
    let mut parts = fret_base::MountedParts::new(&tree, &parent, root, toggle);
    let projector = fret_base::ControlProjector::new(&mut tree);
    controls.take_delta();

    store
        .reload_mount_with(
            &mut tree,
            &mut parent,
            parse_blueprint(
                &parent_source
                    .replace(
                        "row &wrapper(key: \"wrapper\") as export part trigger",
                        "row &wrapper(key: \"wrapper\")",
                    )
                    .replace(
                        "row &alternate(key: \"alternate\")",
                        "row &alternate(key: \"alternate\") as export part trigger",
                    ),
            )
            .unwrap(),
            &mut (),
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
                "@fret(1)\nexport component Root() {\n    host_slot &survivor(key: \"survivor\")\n}",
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
    let rows = store.path("rows");
    let host = store.key::<i64>("host");
    assert!(store.set(rows, UiValue::from(vec![UiValue::I64(1)])));
    assert!(store.set_typed(host, 0));
    let mut first = controls
        .mount(
            &mut tree,
            &mut store,
            parse_blueprint(
                r#"@fret(1)
extern host: Int
state visible: Bool = false
export component Root() {
    button(key: "show") { on click => { set visible = true; emit write_intent(host, 1); } }
    if visible { text("First", key: "first") }
}"#,
            )
            .unwrap(),
            "Root",
            Default::default(),
        )
        .unwrap();
    let mut second = mount_with_node_budget(
        &mut tree,
        &mut store,
        &mut controls,
        r#"@fret(1)
extern readonly rows: List<Int>
export component Root() {
    for row in rows key row { text("Second", key: f"{row}") }
}"#,
        &["rows"],
        &[],
    );
    let [a, b] = [first.root(), second.root()];
    let show = find_by_key(&tree, &store, &first, a, "show").unwrap();
    let visible = first.module_local_path(&store, show, "visible").unwrap();
    let initial_nodes = tree.len();
    let mut text = TextLayoutCache::new();
    let mut paint_cache = PaintCache::default();
    let mut draw_list = DrawList::default();

    for (rejected, next) in [(true, overflowing_rows()), (false, Vec::new().into())] {
        assert!(store.set(rows, next));
        if rejected {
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
            assert!(tree.children(a).iter().any(|&node| {
                tree.text_content(node)
                    .is_some_and(|text| text.as_str() == "First")
            }));
            assert!(!tree.children(b).iter().any(|&node| {
                tree.text_content(node)
                    .is_some_and(|text| text.as_str() == "Second")
            }));
            delivered.push(mount.root());
        });
        if rejected {
            let error = batch.unwrap_err();
            assert!(
                error.message.contains("Nodes limit of 8 exceeded"),
                "{error}"
            );
            assert!(delivered.is_empty());
            assert_eq!(tree.len(), initial_nodes);
            assert!(find_by_key(&tree, &store, &first, a, "first").is_none());
            assert!(find_by_key(&tree, &store, &second, b, "1").is_some());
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
    assert!(store.set(rows, overflowing_rows()));
    let host = store.path("host_value");
    assert!(store.set(host, 10.0.into()));
    let mut mount = mount_with_node_budget(
        &mut tree,
        &mut store,
        &mut controls,
        r#"@fret(1)
extern host_value: Number
extern readonly rows: List<Int>
state show: Bool = false
export component Root() {
    toggle(key: "toggle", value <=> show) { row(key: "trigger") as export part trigger }
    row(key: "host")
    if show { for row in rows key row { text(f"{row}") } }
}"#,
        &["host_value", "rows"],
        &["host_value"],
    );
    let surface = mount.root();
    let trigger = find_by_key(&tree, &store, &mount, surface, "trigger").unwrap();
    let toggle = find_by_key(&tree, &store, &mount, surface, "toggle").unwrap();
    let control = controls.control(toggle).unwrap();
    let show = mount.write_binding(toggle, "value").unwrap().path;
    let source = tree
        .occupant_id(find_by_key(&tree, &store, &mount, surface, "host").unwrap())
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
    let error = publish(&mut tree, &mut store, &mut controls, &mut mount).unwrap_err();
    assert!(
        error.message.contains("Nodes limit of 8 exceeded"),
        "{error}"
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
    assert!(store.set(rows, overflowing_rows()));
    let original = r#"@fret(1)
extern readonly rows: List<Int>
export component Root() {
    toggle &toggle(key: "toggle") { row(key: "trigger") as export part trigger }
    text &sample(f"{&toggle.value ?? false}", key: "sample")
}"#;
    let mut mount = mount_with_node_budget(
        &mut tree,
        &mut store,
        &mut controls,
        original,
        &["rows"],
        &[],
    );
    let surface = mount.root();
    let toggle = find_by_key(&tree, &store, &mount, surface, "toggle").unwrap();
    let trigger = find_by_key(&tree, &store, &mount, surface, "trigger").unwrap();
    let sample = find_by_key(&tree, &store, &mount, surface, "sample").unwrap();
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
    assert_eq!(
        tree.text_content(sample).map(|text| text.as_str()),
        Some("false")
    );
    let revision = store.value_revision();
    let replacement = original.replacen(
        r#"text &sample(f"{&toggle.value ?? false}","#,
        r#"if (&toggle.value ?? false) {
        for row in rows key row { frame(key: row) }
    }
    text &sample(f"{&toggle.value ?? false}","#,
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
    assert!(
        error.message.contains("Nodes limit of 8 exceeded"),
        "{error}"
    );
    assert!(std::sync::Arc::ptr_eq(mount.module(), &old_module));
    assert_eq!(store.value_revision(), revision);
    assert_eq!(
        tree.text_content(sample).map(|text| text.as_str()),
        Some("false")
    );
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
    assert_eq!(
        tree.text_content(sample).map(|text| text.as_str()),
        Some("true")
    );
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
export component Feature() {
    state enabled: Bool = true
    toggle &flag(value <=> enabled) { row(key: "trigger") as export part trigger }
    if &flag.value { text("Ready", key: "ready") }
}
export component Root() {
    if show { Feature }
}"#,
            )
            .unwrap(),
            "Root",
            Default::default(),
        )
        .unwrap();
    assert!(find_by_key(&tree, &store, &mount, mount.root(), "ready").is_none());
    assert!(store.set_typed(show, true));
    controls.flush(&mut tree, &mut store, &mut mount).unwrap();
    assert!(find_by_key(&tree, &store, &mount, mount.root(), "ready").is_some());
    assert!(find_by_key(&tree, &store, &mount, mount.root(), "trigger").is_some());
}

#[test]
fn reload_subscribes_to_an_already_edited_local_controller() {
    let source = r#"@fret(1)
export component Root() {
    toggle &flag(key: "flag", default_value: false) {
        row(key: "trigger") as export part trigger
    }
}
"#;
    let (mut controls, mut tree, mut store, mut mount) =
        crate::common::mount(source, "Root", DataStore::new());
    let toggle = mount.named_node("flag").unwrap();
    let control = controls.control(toggle).unwrap();
    let trigger = tree.find_by_key(mount.root(), "trigger").unwrap();
    let occupant = tree.occupant_id(toggle).unwrap();
    assert!(
        controls
            .handle(
                &mut tree,
                &mut store,
                mount.root(),
                ControlInput {
                    target: trigger,
                    seat: SeatId::PRIMARY,
                    source: ChangeSource::Programmatic,
                    event: ControlEvent::Activate,
                }
            )
            .is_some()
    );
    controls.flush(&mut tree, &mut store, &mut mount).unwrap();
    assert_eq!(
        controls.state(control).unwrap().accepted_value(),
        &UiValue::Bool(true)
    );
    assert!(!mount.has_controller_output(toggle, "value"));
    let next = source.replace(
        "\n}\n",
        "\n    if &flag.value { text(\"Active\", key: \"active\") }\n}\n",
    );
    controls
        .reload(
            &mut tree,
            &mut store,
            &mut mount,
            parse_blueprint(&next).unwrap(),
        )
        .unwrap();
    assert_eq!(tree.occupant_id(toggle), Some(occupant));
    assert_eq!(controls.control(toggle), Some(control));
    assert!(tree.find_by_key(mount.root(), "active").is_some());
    assert_eq!(
        controls.state(control).unwrap().accepted_value(),
        &UiValue::Bool(true)
    );
}

#[test]
fn independent_mount_registrations_keep_projected_writes_on_the_host() {
    let source = r#"@fret(1)
struct Row {
    id: RowKey
    enabled: Bool
}
extern initial_rows: List<Row>
state rows: List<Row> = initial_rows
export component Root() {
    row &rows_source(value <=> rows)
    for row, index in rows key row.id {
        toggle(key: "toggle", value <=> rows[index].enabled) { row(key: "trigger") as export part trigger }
    }
}"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut controls = BaseRuntime::default();
    let initial = store.path("initial_rows");
    let rows = UiValue::List(
        [UiValue::List(
            [UiValue::U64(2), UiValue::Bool(false)].into(),
        )]
        .into(),
    );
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
        let toggle = find_by_key(&tree, &store, &mount, root, "toggle").unwrap();
        let trigger = find_by_key(&tree, &store, &mount, root, "trigger").unwrap();
        let path = mount
            .write_binding(mount.named_node("rows_source").unwrap(), "value")
            .unwrap()
            .path;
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
export component Root() {
    state flag: Bool = false
    state unrelated: Bool = false
    toggle(key: "ok", value: flag) {
        on change(next) => set flag = next
        row(key: "accept") as export part trigger
    }
    toggle(key: "bad", value: false) {
        on change(next) => set unrelated = next
        row(key: "reject") as export part trigger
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
        let node = find_by_key(&tree, &store, &mount, root, control).unwrap();
        let target = find_by_key(&tree, &store, &mount, root, trigger).unwrap();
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
export component Root() {
    button(key: "observe") { on click => emit observe(flag) }
    toggle(key: "toggle", value <=> flag) { row(key: "change") as export part trigger }
}"#,
            )
            .unwrap(),
            "Root",
            Default::default(),
        )
        .unwrap();
    let root = mount.root();
    let observer = find_by_key(&tree, &store, &mount, root, "observe").unwrap();
    let change = find_by_key(&tree, &store, &mount, root, "change").unwrap();
    let toggle = find_by_key(&tree, &store, &mount, root, "toggle").unwrap();
    let flag = mount.write_binding(toggle, "value").unwrap().path;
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
    assert!(store.set(rows, overflowing_rows()));
    let first = |text| parse_blueprint(text).unwrap();
    let mut first_mount = controls
        .mount(
            &mut tree,
            &mut store,
            first("@fret(1)\nexport component Root() {\n    text(\"original\")\n}"),
            "Root",
            Default::default(),
        )
        .unwrap();
    let mut peer = mount_with_node_budget(
        &mut tree,
        &mut store,
        &mut controls,
        r#"@fret(1)
extern readonly rows: List<Int>
state show: Bool = false
export component Root() {
    toggle(key: "toggle", value <=> show) { row(key: "change") as export part trigger }
    if show { for row in rows key row { text(f"{row}") } }
}"#,
        &["rows"],
        &[],
    );
    let peer_root = peer.root();
    let change = find_by_key(&tree, &store, &peer, peer_root, "change").unwrap();
    let toggle = find_by_key(&tree, &store, &peer, peer_root, "toggle").unwrap();
    let show = peer.write_binding(toggle, "value").unwrap().path;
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
    let replacement = "@fret(1)\nexport component Root() {\n    text(\"replacement\")\n}";
    let before = store.value_revision();
    assert!(
        controls
            .reload(&mut tree, &mut store, &mut first_mount, first(replacement))
            .is_err()
    );
    assert_eq!(store.value_revision(), before);
    assert_eq!(store.get(show), Some(&UiValue::Bool(false)));
    assert_eq!(
        tree.text_content(tree.children(first_mount.root())[0])
            .map(|text| text.as_str()),
        Some("original")
    );
    let error = controls
        .flush(&mut tree, &mut store, &mut peer)
        .unwrap_err();
    assert!(
        error.message.contains("Nodes limit of 8 exceeded"),
        "{error}"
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
            store: &DataStore,
            mount: &MountedBlueprint,
            _: &MountDelta,
        ) {
            self.commits += 1;
            self.slot = find_by_key(tree, store, mount, mount.root(), "slot");
        }
    }
    let blueprint = |key: &str| {
        parse_blueprint(&format!(
            r#"@fret(1)
export component Root() {{
    toggle(key: "owner") {{ row(key: "slot", item_key: "{key}") as export part trigger }}
}}"#
        ))
        .unwrap()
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
    let slot = find_by_key(&tree, &store, &mount, mount.root(), "slot").unwrap();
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

    let bound = parse_blueprint(
        r#"@fret(1)
extern readonly slot_key: String
export component Root() {
    toggle(key: "owner") { row(key: "slot", item_key: slot_key) as export part trigger }
}
"#,
    )
    .unwrap();
    let path = store.path("slot_key");
    assert!(store.set(path, "2".into()));
    let mut peer = controls
        .mount(&mut tree, &mut store, bound, "Root", Default::default())
        .unwrap();
    let peer_slot = tree.find_by_key(peer.root(), "slot").unwrap();
    let live_module = std::sync::Arc::clone(mount.module());
    let live_revision = store.value_revision();
    store.enable_ingress().submit(path, "bad".into());
    let error = controls
        .reload_with_mount_admission(
            &mut tree,
            &mut store,
            &mut mount,
            blueprint("3"),
            [&mut peer],
            &mut kit,
        )
        .unwrap_err();
    assert!(error.message.contains("unique numeric slot key"), "{error}");
    assert_eq!(kit.commits, 1);
    assert!(std::sync::Arc::ptr_eq(mount.module(), &live_module));
    assert_eq!(store.value_revision(), live_revision);
    assert_eq!(store.get(path), Some(&UiValue::from("2")));
    assert_eq!(
        peer.active_prop(&store, peer_slot, "item-key"),
        Some("2".into())
    );
    assert!(store.has_pending_ingress());
}

#[test]
fn late_resident_write_rechecks_an_earlier_mount_before_publication() {
    use fret_data::{PathId, patch::MountPublication};

    struct Resident {
        earlier: NodeId,
        path: PathId,
        observations: Vec<UiValue>,
    }

    impl MountPublication for Resident {
        fn has_resident_mounts(&self, _: &MountedBlueprint, _: bool) -> bool {
            true
        }

        fn prepare_resident_mounts(
            &mut self,
            tree: &mut UiTree,
            store: &mut DataStore,
            mount: &MountedBlueprint,
            candidate: &ResidentMountCandidate<'_>,
        ) -> Result<smallvec::SmallVec<[NodeId; 4]>, fret_data::BlueprintError> {
            if mount.root() != self.earlier {
                let _ = store.set(self.path, "invalid".into());
                return Ok(Default::default());
            }
            let control = candidate.controllers(tree, "toggle").next().unwrap();
            let trigger = control
                .owned_parts(tree, mount)
                .find(|part| part.is_part("trigger"))
                .unwrap();
            let key = trigger.property(store, "item-key").unwrap();
            self.observations.push(key.clone());
            if key
                .as_str()
                .and_then(|key| key.parse::<u64>().ok())
                .is_none()
            {
                return Err(fret_data::BlueprintError::new(
                    trigger.span(),
                    "resident requires a numeric slot key",
                ));
            }
            Ok(Default::default())
        }
    }

    let source = r#"@fret(1)
extern readonly slot_key: String
export component Root() {
    toggle(key: "owner") { row(key: "slot", item_key: slot_key) as export part trigger }
    host_slot(key: "child")
}
"#;
    let mut store = DataStore::new();
    let path = store.path("slot_key");
    assert!(store.set(path, "1".into()));
    let (mut base, mut tree, mut store, mut earlier) = crate::common::mount(source, "Root", store);
    let mut later = base
        .mount(
            &mut tree,
            &mut store,
            parse_blueprint("@fret(1)\nexport component Root() { row }").unwrap(),
            "Root",
            Default::default(),
        )
        .unwrap();
    tree.append_child(earlier.host_slot("child").unwrap(), later.root())
        .unwrap();
    let revision = store.value_revision();
    let original = std::sync::Arc::clone(earlier.module());
    let mut resident = Resident {
        earlier: earlier.root(),
        path,
        observations: Vec::new(),
    };
    let error = store
        .reload_mount_group_with(
            &mut tree,
            &mut earlier,
            parse_blueprint(source).unwrap(),
            [&mut later],
            &mut resident,
        )
        .unwrap_err();
    assert!(
        error
            .message
            .contains("resident requires a numeric slot key"),
        "{error}"
    );
    assert_eq!(
        resident.observations,
        [UiValue::from("1"), UiValue::from("invalid")]
    );
    assert_eq!(store.value_revision(), revision);
    assert_eq!(store.get(path), Some(&UiValue::from("1")));
    assert!(std::sync::Arc::ptr_eq(earlier.module(), &original));
}

#[test]
fn closing_layer_freezes_a_child_mount_before_its_first_exit_sample() {
    let parent_source = r#"@fret(1)
extern open: Bool
keyframes exit { from { opacity: 1.0 } to { opacity: 0.0 } }
skin Closing { @animation(frames: exit, track: "exit", duration: 100ms, curve: .linear, phase: .exit) }
export component Root() {
    popover(key: "popup", open: open) {
        row(w: 60px, h: 30px) as export part trigger
        row &content(w: 120px, h: 40px, skin: Closing) as export part content {
            host_slot(key: "nested")
        }
    }
}
"#;
    let mut store = DataStore::new();
    let open = store.path("open");
    let title = store.path("title");
    assert!(store.set(open, true.into()));
    assert!(store.set(title, "Open".into()));
    let (mut base, mut tree, mut store, mut parent) =
        crate::common::mount(parent_source, "Root", store);
    let child_source =
        "@fret(1)\nextern readonly title: String\nexport component Root() { text &title(title) }";
    let mut child = base
        .mount(
            &mut tree,
            &mut store,
            parse_blueprint(child_source).unwrap(),
            "Root",
            Default::default(),
        )
        .unwrap();
    let content = parent.named_node("content").unwrap();
    let label = child.named_node("title").unwrap();
    tree.append_child(parent.host_slot("nested").unwrap(), child.root())
        .unwrap();
    let mut text = TextLayoutCache::new();
    let mut paint = PaintCache::default();
    let mut draws = DrawList::default();
    let root = parent.root();
    let frame_input =
        || SurfaceFrameInput::new(root, ViewportMetrics::new([240.0, 160.0]), 1.0, 0.0);
    let flush = |base: &mut BaseRuntime,
                 tree: &mut UiTree,
                 store: &mut DataStore,
                 parent: &mut MountedBlueprint,
                 child: &mut MountedBlueprint,
                 text: &mut TextLayoutCache,
                 paint: &mut PaintCache,
                 draws: &mut DrawList| {
        UiSurfaceRuntime::new(
            SurfaceFrame {
                tree,
                store,
                text,
                paint_cache: paint,
                draw_list: draws,
            },
            base,
        )
        .step(frame_input(), [child, parent])
        .unwrap();
    };
    flush(
        &mut base,
        &mut tree,
        &mut store,
        &mut parent,
        &mut child,
        &mut text,
        &mut paint,
        &mut draws,
    );
    assert!(tree.layer_open_generation(content).is_some());
    assert_eq!(tree.text_content(label).unwrap().as_str(), "Open");
    let ingress = store.enable_ingress();
    ingress.submit(open, false.into());
    ingress.submit(title, "Must wait".into());
    flush(
        &mut base,
        &mut tree,
        &mut store,
        &mut parent,
        &mut child,
        &mut text,
        &mut paint,
        &mut draws,
    );
    assert!(tree.is_exiting_snapshot(content));
    assert_eq!(tree.text_content(label).unwrap().as_str(), "Open");
    ingress.submit(open, true.into());
    flush(
        &mut base,
        &mut tree,
        &mut store,
        &mut parent,
        &mut child,
        &mut text,
        &mut paint,
        &mut draws,
    );
    assert!(!tree.is_exiting_snapshot(content));
    assert_eq!(tree.text_content(label).unwrap().as_str(), "Must wait");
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
component ToggleRequest() wraps headless::Toggle {
    event change(Bool)
    toggle(key: "toggle", value: false) {
        row(key: "trigger") as export part trigger
    }
}
export component Root() {
    ToggleRequest { on change(next) => emit changed(next) }
}"#,
            )
            .unwrap(),
            "Root",
            Default::default(),
        )
        .unwrap();
    let surface = mount.root();
    let root = find_by_key(&tree, &store, &mount, surface, "toggle").unwrap();
    let target = find_by_key(&tree, &store, &mount, surface, "trigger").unwrap();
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
