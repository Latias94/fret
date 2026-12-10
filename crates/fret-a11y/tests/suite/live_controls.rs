use std::time::Duration;

use accesskit_consumer::{NodeRef, Tree, TreeChangeHandler};
use fret_a11y::{
    Accessibility, ActionResult, GraftTarget,
    accesskit::{
        Action, ActionData, ActionRequest, NodeId as AccessId, Role, Toggled, TreeId, TreeUpdate,
    },
};
use fret_base::{BaseRuntime, RowKey, Toast, TreeRow};
use fret_core::{
    ChangeSource, InputEvent, KeyCode, KeyStroke, NodeId, PointerButton, PointerId, UiTree,
    input::PointerPhase,
    layout::{LayoutPass, ViewportMetrics},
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

struct Ui {
    tree: UiTree,
    store: DataStore,
    base: BaseRuntime,
    mount: MountedBlueprint,
    text: TextLayoutCache,
    bridge: Accessibility,
}

impl Ui {
    fn new(source: &str) -> Self {
        Self::with_values(source, &[])
    }

    fn with_values(source: &str, values: &[(&str, UiValue)]) -> Self {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        for (path, value) in values {
            let path = store.path(path);
            assert!(store.set(path, value.clone()));
        }
        let mut base = BaseRuntime::default();
        let mount = base
            .mount(
                &mut tree,
                &mut store,
                parse_blueprint(source).unwrap(),
                "Main",
                Default::default(),
            )
            .unwrap();
        let mut text = TextLayoutCache::new();
        text.register_font_bytes(ttf_noto_sans::REGULAR);
        let mut bridge = Accessibility::default();
        bridge.set_active(true);
        Self {
            tree,
            store,
            base,
            mount,
            text,
            bridge,
        }
    }

    fn node(&self, key: &str) -> NodeId {
        self.tree.find_by_key(self.mount.root(), key).unwrap()
    }

    fn id(&self, key: &str) -> AccessId {
        self.bridge.published_id(self.node(key)).unwrap()
    }

    fn focus(&mut self, key: &str) {
        assert!(self.tree.set_focus_in(self.mount.root(), self.node(key)));
    }

    fn layout(&mut self) {
        for _ in 0..2 {
            self.tree.layout(
                LayoutPass::new(ViewportMetrics::new([360.0, 240.0]))
                    .with_text(&mut self.text, 1.0),
            );
            self.base
                .sync_layout_with_text(&mut self.tree, &mut self.text);
        }
    }

    fn set(&mut self, path: &str, value: impl Into<UiValue>) {
        let path = self.store.path(path);
        assert!(self.store.set(path, value.into()));
        self.base
            .flush(&mut self.tree, &mut self.store, &mut self.mount)
            .unwrap();
    }

    fn event(&mut self, event: InputEvent) {
        self.base.dispatch(
            &mut self.tree,
            &mut self.store,
            self.mount.root(),
            event,
            Default::default(),
        );
    }

    fn key(&mut self, key: KeyCode) {
        let stroke = KeyStroke::logical(key, Default::default());
        self.event(InputEvent::KeyDown {
            stroke: stroke.clone(),
            repeat: false,
        });
        self.event(InputEvent::KeyUp { stroke });
    }

    fn pointer(&mut self, phase: PointerPhase, point: [f32; 2]) {
        self.event(phase.at(PointerId::Mouse, point));
    }

    fn click(&mut self, key: &str) {
        let point = self.center(self.node(key));
        self.pointer(PointerPhase::Down(PointerButton::Primary), point);
        self.pointer(PointerPhase::Up(PointerButton::Primary), point);
    }

    fn center(&self, node: NodeId) -> [f32; 2] {
        let bounds = self.tree.visual_bounds(node).unwrap();
        [
            bounds.x + bounds.width / 2.0,
            bounds.y + bounds.height / 2.0,
        ]
    }

    fn update(&mut self) -> Vec<TreeUpdate> {
        self.layout();
        self.bridge.update(
            &self.tree,
            self.mount.root(),
            &mut self.text,
            GraftTarget {
                tree_id: TreeId::ROOT,
                scale: 1.0,
            },
        )
    }

    fn consumer(&mut self) -> Tree {
        let [initial]: [_; 1] = self.update().try_into().unwrap();
        Tree::new(initial, true)
    }

    fn refresh(&mut self, consumer: &mut Tree) {
        for update in self.update() {
            assert!(update.tree.is_none());
            consumer.update_and_process_changes(update, &mut IgnoreChanges);
        }
    }
}

fn lookup(consumer: &Tree, id: AccessId) -> Option<NodeRef<'_>> {
    consumer.state().node_by_tree_local_id(id, TreeId::ROOT)
}

