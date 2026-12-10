use std::collections::BTreeMap;

use fret_core::{
    ActiveInputDevice, ChangeSource, CommitPolicy, EditMode, EditPhase, EventKind, InputEvent,
    NodeId, NodeKind, SeatId, UiAction, UiTree, ValueEdit,
};
use fret_data::expr::VectorChannel;
use fret_data::patch::{
    MountOptions, MountedBlueprint, VirtualRowPool, mount_blueprint, patch_blueprint,
};
use fret_data::{
    ActionPermission, BlueprintDraft, DataStore, MountId, SandboxLimit, SandboxPolicy, UiValue,
    ValidationKind, parse_blueprint,
};

fn compiled(source: &str) -> std::sync::Arc<fret_data::patch::CompiledModule> {
    parse_blueprint(source).unwrap().compile(&[]).unwrap()
}

fn find(tree: &UiTree, root: NodeId, key: &str) -> NodeId {
    let mut work = vec![root];
    while let Some(node) = work.pop() {
        if tree.key(node) == Some(key) {
            return node;
        }
        work.extend(tree.children(node));
    }
    panic!("missing {key}");
}

fn record(fields: &[(&str, UiValue)]) -> UiValue {
    UiValue::from(BTreeMap::from_iter(
        fields
            .iter()
            .map(|(name, value)| ((*name).into(), value.clone())),
    ))
}

fn row(key: i64) -> UiValue {
    record(&[
        ("id", key.into()),
        ("children", vec![record(&[("id", 7_i64.into())])].into()),
    ])
}

