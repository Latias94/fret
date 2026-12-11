use std::time::Duration;

use fret_a11y::{
    ActionResult,
    accesskit::{Action, Role},
};
use fret_base::{ControlId, Toast, ToastId, ToastTimer};
use fret_core::{
    InputEvent, KeyCode, KeyStroke, NodeId, PointerButton, PointerId, PseudoState, UiAction,
    WakeDemand,
    behaviors::{MotionProperty, PlacementSide},
    input::PointerPhase,
};
use fret_data::{UiValue, frame::SettlementOutcome};
use fret_test::FretTester;
use fret_tooling::oracle::{OracleVerdict, inspect_overlay_tail_reachability};

use super::live_access::LiveAccess;
use super::{
    Projection, accept, advance, center, commit, control, focus, frame, mount, mount_at, node,
    part, parts, press, set, timer_wake,
};

#[test]
fn command_palette_dismissal_keeps_live_relations_until_the_host_accepts() {
    let mut ui = mount(
        r#"@fret(1)

import { dark } from "@fret_ui/app/themes/dark.fret"

import { CommandPalette } from "@fret_ui/app/components/command_palette.fret"

extern shown: Bool

export component Main() {
    CommandPalette(open <=> shown, items: [{ id: 1u64, label: "Export scene" }], show_close: true)
}
"#,
        &[("shown", false.into())],
    );
    let trigger = node(&ui, "command_palette_trigger");
    focus(&mut ui, trigger);
    let mut live = LiveAccess::new(&ui);
    let trigger_id = live.id(trigger);
    assert_eq!(live.node(trigger).data().is_expanded(), Some(false));
    set(&mut ui, "shown", true);
    ui.pump_until_settled().unwrap();
    let search = part(&ui, "command_palette", "input");
    let results = part(&ui, "command_palette", "results");
    let panel = part(&ui, "command_palette", "content");
    live.replay(&ui);
    let [panel_id, results_id, search_id] = [panel, results, search].map(|node| live.id(node));
    assert_eq!(live.node(search).data().controls(), &[results_id]);
    assert!(
        live.by_id(trigger_id).is_none(),
        "modal hides the trigger from AccessKit"
    );
    assert_eq!(ui.tree.focused(), Some(search));
    assert_eq!(live.focus(), Some(search_id));

    let settle_close = |ui: &mut FretTester, applied| {
        let UiAction::SetPath {
            source, path, tx, ..
        } = commit(ui, "shown", false.into())
        else {
            unreachable!("commit checks the close proposal")
        };
        let outcome = if applied {
            assert!(ui.store.set(path, false.into()));
            SettlementOutcome::Applied {
                revision: ui.store.revision(path).unwrap(),
            }
        } else {
            SettlementOutcome::Rejected
        };
        assert!(ui.base.settle_collection_open_request(
            &ui.tree,
            ui.tree.occupant_id(source).unwrap(),
            tx,
            outcome,
        ));
    };
    assert!(press(&mut ui, KeyCode::Escape).consumed);
    settle_close(&mut ui, false);
    let shown = ui.store.find_path("shown").unwrap();
    assert_eq!(ui.store.get(shown), Some(&UiValue::Bool(true)));
    frame(&mut ui);
    live.replay(&ui);
    assert_eq!(live.node(search).data().controls(), &[results_id]);
    assert_eq!(live.focus(), Some(search_id));
    assert!(live.by_id(trigger_id).is_none());
    assert_eq!(live.id(panel), panel_id);
    assert_eq!(ui.tree.focused(), Some(search));

    let close = node(&ui, "command_palette_close");
    let point = center(&ui, close);
    for phase in [
        PointerPhase::Down(PointerButton::Primary),
        PointerPhase::Up(PointerButton::Primary),
    ] {
        ui.dispatch(phase.at(PointerId::Mouse, point));
    }
    frame(&mut ui);
    settle_close(&mut ui, true);
    ui.pump_until_settled().unwrap();
    live.replay(&ui);
    assert_eq!(live.node(trigger).data().is_expanded(), Some(false));
    assert_eq!(ui.tree.focused(), Some(trigger));
    assert_eq!(live.focus(), Some(live.id(trigger)));
    for stale in [panel_id, results_id, search_id] {
        assert!(live.by_id(stale).is_none());
        assert_eq!(
            live.action(&mut ui, stale, Action::Click),
            ActionResult::Ignored
        );
    }
}

