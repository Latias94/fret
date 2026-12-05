use std::time::Duration;

use fret_base::{BaseRuntime, CONTROL_TAGS, NodePool, PoolChange, UiSurfaceRuntime};
use fret_core::{
    NodeId, NodeKind, UiTree,
    layout::{Size, ViewportMetrics},
    paint::PaintCache,
    semantics::SemanticsRole,
    text::TextLayoutCache,
};
use fret_data::{
    DataStore,
    frame::{SurfaceFrame, SurfaceFrameInput},
    parse_blueprint,
    patch::MountOptions,
};
use fret_render::DrawList;

#[test]
fn pooled_nodes_keep_keys_and_rotate_semantic_identity_on_rebind() {
    let mut tree = UiTree::new();
    let mut pool = NodePool::default();
    pool.reconcile(&mut tree, [1, 2, 2], |_, _| {});
    assert_eq!(pool.len(), 2);
    let stable = pool.get(&2).unwrap();
    let recycled = pool.get(&1).unwrap();
    let old_identity = tree.semantics_id(recycled);
    let mut binds = Vec::new();
    pool.reconcile(&mut tree, [2, 3, 3], |_, change| match change {
        PoolChange::Bind {
            key,
            node,
            previous,
        } => binds.push((*key, node, previous.copied())),
        PoolChange::Remove { .. } => panic!("the leaving slot should be recycled"),
    });
    assert_eq!(pool.get(&2), Some(stable));
    assert_eq!(binds, [(3, recycled, Some(1))]);
    let mut slots: Vec<_> = pool.slots().map(|(&key, node)| (key, node)).collect();
    slots.sort_unstable_by_key(|&(key, _)| key);
    assert_eq!(slots, [(2, stable), (3, recycled)]);
    assert_ne!(tree.semantics_id(recycled), old_identity);
    assert_eq!(
        pool.set_item_semantics(&mut tree, &3, SemanticsRole::ListItem, Some((3, 10)), None),
        Some(recycled)
    );
    assert_eq!(
        tree.authored_semantics(recycled).unwrap().position_in_set,
        Some(4)
    );

    let stable_identity = tree.semantics_id(stable);
    assert!(tree.remove_subtree(recycled));
    let mut removed = false;
    pool.reconcile(&mut tree, [3], |_, change| {
        removed |= matches!(change, PoolChange::Remove { key: &3, node } if node == recycled);
    });
    assert!(removed);
    assert_eq!(pool.slots().collect::<Vec<_>>(), [(&3, stable)]);
    assert_ne!(tree.semantics_id(stable), stable_identity);

    pool.reconcile(&mut tree, [], |_, _| {});
    assert_eq!(pool.slots().count(), 0);
    assert!(tree.kind(stable).is_none());
}

