#![forbid(unsafe_code)]
#![cfg(feature = "surface-audit")]

use std::{iter::successors, time::Duration};

use accesskit_consumer::{NodeRef, Tree, TreeChangeHandler};
use fret_a11y::{
    Accessibility, ActionResult, GraftTarget,
    accesskit::{
        Action, Invalid, Live, NodeId as AccessId, Orientation, Role, SortDirection, Toggled,
        TreeId,
    },
};
use fret_base::{CONTROL_TAGS, Toast};
use fret_core::{InputEvent, KeyCode, KeyStroke, NavDirection, NodeId};
use fret_data::{DataStore, UiValue, parse_blueprint, patch::MountOptions};
use fret_table::{CellKey, ColumnDef, DATA_TABLE_TAG, Row, Tables, WindowRequest};
use fret_test::{FretTester, matrix::MemoryFixtureAssets};

const FRAME: Duration = Duration::from_millis(16);

#[derive(Default)]
struct Announcements(Vec<(String, Live)>);

impl Announcements {
    fn message(node: &NodeRef<'_>) -> Option<(String, Live)> {
        let live = node.live();
        if live == Live::Off {
            return None;
        }
        // Match the name used by the AccessKit platform adapters for live changes.
        let message = if node.label_comes_from_value() {
            node.value()
        } else {
            node.label()
        }?;
        (!message.trim().is_empty()).then_some((message, live))
    }
}

impl TreeChangeHandler for Announcements {
    fn node_added(&mut self, node: &NodeRef<'_>) {
        self.0.extend(Self::message(node));
    }

    fn node_updated(&mut self, old: &NodeRef<'_>, new: &NodeRef<'_>) {
        let message = Self::message(new);
        if message != Self::message(old) {
            self.0.extend(message);
        }
    }

    fn node_removed(&mut self, _: &NodeRef<'_>) {}
    fn focus_moved(&mut self, _: Option<&NodeRef<'_>>, _: Option<&NodeRef<'_>>) {}
}

struct ApgSurface {
    ui: FretTester,
    bridge: Accessibility,
    consumer: Tree,
    announcements: Announcements,
}

impl ApgSurface {
    fn mount(body: &str) -> Self {
        Self::mount_with_declarations("", body)
    }

    fn mount_with_declarations(declarations: &str, body: &str) -> Self {
        let source = format!(
            "@fret(1)\n{declarations}\ntemplate Main {{\ncol {{ width: 100%; height: 100%; padding: 16px; gap: 8px;\n{body}\n}}\n}}\n"
        );
        let ui = FretTester::mount(
            parse_blueprint(&source).expect("valid APG specimen"),
            "Main",
            (460.0, 320.0),
            CONTROL_TAGS,
        )
        .expect("APG specimen mounts");
        Self::new(ui)
    }

    fn new(mut ui: FretTester) -> Self {
        ui.pump(Duration::ZERO).unwrap();
        let mut bridge = Accessibility::default();
        bridge.set_active(true);
        let [initial] = Self::updates(&mut bridge, &mut ui)
            .try_into()
            .expect("initial tree");
        Self {
            ui,
            bridge,
            consumer: Tree::new(initial, true),
            announcements: Announcements::default(),
        }
    }

    fn updates(
        bridge: &mut Accessibility,
        ui: &mut FretTester,
    ) -> Vec<fret_a11y::accesskit::TreeUpdate> {
        let root = ui.root();
        let target = GraftTarget {
            tree_id: TreeId::ROOT,
            scale: f64::from(ui.scale_factor()),
        };
        let mut text = std::mem::take(ui.text_cache());
        let updates = bridge.update(&ui.tree, root, &mut text, target);
        *ui.text_cache() = text;
        updates
    }

    fn publish(&mut self) {
        for update in Self::updates(&mut self.bridge, &mut self.ui) {
            self.consumer
                .update_and_process_changes(update, &mut self.announcements);
        }
    }

