use std::{
    ops::Range,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering::Relaxed},
    },
};

use fret_core::{
    ChangeReason, ChangeSource, CoreEditProposal, EditMode, EditPhase, EventKind, NodeKind, SeatId,
    TransactionId, UiAction, UiTree, WriterAuthority,
};
use fret_data::patch::{
    CompiledModule, CustomTagSpec, MountOptions, VirtualAdapterError, VirtualAdapterSnapshot,
    VirtualAdapters, VirtualAxis, VirtualAxisSize, VirtualAxisWindow, VirtualKeyOracle,
    VirtualRevision, VirtualRowSize, VirtualWindowItem, VirtualWindowSnapshot, patch_blueprint,
};
use fret_data::schema::{AdapterDescriptor, AdapterTopology, TagDescriptor, VirtualSourcePolicy};
use fret_data::{DataStore, UiValue, ValueKey, parse_blueprint};

fn descriptor(tag: &str, adapter: &str, topology: AdapterTopology) -> TagDescriptor {
    let mut result = CustomTagSpec::new("unused", &[]).descriptor("audit", 1, "audit.virtual");
    result.key = tag.into();
    result.adapters.push(AdapterDescriptor {
        id: adapter.into(),
        viewport: "root".into(),
        topology,
        capacity: 3,
        dimensions: 1,
        row_type: Some("Any".into()),
        cell_type: None,
        writable_fields: Default::default(),
        reset: "audit.reset".into(),
        lease: "audit.lease".into(),
    });
    result
}

fn rows_descriptor() -> TagDescriptor {
    descriptor("row_viewport", "rows", AdapterTopology::Fixed)
}

fn table_descriptor() -> TagDescriptor {
    let mut result = descriptor("data_table", "data-table", AdapterTopology::Bounded);
    result.virtual_source = Some(fret_data::schema::VirtualSourceDescriptor {
        slot: "row".into(),
        rows: "rows".into(),
    });
    result
}

const ROW_TAGS: &[CustomTagSpec] =
    &[CustomTagSpec::new("row_viewport", &[]).with_authoring_descriptor(rows_descriptor)];
const TABLE_TAGS: &[CustomTagSpec] = &[CustomTagSpec::new("data_table", &[])
    .with_virtual_source_policy(VirtualSourcePolicy::SlotThenRows {
        slot: "row",
        rows: "rows",
    })
    .with_authoring_descriptor(table_descriptor)];

fn cells_descriptor() -> TagDescriptor {
    let mut result = descriptor("cell_viewport", "cells", AdapterTopology::Fixed);
    let adapter = &mut result.adapters[0];
    adapter.dimensions = 2;
    adapter.capacity = 6;
    adapter.row_type = None;
    adapter.cell_type = Some("Int".into());
    result
}

const CELL_TAGS: &[CustomTagSpec] = &[
    CustomTagSpec::new("cell_viewport", &[]).with_authoring_descriptor(cells_descriptor),
    CustomTagSpec::new("row_viewport", &[]).with_authoring_descriptor(rows_descriptor),
];

const GRID: &str = r#"@fret(1)
template Main {
    cell_viewport @virtual(adapter: "cells", frozen-rows: 1, frozen-cols: 2) {
        for cell @virtual(adapter: "cells", rows: 2, cols: 3) {
            text("cell");
        }
    }
}
"#;

