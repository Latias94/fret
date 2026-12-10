use std::path::PathBuf;

use fret_core::behaviors::{Layer, LayerKind};
use fret_core::input::{DragKindId, DropTarget};
use fret_core::{InputEvent, NodeKind, NodeStyle, PseudoState, UiAction, UiTree};
use fret_render::Rect;

#[test]
fn external_file_hover_moves_and_clears_and_drop_rechecks_the_live_target() {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let first = tree
        .spawn_child(root, NodeKind::Box, NodeStyle::default())
        .unwrap();
    let final_zone = tree
        .spawn_child(root, NodeKind::Box, NodeStyle::default())
        .unwrap();
    let label = tree
        .spawn_child(first, NodeKind::Box, NodeStyle::default())
        .unwrap();
    tree.node_mut(root)
        .and_then(|mut node| node.set_bounds(Rect::new(0.0, 0.0, 180.0, 40.0)))
        .unwrap();
    tree.node_mut(first)
        .and_then(|mut node| node.set_bounds(Rect::new(0.0, 0.0, 40.0, 40.0)))
        .unwrap();
    tree.node_mut(final_zone)
        .and_then(|mut node| node.set_bounds(Rect::new(50.0, 0.0, 40.0, 40.0)))
        .unwrap();
    tree.node_mut(label)
        .and_then(|mut node| node.set_bounds(Rect::new(2.0, 2.0, 20.0, 20.0)))
        .unwrap();
    let zone = DropTarget {
        accepts: [DragKindId::EXTERNAL_FILES].into_iter().collect(),
        zones: Default::default(),
        allow_ui_descendant: false,
    };
    tree.set_drop_target(first, Some(zone.clone()));
    tree.set_drop_target(final_zone, Some(zone));
    let paths = [
        PathBuf::from("第一张.png"),
        PathBuf::from("animated scene.fret"),
    ];
    let hover = || InputEvent::ExternalFileHover {
        paths: paths.to_vec(),
        point: [5.0, 5.0],
    };
    assert_eq!(
        tree.dispatch(root, hover(), Default::default()).target,
        Some(first)
    );
    assert!(tree.pseudo_state(first).contains(PseudoState::DRAG_OVER));
    assert!(tree.pending_actions().is_empty());
    assert!(
        tree.dispatch(root, InputEvent::ExternalFileLeave, Default::default())
            .consumed
    );
    assert!(!tree.pseudo_state(first).contains(PseudoState::DRAG_OVER));

    let _ = tree.dispatch(root, hover(), Default::default());
    let modal = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.open_layer(root, Layer::new(modal, LayerKind::Modal))
        .unwrap();
    assert!(!tree.pseudo_state(first).contains(PseudoState::DRAG_OVER));
    let drop = |x| InputEvent::ExternalFileDrop {
        paths: paths.to_vec(),
        point: [x, 5.0],
    };
    assert!(
        tree.dispatch(root, drop(5.0), Default::default())
            .target
            .is_none()
    );
    assert!(tree.pending_actions().is_empty());
    assert!(tree.close_layer(modal));

    let _ = tree.dispatch(root, hover(), Default::default());
    tree.set_pseudo_state(first, PseudoState::DISABLED, true);
    assert!(!tree.pseudo_state(first).contains(PseudoState::DRAG_OVER));
    assert!(
        tree.dispatch(root, drop(5.0), Default::default())
            .target
            .is_none()
    );
    assert!(tree.pending_actions().is_empty());
    tree.set_pseudo_state(first, PseudoState::DISABLED, false);
    let _ = tree.dispatch(root, hover(), Default::default());
    assert_eq!(
        tree.dispatch(root, drop(60.0), Default::default()).target,
        Some(final_zone)
    );
    assert!(!tree.pseudo_state(first).contains(PseudoState::DRAG_OVER));
    assert!(
        !tree
            .pseudo_state(final_zone)
            .contains(PseudoState::DRAG_OVER)
    );
    assert_eq!(
        tree.drain_actions().collect::<Vec<_>>(),
        [UiAction::ExternalFileDrop {
            target: final_zone,
            paths: paths.to_vec(),
            surface: tree.surface_origin(root),
        }]
    );
}
