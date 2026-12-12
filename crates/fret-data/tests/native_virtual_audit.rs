use std::{
    ops::Range,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

use fret_core::{
    NodeId, NodeKind, UiTree,
    layout::{LayoutPass, ViewportMetrics},
};
use fret_data::{
    DataStore, UiValue, ValueKey, parse_blueprint,
    patch::{
        CustomTagSpec, MountOptions, MountedBlueprint, VirtualAdapterError, VirtualAdapterSnapshot,
        VirtualAdapters, VirtualAxis, VirtualAxisSize, VirtualAxisWindow, VirtualItemKey,
        VirtualKeyOracle, VirtualRevision, VirtualRowSize, VirtualWindowItem,
        VirtualWindowSnapshot,
    },
    runtime::{BundleError, BundleMountOptions, FretBundle, MountedBundle},
};

#[derive(Debug)]
struct Keys(VirtualRevision, Vec<u64>);

impl VirtualKeyOracle for Keys {
    fn revision(&self) -> VirtualRevision {
        self.0
    }

    fn key_at(
        &self,
        revision: VirtualRevision,
        axis: VirtualAxis,
        index: usize,
    ) -> Result<Option<ValueKey>, VirtualAdapterError> {
        assert_eq!((revision, axis), (self.0, VirtualAxis::Row));
        Ok(self.1.get(index).copied().map(ValueKey::U64))
    }

    fn index_of(
        &self,
        revision: VirtualRevision,
        axis: VirtualAxis,
        key: &ValueKey,
    ) -> Result<Option<usize>, VirtualAdapterError> {
        assert_eq!((revision, axis), (self.0, VirtualAxis::Row));
        Ok(self
            .1
            .iter()
            .position(|value| ValueKey::U64(*value) == *key))
    }
}

fn window(
    generation: u64,
    revision: u64,
    keys: Range<u64>,
    visible: Range<usize>,
    sticky: Vec<usize>,
    pinned: Vec<usize>,
) -> VirtualWindowSnapshot {
    let revision = VirtualRevision {
        generation,
        revision,
    };
    let keys: Vec<_> = keys.collect();
    let rows = VirtualAxisWindow {
        count: keys.len(),
        visible,
        sticky,
        pinned,
        sizes: VirtualAxisSize::Fixed(20.0),
    };
    let items = keys
        .iter()
        .enumerate()
        .map(|(row, &key)| VirtualWindowItem {
            row,
            column: None,
            value: UiValue::I64(i64::try_from(key).unwrap()),
            fields: vec![],
        });
    VirtualWindowSnapshot::new(
        revision,
        Arc::new(Keys(revision, keys.clone())),
        rows,
        None,
        items,
    )
    .unwrap()
}

fn mount(snapshot: VirtualWindowSnapshot) -> (UiTree, DataStore, MountedBlueprint) {
    let mut adapters = VirtualAdapters::default();
    adapters.insert("rows", snapshot).unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mounted = parse_blueprint(
        r#"@fret(1)
extern readonly rows: VirtualAdapter<Int>
export component Main() {
    native_viewport &viewport {
        for item, _index in @virtual(rows, extent: 20dp, capacity: 32, overscan: 0) {
            text(f"{item}")
        }
    }
}
"#,
    )
    .unwrap()
    .compile(&[CustomTagSpec::new("native_viewport", &[])])
    .unwrap()
    .mount_with_virtual_adapters(
        &mut tree,
        &mut store,
        "Main",
        MountOptions::default(),
        adapters,
    )
    .unwrap();
    (tree, store, mounted)
}

fn rows(tree: &UiTree, viewport: NodeId) -> Vec<(u64, NodeId)> {
    tree.children(viewport)
        .iter()
        .filter_map(|&id| Some((tree.text_content(id)?.as_str().parse().unwrap(), id)))
        .collect()
}

fn mount_binary_rows(
    source: &str,
    snapshot: impl Into<VirtualAdapterSnapshot>,
) -> (UiTree, DataStore, MountedBundle) {
    let bundle = FretBundle::compile_single_module(source).unwrap();
    let mut adapters = VirtualAdapters::default();
    adapters.insert("rows", snapshot).unwrap();
    let (mut tree, mut store) = (UiTree::new(), DataStore::new());
    let mounted = bundle
        .mount(
            "Main",
            &mut tree,
            &mut store,
            BundleMountOptions {
                virtual_adapters: Some(&adapters),
                ..Default::default()
            },
        )
        .unwrap();
    (tree, store, mounted)
}

#[derive(Debug)]
struct AdvancingKeys {
    current: Mutex<Keys>,
    reads: AtomicUsize,
}

impl VirtualKeyOracle for AdvancingKeys {
    fn revision(&self) -> VirtualRevision {
        self.current.lock().unwrap().revision()
    }

    fn key_at(
        &self,
        revision: VirtualRevision,
        axis: VirtualAxis,
        index: usize,
    ) -> Result<Option<ValueKey>, VirtualAdapterError> {
        self.reads.fetch_add(1, Ordering::Relaxed);
        self.current.lock().unwrap().key_at(revision, axis, index)
    }

    fn index_of(
        &self,
        revision: VirtualRevision,
        axis: VirtualAxis,
        key: &ValueKey,
    ) -> Result<Option<usize>, VirtualAdapterError> {
        self.reads.fetch_add(1, Ordering::Relaxed);
        self.current.lock().unwrap().index_of(revision, axis, key)
    }
}

fn sparse_rows(
    oracle: Arc<AdvancingKeys>,
    visible: Range<usize>,
    sticky: Vec<usize>,
    sizes: VirtualAxisSize,
) -> VirtualWindowSnapshot {
    let state = oracle.current.lock().unwrap();
    let items = visible
        .clone()
        .chain(
            sticky
                .iter()
                .copied()
                .filter(|index| !visible.contains(index)),
        )
        .map(|row| VirtualWindowItem {
            row,
            column: None,
            value: (state.1[row] as i64).into(),
            fields: vec![],
        })
        .collect::<Vec<_>>();
    let (revision, count) = (state.0, state.1.len());
    drop(state);
    VirtualWindowSnapshot::new(
        revision,
        oracle,
        VirtualAxisWindow {
            count,
            visible,
            sticky,
            pinned: vec![],
            sizes,
        },
        None,
        items,
    )
    .unwrap()
}

#[test]
fn focused_row_reclaims_overscan_but_yields_to_a_full_visible_window() {
    let (mut tree, mut store, mut mounted) = mount_binary_rows(
        r#"@fret(1)
extern readonly rows: VirtualAdapter<Int>
export component Main() {
    scroll_view &list(w: 120px, h: 20px) {
        for item in @virtual(rows, extent: 20px, capacity: 2, overscan: 1) {
            text_input(key: f"{item}", value: f"Row {item}")
        }
    }
}
"#,
        window(1, 1, 0..8, 0..1, vec![], vec![]),
    );
    let list = mounted.named_node("list").unwrap();
    let editor = tree.find_by_key(list, "0").unwrap();
    let first = tree.occupant_id(editor).unwrap();
    tree.layout(LayoutPass::new(ViewportMetrics::new([120.0, 20.0])));
    assert!(tree.set_focus_in(mounted.root(), editor));
    tree.set_text_authoritative(editor, "Unpublished edit")
        .unwrap();

    mounted
        .set_virtual_adapter(
            &mut tree,
            &mut store,
            "rows",
            window(1, 2, 0..8, 4..5, vec![], vec![]),
        )
        .unwrap();
    assert!(first.is_live_in(&tree));
    assert!(tree.find_by_key(list, "4").is_some());
    assert!(tree.find_by_key(list, "3").is_none());
    assert!(tree.find_by_key(list, "5").is_none());
    assert_eq!(tree.text_edit(editor).unwrap().draft(), "Unpublished edit");

    mounted
        .set_virtual_adapter(
            &mut tree,
            &mut store,
            "rows",
            window(1, 3, 0..8, 4..6, vec![], vec![]),
        )
        .unwrap();
    assert!(!first.is_live_in(&tree));
    assert!(tree.find_by_key(list, "0").is_none());
    let next = tree.find_by_key(list, "5").unwrap();
    assert_eq!(tree.text_edit(next).unwrap().draft(), "Row 5");
}

#[test]
fn staged_delete_and_reinsert_retires_the_pinned_composition() {
    use fret_core::InputEvent;

    let source = r#"@fret(1)
extern readonly rows: VirtualAdapter<Int>
export component Main() {
    scroll_view &list(w: 120px, h: 20px) {
        for item in @virtual(rows, extent: 20px, capacity: 2, overscan: 0) {
            text_input(key: f"{item}", value: f"Row {item}")
        }
    }
}
"#;
    let (mut tree, mut store) = (UiTree::new(), DataStore::new());
    let mut adapters = VirtualAdapters::default();
    adapters
        .insert("rows", window(1, 1, 10..16, 0..1, vec![], vec![]))
        .unwrap();
    let mut mounted = parse_blueprint(source)
        .unwrap()
        .compile(&[])
        .unwrap()
        .mount_with_virtual_adapters(
            &mut tree,
            &mut store,
            "Main",
            MountOptions::default(),
            adapters,
        )
        .unwrap();
    let list = mounted.named_node("list").unwrap();
    let editor = tree.find_by_key(list, "10").unwrap();
    let old = tree.occupant_id(editor).unwrap();
    let root = mounted.root();
    tree.layout(LayoutPass::new(ViewportMetrics::new([120.0, 20.0])));
    assert!(tree.set_focus_in(root, editor));
    assert!(
        tree.dispatch(
            root,
            InputEvent::ImePreedit {
                text: "draft".into(),
                selection_utf16: None
            },
            Default::default()
        )
        .consumed
    );
    mounted
        .set_virtual_adapter("rows", window(1, 2, 10..16, 1..2, vec![], vec![]))
        .unwrap();
    mounted.flush(&mut tree, &mut store).unwrap();
    assert!(old.is_live_in(&tree));
    assert!(tree.text_commit_is_ime(editor));

    mounted
        .set_virtual_adapter("rows", window(1, 3, 11..16, 0..1, vec![], vec![]))
        .unwrap();
    mounted
        .set_virtual_adapter("rows", window(1, 4, 10..16, 0..2, vec![], vec![]))
        .unwrap();
    assert!(old.is_live_in(&tree));
    mounted.flush(&mut tree, &mut store).unwrap();
    let recreated = tree.find_by_key(list, "10").unwrap();
    assert!(!old.is_live_in(&tree));
    assert!(!tree.text_commit_is_ime(recreated));
    assert_eq!(tree.text_edit(recreated).unwrap().draft(), "Row 10");
    assert_ne!(tree.focused(), Some(recreated));
}

#[test]
fn scrolled_sparse_window_uses_saved_keys_when_a_shared_oracle_advances() {
    let oracle = Arc::new(AdvancingKeys {
        current: Mutex::new(Keys(
            VirtualRevision {
                generation: 1,
                revision: 1,
            },
            (0..12).collect(),
        )),
        reads: AtomicUsize::new(0),
    });
    let snapshot = |visible| {
        sparse_rows(
            oracle.clone(),
            visible,
            vec![],
            VirtualAxisSize::Fixed(20.0),
        )
    };
    let (mut tree, mut store, mut mounted) = mount_binary_rows(
        r#"@fret(1)
extern readonly rows: VirtualAdapter<Int>
export component Main() {
    scroll_view &list(w: 120px, h: 30px) {
        for item in @virtual(rows, extent: 20px, capacity: 4, overscan: 0) { text(f"{item}") }
    }
}
"#,
        snapshot(2..6),
    );
    let list = mounted.named_node("list").unwrap();
    let layout = || LayoutPass::new(ViewportMetrics::new([120.0, 30.0]));
    tree.layout(layout());
    assert!(tree.set_scroll_offset(list, [0.0, 66.0]));
    mounted.flush(&mut tree, &mut store).unwrap();
    tree.layout(layout());
    let anchor = rows(&tree, list)[1].1;
    let y = tree.visual_bounds(anchor).unwrap().y;
    *oracle.current.lock().unwrap() = Keys(
        VirtualRevision {
            generation: 1,
            revision: 2,
        },
        [99].into_iter().chain(0..12).collect(),
    );
    mounted
        .set_virtual_adapter(&mut tree, &mut store, "rows", snapshot(3..7))
        .unwrap();
    tree.layout(layout());
    mounted.flush(&mut tree, &mut store).unwrap();
    tree.layout(layout());
    assert_eq!(rows(&tree, list)[1], (3, anchor));
    assert_eq!(tree.scroll_offset(list)[1], 86.0);
    assert_eq!(tree.visual_bounds(anchor).unwrap().y, y);
}

#[test]
fn structural_window_growth_publishes_pending_motion_preferences() {
    let (mut tree, mut store, mut mounted) = mount_binary_rows(
        r#"@fret(1)
extern readonly rows: VirtualAdapter<Int>
export component Main() {
    col {
        text &motion($env.prefers_reduced_motion ? "reduced" : "full")
        scroll_view &list(w: 120px, h: 40px) {
            for item in @virtual(rows, extent: 20px, capacity: 2, overscan: 0) { text(f"{item}") }
        }
    }
}
"#,
        window(1, 1, 0..2, 0..1, vec![], vec![]),
    );
    let list = mounted.named_node("list").unwrap();
    let motion = mounted.named_node("motion").unwrap();
    assert_eq!(tree.text_content(motion).unwrap().as_str(), "full");
    tree.set_reduced_motion(true);
    mounted
        .set_virtual_adapter(
            &mut tree,
            &mut store,
            "rows",
            window(1, 2, 0..2, 0..2, vec![], vec![]),
        )
        .unwrap();
    assert_eq!(rows(&tree, list).len(), 2);
    assert_eq!(mounted.named_node("motion"), Some(motion));
    assert_eq!(tree.text_content(motion).unwrap().as_str(), "reduced");
}

#[test]
fn sticky_band_restores_the_first_readable_row_with_its_new_height() {
    let oracle = Arc::new(AdvancingKeys {
        current: Mutex::new(Keys(
            VirtualRevision {
                generation: 1,
                revision: 1,
            },
            (0..10).collect(),
        )),
        reads: AtomicUsize::new(0),
    });
    let (mut tree, mut store, mut mounted) = mount_binary_rows(
        r#"@fret(1)
extern readonly rows: VirtualAdapter<Int>
export component Main() {
    scroll_view &list(w: 120px, h: 65px) {
        for item in @virtual(rows, capacity: 5, overscan: 0) { text(f"{item}") }
    }
}
"#,
        sparse_rows(oracle.clone(), 1..4, vec![0], VirtualAxisSize::Fixed(20.0)),
    );
    let list = mounted.named_node("list").unwrap();
    let layout = || LayoutPass::new(ViewportMetrics::new([120.0, 65.0]));
    tree.layout(layout());
    assert!(tree.set_scroll_offset(list, [0.0, 25.0]));
    mounted.flush(&mut tree, &mut store).unwrap();
    tree.layout(layout());
    let placed = rows(&tree, list);
    let (header, anchor) = (placed[0].1, placed[2].1);
    let relative = |tree: &UiTree| {
        let header = tree.visual_bounds(header).unwrap();
        tree.visual_bounds(anchor).unwrap().y - header.y - header.height
    };
    assert_eq!(relative(&tree), -5.0);

    *oracle.current.lock().unwrap() = Keys(
        VirtualRevision {
            generation: 1,
            revision: 2,
        },
        [0, 1, 99].into_iter().chain(2..10).collect(),
    );
    let sizes = VirtualAxisSize::Estimated {
        estimate: 20.0,
        measured: (0..11)
            .map(|row| (row, if row == 0 { 30.0 } else { 20.0 }))
            .collect(),
    };
    let next = sparse_rows(oracle, 1..5, vec![0], sizes);
    mounted
        .set_virtual_adapter(&mut tree, &mut store, "rows", next)
        .unwrap();
    tree.layout(layout());
    mounted.flush(&mut tree, &mut store).unwrap();
    tree.layout(layout());
    assert_eq!(tree.scroll_offset(list)[1], 45.0);
    assert_eq!(tree.visual_bounds(header).unwrap().height, 30.0);
    assert_eq!(relative(&tree), -5.0);
}

#[test]
fn changing_one_adapter_does_not_probe_the_unrelated_focused_window() {
    let bundle = FretBundle::compile_single_module(
        r#"@fret(1)
extern readonly other: VirtualAdapter<Int>
extern readonly rows: VirtualAdapter<Int>
export component Main() {
    col {
        scroll_view &list(w: 120px, h: 50px) {
            for item in @virtual(rows, extent: 20px, capacity: 4, overscan: 0) { text(f"{item}") }
        }
        scroll_view &editors(w: 120px, h: 50px) {
            for item in @virtual(other, extent: 20px, capacity: 4, overscan: 0) {
                row {
                    frame { text(f"{item}") }
                    text_input(key: f"{item}", value: "Editing")
                }
            }
        }
    }
}
"#,
    )
    .unwrap();
    let oracle = Arc::new(AdvancingKeys {
        current: Mutex::new(Keys(
            VirtualRevision {
                generation: 1,
                revision: 1,
            },
            (10..16).collect(),
        )),
        reads: AtomicUsize::new(0),
    });
    let mut adapters = VirtualAdapters::default();
    adapters
        .insert(
            "other",
            sparse_rows(oracle.clone(), 0..2, vec![], VirtualAxisSize::Fixed(20.0)),
        )
        .unwrap();
    adapters
        .insert("rows", window(1, 1, 0..6, 0..2, vec![], vec![]))
        .unwrap();
    let (mut tree, mut store) = (UiTree::new(), DataStore::new());
    let mut mounted = bundle
        .mount(
            "Main",
            &mut tree,
            &mut store,
            BundleMountOptions {
                virtual_adapters: Some(&adapters),
                ..Default::default()
            },
        )
        .unwrap();
    let editors = mounted.named_node("editors").unwrap();
    let editor = tree.find_by_key(editors, "10").unwrap();
    let old = tree.occupant_id(editor).unwrap();
    tree.layout(LayoutPass::new(ViewportMetrics::new([120.0, 100.0])));
    assert!(tree.set_focus_in(mounted.root(), editor));
    assert!(
        tree.dispatch(
            mounted.root(),
            fret_core::InputEvent::ImePreedit {
                text: "Draft".into(),
                selection_utf16: None
            },
            Default::default()
        )
        .consumed
    );
    mounted.flush(&mut tree, &mut store).unwrap();
    oracle.reads.store(0, Ordering::Relaxed);

    mounted
        .set_virtual_adapter(
            &mut tree,
            &mut store,
            "rows",
            window(1, 2, 0..6, 2..4, vec![], vec![]),
        )
        .unwrap();
    assert_eq!(oracle.reads.load(Ordering::Relaxed), 0);
    let list = mounted.named_node("list").unwrap();
    assert_eq!(
        rows(&tree, list)
            .iter()
            .map(|row| row.0)
            .collect::<Vec<_>>(),
        [2, 3]
    );
    assert!(old.is_live_in(&tree));
    assert_eq!(tree.focused(), Some(editor));
    assert!(tree.text_commit_is_ime(editor));
}

#[test]
fn estimated_window_does_no_work_during_layout_on_another_surface() {
    use fret_core::layout::{AxisSizing, Length, RootSizing};

    let oracle = Arc::new(AdvancingKeys {
        current: Mutex::new(Keys(
            VirtualRevision {
                generation: 1,
                revision: 1,
            },
            (0..10).collect(),
        )),
        reads: AtomicUsize::new(0),
    });
    let (mut tree, mut store, mut mounted) = mount_binary_rows(
        r#"@fret(1)
extern readonly rows: VirtualAdapter<Int>
export component Main() {
    scroll_view &list(w: 120px, h: 50px) {
        for item in @virtual(rows, capacity: 4, overscan: 0) {
            row(key: f"{item}", h: 25px)
        }
    }
}
"#,
        sparse_rows(
            oracle.clone(),
            2..6,
            vec![],
            VirtualAxisSize::Estimated {
                estimate: 20.0,
                measured: Default::default(),
            },
        ),
    );
    let list = mounted.named_node("list").unwrap();
    let root = mounted.root();
    let animated_root = tree.spawn(NodeKind::Box, Default::default());
    let child = tree
        .spawn_child(animated_root, NodeKind::Box, Default::default())
        .unwrap();
    let layout = |root| {
        LayoutPass::new(ViewportMetrics::new([120.0, 50.0])).for_root(root, RootSizing::Surface)
    };
    for _ in 0..3 {
        tree.layout(layout(root));
        mounted.flush(&mut tree, &mut store).unwrap();
    }
    assert_eq!(tree.scroll_limit(list)[1], 170.0);
    assert!(tree.set_scroll_offset(list, [0.0, 45.0]));
    tree.layout(layout(root));
    mounted.flush(&mut tree, &mut store).unwrap();
    let row = tree.find_by_key(list, "2").unwrap();
    let bounds = tree.local_bounds(row).unwrap();
    assert_eq!(bounds.height, 25.0);
    assert!(oracle.reads.swap(0, Ordering::Relaxed) > 0);
    let settled = tree.surface_geometry_revision(list);
    for height in [20.0, 25.0, 30.0] {
        tree.node_mut(child)
            .unwrap()
            .edit_style(|style| style.h = Some(AxisSizing::Fixed(Length::Px(height))))
            .unwrap();
        let global = tree.settled_layout_revision();
        tree.layout(layout(animated_root));
        assert_ne!(tree.settled_layout_revision(), global);
        assert_eq!(tree.surface_geometry_revision(list), settled);
        let allocation =
            allocation_counter::measure(|| mounted.flush(&mut tree, &mut store).unwrap());
        assert_eq!(allocation.bytes_total, 0, "{allocation:?}");
        assert_eq!(mounted.last_flush_node_count(), 0);
        assert_eq!(oracle.reads.load(Ordering::Relaxed), 0);
        assert_eq!(tree.local_bounds(row), Some(bounds));
    }
}

#[test]
fn measured_virtual_rows_restore_the_key_and_offset_after_prepend_and_growth() {
    let bundle = FretBundle::compile_single_module(
        r#"@fret(1)
extern readonly rows: VirtualAdapter<Int>
export component Main() {
    scroll_view &list(w: 120px, h: 50px) {
        for item in @virtual(rows, capacity: 8) { text(f"{item}") }
    }
}
"#,
    )
    .unwrap();
    let snapshot = |revision, keys: &[u64], visible, sizes: &[f32]| {
        VirtualAdapterSnapshot::new(
            1,
            revision,
            keys.iter()
                .map(|&key| (ValueKey::U64(key), (key as i64).into()))
                .collect(),
            visible,
            VirtualRowSize::Measured(Arc::from(sizes)),
        )
        .unwrap()
    };
    let sizes = [20.0, 30.0, 25.0, 60.0, 60.0, 40.0];
    let mut adapters = VirtualAdapters::default();
    adapters
        .insert("rows", snapshot(1, &[1, 2, 3, 4, 5, 6], 1..5, &sizes))
        .unwrap();
    let (mut tree, mut store) = (UiTree::new(), DataStore::new());
    let mut mount = bundle
        .mount(
            "Main",
            &mut tree,
            &mut store,
            BundleMountOptions {
                virtual_adapters: Some(&adapters),
                ..Default::default()
            },
        )
        .unwrap();
    let list = mount.named_node("list").unwrap();
    let original = rows(&tree, list);
    let third = original[1].1;
    let layout = || LayoutPass::new(ViewportMetrics::new([120.0, 50.0]));
    tree.layout(layout());
    assert_eq!(tree.scroll_limit(list), [0.0, 185.0]);
    assert!(tree.set_scroll_offset(list, [0.0, 57.0]));
    tree.layout(layout());
    let top = tree.visual_bounds(third).unwrap().y;
    let mut sizes = [15.0, 20.0, 30.0, 25.0, 60.0, 60.0, 40.0];
    for (revision, growth) in [(2, 0.0), (3, 26.0)] {
        sizes[1] += growth;
        mount
            .set_virtual_adapter(
                &mut tree,
                &mut store,
                "rows",
                snapshot(revision, &[0, 1, 2, 3, 4, 5, 6], 2..6, &sizes),
            )
            .unwrap();
        tree.layout(layout());
        mount.flush(&mut tree, &mut store).unwrap();
        tree.layout(layout());
        assert_eq!(rows(&tree, list), original);
        assert_eq!(tree.scroll_offset(list)[1], 72.0 + growth);
        assert_eq!(tree.visual_bounds(third).unwrap().y, top);
    }
}

#[test]
fn estimated_virtual_heights_remeasure_after_width_and_font_scale_change() {
    use fret_data::SurfaceEnvironment;

    let bundle = FretBundle::compile_single_module(
        r#"@fret(1)
extern readonly rows: VirtualAdapter<Int>
export component Main() {
    scroll_view &list(w: $view.w, h: 100px) {
        for item in @virtual(rows, capacity: 8) {
            row(key: f"{item}", h: $view.w < 150px ? 3rem : 2rem)
        }
    }
}
"#,
    )
    .unwrap();
    let revision = VirtualRevision {
        generation: 1,
        revision: 1,
    };
    let window = VirtualWindowSnapshot::new(
        revision,
        Arc::new(Keys(revision, (0..12).collect())),
        VirtualAxisWindow {
            count: 12,
            visible: 0..4,
            sticky: vec![],
            pinned: vec![],
            sizes: VirtualAxisSize::Estimated {
                estimate: 32.0,
                measured: [(0, 32.0)].into_iter().collect(),
            },
        },
        None,
        (0..4).map(|row| VirtualWindowItem {
            row,
            column: None,
            value: (row as i64).into(),
            fields: vec![],
        }),
    )
    .unwrap();
    let mut adapters = VirtualAdapters::default();
    adapters.insert("rows", window).unwrap();
    let (mut tree, mut store) = (UiTree::new(), DataStore::new());
    let environment = |width, scale| {
        SurfaceEnvironment::new(ViewportMetrics::new([width, 100.0]), 96.0, 1.0)
            .with_font_scale(scale)
    };
    let mut mount = bundle
        .mount(
            "Main",
            &mut tree,
            &mut store,
            BundleMountOptions {
                virtual_adapters: Some(&adapters),
                environment: Some(environment(180.0, 1.0)),
                ..Default::default()
            },
        )
        .unwrap();
    let list = mount.named_node("list").unwrap();
    let second = tree.find_by_key(list, "1").unwrap();
    for (width, scale, height) in [(180.0, 1.0, 32.0), (120.0, 1.0, 48.0), (120.0, 1.5, 72.0)] {
        let environment = environment(width, scale);
        mount.set_surface_environment(environment);
        for _ in 0..3 {
            mount.flush(&mut tree, &mut store).unwrap();
            tree.layout(LayoutPass::new(environment.viewport));
        }
        let bounds = tree.local_bounds(second).unwrap();
        assert_eq!((bounds.y, bounds.height), (height, height));
        assert_eq!(
            tree.scroll_limit(list)[1],
            4.0 * height + 8.0 * 32.0 - 100.0
        );
    }
}

#[test]
fn sticky_header_tracks_scroll_and_clips_the_scrolling_row_band() {
    let bundle = FretBundle::compile_single_module(
        r#"@fret(1)
extern readonly rows: VirtualAdapter<Int>
export component Main() {
    scroll_view &list(w: 120px, h: 50px) {
        for item in @virtual(rows, extent: 20px, capacity: 8) { text(f"{item}") }
    }
}
"#,
    )
    .unwrap();
    let mut adapters = VirtualAdapters::default();
    adapters
        .insert("rows", window(1, 1, 0..10, 2..5, vec![0], vec![7]))
        .unwrap();
    let (mut tree, mut store) = (UiTree::new(), DataStore::new());
    let mut mount = bundle
        .mount(
            "Main",
            &mut tree,
            &mut store,
            BundleMountOptions {
                virtual_adapters: Some(&adapters),
                ..Default::default()
            },
        )
        .unwrap();
    let list = mount.named_node("list").unwrap();
    let placed = rows(&tree, list);
    let [(0, header), (2, body), (3, _), (4, _), (7, pinned)] = placed[..] else {
        panic!("unexpected occupants: {placed:?}");
    };
    let layout = || LayoutPass::new(ViewportMetrics::new([120.0, 50.0]));
    tree.layout(layout());
    assert!(tree.set_scroll_offset(list, [0.0, 45.0]));
    mount.flush(&mut tree, &mut store).unwrap();
    tree.layout(layout());
    assert_eq!(tree.local_bounds(header).unwrap().y, 45.0);
    assert_eq!(
        tree.visual_bounds(header).unwrap().y,
        tree.visual_bounds(list).unwrap().y
    );
    assert_eq!(tree.local_bounds(pinned).unwrap().y, 140.0);
    assert!(tree.style(body).unwrap().clip_path.is_some());
    assert!(tree.style(header).unwrap().z_index > tree.style(body).unwrap().z_index);
    let quiet = allocation_counter::measure(|| mount.flush(&mut tree, &mut store).unwrap());
    assert_eq!(quiet.bytes_total, 0, "{quiet:?}");
}

#[derive(Debug)]
struct GridKeys(VirtualRevision);

impl VirtualKeyOracle for GridKeys {
    fn revision(&self) -> VirtualRevision {
        self.0
    }

    fn key_at(
        &self,
        revision: VirtualRevision,
        axis: VirtualAxis,
        index: usize,
    ) -> Result<Option<ValueKey>, VirtualAdapterError> {
        assert_eq!(revision, self.0);
        let base = if axis == VirtualAxis::Row { 100 } else { 200 };
        Ok((index < 10).then_some(ValueKey::U64(base + index as u64)))
    }

    fn index_of(
        &self,
        revision: VirtualRevision,
        axis: VirtualAxis,
        key: &ValueKey,
    ) -> Result<Option<usize>, VirtualAdapterError> {
        assert_eq!(revision, self.0);
        let base = if axis == VirtualAxis::Row { 100 } else { 200 };
        Ok(match key {
            ValueKey::U64(key) if (base..base + 10).contains(key) => Some((key - base) as usize),
            _ => None,
        })
    }
}

#[derive(Debug)]
struct GridKeyTable(VirtualRevision, [Vec<ValueKey>; 2]);

impl VirtualKeyOracle for GridKeyTable {
    fn revision(&self) -> VirtualRevision {
        self.0
    }

    fn key_at(
        &self,
        revision: VirtualRevision,
        axis: VirtualAxis,
        index: usize,
    ) -> Result<Option<ValueKey>, VirtualAdapterError> {
        assert_eq!(revision, self.0);
        Ok(self.1[usize::from(axis == VirtualAxis::Column)]
            .get(index)
            .cloned())
    }

    fn index_of(
        &self,
        revision: VirtualRevision,
        axis: VirtualAxis,
        key: &ValueKey,
    ) -> Result<Option<usize>, VirtualAdapterError> {
        assert_eq!(revision, self.0);
        Ok(self.1[usize::from(axis == VirtualAxis::Column)]
            .iter()
            .position(|candidate| candidate == key))
    }
}

fn grid_window(
    revision: u64,
    rows: Vec<ValueKey>,
    columns: Vec<ValueKey>,
    visible_rows: Range<usize>,
    visible_columns: Range<usize>,
) -> VirtualWindowSnapshot {
    let revision = VirtualRevision {
        generation: 1,
        revision,
    };
    let axis = |count, visible, size| VirtualAxisWindow {
        count,
        visible,
        sticky: vec![],
        pinned: vec![],
        sizes: VirtualAxisSize::Fixed(size),
    };
    let row_axis = axis(rows.len(), visible_rows, 20.0);
    let column_axis = axis(columns.len(), visible_columns, 40.0);
    let items = (0..rows.len())
        .flat_map(|row| {
            (0..columns.len()).map(move |column| VirtualWindowItem {
                row,
                column: Some(column),
                value: (100 * revision.revision as i64 + (row * 10 + column) as i64).into(),
                fields: vec![],
            })
        })
        .collect::<Vec<_>>();
    VirtualWindowSnapshot::new(
        revision,
        Arc::new(GridKeyTable(revision, [rows, columns])),
        row_axis,
        Some(column_axis),
        items,
    )
    .unwrap()
}

const POSITIONED_GRID: &str = r#"@fret(1)
extern readonly rows: VirtualAdapter<Int>
export component Main() {
    col &grid(w: 100px, h: 30px) {
        for cell in @virtual(rows, row_extent: 20px, col_extent: 40px, capacity: 2, rows: 1, cols: 2, overscan: 0) {
            text(f"{cell.value}", w: 12px, h: 8px)
        }
    }
}
"#;

fn positioned_grid_window(revision: u64, visible: Range<usize>) -> VirtualWindowSnapshot {
    grid_window(
        revision,
        vec![ValueKey::U64(0)],
        (10..13).map(ValueKey::U64).collect(),
        0..1,
        visible,
    )
}

#[test]
fn invalid_grid_geometry_leaves_the_binary_window_and_revision_live() {
    let initial = positioned_grid_window(1, 0..2)
        .with_grid_geometry([100.0, 30.0], [(0, 0.0)], [(0, 5.0), (1, 45.0)])
        .unwrap();
    let (mut tree, mut store, mut mounted) = mount_binary_rows(POSITIONED_GRID, initial);
    let grid = mounted.named_node("grid").unwrap();
    let layout = || LayoutPass::new(ViewportMetrics::new([100.0, 30.0]));
    tree.layout(layout());
    let initial_rows = rows(&tree, grid);
    let [(100, first), (101, second)] = initial_rows[..] else {
        panic!("unexpected grid: {initial_rows:?}");
    };
    let old = [first, second].map(|node| tree.occupant_id(node).unwrap());
    let bounds = [first, second].map(|node| tree.local_bounds(node).unwrap());
    let next = positioned_grid_window(2, 1..3);
    let bad = next
        .clone()
        .with_grid_geometry([100.0, 30.0], [(0, 0.0)], [(1, 5.0)])
        .unwrap();
    assert!(matches!(
        mounted.set_virtual_adapter(&mut tree, &mut store, "rows", bad),
        Err(BundleError::VirtualAdapter(
            VirtualAdapterError::InvalidGeometry
        ))
    ));
    tree.layout(layout());
    assert_eq!(rows(&tree, grid), initial_rows);
    assert!(old.iter().all(|occupant| occupant.is_live_in(&tree)));
    assert_eq!(
        [first, second].map(|node| tree.local_bounds(node).unwrap()),
        bounds
    );

    let good = next
        .with_grid_geometry([100.0, 30.0], [(0, 0.0)], [(1, 5.0), (2, 45.0)])
        .unwrap();
    mounted
        .set_virtual_adapter(&mut tree, &mut store, "rows", good)
        .unwrap();
    tree.layout(layout());
    assert_eq!(rows(&tree, grid), [(201, second), (202, first)]);
    assert!(old[1].is_live_in(&tree));
    assert!(!old[0].is_live_in(&tree));
    assert_eq!(tree.local_bounds(second).unwrap().x, 5.0);
}

#[test]
fn removing_grid_geometry_restores_authored_cell_flow_size_and_clip() {
    use fret_core::layout::Position;

    let initial = positioned_grid_window(1, 0..2)
        .with_grid_geometry([100.0, 30.0], [(0, 0.0)], [(0, -5.0), (1, 45.0)])
        .unwrap();
    let (mut tree, mut store, mut mounted) = mount_binary_rows(POSITIONED_GRID, initial);
    let grid = mounted.named_node("grid").unwrap();
    let layout = || LayoutPass::new(ViewportMetrics::new([100.0, 30.0]));
    tree.layout(layout());
    let [first, second]: [NodeId; 2] = tree.children(grid).try_into().unwrap();
    let old = [first, second].map(|node| tree.occupant_id(node).unwrap());
    assert_eq!(tree.style(first).unwrap().position, Position::Absolute);
    assert_eq!(tree.local_bounds(first).unwrap().width, 40.0);
    assert!(tree.style(first).unwrap().clip_path.is_some());

    mounted
        .set_virtual_adapter(
            &mut tree,
            &mut store,
            "rows",
            positioned_grid_window(2, 0..2),
        )
        .unwrap();
    tree.layout(layout());
    assert_eq!(tree.children(grid), [first, second]);
    for (index, node) in [first, second].into_iter().enumerate() {
        assert!(old[index].is_live_in(&tree));
        assert_eq!(tree.style(node).unwrap().position, Position::Relative);
        assert!(tree.style(node).unwrap().clip_path.is_none());
        let bounds = tree.local_bounds(node).unwrap();
        assert_eq!(
            (bounds.x, bounds.y, bounds.width, bounds.height),
            (0.0, index as f32 * 8.0, 12.0, 8.0)
        );
    }
}

#[test]
fn rtl_column_prepend_preserves_reading_position_and_inline_start_frozen_band() {
    let snapshot = |revision, columns: Vec<_>, visible| {
        grid_window(
            revision,
            vec![ValueKey::U64(0)],
            columns.into_iter().map(ValueKey::U64).collect(),
            0..1,
            visible,
        )
    };
    let (mut tree, mut store, mut mounted) = mount_binary_rows(
        r#"@fret(1)
extern readonly rows: VirtualAdapter<Int>
export component Main() {
    scroll_view &grid(axis: .both, w: 110px, h: 30px, direction: .rtl) {
        for cell in @virtual(rows, row_extent: 20px, col_extent: 40px, capacity: 4, rows: 1, cols: 4, frozen_cols: 1, overscan: 0) {
            text(f"{cell.col_key}")
        }
    }
}
"#,
        snapshot(1, (0..10).collect(), 1..4),
    );
    let grid = mounted.named_node("grid").unwrap();
    let layout = || LayoutPass::new(ViewportMetrics::new([110.0, 30.0]));
    tree.layout(layout());
    assert_eq!(tree.scroll_limit(grid)[0], -290.0);
    assert!(tree.set_scroll_offset(grid, [-60.0, 0.0]));
    mounted.flush(&mut tree, &mut store).unwrap();
    tree.layout(layout());
    let placed = rows(&tree, grid);
    let (frozen, body) = (placed[0].1, placed[2].1);
    let frozen_x = tree.visual_bounds(grid).unwrap().x + 70.0;
    let body_x = tree.visual_bounds(body).unwrap().x;
    assert_eq!(tree.visual_bounds(frozen).unwrap().x, frozen_x);
    assert!(tree.style(body).unwrap().clip_path.is_some());

    mounted
        .set_virtual_adapter(
            &mut tree,
            &mut store,
            "rows",
            snapshot(2, [0, 99].into_iter().chain(1..10).collect(), 2..5),
        )
        .unwrap();
    tree.layout(layout());
    mounted.flush(&mut tree, &mut store).unwrap();
    tree.layout(layout());
    assert_eq!(tree.scroll_offset(grid), [-100.0, 0.0]);
    assert_eq!(rows(&tree, grid), placed);
    assert_eq!(tree.visual_bounds(frozen).unwrap().x, frozen_x);
    assert_eq!(tree.visual_bounds(body).unwrap().x, body_x);
}

#[test]
fn public_grid_keys_keep_equal_string_and_integer_bytes_distinct() {
    let keys = vec![
        ValueKey::Str("aaaaaaaa".into()),
        ValueKey::I64(i64::from_le_bytes(*b"aaaaaaaa")),
    ];
    let (tree, _, mounted) = mount_binary_rows(
        r#"@fret(1)
extern readonly rows: VirtualAdapter<Int>
export component Main() {
    scroll_view &grid(axis: .both, w: 100px, h: 50px) {
        for cell in @virtual(rows, row_extent: 20px, col_extent: 40px, capacity: 4, rows: 2, cols: 2, overscan: 0) {
            text(f"{cell.row_key}/{cell.col_key}")
        }
    }
}
"#,
        grid_window(1, keys.clone(), keys, 0..2, 0..2),
    );
    let grid = mounted.named_node("grid").unwrap();
    let [aa, ab, ba, bb]: [&str; 4] = tree
        .children(grid)
        .iter()
        .map(|&cell| tree.text_content(cell).unwrap().as_str())
        .collect::<Vec<_>>()
        .try_into()
        .unwrap();
    let (a, same) = aa.split_once('/').unwrap();
    let (b, other) = bb.split_once('/').unwrap();
    assert_eq!(a, same);
    assert_eq!(b, other);
    assert_ne!(a, b);
    assert_eq!(ab, format!("{a}/{b}"));
    assert_eq!(ba, format!("{b}/{a}"));
}

#[test]
fn binary_grid_projects_cell_addresses_sizes_and_frozen_bands() {
    let bundle = FretBundle::compile_single_module(
        r#"@fret(1)
extern readonly rows: VirtualAdapter<Int>
export component Main() {
    scroll_view &grid(axis: .both, w: 110px, h: 60px) {
        for cell, (r, c) in @virtual(rows, row_extent: 20px, col_extent: 40px,
                capacity: 12, rows: 4, cols: 3, frozen_rows: 1, frozen_cols: 1) {
            text(f"{cell.row_key}/{cell.col_key} = {cell.value}", key: f"{r}:{c}")
        }
    }
}
"#,
    )
    .unwrap();
    let snapshot = |rev, visible| {
        let revision = VirtualRevision {
            generation: 1,
            revision: rev,
        };
        let axis = |size, visible| VirtualAxisWindow {
            count: 10,
            visible,
            sticky: vec![],
            pinned: vec![],
            sizes: VirtualAxisSize::Fixed(size),
        };
        VirtualWindowSnapshot::new(
            revision,
            Arc::new(GridKeys(revision)),
            axis(20.0, visible),
            Some(axis(40.0, 1..3)),
            (0..4).flat_map(|row| {
                (0..3).map(move |column| VirtualWindowItem {
                    row,
                    column: Some(column),
                    value: ((row * 10 + column) as i64).into(),
                    fields: vec![],
                })
            }),
        )
        .unwrap()
    };
    let mut adapters = VirtualAdapters::default();
    adapters.insert("rows", snapshot(1, 1..3)).unwrap();
    let (mut tree, mut store) = (UiTree::new(), DataStore::new());
    let mut mount = bundle
        .mount(
            "Main",
            &mut tree,
            &mut store,
            BundleMountOptions {
                virtual_adapters: Some(&adapters),
                ..Default::default()
            },
        )
        .unwrap();
    let grid = mount.named_node("grid").unwrap();
    let [corner, header, frozen, body] =
        ["0:0", "0:1", "1:0", "1:1"].map(|key| tree.find_by_key(grid, key).unwrap());
    assert_eq!(tree.text_content(body).unwrap().as_str(), "101/201 = 11");
    let layout = || LayoutPass::new(ViewportMetrics::new([110.0, 60.0]));
    tree.layout(layout());
    assert_eq!(tree.scroll_limit(grid), [290.0, 140.0]);
    assert!(tree.set_scroll_offset(grid, [50.0, 28.0]));
    mount
        .set_virtual_adapter(&mut tree, &mut store, "rows", snapshot(2, 1..4))
        .unwrap();
    tree.layout(layout());
    for (node, x, y) in [
        (corner, 50.0, 28.0),
        (header, 40.0, 28.0),
        (frozen, 50.0, 20.0),
        (body, 40.0, 20.0),
    ] {
        let rect = tree.local_bounds(node).unwrap();
        assert_eq!(
            (rect.x, rect.y, rect.width, rect.height),
            (x, y, 40.0, 20.0)
        );
    }
    assert_eq!(tree.find_by_key(grid, "1:1"), Some(body));
    assert!(tree.find_by_key(grid, "3:2").is_some());
}

#[test]
fn complex_virtual_rows_keep_composing_editors_through_growth_scroll_and_release() {
    use fret_core::{InputEvent, SeatId};

    let bundle = FretBundle::compile_single_module(
        r#"@fret(1)
extern readonly rows: VirtualAdapter<Int>
action saved(String)
component Editor(start: Int) {
    state draft: String = f"draft {start}"
    row {
        text_input(key: "editor", value <=> draft using .enter)
        button { on click => emit saved(draft) }
    }
}
component Row(start: Int) { col(key: f"row-{start}") { Editor(start: start) } }
export component Main() {
    scroll_view &list(w: 180px, h: 64px) {
        for item in @virtual(rows, extent: 32px, capacity: 4, overscan: 0) { Row(start: item) }
    }
}
"#,
    )
    .unwrap();
    let mut adapters = VirtualAdapters::default();
    let sparse = |revision, visible: Range<usize>| {
        let revision = VirtualRevision {
            generation: 1,
            revision,
        };
        VirtualWindowSnapshot::new(
            revision,
            Arc::new(Keys(revision, (0..10).collect())),
            VirtualAxisWindow {
                count: 10,
                visible: visible.clone(),
                sticky: vec![],
                pinned: vec![],
                sizes: VirtualAxisSize::Fixed(32.0),
            },
            None,
            visible.map(|row| VirtualWindowItem {
                row,
                column: None,
                value: (row as i64).into(),
                fields: vec![],
            }),
        )
        .unwrap()
    };
    adapters.insert("rows", sparse(1, 0..2)).unwrap();
    let (mut tree, mut store) = (UiTree::new(), DataStore::new());
    let mut mount = bundle
        .mount(
            "Main",
            &mut tree,
            &mut store,
            BundleMountOptions {
                virtual_adapters: Some(&adapters),
                ..Default::default()
            },
        )
        .unwrap();
    let list = mount.named_node("list").unwrap();
    let first = tree.find_by_key(list, "row-0").unwrap();
    let editor = tree.find_by_key(first, "editor").unwrap();
    let occupant = tree.occupant_id(editor).unwrap();
    let root = mount.root();
    let layout = || LayoutPass::new(ViewportMetrics::new([180.0, 64.0]));
    tree.layout(layout());
    assert!(tree.set_focus_in(root, editor));
    assert!(
        tree.dispatch(
            root,
            InputEvent::ImePreedit {
                text: "仮入力".into(),
                selection_utf16: Some(fret_core::text::Utf16Range::new(1, 2))
            },
            Default::default()
        )
        .consumed
    );
    let edit = tree.text_edit(editor).unwrap();
    let selection = edit.selection();
    let draft = edit.draft().to_owned();
    assert!(tree.text_commit_is_ime(editor));
    for (revision, visible, scroll) in [
        (2, 0..3, 0.0),
        (3, 4..6, 128.0),
        (4, 0..1, 0.0),
        (5, 4..6, 128.0),
    ] {
        let _ = tree.set_scroll_offset(list, [0.0, scroll]);
        mount
            .set_virtual_adapter(&mut tree, &mut store, "rows", sparse(revision, visible))
            .unwrap();
        tree.layout(layout());
        mount.flush(&mut tree, &mut store).unwrap();
        assert!(occupant.is_live_in(&tree));
        assert_eq!(tree.find_by_key(first, "editor"), Some(editor));
        assert_eq!(tree.focused(), Some(editor));
        assert_eq!(tree.text_edit(editor).unwrap().selection(), selection);
        assert_eq!(tree.text_edit(editor).unwrap().draft(), draft);
        assert!(tree.text_commit_is_ime(editor));
    }
    assert!(tree.discard_text_preedit(root, editor));
    mount.flush(&mut tree, &mut store).unwrap();
    assert!(occupant.is_live_in(&tree));
    tree.clear_focus_for_seat(SeatId::PRIMARY);
    mount.flush(&mut tree, &mut store).unwrap();
    assert!(!occupant.is_live_in(&tree));
    assert!(tree.find_by_key(list, "row-0").is_none());
    let fourth = tree.find_by_key(list, "row-4").unwrap();
    let editor = tree.find_by_key(fourth, "editor").unwrap();
    assert!(tree.set_focus_in(root, editor));
    let replacement = window(1, 6, 5..10, 0..2, vec![], vec![]);
    mount
        .set_virtual_adapter(&mut tree, &mut store, "rows", replacement)
        .unwrap();
    assert!(tree.kind(editor).is_none());
    assert_ne!(tree.focused(), Some(editor));
}

#[test]
fn adapter_reorders_live_rows_after_reaping_an_exiting_sibling() {
    let bundle = FretBundle::compile_single_module(r#"@fret(1)
extern readonly shown: Bool
extern readonly rows: VirtualAdapter<Int>
keyframes leave { from { opacity: 1.0 } to { opacity: 0.0 } }
export component Main() {
    scroll_view &list(w: 120px, h: 80px) {
        if shown {
            frame &exit(h: 20px) @animation(frames: leave, track: "leave", duration: 200ms, curve: .linear, phase: .exit)
        }
        for item in @virtual(rows, extent: 20px, capacity: 2, overscan: 0) { text(f"{item}") }
    }
}
"#).unwrap();
    let snapshot = |revision, items: [(u64, i64); 2]| {
        VirtualAdapterSnapshot::new(
            1,
            revision,
            items
                .into_iter()
                .map(|(key, value)| (ValueKey::U64(key), value.into()))
                .collect(),
            0..2,
            VirtualRowSize::Fixed(20.0),
        )
        .unwrap()
    };
    let mut adapters = VirtualAdapters::default();
    adapters
        .insert("rows", snapshot(1, [(1, 10), (2, 20)]))
        .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let shown = store.path("shown");
    assert!(store.set(shown, true.into()));
    let mut mount = bundle
        .mount(
            "Main",
            &mut tree,
            &mut store,
            BundleMountOptions {
                extern_paths: &[shown],
                virtual_adapters: Some(&adapters),
                ..Default::default()
            },
        )
        .unwrap();
    let list = mount.named_node("list").unwrap();
    let exit = mount.named_node("exit").unwrap();
    let [(_, first), (_, second)] = rows(&tree, list).try_into().unwrap();
    let occupants = [first, second].map(|node| tree.occupant_id(node).unwrap());
    tree.layout(LayoutPass::new(ViewportMetrics::new([120.0, 80.0])));
    assert!(store.set(shown, false.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert!(tree.is_exiting_snapshot(exit));
    assert_eq!(tree.parent(exit), Some(list));
    assert!(tree.tick_animations(0.21));
    assert!(tree.kind(exit).is_some());

    let next = snapshot(2, [(2, 21), (1, 11)]);
    mount
        .set_virtual_adapter(&mut tree, &mut store, "rows", next.clone())
        .unwrap();
    assert!(tree.kind(exit).is_none());
    assert_eq!(tree.children(list), [second, first]);
    assert_eq!(rows(&tree, list), [(21, second), (11, first)]);
    assert!(occupants.iter().all(|occupant| occupant.is_live_in(&tree)));
    assert!(
        mount
            .set_virtual_adapter(&mut tree, &mut store, "rows", next)
            .is_err()
    );
}

#[test]
fn sibling_loop_branch_flip_preserves_keyed_editor_occupant_and_draft() {
    use fret_core::InputEvent;

    let bundle = FretBundle::compile_single_module(
        r#"@fret(1)
extern readonly extra: Bool
component Editor() {
    state draft: String = "saved"
    text_input(key: "editor", value <=> draft using .enter)
}
export component Main() {
    let ids = [1]
    col {
        if extra { for id in ids key id { text(f"{id}") } }
        for id in ids key id { Editor() }
    }
}
"#,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let extra = store.path("extra");
    assert!(store.set(extra, true.into()));
    let mut mount = bundle
        .mount(
            "Main",
            &mut tree,
            &mut store,
            BundleMountOptions {
                extern_paths: &[extra],
                ..Default::default()
            },
        )
        .unwrap();
    let root = mount.root();
    let editor = tree.find_by_key(root, "editor").unwrap();
    let occupant = tree.occupant_id(editor).unwrap();
    tree.layout(LayoutPass::new(ViewportMetrics::new([240.0, 100.0])));
    assert!(tree.set_focus_in(root, editor));
    assert!(
        tree.dispatch(
            root,
            InputEvent::TextCommit(" draft".into()),
            Default::default()
        )
        .consumed
    );
    let draft = tree.text_edit(editor).unwrap().draft().to_owned();
    assert_ne!(draft, "saved");
    for shown in [false, true] {
        assert!(store.set(extra, shown.into()));
        mount.flush(&mut tree, &mut store).unwrap();
        assert_eq!(tree.find_by_key(root, "editor"), Some(editor));
        assert!(occupant.is_live_in(&tree));
        assert_eq!(tree.focused(), Some(editor));
        assert_eq!(tree.text_edit(editor).unwrap().draft(), draft);
    }
}

#[test]
fn row_pool_rejects_parent_overlay_quota_before_retiring_rows() {
    use fret_core::{NodeStyle, TreeError};
    use fret_data::patch::{RowPoolTemplate, VirtualRowPool, VirtualRowPoolError};

    let module = parse_blueprint(
        r#"@fret(1)
component Plain() { state label: String = ""; text(label) }
component Portal() {
    state label: String = ""
    row {
        frame &panel @portal_host(modal: .local, space: .local, clip: .panel)
        text(label) @portal(to: &panel)
    }
}
"#,
    )
    .unwrap()
    .compile(&[])
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let container = tree.spawn(NodeKind::Box, NodeStyle::default());
    let lifetime = Arc::new(());
    tree.set_mount_interaction_limits(container, Arc::downgrade(&lifetime), 0, 0)
        .unwrap();
    let mut pool = VirtualRowPool::new_heterogeneous(
        module,
        [
            RowPoolTemplate::new("Plain", 2, ["label"]),
            RowPoolTemplate::new("Portal", 1, ["label"]),
        ],
    )
    .unwrap();
    let old = [UiValue::from("old")];
    pool.reconcile(
        &mut tree,
        &mut store,
        container,
        [(1, &old[..]), (2, &old[..])],
    )
    .unwrap();
    let children = tree.children(container).to_vec();
    let tokens = [1, 2].map(|key| pool.slot_token(&key).unwrap());
    let path = pool.row_path(&1, "label").unwrap();
    let next = [UiValue::from("new")];

    assert!(matches!(
        pool.reconcile_templated_authoritative(
            &mut tree,
            &mut store,
            container,
            [(1, "Plain", &next[..]), (3, "Portal", &next[..]),]
        ),
        Err(VirtualRowPoolError::Tree(TreeError::MountOverlayLimit(0)))
    ));
    assert_eq!(tree.children(container), children);
    assert!(
        tokens
            .iter()
            .all(|&token| pool.accepts_slot_token_in(&tree, token))
    );
    assert_eq!(store.get(path), Some(&old[0]));
    assert!(pool.row_mount(&3).is_none());

    tree.set_mount_interaction_limits(container, Arc::downgrade(&lifetime), 1, 0)
        .unwrap();
    pool.reconcile_templated_authoritative(
        &mut tree,
        &mut store,
        container,
        [(1, "Plain", &next[..]), (3, "Portal", &next[..])],
    )
    .unwrap();
    assert_eq!(store.get(path), Some(&next[0]));
    assert!(pool.accepts_slot_token_in(&tree, tokens[0]));
    assert!(!pool.accepts_slot_token_in(&tree, tokens[1]));
    assert_eq!(tree.layers().paint_order().count(), 1);
}

#[test]
fn warmed_binary_row_pool_skips_unchanged_resident_projections() {
    let module = parse_blueprint(
        r#"@fret(1)
component Row() {
    state name: String = ""
    text(f"Row {name}")
}
"#,
    )
    .unwrap()
    .compile(&[])
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let parent = tree.spawn(NodeKind::Box, fret_core::NodeStyle::default());
    let mut pool = fret_data::patch::VirtualRowPool::new(module, "Row", 1, ["name"]);
    let initial = [UiValue::from("first")];
    pool.reconcile(&mut tree, &mut store, parent, [(1, &initial[..])])
        .unwrap();
    pool.flush(&mut tree, &mut store).unwrap();
    let measured = allocation_counter::measure(|| pool.flush(&mut tree, &mut store).unwrap());
    assert_eq!(measured.bytes_total, 0, "{measured:?}");
    let path = pool.row_path(&1, "name").unwrap();
    assert!(store.set(path, "updated".into()));
    pool.flush(&mut tree, &mut store).unwrap();
    let row = tree.children(parent)[0];
    let label = tree.children(row)[0];
    assert_eq!(tree.text_content(label).unwrap().as_str(), "Row updated");
}

#[test]
fn replacing_a_virtual_row_discards_the_unbound_editor_draft() {
    let bundle = FretBundle::compile_single_module(
        r#"@fret(1)
extern readonly rows: VirtualAdapter<Int>
export component Main() {
    scroll_view &list(w: 120px, h: 20px) {
        for item in @virtual(rows, extent: 20px, capacity: 1, overscan: 0) {
            text_input(value: f"Row {item}")
        }
    }
}
"#,
    )
    .unwrap();
    let snapshot = |revision, key, value: i64| {
        VirtualAdapterSnapshot::new(
            1,
            revision,
            vec![(ValueKey::U64(key), value.into())],
            0..1,
            VirtualRowSize::Fixed(20.0),
        )
        .unwrap()
    };
    let mut adapters = VirtualAdapters::default();
    adapters.insert("rows", snapshot(1, 10, 10)).unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = bundle
        .mount(
            "Main",
            &mut tree,
            &mut store,
            BundleMountOptions {
                virtual_adapters: Some(&adapters),
                ..Default::default()
            },
        )
        .unwrap();
    let list = mount.named_node("list").unwrap();
    let editor = tree.children(list)[0];
    let occupant = tree.occupant_id(editor).unwrap();
    assert_eq!(tree.text_edit(editor).unwrap().draft(), "Row 10");
    tree.set_text_authoritative(editor, "Unbound draft")
        .unwrap();
    assert_eq!(tree.text_edit(editor).unwrap().draft(), "Unbound draft");
    assert!(mount.node_write_binding(editor, "value").is_none());
    mount
        .set_virtual_adapter(&mut tree, &mut store, "rows", snapshot(2, 20, 20))
        .unwrap();
    assert!(!occupant.is_live_in(&tree));
    let next = tree.children(list)[0];
    assert_eq!(next, editor);
    assert_eq!(tree.text_edit(next).unwrap().draft(), "Row 20");
}

#[test]
fn binary_window_recycles_only_departing_occupants_after_admission() {
    let bundle = FretBundle::compile_single_module(
        r#"@fret(1)
extern readonly rows: VirtualAdapter<Int>
component Rows(input: VirtualAdapter<Int>) {
    scroll_view &list(w: 120px, h: 80px) {
        for item, index in @virtual(input, extent: 20px, capacity: 3, overscan: 0) {
            row(h: 20px) { button(focusable: true); text(f"{item}:{index}") }
        }
    }
}
export component Main() { Rows &viewport(input: rows) }
"#,
    )
    .unwrap();
    let snapshot = |generation, revision, rows: &[(u64, i64)]| {
        VirtualAdapterSnapshot::new(
            generation,
            revision,
            rows.iter()
                .map(|&(key, value)| (ValueKey::U64(key), value.into()))
                .collect(),
            0..rows.len(),
            VirtualRowSize::Fixed(20.0),
        )
        .unwrap()
    };
    let mut adapters = VirtualAdapters::default();
    adapters
        .insert("rows", snapshot(1, 1, &[(10, 100), (20, 200), (30, 300)]))
        .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = bundle
        .mount(
            "Main",
            &mut tree,
            &mut store,
            BundleMountOptions {
                virtual_adapters: Some(&adapters),
                ..Default::default()
            },
        )
        .unwrap();
    let viewport = mount.named_node("viewport").unwrap();
    tree.layout(LayoutPass::new(ViewportMetrics::new([200.0, 160.0])));
    let [first, departing, last] = tree.children(viewport).try_into().unwrap();
    let departing_button = tree.children(departing)[0];
    tree.set_focus(Some(departing_button));
    assert_eq!(tree.focused(), Some(departing_button));
    let epochs = [first, departing, last].map(|row| tree.occupant_id(row).unwrap());
    let departing_child = tree.occupant_id(departing_button).unwrap();
    let semantics = [first, departing, last, departing_button].map(|row| tree.semantics_id(row));
    let rejected = mount
        .set_virtual_adapter(
            &mut tree,
            &mut store,
            "rows",
            snapshot(1, 2, &[(30, 300), (10, 100), (40, 400), (50, 500)]),
        )
        .unwrap_err();
    assert!(matches!(rejected, BundleError::VirtualAdapter(_)));
    assert!(
        rejected
            .to_string()
            .contains("virtual window exceeds capacity")
    );
    let wrong_type = VirtualAdapterSnapshot::new(
        1,
        2,
        vec![
            (ValueKey::U64(30), 300_i64.into()),
            (ValueKey::U64(10), 100_i64.into()),
            (ValueKey::U64(40), "invalid item".into()),
        ],
        0..3,
        VirtualRowSize::Fixed(20.0),
    )
    .unwrap();
    assert!(matches!(
        mount.set_virtual_adapter(&mut tree, &mut store, "rows", wrong_type),
        Err(BundleError::Mount { code: "E205", .. })
    ));
    assert_eq!(tree.children(viewport), [first, departing, last]);
    assert!(epochs.iter().all(|id| id.is_live_in(&tree)));
    assert!(departing_child.is_live_in(&tree));
    assert_eq!(tree.focused(), Some(departing_button));

    let next = snapshot(1, 2, &[(30, 301), (10, 100), (40, 400)]);
    mount
        .set_virtual_adapter(&mut tree, &mut store, "rows", next.clone())
        .unwrap();
    assert_eq!(tree.children(viewport), [last, first, departing]);
    assert_eq!(tree.children(departing)[0], departing_button);
    assert!(epochs[0].is_live_in(&tree) && epochs[2].is_live_in(&tree));
    assert!(!epochs[1].is_live_in(&tree) && !departing_child.is_live_in(&tree));
    assert_ne!(tree.focused(), Some(departing_button));
    assert_eq!(tree.node_for_semantics_id(semantics[0]), Some(first));
    assert_eq!(tree.node_for_semantics_id(semantics[2]), Some(last));
    assert_eq!(tree.node_for_semantics_id(semantics[1]), None);
    assert_eq!(tree.node_for_semantics_id(semantics[3]), None);
    for (row, expected) in [(first, "100:1"), (last, "301:0"), (departing, "400:2")] {
        let label = tree.children(row)[1];
        assert_eq!(tree.text_content(label).unwrap().as_str(), expected);
    }
    assert!(matches!(
        mount.set_virtual_adapter(&mut tree, &mut store, "rows", next),
        Err(BundleError::VirtualAdapter(
            VirtualAdapterError::StaleRevision
        ))
    ));

    let replaced = [last, first, departing].map(|row| tree.occupant_id(row).unwrap());
    mount
        .set_virtual_adapter(
            &mut tree,
            &mut store,
            "rows",
            snapshot(2, 1, &[(30, 301), (10, 100), (40, 400)]),
        )
        .unwrap();
    assert_eq!(tree.children(viewport), [last, first, departing]);
    assert!(replaced.iter().all(|id| !id.is_live_in(&tree)));
}

#[test]
fn full_window_counts_all_mandatory_bands_by_unique_occupant() {
    let (mut tree, mut store, mut mounted) = mount(window(1, 1, 0..33, 0..32, vec![], vec![]));
    let viewport = mounted.named_node("viewport").unwrap();
    assert!(mounted.is_host_container(viewport));
    let child = tree
        .spawn_child(viewport, NodeKind::Box, Default::default())
        .unwrap();
    let occupant = tree.occupant_id(child).unwrap();
    let initial = rows(&tree, viewport);
    let last = initial[31].1;
    let last_lease = mounted.virtual_row_lease(&tree, last).unwrap();
    let last_semantics = tree.semantics_id(last);
    assert_eq!(
        initial.iter().map(|&(key, _)| key).collect::<Vec<_>>(),
        (0..32).collect::<Vec<_>>()
    );
    let overlap = mounted
        .lease_virtual_key("rows", VirtualItemKey::Row(ValueKey::U64(7)))
        .unwrap()
        .unwrap();
    let offscreen = mounted
        .lease_virtual_key("rows", VirtualItemKey::Row(ValueKey::U64(32)))
        .unwrap()
        .unwrap();
    assert_eq!(
        mounted
            .resolve_virtual_key_lease("rows", &offscreen)
            .unwrap(),
        Some((32, None))
    );

    mounted
        .set_virtual_adapter(
            "rows",
            window(1, 2, 0..33, 0..32, vec![7], vec![7])
                .with_persisted_keys([overlap.clone(), overlap.clone()]),
        )
        .unwrap();
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(rows(&tree, viewport), initial);

    mounted
        .set_virtual_adapter(
            "rows",
            window(1, 3, 0..33, 0..32, vec![7], vec![7])
                .with_persisted_keys([overlap.clone(), offscreen.clone()]),
        )
        .unwrap();
    let error = mounted.flush(&mut tree, &mut store).unwrap_err();
    assert!(
        error.message.contains("virtual window exceeds capacity"),
        "{error}"
    );
    assert_eq!(rows(&tree, viewport), initial);
    assert!(mounted.accepts_virtual_row_lease(&tree, last_lease));
    assert!(occupant.is_live_in(&tree));

    mounted
        .set_virtual_adapter(
            "rows",
            window(1, 4, 0..33, 0..31, vec![7, 32], vec![32])
                .with_persisted_keys([offscreen, overlap]),
        )
        .unwrap();
    mounted.flush(&mut tree, &mut store).unwrap();
    let published = rows(&tree, viewport);
    assert_eq!(&published[..31], &initial[..31]);
    assert_eq!(published.len(), 32);
    assert_eq!(published[31], (32, last));
    assert!(!mounted.accepts_virtual_row_lease(&tree, last_lease));
    assert_ne!(tree.semantics_id(last), last_semantics);
    assert_eq!(tree.parent(child), Some(viewport));
    assert!(occupant.is_live_in(&tree));
}

#[test]
fn filtered_provider_keys_cannot_resume_old_pins_or_reveal_requests() {
    let (mut tree, mut store, mut mounted) = mount(window(1, 1, 0..3, 1..2, vec![], vec![]));
    let viewport = mounted.named_node("viewport").unwrap();
    let key = VirtualItemKey::Row(ValueKey::U64(0));
    let original = mounted
        .lease_virtual_key("rows", key.clone())
        .unwrap()
        .unwrap();
    let visible = rows(&tree, viewport);
    assert_eq!(visible.len(), 1);
    assert_eq!(visible[0].0, 1);
    let lease = mounted.virtual_row_lease(&tree, visible[0].1).unwrap();
    mounted
        .set_virtual_adapter(
            "rows",
            window(1, 2, 0..3, 1..2, vec![], vec![]).with_persisted_keys([original.clone()]),
        )
        .unwrap();
    mounted.flush(&mut tree, &mut store).unwrap();
    let pinned = rows(&tree, viewport);
    assert_eq!(pinned.len(), 2);
    assert_eq!(pinned[0].0, 0);
    assert_eq!(pinned[1], visible[0]);

    // A staged filter revokes the request before a flush or another producer revision.
    mounted
        .set_virtual_adapter(
            "rows",
            window(1, 3, 1..3, 0..1, vec![], vec![]).with_persisted_keys([original.clone()]),
        )
        .unwrap();
    assert_eq!(
        mounted
            .resolve_virtual_key_lease("rows", &original)
            .unwrap(),
        None
    );
    mounted
        .set_virtual_adapter(
            "rows",
            window(1, 4, 0..3, 1..2, vec![], vec![]).with_persisted_keys([original.clone()]),
        )
        .unwrap();
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(rows(&tree, viewport), visible);
    assert!(tree.kind(pinned[0].1).is_none());
    assert_eq!(
        mounted
            .resolve_virtual_key_lease("rows", &original)
            .unwrap(),
        None
    );
    let fresh = mounted
        .lease_virtual_key("rows", key.clone())
        .unwrap()
        .unwrap();
    assert_eq!(
        mounted.resolve_virtual_key_lease("rows", &fresh).unwrap(),
        Some((0, None))
    );

    mounted
        .set_virtual_adapter(
            "rows",
            window(2, 1, 0..3, 1..2, vec![], vec![]).with_persisted_keys([fresh.clone()]),
        )
        .unwrap();
    assert_eq!(
        mounted.resolve_virtual_key_lease("rows", &fresh).unwrap(),
        None
    );
    mounted.flush(&mut tree, &mut store).unwrap();
    let published = rows(&tree, viewport);
    assert_eq!(published.len(), 1);
    assert_eq!(published[0].0, 1);
    assert!(!mounted.accepts_virtual_row_lease(&tree, lease));
    assert_eq!(
        mounted
            .lease_virtual_key("rows", key)
            .unwrap()
            .unwrap()
            .provider_generation(),
        2
    );
    assert_eq!(
        mounted.resolve_virtual_key_lease("rows", &fresh).unwrap(),
        None
    );
}