#[test]
fn hierarchical_instances_migrate_by_typed_ancestry_and_retire_on_destroy() {
    let source = r#"
        @fret(1)

        template Child {
            state draft: String = "new"
            text &draft {
                key: "draft"
                value: draft
            }
        }
        template Parent {
            param items: List<Value> = fallback
            box &parent {
                for child in (items) key (child.id) {
                    Child &child()
                }
            }
        }
        template Main {
            for row in (rows) key (row.id) {
                Parent &parent(items: row.children)
            }
        }
    "#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let rows = store.path("rows");
    assert!(store.set(rows, vec![row(1), row(2)].into()));
    let mut mount = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(source).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let current = |tree: &UiTree, mount: &MountedBlueprint| {
        tree.children(mount.root())
            .iter()
            .map(|&parent| mount.instance(find(tree, parent, "draft")).unwrap())
            .collect::<Vec<_>>()
    };
    let original = current(&tree, &mount);
    assert_ne!(original[0], original[1]);
    let retired_path = mount.local_path(original[0], "draft").unwrap();
    assert!(mount.set_local(&mut store, original[0], "draft", "first".into()));
    assert!(mount.set_local(&mut store, original[1], "draft", "second".into()));
    assert!(store.set(rows, vec![row(2), row(1)].into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(current(&tree, &mount), [original[1], original[0]]);
    let moved = format!("// Insert lines before every declaration.\n\n{source}");
    patch_blueprint(
        &mut tree,
        &mut store,
        &mut mount,
        parse_blueprint(&moved).unwrap(),
    )
    .unwrap();
    assert_eq!(current(&tree, &mount), [original[1], original[0]]);
    let bad = moved.replace("text &draft", "if (1) { box }\n            text &draft");
    assert!(
        patch_blueprint(
            &mut tree,
            &mut store,
            &mut mount,
            parse_blueprint(&bad).unwrap()
        )
        .is_err()
    );
    assert_eq!(
        mount.get_local(&store, original[0], "draft"),
        Some(&"first".into())
    );
    assert_eq!(
        mount.get_local(&store, original[1], "draft"),
        Some(&"second".into())
    );
    assert!(store.set(rows, vec![row(2)].into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(mount.local_path(original[0], "draft"), None);
    assert_eq!(store.get(retired_path), None);
    assert!(!mount.set_local(&mut store, original[0], "draft", "zombie".into()));
    assert!(store.set(rows, vec![row(2), row(1)].into()));
    mount.flush(&mut tree, &mut store).unwrap();
    let revived = current(&tree, &mount);
    assert_eq!(revived[0], original[1]);
    assert_ne!(revived[1], original[0]);
    assert_eq!(
        mount.get_local(&store, revived[1], "draft"),
        Some(&"new".into())
    );
    let revised = moved.replace("draft: String = \"new\"", "draft: Int = 3");
    let previous = mount.local_path(revived[0], "draft").unwrap();
    patch_blueprint(
        &mut tree,
        &mut store,
        &mut mount,
        parse_blueprint(&revised).unwrap(),
    )
    .unwrap();
    assert_eq!(current(&tree, &mount), revived);
    assert_eq!(
        mount.get_local(&store, revived[0], "draft"),
        Some(&3_i64.into())
    );
    assert_eq!(store.get(previous), None);
}

#[test]
fn a_slot_reused_for_a_different_row_does_not_resurrect_instance_state() {
    let source = r#"
        @fret(1)

        template Shell {
            box {
                slot body @key("body")
            }
        }
        template Draft {
            state draft: Int = 1
            text &draft {
                key: "draft"
                value: draft
            }
        }
        template Main {
            Shell &shell() {
                slot body {
                    for row in (rows) key (row.id) {
                        Draft &editor()
                    }
                }
            }
        }
    "#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let rows = store.path("rows");
    assert!(store.set(rows, vec![row(1)].into()));
    let mut mount = compiled(source)
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    let current = |tree: &UiTree, mount: &MountedBlueprint| {
        mount.instance(find(tree, mount.root(), "draft")).unwrap()
    };
    let first = current(&tree, &mount);
    assert!(mount.set_local(&mut store, first, "draft", 9_i64.into()));
    for row_key in [2, 1] {
        assert!(store.set(rows, vec![row(row_key)].into()));
        mount.flush(&mut tree, &mut store).unwrap();
        assert_eq!(mount.get_local(&store, first, "draft"), None);
        let editor = current(&tree, &mount);
        assert_ne!(editor, first);
        assert_eq!(
            mount.get_local(&store, editor, "draft"),
            Some(&1_i64.into())
        );
        assert!(mount.set_local(&mut store, editor, "draft", 11_i64.into()));
    }
}

const EVENTS: &str = r#"
    @fret(1)

    extern host_left: Int = "host.left"
    extern host_right: Int = "host.right"
    extern host_action: String? = "host.action"
    template Form {
        param inout! left: Int
        param inout! right: Int
        param save: String? = null
        state clicks: Int = 0
        button &save {
            key: "save"
            value: "Save"
            on click => {
                set clicks = clicks + 1
                emit write_intent(left, clicks)
                emit write_intent(right, clicks + 10)
                emit (save)(clicks)
            }
        }
    }
    template Main {
        Form &form(left <=> host_left, right <=> host_right, save: host_action)
    }
"#;

#[test]
fn blocks_stage_local_values_and_supply_one_undo_transaction_for_each_click() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let [left, right, action] =
        ["host.left", "host.right", "host.action"].map(|name| store.path(name));
    assert!(store.set(left, 0_i64.into()));
    assert!(store.set(right, 0_i64.into()));
    assert!(store.set(action, "save".into()));
    let module = compiled(EVENTS);
    let manifest = module.manifest("Main").unwrap();
    assert!(
        manifest
            .write_paths
            .iter()
            .any(|entry| entry.name == "host.left")
    );
    assert!(
        manifest
            .write_paths
            .iter()
            .any(|entry| entry.name == "host.right")
    );
    assert!(
        manifest
            .read_paths
            .iter()
            .any(|entry| entry.name == "clicks" && entry.instance_local)
    );
    let mount = module
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    let save = find(&tree, mount.root(), "save");
    let seat = SeatId(4);
    assert!(tree.set_focus_for_seat(mount.root(), seat, save));
    for count in [1, 2] {
        for _ in 0..count {
            let _ = tree.dispatch(
                mount.root(),
                InputEvent::Confirm {
                    seat,
                    device: ActiveInputDevice::Gamepad,
                },
                Default::default(),
            );
        }
        let actions = store
            .publish_frame(&mut tree, [])
            .unwrap()
            .into_actions()
            .collect::<Vec<_>>();
        assert_eq!(actions.len(), count * 3);
        let mut undo = Vec::<(fret_core::TransactionId, Vec<(fret_data::PathId, UiValue)>)>::new();
        let (blocks, remainder) = actions.as_chunks::<3>();
        assert!(remainder.is_empty());
        for (i, block) in blocks.iter().enumerate() {
            let expected = if count == 1 { 1 } else { 2 + i as i64 };
            let [
                UiAction::SetPath {
                    path: a,
                    tx: first,
                    surface,
                    seat: origin,
                    mode: EditMode::Absolute(UiValue::I64(x)),
                    ..
                },
                UiAction::SetPath {
                    path: b,
                    tx: second,
                    mode: EditMode::Absolute(UiValue::I64(y)),
                    ..
                },
                UiAction::Trigger {
                    tx,
                    payload: Some(UiValue::I64(arg)),
                    ..
                },
            ] = block
            else {
                panic!("{block:?}");
            };
            assert_eq!(
                (*a, *b, *surface, *origin, *x, *y, *arg),
                (
                    left,
                    right,
                    tree.surface_origin(mount.root()),
                    seat,
                    expected,
                    expected + 10,
                    expected
                )
            );
            assert_eq!(first, second);
            assert_eq!(first, tx);
            for (path, next, tx) in [(*a, *x, first), (*b, *y, second)] {
                if undo.last().is_none_or(|(active, _)| active != tx) {
                    undo.push((*tx, Vec::new()));
                }
                let before = store.get(path).unwrap().clone();
                undo.last_mut().unwrap().1.push((path, before));
                assert!(store.set(path, next.into()));
            }
        }
        assert_eq!(undo.len(), count);
        for (_, edits) in undo.into_iter().rev() {
            for (path, before) in edits.into_iter().rev() {
                assert!(store.set(path, before));
            }
        }
    }
    assert_eq!(store.get(left), Some(&0_i64.into()));
    assert_eq!(store.get(right), Some(&0_i64.into()));
}

#[test]
fn trailing_denial_and_confirmation_leave_the_entire_block_unpublished() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let namespace = MountId("mod.editor".into());
    let mut policy = SandboxPolicy::for_mount(namespace.clone());
    for field in ["host.left", "host.right"] {
        policy.allow_read(field);
        policy.allow_write(field);
    }
    policy.allow_read("host.action");
    policy.allow_action(
        "mod.editor.save",
        ActionPermission {
            confirmation: Some("Save?".into()),
        },
    );
    let action = store.path("host.action");
    assert!(store.set(action, "blocked".into()));
    let draft = BlueprintDraft::new(parse_blueprint(EVENTS).unwrap());
    let mut mount = draft
        .mount(
            &mut tree,
            &mut store,
            "Main",
            Some(namespace.clone()),
            &policy,
        )
        .unwrap();
    let button = find(&tree, mount.root(), "save");
    let local = mount
        .local_path(mount.instance(button).unwrap(), "clicks")
        .unwrap();
    let revision = store.revision(local);
    assert!(tree.trigger(button, &EventKind::Click, ChangeSource::Mouse));
    let blocked = store.publish_frame(&mut tree, [&mut mount]).unwrap();
    assert!(blocked.actions.is_empty() && blocked.confirmations.is_empty());
    assert!(tree.pending_actions().is_empty());
    assert_eq!(store.revision(local), revision);
    assert!(store.set(action, "save".into()));
    for (approved, expected_actions) in [(false, 0), (true, 3)] {
        assert!(tree.trigger(button, &EventKind::Click, ChangeSource::Mouse));
        let batch = store.publish_frame(&mut tree, [&mut mount]).unwrap();
        assert!(batch.actions.is_empty());
        let [request] = batch.confirmations.try_into().unwrap();
        assert_eq!(request.actions()[0].1, "Save?");
        assert_eq!(store.revision(local), revision);
        assert!(store.resolve_confirmation(&tree, request, approved));
        let batch = store.publish_frame(&mut tree, [&mut mount]).unwrap();
        assert_eq!(batch.actions.len(), expected_actions);
        assert!(batch.confirmations.is_empty());
    }
    assert_eq!(store.get(local), Some(&1_i64.into()));

    policy.limits.max_event_ops = 3;
    let errors = draft
        .mount(
            &mut UiTree::new(),
            &mut DataStore::new(),
            "Main",
            Some(namespace),
            &policy,
        )
        .unwrap_err();
    assert_eq!(
        errors[0].kind,
        ValidationKind::Limit(SandboxLimit::EventOps)
    );
}

#[test]
fn sandboxed_pool_handlers_write_their_own_slot_and_use_the_module_action_grant() {
    let blueprint = BlueprintDraft::new(
        parse_blueprint(
            r#"@fret(1)
            action increment(Int)
            template Main { box { key: "rows" } }
            template Row {
                state clicks: Int = 0
                button {
                    on click => {
                        set clicks = clicks + 1
                        emit increment(clicks)
                    }
                }
            }"#,
        )
        .unwrap(),
    );
    let namespace = MountId("mod.counter".into());
    let mut policy = SandboxPolicy::for_mount(namespace.clone());
    policy.allow_action("mod.counter.increment", ActionPermission::default());
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = blueprint
        .mount(&mut tree, &mut store, "Main", Some(namespace), &policy)
        .unwrap();
    let rows = find(&tree, mount.root(), "rows");
    let mut pool = VirtualRowPool::new(mount.module().clone(), "Row", 2, ["clicks"]);
    pool.reconcile(
        &mut tree,
        &mut store,
        rows,
        [(1, &[10.into()][..]), (2, &[20.into()][..])],
    )
    .unwrap();

    let button = tree.children(pool.row_mount(&1).unwrap().root())[0];
    assert!(tree.trigger(button, &EventKind::Click, ChangeSource::Mouse));
    let actions = store
        .publish_frame(&mut tree, [])
        .unwrap()
        .into_actions()
        .collect::<Vec<_>>();
    assert!(matches!(
        actions.as_slice(),
        [UiAction::Trigger { action, payload: Some(UiValue::I64(11)), .. }]
            if store.action_interner().resolve(*action) == Some("mod.counter.increment")
    ));
    assert_eq!(
        store.get(pool.row_path(&1, "clicks").unwrap()),
        Some(&11.into())
    );
    assert_eq!(
        store.get(pool.row_path(&2, "clicks").unwrap()),
        Some(&20.into())
    );
}

#[test]
fn frame_publication_releases_a_confirmable_handler_only_after_approval() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let namespace = MountId("mod.editor".into());
    let mut policy = SandboxPolicy::for_mount(namespace.clone());
    for field in ["host.left", "host.right"] {
        policy.allow_read(field);
        policy.allow_write(field);
    }
    policy.allow_read("host.action");
    policy.allow_action(
        "mod.editor.save",
        ActionPermission {
            confirmation: Some("Save?".into()),
        },
    );
    let action = store.path("host.action");
    assert!(store.set(action, "save".into()));
    let draft = BlueprintDraft::new(parse_blueprint(EVENTS).unwrap());
    let mut mount = draft
        .mount(&mut tree, &mut store, "Main", Some(namespace), &policy)
        .unwrap();
    let button = find(&tree, mount.root(), "save");
    let clicks = mount
        .local_path(mount.instance(button).unwrap(), "clicks")
        .unwrap();

    for allow in [false, true] {
        assert!(tree.trigger(button, &EventKind::Click, ChangeSource::Mouse));
        let mut batch = store.publish_frame(&mut tree, [&mut mount]).unwrap();
        assert!(batch.actions.is_empty());
        assert_eq!(store.get(clicks), Some(&0_i64.into()));
        let request = batch.confirmations.pop().unwrap();
        assert!(batch.confirmations.is_empty());
        assert_eq!(request.event().source, button);
        assert_eq!(request.actions()[0].1, "Save?");
        assert!(store.resolve_confirmation(&tree, request, allow));
        let settled = store.publish_frame(&mut tree, [&mut mount]).unwrap();
        assert!(settled.confirmations.is_empty());
        assert_eq!(settled.actions.len(), if allow { 3 } else { 0 });
        assert_eq!(store.get(clicks), Some(&i64::from(allow).into()));
    }
}

#[test]
fn projected_writes_validate_the_staged_row_before_publishing() {
    let source = r#"
        @fret(1)

        action save(Value) = "save"
        state count: Int = 0
        state rows: List<Value> = seed
        template Main {
            for row in (rows) key (row.id) {
                button &save {
                    key: "save"
                    value: "Save"
                    on click => {
                        set count = count + 1
                        set row.details = replacement
                        emit save(row.details.name)
                        set row.details.name = "after"
                        set row.details.name = "after"
                        emit save(row.details.name)
                    }
                }
            }
        }
    "#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let seed = store.path("seed");
    let replacement = store.path("replacement");
    let details = |name: &str| record(&[("name", name.into())]);
    let rows = |name: &str| {
        UiValue::from(vec![record(&[
            ("id", 1_i64.into()),
            ("details", details(name)),
        ])])
    };
    assert!(store.set(seed, rows("original")));
    let mut mount = compiled(source)
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    let save = find(&tree, mount.root(), "save");
    let count = store
        .find_path(&mount.namespace().qualify("count"))
        .unwrap();
    let local_rows = store.find_path(&mount.namespace().qualify("rows")).unwrap();
    let revision = store.value_revision();

    assert!(tree.trigger(save, &EventKind::Click, ChangeSource::Mouse));
    assert!(
        store
            .publish_frame(&mut tree, [&mut mount])
            .unwrap()
            .actions
            .is_empty()
    );
    assert_eq!(store.value_revision(), revision);
    assert_eq!(store.get(count), Some(&0_i64.into()));
    assert_eq!(store.get(local_rows), Some(&rows("original")));

    assert!(store.set(replacement, details("middle")));
    let previous = store.revision(local_rows).unwrap();
    assert!(tree.trigger(save, &EventKind::Click, ChangeSource::Mouse));
    let actions = store
        .publish_frame(&mut tree, [&mut mount])
        .unwrap()
        .into_actions()
        .collect::<Vec<_>>();
    let [
        UiAction::Trigger {
            payload: Some(first),
            ..
        },
        UiAction::Trigger {
            payload: Some(second),
            ..
        },
    ] = actions.as_slice()
    else {
        panic!("expected both staged reads, got {actions:?}");
    };
    assert_eq!(
        (first.as_str(), second.as_str()),
        (Some("middle"), Some("after"))
    );
    assert_eq!(store.get(count), Some(&1_i64.into()));
    assert_eq!(store.get(local_rows), Some(&rows("after")));
    assert_eq!(store.revision(local_rows), Some(previous + 1));
}

#[test]
fn authored_events_read_queued_controls_and_recompute_staged_dependencies_in_order() {
    let source = r#"
        @fret(1)

        action after(Int)
        action before(Int)
        state base: Int = 1
        computed twice: Int = base * 2
        computed derived: Int = twice + 1
        template Main {
            button &add {
                key: "add"
                on click => {
                    emit before(derived)
                    set base = base + 1
                    emit after(derived)
                }
            }
        }
    "#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = compiled(source)
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    let add = find(&tree, mount.root(), "add");
    let base = store.find_path(&mount.namespace().qualify("base")).unwrap();
    let derived = store
        .find_path(&mount.namespace().qualify("derived"))
        .unwrap();
    let revision = store.revision(derived);
    let marker = store.action_interner_mut().intern("marker");
    for value in [10_i64, 20, 30] {
        tree.emit_path_edit(
            add,
            base,
            EditMode::Absolute(value.into()),
            EditPhase::Commit,
            ChangeSource::Keyboard,
        );
        if value != 30 {
            assert!(tree.trigger(add, &EventKind::Click, ChangeSource::Mouse));
            tree.emit_trigger(
                add,
                marker,
                Some(value.into()),
                ChangeSource::Keyboard,
                SeatId::PRIMARY,
            );
        }
    }

    let batch = store.publish_frame(&mut tree, [&mut mount]).unwrap();
    let samples: Vec<_> = batch
        .actions
        .iter()
        .map(|action| {
            let UiAction::Trigger {
                action,
                payload: Some(UiValue::I64(value)),
                ..
            } = &action.action
            else {
                panic!("{action:?}")
            };
            (store.action_interner().resolve(*action).unwrap(), *value)
        })
        .collect();
    assert_eq!(
        samples,
        [
            ("before", 21),
            ("after", 23),
            ("marker", 10),
            ("before", 41),
            ("after", 43),
            ("marker", 20)
        ]
    );
    assert_eq!(store.get(base), Some(&30_i64.into()));
    assert!(store.revision(derived) > revision);
    assert_eq!(store.get(derived), Some(&61_i64.into()));
}

#[test]
fn authored_handlers_observe_only_complete_mounted_local_groups() {
    use fret_core::{ChangeReason, CoreEditProposal, TransactionId, WriterAuthority};
    use fret_data::frame::SettlementOutcome;

    let program = compiled(
        r#"@fret(1)
        action observe(Bool)
        state old: Bool = true
        state next: Bool = false
        computed one_selected: Bool = old != next
        template Main {
            box {
                box { key: "old" }
                box { key: "next" }
                box { key: "observer"; on click => emit observe(one_selected) }
            }
        }"#,
    );
    for retire in [false, true] {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let mut mount = program
            .mount(&mut tree, &mut store, "Main", MountOptions::default())
            .unwrap();
        let root = mount.root();
        let [old, next, observer] = ["old", "next", "observer"].map(|key| find(&tree, root, key));
        let [old_path, next_path] =
            ["old", "next"].map(|name| store.find_path(&mount.namespace().qualify(name)).unwrap());
        let tx = TransactionId::allocate();
        let queue = |tree: &mut UiTree, node, path, phase, value| {
            let occupant = tree.occupant_id(node).unwrap();
            let mut proposal = CoreEditProposal::absolute(
                tx,
                phase,
                UiValue::Bool(value),
                ChangeReason::TriggerToggle,
                SeatId::PRIMARY,
                tree.surface_origin(root),
            )
            .with_occupant(occupant);
            proposal.writer = Some(WriterAuthority::MountedLocalPath(path));
            proposal.address_revision = store.revision(path);
            assert!(tree.queue_path_proposal(
                occupant,
                path,
                None,
                ChangeSource::Keyboard,
                proposal,
                phase == EditPhase::Commit
            ));
        };
        queue(&mut tree, old, old_path, EditPhase::Begin, true);
        queue(&mut tree, old, old_path, EditPhase::Commit, false);
        assert!(tree.trigger(observer, &EventKind::Click, ChangeSource::Keyboard));
        queue(&mut tree, next, next_path, EditPhase::Begin, false);
        queue(&mut tree, next, next_path, EditPhase::Commit, true);
        assert!(tree.trigger(observer, &EventKind::Click, ChangeSource::Keyboard));
        if retire {
            assert!(tree.retire_occupant(next).is_some());
        }

        let batch = store.publish_frame(&mut tree, [&mut mount]).unwrap();
        assert_eq!(batch.actions.len(), 2);
        assert!(batch.actions.iter().all(|event| matches!(
            &event.action,
            UiAction::Trigger {
                payload: Some(UiValue::Bool(true)),
                ..
            }
        )));
        assert_eq!(store.get(old_path), Some(&UiValue::Bool(retire)));
        assert_eq!(store.get(next_path), Some(&UiValue::Bool(!retire)));
        if retire {
            let [survivor] = batch.settlements.as_slice() else {
                panic!("expected one surviving receipt, got {batch:?}");
            };
            assert_eq!(survivor.occupant.node, old);
            assert_eq!(survivor.outcome, SettlementOutcome::Retired);
        } else {
            assert_eq!(batch.settlements.len(), 2);
            assert!(batch.settlements.iter().all(|receipt| {
                receipt.tx == tx && matches!(receipt.outcome, SettlementOutcome::Applied { .. })
            }));
        }
    }
}

#[test]
fn flat_keys_and_vector_channels_share_a_manifest_and_merge_only_the_edited_axis() {
    let source = r#"
        @fret(1)

        extern model_pos: Vec3 = "model.pos"
        extern model_pos_x: Int = "model.pos.x"
        template Main {
            text &flat {
                key: "flat"
                value: model_pos_x
            }
            text &channel {
                key: "channel"
                value: model_pos[0]
            }
            text_input &edit {
                key: "edit"
                value <=> model_pos.y
            }
        }
    "#;
    let module = compiled(source);
    let manifest = module.manifest("Main").unwrap();
    assert!(
        manifest
            .read_paths
            .iter()
            .any(|path| path.name == "model.pos.x" && path.channel.is_none())
    );
    assert!(
        manifest
            .read_paths
            .iter()
            .any(|path| path.name == "model.pos" && path.channel == Some(VectorChannel::X))
    );
    assert!(
        manifest
            .write_paths
            .iter()
            .any(|path| path.name == "model.pos" && path.channel == Some(VectorChannel::Y))
    );
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let [pos, flat] = ["model.pos", "model.pos.x"].map(|name| store.path(name));
    assert!(store.set(pos, UiValue::Vec3([1., 2., 3.])));
    assert!(store.set(flat, 99_i64.into()));
    let mount = module
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    assert_eq!(
        tree.kind(find(&tree, mount.root(), "flat")),
        Some(&NodeKind::Text("99".into()))
    );
    assert_eq!(
        tree.kind(find(&tree, mount.root(), "channel")),
        Some(&NodeKind::Text("1".into()))
    );
    let node = find(&tree, mount.root(), "edit");
    let mut baseline = UiValue::Null;
    let mut transaction = None;
    for (phase, value) in [
        (EditPhase::Begin, 2.),
        (EditPhase::Live, 7.),
        (EditPhase::Cancel, 2.),
    ] {
        if phase == EditPhase::Cancel {
            assert!(store.set(pos, UiValue::Vec3([42., 7., 3.])));
        }
        assert!(tree.edit_bound_value(
            node,
            "value",
            ValueEdit {
                mode: EditMode::Absolute(UiValue::F64(value)),
                phase,
                trigger: CommitPolicy::Change,
                source_kind: ChangeSource::Mouse
            }
        ));
        let actions = store
            .publish_frame(&mut tree, [])
            .unwrap()
            .into_actions()
            .collect::<Vec<_>>();
        let [
            UiAction::SetPath {
                path,
                channel: Some(channel),
                phase: actual,
                tx,
                mode,
                ..
            },
        ] = actions.as_slice()
        else {
            panic!("{actions:?}");
        };
        assert_eq!((*path, *channel, *actual), (pos, VectorChannel::Y, phase));
        assert_eq!(*tx, *transaction.get_or_insert(*tx));
        let latest = store.get(pos).unwrap();
        match phase {
            EditPhase::Begin => baseline = latest.clone(),
            EditPhase::Live => {
                let next = mode.apply_channel(*channel, &baseline, latest).unwrap();
                assert!(store.set(pos, next));
            }
            EditPhase::Cancel => {
                let next = channel
                    .merge(latest, &channel.project(&baseline).unwrap())
                    .unwrap();
                assert!(store.set(pos, next));
            }
            _ => unreachable!(),
        }
    }
    assert_eq!(store.get(pos), Some(&UiValue::Vec3([42., 2., 3.])));
}

#[test]
fn vector_write_intent_uses_the_base_permission_and_rejects_a_followup_host_read() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let source = r#"
        @fret(1)

        action save() = "save"
        extern host_position: Vec3 = "host.position"
        extern host_position_x: Int = "host.position.x"
        template Edit {
            param inout! position: Vec3
            button &edit {
                key: "edit"
                on click => {
                    emit write_intent(position[0], 7)
                    emit save()
                }
            }
        }
        template Main {
            Edit(position <=> host_position)
        }
    "#;
    let namespace = MountId("mod.editor".into());
    let mut policy = SandboxPolicy::for_mount(namespace.clone());
    policy.allow_read("host.position");
    policy.allow_read("host.position.x");
    policy.allow_write("host.position");
    policy.allow_action("mod.editor.save", ActionPermission::default());
    let path = store.path("host.position");
    assert!(store.set(path, UiValue::Vec3([1., 2., 3.])));
    let draft = BlueprintDraft::new(parse_blueprint(source).unwrap());
    let mut mount = draft
        .mount(&mut tree, &mut store, "Main", Some(namespace), &policy)
        .unwrap();
    let button = find(&tree, mount.root(), "edit");
    let writes = mount.module().manifest("Main").unwrap().write_paths;
    assert!(
        writes
            .iter()
            .any(|entry| entry.name == "host.position" && entry.channel == Some(VectorChannel::X))
    );
    assert!(!writes.iter().any(|entry| entry.name == "host.position.x"));
    assert!(tree.trigger(button, &EventKind::Click, ChangeSource::Mouse));
    let actions = store
        .publish_frame(&mut tree, [])
        .unwrap()
        .into_actions()
        .collect::<Vec<_>>();
    assert!(
        matches!(actions.as_slice(), [UiAction::SetPath { path: base, channel: Some(VectorChannel::X), phase: EditPhase::Commit,
        mode: EditMode::Absolute(UiValue::I64(7)), .. }, UiAction::Trigger { .. }] if *base == path)
    );
    let conflicting = source
        .replace("action save()", "action save(Number)")
        .replace("emit save()", "emit save(position.y)");
    let error = patch_blueprint(
        &mut tree,
        &mut store,
        &mut mount,
        parse_blueprint(&conflicting).unwrap(),
    )
    .unwrap_err();
    assert!(error.message.contains("reads a host path after writing it"));
    assert_eq!(find(&tree, mount.root(), "edit"), button);
    assert!(
        store
            .publish_frame(&mut tree, [])
            .unwrap()
            .actions
            .is_empty()
    );
    assert_eq!(store.get(path), Some(&UiValue::Vec3([1., 2., 3.])));
}

