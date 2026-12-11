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
use fret_data::{
    DataStore, UiValue, parse_blueprint,
    patch::MountedBlueprint,
    runtime::{BundleMountOptions, FretBundle},
};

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
fn bundle_updates_text_runs_and_authored_range_together() {
    let bundle = FretBundle::compile_single_module(
        r#"@fret(1)
extern readonly reading: Number
export component Main() {
    col {
        text &readout(f"Reading {reading:.1}", w: 150px, h: 28px)
        frame &meter(role: .progressbar, aria_valuenow: reading, aria_valuemin: 5,
                     aria_valuemax: 50, aria_valuetext: f"{reading:.1} units",
                     w: 150px, h: 16px)
    }
}
"#,
    )
    .unwrap();
    let mut store = DataStore::new();
    let reading = store.path("reading");
    assert!(store.set(reading, 12.0.into()));
    let mut tree = UiTree::new();
    let mut mount = bundle
        .mount(
            "Main",
            &mut tree,
            &mut store,
            BundleMountOptions {
                extern_paths: &[reading],
                ..Default::default()
            },
        )
        .unwrap();
    let mut base = BaseRuntime::default();
    base.attach_bundle(&mut tree, &mut store, &mount).unwrap();
    let mut text = TextLayoutCache::new();
    text.register_font_bytes(ttf_noto_sans::REGULAR);
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    let root = mount.root();
    let readout = mount.named_node("readout").unwrap();
    let meter = mount.named_node("meter").unwrap();
    let mut project = |tree: &mut UiTree, bridge: &mut Accessibility| {
        tree.layout(
            LayoutPass::new(ViewportMetrics::new([240.0, 100.0])).with_text(&mut text, 1.0),
        );
        bridge.update(
            tree,
            root,
            &mut text,
            GraftTarget {
                tree_id: TreeId::ROOT,
                scale: 1.0,
            },
        )
    };
    let [initial]: [_; 1] = project(&mut tree, &mut bridge).try_into().unwrap();
    let mut consumer = Tree::new(initial, true);
    assert!(store.set(reading, 24.0.into()));
    base.flush_bundle(&mut tree, &mut store, &mut mount)
        .unwrap();
    for update in project(&mut tree, &mut bridge) {
        consumer.update_and_process_changes(update, &mut IgnoreChanges);
    }
    let readout = bridge.published_id(readout).unwrap();
    let meter = bridge.published_id(meter).unwrap();
    let label = lookup(&consumer, readout).unwrap();
    let runs: String = label
        .children()
        .filter(|child| child.role() == Role::TextRun)
        .filter_map(|child| child.data().value())
        .collect();
    assert_eq!(runs, "Reading 24.0");
    let run_ids: Vec<_> = label.children().map(|child| child.locate().0).collect();
    let range = lookup(&consumer, meter).unwrap();
    assert_eq!(range.numeric_value(), Some(24.0));
    assert_eq!(range.min_numeric_value(), Some(5.0));
    assert_eq!(range.max_numeric_value(), Some(50.0));
    assert_eq!(range.data().value(), Some("24.0 units"));
    assert!(!range.data().supports_action(Action::SetValue));

    tree.node_mut(root)
        .unwrap()
        .set_semantics(Some(fret_core::semantics::SemanticsNode::default().with(
            |semantics| semantics.flags = fret_core::semantics::SemanticsFlags::SECRET,
        )))
        .unwrap();
    for update in project(&mut tree, &mut bridge) {
        consumer.update_and_process_changes(update, &mut IgnoreChanges);
    }
    assert!(
        run_ids
            .into_iter()
            .all(|id| lookup(&consumer, id).is_none())
    );
    let label = lookup(&consumer, readout).unwrap();
    assert!(label.children().next().is_none());
    assert_eq!(label.data().value(), None);
    let range = lookup(&consumer, meter).unwrap();
    assert_eq!(range.numeric_value(), None);
    assert_eq!(range.data().value(), None);
}

