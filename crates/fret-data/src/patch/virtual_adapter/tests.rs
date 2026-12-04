use super::window::{VirtualAxisSize, VirtualAxisWindow, VirtualKeyOracle, VirtualRevision};
use super::*;
use crate::patch::{CustomTagSpec, MountOptions};
use crate::{DataStore, parse_native_blueprint};
use fret_core::{NodeKind, UiTree};

#[derive(Debug)]
struct GridKeys {
    revision: VirtualRevision,
    swapped_rows: bool,
}

impl VirtualKeyOracle for GridKeys {
    fn revision(&self) -> VirtualRevision {
        self.revision
    }

    fn key_at(
        &self,
        _: VirtualRevision,
        axis: VirtualAxis,
        index: usize,
    ) -> Result<Option<ValueKey>, VirtualAdapterError> {
        let swap = if axis == VirtualAxis::Row && self.swapped_rows && index < 2 {
            1
        } else {
            0
        };
        let id = (index ^ swap) as u64;
        Ok(Some(match axis {
            VirtualAxis::Row => ValueKey::U64(100 + id),
            VirtualAxis::Column => ValueKey::I64(200 + id as i64),
        }))
    }

    fn index_of(
        &self,
        _: VirtualRevision,
        axis: VirtualAxis,
        key: &ValueKey,
    ) -> Result<Option<usize>, VirtualAdapterError> {
        let index = match (axis, key) {
            (VirtualAxis::Row, ValueKey::U64(key)) => key
                .checked_sub(100)
                .and_then(|index| usize::try_from(index).ok())
                .map(|index| {
                    if self.swapped_rows && index < 2 {
                        index ^ 1
                    } else {
                        index
                    }
                }),
            (VirtualAxis::Column, ValueKey::I64(key)) => key
                .checked_sub(200)
                .and_then(|index| usize::try_from(index).ok()),
            _ => None,
        };
        Ok(index)
    }
}

fn grid_descriptor() -> crate::schema::TagDescriptor {
    let mut result = CustomTagSpec::new("grid_viewport", &[]).descriptor("audit", 1, "audit.grid");
    result.adapters.push(AdapterDescriptor {
        id: "grid".into(),
        viewport: "root".into(),
        topology: AdapterTopology::Fixed,
        dimensions: 2,
        capacity: 4,
        row_type: None,
        cell_type: Some("Int".into()),
        writable_fields: Default::default(),
        reset: "reset".into(),
        lease: "lease".into(),
    });
    result
}

fn grid(revision: u64, columns: Range<usize>, bad_value: bool) -> VirtualWindowSnapshot {
    let version = VirtualRevision {
        generation: 1,
        revision,
    };
    let keys = Arc::new(GridKeys {
        revision: version,
        swapped_rows: revision != 1,
    });
    let axis = |visible| VirtualAxisWindow {
        count: 1_000_000,
        visible,
        sticky: vec![],
        pinned: vec![],
        sizes: VirtualAxisSize::Fixed(18.0),
    };
    VirtualWindowSnapshot::new(
        version,
        keys,
        axis(1..2),
        axis(columns).into(),
        (0..2).flat_map(|row| {
            [0, 2].into_iter().map(move |column| VirtualWindowItem {
                row,
                column: Some(column),
                value: if bad_value {
                    "wrong".into()
                } else {
                    UiValue::I64((row * 100 + column) as i64)
                },
                fields: vec![],
            })
        }),
    )
    .unwrap()
}

