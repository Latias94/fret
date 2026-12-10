//! Tests of host-owned GPU reservations and resident row transactions.

use std::{num::NonZeroU32, sync::Arc};

use crate::{
    BlueprintDraft, BlueprintEntry, BlueprintNode, DataStore, GpuAdmissionLimits,
    GpuAdmissionResource, GpuSurfaceBounds, MountId, NodeAddress, PatchOp, PropExpr, SandboxPolicy,
    SourceSpan, SurfaceEnvironment, UiBlueprint, UiValue, ValidationKind,
    patch::{EnvironmentScope, MountOptions, VirtualRowPool, VirtualRowPoolError},
};
use fret_core::{
    NodeKind, NodeStyle, PseudoState, UiTree,
    behaviors::{Animation, KeyframeTrack, Layer, LayerKind, MotionProperty},
    layout::{Length, ViewportMetrics},
};

fn prop(name: Option<&str>, value: impl Into<UiValue>) -> BlueprintEntry {
    BlueprintEntry {
        name: name.map(Into::into),
        value: PropExpr::Literal(value.into()),
        annotation: None,
        span: SourceSpan::default(),
    }
}

fn node(
    tag: &str,
    entries: impl Into<Arc<[BlueprintEntry]>>,
    children: impl Into<Vec<BlueprintNode>>,
) -> BlueprintNode {
    BlueprintNode {
        tag: tag.into(),
        entries: entries.into(),
        children: children.into(),
        span: SourceSpan::default(),
        exported: false,
        has_block: true,
    }
}

fn template(name: &str, children: impl Into<Vec<BlueprintNode>>) -> BlueprintNode {
    node("template", [prop(None, name)], children)
}

fn document(declarations: impl Into<Vec<BlueprintNode>>) -> UiBlueprint {
    UiBlueprint {
        declarations: declarations.into(),
        ..Default::default()
    }
}

fn draft(children: impl Into<Vec<BlueprintNode>>) -> BlueprintDraft {
    BlueprintDraft::new(document([template("Main", children)]))
}

fn isolated() -> BlueprintNode {
    node("box", [prop(Some("isolate-layer"), true)], [])
}

fn token(name: &str, path: &str) -> BlueprintEntry {
    BlueprintEntry {
        value: PropExpr::Token(path.into()),
        ..prop(Some(name), UiValue::Null)
    }
}

fn policy() -> (MountId, SandboxPolicy) {
    let namespace = MountId("mod.gpu".into());
    let mut policy = SandboxPolicy::for_mount(namespace.clone());
    policy.gpu_surface = Some(GpuSurfaceBounds {
        attachment_extent: [500, 500],
        max_scale: 2.0,
        max_samples_per_pixel: NonZeroU32::MIN,
    });
    (namespace, policy)
}

#[test]
fn failed_mount_preserves_tree_and_surface_registry() {
    let (namespace, mut policy) = policy();
    policy.gpu_surface = None;
    let blueprint = draft([isolated()]);
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let revision = store.value_revision();
    let mut removals = tree.removal_cursor();
    let options = || MountOptions {
        namespace: Some(namespace.clone()),
        environment: EnvironmentScope::Initial(SurfaceEnvironment::new(
            ViewportMetrics::new([250.0, 250.0]),
            2.0,
            2.0,
        )),
        ..Default::default()
    };
    let errors = blueprint
        .mount_with_options(&mut tree, &mut store, "Main", options(), &policy)
        .unwrap_err();
    assert_eq!(errors[0].kind, ValidationKind::GpuBoundsUnproved);
    assert!(tree.is_empty());
    assert_eq!(tree.drain_removals(&mut removals).unwrap().count(), 0);
    assert_eq!(store.value_revision(), revision);
    assert!(
        store
            .publish_frame(&mut tree, [])
            .unwrap()
            .actions
            .is_empty()
    );

    policy.gpu_surface = self::policy().1.gpu_surface;
    let mount = blueprint
        .mount_with_options(&mut tree, &mut store, "Main", options(), &policy)
        .unwrap();
    assert_eq!(mount.gpu_admission_budget().offscreen_samples, 1_000_000);
    let path = store
        .surface_environment_path(tree.id(), mount.root(), "$env.scale")
        .unwrap();
    assert_eq!(store.get(path), Some(&2.0.into()));
}