#[test]
fn trigger_payload_distinguishes_omission_explicit_null_and_null_target() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let payload = store.path("host.payload");
    let target = store.path("host.action");
    assert!(store.set(payload, "before".into()));
    assert!(store.set(payload, UiValue::Null));
    assert!(store.set(target, "save".into()));
    assert!(store.set(target, UiValue::Null));
    let source = r#"
        @fret(1)

        action save(Value?)
        action save_without_payload()
        extern host_payload: String? = "host.payload"
        extern host_action: String? = "host.action"
        template Main {
            button &absent {
                key: "absent"
                on click => emit save_without_payload()
            }
            button &literal {
                key: "literal"
                on click => emit save(null)
            }
            button &dynamic {
                key: "dynamic"
                on click => emit save(host_payload)
            }
            button &value {
                key: "value"
                on click => emit save(18446744073709551615u64)
            }
            button &no_target {
                key: "no_target"
                on click => emit (host_action)(null)
            }
            button &emit_absent {
                key: "emit_absent"
                on click => {
                    emit save_without_payload()
                }
            }
            button &emit_literal {
                key: "emit_literal"
                on click => {
                    emit save(null)
                }
            }
            button &emit_dynamic {
                key: "emit_dynamic"
                on click => {
                    emit save(host_payload)
                }
            }
            button &emit_value {
                key: "emit_value"
                on click => {
                    emit save(18446744073709551615u64)
                }
            }
            button &emit_no_target {
                key: "emit_no_target"
                on click => {
                    emit (host_action)(null)
                }
            }
        }
    "#;
    let mount = compiled(source)
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    for (id, expected) in [
        ("absent", None),
        ("literal", Some(UiValue::Null)),
        ("dynamic", Some(UiValue::Null)),
        ("value", Some(UiValue::U64(u64::MAX))),
        ("emit_absent", None),
        ("emit_literal", Some(UiValue::Null)),
        ("emit_dynamic", Some(UiValue::Null)),
        ("emit_value", Some(UiValue::U64(u64::MAX))),
    ] {
        let node = find(&tree, mount.root(), id);
        let _ = tree.trigger(node, &EventKind::Click, ChangeSource::Programmatic);
        assert!(
            matches!(store.publish_frame(&mut tree, []).unwrap().into_actions().collect::<Vec<_>>().as_slice(), [UiAction::Trigger { payload, .. }] if payload == &expected),
            "{id}"
        );
    }
    for id in ["no_target", "emit_no_target"] {
        let node = find(&tree, mount.root(), id);
        let _ = tree.trigger(node, &EventKind::Click, ChangeSource::Programmatic);
        assert!(
            store
                .publish_frame(&mut tree, [])
                .unwrap()
                .actions
                .is_empty(),
            "{id}"
        );
    }
}

