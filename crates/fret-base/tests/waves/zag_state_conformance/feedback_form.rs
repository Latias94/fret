use std::time::Duration;

use fret_base::{EditKey, FrameClockSample, Toast, ToastId, ToastTimer, WriteOutcome};
use fret_core::{
    EditMode, EditPhase, InputEvent, InputResponse, KeyCode, KeyStroke, Modifiers, NodeKind,
    PointerButton, PointerId, PseudoState, UiAction, Utf16Range, observe::SnapshotMode,
    semantics::SemanticsFlags,
};
use fret_data::UiValue;

use super::Scene;

const TOASTS: &str = r#"@fret(1)
template Main {
    col { width: 320px; height: 240px; direction: "@DIRECTION@"
        button { key: "opener"; width: 120px; height: 30px }
        toast_viewport { key: "deck"; width: 200px; visible-count: @VISIBLE@; default-expanded: true
            flex-direction: "column"; swipe-motion: true
            @SWIPE_DIRECTION@
            row @part(item) { key: "first"; width: 200px; height: 40px
                box { key: "body"; width: 160px; height: 40px }
                box @part(toast-dismiss) { key: "dismiss-first"; width: 40px; height: 40px }
            }
            row @part(item) { key: "second"; width: 200px; height: 40px }
        }
    }
}
"#;

fn toast_scene(direction: &str, visible: usize, swipe_override: &str) -> Scene {
    Scene::new(
        &TOASTS
            .replace("@DIRECTION@", direction)
            .replace("@VISIBLE@", &visible.to_string())
            .replace("@SWIPE_DIRECTION@", swipe_override),
        &[],
    )
}

fn push_toast(scene: &mut Scene, message: &str, timeout: Option<Duration>) -> ToastId {
    let deck = scene.base.control(scene.node("deck")).unwrap();
    scene
        .base
        .push_toast(&mut scene.tree, deck, Toast::new(message, timeout))
        .unwrap()
}

fn toast_ids(scene: &Scene) -> Vec<ToastId> {
    let deck = scene.base.control(scene.node("deck")).unwrap();
    scene
        .base
        .toast_presentations(deck)
        .map(|card| card.id)
        .collect()
}

fn key_down(scene: &mut Scene, key: KeyCode, repeat: bool) -> InputResponse {
    scene.send(InputEvent::KeyDown {
        stroke: KeyStroke::logical(key, Default::default()),
        repeat,
    })
}

fn key_up(scene: &mut Scene, key: KeyCode) {
    scene.send(InputEvent::KeyUp {
        stroke: KeyStroke::logical(key, Default::default()),
    });
}

fn focus(scene: &mut Scene, target: &str) {
    let node = scene.node(target);
    assert!(scene.tree.set_focus_in(scene.mount.root(), node));
}

#[test]
fn toast_escape_dismisses_the_focused_card_and_restores_the_opener() {
    let mut scene = toast_scene("ltr", 2, "");
    let timeout = Duration::from_secs(1);
    let first = push_toast(&mut scene, "First", Some(timeout));
    let second = push_toast(&mut scene, "Second", None);
    scene.layout();
    assert_eq!(toast_ids(&scene), [first, second]);
    focus(&mut scene, "opener");
    key_down(&mut scene, KeyCode::Tab, false);
    key_up(&mut scene, KeyCode::Tab);
    assert_eq!(scene.tree.focused(), Some(scene.node("dismiss-first")));
    assert!(key_down(&mut scene, KeyCode::Escape, false).consumed);
    assert_eq!(scene.tree.focused(), Some(scene.node("second")));
    assert_eq!(toast_ids(&scene), [second]);

    key_up(&mut scene, KeyCode::Escape);
    scene.send(InputEvent::KeyDown {
        stroke: KeyStroke::logical(
            KeyCode::Tab,
            Modifiers {
                shift: true,
                ..Default::default()
            },
        ),
        repeat: false,
    });
    key_up(&mut scene, KeyCode::Tab);
    assert_eq!(scene.tree.focused(), Some(scene.node("opener")));
    key_down(&mut scene, KeyCode::Escape, false);
    assert_eq!(toast_ids(&scene), [second]);
    key_up(&mut scene, KeyCode::Escape);
    focus(&mut scene, "second");
    assert_eq!(scene.tree.focused(), Some(scene.node("second")));
    assert!(key_down(&mut scene, KeyCode::Escape, false).consumed);
    assert!(toast_ids(&scene).is_empty());
    assert_eq!(scene.tree.focused(), Some(scene.node("opener")));
    assert!(published_actions(&mut scene).is_empty());
}