#[test]
fn row_window_admits_all_slots_before_claiming_its_container() {
    let (namespace, policy) = policy();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = BlueprintDraft::new(document([
        template("Main", [node("box", [], []), node("box", [], [])]),
        template("Row", [isolated()]),
        node("state", [prop(None, "label"), prop(None, "")], []),
    ]))
    .mount(&mut tree, &mut store, "Main", Some(namespace), &policy)
    .unwrap();
    store
        .set_gpu_device_limits(crate::GpuAdmissionLimits {
            max_isolated_layers: 1,
            ..policy.limits.gpu
        })
        .unwrap();
    let [first, second]: [_; 2] = tree.children(mount.root()).try_into().unwrap();
    let mut pool = VirtualRowPool::new(Arc::clone(mount.module()), "Row", 2, ["label"]);
    let a = ["A".into()];
    let b = ["B".into()];
    let revision = store.value_revision();
    let error = pool
        .reconcile(&mut tree, &mut store, first, [(1, &a[..]), (2, &b[..])])
        .unwrap_err();
    assert!(
        matches!(&error, VirtualRowPoolError::Blueprint(error)
            if error.message.contains("IsolatedLayers demand of 2")),
        "{error}"
    );
    assert_eq!(store.value_revision(), revision);
    assert_eq!(pool.resident_slots(), 0);
    assert!(tree.children(first).is_empty());
    pool.reconcile(&mut tree, &mut store, second, [(1, &a[..])])
        .unwrap();
    let row = pool.row_mount(&1).unwrap().root();
    assert_eq!(tree.children(second), [row]);
    assert_eq!(store.get(pool.row_path(&1, "label").unwrap()), Some(&a[0]));
}