    fn frame(&mut self) {
        self.ui.pump(FRAME).unwrap();
        self.publish();
    }

    fn steady_frames(&mut self) {
        for _ in 0..4 {
            self.frame();
        }
    }

    fn id(&self, key: &str) -> NodeId {
        self.ui
            .tree
            .find_by_key(self.ui.root(), key)
            .unwrap_or_else(|| panic!("missing {key}"))
    }

    fn address(&self, key: &str) -> AccessId {
        self.node(key).locate().0
    }

    fn lookup(&self, id: NodeId) -> Option<NodeRef<'_>> {
        self.consumer
            .state()
            .node_by_tree_local_id(self.bridge.published_id(id)?, TreeId::ROOT)
    }

    fn node(&self, key: &str) -> NodeRef<'_> {
        self.lookup(self.id(key))
            .unwrap_or_else(|| panic!("{key} is absent from AccessKit"))
    }

    fn focus(&self) -> AccessId {
        self.consumer
            .state()
            .focus()
            .expect("native focus")
            .locate()
            .0
    }

    fn request(&mut self, id: AccessId, action: Action) -> ActionResult {
        self.bridge.action(
            &mut self.ui.tree,
            fret_a11y::accesskit::ActionRequest {
                action,
                target_tree: TreeId::ROOT,
                target_node: id,
                data: None,
            },
        )
    }

    fn action(&mut self, key: &str, action: Action) {
        assert!(
            self.node(key).data().supports_action(action),
            "{key} does not advertise {action:?}"
        );
        match self.request(self.address(key), action) {
            ActionResult::Widget(request) => assert!(
                self.ui.run_semantic_action(request),
                "{key} ignored {action:?}"
            ),
            ActionResult::Handled => (),
            other => panic!("{key} rejected {action:?}: {other:?}"),
        }
        self.frame();
    }

    fn key(&mut self, key: KeyCode) {
        let stroke = KeyStroke::logical(key, Default::default());
        self.ui.dispatch(InputEvent::KeyDown {
            stroke: stroke.clone(),
            repeat: false,
        });
        self.ui.dispatch(InputEvent::KeyUp { stroke });
        self.frame();
    }

    fn type_text(&mut self, text: &str) {
        assert!(
            self.ui
                .dispatch(InputEvent::TextCommit(text.into()))
                .consumed
        );
        self.frame();
    }
}

fn modal_contract(tag: &str, role: Role, close_part: &str) {
    let mut apg = ApgSurface::mount(&format!(
        r#"
        button {{ key: "background"; label: "Save"; height: 32px }}
        {tag} {{
            box @part(trigger) {{ key: "open"; aria-label: "Open approval"; height: 32px }}
            col @part(content) {{
                key: "panel"
                width: 240px
                labelled-by: &heading
                described-by: &summary
                text &heading {{ key: "heading"; value: "Approve changes?" }}
                text &summary {{ key: "summary"; value: "This publishes the draft." }}
                box @part({close_part}) {{ key: "close"; aria-label: "Keep draft"; height: 32px }}
            }}
        }}
        "#
    ));
    let background = apg.id("background");
    let stale_background = apg.address("background");
    assert!(apg.node("background").data().supports_action(Action::Focus));
    apg.action("open", Action::Focus);
    apg.key(KeyCode::Enter);
    let panel = apg.node("panel");
    assert_eq!(panel.role(), role);
    assert!(panel.is_modal());
    assert_eq!(panel.data().labelled_by(), [apg.address("heading")]);
    assert_eq!(panel.data().described_by(), [apg.address("summary")]);
    assert_eq!(apg.focus(), apg.address("close"));
    assert!(
        apg.lookup(background).is_none(),
        "background still in the native modal tree"
    );
    assert!(matches!(
        apg.request(stale_background, Action::Focus),
        ActionResult::Ignored
    ));
    apg.key(KeyCode::Tab);
    assert_eq!(apg.focus(), apg.address("close"));
    apg.action("close", Action::Click);
    assert!(apg.lookup(apg.id("panel")).is_none());
    assert_eq!(apg.focus(), apg.address("open"));
    assert!(apg.node("background").data().supports_action(Action::Focus));
}