fn focus(consumer: &Tree) -> AccessId {
    consumer.state().focus_in_tree().locate().0
}

#[test]
fn multi_combobox_updates_selected_options_while_the_query_keeps_focus() {
    for skin in [
        r#"box @part(chip) { item-key: "alpha";
               box @part(chip-remove) { key: "remove"; width: 22px; height: 25px; aria-label: "Remove Alpha" }
           }
           text_input @part(input) { key: "entry"; width: 120px; height: 25px }
           col @part(content) { key: "results";
               text("Alpha") @part(option) { key: "alpha"; item-key: "alpha"; height: 22px }
               text("Beta") @part(option) { key: "beta"; item-key: "beta"; height: 22px }
           }"#,
        r#"row {
               text("×") @part(chip-remove) { item-key: "alpha"; key: "remove"; width: 22px; height: 25px; aria-label: "Remove Alpha" }
               box { text_input @part(input) { key: "entry"; width: 120px; height: 25px } }
           }
           box @part(content) { key: "results"; flex-direction: "column";
               box @part(option) { key: "alpha"; item-key: "alpha"; height: 22px; text("Alpha") }
               box @part(option) { key: "beta"; item-key: "beta"; height: 22px; text("Beta") }
           }"#,
    ] {
        let mut ui = Ui::new(&format!(
            r#"@fret(1)
template Main {{
    combobox {{ multiple: true; default-value: ["alpha"]; {skin} }}
}}
"#
        ));
        ui.layout();
        ui.focus("entry");
        let mut consumer = ui.consumer();
        let remove = ui.id("remove");
        assert!(ui.bridge.published_id(ui.node("results")).is_none());
        let chip = lookup(&consumer, remove).unwrap();
        assert_eq!(chip.role(), Role::Button);
        assert!(chip.data().supports_action(Action::Click));

        ui.event(InputEvent::TextCommit("Be".into()));
        ui.refresh(&mut consumer);
        let [results, beta] = ["results", "beta"].map(|key| ui.id(key));
        let list = lookup(&consumer, results).unwrap();
        assert_eq!(list.role(), Role::ListBox);
        assert!(list.is_multiselectable());
        assert_eq!(lookup(&consumer, beta).unwrap().is_selected(), Some(false));

        for selected in [true, false] {
            ui.key(KeyCode::Enter);
            ui.refresh(&mut consumer);
            let entry = ui.id("entry");
            let input = lookup(&consumer, entry).unwrap();
            assert_eq!(input.role(), Role::EditableComboBox);
            assert_eq!(input.value().as_deref(), Some("Be"));
            assert_eq!(input.active_descendant().unwrap().locate().0, beta);
            assert_eq!(focus(&consumer), entry);
            assert_eq!(consumer.state().focus().unwrap().locate().0, beta);
            assert_eq!(
                lookup(&consumer, beta).unwrap().is_selected(),
                Some(selected)
            );
        }

        ui.key(KeyCode::Escape);
        let mut attempt = ui.tree.drain_dismiss_attempts().next();
        if attempt.is_none() {
            ui.key(KeyCode::Escape);
            attempt = ui.tree.drain_dismiss_attempts().next();
        }
        assert!(
            ui.base
                .dismiss_attempt(&mut ui.tree, &mut ui.store, attempt.unwrap())
        );
        ui.refresh(&mut consumer);
        assert!(lookup(&consumer, results).is_none());
        assert!(lookup(&consumer, beta).is_none());
        assert_eq!(focus(&consumer), ui.id("entry"));

        ui.click("remove");
        ui.refresh(&mut consumer);
        assert!(
            lookup(&consumer, remove)
                .is_none_or(|chip| !chip.data().supports_action(Action::Click))
        );
        assert_eq!(focus(&consumer), ui.id("entry"));
    }
}