#[test]
fn dialog_and_popover_descriptions_attach_and_retire_without_repeating_the_title() {
    for (tag, template, role) in [
        ("alert_dialog", "ConfirmDialog", Role::AlertDialog),
        ("alert_dialog", "AlertDialog", Role::AlertDialog),
        ("popover", "Popover", Role::Dialog),
        ("drawer", "Drawer", Role::Dialog),
    ] {
        let source = format!(
            r#"@fret(1)

import {{ light }} from "@fret_ui/app/themes/light.fret"

import "@fret_ui/app/components/confirm_dialog.fret"

import "@fret_ui/app/components/popover.fret"

import "@fret_ui/app/components/edge_overlays.fret"

extern opened: Bool

extern detail: String

export component Main() {{
    col(w: 100%, h: 100%, pad: 12px, align_x: .start) {{
        {template}(open <=> opened, title: "Review export", description: detail)
    }}
}}
"#
        );
        let mut ui = mount(&source, &[("opened", true.into()), ("detail", "".into())]);
        let panel = part(&ui, tag, "content");
        let text_node = |ui: &FretTester, value: &str| {
            ui.tree.node_ids().find(|&node| {
                ui.tree.eligibility(node).is_painted()
                    && matches!(ui.tree.text_content(node), Some(fret_core::text::TextContent::Plain(text)) if text == value)
            })
        };
        let title = text_node(&ui, "Review export").unwrap();
        let description_text = "The original files stay in the project.";
        for detail in ["", description_text, ""] {
            let path = ui.store.path("detail");
            if ui.store.get(path).and_then(|value| value.as_str()) != Some(detail) {
                set(&mut ui, "detail", detail);
            }
            let native = Projection::new(&ui);
            let published = native.node(panel);
            assert_eq!(published.role(), role, "{template}");
            assert_eq!(
                published.label(),
                None,
                "{template} must not duplicate aria-labelledby in label"
            );
            assert_eq!(published.labelled_by(), [native.id(title)]);
            assert_eq!(native.node(title).value(), Some("Review export"));
            if detail.is_empty() {
                assert!(published.described_by().is_empty(), "{template}");
                assert!(text_node(&ui, description_text).is_none());
            } else {
                let description = text_node(&ui, detail).unwrap();
                assert_eq!(published.described_by(), [native.id(description)]);
                assert_ne!(native.id(description), native.id(title));
                assert_eq!(native.node(description).value(), Some(detail));
            }
        }
        assert!(ui.take_output().actions.is_empty());
    }
}

const SELECT_DIALOG: &str = r#"@fret(1)

import { light } from "@fret_ui/app/themes/light.fret"

import { Dialog } from "@fret_ui/app/components/dialog.fret"

import { Select } from "@fret_ui/app/components/select.fret"

extern shown: Bool

extern picked: String?

export component Main() {
    col(w: 100%, h: 100%, pad: 12px) {
        Dialog(open <=> shown, title: "Export settings") {
            fill body {
                frame(h: 140px)
                Select(
                    value <=> picked,
                    label: "File format",
                    items: ["PNG", "JPEG", "WebP"],
                    max_popup_height: 116,
                )
            }
        }
    }
}
"#;