#[test]
fn grid_mount_uses_ordered_business_keys_and_frozen_regions() {
    let program = parse_native_blueprint(r#"@fret(1)
    template Main {
        grid_viewport @virtual(adapter: "grid", frozen-rows: 1, frozen-cols: 1) {
            key: "viewport"
            for cell, index @virtual(adapter: "grid", rows: 2, cols: 2) {
                text(f"{index}:{cell.row_key}/{cell.col_key}:{cell.row_index}/{cell.col_index}:{cell.region}:{cell.value}");
            }
        }
    }
    "#).unwrap().compile(&[CustomTagSpec::new("grid_viewport", &[]).with_authoring_descriptor(grid_descriptor)]).unwrap();
    let mut adapters = VirtualAdapters::default();
    adapters.insert("grid", grid(1, 2..3, false)).unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mounted = program
        .mount_with_virtual_adapters(
            &mut tree,
            &mut store,
            "Main",
            MountOptions::default(),
            adapters,
        )
        .unwrap();
    let viewport = tree.find_by_key(mounted.root(), "viewport").unwrap();
    let offscreen = VirtualItemKey::Cell {
        row: ValueKey::U64(100),
        column: ValueKey::I64(900_200),
    };
    let snapshot = mounted
        .virtual_viewport_snapshot(viewport)
        .unwrap()
        .as_window()
        .unwrap();
    assert_eq!(
        snapshot.item_indices(&offscreen).unwrap(),
        Some((0, Some(900_000)))
    );
    assert!(snapshot.item(0, Some(900_000)).is_none());
    let first = tree.children(viewport).to_vec();
    assert_eq!(
        first
            .iter()
            .map(|&id| mounted.virtual_cell_region(&tree, id))
            .collect::<Vec<_>>(),
        [
            VirtualRegion::Corner,
            VirtualRegion::ColumnHeader,
            VirtualRegion::RowHeader,
            VirtualRegion::Body
        ]
        .map(Some),
    );
    let lease = mounted.virtual_row_lease(&tree, first[0]).unwrap();
    let texts = |tree: &UiTree| {
        tree.children(viewport)
            .iter()
            .map(|&child| {
                let Some(NodeKind::Text(text)) = tree.kind(child) else {
                    panic!("expected cell text")
                };
                text.to_string()
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(
        texts(&tree),
        [
            "0:100/200:0/0:Corner:0",
            "1:100/202:0/2:ColumnHeader:2",
            "2:101/200:1/0:RowHeader:100",
            "3:101/202:1/2:Body:102",
        ]
    );
    mounted
        .set_virtual_adapter("grid", grid(2, 1..3, false))
        .unwrap();
    assert!(mounted.flush(&mut tree, &mut store).is_err());
    assert_eq!(tree.children(viewport), first);
    assert!(mounted.accepts_virtual_row_lease(&tree, lease));
    mounted
        .set_virtual_adapter("grid", grid(3, 2..3, true))
        .unwrap();
    assert!(mounted.flush(&mut tree, &mut store).is_err());
    assert_eq!(tree.children(viewport), first);
    mounted
        .set_virtual_adapter("grid", grid(4, 2..3, false))
        .unwrap();
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(
        tree.children(viewport),
        &first[2..]
            .iter()
            .chain(&first[..2])
            .copied()
            .collect::<Vec<_>>()
    );
    assert_eq!(texts(&tree)[2], "2:100/200:1/0:RowHeader:100");
    assert!(mounted.accepts_virtual_row_lease(&tree, lease));
    let snapshot = mounted
        .virtual_viewport_snapshot(viewport)
        .unwrap()
        .as_window()
        .unwrap();
    assert_eq!(
        snapshot.item_indices(&offscreen).unwrap(),
        Some((1, Some(900_000)))
    );
}

#[test]
fn deferred_drop_revalidates_both_virtual_occupants_across_surfaces() {
    use crate::GuardedVirtualDrop;
    use fret_core::{
        UiAction,
        input::{ChangeSource, DragKindId, DragPayload, DropDestination, DropZone, SurfaceOrigin},
    };

    let program = parse_native_blueprint(
        r#"@fret(1)
        template Main {
            bounded_viewport @virtual(adapter: "bounded") {
                key: "viewport"
                for row @virtual(adapter: "bounded", capacity: 1) { box; }
            }
        }"#,
    )
    .unwrap()
    .compile(&[
        CustomTagSpec::new("bounded_viewport", &[]).with_authoring_descriptor(rows_descriptor)
    ])
    .unwrap();
    let mount = || {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let mut adapters = VirtualAdapters::default();
        adapters.insert("bounded", write_row(1, 0, vec![])).unwrap();
        let mounted = program
            .mount_with_virtual_adapters(
                &mut tree,
                &mut store,
                "Main",
                MountOptions::default(),
                adapters,
            )
            .unwrap();
        let viewport = tree.find_by_key(mounted.root(), "viewport").unwrap();
        (tree, store, mounted, viewport)
    };
    let (mut source_tree, mut source_store, mut source_mount, source_viewport) = mount();
    let (mut target_tree, mut target_store, mut target_mount, target_viewport) = mount();
    let source = source_tree.children(source_viewport)[0];
    let target = target_tree.children(target_viewport)[0];
    let action = |source_tree: &UiTree, target_tree: &UiTree| UiAction::DragEnd {
        source,
        payload: DragPayload {
            kind: DragKindId(1),
            handles: Default::default(),
            effect: Default::default(),
            text: None,
        },
        source_kind: ChangeSource::Mouse,
        surface: SurfaceOrigin {
            tree: source_tree.id(),
            root: source_tree.interaction_root(source),
        },
        destination: DropDestination {
            surface: SurfaceOrigin {
                tree: target_tree.id(),
                root: target_tree.interaction_root(target),
            },
            target,
            target_identity: target_tree.semantics_id(target),
            zone: DropZone::Inside,
        },
    };
    let capture = |source_mount: &crate::patch::MountedBlueprint,
                   source_tree: &UiTree,
                   target_mount: &crate::patch::MountedBlueprint,
                   target_tree: &UiTree| {
        GuardedVirtualDrop::capture(
            action(source_tree, target_tree),
            (source_mount, source_tree),
            (target_mount, target_tree),
        )
        .unwrap()
    };
    let valid = capture(&source_mount, &source_tree, &target_mount, &target_tree);
    assert_eq!(
        valid.into_valid_action((&source_mount, &source_tree), (&target_mount, &target_tree)),
        Some(action(&source_tree, &target_tree)),
    );
    let stale_target = capture(&source_mount, &source_tree, &target_mount, &target_tree);
    target_mount
        .set_virtual_adapter("bounded", write_row(2, 1, vec![]))
        .unwrap();
    target_mount
        .flush(&mut target_tree, &mut target_store)
        .unwrap();
    assert_eq!(target_tree.children(target_viewport), &[target]);
    assert!(
        stale_target
            .into_valid_action((&source_mount, &source_tree), (&target_mount, &target_tree))
            .is_none()
    );

    let stale_source = capture(&source_mount, &source_tree, &target_mount, &target_tree);
    for (revision, row) in [(2, 1), (3, 0)] {
        source_mount
            .set_virtual_adapter("bounded", write_row(revision, row, vec![]))
            .unwrap();
        source_mount
            .flush(&mut source_tree, &mut source_store)
            .unwrap();
        assert_eq!(source_tree.children(source_viewport), &[source]);
    }
    assert!(
        stale_source
            .into_valid_action((&source_mount, &source_tree), (&target_mount, &target_tree))
            .is_none()
    );
}

#[test]
fn positioned_virtual_grid_clips_layout_and_hits_at_frozen_edges() {
    use crate::frame::SurfaceFrameInput;
    use fret_core::{NodeId, layout::ViewportMetrics, text::TextLayoutCache};
    use fret_render::Rect;

    let program = parse_native_blueprint(
        r#"@fret(1)
        template Main {
            grid_viewport @virtual(adapter: "grid", frozen-rows: 1, frozen-cols: 1) {
                key: "viewport"
                width: 25px
                height: 25px
                pointer-filter: "ignore-self"
                for cell @virtual(adapter: "grid", rows: 2, cols: 2) {
                    box {
                        inset: 5px
                        margin: 3px
                        width: 4px
                        height: 4px
                    }
                }
            }
        }
        "#,
    )
    .unwrap()
    .compile(&[CustomTagSpec::new("grid_viewport", &[]).with_authoring_descriptor(grid_descriptor)])
    .unwrap();
    let snapshot = |revision, column_offset| {
        grid(revision, 2..3, false)
            .with_grid_geometry([25.0, 25.0], [(1, -8.0)], [(2, column_offset)])
            .unwrap()
    };
    let mut adapters = VirtualAdapters::default();
    adapters.insert("grid", snapshot(1, -8.0)).unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mounted = program
        .mount_with_virtual_adapters(
            &mut tree,
            &mut store,
            "Main",
            MountOptions::default(),
            adapters,
        )
        .unwrap();
    let viewport = tree.find_by_key(mounted.root(), "viewport").unwrap();
    let frame =
        SurfaceFrameInput::new(mounted.root(), ViewportMetrics::new([40.0, 40.0]), 1.0, 0.0);
    let mut text = TextLayoutCache::new();
    frame.layout(&mut tree, &mut text);
    let [corner, column_header, row_header, body]: [NodeId; 4] =
        tree.children(viewport).try_into().unwrap();
    assert_eq!(tree.bounds(viewport), Some(Rect::new(0.0, 0.0, 25.0, 25.0)));
    for (node, [x, y]) in [
        (corner, [0.0, 0.0]),
        (column_header, [10.0, 0.0]),
        (row_header, [0.0, 10.0]),
        (body, [10.0, 10.0]),
    ] {
        assert_eq!(tree.bounds(node), Some(Rect::new(x, y, 18.0, 18.0)));
    }
    assert_eq!(tree.hit_test(viewport, [12.0, 12.0]), Some(corner));
    assert_eq!(tree.hit_test(viewport, [21.0, 12.0]), Some(column_header));
    assert_eq!(tree.hit_test(viewport, [12.0, 21.0]), Some(row_header));
    assert_eq!(tree.hit_test(viewport, [21.0, 21.0]), Some(body));
    assert_eq!(tree.hit_test(viewport, [26.0, 21.0]), None);
    assert_eq!(tree.hit_test(viewport, [21.0, 26.0]), None);

    let lease = mounted.virtual_row_lease(&tree, body).unwrap();
    let missing_offset = grid(2, 2..3, false)
        .with_grid_geometry([25.0, 25.0], [(1, -8.0)], [])
        .unwrap();
    mounted.set_virtual_adapter("grid", missing_offset).unwrap();
    assert!(mounted.flush(&mut tree, &mut store).is_err());
    assert_eq!(
        tree.children(viewport),
        [corner, column_header, row_header, body]
    );
    assert_eq!(tree.hit_test(viewport, [21.0, 21.0]), Some(body));
    assert!(mounted.accepts_virtual_row_lease(&tree, lease));

    mounted
        .set_virtual_adapter("grid", snapshot(3, -22.0))
        .unwrap();
    mounted.flush(&mut tree, &mut store).unwrap();
    frame.layout(&mut tree, &mut text);
    assert_eq!(
        tree.children(viewport),
        [row_header, body, corner, column_header]
    );
    assert_eq!(tree.hit_test(viewport, [12.0, 12.0]), Some(row_header));
    assert_eq!(tree.hit_test(viewport, [21.0, 12.0]), None);
    assert!(mounted.accepts_virtual_row_lease(&tree, lease));

    mounted
        .set_virtual_adapter("grid", snapshot(4, -8.0))
        .unwrap();
    mounted.flush(&mut tree, &mut store).unwrap();
    frame.layout(&mut tree, &mut text);
    assert_eq!(tree.hit_test(viewport, [21.0, 12.0]), Some(body));
    assert!(mounted.accepts_virtual_row_lease(&tree, lease));
}

fn rows_descriptor() -> crate::schema::TagDescriptor {
    let mut result =
        CustomTagSpec::new("bounded_viewport", &[]).descriptor("audit", 1, "audit.rows");
    result.adapters.push(AdapterDescriptor {
        id: "bounded".into(),
        viewport: "root".into(),
        topology: AdapterTopology::Bounded,
        dimensions: 1,
        capacity: 1,
        row_type: Some("WritableRow".into()),
        cell_type: None,
        writable_fields: ["label".into()].into(),
        reset: "audit.reset".into(),
        lease: "audit.lease".into(),
    });
    result.types.push(crate::schema::TypeDescriptor {
        id: "WritableRow".into(),
        codec: "record".into(),
        fields: vec![crate::schema::FieldDescriptor {
            key: "label".into(),
            kind: "String".into(),
            nullable: false,
            required: true,
            writable: true,
        }],
    });
    result
}

fn vector_rows_descriptor() -> crate::schema::TagDescriptor {
    let mut descriptor = rows_descriptor();
    descriptor.adapters[0].writable_fields = ["x".into()].into();
    descriptor.types[0].fields[0].key = "x".into();
    descriptor.types[0].fields[0].kind = "Number".into();
    descriptor
}

fn vector_cells_descriptor() -> crate::schema::TagDescriptor {
    let mut descriptor = vector_rows_descriptor();
    let adapter = &mut descriptor.adapters[0];
    adapter.dimensions = 2;
    adapter.cell_type = adapter.row_type.take();
    descriptor
}

fn row_window(
    revision: u64,
    visible: Range<usize>,
    items: impl IntoIterator<Item = VirtualWindowItem>,
) -> VirtualWindowSnapshot {
    let version = VirtualRevision {
        generation: 1,
        revision,
    };
    VirtualWindowSnapshot::new(
        version,
        Arc::new(GridKeys {
            revision: version,
            swapped_rows: false,
        }),
        VirtualAxisWindow {
            count: 3,
            visible,
            sticky: vec![],
            pinned: vec![],
            sizes: VirtualAxisSize::Fixed(18.0),
        },
        None,
        items,
    )
    .unwrap()
}

fn write_row(revision: u64, row: usize, fields: Vec<VirtualFieldSource>) -> VirtualWindowSnapshot {
    row_window(
        revision,
        row..row + 1,
        [VirtualWindowItem {
            row,
            column: None,
            value: UiValue::Object(Arc::new([("label".into(), "data".into())].into())),
            fields,
        }],
    )
}

#[test]
fn writable_row_scope_tracks_a_key_and_source_lifetime() {
    use crate::expr::PathAccess;
    use fret_core::{
        UiAction,
        input::{ChangeSource, CommitPolicy, EditMode, EditPhase, InputEvent, ValueEdit},
    };
    let program = parse_native_blueprint(
        r#"@fret(1)
    template Main {
        bounded_viewport @virtual(adapter: "bounded") {
            key: "viewport"
            for row @virtual(adapter: "bounded", capacity: 1) {
                text_input { value <=> row.label using enter; }
            }
        }
    }
    "#,
    )
    .unwrap()
    .compile(&[
        CustomTagSpec::new("bounded_viewport", &[]).with_authoring_descriptor(rows_descriptor)
    ])
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let a = store.path("rows.a.label");
    let b = store.path("rows.b.label");
    let new_a = store.path("rows.new-a.label");
    assert!(store.set(a, "first".into()));
    assert!(store.set(b, "second".into()));
    assert!(store.set(new_a, "new source".into()));
    let source = |store: &DataStore, path, generation| {
        VirtualFieldSource::new(store, "label", PathAccess::whole(path), generation).unwrap()
    };
    let mut inputs = VirtualAdapters::default();
    inputs
        .insert("bounded", write_row(1, 0, vec![source(&store, a, 1)]))
        .unwrap();
    let options = MountOptions {
        track_changes: true,
        ..Default::default()
    };
    let mut mounted = program
        .mount_with_virtual_adapters(&mut tree, &mut store, "Main", options, inputs)
        .unwrap();
    let viewport = tree.find_by_key(mounted.root(), "viewport").unwrap();
    let editor = tree.children(viewport)[0];
    let first = mounted
        .virtual_write_scope(&tree, &store, editor, a)
        .unwrap();
    assert_eq!(first.key(), &VirtualItemKey::Row(ValueKey::U64(100)));
    assert_eq!(first.source().generation(), 1);
    assert!(
        mounted
            .virtual_write_scope(&tree, &store, editor, b)
            .is_none()
    );
    let _ = mounted.take_delta(&mut store);
    assert!(tree.edit_bound_value(
        editor,
        "value",
        ValueEdit {
            mode: EditMode::Absolute("edited".into()),
            phase: EditPhase::Commit,
            trigger: CommitPolicy::Enter,
            source_kind: ChangeSource::Programmatic,
        }
    ));
    let action = store
        .drain_actions(&mut tree)
        .into_iter()
        .find(|action| {
            matches!(action, UiAction::SetPath { path, mode: EditMode::Absolute(value), .. }
            if *path == a && *value == UiValue::from("edited"))
        })
        .unwrap();
    assert_eq!(
        mounted.virtual_write_scope_for_action(&tree, &store, &action),
        Some(first.clone())
    );
    tree.set_focus(Some(editor));
    let _ = tree.dispatch(
        mounted.root(),
        InputEvent::ImePreedit {
            text: "draft".into(),
            selection_utf16: None,
        },
        Default::default(),
    );
    let draft = tree.text_edit(editor).unwrap().draft().to_owned();
    assert!(tree.marked_range_utf16(editor).is_some());
    assert!(store.set(a, "host refresh".into()));
    mounted
        .set_virtual_adapter("bounded", write_row(2, 0, vec![source(&store, a, 1)]))
        .unwrap();
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.children(viewport), &[editor]);
    assert!(mounted.accepts_virtual_write_scope(&tree, &store, editor, &first));
    assert!(mounted.accepts_virtual_write_action(&tree, &store, &action, &first));
    assert_eq!(tree.text_edit(editor).unwrap().draft(), draft);
    assert!(tree.marked_range_utf16(editor).is_some());
    assert!(
        !mounted
            .take_delta(&mut store)
            .sessions_reset
            .contains(&editor)
    );

    mounted
        .set_virtual_adapter("bounded", row_window(3, 0..2, []))
        .unwrap();
    assert!(mounted.hard_reset_state(&mut tree, &mut store).is_err());
    assert_eq!(tree.text_edit(editor).unwrap().draft(), draft);
    assert!(tree.marked_range_utf16(editor).is_some());
    assert!(mounted.take_delta(&mut store).sessions_reset.is_empty());

    mounted
        .set_virtual_adapter("bounded", write_row(4, 1, vec![source(&store, b, 1)]))
        .unwrap();
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.children(viewport), &[editor]);
    assert!(!mounted.accepts_virtual_write_scope(&tree, &store, editor, &first));
    assert!(!mounted.accepts_virtual_write_action(&tree, &store, &action, &first));
    assert!(tree.marked_range_utf16(editor).is_none());
    assert!(
        mounted
            .take_delta(&mut store)
            .sessions_reset
            .contains(&editor)
    );
    mounted
        .set_virtual_adapter("bounded", write_row(5, 0, vec![source(&store, a, 1)]))
        .unwrap();
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.children(viewport), &[editor]);
    assert!(!mounted.accepts_virtual_write_scope(&tree, &store, editor, &first));
    assert!(!mounted.accepts_virtual_write_action(&tree, &store, &action, &first));
    let returning = mounted
        .virtual_write_scope(&tree, &store, editor, a)
        .unwrap();
    assert_ne!(returning.lease(), first.lease());
    mounted
        .set_virtual_adapter("bounded", write_row(6, 0, vec![source(&store, new_a, 2)]))
        .unwrap();
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.children(viewport), &[editor]);
    assert!(!mounted.accepts_virtual_write_scope(&tree, &store, editor, &returning));
    assert_eq!(
        mounted
            .virtual_write_scope(&tree, &store, editor, new_a)
            .unwrap()
            .source()
            .generation(),
        2
    );
}

