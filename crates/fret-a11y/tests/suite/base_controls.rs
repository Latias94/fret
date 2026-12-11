use accesskit::{
    Action, ActionRequest, AutoComplete, Invalid, NodeId as AccessId, Role, Toggled, TreeId,
    TreeUpdate,
};
use accesskit_consumer::{NodeRef, Tree, TreeChangeHandler};
use fret_a11y::{Accessibility, ActionResult, GraftTarget};
use fret_base::{BaseRuntime, ControlEvent, ControlInput, TreeRow};
use fret_core::{
    ChangeSource, InputEvent, KeyCode, KeyStroke, NavDirection, NodeId, SeatId, UiTree,
    layout::{LayoutPass, ViewportMetrics},
    semantics::{SemanticActionRequest, SemanticsActions},
    text::TextLayoutCache,
};
use fret_data::{DataStore, UiValue, parse_blueprint, patch::MountedBlueprint};

struct IgnoreChanges;
impl TreeChangeHandler for IgnoreChanges {
    fn node_added(&mut self, _: &NodeRef) {}
    fn node_removed(&mut self, _: &NodeRef) {}
    fn node_updated(&mut self, _: &NodeRef, _: &NodeRef) {}
    fn focus_moved(&mut self, _: Option<&NodeRef>, _: Option<&NodeRef>) {}
}

const PAPER_MACHINE: &str = r#"
@fret(1)
export component PaperMachine() {
    col {
        toggle(default_value: false) {
            row {
                text &reed("Relay", key: "reed", checked: true) as export part trigger
            }
        }
        tabs(default_value: "ink") {
            row as export part strip {
                text &amber("Ink", item_key: "ink") as export part tab
                text &alder("Wax", key: "alder", item_key: "wax") as export part tab
            }
            row {
                text &inkwell("Inkwell", key: "inkwell", item_key: "ink") as export part panel
                text &seal("Seal", key: "seal", item_key: "wax") as export part panel
            }
        }
        drag_number(default_value: 10, min: 0, max: 100, step: 2) {
            row {
                text_input &etch(key: "etch", a11y_label: "Gauge") as export part input
            }
        }
    }
}
"#;

const CABINET: &str = r#"
@fret(1)
extern packed: List<String>
skin Carved {
    opacity: 0.9
}
component Humidity() wraps headless::Meter {
    frame(key: "humidity", default_value: 65, min: 10, max: 90,
          low: 20, high: 78, optimum: 63, w: 150px, h: 14px)
}
export component FieldCabinet() {
    col(w: 480px, h: 600px) {
        radio_group &specimens(key: "specimens", default_value: "copper") {
            row(h: 28px) {
                text &shard("Copper", key: "shard", item_key: "copper", w: 80px) as export part item
                text &foil("Tin", key: "foil", item_key: "tin", w: 80px) as export part item
            }
        }
        switch(default_value: true) {
            row {
                text &lamp("Light", key: "lamp", skin: Carved, h: 28px) as export part trigger
            }
        }
        checkbox_group &crates(key: "crates", default_value: packed) {
            col {
                text &manifest("All crates", key: "manifest", h: 26px) as export part trigger
                text("Large", item_key: "large", h: 26px) as export part item
                text("Small", item_key: "small", h: 26px) as export part item
            }
        }
        combobox &mineral(key: "mineral") {
            row {
                text_input &entry(key: "entry", a11y_label: "Find a mineral", w: 210px, h: 30px) as export part input
            }
            col &suggestions(w: 210px, h: 56px) as export part content {
                text &quartz("Quartz", key: "quartz", item_key: "quartz", h: 28px) as export part option
                text &flint("Flint", item_key: "flint", h: 28px) as export part option
            }
        }
        menu &inventory {
            text &inventory_trigger("Inventory", key: "inventory_trigger", h: 28px, w: 120px) as export part trigger
            col &inventory_contents(key: "inventory_contents", h: 56px, w: 120px) as export part content {
                menu_item &archived(key: "archived", disabled: true, a11y_label: "Archived", h: 28px) as export part entry
                menu_item_checkbox &flagged(
                    key: "flagged",
                    default_value: true,
                    a11y_label: "Flagged",
                    h: 28px,
                ) as export part entry
            }
        }
        dialog &invoice {
            text &invoice_trigger("Invoice", key: "invoice_trigger", w: 110px, h: 28px) as export part trigger
            row &invoice_body(key: "invoice_body", w: 150px, h: 60px, a11y_label: "Invoice approval") as export part content {
                text &invoice_close("Close", key: "invoice_close", w: 70px, h: 26px) as export part close
            }
        }
        alert_dialog &removal {
            text &removal_trigger("Remove", key: "removal_trigger", w: 110px, h: 28px) as export part trigger
            row &warning(key: "warning", w: 150px, h: 72px, a11y_label: "Discard invoice?") as export part content {
                button(value: "Delete", w: 58px, h: 26px)
                text &keep_invoice("Keep", key: "keep_invoice", w: 58px, h: 26px) as export part safe_action
            }
        }
        row {
            Humidity
        }
        slider(default_value: 40, min: 10, max: 90, step: 5, w: 190px, h: 36px) {
            row(w: 180px, h: 14px) as export part track
            row {
                row &handle(key: "handle", a11y_label: "Ceiling", w: 18px, h: 20px) as export part thumb
            }
        }
        tree_view &archives(
            key: "archives",
            default_value: "ledger",
            row_template: "Dovetail",
            row_capacity: 8,
            row_height: 18,
            w: 200px,
            h: 70px,
        ) {
            scroll_view(w: 200px, h: 66px, axis: .y) {
                host_slot &shelves(key: "shelves") as export part content
            }
        }
    }
}
export component Dovetail() {
    state row_key: String = ""
    state label: String = ""
    row(a11y_label: label, w: 180px, h: 18px) as export part item {
        text(label)
    }
}
"#;

