use std::sync::{Arc, Mutex};

#[test]
fn observer_can_reenter_frame_reporting_and_does_not_poison_the_tree() {
    use std::sync::{
        OnceLock, Weak,
        atomic::{AtomicUsize, Ordering},
    };

    #[derive(Default)]
    struct Reentrant {
        calls: AtomicUsize,
        tree: OnceLock<Weak<UiTree>>,
    }
    impl UiObserver for Reentrant {
        fn on_frame(&self, _stats: CoreFrameStats) {
            match self.calls.fetch_add(1, Ordering::Relaxed) {
                0 => self
                    .tree
                    .get()
                    .unwrap()
                    .upgrade()
                    .unwrap()
                    .observe_frame(&DrawList::new()),
                2 => panic!("application observer failure"),
                _ => {}
            }
        }
    }

    let mut tree = UiTree::new();
    let observer = Arc::new(Reentrant::default());
    tree.set_observer(Some(observer.clone()));
    let tree = Arc::new(tree);
    observer.tree.set(Arc::downgrade(&tree)).unwrap();
    tree.observe_frame(&DrawList::new());
    assert_eq!(observer.calls.load(Ordering::Relaxed), 2);
    assert!(
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(
            || tree.observe_frame(&DrawList::new())
        ))
        .is_err()
    );
    tree.observe_frame(&DrawList::new());
    assert_eq!(observer.calls.load(Ordering::Relaxed), 4);
}

use fret_core::observe::{CoreFrameStats, InvalidationCause, SnapshotMode, UiObserver};
use fret_core::paint::{PaintCache, extract_draw_list, extract_draw_list_unobserved};
use fret_core::semantics::{SemanticsActions, SemanticsFlags, SemanticsNode, SemanticsRole};
use fret_core::text::TextLayoutCache;
use fret_core::{DirtyFlags, NodeId, NodeKind, NodeStyle, UiTree};
use fret_render::{Color, DrawList, Rect};

#[derive(Default)]
struct Trace {
    frames: Vec<CoreFrameStats>,
    causes: Vec<InvalidationCause>,
}

struct Observer(Arc<Mutex<Trace>>);

impl UiObserver for Observer {
    fn on_frame(&self, stats: CoreFrameStats) {
        self.0.lock().unwrap().frames.push(stats);
    }

    fn on_invalidation(&self, _id: NodeId, _flags: DirtyFlags, cause: InvalidationCause) {
        self.0.lock().unwrap().causes.push(cause);
    }

    fn wants_semantics_fingerprint(&self) -> bool {
        true
    }
}

#[test]
fn semantics_fingerprint_requires_observer_opt_in() {
    struct CountersOnly(Arc<Mutex<Trace>>);

    impl UiObserver for CountersOnly {
        fn on_frame(&self, stats: CoreFrameStats) {
            self.0.lock().unwrap().frames.push(stats);
        }
    }

    let mut tree = UiTree::new();
    let trace = Arc::new(Mutex::new(Trace::default()));
    tree.set_observer(Some(Arc::new(CountersOnly(trace.clone()))));
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| style.background = Color::WHITE),
    );
    tree.node_mut(root)
        .and_then(|mut node| node.set_bounds(Rect::new(0.0, 0.0, 100.0, 100.0)))
        .unwrap();
    let mut text = TextLayoutCache::new();
    let mut paint = PaintCache::new();
    let mut list = DrawList::new();
    extract_draw_list_unobserved(&tree, root, &mut text, &mut paint, 1.0, &mut list);
    assert!(trace.lock().unwrap().frames.is_empty());
    tree.observe_frame(&list);
    let counters = trace.lock().unwrap().frames[0];
    assert_eq!((counters.spawned, counters.draw_commands), (1, 1));
    assert_eq!(counters.draw_list_fingerprint, list.fingerprint());
    assert_eq!(counters.semantics_fingerprint, 0);

    tree.set_observer(Some(Arc::new(Observer(trace.clone()))));
    extract_draw_list(&tree, root, &mut text, &mut paint, 1.0, &mut list);
    let with_fingerprint = trace.lock().unwrap().frames[1];
    let expected = tree.snapshot(SnapshotMode::Public).fingerprint();
    assert_ne!(expected, 0);
    assert_eq!(with_fingerprint.semantics_fingerprint, expected);
    assert_eq!(with_fingerprint.draw_list_fingerprint, list.fingerprint());
}

