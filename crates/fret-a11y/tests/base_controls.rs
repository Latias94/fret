use accesskit::{NodeId as AccessId, Role, Toggled, TreeId};
use accesskit_consumer::Tree;
use fret_a11y::{Accessibility, GraftTarget};
use fret_base::{BaseRuntime, ControlEvent, ControlInput, TreeRow, TreeViewSkin};
use fret_core::{
    ChangeSource, InputEvent, KeyCode, KeyStroke, NavDirection, NodeId, SeatId, UiTree,
    layout::{LayoutPass, ViewportMetrics},
    semantics::{SemanticActionRequest, SemanticsActions},
    text::TextLayoutCache,
};
use fret_data::{DataStore, UiValue, parse_blueprint, patch::MountedBlueprint};

const PAPER_MACHINE: &str = r#"
template PaperMachine {
    box flex-direction=column {
        toggle default-value=#false {
            box { text "Relay" id=reed part=trigger checked=#true; }
        }
        tabs default-value=ink {
            box part=strip {
                text "Ink" id=amber part=tab item-key=ink
                text "Wax" id=alder part=tab item-key=wax
            }
            box {
                text "Inkwell" id=inkwell part=panel item-key=ink
                text "Seal" id=seal part=panel item-key=wax
            }
        }
        drag_number default-value=10 min=0 max=100 step=2 {
            box { text_input id=etch part=input aria-label="Gauge"; }
        }
    }
}
"#;