#[test]
#[cfg(feature = "hot-reload")]
fn resident_reload_admission_combines_the_parent_and_all_row_mounts() {
    use crate::{
        BlueprintError,
        patch::{
            MountPublication, MountedBlueprint, PreparedRowPoolReload, ResidentMountCandidate,
        },
    };
    use fret_core::NodeId;
    use smallvec::SmallVec;

    struct Resident {
        container: NodeId,
        pool: VirtualRowPool<i32>,
        reload: Option<PreparedRowPoolReload>,
    }

    impl MountPublication for Resident {
        fn has_resident_mounts(&self, _: &MountedBlueprint, _: bool) -> bool {
            true
        }

        fn prepare_resident_mounts(
            &mut self,
            tree: &mut UiTree,
            store: &mut DataStore,
            _: &MountedBlueprint,
            candidate: &ResidentMountCandidate<'_>,
        ) -> Result<SmallVec<[NodeId; 4]>, BlueprintError> {
            assert!(candidate.retains(self.container));
            let reload = self
                .pool
                .prepare_module_reload(tree, store, Arc::clone(candidate.program()))
                .unwrap()
                .unwrap();
            let closing = reload.closing_layers().collect();
            self.reload = Some(reload);
            Ok(closing)
        }

        fn publish_resident_mounts(
            &mut self,
            tree: &mut UiTree,
            store: &mut DataStore,
            _: &MountedBlueprint,
        ) {
            self.pool
                .publish_module_reload(tree, store, self.reload.take().unwrap());
        }
    }

    let source = |isolation| {
        let item = || node("box", [prop(Some("isolate-layer"), isolation)], []);
        document([template("Main", [item()]), template("Row", [item()])])
    };
    let (namespace, policy) = policy();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = BlueprintDraft::new(source(false))
        .mount(&mut tree, &mut store, "Main", Some(namespace), &policy)
        .unwrap();
    let initial = Arc::clone(mount.module());
    let mut resident = Resident {
        container: tree.children(mount.root())[0],
        pool: VirtualRowPool::new(Arc::clone(&initial), "Row", 2, [] as [&str; 0]),
        reload: None,
    };
    resident
        .pool
        .reconcile(
            &mut tree,
            &mut store,
            resident.container,
            [(1, [].as_slice()), (2, [].as_slice())],
        )
        .unwrap();
    let tokens = [1, 2].map(|key| resident.pool.slot_token(&key).unwrap());

    for (limit, isolated_layers) in [(2, 0), (3, 1)] {
        store
            .set_gpu_device_limits(GpuAdmissionLimits {
                max_isolated_layers: limit,
                ..policy.limits.gpu
            })
            .unwrap();
        let result = store.reload_mount_with(&mut tree, &mut mount, source(true), &mut resident);
        if limit == 2 {
            let error = result.unwrap_err();
            assert!(
                error.message.contains("IsolatedLayers demand of 3"),
                "{error}"
            );
            assert!(Arc::ptr_eq(mount.module(), &initial));
        } else {
            result.unwrap();
            assert!(!Arc::ptr_eq(mount.module(), &initial));
        }
        assert_eq!(
            mount.gpu_admission_budget().isolated_layers,
            isolated_layers
        );
        for (key, token) in [1, 2].into_iter().zip(tokens) {
            let row = resident.pool.row_mount(&key).unwrap();
            assert!(Arc::ptr_eq(row.module(), mount.module()));
            assert_eq!(row.gpu_admission_budget().isolated_layers, isolated_layers);
            assert!(resident.pool.accepts_slot_token_in(&tree, token));
        }
    }
}

#[test]
fn inherited_theme_preserves_resident_slots_and_updates_their_values() {
    let (namespace, policy) = policy();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let initial = node("tokens", [], [node("shade", [prop(None, 1.0)], [])]);
    let contrasting = node(
        "theme",
        [prop(None, "contrasting")],
        [node("shade", [prop(None, 0.75)], [])],
    );
    let mut mount = BlueprintDraft::new(document([
        initial,
        contrasting,
        template("Main", [node("box", [], [])]),
        template("Row", [node("box", [token("opacity", "$shade")], [])]),
    ]))
    .mount(&mut tree, &mut store, "Main", Some(namespace), &policy)
    .unwrap();
    let container = tree.children(mount.root())[0];
    let mut pool = VirtualRowPool::new(Arc::clone(mount.module()), "Row", 2, [] as [&str; 0]);
    pool.reconcile(
        &mut tree,
        &mut store,
        container,
        [(1, [].as_slice()), (2, [].as_slice())],
    )
    .unwrap();
    let tokens = [1, 2].map(|key| pool.slot_token(&key).unwrap());
    mount
        .set_themes(&mut tree, &mut store, ["contrasting".into()])
        .unwrap();
    pool.inherit_themes(&mut tree, &mut store, &mount, container)
        .unwrap();
    for (key, token) in [1, 2].into_iter().zip(tokens) {
        let row = pool.row_mount(&key).unwrap();
        assert_eq!(
            tree.style(tree.children(row.root())[0]).unwrap().opacity,
            0.75
        );
        assert!(pool.accepts_slot_token_in(&tree, token));
    }
}

