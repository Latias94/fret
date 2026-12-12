use super::*;
use crate::{
    expr::tests::equal,
    patch::{
        mount_blueprint,
        test_support::{BlueprintFixture, node, template},
    },
};

#[test]
fn pending_placement_on_another_surface_preserves_metrics_and_feedback() {
    use crate::expr::{
        SelfMetric,
        tests::{at_least, metric},
    };
    use fret_core::{
        NodeStyle,
        behaviors::{Layer, LayerKind, PlacementStatus, PlacementTarget},
        layout::{AxisSizing, LayoutPass, Length, RootSizing, ViewportMetrics},
    };
    use fret_render::Rect;

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let [first, second] = [(); 2].map(|()| tree.spawn(NodeKind::Box, NodeStyle::default()));
    let popup = tree
        .spawn_child(
            second,
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.w = Some(AxisSizing::Fixed(Length::Px(17.0)));
                style.h = Some(AxisSizing::Fixed(Length::Px(12.0)));
            }),
        )
        .unwrap();
    let layer = |y| {
        Layer::new(popup, LayerKind::Persistent).with(|layer| {
            layer.placement_target = Some(PlacementTarget::Rect(Rect::new(20.0, y, 30.0, 10.0)));
        })
    };
    let layout = |tree: &mut UiTree, surface, width| {
        tree.layout(
            LayoutPass::new(ViewportMetrics::new([width, 180.0]))
                .for_root(surface, RootSizing::Surface),
        );
    };
    let move_anchor = |tree: &mut UiTree, y| {
        tree.with_layout_feedback(|tree| {
            assert!(tree.update_open_layer(second, layer(y)).unwrap());
        });
    };

    tree.open_layer(second, layer(20.0)).unwrap();
    let opening = tree.opening_id(popup).unwrap();
    store.replace_bindings(
        &tree,
        popup,
        [(
            "opacity".into(),
            Expr::select(
                at_least(metric(SelfMetric::AvailableHeight), 140.0),
                Expr::literal(UiValue::F64(0.5)),
                Expr::literal(UiValue::F64(0.25)),
            ),
            None,
        )],
    );
    layout(&mut tree, first, 240.0);
    layout(&mut tree, second, 240.0);
    store.flush(&mut tree);
    let before = tree.layer_placement(popup).unwrap();
    assert_eq!(before.surface, second);
    assert_eq!(before.available_size[1], 150.0);
    assert_eq!(tree.style(popup).unwrap().opacity, 0.5);

    move_anchor(&mut tree, 40.0);
    assert_eq!(tree.placement_status(popup), Some(PlacementStatus::Pending));
    let settled = tree.settled_layout_revision();
    let feedback = tree.layout_feedback_revision();
    layout(&mut tree, first, 260.0);
    assert!(tree.settled_layout_revision() > settled);
    assert!(tree.layout_feedback_revision() > feedback);
    assert_eq!(tree.placement_status(popup), Some(PlacementStatus::Pending));
    assert_eq!(tree.opening_id(popup), Some(opening));
    assert_eq!(tree.layer_surface(popup), Some(second));
    let pending = store.has_pending_layout_feedback(&tree, second);
    assert_eq!(store.flush(&mut tree).bindings_evaluated, 0);
    assert_eq!(
        store.layout_sample(&tree, popup).available,
        Some(before.available_size)
    );
    assert_eq!(tree.style(popup).unwrap().opacity, 0.5);
    assert!(!pending);

    let feedback = tree.layout_feedback_revision();
    layout(&mut tree, second, 240.0);
    let after = tree.layer_placement(popup).unwrap();
    assert_eq!(after.available_size[1], 130.0);
    assert_eq!(tree.layout_feedback_revision(), feedback);
    assert!(!store.has_pending_layout_feedback(&tree, first));
    assert!(store.has_pending_layout_feedback(&tree, second));
    assert_eq!(store.flush(&mut tree).bindings_evaluated, 1);
    assert_eq!(
        store.layout_sample(&tree, popup).available,
        Some(after.available_size)
    );
    assert_eq!(tree.style(popup).unwrap().opacity, 0.25);

    move_anchor(&mut tree, 60.0);
    layout(&mut tree, second, 240.0);
    assert_eq!(
        tree.layer_placement(popup).unwrap().available_size[1],
        110.0
    );
    assert_eq!(tree.layout_feedback_revision(), feedback);
    assert!(!store.has_pending_layout_feedback(&tree, second));
    assert_eq!(store.flush(&mut tree).bindings_evaluated, 0);
    assert_eq!(tree.opening_id(popup), Some(opening));

    assert!(tree.close_presentation(opening));
    tree.open_layer(second, layer(60.0)).unwrap();
    let reopened = tree.opening_id(popup).unwrap();
    assert_ne!(reopened, opening);
    assert_eq!(tree.placement_status(popup), Some(PlacementStatus::Pending));
    assert!(!store.has_pending_layout_feedback(&tree, second));
    assert_eq!(store.flush(&mut tree).bindings_evaluated, 0);
    layout(&mut tree, second, 240.0);
    assert_eq!(
        tree.layer_placement(popup).unwrap().available_size[1],
        110.0
    );
    assert!(store.has_pending_layout_feedback(&tree, second));
    assert_eq!(store.flush(&mut tree).bindings_evaluated, 1);

    assert!(tree.close_presentation(reopened));
    assert_eq!(tree.placement_status(popup), None);
    assert!(!store.has_pending_layout_feedback(&tree, first));
    assert!(store.has_pending_layout_feedback(&tree, second));
    assert_eq!(store.flush(&mut tree).bindings_evaluated, 1);
    assert_eq!(store.layout_sample(&tree, popup).available, None);
}

