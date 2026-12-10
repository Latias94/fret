use fret_base::{BaseRuntime, ControlId, TreeRow};
use fret_core::{
    InputEvent, InputResponse, KeyCode, Modifiers, NodeId, SeatId, UiAction, UiTree,
    layout::{LayoutPass, ViewportMetrics},
    text::TextLayoutCache,
};
use fret_data::{DataStore, UiValue, parse_blueprint, patch::MountedBlueprint};

const SOURCE: &str = r#"
@fret(1)
action clicked() = "clicked"
action picked() = "picked"
action renamed(key: RowKey, label: String) = "renamed"
component RenameTree() wraps headless::TreeView {
    event rename(key: RowKey, label: String)
    tree_view &outline(
        key: "outline",
        row_template: "Row",
        row_capacity: 4,
        row_overscan: 0,
        row_height: 20,
        w: 160px,
        h: 60px,
    ) {
        scroll_view(w: 160px, h: 60px, axis: .y) {
            host_slot &rows(key: "rows") as export part content
        }
    }
}
export component Row() {
    state row_key: String = ""
    state label: String = ""
    row(h: 20px, w: 160px) as export part item {
        text &row_label(label, key: "row_label", w: 80px)
        text_input(w: 80px, h: 20px) as export part input
    }
}
export component Outline() {
    RenameTree &outline {
        on rename(key: row, label: label) => emit renamed(key: row, label: label)
    }
}
export component Controls() {
    col(w: 410px, h: 380px) {
        listbox &list(key: "list", w: 160px) {
            col as export part content {
                text("Other", item_key: "other", h: 20px) as export part option
                text("Pine", item_key: "pine", h: 20px) as export part option
                text("Pine Blocked", item_key: "blocked", disabled: true, h: 20px) as export part option
                text("Pine Grove", item_key: "grove", h: 20px) as export part option
                text("Plum", item_key: "plum", h: 20px) as export part option
            }
        }
        select &select(key: "select", multiple: true) {
            text &select_trigger("Choose", hit: .opaque, key: "select_trigger", w: 100px, h: 20px) as export part trigger
            col(w: 160px, h: 60px) as export part content {
                text("Other", item_key: "other", h: 20px) as export part option
                text("Pine", item_key: "pine", h: 20px) as export part option
                text("Pine Grove", item_key: "grove", h: 20px) as export part option
            }
        }
        menu &menu(key: "menu") {
            text &trigger("Open", hit: .opaque, key: "trigger", w: 100px, h: 20px) as export part trigger
            col(w: 160px, h: 100px) as export part content {
                menu_item &other(key: "other", a11y_label: "Other", h: 20px) as export part entry
                menu_item &pine(key: "pine", a11y_label: "Pine", h: 20px) as export part entry
                menu_item &blocked(
                    key: "blocked",
                    a11y_label: "Pine Blocked",
                    disabled: true,
                    h: 20px,
                ) as export part entry
                menu_item &grove(key: "grove", a11y_label: "Pine Grove", h: 20px) as export part entry {
                    on select => emit picked()
                    on click => {
                        emit clicked()
                    }
                }
                menu_item &plum(key: "plum", a11y_label: "Plum", h: 20px) as export part entry
            }
        }
    }
}
"#;

struct Scene {
    runtime: BaseRuntime,
    tree: UiTree,
    store: DataStore,
    mount: MountedBlueprint,
    text: TextLayoutCache,
}

impl Scene {
    fn new() -> Self {
        Self::with_source(SOURCE)
    }

    fn with_source(source: &str) -> Self {
        Self::mount(source, "Controls")
    }

    fn mount(source: &str, entry: &str) -> Self {
        let mut runtime = BaseRuntime::default();
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        crate::fixture::seed_externs(&mut store, source, &[("muted", false.into())]);
        let mount = runtime
            .mount(
                &mut tree,
                &mut store,
                parse_blueprint(source).unwrap(),
                entry,
                Default::default(),
            )
            .unwrap();
        let mut scene = Self {
            runtime,
            tree,
            store,
            mount,
            text: TextLayoutCache::new(),
        };
        scene.layout();
        scene
    }

    fn layout(&mut self) {
        self.tree.layout(
            LayoutPass::new(ViewportMetrics::new([410.0, 380.0])).with_text(&mut self.text, 1.0),
        );
        self.runtime.sync_layout(&mut self.tree);
    }

    fn node(&self, key: &str) -> NodeId {
        self.mount
            .live_nodes()
            .find(|&node| {
                crate::fixture::matches_key(&self.tree, &self.store, &self.mount, node, key)
            })
            .unwrap()
    }

    fn focus(&mut self, node: NodeId) {
        assert!(
            self.tree
                .set_focus_for_seat(self.mount.root(), SeatId::PRIMARY, node)
        );
    }

    fn dispatch(&mut self, event: InputEvent) -> InputResponse {
        self.runtime.dispatch(
            &mut self.tree,
            &mut self.store,
            self.mount.root(),
            event,
            Default::default(),
        )
    }