#[test]
fn pool_flush_preserves_all_rows_when_a_slot_fails_admission() {
    let (namespace, policy) = policy();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = BlueprintDraft::new(document([
        template("Main", [node("box", [], [])]),
        template("Row", [isolated()]),
        node("state", [prop(None, "label"), prop(None, "")], []),
    ]))
    .mount(&mut tree, &mut store, "Main", Some(namespace), &policy)
    .unwrap();
    let container = tree.children(mount.root())[0];
    let mut pool = VirtualRowPool::new(Arc::clone(mount.module()), "Row", 2, ["label"]);
    let first = ["oak".into()];
    let second = ["ash".into()];
    pool.reconcile(&mut tree, &mut store, container, [(1, &first[..])])
        .unwrap();
    let surface = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.append_child(surface, container).unwrap();
    pool.reconcile(
        &mut tree,
        &mut store,
        container,
        [(1, &first[..]), (2, &second[..])],
    )
    .unwrap();
    let tokens = [1, 2].map(|key| pool.slot_token(&key).unwrap());
    let label = pool.row_path(&1, "label").unwrap();
    let observer = tree.spawn(NodeKind::Text("oak".into()), NodeStyle::default());
    store.replace_bindings(&tree, observer, [("value".into(), label, None)]);
    assert_eq!(
        pool.row_mount(&1).unwrap().presenting_surface(),
        mount.root()
    );
    assert_eq!(pool.row_mount(&2).unwrap().presenting_surface(), surface);
    pool.refresh_guarded(&tree, &mut store, tokens[0], &["birch".into()])
        .unwrap();

    store.set_surface_environment(
        &tree,
        surface,
        SurfaceEnvironment::new(ViewportMetrics::new([300.0, 300.0]), 2.0, 2.0),
    );
    let error = pool.flush(&mut tree, &mut store).unwrap_err();
    assert!(matches!(error, VirtualRowPoolError::Blueprint(ref error)
        if error.message.contains("surface metrics within the admitted physical extent")));
    assert_eq!(tree.kind(observer), Some(&NodeKind::Text("oak".into())));

    store.set_surface_environment(
        &tree,
        surface,
        SurfaceEnvironment::new(ViewportMetrics::new([250.0, 250.0]), 2.0, 2.0),
    );
    pool.flush(&mut tree, &mut store).unwrap();
    store.flush(&mut tree);
    assert_eq!(tree.kind(observer), Some(&NodeKind::Text("birch".into())));
    assert!(
        tokens
            .into_iter()
            .all(|token| pool.accepts_slot_token_in(&tree, token))
    );
}

#[test]
fn nested_clips_and_layers_have_inclusive_limits() {
    let (namespace, mut policy) = policy();
    let clipped = |child| {
        node(
            "box",
            [
                prop(Some("isolate-layer"), true),
                prop(Some("clip-children"), true),
                prop(Some("radius"), UiValue::Length(Length::Px(5.0))),
            ],
            [child],
        )
    };
    let blueprint = draft([clipped(clipped(node("box", [], [])))]);
    policy.limits.gpu.max_isolated_layers = 2;
    policy.limits.gpu.max_nesting_depth = 2;
    policy.limits.gpu.max_clip_paths = 2;
    policy.limits.gpu.max_offscreen_megapixels = 2;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = blueprint
        .mount(
            &mut tree,
            &mut store,
            "Main",
            Some(namespace.clone()),
            &policy,
        )
        .unwrap();
    let demand = mount.gpu_admission_budget();
    assert_eq!(
        (
            demand.isolated_layers,
            demand.nesting_depth,
            demand.clip_paths
        ),
        (2, 2, 2)
    );
    assert_eq!(demand.offscreen_samples, 1_750_000);
    mount.unmount(&mut tree, &mut store);

    let admitted_limits = policy.limits.gpu;
    for (resource, limits) in [
        (
            GpuAdmissionResource::IsolatedLayers,
            crate::GpuAdmissionLimits {
                max_isolated_layers: 1,
                ..admitted_limits
            },
        ),
        (
            GpuAdmissionResource::NestingDepth,
            crate::GpuAdmissionLimits {
                max_nesting_depth: 1,
                ..admitted_limits
            },
        ),
        (
            GpuAdmissionResource::ClipPaths,
            crate::GpuAdmissionLimits {
                max_clip_paths: 1,
                ..admitted_limits
            },
        ),
        (
            GpuAdmissionResource::OffscreenSamples,
            crate::GpuAdmissionLimits {
                max_offscreen_megapixels: 1,
                ..admitted_limits
            },
        ),
    ] {
        policy.limits.gpu = limits;
        let errors = blueprint
            .mount(
                &mut tree,
                &mut store,
                "Main",
                Some(namespace.clone()),
                &policy,
            )
            .unwrap_err();
        assert_eq!(errors[0].kind, ValidationKind::GpuLimit(resource));
        assert!(tree.is_empty());
    }
}

