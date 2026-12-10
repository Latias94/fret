use std::time::Duration;

use fret_base::RowKey;
use fret_core::{
    ActionId, GestureArena, GestureDelivery, GestureEvent, GestureEvents, GestureId,
    GestureRegistration, GestureSpec, InputDeviceId, InputEvent, KeyCode, KeyStroke, Modifiers,
    NodeId, OccupantEpoch, OwnerStamp, PhysicalKey, PhysicalSequenceId, PointerButton, PointerId,
    PointerSequenceKey, SeatId, input::PointerPhase, layout::ViewportMetrics,
};
use fret_data::{SurfaceEnvironment, parse_blueprint};
use fret_game::{
    narrative::{DialogAdvance, DialogBox, TimingOutcome, TimingTrack, TimingWindow},
    strategy::{
        ActionPreviewDelta, HdrCalibration, KeybindCapture, KeybindOutcome, PaperDollStage,
        StepperRow, TurnOrderTrack,
    },
    touch::{AbilityAimPad, AimOutcome, VirtualStick},
};
use fret_render::Rect;
use fret_test::FretTester;

fn press(
    arena: &mut GestureArena,
    pointer: PointerId,
    serial: u64,
    point: [f32; 2],
    immediate: bool,
) -> GestureId {
    let gesture = arena
        .begin(
            PointerSequenceKey {
                device: InputDeviceId::DEFAULT,
                pointer,
                button: PointerButton::Primary,
                sequence: PhysicalSequenceId(serial),
            },
            SeatId::PRIMARY,
            NodeId::default(),
            point,
            0,
            4.0,
        )
        .unwrap();
    arena
        .register(
            gesture,
            GestureRegistration {
                owner: OwnerStamp {
                    node: NodeId::default(),
                    occupant: OccupantEpoch::INITIAL,
                    registration_gen: serial as u32,
                },
                spec: GestureSpec::FreeDrag { slop: 4.0 },
                depth: 1,
                immediate,
                strict_tap: false,
            },
        )
        .unwrap();
    gesture
}

fn delivery(events: GestureEvents) -> GestureEvent {
    let mut events = events
        .into_iter()
        .filter(|event| event.delivery != GestureDelivery::SuppressClick);
    let event = events.next().unwrap();
    assert!(events.next().is_none());
    event
}

fn movement(arena: &mut GestureArena, gesture: GestureId, point: [f32; 2]) -> GestureEvent {
    delivery(arena.advance(gesture, point, 1, |_, from, to| {
        Some([to[0] - from[0], to[1] - from[1]])
    }))
}

fn near(actual: f32, expected: f32) {
    assert!((actual - expected).abs() < 1e-6, "{actual} != {expected}");
}