#[test]
fn dialog_modal_relations_and_focus_restoration() {
    modal_contract("dialog", Role::Dialog, "close");
}

#[test]
fn alert_dialog_modal_relations_and_safe_focus() {
    modal_contract("alert_dialog", Role::AlertDialog, "safe-action");
}

#[test]
fn tabs_arrow_navigation_updates_selection_and_panel_relations() {
    let mut apg = ApgSurface::mount(
        r#"
        tabs {
            default-value: "general"
            activation: "automatic"
            row @part(strip) {
                key: "strip"
                aria-label: "Settings"
                box @part(tab) { key: "first"; item-key: "general"; aria-label: "General"; width: 96px; height: 32px }
                box @part(tab) { key: "second"; item-key: "advanced"; aria-label: "Advanced"; width: 96px; height: 32px }
            }
            col @part(panel) { key: "first-panel"; item-key: "general"; text("General settings") }
            col @part(panel) { key: "second-panel"; item-key: "advanced"; text("Advanced settings") }
        }
    "#,
    );
    assert_eq!(apg.node("strip").role(), Role::TabList);
    apg.action("first", Action::Focus);
    let check = |apg: &ApgSurface, selected, other, panel, hidden| {
        let tab = apg.node(selected);
        assert_eq!(tab.role(), Role::Tab);
        assert_eq!(tab.is_selected(), Some(true));
        assert_eq!(apg.node(other).is_selected(), Some(false));
        assert_eq!(tab.data().controls(), [apg.address(panel)]);
        assert_eq!(apg.node(panel).role(), Role::TabPanel);
        assert_eq!(
            apg.node(panel).data().labelled_by(),
            [apg.address(selected)]
        );
        assert!(apg.lookup(apg.id(hidden)).is_none());
        assert_eq!(apg.focus(), apg.address(selected));
    };
    check(&apg, "first", "second", "first-panel", "second-panel");
    apg.key(KeyCode::Arrow(NavDirection::Right));
    check(&apg, "second", "first", "second-panel", "first-panel");
}

const COMBOBOX: &str = r#"
    combobox {
        text_input @part(input) { key: "query"; aria-label: "Fruit"; width: 200px; height: 32px; caret-blink-ms: 0 }
        col @part(content) {
            key: "options"
            width: 200px
            text("Apple") @part(option) { key: "apple"; item-key: "apple"; height: 32px }
            text("Pear") @part(option) { key: "pear"; item-key: "pear"; height: 32px }
        }
    }
"#;

const COMMAND_PALETTE: &str = r#"
    command_palette {
        authored-results: true
        button @part(trigger) { key: "open"; label: "Commands"; height: 32px }
        col @part(content) {
            key: "panel"
            width: 200px
            text_input @part(input) { key: "query"; aria-label: "Search commands"; height: 32px; caret-blink-ms: 0 }
            col @part(results) {
                key: "options"
                button @part(option) { key: "apple"; item-key: "apple"; label: "Apple"; height: 32px }
                button @part(option) { key: "pear"; item-key: "pear"; label: "Pear"; height: 32px }
            }
        }
    }
"#;

fn open_combobox(apg: &mut ApgSurface) {
    apg.action("query", Action::Focus);
    apg.key(KeyCode::Arrow(NavDirection::Down));
}

fn active_option(apg: &ApgSurface, owner: &str, item: &str) {
    let option = apg.node(item);
    assert_eq!(option.role(), Role::ListBoxOption);
    let active = apg
        .node(owner)
        .active_descendant()
        .map(|node| node.locate().0);
    assert!(
        (apg.focus() == apg.address(owner) && active == Some(option.locate().0))
            || apg.focus() == option.locate().0,
        "{item} is neither the focused option nor the focused owner's active descendant: {active:?}"
    );
}