struct Cabinet {
    tree: UiTree,
    text: TextLayoutCache,
    store: DataStore,
    mount: MountedBlueprint,
    runtime: BaseRuntime,
}

impl Cabinet {
    fn new() -> Self {
        Self::with_source(CABINET)
    }

    fn with_source(source: &str) -> Self {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let packed = store.path("packed");
        assert!(store.set(packed, UiValue::List(vec![UiValue::from("large")].into())));
        let selection = store.path("selection");
        assert!(store.set(selection, UiValue::from("flint")));
        let mut runtime = BaseRuntime::default();
        let mount = runtime
            .mount(
                &mut tree,
                &mut store,
                parse_blueprint(source).unwrap(),
                "FieldCabinet",
                Default::default(),
            )
            .unwrap();
        let mut cabinet = Self {
            tree,
            text: TextLayoutCache::new(),
            store,
            mount,
            runtime,
        };
        cabinet.layout();
        cabinet
    }

    fn layout(&mut self) {
        self.tree.layout(
            LayoutPass::new(ViewportMetrics::new([480.0, 600.0])).with_text(&mut self.text, 1.0),
        );
        self.runtime.sync_layout(&mut self.tree);
    }

    fn node(&self, key: &str) -> NodeId {
        self.mount
            .live_nodes()
            .find(|&node| self.tree.key(node) == Some(key))
            .unwrap()
    }

    fn access_id(&self, bridge: &Accessibility, key: &str) -> AccessId {
        bridge.published_id(self.node(key)).unwrap()
    }

    fn activate(&mut self, key: &str) {
        let target = self.node(key);
        assert!(
            self.runtime
                .handle(
                    &mut self.tree,
                    &mut self.store,
                    self.mount.root(),
                    ControlInput {
                        target,
                        seat: SeatId::PRIMARY,
                        source: ChangeSource::Keyboard,
                        event: ControlEvent::Activate,
                    }
                )
                .is_some()
        );
    }

    fn key(&mut self, key: KeyCode) {
        assert!(
            self.runtime
                .dispatch(
                    &mut self.tree,
                    &mut self.store,
                    self.mount.root(),
                    InputEvent::KeyDown {
                        stroke: KeyStroke::logical(key, Default::default()),
                        repeat: false
                    },
                    Default::default()
                )
                .consumed
        );
    }

    fn consumer(&mut self) -> (Tree, Accessibility) {
        let mut bridge = Accessibility::default();
        bridge.set_active(true);
        (Tree::new(self.publish(&mut bridge), true), bridge)
    }

