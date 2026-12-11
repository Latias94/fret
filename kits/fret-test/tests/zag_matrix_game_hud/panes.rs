use fret_a11y::accesskit::Role;
use fret_core::{
    KeyCode, PseudoState,
    behaviors::{Interaction, Layer, LayerKind, PortalClip, PortalModal},
    layout::Direction,
    semantics::SemanticsRole,
};
use fret_data::{
    UiValue,
    patch::{EnvironmentScope, MountOptions},
};
use fret_test::{FretTester, assert_retained_topology};
use fret_tooling::oracle::{
    ModalExitProbe, OracleVerdict, SeatModalProbe, inspect_dual_seat_modals,
    inspect_overlay_tail_reachability, inspect_stale_modal_backdrop,
};

use super::{
    AccessKitFrame, InputEvent, NavDirection, P1, P2, PointerId, cancel, center, confirm,
    environment, focus, mount, navigate, node, present, set, silent, store, take_trigger,
};

#[path = "paint_probe.rs"]
mod paint_probe;

#[test]
fn stat_diff_card_keeps_complete_headers_and_deltas_when_text_scale_doubles() {
    let size = (600.0, 260.0);
    let mut ui = mount(
        r#"@fret(1)

import { StatDiffCard } from "@fret_ui/game/components/stat_diff_card.fret"

export component Scene() {
    col(key: "stat-fixture", w: 100vw, h: 100vh, pad: 10px, bg: #060b12) {
        StatDiffCard(stats: [{ id: 1u64, label: "Damage", equipped: 0, candidate: 123.45, unit: "%" }])
    }
}
"#,
        store([]),
        size,
        MountOptions::default(),
    );
    let expected = [
        "Equipped", "New", "Change", "Damage", "0%", "123.45%", "+123.45%",
    ]
    .map(|label| {
        let node = ui
            .tree
            .node_ids()
            .find(|&node| {
                ui.tree
                    .text_content(node)
                    .is_some_and(|text| text.as_str() == label)
            })
            .unwrap_or_else(|| panic!("missing comparison text {label}"));
        (node, label)
    });
    let header = expected[0].0;
    let original = ui.tree.visual_bounds(header).unwrap().width;
    paint_probe::assert_full_ink(&mut ui, &expected, 1.0);
    let scaled = environment(size).with_font_scale(2.0);
    ui.store
        .set_surface_environment(&ui.tree, ui.root(), scaled);
    ui.set_viewport(scaled.viewport);
    present(&mut ui);
    assert!(ui.tree.visual_bounds(header).unwrap().width > original);
    paint_probe::assert_full_ink(&mut ui, &expected, 2.0);
    #[cfg(feature = "cpu-golden")]
    paint_probe::capture(&mut ui, "stat-diff-card-2x.png");

    let narrow = environment((320.0, 420.0)).with_font_scale(2.0);
    ui.store
        .set_surface_environment(&ui.tree, ui.root(), narrow);
    ui.set_viewport(narrow.viewport);
    present(&mut ui);
    let header_row = ui.tree.parent(header).unwrap();
    let comparison = ui.tree.bounds(ui.tree.parent(header_row).unwrap()).unwrap();
    let fixture = ui.tree.bounds(node(&ui, "stat-fixture")).unwrap();
    let row = ui.tree.bounds(header_row).unwrap();
    assert!(
        comparison.width <= 300.0,
        "card {comparison:?} in fixture {fixture:?}, header row {row:?}"
    );
    assert!(
        row.width <= comparison.width,
        "row {row:?} in card {comparison:?}"
    );
    for ((header, label), (value, _)) in expected[..3].iter().zip(&expected[4..]) {
        let header_bounds = ui.tree.bounds(*header).unwrap();
        let value_bounds = ui.tree.bounds(*value).unwrap();
        assert_eq!(
            (header_bounds.x, header_bounds.width),
            (value_bounds.x, value_bounds.width),
            "comparison column {label}"
        );
    }
    paint_probe::assert_full_ink(&mut ui, &expected, 2.0);
}

