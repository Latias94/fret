use fret_base::{
    BandInsert, ScrollAlign, ScrollAnchor, SegmentTree, SizeModel, VirtualAxis, VirtualAxisError,
};
use fret_core::{ChangeSource, EditMode, EditPhase, NodeKind, NodeStyle, UiTree};
use fret_data::{DataStore, UiValue, VirtualRowPool, VirtualRowPoolError, parse_blueprint};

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
    axis.splice(1..1, BandInsert::Variable(&[7.0, 8.0]), &mut frame)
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
    axis.splice(4..5, BandInsert::Variable(&[]), &mut end)
        .unwrap();
    assert_eq!(axis.item_count(), 8);
    assert_eq!(axis.plan(&end, 0, &[], &[]).scroll_offset, 28.0);
    axis.splice(0..4, BandInsert::Variable(&[]), &mut end)
        .unwrap();
    assert_eq!(axis.item_count(), 0);
    assert_eq!(axis.plan(&end, 0, &[], &[]).scroll_offset, 0.0);
}

#[test]
fn deleting_the_reading_band_at_the_tail_anchors_to_the_last_survivor() {
    let mut axis = VirtualAxis::new(7, 2, SizeModel::Uniform(20.0)).unwrap();
    let mut frame = axis.begin_frame(65.0, 6.0, ScrollAnchor::Start);
    axis.splice(3..4, BandInsert::Uniform(0), &mut frame)
        .unwrap();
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
fn templated_slots_reject_invalid_rebinds_and_keep_fixed_state_paths() {
    let module = parse_blueprint(
        r#"
        template Row {
            state title: string = "empty"
            state checked #false
            box { text "{title}"; text_input bind:value="{title}"; }
        }
    "#,
    )
    .unwrap()
    .compile(&[])
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let parent = tree.spawn(NodeKind::Box, NodeStyle::default());
    let mut pool = VirtualRowPool::new(module, "Row", 2, ["title"]);
    let first = [UiValue::from("Row 1")];
    let second = [UiValue::from("Row 2")];
    let third = [UiValue::from("Row 3")];
    pool.reconcile(
        &mut tree,
        &mut store,
        parent,
        [(1, &first[..]), (2, &second[..])],
    )
    .unwrap();
    let first_mount = pool.row_mount(&1).unwrap();
    let old_root = first_mount.root();
    let old_path = pool.row_path(&1, "title").unwrap();
    let checked = first_mount
        .local_path(first_mount.root_instance(), "checked")
        .unwrap();
    let old_token = pool.slot_token(&1).unwrap();
    let second_path = pool.row_path(&2, "title").unwrap();
    assert!(!pool.set_guarded(&mut store, old_token, second_path, "wrong slot".into()));
    assert!(pool.set_guarded(&mut store, old_token, checked, UiValue::Bool(true)));
    tree.emit_path_edit(
        parent,
        old_path,
        EditMode::Absolute("late write".into()),
        EditPhase::Commit,
        ChangeSource::Programmatic,
    );
    let action = tree.drain_actions().next().unwrap();
    let deferred = pool.guard_action(&tree, &store, action).unwrap();
    let surviving_root = pool.row_mount(&2).unwrap().root();
    assert!(matches!(
        pool.reconcile(
            &mut tree,
            &mut store,
            parent,
            [(2, &second[..]), (3, &[UiValue::I64(3)][..])]
        ),
        Err(VirtualRowPoolError::InvalidValue(_))
    ));
    assert!(pool.accepts_slot_token(old_token));
    assert_eq!(store.get(old_path), Some(&first[0]));

    pool.reconcile(
        &mut tree,
        &mut store,
        parent,
        [(2, &second[..]), (3, &third[..])],
    )
    .unwrap();
    assert_eq!(pool.row_mount(&2).unwrap().root(), surviving_root);
    assert_eq!(pool.row_mount(&3).unwrap().root(), old_root);
    assert_eq!(pool.row_path(&3, "title"), Some(old_path));
    assert!(pool.validate_action(&tree, deferred).is_none());
    assert_eq!(store.get(checked), Some(&UiValue::Bool(false)));
    let label = tree.children(tree.children(old_root)[0])[0];
    assert_eq!(tree.kind(label), Some(&NodeKind::Text("Row 3".into())));

    let parked_token = pool.slot_token(&3).unwrap();
    pool.reconcile(&mut tree, &mut store, parent, [(2, &second[..])])
        .unwrap();
    assert_eq!(pool.resident_slots(), 2);
    assert!(!pool.accepts_slot_token(parked_token));
    assert_eq!(
        tree.style(old_root).unwrap().display,
        fret_core::layout::Display::None
    );
    pool.reconcile(
        &mut tree,
        &mut store,
        parent,
        [(2, &second[..]), (1, &first[..])],
    )
    .unwrap();
    assert_eq!(pool.row_mount(&1).unwrap().root(), old_root);
    assert!(!pool.accepts_slot_token(old_token));
    assert!(pool.accepts_slot_token(pool.slot_token(&1).unwrap()));
    pool.unmount(&mut tree, &mut store).unwrap();
    assert!(tree.children(parent).is_empty());
    pool.reconcile(&mut tree, &mut store, parent, [(1, &first[..])])
        .unwrap();
    assert_eq!(
        pool.slot_token(&1).unwrap().generation,
        old_token.generation
    );
    assert!(!pool.accepts_slot_token(old_token));
}

#[test]
fn template_slots_fill_the_list_axis_and_keep_authored_main_sizes() {
    use fret_core::layout::{FlexDirection, LayoutPass, Length, ViewportMetrics};

    let module = parse_blueprint("template Row { state width 20; state height 16; box width=\"{width}\" height=\"{height}\"; }")
        .unwrap()
        .compile(&[])
        .unwrap();
    for (axis, expected) in [
        (FlexDirection::Column, [[100.0, 16.0], [100.0, 44.0]]),
        (FlexDirection::RowReverse, [[20.0, 80.0], [44.0, 80.0]]),
    ] {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let parent = tree.spawn(
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.width = Length::Px(100.0);
                style.height = Length::Px(80.0);
                style.flex_direction = axis;
            }),
        );
        let mut pool =
            VirtualRowPool::new(module.clone(), "Row", 2, ["width", "height"]).with_axis(axis);
        let basic = [UiValue::I64(20), UiValue::I64(16)];
        let large = match axis {
            FlexDirection::Column => [UiValue::I64(20), UiValue::I64(44)],
            _ => [UiValue::I64(44), UiValue::I64(16)],
        };
        pool.reconcile(
            &mut tree,
            &mut store,
            parent,
            [(false, &basic[..]), (true, &large[..])],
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
