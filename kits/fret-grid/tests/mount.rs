use fret_core::{NodeKind, PseudoState, UiTree, UiValue};
use fret_data::{
    DataStore, parse_blueprint,
    patch::{mount_blueprint_with_tags, patch_blueprint},
};
use fret_grid::{
    Cell, DATA_GRID_TAG, GridError, GridItem, GridMounts, GridSection, GridSlot, PoolChange,
};

const SOURCE: &str = r#"
    template AssetGrid {
        data_grid id=assets tile-width="{tile}" tile-height=20 header-height=8 width=90 height=60 overflow=clip
    }
"#;

#[test]
fn tag_delta_reconfigures_in_place_and_reclaims_slots_when_retagged() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let tile = store.path("tile");
    store.set(tile, UiValue::I64(30));
    let mut mounted = mount_blueprint_with_tags(
        &mut tree,
        &mut store,
        parse_blueprint(SOURCE).unwrap(),
        "AssetGrid",
        None,
        &[DATA_GRID_TAG],
    )
    .unwrap();
    let id = tree.children(mounted.root())[0];
    assert_eq!(mounted.tag(id), Some(DATA_GRID_TAG.tag));
    let mut runtime = GridMounts::default();
    let delta = mounted.take_delta();
    assert!(runtime.apply_delta(&mut tree, &mounted, &delta).is_empty());

    let grid = runtime.get_mut(id).unwrap();
    grid.set_viewport([90.0, 60.0]).unwrap();
    grid.set_sections(vec![GridSection {
        items: (0..12)
            .map(|key| GridItem {
                key,
                value: UiValue::I64(i64::from(key)),
            })
            .collect(),
        ..Default::default()
    }])
    .unwrap();
    grid.select_marquee([0.0, 0.0], [20.0, 19.0], false);
    grid.scroll_to([0.0, 12.0]);
    grid.sync_nodes(&mut tree, id, &[], |tree, change| {
        if let PoolChange::Bind {
            key: GridSlot::Item(key),
            node,
            ..
        } = change
        {
            tree.set_text(node, format!("Asset {key}")).unwrap();
        }
    })
    .unwrap();
    let slot = grid.node(GridSlot::Item(0)).unwrap();
    assert_eq!(grid.lanes(), 3);
    assert!(tree.pseudo_state(slot).contains(PseudoState::SELECTED));

    let invalid = SOURCE.replace("tile-height=20", "tile-height=#true");
    assert!(
        patch_blueprint(
            &mut tree,
            &mut store,
            &mut mounted,
            parse_blueprint(&invalid).unwrap()
        )
        .is_err()
    );
    assert!(mounted.take_delta().props_changed.is_empty());

    store.set(tile, UiValue::Bool(false));
    mounted.flush(&mut tree, &mut store).unwrap();
    let delta = mounted.take_delta();
    let errors = runtime.apply_delta(&mut tree, &mounted, &delta);
    assert!(
        matches!(errors.as_slice(), [(node, GridError::InvalidProp("tile-width"))] if *node == id)
    );
    assert_eq!(runtime.get(id).unwrap().lanes(), 3);

    store.set(tile, UiValue::F64(44.5));
    mounted.flush(&mut tree, &mut store).unwrap();
    let changed = SOURCE.replace("tile-height=20", "tile-height=25");
    patch_blueprint(
        &mut tree,
        &mut store,
        &mut mounted,
        parse_blueprint(&changed).unwrap(),
    )
    .unwrap();
    let delta = mounted.take_delta();
    assert_eq!(delta.props_changed, [id]);
    assert!(runtime.apply_delta(&mut tree, &mounted, &delta).is_empty());
    let grid = runtime.get_mut(id).unwrap();
    assert_eq!(tree.children(mounted.root()), &[id]);
    assert_eq!(grid.lanes(), 2);
    assert_eq!(grid.scroll_offset(), [0.0, 12.0]);
    assert_eq!(grid.content_size(), [89.0, 150.0]);
    grid.sync_nodes(&mut tree, id, &[], |_, _| {}).unwrap();
    assert_eq!(grid.node(GridSlot::Item(0)), Some(slot));
    assert_eq!(tree.kind(slot), Some(&NodeKind::Text("Asset 0".into())));
    assert!(grid.selected().contains(&0));

    let retagged = "template AssetGrid { box id=assets; }";
    patch_blueprint(
        &mut tree,
        &mut store,
        &mut mounted,
        parse_blueprint(retagged).unwrap(),
    )
    .unwrap();
    let delta = mounted.take_delta();
    assert!(runtime.apply_delta(&mut tree, &mounted, &delta).is_empty());
    assert_eq!(tree.children(mounted.root()), &[id]);
    assert!(runtime.get(id).is_none());
    assert!(tree.children(id).is_empty());
    assert!(tree.kind(slot).is_none());
}

#[test]
fn matrix_bindings_preserve_runtime_sizes_and_reject_shrinking_over_items() {
    let source = r#"
        template Inventory {
            data_grid id=inventory row-heights="{rows}" column-widths="{columns}" width=90 anchor-end=#true
        }
    "#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let rows = store.path("rows");
    let columns = store.path("columns");
    store.set(
        rows,
        UiValue::List(vec![UiValue::F64(5.5), UiValue::I64(10)].into()),
    );
    store.set(
        columns,
        UiValue::List(vec![UiValue::I64(10), UiValue::I64(30)].into()),
    );
    let mut mounted = mount_blueprint_with_tags(
        &mut tree,
        &mut store,
        parse_blueprint(source).unwrap(),
        "Inventory",
        None,
        &[DATA_GRID_TAG],
    )
    .unwrap();
    let id = tree.children(mounted.root())[0];
    let mut runtime = GridMounts::default();
    let delta = mounted.take_delta();
    assert!(runtime.apply_delta(&mut tree, &mounted, &delta).is_empty());
    let grid = runtime.get_mut(id).unwrap();
    let stored = Cell::new(1, 1);
    grid.insert_cell(
        stored,
        GridItem {
            key: 10,
            value: UiValue::Bool(true),
        },
    )
    .unwrap();
    grid.resize_column(0, 12.0).unwrap();
    assert_eq!(grid.content_size(), [42.0, 15.5]);

    let changed = source.replace("width=90", "width=100");
    patch_blueprint(
        &mut tree,
        &mut store,
        &mut mounted,
        parse_blueprint(&changed).unwrap(),
    )
    .unwrap();
    let delta = mounted.take_delta();
    assert!(runtime.apply_delta(&mut tree, &mounted, &delta).is_empty());
    assert_eq!(runtime.get(id).unwrap().content_size(), [42.0, 15.5]);

    store.set(columns, UiValue::List(vec![UiValue::I64(9)].into()));
    mounted.flush(&mut tree, &mut store).unwrap();
    let delta = mounted.take_delta();
    let errors = runtime.apply_delta(&mut tree, &mounted, &delta);
    assert!(matches!(errors.as_slice(), [(node, GridError::OutOfBounds)] if *node == id));
    let grid = runtime.get(id).unwrap();
    assert_eq!(grid.content_size(), [42.0, 15.5]);
    assert_eq!(grid.item_at(stored).unwrap().key, 10);

    let delta = mounted.unmount(&mut tree, &mut store);
    runtime.unmount(&mut tree, &delta);
    assert!(runtime.get(id).is_none());
}