#[test]
fn simultaneous_touches_remap_radially_and_cancel_independently() {
    let mut arena = GestureArena::default();
    let mut stick = VirtualStick::new(20.0, 0.25, 0.75).unwrap();
    let mut aim = AbilityAimPad::new(10.0, 0.0, None).unwrap();
    let left = PointerId::Touch(7);
    let right = PointerId::Touch(8);
    let left_origin = [10.0, 10.0];
    let right_origin = [100.0, 10.0];
    let walk = press(&mut arena, left, 1, left_origin, true);
    let target = press(&mut arena, right, 2, right_origin, true);
    assert!(stick.handle_gesture(left, delivery(arena.seal(walk)), left_origin));
    assert_eq!(
        aim.handle_gesture(right, delivery(arena.seal(target)), right_origin),
        None
    );
    assert_eq!(stick.active_pointer(), Some(left));
    assert_eq!(aim.active_pointer(), Some(right));

    let deadzone_edge = [13.0, 14.0];
    assert!(stick.handle_gesture(
        left,
        movement(&mut arena, walk, deadzone_edge),
        deadzone_edge
    ));
    assert_eq!(stick.movement(), [0.0, 0.0]);
    let diagonal = [16.0, 18.0];
    assert!(stick.handle_gesture(left, movement(&mut arena, walk, diagonal), diagonal));
    near(stick.movement()[0], 0.2);
    near(stick.movement()[1], 0.8 / 3.0);
    assert!(!stick.sprinting());

    let aim_point = [107.0, 10.0];
    let aim_move = movement(&mut arena, target, aim_point);
    assert!(!stick.handle_gesture(right, aim_move, aim_point));
    assert_eq!(aim.handle_gesture(right, aim_move, aim_point), None);
    near(aim.aim()[0], 0.7);
    let outside = [25.0, 30.0];
    assert!(stick.handle_gesture(left, movement(&mut arena, walk, outside), outside));
    near(stick.movement()[0], 0.6);
    near(stick.movement()[1], 0.8);
    assert!(stick.sprinting());

    let aim_cancel = delivery(arena.cancel(target));
    assert!(!stick.handle_gesture(right, aim_cancel, aim_point));
    assert!(!stick.handle_gesture(left, aim_cancel, aim_point));
    assert_eq!(
        aim.handle_gesture(right, aim_cancel, [f32::NAN; 2]),
        Some(AimOutcome::Cancelled)
    );
    assert_eq!(aim.active_pointer(), None);
    assert_eq!(aim.aim(), [0.0; 2]);
    assert!(stick.handle_gesture(left, movement(&mut arena, walk, left_origin), left_origin));
    assert_eq!(stick.movement(), [0.0; 2]);
    assert!(stick.sprinting());
    assert!(stick.handle_gesture(
        left,
        delivery(arena.release(walk, left_origin, 2, false)),
        left_origin
    ));
    assert!(!stick.sprinting());
    assert_eq!(stick.active_pointer(), None);
}

#[test]
fn aim_rearms_after_leaving_cancel_zone_and_samples_the_release_position() {
    let mut arena = GestureArena::default();
    let mut aim = AbilityAimPad::new(10.0, 0.0, Some(Rect::new(106.0, 100.0, 4.0, 10.0))).unwrap();
    let pointer = PointerId::Touch(2);
    let origin = [100.0, 100.0];
    let inside = [106.0, 105.0];
    let outside = [100.0, 108.0];
    let gesture = press(&mut arena, pointer, 1, origin, false);
    assert!(arena.seal(gesture).is_empty());

    let begin = movement(&mut arena, gesture, inside);
    assert!(matches!(begin.delivery, GestureDelivery::Begin { .. }));
    assert_eq!(aim.handle_gesture(pointer, begin, inside), None);
    assert!(aim.in_cancel_zone());
    near(aim.aim()[0], 0.6);
    near(aim.aim()[1], 0.5);
    assert_eq!(
        aim.handle_gesture(pointer, movement(&mut arena, gesture, outside), outside),
        None
    );
    assert!(!aim.in_cancel_zone());

    let release = [100.0, 120.0];
    let end = delivery(arena.release(gesture, release, 2, false));
    assert_eq!(
        aim.handle_gesture(pointer, end, release),
        Some(AimOutcome::Confirmed([0.0, 1.0]))
    );
    let next = press(&mut arena, pointer, 2, origin, true);
    assert_eq!(
        aim.handle_gesture(pointer, delivery(arena.seal(next)), origin),
        None
    );
    assert_eq!(aim.handle_gesture(pointer, end, release), None);
    assert_eq!(aim.cancel(PointerId::Touch(3)), None);
    assert_eq!(aim.active_pointer(), Some(pointer));
    let release_inside = delivery(arena.release(next, inside, 2, false));
    assert_eq!(
        aim.handle_gesture(pointer, release_inside, inside),
        Some(AimOutcome::Cancelled)
    );

    let next = press(&mut arena, pointer, 3, origin, true);
    assert_eq!(
        aim.handle_gesture(pointer, delivery(arena.seal(next)), origin),
        None
    );
    assert_eq!(aim.cancel(pointer), Some(AimOutcome::Cancelled));
    assert_eq!(
        aim.handle_gesture(
            pointer,
            delivery(arena.release(next, outside, 2, false)),
            outside
        ),
        None
    );
}