#[test]
fn toast_escape_repeat_leaves_a_recycled_card_focused_and_pauses_its_timer() {
    let mut scene = toast_scene("ltr", 1, "");
    let first = push_toast(&mut scene, "First", None);
    let timeout = Duration::from_secs(1);
    let second = push_toast(&mut scene, "Second", Some(timeout));
    scene.layout();
    let deck = scene.base.control(scene.node("deck")).unwrap();
    assert_eq!(toast_ids(&scene), [first, second]);
    focus(&mut scene, "opener");
    key_down(&mut scene, KeyCode::Tab, false);
    key_up(&mut scene, KeyCode::Tab);
    let dismiss = scene.node("dismiss-first");
    assert_eq!(scene.tree.focused(), Some(dismiss));
    let initial_identity = scene.tree.semantics_id(dismiss);

    assert!(key_down(&mut scene, KeyCode::Escape, false).consumed);
    assert_eq!(toast_ids(&scene), [second]);
    assert_eq!(scene.tree.focused(), Some(dismiss));
    assert_ne!(scene.tree.semantics_id(dismiss), initial_identity);
    for (frame_epoch, monotonic_ns) in [(1, 0), (2, 2_000_000_000)] {
        scene.base.advance_with_timer_clock(
            &mut scene.tree,
            &mut scene.store,
            FrameClockSample {
                monotonic_ns,
                frame_epoch,
                dt_seconds: 0.0,
            },
        );
        key_down(&mut scene, KeyCode::Escape, true);
        assert_eq!(toast_ids(&scene), [second]);
        assert_eq!(scene.tree.focused(), Some(dismiss));
        assert_eq!(
            scene.base.toast_presentations(deck).next().unwrap().timer,
            ToastTimer::Paused(timeout)
        );
    }

    key_up(&mut scene, KeyCode::Escape);
    assert!(key_down(&mut scene, KeyCode::Escape, false).consumed);
    assert!(toast_ids(&scene).is_empty());
    assert_eq!(scene.tree.focused(), Some(scene.node("opener")));
}

#[test]
fn toast_expiring_during_escape_spares_the_new_occupant() {
    let mut scene = toast_scene("ltr", 1, "");
    let timeout = Duration::from_secs(1);
    scene.base.sample_timer_time(&scene.tree, 0);
    let first = push_toast(&mut scene, "Expiring", Some(timeout));
    let second = push_toast(&mut scene, "Queued", None);
    scene.layout();
    focus(&mut scene, "opener");
    scene.base.sample_timer_time(&scene.tree, 1_000_000_000);
    assert_eq!(toast_ids(&scene), [first, second]);
    focus(&mut scene, "dismiss-first");
    let target = scene.node("dismiss-first");
    let initial_identity = scene.tree.semantics_id(target);

    assert!(key_down(&mut scene, KeyCode::Escape, false).consumed);
    assert_eq!(toast_ids(&scene), [second]);
    assert_eq!(scene.tree.focused(), Some(target));
    assert_ne!(scene.tree.semantics_id(target), initial_identity);
    assert!(published_actions(&mut scene).is_empty());
}