    fn publish(&mut self, bridge: &mut Accessibility) -> TreeUpdate {
        self.layout();
        let [update]: [_; 1] = bridge
            .update(
                &self.tree,
                self.mount.root(),
                &mut self.text,
                GraftTarget {
                    tree_id: TreeId::ROOT,
                    scale: 1.0,
                },
            )
            .try_into()
            .unwrap();
        update
    }
}

#[test]
fn replacement_skin_preserves_choices_ranges_and_combobox_active_descendant() {
    let mut ui = Cabinet::new();
    assert!(ui.tree.set_focus_in(ui.mount.root(), ui.node("shard")));
    ui.key(KeyCode::Arrow(NavDirection::Right));
    assert_eq!(ui.tree.focused(), Some(ui.node("foil")));
    assert!(ui.tree.set_focus_in(ui.mount.root(), ui.node("entry")));
    ui.key(KeyCode::Arrow(NavDirection::Down));
    assert_eq!(ui.tree.focused(), Some(ui.node("entry")));
    let (consumer, bridge) = ui.consumer();
    let access = |key| {
        consumer
            .state()
            .node_by_tree_local_id(ui.access_id(&bridge, key), TreeId::ROOT)
            .unwrap()
    };

    assert_eq!(access("specimens").role(), Role::RadioGroup);
    assert_eq!(access("foil").role(), Role::RadioButton);
    assert_eq!(access("foil").toggled(), Some(Toggled::True));
    assert_eq!(access("shard").toggled(), Some(Toggled::False));
    assert_eq!(access("lamp").role(), Role::Switch);
    assert_eq!(access("lamp").toggled(), Some(Toggled::True));
    assert_eq!(access("crates").role(), Role::Group);
    assert_eq!(access("manifest").role(), Role::CheckBox);
    assert_eq!(access("manifest").toggled(), Some(Toggled::Mixed));

    let editor = access("entry");
    assert_eq!(editor.role(), Role::EditableComboBox);
    assert_eq!(editor.data().auto_complete(), Some(AutoComplete::List));
    assert_eq!(editor.controls().next().unwrap().role(), Role::ListBox);
    let option = editor.active_descendant().unwrap();
    assert_eq!(option.role(), Role::ListBoxOption);
    assert_eq!(option.locate().0, ui.access_id(&bridge, "quartz"));
    assert_eq!(access("humidity").role(), Role::Meter);
    assert_eq!(access("humidity").numeric_value(), Some(65.0));
    assert_eq!(access("handle").role(), Role::Slider);
    assert_eq!(access("handle").numeric_value(), Some(40.0));
    assert_eq!(access("handle").min_numeric_value(), Some(10.0));
    assert_eq!(access("handle").max_numeric_value(), Some(90.0));
}

