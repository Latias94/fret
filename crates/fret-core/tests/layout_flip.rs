use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use allocation_counter::measure;
use fret_core::{
    NodeId, NodeKind, NodeStyle, Transform2d, UiTree,
    behaviors::{Curve, TransitionSpec},
    layout::{LayoutPass, Length, Position, ViewportMetrics},
    observe::{CoreFrameStats, UiObserver},
};
use fret_render::DrawList;

fn layout(tree: &mut UiTree) {
    tree.layout(LayoutPass::new(ViewportMetrics::new([400.0, 300.0])));
}

fn place(tree: &mut UiTree, node: NodeId, [x, y, w, h]: [f32; 4]) {
    tree.node_mut(node)
        .unwrap()
        .edit_style(|style| {
            style.position = Position::Absolute;
            style.inset.left = Some(Length::Px(x));
            style.inset.top = Length::Px(y);
            style.width = Length::Px(w);
            style.height = Length::Px(h);
        })
        .unwrap();
}

fn displayed(tree: &UiTree, node: NodeId) -> [f32; 4] {
    let rect = tree.visual_bounds(node).unwrap();
    [rect.x, rect.y, rect.width, rect.height]
}

fn displayed_corners(tree: &UiTree, node: NodeId) -> [[f32; 2]; 3] {
    let bounds = tree.local_bounds(node).unwrap();
    let transform = tree.world_affine(node).unwrap();
    [[0.0, 0.0], [bounds.width, 0.0], [0.0, bounds.height]].map(|point| transform.point(point))
}

#[test]
fn a_rotated_flip_preserves_corners_and_tangents_across_nonuniform_resizes() {
    for curve in [
        Curve::Linear,
        Curve::Spring {
            response: 0.4,
            damping: 0.8,
        },
    ] {
        let mut tree = UiTree::new();
        let root = tree.spawn(NodeKind::Box, NodeStyle::default());
        let node = tree
            .spawn_child(root, NodeKind::Box, NodeStyle::default())
            .unwrap();
        tree.node_mut(node)
            .unwrap()
            .set_transform(Transform2d {
                rotation: std::f32::consts::FRAC_PI_2,
                ..Default::default()
            })
            .unwrap();
        place(&mut tree, node, [30.0, 60.0, 20.0, 20.0]);
        layout(&mut tree);
        tree.set_layout_transition(
            node,
            Some(TransitionSpec {
                duration: 0.4,
                curve,
            }),
        );

        let original = displayed_corners(&tree, node);
        place(&mut tree, node, [100.0, 40.0, 40.0, 20.0]);
        layout(&mut tree);
        for (before, after) in original
            .into_iter()
            .flatten()
            .zip(displayed_corners(&tree, node).into_iter().flatten())
        {
            assert!((before - after).abs() < 0.0001, "{before} -> {after}");
        }

        let dt = 0.0002;
        assert!(tree.tick_animations(0.08));
        let before = displayed_corners(&tree, node);
        assert!(tree.tick_animations(dt));
        let interrupted = displayed_corners(&tree, node);
        place(&mut tree, node, [80.0, 90.0, 24.0, 58.0]);
        layout(&mut tree);
        let rebased = displayed_corners(&tree, node);
        assert!(tree.tick_animations(dt));
        let after = displayed_corners(&tree, node);
        for (((before, interrupted), rebased), after) in before
            .into_iter()
            .flatten()
            .zip(interrupted.into_iter().flatten())
            .zip(rebased.into_iter().flatten())
            .zip(after.into_iter().flatten())
        {
            assert!((interrupted - rebased).abs() < 0.0001);
            let incoming = (interrupted - before) / dt;
            let outgoing = (after - rebased) / dt;
            assert!(
                (incoming - outgoing).abs() < 5.0,
                "{curve:?}: {incoming} -> {outgoing}"
            );
        }
    }
}