#[test]
fn event_input_reads_originating_seat_while_presentation_roles_remain_scoped() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let source = r#"
        @fret(1)

        action save(Value) = "save"
        template Main {
            text &primary {
                key: "primary"
                value: $(input.device)
            }
            text &player {
                key: "player"
                value: $(input.player.device)
            }
            button &shorthand {
                key: "shorthand"
                on click => emit save($(input.device))
            }
            button &block {
                key: "block"
                on click => {
                    emit save($(input.device))
                }
            }
        }
    "#;
    let module = compiled(source);
    assert!(
        module
            .mount(&mut tree, &mut store, "Main", MountOptions::default())
            .is_err()
    );
    let mut mount = module
        .mount(
            &mut tree,
            &mut store,
            "Main",
            MountOptions {
                input_roles: vec![("player".into(), SeatId(1))],
                ..Default::default()
            },
        )
        .unwrap();
    let root = mount.root();
    let _ = tree.dispatch(
        root,
        InputEvent::Confirm {
            seat: SeatId::PRIMARY,
            device: ActiveInputDevice::Keyboard,
        },
        Default::default(),
    );
    let _ = tree.dispatch(
        root,
        InputEvent::Confirm {
            seat: SeatId(1),
            device: ActiveInputDevice::Gamepad,
        },
        Default::default(),
    );
    mount.flush(&mut tree, &mut store).unwrap();
    let primary = find(&tree, root, "primary");
    let player = find(&tree, root, "player");
    assert_eq!(tree.kind(primary), Some(&NodeKind::Text("keyboard".into())));
    assert_eq!(tree.kind(player), Some(&NodeKind::Text("gamepad".into())));
    for id in ["shorthand", "block"] {
        let node = find(&tree, root, id);
        assert!(tree.set_focus_for_seat(root, SeatId(1), node));
        let _ = tree.dispatch(
            root,
            InputEvent::Confirm {
                seat: SeatId(1),
                device: ActiveInputDevice::Gamepad,
            },
            Default::default(),
        );
        assert!(
            matches!(store.publish_frame(&mut tree, []).unwrap().into_actions().collect::<Vec<_>>().as_slice(), [UiAction::Trigger { payload: Some(value), seat: SeatId(1), .. }] if value.as_str() == Some("gamepad")),
            "{id}"
        );
    }
    mount
        .set_input_role(&tree, &mut store, "player", SeatId::PRIMARY)
        .unwrap();
    assert!(
        mount
            .flush(&mut tree, &mut store)
            .unwrap()
            .bindings_evaluated
            >= 1
    );
    assert_eq!(tree.kind(primary), Some(&NodeKind::Text("keyboard".into())));
    assert_eq!(tree.kind(player), Some(&NodeKind::Text("keyboard".into())));
    assert!(store.find_path("$input.device").is_none());
}