#[test]
fn select_publishes_the_selected_label_and_field_validation_on_the_trigger() {
    let mut ui = Cabinet::with_source(
        r##"
        @fret(1)
        extern selection: String
        export component FieldCabinet() {
            field &field(key: "field", required: true, described_by: &hint) {
                col {
                    text &hint("Choose a mineral", key: "hint")
                    row as export part input {
                        select &picker(value: selection) {
                            row &trigger(key: "trigger", a11y_label: "Mineral", w: 160px, h: 30px) as export part trigger
                            col as export part content {
                                text("Blue flint", item_key: "flint") as export part option
                                text("Rose quartz", item_key: "quartz") as export part option
                            }
                        }
                    }
                    text &error("", key: "error", h: 24px) as export part error
                }
            }
        }
        "##,
    );
    let field = ui.runtime.control(ui.node("field")).unwrap();
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    let mut consumer = Tree::new(ui.publish(&mut bridge), true);
    let [trigger, hint] = ["trigger", "hint"].map(|key| ui.access_id(&bridge, key));
    let assert_trigger = |consumer: &Tree, value: &str, invalid: bool| {
        let node = consumer
            .state()
            .node_by_tree_local_id(trigger, TreeId::ROOT)
            .unwrap();
        let data = node.data();
        assert_eq!(node.role(), Role::ComboBox);
        assert_eq!(data.label(), Some("Mineral"));
        assert_eq!(data.value(), Some(value));
        assert_eq!(data.auto_complete(), None);
        assert!(data.is_required());
        assert_eq!(data.invalid(), invalid.then_some(Invalid::True));
        if invalid {
            let error = data.error_message().unwrap();
            assert_eq!(data.described_by(), [hint, error]);
        } else {
            assert!(data.error_message().is_none());
            assert_eq!(data.described_by(), [hint]);
        }
    };
    assert_trigger(&consumer, "Blue flint", false);

    let request = ui
        .runtime
        .begin_field_validation(&mut ui.tree, field)
        .unwrap();
    assert!(ui.runtime.resolve_field_validation(
        &mut ui.tree,
        request,
        Err(fret_base::WriteRejection {
            code: "unavailable".into(),
            message: "Choose another mineral.".into(),
        }),
    ));
    consumer.update_and_process_changes(ui.publish(&mut bridge), &mut IgnoreChanges);
    assert_eq!(
        consumer
            .state()
            .node_by_tree_local_id(trigger, TreeId::ROOT)
            .unwrap()
            .data()
            .error_message(),
        Some(ui.access_id(&bridge, "error"))
    );
    assert_trigger(&consumer, "Blue flint", true);

    let selection = ui.store.path("selection");
    assert!(ui.store.set(selection, UiValue::from("quartz")));
    ui.runtime
        .flush(&mut ui.tree, &mut ui.store, &mut ui.mount)
        .unwrap();
    consumer.update_and_process_changes(ui.publish(&mut bridge), &mut IgnoreChanges);
    assert_trigger(&consumer, "Rose quartz", false);
}

#[test]
fn pressed_buttons_update_the_live_consumer_without_republishing_plain_buttons() {
    use fret_core::semantics::SemanticsRole;

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut runtime = BaseRuntime::default();
    let mount = runtime
        .mount(
            &mut tree,
            &mut store,
            parse_blueprint(
                r#"
        @fret(1)
        export component Main() {
            col {
                toggle {
                    button &toggle(key: "toggle", value: "Toggle") as export part trigger
                }
                toggle_group {
                    button &group(key: "group", value: "Group item", item_key: "one") as export part item
                }
                button &plain(key: "plain", value: "Plain")
            }
        }
        "#,
            )
            .unwrap(),
            "Main",
            Default::default(),
        )
        .unwrap();
    let root = mount.root();
    let [toggle, group, plain] =
        ["toggle", "group", "plain"].map(|key| tree.find_by_key(root, key).unwrap());
    let mut text = TextLayoutCache::new();
    tree.layout(LayoutPass::new(ViewportMetrics::new([280.0, 220.0])).with_text(&mut text, 1.0));
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    let graft = GraftTarget {
        tree_id: TreeId::ROOT,
        scale: 1.0,
    };
    let [initial]: [_; 1] = bridge
        .update(&tree, root, &mut text, graft)
        .try_into()
        .unwrap();
    let mut consumer = Tree::new(initial, true);
    let [toggle_id, group_id, plain_id] =
        [toggle, group, plain].map(|node| bridge.published_id(node).unwrap());
    let assert_pressed = |consumer: &Tree, pressed| {
        for (id, expected) in [
            (toggle_id, Some(pressed)),
            (group_id, Some(pressed)),
            (plain_id, None),
        ] {
            let node = consumer
                .state()
                .node_by_tree_local_id(id, TreeId::ROOT)
                .unwrap();
            assert_eq!(node.role(), Role::Button);
            assert_eq!(node.toggled(), expected);
        }
    };
    assert_pressed(&consumer, Toggled::False);
    for (pressed, toggled) in [(true, Toggled::True), (false, Toggled::False)] {
        for target in [toggle, group] {
            let request =
                SemanticActionRequest::new(&tree, target, SemanticsActions::ACTIVATE, None);
            assert!(
                runtime
                    .dispatch_semantic_detailed(
                        &mut tree,
                        &mut store,
                        root,
                        SeatId::PRIMARY,
                        request
                    )
                    .handled
            );
            let semantics = tree.semantic_node(target).unwrap();
            assert_eq!(
                (semantics.role, semantics.pressed),
                (SemanticsRole::Button, Some(pressed))
            );
        }
        let [delta]: [_; 1] = bridge
            .update(&tree, root, &mut text, graft)
            .try_into()
            .unwrap();
        assert!(delta.tree.is_none());
        assert!(!delta.nodes.iter().any(|(id, _)| *id == plain_id));
        consumer.update_and_process_changes(delta, &mut IgnoreChanges);
        assert_pressed(&consumer, toggled);
    }
}