#[test]
fn reopened_pending_layer_rejects_previous_placement_metrics() {
    use crate::{
        expr::{SelfMetric, tests::metric},
        patch::test_support::{prop, px, state},
    };
    use fret_core::{
        behaviors::{Layer, LayerKind, PlacementTarget},
        layout::{LayoutPass, RootSizing, ViewportMetrics},
    };
    use fret_render::{Color, Rect};

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let fixture = BlueprintFixture::default();
    let opacity = fixture.expression(
        Some("opacity"),
        Expr::select(
            metric(SelfMetric::AvailableHeight).is_present(),
            fixture.path("requested_opacity"),
            Expr::literal(0.25.into()),
        ),
    );
    let blueprint = fixture.finish([
        state("requested_opacity", "float", 0.5),
        template(
            "Main",
            [node(
                "box",
                [
                    prop("key", "popup"),
                    prop("width", px(17.0)),
                    prop("height", px(12.0)),
                    opacity,
                ],
                [],
            )],
        ),
    ]);
    let mut mount = mount_blueprint(&mut tree, &mut store, blueprint, "Main", None).unwrap();
    let surface = mount.root();
    let popup = tree.find_by_key(surface, "popup").unwrap();
    let path = mount
        .module_local_path(&store, popup, "requested_opacity")
        .unwrap();
    let owner = store.mount_roots[&(tree.id(), surface)];
    let mut staged = StagedWrites::default();
    store
        .stage_value(&mut staged, path, 0.875.into(), None)
        .unwrap();
    let readback_changes = |store: &mut DataStore, tree: &UiTree| {
        store.changes_request_readback(
            &staged,
            popup,
            "opacity",
            (owner, tree, SeatId::PRIMARY, surface),
        )
    };
    let layer = |y| {
        Layer::new(popup, LayerKind::Persistent).with(|layer| {
            layer.placement_target = Some(PlacementTarget::Rect(Rect::new(20.0, y, 30.0, 10.0)));
        })
    };
    let layout = |tree: &mut UiTree| {
        tree.layout(
            LayoutPass::new(ViewportMetrics::new([240.0, 180.0]))
                .for_root(surface, RootSizing::Surface),
        );
    };

    tree.open_layer(surface, layer(20.0)).unwrap();
    let opening = tree.opening_id(popup).unwrap();
    layout(&mut tree);
    store.flush(&mut tree);
    let before = tree.layer_placement(popup).unwrap().available_size;
    assert_eq!(before[1], 150.0);
    assert_eq!(store.layout_sample(&tree, popup).available, Some(before));
    assert_eq!(tree.style(popup).unwrap().opacity, 0.5);
    assert!(readback_changes(&mut store, &tree));

    assert!(tree.close_presentation(opening));
    tree.open_layer(surface, layer(40.0)).unwrap();
    let reopened = tree.opening_id(popup).unwrap();
    assert_ne!(opening, reopened);
    assert_eq!(tree.layer_surface(popup), Some(surface));
    assert_eq!(tree.placement_status(popup), Some(PlacementStatus::Pending));
    assert_eq!(store.layout_sample(&tree, popup).available, None);
    assert!(!readback_changes(&mut store, &tree));

    assert!(store.set(path, 0.75.into()));
    assert_eq!(store.flush(&mut tree).bindings_evaluated, 1);
    assert_eq!(tree.style(popup).unwrap().opacity, 0.25);

    // Updating another property refreshes the entire mounted style.
    assert!(mount.set_transition_value(
        &mut tree,
        &mut store,
        popup,
        "background",
        Some(UiValue::Color(Color::BLACK)),
    ));
    assert_eq!(tree.style(popup).unwrap().opacity, 0.25);
    assert_eq!(tree.placement_status(popup), Some(PlacementStatus::Pending));

    layout(&mut tree);
    assert_eq!(tree.opening_id(popup), Some(reopened));
    let after = tree.layer_placement(popup).unwrap().available_size;
    assert_eq!(after[1], 130.0);
    assert_eq!(store.flush(&mut tree).bindings_evaluated, 1);
    assert_eq!(store.layout_sample(&tree, popup).available, Some(after));
    assert_eq!(tree.style(popup).unwrap().opacity, 0.75);
    assert!(readback_changes(&mut store, &tree));
}