#[test]
fn surface_clock_advances_once_and_removed_mounts_deliver_final_deltas() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut controls = BaseRuntime::default();
    let mut text = TextLayoutCache::new();
    let mut paint_cache = PaintCache::default();
    let mut draw_list = DrawList::default();
    let source = r#"
        @fret(1)

        template Root {
            toggle &toggle { key: "toggle";
                box @part(trigger) {
                    width: 32px
                    height: 20px
                }
            }
        }
    "#;
    let mut mount = controls
        .mount(
            &mut tree,
            &mut store,
            parse_blueprint(source).unwrap(),
            "Root",
            Default::default(),
        )
        .unwrap();
    let mut other = controls
        .mount(
            &mut tree,
            &mut store,
            parse_blueprint(source).unwrap(),
            "Root",
            Default::default(),
        )
        .unwrap();
    let root = mount.root();
    let retired = other.root();
    let toggle = tree.find_by_key(retired, "toggle").unwrap();
    let id = controls.control(toggle).unwrap();
    let input = SurfaceFrameInput::new(root, ViewportMetrics::new([240.0, 160.0]), 1.0, 0.016);
    let mut runtime = UiSurfaceRuntime::new(
        SurfaceFrame {
            tree: &mut tree,
            store: &mut store,
            text: &mut text,
            paint_cache: &mut paint_cache,
            draw_list: &mut draw_list,
        },
        &mut controls,
    );
    runtime.advance(Duration::from_millis(16));
    assert!(runtime.frame.tree.remove_subtree(retired));
    let mut removed = Vec::new();
    let result = runtime
        .step_with_mount_deltas(input, [&mut mount, &mut other], |_, _, mount, delta| {
            assert_eq!(mount.root(), NodeId::default());
            removed.extend_from_slice(&delta.removed);
        })
        .unwrap();
    assert!(result.repainted);
    assert_eq!(controls.frame_counter(), 1);
    assert!(controls.state(id).is_none());
    assert!(removed.contains(&toggle));
    assert_eq!(other.root(), NodeId::default());

    let runtime = UiSurfaceRuntime::new(
        SurfaceFrame {
            tree: &mut tree,
            store: &mut store,
            text: &mut text,
            paint_cache: &mut paint_cache,
            draw_list: &mut draw_list,
        },
        &mut controls,
    );
    runtime
        .step_with_measure(input, [&mut mount], |_, _, _, _, _| Size::ZERO)
        .unwrap();
    assert_eq!(controls.frame_counter(), 2);
}

#[test]
fn attaching_an_undrained_mount_retires_controls_when_its_root_is_removed() {
    let blueprint = parse_blueprint(
        r#"@fret(1)
template Root { toggle &toggle { key: "toggle"; box &trigger @part(trigger) { key: "trigger" } } }"#,
    )
    .unwrap()
    .compile(CONTROL_TAGS)
    .unwrap();
    for use_surface_frame in [false, true] {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let mut controls = BaseRuntime::default();
        let mut mount = blueprint
            .mount(
                &mut tree,
                &mut store,
                "Root",
                MountOptions {
                    track_changes: true,
                    ..Default::default()
                },
            )
            .unwrap();
        controls.attach(&mut tree, &mut store, &mount).unwrap();
        let toggle = tree.find_by_key(mount.root(), "toggle").unwrap();
        let trigger = tree.find_by_key(mount.root(), "trigger").unwrap();
        let id = controls.control(toggle).unwrap();
        assert!(controls.part_owner(trigger).is_some());
        assert!(tree.remove_subtree(mount.root()));
        let mut removed = Vec::new();
        if use_surface_frame {
            // Another controller can retire the mount and receive its final authored delta first.
            removed.extend(mount.unmount(&mut tree, &mut store).removed);
        }
        let receive = |_: &mut UiTree,
                       _: &DataStore,
                       _: &fret_data::patch::MountedBlueprint,
                       delta: &fret_data::patch::MountDelta| {
            removed.extend_from_slice(&delta.removed);
        };
        if use_surface_frame {
            let root = tree.spawn(NodeKind::Box, Default::default());
            UiSurfaceRuntime::new(
                SurfaceFrame {
                    tree: &mut tree,
                    store: &mut store,
                    text: &mut TextLayoutCache::new(),
                    paint_cache: &mut PaintCache::default(),
                    draw_list: &mut DrawList::default(),
                },
                &mut controls,
            )
            .step_with_mount_deltas(
                SurfaceFrameInput::new(root, ViewportMetrics::new([240.0, 160.0]), 1.0, 0.0),
                [&mut mount],
                receive,
            )
            .unwrap();
        } else {
            controls
                .flush_with_mount_deltas(&mut tree, &mut store, &mut mount, receive)
                .unwrap();
        }
        assert_eq!(mount.root(), NodeId::default());
        assert_eq!(removed, [toggle]);
        assert!(!removed.contains(&trigger), "{removed:?}");
        assert!(controls.part_owner(trigger).is_none());
        assert!(controls.control(toggle).is_none());
        assert!(controls.state(id).is_none());
    }
}