#[test]
fn two_axis_virtual_link_checks_frozen_axes_and_descriptor_capacity() {
    let program = parse_blueprint(GRID).unwrap().compile(CELL_TAGS).unwrap();
    let mut adapters = VirtualAdapters::default();
    adapters.insert("cells", snapshot(1, 1..2)).unwrap();
    let error = program
        .mount_with_virtual_adapters(
            &mut UiTree::new(),
            &mut DataStore::new(),
            "Main",
            MountOptions::default(),
            adapters,
        )
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("two-dimensional virtual adapter snapshots"),
        "{error}"
    );

    for (source, diagnostic) in [
        (GRID.replace(", frozen-rows: 1, frozen-cols: 2", ""), None),
        (
            GRID.replace("frozen-rows: 1", "frozen-rows: 3"),
            Some("frozen axes exceed"),
        ),
        (
            GRID.replace("frozen-cols: 2", "frozen-cols: 4"),
            Some("frozen axes exceed"),
        ),
        (
            GRID.replace("frozen-cols: 2", "frozen-cols: 4294967296"),
            Some("invalid virtual frozen-cols budget"),
        ),
        (
            GRID.replace("frozen-rows: 1", "frozen-rows: 7"),
            Some("frozen axes exceed the descriptor budget"),
        ),
        (
            GRID.replace("cols: 3", "cols: 4"),
            Some("descriptor budget"),
        ),
        (
            GRID.replace("rows: 2, cols: 3", "rows: 65536, cols: 65536"),
            Some("descriptor budget"),
        ),
        (
            GRID.replace("rows: 2, cols: 3", "capacity: 6"),
            Some("requires rows and cols"),
        ),
        (
            GRID.replace(
                "cell @virtual(adapter: \"cells\"",
                "cell @virtual(adapter: \"rows\"",
            ),
            Some("must use the same adapter"),
        ),
        (
            LOOP.replace("capacity: 3, overscan: 1", "rows: 1, cols: 3"),
            Some("requires capacity"),
        ),
        (
            LOOP.replace(
                "box &viewport",
                "row_viewport &viewport @virtual(adapter: \"rows\", frozen-rows: 0)",
            ),
            Some("frozen axes require a two-dimensional adapter"),
        ),
    ] {
        let result = parse_blueprint(&source).unwrap().compile(CELL_TAGS);
        if let Some(diagnostic) = diagnostic {
            let error = result.unwrap_err();
            assert!(error.message.contains(diagnostic), "{error}");
        } else {
            result.unwrap();
        }
    }
}

#[test]
fn two_axis_virtual_link_requires_a_declared_cell_type() {
    for descriptor in [
        (|| {
            let mut result = cells_descriptor();
            result.adapters[0].cell_type = Some("UnknownCell".into());
            result
        }) as fn() -> TagDescriptor,
        || {
            let mut result = cells_descriptor();
            result.adapters[0].cell_type = None;
            result.adapters[0].row_type = Some("Int".into());
            result
        },
        || {
            let mut result = cells_descriptor();
            result.adapters[0].row_type = Some("Int".into());
            result
        },
    ] {
        let tags = [CustomTagSpec::new("cell_viewport", &[]).with_authoring_descriptor(descriptor)];
        let error = parse_blueprint(GRID).unwrap().compile(&tags).unwrap_err();
        assert!(error.message.contains("invalid adapter"), "{error}");
    }
}

#[test]
fn grid_item_links_as_a_typed_cell_with_a_region_enum() {
    let source = GRID.replace(
        "text(\"cell\");",
        "Cell(item: cell, partition: cell.region);",
    ) + r#"
template Cell {
    param item: VirtualCell<Int>
    param partition: VirtualRegion
    text(f"{item.value}:{partition}");
}
"#;
    parse_blueprint(&source)
        .unwrap()
        .compile(CELL_TAGS)
        .unwrap();
    let wrong = source.replace("VirtualCell<Int>", "VirtualCell<String>");
    assert!(parse_blueprint(&wrong).unwrap().compile(CELL_TAGS).is_err());
}

fn snapshot(revision: u64, visible: Range<usize>) -> VirtualAdapterSnapshot {
    snapshot_for(1, revision, visible)
}

fn snapshot_for(generation: u64, revision: u64, visible: Range<usize>) -> VirtualAdapterSnapshot {
    VirtualAdapterSnapshot::new(
        generation,
        revision,
        LABELS
            .into_iter()
            .enumerate()
            .map(|(index, label)| (ValueKey::U64(index as u64), UiValue::from(label)))
            .collect(),
        visible,
        VirtualRowSize::Fixed(18.0),
    )
    .unwrap()
}