#[test]
fn input_surface_transfer_reuses_nodes_and_refreshes_derived_conditions() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let surface = tree.spawn(NodeKind::Box, Default::default());
    let program = compiled(
        r#"
        @fret(1)

        computed gamepad: Value = $(input.device) == "gamepad"
        template Main {
            text &device {
                key: "device"
                value: $(input.device)
            }
            if (gamepad) {
                text &gamepad {
                    value: "pad"
                }
            }
        }
    "#,
    );
    let mut mount = program
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    let root = mount.root();
    let label = find(&tree, root, "device");
    for (root, device) in [
        (root, ActiveInputDevice::Keyboard),
        (surface, ActiveInputDevice::Gamepad),
    ] {
        let _ = tree.dispatch(
            root,
            InputEvent::Confirm {
                seat: SeatId::PRIMARY,
                device,
            },
            Default::default(),
        );
    }
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.kind(label), Some(&NodeKind::Text("keyboard".into())));
    mount
        .set_presentation_surface(&mut tree, &mut store, surface)
        .unwrap();
    assert_eq!(tree.kind(label), Some(&NodeKind::Text("gamepad".into())));
    assert_eq!(tree.children(root).len(), 2);
    mount
        .set_presentation_surface(&mut tree, &mut store, root)
        .unwrap();
    assert_eq!(tree.kind(label), Some(&NodeKind::Text("keyboard".into())));
    assert_eq!(tree.children(root), &[label]);
    mount.unmount(&mut tree, &mut store);
    assert!(
        mount
            .set_presentation_seat(&tree, &mut store, SeatId::PRIMARY)
            .is_err()
    );
    assert!(
        mount
            .set_input_role(&tree, &mut store, "player", SeatId::PRIMARY)
            .is_err()
    );
    assert!(
        mount
            .set_presentation_surface(&mut tree, &mut store, surface)
            .is_err()
    );
}

