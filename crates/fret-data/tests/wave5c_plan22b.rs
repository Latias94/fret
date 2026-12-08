use std::sync::Arc;

use allocation_counter::measure;
use fret_core::{
    ChangeReason, ChangeSource, EditMode, EditPhase, NodeKind, NodeStyle, SeatId, TransactionId,
    UiAction, UiTree, layout::Length,
};
use fret_data::{
    DataStore, UiValue,
    expr::{CompiledExpr, EvalFault},
    parse_blueprint,
    patch::{
        CompiledModule, MountOptions, PinnedConstants, RowPoolTemplate, SchemaCompatPolicy,
        VirtualRowPool,
    },
    store::WriteSource,
};

fn compile(source: &str) -> Arc<CompiledModule> {
    parse_blueprint(source).unwrap().compile(&[]).unwrap()
}

#[test]
fn pinned_readonly_branches_keep_identity_and_do_not_follow_host_updates() {
    let program = compile(
        r#"@fret(1)
        extern readonly compact: Bool = "hud.compact"
        extern readonly mode: Int = "hud.mode"
        template Main {
            if (compact) { text("Pinned") { key: "caption" } } else { box { key: "wide" } }
            match (mode) {
                1 => { box { key: "compact-mode" } }
                _ => { box { key: "other-mode" } }
            }
        }"#,
    );
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let compact = store.path("hud.compact");
    let mode = store.path("hud.mode");
    assert!(store.set(compact, false.into()));
    assert!(store.set(mode, 2_i64.into()));
    let mut mount = MountOptions::default()
        .with_pinned_constants(PinnedConstants::from_iter([
            ("hud.compact", true.into()),
            ("hud.mode", 1_i64.into()),
        ]))
        .mount(&program, &mut tree, &mut store, "Main")
        .unwrap();
    let children = tree.children(mount.root()).to_vec();
    assert_eq!(tree.key(children[0]), Some("caption"));
    assert_eq!(tree.key(children[1]), Some("compact-mode"));
    assert!(store.set(compact, true.into()));
    assert!(store.set(mode, 3_i64.into()));
    store.flush_mounts(&mut tree, [&mut mount]).unwrap();
    assert_eq!(tree.children(mount.root()), children);
}

#[test]
fn patch_day_defaults_and_faults_are_local_to_the_old_mount() {
    let program = compile(
        r#"@fret(1)
        extern readonly gone: Int? = "old.nullable"
        extern readonly scale: Number = "old.scale"
        extern readonly counter: Int = "old.counter"
        template Main {
            text { key: "nullable"; value: f"{gone ?? 7}" }
            text { key: "scalar"; value: f"{scale}" }
            text { key: "fault"; value: f"{counter recover 11}" }
        }"#,
    );
    let host = compile(
        r#"@fret(1)
        extern readonly added: Bool = "new.feature"
        action extra() = "new.action"
        template Main { box }"#,
    );
    let policy = SchemaCompatPolicy::new(host)
        .with_default("old.scale", UiValue::F64(2.0))
        .with_fault("old.counter", EvalFault::NonFinite);
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = MountOptions::default()
        .with_schema_compat(policy)
        .mount(&program, &mut tree, &mut store, "Main")
        .unwrap();
    let children = tree.children(mount.root());
    for (&node, expected) in children.iter().zip(["7", "2", "11"]) {
        assert_eq!(
            mount.active_prop(&store, node, "value"),
            Some(expected.into())
        );
    }
    assert_eq!(mount.schema_compat_warnings().len(), 3);
    assert!(store.find_path("old.counter").is_none());
}