#[test]
fn stick_clamps_large_finite_motion_even_with_a_small_radius() {
    assert!(VirtualStick::new(0.0, 0.1, 0.8).is_none());
    assert!(VirtualStick::new(20.0, 1.0, 0.8).is_none());
    let mut stick = VirtualStick::new(1e-30, 0.25, 1.0).unwrap();
    let mut arena = GestureArena::default();
    let pointer = PointerId::Touch(7);
    let gesture = press(&mut arena, pointer, 1, [0.0; 2], true);
    assert!(stick.handle_gesture(pointer, delivery(arena.seal(gesture)), [0.0; 2]));
    let point = [f32::MAX, 0.0];
    assert!(stick.handle_gesture(pointer, movement(&mut arena, gesture, point), point));
    assert_eq!(stick.movement(), [1.0, 0.0]);
    assert!(!stick.cancel(PointerId::Touch(8)));
    assert!(stick.sprinting());
    assert!(stick.cancel(pointer));
    assert_eq!(stick.movement(), [0.0; 2]);
    assert!(!stick.sprinting());
}

#[test]
fn qte_latency_extends_closed_window_and_deadline() {
    let window = TimingWindow {
        start: 0.5,
        end: 1.0,
    };
    let mut track = TimingTrack::new(1.0, window, None, 0.125).unwrap();
    assert_eq!(track.tick(f32::NAN), None);
    assert_eq!(track.tick(-1.0), None);
    assert_eq!(track.progress(), 0.0);
    assert_eq!(track.tick(0.375), None);
    assert_eq!(track.press(), Some(TimingOutcome::Hit));
    assert_eq!(track.press(), None);
    assert_eq!(track.tick(10.0), None);
    assert_eq!(track.outcome(), Some(TimingOutcome::Hit));

    track.reset();
    assert_eq!(track.tick(1.125), None);
    assert_eq!(track.progress(), 1.0);
    assert_eq!(track.press(), Some(TimingOutcome::Hit));
    track.reset();
    assert_eq!(track.tick(1.25), Some(TimingOutcome::Expired));
    assert_eq!(track.progress(), 1.0);
    assert_eq!(track.press(), None);
    assert_eq!(track.tick(1.0), None);
}

#[test]
fn active_reload_distinguishes_miss_hit_and_sweet_press() {
    let success = TimingWindow {
        start: 0.25,
        end: 0.75,
    };
    let sweet = TimingWindow {
        start: 0.5,
        end: 0.625,
    };
    assert!(TimingTrack::new(1.0, sweet, Some(success), 0.0625).is_none());
    let mut track = TimingTrack::new(1.0, success, Some(sweet), 0.0625).unwrap();
    for (elapsed, expected) in [
        (0.125, TimingOutcome::Miss),
        (0.3125, TimingOutcome::Hit),
        (0.4375, TimingOutcome::Sweet),
        (0.6875, TimingOutcome::Sweet),
        (0.75, TimingOutcome::Hit),
    ] {
        track.reset();
        assert_eq!(track.tick(elapsed), None);
        assert_eq!(track.press(), Some(expected));
    }
}

#[test]
fn dialog_reveals_localized_utf8_with_punctuation_pauses_and_two_phase_advance() {
    let mut dialog = DialogBox::new("你，🙂。好", 8.0).unwrap();
    assert!(!dialog.tick(0.0625));
    assert!(dialog.tick(0.0625));
    assert_eq!(dialog.visible_text(), "你");
    assert!(dialog.tick(0.125));
    assert_eq!(dialog.visible_text(), "你，");
    assert!(!dialog.tick(0.125));
    assert!(dialog.tick(0.125));
    assert_eq!(dialog.visible_text(), "你，🙂");
    assert!(dialog.tick(0.125));
    assert_eq!(dialog.visible_text(), "你，🙂。");
    assert!(!dialog.tick(0.25));
    assert!(dialog.tick(0.125));
    assert_eq!(dialog.visible_text(), "你，🙂。好");
    assert!(dialog.is_complete());
    assert_eq!(
        dialog.press_advance(),
        Some(DialogAdvance::AdvanceRequested)
    );

    dialog.set_line("مرحبا");
    assert_eq!(dialog.visible_text(), "");
    assert_eq!(dialog.press_advance(), Some(DialogAdvance::CompletedLine));
    assert_eq!(dialog.visible_text(), "مرحبا");
    assert_eq!(
        dialog.press_advance(),
        Some(DialogAdvance::AdvanceRequested)
    );
    assert_eq!(dialog.press_advance(), None);
    dialog.set_line("مرحبا");
    assert!(!dialog.is_complete());
}