#[test]
fn queued_input_events_are_invalidated_by_role_rebind_and_seat_reuse() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let program = compiled(
        r#"
        @fret(1)

        action save(Value) = "save"
        template Main {
            text &device {
                key: "device"
                value: $(input.player.device)
            }
            button &save {
                key: "save"
                on click => emit save($(input.player.device))
            }
        }
    "#,
    );
    let first = SeatId(1);
    let second = SeatId(2);
    let mut mount = program
        .mount(
            &mut tree,
            &mut store,
            "Main",
            MountOptions {
                input_roles: vec![("player".into(), first)],
                ..Default::default()
            },
        )
        .unwrap();
    let root = mount.root();
    let button = find(&tree, root, "save");
    let device = find(&tree, root, "device");
    let observe = |tree: &mut UiTree, seat| {
        let _ = tree.dispatch(
            root,
            InputEvent::Confirm {
                seat,
                device: ActiveInputDevice::Gamepad,
            },
            Default::default(),
        );
    };
    observe(&mut tree, first);
    observe(&mut tree, second);
    mount.flush(&mut tree, &mut store).unwrap();
    assert!(tree.trigger(button, &EventKind::Click, ChangeSource::Programmatic));
    mount
        .set_input_role(&tree, &mut store, "player", second)
        .unwrap();
    assert!(
        store
            .publish_frame(&mut tree, [&mut mount])
            .unwrap()
            .actions
            .is_empty()
    );
    assert_eq!(tree.kind(device), Some(&NodeKind::Text("gamepad".into())));
    assert!(tree.trigger(button, &EventKind::Click, ChangeSource::Programmatic));
    tree.disconnect_gamepad_seat(second);
    observe(&mut tree, second);
    assert!(
        store
            .publish_frame(&mut tree, [&mut mount])
            .unwrap()
            .actions
            .is_empty()
    );
    assert_eq!(tree.kind(device), Some(&NodeKind::Text("gamepad".into())));
    assert!(tree.trigger(button, &EventKind::Click, ChangeSource::Programmatic));
    assert!(
        matches!(store.publish_frame(&mut tree, []).unwrap().into_actions().collect::<Vec<_>>().as_slice(), [UiAction::Trigger { payload: Some(value), .. }] if value.as_str() == Some("gamepad"))
    );
}