#[test]
fn pin_slots_are_decorative_and_masked_editor_updates_keep_one_focus_target() {
    for skin in [
        r#"text &caption("Security code") { key: "caption" }
           text_input @part(input) { key: "entry"; labelled-by: &caption; width: 140px; height: 30px }
           text("") @part(slot) { key: "first" }
           text("") @part(slot) { key: "second" }
           text("") @part(slot) { key: "third" }"#,
        r#"row {
               box @part(slot) { key: "first"; text("") { key: "digit" } }
               text("") @part(slot) { key: "second" }
               text("") @part(slot) { key: "third" }
           }
           box { text &caption("Security code") { key: "caption" } }
           box { text_input @part(input) { key: "entry"; labelled-by: &caption; width: 140px; height: 30px } }"#,
    ] {
        for mask in [false, true] {
            let mut ui = Ui::new(&format!(
                r#"@fret(1)
template Main {{
    pin_input {{ length: 3; pattern: "numeric"; mask: {mask};
        {skin}
    }}
}}
"#
            ));
            ui.layout();
            ui.focus("entry");
            let slots: Vec<_> = ["first", "digit", "second", "third"]
                .into_iter()
                .filter_map(|key| ui.tree.find_by_key(ui.mount.root(), key))
                .collect();
            assert!(slots.len() >= 3);
            let mut consumer = ui.consumer();

            for (chunk, plaintext) in [("a2b8", "28"), ("1", "281")] {
                ui.event(InputEvent::TextCommit(chunk.into()));
                ui.refresh(&mut consumer);
                let entry = ui.id("entry");
                let editor = lookup(&consumer, entry).unwrap();
                assert_eq!(focus(&consumer), entry);
                assert_eq!(editor.label().as_deref(), Some("Security code"));
                assert!(slots.iter().all(|&id| ui.bridge.published_id(id).is_none()));
                if mask {
                    assert!(editor.is_password_input());
                    assert!(
                        editor
                            .value()
                            .is_none_or(|value| !value.contains(plaintext))
                    );
                } else {
                    assert_eq!(editor.role(), Role::TextInput);
                    assert_eq!(editor.value().as_deref(), Some(plaintext));
                }
            }
        }
    }
}

#[test]
fn native_pin_replacement_filters_before_the_editor_length_limit() {
    let mut ui = Ui::new(
        r#"@fret(1)
template Main {
    pin_input { key: "pin"; length: 4; pattern: "numeric"; default-value: "1234";
        text_input @part(input) { key: "entry"; max-length: 4; width: 140px; height: 30px }
    }
}
"#,
    );
    ui.layout();
    ui.focus("entry");
    let editor = ui.node("entry");
    let pin = ui.base.control(ui.node("pin")).unwrap();
    assert!(ui.tree.set_text_selection_utf16(editor, [1, 3]));
    let mut consumer = ui.consumer();
    let replace = |ui: &mut Ui, value: &str| {
        let request = ActionRequest {
            action: Action::ReplaceSelectedText,
            target_node: ui.id("entry"),
            target_tree: TreeId::ROOT,
            data: Some(ActionData::Value(value.into())),
        };
        let result = ui.bridge.action(&mut ui.tree, request);
        if let ActionResult::TextEdited(target) = result {
            assert_eq!(target, editor);
            ui.base.notify_text_edited(
                &mut ui.tree,
                &mut ui.store,
                ui.mount.root(),
                target,
                ChangeSource::Programmatic,
            );
        }
        result
    };

    assert_eq!(replace(&mut ui, "x9y8"), ActionResult::TextEdited(editor));
    assert_eq!(ui.tree.text_edit(editor).unwrap().draft(), "1984");
    assert_eq!(
        ui.base.state(pin).unwrap().accepted_value().as_str(),
        Some("1984")
    );
    ui.refresh(&mut consumer);
    assert_eq!(
        lookup(&consumer, ui.id("entry"))
            .unwrap()
            .value()
            .as_deref(),
        Some("1984")
    );

    assert!(ui.tree.set_text_selection_utf16(editor, [3, 1]));
    ui.refresh(&mut consumer);
    let before = ui.tree.text_edit(editor).unwrap().visual_selection();
    let revision = ui.tree.text_edit(editor).unwrap().doc_revision();
    assert_eq!(replace(&mut ui, "invalid"), ActionResult::Handled);
    assert_eq!(ui.tree.text_edit(editor).unwrap().draft(), "1984");
    assert_eq!(
        ui.tree.text_edit(editor).unwrap().visual_selection(),
        before
    );
    assert_eq!(ui.tree.text_edit(editor).unwrap().doc_revision(), revision);
    assert_eq!(
        ui.base.state(pin).unwrap().accepted_value().as_str(),
        Some("1984")
    );

    assert_eq!(replace(&mut ui, ""), ActionResult::TextEdited(editor));
    assert_eq!(ui.tree.text_edit(editor).unwrap().draft(), "14");
    assert_eq!(
        ui.base.state(pin).unwrap().accepted_value().as_str(),
        Some("14")
    );
}

