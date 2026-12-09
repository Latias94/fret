#![cfg(not(target_arch = "wasm32"))]

use std::{sync::Arc, time::Duration};

use accesskit_consumer::{NodeRef, Tree, TreeChangeHandler};
use fret_a11y::{
    Accessibility, ActionResult, GraftTarget,
    accesskit::{Action, ActionRequest, NodeId as AccessId, Role, Toggled, TreeId},
};
use fret_base::{WriteOutcome, WriteRejection};
use fret_core::{
    EditMode, EditPhase, InputEvent, KeyCode, KeyStroke, Modifiers, NavDirection, NodeId,
    PointerButton, PointerId, PseudoState, SeatId, UiAction, input::PointerPhase,
    text::TextLayoutCache,
};
use fret_data::{
    DataStore, UiValue,
    asset::{
        AssetBytes, AssetProvider, AssetUri, CompositeAssetProvider, LoadOutcome,
        MemoryAssetProvider, load_blueprint,
    },
};
use fret_test::{Finder, FretTester, ddmin};
use fret_ui_assets::BuiltinAssetProvider;

const OFFICIAL: &str = r##"
@fret(1)

import "@fret-ui/app/themes/light.fret"
import "@fret-ui/app/components/accordion.fret"
import "@fret-ui/app/components/button.fret"
import "@fret-ui/app/components/checkbox.fret"
import "@fret-ui/app/components/checkbox_group.fret"
import "@fret-ui/app/components/command_palette.fret"
import "@fret-ui/app/components/radio_group.fret"
import "@fret-ui/app/components/switch.fret"
import "@fret-ui/app/components/select.fret"
import "@fret-ui/app/components/tabs.fret"
import "@fret-ui/app/components/toggle.fret"

import "@fret-ui/studio/components/dock_tab_bar.fret" as dock
import "@fret-ui/studio/components/icon_button.fret" as icon
import "@fret-ui/studio/components/inspector_section.fret" as inspector
import "@fret-ui/stories/app/_command_palette.fret" as gallery
extern accordion_rows: List<AccordionItem>
extern tab_rows: List<TabItem>
extern choices: List<ChoiceItem>
extern dock_rows: List<dock::DockTab>
extern enabled: Bool
extern palette_open: Bool = "test.palette_open"
action palette_dismiss() = "test.palette.dismiss"
template PaletteGalleryTest {
    gallery::GalleryCommandPalette(show_trigger: true)
}
template WritablePalette {
    param inout visible: Bool
    CommandPalette(open <=> visible, show_close: true) {
        on dismiss => emit palette_dismiss()
    }
}
template PaletteHostTest {
    WritablePalette(visible <=> palette_open)
}
template PaletteLocalTest {
    state local_open: Bool = false
    WritablePalette(visible <=> local_open)
}
template StudioTest {
    box @theme(apply: inspector_audit) {
        width: 320px
        flex-direction: "column"
        gap: 8px
        button &before {
            key: "before"
            value: "Before"
            height: 24px
        }
        dock::DockTabBar(tabs: dock_rows, active <=> tab_selection) {
            on close(request) => emit close(request)
        }
        button &after {
            key: "after"
            value: "After"
            height: 24px
        }
        toolbar {
            icon::IconButton(part: "item", label: "Save", icon: "m0 0 8 8") {
                on activate => emit press_payload("studio")
            }
        }
        inspector::InspectorSection(label: "Inspector", default_expanded: true) {
            text {
                value: "Content"
            }
        }
    }
}
theme inspector_audit {
    import "@fret-ui/studio/themes/dark.fret"
    export style (.studio-panel-header) {
        padding-start: 9px
    }
    export style (.studio-inspector-body) {
        padding-top: 13px
    }
}
template ControlledTest {
    box {
        flex-direction: "column"
        width: 320px
        Accordion(items: accordion_rows, expanded: accordion_value, reveal_duration: 0) {
            on toggle(value) => emit select(value)
        }
        Button(part: "item", label: "Save", disabled: blocked) {
            on activate => emit (button_action)("save")
        }
    }
}
template AutomaticTest {
    tabs &automatic {
        value: tab_selection
        on change(value) => emit select(value)
        box @part(strip) {
            box &tab_a @part(tab) {
                key: "tab_a"
                item-key: "a"
                width: 80px
                height: 24px
                on click => emit close("a")
            }
            box &tab_b @part(tab) {
                key: "tab_b"
                item-key: "b"
                width: 80px
                height: 24px
            }
            box &tab_c @part(tab) {
                key: "tab_c"
                item-key: "c"
                width: 80px
                height: 24px
                forward-focus: "#destination"
                on click => emit close("c")
                button &destination {
                    key: "destination"
                    value: "Destination"
                    width: 80px
                    height: 24px
                }
            }
        }
    }
}
template TabsTest {
    box {
        width: 320px
        flex-direction: "column"
        button &before {
            key: "before"
            value: "Before"
            height: 24px
        }
        Tabs(items: tab_rows, selected <=> tab_selection, activation: "manual", orientation: "vertical") {
            on close(item) => emit close(item)
            slot tabs {
                box &tab_a @part(tab) {
                    key: "tab_a"
                    item-key: first_key
                    aria-label: "Alpha"
                    height: 28px
                    width: 130px
                    closable: true
                }
                if (middle) {
                    box &tab_b @part(tab) {
                        key: "tab_b"
                        item-key: "b"
                        aria-label: "Beta"
                        height: 28px
                        width: 130px
                        closable: true
                        disabled: blocked
                    }
                }
                box &tab_c @part(tab) {
                    key: "tab_c"
                    item-key: "c"
                    aria-label: "Gamma"
                    height: 28px
                    width: 130px
                    closable: true
                }
            }
            slot panel {
                text {
                    value: "Content"
                }
            }
        }
        button &after {
            key: "after"
            value: "After"
            height: 24px
        }
    }
}
template DisclosureTest {
    box {
        width: 320px
        flex-direction: "column"
        Accordion(items: accordion_rows, expanded: expanded, multiple: multiple, collapsible: false, reveal_duration: 0, heading_level: 4)
        Collapsible(open <=> disclosure_open, reveal_duration: 0) {
            text {
                value: "More details"
            }
        }
    }
}
template ButtonsTest {
    box {
        width: 320px
        flex-direction: "column"
        gap: 12px
        Button(label: "Save") {
            on activate => emit press_payload("save")
        }
        Button(label: "Commit", hold_ms: 100) {
            on activate => emit press_payload("commit")
        }
    }
}
template ChoicesTest {
    box {
        width: 320px
        flex-direction: "column"
        gap: 8px
        Toggle(checked <=> pressed)
        ToggleGroup(items: choices, selected <=> toggles, allow_empty: false)
        Checkbox(checked <=> checked)
        CheckboxGroup(items: choices, selected <=> checks, select_all_label: "Select all")
        Switch(checked <=> enabled)
        button &before {
            key: "before"
            value: "Before"
            height: 24px
        }
        RadioGroup(items: choices, selected: radio_selection, activation: "manual")
    }
}
"##;

const INDEPENDENT: &str = r#"
@fret(1)

