use fret_core::{NodeKind, NodeStyle, UiTree};
use fret_data::{BlueprintError, DataStore, UiValue, parse_blueprint, patch::MountOptions};
use fret_widgets::virtual_list::{
    BandInsert, NodePool, ScrollAlign, ScrollAnchor, SegmentTree, SizeModel, VirtualAxis,
    VirtualAxisError,
};

#[test]
fn scrolls_to_bands_with_item_alignment_and_clamps_page_offsets() {
    let axis = VirtualAxis::new(
        7,
        2,
        SizeModel::Variable(SegmentTree::new(vec![10.0, 18.0, 60.0, 12.0]).unwrap()),
    )
    .unwrap();
    for (align, offset, expected) in [
        (ScrollAlign::Start, 12.0, 10.0),
        (ScrollAlign::Center, 12.0, 9.0),
        (ScrollAlign::End, 12.0, 8.0),
        (ScrollAlign::Nearest, 9.0, 9.0),
        (ScrollAlign::Nearest, 40.0, 10.0),
    ] {
        assert_eq!(axis.scroll_to_index(2, align, offset, 20.0), Some(expected));
        assert_eq!(axis.scroll_to_index(3, align, offset, 20.0), Some(expected));
    }
    assert_eq!(
        axis.scroll_to_index(4, ScrollAlign::Nearest, 42.0, 20.0),
        Some(42.0)
    );
    assert_eq!(
        axis.scroll_to_index(4, ScrollAlign::Nearest, 72.0, 20.0),
        Some(68.0)
    );
    assert_eq!(
        axis.scroll_to_index(6, ScrollAlign::Start, 20.0, 20.0),
        Some(80.0)
    );
    assert_eq!(
        axis.scroll_to_index(7, ScrollAlign::Start, 20.0, 20.0),
        None
    );
    assert_eq!(axis.page_offset(30.0, 20.0, -2.0), 0.0);
    assert_eq!(axis.page_offset(30.0, 20.0, 1.5), 60.0);
    assert_eq!(axis.page_offset(75.0, 20.0, 1.0), 80.0);
    assert_eq!(axis.page_offset(75.0, f64::INFINITY, 1.0), 0.0);
}

#[test]
fn splice_preserves_anchors_and_is_atomic_on_bad_ranges_or_sizes() {
    let sizes = SegmentTree::new(vec![10.0, 20.0, 30.0, 40.0]).unwrap();
    let mut axis = VirtualAxis::new(7, 2, SizeModel::Variable(sizes)).unwrap();
    let mut frame = axis.begin_frame(35.0, 10.0, ScrollAnchor::Start);
    axis.insert_bands(1, BandInsert::Variable(&[7.0, 8.0]), &mut frame)
        .unwrap();
    assert_eq!(axis.item_count(), 11);
    assert_eq!(axis.plan(&frame, 0, &[], &[]).scroll_offset, 50.0);

    let expected = axis.plan(&frame, 0, &[], &[]);
    for (range, insert, error) in [
        (
            2..20,
            BandInsert::Variable(&[11.0][..]),
            VirtualAxisError::BandRange,
        ),
        (
            2..3,
            BandInsert::Variable(&[f64::INFINITY][..]),
            VirtualAxisError::InvalidSize,
        ),
        (
            2..3,
            BandInsert::Variable(&[f64::MAX, f64::MAX][..]),
            VirtualAxisError::Overflow,
        ),
        (2..3, BandInsert::Uniform(1), VirtualAxisError::SizeModel),
    ] {
        assert_eq!(axis.splice(range, insert, &mut frame), Err(error));
        assert_eq!(axis.total_size(), 115.0);
        assert_eq!(axis.plan(&frame, 0, &[], &[]), expected);
    }

    axis.splice(3..5, BandInsert::Variable(&[13.0]), &mut frame)
        .unwrap();
    assert_eq!(axis.plan(&frame, 0, &[], &[]).scroll_offset, 25.0);
    assert_eq!(axis.item_count(), 9);
    let mut end = axis.begin_frame(68.0, 10.0, ScrollAnchor::End);
    axis.remove_bands(4..5, &mut end).unwrap();
    assert_eq!(axis.item_count(), 8);
    assert_eq!(axis.plan(&end, 0, &[], &[]).scroll_offset, 28.0);
    axis.remove_bands(0..4, &mut end).unwrap();
    assert_eq!(axis.item_count(), 0);
    assert_eq!(axis.plan(&end, 0, &[], &[]).scroll_offset, 0.0);
}

#[test]
fn deleting_the_reading_band_at_the_tail_anchors_to_the_last_survivor() {
    let mut axis = VirtualAxis::new(7, 2, SizeModel::Uniform(20.0)).unwrap();
    let mut frame = axis.begin_frame(65.0, 6.0, ScrollAnchor::Start);
    axis.remove_bands(3..4, &mut frame).unwrap();
    assert_eq!(axis.plan(&frame, 0, &[], &[]).scroll_offset, 40.0);

    axis.append(BandInsert::Uniform(1)).unwrap();
    assert_eq!(axis.plan(&frame, 0, &[], &[]).scroll_offset, 40.0);
}