#[test]
fn select_drag_inside_dialog_flips_and_reopens_with_a_fresh_layer_generation() {
    let mut ui = mount_at(
        SELECT_DIALOG,
        &[("shown", true.into()), ("picked", "PNG".into())],
        (360.0, 310.0),
        |_| {},
    );
    ui.pump_until_settled().unwrap();
    let dialog = part(&ui, "dialog", "content");
    let panel = part(&ui, "select", "content");
    let trigger = part(&ui, "select", "trigger");
    let scroll = std::iter::successors(ui.tree.parent(trigger), |&n| ui.tree.parent(n))
        .find(|&n| ui.tree.scroll_limit(n)[1] > 0.0);
    if let Some(scroll) = scroll {
        assert!(
            ui.tree
                .set_scroll_offset(scroll, ui.tree.scroll_limit(scroll))
        );
        frame(&mut ui);
    }
    let start = center(&ui, trigger);
    let mouse = PointerId::Mouse;
    ui.dispatch(PointerPhase::Move([0.0; 2]).at(mouse, start));
    let response = ui.dispatch(PointerPhase::Down(PointerButton::Primary).at(mouse, start));
    eprintln!(
        "diagnostic select pressed {response:?}: {:?}",
        ui.tree.pointer_capture(mouse)
    );
    frame(&mut ui);
    eprintln!(
        "diagnostic select presented: {:?}",
        ui.tree.pointer_capture(mouse)
    );
    let generation = ui
        .tree
        .layer_open_generation(panel)
        .unwrap_or_else(|| panic!("select opens on press: {start:?} {response:?}"));
    assert_eq!(
        ui.tree.layer_placement(panel).unwrap().side,
        PlacementSide::Above
    );
    assert_eq!(ui.tree.pointer_capture(mouse).unwrap().target, panel);

    let jpeg = parts(control(&ui, "select"), "option")
        .find(|&option| control(&ui, "select").part_key(option) == Some("JPEG"))
        .expect("JPEG option");
    let end = center(&ui, jpeg);
    ui.dispatch(PointerPhase::Move([end[0] - start[0], end[1] - start[1]]).at(mouse, end));
    assert_eq!(ui.tree.state_attr(jpeg, "data-active"), Some("true"));
    assert!(ui.take_output().actions.is_empty());
    ui.dispatch(PointerPhase::Up(PointerButton::Primary).at(mouse, end));
    let write = commit(&mut ui, "picked", "JPEG".into());
    accept(&mut ui, &write, "JPEG".into());
    assert!(ui.tree.pointer_capture(mouse).is_none());
    assert!(ui.tree.layers().contains(dialog));
    assert!(ui.tree.pseudo_state(panel).contains(PseudoState::EXITING));

    focus(&mut ui, trigger);
    assert!(press(&mut ui, KeyCode::Enter).consumed);
    assert_ne!(ui.tree.layer_open_generation(panel), Some(generation));
    assert!(ui.tree.layer_open_generation(panel).is_some());
    assert!(!ui.tree.pseudo_state(panel).contains(PseudoState::EXITING));
    assert_eq!(Projection::new(&ui).node(jpeg).is_selected(), Some(true));
    assert!(press(&mut ui, KeyCode::Escape).consumed);
    assert_eq!(ui.tree.focused(), Some(trigger));
    assert!(ui.tree.layer_open_generation(dialog).is_some());
    assert!(ui.take_output().actions.is_empty());
}

#[test]
fn official_drawer_swipe_waits_for_close_receipt_and_restores_the_opener() {
    let mut ui = mount(
        r#"@fret(1)

import { light } from "@fret_ui/app/themes/light.fret"

import { Drawer } from "@fret_ui/app/components/edge_overlays.fret"

extern shown: Bool

export component Main() {
    col(w: 100%, h: 100%, align_x: .start, pad: 12px) {
        Drawer(open <=> shown) {
            frame(h: 160px)
        }
    }
}
"#,
        &[("shown", false.into())],
    );
    let opener = part(&ui, "drawer", "trigger");
    focus(&mut ui, opener);
    assert!(press(&mut ui, KeyCode::Enter).consumed);
    let open = commit(&mut ui, "shown", true.into());
    accept(&mut ui, &open, true.into());
    ui.pump_until_settled().unwrap();
    let panel = part(&ui, "drawer", "content");
    let generation = ui.tree.layer_open_generation(panel).unwrap();
    let start = center(&ui, part(&ui, "drawer", "handle"));
    let end = [start[0], start[1] + 144.0];
    let touch = PointerId::Touch(1);
    ui.dispatch(PointerPhase::Down(PointerButton::Primary).at(touch, start));
    ui.dispatch(PointerPhase::Move([0.0, 144.0]).at(touch, end));
    frame(&mut ui);
    assert_eq!(ui.tree.state_attr(panel, "data-swipe-offset"), Some("144"));
    assert!(ui.take_output().actions.is_empty());
    ui.dispatch(PointerPhase::Up(PointerButton::Primary).at(touch, end));
    let close = commit(&mut ui, "shown", false.into());
    assert_eq!(ui.tree.layer_open_generation(panel), Some(generation));
    accept(&mut ui, &close, false.into());
    ui.pump_until_settled().unwrap();
    assert!(ui.tree.layer_open_generation(panel).is_none());
    assert!(ui.tree.pointer_capture(touch).is_none());
    assert_eq!(ui.tree.focused(), Some(opener));
    assert!(ui.take_output().actions.is_empty());
}