#[test]
fn stepper_clamps_and_handles_an_empty_row() {
    let mut row = StepperRow::new(3, 1);
    assert_eq!(row.selected(), Some(1));
    assert_eq!(row.step(1), Some(2));
    assert_eq!(row.step(1), None);
    assert_eq!(row.step(isize::MIN), Some(0));
    assert_eq!(row.step(-1), None);
    let mut empty = StepperRow::new(0, 20);
    assert_eq!(empty.selected(), None);
    assert_eq!(empty.step(1), None);
}

#[test]
fn key_capture_checks_current_conflicts_and_escape_cancels() {
    let action = ActionId(1);
    let other = ActionId(2);
    let mut capture = KeybindCapture::default();
    let q = KeyStroke::logical(KeyCode::Character("q".into()), Modifiers::default());
    let event = KeyStroke {
        key: KeyCode::Character("Q".into()),
        modifiers: Modifiers {
            caps_lock: true,
            ..Modifiers::default()
        },
        physical_key: PhysicalKey::from_ascii(b'q'),
    };
    let clean = KeyStroke {
        modifiers: Modifiers::default(),
        ..event.clone()
    };
    let escape = KeyStroke::logical(KeyCode::Escape, Modifiers::default());
    assert!(capture.begin(action));
    assert!(!capture.begin(other));
    assert_eq!(
        capture.key_down(&event, false, &[(other, q.clone())]),
        Some(KeybindOutcome::Conflict {
            action,
            stroke: clean.clone(),
            bound_to: other,
        })
    );
    assert_eq!(capture.action(), Some(action));
    assert_eq!(capture.key_down(&escape, true, &[]), None);
    assert_eq!(
        capture.key_down(&escape, false, &[]),
        Some(KeybindOutcome::Cancelled { action })
    );
    assert_eq!(capture.key_down(&event, false, &[]), None);

    assert!(capture.begin(action));
    let modifier = KeyStroke::logical(KeyCode::Modifier, Modifiers::default());
    assert_eq!(capture.key_down(&modifier, false, &[]), None);
    let physical_key = PhysicalKey::from_ascii(b'q').unwrap();
    let physical_binding = KeyStroke::physical(physical_key, Modifiers::default());
    assert_eq!(
        capture.key_down(&event, false, &[(other, physical_binding)]),
        Some(KeybindOutcome::Conflict {
            action,
            stroke: clean.clone(),
            bound_to: other,
        })
    );
    assert_eq!(
        capture.key_down(&event, false, &[(action, q)]),
        Some(KeybindOutcome::Captured {
            action,
            stroke: clean
        })
    );
    assert_eq!(capture.action(), None);
}

#[test]
fn hdr_calibrates_white_relative_to_the_target_and_peak_relative_to_white() {
    let calibration = HdrCalibration::new(80.0, 200.0, 1000.0).unwrap();
    assert_eq!(calibration.sdr_white_scale(), 2.5);
    assert_eq!(calibration.hdr_headroom(), 5.0);
    let mut environment = SurfaceEnvironment::new(ViewportMetrics::new([800.0, 600.0]), 96.0, 1.0);
    calibration.apply_to_environment(&mut environment);
    assert_eq!(environment.hdr_headroom, 5.0);
    assert_eq!(
        HdrCalibration::new(80.0, 80.0, 80.0)
            .unwrap()
            .hdr_headroom(),
        1.0
    );
    assert!(HdrCalibration::new(80.0, 200.0, 120.0).is_none());
    assert!(HdrCalibration::new(0.0, 200.0, 1000.0).is_none());
}

