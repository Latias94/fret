use accesskit_consumer::{NodeRef, Tree, TreeChangeHandler};
use fret_a11y::accesskit::{Action, ActionRequest, NodeId as AccessId, Role, TreeId};
use fret_a11y::{Accessibility, ActionResult, GraftTarget};
use fret_core::{
    InputEvent, KeyCode, KeyStroke, Modifiers, NodeKind, NodeStyle, UiTree,
    behaviors::SelectionMode,
    layout::{LayoutPass, Length, ViewportMetrics},
    text::TextLayoutCache,
};
use fret_widgets::primitives::{
    Primitive, TreeModel, TreeRow, TreeView, TreeVirtualOptions, Widgets,
};

struct IgnoreChanges;

impl TreeChangeHandler for IgnoreChanges {
    fn node_added(&mut self, _: &NodeRef) {}
    fn node_removed(&mut self, _: &NodeRef) {}
    fn node_updated(&mut self, _: &NodeRef, _: &NodeRef) {}
    fn focus_moved(&mut self, _: Option<&NodeRef>, _: Option<&NodeRef>) {}
}

#[test]
fn validated_expand_cannot_reach_a_different_row_in_the_same_slot() {
    let rows = [
        TreeRow::new("folder-a", "Folder A"),
        TreeRow {
            parent: Some("folder-a".into()),
            ..TreeRow::new("child-a", "Child A")
        },
        TreeRow::new("folder-b", "Folder B"),
        TreeRow {
            parent: Some("folder-b".into()),
            ..TreeRow::new("child-b", "Child B")
        },
    ];
    let mut tree = UiTree::new();
    let mut widgets = Widgets::default();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let outline = widgets
        .spawn(
            &mut tree,
            Some(root),
            Primitive::TreeView(
                TreeView::virtualized(TreeModel::new(rows).unwrap(), SelectionMode::Single)
                    .with_virtual_options(TreeVirtualOptions {
                        row_height: 20.0,
                        overscan: 0,
                        ..Default::default()
                    }),
            ),
            NodeStyle::default().with(|style| {
                style.width = Length::Percent(100.0);
                style.height = Length::Px(20.0);
            }),
        )
        .unwrap();
    let mut text = TextLayoutCache::new();
    let layout = |tree: &mut UiTree, widgets: &mut Widgets, text: &mut TextLayoutCache| {
        let metrics = ViewportMetrics::new([260.0, 20.0]);
        tree.layout(LayoutPass::new(metrics).with_text(text, 1.0));
        widgets.sync_layout(tree);
        tree.layout(LayoutPass::new(metrics).with_text(text, 1.0));
    };
    layout(&mut tree, &mut widgets, &mut text);
    let slot = widgets.tree_row(outline, "folder-a").unwrap();
    assert!(widgets.tree_row(outline, "folder-b").is_none());
    let origin = tree.semantics_id(slot);
    let mut projection = Accessibility::default();
    projection.set_active(true);
    let graft = GraftTarget {
        tree_id: TreeId::ROOT,
        scale: 1.0,
    };
    let _ = projection.update(&tree, root, &mut text, graft);
    let expand = |tree: &mut UiTree, id| {
        projection.action(
            tree,
            ActionRequest {
                action: Action::Expand,
                data: None,
                target_tree: TreeId::ROOT,
                target_node: AccessId(id),
            },
        )
    };
    let ActionResult::Widget(stale) = expand(&mut tree, origin) else {
        panic!("the first folder advertises Expand");
    };

    assert!(tree.set_scroll_offset(outline, [0.0, 20.0]));
    layout(&mut tree, &mut widgets, &mut text);
    assert_eq!(widgets.tree_row(outline, "folder-b"), Some(slot));
    let current = tree.semantics_id(slot);
    assert_ne!(current, origin);
    assert!(!widgets.run_semantic_action(&mut tree, root, stale));
    assert!(!widgets.is_tree_row_expanded(&tree, slot));

    let _ = projection.update(&tree, root, &mut text, graft);
    let ActionResult::Widget(valid) = projection.action(
        &mut tree,
        ActionRequest {
            action: Action::Expand,
            data: None,
            target_tree: TreeId::ROOT,
            target_node: AccessId(current),
        },
    ) else {
        panic!("the recycled folder advertises its own Expand");
    };
    assert!(widgets.run_semantic_action(&mut tree, root, valid));
    assert!(widgets.is_tree_row_expanded(&tree, slot));
}

