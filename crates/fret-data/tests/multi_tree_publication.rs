#![cfg(feature = "source")]

use std::num::NonZeroU32;

use fret_core::{ChangeSource, EventKind, NodeKind, NodeStyle, UiAction, UiTree};
#[cfg(feature = "hot-reload")]
use fret_data::patch::patch_blueprint;
use fret_data::{
    BlueprintDraft, DataStore, GpuAdmissionLimits, GpuAdmissionResource, GpuSurfaceBounds, MountId,
    SandboxPolicy, ValidationKind, parse_blueprint,
    patch::{EnvironmentScope, MountDelta, MountOptions, MountedBlueprint},
};

fn mount(
    tree: &mut UiTree,
    store: &mut DataStore,
    namespace: &str,
    source: &str,
) -> MountedBlueprint {
    parse_blueprint(source)
        .unwrap()
        .compile(&[])
        .unwrap()
        .mount(
            tree,
            store,
            "Main",
            MountOptions {
                namespace: Some(MountId(namespace.into())),
                track_changes: true,
                ..Default::default()
            },
        )
        .unwrap()
}

const CONDITIONAL: &str = r#"@fret(1)
extern shown: Bool
template Main {
    if (shown) { box { key: "detail" } }
}
"#;

#[test]
fn single_tree_publication_requires_the_other_structural_reader() {
    let [mut left, mut right] = [UiTree::new(), UiTree::new()];
    let mut store = DataStore::new();
    let shown = store.path("shown");
    assert!(store.set(shown, false.into()));
    let ingress = store.enable_ingress();
    let mut a = mount(&mut left, &mut store, "left", CONDITIONAL);
    let mut b = mount(&mut right, &mut store, "right", CONDITIONAL);
    let revision = store.value_revision();

    ingress.submit(shown, true.into());
    for (tree, view) in [(&mut left, &mut a), (&mut right, &mut b)] {
        let error = store.publish_frame(tree, [&mut *view]).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("must participate in publication")
        );
        assert!(tree.children(view.root()).is_empty());
        assert_eq!(store.value_revision(), revision);
        assert_eq!(store.get(shown), Some(&false.into()));
        assert!(!ingress.is_empty());
    }
    let error = store
        .publish_frame(&mut left, [&mut a, &mut b])
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("mount belongs to a different UI tree")
    );
    assert_eq!(store.value_revision(), revision);
    assert!(!ingress.is_empty());
}

#[test]
fn shared_ingress_and_tree_input_publish_only_when_both_trees_admit() {
    const SOURCE: &str = r#"@fret(1)
extern shown: Bool
extern rows: List<Int>
action clicked(Int)
template Main {
    state count: Int = 0
    button {
        key: "counter"; value: count;
        on click => { set count = count + 1; emit clicked(count); }
    }
    if (shown) {
        box {
            key: "detail";
            for row in (rows) key (row.self) { text { value: row; } }
        }
    }
}
"#;
    let valid_rows = || vec![1_i64.into(), 2_i64.into()].into();
    for rejecting in [None, Some(0), Some(1)] {
        let [mut left, mut right] = [UiTree::new(), UiTree::new()];
        let mut store = DataStore::new();
        let shown = store.path("shown");
        let rows = [store.path("left_rows"), store.path("right_rows")];
        assert!(store.set(shown, false.into()));
        for (index, path) in rows.into_iter().enumerate() {
            let values = if rejecting == Some(index) {
                vec![1_i64.into(), 1_i64.into()].into()
            } else {
                valid_rows()
            };
            assert!(store.set(path, values));
        }
        let ingress = store.enable_ingress();
        let mut a = mount(
            &mut left,
            &mut store,
            "left",
            &SOURCE.replace("rows", "left_rows"),
        );
        let mut b = mount(
            &mut right,
            &mut store,
            "right",
            &SOURCE.replace("rows", "right_rows"),
        );
        let roots = [a.root(), b.root()];
        let tree_ids = [left.id(), right.id()];
        let counts = [(&mut left, &a), (&mut right, &b)].map(|(tree, mount)| {
            let button = tree.find_by_key(mount.root(), "counter").unwrap();
            assert!(tree.trigger(button, &EventKind::Click, ChangeSource::Mouse));
            mount.take_delta(&mut store);
            mount
                .local_path_for("Main", mount.root_instance(), "count")
                .unwrap()
        });
        let revision = store.value_revision();
        let revisions = [shown, counts[0], counts[1]].map(|path| store.revision(path));
        ingress.submit(shown, true.into());
        if let Some(index) = rejecting {
            let error = store
                .publish_frames([(&mut left, [&mut a]), (&mut right, [&mut b])])
                .unwrap_err();
            assert!(error.to_string().contains("duplicate row key"), "{error}");
            assert_eq!(store.publication_stage(), None);
            assert_eq!(store.value_revision(), revision);
            assert_eq!(
                [shown, counts[0], counts[1]].map(|path| store.revision(path)),
                revisions
            );
            assert_eq!(store.get(shown), Some(&false.into()));
            assert!(!ingress.is_empty());
            for ((tree, mount), path) in [(&left, &a), (&right, &b)].into_iter().zip(&counts) {
                assert_eq!(store.get(*path), Some(&0_i64.into()));
                assert!(tree.find_by_key(mount.root(), "detail").is_none());
                assert!(tree.has_input_output());
                assert_eq!(mount.take_delta(&mut store), MountDelta::default());
            }
            ingress.submit(rows[index], valid_rows());
        }

        let published = store
            .publish_frames([(&mut left, [&mut a]), (&mut right, [&mut b])])
            .unwrap();
        let [first, second] = published.as_slice() else {
            panic!("expected one batch per tree");
        };
        assert_eq!(first.id, second.id);
        assert_eq!(store.publication_stage(), None);
        assert!(ingress.is_empty());
        assert_eq!(store.get(shown), Some(&true.into()));
        for (index, (tree, mount)) in [(&left, &a), (&right, &b)].into_iter().enumerate() {
            assert_eq!(store.get(counts[index]), Some(&1_i64.into()));
            assert_eq!(
                store.revision(counts[index]),
                revisions[index + 1].map(|revision| revision + 1)
            );
            assert!(!tree.has_input_output());
            let detail = tree.find_by_key(roots[index], "detail").unwrap();
            let delta = mount.take_delta(&mut store);
            assert_eq!(tree.children(detail).len(), 2);
            assert_eq!(delta.spawned.len(), 3);
            assert!(delta.spawned.contains(&detail));
            let [action] = published[index].actions.as_slice() else {
                panic!("expected one action per tree");
            };
            assert_eq!(action.occupant.unwrap().tree, tree_ids[index]);
            assert!(
                matches!(&action.action, UiAction::Trigger { payload: Some(value), .. }
                if value.as_i64() == Some(1))
            );
        }
    }
}

