#![cfg(not(target_arch = "wasm32"))]

use std::{sync::Arc, time::Duration};

use accesskit_consumer::{NodeRef, Tree, TreeChangeHandler};
use fret_a11y::{Accessibility, ActionResult, GraftTarget, accesskit};
use fret_core::{
    InputEvent, KeyCode, KeyStroke, NavDirection, NodeId, PointerButton, PointerId, PseudoState,
    SeatId,
    behaviors::Interaction,
    semantics::{SemanticsActions, SemanticsRole},
    text::TextLayoutCache,
};
use fret_data::{
    UiValue,
    asset::{
        AssetBytes, AssetProvider, AssetStatus, AssetUri, LoadOutcome, PackageRoots, load_blueprint,
    },
};
use fret_test::{FretTester, ddmin};
use fret_ui_assets::BuiltinAssetProvider;

const APP: &str = r#"
@fret(1)
action choose(RowKey) = "choose"

action move() = "move"
action zoom() = "zoom"
extern items: List<skin::MenuItem>
extern orientation: String
extern show_move: Bool
import "@fret-ui/app/components/menu.fret" as skin
import "@fret-ui/app/components/toolbar.fret" as tools_skin
import "@fret-ui/app/themes/dark.fret"
template Main {
    box {
        width: 100%
        height: 100%
        flex-direction: "column"
        gap: 10px
        padding: 24px
        menu_bar &bar {
            key: "bar"
            aria-label: "Commands"
            skin::Menu &commands(part: "entry", trigger_label: "Actions", items: items) {
                on select(item) => emit choose(item)
            }
        }
        skin::ContextMenu &context(label: "Scene", items: items) {
            on select(item) => emit choose(item)
        }
        button &before_tools {
            key: "before_tools"
            value: "Before tools"
        }
        tools_skin::Toolbar(label: "Tools", orientation: orientation) {
            if (show_move) {
                button &move @part(item) {
                    value: "Move"
                    width: 74px
                    height: 30px
                    on click => emit move()
                }
            }
            button &zoom @part(item) {
                value: "Zoom"
                width: 74px
                height: 30px
                on click => emit zoom()
            }
        }
        button &after {
            key: "after"
            value: "After tools"
        }
        radial_menu &dial {
            key: "dial"
            aria-label: "Dial"
            height: 112px
            width: 174px
            box &east @part(item) {
                key: "east"
                aria-label: "East"
                item-key: "east"
                width: 60px
                height: 28px
            }
            box &west @part(item) {
                key: "west"
                aria-label: "West"
                item-key: "west"
                width: 60px
                height: 28px
            }
        }
    }
}
"#;

const STUDIO: &str = r#"
@fret(1)
action choose(RowKey) = "choose"

import "@fret-ui/studio/components/menu_bar.fret"
import "@fret-ui/studio/components/context_menu.fret"
import "@fret-ui/studio/components/tool_strip.fret" as tools_skin
import "@fret-ui/studio/themes/dark.fret"
extern items: List<MenuEntry>
extern menus: List<MenuItem>
extern tools: List<tools_skin::ToolItem>
extern orientation: "horizontal" | "vertical"
action tool(RowKey)
template Main {
    box {
        width: 100%
        height: 100%
        flex-direction: "column"
        gap: 12px
        padding: 22px
        MenuBar &bar(label: "Commands", menus: menus) {
            on select(item) => emit choose(item)
        }
        ContextMenu &context(label: "Scene", items: items) {
            on select(item) => emit choose(item)
            slot target {
                button {
                    value: "Target"
                    width: 88px
                    height: 30px
                }
            }
        }
        button &before_tools {
            key: "before_tools"
            value: "Before tools"
        }
        tools_skin::ToolStrip(label: "Tools", tools: tools, orientation: orientation) {
            on activate(item) => emit tool(item)
        }
        button &after {
            key: "after"
            value: "After tools"
        }
        radial_menu &dial {
            key: "dial"
            aria-label: "Dial"
            height: 112px
            width: 174px
            box {
                flex-direction: "column"
                text &east @part(item) {
                    key: "east"
                    value: "East"
                    aria-label: "East"
                    item-key: "east"
                    width: 60px
                    height: 28px
                }
                text &west @part(item) {
                    key: "west"
                    value: "West"
                    aria-label: "West"
                    item-key: "west"
                    width: 60px
                    height: 28px
                }
            }
        }
    }
}
"#;

const INDEPENDENT: &str = r#"
@fret(1)
action choose(RowKey) = "choose"
extern orientation: String
extern show_move: Bool

