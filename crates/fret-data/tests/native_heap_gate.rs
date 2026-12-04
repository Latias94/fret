use std::sync::Arc;

use allocation_counter::measure;
use fret_core::layout::{EdgeInsets, FlexDirection, LayoutPass, Length, ViewportMetrics};
use fret_core::{NodeId, NodeKind, NodeStyle, PointerFilter, UiTree};
use fret_data::asset::{
    AssetBytes, AssetUri, LoadOutcome, MemoryAssetProvider, load_native_blueprint_with_sources,
};
use fret_data::patch::{MountOptions, patch_blueprint};
use fret_data::{BlueprintNode, DataStore, SourceSpan, SourceStore, parse_native_blueprint};
use fret_render::Color;
use fret_syntax::{TextEdit, TextRange, parse, reparse_incremental};

const ROWS: usize = 99;
const CELLS_PER_ROW: usize = 100;
const NODE_COUNT: usize = 10_000;
const COMPACT_TRIVIA: &str = "/*........*/";
const DENSE_TRIVIA: &str = "/**//**//**/";

fn source(trivia: &str) -> String {
    let mut source = String::from("@fret(1)\n// Café\ntemplate Main {\n");
    source.push_str(trivia);
    source.push('\n');
    for _ in 0..ROWS {
        source.push_str("box { ");
        source.push_str(trivia);
        source.push('\n');
        for _ in 0..CELLS_PER_ROW {
            source.push_str("box { ");
            source.push_str(trivia);
            source.push_str(" width: 24px; height: 16px; padding: 2px; background: #ffffff; }\n");
        }
        source.push_str("}\n");
    }
    source.push_str("}\n");
    source
}

fn span_count(node: &BlueprintNode) -> usize {
    1 + node.entries.len() + node.children.iter().map(span_count).sum::<usize>()
}

fn assert_core_fixture(tree: &UiTree, root: NodeId) {
    let row_style = NodeStyle::default();
    let root_style = row_style.clone().with(|style| {
        style.flex_direction = FlexDirection::Column;
    });
    let cell_style = row_style.clone().with(|style| {
        style.width = Length::Px(24.0);
        style.height = Length::Px(16.0);
        style.padding = EdgeInsets::all(Length::Px(2.0));
        style.background = Color::WHITE;
    });
    assert_eq!(tree.len(), NODE_COUNT);
    assert_eq!(tree.kind(root), Some(&NodeKind::Box));
    assert_eq!(tree.style(root).as_ref(), Some(&root_style));
    let rows = tree.children(root);
    assert_eq!(rows.len(), ROWS);
    for &row in rows {
        assert_eq!(tree.kind(row), Some(&NodeKind::Box));
        assert_eq!(tree.style(row).as_ref(), Some(&row_style));
        let cells = tree.children(row);
        assert_eq!(cells.len(), CELLS_PER_ROW);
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
    mounted_span_bytes: usize,
    mount_and_store_bytes: i64,
    tree_before_layout: i64,
    tree_after_layout: i64,
}

fn mounted_heap(source: String) -> RuntimeHeap {
    let mut blueprint = None;
    let lowered = measure(|| blueprint = Some(parse_native_blueprint(&source).unwrap()));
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
        tree.node_mut(mounted.root())
            .unwrap()
            .edit_style(|style| {
                style.flex_direction = FlexDirection::Column;
                style.pointer_filter = PointerFilter::Pass;
            })
            .unwrap();
        tree.clear_dirty();
        fixture = Some((tree, store, mounted));
    });
    let (mut tree, store, mounted) = fixture.unwrap();
    let root = mounted.root();
    assert_core_fixture(&tree, root);
    let mounted_span_count = tree
        .children(root)
        .iter()
        .flat_map(|&row| std::iter::once(row).chain(tree.children(row).iter().copied()))
        .filter(|&node| mounted.source_span(node).is_some_and(|span| span.len > 0))
        .count();
    assert_eq!(mounted_span_count, NODE_COUNT - 1);

    let layout = measure(|| {
        tree.layout(LayoutPass::new(ViewportMetrics::new([2_400.0, 1_600.0])));
        tree.clear_dirty();
    });
    assert!(tree.bounds(root).is_some_and(|bounds| bounds.height > 0.0));

    let tree_release = measure(|| drop(tree));
    let tree_after_layout = -tree_release.bytes_current;
    let tree_before_layout = tree_after_layout - layout.bytes_current;
    let remaining_release = measure(|| drop((mounted, store, module)));
    let retained = [lowered, compiled, mounted_heap, layout];
    assert_eq!(
        retained
            .iter()
            .map(|phase| phase.bytes_current)
            .sum::<i64>()
            + tree_release.bytes_current
            + remaining_release.bytes_current,
        0,
    );
    assert_eq!(
        retained
            .iter()
            .map(|phase| phase.count_current)
            .sum::<i64>()
            + tree_release.count_current
            + remaining_release.count_current,
        0,
    );

    RuntimeHeap {
        lowered_bytes: lowered.bytes_current,
        compiled_bytes: lowered.bytes_current + compiled.bytes_current,
        source_bytes,
        blueprint_span_bytes,
        mounted_span_bytes: mounted_span_count * size_of::<SourceSpan>(),
        mount_and_store_bytes: mounted_heap.bytes_current - tree_before_layout,
        tree_before_layout,
        tree_after_layout,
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
        "Native editor cold_peak_bytes={}, edit_peak_above_pin_bytes={}, editor_pinned_bytes={pinned}, editor_unpinned_bytes={unpinned}",
        cold.bytes_max, edit_allocations.bytes_max,
    );
}

#[test]
fn native_mounted_authored_tree_heap() {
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
        tree_before_layout,
        tree_after_layout,
        ..
    } = compact_heap;
    assert!(tree_before_layout > 0 && tree_after_layout > 0);
    if cfg!(target_pointer_width = "64") {
        assert!(tree_before_layout <= 8_350_000, "{compact_heap:?}");
        assert!(tree_after_layout <= 8_600_000, "{compact_heap:?}");
    }
    println!("{NODE_COUNT} Native-mounted nodes: {compact_heap:?}");
}

#[test]
fn native_mount_releases_previous_asset_revision() {
    let mut provider = MemoryAssetProvider::default();
    let mut sources = SourceStore::default();
    let uri = AssetUri::new("fixture.fret").unwrap();
    let old_bytes =
        Arc::<[u8]>::from(b"@fret(1)\ntemplate Main { box { width: 24px; } }".as_slice());
    let old_bytes_weak = Arc::downgrade(&old_bytes);
    provider
        .insert(uri.as_str(), AssetBytes::Shared(old_bytes))
        .unwrap();
    let LoadOutcome::Ready(blueprint) =
        load_native_blueprint_with_sources(&mut provider, &uri, &mut sources).unwrap()
    else {
        panic!("expected the original Native revision");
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
            AssetBytes::Static(b"@fret(1)\ntemplate Main { box { width: 36px; } }"),
        )
        .unwrap();
    assert!(old_snapshot.upgrade().is_some());
    assert!(old_bytes_weak.upgrade().is_some());
    let LoadOutcome::Ready(next) =
        load_native_blueprint_with_sources(&mut provider, &uri, &mut sources).unwrap()
    else {
        panic!("expected the replacement Native revision");
    };
    patch_blueprint(&mut tree, &mut store, &mut mounted, next).unwrap();
    let child = tree.children(mounted.root())[0];
    assert_eq!(tree.style(child).unwrap().width, Length::Px(36.0));
    assert!(old_snapshot.upgrade().is_none());
    assert!(old_bytes_weak.upgrade().is_none());
}