#[test]
fn open_chat_history_takes_tab_and_page_down_then_hands_focus_back_on_close() {
    use fret_game::{
        chat::{ChatOverlay, ChatTiming},
        stack::{ActivatableStack, InputRoutePolicy},
    };

    let messages = (0_u64..24)
        .map(|index| {
            super::record([
                ("id", index.into()),
                ("author", "Pilot".into()),
                ("body", format!("Radio message {index}").into()),
            ])
        })
        .collect();
    let mut ui = mount(
        r#"@fret(1)

import { ChatMessage, ChatOverlay } from "@fret_ui/hud_recipes/chat_overlay.fret"

extern opened: Bool

extern messages: List<ChatMessage>

state draft: String = ""

action behind()

export component Scene() {
    col(key: "hud", w: 400px, h: 260px) {
        button(a11y_label: "Open chat", key: "open-chat", h: 32px)
        stack(w: 360px, h: 192px) {
            button(a11y_label: "Behind chat", key: "behind", focusable: false, w: 100%, h: 100%, inset: 0px, anchor: .top_start) {
                on click => emit behind()
            }
            ChatOverlay(key: "hud-chat", messages: messages, draft <=> draft, open: opened)
        }
    }
}
"#,
        store([
            ("opened", false.into()),
            ("messages", UiValue::List(messages)),
        ]),
        (400.0, 260.0),
        MountOptions::default(),
    );
    let hud = node(&ui, "hud");
    let opener = node(&ui, "open-chat");
    let chat = node(&ui, "hud-chat");
    let mut stack =
        ActivatableStack::new(&mut ui.tree, hud, InputRoutePolicy::GAME_AND_UI).unwrap();
    let mut controller = ChatOverlay::new(
        &mut ui.tree,
        &stack,
        chat,
        ChatTiming {
            hold_seconds: 2.0,
            fade_in_seconds: 0.0,
            fade_out_seconds: 0.1,
        },
    )
    .unwrap();
    controller.notify_message();
    let log = super::labelled_role(&ui, "Chat", SemanticsRole::List);
    assert_eq!(ui.tree.focus_mode(log), fret_core::FocusMode::None);
    focus(&mut ui, P1, opener);
    assert!(controller.set_open(&mut ui.tree, &mut stack, true).unwrap());
    set(&mut ui, "opened", controller.project(&stack).open);
    present(&mut ui);
    super::key(&mut ui, KeyCode::Tab);
    present(&mut ui);
    assert_eq!(ui.tree.focused(), Some(log));
    assert!(
        ui.tree
            .pseudo_state(log)
            .contains(PseudoState::FOCUS_VISIBLE)
    );
    assert!(ui.tree.style(log).unwrap().decoration.unwrap().ring_width > 0.0);
    let initial = ui.tree.scroll_offset(log)[1];
    super::key(&mut ui, KeyCode::PageDown);
    ui.pump_until_settled().unwrap();
    assert!(ui.tree.scroll_offset(log)[1] > initial);
    super::key(&mut ui, KeyCode::Tab);
    let input = node(&ui, "hud-chat-input");
    assert_eq!(input, crate::package_fixtures::part(&ui, "input"));
    assert_eq!(ui.tree.focused(), Some(input));
    assert_eq!(AccessKitFrame::new(&ui).node(input).role(), Role::TextInput);
    assert!(
        controller
            .set_open(&mut ui.tree, &mut stack, false)
            .unwrap()
    );
    set(&mut ui, "opened", controller.project(&stack).open);
    present(&mut ui);
    assert_eq!(stack.active_node(), hud);
    assert_eq!(controller.project(&stack).opacity, 1.0);
    if ui.tree.focused().is_none() {
        super::key(&mut ui, KeyCode::Tab);
    }
    assert_eq!(ui.tree.focused(), Some(opener));
    assert_eq!(ui.tree.focus_mode(log), fret_core::FocusMode::None);
    assert!(ui.tree.find_by_key(ui.root(), "hud-chat-input").is_none());
    let point = center(&ui, log);
    assert_eq!(
        ui.dispatch(super::DOWN.at(PointerId::Mouse, point)).target,
        Some(node(&ui, "behind"))
    );
    ui.dispatch(super::UP.at(PointerId::Mouse, point));
    take_trigger(&mut ui, "behind", P1, None);
}

const SIZE: (f32, f32) = (720.0, 300.0);
const SEAT_REPLAY: &str = r#"@fret(1)

action selected(String)