const CABINET: &str = r#"
style ".carved" { opacity 0.9; }
template FieldCabinet {
    box width=480 height=600 flex-direction=column {
        radio_group id=specimens default-value=copper {
            box height=28 flex-direction=row {
                text "Copper" id=shard part=item item-key=copper width=80
                text "Tin" id=foil part=item item-key=tin width=80
            }
        }
        switch default-value=#true {
            box { text "Light" id=lamp class=carved part=trigger height=28; }
        }
        checkbox_group id=crates default-value="{packed}" flex-direction=column {
            box { text "All crates" id=manifest part=trigger height=26; }
            text "Large" part=item item-key=large height=26
            text "Small" part=item item-key=small height=26
        }
        combobox id=mineral {
            box { text_input id=entry part=input aria-label="Find a mineral" width=210 height=30; }
            box id=suggestions part=content width=210 height=56 flex-direction=column {
                text "Quartz" id=quartz part=option item-key=quartz height=28
                text "Flint" id=flint part=option item-key=flint height=28
            }
        }
        menu id=inventory {
            text "Inventory" id=inventory_trigger part=trigger height=28 width=120
            box id=inventory_contents part=content height=56 width=120 flex-direction=column {
                menu_item id=archived part=entry disabled=#true aria-label="Archived" height=28
                menu_item_checkbox id=flagged part=entry default-value=#true aria-label="Flagged" height=28
            }
        }
        dialog id=invoice {
            text "Invoice" id=invoice_trigger part=trigger width=110 height=28
            box part=content id=invoice_body width=150 height=60 aria-label="Invoice approval" {
                text "Close" id=invoice_close part=close width=70 height=26
            }
        }
        alert_dialog id=removal {
            text "Remove" id=removal_trigger part=trigger width=110 height=28
            box id=warning part=content width=150 height=72 aria-label="Discard invoice?" {
                button "Delete" width=58 height=26
                text "Keep" id=keep_invoice part=safe-action width=58 height=26
            }
        }
        box { meter id=humidity default-value=65 min=10 max=90 low=20 high=78 optimum=63 width=150 height=14; }
        slider default-value=40 min=10 max=90 step=5 width=190 height=36 {
            box part=track width=180 height=14
            box { box id=handle part=thumb aria-label="Ceiling" width=18 height=20; }
        }
        tree_view id=archives default-value=ledger row-height=18 width=200 height=70 {
            host_slot id=shelves part=content width=200 height=66 scroll-axis=vertical
        }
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
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let packed = store.path("packed");
        assert!(store.set(packed, UiValue::List(vec![UiValue::from("large")].into())));
        let mut runtime = BaseRuntime::default();
        let mount = runtime
            .mount(
                &mut tree,
                &mut store,
                parse_blueprint(CABINET).unwrap(),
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

    fn access_id(&self, key: &str) -> AccessId {
        AccessId(self.tree.semantics_id(self.node(key)))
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

    fn consumer(&mut self) -> Tree {
        self.layout();
        let mut bridge = Accessibility::default();
        bridge.set_active(true);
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
        Tree::new(update, true)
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
    let consumer = ui.consumer();
    let access = |key| {
        consumer
            .state()
            .node_by_tree_local_id(ui.access_id(key), TreeId::ROOT)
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
    assert_eq!(editor.controls().next().unwrap().role(), Role::ListBox);
    let option = editor.active_descendant().unwrap();
    assert_eq!(option.role(), Role::ListBoxOption);
    assert_eq!(option.locate().0, ui.access_id("quartz"));
    assert_eq!(access("humidity").role(), Role::Meter);
    assert_eq!(access("humidity").numeric_value(), Some(65.0));
    assert_eq!(access("handle").role(), Role::Slider);
    assert_eq!(access("handle").numeric_value(), Some(40.0));
    assert_eq!(access("handle").min_numeric_value(), Some(10.0));
    assert_eq!(access("handle").max_numeric_value(), Some(90.0));
}

#[test]
fn pressed_buttons_update_the_live_consumer_without_republishing_plain_buttons() {
    use accesskit_consumer::{NodeRef, TreeChangeHandler};
    use fret_core::semantics::SemanticsRole;

    struct IgnoreChanges;
    impl TreeChangeHandler for IgnoreChanges {
        fn node_added(&mut self, _: &NodeRef) {}
        fn node_removed(&mut self, _: &NodeRef) {}
        fn node_updated(&mut self, _: &NodeRef, _: &NodeRef) {}
        fn focus_moved(&mut self, _: Option<&NodeRef>, _: Option<&NodeRef>) {}
    }

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut runtime = BaseRuntime::default();
    let mount = runtime
        .mount(
            &mut tree,
            &mut store,
            parse_blueprint(
                r#"
            template Main {
                box flex-direction=column {
                    toggle { button "Toggle" part=trigger id=toggle; }
                    toggle_group { button "Group item" part=item item-key=one id=group; }
                    button "Plain" id=plain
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
        [toggle, group, plain].map(|node| AccessId(tree.semantics_id(node)));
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
    let consumer = ui.consumer();
    let access = |key| {
        consumer
            .state()
            .node_by_tree_local_id(ui.access_id(key), TreeId::ROOT)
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
    let consumer = ui.consumer();
    let dialog = consumer
        .state()
        .node_by_tree_local_id(ui.access_id("invoice_body"), TreeId::ROOT)
        .unwrap();
    assert_eq!(dialog.role(), Role::Dialog);
    assert!(dialog.is_modal());
    ui.activate("invoice_close");

    ui.activate("removal_trigger");
    let consumer = ui.consumer();
    let warning = consumer
        .state()
        .node_by_tree_local_id(ui.access_id("warning"), TreeId::ROOT)
        .unwrap();
    assert_eq!(warning.role(), Role::AlertDialog);
    assert!(warning.is_modal());
    assert_eq!(
        consumer.state().focus().unwrap().locate().0,
        ui.access_id("keep_invoice")
    );
}

#[test]
fn virtual_tree_view_projects_hierarchy_selection_and_active_descendant() {
    let mut ui = Cabinet::new();
    let module = parse_blueprint(
        r#"
        template Dovetail {
            state row_key ""
            state label ""
            box { box part=item class=joinery aria-label="{label}" width=180 height=18 {
                text text="{label}";
            }; }
        }
    "#,
    )
    .unwrap()
    .compile(&[])
    .unwrap();
    let id = ui.runtime.control(ui.node("archives")).unwrap();
    let mut parent = TreeRow::new("shelf", "Shelf");
    parent.expanded = true;
    let mut child = TreeRow::new("ledger", "Ledger");
    child.parent = Some("shelf".into());
    ui.runtime
        .set_tree_view_rows(&mut ui.tree, &mut ui.store, id, [parent, child])
        .unwrap();
    ui.runtime
        .set_tree_view_skin(
            &mut ui.tree,
            &mut ui.store,
            &ui.mount,
            id,
            TreeViewSkin::new(module, "Dovetail", 8),
        )
        .unwrap();
    let view = ui.runtime.tree_view(id).unwrap();
    let parent = AccessId(ui.tree.semantics_id(view.row_node("shelf").unwrap()));
    let child = AccessId(ui.tree.semantics_id(view.row_node("ledger").unwrap()));
    assert!(ui.tree.set_focus_in(ui.mount.root(), ui.node("archives")));
    let consumer = ui.consumer();
    let state = consumer.state();
    let tree = state
        .node_by_tree_local_id(ui.access_id("archives"), TreeId::ROOT)
        .unwrap();
    let parent = state.node_by_tree_local_id(parent, TreeId::ROOT).unwrap();
    let child = state.node_by_tree_local_id(child, TreeId::ROOT).unwrap();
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
    let access_id = |node| AccessId(tree.semantics_id(node));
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
    assert!(
        nodes
            .node_by_tree_local_id(access_id(hidden), TreeId::ROOT)
            .is_none()
    );
    assert_eq!(access(editor).role(), Role::SpinButton);
    assert_eq!(access(editor).numeric_value(), Some(12.0));
    assert_eq!(access(editor).min_numeric_value(), Some(0.0));
    assert_eq!(access(editor).max_numeric_value(), Some(100.0));
    assert_eq!(nodes.focus().unwrap().locate().0, access_id(selected));
}