#[test]
fn replacement_skin_projects_modal_layers_safe_focus_and_disabled_menu_entries() {
    let mut ui = Cabinet::new();
    ui.activate("inventory_trigger");
    let (consumer, bridge) = ui.consumer();
    let access = |key| {
        consumer
            .state()
            .node_by_tree_local_id(ui.access_id(&bridge, key), TreeId::ROOT)
            .unwrap()
    };
    assert_eq!(access("inventory_contents").role(), Role::Menu);
    assert_eq!(access("flagged").role(), Role::MenuItemCheckBox);
    assert_eq!(access("flagged").toggled(), Some(Toggled::True));
    let disabled = access("archived");
    assert_eq!(disabled.role(), Role::MenuItem);
    assert!(disabled.is_disabled());
    assert!(disabled.data().supports_action(accesskit::Action::Focus));

    ui.key(KeyCode::Escape);
    ui.activate("invoice_trigger");
    let (consumer, bridge) = ui.consumer();
    let dialog = consumer
        .state()
        .node_by_tree_local_id(ui.access_id(&bridge, "invoice_body"), TreeId::ROOT)
        .unwrap();
    assert_eq!(dialog.role(), Role::Dialog);
    assert!(dialog.is_modal());
    ui.activate("invoice_close");

    ui.activate("removal_trigger");
    let (consumer, bridge) = ui.consumer();
    let warning = consumer
        .state()
        .node_by_tree_local_id(ui.access_id(&bridge, "warning"), TreeId::ROOT)
        .unwrap();
    assert_eq!(warning.role(), Role::AlertDialog);
    assert!(warning.is_modal());
    assert_eq!(
        consumer.state().focus().unwrap().locate().0,
        ui.access_id(&bridge, "keep_invoice")
    );
}

#[test]
fn roving_focus_publishes_a_disabled_menu_item_without_activation() {
    let mut ui = Cabinet::new();
    ui.activate("inventory_trigger");
    let flagged = ui.node("flagged");
    assert!(ui.tree.set_focus_in(ui.mount.root(), flagged));
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    let initial = ui.publish(&mut bridge);
    assert_eq!(initial.focus, ui.access_id(&bridge, "flagged"));
    let mut consumer = Tree::new(initial, true);

    ui.key(KeyCode::Arrow(NavDirection::Up));
    assert_eq!(ui.tree.focused(), Some(ui.node("archived")));
    let delta = ui.publish(&mut bridge);
    let archived = ui.access_id(&bridge, "archived");
    assert_eq!(delta.focus, archived);
    consumer.update_and_process_changes(delta, &mut IgnoreChanges);
    let item = consumer.state().focus().unwrap();
    assert_eq!(item.locate().0, archived);
    assert!(item.is_disabled());
    assert!(!item.data().supports_action(Action::Click));
    assert_eq!(
        bridge.action(
            &mut ui.tree,
            ActionRequest {
                action: Action::Click,
                target_tree: TreeId::ROOT,
                target_node: archived,
                data: None,
            },
        ),
        ActionResult::Ignored
    );
}