#[test]
fn multi_combobox_updates_selected_options_while_the_query_keeps_focus() {
    for skin in [
        r#"row {
    row(item_key: "alpha") as export part chip {
        row(key: "remove", w: 22px, h: 25px, hit: .opaque, a11y_label: "Remove Alpha") as export part chip_remove
    }
    text_input(key: "entry", w: 120px, h: 25px) as export part input
}
col(key: "results") as export part content {
    text("Alpha", key: "alpha", item_key: "alpha", h: 22px) as export part option
    text("Beta", key: "beta", item_key: "beta", h: 22px) as export part option
}"#,
        r#"row {
    text("×", item_key: "alpha", key: "remove", w: 22px, h: 25px, hit: .opaque, a11y_label: "Remove Alpha") as export part chip_remove
    row {
        text_input(key: "entry", w: 120px, h: 25px) as export part input
    }
}
col(key: "results") as export part content {
    row(key: "alpha", item_key: "alpha", h: 22px) as export part option {
        text("Alpha")
    }
    row(key: "beta", item_key: "beta", h: 22px) as export part option {
        text("Beta")
    }
}"#,
    ] {
        let mut ui = Ui::new(&format!(
            r#"@fret(1)
export component Main() {{
    combobox(multiple: true, default_value: ["alpha"]) {{
        {skin}
    }}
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

        let target = ui.node("remove");
        assert_eq!(
            ui.tree.hit_test(ui.mount.root(), ui.center(target)),
            Some(target)
        );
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
        r#"text &caption("Security code", key: "caption")
text_input(key: "entry", labelled_by: &caption, w: 140px, h: 30px) as export part input
text("", key: "first") as export part slot
text("", key: "second") as export part slot
text("", key: "third") as export part slot"#,
        r#"row {
    row(key: "first") as export part slot {
        text("", key: "digit")
    }
    text("", key: "second") as export part slot
    text("", key: "third") as export part slot
}
row {
    text &caption("Security code", key: "caption")
}
row {
    text_input(key: "entry", labelled_by: &caption, w: 140px, h: 30px) as export part input
}"#,
    ] {
        for mask in [false, true] {
            let mut ui = Ui::new(&format!(
                r#"@fret(1)
export component Main() {{
    pin_input(length: 3, pattern: "numeric", mask: {mask}) {{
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
export component Main() {
    pin_input(key: "pin", length: 4, pattern: "numeric", default_value: "1234") {
        text_input(key: "entry", max_length: 4, w: 140px, h: 30px) as export part input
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
export component Main() {
    col(align_x: .start) {
        drag_number(scrub_group: "axis", default_value: 10) {
            row {
                row(w: 80px, h: 30px, hit: .opaque) as export part handle
                text_input(key: "x", a11y_label: "X", w: 40px, h: 30px) as export part input
            }
        }
        drag_number(scrub_group: "axis", default_value: 20) {
            row {
                row(w: 80px, h: 30px, hit: .opaque) as export part handle
                text_input(key: "y", a11y_label: "Y", w: 40px, h: 30px) as export part input
            }
        }
    }
}
"#;
    let wrapped = source.replace(
        "row(w: 80px, h: 30px, hit: .opaque) as export part handle",
        "row { text(\"Drag\", w: 80px, h: 30px, hit: .opaque) as export part handle }",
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
action close_tab(String)
component ClosableTabs() wraps headless::Tabs {
    event close(key: String)
    tabs(default_value: "first", lock_close_width: true) {
        row(w: 240px, h: 30px) as export part strip {
            if (first) {
                row(key: "first", item_key: "first", w: 1fr) as export part tab {
                    row(key: "close-first", w: 30px, h: 30px, hit: .opaque, a11y_label: "Close first") as export part close
                }
            }
            row(key: "second", item_key: "second", a11y_label: "Second", w: 1fr) as export part tab {
                row(w: 30px, h: 30px, hit: .opaque, a11y_label: "Close second") as export part close
            }
        }
    }
}
export component Main() {
    ClosableTabs { on close(key: closed) => emit close_tab(closed) }
}
"#;
    let wrapped = ["first", "second"]
        .into_iter()
        .fold(source.to_owned(), |source, tab| {
            let key = if tab == "first" {
                r#"key: "close-first", "#
            } else {
                ""
            };
            let props =
                format!(r#"{key}w: 30px, h: 30px, hit: .opaque, a11y_label: "Close {tab}""#);
            source.replace(
                &format!("row({props}) as export part close"),
                &format!(r#"row {{ text("×", {props}) as export part close }}"#),
            )
        });
    for source in [source, wrapped.as_str()] {
        let mut ui = Ui::with_values(source, &[("first", true.into())]);
        let mut consumer = ui.consumer();
        let [close, second] = [ui.id("close-first"), ui.id("second")];
        let width = lookup(&consumer, second)
            .unwrap()
            .bounding_box()
            .unwrap()
            .width();
        ui.focus("second");
        assert_eq!(ui.tree.focused(), Some(ui.node("second")));
        let close_button = ui.node("close-first");
        assert_eq!(
            ui.tree.hit_test(ui.mount.root(), ui.center(close_button)),
            Some(close_button)
        );
        ui.click("close-first");
        assert_eq!(ui.tree.focused(), Some(ui.node("first")));
        ui.set("first", false);
        assert_eq!(ui.tree.focused(), Some(ui.node("second")));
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
export component Main() wraps headless::ToastViewport {
    col(key: "deck", default_expanded: true, w: 140px, gap: 12px, hit: .passthrough) {
        row(h: 30px) as export part item {
            text("") as export part message
            row(key: "close-first", w: 30px, h: 30px, hit: .opaque, a11y_label: "Dismiss first") as export part toast_dismiss
        }
        row(h: 30px) as export part item {
            text("") as export part message
            row(key: "close-second", w: 30px, h: 30px, hit: .opaque, a11y_label: "Dismiss second") as export part toast_dismiss
        }
    }
}
"#;
    let wrapped = ["first", "second"].into_iter().fold(source.to_owned(), |source, toast| {
        let props = format!(r#"key: "close-{toast}", w: 30px, h: 30px, hit: .opaque, a11y_label: "Dismiss {toast}""#);
        source.replace(
            &format!("row({props}) as export part toast_dismiss"),
            &format!(r#"row {{ text("×", {props}) as export part toast_dismiss }}"#),
        )
    });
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
export component Main() {
    tooltip(only_when_truncated: true, delay: 30ms) {
        row(key: "trigger", w: wide ? 300px : 40px, h: 36px, hit: .opaque, a11y_label: "Title") as export part trigger {
            text("A long, overflowing name", truncate: true, w: 1fr)
        }
        text("Full document name", key: "help") as export part content
    }
}
"#;
    let direct = r#"@fret(1)
extern wide: Bool
export component Main() {
    tooltip(only_when_truncated: true, delay: 30ms) {
        text(
            "A long, overflowing name",
            key: "trigger",
            w: wide ? 300px : 40px,
            h: 36px,
            hit: .opaque,
            truncate: true,
            a11y_label: "Title",
        ) as export part trigger
        row(key: "help") as export part content {
            text("Full document name")
        }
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
export component Main() {
    radial_menu(key: "radial", w: 180px, h: 180px, drag_through: true, confirm_radius: 45) {
        row(key: "east", item_key: "east", w: 22px, h: 22px, a11y_label: "East") as export part item
        row(item_key: "west", w: 22px, h: 22px, a11y_label: "West") as export part item
    }
}
"#;
    let labels = source
        .replace(
            "row(key: \"east\", item_key:",
            "text(\"Direction\", key: \"east\", item_key:",
        )
        .replace(
            "row(item_key: \"west\",",
            "text(\"Direction\", item_key: \"west\",",
        );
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
action toggled(key: String, checked: Bool)
component SwipeTree() wraps headless::TreeView {
    event toggle(key: String, checked: Bool)
    col(key: "outline", row_template: "Row", row_height: 28, swipe_toggle: true, w: 160px, h: 100px) {
        scroll_view(w: 100%, h: 100%, axis: .y) {
            host_slot(key: "rows", w: .fill, h: .fit) as part content
        }
    }
}
export component Main() {
    SwipeTree { on toggle(key: row, checked: next) => emit toggled(key: row, checked: next) }
}
export component Row() {
    state row_key: String = ""
    state label: String = ""
    row(w: 160px, h: 28px) as export part item {
        row(key: "toggle", w: 30px, h: 28px, checked: label == "Checked", hit: .opaque, a11y_label: "Visible") as export part toggle
        text(label)
    }
}
"#;
    let props = r#"key: "toggle", w: 30px, h: 28px, checked: label == "Checked", hit: .opaque, a11y_label: "Visible""#;
    let wrapped = source.replace(
        &format!("row({props}) as export part toggle"),
        &format!(r#"row {{ text("V", {props}) as export part toggle }}"#),
    );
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
        assert_eq!(ui.tree.hit_test(ui.mount.root(), from), Some(toggles[0]));
        ui.pointer(PointerPhase::Down(PointerButton::Primary), from);
        ui.pointer(PointerPhase::Move([0.0, to[1] - from[1]]), to);
        ui.pointer(PointerPhase::Up(PointerButton::Primary), to);
        let batch = ui
            .store
            .publish_frame(&mut ui.tree, [&mut ui.mount])
            .unwrap();
        assert_eq!(batch.actions.len(), 2);
        ui.refresh(&mut consumer);
        assert_eq!(checked(&ui, &consumer), [Toggled::False; 2]);

        set_rows(&mut ui, "Checked");
        ui.refresh(&mut consumer);
        assert_eq!(checked(&ui, &consumer), [Toggled::True; 2]);
    }
}