#[test]
fn toast_swipe_defaults_to_logical_end_and_keeps_explicit_directions_physical() {
    for (direction, swipe_override, end) in [
        ("ltr", "", 1.0),
        ("rtl", "", -1.0),
        ("rtl", r#"swipe-direction: "right""#, 1.0),
        ("ltr", r#"swipe-direction: "left""#, -1.0),
    ] {
        let mut scene = toast_scene(direction, 1, swipe_override);
        let toast = push_toast(&mut scene, "Still here", None);
        scene.layout();
        let card = scene.node("first");
        let id = PointerId::Touch(1);
        let button = PointerButton::Primary;
        for (sample, sign, dismiss) in [(0, -end, false), (1, end, true)] {
            let [x, y] = scene.center("body");
            scene
                .base
                .sample_timer_time(&scene.tree, sample * 1_000_000_000);
            scene.send(InputEvent::PointerDown {
                id,
                point: [x, y],
                button,
            });
            scene
                .base
                .sample_timer_time(&scene.tree, sample * 1_000_000_000 + 250_000_000);
            let offset = sign * 60.0;
            let point = [x + offset, y];
            scene.send(InputEvent::PointerMove {
                id,
                point,
                delta: [offset, 0.0],
            });
            let offset_text = offset.to_string();
            assert_eq!(
                scene.tree.state_attr(card, "data-swipe-offset"),
                dismiss.then_some(offset_text.as_str()),
                "{direction} {swipe_override}"
            );
            scene.send(InputEvent::PointerUp { id, point, button });
            if dismiss {
                assert!(toast_ids(&scene).is_empty(), "{direction} {swipe_override}");
            } else {
                assert_eq!(toast_ids(&scene), [toast], "{direction} {swipe_override}");
            }
        }
    }
}

const PIN_FORM: &str = r#"@fret(1)
@EXTERN@
action complete(String) = "pin.complete"
action submit() = "form.submit"
template Main {
    form { key: "form"; width: 300px; height: 200px; flex-direction: "column"
        direction: "@DIRECTION@"
        on submit => emit submit()
        field { key: "field"; required: @REQUIRED@; flex-direction: "column"
            col @part(input) {
                pin_input { key: "pin"; length: 6; pattern: "alphanumeric"
                    @PIN_PROPERTIES@
                    on complete(code) => emit complete(code)
                    text_input @part(input) { key: "editor"; width: 180px; height: 32px; caret-blink-ms: 0 }
                    text("") @part(slot) { key: "slot"; height: 24px }
                }
            }
            text("") @part(error) { key: "error"; height: 24px }
        }
        box @part(trigger) { key: "submit"; width: 120px; height: 32px }
    }
}
"#;

fn pin_form(required: bool, controlled_masked: bool) -> Scene {
    let properties = if controlled_masked {
        "mask: true; value <=> code using change"
    } else {
        ""
    };
    let source = PIN_FORM
        .replace("@REQUIRED@", &required.to_string())
        .replace("@DIRECTION@", if controlled_masked { "rtl" } else { "ltr" })
        .replace(
            "@EXTERN@",
            if controlled_masked {
                "extern code: String"
            } else {
                ""
            },
        )
        .replace("@PIN_PROPERTIES@", properties);
    let values = [("code", UiValue::from(""))];
    Scene::new(&source, if controlled_masked { &values } else { &[] })
}

fn click_submit(scene: &mut Scene) {
    scene.layout();
    let point = scene.center("submit");
    let id = PointerId::Mouse;
    let button = PointerButton::Primary;
    scene.send(InputEvent::PointerDown { id, point, button });
    assert_eq!(scene.tree.focused(), Some(scene.node("submit")));
    scene.send(InputEvent::PointerUp { id, point, button });
}

fn enter_submit(scene: &mut Scene) {
    focus(scene, "editor");
    assert!(key_down(scene, KeyCode::Enter, false).consumed);
    key_up(scene, KeyCode::Enter);
}

fn published_actions(scene: &mut Scene) -> Vec<UiAction> {
    scene
        .store
        .publish_frame(&mut scene.tree, [])
        .unwrap()
        .into_actions()
        .collect()
}

fn assert_pin_invalid(scene: &Scene, code: &str) {
    let editor = scene.node("editor");
    let error = scene.node("error");
    let semantics = scene.tree.semantic_node(editor).unwrap();
    assert_eq!(scene.tree.focused(), Some(editor));
    assert!(semantics.flags.contains(SemanticsFlags::INVALID));
    assert_eq!(semantics.properties.unwrap().error_message, Some(error));
    assert!(
        scene
            .tree
            .pseudo_state(scene.node("form"))
            .contains(PseudoState::INVALID)
    );
    assert_eq!(
        scene
            .tree
            .state_attr(scene.node("field"), "data-error-code"),
        Some(code)
    );
    assert!(matches!(scene.tree.kind(error), Some(NodeKind::Text(text)) if !text.is_empty()));
}

fn assert_pin_valid(scene: &Scene) {
    let semantics = scene.tree.semantic_node(scene.node("editor")).unwrap();
    assert!(!semantics.flags.contains(SemanticsFlags::INVALID));
    assert_eq!(
        semantics
            .properties
            .and_then(|properties| properties.error_message),
        None
    );
    assert!(
        !scene
            .tree
            .pseudo_state(scene.node("form"))
            .contains(PseudoState::INVALID)
    );
    assert_eq!(
        scene
            .tree
            .state_attr(scene.node("field"), "data-error-code"),
        None
    );
    assert!(
        matches!(scene.tree.kind(scene.node("error")), Some(NodeKind::Text(text)) if text.is_empty())
    );
}

fn assert_submit(scene: &mut Scene) {
    assert!(
        matches!(published_actions(scene).as_slice(), [UiAction::Trigger { action, payload: None, .. }]
        if scene.store.action_interner().resolve(*action) == Some("form.submit"))
    );
}

#[test]
fn partial_pin_blocks_button_and_enter_submit_for_optional_and_required_fields() {
    for required in [false, true] {
        for submit in [click_submit as fn(&mut Scene), enter_submit] {
            let mut scene = pin_form(required, false);
            focus(&mut scene, "editor");
            assert!(scene.send(InputEvent::TextCommit("12".into())).consumed);
            assert!(published_actions(&mut scene).is_empty());
            submit(&mut scene);
            assert!(published_actions(&mut scene).is_empty());
            assert_pin_invalid(&scene, "tooShort");
        }
    }
}

#[test]
fn empty_optional_pin_can_submit_and_empty_required_pin_reports_missing() {
    for required in [false, true] {
        let mut scene = pin_form(required, false);
        click_submit(&mut scene);
        if required {
            assert!(published_actions(&mut scene).is_empty());
            assert_pin_invalid(&scene, "valueMissing");
        } else {
            assert_submit(&mut scene);
            assert_pin_valid(&scene);
        }
    }
}

#[track_caller]
fn pending_pin_write(scene: &mut Scene, proposed: &str) -> EditKey {
    let path = scene.store.path("code");
    let actions = published_actions(scene);
    let [
        UiAction::SetPath {
            path: begin_target,
            phase: EditPhase::Begin,
            mode: EditMode::Absolute(baseline),
            tx: begin,
            ..
        },
        action @ UiAction::SetPath {
            path: commit_target,
            phase: EditPhase::Commit,
            mode: EditMode::Absolute(value),
            tx: commit,
            ..
        },
    ] = actions.as_slice()
    else {
        panic!("expected a PIN transaction with one Begin and one Commit");
    };
    assert_eq!((*begin_target, *commit_target), (path, path));
    assert_eq!(begin, commit);
    assert!(baseline == scene.state("pin").accepted_value());
    assert!(value.as_str() == Some(proposed));
    scene.base.edit_key_for_action(action).unwrap()
}

fn accept_pin(scene: &mut Scene, key: EditKey, value: &str) -> WriteOutcome {
    let path = scene.store.path("code");
    let canonical = UiValue::from(value);
    assert!(scene.store.set(path, canonical.clone()));
    let outcome = WriteOutcome::Accepted {
        canonical,
        revision: scene.store.revision(path).unwrap(),
    };
    assert!(
        scene
            .base
            .acknowledge_write(&mut scene.tree, &mut scene.store, key, outcome.clone())
    );
    outcome
}

fn assert_masked_pin(scene: &Scene, plaintext: &str) {
    let editor = scene.node("editor");
    let semantics = scene.tree.semantic_node(editor).unwrap();
    assert!(semantics.flags.contains(SemanticsFlags::SECRET));
    assert_eq!(semantics.value, None);
    assert_eq!(
        scene
            .tree
            .text_for_range_utf16(editor, Utf16Range::new(0, 2)),
        None
    );
    assert!(
        matches!(scene.tree.kind(scene.node("slot")), Some(NodeKind::Text(text)) if text == "•")
    );
    for mode in [SnapshotMode::Public, SnapshotMode::Inspector] {
        assert!(!format!("{:?}", scene.tree.snapshot(mode)).contains(plaintext));
    }
    let trace = scene.tree.routing_trace().unwrap();
    assert!(!trace.entries().is_empty());
    assert!(!format!("{trace:?}").contains(plaintext));
}

#[test]
fn masked_rtl_pin_preserves_privacy_and_completes_only_on_its_receipt() {
    const PARTIAL: &str = "QZ";
    const COMPLETE: &str = "QZ8K39";
    let mut scene = pin_form(false, true);
    scene.tree.enable_routing_trace(true);
    click_submit(&mut scene);
    assert_submit(&mut scene);
    assert_pin_valid(&scene);
    focus(&mut scene, "editor");
    assert!(
        scene
            .tree
            .resolved_layout_direction(scene.node("editor"))
            .is_rtl()
    );
    assert!(scene.send(InputEvent::TextCommit(PARTIAL.into())).consumed);
    let partial = pending_pin_write(&mut scene, PARTIAL);
    accept_pin(&mut scene, partial, PARTIAL);
    assert!(published_actions(&mut scene).is_empty());
    click_submit(&mut scene);
    assert!(published_actions(&mut scene).is_empty());
    assert_pin_invalid(&scene, "tooShort");
    assert_masked_pin(&scene, PARTIAL);

    assert!(scene.send(InputEvent::TextCommit("8K39".into())).consumed);
    let complete = pending_pin_write(&mut scene, COMPLETE);
    assert_eq!(scene.state("pin").accepted_value().as_str(), Some(PARTIAL));
    enter_submit(&mut scene);
    assert!(published_actions(&mut scene).is_empty());
    assert_masked_pin(&scene, PARTIAL);
    let receipt = accept_pin(&mut scene, complete, COMPLETE);
    assert!(
        matches!(published_actions(&mut scene).as_slice(), [UiAction::Trigger { action, payload: Some(value), .. }]
        if scene.store.action_interner().resolve(*action) == Some("pin.complete") && value.as_str() == Some(COMPLETE))
    );
    assert!(
        !scene
            .base
            .acknowledge_write(&mut scene.tree, &mut scene.store, complete, receipt)
    );
    assert!(published_actions(&mut scene).is_empty());
    assert_pin_valid(&scene);
    assert_masked_pin(&scene, PARTIAL);

    enter_submit(&mut scene);
    assert_submit(&mut scene);
    assert!(published_actions(&mut scene).is_empty());
}

#[test]
fn pin_typing_and_paste_replay_only_the_latest_draft_after_receipt() {
    let mut scene = pin_form(false, true);
    focus(&mut scene, "editor");
    assert!(scene.send(InputEvent::TextCommit("1".into())).consumed);
    let first = pending_pin_write(&mut scene, "1");
    assert!(scene.send(InputEvent::TextCommit("2".into())).consumed);
    let editor = scene.node("editor");
    assert_eq!(scene.tree.text_edit(editor).unwrap().draft(), "12");
    let mut paste = scene.send(InputEvent::KeyDown {
        stroke: KeyStroke::logical(
            KeyCode::Character("v".into()),
            scene.tree.shortcut_platform().primary_modifiers(),
        ),
        repeat: false,
    });
    let request = paste.clipboard.take().unwrap();
    assert!(
        scene
            .base
            .apply_clipboard_paste(&mut scene.tree, request, "34-56")
    );
    scene.base.notify_text_edited(
        &mut scene.tree,
        &mut scene.store,
        scene.mount.root(),
        editor,
        fret_core::ChangeSource::Keyboard,
    );
    assert_eq!(scene.tree.text_edit(editor).unwrap().draft(), "123456");
    assert!(published_actions(&mut scene).is_empty());
    accept_pin(&mut scene, first, "1");
    assert_eq!(scene.tree.text_edit(editor).unwrap().draft(), "123456");
    let latest = pending_pin_write(&mut scene, "123456");
    let receipt = accept_pin(&mut scene, latest, "123456");
    assert!(
        matches!(published_actions(&mut scene).as_slice(), [UiAction::Trigger { action, .. }] if scene.store.action_interner().resolve(*action) == Some("pin.complete"))
    );
    assert!(
        !scene
            .base
            .acknowledge_write(&mut scene.tree, &mut scene.store, latest, receipt)
    );
    assert!(published_actions(&mut scene).is_empty());
}

#[test]
fn toast_queue_starts_unslotted_timeout_at_promotion_after_a_frame_jump() {
    let mut scene = toast_scene("ltr", 1, "");
    scene.sample_time(0);
    let first = push_toast(&mut scene, "First", Some(Duration::from_secs(1)));
    let next = push_toast(&mut scene, "Next", Some(Duration::from_secs(1)));
    assert_eq!(toast_ids(&scene), [first, next]);
    scene.advance_to(3000);
    assert_eq!(toast_ids(&scene), [next]);
    let card = scene
        .base
        .toast_presentations(scene.control("deck"))
        .next()
        .unwrap();
    assert!(card.node.is_some());
    assert_eq!(card.timer, ToastTimer::Running(Duration::from_secs(1)));
    scene.advance_to(3999);
    assert_eq!(toast_ids(&scene), [next]);
    scene.advance_to(4000);
    assert!(toast_ids(&scene).is_empty());
}

#[test]
fn toast_enter_and_confirm_do_not_close_a_just_promoted_toast() {
    for gamepad in [false, true] {
        let mut scene = toast_scene("ltr", 1, "");
        scene.sample_time(0);
        push_toast(&mut scene, "First", Some(Duration::from_secs(1)));
        let next = push_toast(&mut scene, "Next", None);
        scene.layout();
        scene.sample_time(1000);
        focus(&mut scene, "dismiss-first");
        if gamepad {
            scene.send(InputEvent::Confirm {
                seat: fret_core::SeatId::PRIMARY,
                device: fret_core::ActiveInputDevice::Gamepad,
            });
        } else {
            key_down(&mut scene, KeyCode::Enter, false);
        }
        assert_eq!(toast_ids(&scene), [next]);
    }
}