#[test]
fn deferred_row_write_keeps_the_verified_vector_channel() {
    check_deferred_virtual_write(false);
}

#[test]
fn deferred_cell_write_keeps_both_business_keys_and_the_verified_vector_channel() {
    check_deferred_virtual_write(true);
}

fn check_deferred_virtual_write(grid: bool) {
    use crate::expr::PathAccess;
    use fret_core::{
        UiAction,
        input::{ChangeSource, CommitPolicy, EditMode, EditPhase, ValueEdit},
        value::VectorChannel,
    };
    let row_source = r#"@fret(1)
    template Main {
        bounded_viewport @virtual(adapter: "bounded") {
            key: "viewport"
            for row @virtual(adapter: "bounded", capacity: 1) {
                text_input { value <=> row.x; }
            }
        }
    }
    "#;
    let cell_source = row_source
        .replace("capacity: 1", "rows: 1, cols: 1")
        .replace("row.x", "row.value.x");
    let (source, descriptor) = if grid {
        (cell_source.as_str(), vector_cells_descriptor as fn() -> _)
    } else {
        (row_source, vector_rows_descriptor as fn() -> _)
    };
    let program = parse_native_blueprint(source)
        .unwrap()
        .compile(&[
            CustomTagSpec::new("bounded_viewport", &[]).with_authoring_descriptor(descriptor)
        ])
        .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let vector = store.path("rows.a.position");
    let baseline = UiValue::Vec2([1.0, 2.0]);
    assert!(store.set(vector, baseline.clone()));
    let revision = VirtualRevision {
        generation: 1,
        revision: 1,
    };
    let target = PathAccess {
        base: vector,
        channel: Some(VectorChannel::X),
    };
    let axis = VirtualAxisWindow {
        count: 1,
        visible: 0..1,
        sticky: vec![],
        pinned: vec![],
        sizes: VirtualAxisSize::Fixed(18.0),
    };
    let snapshot = VirtualWindowSnapshot::new(
        revision,
        Arc::new(GridKeys {
            revision,
            swapped_rows: false,
        }),
        axis.clone(),
        grid.then_some(axis),
        [VirtualWindowItem {
            row: 0,
            column: grid.then_some(0),
            value: UiValue::Object(Arc::new([("x".into(), UiValue::F64(1.0))].into())),
            fields: vec![VirtualFieldSource::new(&store, "x", target, 1).unwrap()],
        }],
    )
    .unwrap();
    let mut inputs = VirtualAdapters::default();
    inputs.insert("bounded", snapshot).unwrap();
    let mounted = program
        .mount_with_virtual_adapters(
            &mut tree,
            &mut store,
            "Main",
            MountOptions::default(),
            inputs,
        )
        .unwrap();
    let viewport = tree.find_by_key(mounted.root(), "viewport").unwrap();
    let editor = tree.children(viewport)[0];
    assert!(tree.edit_bound_value(
        editor,
        "value",
        ValueEdit {
            mode: EditMode::Absolute(UiValue::F64(9.0)),
            phase: EditPhase::Commit,
            trigger: CommitPolicy::Change,
            source_kind: ChangeSource::Programmatic,
        }
    ));
    let [action]: [UiAction; 1] = store.drain_actions(&mut tree).try_into().unwrap();
    let scope = mounted
        .virtual_write_scope_for_action(&tree, &store, &action)
        .unwrap();
    let row = ValueKey::U64(100);
    let key = if grid {
        VirtualItemKey::Cell {
            row,
            column: ValueKey::I64(200),
        }
    } else {
        VirtualItemKey::Row(row)
    };
    assert_eq!(scope.key(), &key);
    assert_eq!(scope.source().target(), target);
    assert!(store.set(vector, UiValue::Vec2([1.0, 42.0])));
    assert!(mounted.accepts_virtual_write_action(&tree, &store, &action, &scope));
    let mut wrong_channel = action.clone();
    if let UiAction::SetPath { channel, .. } = &mut wrong_channel {
        *channel = Some(VectorChannel::Y);
    }
    assert!(!mounted.accepts_virtual_write_action(&tree, &store, &wrong_channel, &scope));
    let UiAction::SetPath {
        path,
        channel: Some(channel),
        mode,
        ..
    } = action
    else {
        panic!("expected a canonical channel write");
    };
    assert_eq!((path, channel), (vector, VectorChannel::X));
    assert_eq!(
        mode.apply_channel(channel, &baseline, store.get(vector).unwrap()),
        Some(UiValue::Vec2([9.0, 42.0]))
    );
}