const LABELS: [&str; 4] = ["A", "B", "C", "D"];

#[derive(Debug)]
struct CountingOracle {
    revision: VirtualRevision,
    forward: AtomicUsize,
    reverse: AtomicUsize,
}

impl CountingOracle {
    fn calls(&self) -> (usize, usize) {
        (self.forward.load(Relaxed), self.reverse.load(Relaxed))
    }
}

impl VirtualKeyOracle for CountingOracle {
    fn revision(&self) -> VirtualRevision {
        self.revision
    }

    fn key_at(
        &self,
        revision: VirtualRevision,
        axis: VirtualAxis,
        index: usize,
    ) -> Result<Option<ValueKey>, VirtualAdapterError> {
        assert_eq!((revision, axis), (self.revision, VirtualAxis::Row));
        self.forward.fetch_add(1, Relaxed);
        Ok((index < LABELS.len()).then_some(ValueKey::U64(index as u64)))
    }

    fn index_of(
        &self,
        revision: VirtualRevision,
        axis: VirtualAxis,
        key: &ValueKey,
    ) -> Result<Option<usize>, VirtualAdapterError> {
        assert_eq!((revision, axis), (self.revision, VirtualAxis::Row));
        self.reverse.fetch_add(1, Relaxed);
        Ok((0..LABELS.len()).find(|&index| ValueKey::U64(index as u64) == *key))
    }
}

fn window_snapshot(
    generation: u64,
    revision: u64,
    visible: Range<usize>,
) -> (VirtualAdapterSnapshot, Arc<CountingOracle>) {
    let oracle = Arc::new(CountingOracle {
        revision: VirtualRevision {
            generation,
            revision,
        },
        forward: 0.into(),
        reverse: 0.into(),
    });
    let snapshot = VirtualWindowSnapshot::new(
        oracle.revision(),
        oracle.clone(),
        VirtualAxisWindow {
            count: LABELS.len(),
            visible,
            sticky: vec![],
            pinned: vec![],
            sizes: VirtualAxisSize::Fixed(18.0),
        },
        None,
        LABELS
            .into_iter()
            .enumerate()
            .map(|(row, label)| VirtualWindowItem {
                row,
                column: None,
                value: label.into(),
                fields: vec![],
            }),
    )
    .unwrap();
    (snapshot.into(), oracle)
}

const LOOP: &str = r#"@fret(1)
template Main {
    box &viewport {
        key: "viewport"
        for row, idx @virtual(adapter: "rows", capacity: 3, overscan: 1) {
            text(f"{idx}: {row}");
        }
    }
}
"#;

fn owned_loop() -> String {
    LOOP.replace(
        "box &viewport",
        "row_viewport &viewport @virtual(adapter: \"rows\")",
    )
}

#[test]
fn eager_and_revisioned_loops_trim_overscan_and_rollback_required_overflow() {
    let program = parse_blueprint(&owned_loop())
        .unwrap()
        .compile(ROW_TAGS)
        .unwrap();
    for make_snapshot in [
        snapshot_for as fn(u64, u64, Range<usize>) -> VirtualAdapterSnapshot,
        |generation, revision, visible| window_snapshot(generation, revision, visible).0,
    ] {
        check_window_updates(&program, make_snapshot);
    }
}

