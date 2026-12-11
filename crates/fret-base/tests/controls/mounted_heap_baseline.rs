use allocation_counter::measure;
use fret_base::{BaseDelta, BaseRuntime, CONTROL_TAGS, ControlKind, PartId};
use fret_core::{
    NodeKind, NodeStyle, UiTree,
    layout::{FlexDirection, LayoutPass, ViewportMetrics},
    semantics::SemanticsFlags,
    text::TextLayoutCache,
};
use fret_data::{DataStore, UiValue, VirtualRowPool, parse_blueprint, patch::MountDelta};

#[test]
fn warmed_flush_with_many_dirty_controller_bindings_allocates_nothing() {
    use std::fmt::Write;

    const COUNT: usize = 24;
    let mut source =
        String::from("@fret(1)\nextern readonly enabled: Bool\nexport component Main() { col {\n");
    for index in 0..COUNT {
        writeln!(
            source,
            "toggle &toggle_{index}(value: enabled) {{ row as export part trigger }}"
        )
        .unwrap();
        writeln!(
            source,
            "row &output_{index}(opacity: &toggle_{index}.value ? 1.0 : 0.5)"
        )
        .unwrap();
    }
    source.push_str("} }\n");
    let mut store = DataStore::new();
    let input = store.path("enabled");
    assert!(store.set(input, false.into()));
    let (mut base, mut tree, mut store, mut mount) = crate::common::mount(&source, "Main", store);
    let nodes: [_; COUNT] = std::array::from_fn(|index| {
        (
            base.control(mount.named_node(&format!("toggle_{index}")).unwrap())
                .unwrap(),
            mount.named_node(&format!("output_{index}")).unwrap(),
        )
    });
    let mut flush = |value| {
        assert!(store.set(input, UiValue::Bool(value)));
        let allocations = measure(|| base.flush(&mut tree, &mut store, &mut mount).unwrap());
        for &(id, output) in &nodes {
            assert_eq!(
                base.state(id).unwrap().accepted_value(),
                &UiValue::Bool(value)
            );
            assert_eq!(
                tree.style(output).unwrap().opacity,
                if value { 1.0 } else { 0.5 }
            );
        }
        tree.clear_dirty();
        allocations
    };
    flush(true);
    flush(false);
    for value in [true, false] {
        let allocations = flush(value);
        assert_eq!(allocations.bytes_total, 0, "{allocations:?}");
    }
}

#[test]
fn retained_heap_and_warmed_flush_for_mounted_rows_with_controllers() {
    const ROWS: usize = 24;
    let module = parse_blueprint(
        r#"
@fret(1)
export component Row() {
    state title: String = ""
    state enabled: Bool = false
    row(role: .row, h: 24px, gap: 8px, align_y: .center) {
        text(title, w: 1fr)
        toggle(w: 24px, h: 16px, value <=> enabled) {
            row(w: 24px, h: 16px) as export part trigger
        }
    }
}
"#,
    )
    .unwrap()
    .compile(CONTROL_TAGS)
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
        let mut controls = BaseRuntime::default();
        for index in 0..ROWS {
            let mount = pool.row_mount(&index).unwrap();
            controls.attach(&mut tree, &mut store, mount).unwrap();
            let _ = mount.take_delta(&mut store);
            let row = tree.children(mount.root())[0];
            let id = controls.control(tree.children(row)[1]).unwrap();
            assert_eq!(controls.state(id).unwrap().spec().kind, ControlKind::Toggle);
        }
        fixture = Some((tree, store, pool, controls));
    });
    let (mut tree, mut store, mut pool, mut controls) = fixture.unwrap();
    let mut mount_delta = MountDelta::default();
    let mut base_delta = BaseDelta::default();
    let mut flush = |tree: &mut UiTree,
                     store: &mut DataStore,
                     pool: &mut VirtualRowPool<usize>,
                     controls: &mut BaseRuntime| {
        pool.flush(tree, store).unwrap();
        for index in 0..ROWS {
            let mount = pool.row_mount(&index).unwrap();
            mount.take_delta_into(store, &mut mount_delta);
            controls.reconcile(tree, store, mount, &mount_delta);
        }
        controls.take_delta_into(&mut base_delta);
        tree.clear_dirty();
    };
    let viewport = ViewportMetrics::new([320.0, 640.0]);
    let laid_out = measure(|| {
        tree.layout(LayoutPass::new(viewport).with_text(&mut text, 1.0));
        flush(&mut tree, &mut store, &mut pool, &mut controls);
    });
    let rows: [_; ROWS] = std::array::from_fn(|index| {
        let path = pool.row_path(&index, "enabled").unwrap();
        let token = pool.slot_token(&index).unwrap();
        let row = tree.children(pool.row_mount(&index).unwrap().root())[0];
        let toggle = controls.control(tree.children(row)[1]).unwrap();
        let trigger = controls
            .state(toggle)
            .unwrap()
            .part(PartId("trigger"))
            .unwrap();
        (path, token, trigger, index % 2 == 0)
    });
    for (path, token, _, initial) in rows {
        for enabled in [!initial, initial] {
            assert!(pool.set_guarded(&tree, &mut store, token, path, UiValue::Bool(enabled)));
            flush(&mut tree, &mut store, &mut pool, &mut controls);
        }
    }
    let noop = measure(|| {
        for _ in 0..128 {
            flush(&mut tree, &mut store, &mut pool, &mut controls);
        }
    });
    let incremental = measure(|| {
        for frame in 0..127 {
            let (path, token, trigger, initial) = rows[frame % ROWS];
            let enabled = initial ^ (frame / ROWS).is_multiple_of(2);
            assert!(pool.set_guarded(&tree, &mut store, token, path, UiValue::Bool(enabled)));
            flush(&mut tree, &mut store, &mut pool, &mut controls);
            assert_eq!(
                tree.semantic_node(trigger)
                    .unwrap()
                    .flags
                    .contains(SemanticsFlags::CHECKED),
                enabled,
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
    assert_eq!(noop.count_total, 0, "{noop:?}");
    assert_eq!(incremental.count_total, 0, "{incremental:?}");
}