#[test]
fn combobox_exposes_popup_and_committed_selection() {
    let mut apg = ApgSurface::mount(COMBOBOX);
    assert_eq!(apg.node("query").data().is_expanded(), Some(false));
    open_combobox(&mut apg);
    assert_eq!(apg.node("query").role(), Role::EditableComboBox);
    assert_eq!(apg.node("query").data().is_expanded(), Some(true));
    assert_eq!(
        apg.node("query").data().controls(),
        [apg.address("options")]
    );
    assert_eq!(apg.node("options").role(), Role::ListBox);
    active_option(&apg, "query", "apple");
    apg.key(KeyCode::Arrow(NavDirection::Down));
    active_option(&apg, "query", "pear");
    apg.key(KeyCode::Enter);
    assert_eq!(apg.node("query").data().is_expanded(), Some(false));
    assert!(apg.node("query").active_descendant().is_none());
    assert_eq!(apg.focus(), apg.address("query"));
    open_combobox(&mut apg);
    assert_eq!(apg.node("pear").is_selected(), Some(true));
    assert_eq!(apg.node("apple").is_selected(), Some(false));
    apg.key(KeyCode::Escape);
    assert_eq!(apg.node("query").data().is_expanded(), Some(false));
    assert!(apg.node("query").active_descendant().is_none());
}

#[test]
fn listbox_focus_and_selection_are_published_separately() {
    let mut apg = ApgSurface::mount(
        r#"
        listbox {
            key: "list"
            aria-label: "Fruit"
            default-value: "apple"
            flex-direction: "column"
            text("Apple") @part(option) { key: "apple"; item-key: "apple"; height: 32px }
            text("Pear") @part(option) { key: "pear"; item-key: "pear"; height: 32px }
        }
    "#,
    );
    apg.action("list", Action::Focus);
    assert_eq!(apg.node("list").role(), Role::ListBox);
    assert_eq!(apg.node("apple").is_selected(), Some(true));
    apg.key(KeyCode::Arrow(NavDirection::Down));
    active_option(&apg, "list", "pear");
    apg.action("pear", Action::Click);
    assert_eq!(apg.node("pear").is_selected(), Some(true));
    assert_eq!(apg.node("apple").is_selected(), Some(false));
}

#[test]
fn command_palette_exposes_its_dialog_and_active_result() {
    let mut apg = ApgSurface::mount(COMMAND_PALETTE);
    assert_eq!(apg.node("open").data().is_expanded(), Some(false));
    apg.action("open", Action::Click);
    assert_eq!(apg.node("panel").role(), Role::Dialog);
    assert!(apg.node("panel").is_modal());
    assert_eq!(apg.node("query").role(), Role::EditableComboBox);
    assert_eq!(apg.node("query").data().is_expanded(), Some(true));
    assert_eq!(
        apg.node("query").data().controls(),
        [apg.address("options")]
    );
    assert_eq!(apg.node("options").role(), Role::ListBox);
    active_option(&apg, "query", "apple");
    apg.key(KeyCode::Arrow(NavDirection::Down));
    active_option(&apg, "query", "pear");
    assert_eq!(apg.node("pear").is_selected(), Some(true));
    assert_eq!(apg.node("apple").is_selected(), Some(false));
}

fn assert_filtered_count(mut apg: ApgSurface) {
    assert!(apg.lookup(apg.id("apple")).is_some());
    assert!(apg.lookup(apg.id("pear")).is_some());
    apg.announcements.0.clear();
    apg.type_text("pea");
    assert!(
        apg.lookup(apg.id("apple")).is_none(),
        "query did not filter Apple"
    );
    active_option(&apg, "query", "pear");
    apg.steady_frames();
    let count_messages = apg
        .announcements
        .0
        .iter()
        .filter(|(message, _)| {
            message
                .split(|ch: char| !ch.is_ascii_digit())
                .any(|word| word == "1")
        })
        .collect::<Vec<_>>();
    assert_eq!(
        count_messages.len(),
        1,
        "expected one filtered-count announcement: {:?}",
        apg.announcements.0
    );
    assert_eq!(count_messages[0].1, Live::Polite);
}

