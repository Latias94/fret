use std::sync::Arc;

use fret_core::{
    ActiveInputDevice, ChangeReason, ChangeSource, CommitPolicy, CoreEditProposal, EditMode,
    EditPhase, EventKind, FocusMode, InputEvent, NodeId, NodeKind, SeatId, TransactionId, UiAction,
    UiTree, WriterAuthority,
    behaviors::ControllerGlyphFamily,
    layout::{Direction, DisplayMode, ViewportMetrics},
};
use fret_data::expr::VectorChannel;
use fret_data::frame::SettlementOutcome;
use fret_data::i18n::{InputPrompt, L10nRequest, Localizer};
use fret_data::patch::{
    CompiledModule, MountOptions, VirtualAdapterSnapshot, VirtualAdapters, VirtualRowSize,
    patch_blueprint,
};
use fret_data::runtime::{BundleMountOptions, FretBundle};
use fret_data::{DataStore, PathOrigin, SurfaceEnvironment, UiValue, ValueKey, parse_blueprint};

fn compiled(source: &str) -> Arc<CompiledModule> {
    parse_blueprint(source).unwrap().compile(&[]).unwrap()
}

fn text(tree: &UiTree, node: NodeId) -> &str {
    tree.text_content(node).unwrap().as_str()
}

#[test]
fn hierarchical_instances_migrate_by_typed_ancestry_and_retire_on_destroy() {
    let source = r#"@fret(1)
extern readonly rows: List<Int>
component Child(id: Int) {
    state draft: String = "new"
    row {
        text(f"{draft}")
        button { on click => set draft = f"edited {id}" }
    }
}
component Parent(id: Int, items: List<Int> = [7]) {
    col {
        for child in items key child { Child &child(id: id) }
    }
}
export component Main() {
    col &rows {
        for id in rows key id { Parent &parent(id: id) }
    }
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let rows = store.path("rows");
    assert!(store.set(rows, vec![1_i64.into(), 2_i64.into()].into()));
    let mut mount = compiled(source)
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    let container = mount.named_node("rows").unwrap();
    let drafts = |tree: &UiTree| {
        tree.children(container)
            .iter()
            .map(|&parent| {
                let child = tree.children(parent)[0];
                let [label, button] = tree.children(child) else {
                    panic!("missing editor")
                };
                (*label, *button)
            })
            .collect::<Vec<_>>()
    };
    let original = drafts(&tree);
    assert_eq!(original.len(), 2);
    assert_ne!(original[0], original[1]);
    for &(label, button) in &original {
        assert_eq!(text(&tree, label), "new");
        assert!(tree.trigger(button, &EventKind::Click, ChangeSource::Mouse));
    }
    store.publish_frame(&mut tree, [&mut mount]).unwrap();
    assert_eq!(text(&tree, original[0].0), "edited 1");
    assert_eq!(text(&tree, original[1].0), "edited 2");

    assert!(store.set(rows, vec![2_i64.into(), 1_i64.into()].into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(drafts(&tree), [original[1], original[0]]);
    let moved = source.replace(
        "extern readonly rows",
        "// Insert a line before the declarations.\nextern readonly rows",
    );
    patch_blueprint(
        &mut tree,
        &mut store,
        &mut mount,
        parse_blueprint(&moved).unwrap(),
    )
    .unwrap();
    assert_eq!(drafts(&tree), [original[1], original[0]]);
    let invalid = moved.replace(
        "text(f\"{draft}\")",
        "if 1 { row }\n        text(f\"{draft}\")",
    );
    assert!(parse_blueprint(&invalid).is_err());
    assert_eq!(text(&tree, original[0].0), "edited 1");
    assert_eq!(text(&tree, original[1].0), "edited 2");

    assert!(store.set(rows, vec![2_i64.into()].into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert!(tree.kind(original[0].0).is_none());
    assert!(!tree.trigger(original[0].1, &EventKind::Click, ChangeSource::Mouse));
    assert!(store.set(rows, vec![2_i64.into(), 1_i64.into()].into()));
    mount.flush(&mut tree, &mut store).unwrap();
    let revived = drafts(&tree);
    assert_eq!(revived[0], original[1]);
    assert_ne!(revived[1], original[0]);
    assert_eq!(text(&tree, revived[1].0), "new");

    let revised = moved
        .replace("draft: String = \"new\"", "draft: Int = 3")
        .replace("set draft = f\"edited {id}\"", "set draft = id");
    patch_blueprint(
        &mut tree,
        &mut store,
        &mut mount,
        parse_blueprint(&revised).unwrap(),
    )
    .unwrap();
    assert_eq!(drafts(&tree), revived);
    assert!(revived.iter().all(|&(label, _)| text(&tree, label) == "3"));
}

#[test]
fn a_slot_reused_for_a_different_row_does_not_resurrect_instance_state() {
    let source = r#"@fret(1)
extern readonly rows: List<Int>
component Shell() { col &body { slot body } }
component Draft() {
    state draft: Int = 1
    row {
        text(f"{draft}")
        button { on click => set draft = 9 }
    }
}
export component Main() {
    Shell &shell() {
        fill body { for row in rows key row { Draft &editor() } }
    }
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let rows = store.path("rows");
    assert!(store.set(rows, vec![1_i64.into()].into()));
    let mut mount = compiled(source)
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    let shell = mount.named_node("shell").unwrap();
    let mut retired = None;
    for key in [1_i64, 2, 1] {
        if let Some(retired) = retired {
            assert!(store.set(rows, vec![key.into()].into()));
            mount.flush(&mut tree, &mut store).unwrap();
            assert!(!tree.trigger(retired, &EventKind::Click, ChangeSource::Mouse));
        }
        let editor = tree.children(shell)[0];
        let [label, button] = tree.children(editor) else {
            panic!("missing editor")
        };
        let (label, button) = (*label, *button);
        assert_eq!(text(&tree, label), "1");
        assert!(tree.trigger(button, &EventKind::Click, ChangeSource::Mouse));
        store.publish_frame(&mut tree, [&mut mount]).unwrap();
        assert_eq!(text(&tree, label), "9");
        retired = Some(button);
    }
}

#[test]
fn blocks_stage_local_values_and_supply_one_undo_transaction_for_each_click() {
    let module = compiled(
        r#"@fret(1)
action save(Int)
extern host_left: Int = "host.left"
extern host_right: Int = "host.right"
component Form(inout! left: Int, inout! right: Int) {
    state clicks: Int = 0
    button &save {
        on click => {
            set clicks = clicks + 1
            emit write_intent(left, clicks)
            emit write_intent(right, clicks + 10)
            emit save(clicks)
        }
    }
}
export component Main() { Form &save(left <=> host_left, right <=> host_right) }
"#,
    );
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let [left, right] = ["host.left", "host.right"].map(|name| store.path(name));
    assert!(store.set(left, 0_i64.into()));
    assert!(store.set(right, 0_i64.into()));
    let manifest = module.manifest("Main").unwrap();
    for name in ["host.left", "host.right"] {
        assert!(manifest.write_paths.iter().any(|entry| entry.name == name));
    }
    let mut mount = module
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    let save = mount.named_node("save").unwrap();
    let seat = SeatId(4);
    let root = mount.root();
    let expected_surface = tree.surface_origin(root);
    tree.set_control_focus_mode(save, Some(FocusMode::All));
    assert!(tree.set_focus_for_seat(root, seat, save));
    let mut previous_tx = None;
    for expected_clicks in [&[1_i64][..], &[2, 3][..]] {
        for _ in expected_clicks {
            let _ = tree.dispatch(
                root,
                InputEvent::Confirm {
                    seat,
                    device: ActiveInputDevice::Gamepad,
                },
                Default::default(),
            );
        }
        let actions: Vec<_> = store
            .publish_frame(&mut tree, [&mut mount])
            .unwrap()
            .into_actions()
            .collect();
        assert_eq!(actions.len(), expected_clicks.len() * 3, "{actions:?}");
        assert_eq!(store.get(left), Some(&0_i64.into()));
        assert_eq!(store.get(right), Some(&0_i64.into()));
        let mut undo = Vec::new();
        for (block, &expected) in actions.as_chunks::<3>().0.iter().zip(expected_clicks) {
            let [
                UiAction::SetPath {
                    path: a,
                    tx: first,
                    surface,
                    seat: origin,
                    mode: EditMode::Absolute(UiValue::I64(x)),
                    phase: EditPhase::Commit,
                    ..
                },
                UiAction::SetPath {
                    path: b,
                    tx: second,
                    surface: rhs_surface,
                    seat: rhs_seat,
                    mode: EditMode::Absolute(UiValue::I64(y)),
                    phase: EditPhase::Commit,
                    ..
                },
                UiAction::Trigger {
                    action,
                    tx,
                    seat: trigger_seat,
                    surface: trigger_surface,
                    payload: Some(UiValue::I64(arg)),
                    ..
                },
            ] = block
            else {
                panic!("{block:?}")
            };
            assert_eq!(
                (*a, *b, *x, *y, *arg),
                (left, right, expected, expected + 10, expected)
            );
            assert_eq!((*first, *second), (*tx, *tx));
            assert_eq!((*origin, *rhs_seat, *trigger_seat), (seat, seat, seat));
            assert_eq!(
                (*surface, *rhs_surface, *trigger_surface),
                (expected_surface, expected_surface, expected_surface)
            );
            assert_ne!(Some(*tx), previous_tx.replace(*tx));
            assert_eq!(store.action_interner().resolve(*action), Some("save"));
            undo.push([
                store.get(left).unwrap().clone(),
                store.get(right).unwrap().clone(),
            ]);
            assert!(store.set(left, (*x).into()));
            assert!(store.set(right, (*y).into()));
        }
        for [a, b] in undo.into_iter().rev() {
            assert!(store.set(right, b));
            assert!(store.set(left, a));
        }
    }
    assert_eq!(store.get(left), Some(&0_i64.into()));
    assert_eq!(store.get(right), Some(&0_i64.into()));
}

#[test]
fn only_bound_static_actions_reach_the_host() {
    let bundle = FretBundle::compile_single_module(
        r#"@fret(1)
action save(Int) = "editor.save"
export component Main() { button &save { on click => emit save(7) } }
"#,
    )
    .unwrap();
    for granted in [false, true] {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let actions = if granted { &["editor.save"][..] } else { &[] };
        let mut mount = bundle
            .mount(
                "Main",
                &mut tree,
                &mut store,
                BundleMountOptions {
                    actions,
                    ..Default::default()
                },
            )
            .unwrap();
        let save = mount.named_node("save").unwrap();
        assert!(tree.trigger(save, &EventKind::Click, ChangeSource::Mouse));
        mount.flush(&mut tree, &mut store).unwrap();
        let batch = store.publish_frame(&mut tree, []).unwrap();
        assert!(batch.confirmations.is_empty());
        let actions: Vec<_> = batch.into_actions().collect();
        if granted {
            assert!(
                matches!(actions.as_slice(), [UiAction::Trigger { source, action, payload: Some(UiValue::I64(7)), .. }]
                if *source == save && store.action_interner().resolve(*action) == Some("editor.save")),
                "{actions:?}"
            );
        } else {
            assert!(actions.is_empty(), "{actions:?}");
        }
    }
}

#[test]
fn virtual_row_handlers_keep_state_and_payloads_with_their_own_occupants() {
    let program = compiled(
        r#"@fret(1)
action increment(Int)
extern readonly rows: VirtualAdapter<Int>
component Row(start: Int) {
    state clicks: Int = start
    row {
        text(f"{clicks}")
        button { on click => { set clicks = clicks + 1; emit increment(clicks) } }
    }
}
export component Main() {
    scroll_view &viewport(w: 100px, h: 36px) {
        for value, _ in @virtual(rows, extent: 18px, capacity: 2) { Row(start: value) }
    }
}
"#,
    );
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let snapshot = VirtualAdapterSnapshot::new(
        1,
        1,
        vec![
            (ValueKey::U64(1), 10_i64.into()),
            (ValueKey::U64(2), 20_i64.into()),
        ],
        0..2,
        VirtualRowSize::Fixed(18.0),
    )
    .unwrap();
    let mut adapters = VirtualAdapters::default();
    adapters.insert("rows", snapshot).unwrap();
    let mut mount = program
        .mount_with_virtual_adapters(
            &mut tree,
            &mut store,
            "Main",
            MountOptions::default(),
            adapters,
        )
        .unwrap();
    let viewport = mount.named_node("viewport").unwrap();
    let [first, second] = tree.children(viewport) else {
        panic!("expected two visible rows")
    };
    let [first_label, first_button] = tree.children(*first) else {
        panic!("missing first row")
    };
    let (first_label, first_button, second_label) =
        (*first_label, *first_button, tree.children(*second)[0]);
    assert_eq!(
        (text(&tree, first_label), text(&tree, second_label)),
        ("10", "20")
    );
    assert!(tree.trigger(first_button, &EventKind::Click, ChangeSource::Mouse));
    let actions: Vec<_> = store
        .publish_frame(&mut tree, [&mut mount])
        .unwrap()
        .into_actions()
        .collect();
    assert!(
        matches!(actions.as_slice(), [UiAction::Trigger { action, payload: Some(UiValue::I64(11)), .. }]
        if store.action_interner().resolve(*action) == Some("increment")),
        "{actions:?}"
    );
    assert_eq!(
        (text(&tree, first_label), text(&tree, second_label)),
        ("11", "20")
    );
}

#[test]
fn projected_writes_validate_the_staged_row_before_publishing() {
    let source = r#"@fret(1)
struct Details { name: String }
struct Row { details: Details }
extern readonly index: Int
extern readonly replacement: String
action save(String)
export component Main() {
    state rows: List<Row> = [{ details: { name: "original" } }]
    out name: String = rows[0].details.name
    button &save {
        on click => {
            set rows[index].details = { name: replacement }
            emit save(rows[index].details.name)
            set rows[index].details.name = "after"
            set rows[index].details.name = "after"
            emit save(rows[index].details.name)
        }
    }
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let index = store.path("index");
    let replacement = store.path("replacement");
    assert!(store.set(index, 1_i64.into()));
    assert!(store.set(replacement, "middle".into()));
    let mut mount = compiled(source)
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    let save = mount.named_node("save").unwrap();
    assert_eq!(mount.output("name"), Some(&"original".into()));
    assert!(tree.trigger(save, &EventKind::Click, ChangeSource::Mouse));
    assert!(
        store
            .publish_frame(&mut tree, [&mut mount])
            .unwrap()
            .actions
            .is_empty()
    );
    assert_eq!(mount.output("name"), Some(&"original".into()));

    assert!(store.set(index, 0_i64.into()));
    assert!(tree.trigger(save, &EventKind::Click, ChangeSource::Mouse));
    let actions: Vec<_> = store
        .publish_frame(&mut tree, [&mut mount])
        .unwrap()
        .into_actions()
        .collect();
    let [
        UiAction::Trigger {
            payload: Some(first),
            tx,
            ..
        },
        UiAction::Trigger {
            payload: Some(second),
            tx: other,
            ..
        },
    ] = actions.as_slice()
    else {
        panic!("expected both staged reads, got {actions:?}")
    };
    assert_eq!(tx, other);
    assert_eq!(
        (first.as_str(), second.as_str()),
        (Some("middle"), Some("after"))
    );
    assert_eq!(mount.output("name"), Some(&"after".into()));
}

#[test]
fn authored_events_read_queued_controls_and_recompute_staged_dependencies_in_order() {
    let source = r#"@fret(1)
action before(String)
action after(String)
export component Main() {
    state base: String = "start"
    computed twice: String = f"{base}/{base}"
    computed derived: String = f"[{twice}]"
    out result: String = derived
    text_input &edit(value <=> base)
    button &add {
        on click => {
            emit before(derived)
            set base = f"{base}!"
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
    let editor = mount.named_node("edit").unwrap();
    let add = mount.named_node("add").unwrap();
    let marker = store.action_interner_mut().intern("marker");
    assert_eq!(mount.output("result"), Some(&"[start/start]".into()));
    for value in ["first", "second", "last"] {
        assert!(tree.edit_bound_value(
            editor,
            "value",
            fret_core::ValueEdit {
                mode: EditMode::Absolute(value.into()),
                phase: EditPhase::Commit,
                trigger: CommitPolicy::Change,
                source_kind: ChangeSource::Keyboard,
            }
        ));
        if value != "last" {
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
        .map(|event| {
            let UiAction::Trigger {
                action,
                payload: Some(value),
                ..
            } = &event.action
            else {
                panic!("{event:?}")
            };
            (
                store.action_interner().resolve(*action).unwrap(),
                value.as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        samples,
        [
            ("before", "[first/first]"),
            ("after", "[first!/first!]"),
            ("marker", "first"),
            ("before", "[second/second]"),
            ("after", "[second!/second!]"),
            ("marker", "second"),
        ]
    );
    assert_eq!(mount.output("result"), Some(&"[last/last]".into()));
}

#[test]
fn host_intents_preserve_the_base_path_and_leave_readback_to_the_host() {
    let source = r#"@fret(1)
struct Position { x: Int; y: Int; z: Int }
extern position: Position = "host.position"
extern readonly flat: Int = "host.position.x"
action save()
export component Main() {
    text &x(f"{position.x}")
    text &flat(f"{flat}")
    button &edit {
        on click => {
            emit write_intent(position.x, 7)
            emit save()
        }
    }
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let path = store.path("host.position");
    let flat = store.path("host.position.x");
    let position = UiValue::from(
        [
            ("x", 1_i64.into()),
            ("y", 2_i64.into()),
            ("z", 3_i64.into()),
        ]
        .into_iter()
        .map(|(name, value): (&str, UiValue)| (name.into(), value))
        .collect::<std::collections::BTreeMap<_, _>>(),
    );
    assert!(store.set(path, position.clone()));
    assert!(store.set(flat, 99_i64.into()));
    let module = compiled(source);
    let writes = module.manifest("Main").unwrap().write_paths;
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0].name, "host.position");
    let mut mount = module
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    let edit = mount.named_node("edit").unwrap();
    assert!(tree.trigger(edit, &EventKind::Click, ChangeSource::Mouse));
    let actions: Vec<_> = store
        .publish_frame(&mut tree, [&mut mount])
        .unwrap()
        .into_actions()
        .collect();
    let [
        UiAction::SetPath {
            path: target,
            mode: EditMode::Absolute(value),
            phase: EditPhase::Commit,
            tx: edit_tx,
            ..
        },
        UiAction::Trigger {
            action,
            tx: action_tx,
            ..
        },
    ] = actions.as_slice()
    else {
        panic!("{actions:?}")
    };
    assert_eq!(*target, path);
    assert_eq!(edit_tx, action_tx);
    assert_eq!(store.action_interner().resolve(*action), Some("save"));
    assert_eq!(store.get(path), Some(&position));
    assert_eq!(store.get(flat), Some(&99_i64.into()));
    let fields = value.as_object().unwrap();
    assert_eq!(fields.get("x"), Some(&7_i64.into()));
    assert_eq!(fields.get("y"), Some(&2_i64.into()));
    assert_eq!(fields.get("z"), Some(&3_i64.into()));
    assert!(store.set(path, value.clone()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(text(&tree, mount.named_node("x").unwrap()), "7");
    assert_eq!(text(&tree, mount.named_node("flat").unwrap()), "99");
}

#[test]
fn local_edit_groups_apply_together_or_retire_with_a_peer() {
    for retire in [false, true] {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let root = tree.spawn(NodeKind::Box, Default::default());
        let [old, next] = std::array::from_fn(|_| {
            let node = tree.spawn(NodeKind::Box, Default::default());
            tree.append_child(root, node).unwrap();
            node
        });
        let [old_path, next_path] =
            ["old", "next"].map(|name| store.path_with_origin(name, PathOrigin::Local));
        assert!(store.set(old_path, true.into()));
        assert!(store.set(next_path, false.into()));
        let tx = TransactionId::allocate();
        for (node, path, before) in [(old, old_path, true), (next, next_path, false)] {
            let occupant = tree.occupant_id(node).unwrap();
            for (phase, value) in [(EditPhase::Begin, before), (EditPhase::Commit, !before)] {
                let mut proposal = CoreEditProposal::absolute(
                    tx,
                    phase,
                    value.into(),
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
            }
        }
        if retire {
            assert!(tree.retire_occupant(next).is_some());
        }
        let batch = store.publish_frame(&mut tree, []).unwrap();
        assert!(batch.actions.is_empty());
        assert_eq!(store.get(old_path), Some(&UiValue::Bool(retire)));
        assert_eq!(store.get(next_path), Some(&UiValue::Bool(!retire)));
        if retire {
            let [survivor] = batch.settlements.as_slice() else {
                panic!("expected one receipt, got {batch:?}")
            };
            assert_eq!(survivor.occupant.node, old);
            assert_eq!(survivor.outcome, SettlementOutcome::Retired);
        } else {
            assert_eq!(batch.settlements.len(), 2);
            assert!(batch.settlements.iter().all(|receipt| receipt.tx == tx
                && matches!(receipt.outcome, SettlementOutcome::Applied { .. })));
        }
    }
}

#[test]
fn vector_channel_edits_merge_only_the_edited_axis_in_the_host_store() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let pos = store.path("model.pos");
    let flat = store.path("model.pos.y");
    assert!(store.set(pos, UiValue::Vec3([1., 2., 3.])));
    assert!(store.set(flat, 99_i64.into()));
    let root = tree.spawn(NodeKind::Box, Default::default());
    let occupant = tree.occupant_id(root).unwrap();
    let tx = TransactionId::allocate();
    let channel = VectorChannel::Y;
    let baseline = store.get(pos).unwrap().clone();
    for (phase, value) in [
        (EditPhase::Begin, 2.),
        (EditPhase::Live, 7.),
        (EditPhase::Cancel, 2.),
    ] {
        if phase == EditPhase::Cancel {
            assert!(store.set(pos, UiValue::Vec3([42., 7., 3.])));
        }
        let proposal = CoreEditProposal::absolute(
            tx,
            phase,
            UiValue::F64(value),
            ChangeReason::Drag,
            SeatId::PRIMARY,
            tree.surface_origin(root),
        )
        .with_occupant(occupant);
        assert!(tree.queue_path_proposal(
            occupant,
            pos,
            Some(channel),
            ChangeSource::Mouse,
            proposal,
            false
        ));
        let actions: Vec<_> = store
            .publish_frame(&mut tree, [])
            .unwrap()
            .into_actions()
            .collect();
        let [
            UiAction::SetPath {
                path,
                channel: Some(axis),
                phase: actual,
                tx: origin,
                mode,
                ..
            },
        ] = actions.as_slice()
        else {
            panic!("{actions:?}")
        };
        assert_eq!((*path, *axis, *actual, *origin), (pos, channel, phase, tx));
        let current = store.get(pos).unwrap();
        let next = match phase {
            EditPhase::Begin => continue,
            EditPhase::Live => mode.apply_channel(channel, &baseline, current).unwrap(),
            EditPhase::Cancel => channel
                .merge(current, &channel.project(&baseline).unwrap())
                .unwrap(),
            EditPhase::Commit => unreachable!(),
        };
        assert!(store.set(pos, next));
        assert_eq!(store.get(flat), Some(&99_i64.into()));
    }
    assert_eq!(store.get(pos), Some(&UiValue::Vec3([42., 2., 3.])));
}

#[test]
fn readonly_inout_keeps_its_projection_and_writable_inout_routes_to_the_host() {
    let program = compiled(
        r#"@fret(1)
extern title: String = "host.title"
component Edit(inout value: String = "local") {
    row {
        text &label(value)
        text &field(value <=>? value using .enter)
        button &save { on click => emit write_intent(value, "after") }
    }
}
export component Main() {
    Edit &controlled(value <=> title)
    Edit &readonly(value: "fixed")
}
"#,
    );
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let title = store.path("host.title");
    assert!(store.set(title, "before".into()));
    let mut mount = program
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    let [controlled, readonly] =
        ["controlled", "readonly"].map(|handle| mount.named_node(handle).unwrap());
    let children = |tree: &UiTree, parent| {
        let [label, field, button] = tree.children(parent) else {
            panic!("missing form")
        };
        (*label, *field, *button)
    };
    let (label, field, button) = children(&tree, controlled);
    let (fixed, readonly_field, readonly_button) = children(&tree, readonly);
    assert_eq!(
        (text(&tree, label), text(&tree, fixed)),
        ("before", "fixed")
    );
    let binding = mount.write_binding(field, "value").unwrap();
    assert_eq!((binding.path, binding.commit), (title, CommitPolicy::Enter));
    assert!(mount.write_binding(readonly_field, "value").is_none());
    assert!(tree.trigger(readonly_button, &EventKind::Click, ChangeSource::Mouse));
    assert!(
        store
            .publish_frame(&mut tree, [&mut mount])
            .unwrap()
            .actions
            .is_empty()
    );

    assert!(tree.trigger(button, &EventKind::Click, ChangeSource::Mouse));
    let actions: Vec<_> = store
        .publish_frame(&mut tree, [&mut mount])
        .unwrap()
        .into_actions()
        .collect();
    let [
        UiAction::SetPath {
            path,
            channel: None,
            mode: EditMode::Absolute(value),
            phase: EditPhase::Commit,
            ..
        },
    ] = actions.as_slice()
    else {
        panic!("{actions:?}")
    };
    assert_eq!(*path, title);
    assert_eq!(value.as_str(), Some("after"));
    assert_eq!(store.get(title), Some(&"before".into()));
    assert_eq!(text(&tree, label), "before");
    assert!(store.set(title, value.clone()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!((text(&tree, label), text(&tree, fixed)), ("after", "fixed"));
}

#[test]
fn trigger_payload_distinguishes_omission_explicit_null_and_full_width_integer() {
    let source = r#"@fret(1)
action save(String?)
action save_counter(u64)
action save_without_payload()
extern readonly payload: String? = "host.payload"
export component Main() {
    button &absent { on click => emit save_without_payload() }
    button &literal { on click => emit save(null) }
    button &dynamic { on click => emit save(payload) }
    button &value { on click => emit save_counter(18446744073709551615u64) }
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let payload = store.path("host.payload");
    assert!(store.set(payload, "before".into()));
    assert!(store.set(payload, UiValue::Null));
    let mut mount = compiled(source)
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    for (handle, expected_action, expected_payload) in [
        ("absent", "save_without_payload", None),
        ("literal", "save", Some(UiValue::Null)),
        ("dynamic", "save", Some(UiValue::Null)),
        ("value", "save_counter", Some(UiValue::U64(u64::MAX))),
    ] {
        let node = mount.named_node(handle).unwrap();
        assert!(tree.trigger(node, &EventKind::Click, ChangeSource::Programmatic));
        let actions: Vec<_> = store
            .publish_frame(&mut tree, [&mut mount])
            .unwrap()
            .into_actions()
            .collect();
        assert!(
            matches!(actions.as_slice(), [UiAction::Trigger { action, payload, .. }]
            if store.action_interner().resolve(*action) == Some(expected_action) && payload == &expected_payload),
            "{handle}: {actions:?}"
        );
    }
}

const INPUT_SEATS: &str = r#"@fret(1)
action save()
export component Main() {
    col &primary { button &primary_save { on click => emit save() } }
    col &player @input_seat(.player) { button &player_save { on click => emit save() } }
    rich_text &primary_prompt(input_prompt(save))
    rich_text &player_prompt(input_prompt(save, seat: .player))
}
"#;

struct Prompts;

impl Localizer for Prompts {
    fn revision(&self) -> u64 {
        0
    }

    fn locale(&self) -> &str {
        "en"
    }

    fn direction(&self) -> Direction {
        Direction::Ltr
    }

    fn format(&self, _: &L10nRequest<'_>, _: &mut String) -> bool {
        false
    }

    fn input_prompt(&self, action: &str, family: &str, _: bool) -> Option<InputPrompt> {
        assert_eq!(action, "save");
        Some(InputPrompt {
            width: 16.0,
            height: 16.0,
            alt: family.into(),
        })
    }
}

#[test]
fn event_provenance_uses_the_originating_seat_while_presentation_roles_remain_scoped() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let seat = SeatId(1);
    store.set_localizer(Some(Box::new(Prompts)));
    let program = compiled(INPUT_SEATS);
    let mut mount = program
        .mount(
            &mut tree,
            &mut store,
            "Main",
            MountOptions {
                input_roles: vec![("player".into(), seat)],
                ..Default::default()
            },
        )
        .unwrap();
    let root = mount.root();
    let [primary, player] =
        ["primary_save", "player_save"].map(|handle| mount.named_node(handle).unwrap());
    assert_eq!(
        mount.input_seat(&tree, &store, primary),
        Some(SeatId::PRIMARY)
    );
    assert_eq!(mount.input_seat(&tree, &store, player), Some(seat));
    let [primary_prompt, player_prompt] =
        ["primary_prompt", "player_prompt"].map(|handle| mount.named_node(handle).unwrap());
    let _ = tree.dispatch(
        root,
        InputEvent::Confirm {
            seat,
            device: ActiveInputDevice::Gamepad,
        },
        Default::default(),
    );
    tree.set_controller_glyph_family_for_seat(seat, ControllerGlyphFamily::Xbox);
    mount.flush(&mut tree, &mut store).unwrap();
    let label = |tree: &UiTree, node| tree.semantic_node(node).unwrap().label.unwrap();
    assert_eq!(label(&tree, primary_prompt).as_str(), "kbm");
    assert_eq!(label(&tree, player_prompt).as_str(), "xbox");
    for button in [primary, player] {
        tree.set_control_focus_mode(button, Some(FocusMode::All));
        assert!(tree.set_focus_for_seat(root, seat, button));
        let _ = tree.dispatch(
            root,
            InputEvent::Confirm {
                seat,
                device: ActiveInputDevice::Gamepad,
            },
            Default::default(),
        );
        let actions: Vec<_> = store
            .publish_frame(&mut tree, [&mut mount])
            .unwrap()
            .into_actions()
            .collect();
        assert!(
            matches!(actions.as_slice(), [UiAction::Trigger { source, seat: origin, source_kind: ChangeSource::Gamepad, .. }]
            if *source == button && *origin == seat),
            "{actions:?}"
        );
    }
    mount
        .set_input_role(&tree, &mut store, "player", SeatId::PRIMARY)
        .unwrap();
    assert_eq!(
        mount.input_seat(&tree, &store, player),
        Some(SeatId::PRIMARY)
    );
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(label(&tree, primary_prompt).as_str(), "kbm");
    assert_eq!(label(&tree, player_prompt).as_str(), "kbm");
    assert!(store.find_path("$input.device").is_none());
}

#[test]
fn input_surface_transfer_keeps_nodes_and_releases_the_presentation_on_unmount() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let surface = tree.spawn(NodeKind::Box, Default::default());
    let mut mount = compiled(
        r#"@fret(1)
export component Main() {
    computed coarse: Bool = $env.pointer_coarse
    col &content @input_seat(.player) {
        text &device(coarse ? "coarse" : "fine")
        if coarse { text("touch") }
    }
}
"#,
    )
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
    let content = mount.named_node("content").unwrap();
    let device = mount.named_node("device").unwrap();
    let &[retained_device, touch] = tree.children(content) else {
        panic!("expected the device label and retained touch branch")
    };
    assert_eq!(retained_device, device);
    let mut environment = SurfaceEnvironment::new(ViewportMetrics::new([200.0, 100.0]), 96.0, 1.0);
    store.set_surface_environment(&tree, root, environment);
    environment.pointer_coarse = true;
    store.set_surface_environment(&tree, surface, environment);
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(text(&tree, device), "fine");
    assert_eq!(tree.style(touch).unwrap().display_mode, DisplayMode::None);
    for (surface, label, display) in [
        (surface, "coarse", DisplayMode::Auto),
        (root, "fine", DisplayMode::None),
    ] {
        mount
            .set_presentation_surface(&mut tree, &mut store, surface)
            .unwrap();
        assert_eq!(mount.named_node("device"), Some(device));
        assert_eq!(mount.input_seat(&tree, &store, content), Some(SeatId(1)));
        assert_eq!(text(&tree, device), label);
        assert_eq!(tree.children(content), [device, touch]);
        assert_eq!(tree.style(touch).unwrap().display_mode, display);
    }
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
    store.set_localizer(Some(Box::new(Prompts)));
    let (first, second) = (SeatId(1), SeatId(2));
    let mut mount = compiled(INPUT_SEATS)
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
    let button = mount.named_node("player_save").unwrap();
    assert!(tree.trigger_for_seat(button, &EventKind::Click, ChangeSource::Gamepad, first));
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
    assert!(tree.trigger_for_seat(button, &EventKind::Click, ChangeSource::Gamepad, second));
    tree.disconnect_gamepad_seat(second);
    let _ = tree.dispatch(
        mount.root(),
        InputEvent::Confirm {
            seat: second,
            device: ActiveInputDevice::Gamepad,
        },
        Default::default(),
    );
    assert!(
        store
            .publish_frame(&mut tree, [&mut mount])
            .unwrap()
            .actions
            .is_empty()
    );
    assert!(tree.trigger_for_seat(button, &EventKind::Click, ChangeSource::Gamepad, second));
    let actions: Vec<_> = store
        .publish_frame(&mut tree, [&mut mount])
        .unwrap()
        .into_actions()
        .collect();
    assert!(
        matches!(actions.as_slice(), [UiAction::Trigger { action, seat, .. }]
        if store.action_interner().resolve(*action) == Some("save") && *seat == second),
        "{actions:?}"
    );
}

#[test]
fn stale_controlled_commit_publishes_a_retired_receipt_for_its_occupant() {
    use fret_core::input::AuthoredEventInput;
    use fret_data::frame::EditSettlement;

    let program = compiled(
        r#"@fret(1)
export component Main() {
    state accepted: Number = 1.0
    col &editor(opacity: accepted) @input_seat(.player) {
        on click => set accepted = 0.25
    }
}
"#,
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
    let node = mount.named_node("editor").unwrap();
    let occupant = tree.occupant_id(node).unwrap();
    let surface = tree.surface_origin(root);
    let route = mount.event_route(&tree, node, &EventKind::Click).unwrap();
    let queue = |tree: &mut UiTree, tx, seat| {
        let mut proposal = CoreEditProposal::absolute(
            tx,
            EditPhase::Commit,
            0.5.into(),
            ChangeReason::Drag,
            seat,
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
                seat,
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
    queue(&mut tree, tx, SeatId(1));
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
    assert_eq!(tree.style(node).unwrap().opacity, 1.0);
    assert_eq!(store.take_edit_settlement_for(occupant, tx), Some(retired));
    assert!(
        store
            .publish_frame(&mut tree, [&mut mount])
            .unwrap()
            .settlements
            .is_empty()
    );

    let fresh = TransactionId::allocate();
    queue(&mut tree, fresh, SeatId::PRIMARY);
    let batch = store.publish_frame(&mut tree, [&mut mount]).unwrap();
    assert!(
        matches!(
            batch.settlements.as_slice(),
            [EditSettlement {
                tx,
                occupant: occ,
                outcome: SettlementOutcome::Applied { .. },
            }] if *tx == fresh && *occ == occupant
        ),
        "{:?}",
        batch.settlements
    );
    assert_eq!(tree.style(node).unwrap().opacity, 0.25);
}

#[test]
fn authored_input_route_follows_nested_row_projections_to_computed_roles() {
    let program = compiled(
        r#"@fret(1)
struct Row { id: Int; code: Int }
struct Group { id: Int; rows: List<Row> }
action save(Int)
export component Main() {
    let groups: List<Group> = [{ id: 1, rows: [{ id: 2, code: 42 }] }]
    col @input_seat(.player) {
        for group in groups key group.id {
            col &group {
                for row in group.rows key row.id {
                    button &save { on click => emit save(row.code) }
                }
            }
        }
    }
}
"#,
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
    let find_button = |tree: &UiTree, mount: &fret_data::patch::MountedBlueprint| {
        let mut stack = vec![root];
        while let Some(node) = stack.pop() {
            if mount.tag(node) == Some("button") {
                return node;
            }
            stack.extend(tree.children(node).iter().copied().rev());
        }
        panic!("missing save button");
    };
    let button = find_button(&tree, &mount);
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
    assert!(tree.trigger_for_seat(button, &EventKind::Click, ChangeSource::Programmatic, first));
    assert!(tree.queued_authored_input().0[0].1.input_is_current(&tree));
    assert!(matches!(
        store.publish_frame(&mut tree, [&mut mount]).unwrap().into_actions().collect::<Vec<_>>().as_slice(),
        [UiAction::Trigger { payload: Some(value), seat, .. }] if value.as_i64() == Some(42) && *seat == first
    ));

    assert!(tree.trigger_for_seat(button, &EventKind::Click, ChangeSource::Programmatic, first));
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
    assert!(tree.trigger_for_seat(
        button,
        &EventKind::Click,
        ChangeSource::Programmatic,
        second
    ));
    tree.disconnect_gamepad_seat(second);
    observe(&mut tree, second, ActiveInputDevice::Gamepad);
    assert!(
        store
            .publish_frame(&mut tree, [&mut mount])
            .unwrap()
            .actions
            .is_empty()
    );
    assert_eq!(find_button(&tree, &mount), button);
    assert!(tree.trigger_for_seat(
        button,
        &EventKind::Click,
        ChangeSource::Programmatic,
        second
    ));
    assert!(matches!(
        store.publish_frame(&mut tree, [&mut mount]).unwrap().into_actions().collect::<Vec<_>>().as_slice(),
        [UiAction::Trigger { payload: Some(value), seat, .. }] if value.as_i64() == Some(42) && *seat == second
    ));
}

#[test]
fn projected_write_rekeys_a_separate_loop_with_a_static_body() {
    let editor_program = compiled(
        r#"@fret(1)
struct Row { id: Int; label: String }
extern rows: List<Row> = "rows"
export component Main() {
    col &list { for row in rows key row.id { text(row.label) } }
}
"#,
    );
    let watcher_program = compiled(
        r#"@fret(1)
struct Row { id: Int; label: String }
extern rows: List<Row> = "rows"
export component Main() {
    col &list { for row in rows key row.label { frame(opacity: 0.5) } }
}
"#,
    );
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let list = store.path("rows");
    let row = |id: i64, label: &str| {
        UiValue::Object(Arc::new(
            [("id".into(), id.into()), ("label".into(), label.into())].into(),
        ))
    };
    assert!(store.set(list, vec![row(1, "old"), row(2, "stable")].into()));
    let mut editor = editor_program
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    let mut watcher = watcher_program
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    let editor_list = editor.named_node("list").unwrap();
    let watcher_list = watcher.named_node("list").unwrap();
    let writer = tree.children(editor_list)[0];
    let [old, stable] = <[NodeId; 2]>::try_from(tree.children(watcher_list)).unwrap();
    let old_occupant = tree.occupant_id(old).unwrap();
    let label = store
        .project_row(list, "id", &ValueKey::I64(1), 0, "label")
        .unwrap();

    assert!(store.set(label, "new".into()));
    store
        .publish_frame(&mut tree, [&mut editor, &mut watcher])
        .unwrap();
    let [new, survivor] = <[NodeId; 2]>::try_from(tree.children(watcher_list)).unwrap();
    assert_ne!(tree.occupant_id(new), Some(old_occupant));
    assert!(!old_occupant.is_live_in(&tree));
    assert_eq!(survivor, stable);
    assert_eq!(tree.children(editor_list)[0], writer);
    assert_eq!(text(&tree, writer), "new");
}

#[test]
fn inactive_branch_input_roles_are_checked_at_mount_and_reload() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let source = r#"@fret(1)
export component Main() {
    text &live("live")
    if false { row @input_seat(.missing) }
}
"#;
    let error = compiled(source)
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap_err();
    assert!(
        error.to_string().contains("unknown input seat role"),
        "{error}"
    );
    let mut mount = compiled("@fret(1)\nexport component Main() { text &live(\"live\") }")
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    let live = mount.named_node("live").unwrap();
    let error = patch_blueprint(
        &mut tree,
        &mut store,
        &mut mount,
        parse_blueprint(source).unwrap(),
    )
    .unwrap_err();
    assert!(
        error.to_string().contains("unknown input seat role"),
        "{error}"
    );
    assert_eq!(mount.named_node("live"), Some(live));
    assert_eq!(text(&tree, live), "live");
}

#[test]
fn a_faulted_action_argument_is_dropped_while_explicit_null_dispatches() {
    let source = r#"@fret(1)
action save(Number?)
extern readonly divisor: Int
export component Main() {
    button &fault { on click => emit save(1 / divisor) }
    button &literal { on click => emit save(null) }
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let divisor = store.path("divisor");
    assert!(store.set(divisor, 0_i64.into()));
    let mut mount = compiled(source)
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    for (handle, expected) in [("fault", vec![]), ("literal", vec![Some(UiValue::Null)])] {
        assert!(tree.trigger(
            mount.named_node(handle).unwrap(),
            &EventKind::Click,
            ChangeSource::Programmatic
        ));
        let batch = store.publish_frame(&mut tree, [&mut mount]).unwrap();
        let payloads: Vec<_> = batch
            .into_actions()
            .map(|action| {
                let UiAction::Trigger {
                    action, payload, ..
                } = action
                else {
                    panic!("{action:?}")
                };
                assert_eq!(store.action_interner().resolve(action), Some("save"));
                payload
            })
            .collect();
        assert_eq!(payloads, expected, "{handle}");
    }
}