#[test]
fn tooltip_reopen_preserves_exit_opacity_and_the_trigger_description_relation() {
    let mut ui = mount(
        r#"@fret(1)

import { dark } from "@fret_ui/app/themes/dark.fret"

import { Tooltip } from "@fret_ui/app/components/tooltip.fret"

export component Main() {
    col(w: 100%, h: 100%, pad: 20px) {
        Tooltip(message: "Inspect the source", delay: 0ms)
    }
}
"#,
        &[],
    );
    let trigger = part(&ui, "tooltip", "trigger");
    let panel = part(&ui, "tooltip", "content");
    let at = center(&ui, trigger);
    let hover = |ui: &mut FretTester, point| {
        ui.dispatch(PointerPhase::Move([0.0; 2]).at(PointerId::Mouse, point));
        ui.pump(Duration::ZERO).unwrap();
    };
    hover(&mut ui, at);
    advance(&mut ui, 120);
    let native = Projection::new(&ui);
    assert_eq!(native.node(trigger).described_by(), [native.id(panel)]);
    assert_eq!(native.node(panel).role(), Role::Tooltip);
    hover(&mut ui, [470.0, 340.0]);
    advance(&mut ui, 35);
    let opacity = |ui: &mut FretTester| {
        ui.tree
            .motion_sample(panel, MotionProperty::Opacity)
            .unwrap()[0]
    };
    let exiting = opacity(&mut ui);
    assert!(exiting > 0.0 && exiting < 1.0);
    hover(&mut ui, at);
    eprintln!("diagnostic tooltip {exiting} -> {}", opacity(&mut ui));
    assert!((opacity(&mut ui) - exiting).abs() < 0.01);
    advance(&mut ui, 120);
    assert_eq!(ui.tree.style(panel).unwrap().opacity, 1.0);
    let native = Projection::new(&ui);
    assert_eq!(native.node(trigger).described_by(), [native.id(panel)]);
    hover(&mut ui, [470.0, 340.0]);
    ui.pump_until_settled().unwrap();
    assert!(Projection::new(&ui).node(trigger).described_by().is_empty());
    assert!(!ui.tree.layers().contains(panel));
    advance(&mut ui, 500);
    assert_eq!(timer_wake(&ui), WakeDemand::Parked);
}