#[test]
fn combobox_announces_filtered_count_once() {
    let mut apg = ApgSurface::mount(COMBOBOX);
    open_combobox(&mut apg);
    assert_filtered_count(apg);
}

#[test]
fn command_palette_announces_filtered_count_once() {
    let mut apg = ApgSurface::mount(COMMAND_PALETTE);
    apg.action("open", Action::Click);
    assert_filtered_count(apg);
}

#[test]
fn range_controls_expose_bounds_value_text_and_adjustment_actions() {
    let mut apg = ApgSurface::mount(
        r#"
        slider {
            default-value: 6; min: 2; max: 12; step: 2; orientation: "vertical"
            box @part(track) { width: 12px; height: 96px
                box @part(thumb) { key: "slider"; aria-label: "Brightness"; aria-valuetext: "Medium"; width: 12px; height: 12px }
            }
        }
        meter { key: "meter"; aria-label: "Battery"; default-value: 60; min: 10; max: 90; aria-valuetext: "60 percent"; height: 16px }
        drag_number {
            default-value: 6; min: 2; max: 12; step: 2
            text_input @part(input) { key: "number"; aria-label: "Quantity"; aria-valuetext: "Six items"; height: 32px; caret-blink-ms: 0 }
        }
    "#,
    );
    for (key, role, value, min, max, text) in [
        ("slider", Role::Slider, 6.0, 2.0, 12.0, "Medium"),
        ("meter", Role::Meter, 60.0, 10.0, 90.0, "60 percent"),
        ("number", Role::SpinButton, 6.0, 2.0, 12.0, "Six items"),
    ] {
        let node = apg.node(key);
        assert_eq!(node.role(), role, "{key}");
        assert_eq!(node.numeric_value(), Some(value), "{key}");
        assert_eq!(node.min_numeric_value(), Some(min), "{key}");
        assert_eq!(node.max_numeric_value(), Some(max), "{key}");
        assert_eq!(node.data().value(), Some(text), "{key}");
    }
    assert_eq!(
        apg.node("slider").data().orientation(),
        Some(Orientation::Vertical)
    );
    for action in [Action::Increment, Action::Decrement] {
        assert!(!apg.node("meter").data().supports_action(action));
        for key in ["slider", "number"] {
            apg.action(key, action);
            let expected = if action == Action::Increment {
                8.0
            } else {
                6.0
            };
            assert_eq!(apg.node(key).numeric_value(), Some(expected), "{key}");
        }
    }
}

