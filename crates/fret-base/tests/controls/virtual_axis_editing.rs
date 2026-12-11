use crate::fixture::find_by_key;

use fret_base::{
    BandInsert, BaseRuntime, CONTROL_TAGS, CollectionItem, ControlEvent, ControlInput, ScrollAlign,
    ScrollAnchor, SegmentTree, SizeModel, VirtualAxis, VirtualAxisError,
};
use fret_core::{
    ChangeSource, EditMode, EditPhase, InputEvent, KeyCode, KeyStroke, NodeKind, NodeStyle,
    PointerButton, PointerId, SeatId, UiTree, input::PointerCapture,
};
use fret_data::{DataStore, UiValue, VirtualRowPool, VirtualRowPoolError, parse_blueprint};

#[test]
fn a_million_bands_with_ten_measurements_keep_only_sparse_runs() {
    const COUNT: usize = 1_000_000;
    let mut axis = None;
    let uniform = allocation_counter::measure(|| {
        axis = VirtualAxis::new(10 * COUNT, 1, SizeModel::Uniform(32.0));
    });
    assert_eq!(uniform.bytes_total, 0);
    assert_eq!(axis.take().unwrap().total_size(), 320_000_000.0);
    let measured: [_; 10] = std::array::from_fn(|i| (1 + i * 99_991, (i + 1) as f64 * 0.125));
    let storage = allocation_counter::measure(|| {
        let mut sparse = VirtualAxis::new(COUNT, 1, SizeModel::Uniform(32.0)).unwrap();
        for (row, extra) in measured {
            assert_eq!(sparse.resize(row, 32.0 + extra), Some(extra));
        }
        axis = Some(sparse);
    });
    let mut axis = axis.unwrap();
    assert!(storage.bytes_current < 4_096, "{storage:?}");
    assert!(storage.bytes_total < 32_768, "{storage:?}");
    let prefix = |row| {
        row as f64 * 32.0
            + measured
                .iter()
                .filter(|&&(index, _)| index < row)
                .map(|&(_, extra)| extra)
                .sum::<f64>()
    };
    for row in (0..COUNT).step_by(391).chain(
        measured
            .into_iter()
            .flat_map(|(index, _)| [index - 1, index, index + 1]),
    ) {
        let offset = prefix(row);
        assert_eq!(axis.prefix(row), offset);
        assert_eq!(axis.lookup(offset), row);
        assert_eq!(axis.lookup(prefix(row + 1) - 0.0625), row);
    }
    assert_eq!(axis.total_size(), prefix(COUNT));
    assert_eq!(axis.lookup(prefix(COUNT)), COUNT);
    for (row, extra) in measured {
        assert_eq!(axis.resize(row, 32.0), Some(-extra));
    }
    assert_eq!(axis.total_size(), 32_000_000.0);
    println!(
        "one million bands, ten measured: {} bytes retained, {} bytes allocated",
        storage.bytes_current, storage.bytes_total
    );
}

#[test]
fn rebasing_preserves_fractional_viewport_and_band_edges_past_thirty_two_million() {
    let row = 1_000_001;
    let axis = VirtualAxis::new(row + 1_000, 1, SizeModel::Uniform(32.125)).unwrap();
    let edge = axis.prefix(row);
    let scroll = edge + 0.0625;
    assert!(edge > 32_000_000.0);
    assert_eq!(axis.lookup(scroll), row);
    assert_eq!(edge as f32, scroll as f32);
    let (origin, local_scroll) = VirtualAxis::rebase_scroll(scroll);
    assert_eq!(origin % 4_096.0, 0.0);
    assert!((0.0..4_096.0).contains(&local_scroll));
    assert_eq!(local_scroll - axis.local_prefix(row, origin), 0.0625);
    assert_eq!(axis.local_prefix(row + 1, origin) - local_scroll, 32.0625);
    assert_eq!(VirtualAxis::rebase_scroll(131_071.75), (0.0, 131_071.75));
    assert_eq!(VirtualAxis::rebase_scroll(131_072.25), (131_072.0, 0.25));
}

#[test]
fn branch_summaries_keep_a_representable_tail_after_a_large_band() {
    let large = (1_u64 << 53) as f64;
    let mut sizes = SegmentTree::new(vec![large, 1.0, 0.75, 1.0]).unwrap();
    assert_eq!(sizes.total(), large + 2.0);
    assert_eq!(sizes.lookup(large), 2);
    assert_eq!(sizes.prefix(sizes.lookup(large)), large);
    assert_eq!(sizes.lookup(large + 2.0), 4);
    assert_eq!(sizes.resize(3, 2.0), Some(1.0));
    assert_eq!(sizes.total(), large + 4.0);
    assert_eq!(sizes.lookup(large + 2.0), 3);
}