#[test]
fn patch_day_rejects_incompatible_types_and_removal_of_a_writer() {
    for old in [
        "extern readonly value: Int = \"model.value\"",
        "extern value: Int = \"model.value\"",
    ] {
        let program = compile(&format!(
            "@fret(1)\n{old}\ntemplate Main {{ text {{ value: f\"{{value}}\" }} }}"
        ));
        let host = compile(if old.contains("readonly") {
            "@fret(1)\nextern readonly value: String = \"model.value\"\ntemplate Main { box }"
        } else {
            "@fret(1)\ntemplate Main { box }"
        });
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let result = MountOptions::default()
            .with_schema_compat(
                SchemaCompatPolicy::new(host).with_default("model.value", 5_i64.into()),
            )
            .mount(&program, &mut tree, &mut store, "Main");
        assert!(result.is_err());
        assert!(tree.is_empty());
    }
}

#[test]
fn patch_day_number_defaults_require_the_same_storage_kind() {
    let program = compile(
        r#"@fret(1)
        extern readonly scale: Number
        template Main { box { width: scale * 1px } }
        "#,
    );
    let host = compile("@fret(1)\ntemplate Main { box }");
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    for default in [UiValue::Null, 2_i64.into()] {
        let admission = MountOptions::default().with_schema_compat(
            SchemaCompatPolicy::new(Arc::clone(&host)).with_default("scale", default),
        );
        assert!(
            admission
                .mount(&program, &mut tree, &mut store, "Main")
                .is_err()
        );
    }
    assert!(tree.is_empty());
    assert!(store.find_path("scale").is_none());
}

#[test]
fn ingress_crosses_bitset_words_and_carries_attribution_across_ranks() {
    let mut store = DataStore::new();
    let source = store.path("telemetry.source");
    let output = store.path("telemetry.final");
    let peers: Vec<_> = (0..130)
        .map(|i| store.path(&format!("telemetry.peer{i}")))
        .collect();
    let last = *peers.last().unwrap();
    store
        .replace_computed(
            std::iter::once((output, Some(CompiledExpr::Direct(last)))).chain(
                peers
                    .iter()
                    .map(|&path| (path, Some(CompiledExpr::Direct(source)))),
            ),
        )
        .unwrap();
    let mut tree = UiTree::new();
    store.flush(&mut tree);
    store.set_write_attribution_enabled(true);
    let queue = store.enable_ingress();
    std::thread::spawn(move || {
        queue.submit(source, 9_i64.into());
        queue.submit(source, 11_i64.into());
    })
    .join()
    .unwrap();
    assert!(store.has_pending_publication(&tree));
    let publication = store.publish_frame(&mut tree, []).unwrap();
    assert!(!store.has_pending_ingress());
    for path in peers.into_iter().chain([output]) {
        assert_eq!(store.get(path), Some(&11_i64.into()));
        let cause = store.write_attribution(path).unwrap();
        assert_eq!(cause.source, WriteSource::Ingress);
        assert_eq!(cause.epoch, Some(publication.id));
        assert_eq!(cause.root, source);
        assert_eq!(
            cause.caused_by,
            Some(if path == output { last } else { source })
        );
        assert_eq!(Some(cause.revision), store.revision(path));
    }
    assert_eq!(store.flush(&mut tree).derived_evaluated, 0);
}

#[test]
fn rejected_ingress_retains_the_source_batch_without_releasing_attribution() {
    let program = compile(
        r#"@fret(1)
    extern readonly show: Bool
    template Main { if (show) { box {} } }
    "#,
    );
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let show = store.path("show");
    assert!(store.set(show, false.into()));
    let mut mount = program
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    store.set_write_attribution_enabled(true);
    let queue = store.enable_ingress();
    queue.submit(show, true.into());
    let revision = store.value_revision();
    assert!(store.publish_frame(&mut tree, []).is_err());
    assert!(store.has_pending_ingress());
    assert_eq!(store.value_revision(), revision);
    assert_eq!(store.get(show), Some(&false.into()));
    assert!(store.write_attribution(show).is_none());
    assert!(tree.children(mount.root()).is_empty());
    store.publish_frame(&mut tree, [&mut mount]).unwrap();
    assert_eq!(tree.children(mount.root()).len(), 1);
    assert_eq!(
        store.write_attribution(show).unwrap().source,
        WriteSource::Ingress
    );
}

