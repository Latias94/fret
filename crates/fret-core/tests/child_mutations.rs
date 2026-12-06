use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use fret_core::{
    CueId, CueTrigger, DirtyFlags, HapticKind, NodeId, NodeKind, NodeStyle, PseudoState, SeatId,
    TreeError, UiTree,
    behaviors::{FocusRecovery, Layer, LayerKind},
    input::CueSpec,
    layout::{LayoutPass, Length, ViewportMetrics},
    observe::{CoreFrameStats, InvalidationCause, UiObserver},
};

#[test]
fn spawn_child_appends_authored_content_and_inherits_parent_state() {
    let mut tree = UiTree::new();
    let parent = tree.spawn(NodeKind::Box, NodeStyle::default());
    let sibling = tree
        .spawn_child(
            parent,
            NodeKind::Box,
            NodeStyle::default().with(|style| style.focus_mode = fret_core::FocusMode::All),
        )
        .unwrap();
    assert!(tree.set_focus_in(parent, sibling));
    tree.set_pseudo_state(parent, PseudoState::READ_ONLY, true);
    tree.clear_dirty();

    let kind = NodeKind::Text("ready".into());
    let style = NodeStyle::default().with(|style| style.width = Length::Px(30.0));
    let child = tree.spawn_child(parent, kind.clone(), style).unwrap();

    assert_eq!(tree.len(), 3);
    assert_eq!(tree.parent(child), Some(parent));
    assert_eq!(tree.children(parent), &[sibling, child]);
    assert_eq!(tree.kind(child), Some(&kind));
    assert_eq!(tree.style(child).unwrap().width, Length::Px(30.0));
    assert!(tree.pseudo_state(child).contains(PseudoState::READ_ONLY));
    assert_eq!(tree.focused(), Some(sibling));
    assert_eq!(tree.dirty_flags(child), DirtyFlags::ALL);
    assert!(
        tree.dirty_flags(parent)
            .contains(DirtyFlags::LAYOUT | DirtyFlags::A11Y)
    );
    assert!(tree.dirty_flags(sibling).is_empty());
}

#[test]
fn spawn_child_with_a_missing_parent_leaves_the_tree_unchanged() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let mut removals = tree.removal_cursor();
    tree.clear_dirty();
    let a11y = tree.subscribe_a11y();

    assert_eq!(
        tree.spawn_child(NodeId::default(), NodeKind::Box, NodeStyle::default()),
        Err(TreeError::MissingNode)
    );

    assert_eq!(tree.len(), 1);
    assert!(tree.children(root).is_empty());
    assert!(tree.dirty_nodes().is_empty());
    assert!(!a11y.has_pending(&tree));
    assert!(tree.drain_removals(&mut removals).unwrap().next().is_none());
}

struct ParentInvalidations {
    parent: NodeId,
    topology: AtomicUsize,
}

impl UiObserver for ParentInvalidations {
    fn on_frame(&self, _: CoreFrameStats) {}

    fn on_invalidation(&self, node: NodeId, _: DirtyFlags, cause: InvalidationCause) {
        if node == self.parent && cause == InvalidationCause::Topology {
            self.topology.fetch_add(1, Ordering::Relaxed);
        }
    }
}

#[test]
fn remove_children_detaches_anchored_layers_and_coalesces_parent_invalidation() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let parent = tree
        .spawn_child(root, NodeKind::Box, NodeStyle::default())
        .unwrap();
    let fixed = NodeStyle::default().with(|style| {
        style.width = Length::Px(20.0);
        style.height = Length::Px(30.0);
    });
    let anchor = tree
        .spawn_child(parent, NodeKind::Box, fixed.clone())
        .unwrap();
    let branch = tree
        .spawn_child(parent, NodeKind::Box, NodeStyle::default())
        .unwrap();
    let descendant = tree.spawn_child(branch, NodeKind::Box, fixed).unwrap();
    let popup = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.open_layer(
        root,
        Layer::new(popup, LayerKind::Popover).with(|layer| layer.anchor = Some(anchor)),
    )
    .unwrap();
    let layout = |tree: &mut UiTree| {
        tree.layout(LayoutPass::new(ViewportMetrics::new([200.0, 200.0])));
    };
    layout(&mut tree);
    assert!(tree.bounds(parent).unwrap().height > 0.0);

    let observer = Arc::new(ParentInvalidations {
        parent,
        topology: AtomicUsize::new(0),
    });
    tree.set_observer(Some(observer.clone()));
    let mut removals = tree.removal_cursor();
    tree.clear_dirty();
    assert_eq!(tree.remove_children(parent), Ok(2));

    tree.flush_observer_invalidations();
    assert_eq!(observer.topology.load(Ordering::Relaxed), 1);
    assert!(tree.children(parent).is_empty());
    assert_eq!(tree.layer_surface(popup), None);
    assert!(tree.kind(popup).is_some());
    let mut removed: Vec<_> = tree.drain_removals(&mut removals).unwrap().collect();
    let mut expected = [anchor, branch, descendant];
    removed.sort_unstable();
    expected.sort_unstable();
    assert_eq!(removed, expected);
    assert_eq!(tree.remove_children(parent), Ok(0));
    assert_eq!(tree.remove_children(branch), Err(TreeError::MissingNode));
    layout(&mut tree);
    assert_eq!(tree.bounds(parent).unwrap().height, 0.0);
}

#[test]
fn remove_children_recovers_focus_once_outside_the_entire_batch() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let parent = tree
        .spawn_child(root, NodeKind::Box, NodeStyle::default())
        .unwrap();
    let focusable = NodeStyle::default().with(|style| style.focus_mode = fret_core::FocusMode::All);
    let first = tree
        .spawn_child(parent, NodeKind::Text("first".into()), focusable.clone())
        .unwrap();
    let second = tree
        .spawn_child(parent, NodeKind::Text("second".into()), focusable.clone())
        .unwrap();
    let external = tree.spawn_child(root, NodeKind::Box, focusable).unwrap();
    tree.set_focus_recovery(
        first,
        FocusRecovery {
            target: Some(second),
        },
    );
    tree.set_focus_recovery(
        second,
        FocusRecovery {
            target: Some(first),
        },
    );
    tree.set_cue_capacity(8);
    for id in [first, second, external] {
        tree.set_cue(
            id,
            CueTrigger::Focus,
            Some(CueSpec {
                cue: CueId("focus".into()),
                haptic: HapticKind::None,
                param: None,
            }),
        );
    }
    tree.set_text_input(first, Some(Default::default()));
    tree.set_text_input(second, Some(Default::default()));
    assert!(tree.set_focus_in(root, first));
    assert!(tree.is_text_editing(first));
    assert!(
        tree.pseudo_state(parent)
            .contains(PseudoState::FOCUS_WITHIN)
    );
    assert_eq!(
        tree.drain_cues().map(|cue| cue.source).collect::<Vec<_>>(),
        [first]
    );

    assert_eq!(tree.remove_children(parent), Ok(2));

    assert!(tree.kind(first).is_none() && tree.kind(second).is_none());
    assert_eq!(tree.focused(), Some(external));
    assert!(
        !tree
            .pseudo_state(parent)
            .contains(PseudoState::FOCUS_WITHIN)
    );
    assert_eq!(
        tree.drain_cues().map(|cue| cue.source).collect::<Vec<_>>(),
        [external]
    );
    tree.clear_focus_for_seat(SeatId::PRIMARY);
    assert!(!tree.pseudo_state(root).contains(PseudoState::FOCUS_WITHIN));
}