#[test]
fn hover_card_fits_a_short_viewport_and_wheel_reaches_its_tail_before_escape() {
    const SIZE: (f32, f32) = (320.0, 190.0);
    let mut ui = mount_at(
        r#"@fret(1)

import { light } from "@fret_ui/app/themes/light.fret"

import { HoverCard } from "@fret_ui/app/components/tooltip.fret"

extern detail: String

export component Main() {
    col(w: 100%, h: 100%, pad: 12px, align_x: .start) {
        HoverCard(title: "Profile preview", description: detail, delay: 0ms) {
            frame(h: 210px)
            text("End of profile", key: "tail")
        }
    }
}
"#,
        &[("detail", "".into())],
        SIZE,
        |env| *env = env.with_font_scale(2.0),
    );
    let trigger = part(&ui, "hover_card", "trigger");
    let panel = part(&ui, "hover_card", "content");
    let tail = ui.tree.find_by_key(ui.root(), "tail").unwrap();
    let scroll = ui.tree.parent(tail).unwrap();
    focus(&mut ui, trigger);
    let point = center(&ui, trigger);
    ui.dispatch(PointerPhase::Move([0.0; 2]).at(PointerId::Mouse, point));
    ui.pump_until_settled().unwrap();
    let native = Projection::new(&ui);
    let title = node(&ui, "hover_card_title");
    assert_eq!(native.node(panel).label(), None);
    assert_eq!(native.node(panel).labelled_by(), [native.id(title)]);
    assert_eq!(native.node(title).value(), Some("Profile preview"));
    assert!(native.node(panel).described_by().is_empty());
    set(&mut ui, "detail", "Available for review");
    let native = Projection::new(&ui);
    assert_eq!(
        native.node(panel).described_by(),
        [native.id(node(&ui, "hover_card_description"))]
    );

    let viewport = fret_render::Rect::new(0.0, 0.0, SIZE.0, SIZE.1);
    eprintln!(
        "diagnostic hover card: panel {:?}, scroll {:?}, tail {:?}, limit {:?}",
        ui.tree.visual_bounds(panel),
        ui.tree.visual_bounds(scroll),
        ui.tree.visual_bounds(tail),
        ui.tree.scroll_limit(scroll)
    );
    assert!(ui.tree.scroll_limit(scroll)[1] > 100.0);
    assert_eq!(
        inspect_overlay_tail_reachability(&ui.tree, viewport, scroll, tail).verdict,
        OracleVerdict::Fail
    );
    let point = center(&ui, scroll);
    ui.dispatch(PointerPhase::Move([0.0; 2]).at(PointerId::Mouse, point));
    ui.dispatch(InputEvent::Wheel {
        id: PointerId::Mouse,
        point,
        delta: [0.0, 1000.0],
        modifiers: Default::default(),
    });
    ui.pump_until_settled().unwrap();
    let finding = inspect_overlay_tail_reachability(&ui.tree, viewport, scroll, tail);
    assert_eq!(finding.verdict, OracleVerdict::Pass, "{finding:?}");
    assert!(press(&mut ui, KeyCode::Escape).consumed);
    ui.pump_until_settled().unwrap();
    assert!(!ui.tree.layers().contains(panel));
    assert_eq!(ui.tree.focused(), Some(trigger));
    assert!(ui.take_output().actions.is_empty());
}

fn toast_scene(direction: &str) -> (FretTester, ControlId) {
    let source = format!(
        r#"@fret(1)

import {{ light }} from "@fret_ui/app/themes/light.fret"

import {{ ToastViewport }} from "@fret_ui/app/components/toast.fret"

export component Main() {{
    col(w: 100%, h: 100%, pad: 72px, direction: .{direction}, align_x: .center) {{
        button(a11y_label: "Return to document", key: "opener", h: 32px)
        ToastViewport(w: 260px)
    }}
}}
"#
    );
    let ui = mount_at(&source, &[], super::SIZE, |env| {
        env.reduced_motion = Some(true)
    });
    let deck = ui
        .base
        .control(control(&ui, "toast_viewport").node())
        .unwrap();
    (ui, deck)
}

fn push_toast(
    ui: &mut FretTester,
    deck: ControlId,
    message: &str,
    timeout: Option<Duration>,
) -> ToastId {
    ui.base
        .push_toast(&mut ui.tree, deck, Toast::new(message, timeout))
        .unwrap()
}

fn toast_dismiss(ui: &FretTester, card: NodeId) -> NodeId {
    let mount = ui.mounted().unwrap();
    ui.tree
        .children(card)
        .iter()
        .copied()
        .find(|&node| mount.part(node) == Some("toast_dismiss"))
        .expect("dismiss part in the assigned toast card")
}

fn focus_front_toast(ui: &mut FretTester, deck: ControlId) -> (NodeId, NodeId) {
    let card = ui
        .base
        .toast_presentations(deck)
        .next()
        .unwrap()
        .node
        .unwrap();
    let dismiss = toast_dismiss(ui, card);
    focus(ui, dismiss);
    let native = Projection::new(ui);
    assert_eq!(native.update.focus, native.id(dismiss));
    assert!(native.node(dismiss).supports_action(Action::Click));
    (card, dismiss)
}

