#![cfg(feature = "stateful")]
#![forbid(unsafe_code)]

use fret_test::stateful::{Observations, UiOp, decode_ops, run_ops};

#[test]
fn reserved_opcodes_consume_one_payload_byte_each() {
    let mut bytes = Vec::new();
    for opcode in 0xf3..=0xf7 {
        assert!(decode_ops(&[opcode]).is_empty(), "truncated {opcode:#x}");
        bytes.extend([opcode, 0xf3]);
    }
    bytes.push(0);
    use UiOp::*;
    assert_eq!(
        decode_ops(&bytes),
        [
            MenuChaos(0xf3),
            HoverToastChaos(0xf3),
            GestureNestChaos(0xf3),
            FormRangeChaos(0xf3),
            GameSeatChaos(0xf3),
            Frame
        ],
    );
}

#[test]
fn legacy_bytes_keep_their_modulo_and_reserved_encodings() {
    for opcode in (0_u8..=u8::MAX).filter(|byte| !(0xf3..=0xfd).contains(byte)) {
        assert_eq!(
            decode_ops(&[opcode, 0xfd, 0x01, 0]),
            decode_ops(&[opcode % 44, 0xfd, 0x01, 0]),
            "legacy opcode {opcode:#x}"
        );
    }
    use UiOp::*;
    assert_eq!(
        decode_ops(&[
            0xf8, 0xf3, 0xf9, 0xf4, 0xfa, 0xf5, 0xfb, 0xf6, 0xfc, 0xf7, 0xfd, 0xfd
        ]),
        [
            PinInput(0xf3),
            Tabs(0xf4),
            HoldButton(0xf5),
            VirtualAccessKit(0xf6),
            Palette(0xf7),
            TreeRowDrag(0xfd)
        ],
    );
}

fn replay_seed(bytes: &[u8], actor: fn(u8) -> UiOp, modes: &[u8]) -> Observations {
    let ops = decode_ops(bytes);
    let actor_kind = std::mem::discriminant(&actor(0));
    let actor_ops: Vec<_> = ops
        .iter()
        .copied()
        .filter(|op| std::mem::discriminant(op) == actor_kind)
        .collect();
    assert_eq!(
        actor_ops,
        modes.iter().copied().map(actor).collect::<Vec<_>>()
    );
    use UiOp::*;
    for adjacent in [Frame, Reload(0), SeatStorm(0), TogglePreferences(0)] {
        let adjacent_kind = std::mem::discriminant(&adjacent);
        assert!(
            ops.windows(2).any(|pair| {
                let first = std::mem::discriminant(&pair[0]);
                let second = std::mem::discriminant(&pair[1]);
                (first, second) == (actor_kind, adjacent_kind)
                    || (first, second) == (adjacent_kind, actor_kind)
            }),
            "seed must interleave {adjacent:?} with the actor"
        );
    }
    let observed = run_ops(&ops);
    assert!(observed.checked_frames > ops.len());
    assert!(observed.seat_storms > 0);
    assert!(observed.preference_toggles > 0);
    observed
}

#[test]
fn menu_seed_checks_corridors_context_receipts_and_reload() {
    let observed = replay_seed(
        include_bytes!("../../../fuzz/corpus/stateful_ui/menu-corridor-chaos"),
        UiOp::MenuChaos,
        &[0, 1, 2, 3],
    );
    assert_eq!(observed.menu_hover_switches, 1);
    assert_eq!(observed.menu_corridor_wheels, 1);
    assert_eq!(observed.menu_context_reopens, 1);
    assert_eq!(observed.menu_reloads, 1);
}

#[test]
fn hover_toast_seed_checks_deadlines_and_reused_toast_slots() {
    let observed = replay_seed(
        include_bytes!("../../../fuzz/corpus/stateful_ui/hover-toast-lifecycle"),
        UiOp::HoverToastChaos,
        &[0, 1, 2, 3],
    );
    assert_eq!(observed.hover_seat_retirements, 1);
    assert_eq!(observed.hover_warm_reopens, 1);
    assert_eq!(observed.toast_timer_resumes, 1);
    assert_eq!(observed.toast_swipe_dismissals, 1);
    assert_eq!(observed.toast_slot_reuses, 1);
}

#[test]
fn gesture_seed_checks_arbitration_and_retirement_of_winners() {
    let observed = replay_seed(
        include_bytes!("../../../fuzz/corpus/stateful_ui/nested-drawer-carousel-gestures"),
        UiOp::GestureNestChaos,
        &[0, 225, 34, 67, 236, 141, 254, 95],
    );
    assert_eq!(observed.gesture_nest_carousel_wins, 6);
    assert_eq!(observed.gesture_nest_drawer_wins, 4);
    assert_eq!(observed.gesture_nest_scroll_wins, 2);
    assert_eq!(observed.gesture_nest_cancels, 4);
}

#[test]
fn form_range_seed_checks_write_receipts_and_slider_bounds() {
    let observed = replay_seed(
        include_bytes!("../../../fuzz/corpus/stateful_ui/form-submit-and-range-bounds"),
        UiOp::FormRangeChaos,
        &[0, 9, 6, 15],
    );
    assert_eq!(observed.form_validation_receipts, 8);
    assert_eq!(observed.form_submit_acks, 1);
    assert_eq!(observed.form_submit_rejections, 1);
    assert_eq!(observed.form_submit_retirements, 2);
    assert_eq!(observed.range_commits, 12);
    assert_eq!(observed.range_cancels, 4);
}

#[test]
fn game_seed_retires_and_reuses_the_seat_without_crossing_mouse_sequences() {
    let observed = replay_seed(
        include_bytes!("../../../fuzz/corpus/stateful_ui/game-seat-slot-radial-capture"),
        UiOp::GameSeatChaos,
        &[0, 1, 6, 7],
    );
    assert_eq!(observed.game_seat_retirements, 8);
    assert_eq!(observed.game_slot_transfers, 4);
    assert_eq!(observed.game_radial_selections, 4);
    assert_eq!(observed.game_capture_bindings, 4);
}

#[test]
#[ignore = "upstream text-run geometry changes under pure translation"]
fn accesskit_text_run_on_translation() {
    use std::time::Duration;

    use fret_base::CONTROL_TAGS;
    use fret_core::layout::Display;
    use fret_data::parse_blueprint;
    use fret_test::FretTester;

    let source = r#"@fret(1)
template Scene {
    col { padding-top: 62px
        box { key: "spacer"; height: 96px; width: 110px }
        button { key: "button"; width: 110px; height: 30px }
    }
}
"#;
    let mut ui = FretTester::mount(
        parse_blueprint(source).unwrap(),
        "Scene",
        (480.0, 320.0),
        CONTROL_TAGS,
    )
    .unwrap();
    ui.pump(Duration::ZERO).unwrap();
    ui.assert_surface_invariants();

    let spacer = ui.tree.find_by_key(ui.root(), "spacer").unwrap();
    ui.tree
        .node_mut(spacer)
        .unwrap()
        .edit_style(|style| style.display = Display::None)
        .unwrap();
    ui.pump(Duration::ZERO).unwrap();
    ui.assert_surface_invariants();
}