export component Scene() {
    row(w: 100vw, h: 100vh) {
        col(key: "left", w: 50%, h: .fill) @input_seat(.left_player) {
            button(a11y_label: "Pilot", key: "pilot", w: .fill, h: 32px)
            col(key: "left-modal", w: 160px, h: 60px) {
                base_button(w: .fill) {
                    on press => emit selected("Pilot")
                    button(key: "pilot-action", w: .fill, h: 30px) as part trigger
                }
            }
        }
        col(key: "right", w: 50%, h: .fill) @input_seat(.right_player) {
            button(a11y_label: "Navigator", key: "navigator", w: .fill, h: 32px)
            col(key: "right-modal", w: 160px, h: 60px) {
                base_button(w: .fill) {
                    on press => emit selected("Navigator")
                    button(key: "navigator-action", w: .fill, h: 30px) as part trigger
                }
            }
        }
    }
}
"#;

#[test]
fn dual_seat_modal_oracle_replays_retirement_and_id_reuse_on_one_mount() {
    let mut ui = mount(
        SEAT_REPLAY,
        store([]),
        SIZE,
        MountOptions {
            input_roles: vec![("left_player".into(), P1), ("right_player".into(), P2)],
            ..Default::default()
        },
    );
    let root = ui.root();
    let [
        left,
        right,
        pilot,
        navigator,
        left_modal,
        right_modal,
        pilot_action,
        navigator_action,
    ] = [
        "left",
        "right",
        "pilot",
        "navigator",
        "left-modal",
        "right-modal",
        "pilot-action",
        "navigator-action",
    ]
    .map(|key| node(&ui, key));
    ui.tree.park_layer(left_modal).unwrap();
    ui.tree.park_layer(right_modal).unwrap();
    present(&mut ui);
    focus(&mut ui, P1, pilot);
    focus(&mut ui, P2, navigator);
    let mut panes = [
        SeatModalProbe {
            seat: P1,
            seat_generation: ui.tree.input_seat_generation(P1),
            panel: left,
            modal: left_modal,
            focus: Some(pilot),
            open_generation: None,
        },
        SeatModalProbe {
            seat: P2,
            seat_generation: ui.tree.input_seat_generation(P2),
            panel: right,
            modal: right_modal,
            focus: Some(navigator),
            open_generation: None,
        },
    ];
    let inspect = |ui: &FretTester, panes, actions: &[fret_core::UiAction], seat| {
        inspect_dual_seat_modals(&ui.tree, root, panes, actions, seat)
    };
    let open = |ui: &mut FretTester, pane: &mut SeatModalProbe, action: fret_core::NodeId| {
        let host = ui
            .tree
            .capture_portal_host(root, pane.panel, PortalClip::Panel, PortalModal::Local)
            .unwrap();
        let layer = Layer::new(pane.modal, LayerKind::Modal).with(|layer| {
            layer.initial_focus = Some(action);
            layer.initial_focus_or_root = true;
        });
        ui.tree
            .open_portal(host, layer, pane.focus, None, pane.seat)
            .unwrap();
        present(ui);
        pane.open_generation = Some(ui.tree.layer_open_generation(pane.modal).unwrap());
        pane.focus = Some(action);
    };

    open(&mut ui, &mut panes[0], pilot_action);
    let finding = inspect(&ui, panes, &[], None);
    assert_eq!(finding.verdict, OracleVerdict::Pass, "{finding:?}");
    open(&mut ui, &mut panes[1], navigator_action);
    let retired_stamp = ui.tree.seat_stamp(P2);
    let retired_opening = panes[1].open_generation;
    for (seat, name) in [(P1, "Pilot"), (P2, "Navigator")] {
        confirm(&mut ui, seat);
        let action = take_trigger(&mut ui, "selected", seat, Some(name.into()));
        let finding = inspect(&ui, panes, std::slice::from_ref(&action), Some(seat));
        assert_eq!(finding.verdict, OracleVerdict::Pass, "{finding:?}");
        let other = if seat == P1 { P2 } else { P1 };
        assert_eq!(
            inspect(&ui, panes, &[action], Some(other)).verdict,
            OracleVerdict::Fail
        );
    }

    ui.tree.retire_input_seat(P2);
    present(&mut ui);
    assert!(!ui.tree.is_seat_stamp_live(retired_stamp));
    assert_eq!(inspect(&ui, panes, &[], None).verdict, OracleVerdict::Fail);
    panes[1].seat_generation = retired_stamp.generation + 1;
    panes[1].focus = None;
    panes[1].open_generation = None;
    let finding = inspect(&ui, panes, &[], None);
    assert_eq!(finding.verdict, OracleVerdict::Pass, "{finding:?}");

    assert!(ui.tree.set_seat_default_scope(P2, Some(right)));
    focus(&mut ui, P2, navigator);
    panes[1].focus = Some(navigator);
    let finding = inspect(&ui, panes, &[], None);
    assert_eq!(finding.verdict, OracleVerdict::Pass, "{finding:?}");
    open(&mut ui, &mut panes[1], navigator_action);
    assert_ne!(panes[1].open_generation, retired_opening);
    confirm(&mut ui, P2);
    let action = take_trigger(&mut ui, "selected", P2, Some("Navigator".into()));
    let finding = inspect(&ui, panes, &[action], Some(P2));
    assert_eq!(finding.verdict, OracleVerdict::Pass, "{finding:?}");
    assert_retained_topology(&ui.tree);
}

