//! Timed confirmation, radial aim, rebinding, and dialogue reveal.

use fret_a11y::accesskit::{Action, Live, Role};
use fret_base::{WriteOutcome, WriteRejection};
use fret_core::{Modifiers, NodeKind, PseudoState, input::GamepadAxis};
use fret_data::patch::EnvironmentScope;
use fret_render::BorderStyle;

use super::{
    AccessKitFrame, ActionResult, DOWN, FretTester, InputEvent, KeyCode, KeyStroke, NavDirection,
    NodeId, P1, P2, PointerId, UP, advance_ms, assert_parked, cancel, center, confirm, environment,
    focus, key, labelled, mount, navigate, node, present, set, silent, store, take_trigger,
};

const SIZE: (f32, f32) = (480.0, 320.0);
const HOLD: &str = r#"@fret(1)
import { HoldAction } from "@fret-ui/hud/hold_action.fret"
extern readonly progress: Number
action extracted()
template Scene {
    HoldAction(label: "Hold to extract", hold_ms: 200, decay_rate: 1, progress: progress) {
        on press => emit extracted()
    }
}
"#;

fn hold() -> FretTester {
    mount(
        HOLD,
        store([("progress", 0.0.into())]),
        SIZE,
        Default::default(),
    )
}

fn progress(ui: &FretTester, trigger: NodeId) -> f64 {
    ui.tree
        .state_attr(trigger, "data-progress")
        .unwrap()
        .parse()
        .unwrap()
}

#[test]
fn hold_pointer_paints_sampled_progress_and_early_release_decays_to_idle() {
    let mut ui = hold();
    let trigger = node(&ui, "hold-trigger");
    let point = center(&ui, trigger);
    ui.dispatch(DOWN.at(PointerId::Mouse, point));
    for _ in 0..2 {
        advance_ms(&mut ui, 50);
    }
    let charge = progress(&ui, trigger);
    assert!((charge - 0.5).abs() < 1e-6, "{charge}");
    assert_eq!(ui.tree.state_attr(trigger, "data-state"), Some("holding"));
    set(&mut ui, "progress", charge);
    present(&mut ui);
    let held = ui
        .tree
        .style(trigger)
        .unwrap()
        .decoration
        .unwrap()
        .gradient
        .unwrap();
    assert_eq!(held.stops()[1].offset, 0.5);
    assert_eq!(held.stops()[2].offset, 0.5);
    silent(&mut ui);

    ui.dispatch(UP.at(PointerId::Mouse, point));
    advance_ms(&mut ui, 25);
    let remaining = progress(&ui, trigger);
    assert!((remaining - 0.375).abs() < 1e-6, "{remaining}");
    set(&mut ui, "progress", remaining);
    present(&mut ui);
    let decayed = ui
        .tree
        .style(trigger)
        .unwrap()
        .decoration
        .unwrap()
        .gradient
        .unwrap();
    assert_eq!(decayed.stops()[1].offset, 0.375);
    assert_ne!(held, decayed);
    advance_ms(&mut ui, 50);
    advance_ms(&mut ui, 25);
    assert_eq!(ui.tree.state_attr(trigger, "data-state"), Some("idle"));
    assert_eq!(progress(&ui, trigger), 0.0);
    assert_eq!(ui.tree.pointer_capture(PointerId::Mouse), None);
    assert!(!ui.tree.pseudo_state(trigger).contains(PseudoState::ACTIVE));
    silent(&mut ui);
    assert_parked(&ui);
}

#[test]
fn hold_gamepad_threshold_arms_the_second_confirm_and_emits_exactly_once() {
    let mut ui = hold();
    let trigger = node(&ui, "hold-trigger");
    focus(&mut ui, P2, trigger);
    confirm(&mut ui, P2);
    for ms in [50, 50, 50, 25, 24] {
        advance_ms(&mut ui, ms);
    }
    assert_eq!(ui.tree.state_attr(trigger, "data-state"), Some("holding"));
    assert!((progress(&ui, trigger) - 0.995).abs() < 1e-6);
    assert_eq!(
        AccessKitFrame::new(&ui).node(trigger).label(),
        Some("Hold to extract")
    );
    confirm(&mut ui, P2);
    silent(&mut ui);

    advance_ms(&mut ui, 1);
    assert_eq!(progress(&ui, trigger), 1.0);
    assert_eq!(ui.tree.state_attr(trigger, "data-state"), Some("ready"));
    let ready = AccessKitFrame::new(&ui);
    assert_eq!(
        ready.node(trigger).label(),
        Some("Confirm again. Hold to extract")
    );
    assert!(ready.node(trigger).supports_action(Action::Click));
    silent(&mut ui);

    confirm(&mut ui, P2);
    take_trigger(&mut ui, "extracted", P2, None);
    present(&mut ui);
    assert_eq!(ui.tree.state_attr(trigger, "data-state"), Some("idle"));
    assert_eq!(
        AccessKitFrame::new(&ui).node(trigger).label(),
        Some("Hold to extract")
    );
    advance_ms(&mut ui, 200);
    silent(&mut ui);
    assert_parked(&ui);
}