#[test]
fn toast_escape_ignores_repeat_after_slot_recycle_and_restores_the_opener() {
    let (mut ui, deck) = toast_scene("ltr");
    let first = push_toast(&mut ui, deck, "Export queued", None);
    let next = push_toast(
        &mut ui,
        deck,
        "Export complete",
        Some(Duration::from_secs(1)),
    );
    let third = push_toast(&mut ui, deck, "Cloud copy queued", None);
    let fourth = push_toast(&mut ui, deck, "Cloud copy complete", None);
    frame(&mut ui);
    let opener = node(&ui, "opener");
    focus(&mut ui, opener);
    assert_eq!(ui.base.toast_presentations(deck).next().unwrap().id, first);
    let slot = ui
        .base
        .toast_presentations(deck)
        .next()
        .unwrap()
        .node
        .unwrap();
    let dismiss = toast_dismiss(&ui, slot);
    for _ in 0..3 {
        if ui.tree.focused() == Some(dismiss) {
            break;
        }
        press(&mut ui, KeyCode::Tab);
    }
    assert_eq!(ui.tree.focused(), Some(dismiss));
    let identity = ui.tree.semantics_id(dismiss);
    let stroke = KeyStroke::logical(KeyCode::Escape, Default::default());
    assert!(
        ui.dispatch(InputEvent::KeyDown {
            stroke: stroke.clone(),
            repeat: false
        })
        .consumed
    );
    frame(&mut ui);
    assert_eq!(
        ui.base
            .toast_presentations(deck)
            .map(|toast| toast.id)
            .collect::<Vec<_>>(),
        [next, third, fourth]
    );
    let recycled = ui
        .base
        .toast_presentations(deck)
        .find(|entry| entry.id == fourth)
        .unwrap();
    assert_eq!(recycled.node, Some(slot));
    assert_ne!(ui.tree.semantics_id(dismiss), identity);
    let next_slot = ui
        .base
        .toast_presentations(deck)
        .next()
        .unwrap()
        .node
        .unwrap();
    let focused = ui.tree.focused().expect("focus moves to the next toast");
    assert!(std::iter::successors(Some(focused), |&n| ui.tree.parent(n)).any(|n| n == next_slot));
    ui.dispatch(InputEvent::KeyDown {
        stroke: stroke.clone(),
        repeat: true,
    });
    advance(&mut ui, 1500);
    let pending = ui.base.toast_presentations(deck).next().unwrap();
    assert_eq!(pending.id, next);
    assert_eq!(pending.timer, ToastTimer::Paused(Duration::from_secs(1)));
    ui.dispatch(InputEvent::KeyUp { stroke });
    for current in [next, third, fourth] {
        assert_eq!(
            ui.base.toast_presentations(deck).next().unwrap().id,
            current
        );
        assert!(press(&mut ui, KeyCode::Escape).consumed);
    }
    assert!(ui.base.toast_presentations(deck).next().is_none());
    assert_eq!(ui.tree.focused(), Some(opener));
    assert!(ui.take_output().actions.is_empty());
}

#[test]
fn toast_rtl_swipe_dismisses_to_logical_end_after_hover_focus_and_blur_pause() {
    let (mut ui, deck) = toast_scene("rtl");
    let card_id = push_toast(&mut ui, deck, "Sync complete", Some(Duration::from_secs(1)));
    advance(&mut ui, 40);
    let (card, dismiss) = focus_front_toast(&mut ui, deck);
    assert!(ui.tree.resolved_layout_direction(card).is_rtl());
    let point = center(&ui, card);
    ui.dispatch(PointerPhase::Move([0.0; 2]).at(PointerId::Mouse, point));
    frame(&mut ui);
    let timer = |ui: &FretTester| {
        let entry = ui.base.toast_presentations(deck).next().unwrap();
        assert_eq!(entry.id, card_id);
        entry.timer
    };
    let ToastTimer::Paused(remaining) = timer(&ui) else {
        panic!("focus and hover pause the toast")
    };
    assert_eq!(timer_wake(&ui), WakeDemand::Parked);
    ui.dispatch(InputEvent::WindowFocus(false));
    advance(&mut ui, 1500);
    assert_eq!(timer(&ui), ToastTimer::Suspended(remaining));
    ui.dispatch(InputEvent::WindowFocus(true));
    advance(&mut ui, 1500);
    assert_eq!(ui.tree.focused(), Some(dismiss));
    assert_eq!(timer(&ui), ToastTimer::Paused(remaining));
    let opener = node(&ui, "opener");
    focus(&mut ui, opener);
    let finger = PointerId::Touch(1);
    let bounds = ui.tree.visual_bounds(card).unwrap();
    let point = [bounds.x + bounds.width * 0.5, bounds.y + 3.0];
    assert_eq!(ui.tree.hit_test(ui.root(), point), Some(card));
    for delta in [72.0, -72.0] {
        let end = [point[0] + delta, point[1]];
        ui.dispatch(PointerPhase::Down(PointerButton::Primary).at(finger, point));
        let moved = ui.dispatch(PointerPhase::Move([delta, 0.0]).at(finger, end));
        if delta < 0.0 {
            assert!(moved.consumed);
            assert_eq!(ui.tree.state_attr(card, "data-swipe-offset"), Some("-72"));
        }
        ui.dispatch(PointerPhase::Up(PointerButton::Primary).at(finger, end));
        frame(&mut ui);
        assert!(ui.tree.pointer_capture(finger).is_none());
        assert_eq!(
            ui.base.toast_presentations(deck).next().is_none(),
            delta < 0.0
        );
    }
    assert_eq!(timer_wake(&ui), WakeDemand::Parked);
    assert!(ui.take_output().actions.is_empty());
}