#[test]
fn blur_reserves_physical_multisampled_targets_and_checks_overflow() {
    let (namespace, mut policy) = policy();
    let blueprint = draft([node(
        "box",
        [prop(
            Some("backdrop-blur"),
            UiValue::Length(Length::Px(7.0)),
        )],
        [],
    )]);
    policy.limits.gpu.max_backdrop_blurs = 1;
    policy.limits.gpu.max_blur_radius = 14;
    policy.limits.gpu.max_offscreen_megapixels = 10;
    let mut bounds = policy.gpu_surface.unwrap();
    bounds.max_samples_per_pixel = NonZeroU32::new(4).unwrap();
    policy.gpu_surface = Some(bounds);
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = blueprint
        .mount(
            &mut tree,
            &mut store,
            "Main",
            Some(namespace.clone()),
            &policy,
        )
        .unwrap();
    assert_eq!(mount.gpu_admission_budget().blur_radius, 14);
    assert_eq!(mount.gpu_admission_budget().offscreen_samples, 10_000_000);
    mount.unmount(&mut tree, &mut store);

    policy.limits.gpu.max_blur_radius = 13;
    let errors = blueprint
        .mount(
            &mut tree,
            &mut store,
            "Main",
            Some(namespace.clone()),
            &policy,
        )
        .unwrap_err();
    assert_eq!(
        errors[0].kind,
        ValidationKind::GpuLimit(GpuAdmissionResource::BlurRadius)
    );
    policy.limits.gpu.max_blur_radius = 14;
    bounds.attachment_extent = [u32::MAX; 2];
    policy.gpu_surface = Some(bounds);
    let errors = blueprint
        .mount(&mut tree, &mut store, "Main", Some(namespace), &policy)
        .unwrap_err();
    assert!(matches!(errors[0].kind, ValidationKind::Arithmetic(_)));
    assert!(tree.is_empty());
}

#[test]
fn failed_gpu_batch_leaves_existing_values_and_nodes_in_place() {
    let (namespace, mut policy) = policy();
    policy.limits.gpu.max_isolated_layers = 0;
    let mut blueprint = BlueprintDraft::new(document([
        node("state", [prop(None, "alpha"), prop(None, 1.0)], []),
        template("Main", [node("box", [prop(Some("key"), "sample")], [])]),
    ]));
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = blueprint
        .mount_with_options(
            &mut tree,
            &mut store,
            "Main",
            MountOptions {
                namespace: Some(namespace),
                track_changes: true,
                ..Default::default()
            },
            &policy,
        )
        .unwrap();
    let node = tree.find_by_key(mount.root(), "sample").unwrap();
    let snapshot = tree.style(node).unwrap();
    let alpha = store.find_path("mod.gpu.alpha").unwrap();
    let mut observer = UiTree::new();
    let observed = observer.spawn(NodeKind::Box, NodeStyle::default());
    store.replace_bindings(&observer, observed, [("opacity".into(), alpha, None)]);
    store.flush(&mut observer);
    let revision = store.value_revision();
    mount.take_delta(&mut store);
    let update_alpha = || PatchOp::SetLocalState {
        path: "alpha".into(),
        value: 0.6.into(),
    };

    let errors = blueprint
        .apply(
            &mut tree,
            &mut store,
            &mut mount,
            &policy,
            [
                update_alpha(),
                PatchOp::UpsertNode {
                    parent: crate::NodeAddress::Template("Main".into()),
                    node: isolated(),
                },
            ],
        )
        .unwrap_err();
    assert_eq!(
        errors[0].kind,
        ValidationKind::GpuLimit(GpuAdmissionResource::IsolatedLayers)
    );
    assert_eq!(tree.children(mount.root()), &[node]);
    assert_eq!(tree.style(node).unwrap(), snapshot);
    assert_eq!(store.value_revision(), revision);
    assert_eq!(mount.take_delta(&mut store), Default::default());
    assert!(
        store
            .publish_frame(&mut tree, [])
            .unwrap()
            .actions
            .is_empty()
    );
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(store.flush(&mut observer), Default::default());
    assert_eq!(observer.style(observed).unwrap().opacity, 1.0);

    blueprint
        .apply(&mut tree, &mut store, &mut mount, &policy, [update_alpha()])
        .unwrap();
    assert_eq!(store.flush(&mut observer).bindings_patched, 1);
    assert_eq!(observer.style(observed).unwrap().opacity, 0.6);
}