#[test]
fn form_validation_links_the_error_and_announces_it_once() {
    let mut apg = ApgSurface::mount_with_declarations(
        r#"action submitted() = "apg.submit""#,
        r#"
        form {
            key: "form"
            flex-direction: "column"
            labelled-by: &form_label
            on submit => emit submitted()
            text &form_label { key: "form-label"; value: "Registration" }
            field {
                required: true
                required-message: "Name is required"
                described-by: &hint
                flex-direction: "column"
                text("Name") @part(label) { key: "label" }
                text &hint { key: "hint"; value: "Use your full name" }
                text_input @part(input) { key: "name"; height: 32px; caret-blink-ms: 0 }
                text("") @part(error) { key: "error"; aria-live: "assertive" }
            }
            button @part(trigger) { key: "submit"; label: "Register"; height: 32px }
        }
    "#,
    );
    assert_eq!(apg.node("form").role(), Role::Form);
    assert_eq!(
        apg.node("form").data().labelled_by(),
        [apg.address("form-label")]
    );
    let editor = apg.node("name");
    assert!(editor.is_required());
    assert_eq!(editor.data().labelled_by(), [apg.address("label")]);
    assert_eq!(editor.data().described_by(), [apg.address("hint")]);
    assert_eq!(editor.data().invalid(), None);
    assert_eq!(editor.data().error_message(), None);
    assert!(apg.node("submit").data().supports_action(Action::Click));
    let ActionResult::Widget(submit) = apg.request(apg.address("submit"), Action::Click) else {
        panic!("native submit did not reach Form");
    };
    apg.ui.run_semantic_action(submit);
    apg.frame();
    let editor = apg.node("name");
    let error = apg.address("error");
    assert_eq!(editor.data().invalid(), Some(Invalid::True));
    assert_eq!(editor.data().error_message(), Some(error));
    assert_eq!(editor.data().described_by(), [apg.address("hint"), error]);
    assert_eq!(apg.node("error").live(), Live::Assertive);
    apg.steady_frames();
    assert_eq!(
        apg.announcements.0,
        [("Name is required".into(), Live::Assertive)]
    );
    apg.action("name", Action::Focus);
    apg.type_text("Ada");
    assert_eq!(apg.node("name").data().invalid(), None);
    assert_eq!(apg.node("name").data().error_message(), None);
}

#[test]
fn menubar_popup_projects_checkboxes_radio_groups_and_submenu_state() {
    let mut apg = ApgSurface::mount(
        r#"
        menu_bar {
            key: "bar"
            aria-label: "Main menu"
            menu @part(entry) {
                box @part(trigger) { key: "open"; aria-label: "View"; width: 96px; height: 32px }
                col @part(content) {
                    key: "menu"
                    width: 144px
                    height: 128px
                    menu_item_checkbox @part(entry) { key: "check"; aria-label: "Rulers"; height: 32px }
                    menu_item_radio @part(entry) { key: "first"; group: "density"; default-value: true; aria-label: "Compact"; height: 32px }
                    menu_item_radio @part(entry) { key: "second"; group: "density"; aria-label: "Comfortable"; height: 32px }
                    menu @part(entry) {
                        box @part(trigger) { key: "more"; aria-label: "More"; width: 144px; height: 32px }
                        col @part(content) { key: "submenu"; width: 100px; height: 32px
                            menu_item @part(entry) { aria-label: "Zoom"; height: 32px }
                        }
                    }
                }
            }
        }
    "#,
    );
    assert_eq!(apg.node("bar").role(), Role::MenuBar);
    apg.action("open", Action::Click);
    assert_eq!(apg.node("menu").role(), Role::Menu);
    assert_eq!(apg.node("check").role(), Role::MenuItemCheckBox);
    assert_eq!(apg.node("check").toggled(), Some(Toggled::False));
    apg.action("check", Action::Click);
    if apg.lookup(apg.id("menu")).is_none() {
        apg.action("open", Action::Click);
    }
    assert_eq!(apg.node("check").toggled(), Some(Toggled::True));
    for key in ["first", "second"] {
        assert_eq!(apg.node(key).role(), Role::MenuItemRadio);
    }
    assert_eq!(apg.node("first").toggled(), Some(Toggled::True));
    assert_eq!(apg.node("second").toggled(), Some(Toggled::False));
    apg.action("second", Action::Click);
    if apg.lookup(apg.id("menu")).is_none() {
        apg.action("open", Action::Click);
    }
    assert_eq!(apg.node("first").toggled(), Some(Toggled::False));
    assert_eq!(apg.node("second").toggled(), Some(Toggled::True));
    assert_eq!(apg.node("more").role(), Role::MenuItem);
    assert_eq!(apg.node("more").data().is_expanded(), Some(false));
    apg.action("more", Action::Click);
    assert_eq!(apg.node("more").data().is_expanded(), Some(true));
    assert_eq!(apg.node("more").data().controls(), [apg.address("submenu")]);
    assert_eq!(apg.node("submenu").role(), Role::Menu);
    apg.key(KeyCode::Escape);
    assert_eq!(apg.node("more").data().is_expanded(), Some(false));
}