    fn key(&mut self, key: KeyCode) -> InputResponse {
        self.stroke(key, Modifiers::default())
    }

    fn stroke(&mut self, key: KeyCode, modifiers: Modifiers) -> InputResponse {
        self.dispatch(crate::common::modified_key_down(key, modifiers))
    }

    fn type_key(&mut self, text: &str) {
        assert!(self.key(KeyCode::Character(text.into())).consumed);
    }

    fn commit(&mut self, text: &str) {
        assert!(self.dispatch(InputEvent::TextCommit(text.into())).consumed);
    }

    fn active_label(&self, owner: NodeId) -> String {
        let descendant = self
            .tree
            .semantic_node(owner)
            .unwrap()
            .active_descendant
            .unwrap();
        self.tree
            .semantic_node(descendant)
            .unwrap()
            .label
            .unwrap()
            .to_string()
    }

    fn selected(&self, id: ControlId) -> Option<&str> {
        self.accepted(id).as_str()
    }

    fn accepted(&self, id: ControlId) -> &UiValue {
        self.runtime.state(id).unwrap().accepted_value()
    }

    fn add_tree_rows(&mut self) -> ControlId {
        let outline = self.node("outline");
        let id = self.runtime.control(outline).unwrap();
        let mut blocked = TreeRow::new("blocked", "Pine Blocked");
        blocked.disabled = true;
        self.runtime
            .set_tree_view_rows(
                &mut self.tree,
                &mut self.store,
                id,
                [
                    TreeRow::new("other", "Other"),
                    TreeRow::new("pine", "Pine"),
                    blocked,
                    TreeRow::new("grove", "Pine Grove"),
                    TreeRow::new("plum", "Plum"),
                ],
            )
            .unwrap();
        self.layout();
        self.runtime
            .refresh_tree_view(&mut self.tree, &mut self.store, id)
            .unwrap();
        self.layout();
        self.focus(outline);
        id
    }
}

#[test]
fn disabled_ancestor_blocks_typeahead_and_enter_for_mounted_options() {
    let source = SOURCE.replace("action clicked()", "extern muted: Bool
action clicked()").replace(
        "text(\"Pine\", item_key: \"pine\", h: 20px) as export part option",
        r#"row(disabled: muted) { text("Pine", item_key: "pine", h: 20px) as export part option }"#,
    );
    let mut scene = Scene::with_source(&source);
    let list = scene.node("list");
    let id = scene.runtime.control(list).unwrap();
    scene.focus(list);
    scene.type_key("p");
    assert_eq!(scene.active_label(list), "Pine");
    let muted = scene.store.path("muted");
    assert!(scene.store.set(muted, true.into()));
    scene
        .runtime
        .flush(&mut scene.tree, &mut scene.store, &mut scene.mount)
        .unwrap();
    let before = scene.accepted(id).clone();
    scene.key(KeyCode::Enter);
    assert_eq!(scene.accepted(id), &before);
    scene.type_key("p");
    assert_eq!(scene.active_label(list), "Pine Grove");
    scene.type_key("p");
    assert_eq!(scene.active_label(list), "Plum");
    scene.type_key("p");
    assert_eq!(scene.active_label(list), "Pine Grove");
}

#[test]
fn virtual_typeahead_cycles_from_the_pending_logical_match() {
    let mut scene = Scene::with_source(
        r#"@fret(1)
export component Controls() {
    listbox &list(key: "list", w: 160px) { row as export part content }
}"#,
    );
    let list = scene.node("list");
    let id = scene.runtime.control(list).unwrap();
    assert!(scene.runtime.set_collection_items(
        &mut scene.tree,
        id,
        vec![
            fret_base::CollectionItem::new("other", "Other"),
            fret_base::CollectionItem::new("pine", "Pine"),
            fret_base::CollectionItem::new("plum", "Plum"),
        ]
    ));
    scene.focus(list);
    for expected in [1, 2] {
        scene.type_key("p");
        assert_eq!(
            scene
                .runtime
                .collection(id)
                .unwrap()
                .pending_focus_index(&scene.tree),
            Some(expected)
        );
    }
}

#[test]
fn listbox_cycles_then_accepts_space_as_text_until_timeout() {
    let mut scene = Scene::new();
    let list = scene.node("list");
    let id = scene.runtime.control(list).unwrap();
    scene.focus(list);
    assert!(scene.key(KeyCode::Space).consumed);
    assert_eq!(scene.selected(id), Some("other"));

    for (text, label) in [
        ("p", "Pine"),
        ("P", "Pine Grove"),
        ("p", "Plum"),
        ("p", "Pine"),
    ] {
        scene.type_key(text);
        assert_eq!(scene.active_label(list), label);
    }
    scene.commit("ine");
    assert!(scene.key(KeyCode::Space).consumed);
    assert_eq!(scene.active_label(list), "Pine Grove");
    assert_eq!(scene.selected(id), Some("other"));
    let _ = scene.tree.tick_caret(0.701);
    assert!(scene.key(KeyCode::Space).consumed);
    assert_eq!(scene.selected(id), Some("grove"));
}

