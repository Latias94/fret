use std::sync::{Arc, Mutex};

use fret_core::observe::{
    CoreFrameStats, InvalidationCause, Semantics, SnapshotFlags, SnapshotMode, UiObserver,
};
use fret_core::paint::extract_draw_list;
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
    fn on_frame(&mut self, stats: CoreFrameStats) {
        self.0.lock().unwrap().frames.push(stats);
    }

    fn on_invalidation(&mut self, _id: NodeId, _flags: DirtyFlags, cause: InvalidationCause) {
        self.0.lock().unwrap().causes.push(cause);
    }
}

#[test]
fn snapshot_filters_private_nodes_and_frame_fingerprints_expose_stale_paint() {
    let mut tree = UiTree::new();
    let trace = Arc::new(Mutex::new(Trace::default()));
    tree.set_observer(Some(Box::new(Observer(trace.clone()))));
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle {
            background: Color::BLACK,
            ..Default::default()
        },
    );
    tree.set_bounds(root, Rect::new(0.0, 0.0, 100.0, 100.0));
    let secret = tree.spawn(NodeKind::Text("private text".into()), NodeStyle::default());
    tree.set_key(secret, "private key").unwrap();
    tree.append_child(root, secret).unwrap();
    tree.set_semantics(
        secret,
        Some(Semantics {
            flags: SnapshotFlags::SECRET,
            ..Default::default()
        }),
    );
    let debug = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.set_semantics(
        debug,
        Some(Semantics {
            flags: SnapshotFlags::DEBUG_OVERLAY,
            ..Default::default()
        }),
    );
    tree.append_child(root, debug).unwrap();
    let public = tree.snapshot(SnapshotMode::Public);
    assert_eq!(public.nodes.len(), 2);
    assert!(public.nodes[1].label.is_none() && public.nodes[1].key.is_none());
    assert_eq!(tree.snapshot(SnapshotMode::Inspector).nodes.len(), 3);

    let mut out = DrawList::new();
    let mut text = TextLayoutCache::new();
    extract_draw_list(&tree, root, &mut text, 1.0, &mut out);
    tree.set_semantics(
        root,
        Some(Semantics {
            label: Some("paint changed".into()),
            ..Default::default()
        }),
    );
    tree.set_background(root, Color::WHITE).unwrap();
    tree.observe_frame(&out);
    extract_draw_list(&tree, root, &mut text, 1.0, &mut out);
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
fn observing_an_empty_frame_reports_the_last_root_removal() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let trace = Arc::new(Mutex::new(Trace::default()));
    tree.set_observer(Some(Box::new(Observer(trace.clone()))));
    let mut list = DrawList::new();
    let mut text = TextLayoutCache::new();
    tree.remove_subtree(root);
    extract_draw_list(&tree, root, &mut text, 1.0, &mut list);
    let trace = trace.lock().unwrap();
    let [frame] = trace.frames.as_slice() else {
        panic!("expected one empty frame")
    };
    assert_eq!(
        (frame.removed, frame.live_nodes, frame.draw_commands),
        (1, 0, 0)
    );
}
