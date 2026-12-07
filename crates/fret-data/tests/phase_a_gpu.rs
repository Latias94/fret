use std::{num::NonZeroU32, sync::Arc};

use fret_core::{
    NodeId, NodeKind, NodeStyle, PseudoState, UiTree,
    behaviors::{Layer, LayerKind},
    layout::ViewportMetrics,
};
use fret_data::{
    BlueprintDraft, BlueprintError, DataStore, GpuAdmissionLimits, GpuAdmissionResource,
    GpuSurfaceBounds, MountId, PatchOp, SandboxPolicy, SurfaceEnvironment, ValidationKind,
    parse_blueprint,
    patch::{
        EnvironmentScope, MountOptions, MountPublication, MountedBlueprint, PreparedRowPoolReload,
        ResidentMountCandidate, VirtualRowPool, VirtualRowPoolError,
    },
};
use smallvec::SmallVec;

fn draft(source: &str) -> BlueprintDraft {
    BlueprintDraft::new(parse_blueprint(source).unwrap())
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
    let blueprint = draft("@fret(1)\ntemplate Main { box { isolate-layer: true } }");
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
    let mount = draft(
        r#"@fret(1)
        template Main { box; box }
        template Row {
            state label: String = ""
            text { isolate-layer: true; value: label }
        }"#,
    )
    .mount(&mut tree, &mut store, "Main", Some(namespace), &policy)
    .unwrap();
    store
        .set_gpu_device_limits(fret_data::GpuAdmissionLimits {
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
fn resident_reload_admission_combines_the_parent_and_all_row_mounts() {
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

    let source = r#"@fret(1)
        template Main { box { class: "panel" } }
        template Row {
            state label: String = ""
            text { class: "panel"; value: label }
        }"#;
    let (namespace, policy) = policy();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = draft(source)
        .mount(&mut tree, &mut store, "Main", Some(namespace), &policy)
        .unwrap();
    let initial = Arc::clone(mount.module());
    let mut resident = Resident {
        container: tree.children(mount.root())[0],
        pool: VirtualRowPool::new(Arc::clone(&initial), "Row", 2, ["label"]),
        reload: None,
    };
    resident
        .pool
        .reconcile(
            &mut tree,
            &mut store,
            resident.container,
            [(1, &["oak".into()][..]), (2, &["ash".into()][..])],
        )
        .unwrap();
    let tokens = [1, 2].map(|key| resident.pool.slot_token(&key).unwrap());
    let candidate = source.replace(
        "@fret(1)",
        "@fret(1)\nstyle (.panel) { isolate-layer: true }",
    );

    for (limit, isolated_layers) in [(2, 0), (3, 1)] {
        store
            .set_gpu_device_limits(GpuAdmissionLimits {
                max_isolated_layers: limit,
                ..policy.limits.gpu
            })
            .unwrap();
        let result = store.reload_mount_with(
            &mut tree,
            &mut mount,
            parse_blueprint(&candidate).unwrap(),
            &mut resident,
        );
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
fn inherited_theme_admits_all_resident_rows_together() {
    let (namespace, policy) = policy();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = draft(
        r#"@fret(1)
        theme contrasting {
            style (.card) { isolate-layer: true }
        }
        template Main { box }
        template Row { box { class: "card" } }"#,
    )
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

    for (limit, isolated_layers) in [(1, 0), (2, 1)] {
        store
            .set_gpu_device_limits(GpuAdmissionLimits {
                max_isolated_layers: limit,
                ..policy.limits.gpu
            })
            .unwrap();
        let result = pool.inherit_themes(&mut tree, &mut store, &mount, container);
        if limit == 1 {
            let error = result.unwrap_err();
            assert!(error.to_string().contains("IsolatedLayers demand of 2"));
        } else {
            result.unwrap();
        }
        for (key, token) in [1, 2].into_iter().zip(tokens) {
            let row = pool.row_mount(&key).unwrap();
            assert_eq!(row.gpu_admission_budget().isolated_layers, isolated_layers);
            assert!(pool.accepts_slot_token_in(&tree, token));
        }
    }
}

#[test]
fn pool_flush_preserves_all_rows_when_a_slot_fails_admission() {
    let (namespace, policy) = policy();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = draft(
        r#"@fret(1)
        template Main { box }
        template Row {
            state label: String = ""
            text { isolate-layer: true; value: label }
        }"#,
    )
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
    let label = tree.children(tokens[0].occupant().node)[0];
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
    assert_eq!(tree.kind(label), Some(&NodeKind::Text("oak".into())));

    store.set_surface_environment(
        &tree,
        surface,
        SurfaceEnvironment::new(ViewportMetrics::new([250.0, 250.0]), 2.0, 2.0),
    );
    pool.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.kind(label), Some(&NodeKind::Text("birch".into())));
    assert!(
        tokens
            .into_iter()
            .all(|token| pool.accepts_slot_token_in(&tree, token))
    );
}

#[test]
fn nested_clips_and_layers_have_inclusive_limits() {
    let (namespace, mut policy) = policy();
    let source = r#"
@fret(1)
template Main {
    box { isolate-layer: true; clip-children: true; radius: 5px
        box { isolate-layer: true; clip-children: true; radius: 5px
            box
        }
    }
}
"#;
    policy.limits.gpu.max_isolated_layers = 2;
    policy.limits.gpu.max_nesting_depth = 2;
    policy.limits.gpu.max_clip_paths = 2;
    policy.limits.gpu.max_offscreen_megapixels = 2;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let blueprint = draft(source);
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

    for (resource, limits) in [
        (
            GpuAdmissionResource::IsolatedLayers,
            fret_data::GpuAdmissionLimits {
                max_isolated_layers: 0,
                ..policy.limits.gpu
            },
        ),
        (
            GpuAdmissionResource::NestingDepth,
            fret_data::GpuAdmissionLimits {
                max_nesting_depth: 1,
                ..policy.limits.gpu
            },
        ),
        (
            GpuAdmissionResource::ClipPaths,
            fret_data::GpuAdmissionLimits {
                max_clip_paths: 1,
                ..policy.limits.gpu
            },
        ),
        (
            GpuAdmissionResource::OffscreenSamples,
            fret_data::GpuAdmissionLimits {
                max_offscreen_megapixels: 1,
                ..policy.limits.gpu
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
    let blueprint = draft("@fret(1)\ntemplate Main { box { backdrop-blur: 7px } }");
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
fn failed_theme_and_batch_leave_existing_values_and_nodes_in_place() {
    let (namespace, mut policy) = policy();
    policy.limits.gpu.max_isolated_layers = 0;
    let mut blueprint = draft(
        r#"
@fret(1)
state show: Bool = false
state alpha: Number = 1.0
theme isolated { style (.sample) { isolate-layer: true } }
template Main {
    box { key: "sample"; class: "sample" }
    if (show) { box { isolate-layer: true } }
}
"#,
    );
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

    assert!(
        mount
            .set_themes(&mut tree, &mut store, ["isolated".into()])
            .is_err()
    );
    let errors = blueprint
        .apply(
            &mut tree,
            &mut store,
            &mut mount,
            &policy,
            [
                update_alpha(),
                PatchOp::SetLocalState {
                    path: "show".into(),
                    value: true.into(),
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
    let (namespace, mut policy) = policy();
    policy.allow_read("alpha");
    let blueprint = draft(
        r#"
@fret(1)
extern alpha: Number
template Main { box { isolate-layer: true; opacity: alpha } }
"#,
    );
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let alpha = store.path("alpha");
    assert!(store.set(alpha, 0.9.into()));
    let mut mount = blueprint
        .mount(&mut tree, &mut store, "Main", Some(namespace), &policy)
        .unwrap();
    let root = mount.root();
    let node = tree.children(root)[0];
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
fn flush_admits_the_incoming_branch_and_retained_exit_together() {
    let (namespace, mut policy) = policy();
    policy.allow_read("first");
    policy.limits.gpu.max_isolated_layers = 1;
    let blueprint = draft(
        r#"
@fret(1)
extern first: Bool
keyframes depart { from { opacity: 1 } to { opacity: 0 } }
style (.retained) { @animation(track: "leave", frames: "depart", duration: 1s, curve: "linear", phase: "exit") }
template Main {
    if (first) { box { key: "first"; class: "retained"; isolate-layer: true } }
    else { box { key: "next"; isolate-layer: true } }
}
"#,
    );
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let first = store.path("first");
    assert!(store.set(first, true.into()));
    let mut mount = blueprint
        .mount(&mut tree, &mut store, "Main", Some(namespace), &policy)
        .unwrap();
    let previous = tree.find_by_key(mount.root(), "first").unwrap();
    assert!(store.set(first, false.into()));
    assert!(mount.flush(&mut tree, &mut store).is_err());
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
    policy.allow_read("show");
    let blueprint = draft(
        r#"
@fret(1)
extern show: Bool
template Main {
    box { key: "anchor" }
    if (show) { box { key: "overlay"; layer: "persistent" } }
}
"#,
    );
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let show = store.path("show");
    assert!(store.set(show, false.into()));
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

    assert!(store.set(show, true.into()));
    let error = mount.flush(&mut tree, &mut store).unwrap_err();
    assert!(error.message.contains("Overlays limit"), "{error}");
    assert_eq!(tree.children(root), &[anchor]);
    assert!(tree.layers().contains(tooltip));

    assert!(tree.close_layer(tooltip));
    mount.flush(&mut tree, &mut store).unwrap();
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
    let blueprint = draft("@fret(1)\ntemplate Main { box { isolate-layer: true } }");
    let limits = fret_data::GpuAdmissionLimits {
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