fn check_window_updates(
    program: &Arc<CompiledModule>,
    make_snapshot: impl Fn(u64, u64, Range<usize>) -> VirtualAdapterSnapshot,
) {
    let mut store = DataStore::new();
    let mut tree = UiTree::new();
    assert!(
        program
            .mount(&mut tree, &mut store, "Main", MountOptions::default())
            .is_err()
    );
    let mut inputs = VirtualAdapters::default();
    inputs.insert("rows", make_snapshot(1, 1, 1..2)).unwrap();
    let mut mounted = program
        .mount_with_virtual_adapters(
            &mut tree,
            &mut store,
            "Main",
            MountOptions::default(),
            inputs,
        )
        .unwrap();
    let viewport = tree.find_by_key(mounted.root(), "viewport").unwrap();
    let first = tree.children(viewport).to_vec();
    assert_eq!(first.len(), 3);
    let first_lease = mounted.virtual_row_lease(&tree, first[0]).unwrap();
    let surviving_lease = mounted.virtual_row_lease(&tree, first[1]).unwrap();
    assert_eq!(tree.kind(first[0]), Some(&NodeKind::Text("0: A".into())));
    assert_eq!(tree.kind(first[2]), Some(&NodeKind::Text("2: C".into())));

    mounted
        .set_virtual_adapter("rows", make_snapshot(1, 2, 1..3))
        .unwrap();
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.children(viewport), first);
    for (row, label) in first.iter().zip(["0: A", "1: B", "2: C"]) {
        assert_eq!(tree.kind(*row), Some(&NodeKind::Text(label.into())));
    }

    mounted
        .set_virtual_adapter("rows", make_snapshot(1, 3, 0..4))
        .unwrap();
    let error = mounted.flush(&mut tree, &mut store).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("virtual window exceeds capacity"),
        "{error}"
    );
    assert_eq!(tree.children(viewport), first);
    for (row, label) in first.iter().zip(["0: A", "1: B", "2: C"]) {
        assert_eq!(tree.kind(*row), Some(&NodeKind::Text(label.into())));
    }
    assert_eq!(
        mounted
            .virtual_viewport_snapshot(viewport)
            .unwrap()
            .revision(),
        2
    );
    assert!(mounted.accepts_virtual_row_lease(&tree, first_lease));
    assert!(mounted.accepts_virtual_row_lease(&tree, surviving_lease));

    mounted
        .set_virtual_adapter("rows", make_snapshot(1, 4, 2..3))
        .unwrap();
    mounted.flush(&mut tree, &mut store).unwrap();
    let next = tree.children(viewport);
    assert_eq!(next, &[first[1], first[2], first[0]]);
    assert_eq!(tree.kind(next[0]), Some(&NodeKind::Text("0: B".into())));
    assert_eq!(tree.kind(next[2]), Some(&NodeKind::Text("2: D".into())));
    assert!(!mounted.accepts_virtual_row_lease(&tree, first_lease));
    assert!(mounted.accepts_virtual_row_lease(&tree, surviving_lease));
    assert!(
        mounted
            .set_virtual_adapter("rows", make_snapshot(1, 2, 2..3))
            .is_err()
    );
    mounted
        .set_virtual_adapter("rows", make_snapshot(2, 1, 2..3))
        .unwrap();
    mounted.flush(&mut tree, &mut store).unwrap();
    assert!(tree.children(viewport).iter().all(|id| !first.contains(id)));
    assert!(!mounted.accepts_virtual_row_lease(&tree, surviving_lease));
}

#[test]
fn viewport_and_loop_share_key_verification_with_equal_or_distinct_budgets() {
    for (overscan, selected) in [(0, 2), (1, 3)] {
        let source = owned_loop()
            .replace("overscan: 1", &format!("overscan: {overscan}"))
            .replace(
                "key: \"viewport\"",
                "key: \"viewport\"\n        if (extra) { box {} }",
            )
            + "\nextern extra: Bool\n";
        let program = parse_blueprint(&source).unwrap().compile(ROW_TAGS).unwrap();
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let extra = store.path("extra");
        assert!(store.set(extra, false.into()));
        let mut inputs = VirtualAdapters::default();
        let (snapshot, oracle) = window_snapshot(1, 1, 1..3);
        inputs.insert("rows", snapshot).unwrap();
        let mut mounted = program
            .mount_with_virtual_adapters(
                &mut tree,
                &mut store,
                "Main",
                MountOptions::default(),
                inputs,
            )
            .unwrap();
        assert_eq!(oracle.calls(), (selected, selected), "overscan {overscan}");

        assert!(store.set(extra, true.into()));
        mounted.flush(&mut tree, &mut store).unwrap();
        assert_eq!(oracle.calls(), (2 * selected, 2 * selected));

        let (snapshot, next_oracle) = window_snapshot(1, 2, 1..3);
        mounted.set_virtual_adapter("rows", snapshot).unwrap();
        mounted.flush(&mut tree, &mut store).unwrap();
        assert_eq!(next_oracle.calls(), (selected, selected));
        assert_eq!(oracle.calls(), (2 * selected, 2 * selected));
    }
}

