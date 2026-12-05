use accesskit_consumer::{NodeRef, Tree, TreeChangeHandler};
use fret_a11y::accesskit::{Action, ActionRequest, NodeId as AccessId, Role, TreeId};
use fret_a11y::{Accessibility, ActionResult, GraftTarget};
use fret_base::{BaseRuntime, CONTROL_TAGS, ControlId, TreeRow, TreeView, TreeViewSkin};
use fret_core::{
    InputEvent, KeyCode, KeyStroke, Modifiers, NodeId, SeatId, UiTree,
    layout::{LayoutPass, ViewportMetrics},
    semantics::SemanticActionRequest,
    text::TextLayoutCache,
};
use fret_data::{DataStore, parse_blueprint, patch::MountOptions};

const ROW_HEIGHT: f32 = 20.0;

struct VirtualTree {
    tree: UiTree,
    store: DataStore,
    controls: BaseRuntime,
    text: TextLayoutCache,
    root: NodeId,
    outline: NodeId,
    viewport: NodeId,
    control: ControlId,
    metrics: ViewportMetrics,
}

impl VirtualTree {
    fn new(rows: impl IntoIterator<Item = TreeRow>, viewport_rows: usize, selection: &str) -> Self {
        let height = ROW_HEIGHT * viewport_rows as f32;
        let source = format!(
            r#"
@fret(1)

template Main {{
    tree_view &outline {{
        key: "outline"
        row-height: {ROW_HEIGHT}
        selection-mode: "{selection}"
        width: 260px
        height: {height}
        host_slot &viewport @part(content) {{
            key: "viewport"
            width: 260px
            height: {height}
            scroll-axis: "vertical"
        }}
    }}
}}
        "#
        );
        let skin = parse_blueprint(
            r#"
            @fret(1)

            template Row {
                state row_key: String = ""
                state label: String = ""
                box @part(item) {
                    text {
                        text: label
                    }
                }
            }
        "#,
        )
        .unwrap()
        .compile(&[])
        .unwrap();
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let mut controls = BaseRuntime::default();
        let mount = parse_blueprint(&source)
            .unwrap()
            .compile(CONTROL_TAGS)
            .unwrap()
            .mount(
                &mut tree,
                &mut store,
                "Main",
                MountOptions {
                    track_changes: true,
                    ..Default::default()
                },
            )
            .unwrap();
        controls.attach(&mut tree, &mut store, &mount).unwrap();
        let root = mount.root();
        let outline = tree.find_by_key(root, "outline").unwrap();
        let viewport = mount.host_slot("viewport").unwrap();
        let control = controls.control(outline).unwrap();
        controls
            .set_tree_view_rows(&mut tree, &mut store, control, rows)
            .unwrap();
        controls
            .set_tree_view_skin(
                &mut tree,
                &mut store,
                &mount,
                control,
                TreeViewSkin::new(skin, "Row", viewport_rows).with_overscan(0),
            )
            .unwrap();
        Self {
            tree,
            store,
            controls,
            text: TextLayoutCache::new(),
            root,
            outline,
            viewport,
            control,
            metrics: ViewportMetrics::new([260.0, height]),
        }
    }

    fn layout(&mut self) {
        self.tree
            .layout(LayoutPass::new(self.metrics).with_text(&mut self.text, 1.0));
        self.controls
            .refresh_tree_view(&mut self.tree, &mut self.store, self.control)
            .unwrap();
        self.tree
            .layout(LayoutPass::new(self.metrics).with_text(&mut self.text, 1.0));
    }

    fn view(&self) -> &TreeView {
        self.controls.tree_view(self.control).unwrap()
    }

    fn run_semantic(&mut self, request: SemanticActionRequest) -> bool {
        self.controls
            .dispatch_semantic(
                &mut self.tree,
                &mut self.store,
                self.root,
                SeatId::PRIMARY,
                request,
            )
            .is_some()
    }