fn disclosure_contract(source: &str) {
    let mut apg = ApgSurface::mount(source);
    assert_eq!(apg.node("trigger").role(), Role::Button);
    assert_eq!(apg.node("trigger").data().is_expanded(), Some(false));
    assert!(apg.lookup(apg.id("panel")).is_none());
    apg.action("trigger", Action::Click);
    assert_eq!(apg.node("trigger").data().is_expanded(), Some(true));
    assert_eq!(
        apg.node("trigger").data().controls(),
        [apg.address("panel")]
    );
    apg.action("trigger", Action::Click);
    assert_eq!(apg.node("trigger").data().is_expanded(), Some(false));
    assert!(apg.lookup(apg.id("panel")).is_none());
}

#[test]
fn accordion_trigger_exposes_expanded_state_and_controls_its_panel() {
    disclosure_contract(
        r#"
        accordion {
            reveal-duration: 0
            box @part(heading) {
                box @part(trigger) { key: "trigger"; item-key: "detail"; aria-label: "Details"; height: 32px }
            }
            col @part(content) { key: "panel"; item-key: "detail"; text("Project details") }
        }
    "#,
    );
}

#[test]
fn disclosure_trigger_exposes_expanded_state_and_controls_its_panel() {
    disclosure_contract(
        r#"
        collapsible {
            reveal-duration: 0
            box @part(trigger) { key: "trigger"; aria-label: "Details"; height: 32px }
            col @part(content) { key: "panel"; text("Project details") }
        }
    "#,
    );
}

#[test]
fn toast_viewport_announces_polite_messages_once() {
    assert_toast_announced_once("Draft saved", Live::Polite);
}

#[test]
fn toast_viewport_announces_urgent_messages_once() {
    assert_toast_announced_once("Upload failed", Live::Assertive);
}

fn assert_toast_announced_once(message: &str, priority: Live) {
    let mut apg = ApgSurface::mount(
        r#"
        toast_viewport {
            key: "deck"
            visible-count: 1
            default-expanded: true
            flex-direction: "column"
            row @part(item) { height: 32px; text("") @part(message) }
        }
    "#,
    );
    let deck = apg.ui.base.control(apg.id("deck")).unwrap();
    assert_eq!(apg.node("deck").live(), Live::Polite);
    apg.ui
        .base
        .push_toast(
            &mut apg.ui.tree,
            deck,
            Toast {
                urgent: priority == Live::Assertive,
                ..Toast::new(message, None)
            },
        )
        .unwrap();
    apg.frame();
    let deliveries = std::mem::take(&mut apg.announcements.0);
    apg.steady_frames();
    assert!(
        apg.announcements.0.is_empty(),
        "steady frames repeated an announcement: {:?}",
        apg.announcements.0
    );
    assert_eq!(deliveries, [(message.into(), priority)]);
}