fn reset_control() -> crate::schema::TagDescriptor {
    let mut descriptor =
        CustomTagSpec::new("audit_control", &[]).descriptor("audit", 1, "audit.control");
    descriptor.reset_contract = Some(crate::schema::ResetDescriptor {
        id: "audit.reset".into(),
        revoke: ["focus".into(), "input".into()].into(),
        restore: ["local".into()].into(),
    });
    descriptor
}

#[test]
fn bounded_nested_loop_checks_actual_length_before_recycle() {
    let source = r#"@fret(1)
    struct Item { id: RowKey; label: String }
    extern readonly items: List<Item> = "host.items"
    template Main {
        bounded_viewport @virtual(adapter: "bounded") {
            key: "viewport"
            for row @virtual(adapter: "bounded", capacity: 1) {
                audit_control {
                    for item in (items) key (item.id) @bounded(max: 2) { text(item.label); }
                }
            }
        }
    }
    "#;
    let tags = [
        CustomTagSpec::new("bounded_viewport", &[]).with_authoring_descriptor(rows_descriptor),
        CustomTagSpec::new("audit_control", &[]).with_authoring_descriptor(reset_control),
    ];
    let program = parse_native_blueprint(source)
        .unwrap()
        .compile(&tags)
        .unwrap();
    assert!(
        parse_native_blueprint(&source.replace(" @bounded(max: 2)", ""))
            .unwrap()
            .compile(&tags)
            .unwrap_err()
            .message
            .contains("expected @bounded")
    );
    let no_reset = [tags[0], CustomTagSpec::new("audit_control", &[])];
    assert!(
        parse_native_blueprint(source)
            .unwrap()
            .compile(&no_reset)
            .unwrap_err()
            .message
            .contains("reset contract")
    );
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let path = store.path("host.items");
    let items = |n| {
        UiValue::List(
            (0..n)
                .map(|index| {
                    UiValue::Object(Arc::new(
                        [
                            ("id".into(), UiValue::I64(index)),
                            ("label".into(), "nested".into()),
                        ]
                        .into(),
                    ))
                })
                .collect(),
        )
    };
    assert!(store.set(path, items(2)));
    let mut inputs = VirtualAdapters::default();
    inputs.insert("bounded", write_row(1, 0, vec![])).unwrap();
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
    let controller = tree.children(viewport)[0];
    let lease = mounted.virtual_row_lease(&tree, controller).unwrap();
    assert_eq!(tree.children(controller).len(), 2);
    assert!(store.set(path, items(3)));
    let error = mounted.flush(&mut tree, &mut store).unwrap_err();
    assert!(error.to_string().contains("exceeds its @bounded maximum"));
    assert_eq!(tree.children(controller).len(), 2);
    assert!(mounted.accepts_virtual_row_lease(&tree, lease));
}