#[test]
fn sticky_headers_use_one_valid_item_per_band_even_at_the_partial_tail() {
    let axis = VirtualAxis::new(8, 3, SizeModel::Uniform(10.0)).unwrap();
    let headers = [0, 1, 1, 4, 5, 6, 8, usize::MAX];
    for (offset, index, push) in [(4.0, 0, -4.0), (12.0, 4, -2.0), (22.0, 6, 0.0)] {
        let frame = axis.begin_frame(offset, 5.0, ScrollAnchor::Start);
        let plan = axis.plan(&frame, 0, &headers, &[]);
        let sticky = plan.sticky.unwrap();
        assert_eq!((sticky.index, sticky.offset), (index, push));
        assert_eq!(plan.indices().filter(|&item| item == index).count(), 1);
    }
    let frame = axis.begin_frame(25.0, 5.0, ScrollAnchor::End);
    assert!(axis.plan(&frame, 0, &[8, usize::MAX], &[]).sticky.is_none());
}

#[test]
fn templated_slots_preserve_survivors_and_prune_the_recycled_subtree() {
    let module = parse_blueprint(
        r#"
        state title "empty"
        template Row { box { text "{title}"; text_input bind:value="{title}"; } }
    "#,
    )
    .unwrap()
    .compile(&[])
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let parent = tree.spawn(NodeKind::Box, NodeStyle::default());
    let mut pool = NodePool::default();
    let mount_row = |tree: &mut UiTree, store: &mut DataStore, key: &usize, slot| {
        tree.append_child(parent, slot).unwrap();
        let mounted = module.mount(tree, store, "Row", MountOptions::default())?;
        let path = store
            .find_path(&mounted.namespace().qualify("title"))
            .unwrap();
        assert!(store.set(path, UiValue::Str(format!("Row {key}").into())));
        store.flush(tree);
        Ok(mounted)
    };
    pool.reconcile_templates(&mut tree, &mut store, [1, 2], mount_row)
        .unwrap();
    let old_slot = pool.get(&1).unwrap();
    let removed_mount = pool.row_mount(&1).unwrap();
    let old_root = removed_mount.root();
    let old_path = store
        .find_path(&removed_mount.namespace().qualify("title"))
        .unwrap();
    let old_field = tree.children(tree.children(old_root)[0])[1];
    let extra_child = tree
        .spawn_child(old_slot, NodeKind::Box, NodeStyle::default())
        .unwrap();
    let surviving_root = pool.row_mount(&2).unwrap().root();
    pool.reconcile_templates(&mut tree, &mut store, [2, 3], mount_row)
        .unwrap();
    assert_eq!(pool.get(&3), Some(old_slot));
    assert_eq!(pool.row_mount(&2).unwrap().root(), surviving_root);
    assert_eq!(tree.kind(old_root), None);
    assert_eq!(tree.kind(old_field), None);
    assert_eq!(tree.kind(extra_child), None);
    assert_eq!(store.get(old_path), None);
    let [new_root] = tree.children(old_slot) else {
        panic!("expected one mounted row")
    };
    assert_eq!(pool.row_mount(&3).unwrap().root(), *new_root);
    let label = tree.children(tree.children(*new_root)[0])[0];
    assert_eq!(tree.kind(label), Some(&NodeKind::Text("Row 3".into())));

    let fail = |_: &mut UiTree, _: &mut DataStore, _: &usize, _| {
        Err(BlueprintError::new(
            Default::default(),
            "row factory failed",
        ))
    };
    assert!(
        pool.reconcile_templates(&mut tree, &mut store, [2, 4], fail)
            .is_err()
    );
    assert_eq!(pool.len(), 1);
    assert_eq!(pool.row_mount(&2).unwrap().root(), surviving_root);
    pool.reconcile_templates(&mut tree, &mut store, [2, 4], mount_row)
        .unwrap();
    assert_eq!(pool.len(), 2);
}

#[test]
fn template_slots_fill_the_list_axis_and_keep_authored_main_sizes() {
    use fret_core::layout::{FlexDirection, LayoutPass, Length, ViewportMetrics};

    let module = parse_blueprint("template Row { box width=20 height=16; }")
        .unwrap()
        .compile(&[])
        .unwrap();
    for (axis, expected) in [
        (FlexDirection::Column, [[100.0, 16.0], [100.0, 44.0]]),
        (FlexDirection::RowReverse, [[20.0, 80.0], [44.0, 80.0]]),
    ] {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let mut pool = NodePool::with_axis(axis);
        pool.reconcile_templates(
            &mut tree,
            &mut store,
            [false, true],
            |tree, store, authored, slot| {
                tree.node_mut(slot)
                    .unwrap()
                    .edit_style(|s| {
                        s.width = Length::Px(100.0);
                        s.height = Length::Px(80.0);
                        s.flex_direction = axis;
                    })
                    .unwrap();
                let mounted = module.mount(tree, store, "Row", MountOptions::default())?;
                if *authored {
                    tree.node_mut(mounted.root())
                        .unwrap()
                        .edit_style(|s| {
                            if axis == FlexDirection::Column {
                                s.height = Length::Px(44.0);
                            } else {
                                s.width = Length::Px(44.0);
                            }
                        })
                        .unwrap();
                }
                Ok(mounted)
            },
        )
        .unwrap();
        tree.layout(LayoutPass::new(ViewportMetrics::new([200.0, 100.0])));
        for (authored, expected) in [false, true].into_iter().zip(expected) {
            let bounds = tree
                .bounds(pool.row_mount(&authored).unwrap().root())
                .unwrap();
            assert_eq!(
                [bounds.width, bounds.height],
                expected,
                "{axis:?}, authored={authored}"
            );
        }
    }
}