#[test]
fn a_declarative_row_lease_observes_core_retirement() {
    let program = parse_blueprint(LOOP).unwrap().compile(ROW_TAGS).unwrap();
    let mut store = DataStore::new();
    let mut tree = UiTree::new();
    let mut inputs = VirtualAdapters::default();
    inputs.insert("rows", snapshot(1, 0..1)).unwrap();
    let mount = program
        .mount_with_virtual_adapters(
            &mut tree,
            &mut store,
            "Main",
            MountOptions::default(),
            inputs,
        )
        .unwrap();
    let viewport = tree.find_by_key(mount.root(), "viewport").unwrap();
    let row = tree.children(viewport)[0];
    let lease = mount.virtual_row_lease(&tree, row).unwrap();
    assert_eq!(Some(lease.occupant()), tree.occupant_id(row));

    tree.retire_occupant(row).unwrap();

    assert_eq!(tree.parent(row), Some(viewport));
    assert!(!mount.accepts_virtual_row_lease(&tree, lease));
    assert!(mount.virtual_row_lease(&tree, row).is_none());
}

#[test]
fn publication_cancels_the_delivered_begin_and_suppresses_a_recycled_rows_actions() {
    let source = LOOP.replace(
        "text(f\"{idx}: {row}\");",
        "button { on click => emit selected(); }",
    ) + "\naction selected()\nextern host_value: Number\n";
    let program = parse_blueprint(&source).unwrap().compile(ROW_TAGS).unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let host_path = store.path("host_value");
    assert!(store.set(host_path, 4.0.into()));
    let mut inputs = VirtualAdapters::default();
    inputs.insert("rows", snapshot(1, 1..2)).unwrap();
    let mut mount = program
        .mount_with_virtual_adapters(
            &mut tree,
            &mut store,
            "Main",
            MountOptions::default(),
            inputs,
        )
        .unwrap();
    let viewport = tree.find_by_key(mount.root(), "viewport").unwrap();
    let row = tree.children(viewport)[0];
    let owner = tree.occupant_id(row).unwrap();
    let tx = TransactionId::allocate();
    let surface = tree.surface_origin(mount.root());
    let queue = |tree: &mut UiTree, tx, phase, delta| {
        let mut proposal = CoreEditProposal::relative(
            tx,
            phase,
            delta,
            ChangeReason::Drag,
            SeatId::PRIMARY,
            surface,
        )
        .with_occupant(owner);
        proposal.writer = Some(WriterAuthority::HostPath(host_path));
        assert!(tree.queue_path_proposal(
            owner,
            host_path,
            None,
            ChangeSource::Mouse,
            proposal,
            phase != EditPhase::Begin,
        ));
    };

    queue(&mut tree, tx, EditPhase::Begin, 0.0);
    let first = store.publish_frame(&mut tree, [&mut mount]).unwrap();
    assert_eq!(first.actions.len(), 1);
    assert_eq!(first.actions[0].edit_phase(), Some(EditPhase::Begin));

    queue(&mut tree, tx, EditPhase::Commit, 1.0);
    queue(&mut tree, TransactionId::allocate(), EditPhase::Commit, 2.0);
    assert!(tree.trigger(row, &EventKind::Click, ChangeSource::Mouse));
    mount
        .set_virtual_adapter("rows", snapshot(2, 2..3))
        .unwrap();
    let published = store.publish_frame(&mut tree, [&mut mount]).unwrap();
    let [cancel] = published.actions.as_slice() else {
        panic!("expected one Cancel: {published:?}");
    };
    assert!(
        matches!(cancel.action, UiAction::SetPath { source, tx: actual, phase: EditPhase::Cancel, mode: EditMode::RelativeDelta(delta), .. } if (source, actual, delta) == (row, tx, 0.0))
    );
    assert_eq!(cancel.occupant, Some(owner));
    assert_eq!(cancel.writer, Some(WriterAuthority::HostPath(host_path)));
    assert_eq!(cancel.edit_phase(), Some(EditPhase::Cancel));
    assert_ne!(tree.occupant_id(row), Some(owner));
    assert_eq!(tree.parent(row), Some(viewport));
    assert!(
        store
            .publish_frame(&mut tree, [&mut mount])
            .unwrap()
            .actions
            .is_empty()
    );
}