#[test]
fn data_table_projects_row_column_indices_and_header_sort() {
    const ENTRY: &str = "table.fret";
    const FILES: &[(&str, &str)] = &[
        (
            ENTRY,
            r#"@fret(1)
            import "@fret-ui/app/themes/light.fret"
            import "@fret-ui/app/components/data_table.fret"
            template Main {
                DataTable(columns: [{ id: "name", label: "Name" }, { id: "rank", label: "Rank" }]) {
                    root { width: 280px }
                }
            }
        "#,
        ),
        (
            "@fret-ui/app/themes/light.fret",
            include_str!("../../../registries/fret-ui-app/themes/light.fret"),
        ),
        (
            "@fret-ui/app/components/data_table.fret",
            include_str!("../../../registries/fret-ui-app/components/data_table.fret"),
        ),
        (
            "@fret-ui/app/components/skeleton.fret",
            include_str!("../../../registries/fret-ui-app/components/skeleton.fret"),
        ),
    ];
    let blueprint = MemoryFixtureAssets::new(FILES)
        .with_libraries(&["@fret-ui/app"])
        .load(ENTRY)
        .unwrap();
    let mut ui = FretTester::mount_with_options(
        blueprint,
        "Main",
        (360.0, 200.0),
        &[DATA_TABLE_TAG],
        DataStore::new(),
        MountOptions {
            track_changes: true,
            ..Default::default()
        },
    )
    .unwrap();
    let mut tables = Tables::default();
    ui.pump_with_mount_deltas(Duration::ZERO, |tree, store, mount, delta| {
        tables.apply_delta(tree, store, Some(mount), delta, |_, _| {});
    })
    .unwrap();
    let mut apg = ApgSurface::new(ui);
    let table = tables.get_mut(apg.id("data_table_viewport")).unwrap();
    table
        .table
        .set_columns(vec![
            ColumnDef::new("name", 130.0),
            ColumnDef::new("rank", 100.0),
        ])
        .unwrap();
    table
        .table
        .set_rows(
            vec![("high", 10), ("low", 1)]
                .into_iter()
                .map(|(key, rank)| {
                    let mut row = Row::new(key);
                    row.cells.insert("rank".into(), UiValue::I64(rank));
                    row
                })
                .collect(),
        )
        .unwrap();
    let request = WindowRequest {
        viewport: [280.0, 96.0],
        ..Default::default()
    };
    let reconcile = |apg: &mut ApgSurface, table: &mut fret_table::MountedTable| {
        let window = table.table.window(request);
        table
            .reconcile_nodes(&mut apg.ui.tree, &window, |_, _| {})
            .unwrap();
        apg.frame();
    };
    reconcile(&mut apg, table);
    let grid = apg.node("data_table");
    assert!(matches!(grid.role(), Role::Table | Role::Grid));
    assert_eq!(grid.data().row_count(), Some(3));
    assert_eq!(grid.data().column_count(), Some(2));
    let header = apg.node("rank");
    assert_eq!(header.role(), Role::ColumnHeader);
    assert_eq!(header.data().column_index(), Some(1));
    let header_row = successors(header.parent(), NodeRef::parent)
        .find(|node| node.role() == Role::Row)
        .expect("column header belongs to a row");
    assert_eq!(header_row.data().row_index(), Some(0));
    assert_eq!(header.sort_direction(), None);
    let check_row = |apg: &ApgSurface, table: &fret_table::MountedTable, key, index| {
        let row = apg
            .lookup(table.row_node(&fret_table::TableRowKey::Data(key)).unwrap())
            .unwrap();
        assert_eq!(row.role(), Role::Row);
        assert_eq!(row.data().row_index(), Some(index));
    };
    for (key, index) in [("high", 1), ("low", 2)] {
        check_row(&apg, table, key.into(), index);
        let cell = apg
            .lookup(
                table
                    .cell_node(&CellKey {
                        row: key.into(),
                        column: "rank".into(),
                    })
                    .unwrap(),
            )
            .unwrap();
        assert!(matches!(cell.role(), Role::Cell | Role::GridCell));
        assert_eq!(cell.data().column_index(), Some(1));
    }
    for (direction, first) in [
        (SortDirection::Ascending, "low"),
        (SortDirection::Descending, "high"),
    ] {
        assert!(apg.node("rank").data().supports_action(Action::Click));
        let ActionResult::Widget(action) = apg.request(apg.address("rank"), Action::Click) else {
            panic!("native sort action did not reach fret-table");
        };
        assert!(table.handle_row_action(&apg.ui.tree, apg.ui.root(), action));
        reconcile(&mut apg, table);
        assert_eq!(apg.node("rank").sort_direction(), Some(direction));
        assert_eq!(apg.node("name").sort_direction(), None);
        check_row(&apg, table, first.into(), 1);
    }
}