#[test]
fn stale_controlled_commit_publishes_a_retired_receipt_for_its_occupant() {
    use fret_core::{ChangeReason, CoreEditProposal, TransactionId, input::AuthoredEventInput};
    use fret_data::frame::{EditSettlement, SettlementOutcome};

    let program = compiled(
        r#"@fret(1)
        state accepted: Number = 1.0
        template Main {
            box &editor {
                key: "editor"
                opacity: accepted
                on click => set accepted = $(input.player.device) == "gamepad" ? 0.5 : 0.25
            }
        }"#,
    );
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = program
        .mount(
            &mut tree,
            &mut store,
            "Main",
            MountOptions {
                input_roles: vec![("player".into(), SeatId(1))],
                ..Default::default()
            },
        )
        .unwrap();
    let root = mount.root();
    let node = find(&tree, root, "editor");
    let occupant = tree.occupant_id(node).unwrap();
    let accepted = store
        .find_path(&mount.namespace().qualify("accepted"))
        .unwrap();
    let surface = tree.surface_origin(root);
    let route = mount.event_route(&tree, node, &EventKind::Click).unwrap();
    let queue = |tree: &mut UiTree, tx| {
        let mut proposal = CoreEditProposal::absolute(
            tx,
            EditPhase::Commit,
            0.5.into(),
            ChangeReason::Drag,
            SeatId::PRIMARY,
            surface,
        )
        .with_occupant(occupant);
        proposal.readback_prop = Some("opacity");
        assert!(route.dispatch_proposal(
            tree,
            node,
            node,
            &EventKind::Click,
            AuthoredEventInput {
                source_kind: ChangeSource::Mouse,
                seat: SeatId::PRIMARY,
                surface,
                tx,
                point: None,
                command_context: None,
                payload: None,
            },
            proposal,
        ));
        assert!(tree.queued_authored_input().0[0].1.input_is_current(tree));
    };

    let tx = TransactionId::allocate();
    queue(&mut tree, tx);
    mount
        .set_input_role(&tree, &mut store, "player", SeatId::PRIMARY)
        .unwrap();
    assert!(!tree.queued_authored_input().0[0].1.input_is_current(&tree));
    let retired = EditSettlement {
        tx,
        occupant,
        outcome: SettlementOutcome::Retired,
    };
    let batch = store.publish_frame(&mut tree, [&mut mount]).unwrap();
    assert!(batch.actions.is_empty());
    assert_eq!(batch.settlements, [retired]);
    assert_eq!(store.get(accepted), Some(&1.0.into()));
    assert_eq!(store.take_edit_settlement_for(occupant, tx), Some(retired));
    assert!(
        store
            .publish_frame(&mut tree, [&mut mount])
            .unwrap()
            .settlements
            .is_empty()
    );

    let fresh = TransactionId::allocate();
    queue(&mut tree, fresh);
    let batch = store.publish_frame(&mut tree, [&mut mount]).unwrap();
    assert_eq!(
        batch.settlements,
        [EditSettlement {
            tx: fresh,
            occupant,
            outcome: SettlementOutcome::Applied {
                revision: store.revision(accepted).unwrap()
            },
        }]
    );
    assert_eq!(store.get(accepted), Some(&0.25.into()));
}

#[test]
fn authored_input_route_follows_nested_row_projections_to_computed_roles() {
    let program = compiled(
        r#"@fret(1)
        struct Row { id: Int; device: Value }
        struct Group { id: Int; rows: List<Row> }
        computed groups: List<Group> = [{id: 1, rows: [{id: 2, device: $(input.player.device)}]}]
        action save(Value)
        template Main {
            for group in (groups) key (group.id) {
                box &group {
                    for row in (group.rows) key (row.id) {
                        button &save { key: "save"; on click => emit save(row.device) }
                    }
                }
            }
        }"#,
    );
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let [first, second] = [SeatId(1), SeatId(2)];
    let mut mount = program
        .mount(
            &mut tree,
            &mut store,
            "Main",
            MountOptions {
                input_roles: vec![("player".into(), first)],
                ..Default::default()
            },
        )
        .unwrap();
    let root = mount.root();
    let button = find(&tree, root, "save");
    let observe = |tree: &mut UiTree, seat, device| {
        let _ = tree.dispatch(
            root,
            InputEvent::Confirm { seat, device },
            Default::default(),
        );
    };
    observe(&mut tree, first, ActiveInputDevice::Keyboard);
    observe(&mut tree, second, ActiveInputDevice::Gamepad);
    mount.flush(&mut tree, &mut store).unwrap();
    assert!(tree.trigger(button, &EventKind::Click, ChangeSource::Programmatic));
    assert!(tree.queued_authored_input().0[0].1.input_is_current(&tree));
    observe(&mut tree, first, ActiveInputDevice::Gamepad);
    assert!(matches!(
        store.publish_frame(&mut tree, [&mut mount]).unwrap().into_actions().collect::<Vec<_>>().as_slice(),
        [UiAction::Trigger { payload: Some(value), .. }] if value.as_str() == Some("gamepad")
    ));

    assert!(tree.trigger(button, &EventKind::Click, ChangeSource::Programmatic));
    mount
        .set_input_role(&tree, &mut store, "player", second)
        .unwrap();
    assert!(
        store
            .publish_frame(&mut tree, [&mut mount])
            .unwrap()
            .actions
            .is_empty()
    );
    assert!(tree.trigger(button, &EventKind::Click, ChangeSource::Programmatic));
    tree.disconnect_gamepad_seat(second);
    observe(&mut tree, second, ActiveInputDevice::Gamepad);
    assert!(
        store
            .publish_frame(&mut tree, [&mut mount])
            .unwrap()
            .actions
            .is_empty()
    );
    assert_eq!(find(&tree, root, "save"), button);
    assert!(tree.trigger(button, &EventKind::Click, ChangeSource::Programmatic));
    assert!(matches!(
        store.publish_frame(&mut tree, [&mut mount]).unwrap().into_actions().collect::<Vec<_>>().as_slice(),
        [UiAction::Trigger { payload: Some(value), .. }] if value.as_str() == Some("gamepad")
    ));
}