const RADIAL: &str = r#"@fret(1)
import { RadialWheel } from "@fret-ui/hud/radial_wheel.fret"
theme high_contrast @theme(contrast: true) { import "@fret-ui/game/themes/high_contrast.fret" }
extern selection: String
extern west_disabled: Bool
action chosen(String)
action dismissed()
template Scene {
    col { width: 100%; height: 100%; padding: 16px; align-items: "start"
        RadialWheel(value: selection, size: 220, deadzone: 22, show_cancel: true, items: [
            { id: "east", label: "East" },
            { id: "south", label: "South" },
            { id: "west", label: "West", disabled: west_disabled },
            { id: "north", label: "North" },
        ]) {
            on select(id) => emit chosen(id)
            on cancel => emit dismissed()
        }
    }
}
"#;

fn radial(west_disabled: bool) -> FretTester {
    let mut preferences = environment(SIZE);
    preferences.high_contrast = true;
    mount(
        RADIAL,
        store([
            ("selection", "".into()),
            ("west_disabled", west_disabled.into()),
        ]),
        SIZE,
        fret_data::patch::MountOptions {
            environment: EnvironmentScope::Initial(preferences),
            ..Default::default()
        },
    )
}

fn axis(ui: &mut FretTester, axis: GamepadAxis, value: f32) {
    ui.dispatch(InputEvent::GamepadAxis {
        seat: P1,
        axis,
        value,
    });
}

#[track_caller]
fn assert_aim(ui: &FretTester, active: Option<&str>) {
    for label in ["East", "South", "West", "North"] {
        assert_eq!(
            ui.tree
                .pseudo_state(labelled(ui, label))
                .contains(PseudoState::SELECTED),
            active == Some(label),
            "radial sector {label}"
        );
    }
}

#[test]
fn radial_stick_deadzones_recoil_dpad_skip_and_cancel_before_host_settlement() {
    let mut ui = radial(true);
    let wheel = node(&ui, "wheel");
    let south = labelled(&ui, "South");
    let west = labelled(&ui, "West");
    focus(&mut ui, P1, wheel);
    axis(&mut ui, GamepadAxis::RightStickX, 0.2);
    assert_aim(&ui, None);
    axis(&mut ui, GamepadAxis::RightStickX, 0.95);
    assert_aim(&ui, Some("East"));
    advance_ms(&mut ui, 10);
    axis(&mut ui, GamepadAxis::RightStickX, 0.0);
    advance_ms(&mut ui, 20);
    axis(&mut ui, GamepadAxis::RightStickX, -0.55);
    assert_aim(&ui, Some("East"));
    navigate(&mut ui, P1, NavDirection::Right);
    assert_aim(&ui, Some("South"));
    navigate(&mut ui, P1, NavDirection::Right);
    assert_aim(&ui, Some("North"));
    silent(&mut ui);

    cancel(&mut ui, P1);
    assert_aim(&ui, None);
    take_trigger(&mut ui, "dismissed", P1, None);
    confirm(&mut ui, P1);
    silent(&mut ui);
    let a11y = AccessKitFrame::new(&ui);
    assert_eq!(a11y.node(wheel).role(), Role::Menu);
    assert_eq!(a11y.node(south).role(), Role::MenuItem);
    assert!(a11y.node(west).is_disabled());
    assert_eq!(
        a11y.request(&mut ui, west, Action::Click),
        ActionResult::Ignored
    );

    navigate(&mut ui, P1, NavDirection::Right);
    navigate(&mut ui, P1, NavDirection::Right);
    assert_aim(&ui, Some("South"));
    axis(&mut ui, GamepadAxis::L2, 1.0);
    silent(&mut ui);
    axis(&mut ui, GamepadAxis::L2, 0.0);
    let request = take_trigger(&mut ui, "chosen", P1, Some("south".into()));
    assert!(ui.base.edit_key_for_action(&request).is_some());
    let path = ui.store.path("selection");
    assert_eq!(
        ui.store.get(path).and_then(fret_data::UiValue::as_str),
        Some("")
    );
    present(&mut ui);
    silent(&mut ui);
    set(&mut ui, "selection", "south");
    let revision = ui.store.revision(path).unwrap();
    let accepted = WriteOutcome::Accepted {
        canonical: "south".into(),
        revision,
    };
    assert!(ui.acknowledge_base_write(&request, accepted.clone()));
    assert!(!ui.acknowledge_base_write(&request, accepted));
    present(&mut ui);
    assert_aim(&ui, None);
    assert_eq!(
        ui.store.get(path).and_then(|value| value.as_str()),
        Some("south")
    );
    assert!(
        AccessKitFrame::new(&ui)
            .node(wheel)
            .active_descendant()
            .is_none()
    );
    confirm(&mut ui, P1);
    silent(&mut ui);
}