#[test]
fn official_overlays_dismiss_only_on_a_complete_outside_mouse_press() {
    for (tag, open_type, invocation, dismisses) in [
        ("dialog", "Bool", "Dialog(open <=> shown)", true),
        ("alert_dialog", "Bool", "AlertDialog(open <=> shown)", false),
        ("drawer", "Bool", "Drawer(open <=> shown)", true),
        (
            "popover",
            "Bool",
            "Popover(open <=> shown, title: \"Tools\")",
            true,
        ),
        (
            "menu",
            "Bool?",
            "Menu(open <=> shown, items: [{ id: 1, label: \"Export\" }])",
            true,
        ),
    ] {
        let source = format!(
            r#"@fret(1)
import "@fret_ui/app/themes/light.fret"
import "@fret_ui/app/components/dialog.fret"
import "@fret_ui/app/components/confirm_dialog.fret"
import "@fret_ui/app/components/edge_overlays.fret"
import "@fret_ui/app/components/popover.fret"
import "@fret_ui/app/components/menu.fret"
extern shown: {open_type}
export component Main() {{
    col(w: 100%, h: 100%, pad: 24px, align_x: .start) {{
        {invocation}
    }}
}}
"#
        );
        let mut ui = mount_at(&source, &[("shown", true.into())], (760.0, 520.0), |env| {
            env.reduced_motion = Some(true)
        });
        let content = part(&ui, tag, "content");
        let inside = center(&ui, content);
        let bounds = ui.tree.visual_bounds(content).unwrap();
        let outside = [[740.0, 12.0], [740.0, 508.0]]
            .into_iter()
            .find(|&[x, y]| !bounds.contains(x, y))
            .expect("pointer target outside the overlay");
        let generation = ui.tree.layer_open_generation(content).unwrap();
        for (start, end) in [(inside, outside), (outside, inside)] {
            ui.dispatch(PointerPhase::Down(PointerButton::Primary).at(PointerId::Mouse, start));
            super::move_pointer(&mut ui, PointerId::Mouse, start, end);
            ui.dispatch(PointerPhase::Up(PointerButton::Primary).at(PointerId::Mouse, end));
            frame(&mut ui);
            assert_eq!(
                ui.tree.layer_open_generation(content),
                Some(generation),
                "{tag}"
            );
            assert!(ui.take_output().actions.is_empty(), "{tag}");
        }
        ui.dispatch(PointerPhase::Down(PointerButton::Primary).at(PointerId::Mouse, outside));
        assert!(
            ui.take_output().actions.is_empty(),
            "{tag} cannot dismiss on mouse down"
        );
        ui.dispatch(PointerPhase::Up(PointerButton::Primary).at(PointerId::Mouse, outside));
        frame(&mut ui);
        if dismisses {
            eprintln!(
                "diagnostic outside dismissal: {tag}, inside={inside:?}, outside={outside:?}, outside hit={:?}",
                ui.tree.hit_test(ui.root(), outside)
            );
            let write = commit(&mut ui, "shown", false.into());
            accept(&mut ui, &write, false.into());
            assert!(ui.tree.layer_open_generation(content).is_none(), "{tag}");
        } else {
            assert_eq!(
                ui.tree.layer_open_generation(content),
                Some(generation),
                "{tag}"
            );
            assert!(ui.take_output().actions.is_empty(), "{tag}");
        }
    }
}