#[test]
fn flush_rejects_a_larger_surface_before_changing_bindings() {
    let (namespace, policy) = policy();
    let blueprint = draft([isolated()]);
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let alpha = store.path("alpha");
    assert!(store.set(alpha, 0.9.into()));
    let mut mount = blueprint
        .mount(&mut tree, &mut store, "Main", Some(namespace), &policy)
        .unwrap();
    let root = mount.root();
    let node = tree.children(root)[0];
    store.replace_bindings(&tree, node, [("opacity".into(), alpha, None)]);
    store.flush(&mut tree);
    let metrics =
        |scale| SurfaceEnvironment::new(ViewportMetrics::new([250.0, 250.0]), scale, scale);
    store.set_surface_metrics(&tree, root, metrics(3.0));
    assert!(store.set(alpha, 0.6.into()));
    assert!(
        mount
            .flush_with_presence(&mut tree, &mut store, |_, _, _, _| panic!(
                "rejected candidate reached Presence"
            ))
            .is_err()
    );
    assert_eq!(tree.style(node).unwrap().opacity, 0.9);
    store.set_surface_metrics(&tree, root, metrics(2.0));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.style(node).unwrap().opacity, 0.6);
}

#[test]
fn patch_admits_the_incoming_branch_and_retained_exit_together() {
    let (namespace, mut policy) = policy();
    policy.limits.gpu.max_isolated_layers = 1;
    let blueprint = draft([node(
        "box",
        [
            prop(Some("key"), "first"),
            prop(Some("isolate-layer"), true),
        ],
        [],
    )]);
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = blueprint
        .mount(&mut tree, &mut store, "Main", Some(namespace), &policy)
        .unwrap();
    let previous = tree.find_by_key(mount.root(), "first").unwrap();
    tree.layout(fret_core::layout::LayoutPass::new(ViewportMetrics::new([
        100.0, 100.0,
    ])));
    tree.set_exit_animation(
        previous,
        Some(Arc::new(Animation {
            duration: 1.0,
            tracks: vec![
                KeyframeTrack::new(
                    MotionProperty::Opacity,
                    vec![(0.0, 1.0.into()), (1.0, 0.0.into())],
                )
                .unwrap(),
            ],
            ..Default::default()
        })),
    );
    let mut candidate = BlueprintDraft::from_mounted(&mount);
    let result = candidate.apply(
        &mut tree,
        &mut store,
        &mut mount,
        &policy,
        [
            PatchOp::RemoveNode {
                target: crate::NodeAddress::Key("first".into()),
            },
            PatchOp::UpsertNode {
                parent: crate::NodeAddress::Template("Main".into()),
                node: isolated(),
            },
        ],
    );
    assert_eq!(
        result.unwrap_err()[0].kind,
        ValidationKind::GpuLimit(GpuAdmissionResource::IsolatedLayers)
    );
    assert_eq!(tree.children(mount.root()), &[previous]);
    assert!(!tree.pseudo_state(previous).contains(PseudoState::EXITING));
    assert!(
        store
            .publish_frame(&mut tree, [])
            .unwrap()
            .actions
            .is_empty()
    );
}

