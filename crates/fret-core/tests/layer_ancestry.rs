use fret_core::behaviors::{Layer, LayerKind};
use fret_core::{NodeKind, NodeStyle, PseudoState, TreeError, UiTree};

#[test]
fn append_child_rejects_a_cycle_through_the_layer_surface() {
    let mut tree = UiTree::new();
    let surface = tree.spawn(NodeKind::Box, NodeStyle::default());
    let host = tree.spawn(NodeKind::Box, NodeStyle::default());
    let popup = tree.spawn(NodeKind::Box, NodeStyle::default());
    let leaf = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| style.focus_mode = fret_core::FocusMode::All),
    );
    let layer = Layer::new(popup, LayerKind::Popover);

    tree.append_child(surface, host).unwrap();
    tree.open_layer(host, layer).unwrap();
    tree.append_child(popup, leaf).unwrap();
    assert!(tree.set_focus_in(host, leaf));
    assert!(
        tree.pseudo_state(surface)
            .contains(PseudoState::FOCUS_WITHIN)
    );
    let nodes = [surface, host, popup, leaf];
    let states = nodes.map(|id| tree.pseudo_state(id));
    tree.clear_dirty();
    let a11y = tree.subscribe_a11y();

    // The effective parent chain runs from leaf through popup and host to surface.
    assert_eq!(
        tree.append_child(leaf, surface),
        Err(TreeError::CycleDetected)
    );

    assert_eq!(tree.len(), nodes.len());
    assert_eq!(
        nodes.map(|id| tree.parent(id)),
        [None, Some(surface), None, Some(popup)]
    );
    assert_eq!(tree.children(surface), &[host]);
    assert_eq!(tree.children(popup), &[leaf]);
    assert!(tree.children(host).is_empty());
    assert!(tree.children(leaf).is_empty());
    assert_eq!(tree.layer_surface(popup), Some(host));
    assert!(tree.layers().paint_order().eq([layer]));
    assert_eq!(tree.focused(), Some(leaf));
    assert_eq!(nodes.map(|id| tree.pseudo_state(id)), states);
    assert!(tree.dirty_nodes().is_empty());
    assert!(!a11y.has_pending(&tree));
}