#[test]
fn dense_variable_bands_bulk_build_and_resize_single_runs_without_allocating() {
    const COUNT: usize = 4097;
    let mut sizes = None;
    let builds = allocation_counter::measure(|| {
        sizes = SegmentTree::new((0..COUNT).map(|index| 12.0 + (index % 2) as f64).collect());
    });
    let mut sizes = sizes.unwrap();
    assert!(builds.count_total < (COUNT / 2) as u64, "{builds:?}");
    assert_eq!(sizes.len(), COUNT);
    assert_eq!(sizes.total(), 51_212.0);
    assert_eq!(sizes.lookup(sizes.prefix(4096)), 4096);
    let band = 2048;
    let updates = allocation_counter::measure(|| {
        for _ in 0..64 {
            assert_eq!(sizes.resize(band, 14.0), Some(2.0));
            assert_eq!(sizes.total(), 51_214.0);
            assert_eq!(sizes.lookup(sizes.prefix(band + 1)), band + 1);
            assert_eq!(sizes.resize(band, 12.0), Some(-2.0));
        }
    });
    assert_eq!(updates.count_total, 0, "{updates:?}");
}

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
fn nearest_reveal_accounts_for_sticky_and_frozen_insets_in_one_write() {
    let axis = VirtualAxis::new(10, 1, SizeModel::Uniform(20.0)).unwrap();
    let reveal = |index, offset| {
        axis.scroll_to_index_with_insets(index, ScrollAlign::Nearest, offset, 60.0, [20.0, 0.0])
    };
    let offset = reveal(3, 80.0).unwrap();
    assert_eq!(offset, 40.0);
    assert_eq!(reveal(3, offset), Some(40.0));
    assert_eq!(reveal(3, 41.0), Some(40.0));
    assert_eq!(reveal(3, 21.0), Some(21.0));
    assert_eq!(reveal(3, 19.0), Some(20.0));
    assert_eq!(reveal(0, -10.0), Some(0.0));
    assert_eq!(reveal(9, 500.0), Some(axis.scroll_limit(60.0)));
    for (alignment, expected) in [
        (ScrollAlign::Start, 40.0),
        (ScrollAlign::Center, 37.5),
        (ScrollAlign::End, 35.0),
    ] {
        assert_eq!(
            axis.scroll_to_band_with_insets(3, alignment, 0.0, 60.0, 20.0, 15.0),
            Some(expected)
        );
    }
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
@fret(1)
export component Row() {
    state title: String = "empty"
    state checked: Bool = false
    row {
        text(title)
        text_input(value <=> title)
    }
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
    assert!(!pool.set_guarded(
        &tree,
        &mut store,
        old_token,
        second_path,
        "wrong slot".into()
    ));
    assert!(pool.set_guarded(&tree, &mut store, old_token, checked, UiValue::Bool(true)));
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
    assert_eq!(
        tree.text_content(label).map(|text| text.as_str()),
        Some("Row 3")
    );

    let parked_token = pool.slot_token(&3).unwrap();
    assert!(parked_token.generation > old_token.generation);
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
    let returned = pool.slot_token(&1).unwrap();
    assert!(returned.generation > parked_token.generation);
    assert!(pool.accepts_slot_token(returned));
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
fn pooled_list_focus_resolves_only_the_requested_key_and_pins_its_editor() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut runtime = BaseRuntime::default();
    let mount = runtime
        .mount(
            &mut tree,
            &mut store,
            parse_blueprint(
                r#"@fret(1)
export component Spool() {
    listbox &list(key: "list") { host_slot &rows(key: "rows") as export part content }
}"#,
            )
            .unwrap(),
            "Spool",
            Default::default(),
        )
        .unwrap();
    let surface = mount.root();
    let owner = find_by_key(&tree, &store, &mount, surface, "list").unwrap();
    let id = runtime.control(owner).unwrap();
    let module = parse_blueprint(
        r#"
@fret(1)
export component Row() {
    state title: String = ""
    row {
        text_input &editor(key: "editor", value <=> title)
    }
}
"#,
    )
    .unwrap()
    .compile(&[])
    .unwrap();
    let mut pool = VirtualRowPool::new(module, "Row", 2, ["title"]);
    let items = ["first", "wrong", "requested"].map(|key| CollectionItem::new(key, key));
    let values = items
        .each_ref()
        .map(|item| [UiValue::from(item.label.as_str())]);
    let window = |runtime: &mut BaseRuntime,
                  tree: &mut UiTree,
                  store: &mut DataStore,
                  pool: &mut VirtualRowPool<smol_str::SmolStr>,
                  indices: &[usize]| {
        runtime.reconcile_collection_window(
            tree,
            store,
            id,
            pool,
            indices.iter().map(|&index| (index, &values[index][..])),
        )
    };
    let active = |tree: &UiTree| tree.semantic_node(owner).unwrap().active_descendant;
    assert!(runtime.set_collection_items(&mut tree, id, items.to_vec()));
    assert!(window(&mut runtime, &mut tree, &mut store, &mut pool, &[0]).unwrap());
    let first = active(&tree).unwrap();
    assert!(tree.set_focus_in(surface, owner));
    assert!(
        runtime
            .dispatch(
                &mut tree,
                &mut store,
                surface,
                InputEvent::KeyDown {
                    stroke: KeyStroke::logical(KeyCode::End, Default::default()),
                    repeat: false
                },
                Default::default(),
            )
            .consumed
    );
    assert_eq!(
        runtime.collection(id).unwrap().pending_focus_index(&tree),
        Some(2)
    );
    assert_eq!(tree.focused(), Some(owner));
    assert_eq!(active(&tree), Some(first));

    assert!(window(&mut runtime, &mut tree, &mut store, &mut pool, &[1]).unwrap());
    assert_eq!(pool.row_mount(&items[1].key).unwrap().root(), first);
    assert_eq!(
        runtime.collection(id).unwrap().pending_focus_index(&tree),
        Some(2)
    );
    assert_eq!(tree.focused(), Some(owner));
    assert_eq!(active(&tree), None);
    assert!(window(&mut runtime, &mut tree, &mut store, &mut pool, &[2]).unwrap());
    let token = pool.slot_token(&items[2].key).unwrap();
    let row = pool.row_mount(&items[2].key).unwrap().root();
    assert_eq!(
        runtime.collection(id).unwrap().pending_focus_index(&tree),
        None
    );
    assert_eq!(tree.focused(), Some(owner));
    assert_eq!(active(&tree), Some(row));

    let editor = find_by_key(
        &tree,
        &store,
        pool.row_mount(&items[2].key).unwrap(),
        row,
        "editor",
    )
    .unwrap();
    assert!(tree.set_focus_in(surface, editor));
    assert!(tree.is_text_editing(editor));
    assert!(
        tree.dispatch(
            surface,
            InputEvent::ImePreedit {
                text: "林".into(),
                selection_utf16: None,
            },
            Default::default()
        )
        .consumed
    );
    assert!(matches!(
        window(&mut runtime, &mut tree, &mut store, &mut pool, &[0, 1]),
        Err(VirtualRowPoolError::Capacity(2))
    ));
    assert!(window(&mut runtime, &mut tree, &mut store, &mut pool, &[0]).unwrap());
    assert_eq!(pool.slot_token(&items[2].key), Some(token));
    assert_eq!(active(&tree), Some(row));
    assert_eq!(tree.focused(), Some(editor));
    assert!(tree.marked_range_utf16(editor).is_some());
    assert_eq!(pool.resident_slots(), 2);

    let mut disabled = items.to_vec();
    disabled[2].disabled = true;
    assert!(runtime.set_collection_items(&mut tree, id, disabled));
    assert!(window(&mut runtime, &mut tree, &mut store, &mut pool, &[0, 1]).unwrap());
    assert!(!pool.accepts_slot_token(token));
    assert_ne!(tree.focused(), Some(editor));
    assert!(tree.marked_range_utf16(editor).is_none());
    assert!(tree.pending_actions().is_empty());

    assert!(runtime.set_collection_items(&mut tree, id, items.to_vec()));
    let nested = owner;
    for change in ["delete", "disable", "nested surface", "surface"] {
        let surface = tree.parent(surface).unwrap_or(surface);
        assert!(runtime.focus_collection_item(
            &mut tree,
            surface,
            id,
            "requested",
            SeatId::PRIMARY
        ));
        match change {
            "delete" => assert!(runtime.set_collection_items(&mut tree, id, items[..2].to_vec())),
            "disable" => {
                let mut disabled = items.to_vec();
                disabled[2].disabled = true;
                assert!(runtime.set_collection_items(&mut tree, id, disabled));
            }
            "nested surface" => assert!(tree.set_focus_in(nested, owner)),
            "surface" => {
                let next = tree.spawn(NodeKind::Box, NodeStyle::default());
                tree.append_child(next, surface).unwrap();
                assert!(tree.set_focus_in(next, owner));
            }
            _ => unreachable!(),
        }
        assert_eq!(
            runtime.collection(id).unwrap().pending_focus_index(&tree),
            None,
            "{change}"
        );
        assert!(runtime.set_collection_items(&mut tree, id, items.to_vec()));
        assert!(window(&mut runtime, &mut tree, &mut store, &mut pool, &[0, 2]).unwrap());
        let rebound = pool.row_mount(&items[2].key).unwrap().root();
        assert_eq!(tree.focused(), Some(owner), "{change}");
        assert_ne!(active(&tree), Some(rebound), "{change}");
        assert!(window(&mut runtime, &mut tree, &mut store, &mut pool, &[0]).unwrap());
    }
}

#[test]
fn pooled_list_pins_active_controller_edits_and_captured_descendants() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut runtime = BaseRuntime::default();
    let mount = runtime
        .mount(
            &mut tree,
            &mut store,
            parse_blueprint(
                r#"@fret(1)
export component Main() {
    listbox &list(key: "list") { host_slot &rows(key: "rows") as export part content }
}"#,
            )
            .unwrap(),
            "Main",
            Default::default(),
        )
        .unwrap();
    let surface = mount.root();
    let list = runtime
        .control(find_by_key(&tree, &store, &mount, surface, "list").unwrap())
        .unwrap();
    let row = parse_blueprint(
        r#"
@fret(1)
export component Row() {
    slider &slider(key: "slider", default_value: 10) {
        row as export part track
        row &thumb(key: "thumb") as export part thumb
    }
    row &gesture(key: "gesture")
}
"#,
    )
    .unwrap()
    .compile(CONTROL_TAGS)
    .unwrap();
    let mut pool = VirtualRowPool::new(row, "Row", 3, std::iter::empty::<&str>());
    let items = ["edit", "capture", "visible"].map(|key| CollectionItem::new(key, key));
    assert!(runtime.set_collection_items(&mut tree, list, items.to_vec()));
    let window = |runtime: &mut BaseRuntime,
                  tree: &mut UiTree,
                  store: &mut DataStore,
                  pool: &mut VirtualRowPool<smol_str::SmolStr>,
                  indices: &[usize]| {
        runtime.reconcile_collection_window(
            tree,
            store,
            list,
            pool,
            indices.iter().map(|&index| (index, &[][..])),
        )
    };
    assert!(window(&mut runtime, &mut tree, &mut store, &mut pool, &[0, 1]).unwrap());
    let [edit, captured, _] = items.map(|item| item.key);
    let edit_mount = pool.row_mount(&edit).unwrap();
    runtime.attach(&mut tree, &mut store, edit_mount).unwrap();
    let slider = find_by_key(&tree, &store, edit_mount, edit_mount.root(), "slider").unwrap();
    let id = runtime.control(slider).unwrap();
    let thumb = find_by_key(&tree, &store, edit_mount, slider, "thumb").unwrap();
    let input = |event| ControlInput {
        target: thumb,
        source: ChangeSource::Keyboard,
        seat: SeatId::PRIMARY,
        event,
    };
    let edit_key = runtime
        .handle(&mut tree, &mut store, surface, input(ControlEvent::Begin))
        .unwrap();
    let target = find_by_key(
        &tree,
        &store,
        pool.row_mount(&captured).unwrap(),
        pool.row_mount(&captured).unwrap().root(),
        "gesture",
    )
    .unwrap();
    let capture = PointerCapture {
        id: PointerId::Touch(7),
        button: PointerButton::Primary,
        target,
        pointer_lock: false,
        cancel_on_escape: true,
    };
    assert!(tree.capture_pointer(capture));
    let tokens = [&edit, &captured].map(|key| pool.slot_token(key).unwrap());

    assert!(window(&mut runtime, &mut tree, &mut store, &mut pool, &[2]).unwrap());
    assert!(
        tokens
            .into_iter()
            .all(|token| pool.accepts_slot_token(token))
    );
    assert_eq!(runtime.state(id).unwrap().edit_key(), Some(edit_key));
    assert_eq!(tree.pointer_capture(capture.id), Some(capture));

    assert_eq!(
        runtime.handle(&mut tree, &mut store, surface, input(ControlEvent::Cancel)),
        Some(edit_key)
    );
    assert!(tree.release_pointer_capture(capture.id, target));
    assert!(window(&mut runtime, &mut tree, &mut store, &mut pool, &[2]).unwrap());
    assert!(
        tokens
            .into_iter()
            .all(|token| !pool.accepts_slot_token(token))
    );
}