#[test]
fn formatted_slot_reuses_storage_on_warm_writes() {
    let mut store = DataStore::new();
    let counter = store.key::<i64>("telemetry.counter");
    let label = store.key::<String>("telemetry.label");
    let decorated = store.key::<String>("telemetry.decorated");
    let expr = CompiledExpr::compile_template(
        r#"f"Telemetry counter (simulation): {counter:.2}""#,
        |_| counter.id(),
    )
    .unwrap();
    let prefix = CompiledExpr::compile_template(r#"f"Frame {label}""#, |_| label.id()).unwrap();
    let mut tree = UiTree::new();
    assert!(store.set_typed(counter, 100_000));
    store
        .replace_computed([(label.id(), Some(expr)), (decorated.id(), Some(prefix))])
        .unwrap();
    store.flush(&mut tree);
    let allocs = measure(|| {
        for value in 100_001..100_065 {
            assert!(store.set_typed(counter, value));
            assert_eq!(store.flush(&mut tree).derived_evaluated, 2);
            assert!(store.get_typed_ref(decorated).unwrap().ends_with(".00"));
        }
    });
    assert_eq!(allocs.bytes_total, 0);
    assert_eq!(
        store.get(label.id()).and_then(UiValue::as_str),
        Some("Telemetry counter (simulation): 100064.00")
    );
}

#[test]
fn trusted_scalar_flush_preserves_identity_and_updates_layout() {
    let program = compile(
        r#"@fret(1)
    extern readonly extent: Number
    template Main { box { width: extent * 1px } }
    "#,
    );
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let extent = store.key::<f64>("extent");
    assert!(store.set_typed(extent, 20.0));
    let mut mount = program
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    let node = tree.children(mount.root())[0];
    let occupant = tree.occupant_id(node);
    assert!(store.set_typed(extent, 48.0));
    assert_eq!(
        mount.flush(&mut tree, &mut store).unwrap().bindings_patched,
        1
    );
    assert_eq!(tree.style(node).unwrap().width, Length::Px(48.0));
    assert_eq!(tree.occupant_id(node), occupant);
    let allocs = measure(|| {
        for width in 49..113 {
            assert!(store.set_typed(extent, f64::from(width)));
            store.flush_mounts(&mut tree, [&mut mount]).unwrap();
        }
    });
    assert_eq!(allocs.bytes_total, 0);
    assert_eq!(tree.style(node).unwrap().width, Length::Px(112.0));
    assert_eq!(tree.occupant_id(node), occupant);
}

#[test]
fn live_scalar_drag_updates_local_layout_and_cancel_restores_the_baseline() {
    let program = compile(
        r#"@fret(1)
    template Main {
        state extent: Number = 20.0
        box { width: extent * 1px }
    }
    "#,
    );
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = program
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    let node = tree.children(mount.root())[0];
    let occupant = tree.occupant_id(node);
    let surface = tree.surface_origin(mount.root());
    let path = mount.local_path(mount.root_instance(), "extent").unwrap();
    let edit = |phase, width| UiAction::SetPath {
        source: node,
        surface,
        seat: SeatId::PRIMARY,
        tx: TransactionId(1),
        path,
        channel: None,
        mode: EditMode::Absolute(UiValue::F64(width)),
        phase,
        reason: ChangeReason::Drag,
        source_kind: ChangeSource::Mouse,
    };
    tree.emit_action(edit(EditPhase::Begin, 20.0));
    assert!(
        store
            .publish_frame(&mut tree, [&mut mount])
            .unwrap()
            .actions
            .is_empty()
    );
    tree.emit_action(edit(EditPhase::Live, 21.0));
    store.publish_frame(&mut tree, [&mut mount]).unwrap();
    let allocs = measure(|| {
        for width in 22..=60 {
            tree.emit_action(edit(EditPhase::Live, f64::from(width)));
            assert!(
                store
                    .publish_frame(&mut tree, [&mut mount])
                    .unwrap()
                    .actions
                    .is_empty()
            );
            assert_eq!(tree.style(node).unwrap().width, Length::Px(width as f32));
            assert_eq!(tree.occupant_id(node), occupant);
        }
    });
    assert_eq!(allocs.bytes_total, 0, "{allocs:?}");
    tree.emit_action(edit(EditPhase::Cancel, 60.0));
    store.publish_frame(&mut tree, [&mut mount]).unwrap();
    assert_eq!(tree.style(node).unwrap().width, Length::Px(20.0));
    assert_eq!(tree.occupant_id(node), occupant);
}

#[test]
fn repeated_static_rows_keep_cascade_provenance_and_keyed_identity() {
    let program = compile(
        r#"@fret(1)
    style (.cell) { width: 10px; height: 12px }
    style (box.cell) { width: 24px }
    template Main {
        for row in (rows) key (row.self) {
            box { class: "cell"; text { value: "Ready" } }
        }
    }
    "#,
    );
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let rows = store.path("rows");
    let list = |keys: &[i64]| UiValue::List(keys.iter().copied().map(UiValue::from).collect());
    assert!(store.set(rows, list(&[1, 2, 3, 4])));
    let mut mount = program
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    let ids = tree.children(mount.root()).to_vec();
    let cascade = mount.cascade_trace(&tree, &store, ids[0]);
    assert!(!cascade.is_empty());
    for &row in &ids {
        assert_eq!(tree.style(row).unwrap().width, Length::Px(24.0));
        assert_eq!(tree.style(row).unwrap().height, Length::Px(12.0));
        let text = tree.children(row)[0];
        assert_eq!(
            mount.active_prop(&store, text, "value"),
            Some("Ready".into())
        );
        assert_eq!(mount.cascade_trace(&tree, &store, row), cascade);
    }
    assert!(store.set(rows, list(&[4, 1, 3, 2])));
    store.flush_mounts(&mut tree, [&mut mount]).unwrap();
    assert_eq!(
        tree.children(mount.root()),
        [ids[3], ids[0], ids[2], ids[1]]
    );
}

#[test]
fn mixed_row_templates_reuse_only_their_own_slots_and_retire_old_leases() {
    let program = compile(
        r#"@fret(1)
        template Header { text { value: "Heading" } }
        template Row { box { text { value: "Content" } } }
    "#,
    );
    let mut tree = UiTree::new();
    let container = tree.spawn(NodeKind::Box, NodeStyle::default());
    let mut store = DataStore::new();
    let mut pool = VirtualRowPool::new_heterogeneous(
        program,
        [
            RowPoolTemplate::new("Header", 1, std::iter::empty::<&str>()),
            RowPoolTemplate::new("Row", 2, std::iter::empty::<&str>()),
        ],
    )
    .unwrap();
    pool.reconcile_templated(
        &mut tree,
        &mut store,
        container,
        [(1, "Header", &[][..]), (2, "Row", &[][..])],
    )
    .unwrap();
    let old_header = pool.slot_token(&1).unwrap();
    let old_row = pool.slot_token(&2).unwrap();
    pool.reconcile_templated(
        &mut tree,
        &mut store,
        container,
        [(1, "Row", &[][..]), (3, "Header", &[][..])],
    )
    .unwrap();
    assert_eq!(pool.resident_slots(), 2);
    assert!(!pool.accepts_slot_token_in(&tree, old_header));
    assert!(!pool.accepts_slot_token_in(&tree, old_row));
    assert_eq!(
        pool.slot_token(&1).unwrap().occupant().node,
        old_row.occupant().node
    );
    assert_eq!(
        pool.slot_token(&3).unwrap().occupant().node,
        old_header.occupant().node
    );
    assert_eq!(
        tree.children(container),
        [old_row.occupant().node, old_header.occupant().node]
    );
}