#[test]
fn snapshot_filters_private_nodes_and_frame_fingerprints_expose_stale_paint() {
    let mut tree = UiTree::new();
    let trace = Arc::new(Mutex::new(Trace::default()));
    tree.set_observer(Some(Arc::new(Observer(trace.clone()))));
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.background = Color::BLACK;
        }),
    );
    tree.node_mut(root)
        .and_then(|mut node| node.set_bounds(Rect::new(0.0, 0.0, 100.0, 100.0)))
        .unwrap();
    let secret = tree.spawn(NodeKind::Text("private text".into()), NodeStyle::default());
    tree.node_mut(secret)
        .and_then(|mut node| node.set_key("private key"))
        .unwrap();
    tree.append_child(root, secret).unwrap();
    tree.node_mut(secret)
        .and_then(|mut node| {
            node.set_semantics(Some(SemanticsNode::default().with(|node| {
                node.flags = SemanticsFlags::SECRET;
                node.value = Some("hidden value".into());
                node.description = Some("hidden description".into());
                node.test_id = Some("hidden identifier".into());
            })))
        })
        .unwrap();
    let debug = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.node_mut(debug)
        .and_then(|mut node| {
            node.set_semantics(Some(SemanticsNode::default().with(|node| {
                node.flags = SemanticsFlags::DEBUG_OVERLAY;
            })))
        })
        .unwrap();
    tree.append_child(root, debug).unwrap();
    let public = tree.snapshot(SnapshotMode::Public);
    assert_eq!(public.nodes.len(), 2);
    assert!(public.nodes[1].semantics.label.is_none() && public.nodes[1].key.is_none());
    assert_eq!(public.nodes[1].semantics.role, SemanticsRole::Text);
    assert!(public.nodes[1].semantics.value.is_none());
    assert!(public.nodes[1].semantics.description.is_none());
    assert!(public.nodes[1].semantics.test_id.is_none());
    assert_eq!(tree.snapshot(SnapshotMode::Inspector).nodes.len(), 3);

    let mut out = DrawList::new();
    let mut text = TextLayoutCache::new();
    let mut paint = PaintCache::new();
    extract_draw_list(&tree, root, &mut text, &mut paint, 1.0, &mut out);
    tree.node_mut(root)
        .and_then(|mut node| {
            node.set_semantics(Some(SemanticsNode::default().with(|node| {
                node.label = Some("paint changed".into());
            })))
        })
        .unwrap();
    tree.node_mut(root)
        .and_then(|mut node| node.set_background(Color::WHITE))
        .unwrap();
    tree.observe_frame(&out);
    extract_draw_list(&tree, root, &mut text, &mut paint, 1.0, &mut out);
    let trace = trace.lock().unwrap();
    let [initial, stale, current] = trace.frames.as_slice() else {
        panic!("expected three observations")
    };
    assert_eq!(
        (initial.spawned, initial.live_nodes, initial.draw_commands),
        (3, 3, 1)
    );
    assert_eq!(stale.draw_list_fingerprint, initial.draw_list_fingerprint);
    assert_ne!(stale.semantics_fingerprint, initial.semantics_fingerprint);
    assert_eq!(stale.semantics_fingerprint, current.semantics_fingerprint);
    assert_ne!(current.draw_list_fingerprint, stale.draw_list_fingerprint);
    assert!(trace.causes.contains(&InvalidationCause::Semantics));
}

#[test]
fn resolved_semantics_keep_geometry_and_input_updates_until_a11y_pulls_them() {
    let mut tree = UiTree::new();
    let button = tree.spawn(
        NodeKind::Text("Submit".into()),
        NodeStyle::default().with(|style| {
            style.focusable = true;
        }),
    );
    let mut a11y = tree.subscribe_a11y();
    tree.set_click_action(button, Some(fret_core::ActionId(42)));
    tree.node_mut(button)
        .and_then(|mut node| node.set_bounds(Rect::new(1.0, 2.0, 40.0, 16.0)))
        .unwrap();
    tree.clear_dirty();
    assert_eq!(a11y.pull(&tree).unwrap().count(), 1);
    let semantics = tree.semantic_node(button).unwrap();
    assert_eq!(semantics.role, SemanticsRole::Button);
    assert!(
        semantics
            .actions
            .contains(SemanticsActions::ACTIVATE | SemanticsActions::FOCUS)
    );
    assert_eq!(
        tree.node_for_semantics_id(button.semantics_id()),
        Some(button)
    );
    assert!(tree.activate_semantic(button, button));
    assert!(matches!(
        tree.drain_actions().next(),
        Some(fret_core::UiAction::Trigger {
            action: fret_core::ActionId(42),
            source_kind: fret_core::ChangeSource::Programmatic,
            ..
        })
    ));
}