template Main {
    box {
        width: 100%
        height: 100%
        flex-direction: "column"
        gap: 12px
        padding: 22px
        menu_bar {
            aria-label: "Commands"
            menu @part(entry) {
                button @part(trigger) {
                    value: "Actions"
                    width: 100px
                    height: 32px
                }
                box @part(content) {
                    aria-label: "Actions"
                    width: 135px
                    flex-direction: "column"
                    box {
                        flex-direction: "column"
                        menu_item @part(entry) {
                            aria-label: "Copy"
                            height: 28px
                            on select => emit choose("copy")
                        }
                        menu_item_checkbox @part(entry) {
                            aria-label: "Snap"
                            height: 28px
                            on click => emit choose("snap")
                            box @part(indicator) {
                                width: 10px
                                height: 10px
                            }
                        }
                        menu_item_radio @part(entry) {
                            group: "scale"
                            aria-label: "Linear"
                            height: 28px
                            default-value: true
                            on click => emit choose("linear")
                            box @part(indicator) {
                                width: 10px
                                height: 10px
                            }
                        }
                        menu_item_radio @part(entry) {
                            group: "scale"
                            aria-label: "Log"
                            height: 28px
                            on click => emit choose("log")
                            box @part(indicator) {
                                width: 10px
                                height: 10px
                            }
                        }
                        menu @part(entry) {
                            text @part(trigger) {
                                value: "More"
                                aria-label: "More"
                                height: 28px
                            }
                            box @part(content) {
                                aria-label: "More"
                                width: 100px
                                box @part(item) {
                                    aria-label: "Nested"
                                    width: 100px
                                    height: 28px
                                    on select => emit choose("nested")
                                }
                            }
                        }
                    }
                }
            }
        }
        context_menu {
            button @part(trigger) {
                value: "Scene"
                width: 88px
                height: 30px
            }
            box @part(content) {
                aria-label: "Scene"
                width: 110px
                box @part(item) {
                    aria-label: "Inspect"
                    height: 28px
                }
            }
        }
        button &before_tools {
            key: "before_tools"
            value: "Before tools"
        }
        toolbar {
            orientation: orientation
            aria-label: "Tools"
            box {
                flex-direction: orientation == "vertical" ? "column" : "row"
                if (show_move) {
                    button @part(item) {
                        value: "Move"
                        width: 74px
                        height: 30px
                    }
                }
                button @part(item) {
                    value: "Zoom"
                    width: 74px
                    height: 30px
                }
            }
        }
        button &after {
            key: "after"
            value: "After tools"
        }
        radial_menu {
            aria-label: "Dial"
            height: 112px
            width: 174px
            box &east @part(item) {
                key: "east"
                aria-label: "East"
                item-key: "east"
                width: 60px
                height: 28px
            }
            box &west @part(item) {
                key: "west"
                aria-label: "West"
                item-key: "west"
                width: 60px
                height: 28px
            }
        }
    }
}
"#;

struct Assets {
    source: Arc<[u8]>,
    builtin: BuiltinAssetProvider,
}

impl AssetProvider for Assets {
    fn package_roots(&self) -> &PackageRoots {
        self.builtin.package_roots()
    }

    fn fetch(&mut self, uri: &str) -> AssetStatus {
        if uri == "family4.fret" {
            AssetStatus::Ready {
                bytes: AssetBytes::Shared(self.source.clone()),
                rev: 1,
            }
        } else {
            self.builtin.fetch(uri)
        }
    }

    fn revision(&self, uri: &str) -> Option<u64> {
        if uri == "family4.fret" {
            Some(1)
        } else {
            self.builtin.revision(uri)
        }
    }
}

fn mount(source: &'static str, orientation: &str) -> FretTester {
    let mut assets = Assets {
        source: Arc::from(source.as_bytes()),
        builtin: BuiltinAssetProvider::default(),
    };
    let LoadOutcome::Ready(blueprint) =
        load_blueprint(&mut assets, &AssetUri::new("family4.fret").unwrap()).unwrap()
    else {
        panic!("fixture did not load");
    };
    if source == APP {
        let diagnostics = blueprint
            .clone()
            .compile(fret_base::CONTROL_TAGS)
            .unwrap()
            .analyze();
        assert!(
            diagnostics.errors.is_empty(),
            "strict menu schema: {:?}",
            diagnostics.errors
        );
    }
    let mut store = fret_data::DataStore::new();
    let command = if source == STUDIO { "command" } else { "item" };
    let record = |id: &str, label: &str, kind: &str, checked: bool| {
        UiValue::Object(Arc::new(
            [
                ("id".into(), id.into()),
                ("label".into(), label.into()),
                ("kind".into(), kind.into()),
                (
                    "default_checked".into(),
                    if kind == command {
                        UiValue::Null
                    } else {
                        checked.into()
                    },
                ),
            ]
            .into_iter()
            .collect(),
        ))
    };
    let submenu = UiValue::Object(Arc::new(
        [
            ("id".into(), "more".into()),
            ("label".into(), "More".into()),
            (
                "items".into(),
                UiValue::List(vec![record("nested", "Nested", command, false)].into()),
            ),
        ]
        .into_iter()
        .collect(),
    ));
    let items = UiValue::List(
        vec![
            record("copy", "Copy", command, false),
            record("snap", "Snap", "checkbox", false),
            record("linear", "Linear", "radio", true),
            record("log", "Log", "radio", false),
            submenu,
        ]
        .into(),
    );
    let menu = UiValue::Object(Arc::new(
        [
            ("id".into(), "actions".into()),
            ("label".into(), "Actions".into()),
            ("items".into(), items.clone()),
        ]
        .into_iter()
        .collect(),
    ));
    for (key, value) in [
        ("items", items),
        ("menus", UiValue::List(vec![menu].into())),
        ("tools", tools(true)),
        ("orientation", orientation.into()),
        ("show_move", true.into()),
    ] {
        let path = store.path(key);
        assert!(store.set(path, value));
    }
    let mut ui = FretTester::mount_with_store(
        blueprint,
        "Main",
        (620.0, 430.0),
        fret_base::CONTROL_TAGS,
        store,
    )
    .unwrap();
    ui.pump(Duration::ZERO).unwrap();
    ui
}