#[test]
fn radial_high_contrast_changes_the_same_disabled_sector_without_fading_it() {
    let mut ui = radial(false);
    let west = labelled(&ui, "West");
    #[cfg(feature = "cpu-golden")]
    let (mut renderer, bounds, enabled_pixels) = {
        let mut renderer = fret_test::golden::CpuGoldenRenderer::default();
        let bounds = ui.tree.visual_bounds(west).unwrap();
        let pixels = sector_pixels(&renderer.capture(&ui).unwrap().image, bounds);
        (renderer, bounds, pixels)
    };
    let enabled = ui.tree.style(west).unwrap();
    assert_eq!(enabled.opacity, 1.0);
    assert_eq!(
        enabled
            .decoration
            .as_ref()
            .map_or(BorderStyle::Solid, |paint| paint.border_style),
        BorderStyle::Solid
    );
    assert!(
        AccessKitFrame::new(&ui)
            .node(west)
            .supports_action(Action::Click)
    );

    set(&mut ui, "west_disabled", true);
    present(&mut ui);
    assert_eq!(labelled(&ui, "West"), west);
    let disabled = ui.tree.style(west).unwrap();
    assert_eq!(disabled.opacity, 1.0);
    assert!(disabled.border_width > 0.0);
    assert_eq!(
        disabled.decoration.unwrap().border_style,
        BorderStyle::Dashed
    );
    assert_ne!(enabled.background, disabled.background);
    assert_ne!(enabled.border_color, disabled.border_color);
    let a11y = AccessKitFrame::new(&ui);
    assert!(a11y.node(west).is_disabled());
    assert!(!a11y.node(west).supports_action(Action::Click));
    #[cfg(feature = "cpu-golden")]
    {
        assert_eq!(ui.tree.visual_bounds(west), Some(bounds));
        let image = renderer.capture(&ui).unwrap().image;
        let disabled_pixels = sector_pixels(&image, bounds);
        let finding = fret_tooling::oracle::inspect_high_contrast_disabled(
            &ui.tree,
            west,
            &enabled_pixels,
            &disabled_pixels,
        );
        assert_eq!(
            finding.verdict,
            fret_tooling::oracle::OracleVerdict::Pass,
            "{finding:?}"
        );
    }
    silent(&mut ui);
}

#[cfg(feature = "cpu-golden")]
fn sector_pixels(image: &fret_test::golden::RgbaImage, bounds: fret_render::Rect) -> Vec<[u8; 4]> {
    let x = bounds.x.floor() as u32..(bounds.x + bounds.width).ceil() as u32;
    let y = bounds.y.floor() as u32..(bounds.y + bounds.height).ceil() as u32;
    y.flat_map(|y| x.clone().map(move |x| image.pixel(x, y).unwrap()))
        .collect()
}

const KEYBIND: &str = r#"@fret(1)
import { KeybindCapture } from "@fret-ui/hud/keybind_capture.fret"
extern binding: String
extern conflict: String
action proposed(String)
action cancelled()
template Scene {
    KeybindCapture(action_label: "Interact", binding: binding, conflict: conflict) {
        on change(next) => emit proposed(next)
        on cancel => emit cancelled()
    }
}
"#;