#[test]
fn observing_an_empty_frame_reports_the_last_root_removal() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let trace = Arc::new(Mutex::new(Trace::default()));
    tree.set_observer(Some(Arc::new(Observer(trace.clone()))));
    let mut list = DrawList::new();
    let mut text = TextLayoutCache::new();
    let _ = tree.remove_subtree(root);
    extract_draw_list(
        &tree,
        root,
        &mut text,
        &mut PaintCache::new(),
        1.0,
        &mut list,
    );
    let trace = trace.lock().unwrap();
    let [frame] = trace.frames.as_slice() else {
        panic!("expected one empty frame")
    };
    assert_eq!(
        (frame.removed, frame.live_nodes, frame.draw_commands),
        (1, 0, 0)
    );
}

#[test]
fn motion_defers_one_affine_refresh_for_many_transformed_nodes_until_input() {
    use fret_core::behaviors::{Animation, Curve, KeyframeTrack, MotionProperty};
    use fret_core::{InputEvent, PointerId, UiValue};

    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let trace = Arc::new(Mutex::new(Trace::default()));
    tree.set_observer(Some(Arc::new(Observer(trace.clone()))));
    let anim = Animation {
        duration: 2.0,
        curve: Curve::Linear,
        looping: false,
        essential: false,
        tracks: vec![
            KeyframeTrack::new(
                MotionProperty::TranslateX,
                vec![(0.0, UiValue::F64(0.0)), (1.0, UiValue::F64(32.0))],
            )
            .unwrap(),
        ],
    };
    let ids: Vec<_> = (0..8)
        .map(|i| {
            let id = tree.spawn(NodeKind::Box, NodeStyle::default());
            tree.node_mut(id)
                .and_then(|mut node| node.set_bounds(Rect::new(0.0, 16.0 * i as f32, 10.0, 10.0)))
                .unwrap();
            tree.append_child(root, id).unwrap();
            tree.set_animation(id, Some(anim.clone()));
            id
        })
        .collect();
    assert!(tree.tick_animations(1.0));
    let list = DrawList::new();
    tree.observe_frame(&list);
    let event = InputEvent::PointerMove {
        id: PointerId::Mouse,
        delta: [20.0, 0.0],
        point: [20.0, 5.0],
    };
    for _ in 0..2 {
        assert_eq!(
            tree.dispatch(root, event.clone(), Default::default())
                .target,
            Some(ids[0])
        );
    }
    tree.observe_frame(&list);
    let trace = trace.lock().unwrap();
    assert_eq!(
        (
            trace.frames[0].affine_refreshes,
            trace.frames[1].affine_refreshes
        ),
        (0, 1)
    );
}

#[test]
fn a_layout_solve_with_unchanged_bounds_reuses_input_affines() {
    use fret_core::layout::{LayoutPass, Length, ViewportMetrics};
    use fret_core::{InputEvent, PointerId, Transform2d};

    let mut tree = UiTree::new();
    let trace = Arc::new(Mutex::new(Trace::default()));
    tree.set_observer(Some(Arc::new(Observer(trace.clone()))));
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Px(20.0);
            style.height = Length::Px(20.0);
        }),
    );
    tree.node_mut(root)
        .and_then(|mut node| {
            node.set_transform(Transform2d {
                translate: [50.0, 0.0],
                ..Default::default()
            })
        })
        .unwrap();
    let viewport = ViewportMetrics::new([100.0, 100.0]);
    let event = InputEvent::PointerMove {
        id: PointerId::Mouse,
        delta: [0.0, 0.0],
        point: [60.0, 10.0],
    };
    let list = DrawList::new();
    for _ in 0..2 {
        tree.mark_dirty(root, DirtyFlags::LAYOUT);
        tree.layout(LayoutPass::new(viewport));
        assert_eq!(
            tree.dispatch(root, event.clone(), Default::default())
                .target,
            Some(root)
        );
        tree.observe_frame(&list);
    }
    let trace = trace.lock().unwrap();
    assert_eq!(trace.frames[0].affine_refreshes, 1);
    assert_eq!(trace.frames[1].layout_passes, 1);
    assert_eq!(trace.frames[1].affine_refreshes, 0);
}