extern rows: List<Value>
extern enabled: Value
template TabsTest {
    box {
        width: 320px
        flex-direction: "column"
        button &before {
            key: "before"
            value: "Before"
            height: 24px
        }
        tabs &tabs {
            key: "tabs"
            flex-direction: "column"
            value <=> tab_selection
            activation: "manual"
            orientation: "vertical"
            on close(request) => emit close(request.key)
            box &tabs_list @part(strip) {
                key: "tabs_list"
                flex-direction: "column"
                text &tab_a @part(tab) {
                    key: "tab_a"
                    value: "Alpha"
                    item-key: first_key
                    height: 28px
                    width: 130px
                    closable: true
                }
                if (middle) {
                    text &tab_b @part(tab) {
                        key: "tab_b"
                        value: "Beta"
                        item-key: "b"
                        height: 28px
                        width: 130px
                        closable: true
                        disabled: blocked
                    }
                }
                text &tab_c @part(tab) {
                    key: "tab_c"
                    value: "Gamma"
                    item-key: "c"
                    height: 28px
                    width: 130px
                    closable: true
                }
            }
            text &panel_a @part(panel) {
                value: "Alpha content"
                item-key: "a"
                height: 24px
            }
            text &panel_b @part(panel) {
                value: "Beta content"
                item-key: "b"
                height: 24px
            }
            text &panel_c @part(panel) {
                value: "Gamma content"
                item-key: "c"
                height: 24px
            }
        }
        button &after {
            key: "after"
            value: "After"
            height: 24px
        }
    }
}
template DisclosureTest {
    box {
        width: 320px
        flex-direction: "column"
        accordion &accordion_sections {
            key: "accordion_sections"
            value: expanded
            multiple: multiple
            collapsible: false
            reveal-duration: 0
            heading-level: 4
            box {
                flex-direction: "column"
                for row in (rows) key (row.id) {
                    box {
                        flex-direction: "column"
                        box @part(heading) {
                            text &accordion_toggle @part(trigger) {
                                item-key: row.id
                                value: row.label
                                height: 32px
                            }
                        }
                        box &accordion_mark @visual-from(&accordion_toggle, open) {
                            key: "accordion_mark"
                            width: 14px
                            height: 14px
                            pointer-filter: "ignore-tree"
                        }
                        text &accordion_body @part(content) {
                            item-key: row.id
                            value: row.content
                            height: 22px
                        }
                    }
                }
            }
        }
        collapsible {
            open <=> disclosure_open
            reveal-duration: 0
            flex-direction: "column"
            text &collapsible_toggle @part(trigger) {
                key: "collapsible_toggle"
                value: "Details"
                width: 180px
                height: 28px
            }
            text &collapsible_body @part(content) {
                key: "collapsible_body"
                value: "More details"
                width: 180px
                height: 24px
            }
        }
    }
}
template ButtonsTest {
    box {
        width: 320px
        gap: 12px
        base_button {
            text &button @part(trigger) {
                key: "button"
                value: "Save"
                width: 96px
                height: 36px
                on press => emit press_payload("save")
            }
        }
        hold_button {
            hold-ms: 100
            box &hold_button @part(trigger) {
                key: "hold_button"
                height: 42px
                width: 110px
                aria-label: "Commit"
                on press => emit press_payload("commit")
                box {
                    align-items: "center"
                    text &caption {
                        key: "caption"
                        value: "Commit"
                        width: 60px
                        height: 28px
                    }
                }
            }
        }
    }
}
template ChoicesTest {
    box {
        width: 320px
        flex-direction: "column"
        gap: 8px
        toggle {
            value <=> pressed
            text &toggle_trigger @part(trigger) {
                key: "toggle_trigger"
                value: "Toggle"
                height: 26px
            }
        }
        toggle_group &toggle_group {
            key: "toggle_group"
            value <=> toggles
            allow-empty: false
            for row in (rows) key (row.id) {
                text &toggle_item @part(item) {
                    item-key: row.id
                    value: row.label
                    width: 85px
                    height: 26px
                }
            }
        }
        checkbox {
            value <=> checked
            box &checkbox @part(trigger) {
                key: "checkbox"
                aria-label: "Show grid"
                height: 28px
                box &checkbox_glyph @part(glyph) {
                    key: "checkbox_glyph"
                    width: 16px
                    height: 16px
                    pointer-filter: "ignore-tree"
                }
            }
        }
        checkbox_group &checkbox_group {
            key: "checkbox_group"
            value <=> checks
            flex-direction: "column"
            text &checkbox_group_all @part(trigger) {
                key: "checkbox_group_all"
                value: "Select all"
                height: 26px
            }
            for row in (rows) key (row.id) {
                text &checkbox_group_item @part(item) {
                    item-key: row.id
                    value: row.label
                    disabled: row.disabled
                    height: 26px
                }
            }
        }
        switch {
            value <=> enabled
            box &switch @part(trigger) {
                key: "switch"
                aria-label: "Auto-save"
                height: 28px
                box &switch_thumb @part(thumb) {
                    key: "switch_thumb"
                    width: 14px
                    height: 14px
                    pointer-filter: "ignore-tree"
                }
            }
        }
        button &before {
            key: "before"
            value: "Before"
            height: 24px
        }
        radio_group &radio_options {
            key: "radio_options"
            value: radio_selection
            orientation: "vertical"
            activation: "manual"
            flex-direction: "column"
            for row in (rows) key (row.id) {
                box &radio_option @part(item) {
                    item-key: row.id
                    disabled: row.disabled
                    aria-label: row.label
                    height: 26px
                    box &radio_dot @part(dot) {
                        key: "radio_dot"
                        width: 12px
                        height: 12px
                        pointer-filter: "ignore-tree"
                    }
                }
            }
        }
    }
}
"#;

const CONTRACT: &str = r#"

state accordion_value: Value = "c"
state button_action: Action<Value>? = press_payload
extern expanded: List<Value> = "expanded"
extern multiple: Bool = "multiple"
extern tab_selection: String = "tab_selection"
extern first_key: String = "first_key"
extern middle: Bool = "middle"
extern blocked: Bool = "blocked"
extern radio_selection: String = "radio_selection"
extern initial_checks: List<RowKey> = "initial_checks"
state disclosure_open: Bool = false
state pressed: Bool = false
state toggles: String = "a"
state checked: Bool? = null
state checks: List<RowKey> = initial_checks
action press_payload(Value) = "press"
action close(Value) = "close"
action select(Value) = "select"
"#;