const SPLIT_SCREEN: &str = r#"@fret(1)

import { PauseMenuShell } from "@fret_ui/game/components/pause_menu_shell.fret"

import { SeatModalHost } from "@fret_ui/hud_recipes/seat_modal_host.fret"

import { GameTokens } from "@fret_ui/game/tokens.fret"

import { hud_high_contrast } from "@fret_ui/game/themes/high_contrast.fret"

extern left_open: Bool

extern right_open: Bool

state pages: List<String> = ["Audio", "Video", "Controls", "Network", "Accessibility", "Privacy", "Language", "Resume"]

action selected(String)

export component Scene() {
    row(w: 100vw, h: 100vh)
        @theme(apply: $env.prefers_high_contrast ? hud_high_contrast : GameTokens) {
        col(w: 50%, h: .fill) @input_seat(.left_player) {
            PauseMenuShell(open: left_open, title: "Pilot paused", status: "Connection stable", w: .fill, h: .fill) {
                fill content {
                    button(a11y_label: "Pause pilot", key: "pilot", w: .fill, h: 40px)
                }
                fill actions {
                    for page in (pages) key (page) {
                        base_button(w: .fill) {
                            on press => emit selected(page)
                            button(key: page, a11y_label: page, w: .fill, font_size: 1rem, h: clamp(2rem, .fit, .unbounded)) as part trigger
                        }
                    }
                }
            }
        }
        col(w: 50%, h: .fill) @input_seat(.right_player) {
            SeatModalHost(open: right_open, title: "Navigator paused", w: .fill, h: .fill) {
                fill content {
                    base_button(w: .fill) {
                        on press => emit selected("Map")
                        button(key: "navigator", a11y_label: "Map", w: .fill, h: 40px) as part trigger
                    }
                }
                fill modal {
                    col(gap: 8px) {
                        button(a11y_label: "Tune radio", key: "radio", h: 40px, w: 200px)
                        base_button() {
                            on press => emit selected("Unpause navigator")
                            button(key: "resume-right", a11y_label: "Unpause navigator", h: 40px, w: 200px) as part trigger
                        }
                    }
                }
            }
        }
    }
}
"#;

