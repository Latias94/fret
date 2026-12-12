use std::time::Duration;

use accesskit_consumer::{NodeRef, Tree, TreeChangeHandler};
use fret_a11y::{
    Accessibility, GraftTarget,
    accesskit::{self, Live, Role, TreeId},
};
use fret_base::{CONTROL_TAGS, ControlId, PartId, Toast, ToastTimer};
use fret_core::{
    InputEvent, KeyCode, KeyStroke, NodeId, PointerButton, PointerId, SeatId, UiAction,
    input::PointerPhase, text::TextLayoutCache,
};
use fret_data::{DataStore, UiValue};
use fret_test::{Finder, FretTester};

const IMPORTS: &str = r#"

import "@fret_ui/app/themes/light.fret"
import "@fret_ui/app/components/button.fret"
import "@fret_ui/app/components/dialog.fret"
import "@fret_ui/app/components/confirm_dialog.fret"
import "@fret_ui/app/components/edge_overlays.fret"
import "@fret_ui/app/components/popover.fret"
import "@fret_ui/app/components/tooltip.fret"
import "@fret_ui/app/components/toast.fret"
import "@fret_ui/app/components/progress.fret"
import "@fret_ui/studio/components/color_picker_popover.fret" as studio
import { StudioTokens, studio_dark } from "@fret_ui/studio/themes/dark.fret"
"#;

fn mount(content: &str, official: bool) -> FretTester {
    let imports = if official { IMPORTS } else { "" };
    let source = format!(
        r#"
        @fret(1)

        {imports}
        state shown: Bool = false
        state level: Int = 72
        state maximum: Int = 100
        state extra: Bool = true
        action delegate_open() = "delegate_open"
        action closed() = "closed"
        action dismissed() = "dismissed"
        export component Main() {{
            col(w: 520px, h: 400px, gap: 4px) {{
                button &outside(key: "outside", a11y_label: "Outside", w: 100px, h: 24px)
                {content}
            }}
        }}
        "#
    );
    let blueprint = crate::package_fixtures::fixture(&source);
    let tags = [
        CONTROL_TAGS,
        &[fret_inspector::color::ColorPickerParts::tag(
            "hdr_color_picker",
        )],
    ]
    .concat();
    let mut ui =
        FretTester::mount_with_store(blueprint, "Main", (520.0, 400.0), &tags, DataStore::new())
            .unwrap();
    pump(&mut ui, 0);
    ui
}

fn pump(ui: &mut FretTester, millis: u64) {
    ui.pump(Duration::from_millis(millis)).unwrap();
}

fn find(ui: &FretTester, key: &str) -> NodeId {
    ui.tree
        .find_by_key(ui.root(), key)
        .unwrap_or_else(|| panic!("missing {key}"))
}

fn set(ui: &mut FretTester, path: &str, value: UiValue) {
    let path = ui.mounted().unwrap().state_path(None, path).unwrap();
    assert!(ui.store.set(path, value));
}

fn controller(ui: &FretTester, key: &str) -> ControlId {
    ui.base
        .control(find(ui, key))
        .unwrap_or_else(|| panic!("missing controller {key}"))
}

fn part(ui: &FretTester, control: ControlId, part: &'static str) -> NodeId {
    ui.base
        .state(control)
        .unwrap()
        .part(PartId(part))
        .unwrap_or_else(|| panic!("missing {part} for {control:?}"))
}

fn key(ui: &mut FretTester, key: KeyCode) {
    let stroke = KeyStroke::logical(key, Default::default());
    ui.dispatch(InputEvent::KeyDown {
        stroke: stroke.clone(),
        repeat: false,
    });
    ui.dispatch(InputEvent::KeyUp { stroke });
}

fn point(ui: &FretTester, node: NodeId) -> [f32; 2] {
    let bounds = ui.tree.visual_bounds(node).unwrap();
    [
        bounds.x + bounds.width / 2.0,
        bounds.y + bounds.height / 2.0,
    ]
}

#[derive(Default)]
struct Changes(Vec<(String, Live)>);

impl TreeChangeHandler for Changes {
    fn node_added(&mut self, node: &NodeRef<'_>) {
        if node.live() != Live::Off
            && let Some(label) = node.label()
        {
            self.0.push((label, node.live()));
        }
    }
    fn node_updated(&mut self, _: &NodeRef<'_>, _: &NodeRef<'_>) {}
    fn node_removed(&mut self, _: &NodeRef<'_>) {}
    fn focus_moved(&mut self, _: Option<&NodeRef<'_>>, _: Option<&NodeRef<'_>>) {}
}

#[derive(Default)]
struct Replay {
    bridge: Accessibility,
    text: TextLayoutCache,
    consumer: Option<Tree>,
    changes: Changes,
}

impl Replay {
    fn update(&mut self, ui: &FretTester) {
        if self.consumer.is_none() {
            self.bridge.set_active(true);
        }
        for update in self.bridge.update(
            &ui.tree,
            ui.root(),
            &mut self.text,
            GraftTarget {
                tree_id: TreeId::ROOT,
                scale: 1.0,
            },
        ) {
            if let Some(tree) = &mut self.consumer {
                tree.update_and_process_changes(update, &mut self.changes);
            } else {
                self.consumer = Some(Tree::new(update, true));
            }
        }
    }

    fn get(&self, node: NodeId) -> Option<NodeRef<'_>> {
        self.get_published(self.bridge.published_id(node)?)
    }

    fn get_published(&self, id: accesskit::NodeId) -> Option<NodeRef<'_>> {
        self.consumer
            .as_ref()?
            .state()
            .node_by_tree_local_id(id, TreeId::ROOT)
    }
}

#[derive(Clone, Copy, Debug)]
enum Overlay {
    Dialog,
    Alert,
    Sheet,
    Drawer,
    Popover,
    Tooltip,
    HoverCard,
    ColorPicker,
}