#[test]
fn paper_doll_bounds_zoom_and_cancels_only_the_owner_drag() {
    let mut stage = PaperDollStage::new(0.5, 2.0, 0.125).unwrap();
    assert!(stage.zoom_by(10.0));
    assert_eq!(stage.zoom(), 2.0);
    assert!(stage.zoom_by(0.001));
    assert_eq!(stage.zoom(), 0.5);
    assert!(!stage.zoom_by(f32::NAN));
    let owner = PointerId::Touch(1);
    let other = PointerId::Touch(2);
    assert!(stage.begin_drag(owner, 10.0));
    assert!(!stage.begin_drag(other, 15.0));
    assert!(!stage.drag_to(other, 11.0));
    assert!(!stage.end_drag(other));
    assert!(stage.drag_to(owner, 20.0));
    assert_eq!(stage.yaw_rad(), 1.25);
    assert!(stage.end_drag(owner));

    assert!(stage.begin_drag(owner, 80.0));
    assert!(stage.drag_to(owner, 0.0));
    assert!((0.0..std::f64::consts::TAU).contains(&stage.yaw_rad()));
    assert!(!stage.cancel_drag(other));
    assert_eq!(stage.active_pointer(), Some(owner));
    assert!(stage.cancel_drag(owner));
    assert_eq!(stage.active_pointer(), None);
    assert_eq!(stage.yaw_rad(), 1.25);
}

#[test]
fn paper_doll_mounted_drag_isolates_two_mice_on_the_same_seat() {
    let mut ui = paper_doll_viewport();
    let root = ui.root();
    let viewport = ui.tree.find_by_key(root, "doll").unwrap();
    let mut stage = PaperDollStage::new(0.5, 2.0, 0.125).unwrap();
    let owner = InputDeviceId(41);
    let peer = InputDeviceId(42);
    let mouse = PointerId::Mouse;
    let at = |phase: PointerPhase, x| phase.at(mouse, [x, 20.0]);
    let mut send = |stage: &mut PaperDollStage, device, event: InputEvent| {
        let response = ui.base.dispatch_for_pointer(
            &mut ui.tree,
            &mut ui.store,
            root,
            event.clone(),
            Default::default(),
            (Some(device), None),
        );
        assert_eq!(response.pointer_device, device);
        assert_eq!(response.seat, SeatId::PRIMARY);
        stage.handle_input(viewport, &event, &response)
    };
    let down = PointerPhase::Down(PointerButton::Primary);
    let up = PointerPhase::Up(PointerButton::Primary);
    let cancel = InputEvent::PointerCancel { id: mouse };

    assert!(send(&mut stage, owner, at(down, 10.0)));
    assert!(!send(&mut stage, peer, at(down, 40.0)));
    assert!(!send(
        &mut stage,
        peer,
        at(PointerPhase::Move([10.0, 0.0]), 50.0)
    ));
    assert_eq!(stage.yaw_rad(), 0.0);
    assert!(send(
        &mut stage,
        owner,
        at(PointerPhase::Move([10.0, 0.0]), 20.0)
    ));
    assert!(!send(&mut stage, peer, at(up, 50.0)));
    assert!(!send(&mut stage, peer, cancel.clone()));
    assert_eq!(stage.active_pointer(), Some(mouse));
    assert_eq!(stage.yaw_rad(), 1.25);
    assert!(send(&mut stage, owner, at(up, 20.0)));
    assert_eq!(stage.active_pointer(), None);

    assert!(send(&mut stage, peer, at(down, 40.0)));
    assert!(send(
        &mut stage,
        peer,
        at(PointerPhase::Move([10.0, 0.0]), 50.0)
    ));
    assert_eq!(stage.yaw_rad(), 2.5);
    assert!(!send(&mut stage, owner, cancel.clone()));
    assert!(send(&mut stage, peer, cancel));
    assert_eq!(stage.active_pointer(), None);
    assert_eq!(stage.yaw_rad(), 1.25);
}

fn paper_doll_viewport() -> FretTester {
    let source = r#"@fret(1)
    template Stage {
        viewport {
            key: "doll"
            width: 160px
            height: 100px
            interactive: true
        }
    }
    "#;
    let mut ui = FretTester::mount(
        parse_blueprint(source).unwrap(),
        "Stage",
        (160.0, 100.0),
        &[],
    )
    .unwrap();
    ui.pump(Duration::ZERO).unwrap();
    ui
}