#[test]
fn pooled_select_retires_pending_focus_when_the_popup_closes() {
    use fret_core::layout::{LayoutPass, ViewportMetrics};

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut runtime = BaseRuntime::default();
    let mount = runtime
        .mount(
            &mut tree,
            &mut store,
            parse_blueprint(
                r#"
@fret(1)
export component Picker() {
    select &picker(key: "picker", w: 180px) {
        row &opener(key: "opener", w: 100px, h: 30px) as export part trigger
        host_slot &rows(key: "rows", w: 100px) as export part content
    }
}
"#,
            )
            .unwrap(),
            "Picker",
            Default::default(),
        )
        .unwrap();
    let surface = mount.root();
    let opener = find_by_key(&tree, &store, &mount, surface, "opener").unwrap();
    let id = runtime
        .control(find_by_key(&tree, &store, &mount, surface, "picker").unwrap())
        .unwrap();
    let template = parse_blueprint(
        r#"@fret(1)
export component Row() {
    row(h: 24px)
}"#,
    )
    .unwrap()
    .compile(&[])
    .unwrap();
    let mut pool = VirtualRowPool::new(template, "Row", 1, std::iter::empty::<&str>());
    assert!(
        runtime.set_collection_items(
            &mut tree,
            id,
            ["first", "last"]
                .into_iter()
                .map(|key| CollectionItem::new(key, key))
                .collect(),
        )
    );
    assert!(
        runtime
            .reconcile_collection_window(&mut tree, &mut store, id, &mut pool, [(0, &[][..])])
            .unwrap()
    );
    let layout = |tree: &mut UiTree| tree.layout(LayoutPass::new(ViewportMetrics::new([200.0; 2])));
    layout(&mut tree);
    assert!(runtime.open_collection(&mut tree, surface, id, SeatId::PRIMARY));
    layout(&mut tree);
    let first = pool.row_mount(&"first".into()).unwrap().root();
    let active = |tree: &UiTree| tree.semantic_node(opener).unwrap().active_descendant;
    assert_eq!(active(&tree), Some(first));
    assert!(runtime.focus_collection_item(&mut tree, surface, id, "last", SeatId::PRIMARY));
    assert_eq!(tree.focused(), Some(opener));
    assert_eq!(active(&tree), Some(first));
    assert_eq!(
        runtime.collection(id).unwrap().pending_focus_index(&tree),
        Some(1)
    );

    runtime.dispatch(
        &mut tree,
        &mut store,
        surface,
        InputEvent::KeyDown {
            stroke: KeyStroke::logical(KeyCode::Escape, Default::default()),
            repeat: false,
        },
        Default::default(),
    );
    let attempt = tree.drain_dismiss_attempts().next().unwrap();
    assert!(runtime.resolve_collection_dismissal(&mut tree, &store, attempt, true));
    assert_eq!(
        runtime.collection(id).unwrap().pending_focus_index(&tree),
        None
    );
    assert!(runtime.open_collection(&mut tree, surface, id, SeatId::PRIMARY));
    assert!(
        runtime
            .reconcile_collection_window(&mut tree, &mut store, id, &mut pool, [(1, &[][..])])
            .unwrap()
    );
    assert_eq!(pool.row_mount(&"last".into()).unwrap().root(), first);
    assert_eq!(tree.focused(), Some(opener));
    assert_eq!(active(&tree), None);
}

#[test]
fn template_slots_fill_the_list_axis_and_keep_authored_main_sizes() {
    use fret_core::layout::{FlexDirection, LayoutPass, Length, ViewportMetrics};

    let module = parse_blueprint(
        r#"
@fret(1)
export component Row() {
    state width: Int = 20
    state height: Int = 16
    row(w: width * 1px, h: height * 1px)
}
"#,
    )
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