#[test]
fn multiple_select_uses_space_for_search_and_enter_to_choose_the_match() {
    let mut scene = Scene::new();
    let trigger = scene.node("select_trigger");
    let id = scene.runtime.control(scene.node("select")).unwrap();
    scene.focus(trigger);
    assert!(scene.key(KeyCode::Space).consumed);
    assert!(scene.key(KeyCode::Space).consumed);
    scene.commit("Pine");
    assert!(scene.key(KeyCode::Space).consumed);
    assert_eq!(scene.active_label(trigger), "Pine Grove");
    assert_eq!(scene.accepted(id), &UiValue::List(["other".into()].into()));
    assert!(scene.key(KeyCode::Enter).consumed);
    assert_eq!(
        scene.accepted(id),
        &UiValue::List(["other".into(), "grove".into()].into())
    );
}

#[test]
fn menu_space_search_suppresses_click_and_selection_until_timeout() {
    let mut scene = Scene::new();
    scene.focus(scene.node("trigger"));
    assert!(scene.key(KeyCode::Space).consumed);
    assert_eq!(scene.tree.focused(), Some(scene.node("other")));

    for (text, key) in [("p", "pine"), ("P", "grove"), ("p", "plum"), ("p", "pine")] {
        scene.type_key(text);
        assert_eq!(scene.tree.focused(), Some(scene.node(key)));
    }
    let _ = scene.stroke(
        KeyCode::Character("l".into()),
        Modifiers {
            ctrl: true,
            ..Default::default()
        },
    );
    assert_eq!(scene.tree.focused(), Some(scene.node("pine")));
    scene.commit("ine");
    assert!(scene.key(KeyCode::Space).consumed);
    assert_eq!(scene.tree.focused(), Some(scene.node("grove")));
    assert!(
        scene
            .store
            .publish_frame(&mut scene.tree, [])
            .unwrap()
            .actions
            .is_empty()
    );
    let _ = scene.tree.tick_caret(0.701);
    assert!(scene.key(KeyCode::Space).consumed);
    assert_eq!(scene.tree.focused(), Some(scene.node("trigger")));
    let actions = scene
        .store
        .publish_frame(&mut scene.tree, [])
        .unwrap()
        .into_actions()
        .collect::<Vec<_>>();
    let mut names: Vec<_> = actions
        .iter()
        .map(|action| match action {
            UiAction::Trigger { action, .. } => scene.store.action_interner().resolve(*action),
            _ => None,
        })
        .collect();
    names.sort_unstable();
    assert_eq!(names, [Some("clicked"), Some("picked")]);
}

#[test]
fn treeview_reveals_a_logical_match_and_activates_it_after_timeout() {
    let mut scene = Scene::mount(SOURCE, "Outline");
    let id = scene.add_tree_rows();
    let outline = scene.node("outline");
    assert_eq!(scene.active_label(outline), "Other");
    assert!(scene.key(KeyCode::Space).consumed);
    assert_eq!(scene.selected(id), Some("other"));
    for label in ["Pine", "Pine Grove", "Plum", "Pine"] {
        scene.type_key("p");
        scene.layout();
        scene
            .runtime
            .refresh_tree_view(&mut scene.tree, &mut scene.store, id)
            .unwrap();
        assert_eq!(scene.active_label(outline), label);
    }
    scene.commit("ine");
    assert!(scene.key(KeyCode::Space).consumed);
    scene.layout();
    scene
        .runtime
        .refresh_tree_view(&mut scene.tree, &mut scene.store, id)
        .unwrap();
    assert_eq!(scene.active_label(outline), "Pine Grove");
    assert_eq!(scene.selected(id), Some("other"));
    assert_eq!(scene.tree.focused(), Some(outline));
    let _ = scene.tree.tick_caret(0.701);
    assert!(scene.key(KeyCode::Space).consumed);
    assert_eq!(scene.selected(id), Some("grove"));
}

#[test]
fn treeview_typeahead_leaves_preedit_and_commit_with_the_inline_editor() {
    let mut scene = Scene::mount(SOURCE, "Outline");
    let _ = scene.add_tree_rows();
    scene.type_key("p");
    assert!(scene.key(KeyCode::Function(2)).consumed);
    let editor = scene.tree.focused().unwrap();
    assert!(scene.tree.is_text_editing(editor));
    assert!(
        scene
            .dispatch(InputEvent::ImePreedit {
                text: "Pl".into(),
                selection_utf16: None
            })
            .consumed
    );
    assert!(scene.key(KeyCode::Character("u".into())).ime_owned);
    scene.commit("Plum");
    assert_eq!(scene.tree.focused(), Some(editor));
    assert_eq!(scene.tree.text_edit(editor).unwrap().draft(), "Plum");
}