#[test]
fn projected_write_rekeys_a_separate_loop_with_a_static_body() {
    use fret_data::ValueKey;

    let program = compiled(
        r#"@fret(1)
        struct Row { id: Int; label: String }
        extern rows: List<Row>
        template Editor {
            for row in (rows) key (row.id) { text { value: row.label } }
        }
        template Watcher {
            for row in (rows) key (row.label) { box { opacity: 0.5 } }
        }"#,
    );
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let list = store.path("rows");
    let row = |id: i64, label: &str| record(&[("id", id.into()), ("label", label.into())]);
    assert!(store.set(list, vec![row(1, "old"), row(2, "stable")].into()));
    let mut editor = program
        .mount(&mut tree, &mut store, "Editor", MountOptions::default())
        .unwrap();
    let mut watcher = program
        .mount(&mut tree, &mut store, "Watcher", MountOptions::default())
        .unwrap();
    let writer = tree.children(editor.root())[0];
    let [old, stable] = <[NodeId; 2]>::try_from(tree.children(watcher.root())).unwrap();
    let old_occupant = tree.occupant_id(old).unwrap();
    let label = store
        .project_row(list, "id", &ValueKey::I64(1), 0, "label")
        .unwrap();

    assert!(store.set(label, "new".into()));
    store
        .publish_frame(&mut tree, [&mut editor, &mut watcher])
        .unwrap();
    let [new, survivor] = <[NodeId; 2]>::try_from(tree.children(watcher.root())).unwrap();
    assert_ne!(tree.occupant_id(new), Some(old_occupant));
    assert!(!old_occupant.is_live_in(&tree));
    assert_eq!(survivor, stable);
    assert_eq!(tree.children(editor.root())[0], writer);
    assert_eq!(tree.kind(writer), Some(&NodeKind::Text("new".into())));
}

#[test]
fn inactive_branch_input_roles_are_checked_at_mount_and_reload() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let source = r#"
@fret(1)

template Main {
    if (false) {
        text {
            value: $(input.missing.device)
        }
    }
}
"#;
    assert!(
        compiled(source)
            .mount(&mut tree, &mut store, "Main", MountOptions::default())
            .is_err()
    );
    let mut mount = compiled(
        r#"@fret(1)
template Main { text { value: "live" } }"#,
    )
    .mount(&mut tree, &mut store, "Main", MountOptions::default())
    .unwrap();
    let live = tree.children(mount.root())[0];
    assert!(
        patch_blueprint(
            &mut tree,
            &mut store,
            &mut mount,
            parse_blueprint(source).unwrap()
        )
        .is_err()
    );
    assert_eq!(tree.kind(live), Some(&NodeKind::Text("live".into())));

    let themed = compiled(
        r#"
        @fret(1)

        theme gamepad {
            style (text) {
                opacity: $(input.hud.device) == "gamepad" ? 1 : 0.5
            }
        }
        template Main {
            text {
                value: "ready"
            }
        }
    "#,
    );
    assert!(
        themed
            .mount(&mut tree, &mut store, "Main", MountOptions::default())
            .is_err()
    );
    let options = MountOptions {
        input_roles: vec![("hud".into(), SeatId::PRIMARY)],
        ..MountOptions::default()
    };
    themed
        .mount(&mut tree, &mut store, "Main", options)
        .unwrap();
}

#[test]
fn failed_shorthand_argument_suppresses_dispatch_but_explicit_null_dispatches() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let argument = store.path("argument");
    assert!(store.set(argument, "short".into()));
    let mut policy = SandboxPolicy::for_mount(MountId("mod.editor".into()));
    policy.allow_read("argument");
    policy.allow_action("mod.editor.save", ActionPermission::default());
    policy.limits.max_string_bytes = 32;
    let draft = BlueprintDraft::new(
        parse_blueprint(
            r#"
            @fret(1)

            extern argument: String?
            action save(Value?)
            template Main {
                button &save {
                    key: "save"
                    on click => emit save(argument)
                }
            }
            "#,
        )
        .unwrap(),
    );
    let mut mount = draft
        .mount(
            &mut tree,
            &mut store,
            "Main",
            Some(MountId("mod.editor".into())),
            &policy,
        )
        .unwrap();
    let button = find(&tree, mount.root(), "save");
    assert!(store.set(argument, "x".repeat(33).as_str().into()));
    mount.flush(&mut tree, &mut store).unwrap();
    let _ = tree.trigger(button, &EventKind::Click, ChangeSource::Programmatic);
    assert!(
        store
            .publish_frame(&mut tree, [])
            .unwrap()
            .actions
            .is_empty()
    );
    assert!(store.set(argument, UiValue::Null));
    mount.flush(&mut tree, &mut store).unwrap();
    assert!(tree.trigger(button, &EventKind::Click, ChangeSource::Programmatic));
    assert!(matches!(
        store
            .publish_frame(&mut tree, [])
            .unwrap()
            .into_actions()
            .collect::<Vec<_>>()
            .as_slice(),
        [UiAction::Trigger {
            payload: Some(UiValue::Null),
            ..
        }]
    ));
}