#[test]
fn virtual_loop_checks_descriptor_budget_topology_and_global_keys() {
    for (source, diagnostic) in [
        (
            LOOP.replace("\"rows\"", "\"unknown\""),
            "unknown virtual adapter",
        ),
        (
            LOOP.replace("capacity: 3", "capacity: 4"),
            "descriptor budget",
        ),
        (
            LOOP.replace("text(f\"{idx}: {row}\");", "if (idx == 0) { text(row); }"),
            "fixed virtual row cannot change topology",
        ),
        (
            LOOP.replace("text(f\"{idx}: {row}\");", "Row;")
                + "\ntemplate Row { if (true) { text(\"row\"); } }\n",
            "fixed virtual row cannot change topology",
        ),
    ] {
        let error = parse_blueprint(&source)
            .unwrap()
            .compile(ROW_TAGS)
            .unwrap_err();
        assert!(error.message.contains(diagnostic), "{error}");
    }
    assert!(
        VirtualAdapterSnapshot::new(
            1,
            1,
            vec![
                (ValueKey::U64(1), UiValue::Null),
                (ValueKey::U64(1), UiValue::Null)
            ],
            0..1,
            VirtualRowSize::Fixed(18.0),
        )
        .is_err()
    );
}

const TABLE: &str = r#"@fret(1)
struct TableRow { id: RowKey; label: String }
extern readonly supplied_rows: List<TableRow>? = "host.rows"
template DataTable {
    param rows: List<TableRow>? = null
    data_table &viewport @virtual(adapter: "data-table", when: rows == null && !has_slot("row")) {
        key: "viewport"
        slot row {
            for row in (rows) key (row.id) { text &entry { value: row.label; } }
        }
    }
}
"#;

fn table_source(call: &str) -> fret_data::UiBlueprint {
    parse_blueprint(&format!("{TABLE}\ntemplate Main {{ {call} }}")).unwrap()
}

fn eager_rows() -> UiValue {
    UiValue::List(Arc::from([UiValue::Object(Arc::new(
        [
            ("id".into(), "row".into()),
            ("label".into(), "Eager".into()),
        ]
        .into(),
    ))]))
}

#[test]
fn viewport_checks_the_exact_adapter_and_boolean_guard() {
    for (source, diagnostic) in [
        (
            TABLE.replace("data_table &viewport", "box &viewport"),
            "not registered for this viewport",
        ),
        (
            TABLE.replace("rows == null && !has_slot(\"row\")", "42"),
            "guard must be Boolean",
        ),
    ] {
        let error = parse_blueprint(&source)
            .unwrap()
            .compile(TABLE_TAGS)
            .unwrap_err();
        assert!(error.message.contains(diagnostic), "{error}");
    }
}