#[test]
fn deep_row_projection_pushdown_writeback_and_rollback_fit_a_debug_thread() {
    std::thread::Builder::new()
        .stack_size(2 * 1024 * 1024)
        .spawn(|| {
            let bundle = |value| {
                (0..768).fold(I64(value), |child, _| {
                    UiValue::from(vec![UiValue::from(std::collections::BTreeMap::from([
                        ("id".into(), I64(1)),
                        ("child".into(), child),
                    ]))])
                })
            };
            let mut store = DataStore::new();
            let mut tree = UiTree::new();
            let root = store.path("rows");
            assert!(store.set(root, bundle(1)));
            let leaf = (0..768).fold(root, |path, _| {
                store
                    .project_row(path, "id", &ValueKey::I64(1), 0, "child")
                    .unwrap()
            });
            assert_eq!(store.get(leaf), Some(&I64(1)));
            assert!(store.set(root, bundle(2)));
            assert_eq!(store.get(leaf), Some(&I64(2)));
            assert!(store.set(leaf, I64(3)));
            assert_eq!(store.get(leaf), Some(&I64(3)));
            assert!(values_equal(store.get(root).unwrap(), &bundle(3)));
            let revision = store.value_revision();
            let mut publication = store.begin_publication();
            publication
                .prepare_mount(MountToken::default(), |store| {
                    assert!(store.set(leaf, I64(4)));
                    Ok(())
                })
                .unwrap();
            assert_eq!(publication.get(leaf), Some(&I64(4)));
            publication.reject_publication(&mut tree);
            drop(publication);
            assert_eq!(store.value_revision(), revision);
            assert_eq!(store.get(leaf), Some(&I64(3)));
            assert!(values_equal(store.get(root).unwrap(), &bundle(3)));
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn lagged_surface_removals_and_tree_retirement_release_owned_state() {
    use fret_core::{NodeStyle, layout::ViewportMetrics};

    let mut store = DataStore::new();
    let mut tree = UiTree::new();
    let owner = tree.id();
    let [gone, kept] = [(); 2].map(|_| tree.spawn(NodeKind::Box, NodeStyle::default()));
    let environment = SurfaceEnvironment::new(ViewportMetrics::new([100.0; 2]), 1.0, 1.0);
    store.set_surface_metrics(&tree, gone, environment);
    store.set_surface_metrics(&tree, kept, environment);
    let path = |store: &DataStore, root| {
        store
            .surface_environment_path(owner, root, "$env.dpi")
            .unwrap()
    };
    let [retired, alive] = [path(&store, gone), path(&store, kept)];
    tree.set_reduced_motion(true);
    store.flush(&mut tree);

    let mut probe = tree.removal_cursor();
    assert!(tree.remove_subtree(gone));
    for _ in 0..4_100 {
        let node = tree.spawn(NodeKind::Box, NodeStyle::default());
        assert!(tree.remove_subtree(node));
    }
    assert!(tree.drain_removals(&mut probe).is_err());
    store.flush(&mut tree);
    assert_eq!(
        store.surface_environment_path(owner, gone, "$env.dpi"),
        None
    );
    assert_eq!(store.get(retired), None);
    assert_eq!(store.get(alive), Some(&UiValue::F64(1.0)));

    assert!(tree.remove_subtree(kept));
    store.flush(&mut tree);
    assert_eq!(store.get(alive), None);
    assert!(!store.surface_removals.contains_key(&owner));
    store.remove_tree(owner);
    assert!(probe.is_live());
}

#[test]
fn retiring_mounts_removes_structural_readers_even_without_bindings() {
    let mut store = DataStore::new();
    let mut left = UiTree::new();
    let mut right = UiTree::new();
    let visible = store.path("visible");
    let source = || {
        let fixture = BlueprintFixture::default();
        let condition = fixture.expression(None, equal(fixture.path("visible"), true));
        let branch = node("if", [condition], [node("box", [], [])]);
        fixture.finish([template("Main", [branch])])
    };
    let a = mount_blueprint(&mut left, &mut store, source(), "Main", None).unwrap();
    let b = mount_blueprint(&mut right, &mut store, source(), "Main", None).unwrap();
    assert!(store.trees.is_empty());
    assert_eq!(store.watches[&visible].len(), 2);

    drop(a);
    store.flush(&mut left);
    assert_eq!(store.mounts.len(), 1);
    assert_eq!(store.watches[&visible].len(), 1);

    store.remove_tree(b.tree_id());
    assert!(store.mounts.is_empty());
    assert!(store.watches.is_empty());
}

#[test]
fn mount_churn_reuses_dense_slots_without_reusing_ids() {
    let mut store = DataStore::new();
    let tree = UiTree::new();
    let namespace = MountId("scope".into());
    let name = namespace.qualify("counter");
    let mut previous = None;

    for count in 0..64 {
        let token = MountToken(next_id());
        assert!(store.register_mount(tree.id(), token, &namespace).is_some());
        let path = store
            .transaction(token, |store| {
                let path = store.path_with_origin(&name, Local);
                assert!(store.set(path, I64(count)));
                Ok(path)
            })
            .unwrap();
        assert_ne!(previous, Some(path));
        assert_eq!(store.get(path), Some(&I64(count)));
        assert_eq!(store.state.values.len(), 2);
        assert!(store.remove_mount(token).is_some());
        assert_eq!(store.get(path), None);
        previous = Some(path);
    }
}