fn tools(show_move: bool) -> UiValue {
    UiValue::List(
        [("move", "Move"), ("zoom", "Zoom")]
            .into_iter()
            .filter(|(id, _)| show_move || *id != "move")
            .map(|(id, label)| {
                UiValue::Object(Arc::new(
                    [("id".into(), id.into()), ("label".into(), label.into())]
                        .into_iter()
                        .collect(),
                ))
            })
            .collect::<Vec<_>>()
            .into(),
    )
}

#[derive(Default)]
struct Observer {
    removed: usize,
}

impl TreeChangeHandler for Observer {
    fn node_added(&mut self, _: &NodeRef) {}
    fn node_updated(&mut self, _: &NodeRef, _: &NodeRef) {}
    fn node_removed(&mut self, _: &NodeRef) {
        self.removed += 1;
    }
    fn focus_moved(&mut self, _: Option<&NodeRef>, _: Option<&NodeRef>) {}
}

fn updates(
    ui: &FretTester,
    bridge: &mut Accessibility,
    text: &mut TextLayoutCache,
) -> Vec<accesskit::TreeUpdate> {
    bridge.update(
        &ui.tree,
        ui.root(),
        text,
        GraftTarget {
            tree_id: accesskit::TreeId::ROOT,
            scale: 1.0,
        },
    )
}

fn find(ui: &FretTester, role: SemanticsRole, label: &str) -> Option<NodeId> {
    ui.mounted()?.live_nodes().find(|&node| {
        ui.tree
            .can_interact_in(ui.root(), node, Interaction::Restore)
            && ui.tree.semantic_node(node).is_some_and(|semantic| {
                semantic.role == role && semantic.label.as_deref() == Some(label)
            })
    })
}

fn access(ui: &FretTester, node: NodeId) -> accesskit::NodeId {
    accesskit::NodeId(ui.tree.semantics_id(node))
}

fn key(ui: &mut FretTester, code: KeyCode) {
    ui.dispatch(InputEvent::KeyDown {
        stroke: KeyStroke::logical(code, Default::default()),
        repeat: false,
    });
}

fn click(ui: &mut FretTester, bridge: &Accessibility, target: NodeId) -> bool {
    let root = ui.root();
    let target = access(ui, target);
    let action = accesskit::ActionRequest {
        target_tree: accesskit::TreeId::ROOT,
        target_node: target,
        action: accesskit::Action::Click,
        data: None,
    };
    let ActionResult::Widget(request) = bridge.action(&mut ui.tree, action) else {
        return false;
    };
    ui.base
        .dispatch_semantic(&mut ui.tree, &mut ui.store, root, SeatId::PRIMARY, request)
        .is_some()
}

#[derive(Clone, Copy, Debug)]
enum UiOp {
    Open,
    Toggle,
    Radio,
    Submenu,
    Select,
    Escape,
    Radial,
    Context,
    Toolbar,
    RemoveTabStop,
}

fn replay_consumer(
    ui: &FretTester,
    bridge: &mut Accessibility,
    text: &mut TextLayoutCache,
    consumer: &mut Tree,
    observer: &mut Observer,
) {
    for update in updates(ui, bridge, text) {
        consumer.update_and_process_changes(update, observer);
    }
}

fn center(ui: &FretTester, node: NodeId) -> [f32; 2] {
    let rect = ui.tree.visual_bounds(node).unwrap();
    [rect.x + rect.width / 2.0, rect.y + rect.height / 2.0]
}

#[test]
fn official_menubar_drag_selects_checkables_and_emits_one_authored_callback() {
    for source in [APP, STUDIO] {
        for (role, label, argument) in [
            (SemanticsRole::MenuItemCheckBox, "Snap", "snap"),
            (SemanticsRole::MenuItemRadio, "Log", "log"),
        ] {
            let mut ui = mount(source, "horizontal");
            let launcher = find(&ui, SemanticsRole::MenuItem, "Actions").unwrap();
            let id = PointerId::Mouse;
            let button = PointerButton::Primary;
            ui.dispatch(InputEvent::PointerDown {
                id,
                button,
                point: center(&ui, launcher),
            });
            ui.pump(Duration::from_millis(160)).unwrap();
            let item = find(&ui, role, label).unwrap();
            let point = center(&ui, item);
            ui.dispatch(InputEvent::PointerMove {
                id,
                point,
                delta: [0.0; 2],
            });
            ui.dispatch(InputEvent::PointerUp { id, button, point });
            ui.pump(Duration::from_millis(160)).unwrap();
            let control = ui.base.control(item).unwrap();
            assert_eq!(
                ui.base.state(control).unwrap().accepted_value(),
                &UiValue::Bool(true)
            );
            let actions = ui.take_output().actions;
            assert_eq!(actions.iter().filter(|action| matches!(action,
                fret_core::UiAction::Trigger { action, payload: Some(payload), .. }
                if ui.store.action_interner().resolve(*action) == Some("choose") && payload.as_str() == Some(argument))).count(), 1);
        }
    }
}