impl Overlay {
    fn key(self) -> &'static str {
        match self {
            Self::Dialog => "dialog",
            Self::Alert => "confirm_dialog",
            Self::Sheet => "sheet",
            Self::Drawer => "drawer",
            Self::Popover => "popover",
            Self::Tooltip => "tooltip",
            Self::HoverCard => "hover_card",
            Self::ColorPicker => "color-picker",
        }
    }

    fn role(self) -> Role {
        match self {
            Self::Alert => Role::AlertDialog,
            Self::Tooltip => Role::Tooltip,
            _ => Role::Dialog,
        }
    }

    fn source(self, official: bool) -> String {
        if official {
            return match self {
                Self::Dialog => r#"Dialog(open <=> shown, title: "Context")"#,
                Self::Alert => r#"ConfirmDialog(open <=> shown, title: "Keep this project?", description: "A description")"#,
                Self::Sheet => r#"Sheet(open <=> shown, swipe: true)"#,
                Self::Drawer => r#"Drawer(open <=> shown)"#,
                Self::Popover => r#"Popover(open <=> shown)"#,
                Self::Tooltip => r#"Tooltip(trigger_label: "Help", message: "A description")"#,
                Self::HoverCard => r#"HoverCard(title: "Context")"#,
                Self::ColorPicker => r#"studio::ColorPickerPopover(open <=> shown)"#,
            }
            .into();
        }
        let tag = match self {
            Self::Alert => "alert_dialog",
            Self::HoverCard => "hover_card",
            _ => self.key(),
        };
        let open = if matches!(self, Self::Tooltip | Self::HoverCard) {
            ""
        } else {
            "open <=> shown"
        };
        let body = if matches!(self, Self::Tooltip | Self::HoverCard) {
            ""
        } else {
            match self {
                Self::Alert => {
                    r#"
button(a11y_label: "Keep") as part safe_action
"#
                }
                _ => {
                    r#"
button(a11y_label: "Close") as part close
"#
                }
            }
        };
        format!(
            r##"
            {tag} &{handle}(key: "{key}", {open}) {{
                frame() {{
                    button(a11y_label: "Help", w: 110px, h: 32px) as part trigger
                }}
                frame() {{
                    col(w: 170px, h: 72px, labelled_by: &heading, described_by: &message) as part content {{
                        frame() {{
                            text &heading("Context")
                        }}
                        text &message("A description")
                        {body}
                    }}
                }}
            }}
            "##,
            handle = tag,
            key = self.key(),
        )
    }
}

#[test]
fn both_skins_replay_modal_anchored_and_hover_semantics() {
    for overlay in [
        Overlay::Dialog,
        Overlay::Alert,
        Overlay::Sheet,
        Overlay::Drawer,
        Overlay::Popover,
        Overlay::Tooltip,
        Overlay::HoverCard,
        Overlay::ColorPicker,
    ] {
        for official in [true, false] {
            if !official && matches!(overlay, Overlay::ColorPicker) {
                continue;
            }
            let mut ui = mount(&overlay.source(official), official);
            let mut replay = Replay::default();
            replay.update(&ui);
            let id = controller(&ui, overlay.key());
            let trigger = part(&ui, id, "trigger");
            let content = part(&ui, id, "content");
            assert!(replay.get(content).is_none(), "{overlay:?}");
            let label = replay.get(trigger).unwrap().label();
            if matches!(overlay, Overlay::Tooltip | Overlay::HoverCard) {
                let point = point(&ui, trigger);
                ui.dispatch(PointerPhase::Move([0.0; 2]).at(PointerId::Mouse, point));
                pump(&mut ui, 520);
            } else {
                let root = ui.root();
                assert!(ui.tree.set_focus_for_seat(root, SeatId::PRIMARY, trigger));
                key(&mut ui, KeyCode::Enter);
                pump(&mut ui, 160);
            }
            replay.update(&ui);
            let panel = replay
                .get(content)
                .unwrap_or_else(|| panic!("no {overlay:?} panel, official={official}"));
            let panel_id = panel.locate().0;
            assert_eq!(panel.data().role(), overlay.role());
            if matches!(overlay, Overlay::Alert) {
                let safe = part(&ui, id, "safe_action");
                assert_eq!(ui.tree.focused(), Some(safe));
                assert!(!panel.data().described_by().is_empty());
                for phase in [
                    PointerPhase::Down(PointerButton::Primary),
                    PointerPhase::Up(PointerButton::Primary),
                ] {
                    ui.dispatch(phase.at(PointerId::Mouse, [510.0, 390.0]));
                }
                pump(&mut ui, 0);
                assert!(ui.tree.layers().contains(content));
            }
            if matches!(overlay, Overlay::Tooltip) {
                let anchor = replay.get(trigger).unwrap();
                assert_eq!(anchor.label().as_deref(), label.as_deref());
                assert_eq!(anchor.data().described_by(), [panel_id]);
            }
            key(&mut ui, KeyCode::Escape);
            pump(&mut ui, 0);
            replay.update(&ui);
            assert!(
                replay.get(content).is_none(),
                "{overlay:?} still exposed during exit"
            );
            assert!(replay.get_published(panel_id).is_none());
        }
    }
}

