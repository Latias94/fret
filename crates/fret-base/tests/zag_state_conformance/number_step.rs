use std::time::Duration;

use fret_base::{DraftPhase, WriteOutcome, WriteRejection};
use fret_core::{
    EditMode, EditPhase, InputEvent, PointerButton, PointerId, UiAction, WakeDemand,
    input::PointerPhase,
};
use fret_data::UiValue;

use super::Scene;

const NUMBER: &str = r#"@fret(1)
extern blocked: Bool
extern locked: Bool
extern replace_button: Bool
extern remote_count: Number?
state local_count: Number = 2.0
template Main {
    col {
        drag_number { key: "number"; min: 0; max: 5; step: 1
            read-only: locked; disabled: blocked
            @VALUE@
            row {
                button @part(decrease) { key: "decrease"; width: 30px; height: 30px }
                text_input @part(input) { width: 130px; height: 30px }
                if (!replace_button) {
                    button @part(increase) { key: "increase"; width: 30px; height: 30px }
                }
                if (replace_button) {
                    button @part(increase) { key: "replacement"; width: 30px; height: 30px }
                }
            }
        }
        button { key: "outside"; width: 100px; height: 30px }
    }
}
"#;

fn number_scene(value: &str) -> Scene {
    Scene::new(
        &NUMBER.replace("@VALUE@", value),
        &[
            ("blocked", false.into()),
            ("locked", false.into()),
            ("replace_button", false.into()),
        ],
    )
}

fn value(scene: &Scene) -> f64 {
    scene.state("number").accepted_value().as_f64().unwrap()
}

fn down(scene: &mut Scene, key: &str) {
    assert!(
        scene
            .pointer(key, PointerPhase::Down(PointerButton::Primary))
            .consumed
    );
}

fn up(scene: &mut Scene, key: &str) {
    scene.pointer(key, PointerPhase::Up(PointerButton::Primary));
}

fn assert_parked(scene: &Scene, ms: u64) {
    assert_eq!(scene.wake(ms), WakeDemand::Parked);
    assert_eq!(scene.tree.pointer_capture(PointerId::Mouse), None);
}

#[test]
fn number_buttons_step_on_down_and_quick_release_adds_no_step() {
    for pointer in [PointerId::Mouse, PointerId::Touch(1)] {
        for (button, next) in [("increase", 3.0), ("decrease", 1.0)] {
            let mut scene = number_scene("default-value: 2.0");
            scene.sample_time(100);
            let point = scene.center(button);
            assert!(
                scene
                    .send(PointerPhase::Down(PointerButton::Primary).at(pointer, point))
                    .consumed
            );
            assert_eq!(value(&scene), next);
            assert_eq!(scene.wake(100).deadline_ns(), Some(500_000_000));
            assert_eq!(
                scene.tree.pointer_capture(pointer).unwrap().target,
                scene.node(button)
            );
            scene.advance_to(499);
            assert_eq!(value(&scene), next);
            scene.send(PointerPhase::Up(PointerButton::Primary).at(pointer, point));
            assert_eq!(scene.tree.pointer_capture(pointer), None);
            assert_parked(&scene, 499);
            scene.advance_to(900);
            assert_eq!(value(&scene), next);
            assert!(scene.actions().is_empty());
        }
    }
}

#[test]
fn held_number_buttons_repeat_until_either_boundary() {
    for (button, start, expected) in [
        ("increase", "2.0", [3.0, 4.0, 5.0]),
        ("decrease", "3.0", [2.0, 1.0, 0.0]),
    ] {
        let mut scene = number_scene(&format!("default-value: {start}"));
        scene.sample_time(0);
        down(&mut scene, button);
        assert_eq!(value(&scene), expected[0]);
        scene.advance_to(399);
        assert_eq!(value(&scene), expected[0]);
        scene.advance_to(400);
        assert_eq!(value(&scene), expected[1]);
        assert_eq!(scene.wake(400).deadline_ns(), Some(460_000_000));
        scene.advance_to(459);
        assert_eq!(value(&scene), expected[1]);
        scene.advance_to(460);
        assert_eq!(value(&scene), expected[2]);
        assert_parked(&scene, 460);
        scene.advance_to(2000);
        up(&mut scene, button);
        assert!(
            !scene
                .pointer(button, PointerPhase::Down(PointerButton::Primary))
                .consumed
        );
        assert_parked(&scene, 2000);
        up(&mut scene, button);
        assert_eq!(value(&scene), expected[2]);
        assert!(scene.actions().is_empty());
    }
}