#[test]
fn app_context_menu_preserves_one_custom_button_tab_stop() {
    const CUSTOM: &str = r#"
    @fret(1)

    import "@fret-ui/app/components/menu.fret" as skin
    import "@fret-ui/app/themes/dark.fret"
    extern items: List<skin::MenuItem>
    template Main {
        box {
            flex-direction: "column"
            button &before {
                key: "before"
                value: "Before"
            }
            skin::ContextMenu(label: "Scene", items: items) {
                button &custom {
                    key: "custom"
                    value: "Custom"
                    width: 110px
                    height: 32px
                }
            }
            button &after {
                key: "after"
                value: "After"
            }
        }
    }
    "#;
    let mut ui = mount(CUSTOM, "horizontal");
    let root = ui.root();
    let [before, custom, after] =
        ["before", "custom", "after"].map(|key| ui.tree.find_by_key(root, key).unwrap());
    assert!(ui.tree.set_focus_in(root, before));
    key(&mut ui, KeyCode::Tab);
    assert_eq!(ui.tree.focused(), Some(custom));
    key(&mut ui, KeyCode::Tab);
    assert_eq!(ui.tree.focused(), Some(after));
    assert!(ui.tree.set_focus_in(root, custom));
    key(&mut ui, KeyCode::ContextMenu);
    ui.pump(Duration::from_millis(160)).unwrap();
    assert!(find(&ui, SemanticsRole::Menu, "Scene").is_some());
    key(&mut ui, KeyCode::Escape);
    ui.pump(Duration::from_millis(160)).unwrap();
    assert_eq!(ui.tree.focused(), Some(custom));
}

