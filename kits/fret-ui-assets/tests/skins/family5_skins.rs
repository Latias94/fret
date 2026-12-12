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
    semantics::SemanticsRole, text::TextLayoutCache,
};
use fret_data::{DataStore, UiValue};
use fret_test::{Finder, FretTester, ddmin};

use super::common::{node, unique};

const OFFICIAL: &str = r##"@fret(1)

import { light } from "@fret_ui/app/themes/light.fret"

import { Accordion, AccordionItem, Collapsible } from "@fret_ui/app/components/accordion.fret"

import { Button } from "@fret_ui/app/components/button.fret"

import { Checkbox } from "@fret_ui/app/components/checkbox.fret"

import { CheckboxGroup } from "@fret_ui/app/components/checkbox_group.fret"

import { CommandPalette } from "@fret_ui/app/components/command_palette.fret"

import { RadioGroup } from "@fret_ui/app/components/radio_group.fret"

import { Switch } from "@fret_ui/app/components/switch.fret"

import { ChoiceItem, Select } from "@fret_ui/app/components/select.fret"

import { TabItem, Tabs } from "@fret_ui/app/components/tabs.fret"

import { Toggle, ToggleGroup } from "@fret_ui/app/components/toggle.fret"

import { Icons } from "@fret_ui/icons"

import "@fret_ui/studio/components/dock_tab_bar.fret" as dock

import "@fret_ui/studio/components/icon_button.fret" as icon

import "@fret_ui/studio/components/inspector_section.fret" as inspector

import "@fret_ui/stories/app/_command_palette.fret" as gallery

extern accordion_rows: List<AccordionItem>

extern tab_rows: List<TabItem>

extern choices: List<ChoiceItem>

extern dock_rows: List<dock::DockTab>

extern enabled: Bool

extern palette_open: Bool = "test.palette_open"

action palette_dismiss() = "test.palette.dismiss"

export component PaletteGalleryTest() {
    gallery::GalleryCommandPalette(show_trigger: true)
}

export component WritablePalette(inout! visible: Bool) {
    CommandPalette(open <=> visible, show_close: true) {
        on dismiss => emit palette_dismiss()
    }
}

export component PaletteHostTest() {
    WritablePalette(visible <=> palette_open)
}

export component PaletteLocalTest() {
    state local_open: Bool = false
    WritablePalette(visible <=> local_open)
}

export component StudioTest() {
    col(w: 320px, gap: 8px) @theme(apply: studio_dark) {
        button &before(key: "before", a11y_label: "Before", h: 24px)
        dock::DockTabBar(tabs: dock_rows, active <=> tab_selection) {
            on close(request) => emit close(request)
        }
        button &after(key: "after", a11y_label: "After", h: 24px)
        toolbar() {
            frame(key: "icon_button_control") as part item {
                icon::IconButton(key: "icon_button", label: "Save", icon: $Icons.check) {
                    on activate => emit press_payload("studio")
                }
            }
        }
        inspector::InspectorSection(label: "Inspector") {
            override part trigger { pad_start: 9px }
            override part content { pad_top: 13px }
            text("Content")
        }
    }
}

import { studio_dark } from "@fret_ui/studio/themes/dark.fret"

export component ControlledTest() {
    col(w: 320px) {
        Accordion(items: accordion_rows, expanded: accordion_value, reveal_duration: 0) {
            on toggle(value) => emit select(value)
        }
        Button(label: "Save", disabled: blocked) {
            on activate => {
                if button_action != null {
                    emit press_payload("save")
                }
            }
        }
    }
}

export component AutomaticTest() {
    tabs &automatic(value: tab_selection) {
        on change(value) => emit select(value)
        row() as part strip {
            frame &tab_a(key: "tab_a", item_key: 1u64, w: 80px, h: 24px) as part tab {
                on click => emit close(1u64)
            }
            frame &tab_b(key: "tab_b", item_key: 2u64, w: 80px, h: 24px) as part tab
            frame &tab_c(key: "tab_c", item_key: 3u64, w: 80px, h: 24px) as part tab {
                on click => emit close(3u64)
                button &destination(key: "destination", a11y_label: "Destination", w: 80px, h: 24px)
            }
        }
    }
}

