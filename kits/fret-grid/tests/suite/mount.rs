use std::sync::Arc;

use fret_core::semantics::SemanticsRole;
use fret_core::{NodeKind, NodeStyle, PseudoState, RemovalLagged, UiTree, UiValue};
use fret_data::{
    DataStore,
    expr::CompiledExpr,
    parse_blueprint,
    patch::{MountDelta, MountOptions, patch_blueprint},
};
use fret_grid::{
    Cell, DATA_GRID_TAG, GridError, GridItem, GridMounts, GridOptions, GridSection, GridSlot,
    PoolChange, ScrollAnchor,
};

const SOURCE: &str = r#"@fret(1)

template AssetGrid {
    data_grid &assets {
        tile-width: tile
        tile-height: 20
        header-height: 8
        width: 90px
        height: 60px
        clip-children: true
    }
}
"#;
const TRACK_CHANGES: MountOptions = MountOptions {
    namespace: None,
    track_changes: true,
    environment: fret_data::patch::EnvironmentScope::Surface,
    presentation_seat: fret_core::SeatId::PRIMARY,
    input_roles: Vec::new(),
    virtual_adapters: None,
};

#[test]
fn prune_retires_only_removed_grids_and_recovers_from_expired_history() {
    let source = r#"@fret(1)

template Main {
    data_grid &first {
        tile-width: 20
        tile-height: 20
    }
    data_grid &second {
        tile-width: 20
        tile-height: 20
    }
    data_grid &survivor {
        tile-width: 20
        tile-height: 20
    }
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = parse_blueprint(source)
        .unwrap()
        .compile(&[DATA_GRID_TAG])
        .unwrap()
        .mount(&mut tree, &mut store, "Main", TRACK_CHANGES)
        .unwrap();
    let [first, second, survivor] = tree.children(mount.root()).try_into().unwrap();
    let delta = mount.take_delta(&mut store);
    let mut grids = GridMounts::default();
    assert!(
        grids
            .apply_delta(&mut tree, &store, Some(&mount), &delta, |_, _| {})
            .is_empty()
    );

    let [first_slot, second_slot, survivor_slot] = [first, second, survivor].map(|root| {
        let grid = grids.get_mut(root).unwrap();
        grid.set_viewport([60.0, 40.0]).unwrap();
        grid.set_sections(vec![GridSection {
            items: vec![GridItem {
                key: "asset".into(),
                value: UiValue::Null,
            }],
            ..Default::default()
        }])
        .unwrap();
        grid.sync_nodes(&mut tree, root, &[], |_, _| {}).unwrap();
        let slot = grid.node(&GridSlot::Item("asset".into())).unwrap();
        tree.detach_subtree(slot).unwrap();
        slot
    });
    let mut removed = Vec::new();
    assert!(tree.remove_subtree(first));
    grids.prune(&mut tree, |_, slot| removed.push(slot));
    assert!(grids.get(first).is_none());
    assert!(grids.get(second).is_some());
    assert_eq!(removed, [first_slot]);
    grids.prune(&mut tree, |_, slot| removed.push(slot));
    assert_eq!(removed, [first_slot]);

    let mut witness = tree.removal_cursor();
    assert!(tree.remove_subtree(second));
    // Advance the bounded removal log past the second grid before the next prune.
    for _ in 0..5000 {
        let unrelated = tree.spawn(NodeKind::Box, NodeStyle::default());
        assert!(tree.remove_subtree(unrelated));
    }
    assert!(matches!(
        tree.drain_removals(&mut witness),
        Err(RemovalLagged)
    ));
    grids.prune(&mut tree, |_, slot| removed.push(slot));
    assert!(grids.get(second).is_none());
    assert_eq!(removed, [first_slot, second_slot]);
    assert!(tree.kind(first_slot).is_none());
    assert!(tree.kind(second_slot).is_none());
    assert_eq!(
        grids
            .get(survivor)
            .unwrap()
            .node(&GridSlot::Item("asset".into())),
        Some(survivor_slot)
    );
    assert!(tree.kind(survivor_slot).is_some());

    assert!(tree.remove_subtree(survivor));
    grids.prune(&mut tree, |_, slot| removed.push(slot));
    grids.prune(&mut tree, |_, slot| removed.push(slot));
    assert_eq!(removed, [first_slot, second_slot, survivor_slot]);
    assert!(grids.get(survivor).is_none());
    assert!(tree.kind(survivor_slot).is_none());
}

#[test]
fn tag_delta_reconfigures_in_place_and_reclaims_slots_when_retagged() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let tile = store.path("tile");
    let _ = store.set(tile, UiValue::I64(30));
    let mut mounted = parse_blueprint(SOURCE)
        .unwrap()
        .compile(&[DATA_GRID_TAG])
        .unwrap()
        .mount(&mut tree, &mut store, "AssetGrid", TRACK_CHANGES)
        .unwrap();
    let id = tree.children(mounted.root())[0];
    assert_eq!(mounted.tag(id), Some(DATA_GRID_TAG.tag));
    let mut runtime = GridMounts::default();
    let delta = mounted.take_delta(&mut store);
    let errors = runtime.apply_delta(&mut tree, &store, Some(&mounted), &delta, |_, _| {});
    assert!(errors.is_empty(), "{errors:?}");
    let sem = tree.semantic_node(id).unwrap();
    assert_eq!(
        (sem.role, sem.size_of_set),
        (SemanticsRole::ListBox, Some(0))
    );

    let grid = runtime.get_mut(id).unwrap();
    grid.set_viewport([90.0, 60.0]).unwrap();
    grid.set_sections(vec![GridSection {
        items: (0..12_i64)
            .map(|key| GridItem {
                key: key.to_string().into(),
                value: UiValue::I64(key),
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
            tree.node_mut(node)
                .and_then(|mut node| node.set_text(format!("Asset {}", key.as_str().unwrap())))
                .unwrap();
        }
    })
    .unwrap();
    let slot = grid.node(&GridSlot::Item("0".into())).unwrap();
    assert_eq!(grid.lanes(), 3);
    assert!(tree.pseudo_state(slot).contains(PseudoState::SELECTED));
    assert_eq!(tree.semantic_node(id).unwrap().size_of_set, Some(12));

    let invalid = SOURCE.replace("tile-height: 20", "tile-height: true");
    assert!(
        patch_blueprint(
            &mut tree,
            &mut store,
            &mut mounted,
            parse_blueprint(&invalid).unwrap()
        )
        .is_err()
    );
    assert!(mounted.take_delta(&mut store).props_changed.is_empty());

    let _ = store.set(tile, UiValue::Bool(false));
    mounted.flush(&mut tree, &mut store).unwrap();
    let delta = mounted.take_delta(&mut store);
    let errors = runtime.apply_delta(&mut tree, &store, Some(&mounted), &delta, |_, _| {});
    assert!(
        matches!(errors.as_slice(), [(node, GridError::InvalidProp("tile-width"))] if *node == id)
    );
    assert_eq!(runtime.get(id).unwrap().lanes(), 3);

    let _ = store.set(tile, UiValue::F64(44.5));
    mounted.flush(&mut tree, &mut store).unwrap();
    let changed = SOURCE.replace("tile-height: 20", "tile-height: 25");
    patch_blueprint(
        &mut tree,
        &mut store,
        &mut mounted,
        parse_blueprint(&changed).unwrap(),
    )
    .unwrap();
    let delta = mounted.take_delta(&mut store);
    assert_eq!(delta.props_changed, [id]);
    let errors = runtime.apply_delta(&mut tree, &store, Some(&mounted), &delta, |_, _| {});
    assert!(errors.is_empty(), "{errors:?}");
    let grid = runtime.get_mut(id).unwrap();
    assert_eq!(tree.children(mounted.root()), &[id]);
    assert_eq!(grid.lanes(), 2);
    assert_eq!(grid.scroll_offset(), [0.0, 12.0]);
    assert_eq!(grid.content_size(), [89.0, 150.0]);
    grid.sync_nodes(&mut tree, id, &[], |_, _| {}).unwrap();
    assert_eq!(grid.node(&GridSlot::Item("0".into())), Some(slot));
    assert_eq!(tree.kind(slot), Some(&NodeKind::Text("Asset 0".into())));
    assert!(grid.selected().contains(&"0".into()));

    let label = store.path("asset_label");
    let _ = store.set(label, UiValue::Str("Bound asset".into()));
    store.replace_bindings(
        &tree,
        slot,
        [("value".into(), Arc::new(CompiledExpr::Direct(label)), None)],
    );
    assert_eq!(store.flush(&mut tree).bindings_evaluated, 1);

    let retagged = "@fret(1)\n\ntemplate AssetGrid {\n    box &assets\n}\n";
    patch_blueprint(
        &mut tree,
        &mut store,
        &mut mounted,
        parse_blueprint(retagged).unwrap(),
    )
    .unwrap();
    let delta = mounted.take_delta(&mut store);
    let errors = runtime.apply_delta(&mut tree, &store, Some(&mounted), &delta, |tree, node| {
        assert!(tree.kind(node).is_some());
    });
    assert!(errors.is_empty(), "{errors:?}");
    assert_eq!(tree.children(mounted.root()), &[id]);
    assert!(runtime.get(id).is_none());
    assert!(tree.children(id).is_empty());
    assert!(tree.kind(slot).is_none());
    let sem = tree.semantic_node(id).unwrap();
    assert_eq!((sem.role, sem.size_of_set), (SemanticsRole::Box, None));
    let _ = store.set(label, UiValue::Str("Expired asset".into()));
    assert_eq!(store.flush(&mut tree).bindings_evaluated, 0);
}

#[test]
fn matrix_bindings_preserve_runtime_sizes_and_reject_shrinking_over_items() {
    let source = r#"@fret(1)

template Inventory {
    data_grid &inventory {
        row-heights: rows
        column-widths: columns
        width: 90px
        anchor-end: true
        overscan: overscan
    }
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let rows = store.path("rows");
    let columns = store.path("columns");
    let overscan = store.path("overscan");
    let _ = store.set(overscan, UiValue::I64(2));
    let _ = store.set(
        rows,
        UiValue::List(vec![UiValue::F64(5.5), UiValue::I64(10)].into()),
    );
    let authored_columns = UiValue::List(vec![UiValue::I64(10), UiValue::I64(30)].into());
    let _ = store.set(columns, authored_columns.clone());
    let mut mounted = parse_blueprint(source)
        .unwrap()
        .compile(&[DATA_GRID_TAG])
        .unwrap()
        .mount(&mut tree, &mut store, "Inventory", TRACK_CHANGES)
        .unwrap();
    let id = tree.children(mounted.root())[0];
    let mut runtime = GridMounts::default();
    let delta = mounted.take_delta(&mut store);
    let errors = runtime.apply_delta(&mut tree, &store, Some(&mounted), &delta, |_, _| {});
    assert!(errors.is_empty(), "{errors:?}");
    let grid = runtime.get_mut(id).unwrap();
    let stored = Cell::new(1, 1);
    grid.insert_cell(
        stored,
        GridItem {
            key: "10".into(),
            value: UiValue::Bool(true),
        },
    )
    .unwrap();
    grid.resize_column(0, 12.0).unwrap();
    grid.resize_row(1, 13.5).unwrap();
    let options = GridOptions {
        overscan: 3,
        sticky_headers: false,
        anchors: [ScrollAnchor::End, ScrollAnchor::Start],
    };
    grid.set_options(options);
    assert_eq!(grid.content_size(), [42.0, 19.0]);

    let changed = source.replace("width: 90px", "width: 100px");
    patch_blueprint(
        &mut tree,
        &mut store,
        &mut mounted,
        parse_blueprint(&changed).unwrap(),
    )
    .unwrap();
    let delta = mounted.take_delta(&mut store);
    assert_eq!(delta.props_changed, [id]);
    let errors = runtime.apply_delta(&mut tree, &store, Some(&mounted), &delta, |_, _| {});
    assert!(errors.is_empty(), "{errors:?}");
    let grid = runtime.get(id).unwrap();
    assert_eq!(grid.content_size(), [42.0, 19.0]);
    assert_eq!(grid.options(), options);

    let _ = store.set(
        rows,
        UiValue::List(vec![UiValue::I64(8), UiValue::I64(10)].into()),
    );
    let _ = store.set(overscan, UiValue::I64(7));
    mounted.flush(&mut tree, &mut store).unwrap();
    let delta = mounted.take_delta(&mut store);
    let errors = runtime.apply_delta(&mut tree, &store, Some(&mounted), &delta, |_, _| {});
    assert!(errors.is_empty(), "{errors:?}");
    let grid = runtime.get(id).unwrap();
    assert_eq!(grid.content_size(), [42.0, 18.0]);
    let updated_options = GridOptions {
        overscan: 7,
        ..options
    };
    assert_eq!(grid.options(), updated_options);

    let _ = store.set(columns, UiValue::List(vec![UiValue::I64(9)].into()));
    let _ = store.set(
        rows,
        UiValue::List(vec![UiValue::I64(8), UiValue::I64(11)].into()),
    );
    let _ = store.set(overscan, UiValue::I64(2));
    mounted.flush(&mut tree, &mut store).unwrap();
    let delta = mounted.take_delta(&mut store);
    let errors = runtime.apply_delta(&mut tree, &store, Some(&mounted), &delta, |_, _| {});
    assert!(matches!(errors.as_slice(), [(node, GridError::OutOfBounds)] if *node == id));
    let grid = runtime.get(id).unwrap();
    assert_eq!(grid.content_size(), [42.0, 18.0]);
    assert_eq!(grid.options(), updated_options);
    assert_eq!(grid.item_at(stored).unwrap().key, "10".into());

    let _ = store.set(columns, authored_columns);
    mounted.flush(&mut tree, &mut store).unwrap();
    let delta = mounted.take_delta(&mut store);
    let errors = runtime.apply_delta(&mut tree, &store, Some(&mounted), &delta, |_, _| {});
    assert!(errors.is_empty(), "{errors:?}");
    let grid = runtime.get(id).unwrap();
    assert_eq!(grid.content_size(), [42.0, 19.0]);
    assert_eq!(
        grid.options(),
        GridOptions {
            overscan: 2,
            ..options
        }
    );

    runtime
        .get_mut(id)
        .unwrap()
        .set_viewport([42.0, 19.0])
        .unwrap();
    runtime
        .get_mut(id)
        .unwrap()
        .sync_nodes(&mut tree, id, &[], |_, _| {})
        .unwrap();
    let slot = runtime
        .get(id)
        .unwrap()
        .node(&GridSlot::Item("10".into()))
        .unwrap();
    let delta = mounted.unmount(&mut tree, &mut store);
    let mut retired = Vec::new();
    assert!(
        runtime
            .apply_delta(&mut tree, &store, None, &delta, |_, node| retired
                .push(node))
            .is_empty()
    );
    assert_eq!(retired.iter().filter(|&&node| node == slot).count(), 1);
    assert!(runtime.get(id).is_none());
}

#[test]
fn resetting_a_positional_grid_cancels_sessions_on_its_retained_slots() {
    use fret_core::{
        CommitPolicy, InputEvent, NodeStyle, WriteBinding,
        behaviors::FocusRecovery,
        input::{CueId, CueSpec, CueTrigger, HapticKind},
    };

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let source = SOURCE
        .replace(" &assets", "")
        .replace("tile-width: tile", "tile-width: 30")
        .replace("    }\n}", "    }\n    box &landing { focusable: true }\n}");
    let document = || parse_blueprint(&source).unwrap();
    let mut mount = document()
        .compile(&[DATA_GRID_TAG])
        .unwrap()
        .mount(&mut tree, &mut store, "AssetGrid", TRACK_CHANGES)
        .unwrap();
    let [id, landing]: [_; 2] = tree.children(mount.root()).try_into().unwrap();
    let mut grids = GridMounts::default();
    let delta = mount.take_delta(&mut store);
    assert!(
        grids
            .apply_delta(&mut tree, &store, Some(&mount), &delta, |_, _| {})
            .is_empty()
    );
    let grid = grids.get_mut(id).unwrap();
    grid.set_viewport([90.0, 60.0]).unwrap();
    grid.set_sections(vec![GridSection {
        items: [1_i64, 2]
            .map(|key| GridItem {
                key: key.to_string().into(),
                value: UiValue::I64(key),
            })
            .into(),
        ..Default::default()
    }])
    .unwrap();
    grid.sync_nodes(&mut tree, id, &[], |_, _| {}).unwrap();
    let slots = ["1", "2"].map(|key| grid.node(&GridSlot::Item(key.into())).unwrap());
    let [first, second] = slots.map(|slot| {
        let editor = tree.spawn(
            NodeKind::Text("original".into()),
            NodeStyle::default().with(|style| {
                style.focus_mode = fret_core::FocusMode::All;
            }),
        );
        tree.append_child(slot, editor).unwrap();
        tree.set_text_input(editor, Some(Default::default()));
        tree.set_write_bindings(
            editor,
            &[(
                "value".into(),
                WriteBinding {
                    path: store.path("draft"),
                    commit: CommitPolicy::Blur,
                },
            )],
        );
        editor
    });
    tree.set_focus_recovery(
        first,
        FocusRecovery {
            target: Some(second),
        },
    );
    tree.set_cue(
        second,
        CueTrigger::Focus,
        Some(CueSpec {
            cue: CueId("bounce".into()),
            haptic: HapticKind::None,
            param: None,
        }),
    );
    tree.set_focus(Some(first));
    let _ = tree.dispatch(
        mount.root(),
        InputEvent::TextCommit(" draft".into()),
        Default::default(),
    );
    assert_eq!(
        tree.kind(first),
        Some(&NodeKind::Text("original draft".into()))
    );
    patch_blueprint(&mut tree, &mut store, &mut mount, document()).unwrap();
    let noop_delta = mount.take_delta(&mut store);
    assert!(noop_delta.sessions_reset.is_empty());
    assert_eq!(tree.focused(), Some(first));
    assert_eq!(
        tree.kind(first),
        Some(&NodeKind::Text("original draft".into()))
    );

    let structural = parse_blueprint(&source.replace("tile-width: 30", "tile-width: 36")).unwrap();
    patch_blueprint(&mut tree, &mut store, &mut mount, structural).unwrap();
    let delta = mount.take_delta(&mut store);
    assert_eq!(delta.sessions_reset, [id]);
    assert!(
        grids
            .apply_delta(&mut tree, &store, Some(&mount), &delta, |_, _| {})
            .is_empty()
    );
    assert_eq!(
        ["1", "2"].map(|key| grids
            .get(id)
            .unwrap()
            .node(&GridSlot::Item(key.into()))
            .unwrap()),
        slots
    );
    assert_eq!(tree.focused(), Some(landing));
    assert_eq!(tree.kind(first), Some(&NodeKind::Text("original".into())));
    assert!(!tree.is_text_editing(first) && !tree.is_text_editing(second));
    assert!(tree.pending_actions().is_empty());
    assert!(tree.drain_cues().next().is_none());
}

#[test]
fn delta_prunes_missing_roots_and_ignores_stale_spawned_nodes() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let source = SOURCE.replace("tile-width: tile", "tile-width: 30");
    let mounted = parse_blueprint(&source)
        .unwrap()
        .compile(&[DATA_GRID_TAG])
        .unwrap()
        .mount(&mut tree, &mut store, "AssetGrid", TRACK_CHANGES)
        .unwrap();
    let root = tree.children(mounted.root())[0];
    let mut grids = GridMounts::default();
    let delta = mounted.take_delta(&mut store);
    assert!(
        grids
            .apply_delta(&mut tree, &store, Some(&mounted), &delta, |_, _| {})
            .is_empty()
    );
    let grid = grids.get_mut(root).unwrap();
    grid.set_viewport([90.0, 60.0]).unwrap();
    grid.set_sections(vec![GridSection {
        items: vec![GridItem {
            key: "asset".into(),
            value: UiValue::Null,
        }],
        ..Default::default()
    }])
    .unwrap();
    grid.sync_nodes(&mut tree, root, &[], |_, _| {}).unwrap();
    let slot = grid.node(&GridSlot::Item("asset".into())).unwrap();

    assert!(tree.remove_subtree(root));
    let mut retired = Vec::new();
    for delta in [&MountDelta::default(), &delta] {
        assert!(
            grids
                .apply_delta(&mut tree, &store, Some(&mounted), delta, |_, node| retired
                    .push(node))
                .is_empty()
        );
        assert!(grids.get(root).is_none());
    }
    assert_eq!(retired, [slot]);
}
