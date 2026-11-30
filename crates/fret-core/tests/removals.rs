use fret_core::{NodeKind, NodeStyle, UiTree};

#[test]
fn cursors_advance_independently_and_ignore_foreign_trees() {
    let mut tree = UiTree::new();
    let parent = tree.spawn(NodeKind::Box, NodeStyle::default());
    let child = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.append_child(parent, child).unwrap();
    let last = tree.spawn(NodeKind::Box, NodeStyle::default());
    let mut first = tree.removal_cursor();
    let mut slower = tree.removal_cursor();
    assert!(tree.drain_removals(&mut first).unwrap().next().is_none());

    assert!(tree.remove_subtree(parent));
    assert_eq!(
        tree.drain_removals(&mut first).unwrap().next(),
        Some(parent)
    );
    assert!(
        UiTree::new()
            .drain_removals(&mut first)
            .unwrap()
            .next()
            .is_none()
    );
    let mut late = tree.removal_cursor();
    assert!(tree.remove_subtree(last));
    assert_eq!(
        tree.drain_removals(&mut first).unwrap().collect::<Vec<_>>(),
        [child, last]
    );
    assert_eq!(
        tree.drain_removals(&mut slower)
            .unwrap()
            .collect::<Vec<_>>(),
        [parent, child, last]
    );
    assert_eq!(
        tree.drain_removals(&mut late).unwrap().collect::<Vec<_>>(),
        [last]
    );
    drop(tree);
    assert!(!first.is_live());
}

#[test]
fn an_idle_cursor_lags_without_interrupting_a_regular_subscriber() {
    let mut tree = UiTree::new();
    let mut idle = tree.removal_cursor();
    let mut current = tree.removal_cursor();
    for _ in 0..16_384 {
        let node = tree.spawn(NodeKind::Box, NodeStyle::default());
        assert!(tree.remove_subtree(node));
        assert!(tree.drain_removals(&mut current).unwrap().eq([node]));
    }
    assert!(tree.drain_removals(&mut idle).is_err());

    let node = tree.spawn(NodeKind::Box, NodeStyle::default());
    assert!(tree.remove_subtree(node));
    assert!(tree.drain_removals(&mut idle).unwrap().eq([node]));
}