export component TabsTest() {
    col(w: 320px) {
        button &before(key: "before", a11y_label: "Before", h: 24px)
        Tabs(items: tab_rows, selected <=> tab_selection, activation: "manual", orientation: "vertical") {
            on close(item) => emit close(item)
            fill tabs {
                frame &tab_a(
                    key: "tab_a",
                    item_key: first_key,
                    a11y_label: "Alpha",
                    h: 28px,
                    w: 130px,
                    closable: true,
                ) as part tab
                if (middle) {
                    frame &tab_b(
                        key: "tab_b",
                        item_key: 2u64,
                        a11y_label: "Beta",
                        h: 28px,
                        w: 130px,
                        closable: true,
                        disabled: blocked,
                    ) as part tab
                }
                frame &tab_c(
                    key: "tab_c",
                    item_key: 3u64,
                    a11y_label: "Gamma",
                    h: 28px,
                    w: 130px,
                    closable: true,
                ) as part tab
            }
            fill panel(tab) {
                text(tab.content)
            }
        }
        button &after(key: "after", a11y_label: "After", h: 24px)
    }
}

export component DisclosureTest() {
    col(w: 320px) {
        Accordion(
            items: accordion_rows,
            expanded: expanded,
            multiple: multiple,
            collapsible: false,
            reveal_duration: 0,
            heading_level: 4,
        )
        Collapsible(open <=> disclosure_open, reveal_duration: 0) {
            text("More details")
        }
    }
}

export component ButtonsTest() {
    col(w: 320px, gap: 12px) {
        Button(label: "Save") {
            on activate => emit press_payload("save")
        }
        Button(label: "Commit", hold_ms: 100) {
            on activate => emit press_payload("commit")
        }
    }
}

export component ChoicesTest() {
    col(w: 320px, gap: 8px) {
        Toggle(key: "toggle_trigger", checked <=> pressed)
        ToggleGroup(key: "toggle_group", items: choices, selected <=> toggles, allow_empty: false)
        Checkbox(checked <=> checked)
        CheckboxGroup(items: choices, selected <=> checks, select_all_label: "Select all")
        Switch(checked <=> enabled)
        button &before(key: "before", a11y_label: "Before", h: 24px)
        RadioGroup(items: choices, selected: radio_selection, activation: "manual")
    }
}
"##;

const INDEPENDENT: &str = r#"@fret(1)

struct SpecimenRow {
    id: RowKey
    label: String
    content: String = ""
    disabled: Bool
}

struct SpecimenChoice {
    id: RowKey
    label: String
    disabled: Bool
}

extern readonly rows: List<SpecimenRow>

extern readonly choices: List<SpecimenChoice>

extern enabled: Bool

export component TabsTest() {
    col(w: 320px) {
        button &before(key: "before", a11y_label: "Before", h: 24px)
        tabs &tabs(key: "tabs", value <=> tab_selection, activation: "manual", orientation: .vertical) {
            on close(key: key) => emit close(key)
            col &tabs_list(key: "tabs_list") as part strip {
                text &tab_a("Alpha", key: "tab_a", item_key: first_key, h: 28px, w: 130px, closable: true, hit: .opaque) as part tab
                if (middle) {
                    text &tab_b(
                        "Beta",
                        key: "tab_b",
                        item_key: 2u64,
                        h: 28px,
                        w: 130px,
                        closable: true,
                        disabled: blocked,
                        hit: .opaque,
                    ) as part tab
                }
                text &tab_c("Gamma", key: "tab_c", item_key: 3u64, h: 28px, w: 130px, closable: true, hit: .opaque) as part tab
            }
            text &panel_a("Alpha content", item_key: 1u64, h: 24px) as part panel
            text &panel_b("Beta content", item_key: 2u64, h: 24px) as part panel
            text &panel_c("Gamma content", item_key: 3u64, h: 24px) as part panel
        }
        button &after(key: "after", a11y_label: "After", h: 24px)
    }
}