    fn key(&mut self, code: KeyCode, modifiers: Modifiers) {
        let event = InputEvent::KeyDown {
            stroke: KeyStroke::logical(code, modifiers),
            repeat: false,
        };
        assert!(
            self.controls
                .dispatch(
                    &mut self.tree,
                    &mut self.store,
                    self.root,
                    event,
                    Default::default()
                )
                .consumed
        );
    }
}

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
    let mut ui = VirtualTree::new(rows, 1, "single");
    ui.layout();
    let slot = ui.view().row_node("folder-a").unwrap();
    assert!(ui.view().row_node("folder-b").is_none());
    let origin = ui.tree.semantics_id(slot);
    let mut projection = Accessibility::default();
    projection.set_active(true);
    let graft = GraftTarget {
        tree_id: TreeId::ROOT,
        scale: 1.0,
    };
    let _ = projection.update(&ui.tree, ui.root, &mut ui.text, graft);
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
    let ActionResult::Widget(stale) = expand(&mut ui.tree, origin) else {
        panic!("the first folder advertises Expand");
    };

    assert!(ui.tree.set_scroll_offset(ui.viewport, [0.0, 20.0]));
    ui.layout();
    assert_eq!(ui.view().row_node("folder-b"), Some(slot));
    let current = ui.tree.semantics_id(slot);
    assert_ne!(current, origin);
    assert!(!ui.run_semantic(stale));
    assert!(!ui.view().row_info("folder-b").unwrap().expanded);

    let _ = projection.update(&ui.tree, ui.root, &mut ui.text, graft);
    let ActionResult::Widget(valid) = projection.action(
        &mut ui.tree,
        ActionRequest {
            action: Action::Expand,
            data: None,
            target_tree: TreeId::ROOT,
            target_node: AccessId(current),
        },
    ) else {
        panic!("the recycled folder advertises its own Expand");
    };
    assert!(ui.run_semantic(valid));
    assert!(ui.view().row_info("folder-b").unwrap().expanded);
}

#[test]
fn ten_thousand_model_rows_keep_selection_and_accesskit_hierarchy_after_recycling() {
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

    let mut ui = VirtualTree::new(rows, VIEWPORT_ROWS, "multiple");
    assert_eq!(ui.text.register_font_bytes(ttf_noto_sans::REGULAR), 1);
    ui.layout();
    let first = ui.view().row_node("root").unwrap();
    let parent = ui.view().row_node("parent").unwrap();
    let old_parent = AccessId(ui.tree.semantics_id(parent));
    let mut projection = Accessibility::default();
    projection.set_active(true);
    let target = GraftTarget {
        tree_id: TreeId::ROOT,
        scale: 1.0,
    };
    let [initial]: [_; 1] = projection
        .update(&ui.tree, ui.root, &mut ui.text, target)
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

    assert!(ui.tree.set_focus_in(ui.root, ui.outline));
    ui.key(KeyCode::Home, Modifiers::default());
    assert_eq!(
        ui.tree.semantic_node(ui.outline).unwrap().active_descendant,
        Some(first)
    );
    ui.key(KeyCode::Enter, Modifiers::default());
    let shift = Modifiers {
        shift: true,
        ..Default::default()
    };
    ui.key(KeyCode::End, shift);
    ui.key(KeyCode::Enter, shift);
    ui.layout();
    let selection = ui.controls.state(ui.control).unwrap().accepted_value();
    assert_eq!(selection.as_list().unwrap().len(), COUNT);
    assert_eq!(ui.tree.focused(), Some(ui.outline));
    assert_eq!(
        ui.tree.semantic_node(ui.outline).unwrap().active_descendant,
        Some(ui.view().row_node("part-9996").unwrap())
    );
    // Count every retained UiTree node, not just the key count in the virtual pool.
    assert!(
        ui.tree.len() <= 4 + VIEWPORT_ROWS * 5,
        "{} retained nodes",
        ui.tree.len()
    );
    assert!(ui.view().row_node("parent").is_none());
    assert_eq!(
        projection.action(
            &mut ui.tree,
            ActionRequest {
                action: Action::Collapse,
                data: None,
                target_tree: TreeId::ROOT,
                target_node: old_parent,
            }
        ),
        ActionResult::Ignored
    );
    for update in projection.update(&ui.tree, ui.root, &mut ui.text, target) {
        consumer.update_and_process_changes(update, &mut IgnoreChanges);
    }
    assert!(
        consumer
            .state()
            .node_by_tree_local_id(old_parent, TreeId::ROOT)
            .is_none()
    );

    assert!(
        ui.tree
            .set_scroll_offset(ui.viewport, [0.0, ROW_HEIGHT * 4.0])
    );
    ui.layout();
    assert!(ui.view().row_node("parent").is_none());
    let leaf = ui.view().row_node("part-1").unwrap();
    for update in projection.update(&ui.tree, ui.root, &mut ui.text, target) {
        consumer.update_and_process_changes(update, &mut IgnoreChanges);
    }
    let leaf = consumer
        .state()
        .node_by_tree_local_id(AccessId(ui.tree.semantics_id(leaf)), TreeId::ROOT)
        .unwrap();
    assert_eq!(leaf.role(), Role::TreeItem);
    assert_eq!(leaf.data().level(), Some(3));
    assert_eq!(leaf.data().position_in_set(), Some(1));
    assert_eq!(leaf.data().size_of_set(), Some(COUNT - 3));
}