#[cfg(feature = "hot-reload")]
#[test]
fn removing_a_host_slot_retires_an_omitted_child_unless_it_has_moved() {
    const PARENT: &str = r#"@fret(1)
template Main {
    host_slot { key: "old" }
    host_slot { key: "kept" }
}
"#;
    const REPLACEMENT: &str = r#"@fret(1)
template Main { host_slot { key: "kept" } }
"#;
    const CHILD: &str = r#"@fret(1)
state saved: String = "draft"
template Main {
    text_input { key: "editor"; value <=> saved; }
    box
}
"#;

    for (moved, supplied) in [(true, false), (false, false), (false, true)] {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let mut parent = mount(&mut tree, &mut store, "parent", PARENT);
        let mut child = mount(&mut tree, &mut store, "child", CHILD);
        let root = child.root();
        let mut authored = child.live_nodes().collect::<Vec<_>>();
        authored.sort_unstable();
        let editor = tree.find_by_key(root, "editor").unwrap();
        let saved = child.module_local_path(&store, editor, "saved").unwrap();
        let old = parent.host_slot("old").unwrap();
        let kept = parent.host_slot("kept").unwrap();
        let wrapper = tree
            .spawn_child(old, NodeKind::Box, NodeStyle::default())
            .unwrap();
        tree.append_child(wrapper, root).unwrap();
        child.take_delta(&mut store);
        if moved {
            tree.append_child(kept, root).unwrap();
        }

        let replacement = parse_blueprint(REPLACEMENT).unwrap();
        if supplied {
            store
                .reload_mount_group_with(&mut tree, &mut parent, replacement, [&mut child], &mut ())
                .unwrap();
        } else {
            patch_blueprint(&mut tree, &mut store, &mut parent, replacement).unwrap();
        }

        assert_eq!(parent.host_slot("kept"), Some(kept));
        assert!(tree.kind(old).is_none());
        assert!(tree.kind(wrapper).is_none());
        if moved {
            assert_eq!(tree.parent(root), Some(kept));
            assert!(child.tracks_changes(&store));
            assert_eq!(store.get(saved), Some(&"draft".into()));
            assert!(child.take_delta(&mut store).removed.is_empty());
        } else {
            assert!(tree.kind(root).is_none());
            let retired = !child.tracks_changes(&store);
            let state_released = store.get(saved).is_none();
            let replacement = mount(&mut tree, &mut store, "child", CHILD);
            assert!(retired);
            assert!(state_released);
            assert!(tree.kind(replacement.root()).is_some());
            assert_eq!(child.take_delta(&mut store).removed, authored);
            assert!(child.take_delta(&mut store).removed.is_empty());
        }
    }
}

#[test]
fn gpu_reservations_follow_the_staged_surface_only_when_admitted() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let resident_blur = store.path("resident_blur");
    assert!(store.set(resident_blur, true.into()));
    let ingress = store.enable_ingress();
    let [from, to, moving_surface] =
        [(); 3].map(|_| tree.spawn(NodeKind::Box, NodeStyle::default()));
    tree.append_child(from, moving_surface).unwrap();
    let moving_draft = BlueprintDraft::new(
        parse_blueprint("@fret(1)\ntemplate Main { box { backdrop-blur: 6px } }").unwrap(),
    );
    let resident_draft = BlueprintDraft::new(
        parse_blueprint(
            "@fret(1)\nextern resident_blur: Bool\n\
             template Main { if (resident_blur) { box { backdrop-blur: 6px } } }",
        )
        .unwrap(),
    );
    let mut mount_at = |surface, namespace: &str, blueprint: &BlueprintDraft| {
        let namespace = MountId(namespace.into());
        let mut policy = SandboxPolicy::for_mount(namespace.clone());
        policy.allow_read("resident_blur");
        policy.gpu_surface = Some(GpuSurfaceBounds {
            attachment_extent: [100, 100],
            max_scale: 1.0,
            max_samples_per_pixel: NonZeroU32::MIN,
        });
        blueprint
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
    let mut moving = mount_at(moving_surface, "mod.moving", &moving_draft);
    let mut resident = mount_at(to, "mod.resident", &resident_draft);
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

    ingress.submit(resident_blur, false.into());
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