fn mount(source: &str, template: &str) -> FretTester {
    let builtin = BuiltinAssetProvider::new();
    let memory = MemoryAssetProvider::new(builtin.package_roots().clone());
    let mut provider = CompositeAssetProvider::new(memory, builtin).unwrap();
    provider
        .primary_mut()
        .insert(
            "family5.fret",
            AssetBytes::Shared(Arc::from(format!("{source}\n{CONTRACT}").into_bytes())),
        )
        .unwrap();
    let LoadOutcome::Ready(blueprint) =
        load_blueprint(&mut provider, &AssetUri::new("family5.fret").unwrap()).unwrap()
    else {
        panic!("fixture must load synchronously");
    };
    let mut store = DataStore::new();
    let rows = [
        ("a", "Alpha", false),
        ("b", "Beta", true),
        ("c", "Gamma", false),
    ]
    .map(|(key, label, disabled)| {
        UiValue::Object(Arc::new(
            [
                ("id".into(), key.into()),
                ("label".into(), label.into()),
                ("content".into(), label.into()),
                ("disabled".into(), disabled.into()),
            ]
            .into(),
        ))
    });
    let choices = [
        ("a", "Alpha", false),
        ("b", "Beta", true),
        ("c", "Gamma", false),
    ]
    .map(|(key, label, disabled)| {
        UiValue::Object(Arc::new(
            [
                ("id".into(), key.into()),
                ("label".into(), label.into()),
                ("disabled".into(), disabled.into()),
            ]
            .into(),
        ))
    });
    let dock_rows = ["a", "b", "c"].map(|key| {
        UiValue::Object(Arc::new(
            [
                ("id".into(), key.into()),
                ("label".into(), key.into()),
                ("dirty".into(), (key == "b").into()),
                ("closable".into(), true.into()),
            ]
            .into(),
        ))
    });
    for (path, value) in [
        ("accordion_rows", UiValue::List(rows.clone().into())),
        ("rows", UiValue::List(rows.clone().into())),
        ("tab_rows", UiValue::List(rows.into())),
        ("choices", UiValue::List(choices.into())),
        ("dock_rows", UiValue::List(dock_rows.into())),
        ("expanded", vec!["a".into(), "c".into()].into()),
        ("multiple", true.into()),
        ("tab_selection", "b".into()),
        ("first_key", "a".into()),
        ("middle", true.into()),
        ("blocked", false.into()),
        ("initial_checks", vec!["a".into()].into()),
        ("enabled", false.into()),
        ("radio_selection", "a".into()),
        ("showcase.palette_open", false.into()),
        ("test.palette_open", false.into()),
    ] {
        let path = store.path(path);
        assert!(store.set(path, value));
    }
    let mut ui = FretTester::mount_with_store(
        blueprint,
        template,
        (480.0, 600.0),
        fret_base::CONTROL_TAGS,
        store,
    )
    .unwrap();
    ui.pump(Duration::ZERO).unwrap();
    ui
}

fn node(ui: &FretTester, key: &str) -> NodeId {
    ui.tree
        .find_by_key(ui.root(), key)
        .unwrap_or_else(|| panic!("missing {key}"))
}

fn part(ui: &FretTester, root: &str, role: &str, key: &str) -> NodeId {
    let control = ui.base.control(node(ui, root)).unwrap();
    let state = ui.base.state(control).unwrap();
    state
        .parts()
        .iter()
        .find(|part| part.owner.part.0 == role && state.part_key(part.node) == Some(key))
        .unwrap_or_else(|| panic!("missing {root}/{role}/{key}"))
        .node
}

fn set(ui: &mut FretTester, path: &str, value: impl Into<UiValue>) {
    let id = ui
        .store
        .find_path(path)
        .or_else(|| ui.store.find_path(&ui.mounted()?.namespace().qualify(path)))
        .unwrap();
    let value = value.into();
    assert!(
        ui.store.get(id) == Some(&value) || ui.store.set(id, value),
        "could not inject {path}"
    );
    ui.pump(Duration::ZERO).unwrap();
}

fn focus(ui: &mut FretTester, node: NodeId) {
    let root = ui.root();
    assert!(ui.tree.set_focus_in(root, node));
}

fn key(ui: &mut FretTester, code: KeyCode, release: bool) {
    let stroke = KeyStroke::logical(code, Default::default());
    ui.dispatch(if release {
        InputEvent::KeyUp { stroke }
    } else {
        InputEvent::KeyDown {
            stroke,
            repeat: false,
        }
    });
}

fn tap(ui: &mut FretTester, code: KeyCode) {
    key(ui, code.clone(), false);
    key(ui, code, true);
    ui.pump(Duration::ZERO).unwrap();
}

fn tab(ui: &mut FretTester, backward: bool) {
    let stroke = KeyStroke {
        key: KeyCode::Tab,
        modifiers: Modifiers {
            shift: backward,
            ..Default::default()
        },
        physical_key: None,
    };
    ui.dispatch(InputEvent::KeyDown {
        stroke: stroke.clone(),
        repeat: false,
    });
    ui.dispatch(InputEvent::KeyUp { stroke });
}

fn pointer(ui: &mut FretTester, target: NodeId, phase: PointerPhase) {
    let rect = ui.tree.visual_bounds(target).unwrap();
    let point = [rect.x + rect.width / 2.0, rect.y + rect.height / 2.0];
    ui.dispatch(phase.at(PointerId::Mouse, point));
}

fn payloads(ui: &mut FretTester, name: &str) -> Vec<Option<UiValue>> {
    ui.take_output()
        .actions
        .into_iter()
        .map(|action| match action {
            UiAction::Trigger {
                action,
                payload,
                source,
                seat,
                surface,
                tx,
                point: None,
                command_context: None,
                ..
            } if ui.store.action_interner().resolve(action) == Some(name)
                && seat == SeatId::PRIMARY
                && surface == ui.tree.surface_origin(ui.root())
                && tx.0 != 0
                && ui.tree.kind(source).is_some() =>
            {
                payload
            }
            unexpected => panic!("unexpected {name} action: {unexpected:?}"),
        })
        .collect()
}

struct DiscardChanges;

impl TreeChangeHandler for DiscardChanges {
    fn node_added(&mut self, _: &NodeRef<'_>) {}
    fn node_updated(&mut self, _: &NodeRef<'_>, _: &NodeRef<'_>) {}
    fn node_removed(&mut self, _: &NodeRef<'_>) {}
    fn focus_moved(&mut self, _: Option<&NodeRef<'_>>, _: Option<&NodeRef<'_>>) {}
}

struct Replay {
    bridge: Accessibility,
    text: TextLayoutCache,
    consumer: Tree,
}

impl Replay {
    const TARGET: GraftTarget = GraftTarget {
        tree_id: TreeId::ROOT,
        scale: 1.0,
    };

    fn new(ui: &FretTester) -> Self {
        let mut bridge = Accessibility::default();
        let mut text = TextLayoutCache::new();
        bridge.set_active(true);
        let [initial]: [_; 1] = bridge
            .update(&ui.tree, ui.root(), &mut text, Self::TARGET)
            .try_into()
            .unwrap();
        Self {
            bridge,
            text,
            consumer: Tree::new(initial, true),
        }
    }

    fn update(&mut self, ui: &FretTester) {
        for update in self
            .bridge
            .update(&ui.tree, ui.root(), &mut self.text, Self::TARGET)
        {
            assert!(update.tree.is_none(), "expected an incremental tree update");
            self.consumer
                .update_and_process_changes(update, &mut DiscardChanges);
        }
    }

    fn get(&self, id: AccessId) -> Option<NodeRef<'_>> {
        self.consumer
            .state()
            .node_by_tree_local_id(id, TreeId::ROOT)
    }

    fn id(&self, node: NodeId) -> AccessId {
        self.bridge
            .published_id(node)
            .unwrap_or_else(|| panic!("unpublished AccessKit node {node:?}"))
    }

    fn node(&self, node: NodeId) -> NodeRef<'_> {
        self.get(self.id(node))
            .unwrap_or_else(|| panic!("missing AccessKit node {node:?}"))
    }