#[test]
fn paper_doll_window_blur_restores_yaw_and_refocus_allows_a_fresh_drag() {
    let mut ui = paper_doll_viewport();
    let viewport = ui.tree.find_by_key(ui.root(), "doll").unwrap();
    let mut stage = PaperDollStage::new(0.5, 2.0, 0.125).unwrap();
    let mouse = PointerId::Mouse;
    let at = |phase: PointerPhase, x| phase.at(mouse, [x, 20.0]);
    let mut send = |stage: &mut PaperDollStage, event: InputEvent| {
        let response = ui.dispatch(event.clone());
        stage.handle_input(viewport, &event, &response)
    };
    let down = PointerPhase::Down(PointerButton::Primary);
    let up = PointerPhase::Up(PointerButton::Primary);
    let move_right = PointerPhase::Move([8.0, 0.0]);

    assert!(send(&mut stage, at(down, 16.0)));
    assert!(send(&mut stage, at(move_right, 24.0)));
    assert!(send(&mut stage, at(up, 24.0)));
    assert_eq!(stage.yaw_rad(), 1.0);

    assert!(send(&mut stage, at(down, 40.0)));
    assert!(send(&mut stage, at(move_right, 48.0)));
    assert_eq!(stage.yaw_rad(), 2.0);
    assert!(send(&mut stage, InputEvent::WindowFocus(false)));
    assert_eq!(stage.active_pointer(), None);
    assert_eq!(stage.yaw_rad(), 1.0);

    assert!(!send(&mut stage, InputEvent::WindowFocus(true)));
    assert!(!send(&mut stage, at(move_right, 56.0)));
    assert_eq!(stage.yaw_rad(), 1.0);
    assert!(send(&mut stage, at(down, 80.0)));
    assert_eq!(stage.yaw_rad(), 1.0);
    assert!(send(&mut stage, at(move_right, 88.0)));
    assert!(send(&mut stage, at(up, 88.0)));
    assert_eq!(stage.active_pointer(), None);
    assert_eq!(stage.yaw_rad(), 2.0);
}

#[test]
fn turn_preview_tracks_keyed_ghosts_and_settles_atomically() {
    let first = RowKey::from(1_u64);
    let second = RowKey::from("1");
    let third = RowKey::from(3_u64);
    let removed = RowKey::from(4_u64);
    let inserted = RowKey::from(5_u64);
    let original = vec![
        first.clone(),
        second.clone(),
        third.clone(),
        removed.clone(),
    ];
    let projected = vec![
        first.clone(),
        third.clone(),
        second.clone(),
        inserted.clone(),
    ];
    let mut track = TurnOrderTrack::new(original.clone()).unwrap();
    assert!(track.preview(projected.clone()));
    assert_eq!(track.order(), original.as_slice());
    assert_eq!(track.preview_order(), Some(projected.as_slice()));
    assert_eq!(
        track.ghosts(),
        &[
            ActionPreviewDelta {
                key: third,
                from_index: Some(2),
                to_index: Some(1)
            },
            ActionPreviewDelta {
                key: second,
                from_index: Some(1),
                to_index: Some(2)
            },
            ActionPreviewDelta {
                key: inserted,
                from_index: None,
                to_index: Some(3)
            },
            ActionPreviewDelta {
                key: removed,
                from_index: Some(3),
                to_index: None
            },
        ]
    );
    assert!(!track.preview(vec![first.clone(), first]));
    assert_eq!(track.preview_order(), Some(projected.as_slice()));
    assert!(track.cancel_preview());
    assert!(track.ghosts().is_empty());
    assert_eq!(track.order(), original.as_slice());
    assert!(track.preview(projected.clone()));
    assert!(track.commit_preview());
    assert_eq!(track.order(), projected.as_slice());
    assert!(track.ghosts().is_empty());
    assert!(!track.commit_preview());

    assert!(track.preview(original));
    assert!(track.set_order(Vec::new()));
    assert_eq!(track.preview_order(), None);
    assert!(!track.commit_preview());
}
