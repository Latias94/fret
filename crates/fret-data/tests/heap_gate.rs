use std::{collections::BTreeMap, sync::Arc};

use allocation_counter::measure;
use fret_core::layout::{
    AxisSizing, ContainerTopology, EdgeInsets, LayoutPass, Length, ViewportMetrics,
};
use fret_core::{NodeId, NodeKind, NodeStyle, UiAction, UiTree};
use fret_data::asset::{
    AssetBytes, AssetUri, LoadOutcome, MemoryAssetProvider, load_blueprint_with_sources,
};
use fret_data::patch::{MountOptions, patch_blueprint};
use fret_data::{BlueprintNode, DataStore, SourceSpan, SourceStore, parse_blueprint};
use fret_render::{Color, DrawList};
use fret_syntax::{TextEdit, TextRange, parse, reparse_incremental};
use slotmap::Key;

use fret_core::{paint::PaintCache, text::TextLayoutCache};
use fret_data::frame::{SurfaceFrame, SurfaceFrameInput};

const ROWS: usize = 99;
const CELLS_PER_ROW: usize = 100;
const NODE_COUNT: usize = 10_000;
const COMPACT_TRIVIA: &str = "/*........*/";
const DENSE_TRIVIA: &str = "/**//**//**/";

fn source(trivia: &str) -> String {
    let mut source = String::from("@fret(1)\n// Café\nexport component Main() {\ncol &grid {\n");
    source.push_str(trivia);
    source.push('\n');
    for cell_count in cells_per_row() {
        source.push_str("row { ");
        source.push_str(trivia);
        source.push('\n');
        for _ in 0..cell_count {
            source.push_str("frame(w: 24px, h: 16px, pad: 2px, bg: #ffffff) ");
            source.push_str(trivia);
            source.push('\n');
        }
        source.push_str("}\n");
    }
    source.push_str("}\n}\n");
    source
}

fn cells_per_row() -> impl Iterator<Item = usize> {
    // Account for the synthetic mount root while keeping exactly 10,000 nodes.
    [CELLS_PER_ROW; ROWS - 1]
        .into_iter()
        .chain([CELLS_PER_ROW - 1])
}

fn span_count(node: &BlueprintNode) -> usize {
    1 + node.entries.len() + node.children.iter().map(span_count).sum::<usize>()
}