#[test]
fn callback_popover_uses_the_same_trigger_and_dismissal_contract() {
    for dismiss in [KeyCode::Escape, KeyCode::Tab, KeyCode::Enter] {
        let mut ui = mount(
            r#"
Popover(open: shown, request_open: true, request_dismiss: true) {
    on open => emit delegate_open()
    on dismiss => emit dismissed()
    fill body {
        button &inside(key: "inside", a11y_label: "Inside", autofocus: true)
    }
}
button &next(key: "next", a11y_label: "Next", w: 100px, h: 24px)
"#,
            true,
        );
        let id = controller(&ui, "popover");
        let trigger = part(&ui, id, "trigger");
        let content = part(&ui, id, "content");
        let root = ui.root();
        assert!(ui.tree.set_focus_for_seat(root, SeatId::PRIMARY, trigger));
        key(&mut ui, KeyCode::Enter);
        assert_eq!(ui.take_output().actions.len(), 1);
        assert!(!ui.tree.layers().contains(content));
        set(&mut ui, "shown", UiValue::Bool(true));
        pump(&mut ui, 150);
        assert!(ui.tree.layers().contains(content));
        if dismiss == KeyCode::Enter {
            for phase in [
                PointerPhase::Down(PointerButton::Primary),
                PointerPhase::Up(PointerButton::Primary),
            ] {
                ui.dispatch(phase.at(PointerId::Mouse, [490.0, 380.0]));
            }
        } else {
            if dismiss == KeyCode::Tab {
                let inside = find(&ui, "inside");
                assert!(ui.tree.set_focus_for_seat(root, SeatId::PRIMARY, inside));
            }
            key(&mut ui, dismiss.clone());
        }
        pump(&mut ui, 0);
        let output = ui.take_output();
        assert!(
            matches!(&output.actions[..], [UiAction::Trigger { source, .. }] if *source == content),
            "{dismiss:?}: {:?}",
            output.actions
        );
        assert!(ui.tree.layers().contains(content));
        if dismiss == KeyCode::Tab {
            assert_eq!(ui.tree.focused(), Some(find(&ui, "next")));
        }
        let focus = ui.tree.focused();
        set(&mut ui, "shown", UiValue::Bool(false));
        pump(&mut ui, 200);
        pump(&mut ui, 200);
        assert!(!ui.tree.layers().contains(content));
        assert!(ui.take_output().actions.is_empty());
        if dismiss == KeyCode::Tab {
            assert_eq!(ui.tree.focused(), focus);
        }
    }
}

#[test]
fn dialog_close_and_dismiss_use_single_events_in_all_delegation_modes() {
    for (request_dismiss, request_close) in
        [(false, false), (false, true), (true, false), (true, true)]
    {
        for gesture in ["dialog_close", "dialog_cancel", "escape", "backdrop"] {
            let mut ui = mount(
                &format!(
                    r#"
Dialog(open <=> shown, show_cancel: true, request_dismiss: {request_dismiss}, request_close: {request_close}) {{
    on close => emit closed()
    on dismiss => emit dismissed()
}}
"#
                ),
                true,
            );
            set(&mut ui, "shown", UiValue::Bool(true));
            pump(&mut ui, 180);
            let id = controller(&ui, "dialog");
            assert!(ui.base.overlay_state(&ui.tree, id).unwrap().presented);
            ui.take_output();
            if gesture == "escape" {
                key(&mut ui, KeyCode::Escape);
            } else {
                let position = if gesture == "backdrop" {
                    [490.0, 380.0]
                } else {
                    point(&ui, find(&ui, gesture))
                };
                for phase in [
                    PointerPhase::Down(PointerButton::Primary),
                    PointerPhase::Up(PointerButton::Primary),
                ] {
                    ui.dispatch(phase.at(PointerId::Mouse, position));
                }
            }
            pump(&mut ui, 0);
            let output = ui.take_output();
            let count = |name| {
                output
                    .actions
                    .iter()
                    .filter(|action| {
                        matches!(action, UiAction::Trigger { action, .. }
                        if ui.store.action_interner().resolve(*action) == Some(name))
                    })
                    .count()
            };
            let explicit = matches!(gesture, "dialog_close" | "dialog_cancel");
            let remains_open = request_dismiss || (explicit && request_close);
            assert_eq!(
                (count("closed"), count("dismissed")),
                (
                    usize::from(explicit || !request_dismiss),
                    usize::from(!explicit && request_dismiss)
                ),
                "{gesture} with request_dismiss={request_dismiss}, request_close={request_close}"
            );
            let shown = ui.mounted().unwrap().state_path(None, "shown").unwrap();
            assert_eq!(ui.store.get(shown), Some(&UiValue::Bool(remains_open)));
            assert_eq!(
                ui.base.overlay_state(&ui.tree, id).unwrap().presented,
                remains_open
            );
        }
    }
}

#[test]
fn one_way_dialog_closes_once_from_a_custom_footer_button() {
    let mut ui = mount(
        r#"
Dialog(open: shown, request_close: false, request_dismiss: false) {
    on close => {
                set shown = false
                emit closed()
            }
    fill footer {
        row(a11y_label: "Done", skin: ButtonSkin(variant: .Outline)) as part close {
            text("Done", selectable: false)
        }
    }
}
"#,
        true,
    );
    set(&mut ui, "shown", UiValue::Bool(true));
    pump(&mut ui, 180);
    let dialog = controller(&ui, "dialog");
    assert!(ui.base.overlay_state(&ui.tree, dialog).unwrap().presented);
    let footer_button = super::common::unique(
        &ui,
        Finder::Label("Done").and(Finder::Role(fret_core::semantics::SemanticsRole::Button)),
    );
    let position = point(&ui, footer_button);
    ui.take_output();
    for phase in [
        PointerPhase::Down(PointerButton::Primary),
        PointerPhase::Up(PointerButton::Primary),
    ] {
        ui.dispatch(phase.at(PointerId::Mouse, position));
    }
    pump(&mut ui, 180);
    let output = ui.take_output();
    let closed = output.actions.iter().filter(|action| {
        matches!(action, UiAction::Trigger { action, .. }
            if ui.store.action_interner().resolve(*action) == Some("closed"))
    });
    assert_eq!(closed.count(), 1);
    assert!(!ui.base.overlay_state(&ui.tree, dialog).unwrap().presented);
}

