use std::num::NonZeroU32;

use fret_core::{
    NodeKind, NodeStyle, PseudoState, UiTree,
    behaviors::{Layer, LayerKind},
    layout::ViewportMetrics,
};
use fret_data::{
    BlueprintDraft, DataStore, GpuAdmissionResource, GpuSurfaceBounds, MountId, PatchOp,
    SandboxPolicy, SurfaceEnvironment, ValidationKind, parse_blueprint,
    patch::{EnvironmentScope, MountOptions},
};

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
    assert!(store.drain_actions(&mut tree).is_empty());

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
    assert!(store.drain_actions(&mut tree).is_empty());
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
    assert!(store.drain_actions(&mut tree).is_empty());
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