#[test]
fn ten_thousand_model_rows_keep_selection_and_accesskit_hierarchy_after_recycling() {
    const ROW_HEIGHT: f32 = 20.0;
    const VIEWPORT_ROWS: usize = 8;
    const COUNT: usize = 10_000;
    let mut rows: Vec<_> = [
        ("root", None),
        ("group", Some("root")),
        ("parent", Some("group")),
    ]
    .into_iter()
    .map(|(key, parent)| {
        let mut row = TreeRow::new(key, key);
        row.parent = parent.map(Into::into);
        row.expanded = true;
        row
    })
    .collect();
    rows.extend((0..COUNT - 3).map(|index| {
        let name = format!("part-{index}");
        let mut row = TreeRow::new(name.as_str(), name.as_str());
        row.parent = Some("parent".into());
        row
    }));

    let mut tree = UiTree::new();
    let mut widgets = Widgets::default();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let outline = widgets
        .spawn(
            &mut tree,
            Some(root),
            Primitive::TreeView(
                TreeView::virtualized(TreeModel::new(rows).unwrap(), SelectionMode::Multiple)
                    .with_virtual_options(TreeVirtualOptions {
                        row_height: ROW_HEIGHT,
                        overscan: 0,
                        ..Default::default()
                    }),
            ),
            NodeStyle::default().with(|style| {
                style.width = Length::Percent(100.0);
                style.height = Length::Px(ROW_HEIGHT * VIEWPORT_ROWS as f32);
            }),
        )
        .unwrap();
    let mut text = TextLayoutCache::new();
    assert_eq!(text.register_font_bytes(ttf_noto_sans::REGULAR), 1);
    let layout = |tree: &mut UiTree, widgets: &mut Widgets, text: &mut TextLayoutCache| {
        let metrics = ViewportMetrics::new([260.0, ROW_HEIGHT * VIEWPORT_ROWS as f32]);
        tree.layout(LayoutPass::new(metrics).with_text(text, 1.0));
        widgets.sync_layout(tree);
        tree.layout(LayoutPass::new(metrics).with_text(text, 1.0));
    };
    layout(&mut tree, &mut widgets, &mut text);
    let first = widgets.tree_row(outline, "root").unwrap();
    let parent = widgets.tree_row(outline, "parent").unwrap();
    let old_parent = AccessId(tree.semantics_id(parent));
    let mut projection = Accessibility::default();
    projection.set_active(true);
    let target = GraftTarget {
        tree_id: TreeId::ROOT,
        scale: 1.0,
    };
    let [initial]: [_; 1] = projection
        .update(&tree, root, &mut text, target)
        .try_into()
        .unwrap();
    let mut consumer = Tree::new(initial, true);
    let parent_data = consumer
        .state()
        .node_by_tree_local_id(old_parent, TreeId::ROOT)
        .unwrap();
    assert_eq!(parent_data.data().level(), Some(2));
    assert_eq!(parent_data.data().is_expanded(), Some(true));
    assert!(parent_data.data().supports_action(Action::Collapse));

    let key = |tree: &mut UiTree, widgets: &mut Widgets, code, modifiers| {
        let event = InputEvent::KeyDown {
            stroke: KeyStroke::logical(code, modifiers),
            repeat: false,
        };
        assert!(
            widgets
                .dispatch(tree, root, event, Default::default())
                .consumed
        );
    };
    assert!(tree.set_focus_in(root, first));
    key(&mut tree, &mut widgets, KeyCode::Home, Modifiers::default());
    key(
        &mut tree,
        &mut widgets,
        KeyCode::End,
        Modifiers {
            shift: true,
            ..Default::default()
        },
    );
    layout(&mut tree, &mut widgets, &mut text);
    assert_eq!(
        widgets.tree_selection(outline).unwrap().iter().count(),
        COUNT
    );
    assert_eq!(tree.focused(), widgets.tree_row(outline, "part-9996"));
    // Count every retained UiTree node, not just the key count in the virtual pool.
    assert!(
        tree.len() <= 4 + VIEWPORT_ROWS * 5,
        "{} retained nodes",
        tree.len()
    );
    assert!(widgets.tree_row(outline, "parent").is_none());
    assert_eq!(
        projection.action(
            &mut tree,
            ActionRequest {
                action: Action::Collapse,
                data: None,
                target_tree: TreeId::ROOT,
                target_node: old_parent,
            }
        ),
        ActionResult::Ignored
    );
    for update in projection.update(&tree, root, &mut text, target) {
        consumer.update_and_process_changes(update, &mut IgnoreChanges);
    }
    assert!(
        consumer
            .state()
            .node_by_tree_local_id(old_parent, TreeId::ROOT)
            .is_none()
    );

    assert!(tree.set_scroll_offset(outline, [0.0, ROW_HEIGHT * 4.0]));
    layout(&mut tree, &mut widgets, &mut text);
    assert!(widgets.tree_row(outline, "parent").is_none());
    let leaf = widgets.tree_row(outline, "part-1").unwrap();
    for update in projection.update(&tree, root, &mut text, target) {
        consumer.update_and_process_changes(update, &mut IgnoreChanges);
    }
    let leaf = consumer
        .state()
        .node_by_tree_local_id(AccessId(tree.semantics_id(leaf)), TreeId::ROOT)
        .unwrap();
    assert_eq!(leaf.role(), Role::TreeItem);
    assert_eq!(leaf.data().level(), Some(3));
    assert_eq!(leaf.data().position_in_set(), Some(1));
    assert_eq!(leaf.data().size_of_set(), Some(COUNT - 3));
}