#[test]
fn migrated_trigger_slots_accept_siblings_and_conditional_roots() {
    for (component, controller_key) in [
        ("Dialog(open <=> shown, attached: true)", "dialog"),
        (
            "ConfirmDialog(open <=> shown, attached: true)",
            "confirm_dialog",
        ),
        ("Sheet(open <=> shown, attached: true)", "sheet"),
        ("Drawer(open <=> shown, attached: true)", "drawer"),
        ("Popover(open <=> shown, attached: true)", "popover"),
        (r#"Tooltip(message: "Helpful", attached: true)"#, "tooltip"),
        ("HoverCard(attached: true)", "hover_card"),
        (
            "studio::ColorPickerPopover(open <=> shown, attached: true)",
            "color-picker",
        ),
    ] {
        let trigger_fill = if controller_key == "tooltip" {
            "fill trigger(tooltip_text: tooltip_text) {"
        } else {
            "fill trigger {"
        };
        let mut ui = mount(
            &format!(
                r#"
                {component} {{
                    {trigger_fill}
                        button &first(key: "first", a11y_label: "First", w: 80px, h: 28px)
                        if extra {{
                            button &second(key: "second", a11y_label: "Second", w: 80px, h: 28px)
                        }}
                    }}
                }}
                "#
            ),
            true,
        );
        let id = controller(&ui, controller_key);
        let trigger = part(&ui, id, "trigger");
        assert_eq!(
            ui.tree.focus_mode(trigger),
            fret_core::FocusMode::None,
            "{component}"
        );
        assert_eq!(
            ui.tree.semantic_node(trigger).unwrap().role,
            fret_core::semantics::SemanticsRole::Box
        );
        find(&ui, "first");
        find(&ui, "second");
        set(&mut ui, "extra", UiValue::Bool(false));
        pump(&mut ui, 0);
        assert!(ui.tree.find_by_key(ui.root(), "second").is_none());
        let first = find(&ui, "first");
        let root = ui.root();
        assert!(ui.tree.set_focus_for_seat(root, SeatId::PRIMARY, first));
        match controller_key {
            "tooltip" | "hover_card" => {
                let position = point(&ui, first);
                ui.dispatch(PointerPhase::Move([0.0; 2]).at(PointerId::Mouse, position));
                pump(&mut ui, 520);
            }
            _ => {
                key(&mut ui, KeyCode::Enter);
                pump(&mut ui, 0);
            }
        }
        assert!(
            ui.base.overlay_state(&ui.tree, id).unwrap().presented,
            "{controller_key}: {:?}, trigger={:?}, child={:?}, hit={:?}",
            ui.base.overlay_state(&ui.tree, id),
            ui.tree.visual_bounds(trigger),
            ui.tree.visual_bounds(first),
            ui.tree.hit_test(root, point(&ui, first)),
        );
    }
}