fn replay(source: &'static str, orientation: &str, ops: &[UiOp]) -> Result<(), &'static str> {
    let mut ui = mount(source, orientation);
    let mut bridge = Accessibility::default();
    let mut text = TextLayoutCache::new();
    let mut observer = Observer::default();
    bridge.set_active(true);
    let initial = updates(&ui, &mut bridge, &mut text).pop().unwrap();
    let mut consumer = Tree::new(initial, true);
    let launcher =
        find(&ui, SemanticsRole::MenuItem, "Actions").ok_or("missing composite trigger")?;
    let bar = find(&ui, SemanticsRole::MenuBar, "Commands").ok_or("missing menubar")?;
    let toolbar = find(&ui, SemanticsRole::Toolbar, "Tools").ok_or("missing toolbar")?;
    for (node, role) in [
        (bar, accesskit::Role::MenuBar),
        (toolbar, accesskit::Role::Toolbar),
        (launcher, accesskit::Role::MenuItem),
    ] {
        if consumer
            .state()
            .node_by_tree_local_id(access(&ui, node), accesskit::TreeId::ROOT)
            .map(|node| node.role())
            != Some(role)
        {
            return Err("consumer role drift");
        }
    }
    let mut checked = false;
    let mut logged = false;
    let mut menu_open = false;
    let mut show_move = true;
    for op in ops {
        let root = ui.root();
        if matches!(
            op,
            UiOp::Open | UiOp::Toggle | UiOp::Radio | UiOp::Submenu | UiOp::Select
        ) && !menu_open
        {
            if !click(&mut ui, &bridge, launcher) {
                return Err("Activate did not open the menu");
            }
            ui.pump(Duration::from_millis(160)).unwrap();
            replay_consumer(&ui, &mut bridge, &mut text, &mut consumer, &mut observer);
            menu_open = true;
        }
        if matches!(
            op,
            UiOp::Context | UiOp::Toolbar | UiOp::RemoveTabStop | UiOp::Radial
        ) && menu_open
        {
            key(&mut ui, KeyCode::Escape);
            ui.pump(Duration::from_millis(160)).unwrap();
            menu_open = false;
        }
        match op {
            UiOp::Open => {}
            UiOp::Toggle => {
                let node = find(&ui, SemanticsRole::MenuItemCheckBox, "Snap")
                    .ok_or("missing checkbox during activation")?;
                if !click(&mut ui, &bridge, node) {
                    return Err("checkbox rejected Activate");
                }
                checked = !checked;
            }
            UiOp::Radio => {
                let node = find(&ui, SemanticsRole::MenuItemRadio, "Log")
                    .ok_or("missing radio during activation")?;
                if !click(&mut ui, &bridge, node) {
                    return Err("radio rejected Activate");
                }
                logged = true;
            }
            UiOp::Submenu => {
                let trigger =
                    find(&ui, SemanticsRole::MenuItem, "More").ok_or("missing submenu trigger")?;
                if !click(&mut ui, &bridge, trigger) {
                    return Err("submenu rejected Activate");
                }
                ui.pump(Duration::from_millis(160)).unwrap();
                replay_consumer(&ui, &mut bridge, &mut text, &mut consumer, &mut observer);
                let nested = find(&ui, SemanticsRole::MenuItem, "Nested")
                    .ok_or("submenu did not present its leaf")?;
                if consumer
                    .state()
                    .node_by_tree_local_id(access(&ui, nested), accesskit::TreeId::ROOT)
                    .map(|node| node.role())
                    != Some(accesskit::Role::MenuItem)
                {
                    return Err("submenu leaf missing from consumer");
                }
                key(&mut ui, KeyCode::Escape);
            }
            UiOp::Select => {
                let copy = find(&ui, SemanticsRole::MenuItem, "Copy")
                    .ok_or("missing leaf during selection")?;
                if !click(&mut ui, &bridge, copy) {
                    return Err("plain item rejected Activate");
                }
                menu_open = false;
            }
            UiOp::Escape => {
                key(&mut ui, KeyCode::Escape);
                menu_open = false;
            }
            UiOp::Radial => {
                let dial = find(&ui, SemanticsRole::Menu, "Dial").ok_or("missing radial")?;
                let id = ui.base.control(dial).unwrap();
                let east = ui.tree.find_by_key(root, "east").unwrap();
                let west = ui.tree.find_by_key(root, "west").unwrap();
                if ui
                    .base
                    .aim_radial_menu(&mut ui.tree, root, SeatId::PRIMARY, id, [1.0, 0.0], 0.1)
                    != Some(east)
                {
                    return Err("radial aim did not resolve the east sector");
                }
                if !click(&mut ui, &bridge, west)
                    || ui.base.state(id).unwrap().accepted_value().as_str() != Some("west")
                {
                    return Err("explicit AccessKit sector lost to a stale aim");
                }
            }
            UiOp::Context => {
                let scene = ui
                    .mounted()
                    .unwrap()
                    .live_nodes()
                    .find(|&node| {
                        ui.tree.semantic_action_allowed(
                            root,
                            node,
                            SemanticsActions::SHOW_CONTEXT_MENU,
                        ) && ui
                            .tree
                            .semantic_node(node)
                            .is_some_and(|semantic| semantic.label.as_deref() == Some("Scene"))
                    })
                    .ok_or("missing context trigger")?;
                let request = fret_core::semantics::SemanticActionRequest::new(
                    &ui.tree,
                    scene,
                    SemanticsActions::SHOW_CONTEXT_MENU,
                    None,
                );
                if !ui.base.show_context_menu(
                    &mut ui.tree,
                    &mut ui.store,
                    root,
                    SeatId::PRIMARY,
                    request,
                ) {
                    return Err("ShowContextMenu was not routed");
                }
                ui.pump(Duration::from_millis(140)).unwrap();
                let panel = find(&ui, SemanticsRole::Menu, "Scene")
                    .ok_or("ShowContextMenu did not present a panel")?;
                replay_consumer(&ui, &mut bridge, &mut text, &mut consumer, &mut observer);
                if consumer
                    .state()
                    .node_by_tree_local_id(access(&ui, panel), accesskit::TreeId::ROOT)
                    .map(|node| node.role())
                    != Some(accesskit::Role::Menu)
                {
                    return Err("open context menu missing from consumer");
                }
                key(&mut ui, KeyCode::Escape);
                ui.pump(Duration::from_millis(160)).unwrap();
                replay_consumer(&ui, &mut bridge, &mut text, &mut consumer, &mut observer);
                if consumer
                    .state()
                    .node_by_tree_local_id(access(&ui, panel), accesskit::TreeId::ROOT)
                    .is_some()
                {
                    return Err("closed context menu remained in consumer");
                }
            }
            UiOp::Toolbar | UiOp::RemoveTabStop => {
                if !show_move {
                    let path = ui.store.path("show_move");
                    assert!(ui.store.set(path, true.into()));
                    let path = ui.store.path("tools");
                    assert!(ui.store.set(path, tools(true)));
                    ui.pump(Duration::ZERO).unwrap();
                    show_move = true;
                }
                let first =
                    find(&ui, SemanticsRole::Button, "Move").ok_or("missing toolbar member")?;
                let second =
                    find(&ui, SemanticsRole::Button, "Zoom").ok_or("missing toolbar member")?;
                if !ui.tree.set_focus_in(root, first) {
                    return Err("toolbar could not focus");
                }
                if matches!(op, UiOp::RemoveTabStop) {
                    let path = ui.store.path("show_move");
                    assert!(ui.store.set(path, false.into()));
                    let path = ui.store.path("tools");
                    assert!(ui.store.set(path, tools(false)));
                    ui.pump(Duration::ZERO).unwrap();
                    show_move = false;
                    if ui.tree.focused() != Some(second) {
                        return Err("toolbar did not recover a removed tab stop");
                    }
                } else {
                    let direction = if orientation == "vertical" {
                        NavDirection::Down
                    } else {
                        NavDirection::Right
                    };
                    key(&mut ui, KeyCode::Arrow(direction));
                    if ui.tree.focused() != Some(second) {
                        return Err("toolbar did not rove");
                    }
                }
                if !ui.tree.set_focus_in(
                    root,
                    ui.tree
                        .find_by_key(root, "before_tools")
                        .ok_or("missing sentinel before toolbar")?,
                ) {
                    return Err("could not focus before toolbar");
                }
                key(&mut ui, KeyCode::Tab);
                if ui.tree.focused() != Some(second) {
                    return Err("Tab did not enter the remembered toolbar stop");
                }
                key(&mut ui, KeyCode::Tab);
                if ui.tree.focused()
                    != Some(
                        ui.tree
                            .find_by_key(root, "after")
                            .ok_or("missing sentinel after toolbar")?,
                    )
                {
                    return Err("toolbar exposed more than one tab stop");
                }
            }
        }
        ui.pump(Duration::from_millis(160)).unwrap();
        replay_consumer(&ui, &mut bridge, &mut text, &mut consumer, &mut observer);
        let copy = find(&ui, SemanticsRole::MenuItem, "Copy");
        if copy.is_some() != menu_open {
            return Err("menu presentation did not match open state");
        }
        if menu_open {
            let copy = copy.ok_or("missing plain item")?;
            if consumer
                .state()
                .node_by_tree_local_id(access(&ui, copy), accesskit::TreeId::ROOT)
                .map(|node| node.role())
                != Some(accesskit::Role::MenuItem)
            {
                return Err("missing consumer leaf");
            }
            for (role, label, expected) in [
                (SemanticsRole::MenuItemCheckBox, "Snap", checked),
                (SemanticsRole::MenuItemRadio, "Linear", !logged),
                (SemanticsRole::MenuItemRadio, "Log", logged),
            ] {
                let entry = find(&ui, role, label).ok_or("missing checkable entry")?;
                let control = ui.base.control(entry).unwrap();
                let indicator = ui
                    .base
                    .state(control)
                    .unwrap()
                    .parts()
                    .iter()
                    .find(|part| part.owner.part.0 == "indicator")
                    .ok_or("missing projected indicator")?
                    .node;
                if ui
                    .tree
                    .pseudo_state(indicator)
                    .contains(PseudoState::CHECKED)
                    != expected
                    || consumer
                        .state()
                        .node_by_tree_local_id(access(&ui, entry), accesskit::TreeId::ROOT)
                        .and_then(|node| node.toggled())
                        != Some(if expected {
                            accesskit::Toggled::True
                        } else {
                            accesskit::Toggled::False
                        })
                {
                    return Err("indicator and consumer checked state differ");
                }
            }
        }
    }
    Ok(())
}

#[test]
fn official_and_independent_skins_replay_family_controls_in_a_live_accesskit_consumer() {
    let sequence = [
        UiOp::Radial,
        UiOp::Toolbar,
        UiOp::RemoveTabStop,
        UiOp::Context,
        UiOp::Open,
        UiOp::Toggle,
        UiOp::Radio,
        UiOp::Submenu,
        UiOp::Select,
        UiOp::Escape,
        UiOp::Open,
    ];
    for (skin, source) in [
        ("App", APP),
        ("Studio", STUDIO),
        ("Independent", INDEPENDENT),
    ] {
        for orientation in ["horizontal", "vertical"] {
            let mut seed = 129_u32;
            for round in 0..5 {
                let mut ops = sequence.to_vec();
                if round != 0 {
                    for index in (1..ops.len()).rev() {
                        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                        ops.swap(index, seed as usize % (index + 1));
                    }
                }
                if let Err(issue) = replay(source, orientation, &ops) {
                    let minimal = ddmin(&ops, |ops| replay(source, orientation, ops) == Err(issue));
                    panic!("{skin} {orientation}: {issue}: {minimal:?}");
                }
            }
        }
    }
}

#[test]
fn studio_context_menu_respects_disabled_single_tab_stop_and_default_target_contrast() {
    const STUDIO_CUSTOM: &str = r#"
    @fret(1)
    import "@fret-ui/studio/components/context_menu.fret" as skin
    import "@fret-ui/studio/themes/dark.fret"
    template Main {
        box {
            flex-direction: "column"
            gap: 8px
            button &before { key: "before"; value: "Before" }
            skin::ContextMenu(label: "Active Scene", items: [{ id: "save", label: "Save" }]) {
                slot target {
                    button &custom { key: "custom"; value: "Custom"; width: 110px; height: 28px }
                }
            }
            skin::ContextMenu(label: "Disabled Scene", disabled: true, items: [{ id: "save", label: "Save" }]) {
                slot target {
                    button &blocked { key: "blocked"; value: "Blocked"; width: 110px; height: 28px }
                }
            }
            skin::ContextMenu(label: "Default Target", items: [{ id: "save", label: "Save" }])
            button &after { key: "after"; value: "After" }
        }
    }
    "#;
    let mut ui = mount(STUDIO_CUSTOM, "horizontal");
    let root = ui.root();
    let [before, custom, blocked, after] = ["before", "custom", "blocked", "after"]
        .map(|name| ui.tree.find_by_key(root, name).unwrap());
    assert!(ui.tree.set_focus_in(root, before));
    key(&mut ui, KeyCode::Tab);
    assert_eq!(ui.tree.focused(), Some(custom));
    // Disabled ContextMenu subtree is skipped by Tab and blocks right-click opening.
    let blocked_pt = center(&ui, blocked);
    ui.dispatch(InputEvent::PointerDown {
        id: PointerId::Mouse,
        button: PointerButton::Secondary,
        point: blocked_pt,
    });
    ui.dispatch(InputEvent::PointerUp {
        id: PointerId::Mouse,
        button: PointerButton::Secondary,
        point: blocked_pt,
    });
    ui.pump(Duration::from_millis(160)).unwrap();
    assert!(
        find(&ui, SemanticsRole::Menu, "Disabled Scene").is_none(),
        "disabled Studio ContextMenu must not open"
    );
    key(&mut ui, KeyCode::Tab);
    let default_target = ui
        .tree
        .focused()
        .expect("default target should be focusable");
    assert_ne!(default_target, blocked);
    assert_ne!(default_target, after);
    let default_text = ui
        .tree
        .children(default_target)
        .iter()
        .copied()
        .find(|&child| matches!(ui.tree.kind(child), Some(fret_core::NodeKind::Text(_))))
        .expect("default target text node");
    let ink = ui.tree.style(default_text).unwrap().text_color;
    assert!(
        ink.r > 0.6 && ink.g > 0.6 && ink.b > 0.6,
        "Studio dark default context target ink should be bright primary text, got {ink:?}"
    );
    key(&mut ui, KeyCode::Tab);
    assert_eq!(ui.tree.focused(), Some(after));

    assert!(ui.tree.set_focus_in(root, custom));
    key(&mut ui, KeyCode::ContextMenu);
    ui.pump(Duration::from_millis(160)).unwrap();
    assert!(find(&ui, SemanticsRole::Menu, "Active Scene").is_some());
    key(&mut ui, KeyCode::Escape);
    ui.pump(Duration::from_millis(160)).unwrap();
    assert_eq!(ui.tree.focused(), Some(custom));
}

#[test]
fn app_and_studio_long_menus_scroll_within_viewport_and_support_65_items_and_nested_submenus() {
    const LONG_APP_AND_STUDIO: &str = r#"
    @fret(1)
    import "@fret-ui/app/components/menu.fret" as app_skin
    import "@fret-ui/studio/components/context_menu.fret" as studio_skin
    import "@fret-ui/app/themes/dark.fret"
    extern app_items: List<app_skin::MenuItem>
    extern studio_items: List<studio_skin::MenuEntry>
    template Main {
        box {
            width: 100%
            height: 100%
            flex-direction: "row"
            gap: 20px
            padding: 12px
            app_skin::Menu(trigger_label: "App Menu", items: app_items)
            studio_skin::ContextMenu(label: "Studio Menu", items: studio_items) {
                slot trigger { text("Studio Menu") }
            }
        }
    }
    "#;
    let mut assets = Assets {
        source: Arc::from(LONG_APP_AND_STUDIO.as_bytes()),
        builtin: BuiltinAssetProvider::default(),
    };
    let LoadOutcome::Ready(blueprint) =
        load_blueprint(&mut assets, &AssetUri::new("family4.fret").unwrap()).unwrap()
    else {
        panic!("expected ready blueprint");
    };
    let mut store = fret_data::DataStore::new();
    let app_items: Vec<UiValue> = std::iter::once(UiValue::Object(Arc::new(
        [
            ("id".into(), "sec".into()),
            ("label".into(), "Section".into()),
            ("kind".into(), "heading".into()),
        ]
        .into_iter()
        .collect(),
    )))
    .chain(std::iter::once(UiValue::Object(Arc::new(
        [
            ("id".into(), "l1".into()),
            ("label".into(), "Level 1".into()),
            (
                "items".into(),
                UiValue::List(
                    vec![UiValue::Object(Arc::new(
                        [
                            ("id".into(), "l2".into()),
                            ("label".into(), "Level 2".into()),
                            (
                                "items".into(),
                                UiValue::List(
                                    vec![UiValue::Object(Arc::new(
                                        [
                                            ("id".into(), "l3".into()),
                                            ("label".into(), "Level 3 Leaf".into()),
                                            ("variant".into(), "destructive".into()),
                                        ]
                                        .into_iter()
                                        .collect(),
                                    ))]
                                    .into(),
                                ),
                            ),
                        ]
                        .into_iter()
                        .collect(),
                    ))]
                    .into(),
                ),
            ),
        ]
        .into_iter()
        .collect(),
    ))))
    .chain((0..28).map(|i| {
        UiValue::Object(Arc::new(
            [
                ("id".into(), format!("a-{i}").into()),
                ("label".into(), format!("App Row {i}").into()),
            ]
            .into_iter()
            .collect(),
        ))
    }))
    .collect();
    let studio_items: Vec<UiValue> = std::iter::once(UiValue::Object(Arc::new(
        [
            ("id".into(), "h0".into()),
            ("label".into(), "Group".into()),
            ("kind".into(), "heading".into()),
        ]
        .into_iter()
        .collect(),
    )))
    .chain(std::iter::once(UiValue::Object(Arc::new(
        [
            ("id".into(), "r0".into()),
            ("label".into(), "Wireframe".into()),
            ("kind".into(), "radio".into()),
            ("group".into(), "shade".into()),
            ("checked".into(), true.into()),
        ]
        .into_iter()
        .collect(),
    ))))
    .chain(std::iter::once(UiValue::Object(Arc::new(
        [
            ("id".into(), "d0".into()),
            ("label".into(), "Delete Asset".into()),
            ("variant".into(), "destructive".into()),
        ]
        .into_iter()
        .collect(),
    ))))
    .chain((0..65).map(|i| {
        UiValue::Object(Arc::new(
            [
                ("id".into(), format!("s-{i}").into()),
                ("label".into(), format!("Studio Entry {i}").into()),
            ]
            .into_iter()
            .collect(),
        ))
    }))
    .collect();
    let p1 = store.path("app_items");
    assert!(store.set(p1, UiValue::List(app_items.into())));
    let p2 = store.path("studio_items");
    assert!(store.set(p2, UiValue::List(studio_items.into())));

    let mut ui = FretTester::mount_with_store(
        blueprint,
        "Main",
        (480.0, 220.0),
        fret_base::CONTROL_TAGS,
        store,
    )
    .unwrap();
    ui.pump(Duration::ZERO).unwrap();

    // Open App Menu: verify clamped height + vertical scroll + 3-level nested submenu + :open parent
    let app_trigger = find(&ui, SemanticsRole::Button, "App Menu").unwrap();
    let app_pt = center(&ui, app_trigger);
    ui.dispatch(InputEvent::PointerDown {
        id: PointerId::Mouse,
        button: PointerButton::Primary,
        point: app_pt,
    });
    ui.dispatch(InputEvent::PointerUp {
        id: PointerId::Mouse,
        button: PointerButton::Primary,
        point: app_pt,
    });
    ui.pump(Duration::from_millis(160)).unwrap();
    let app_panel = find(&ui, SemanticsRole::Menu, "App Menu").unwrap();
    let app_bounds = ui.tree.visual_bounds(app_panel).unwrap();
    assert!(
        app_bounds.height <= 220.0,
        "App menu panel must fit within short viewport, got {app_bounds:?}"
    );
    let app_limit = ui.tree.scroll_limit(app_panel);
    assert!(
        app_limit[1] > 0.0,
        "Long App menu must scroll vertically, got limit={app_limit:?}"
    );
    let l1 = find(&ui, SemanticsRole::MenuItem, "Level 1").unwrap();
    let app_row0 = find(&ui, SemanticsRole::MenuItem, "App Row 0").unwrap();
    let l1_w = ui.tree.visual_bounds(l1).unwrap().width;
    let row0_w = ui.tree.visual_bounds(app_row0).unwrap().width;
    assert!(
        (l1_w - row0_w).abs() < 1.0,
        "App submenu trigger row must stretch to match sibling option width ({l1_w} vs {row0_w})"
    );
    assert!(ui.tree.set_focus_in(ui.root(), l1));
    key(&mut ui, KeyCode::Arrow(NavDirection::Right));
    ui.pump(Duration::from_millis(160)).unwrap();
    assert!(
        ui.tree.pseudo_state(l1).contains(PseudoState::OPEN),
        "Open App submenu trigger must carry :open"
    );
    let l2 = find(&ui, SemanticsRole::MenuItem, "Level 2").unwrap();
    key(&mut ui, KeyCode::Arrow(NavDirection::Right));
    ui.pump(Duration::from_millis(160)).unwrap();
    assert!(ui.tree.pseudo_state(l2).contains(PseudoState::OPEN));
    assert!(
        find(&ui, SemanticsRole::MenuItem, "Level 3 Leaf").is_some(),
        "App 3-level nested item must mount as a live menu item"
    );
    key(&mut ui, KeyCode::Escape);
    key(&mut ui, KeyCode::Escape);
    key(&mut ui, KeyCode::Escape);
    ui.pump(Duration::from_millis(200)).unwrap();

    // Open Studio Menu: verify 65+ items mount, scroll within viewport, radio dot stroke_width == 0
    let studio_trigger = find(&ui, SemanticsRole::Button, "Studio Menu").unwrap();
    let st_pt = center(&ui, studio_trigger);
    ui.dispatch(InputEvent::PointerDown {
        id: PointerId::Mouse,
        button: PointerButton::Primary,
        point: st_pt,
    });
    ui.dispatch(InputEvent::PointerUp {
        id: PointerId::Mouse,
        button: PointerButton::Primary,
        point: st_pt,
    });
    ui.pump(Duration::from_millis(160)).unwrap();
    let studio_panel = find(&ui, SemanticsRole::Menu, "Studio Menu").unwrap();
    let st_bounds = ui.tree.visual_bounds(studio_panel).unwrap();
    assert!(
        st_bounds.height <= 220.0,
        "Studio menu panel must fit within short viewport, got {st_bounds:?}"
    );
    let st_limit = ui.tree.scroll_limit(studio_panel);
    assert!(
        st_limit[1] > 0.0,
        "Long Studio menu must scroll vertically, got limit={st_limit:?}"
    );
    assert!(
        find(&ui, SemanticsRole::MenuItem, "Studio Entry 64").is_some(),
        "Studio menu must mount 65+ items without a 64-item cap"
    );
    let radio = find(&ui, SemanticsRole::MenuItemRadio, "Wireframe")
        .expect("Studio kind: radio must create MenuItemRadio");
    let has_filled_radio_dot = ui.mounted().unwrap().live_nodes().any(|node| {
        std::iter::successors(Some(node), |&n| ui.tree.parent(n)).any(|ancestor| ancestor == radio)
            && matches!(
                ui.tree.kind(node),
                Some(fret_core::NodeKind::Icon(icon))
                    if icon.paths().iter().any(|path| path.style == fret_render::IconStyle::Fill)
            )
    });
    assert!(
        has_filled_radio_dot,
        "Studio MenuItemRadio indicator must render as a filled dot (stroke_width == 0.0)"
    );
}

#[test]
fn studio_menubar_sibling_switch_projects_instant_group_attribute() {
    const BAR: &str = r#"
    @fret(1)
    import "@fret-ui/studio/components/menu_bar.fret"
    import "@fret-ui/studio/components/context_menu.fret"
    import "@fret-ui/studio/themes/dark.fret"
    template Main {
        box {
            width: 100%
            height: 100%
            MenuBar(menus: [
                { id: "file", label: "File", items: [{ id: "save", label: "Save" }] },
                { id: "edit", label: "Edit", items: [{ id: "undo", label: "Undo" }] },
            ])
        }
    }
    "#;
    let mut ui = mount(BAR, "horizontal");
    let file = find(&ui, SemanticsRole::MenuItem, "File").unwrap();
    let edit = find(&ui, SemanticsRole::MenuItem, "Edit").unwrap();
    let fp = center(&ui, file);
    ui.dispatch(InputEvent::PointerDown {
        id: PointerId::Mouse,
        button: PointerButton::Primary,
        point: fp,
    });
    ui.dispatch(InputEvent::PointerUp {
        id: PointerId::Mouse,
        button: PointerButton::Primary,
        point: fp,
    });
    ui.pump(Duration::from_millis(160)).unwrap();
    assert!(find(&ui, SemanticsRole::Menu, "File").is_some());

    let ep = center(&ui, edit);
    ui.dispatch(InputEvent::PointerMove {
        id: PointerId::Mouse,
        point: ep,
        delta: [0.0; 2],
    });
    ui.pump(Duration::from_millis(32)).unwrap();
    let edit_panel = find(&ui, SemanticsRole::Menu, "Edit").unwrap();
    assert_eq!(
        ui.tree.state_attr(edit_panel, "data-instant"),
        Some("group"),
        "Instant MenuBar sibling switch must project data-instant=group"
    );
}