export component DisclosureTest() {
    col(w: 320px) {
        accordion &accordion_sections(
            key: "accordion_sections",
            value: expanded,
            multiple: multiple,
            collapsible: false,
            reveal_duration: 0,
            heading_level: 4,
        ) {
            col() {
                for row in (rows) key (row.id) {
                    col() {
                        frame() as part heading {
                            text &accordion_toggle(row.label, item_key: row.id, h: 32px) as part trigger
                        }
                        frame &accordion_mark(key: "accordion_mark", w: 14px, h: 14px, hit: .none) @visual_from(&accordion_toggle, .open) {
                            when .open { rotate: 180deg }
                        }
                        text &accordion_body(row.content, item_key: row.id, h: 22px) as part content
                    }
                }
            }
        }
        collapsible(open <=> disclosure_open, reveal_duration: 0) {
            text &collapsible_toggle("Details", key: "collapsible_toggle", w: 180px, h: 28px) as part trigger
            text &collapsible_body("More details", key: "collapsible_body", w: 180px, h: 24px) as part content
        }
    }
}

export component ButtonsTest() {
    row(w: 320px, gap: 12px) {
        base_button() {
            text &button("Save", key: "button", w: 96px, h: 36px) as part trigger {
                on press => emit press_payload("save")
            }
        }
        hold_button(hold_ms: 100) {
            frame &hold_button(key: "hold_button", h: 42px, w: 110px, a11y_label: "Commit") as part trigger {
                on press => emit press_payload("commit")
                frame(align_y: .center) {
                    text &caption("Commit", key: "caption", w: 60px, h: 28px)
                }
            }
        }
    }
}

export component ChoicesTest() {
    col(w: 320px, gap: 8px) {
        toggle(value <=> pressed) {
            text &toggle_trigger("Toggle", key: "toggle_trigger", h: 26px) as part trigger
        }
        toggle_group &toggle_group(key: "toggle_group", value <=> toggles, allow_empty: false) {
            for row in (choices) key (row.id) {
                text &toggle_item(row.label, item_key: row.id, disabled: row.disabled, w: 85px, h: 26px) as part item
            }
        }
        checkbox(value <=> checked) {
            frame &checkbox(key: "checkbox", a11y_label: "Show grid", h: 28px) as part trigger {
                frame &checkbox_glyph(key: "checkbox_glyph", w: 16px, h: 16px, hit: .none) as part glyph
            }
        }
        checkbox_group &checkbox_group(key: "checkbox_group", value <=> checks) {
            text &checkbox_group_all("Select all", key: "checkbox_group_all", h: 26px) as part trigger
            for row in (choices) key (row.id) {
                text &checkbox_group_item(row.label, item_key: row.id, disabled: row.disabled, h: 26px) as part item
            }
        }
        switch(value <=> enabled) {
            frame &switch(key: "switch", a11y_label: "Auto-save", h: 28px) as part trigger {
                frame &switch_thumb(key: "switch_thumb", w: 14px, h: 14px, hit: .none) as part thumb
            }
        }
        button &before(key: "before", a11y_label: "Before", h: 24px)
        radio_group &radio_options(
            key: "radio_options",
            value: radio_selection,
            orientation: .vertical,
            activation: "manual",
        ) {
            for row in (choices) key (row.id) {
                frame &radio_option(item_key: row.id, disabled: row.disabled, a11y_label: row.label, h: 26px) as part item {
                    frame &radio_dot(key: "radio_dot", w: 12px, h: 12px, hit: .none) as part dot
                }
            }
        }
    }
}
"#;