#[test]
fn app_edge_panels_place_and_slide_from_the_resolved_edge() {
    use fret_core::layout::Direction;

    for (side, direction, edge) in [
        ("start", Direction::Ltr, "left"),
        ("end", Direction::Ltr, "right"),
        ("start", Direction::Rtl, "right"),
        ("end", Direction::Rtl, "left"),
        ("left", Direction::Rtl, "left"),
        ("top", Direction::Ltr, "top"),
        ("bottom", Direction::Ltr, "bottom"),
    ] {
        for (component, controller_key) in [("Sheet", "sheet"), ("Drawer", "drawer")] {
            let mut ui = mount(
                &format!(r#"{component}(open <=> shown, side: "{side}")"#),
                true,
            );
            ui.tree.set_root_language(direction, None);
            pump(&mut ui, 0);
            let panel = part(&ui, controller(&ui, controller_key), "content");
            assert_eq!(ui.tree.state_attr(panel, "data-edge"), Some(edge));
            set(&mut ui, "shown", UiValue::Bool(true));
            pump(&mut ui, 0);
            let initial = ui.tree.visual_bounds(panel).unwrap();
            ui.pump_until_settled().unwrap();
            let settled = ui.tree.visual_bounds(panel).unwrap();
            let (axis, direction, edge_position, viewport_edge, cross_extent) = match edge {
                "left" => (0, -1.0, settled.x, 0.0, settled.height),
                "right" => (0, 1.0, settled.x + settled.width, 520.0, settled.height),
                "top" => (1, -1.0, settled.y, 0.0, settled.width),
                "bottom" => (1, 1.0, settled.y + settled.height, 400.0, settled.width),
                _ => unreachable!(),
            };
            let delta = [initial.x - settled.x, initial.y - settled.y];
            assert!(
                delta[axis] * direction > 0.0,
                "{component} {side}: {initial:?} -> {settled:?}"
            );
            assert_eq!(delta[1 - axis], 0.0, "{component} {side}");
            assert_eq!(edge_position, viewport_edge, "{component} {side}");
            assert_eq!(cross_extent, [400.0, 520.0][axis], "{component} {side}");
        }
    }
}

#[test]
fn app_dialogs_and_popover_contain_tall_bodies() {
    for (component, controller_key, footer_key) in [
        (
            "Dialog(open <=> shown, show_cancel: true)",
            "dialog",
            "dialog_cancel",
        ),
        (
            "ConfirmDialog(open <=> shown)",
            "confirm_dialog",
            "confirm_dialog_cancel",
        ),
        ("Popover(open <=> shown)", "popover", "popover_footer"),
    ] {
        let footer_slot = if controller_key == "popover" {
            r#"fill footer { button(key: "popover_footer", a11y_label: "Done") }"#
        } else {
            ""
        };
        let mut ui = mount(
            &format!(
                r#"
                {component} {{
                    fill body {{
                        frame(key: "tall_body", w: 100%, h: 700px)
                    }}
                    {footer_slot}
                }}
                "#
            ),
            true,
        );
        set(&mut ui, "shown", UiValue::Bool(true));
        ui.pump_until_settled().unwrap();
        let panel = part(&ui, controller(&ui, controller_key), "content");
        let body = find(&ui, "tall_body");
        let scroll = ui.tree.parent(body).unwrap();
        let footer = find(&ui, footer_key);
        let panel_bounds = ui.tree.visual_bounds(panel).unwrap();
        assert!(
            ui.tree.scroll_limit(scroll)[1] > 0.0,
            "{component}: body={:?} scroll={:?} tag={:?} panel={panel_bounds:?}",
            ui.tree.bounds(body),
            ui.tree.bounds(scroll),
            ui.mounted().unwrap().tag(scroll)
        );
        assert!(panel_bounds.y >= 0.0 && panel_bounds.y + panel_bounds.height <= 400.0);
        if controller_key == "popover" {
            let placement = ui.tree.layer_placement(panel).unwrap();
            assert!(panel_bounds.height <= placement.available_size[1]);
            assert!(ui.tree.set_scroll_offset(scroll, [0.0, 700.0]));
            pump(&mut ui, 0);
        }
        let footer_bounds = ui.tree.visual_bounds(footer).unwrap();
        assert!(footer_bounds.y >= panel_bounds.y, "{component}");
        assert!(
            footer_bounds.y + footer_bounds.height <= panel_bounds.y + panel_bounds.height,
            "{component}: {footer_bounds:?} outside {panel_bounds:?}"
        );
    }
}

#[test]
fn stationary_scroll_anchor_does_not_keep_frames_running() {
    let mut ui = mount(
        r#"
scroll_view &scroller(key: "scroller", w: 280px, h: 120px, axis: .y) {
    col(h: 300px) {
        frame(h: 40px)
        Popover(open <=> shown)
    }
}
"#,
        true,
    );
    let scroll = find(&ui, "scroller");
    assert!(ui.tree.set_scroll_offset(scroll, [0.0, 20.0]));
    set(&mut ui, "shown", UiValue::Bool(true));
    let frame = ui.pump_until_settled().unwrap();
    assert!(!frame.motion_busy);
    let id = controller(&ui, "popover");
    assert!(ui.base.overlay_state(&ui.tree, id).unwrap().presented);
}

#[test]
fn empty_tooltip_keeps_the_custom_trigger_parameter() {
    for message in ["", "Helpful"] {
        let mut ui = mount(
            &format!(
                r#"
Tooltip(message: "{message}") {{
    fill trigger(tooltip_text) {{
        button &custom(key: "custom", a11y_label: f"Help: {{tooltip_text}}!")
    }}
}}
"#
            ),
            true,
        );
        let trigger = find(&ui, "custom");
        let label = format!("Help: {message}!");
        assert_eq!(
            ui.tree.semantic_node(trigger).unwrap().label.as_deref(),
            Some(label.as_str())
        );
        let tooltip = find(&ui, "tooltip");
        assert_eq!(ui.base.control(tooltip).is_none(), message.is_empty());
        let point = point(&ui, trigger);
        ui.dispatch(PointerPhase::Move([0.0; 2]).at(PointerId::Mouse, point));
        pump(&mut ui, 500);
        assert_eq!(
            ui.tree.surface_layers(ui.root()).next().is_none(),
            message.is_empty()
        );
    }
}

#[test]
fn modal_alert_role_and_confirm_footer_replacement_remain_public() {
    for (source, id, panel) in [
        (
            r#"
Dialog(open <=> shown, role: .AlertDialog) {
    override part content { opacity: 0.5 }
}
"#,
            "dialog",
            "content",
        ),
        (
            r#"
ConfirmDialog(open <=> shown) {
    override part content { opacity: 0.5 }
    fill footer {
        button &custom(key: "custom", a11y_label: "Custom action")
    }
}
"#,
            "confirm_dialog",
            "content",
        ),
    ] {
        let mut ui = mount(source, true);
        set(&mut ui, "shown", UiValue::Bool(true));
        ui.pump_until_settled().unwrap();
        let content = part(&ui, controller(&ui, id), "content");
        assert_eq!(
            ui.tree.semantic_node(content).unwrap().role,
            fret_core::semantics::SemanticsRole::AlertDialog
        );
        let panel = crate::package_fixtures::part(&ui, panel);
        assert_eq!(
            ui.tree.style(panel).unwrap().opacity,
            0.5,
            "{id}: node={panel:?} content={content:?}"
        );
        if id == "confirm_dialog" {
            find(&ui, "custom");
            assert!(
                ui.tree
                    .find_by_key(ui.root(), "confirm_dialog_cancel")
                    .is_none()
            );
            for phase in [
                PointerPhase::Down(PointerButton::Primary),
                PointerPhase::Up(PointerButton::Primary),
            ] {
                ui.dispatch(phase.at(PointerId::Mouse, [510.0, 390.0]));
            }
            assert!(ui.tree.layers().contains(content));
        }
    }
}

#[test]
fn expanded_cards_have_distinct_rects_and_urgent_events_have_no_slot_dependency() {
    let raw = r#"
toast_viewport &toast_viewport(key: "toast_viewport", gap: 3px) {
    frame() {
        button(a11y_label: "Expand", w: 120px, h: 20px) as part trigger
    }
    col(gap: 4px) {
        row(h: 60px) as part item {
            text("") as part message
            frame() {
                button(a11y_label: "Dismiss") as part toast_dismiss
            }
        }
        row(h: 45px) as part item {
            text("") as part message
            button(a11y_label: "Dismiss") as part toast_dismiss
        }
    }
}
"#;
    for (source, official) in [(r#"ToastViewport()"#, true), (raw, false)] {
        let mut ui = mount(source, official);
        let mut replay = Replay::default();
        replay.update(&ui);
        let viewport = controller(&ui, "toast_viewport");
        let first = ui
            .base
            .push_toast(
                &mut ui.tree,
                viewport,
                Toast::new("Persistent notification", None),
            )
            .unwrap();
        let mut urgent = Toast::new("Important notification after persistent one", None);
        urgent.urgent = true;
        let second = ui.base.push_toast(&mut ui.tree, viewport, urgent).unwrap();
        pump(&mut ui, 0);
        replay.update(&ui);
        assert!(replay.changes.0.contains(&(
            "Important notification after persistent one".into(),
            Live::Assertive
        )));
        let second_node = ui
            .base
            .toast_presentations(viewport)
            .find(|card| card.id == second)
            .unwrap()
            .node
            .unwrap();
        assert!(replay.get(second_node).is_none());
        let root = ui.root();
        let expand = part(&ui, viewport, "trigger");
        assert!(ui.tree.set_focus_for_seat(root, SeatId::PRIMARY, expand));
        key(&mut ui, KeyCode::Enter);
        pump(&mut ui, 0);
        replay.update(&ui);
        let first_node = ui
            .base
            .toast_presentations(viewport)
            .find(|card| card.id == first)
            .unwrap()
            .node
            .unwrap();
        assert!(replay.get(second_node).is_some());
        assert!(
            ui.tree
                .visual_bounds(first_node)
                .unwrap()
                .intersection(ui.tree.visual_bounds(second_node).unwrap())
                .is_none()
        );
        let old = ui.tree.semantics_id(first_node);
        let old_access = replay.get(first_node).unwrap().locate().0;
        let first_dismiss = toast_dismiss(&ui, viewport, first_node);
        assert!(
            ui.tree
                .set_focus_for_seat(root, SeatId::PRIMARY, first_dismiss)
        );
        assert!(ui.base.dismiss_toast(&mut ui.tree, viewport, first));
        pump(&mut ui, 0);
        replay.update(&ui);
        assert!(replay.get(first_node).is_none());
        assert!(replay.get_published(old_access).is_none());
        let focus = ui.tree.focused().unwrap();
        assert!(
            std::iter::successors(Some(focus), |&node| ui.tree.parent(node))
                .any(|node| node == second_node)
        );
        for _ in 0..4 {
            pump(&mut ui, 60);
        }
        replay.update(&ui);
        assert!(ui.tree.node_for_semantics_id(old).is_none());
        assert!(replay.get(second_node).is_some());
    }
}

fn toast_dismiss(ui: &FretTester, viewport: ControlId, card: NodeId) -> NodeId {
    let mut buttons = ui
        .base
        .state(viewport)
        .unwrap()
        .parts()
        .iter()
        .filter(|binding| {
            binding.owner.part == PartId("toast_dismiss")
                && std::iter::successors(ui.tree.parent(binding.node), |&node| ui.tree.parent(node))
                    .any(|node| node == card)
        });
    let button = buttons
        .next()
        .expect("toast must expose its dismiss button")
        .node;
    assert!(buttons.next().is_none());
    button
}

#[test]
fn first_accesskit_snapshot_includes_urgent_toast_behind_persistent_card() {
    let mut ui = mount(r#"ToastViewport()"#, true);
    let viewport = controller(&ui, "toast_viewport");
    ui.base
        .push_toast(&mut ui.tree, viewport, Toast::new("Persistent", None))
        .unwrap();
    let mut toast = Toast::new("Urgent before subscription", None);
    toast.urgent = true;
    let urgent = ui.base.push_toast(&mut ui.tree, viewport, toast).unwrap();
    pump(&mut ui, 0);
    let card = ui
        .base
        .toast_presentations(viewport)
        .find(|entry| entry.id == urgent)
        .unwrap()
        .node
        .unwrap();
    let mut replay = Replay::default();
    replay.update(&ui);
    assert!(replay.get(card).is_none());
    let published = ui
        .tree
        .children(find(&ui, "toast_viewport"))
        .iter()
        .filter_map(|&node| replay.get(node))
        .filter(|node| {
            node.live() == Live::Assertive
                && node.label().as_deref() == Some("Urgent before subscription")
        })
        .count();
    assert_eq!(published, 1);
}

#[test]
fn collapsed_toast_dismiss_promotes_focus_and_reserves_the_exit_row() {
    let mut ui = mount(r#"ToastViewport()"#, true);
    let viewport = controller(&ui, "toast_viewport");
    let first = ui
        .base
        .push_toast(&mut ui.tree, viewport, Toast::new("First", None))
        .unwrap();
    let second = ui
        .base
        .push_toast(&mut ui.tree, viewport, Toast::new("Second", None))
        .unwrap();
    pump(&mut ui, 0);
    let node = |ui: &FretTester, id| {
        ui.base
            .toast_presentations(viewport)
            .find(|card| card.id == id)
            .unwrap()
            .node
            .unwrap()
    };
    let exiting = node(&ui, first);
    let promoted = node(&ui, second);
    let root = ui.root();
    let outside = find(&ui, "outside");
    assert!(ui.tree.set_focus_for_seat(root, SeatId::PRIMARY, outside));
    let target = toast_dismiss(&ui, viewport, exiting);
    let point = point(&ui, target);
    ui.dispatch(PointerPhase::Down(PointerButton::Primary).at(PointerId::Mouse, point));
    assert_eq!(ui.tree.focused(), Some(target));
    ui.dispatch(PointerPhase::Up(PointerButton::Primary).at(PointerId::Mouse, point));
    assert_eq!(
        ui.tree.focused(),
        Some(toast_dismiss(&ui, viewport, promoted))
    );
    let check = |ui: &FretTester| {
        assert!(ui.tree.animation_running(exiting));
        assert!(
            ui.tree
                .visual_bounds(exiting)
                .unwrap()
                .intersection(ui.tree.visual_bounds(promoted).unwrap())
                .is_none()
        );
    };
    pump(&mut ui, 0);
    check(&ui);
    let expand = part(&ui, viewport, "trigger");
    assert!(ui.tree.set_focus_for_seat(root, SeatId::PRIMARY, expand));
    key(&mut ui, KeyCode::Enter);
    pump(&mut ui, 0);
    assert_eq!(ui.tree.state_attr(promoted, "data-expanded"), Some("true"));
    check(&ui);
}

#[test]
fn app_toast_gap_pauses_timers_and_reused_cards_fade_in() {
    let mut ui = mount("ToastViewport()", true);
    let viewport = controller(&ui, "toast_viewport");
    let timeout = Some(Duration::from_secs(5));
    let first = ui
        .base
        .push_toast(&mut ui.tree, viewport, Toast::new("First", timeout))
        .unwrap();
    let second = ui
        .base
        .push_toast(&mut ui.tree, viewport, Toast::new("Second", timeout))
        .unwrap();
    pump(&mut ui, 0);
    let root = ui.root();
    assert!(
        ui.tree
            .set_focus_for_seat(root, SeatId::PRIMARY, part(&ui, viewport, "trigger"))
    );
    key(&mut ui, KeyCode::Enter);
    let outside = find(&ui, "outside");
    assert!(ui.tree.set_focus_for_seat(root, SeatId::PRIMARY, outside));
    for _ in 0..3 {
        pump(&mut ui, 60);
    }

    let card = |ui: &FretTester, id| {
        ui.base
            .toast_presentations(viewport)
            .find(|card| card.id == id)
            .unwrap()
            .node
            .unwrap()
    };
    let slot = card(&ui, first);
    let front = ui.tree.bounds(slot).unwrap();
    let back = ui.tree.bounds(card(&ui, second)).unwrap();
    let gap = [
        front.x + front.width / 2.0,
        (back.y + back.height + front.y) / 2.0,
    ];
    assert!(back.y + back.height < gap[1] && gap[1] < front.y);
    for position in [point(&ui, slot), gap] {
        ui.dispatch(PointerPhase::Move([0.0, -8.0]).at(PointerId::Mouse, position));
        pump(&mut ui, 16);
        let timers: Vec<_> = ui
            .base
            .toast_presentations(viewport)
            .map(|card| card.timer)
            .collect();
        assert!(
            timers
                .iter()
                .all(|timer| matches!(timer, ToastTimer::Paused(_))),
            "{position:?}, gap={gap:?}, hit={:?}, deck={:?}: {timers:?}",
            ui.tree.hit_test(root, position),
            ui.tree.bounds(find(&ui, "toast_viewport")),
        );
    }
    ui.dispatch(PointerPhase::Move([0.0; 2]).at(PointerId::Mouse, [0.0, 0.0]));
    pump(&mut ui, 16);
    assert!(
        ui.base
            .toast_presentations(viewport)
            .all(|card| matches!(card.timer, ToastTimer::Running(_)))
    );

    assert!(ui.base.dismiss_toast(&mut ui.tree, viewport, first));
    for _ in 0..4 {
        pump(&mut ui, 60);
    }
    let next = ui
        .base
        .push_toast(&mut ui.tree, viewport, Toast::new("New occupant", None))
        .unwrap();
    pump(&mut ui, 0);
    assert_eq!(card(&ui, next), slot);
    assert!(ui.tree.style(slot).unwrap().opacity < 1.0);
    pump(&mut ui, 60);
    let halfway = ui.tree.style(slot).unwrap().opacity;
    assert!(halfway > 0.01 && halfway < 1.0);
    pump(&mut ui, 60);
    assert_eq!(ui.tree.style(slot).unwrap().opacity, 1.0);
}

#[test]
fn app_expanded_toast_viewport_releases_the_underlying_hit_target_after_exit() {
    let mut ui = mount(
        r#"
stack(w: 100%, h: 1fr) {
    button(key: "under_toasts", w: 100%, h: 100%) {
        on click => emit closed()
    }
    ToastViewport()
}
"#,
        true,
    );
    let viewport = controller(&ui, "toast_viewport");
    let toast = ui
        .base
        .push_toast(&mut ui.tree, viewport, Toast::new("Saved", None))
        .unwrap();
    pump(&mut ui, 0);
    let root = ui.root();
    assert!(ui.tree.set_focus_in(root, part(&ui, viewport, "trigger")));
    key(&mut ui, KeyCode::Enter);
    pump(&mut ui, 120);
    let deck = find(&ui, "toast_viewport");
    assert_eq!(ui.tree.state_attr(deck, "data-state"), Some("expanded"));
    let card = ui
        .base
        .toast_presentations(viewport)
        .next()
        .unwrap()
        .node
        .unwrap();
    assert_ne!(
        ui.tree.hit_test(root, point(&ui, card)),
        Some(find(&ui, "under_toasts"))
    );

    assert!(ui.base.dismiss_toast(&mut ui.tree, viewport, toast));
    for _ in 0..4 {
        pump(&mut ui, 60);
    }
    assert!(ui.base.toast_presentations(viewport).next().is_none());
    assert_eq!(ui.tree.state_attr(deck, "data-state"), Some("expanded"));
    let bounds = ui.tree.bounds(deck).unwrap();
    assert!(bounds.width > 0.0 && bounds.height > 0.0);
    let point = [
        bounds.x + bounds.width / 2.0,
        bounds.y + bounds.height / 2.0,
    ];
    let underlying = find(&ui, "under_toasts");
    assert_eq!(ui.tree.hit_test(root, point), Some(underlying));
    let _ = ui.take_output();
    for phase in [
        PointerPhase::Down(PointerButton::Primary),
        PointerPhase::Up(PointerButton::Primary),
    ] {
        ui.dispatch(phase.at(PointerId::Mouse, point));
    }
    assert!(
        matches!(ui.take_output().actions.as_slice(), [UiAction::Trigger { source, action, .. }]
        if *source == underlying && ui.store.action_interner().resolve(*action) == Some("closed"))
    );
}

#[test]
fn normalized_meter_values_match_the_live_consumer_in_both_skins() {
    let raw = r#"
meter &meter(
    key: "meter",
    minimum: 0,
    maximum: maximum,
    value: level,
    low: 20,
    high: 60,
    optimum: 10,
    aria_valuetext: "72%",
    labelled_by: &label,
) {
    row() {
        text &label("Limit")
        text &reading("") as part value
    }
    frame() {
        frame(w: 120px, h: 10px) as part fill
    }
}
"#;
    for (source, official) in [
        (
            r#"Meter(key: "meter", label: "Limit", value: level, max: maximum, low: 20, high: 60, optimum: 10, value_text: "72%")"#,
            true,
        ),
        (raw, false),
    ] {
        let mut ui = mount(source, official);
        let root = meter_root(&ui);
        let fill = part(&ui, ui.base.control(root).unwrap(), "fill");
        let mut replay = Replay::default();
        replay.update(&ui);
        let meter = replay.get(root).unwrap();
        assert_eq!(meter.data().role(), Role::Meter);
        assert_eq!(meter.label().as_deref(), Some("Limit"));
        assert_eq!(meter.data().numeric_value(), Some(72.0));
        assert_eq!(meter.data().value(), Some("72%"));
        assert_eq!(
            ui.tree.state_attr(fill, "data-quality"),
            Some("least-optimal")
        );
        assert_eq!(ui.tree.state_attr(fill, "data-fill"), Some("0.72"));
        set(&mut ui, "maximum", UiValue::I64(0));
        pump(&mut ui, 0);
        replay.update(&ui);
        let meter = replay.get(root).unwrap();
        assert_eq!(meter.data().numeric_value(), None);
        assert_eq!(meter.data().value(), Some("Unavailable"));
        assert_eq!(meter.data().invalid(), Some(accesskit::Invalid::True));
        assert_eq!(
            ui.tree.state_attr(fill, "data-readout"),
            Some("Unavailable")
        );
    }
}

fn meter_root(ui: &FretTester) -> NodeId {
    super::common::unique(ui, Finder::Role(fret_core::semantics::SemanticsRole::Meter))
}

#[derive(Debug, Clone, Copy)]
enum UiOp {
    Open,
    Close,
    Push,
    Urgent,
    Dismiss,
    Expand,
    InvalidateMeter,
    RestoreMeter,
    Advance,
}

fn replay_ops(official: bool, ops: &[UiOp]) -> Result<(), &'static str> {
    let source = if official {
        r#"
Dialog(open <=> shown)
ToastViewport()
Meter(key: "meter", value: level, max: maximum)
"#
    } else {
        r#"
dialog &dialog(key: "dialog", open <=> shown) {
    frame() {
        frame(w: 160px, h: 72px) as part content {
            text("Independent panel")
        }
    }
}
toast_viewport &toast_viewport(key: "toast_viewport") {
    frame() {
        button(a11y_label: "Expand") as part trigger
    }
    col() {
        frame() as part item {
            text("") as part message
        }
        frame() as part item {
            text("") as part message
        }
    }
}
meter &meter(key: "meter", value: level, maximum: maximum) {
    frame() {
        text("") as part value
    }
}
"#
    };
    let mut ui = mount(source, official);
    let dialog = controller(&ui, "dialog");
    let content = part(&ui, dialog, "content");
    let viewport = controller(&ui, "toast_viewport");
    let meter = meter_root(&ui);
    let expand = part(&ui, viewport, "trigger");
    let mut replay = Replay::default();
    let mut queue = std::collections::VecDeque::new();
    let mut shown = false;
    let mut valid = true;
    let mut expanded = false;
    for (index, op) in ops.iter().enumerate() {
        match op {
            UiOp::Open | UiOp::Close => {
                let next = matches!(op, UiOp::Open);
                if shown != next {
                    set(&mut ui, "shown", UiValue::Bool(next));
                    shown = next;
                }
            }
            UiOp::Push | UiOp::Urgent => {
                let urgent = matches!(op, UiOp::Urgent);
                let label = format!("Toast {index}");
                let mut toast = Toast::new(label.as_str(), None);
                toast.urgent = urgent;
                if let Some(id) = ui.base.push_toast(&mut ui.tree, viewport, toast) {
                    queue.push_back((id, urgent, label));
                }
            }
            UiOp::Dismiss => {
                if let Some((id, _, _)) = queue.pop_front()
                    && !ui.base.dismiss_toast(&mut ui.tree, viewport, id)
                {
                    return Err("accepted toast could not be dismissed");
                }
            }
            UiOp::Expand if !shown && !queue.is_empty() => {
                let root = ui.root();
                if !ui.tree.set_focus_for_seat(root, SeatId::PRIMARY, expand) {
                    return Err("expand trigger could not receive focus");
                }
                key(&mut ui, KeyCode::Enter);
                expanded = !expanded;
            }
            UiOp::InvalidateMeter | UiOp::RestoreMeter => {
                let next = matches!(op, UiOp::RestoreMeter);
                if valid != next {
                    set(&mut ui, "maximum", UiValue::I64(if next { 100 } else { 0 }));
                    valid = next;
                }
            }
            UiOp::Advance | UiOp::Expand => {}
        }
        pump(&mut ui, if matches!(op, UiOp::Advance) { 160 } else { 0 });
        replay.update(&ui);
        if replay.get(content).is_some() != shown {
            return Err("dialog exposure diverged from its accepted open state");
        }
        let cards = ui.base.toast_presentations(viewport);
        if !cards
            .map(|card| card.id)
            .eq(queue.iter().map(|entry| entry.0))
        {
            return Err("toast queue diverged from accepted enqueues and dismissals");
        }
        for (position, card) in ui.base.toast_presentations(viewport).enumerate() {
            if card.interactive != (card.node.is_some() && (expanded || position == 0)) {
                return Err("toast activation diverged from expansion and order");
            }
        }
        if !shown {
            let meter = replay
                .get(meter)
                .ok_or("meter disappeared with the dialog closed")?;
            if meter.data().numeric_value() != valid.then_some(72.0) {
                return Err("meter semantic value diverged from range validity");
            }
            let live = ui
                .tree
                .children(find(&ui, "toast_viewport"))
                .iter()
                .filter_map(|&node| replay.get(node))
                .filter(|node| node.data().role() == Role::Alert && node.live() == Live::Assertive)
                .filter_map(|node| node.label())
                .collect::<Vec<_>>();
            if !live
                .iter()
                .eq(queue.iter().filter(|entry| entry.1).map(|entry| &entry.2))
            {
                return Err("assertive exposure diverged from queued urgent toasts");
            }
        }
    }
    Ok(())
}

#[test]
fn both_skins_run_shrinkable_overlay_and_feedback_sequences() {
    use UiOp::*;
    let alphabet = [
        Open,
        Close,
        Push,
        Urgent,
        Dismiss,
        Expand,
        InvalidateMeter,
        RestoreMeter,
        Advance,
    ];
    let mut ops = vec![
        Push,
        Urgent,
        Open,
        Close,
        Open,
        Close,
        Dismiss,
        Expand,
        InvalidateMeter,
        Advance,
    ];
    let mut seed = 0x3fa1_u32;
    for _ in 0..80 {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        ops.push(alphabet[(seed >> 16) as usize % alphabet.len()]);
    }
    for official in [true, false] {
        let mut minimal = ops.clone();
        let Err(signature) = replay_ops(official, &minimal) else {
            continue;
        };
        let mut granularity = 2;
        while !minimal.is_empty() {
            let chunk = minimal.len().div_ceil(granularity);
            if let Some(shorter) = (0..minimal.len()).step_by(chunk).find_map(|start| {
                let mut shorter = minimal.clone();
                shorter.drain(start..(start + chunk).min(minimal.len()));
                (replay_ops(official, &shorter) == Err(signature)).then_some(shorter)
            }) {
                minimal = shorter;
                granularity = granularity.saturating_sub(1).max(2);
            } else if granularity >= minimal.len() {
                break;
            } else {
                granularity = (granularity * 2).min(minimal.len());
            }
        }
        panic!("official={official}, {signature}: {minimal:?}");
    }
}