fn keybind() -> FretTester {
    mount(
        KEYBIND,
        store([("binding", "Key(E)".into()), ("conflict", "".into())]),
        SIZE,
        Default::default(),
    )
}

#[test]
fn keybind_swallows_repeat_and_reports_host_conflict_then_accepts_a_retry() {
    let mut ui = keybind();
    let trigger = node(&ui, "rebind-trigger");
    AccessKitFrame::new(&ui).click(&mut ui, trigger);
    present(&mut ui);
    assert_eq!(
        AccessKitFrame::new(&ui).node(trigger).label(),
        Some("Interact: Press a key or button")
    );
    let chord = KeyStroke::logical(
        KeyCode::Character("k".into()),
        Modifiers {
            ctrl: true,
            shift: true,
            ..Default::default()
        },
    );
    assert!(
        ui.dispatch(InputEvent::KeyDown {
            stroke: chord.clone(),
            repeat: true
        })
        .consumed
    );
    assert_eq!(ui.tree.state_attr(trigger, "data-capturing"), Some("true"));
    silent(&mut ui);
    assert!(
        ui.dispatch(InputEvent::KeyDown {
            stroke: chord.clone(),
            repeat: false
        })
        .consumed
    );
    ui.dispatch(InputEvent::KeyUp { stroke: chord });
    let request = take_trigger(&mut ui, "proposed", P1, Some("Ctrl+Shift+Key(K)".into()));
    assert_eq!(ui.tree.state_attr(trigger, "data-capturing"), None);
    present(&mut ui);
    assert_eq!(
        AccessKitFrame::new(&ui).node(trigger).label(),
        Some("Interact: Key(E)")
    );

    let rejected = WriteOutcome::Rejected(WriteRejection {
        code: "conflict".into(),
        message: "Already bound to Jump".into(),
    });
    assert!(ui.acknowledge_base_write(&request, rejected.clone()));
    set(&mut ui, "conflict", "Already bound to Jump");
    present(&mut ui);
    let feedback = node(&ui, "rebind-feedback");
    let a11y = AccessKitFrame::new(&ui);
    assert_eq!(a11y.node(trigger).described_by(), &[a11y.address(feedback)]);
    assert_eq!(a11y.node(feedback).live(), Some(Live::Polite));
    assert!(
        matches!(ui.tree.kind(feedback), Some(NodeKind::Text(value)) if value.as_str() == "Already bound to Jump")
    );

    a11y.click(&mut ui, trigger);
    key(&mut ui, KeyCode::Character("j".into()));
    let retry = take_trigger(&mut ui, "proposed", P1, Some("Key(J)".into()));
    assert!(!ui.acknowledge_base_write(&request, rejected));
    set(&mut ui, "binding", "Key(J)");
    let path = ui.store.path("binding");
    let revision = ui.store.revision(path).unwrap();
    assert!(ui.acknowledge_base_write(
        &retry,
        WriteOutcome::Accepted {
            canonical: "Key(J)".into(),
            revision
        }
    ));
    set(&mut ui, "conflict", "");
    present(&mut ui);
    let a11y = AccessKitFrame::new(&ui);
    assert_eq!(a11y.node(trigger).label(), Some("Interact: Key(J)"));
    assert!(a11y.node(trigger).described_by().is_empty());
    silent(&mut ui);
}

#[test]
fn keybind_escape_and_window_blur_end_capture_without_proposing_a_binding() {
    let mut ui = keybind();
    let trigger = node(&ui, "rebind-trigger");
    focus(&mut ui, P1, trigger);
    for interrupt in [
        InputEvent::KeyDown {
            stroke: KeyStroke::logical(KeyCode::Escape, Default::default()),
            repeat: false,
        },
        InputEvent::WindowFocus(false),
    ] {
        key(&mut ui, KeyCode::Enter);
        assert_eq!(ui.tree.state_attr(trigger, "data-capturing"), Some("true"));
        silent(&mut ui);
        ui.dispatch(interrupt);
        take_trigger(&mut ui, "cancelled", P1, None);
        assert_eq!(ui.tree.state_attr(trigger, "data-capturing"), None);
        ui.dispatch(InputEvent::WindowFocus(true));
        present(&mut ui);
        key(&mut ui, KeyCode::Character("q".into()));
        silent(&mut ui);
        assert_eq!(
            AccessKitFrame::new(&ui).node(trigger).label(),
            Some("Interact: Key(E)")
        );
        assert!(
            matches!(ui.tree.kind(node(&ui, "rebind-feedback")), Some(NodeKind::Text(value)) if value.as_str() == "Capture cancelled")
        );
    }
}