const CONTRACT: &str = r#"
extern readonly accordion_value: RowKey?
extern readonly expanded: List<RowKey>? = "expanded"
extern multiple: Bool = "multiple"
extern tab_selection: RowKey? = "tab_selection"
extern first_key: RowKey = "first_key"
extern middle: Bool = "middle"
extern blocked: Bool = "blocked"
extern radio_selection: RowKey? = "radio_selection"
state disclosure_open: Bool = false
state pressed: Bool = false
state toggles: RowKey = 1u64
state checked: Bool? = null
state checks: List<RowKey> = [1u64]
extern readonly button_action: String?
action press_payload(String) = "press"
action close(RowKey) = "close"
action select(RowKey?) = "select"
"#;

fn mount(source: &str, template: &str) -> FretTester {
    let blueprint = crate::package_fixtures::fixture(&format!("{source}\n{CONTRACT}"));
    let mut store = DataStore::new();
    let rows = |tabs| {
        [(1_u64, "Alpha"), (2, "Beta"), (3, "Gamma")].map(|(key, label)| {
            let mut fields = std::collections::BTreeMap::from([
                ("id".into(), key.into()),
                ("label".into(), label.into()),
                ("content".into(), label.into()),
                ("disabled".into(), false.into()),
            ]);
            if tabs {
                fields.insert("closable".into(), true.into());
            }
            UiValue::Object(Arc::new(fields))
        })
    };
    let choices = [
        (1_u64, "Alpha", false),
        (2, "Beta", true),
        (3, "Gamma", false),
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
    let dock_rows = [(1_u64, "a"), (2, "b"), (3, "c")].map(|(key, label)| {
        UiValue::Object(Arc::new(
            [
                ("id".into(), key.into()),
                ("label".into(), label.into()),
                ("dirty".into(), (key == 2).into()),
                ("closable".into(), true.into()),
                ("close_label".into(), UiValue::Null),
                ("disabled".into(), false.into()),
                ("reorder_target".into(), UiValue::Null),
            ]
            .into(),
        ))
    });
    for (path, value) in [
        ("accordion_rows", UiValue::List(rows(false).into())),
        ("rows", UiValue::List(rows(false).into())),
        ("tab_rows", UiValue::List(rows(true).into())),
        ("choices", UiValue::List(choices.into())),
        ("dock_rows", UiValue::List(dock_rows.into())),
        ("expanded", vec![1_u64.into(), 3_u64.into()].into()),
        ("accordion_value", 3_u64.into()),
        ("button_action", "press".into()),
        ("multiple", true.into()),
        ("tab_selection", 2_u64.into()),
        ("first_key", 1_u64.into()),
        ("middle", true.into()),
        ("blocked", false.into()),
        ("enabled", false.into()),
        ("radio_selection", 1_u64.into()),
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

fn part(ui: &FretTester, root: &str, role: &str, key: u64) -> NodeId {
    let control = ui.base.control(node(ui, root)).unwrap();
    let state = ui.base.state(control).unwrap();
    state
        .parts()
        .iter()
        .find(|part| {
            part.owner.part.0 == role
                && ui
                    .mounted()
                    .unwrap()
                    .active_prop(&ui.store, part.node, "item_key")
                    == Some(UiValue::U64(key))
        })
        .unwrap_or_else(|| panic!("missing {root}/{role}/{key}"))
        .node
}

fn set(ui: &mut FretTester, path: &str, value: impl Into<UiValue>) {
    let id = ui
        .store
        .find_path(path)
        .or_else(|| ui.mounted()?.state_path(None, path))
        .unwrap();
    let value = value.into();
    assert!(
        ui.store.get(id) == Some(&value) || ui.store.set(id, value),
        "could not inject {path}"
    );
    ui.pump(Duration::ZERO).unwrap();
}

fn button(ui: &FretTester, label: &str) -> NodeId {
    unique(
        ui,
        Finder::Role(SemanticsRole::Button).and(Finder::Label(label)),
    )
}

fn button_gesture_targets(ui: &FretTester, source: &str) -> (NodeId, NodeId, NodeId) {
    let save = button(ui, "Save");
    let commit = button(ui, "Commit");
    let caption = if source == OFFICIAL {
        let captions: Vec<_> = crate::package_fixtures::parts(ui, "caption")
            .filter(|&node| {
                std::iter::successors(ui.tree.parent(node), |&ancestor| ui.tree.parent(ancestor))
                    .any(|ancestor| ancestor == commit)
            })
            .collect();
        let &[caption] = captions.as_slice() else {
            panic!("expected one Commit caption")
        };
        caption
    } else {
        ui.tree.find_by_key(commit, "caption").unwrap()
    };
    (save, commit, caption)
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
    let panel = part(&ui, "tabs", "panel", 2);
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
    let mut first_key = 1_u64;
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
                first_key = 4;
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
                    part(&ui, "tabs", "panel", 3)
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
            UiOp::FocusMiddle if !blocked && !removed => Some(2_u64),
            _ => None,
        };
        let requested = if restore {
            let actions = ui.take_output().actions;
            let expected_path = ui.store.find_path("tab_selection").unwrap();
            if !matches!(actions.as_slice(), [UiAction::SetPath {
                source, path, mode: EditMode::Absolute(value), phase: EditPhase::Commit,
                seat: SeatId::PRIMARY, surface, tx, channel: None, ..
            }] if *source == node(&ui, "tabs") && *path == expected_path && *value == UiValue::U64(3)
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
        let current = part(&ui, "tabs", "tab", 2);
        let target = part(&ui, "tabs", "tab", 3);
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
                ] if *source == root && *begun == path && *written == path && *value == UiValue::U64(3)
                    && *surface == ui.tree.surface_origin(ui.root()) && tx == begin && tx.0 != 0),
                "{template}: {actions:?}"
            );
            native.update(&ui);
            assert_eq!(native.node(current).data().is_selected(), Some(true));
            assert_eq!(native.node(target).data().is_selected(), Some(false));
            assert_eq!(ui.store.get(path), Some(&UiValue::U64(2)));

            let outcome = if accept {
                assert!(ui.store.set(path, 3_u64.into()));
                WriteOutcome::Accepted {
                    canonical: 3_u64.into(),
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
    let trigger = button(&ui, "Commands");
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
    let alpha = part(&ui, "accordion_sections", "trigger", 1);
    set(&mut ui, "accordion_value", UiValue::Null);
    native.update(&ui);
    assert_eq!(node(&ui, "accordion_sections"), accordion);
    assert_eq!(part(&ui, "accordion_sections", "trigger", 1), alpha);
    assert_eq!(native.node(alpha).data().is_expanded(), Some(false));
    let id = ui.base.control(accordion).unwrap();
    assert_eq!(
        ui.base.state(id).unwrap().port().mode(),
        fret_base::PortMode::Controlled
    );
    focus(&mut ui, alpha);
    tap(&mut ui, KeyCode::Enter);
    assert_eq!(payloads(&mut ui, "select"), [Some(1_u64.into())]);
    native.update(&ui);
    assert_eq!(native.node(alpha).data().is_expanded(), Some(false));

    let button = button(&ui, "Save");
    for (path, value) in [
        ("blocked", true.into()),
        ("button_action", UiValue::Null),
        ("blocked", false.into()),
        ("button_action", "press".into()),
    ] {
        set(&mut ui, path, value);
        native.update(&ui);
        assert_eq!(
            unique(
                &ui,
                Finder::Role(SemanticsRole::Button).and(Finder::Label("Save"))
            ),
            button
        );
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
    let mut ui = mount(OFFICIAL, "StudioTest");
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
    let selected = part(&ui, "tabs", "tab", 2);
    let close = part(&ui, "tabs", "close", 2);
    let selected_dot = part(&ui, "tabs", "dirty_indicator", 2);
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

    let toggle = unique(
        &ui,
        Finder::Role(SemanticsRole::Button).and(Finder::Label("Inspector")),
    );
    let toggle_style = ui.tree.box_model(toggle).unwrap();
    let body = crate::package_fixtures::part(&ui, "content");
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
    ui.tree.set_forward_focus(
        last,
        Some(fret_core::behaviors::NavTarget::Key("destination".into())),
    );
    assert!(native.deliver(&mut ui, last, Action::Focus));
    assert_eq!(ui.tree.focused(), Some(destination));
    ui.pump(Duration::ZERO).unwrap();
    assert!(ui.take_output().actions.is_empty());
    focus(&mut ui, middle);
    tap(&mut ui, KeyCode::Arrow(NavDirection::Right));
    assert_eq!(ui.tree.focused(), Some(destination));
    assert!(ui.take_output().actions.is_empty());

    for expected in [vec![Some(1_u64.into())], Vec::new()] {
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
        let alpha = part(&ui, root, "trigger", 1);
        let gamma = part(&ui, root, "trigger", 3);
        for multiple in [true, false] {
            set(&mut ui, "multiple", multiple);
            native.update(&ui);
            for (trigger, key, open) in [(alpha, 1, true), (gamma, 3, multiple)] {
                let section = ui.tree.parent(ui.tree.parent(trigger).unwrap()).unwrap();
                let mark = if source == OFFICIAL {
                    ui.tree.find_by_key(trigger, "accordion_glyph").unwrap()
                } else {
                    ui.tree.find_by_key(section, "accordion_mark").unwrap()
                };
                let entry = native.node(trigger);
                assert_eq!(entry.role(), Role::Button);
                assert_eq!(entry.data().is_expanded(), Some(open));
                ui.pump_until_settled().unwrap();
                let angle = ui.tree.transform(mark).map_or(0.0, |t| t.rotation);
                let expected = if open { std::f32::consts::PI } else { 0.0 };
                assert!(
                    (angle - expected).abs() < 0.05,
                    "angle={angle} expected={expected}"
                );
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
        let (button, hold, child) = button_gesture_targets(&ui, source);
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
        let toggle_a = part(&ui, "toggle_group", "item", 1);
        let toggle_c = part(&ui, "toggle_group", "item", 3);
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
                .node(part(&ui, "checkbox_group", "item", 2))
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
            if !matches!(value, UiValue::Bool(_)) {
                let enabled = ui.store.find_path("enabled").unwrap();
                assert!(!ui.store.set(enabled, value.clone()), "accepted {value:?}");
                assert_eq!(ui.store.get(enabled), Some(&UiValue::Bool(checked)));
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
        let alpha = part(&ui, "radio_options", "item", 1);
        let gamma = part(&ui, "radio_options", "item", 3);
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
        set(&mut ui, "radio_selection", 3_u64);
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
    let (button, hold_target, caption) = button_gesture_targets(&buttons, source);
    let disclosure_toggle = node(&disclosure, "collapsible_toggle");
    let alpha_fold = part(&disclosure, "accordion_sections", "trigger", 1);
    let gamma_fold = part(&disclosure, "accordion_sections", "trigger", 3);
    let toggle = node(&choices, "toggle_trigger");
    let checkbox = node(&choices, "checkbox");
    let parent = node(&choices, "checkbox_group_all");
    let switch_node = node(&choices, "switch");
    let gamma_toggle = part(&choices, "toggle_group", "item", 3);
    let alpha_radio = part(&choices, "radio_options", "item", 1);
    let gamma_radio = part(&choices, "radio_options", "item", 3);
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
                            if value { 3_u64 } else { 1_u64 },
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
                    if value { 3_u64 } else { 1_u64 },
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