fn assert_core_fixture(tree: &UiTree, root: NodeId) {
    let row_style = NodeStyle::default().with(|style| {
        style.topology = Some(ContainerTopology::Row);
    });
    let grid_style = NodeStyle::default().with(|style| {
        style.topology = Some(ContainerTopology::Col);
    });
    let cell_style = NodeStyle::default().with(|style| {
        style.topology = Some(ContainerTopology::Frame);
        style.w = Some(AxisSizing::Fixed(Length::Px(24.0)));
        style.h = Some(AxisSizing::Fixed(Length::Px(16.0)));
        style.padding = EdgeInsets::all(Length::Px(2.0));
        style.background = Color::WHITE;
    });
    assert_eq!(tree.len(), NODE_COUNT);
    let [grid] = tree.children(root) else {
        panic!("expected one authored container under the mount root");
    };
    assert_eq!(tree.kind(*grid), Some(&NodeKind::Box));
    assert_eq!(tree.style(*grid).as_ref(), Some(&grid_style));
    let rows = tree.children(*grid);
    assert_eq!(rows.len(), ROWS);
    for (&row, expected_cells) in rows.iter().zip(cells_per_row()) {
        assert_eq!(tree.kind(row), Some(&NodeKind::Box));
        assert_eq!(tree.style(row).as_ref(), Some(&row_style));
        let cells = tree.children(row);
        assert_eq!(cells.len(), expected_cells);
        for &cell in cells {
            assert_eq!(tree.kind(cell), Some(&NodeKind::Box));
            assert_eq!(tree.style(cell).as_ref(), Some(&cell_style));
            assert!(tree.children(cell).is_empty());
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct RuntimeHeap {
    lowered_bytes: i64,
    compiled_bytes: i64,
    source_bytes: usize,
    blueprint_span_bytes: usize,
    mount_and_store_bytes: i64,
    mounted_release_bytes: i64,
    store_release_bytes: i64,
    module_release_bytes: i64,
    tree_before_layout: i64,
    tree_after_layout: i64,
    columns: BTreeMap<&'static str, i64>,
}

fn mounted_heap(source: String) -> RuntimeHeap {
    let mut blueprint = None;
    let lowered = measure(|| blueprint = Some(parse_blueprint(&source).unwrap()));
    let blueprint = blueprint.unwrap();
    let source_bytes = blueprint
        .source_snapshots
        .iter()
        .map(|snapshot| snapshot.bytes().len())
        .sum();
    let blueprint_span_bytes =
        blueprint.declarations.iter().map(span_count).sum::<usize>() * size_of::<SourceSpan>();
    drop(source);

    let mut module = None;
    let compiled = measure(|| module = Some(blueprint.compile(&[]).unwrap()));
    let module = module.unwrap();

    let mut fixture = None;
    let mounted_heap = measure(|| {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let mounted = module
            .mount(&mut tree, &mut store, "Main", MountOptions::default())
            .unwrap();
        tree.clear_dirty();
        fixture = Some((tree, store, mounted));
    });
    let (mut tree, store, mounted) = fixture.unwrap();
    let root = mounted.root();
    assert_core_fixture(&tree, root);
    let grid = mounted.named_node("grid").unwrap();
    assert_eq!(mounted.tag(grid), Some("col"));
    for &row in tree.children(grid) {
        assert_eq!(mounted.tag(row), Some("row"));
        for &cell in tree.children(row) {
            assert_eq!(mounted.tag(cell), Some("frame"));
        }
    }

    let layout = measure(|| {
        tree.layout(LayoutPass::new(ViewportMetrics::new([2_400.0, 1_600.0])));
        tree.clear_dirty();
    });
    assert!(tree.bounds(root).is_some_and(|bounds| bounds.height > 0.0));

    let mut columns = BTreeMap::new();
    let mut tree_allocations = 0;
    tree.release_heap_columns(|name, release| {
        let column = measure(release);
        tree_allocations -= column.count_current;
        assert!(columns.insert(name, -column.bytes_current).is_none());
    });
    let tree_after_layout = columns.values().sum::<i64>();
    let tree_before_layout = tree_after_layout - layout.bytes_current;
    let mounted_release = measure(|| drop(mounted));
    let store_release = measure(|| drop(store));
    let module_release = measure(|| drop(module));
    let other = [mounted_release, store_release, module_release];
    let retained = [lowered, compiled, mounted_heap, layout];
    assert_eq!(
        retained
            .iter()
            .map(|phase| phase.bytes_current)
            .sum::<i64>()
            - tree_after_layout
            + other.iter().map(|phase| phase.bytes_current).sum::<i64>(),
        0,
    );
    assert_eq!(
        retained
            .iter()
            .map(|phase| phase.count_current)
            .sum::<i64>()
            - tree_allocations
            + other.iter().map(|phase| phase.count_current).sum::<i64>(),
        0,
    );

    RuntimeHeap {
        lowered_bytes: lowered.bytes_current,
        compiled_bytes: lowered.bytes_current + compiled.bytes_current,
        source_bytes,
        blueprint_span_bytes,
        mount_and_store_bytes: mounted_heap.bytes_current - tree_before_layout,
        mounted_release_bytes: -mounted_release.bytes_current,
        store_release_bytes: -store_release.bytes_current,
        module_release_bytes: -module_release.bytes_current,
        tree_before_layout,
        tree_after_layout,
        columns,
    }
}

fn editor_heap(compact: &str, dense: &str) {
    let mut previous = None;
    let cold = measure(|| previous = Some(parse(compact)));
    let previous = previous.unwrap();
    assert!(previous.is_ok(), "{:?}", previous.diagnostics());

    let mut current = None;
    let edit_allocations = measure(|| {
        current = Some(reparse_incremental(
            &previous,
            TextEdit {
                range: TextRange::new(0, u32::try_from(compact.len()).unwrap()),
                replacement: dense.into(),
            },
        ));
    });
    let current = current.unwrap();
    assert!(current.is_ok(), "{:?}", current.diagnostics());
    let previous_root = Arc::downgrade(previous.root().green());
    let pinned = cold.bytes_current + edit_allocations.bytes_current;
    let release_previous = measure(|| {
        drop(previous);
        assert!(previous_root.upgrade().is_none());
        drop(previous_root);
    });
    let unpinned = pinned + release_previous.bytes_current;
    let release_current = measure(|| drop(current));
    assert_eq!(unpinned + release_current.bytes_current, 0);
    assert!(pinned > unpinned);
    assert!(unpinned > cold.bytes_current);
    println!(
        "Fret editor cold_peak_bytes={}, edit_peak_above_pin_bytes={}, editor_pinned_bytes={pinned}, editor_unpinned_bytes={unpinned}",
        cold.bytes_max, edit_allocations.bytes_max,
    );
}

#[test]
fn mounted_authored_tree_heap() {
    let compact = source(COMPACT_TRIVIA);
    let dense = source(DENSE_TRIVIA);
    assert_eq!(compact.len(), dense.len());
    editor_heap(&compact, &dense);

    let compact_heap = mounted_heap(compact);
    let dense_heap = mounted_heap(dense);
    assert_eq!(
        compact_heap, dense_heap,
        "CST trivia affected retained heap"
    );
    let RuntimeHeap {
        mounted_release_bytes,
        store_release_bytes,
        module_release_bytes,
        tree_before_layout,
        tree_after_layout,
        ..
    } = compact_heap;
    let retained_outside_tree = mounted_release_bytes + store_release_bytes + module_release_bytes;
    let full_before_layout = tree_before_layout + retained_outside_tree;
    let full_after_layout = tree_after_layout + retained_outside_tree;
    assert!(tree_before_layout > 0 && tree_after_layout > 0);
    println!(
        "10,000-node bundle heap: tree_before={tree_before_layout}, tree_after={tree_after_layout}, mounted={mounted_release_bytes}, store={store_release_bytes}, module={module_release_bytes}, full_before={full_before_layout}, full_after={full_after_layout}"
    );
    if cfg!(target_pointer_width = "64") {
        // The full-mount budgets allow less than 8 B/node above the arm64 macOS
        // test-profile baselines, so each catches another retained word per node.
        for (part, bytes, limit) in [
            ("UiTree before layout", tree_before_layout, 8_350_000),
            ("UiTree after layout", tree_after_layout, 8_600_000),
            ("MountedBlueprint", mounted_release_bytes, 20_800_000), // 20_734_284 B
            ("DataStore", store_release_bytes, 9_600_000),           // 9_539_364 B
            (
                "Compiled module and source",
                module_release_bytes,
                11_640_000,
            ), // 11_576_228 B
            ("Full mount before layout", full_before_layout, 47_150_000), // 47_073_484 B
            ("Full mount after layout", full_after_layout, 47_200_000), // 47_127_676 B
        ] {
            assert!(bytes <= limit, "{part} retains {bytes} B, budget {limit} B");
        }
    }
    println!(
        "{NODE_COUNT} mounted Fret nodes: UiTree {tree_before_layout} B before layout ({:.2} B/node), {tree_after_layout} B after layout ({:.2} B/node)",
        tree_before_layout as f64 / NODE_COUNT as f64,
        tree_after_layout as f64 / NODE_COUNT as f64,
    );
    println!(
        "Full mount: {full_before_layout} B before layout, {full_after_layout} B after layout (UiTree {tree_after_layout}, MountedBlueprint {mounted_release_bytes}, DataStore {store_release_bytes}, compiled module and source {module_release_bytes})",
    );
    for (column, bytes) in &compact_heap.columns {
        println!("  {column:36} {bytes:>10} B");
    }
}

#[test]
fn one_hundred_mounts_reuse_tree_slots_and_bound_retained_heap() {
    let module = parse_blueprint(
        r#"@fret(1)
export component Main() {
    state caption: String = "0.00 ms"
    out value: String = caption
    col { text &label(caption); text("Second label") }
}
    "#,
    )
    .unwrap()
    .compile(&[])
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut text = TextLayoutCache::new();
    assert_eq!(
        text.register_font_bytes(include_bytes!(
            "../../../registries/fret-ui-app/fonts/InterVariable.ttf"
        )),
        1
    );
    let mut paint = PaintCache::new();
    let mut draws = DrawList::new();
    let mut old_root = None;
    let mut slots = Vec::new();
    let mut retained = 0;
    let mut warm_bytes = 0;

    for cycle in 0..100 {
        let allocation = measure(|| {
            let mut mounted = module
                .mount(
                    &mut tree,
                    &mut store,
                    "Main",
                    MountOptions {
                        namespace: Some(fret_data::MountId("heap-churn".into())),
                        ..Default::default()
                    },
                )
                .unwrap();
            let root = mounted.root();
            assert_eq!(tree.len(), 4);
            if let Some(retired) = old_root {
                assert_ne!(root, retired);
                assert!(tree.kind(retired).is_none());
                assert!(tree.local_bounds(retired).is_none());
                assert!(tree.authored_layout_direction(retired).is_none());
                assert!(tree.dirty_flags(retired).is_empty());
                assert!(tree.style(retired).is_none());
            }
            let mut current = tree
                .node_ids()
                .map(|id| id.data().as_ffi() as u32)
                .collect::<Vec<_>>();
            current.sort_unstable();
            if cycle == 0 {
                slots = current;
            } else {
                assert_eq!(current, slots);
            }
            SurfaceFrame {
                tree: &mut tree,
                store: &mut store,
                text: &mut text,
                paint_cache: &mut paint,
                draw_list: &mut draws,
            }
            .step(
                SurfaceFrameInput::new(root, ViewportMetrics::new([240.0, 100.0]), 1.0, 0.0),
                [&mut mounted],
                |_| {},
            )
            .unwrap();
            assert!(!draws.glyphs().is_empty());
            assert_eq!(mounted.output("value"), Some(&"0.00 ms".into()));
            let label = mounted.named_node("label").unwrap();
            mounted.unmount(&mut tree, &mut store);
            assert!(mounted.output("value").is_none());
            assert!(tree.kind(label).is_none());
            assert!(tree.is_empty());
            text.prune_removed(&tree);
            draws.clear();
            tree.clear_dirty();
            old_root = Some(root);
        });
        retained += allocation.bytes_current;
        if cycle == 9 {
            warm_bytes = retained;
        } else if cycle >= 10 {
            assert!(
                retained <= warm_bytes,
                "cycle {cycle}: {warm_bytes} → {retained} B"
            );
        }
    }
    println!(
        "100 mount/unmount cycles: {} reused UiTree slots, {warm_bytes} → {retained} retained bytes",
        slots.len()
    );
}

#[test]
fn large_animation_steps_publish_terminal_emits_once() {
    let source = r#"@fret(1)
        action finished() = "finished"
        keyframes appear {
            from { opacity: 0 }
            TERMINAL { opacity: 0.75; emit finished() }
        }
        export component Main() {
            row &target(opacity: 0.75)
                @animation(frames: appear, track: "appearance", duration: 250ms, curve: .linear)
        }
    "#;
    for (dt, offset) in [(5.0, "to"), (60.0, "100%")] {
        let module = parse_blueprint(&source.replace("TERMINAL", offset))
            .unwrap()
            .compile(&[])
            .unwrap();
        let mut tree = UiTree::new();
        tree.set_cue_capacity(8);
        let mut store = DataStore::new();
        let mut mounted = module
            .mount(&mut tree, &mut store, "Main", MountOptions::default())
            .unwrap();
        let target = mounted.named_node("target").unwrap();
        assert_eq!(tree.style(target).unwrap().opacity, 0.0);
        let root = mounted.root();
        let mut text = TextLayoutCache::new();
        let mut paint_cache = PaintCache::new();
        let mut draw_list = DrawList::new();
        let mut present = |tree: &mut UiTree, store: &mut DataStore, epoch| {
            SurfaceFrame {
                tree,
                store,
                text: &mut text,
                paint_cache: &mut paint_cache,
                draw_list: &mut draw_list,
            }
            .finish(
                SurfaceFrameInput::new(root, ViewportMetrics::new([100.0; 2]), 1.0, dt)
                    .with_frame_epoch(epoch),
                |input, tree, text| {
                    input.layout(tree, text);
                    None
                },
            )
        };
        present(&mut tree, &mut store, 1);
        assert_eq!(tree.style(target).unwrap().opacity, 0.75);
        let published = store.publish_frame(&mut tree, [&mut mounted]).unwrap();
        let actions = published.into_actions().map(|action| {
            let UiAction::Trigger { action, source, .. } = action else {
                panic!("unexpected {action:?}")
            };
            assert_eq!(source, target);
            store.action_interner().resolve(action).unwrap()
        });
        assert!(actions.eq(["finished"]));
        assert!(!present(&mut tree, &mut store, 2).motion_busy);
        assert!(
            store
                .publish_frame(&mut tree, [&mut mounted])
                .unwrap()
                .actions
                .is_empty()
        );
        assert!(tree.drain_cues().next().is_none());
    }
}

#[test]
fn mount_releases_previous_asset_revision() {
    let mut provider = MemoryAssetProvider::default();
    let mut sources = SourceStore::default();
    let uri = AssetUri::new("fixture.fret").unwrap();
    let old_bytes =
        Arc::<[u8]>::from(b"@fret(1)\nexport component Main() { row &cell(w: 24px) }".as_slice());
    let old_bytes_weak = Arc::downgrade(&old_bytes);
    provider
        .insert(uri.as_str(), AssetBytes::Shared(old_bytes))
        .unwrap();
    let LoadOutcome::Ready(blueprint) =
        load_blueprint_with_sources(&mut provider, &uri, &mut sources).unwrap()
    else {
        panic!("expected the original revision");
    };
    let old_snapshot = Arc::downgrade(&blueprint.source_snapshots[0]);
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mounted = blueprint
        .compile(&[])
        .unwrap()
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();

    provider
        .insert(
            uri.as_str(),
            AssetBytes::Static(b"@fret(1)\nexport component Main() { row &cell(w: 36px) }"),
        )
        .unwrap();
    assert!(old_snapshot.upgrade().is_some());
    assert!(old_bytes_weak.upgrade().is_some());
    let LoadOutcome::Ready(next) =
        load_blueprint_with_sources(&mut provider, &uri, &mut sources).unwrap()
    else {
        panic!("expected the replacement revision");
    };
    patch_blueprint(&mut tree, &mut store, &mut mounted, next).unwrap();
    let child = tree.children(mounted.root())[0];
    assert_eq!(
        tree.style(child).unwrap().w,
        Some(AxisSizing::Fixed(Length::Px(36.0)))
    );
    assert!(old_snapshot.upgrade().is_none());
    assert!(old_bytes_weak.upgrade().is_none());
}
