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
    assert!(tree.drain_removals(&mut first).next().is_none());

    assert!(tree.remove_subtree(parent));
    assert_eq!(tree.drain_removals(&mut first).next(), Some(parent));
    assert!(UiTree::new().drain_removals(&mut first).next().is_none());
    let mut late = tree.removal_cursor();
    assert!(tree.remove_subtree(last));
    assert_eq!(
        tree.drain_removals(&mut first).collect::<Vec<_>>(),
        [child, last]
    );
    assert_eq!(
        tree.drain_removals(&mut slower).collect::<Vec<_>>(),
        [parent, child, last]
    );
    assert_eq!(tree.drain_removals(&mut late).collect::<Vec<_>>(), [last]);
    drop(tree);
    assert!(!first.is_live());
}