    fn deliver(&self, ui: &mut FretTester, node: NodeId, action: Action) -> bool {
        let Some(target_node) = self.bridge.published_id(node) else {
            return false;
        };
        let result = self.bridge.action(
            &mut ui.tree,
            ActionRequest {
                action,
                target_node,
                target_tree: TreeId::ROOT,
                data: None,
            },
        );
        match result {
            ActionResult::Widget(request) => {
                ui.run_semantic_action(request);
                true
            }
            ActionResult::Handled => true,
            _ => false,
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum UiOp {
    MiddleDown,
    Rebind,
    MiddleUp,
    FocusMiddle,
    DisableMiddle,
    RemoveMiddle,
    Traverse(bool),
}

fn tabs_replay(source: &str, ops: &[UiOp]) -> Result<(), &'static str> {
    let mut ui = mount(source, "TabsTest");
    let mut native = Replay::new(&ui);
    let first = node(&ui, "tab_a");
    let last = node(&ui, "tab_c");
    let tabs = native.node(node(&ui, "tabs"));
    let list = native.node(node(&ui, "tabs_list"));
    if tabs.role() == Role::TabList || list.role() != Role::TabList {
        return Err("only the strip is a TabList");
    }
    if ui.tree.bounds(first).unwrap().y >= ui.tree.bounds(last).unwrap().y {
        return Err("the vertical strip arranges headers along its navigation axis");
    }
    let middle = node(&ui, "tab_b");
    let middle_id = native.id(middle);
    let panel = part(&ui, "tabs", "panel", "b");
    let panel_id = native.id(panel);
    let data = native.node(panel);
    let header = native.node(middle);
    if data.role() != Role::TabPanel
        || data.data().labelled_by() != [middle_id]
        || header.role() != Role::Tab
        || header.data().controls() != [panel_id]
        || header.data().is_selected() != Some(true)
    {
        return Err("active header and panel have reciprocal native links");
    }
    let mut first_key = "a";
    let mut credential = None;
    let mut blocked = false;
    let mut removed = false;
    if !native.deliver(&mut ui, last, Action::Focus) || ui.tree.focused() != Some(last) {
        return Err("an unselected manual header remains natively focusable");
    }
    for &op in ops {
        let restore = matches!(op, UiOp::RemoveMiddle) && !removed;
        match op {
            UiOp::MiddleDown => {
                pointer(&mut ui, first, PointerPhase::Down(PointerButton::Middle));
                credential = Some(first_key);
            }
            UiOp::Rebind => {
                first_key = "renamed";
                set(&mut ui, "first_key", first_key);
                if node(&ui, "tab_a") != first {
                    return Err("rebind must retain the pressed node");
                }
            }
            UiOp::MiddleUp => {
                pointer(&mut ui, first, PointerPhase::Up(PointerButton::Middle));
            }
            UiOp::FocusMiddle if !blocked && !removed => {
                if !native.deliver(&mut ui, middle, Action::Focus) {
                    return Err("enabled headers remain natively focusable");
                }
                tap(&mut ui, KeyCode::Delete);
            }
            UiOp::DisableMiddle => {
                blocked = true;
                set(&mut ui, "blocked", true);
            }
            UiOp::RemoveMiddle => {
                let restore = ui.tree.focused() == Some(middle);
                removed = true;
                set(&mut ui, "middle", false);
                if restore && ui.tree.focused() != Some(last) {
                    return Err("focused removal must restore the successor");
                }
            }
            UiOp::FocusMiddle => {}
            UiOp::Traverse(backward) => {
                let before = node(&ui, "before");
                let after = node(&ui, "after");
                let active_panel = if removed {
                    part(&ui, "tabs", "panel", "c")
                } else {
                    panel
                };
                let is_enabled_header = |stop| {
                    stop == Some(first)
                        || stop == Some(last)
                        || (stop == Some(middle) && !blocked && !removed)
                };
                if backward {
                    focus(&mut ui, after);
                    tab(&mut ui, true);
                    if ui.tree.focused() != Some(active_panel) {
                        return Err("backward tab traversal did not enter the active static panel");
                    }
                    tab(&mut ui, true);
                    if !is_enabled_header(ui.tree.focused()) {
                        return Err("tab traversal did not enter an enabled header");
                    }
                    tab(&mut ui, true);
                    if ui.tree.focused() != Some(before) {
                        return Err("strip has more than one sequential tab stop");
                    }
                } else {
                    focus(&mut ui, before);
                    tab(&mut ui, false);
                    if !is_enabled_header(ui.tree.focused()) {
                        return Err("tab traversal did not enter an enabled header");
                    }
                    tab(&mut ui, false);
                    if ui.tree.focused() != Some(active_panel) {
                        return Err("strip has more than one sequential tab stop");
                    }
                    tab(&mut ui, false);
                    if ui.tree.focused() != Some(after) {
                        return Err("tab traversal did not exit the active static panel");
                    }
                }
            }
        }
        let expected = match op {
            UiOp::MiddleUp => credential.take().filter(|&key| key == first_key),
            UiOp::FocusMiddle if !blocked && !removed => Some("b"),
            _ => None,
        };
        let requested = if restore {
            let actions = ui.take_output().actions;
            let expected_path = ui.store.find_path("tab_selection").unwrap();
            if !matches!(actions.as_slice(), [UiAction::SetPath {
                source, path, mode: EditMode::Absolute(value), phase: EditPhase::Commit,
                seat: SeatId::PRIMARY, surface, tx, channel: None, ..
            }] if *source == node(&ui, "tabs") && *path == expected_path && value.as_str() == Some("c")
                && *surface == ui.tree.surface_origin(ui.root()) && tx.0 != 0)
            {
                return Err("removing the selected tab did not produce its fallback SetPath");
            }
            Vec::new()
        } else {
            payloads(&mut ui, "close")
        };
        if match expected {
            Some(key) => requested.as_slice() != [Some(UiValue::from(key))],
            None => !requested.is_empty(),
        } {
            return Err("only a current key credential or Delete requests one close");
        }
        native.update(&ui);
        if removed && native.get(middle_id).is_some() {
            return Err("removed header must retire from the native consumer");
        }
        if removed && native.node(last).data().is_selected() != Some(true) {
            return Err("removing the selected header selects its successor");
        }
        if (removed || blocked) && ui.tree.focused() == Some(middle) {
            return Err("disabled and removed headers cannot retain focus");
        }
    }
    Ok(())
}

#[test]
fn tabs_replay_shrinkable_close_credentials_and_focus_recovery() {
    for (name, source) in [("App", OFFICIAL), ("independent", INDEPENDENT)] {
        for ops in [
            [
                UiOp::MiddleDown,
                UiOp::Rebind,
                UiOp::MiddleUp,
                UiOp::MiddleDown,
                UiOp::MiddleUp,
            ]
            .as_slice(),
            &[UiOp::FocusMiddle, UiOp::RemoveMiddle],
            &[UiOp::FocusMiddle, UiOp::DisableMiddle, UiOp::FocusMiddle],
            &[
                UiOp::Traverse(false),
                UiOp::FocusMiddle,
                UiOp::Traverse(true),
                UiOp::RemoveMiddle,
                UiOp::Traverse(false),
            ],
        ] {
            if let Err(failure) = tabs_replay(source, ops) {
                let minimal = ddmin(ops, |ops| tabs_replay(source, ops) == Err(failure)).unwrap();
                panic!("{name}: {failure}; minimized operations: {minimal:?}");
            }
        }
    }
}

#[test]
fn tabs_and_dock_tab_bar_replay_host_selection_receipts() {
    for (source, template) in [
        (OFFICIAL, "TabsTest"),
        (INDEPENDENT, "TabsTest"),
        (OFFICIAL, "StudioTest"),
    ] {
        let mut ui = mount(source, template);
        let mut native = Replay::new(&ui);
        let root = node(&ui, "tabs");
        let before = node(&ui, "before");
        let current = part(&ui, "tabs", "tab", "b");
        let target = part(&ui, "tabs", "tab", "c");
        let path = ui.store.find_path("tab_selection").unwrap();

        for accept in [false, true] {
            focus(&mut ui, before);
            tab(&mut ui, false);
            assert_eq!(ui.tree.focused(), Some(current), "{template}");
            if accept {
                assert!(native.deliver(&mut ui, target, Action::Click));
            } else {
                focus(&mut ui, target);
                tap(&mut ui, KeyCode::Enter);
            }
            let actions = ui.take_output().actions;
            assert!(
                matches!(actions.as_slice(), [
                    UiAction::SetPath { path: begun, phase: EditPhase::Begin, tx: begin, .. },
                    UiAction::SetPath {
                        source, path: written, mode: EditMode::Absolute(value), phase: EditPhase::Commit,
                        seat: SeatId::PRIMARY, surface, tx, channel: None, ..
                    }
                ] if *source == root && *begun == path && *written == path && value.as_str() == Some("c")
                    && *surface == ui.tree.surface_origin(ui.root()) && tx == begin && tx.0 != 0),
                "{template}: {actions:?}"
            );
            native.update(&ui);
            assert_eq!(native.node(current).data().is_selected(), Some(true));
            assert_eq!(native.node(target).data().is_selected(), Some(false));
            assert_eq!(ui.store.get(path).and_then(UiValue::as_str), Some("b"));

            let outcome = if accept {
                assert!(ui.store.set(path, "c".into()));
                WriteOutcome::Accepted {
                    canonical: "c".into(),
                    revision: ui.store.revision(path).unwrap(),
                }
            } else {
                WriteOutcome::Rejected(WriteRejection {
                    code: "veto".into(),
                    message: "Keep the current tab".into(),
                })
            };
            assert!(
                ui.acknowledge_base_write(&actions[1], outcome),
                "{template}"
            );
            ui.pump(Duration::ZERO).unwrap();
            native.update(&ui);
            assert_eq!(native.node(current).data().is_selected(), Some(!accept));
            assert_eq!(native.node(target).data().is_selected(), Some(accept));
            focus(&mut ui, before);
            tab(&mut ui, false);
            assert_eq!(
                ui.tree.focused(),
                Some(if accept { target } else { current })
            );
            assert!(ui.take_output().actions.is_empty());
        }
    }
}

#[test]
fn gallery_command_palette_waits_for_the_host_after_one_dismiss_per_close() {
    let mut ui = mount(OFFICIAL, "PaletteGalleryTest");
    let panel = node(&ui, "command_palette_panel");
    let trigger = node(&ui, "button");
    focus(&mut ui, trigger);
    set(&mut ui, "showcase.palette_open", true);
    ui.pump_until_settled().unwrap();
    assert!(ui.tree.layers().contains(panel));

    // The first request is vetoed by leaving the accepted value open.
    for _ in 0..2 {
        ui.click(&Finder::Key("command_palette_close"), true)
            .unwrap();
        let actions = ui.take_output().actions;
        assert!(
            matches!(actions.as_slice(), [UiAction::Trigger {
                action, source, seat: SeatId::PRIMARY, surface, payload: None,
                command_context: Some(_), ..
            }] if *source == panel
                && *surface == ui.tree.surface_origin(ui.root())
                && ui.store.action_interner().resolve(*action) == Some("showcase.palette.dismiss")),
            "{actions:?}"
        );
        ui.pump(Duration::from_millis(250)).unwrap();
        assert!(ui.tree.layers().contains(panel));
        assert!(!ui.tree.pseudo_state(panel).contains(PseudoState::EXITING));
        assert!(ui.take_output().actions.is_empty());
    }

    set(&mut ui, "showcase.palette_open", false);
    ui.pump_until_settled().unwrap();
    assert!(!ui.tree.layers().contains(panel));
    assert_eq!(ui.tree.focused(), Some(trigger));
    assert!(ui.take_output().actions.is_empty());
}

#[test]
fn command_palette_writable_close_commits_once() {
    for (template, host) in [("PaletteHostTest", true), ("PaletteLocalTest", false)] {
        for escape in [false, true] {
            let mut ui = mount(OFFICIAL, template);
            let panel = node(&ui, "command_palette_panel");
            let trigger = node(&ui, "command_palette_trigger");
            let close = node(&ui, "command_palette_close");
            focus(&mut ui, trigger);
            let path = if host {
                ui.store.find_path("test.palette_open")
            } else {
                let mount = ui.mounted().unwrap();
                mount.local_path(mount.root_instance(), "local_open")
            }
            .unwrap();
            assert!(ui.store.set(path, true.into()));
            ui.pump_until_settled().unwrap();
            assert!(ui.tree.layers().contains(panel));

            if escape {
                ui.dispatch_raw(InputEvent::KeyDown {
                    stroke: KeyStroke::logical(KeyCode::Escape, Default::default()),
                    repeat: false,
                });
            } else {
                let rect = ui.tree.visual_bounds(close).unwrap();
                let point = [rect.x + rect.width / 2.0, rect.y + rect.height / 2.0];
                for phase in [
                    PointerPhase::Down(PointerButton::Primary),
                    PointerPhase::Up(PointerButton::Primary),
                ] {
                    ui.dispatch_raw(phase.at(PointerId::Mouse, point));
                }
            }
            let is_commit = |action: &UiAction| {
                matches!(action, UiAction::SetPath {
                    path: target, mode: EditMode::Absolute(UiValue::Bool(false)),
                    phase: EditPhase::Commit, seat: SeatId::PRIMARY, channel: None, ..
                } if *target == path)
            };
            assert_eq!(
                ui.tree
                    .pending_actions()
                    .iter()
                    .filter(|a| is_commit(a))
                    .count(),
                1
            );
            let actions = ui.take_output().actions;
            if host {
                assert!(
                    matches!(actions.as_slice(), [action] if is_commit(action)),
                    "{actions:?}"
                );
                assert_eq!(ui.store.get(path), Some(&UiValue::Bool(true)));
                assert!(ui.tree.layers().contains(panel));
                assert!(ui.store.set(path, false.into()));
            } else {
                assert!(actions.is_empty(), "{actions:?}");
                assert_eq!(ui.store.get(path), Some(&UiValue::Bool(false)));
            }
            ui.pump_until_settled().unwrap();
            assert!(!ui.tree.layers().contains(panel));
            assert_eq!(ui.tree.focused(), Some(trigger));
            assert!(ui.take_output().actions.is_empty());
        }
    }
}

#[test]
fn controlled_null_accordion_and_disabled_button_retain_their_nodes() {
    let mut ui = mount(OFFICIAL, "ControlledTest");
    let mut native = Replay::new(&ui);
    let accordion = node(&ui, "accordion_sections");
    let alpha = part(&ui, "accordion_sections", "trigger", "a");
    set(&mut ui, "accordion_value", UiValue::Null);
    native.update(&ui);
    assert_eq!(node(&ui, "accordion_sections"), accordion);
    assert_eq!(part(&ui, "accordion_sections", "trigger", "a"), alpha);
    assert_eq!(native.node(alpha).data().is_expanded(), Some(false));
    let id = ui.base.control(accordion).unwrap();
    assert_eq!(
        ui.base.state(id).unwrap().port().mode(),
        fret_base::PortMode::Controlled
    );
    focus(&mut ui, alpha);
    tap(&mut ui, KeyCode::Enter);
    assert_eq!(payloads(&mut ui, "select"), [Some("a".into())]);
    native.update(&ui);
    assert_eq!(native.node(alpha).data().is_expanded(), Some(false));

    let button = node(&ui, "button");
    for (path, value) in [
        ("blocked", true.into()),
        ("button_action", UiValue::Null),
        ("blocked", false.into()),
        ("button_action", "press".into()),
    ] {
        set(&mut ui, path, value);
        native.update(&ui);
        assert_eq!(node(&ui, "button"), button);
        assert!(ui.take_output().actions.is_empty());
    }
    focus(&mut ui, button);
    key(&mut ui, KeyCode::Space, false);
    assert!(ui.take_output().actions.is_empty());
    key(&mut ui, KeyCode::Space, true);
    assert_eq!(payloads(&mut ui, "press"), [Some("save".into())]);
}

#[test]
fn studio_parts_keep_activation_projection_styling_and_tab_order() {
    let custom = OFFICIAL
        .replace(" as studio", "")
        .replace(" as inspector", "")
        .replace("inspector::InspectorSection", "InspectorSection");
    let mut ui = mount(&custom, "StudioTest");
    let native = Replay::new(&ui);
    let button = node(&ui, "icon_button");
    let wrapper = node(&ui, "icon_button_control");
    assert_eq!(ui.base.part_owner(button).unwrap().part.0, "trigger");
    assert_eq!(ui.base.part_owner(wrapper).unwrap().part.0, "item");
    focus(&mut ui, button);
    tap(&mut ui, KeyCode::Space);
    assert_eq!(payloads(&mut ui, "press"), [Some("studio".into())]);

    let before = node(&ui, "before");
    let after = node(&ui, "after");
    let selected = part(&ui, "tabs", "tab", "b");
    let close = part(&ui, "tabs", "close", "b");
    let selected_dot = ui.tree.find_by_key(selected, "dirty").unwrap();
    for name in ["data-dirty", "data-closable"] {
        assert_eq!(ui.tree.state_attr(selected_dot, name), Some("true"));
        assert_eq!(
            ui.tree.state_attr(selected_dot, name),
            ui.tree.state_attr(close, name)
        );
    }
    assert!(native.node(close).data().supports_action(Action::Focus));
    for backward in [false, true] {
        let (start, end) = if backward {
            (after, before)
        } else {
            (before, after)
        };
        focus(&mut ui, start);
        tab(&mut ui, backward);
        assert_eq!(ui.tree.focused(), Some(selected));
        tab(&mut ui, backward);
        assert_eq!(ui.tree.focused(), Some(end));
    }
    assert!(ui.take_output().actions.is_empty());

    let toggle = node(&ui, "toggle");
    let toggle_style = ui.tree.box_model(node(&ui, "header")).unwrap();
    let body = node(&ui, "body");
    assert_eq!(toggle_style.content.x - toggle_style.padding.x, 9.0);
    let body_style = ui.tree.box_model(body).unwrap();
    assert_eq!(body_style.content.y - body_style.padding.y, 13.0);
    assert_eq!(native.node(toggle).data().is_expanded(), Some(true));
    focus(&mut ui, toggle);
    tap(&mut ui, KeyCode::Enter);
    ui.pump(Duration::ZERO).unwrap();
    assert!(
        ui.tree
            .semantic_flags(body)
            .contains(fret_core::semantics::SemanticsFlags::HIDDEN)
    );
    assert!(ui.take_output().actions.is_empty());
}

#[test]
fn accesskit_and_keyboard_tab_focus_do_not_activate_or_select_forwarded_headers() {
    let mut ui = mount(OFFICIAL, "AutomaticTest");
    let mut native = Replay::new(&ui);
    let first = node(&ui, "tab_a");
    let middle = node(&ui, "tab_b");
    let last = node(&ui, "tab_c");
    let destination = node(&ui, "destination");
    assert!(native.deliver(&mut ui, last, Action::Focus));
    assert_eq!(ui.tree.focused(), Some(destination));
    ui.pump(Duration::ZERO).unwrap();
    assert!(ui.take_output().actions.is_empty());
    focus(&mut ui, middle);
    tap(&mut ui, KeyCode::Arrow(NavDirection::Right));
    assert_eq!(ui.tree.focused(), Some(destination));
    assert!(ui.take_output().actions.is_empty());

    for expected in [vec![Some("a".into())], Vec::new()] {
        assert!(native.deliver(&mut ui, first, Action::Focus));
        assert_eq!(ui.tree.focused(), Some(first));
        ui.pump(Duration::ZERO).unwrap();
        assert_eq!(payloads(&mut ui, "select"), expected);
        native.update(&ui);
    }
}

#[test]
fn disclosures_replay_expanded_state_and_read_only_visual_projection() {
    for source in [OFFICIAL, INDEPENDENT] {
        let mut ui = mount(source, "DisclosureTest");
        let toggle = node(&ui, "collapsible_toggle");
        let body = node(&ui, "collapsible_body");
        let mut native = Replay::new(&ui);
        assert_eq!(native.node(toggle).data().is_expanded(), Some(false));
        assert!(native.bridge.published_id(body).is_none());
        assert!(native.deliver(&mut ui, toggle, Action::Expand));
        ui.pump(Duration::ZERO).unwrap();
        native.update(&ui);
        assert_eq!(native.node(toggle).data().is_expanded(), Some(true));
        assert_eq!(
            native.node(toggle).data().controls(),
            [native.node(body).locate().0]
        );
        let root = "accordion_sections";
        let alpha = part(&ui, root, "trigger", "a");
        let gamma = part(&ui, root, "trigger", "c");
        for multiple in [true, false] {
            set(&mut ui, "multiple", multiple);
            native.update(&ui);
            for (trigger, key, open) in [(alpha, "a", true), (gamma, "c", multiple)] {
                let section = ui.tree.parent(ui.tree.parent(trigger).unwrap()).unwrap();
                let mark = ui
                    .tree
                    .find_by_key(trigger, "accordion_mark")
                    .and_then(|mark| ui.tree.find_by_key(mark, "accordion_glyph"))
                    .or_else(|| ui.tree.find_by_key(section, "accordion_mark"))
                    .unwrap();
                let entry = native.node(trigger);
                assert_eq!(entry.role(), Role::Button);
                assert_eq!(entry.data().is_expanded(), Some(open));
                if multiple || source == INDEPENDENT {
                    assert_eq!(
                        ui.tree.state_attr(mark, "data-visual-open"),
                        open.then_some("true")
                    );
                } else {
                    ui.pump(Duration::from_millis(250)).unwrap();
                    let angle = ui.tree.transform(mark).map_or(0.0, |t| t.rotation);
                    let expected = if open { std::f32::consts::PI } else { 0.0 };
                    assert!(
                        (angle - expected).abs() < 0.05,
                        "angle={angle} expected={expected}"
                    );
                }
                if open {
                    let content = part(&ui, root, "content", key);
                    assert_eq!(entry.data().controls(), [native.id(content)]);
                }
                let heading = native.node(ui.tree.parent(trigger).unwrap());
                assert_eq!(heading.role(), Role::Heading);
                assert_eq!(heading.data().level(), Some(4));
            }
        }
        focus(&mut ui, alpha);
        tap(&mut ui, KeyCode::Enter);
        native.update(&ui);
        let active = native.node(alpha);
        assert_eq!(active.data().is_expanded(), Some(true));
        assert!(!active.data().supports_action(Action::Collapse));
        assert_eq!(ui.tree.focused(), Some(alpha));
    }
}

#[test]
fn button_and_hold_skins_deliver_one_payload_after_a_valid_press() {
    for source in [OFFICIAL, INDEPENDENT] {
        let mut ui = mount(source, "ButtonsTest");
        let button = node(&ui, "button");
        let hold = node(&ui, "hold_button");
        let child = ui.tree.find_by_key(hold, "caption").unwrap();
        let mut native = Replay::new(&ui);
        for target in [button, hold] {
            let target = native.node(target);
            assert_eq!(target.role(), Role::Button);
            assert_eq!(target.data().toggled(), None);
            assert!(target.data().supports_action(Action::Click));
        }

        focus(&mut ui, button);
        key(&mut ui, KeyCode::Space, false);
        assert!(payloads(&mut ui, "press").is_empty());
        key(&mut ui, KeyCode::Space, true);
        assert_eq!(payloads(&mut ui, "press"), [Some("save".into())]);

        for cancel in [true, false] {
            focus(&mut ui, hold);
            pointer(&mut ui, child, PointerPhase::Down(PointerButton::Primary));
            for millis in [50, 49] {
                ui.pump(Duration::from_millis(millis)).unwrap();
            }
            assert_eq!(ui.tree.state_attr(hold, "data-state"), Some("holding"));
            assert!(payloads(&mut ui, "press").is_empty());
            if cancel {
                focus(&mut ui, button);
            }
            ui.pump(Duration::from_millis(1)).unwrap();
            pointer(&mut ui, child, PointerPhase::Up(PointerButton::Primary));
            if cancel {
                assert!(payloads(&mut ui, "press").is_empty());
            } else {
                assert_eq!(payloads(&mut ui, "press"), [Some("commit".into())]);
            }
            native.update(&ui);
        }
        assert!(native.deliver(&mut ui, hold, Action::Click));
        for _ in 0..2 {
            ui.pump(Duration::from_millis(50)).unwrap();
        }
        assert_eq!(ui.tree.state_attr(hold, "data-state"), Some("ready"));
        assert!(payloads(&mut ui, "press").is_empty());
        assert!(native.deliver(&mut ui, hold, Action::Click));
        assert_eq!(payloads(&mut ui, "press"), [Some("commit".into())]);
    }
}

#[test]
fn choices_replay_accepted_state_and_controlled_roving() {
    for source in [OFFICIAL, INDEPENDENT] {
        let mut ui = mount(source, "ChoicesTest");
        let mut native = Replay::new(&ui);
        let toggle = node(&ui, "toggle_trigger");
        let toggle_a = part(&ui, "toggle_group", "item", "a");
        let toggle_c = part(&ui, "toggle_group", "item", "c");
        let checkbox = node(&ui, "checkbox");
        let glyph = node(&ui, "checkbox_glyph");
        let all = node(&ui, "checkbox_group_all");
        let group = node(&ui, "checkbox_group");
        let switch = node(&ui, "switch");
        let thumb = node(&ui, "switch_thumb");
        for (node, role, state) in [
            (toggle, Role::Button, Toggled::False),
            (toggle_a, Role::Button, Toggled::True),
            (toggle_c, Role::Button, Toggled::False),
            (checkbox, Role::CheckBox, Toggled::Mixed),
            (all, Role::CheckBox, Toggled::Mixed),
            (switch, Role::Switch, Toggled::False),
        ] {
            let entry = native.node(node);
            assert_eq!(entry.role(), role);
            assert_eq!(entry.data().toggled(), Some(state));
        }
        assert_eq!(native.node(group).data().toggled(), None);
        assert_eq!(ui.tree.state_attr(glyph, "data-state"), Some("mixed"));
        focus(&mut ui, checkbox);
        tap(&mut ui, KeyCode::Enter);
        native.update(&ui);
        assert_eq!(native.node(checkbox).data().toggled(), Some(Toggled::Mixed));
        tap(&mut ui, KeyCode::Space);
        assert_eq!(ui.tree.state_attr(glyph, "data-state"), Some("checked"));
        for (target, on) in [
            (toggle, true),
            (toggle_c, true),
            (all, true),
            (toggle, false),
        ] {
            assert!(native.deliver(&mut ui, target, Action::Click));
            ui.pump(Duration::ZERO).unwrap();
            native.update(&ui);
            assert_eq!(
                native.node(target).data().toggled(),
                Some(if on { Toggled::True } else { Toggled::False })
            );
        }
        assert_eq!(native.node(toggle_a).data().toggled(), Some(Toggled::False));
        assert_eq!(
            native
                .node(part(&ui, "checkbox_group", "item", "b"))
                .data()
                .toggled(),
            Some(Toggled::False)
        );

        for (value, checked) in [
            (true.into(), true),
            (UiValue::Null, true),
            ("mixed".into(), true),
            (false.into(), false),
        ] {
            if source == OFFICIAL && !matches!(value, UiValue::Bool(_)) {
                // The typed template rejects values that the raw switch port ignores.
                let enabled = ui.store.find_path("enabled").unwrap();
                assert!(!ui.store.set(enabled, value));
            } else {
                set(&mut ui, "enabled", value);
            }
            native.update(&ui);
            assert_eq!(
                native.node(switch).data().toggled(),
                Some(if checked {
                    Toggled::True
                } else {
                    Toggled::False
                })
            );
            assert_eq!(
                ui.tree.state_attr(thumb, "data-state"),
                Some(if checked { "on" } else { "off" })
            );
        }

        let before = node(&ui, "before");
        let alpha = part(&ui, "radio_options", "item", "a");
        let gamma = part(&ui, "radio_options", "item", "c");
        let gamma_dot = ui.tree.find_by_key(gamma, "radio_dot").unwrap();
        assert_eq!(
            native.node(node(&ui, "radio_options")).role(),
            Role::RadioGroup
        );
        focus(&mut ui, before);
        tap(&mut ui, KeyCode::Tab);
        assert_eq!(ui.tree.focused(), Some(alpha));
        tap(&mut ui, KeyCode::Arrow(NavDirection::Down));
        assert_eq!(ui.tree.focused(), Some(gamma));
        tap(&mut ui, KeyCode::Enter);
        native.update(&ui);
        assert_eq!(native.node(gamma).role(), Role::RadioButton);
        assert_eq!(native.node(gamma).data().toggled(), Some(Toggled::False));
        assert_eq!(
            ui.tree.state_attr(gamma_dot, "data-state"),
            Some("unchecked")
        );
        focus(&mut ui, alpha);
        set(&mut ui, "radio_selection", "c");
        focus(&mut ui, before);
        tap(&mut ui, KeyCode::Tab);
        assert_eq!(ui.tree.focused(), Some(gamma));
        native.update(&ui);
        assert_eq!(native.node(gamma).data().toggled(), Some(Toggled::True));
        assert_eq!(ui.tree.state_attr(gamma_dot, "data-state"), Some("checked"));
    }
}

#[derive(Clone, Copy, Debug)]
enum ControlOp {
    Disclosure,
    AccordionMode(bool),
    SpaceDown,
    SpaceUp,
    HoldDown,
    Tick,
    HoldUp,
    CancelHold,
    Toggle,
    SelectToggle(bool),
    Check,
    CheckAll,
    Switch(bool),
    Radio(bool),
}

fn replay_controls(source: &str, ops: &[ControlOp]) -> Result<(), &'static str> {
    use ControlOp::*;
    let mut disclosure = mount(source, "DisclosureTest");
    let mut buttons = mount(source, "ButtonsTest");
    let mut choices = mount(source, "ChoicesTest");
    let (mut disclosure_tree, mut buttons_tree, mut choices_tree) = (
        Replay::new(&disclosure),
        Replay::new(&buttons),
        Replay::new(&choices),
    );
    let (mut open, mut gamma_open, mut armed, mut hold) = (false, true, false, None);
    let (mut toggled, mut gamma, mut checked, mut all, mut switch, mut radio) =
        (false, false, Toggled::Mixed, Toggled::Mixed, false, false);
    let button = node(&buttons, "button");
    let hold_target = node(&buttons, "hold_button");
    let caption = buttons.tree.find_by_key(hold_target, "caption").unwrap();
    let disclosure_toggle = node(&disclosure, "collapsible_toggle");
    let alpha_fold = part(&disclosure, "accordion_sections", "trigger", "a");
    let gamma_fold = part(&disclosure, "accordion_sections", "trigger", "c");
    let toggle = node(&choices, "toggle_trigger");
    let checkbox = node(&choices, "checkbox");
    let parent = node(&choices, "checkbox_group_all");
    let switch_node = node(&choices, "switch");
    let gamma_toggle = part(&choices, "toggle_group", "item", "c");
    let alpha_radio = part(&choices, "radio_options", "item", "a");
    let gamma_radio = part(&choices, "radio_options", "item", "c");
    let before = node(&choices, "before");
    let state = |value| if value { Toggled::True } else { Toggled::False };
    for &op in ops {
        let mut expected = None;
        match op {
            Disclosure => {
                open = !open;
                let action = if open {
                    Action::Expand
                } else {
                    Action::Collapse
                };
                if !disclosure_tree.deliver(&mut disclosure, disclosure_toggle, action) {
                    return Err("could not activate disclosure through AccessKit");
                }
            }
            AccordionMode(value) => {
                gamma_open &= value;
                set(&mut disclosure, "multiple", value);
            }
            SpaceDown => {
                focus(&mut buttons, button);
                hold = None;
                key(&mut buttons, KeyCode::Space, false);
                armed = true;
            }
            SpaceUp => {
                key(&mut buttons, KeyCode::Space, true);
                expected = std::mem::take(&mut armed).then_some("save");
            }
            HoldDown if hold.is_none() => {
                focus(&mut buttons, hold_target);
                armed = false;
                pointer(
                    &mut buttons,
                    caption,
                    PointerPhase::Down(PointerButton::Primary),
                );
                hold = Some(false);
            }
            Tick => {
                for _ in 0..2 {
                    buttons.pump(Duration::from_millis(50)).unwrap();
                }
                if hold == Some(false) {
                    hold = Some(true);
                    expected = Some("commit");
                }
            }
            HoldUp => {
                pointer(
                    &mut buttons,
                    caption,
                    PointerPhase::Up(PointerButton::Primary),
                );
                hold = None;
            }
            CancelHold => {
                focus(&mut buttons, button);
                buttons.dispatch(InputEvent::PointerCancel {
                    id: PointerId::Mouse,
                });
                hold = None;
                armed = false;
            }
            Toggle | SelectToggle(_) | Check | CheckAll => {
                let target = match op {
                    Toggle => {
                        toggled = !toggled;
                        toggle
                    }
                    SelectToggle(value) => {
                        gamma = value;
                        part(
                            &choices,
                            "toggle_group",
                            "item",
                            if value { "c" } else { "a" },
                        )
                    }
                    Check => {
                        checked = state(checked != Toggled::True);
                        checkbox
                    }
                    _ => {
                        all = state(all != Toggled::True);
                        parent
                    }
                };
                if !choices_tree.deliver(&mut choices, target, Action::Click) {
                    return Err("could not activate choice through AccessKit");
                }
            }
            Switch(value) => {
                switch = value;
                set(&mut choices, "enabled", value);
            }
            Radio(value) => {
                radio = value;
                set(
                    &mut choices,
                    "radio_selection",
                    if value { "c" } else { "a" },
                );
                focus(&mut choices, before);
                tab(&mut choices, false);
                if choices.tree.focused() != Some(if radio { gamma_radio } else { alpha_radio }) {
                    return Err("radio Tab entry does not follow the selected option");
                }
            }
            HoldDown => {}
        }
        for (ui, tree) in [
            (&mut disclosure, &mut disclosure_tree),
            (&mut buttons, &mut buttons_tree),
            (&mut choices, &mut choices_tree),
        ] {
            ui.pump(Duration::ZERO).unwrap();
            tree.update(ui);
        }
        if !disclosure.take_output().actions.is_empty() || !choices.take_output().actions.is_empty()
        {
            return Err("a local edit emitted a host action");
        }
        if payloads(&mut buttons, "press")
            != expected
                .into_iter()
                .map(|value| Some(UiValue::from(value)))
                .collect::<Vec<_>>()
        {
            return Err("button gesture emitted the wrong actions");
        }
        for (node, expanded) in [
            (disclosure_toggle, open),
            (alpha_fold, true),
            (gamma_fold, gamma_open),
        ] {
            if disclosure_tree.node(node).data().is_expanded() != Some(expanded) {
                return Err("expanded state diverged in the incremental tree");
            }
        }
        for (node, expected) in [
            (toggle, state(toggled)),
            (gamma_toggle, state(gamma)),
            (checkbox, checked),
            (parent, all),
            (switch_node, state(switch)),
            (gamma_radio, state(radio)),
        ] {
            if choices_tree.node(node).data().toggled() != Some(expected) {
                return Err("choice state diverged in the incremental tree");
            }
        }
    }
    Ok(())
}

#[test]
fn both_skins_replay_shrinkable_disclosure_button_and_choice_sequences() {
    use ControlOp::*;
    for (name, source) in [("official", OFFICIAL), ("independent", INDEPENDENT)] {
        for ops in [
            &[
                Disclosure,
                AccordionMode(false),
                SpaceDown,
                SpaceUp,
                HoldDown,
                CancelHold,
                Tick,
                Disclosure,
                HoldDown,
                Tick,
                HoldUp,
            ][..],
            &[
                Check,
                Toggle,
                SelectToggle(true),
                CheckAll,
                Switch(true),
                Radio(true),
                CheckAll,
                AccordionMode(false),
                Radio(false),
                SelectToggle(false),
                Switch(false),
                AccordionMode(true),
                Check,
                Toggle,
            ],
            &[
                HoldDown, HoldUp, Tick, SpaceDown, SpaceUp, Disclosure, CheckAll, HoldDown, Tick,
                HoldUp, SpaceUp,
            ],
        ] {
            if let Err(failure) = replay_controls(source, ops) {
                let minimal = ddmin(ops, |candidate| {
                    replay_controls(source, candidate) == Err(failure)
                })
                .unwrap();
                panic!("{name}: {failure}; minimized operations: {minimal:?}");
            }
        }
    }
}