#[test]
fn table_handover_is_atomic_and_empty_authored_owners_mask_the_adapter() {
    let program = table_source("DataTable(rows: supplied_rows) { slot row {} }")
        .compile(TABLE_TAGS)
        .unwrap();
    let mut store = DataStore::new();
    let mut tree = UiTree::new();
    let rows = store.path("host.rows");
    assert!(store.set(rows, eager_rows()));
    let mut mounted = program
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    let viewport = tree.find_by_key(mounted.root(), "viewport").unwrap();
    assert!(tree.children(viewport).is_empty());
    assert!(!mounted.is_host_container(viewport));

    let eager = table_source("DataTable(rows: supplied_rows);");
    patch_blueprint(&mut tree, &mut store, &mut mounted, eager).unwrap();
    assert_eq!(tree.find_by_key(mounted.root(), "viewport"), Some(viewport));
    let entry = tree.children(viewport)[0];
    assert_eq!(tree.kind(entry), Some(&NodeKind::Text("Eager".into())));

    assert!(store.set(rows, UiValue::Null));
    assert!(mounted.flush(&mut tree, &mut store).is_err());
    assert_eq!(tree.children(viewport), &[entry]);
    assert!(mounted.is_live_node(entry));
    assert!(!mounted.is_host_container(viewport));

    mounted
        .set_virtual_adapter("data-table", snapshot(1, 0..2))
        .unwrap();
    mounted.flush(&mut tree, &mut store).unwrap();
    assert!(mounted.is_host_container(viewport));
    assert!(tree.kind(entry).is_none());
    assert_eq!(
        mounted
            .virtual_viewport_snapshot(viewport)
            .unwrap()
            .revision(),
        1
    );

    let hosted = tree.spawn(NodeKind::Box, Default::default());
    tree.append_child(viewport, hosted).unwrap();
    mounted
        .set_virtual_adapter("data-table", snapshot(2, 0..4))
        .unwrap();
    assert!(mounted.flush(&mut tree, &mut store).is_err());
    assert_eq!(tree.children(viewport), &[hosted]);
    assert_eq!(
        mounted
            .virtual_viewport_snapshot(viewport)
            .unwrap()
            .revision(),
        1
    );

    assert!(store.set(rows, UiValue::List(Arc::from([]))));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert!(tree.kind(hosted).is_none());
    assert!(tree.children(viewport).is_empty());
    assert!(mounted.virtual_viewport_snapshot(viewport).is_none());
    assert!(!mounted.is_host_container(viewport));
}

#[test]
fn authored_table_owners_gate_the_virtual_loop_itself() {
    let source = TABLE.replace(
        "key: \"viewport\"",
        r#"key: "viewport"
        for item @virtual(adapter: "data-table", capacity: 3) { text(item); }"#,
    ) + "\ntemplate Main { DataTable(rows: supplied_rows); }";
    let program = parse_blueprint(&source)
        .unwrap()
        .compile(TABLE_TAGS)
        .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let rows = store.path("host.rows");
    assert!(store.set(rows, UiValue::List(Arc::from([]))));
    let mut mounted = program
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    let viewport = tree.find_by_key(mounted.root(), "viewport").unwrap();
    assert!(tree.children(viewport).is_empty());

    mounted
        .set_virtual_adapter("data-table", snapshot(1, 0..1))
        .unwrap();
    assert!(store.set(rows, UiValue::Null));
    mounted.flush(&mut tree, &mut store).unwrap();
    let [virtual_row] = tree.children(viewport) else {
        panic!("expected the adapter's row");
    };
    assert_eq!(tree.kind(*virtual_row), Some(&NodeKind::Text("A".into())));
    let lease = mounted.virtual_row_lease(&tree, *virtual_row).unwrap();
    assert!(store.set(rows, eager_rows()));
    mounted.flush(&mut tree, &mut store).unwrap();
    let [authored_row] = tree.children(viewport) else {
        panic!("expected the authored row");
    };
    assert_eq!(
        tree.kind(*authored_row),
        Some(&NodeKind::Text("Eager".into()))
    );
    assert!(!mounted.accepts_virtual_row_lease(&tree, lease));
}