#[test]
fn a_scrub_group_reaches_the_native_spin_buttons_in_one_update() {
    let source = r#"@fret(1)
template Main {
    col {
        align-items: "start"
        drag_number { scrub-group: "axis"; default-value: 10; flex-direction: "row";
            box @part(handle) { width: 80px; height: 30px }
            text_input @part(input) { key: "x"; aria-label: "X"; width: 40px; height: 30px }
        }
        drag_number { scrub-group: "axis"; default-value: 20; flex-direction: "row";
            box @part(handle) { width: 80px; height: 30px }
            text_input @part(input) { key: "y"; aria-label: "Y"; width: 40px; height: 30px }
        }
    }
}
"#;
    let wrapped = source.replace(
        "box @part(handle) { width: 80px; height: 30px }",
        "box { text(\"Drag\") @part(handle) { width: 80px; height: 30px } }",
    );
    for source in [source, wrapped.as_str()] {
        let mut ui = Ui::new(source);
        let mut consumer = ui.consumer();
        let values = |consumer: &Tree, ids: [AccessId; 2]| {
            ids.map(|id| {
                let node = lookup(consumer, id).unwrap();
                assert_eq!(node.role(), Role::SpinButton);
                node.numeric_value().unwrap()
            })
        };
        let pointer = PointerId::Mouse;
        ui.event(PointerPhase::Down(PointerButton::Primary).at(pointer, [10.0, 10.0]));
        ui.event(PointerPhase::Move([10.0, 32.0]).at(pointer, [20.0, 42.0]));
        ui.refresh(&mut consumer);
        assert_eq!(values(&consumer, [ui.id("x"), ui.id("y")]), [10.0, 20.0]);
        ui.event(PointerPhase::Up(PointerButton::Primary).at(pointer, [20.0, 42.0]));
        let [update]: [_; 1] = ui.update().try_into().unwrap();
        let ids = [ui.id("x"), ui.id("y")];
        assert!(
            ids.iter()
                .all(|id| update.nodes.iter().any(|(updated, _)| id == updated))
        );
        consumer.update_and_process_changes(update, &mut IgnoreChanges);
        assert_eq!(values(&consumer, ids), [20.0, 30.0]);
    }
}

#[test]
fn close_width_lock_keeps_the_native_tab_geometry_until_pointer_leave() {
    let source = r#"@fret(1)
extern first: Bool
action close(RowKey)
template Main {
    tabs { default-value: "first"; lock-close-width: true;
        on close(request) => emit close(request.key)
        row @part(strip) { width: 240px; height: 30px;
            if (first) {
                row @part(tab) { item-key: "first"; flex-grow: 1;
                    box @part(close) { key: "close-first"; width: 30px; height: 30px; aria-label: "Close first" }
                }
            }
            row @part(tab) { key: "second"; item-key: "second"; flex-grow: 1; aria-label: "Second";
                box @part(close) { width: 30px; height: 30px; aria-label: "Close second" }
            }
        }
    }
}
"#;
    let wrapped = source
        .replace("box @part(close) {", "box { text(\"×\") @part(close) {")
        .replace(
            "aria-label: \"Close first\" }",
            "aria-label: \"Close first\" } }",
        )
        .replace(
            "aria-label: \"Close second\" }",
            "aria-label: \"Close second\" } }",
        );
    for source in [source, wrapped.as_str()] {
        let mut ui = Ui::with_values(source, &[("first", true.into())]);
        let mut consumer = ui.consumer();
        let [close, second] = [ui.id("close-first"), ui.id("second")];
        let width = lookup(&consumer, second)
            .unwrap()
            .bounding_box()
            .unwrap()
            .width();
        ui.click("close-first");
        ui.set("first", false);
        ui.refresh(&mut consumer);
        let tab = lookup(&consumer, second).unwrap();
        assert_eq!(tab.role(), Role::Tab);
        assert_eq!(tab.is_selected(), Some(true));
        assert_eq!(tab.bounding_box().unwrap().width(), width);
        assert_eq!(focus(&consumer), second);
        assert!(lookup(&consumer, close).is_none());

        ui.event(InputEvent::PointerLeave {
            id: PointerId::Mouse,
        });
        ui.refresh(&mut consumer);
        assert!(
            lookup(&consumer, second)
                .unwrap()
                .bounding_box()
                .unwrap()
                .width()
                > width
        );
    }
}