#[test]
fn host_tooltip_occupies_an_overlay_slot_until_it_closes() {
    let (namespace, mut policy) = policy();
    policy.limits.max_overlays = 1;
    let mut blueprint = draft([node("box", [prop(Some("key"), "anchor")], [])]);
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = blueprint
        .mount(&mut tree, &mut store, "Main", Some(namespace), &policy)
        .unwrap();
    let root = mount.root();
    let anchor = tree.find_by_key(root, "anchor").unwrap();
    let tooltip = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.open_layer(
        root,
        Layer::new(tooltip, LayerKind::Tooltip).with(|layer| {
            layer.anchor = Some(anchor);
        }),
    )
    .unwrap();

    let add_overlay = || PatchOp::UpsertNode {
        parent: crate::NodeAddress::Template("Main".into()),
        node: node(
            "box",
            [
                prop(Some("key"), "overlay"),
                prop(Some("layer"), "persistent"),
            ],
            [],
        ),
    };
    let error = blueprint
        .apply(&mut tree, &mut store, &mut mount, &policy, [add_overlay()])
        .unwrap_err();
    assert_eq!(
        error[0].kind,
        ValidationKind::Limit(crate::SandboxLimit::Overlays)
    );
    assert_eq!(tree.children(root), &[anchor]);
    assert!(tree.layers().contains(tooltip));

    assert!(tree.close_layer(tooltip));
    blueprint
        .apply(&mut tree, &mut store, &mut mount, &policy, [add_overlay()])
        .unwrap();
    let overlay = tree.find_by_key(root, "overlay").unwrap();
    assert!(tree.layers().contains(overlay));
    mount.flush(&mut tree, &mut store).unwrap();
    assert!(tree.layers().contains(overlay));
}

#[test]
fn simultaneous_mounts_reserve_both_surface_and_device_quotas_before_commit() {
    let (namespace, policy) = policy();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let surface = tree.spawn(NodeKind::Box, NodeStyle::default());
    let other_surface = tree.spawn(NodeKind::Box, NodeStyle::default());
    let blueprint = draft([isolated()]);
    let limits = crate::GpuAdmissionLimits {
        max_offscreen_megapixels: 1,
        ..policy.limits.gpu
    };
    store
        .set_gpu_surface_limits(&tree, surface, limits)
        .unwrap();
    let mount_at = |tree: &mut UiTree, store: &mut DataStore, surface, namespace: MountId| {
        let mut mount_policy = SandboxPolicy::for_mount(namespace.clone());
        mount_policy.gpu_surface = policy.gpu_surface;
        blueprint.mount_with_options(
            tree,
            store,
            "Main",
            MountOptions {
                namespace: Some(namespace),
                environment: EnvironmentScope::Shared(surface),
                ..Default::default()
            },
            &mount_policy,
        )
    };
    let mut mounted = mount_at(&mut tree, &mut store, surface, namespace).unwrap();
    let mut removals = tree.removal_cursor();
    let other = MountId("mod.other".into());
    let error = mount_at(&mut tree, &mut store, surface, other.clone()).unwrap_err();
    assert_eq!(
        error[0].kind,
        ValidationKind::GpuLimit(GpuAdmissionResource::OffscreenSamples)
    );
    assert_eq!(tree.drain_removals(&mut removals).unwrap().count(), 0);

    store.set_gpu_device_limits(limits).unwrap();
    let error = mount_at(&mut tree, &mut store, other_surface, other.clone()).unwrap_err();
    assert_eq!(
        error[0].kind,
        ValidationKind::GpuLimit(GpuAdmissionResource::OffscreenSamples)
    );
    mounted.unmount(&mut tree, &mut store);
    assert!(mount_at(&mut tree, &mut store, other_surface, other).is_ok());
}