#[test]
fn retarget_preserves_displayed_position_and_velocity_under_an_affine_parent() {
    for curve in [
        Curve::Spring {
            response: 0.4,
            damping: 0.8,
        },
        Curve::Linear,
        Curve::CubicBezier(0.0, 0.0, 0.58, 1.0),
    ] {
        for rotation in [0.0, 0.35] {
            let mut tree = UiTree::new();
            let root = tree.spawn(NodeKind::Box, NodeStyle::default());
            let node = tree
                .spawn_child(root, NodeKind::Box, NodeStyle::default())
                .unwrap();
            tree.node_mut(root)
                .unwrap()
                .set_transform(Transform2d {
                    scale: [1.5, 1.5],
                    translate: [40.0, 20.0],
                    rotation,
                    ..Transform2d::default()
                })
                .unwrap();
            place(&mut tree, node, [20.0, 20.0, 30.0, 40.0]);
            layout(&mut tree);
            tree.set_layout_transition(
                node,
                Some(TransitionSpec {
                    duration: 0.4,
                    curve,
                }),
            );
            place(&mut tree, node, [100.0, 80.0, 70.0, 55.0]);
            layout(&mut tree);
            assert!(tree.tick_animations(0.08));

            let dt = 0.0002;
            let before = displayed(&tree, node);
            assert!(tree.tick_animations(dt));
            let at_retarget = displayed(&tree, node);
            let initial = tree.flip_state(node).unwrap();
            place(&mut tree, node, [35.0, 25.0, 22.0, 30.0]);
            layout(&mut tree);
            let rebased = displayed(&tree, node);
            let resumed = tree.flip_state(node).unwrap();
            assert_eq!(resumed.velocity, initial.velocity);
            for (old, new) in [
                initial.bounds.x,
                initial.bounds.y,
                initial.bounds.width,
                initial.bounds.height,
            ]
            .into_iter()
            .zip([
                resumed.bounds.x,
                resumed.bounds.y,
                resumed.bounds.width,
                resumed.bounds.height,
            ]) {
                assert!((old - new).abs() < 0.0001);
            }
            assert!(tree.tick_animations(dt));
            let after = displayed(&tree, node);
            for i in 0..4 {
                assert!((rebased[i] - at_retarget[i]).abs() < 0.0001);
                let incoming = (at_retarget[i] - before[i]) / dt;
                let outgoing = (after[i] - rebased[i]) / dt;
                assert!(incoming.abs() > 10.0, "channel {i} must be moving");
                assert!(
                    (incoming - outgoing).abs() < 8.0,
                    "{curve:?}, rotation {rotation}, channel {i}: {incoming} -> {outgoing}"
                );
            }
        }
    }
}

#[derive(Default)]
struct LayoutPasses(AtomicUsize);

impl UiObserver for LayoutPasses {
    fn on_frame(&self, stats: CoreFrameStats) {
        self.0.store(stats.layout_passes, Ordering::Relaxed);
    }
}

#[test]
fn nine_flips_move_and_complete_without_warmed_allocations_or_layout() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let nodes = [(); 9].map(|_| {
        tree.spawn_child(root, NodeKind::Box, NodeStyle::default())
            .unwrap()
    });
    for &node in &nodes {
        tree.set_layout_transition(
            node,
            Some(TransitionSpec {
                duration: 0.5,
                curve: Curve::Linear,
            }),
        );
        place(&mut tree, node, [0.0, 0.0, 10.0, 10.0]);
    }
    layout(&mut tree);
    let observer = Arc::new(LayoutPasses::default());
    tree.set_observer(Some(observer.clone()));
    let draw = DrawList::default();

    let start = |tree: &mut UiTree, x| {
        for &node in &nodes {
            place(tree, node, [x, 0.0, 10.0, 10.0]);
        }
        layout(tree);
        tree.observe_frame(&draw);
        assert_eq!(observer.0.load(Ordering::Relaxed), 1);
        tree.clear_dirty();
    };
    start(&mut tree, 40.0);
    for dt in [0.25, 0.25] {
        assert!(tree.tick_animations(dt));
        layout(&mut tree);
        tree.observe_frame(&draw);
        tree.clear_dirty();
    }

    start(&mut tree, 80.0);
    for x in [60.0, 80.0] {
        let stats = measure(|| {
            assert!(tree.tick_animations(0.25));
            layout(&mut tree);
            tree.observe_frame(&draw);
            tree.clear_dirty();
        });
        assert_eq!(observer.0.load(Ordering::Relaxed), 0);
        for &node in &nodes {
            assert_eq!(tree.visual_bounds(node).unwrap().x, x);
            assert_eq!(tree.bounds(node).unwrap().x, 80.0);
        }
        assert_eq!(stats.count_total, 0, "FLIP sample at {x}: {stats:?}");
    }
    assert!(!tree.has_active_animations());
}