#[test]
fn dismissed_toast_retires_natively_while_the_next_dismiss_button_stays_put() {
    let source = r#"@fret(1)
template Main {
    toast_viewport { key: "deck"; default-expanded: true; width: 140px;
        flex-direction: "column"; gap: 12px; pointer-filter: "ignore-self";
        row @part(item) { height: 30px;
            text("") @part(message)
            box @part(toast-dismiss) { key: "close-first"; width: 30px; height: 30px; aria-label: "Dismiss first" }
        }
        row @part(item) { height: 30px;
            text("") @part(message)
            box @part(toast-dismiss) { key: "close-second"; width: 30px; height: 30px; aria-label: "Dismiss second" }
        }
    }
}
"#;
    let wrapped = source
        .replace(
            "box @part(toast-dismiss) {",
            "box { text(\"×\") @part(toast-dismiss) {",
        )
        .replace(
            "aria-label: \"Dismiss first\" }",
            "aria-label: \"Dismiss first\" } }",
        )
        .replace(
            "aria-label: \"Dismiss second\" }",
            "aria-label: \"Dismiss second\" } }",
        );
    for source in [source, wrapped.as_str()] {
        let mut ui = Ui::new(source);
        let deck = ui.base.control(ui.node("deck")).unwrap();
        for message in ["First", "Second"] {
            ui.base
                .push_toast(&mut ui.tree, deck, Toast::new(message, None))
                .unwrap();
        }
        let mut consumer = ui.consumer();
        let [first, second] = [ui.id("close-first"), ui.id("close-second")];
        let original = lookup(&consumer, second).unwrap().bounding_box().unwrap();
        ui.click("close-first");
        ui.refresh(&mut consumer);
        assert!(lookup(&consumer, first).is_none());
        assert_eq!(focus(&consumer), second);
        assert_eq!(
            lookup(&consumer, second).unwrap().bounding_box(),
            Some(original)
        );

        ui.event(InputEvent::PointerLeave {
            id: PointerId::Mouse,
        });
        ui.refresh(&mut consumer);
        assert!(
            lookup(&consumer, second)
                .unwrap()
                .bounding_box()
                .unwrap()
                .y0
                < original.y0
        );
    }
}

#[test]
fn tooltip_description_only_enters_the_native_tree_for_truncated_text() {
    let nested = r#"@fret(1)
extern wide: Bool
template Main {
    tooltip { only-when-truncated: true; delay: 30ms;
        box @part(trigger) { key: "trigger"; width: wide ? 300px : 40px; height: 36px; aria-label: "Title";
            text("A long, overflowing name") { white-space: "nowrap"; text-overflow: "ellipsis"; min-width: 0px }
        }
        text("Full document name") @part(content) { key: "help" }
    }
}
"#;
    let direct = r#"@fret(1)
extern wide: Bool
template Main {
    tooltip { only-when-truncated: true; delay: 30ms;
        text("A long, overflowing name") @part(trigger) { key: "trigger"; width: wide ? 300px : 40px; height: 36px;
            white-space: "nowrap"; text-overflow: "ellipsis"; min-width: 0px; aria-label: "Title" }
        box @part(content) { key: "help"; text("Full document name") }
    }
}
"#;
    for source in [nested, direct] {
        let mut ui = Ui::with_values(source, &[("wide", true.into())]);
        let mut consumer = ui.consumer();
        let trigger = ui.id("trigger");
        ui.pointer(PointerPhase::Move([0.0, 0.0]), [15.0, 15.0]);
        ui.base
            .advance(&mut ui.tree, &mut ui.store, 1, Duration::from_millis(30));
        ui.refresh(&mut consumer);
        assert!(ui.bridge.published_id(ui.node("help")).is_none());
        assert!(
            lookup(&consumer, trigger)
                .unwrap()
                .data()
                .described_by()
                .is_empty()
        );

        ui.event(InputEvent::PointerLeave {
            id: PointerId::Mouse,
        });
        ui.set("wide", false);
        ui.layout();
        ui.pointer(PointerPhase::Move([0.0, 0.0]), [15.0, 15.0]);
        ui.base
            .advance(&mut ui.tree, &mut ui.store, 2, Duration::from_millis(30));
        ui.refresh(&mut consumer);
        let help = ui.id("help");
        assert_eq!(lookup(&consumer, help).unwrap().role(), Role::Tooltip);
        assert_eq!(
            lookup(&consumer, trigger).unwrap().data().described_by(),
            &[help]
        );
    }
}

