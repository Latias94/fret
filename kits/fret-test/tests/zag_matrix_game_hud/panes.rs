use fret_a11y::accesskit::Role;
use fret_core::{behaviors::Interaction, layout::Direction};
use fret_data::patch::{EnvironmentScope, MountOptions};
use fret_test::assert_retained_topology;
use fret_tooling::oracle::{
    ModalExitProbe, OracleVerdict, inspect_overlay_tail_reachability, inspect_stale_modal_backdrop,
};

use super::{
    AccessKitFrame, InputEvent, NavDirection, P1, P2, PointerId, cancel, center, confirm,
    environment, focus, mount, navigate, node, present, set, silent, store, take_trigger,
};

const SIZE: (f32, f32) = (720.0, 300.0);
const SPLIT_SCREEN: &str = r#"@fret(1)
import "@fret-ui/game/components/pause_menu_shell.fret"
import "@fret-ui/hud/seat_modal_host.fret"
theme high_contrast @theme(contrast: true) { import "@fret-ui/game/themes/high_contrast.fret" }
extern left_open: Bool
extern right_open: Bool
state pages: List<String> = ["Audio", "Video", "Controls", "Network", "Accessibility", "Privacy", "Language", "Resume"]
action selected(String)
template Scene {
    row { width: 100vw; height: 100vh
        col @input-seat(left_player) { width: 50%; height: 100%; position: "relative"
            PauseMenuShell(open: left_open, title: "Pilot paused", status: "Connection stable") {
                slot content { button("Pause pilot") { key: "pilot"; height: 40px } }
                slot actions {
                    for page in (pages) key (page) {
                        base_button {
                            on press => emit selected(page)
                            button @part(trigger) { key: page; value: page; font-size: 1rem; min-height: 2rem; flex-shrink: 0 }
                        }
                    }
                }
            }
        }
        col @input-seat(right_player) { width: 50%; height: 100%
            SeatModalHost(open: right_open, title: "Navigator paused") {
                slot content {
                    base_button {
                        on press => emit selected("Map")
                        button @part(trigger) { key: "navigator"; value: "Map"; height: 40px }
                    }
                }
                slot modal {
                    col { gap: 8px
                        button("Tune radio") { key: "radio"; height: 40px; width: 200px }
                        base_button {
                            on press => emit selected("Unpause navigator")
                            button @part(trigger) { key: "resume-right"; value: "Unpause navigator"; height: 40px; width: 200px }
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
    let [
        pilot,
        navigator,
        pause,
        peer_modal,
        scroller,
        last,
        radio,
        peer_last,
    ] = [
        "pilot",
        "navigator",
        "game-pause",
        "hud-seat-modal",
        "game-pause-panel",
        "Resume",
        "radio",
        "resume-right",
    ]
    .map(|key| node(&ui, key));
    focus(&mut ui, P1, pilot);
    focus(&mut ui, P2, navigator);
    set(&mut ui, "left_open", true);
    present(&mut ui);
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
    assert_eq!(
        inspect_overlay_tail_reachability(&ui.tree, viewport, scroller, last).verdict,
        OracleVerdict::Fail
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