const DIALOGUE: &str = r#"@fret(1)
import { TypewriterDialog } from "@fret-ui/hud/typewriter_dialog.fret"
extern line: String
action completed()
action advanced()
template Scene {
    TypewriterDialog(speaker: "Pilot", line: line, speed: 10) {
        root { width: 260px }
        on complete => emit completed()
        on advance => emit advanced()
    }
}
"#;

fn dialogue() -> FretTester {
    mount(
        DIALOGUE,
        store([("line", "e\u{301}👩‍🚀! Ready".into())]),
        SIZE,
        Default::default(),
    )
}

#[test]
fn typewriter_reveals_graphemes_without_reflow_then_accesskit_skips_and_continues() {
    let mut ui = dialogue();
    let text = node(&ui, "tw-text");
    let advance = node(&ui, "tw-advance");
    let bounds = ui.tree.local_bounds(text).unwrap();
    let visible = |ui: &FretTester| ui.tree.text_style(text).unwrap().visible_chars;
    assert_eq!(visible(&ui), Some(0));
    advance_ms(&mut ui, 99);
    assert_eq!(visible(&ui), Some(0));
    advance_ms(&mut ui, 1);
    assert_eq!(
        visible(&ui),
        Some(1),
        "letter and combining mark are one grapheme"
    );
    advance_ms(&mut ui, 100);
    assert_eq!(visible(&ui), Some(2), "ZWJ emoji reveals as one grapheme");
    assert_eq!(ui.tree.local_bounds(text), Some(bounds));
    silent(&mut ui);

    let revealing = AccessKitFrame::new(&ui);
    assert_eq!(revealing.node(advance).label(), Some("Skip"));
    revealing.click(&mut ui, advance);
    take_trigger(&mut ui, "completed", P1, None);
    present(&mut ui);
    assert_eq!(visible(&ui), None);
    assert_eq!(ui.tree.local_bounds(text), Some(bounds));
    assert_parked(&ui);

    let complete = AccessKitFrame::new(&ui);
    assert_eq!(complete.node(advance).label(), Some("Continue"));
    complete.click(&mut ui, advance);
    take_trigger(&mut ui, "advanced", P1, None);
    advance_ms(&mut ui, 1000);
    silent(&mut ui);
    assert_parked(&ui);
}

#[test]
fn typewriter_live_reduced_motion_finishes_once_discards_wakes_and_does_not_rewind() {
    let mut ui = dialogue();
    let text = node(&ui, "tw-text");
    let advance = node(&ui, "tw-advance");
    advance_ms(&mut ui, 100);
    assert_eq!(ui.tree.text_style(text).unwrap().visible_chars, Some(1));
    assert!(matches!(
        ui.tree
            .surface_wake_demand(ui.root(), ui.tree.frame_monotonic_ns())
            .demand,
        fret_core::WakeDemand::OneShotDeadline { .. }
    ));

    let root = ui.root();
    let mut preferences = environment(SIZE);
    preferences.reduced_motion = Some(true);
    ui.store
        .set_surface_environment(&ui.tree, root, preferences);
    ui.tree.set_reduced_motion(true);
    present(&mut ui);
    take_trigger(&mut ui, "completed", P1, None);
    assert_eq!(ui.tree.text_style(text).unwrap().visible_chars, None);
    assert_eq!(
        AccessKitFrame::new(&ui).node(advance).label(),
        Some("Continue")
    );
    assert_parked(&ui);

    preferences.reduced_motion = Some(false);
    ui.store
        .set_surface_environment(&ui.tree, root, preferences);
    ui.tree.set_reduced_motion(false);
    advance_ms(&mut ui, 500);
    assert_eq!(
        AccessKitFrame::new(&ui).node(advance).label(),
        Some("Continue")
    );
    silent(&mut ui);
    assert_parked(&ui);
    set(&mut ui, "line", "A new line");
    present(&mut ui);
    assert_eq!(ui.tree.text_style(text).unwrap().visible_chars, Some(0));
    assert_eq!(AccessKitFrame::new(&ui).node(advance).label(), Some("Skip"));
}