fn policy_for(namespace: MountId) -> SandboxPolicy {
    let mut policy = SandboxPolicy::for_mount(namespace);
    policy.gpu_surface = Some(GpuSurfaceBounds {
        attachment_extent: [100, 100],
        max_scale: 1.0,
        max_samples_per_pixel: NonZeroU32::MIN,
    });
    policy
}

#[test]
fn gpu_reservations_follow_the_staged_surface_only_when_admitted() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let [from, to, moving_surface] =
        [(); 3].map(|_| tree.spawn(NodeKind::Box, NodeStyle::default()));
    tree.append_child(from, moving_surface).unwrap();
    let mut draft = draft([node(
        "box",
        [
            prop(Some("key"), "blur"),
            prop(Some("backdrop-blur"), UiValue::Length(Length::Px(6.0))),
        ],
        [],
    )]);
    let mut mount_at = |surface, name: &str| {
        let namespace = MountId(name.into());
        let policy = policy_for(namespace.clone());
        draft
            .mount_with_options(
                &mut tree,
                &mut store,
                "Main",
                MountOptions {
                    namespace: Some(namespace),
                    environment: EnvironmentScope::Shared(surface),
                    ..Default::default()
                },
                &policy,
            )
            .unwrap()
    };
    let mut moving = mount_at(moving_surface, "mod.moving");
    let mut resident = mount_at(to, "mod.resident");
    draft = BlueprintDraft::from_mounted(&resident);
    let limits = GpuAdmissionLimits {
        max_backdrop_blurs: 1,
        max_blur_radius: 6,
        ..SandboxPolicy::for_mount(MountId("mod.limits".into()))
            .limits
            .gpu
    };
    for surface in [from, to] {
        store
            .set_gpu_surface_limits(&tree, surface, limits)
            .unwrap();
    }
    store
        .set_gpu_device_limits(GpuAdmissionLimits {
            max_backdrop_blurs: 2,
            ..limits
        })
        .unwrap();

    tree.append_child(to, moving_surface).unwrap();
    let revision = store.value_revision();
    let error = store.publish_frame(&mut tree, [&mut moving]).unwrap_err();
    assert!(error.to_string().contains("BackdropBlurs"), "{error}");
    assert_eq!(store.value_revision(), revision);
    let no_blur = GpuAdmissionLimits {
        max_backdrop_blurs: 0,
        ..limits
    };
    let error = store
        .set_gpu_surface_limits(&tree, from, no_blur)
        .unwrap_err();
    assert_eq!(
        error.kind,
        ValidationKind::GpuLimit(GpuAdmissionResource::BackdropBlurs)
    );

    draft
        .apply(
            &mut tree,
            &mut store,
            &mut resident,
            &policy_for(MountId("mod.resident".into())),
            [PatchOp::RemoveNode {
                target: NodeAddress::Key("blur".into()),
            }],
        )
        .unwrap();
    store
        .publish_frame(&mut tree, [&mut moving, &mut resident])
        .unwrap();
    assert_eq!(resident.gpu_admission_budget().backdrop_blurs, 0);
    store.set_gpu_surface_limits(&tree, from, no_blur).unwrap();
    let error = store
        .set_gpu_surface_limits(&tree, to, no_blur)
        .unwrap_err();
    assert_eq!(
        error.kind,
        ValidationKind::GpuLimit(GpuAdmissionResource::BackdropBlurs)
    );
    moving.unmount(&mut tree, &mut store);
    store.set_gpu_surface_limits(&tree, to, no_blur).unwrap();
}