#[test]
fn pause_and_seat_modal_keep_local_focus_during_live_preferences_and_tail_scrolling() {
    let mut preferences = environment(SIZE).with_font_scale(2.0);
    let mut ui = mount(
        SPLIT_SCREEN,
        store([("left_open", false.into()), ("right_open", false.into())]),
        SIZE,
        MountOptions {
            environment: EnvironmentScope::Initial(preferences),
            input_roles: vec![("left_player".into(), P1), ("right_player".into(), P2)],
            ..Default::default()
        },
    );
    ui.set_viewport(preferences.viewport);
    present(&mut ui);
    let root = ui.root();
    let [pilot, navigator] = ["pilot", "navigator"].map(|key| node(&ui, key));
    focus(&mut ui, P1, pilot);
    focus(&mut ui, P2, navigator);
    set(&mut ui, "left_open", true);
    present(&mut ui);
    let [pause, scroller, last] =
        ["game-pause", "game-pause-panel", "Resume"].map(|key| node(&ui, key));
    let generation = ui.tree.layer_open_generation(pause).unwrap();
    assert!(
        !ui.tree
            .can_interact_for_seat(root, P1, pilot, Interaction::Focus)
    );
    assert_eq!(ui.tree.focused_for_seat(P2), Some(navigator));
    assert!(
        ui.tree
            .pointer_modal_shield_at(root, center(&ui, navigator))
            .is_none()
    );
    confirm(&mut ui, P2);
    take_trigger(&mut ui, "selected", P2, Some("Map".into()));

    set(&mut ui, "right_open", true);
    present(&mut ui);
    let peer_modal = crate::package_fixtures::part(&ui, "modal");
    let [radio, peer_last] = ["radio", "resume-right"].map(|key| node(&ui, key));
    focus(&mut ui, P2, radio);
    let peer_generation = ui.tree.layer_open_generation(peer_modal).unwrap();
    let native = AccessKitFrame::new(&ui);
    for (modal, label) in [(pause, "Pilot paused"), (peer_modal, "Navigator paused")] {
        assert_eq!(native.node(modal).role(), Role::Dialog);
        assert_eq!(native.node(modal).label(), Some(label));
    }
    let before = ui.tree.style(scroller).unwrap().background;
    preferences.high_contrast = true;
    preferences.reduced_motion = Some(true);
    ui.store
        .set_surface_environment(&ui.tree, root, preferences);
    ui.store.set_system_locale(Some("ar"), Direction::Rtl);
    ui.tree.set_reduced_motion(true);
    present(&mut ui);
    assert!(ui.tree.root_direction().is_rtl());
    assert_ne!(ui.tree.style(scroller).unwrap().background, before);
    assert_eq!(ui.tree.layer_open_generation(pause), Some(generation));
    assert_eq!(
        ui.tree.layer_open_generation(peer_modal),
        Some(peer_generation)
    );
    assert_eq!(ui.tree.focused_for_seat(P2), Some(radio));
    navigate(&mut ui, P2, NavDirection::Down);
    assert_eq!(ui.tree.focused_for_seat(P2), Some(peer_last));
    confirm(&mut ui, P2);
    take_trigger(&mut ui, "selected", P2, Some("Unpause navigator".into()));
    cancel(&mut ui, P2);
    assert_eq!(ui.tree.layer_open_generation(pause), Some(generation));
    assert_eq!(
        ui.tree.layer_open_generation(peer_modal),
        Some(peer_generation)
    );

    let viewport = fret_render::Rect::new(0.0, 0.0, SIZE.0, SIZE.1);
    assert!(ui.tree.scroll_limit(scroller)[1] > 0.0);
    let _ = ui.tree.set_scroll_offset(scroller, [0.0; 2]);
    present(&mut ui);
    assert_eq!(ui.tree.scroll_offset(scroller)[1], 0.0);
    let initial = inspect_overlay_tail_reachability(&ui.tree, viewport, scroller, last);
    assert_eq!(
        initial.verdict,
        OracleVerdict::Fail,
        "{initial:?}, viewport {:?}, scroll limit {:?}",
        ui.tree.visual_bounds(scroller),
        ui.tree.scroll_limit(scroller)
    );
    let point = center(&ui, scroller);
    ui.dispatch(InputEvent::Wheel {
        id: PointerId::Mouse,
        point,
        delta: [0.0, 1000.0],
        modifiers: Default::default(),
    });
    ui.pump_until_settled().unwrap();
    let finding = inspect_overlay_tail_reachability(&ui.tree, viewport, scroller, last);
    assert_eq!(finding.verdict, OracleVerdict::Pass, "{finding:?}");
    focus(&mut ui, P1, last);
    assert_eq!(ui.tree.focused_for_seat(P2), Some(peer_last));
    let native = AccessKitFrame::new(&ui);
    assert_eq!(native.update.focus, native.address(last));
    confirm(&mut ui, P1);
    take_trigger(&mut ui, "selected", P1, Some("Resume".into()));

    set(&mut ui, "left_open", false);
    present(&mut ui);
    assert_eq!(ui.tree.focused_for_seat(P1), Some(pilot));
    assert_eq!(ui.tree.focused_for_seat(P2), Some(peer_last));
    let finding = inspect_stale_modal_backdrop(
        &ui.tree,
        root,
        pause,
        ModalExitProbe {
            seat: P1,
            target: pilot,
            point: center(&ui, pilot),
        },
    );
    assert_eq!(finding.verdict, OracleVerdict::Pass, "{finding:?}");
    set(&mut ui, "right_open", false);
    present(&mut ui);
    assert_eq!(ui.tree.focused_for_seat(P2), Some(navigator));
    assert!(ui.tree.layer_open_generation(peer_modal).is_none());
    silent(&mut ui);
    assert_retained_topology(&ui.tree);
}