#[test]
fn radial_confirmation_clears_the_active_native_option_on_move() {
    let source = r#"@fret(1)
template Main {
    radial_menu { key: "radial"; width: 180px; height: 180px; drag-through: true; confirm-radius: 45;
        box @part(item) { key: "east"; item-key: "east"; width: 22px; height: 22px; aria-label: "East" }
        box @part(item) { item-key: "west"; width: 22px; height: 22px; aria-label: "West" }
    }
}
"#;
    let labels = source.replace("box @part(item)", "text(\"Direction\") @part(item)");
    for source in [source, labels.as_str()] {
        let mut ui = Ui::new(source);
        let mut consumer = ui.consumer();
        let [center_x, center_y] = ui.center(ui.node("radial"));
        ui.pointer(
            PointerPhase::Down(PointerButton::Primary),
            [center_x, center_y],
        );
        ui.pointer(PointerPhase::Move([32.0, 0.0]), [center_x + 32.0, center_y]);
        ui.refresh(&mut consumer);
        let [radial, east] = ["radial", "east"].map(|key| ui.id(key));
        assert_eq!(
            lookup(&consumer, radial)
                .unwrap()
                .active_descendant()
                .unwrap()
                .locate()
                .0,
            east
        );
        ui.pointer(PointerPhase::Move([20.0, 0.0]), [center_x + 52.0, center_y]);
        ui.refresh(&mut consumer);
        assert!(
            lookup(&consumer, radial)
                .unwrap()
                .active_descendant()
                .is_none()
        );
        assert!(ui.tree.pointer_capture(PointerId::Mouse).is_none());
    }
}

#[test]
fn tree_swipe_leaves_checked_semantics_to_the_hosts_row_model() {
    let source = r#"@fret(1)
action toggled(Object)
template Main {
    tree_view { key: "outline"; row-template: "Row"; row-height: 28; swipe-toggle: true;
        width: 160px; height: 100px; on toggle(request) => emit toggled(request)
        scroll_view { width: 100%; height: 100%; scroll-axis: "vertical"; host_slot @part(content) { key: "rows" } }
    }
}
template Row {
    state row_key: RowKey = ""
    state label: String = ""
    row @part(item) { width: 160px; height: 28px;
        box @part(toggle) { key: "toggle"; width: 30px; height: 28px; checked: label == "Checked"; aria-label: "Visible" }
        text(label)
    }
}
"#;
    let wrapped = source
        .replace("box @part(toggle) {", "box { text(\"V\") @part(toggle) {")
        .replace("aria-label: \"Visible\" }", "aria-label: \"Visible\" } }");
    for source in [source, wrapped.as_str()] {
        let mut ui = Ui::new(source);
        let root = ui.node("outline");
        let control = ui.base.control(root).unwrap();
        let set_rows = |ui: &mut Ui, label| {
            ui.base
                .set_tree_view_rows_by_key(
                    &mut ui.tree,
                    &mut ui.store,
                    control,
                    [
                        TreeRow::new_typed("first", label),
                        TreeRow::new_typed("second", label),
                    ],
                )
                .unwrap();
        };
        set_rows(&mut ui, "Unchecked");
        let mut consumer = ui.consumer();
        let toggles = ["first", "second"].map(|key| {
            let row = ui
                .base
                .tree_view(control)
                .unwrap()
                .row_node_by_key(&RowKey::from(key))
                .unwrap();
            ui.tree.find_by_key(row, "toggle").unwrap()
        });
        let checked = |ui: &Ui, consumer: &Tree| {
            toggles.map(|id| {
                let id = ui.bridge.published_id(id).unwrap();
                let node = lookup(consumer, id).unwrap();
                assert_eq!(node.role(), Role::CheckBox);
                node.toggled().unwrap()
            })
        };
        let [from, to] = toggles.map(|node| ui.center(node));
        ui.pointer(PointerPhase::Down(PointerButton::Primary), from);
        ui.pointer(PointerPhase::Move([0.0, to[1] - from[1]]), to);
        ui.pointer(PointerPhase::Up(PointerButton::Primary), to);
        assert_eq!(
            ui.store
                .publish_frame(&mut ui.tree, [])
                .unwrap()
                .actions
                .len(),
            2
        );
        ui.refresh(&mut consumer);
        assert_eq!(checked(&ui, &consumer), [Toggled::False; 2]);

        set_rows(&mut ui, "Checked");
        ui.refresh(&mut consumer);
        assert_eq!(checked(&ui, &consumer), [Toggled::True; 2]);
    }
}
