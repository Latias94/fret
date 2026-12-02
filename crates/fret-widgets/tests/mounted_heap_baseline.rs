use allocation_counter::measure;
use fret_core::{
    NodeKind, NodeStyle, UiTree,
    layout::{FlexDirection, LayoutPass, ViewportMetrics},
    text::TextLayoutCache,
};
use fret_data::{DataStore, UiValue, VirtualRowPool, parse_blueprint};
use fret_widgets::primitives::{WIDGET_TAGS, WidgetKind, Widgets};

#[test]
fn retained_heap_and_warmed_flush_for_mounted_rows_with_controllers() {
    const ROWS: usize = 24;
    let module = parse_blueprint(
        r#"
        template Row {
            state title ""
            state enabled #false
            box role=row height=24 gap=8 flex-shrink=0 flex-direction=row align-items=center {
                text "{title}" flex-grow=1
                toggle width=24 height=16 bind:value="{enabled}"
            }
        }
    "#,
    )
    .unwrap()
    .compile(WIDGET_TAGS)
    .unwrap();
    let rows: Vec<_> = (0..ROWS)
        .map(|index| {
            [
                UiValue::from(format!("Inventory item {index:02}")),
                UiValue::Bool(index % 2 == 0),
            ]
        })
        .collect();
    let mut text = TextLayoutCache::new();
    text.register_font_bytes(ttf_noto_sans::REGULAR);
    let mut fixture = None;
    let mounted = measure(|| {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let root = tree.spawn(
            NodeKind::Box,
            NodeStyle::default().with(|style| style.flex_direction = FlexDirection::Column),
        );
        let mut pool = VirtualRowPool::new(module.clone(), "Row", ROWS, ["title", "enabled"]);
        pool.reconcile(
            &mut tree,
            &mut store,
            root,
            rows.iter()
                .enumerate()
                .map(|(index, values)| (index, values.as_slice())),
        )
        .unwrap();
        let mut widgets = Widgets::default();
        for index in 0..ROWS {
            let mount = pool.row_mount(&index).unwrap();
            let delta = mount.take_delta(&mut store);
            widgets.sync_mount(&mut tree, &store, mount, &delta);
            let row = tree.children(mount.root())[0];
            assert_eq!(
                widgets.kind(tree.children(row)[1]),
                Some(WidgetKind::Toggle)
            );
        }
        fixture = Some((tree, store, pool, widgets));
    });
    let (mut tree, mut store, mut pool, mut widgets) = fixture.unwrap();
    let viewport = ViewportMetrics::new([320.0, 640.0]);
    let laid_out = measure(|| {
        tree.layout(LayoutPass::new(viewport).with_text(&mut text, 1.0));
        widgets.sync_layout(&mut tree);
        pool.flush(&mut tree, &mut store).unwrap();
        widgets.sync_store(&mut tree, &store);
        tree.clear_dirty();
    });
    let path = pool.row_path(&0, "enabled").unwrap();
    let token = pool.slot_token(&0).unwrap();
    let row = tree.children(pool.row_mount(&0).unwrap().root())[0];
    let toggle = tree.children(row)[1];
    let update = |tree: &mut UiTree,
                  store: &mut DataStore,
                  pool: &mut VirtualRowPool<usize>,
                  widgets: &mut Widgets,
                  value| {
        assert!(pool.set_guarded(store, token, path, UiValue::Bool(value)));
        pool.flush(tree, store).unwrap();
        widgets.sync_store(tree, store);
    };
    for value in [false, true, false, true] {
        update(&mut tree, &mut store, &mut pool, &mut widgets, value);
    }
    let noop = measure(|| {
        for _ in 0..128 {
            pool.flush(&mut tree, &mut store).unwrap();
            widgets.sync_store(&mut tree, &store);
        }
    });
    let incremental = measure(|| {
        for frame in 0..127 {
            update(
                &mut tree,
                &mut store,
                &mut pool,
                &mut widgets,
                frame % 2 != 0,
            );
        }
    });
    println!(
        "{ROWS} mounted rows, {ROWS} toggle controllers: mounted_live_bytes={}, laid_out_live_bytes={}, warmed_noop_allocations={}, warmed_incremental_allocations={}",
        mounted.bytes_current,
        mounted.bytes_current + laid_out.bytes_current,
        noop.count_total,
        incremental.count_total
    );
    assert!(mounted.bytes_current > 0);
    assert!(mounted.bytes_current + laid_out.bytes_current > 0);
    assert!(
        !tree
            .semantic_node(toggle)
            .unwrap()
            .flags
            .contains(fret_core::semantics::SemanticsFlags::CHECKED)
    );
    assert_eq!(noop.count_total, 0, "{noop:?}");
    assert_eq!(incremental.count_total, 0, "{incremental:?}");
}
