//! Timed confirmation, radial aim, rebinding, and dialogue reveal.

use fret_a11y::accesskit::{Action, Live, Role};
use fret_base::{WriteOutcome, WriteRejection};
use fret_core::{Modifiers, PseudoState, input::GamepadAxis, semantics::SemanticsRole};
use fret_data::patch::{EnvironmentScope, MountOptions};
use fret_render::{BorderStyle, Color};

use crate::package_fixtures::part;

use super::{
    AccessKitFrame, ActionResult, DOWN, FretTester, InputEvent, KeyCode, KeyStroke, NavDirection,
    NodeId, P1, P2, PointerId, UP, advance_ms, assert_parked, cancel, center, confirm, environment,
    focus, key, labelled, labelled_role, mount, navigate, node, present, set, silent, store,
    take_trigger,
};

const SIZE: (f32, f32) = (480.0, 320.0);
const HOLD: &str = r#"@fret(1)

import { HoldAction } from "@fret_ui/hud_recipes/hold_action.fret"

extern readonly progress: Number
extern readonly ready: Bool

action extracted()

export component Scene() {
    HoldAction(label: "Hold to extract", hold_ms: 200, decay_rate: 1, progress: progress, ready: ready) {
        on press => emit extracted()
    }
}
"#;

fn hold() -> FretTester {
    mount(
        HOLD,
        store([("progress", 0.0.into()), ("ready", false.into())]),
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

fn painted_progress(ui: &FretTester) -> f32 {
    let track = part(ui, "progress");
    let fill = ui.tree.children(track)[0];
    ui.tree.visual_bounds(fill).unwrap().width / ui.tree.bounds(track).unwrap().width
}

#[test]
fn hold_pointer_paints_sampled_progress_and_early_release_decays_to_idle() {
    let mut ui = hold();
    let trigger = part(&ui, "trigger");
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
    let painted = painted_progress(&ui);
    assert!((painted - 0.5).abs() < 1e-6, "painted fraction {painted}");
    silent(&mut ui);

    ui.dispatch(UP.at(PointerId::Mouse, point));
    present(&mut ui);
    advance_ms(&mut ui, 25);
    let remaining = progress(&ui, trigger);
    assert!((remaining - 0.375).abs() < 1e-6, "{remaining}");
    set(&mut ui, "progress", remaining);
    present(&mut ui);
    let painted = painted_progress(&ui);
    assert!((painted - 0.375).abs() < 1e-6, "painted fraction {painted}");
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
    let trigger = part(&ui, "trigger");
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
    set(&mut ui, "ready", true);
    present(&mut ui);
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
    set(&mut ui, "ready", false);
    present(&mut ui);
    assert_eq!(
        AccessKitFrame::new(&ui).node(trigger).label(),
        Some("Hold to extract")
    );
    advance_ms(&mut ui, 200);
    silent(&mut ui);
    assert_parked(&ui);
}

const RADIAL: &str = r#"@fret(1)

import { RadialWheel } from "@fret_ui/hud_recipes/radial_wheel.fret"

import { hud_high_contrast } from "@fret_ui/game/themes/high_contrast.fret"

extern selection: String

extern west_disabled: Bool

action chosen(String)

action dismissed()

export component Scene() {
    col(w: 100%, h: 100%, pad: 16px, align_x: .start) @theme(apply: hud_high_contrast) {
        RadialWheel(
            value: selection,
            size: 220,
            deadzone: 22,
            show_cancel: true,
            items: [
            { id: "east", label: "East" },
            { id: "south", label: "South" },
            { id: "west", label: "West", disabled: west_disabled },
            { id: "north", label: "North" },
        ],
        ) {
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
    let wheel = labelled(&ui, "Action wheel");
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
    ui.pump_until_settled().unwrap();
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
            enabled.opacity,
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

#[test]
fn minimap_zoom_and_vec3_ratio_lock_show_dashes_without_fading_in_high_contrast() {
    let size = (510.0, 340.0);
    let mut preferences = environment(size);
    preferences.high_contrast = true;
    let mut ui = mount(
        r#"@fret(1)

import { MinimapFrame } from "@fret_ui/hud_recipes/minimap_frame.fret"

import { Vec3Row } from "@fret_ui/studio/components/vec3_row.fret"

import { hud_high_contrast } from "@fret_ui/game/themes/high_contrast.fret"
import { studio_high_contrast } from "@fret_ui/studio/themes/high_contrast.fret"

extern blocked: Bool

extern locked: Bool

action zoom()

action toggle_lock()

export component Scene() {
    col(w: 100%, h: 100%, pad: 10px, gap: 8px)
        @theme(apply: [hud_high_contrast, studio_high_contrast]) {
        MinimapFrame(can_zoom_in: !blocked, can_zoom_out: !blocked) {
            on zoom_in => emit zoom()
            on zoom_out => emit zoom()
        }
        Vec3Row(label: "Position", show_link: true, disabled: blocked, read_only: locked) {
            on toggle_proportional => emit toggle_lock()
        }
    }
}
"#,
        store([("blocked", false.into()), ("locked", false.into())]),
        size,
        MountOptions {
            environment: EnvironmentScope::Initial(preferences),
            ..Default::default()
        },
    );
    let targets = ["Zoom in", "Zoom out", "Link Position axes"].map(|name| labelled(&ui, name));
    let enabled = targets.map(|node| ui.tree.style(node).unwrap().opacity);
    let assert_disabled = |ui: &FretTester, index: usize| {
        let node = targets[index];
        let style = ui.tree.style(node).unwrap();
        assert_eq!(style.opacity, enabled[index]);
        assert!(style.border_width > 0.0 && style.border_color.a > 0.0);
        assert_eq!(style.decoration.unwrap().border_style, BorderStyle::Dashed);
        let access = AccessKitFrame::new(ui);
        assert!(access.node(node).is_disabled());
        assert!(!access.node(node).supports_action(Action::Click));
    };
    super::click(&mut ui, targets[0]);
    take_trigger(&mut ui, "zoom", P1, None);
    set(&mut ui, "blocked", true);
    advance_ms(&mut ui, 150);
    for (index, target) in targets.into_iter().enumerate() {
        assert_disabled(&ui, index);
        super::click(&mut ui, target);
        silent(&mut ui);
    }
    set(&mut ui, "blocked", false);
    set(&mut ui, "locked", true);
    advance_ms(&mut ui, 150);
    assert_disabled(&ui, 2);
    super::click(&mut ui, targets[2]);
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

import { KeybindCapture } from "@fret_ui/hud_recipes/keybind_capture.fret"

extern binding: String

extern conflict: String

extern readonly capturing: Bool

action proposed(String)

action cancelled()

export component Scene() {
    KeybindCapture &capture(action_label: "Interact", binding: binding, conflict: conflict, capturing: capturing) {
        on change(next) => emit proposed(next)
        on cancel => emit cancelled()
    }
}
"#;

fn keybind() -> FretTester {
    mount(
        KEYBIND,
        store([
            ("binding", "Key(E)".into()),
            ("conflict", "".into()),
            ("capturing", false.into()),
        ]),
        SIZE,
        Default::default(),
    )
}

fn present_capture(ui: &mut FretTester) {
    let root = ui.mounted().unwrap().named_node("capture").unwrap();
    let capture = ui.base.control(root).unwrap();
    let path = ui.store.path("capturing");
    let _ = ui
        .store
        .set(path, ui.base.input_capture_is_armed(capture).into());
    present(ui);
}

#[test]
fn keybind_swallows_repeat_and_reports_host_conflict_then_accepts_a_retry() {
    let mut ui = keybind();
    let trigger = part(&ui, "trigger");
    AccessKitFrame::new(&ui).click(&mut ui, trigger);
    present_capture(&mut ui);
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
    present_capture(&mut ui);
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
    let feedback = part(&ui, "feedback");
    let a11y = AccessKitFrame::new(&ui);
    assert_eq!(a11y.node(trigger).described_by(), &[a11y.address(feedback)]);
    assert_eq!(a11y.node(feedback).live(), Some(Live::Polite));
    assert_eq!(
        ui.tree.text_content(feedback).unwrap().as_str(),
        "Already bound to Jump"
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
    let trigger = part(&ui, "trigger");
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
        present_capture(&mut ui);
        assert_eq!(
            AccessKitFrame::new(&ui).node(trigger).label(),
            Some("Interact: Press a key or button")
        );
        silent(&mut ui);
        ui.dispatch(interrupt);
        take_trigger(&mut ui, "cancelled", P1, None);
        assert_eq!(ui.tree.state_attr(trigger, "data-capturing"), None);
        ui.dispatch(InputEvent::WindowFocus(true));
        present_capture(&mut ui);
        key(&mut ui, KeyCode::Character("q".into()));
        silent(&mut ui);
        assert_eq!(
            AccessKitFrame::new(&ui).node(trigger).label(),
            Some("Interact: Key(E)")
        );
        let feedback = part(&ui, "feedback");
        assert_eq!(
            ui.tree.text_content(feedback).unwrap().as_str(),
            "Capture cancelled"
        );
    }
}

const DIALOGUE: &str = r#"@fret(1)

import { TypewriterDialog } from "@fret_ui/hud_recipes/typewriter_dialog.fret"

extern line: String

state completed_line: String? = null

action completed()

action advanced()

export component Scene() {
    TypewriterDialog(speaker: "Pilot", line: line, revealing: line != completed_line, speed: 10, w: 260px) {
        on complete => {
            set completed_line = line
            emit completed()
        }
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
    let text = part(&ui, "text");
    let advance = part(&ui, "advance");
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
    let text = part(&ui, "text");
    let advance = part(&ui, "advance");
    advance_ms(&mut ui, 100);
    assert_eq!(ui.tree.text_style(text).unwrap().visible_chars, Some(1));
    assert!(matches!(
        ui.base
            .surface_timer_wake_demand(&ui.tree, ui.root(), ui.tree.frame_monotonic_ns())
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
    present(&mut ui);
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

#[test]
fn dialog_high_contrast_marks_disabled_choices_with_a_dashed_border_even_under_the_pointer() {
    let mut preferences = environment(SIZE);
    preferences.high_contrast = true;
    let mut ui = mount(
        r#"@fret(1)

import { DialogBox } from "@fret_ui/hud_recipes/dialog_box.fret"

import { hud_high_contrast } from "@fret_ui/game/themes/high_contrast.fret"

action chosen(RowKey)

export component Scene() {
    col(w: .fill) @theme(apply: hud_high_contrast) {
        DialogBox(line: "Choose a route", choices: [
            { id: 1u64, label: "Dock" },
            { id: 2u64, label: "Bridge", disabled: true },
        ]) {
            on choose(id) => emit chosen(id)
        }
    }
}
"#,
        store([]),
        SIZE,
        fret_data::patch::MountOptions {
            environment: EnvironmentScope::Initial(preferences),
            ..Default::default()
        },
    );
    assert_eq!(ui.tree.node_foreground(part(&ui, "line")), Color::WHITE);
    let [enabled, disabled] =
        ["Dock", "Bridge"].map(|label| labelled_role(&ui, label, SemanticsRole::Button));
    let normal = ui.tree.style(enabled).unwrap();
    let locked = ui.tree.style(disabled).unwrap();
    assert_eq!((normal.opacity, locked.opacity), (1.0, 1.0));
    assert!(locked.border_width > 0.0);
    assert_eq!(locked.decoration.unwrap().border_style, BorderStyle::Dashed);
    assert_eq!(
        normal
            .decoration
            .map_or(BorderStyle::Solid, |paint| paint.border_style),
        BorderStyle::Solid
    );
    let access = AccessKitFrame::new(&ui);
    assert!(access.node(disabled).is_disabled());
    assert!(!access.node(disabled).supports_action(Action::Click));
    assert!(access.node(enabled).supports_action(Action::Click));

    let point = center(&ui, disabled);
    ui.dispatch(fret_core::input::PointerPhase::Move([0.0; 2]).at(PointerId::Mouse, point));
    present(&mut ui);
    assert_eq!(
        ui.tree.style(disabled).unwrap().border_color,
        locked.border_color
    );
    super::click(&mut ui, disabled);
    silent(&mut ui);
    let point = center(&ui, enabled);
    ui.dispatch(fret_core::input::PointerPhase::Move([0.0; 2]).at(PointerId::Mouse, point));
    present(&mut ui);
    assert!(ui.tree.pseudo_state(enabled).contains(PseudoState::HOVERED));
    super::click(&mut ui, enabled);
    take_trigger(&mut ui, "chosen", P1, Some(1_u64.into()));
}

#[test]
fn opening_pause_during_a_hold_clears_capture_and_requires_a_new_press() {
    let mut ui = mount(
        r#"@fret(1)

import { PauseMenuShell } from "@fret_ui/game/components/pause_menu_shell.fret"

import { HoldAction } from "@fret_ui/hud_recipes/hold_action.fret"

extern paused: Bool

action extracted()

export component Scene() {
    PauseMenuShell(open: paused, title: "Paused") {
        fill content {
            HoldAction(label: "Extract", hold_ms: 200, decay_rate: 1) {
                on press => emit extracted()
            }
        }
        fill actions {
            button(a11y_label: "Resume", key: "resume", h: 36px)
        }
    }
}
"#,
        store([("paused", false.into())]),
        SIZE,
        Default::default(),
    );
    let trigger = part(&ui, "trigger");
    let point = center(&ui, trigger);
    ui.dispatch(DOWN.at(PointerId::Mouse, point));
    advance_ms(&mut ui, 60);
    assert!(progress(&ui, trigger) > 0.0);
    assert_eq!(
        ui.tree.pointer_capture(PointerId::Mouse).unwrap().target,
        trigger
    );
    set(&mut ui, "paused", true);
    present(&mut ui);
    let pause = part(&ui, "scrim");
    assert!(ui.tree.layer_open_generation(pause).is_some());
    assert!(ui.tree.pointer_capture(PointerId::Mouse).is_none());
    assert!(!ui.tree.pseudo_state(trigger).contains(PseudoState::ACTIVE));
    ui.dispatch(UP.at(PointerId::Mouse, point));
    for _ in 0..4 {
        advance_ms(&mut ui, 60);
    }
    silent(&mut ui);

    set(&mut ui, "paused", false);
    present(&mut ui);
    assert_eq!(ui.tree.focused(), Some(trigger));
    assert_eq!(progress(&ui, trigger), 0.0);
    ui.dispatch(DOWN.at(PointerId::Mouse, point));
    for _ in 0..4 {
        advance_ms(&mut ui, 60);
    }
    ui.dispatch(UP.at(PointerId::Mouse, point));
    take_trigger(&mut ui, "extracted", P1, None);
}

#[test]
fn covered_stack_layer_can_disable_and_unmount_without_stealing_input() {
    use fret_core::behaviors::Interaction;
    use fret_game::stack::{ActivatableStack, InputRoutePolicy};

    let mut ui = mount(
        r#"@fret(1)

extern lower_visible: Bool

extern lower_disabled: Bool

action activated(String)

export component Scene() {
    col(key: "hud", w: 100%, h: 100%) {
        button(a11y_label: "Base", key: "base", h: 32px) {
            on click => emit activated("base")
        }
        if (lower_visible) {
            col(key: "lower", disabled: lower_disabled) {
                button(a11y_label: "Lower", key: "lower-action", h: 32px) {
                    on click => emit activated("lower")
                }
            }
        }
        col(key: "upper") {
            button(a11y_label: "Upper", key: "upper-action", h: 32px) {
                on click => emit activated("upper")
            }
        }
    }
}
"#,
        store([
            ("lower_visible", true.into()),
            ("lower_disabled", false.into()),
        ]),
        SIZE,
        Default::default(),
    );
    let hud = node(&ui, "hud");
    let lower = node(&ui, "lower");
    let lower_action = node(&ui, "lower-action");
    let upper = node(&ui, "upper");
    let upper_action = node(&ui, "upper-action");
    let surface = ui.root();
    let mut stack =
        ActivatableStack::new(&mut ui.tree, hud, InputRoutePolicy::GAME_AND_UI).unwrap();
    stack
        .push(&mut ui.tree, lower, InputRoutePolicy::GAME_AND_UI)
        .unwrap();
    focus(&mut ui, P1, lower_action);
    stack
        .push(&mut ui.tree, upper, InputRoutePolicy::UI_ONLY)
        .unwrap();
    focus(&mut ui, P1, upper_action);
    set(&mut ui, "lower_disabled", true);
    present(&mut ui);
    assert!(
        !ui.tree
            .can_interact_in(surface, lower_action, Interaction::Activate)
    );
    for remove in [false, true] {
        if remove {
            set(&mut ui, "lower_visible", false);
            present(&mut ui);
            assert!(ui.tree.occupant_id(lower).is_none());
        }
        stack.refresh(&mut ui.tree).unwrap();
        assert_eq!(stack.active_node(), upper);
        assert_eq!(stack.input_route_policy(), InputRoutePolicy::UI_ONLY);
        assert_eq!(ui.tree.focused(), Some(upper_action));
        key(&mut ui, KeyCode::Enter);
        take_trigger(&mut ui, "activated", P1, Some("upper".into()));
    }
    assert_eq!(stack.pop(&mut ui.tree).unwrap(), Some(upper));
    assert_eq!(stack.active_node(), hud);
    assert_eq!(stack.input_route_policy(), InputRoutePolicy::GAME_AND_UI);
    assert!(stack.pop(&mut ui.tree).unwrap().is_none());
    silent(&mut ui);
}

#[test]
fn pause_blocks_stale_radial_transfer_and_rebind_gestures() {
    for (widget, start_label) in [
        (
            r#"RadialWheel(items: [{ id: "east", label: "East" }, { id: "west", label: "West" }]) {
    on select(id) => emit chosen(id)
}"#,
            "East",
        ),
        (
            r#"InventoryTransfer(label: "Inventory", slots: [{ id: 1u64, label: "One" }, { id: 2u64, label: "Two" }]) {
    on pickup(id) => emit picked(id);
    on transfer(move) => emit moved(move)
}"#,
            "One",
        ),
        (
            r#"KeybindCapture(action_label: "Interact", binding: "Key(E)") {
    on change(binding) => emit proposed(binding)
}"#,
            "Interact: Key(E)",
        ),
    ] {
        let source = format!(
            r#"@fret(1)

import {{ PauseMenuShell }} from "@fret_ui/game/components/pause_menu_shell.fret"

import {{ RadialWheel }} from "@fret_ui/hud_recipes/radial_wheel.fret"

import {{ InventoryTransfer, TransferIntent }} from "@fret_ui/hud_recipes/inventory_transfer.fret"

import {{ KeybindCapture }} from "@fret_ui/hud_recipes/keybind_capture.fret"

extern paused: Bool

action chosen(String)

action picked(RowKey)

action moved(TransferIntent)

action proposed(String)

export component Scene() {{
    PauseMenuShell(open: paused) {{
        fill content {{
            {widget}
        }}
        fill actions {{
            button(a11y_label: "Resume", key: "resume", h: 36px)
        }}
    }}
}}
"#
        );
        let mut ui = mount(
            &source,
            store([("paused", false.into())]),
            SIZE,
            Default::default(),
        );
        let target = if start_label == "One" {
            labelled_role(&ui, start_label, SemanticsRole::Button)
        } else {
            labelled(&ui, start_label)
        };
        let point = center(&ui, target);
        let release = if start_label == "One" {
            center(&ui, labelled_role(&ui, "Two", SemanticsRole::Button))
        } else {
            point
        };
        if start_label == "Interact: Key(E)" {
            AccessKitFrame::new(&ui).click(&mut ui, target);
            assert_eq!(ui.tree.state_attr(target, "data-capturing"), Some("true"));
        } else {
            ui.dispatch(DOWN.at(PointerId::Mouse, point));
            if start_label == "One" {
                take_trigger(&mut ui, "picked", P1, Some(1_u64.into()));
                assert_eq!(ui.tree.state_attr(target, "data-picked"), Some("true"));
            }
            assert!(ui.tree.pointer_capture(PointerId::Mouse).is_some());
        }
        set(&mut ui, "paused", true);
        present(&mut ui);
        assert!(ui.tree.layer_open_generation(part(&ui, "scrim")).is_some());
        assert!(ui.tree.pointer_capture(PointerId::Mouse).is_none());
        ui.dispatch(UP.at(PointerId::Mouse, release));
        key(&mut ui, KeyCode::Character("j".into()));
        silent(&mut ui);
        set(&mut ui, "paused", false);
        present(&mut ui);
        assert_eq!(ui.tree.state_attr(target, "data-capturing"), None);
        if start_label == "One" {
            key(&mut ui, KeyCode::Escape);
            assert_eq!(ui.tree.state_attr(target, "data-picked"), None);
        }
        ui.dispatch(UP.at(PointerId::Mouse, release));
        silent(&mut ui);
    }
}