#[test]
fn number_repeat_cancels_on_exit_cancel_and_availability_changes() {
    for stop in [
        "cancel",
        "leave",
        "move",
        "blocked",
        "locked",
        "replace_button",
        "blur",
    ] {
        let mut scene = number_scene("default-value: 2.0");
        scene.sample_time(0);
        down(&mut scene, "increase");
        scene.sample_time(30);
        let button = match stop {
            "cancel" => {
                scene.send(InputEvent::PointerCancel {
                    id: PointerId::Mouse,
                });
                "increase"
            }
            "leave" => {
                scene.send(InputEvent::PointerLeave {
                    id: PointerId::Mouse,
                });
                "increase"
            }
            "move" => {
                scene.pointer("outside", PointerPhase::Move([0.0; 2]));
                "increase"
            }
            "blur" => {
                scene.send(InputEvent::WindowFocus(false));
                "increase"
            }
            path => {
                let prop = scene.store.path(path);
                assert!(scene.store.set(prop, true.into()));
                scene.flush();
                if stop == "replace_button" {
                    "replacement"
                } else {
                    "increase"
                }
            }
        };
        assert_parked(&scene, 30);
        scene.advance_to(500);
        scene.pointer(button, PointerPhase::Move([0.0; 2]));
        up(&mut scene, button);
        assert_eq!(value(&scene), 3.0, "{stop}");
        assert_parked(&scene, 500);
    }
}

#[test]
fn number_repeat_survives_local_path_settlement_and_clock_rebase() {
    let mut scene = number_scene("value <=> local_count");
    down(&mut scene, "increase");
    assert_eq!(
        scene.tree.pointer_capture(PointerId::Mouse).unwrap().target,
        scene.node("increase")
    );
    assert!(scene.actions().is_empty());
    scene.flush();
    assert_eq!(value(&scene), 3.0);
    scene.base.advance(
        &mut scene.tree,
        &mut scene.store,
        1,
        Duration::from_millis(100),
    );
    scene.sample_time(1000);
    assert_eq!(scene.wake(1000).deadline_ns(), Some(1_300_000_000));
    scene.advance_to(1299);
    assert_eq!(value(&scene), 3.0);
    scene.advance_to(1300);
    assert!(scene.actions().is_empty());
    scene.flush();
    assert_eq!(value(&scene), 4.0);
    assert_eq!(scene.wake(1300).deadline_ns(), Some(1_360_000_000));
    up(&mut scene, "increase");
    assert_parked(&scene, 1300);
}

#[test]
fn mixed_number_press_submits_one_relative_step_and_host_receipts_leave_no_lease() {
    for (button, delta, accept) in [("increase", 1.0, false), ("decrease", -1.0, true)] {
        let mut scene = number_scene("value <=> remote_count; allow-empty: true");
        scene.sample_time(0);
        down(&mut scene, button);
        let edit = scene.state("number").edit_key().unwrap();
        assert_eq!(
            scene.state("number").draft_phase(),
            Some(DraftPhase::Settling)
        );
        assert_parked(&scene, 0);
        let actions = scene.actions();
        let [
            UiAction::SetPath {
                tx: begin,
                phase: EditPhase::Begin,
                ..
            },
            UiAction::SetPath {
                tx,
                phase: EditPhase::Commit,
                mode: EditMode::RelativeDelta(actual),
                ..
            },
        ] = actions.as_slice()
        else {
            panic!("expected one relative transaction, got {actions:?}")
        };
        assert_eq!(begin, tx);
        assert_eq!(tx.0, edit.tx);
        assert_eq!(*actual, delta);
        scene.advance_to(1000);
        assert!(scene.actions().is_empty());
        let outcome = if accept {
            WriteOutcome::Accepted {
                canonical: 2.0.into(),
                revision: 10,
            }
        } else {
            WriteOutcome::Rejected(WriteRejection {
                code: "locked".into(),
                message: "Value is locked".into(),
            })
        };
        assert!(
            scene
                .base
                .acknowledge_write(&mut scene.tree, &mut scene.store, edit, outcome)
        );
        assert_parked(&scene, 1000);
        up(&mut scene, button);
        scene.advance_to(1500);
        assert!(scene.actions().is_empty());
        assert_eq!(
            scene.state("number").accepted_value(),
            &if accept { 2.0.into() } else { UiValue::Null }
        );
    }
}