#[test]
fn virtual_tree_view_projects_hierarchy_selection_and_active_descendant() {
    let mut ui = Cabinet::new();
    let id = ui.runtime.control(ui.node("archives")).unwrap();
    let mut parent = TreeRow::new("shelf", "Shelf");
    parent.expanded = true;
    let mut child = TreeRow::new("ledger", "Ledger");
    child.parent = Some("shelf".into());
    ui.runtime
        .set_tree_view_rows(&mut ui.tree, &mut ui.store, id, [parent, child])
        .unwrap();
    ui.layout();
    ui.runtime
        .refresh_tree_view(&mut ui.tree, &mut ui.store, id)
        .unwrap();
    let view = ui.runtime.tree_view(id).unwrap();
    let parent = view.row_node("shelf").unwrap();
    let child = view.row_node("ledger").unwrap();
    assert!(ui.tree.set_focus_in(ui.mount.root(), ui.node("archives")));
    let (consumer, bridge) = ui.consumer();
    let state = consumer.state();
    let tree = state
        .node_by_tree_local_id(ui.access_id(&bridge, "archives"), TreeId::ROOT)
        .unwrap();
    let parent = state
        .node_by_tree_local_id(bridge.published_id(parent).unwrap(), TreeId::ROOT)
        .unwrap();
    let child = state
        .node_by_tree_local_id(bridge.published_id(child).unwrap(), TreeId::ROOT)
        .unwrap();
    assert_eq!(tree.role(), Role::Tree);
    assert_eq!(tree.active_descendant().unwrap().locate(), child.locate());
    assert_eq!(parent.role(), Role::TreeItem);
    assert_eq!(parent.level(), Some(0));
    assert_eq!(child.role(), Role::TreeItem);
    assert_eq!(child.level(), Some(1));
    assert_eq!(child.is_selected(), Some(true));
}

#[test]
fn independent_skin_projects_control_roles_values_and_focus() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut runtime = BaseRuntime::default();
    let mut text = TextLayoutCache::new();
    let mount = runtime
        .mount(
            &mut tree,
            &mut store,
            parse_blueprint(PAPER_MACHINE).unwrap(),
            "PaperMachine",
            Default::default(),
        )
        .unwrap();
    let root = mount.root();
    let node = |key| {
        mount
            .live_nodes()
            .find(|&node| tree.key(node) == Some(key))
            .unwrap()
    };
    let [toggle, selected, panel, hidden, editor] =
        ["reed", "alder", "seal", "inkwell", "etch"].map(node);
    let viewport = ViewportMetrics::new([280.0, 220.0]);
    tree.layout(LayoutPass::new(viewport).with_text(&mut text, 1.0));
    for target in [toggle, selected] {
        assert!(
            runtime
                .handle(
                    &mut tree,
                    &mut store,
                    root,
                    ControlInput {
                        target,
                        seat: SeatId::PRIMARY,
                        source: ChangeSource::Keyboard,
                        event: ControlEvent::Activate,
                    }
                )
                .is_some()
        );
    }
    let request = SemanticActionRequest::new(&tree, editor, SemanticsActions::INCREMENT, None);
    assert!(
        runtime
            .dispatch_semantic(&mut tree, &mut store, root, SeatId::PRIMARY, request)
            .is_some()
    );
    assert!(tree.set_focus_for_seat(root, SeatId::PRIMARY, selected));
    tree.layout(LayoutPass::new(viewport).with_text(&mut text, 1.0));

    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    let [update]: [_; 1] = bridge
        .update(
            &tree,
            root,
            &mut text,
            GraftTarget {
                tree_id: TreeId::ROOT,
                scale: 1.0,
            },
        )
        .try_into()
        .unwrap();
    let consumer = Tree::new(update, true);
    let nodes = consumer.state();
    let access_id = |node| bridge.published_id(node).unwrap();
    let access = |node| {
        nodes
            .node_by_tree_local_id(access_id(node), TreeId::ROOT)
            .unwrap()
    };
    assert_eq!(access(toggle).role(), Role::Button);
    assert_eq!(access(toggle).toggled(), Some(Toggled::True));
    assert_eq!(access(selected).role(), Role::Tab);
    assert_eq!(access(selected).is_selected(), Some(true));
    assert_eq!(
        access(selected)
            .controls()
            .map(|node| node.locate().0)
            .collect::<Vec<_>>(),
        [access_id(panel)]
    );
    assert_eq!(access(panel).role(), Role::TabPanel);
    assert_eq!(
        access(panel).labelled_by().next().unwrap().locate().0,
        access_id(selected)
    );
    assert!(bridge.published_id(hidden).is_none());
    assert_eq!(access(editor).role(), Role::SpinButton);
    assert_eq!(access(editor).numeric_value(), Some(12.0));
    assert_eq!(access(editor).min_numeric_value(), Some(0.0));
    assert_eq!(access(editor).max_numeric_value(), Some(100.0));
    assert_eq!(nodes.focus().unwrap().locate().0, access_id(selected));
}
