use std::time::Duration;

use fret_base::{Toast, ToastTimer};
use fret_core::{
    InputDeviceId, InputEvent, KeyCode, KeyStroke, Modifiers, NodeId, PointerButton, PointerId,
    SeatId, behaviors::Interaction, input::PointerPhase, layout::Display,
};
use fret_data::DataStore;

use super::{
    FretTester, Observations,
    fixture::{
        assert_no_captures, assert_no_timers, dispatch_device, finish_actor, mount_actor, point,
    },
    node,
    runner::{FrameAudit, STEP, STORM_STEP},
};

const VIEWPORT: (f32, f32) = (480.0, 320.0);
const MOUSE_A: InputDeviceId = InputDeviceId(41);
const MOUSE_B: InputDeviceId = InputDeviceId(42);
const SECONDARY: SeatId = SeatId(2);
const DWELL: Duration = Duration::from_millis(32);
const ONE_MS: Duration = Duration::from_millis(1);
const WARM_GRACE: Duration = Duration::from_millis(400);

const HOVER_CARD: &str = r#"@fret(1)

export component Scene() {
    col(w: 480px, h: 320px, pad_start: 80px, pad_top: 60px) {
        hover_card(delay_ms: 32, side: .bottom, placement_gap: 40) {
            frame(key: "anchor", w: 100px, h: 30px) as part trigger
            frame(key: "panel", w: 120px, h: 70px) as part content
        }
    }
}
"#;

const TOOLTIP: &str = r#"@fret(1)

export component Scene() {
    col(w: 480px, h: 320px, pad_start: 80px, pad_top: 60px, gap: 60px) {
        tooltip(delay_ms: 32, warm_group: "help") {
            frame(key: "anchor", w: 100px, h: 30px) as part trigger
            frame(key: "tip", w: 100px, h: 24px) as part content
        }
        button(key: "next", w: 100px, h: 30px)
    }
}
"#;

const TOASTS: &str = r#"@fret(1)

export component Scene() {
    col(w: 480px, h: 320px, pad_start: 80px, pad_top: 32px) {
        button(key: "before", w: 110px, h: 30px)
        col(key: "wrapper") {
            toast_viewport(
                key: "deck",
                w: 140px,
                default_expanded: true,
                queue_capacity: 3,
                visible_count: 2,
                gap: 16px,
                swipe_direction: "right",
                swipe_threshold: 48,
                swipe_motion: true,
            ) {
                row(key: "slot-a", w: 140px, h: 40px) as part item {
                    frame(key: "body-a", w: 100px, h: 40px)
                    button(key: "dismiss-a", w: 40px, h: 40px) as part toast_dismiss
                }
                row(key: "slot-b", w: 140px, h: 40px) as part item {
                    button(key: "dismiss-b", w: 40px, h: 40px) as part toast_dismiss
                }
            }
        }
        button(key: "after", w: 110px, h: 30px)
    }
}
"#;

pub(super) fn replay(mode: u8, frames: &mut FrameAudit<'_>, observed: &mut Observations) {
    match mode % 4 {
        0 => hover_card(frames, observed),
        1 => tooltip(frames, observed),
        2 => toast_timer(frames, observed),
        _ => toast_swipe(frames, observed),
    }
}

fn hover_card(frames: &mut FrameAudit<'_>, observed: &mut Observations) {
    frames.at("hover card fixture");
    let mut ui = mount_actor(HOVER_CARD, VIEWPORT, DataStore::new());
    ui.tree.set_pointer_device_seat(MOUSE_B, SECONDARY);
    frames.present(&mut ui, STORM_STEP, "hover card initial frame");
    let anchor = node(&ui, "anchor");
    let panel = node(&ui, "panel");
    let opening = |ui: &FretTester| ui.tree.layer_open_generation(panel);

    hover(&mut ui, MOUSE_A, anchor);
    frames.present(&mut ui, STORM_STEP, "first hover card dwell sample");
    assert_eq!(opening(&ui), None);
    hover(&mut ui, MOUSE_B, anchor);
    leave(&mut ui, MOUSE_B);
    assert!(
        ui.tree
            .pointer_hovers_for_device(MOUSE_A, PointerId::Mouse, anchor)
    );
    assert!(
        !ui.tree
            .pointer_hovers_for_device(MOUSE_B, PointerId::Mouse, anchor)
    );
    frames.present(
        &mut ui,
        DWELL - STORM_STEP - ONE_MS,
        "hover card just before the first contact's deadline",
    );
    assert_eq!(opening(&ui), None);
    frames.present(&mut ui, ONE_MS, "hover card dwell deadline");
    let generation = opening(&ui).expect("first contact opens the hover card");

    hover(&mut ui, MOUSE_A, panel);
    hover(&mut ui, MOUSE_B, anchor);
    let trigger = ui.tree.visual_bounds(anchor).unwrap();
    let content = ui.tree.visual_bounds(panel).unwrap();
    let bridge_y = (trigger.y + trigger.height).midpoint(content.y);
    let [x, y] = point(&ui, anchor);
    let raw_hit = ui.tree.hit_test(ui.root(), [x, bridge_y]);
    assert_ne!(raw_hit, Some(anchor));
    assert_ne!(raw_hit, Some(panel));
    let bridge = PointerPhase::Move([0.0, bridge_y - y]).at(PointerId::Mouse, [x, bridge_y]);
    let hit = dispatch_device(&mut ui, MOUSE_B, bridge).target;
    assert_eq!(hit, Some(anchor));
    let opening_id = ui.tree.opening_id(panel).expect("live hover card opening");
    assert!(
        ui.tree
            .floating_hover_held(opening_id, (MOUSE_B, PointerId::Mouse))
    );
    frames.present(&mut ui, STORM_STEP, "secondary hover card corridor");
    assert_eq!(opening(&ui), Some(generation));
    assert!(
        ui.base
            .surface_timer_wake_demand(&ui.tree, ui.root(), ui.tree.frame_monotonic_ns())
            .demand
            .deadline_ns()
            .is_some()
    );
    let retired = ui.tree.seat_stamp(SECONDARY);
    ui.tree.retire_input_seat(SECONDARY);
    frames.present(&mut ui, STORM_STEP, "hover card secondary seat retired");
    assert!(!ui.tree.is_seat_stamp_live(retired));
    assert!(
        !ui.tree
            .floating_hover_held(opening_id, (MOUSE_B, PointerId::Mouse))
    );
    assert!(
        !ui.tree
            .pointer_hovers_for_device(MOUSE_B, PointerId::Mouse, anchor)
    );
    assert!(
        ui.tree
            .pointer_hovers_for_device(MOUSE_A, PointerId::Mouse, panel)
    );
    assert_eq!(opening(&ui), Some(generation));
    assert_no_timers(&ui);

    leave(&mut ui, MOUSE_A);
    frames.present(&mut ui, STORM_STEP, "last contact leaves the hover card");
    assert_eq!(opening(&ui), None);
    frames.present(&mut ui, WARM_GRACE, "hover card grace elapsed");
    finish_actor(&mut ui, frames);
    observed.hover_seat_retirements += 1;
}

fn tooltip(frames: &mut FrameAudit<'_>, observed: &mut Observations) {
    frames.at("tooltip fixture");
    let mut ui = mount_actor(TOOLTIP, VIEWPORT, DataStore::new());
    frames.present(&mut ui, STORM_STEP, "tooltip initial frame");
    let anchor = node(&ui, "anchor");
    let tip = node(&ui, "tip");
    let next = node(&ui, "next");
    let opening = |ui: &FretTester| ui.tree.layer_open_generation(tip);

    hover(&mut ui, MOUSE_A, anchor);
    frames.present(&mut ui, DWELL - ONE_MS, "tooltip before cold dwell");
    assert_eq!(opening(&ui), None);
    frames.present(&mut ui, ONE_MS, "tooltip cold dwell deadline");
    let cold = opening(&ui).expect("cold pointer dwell opens the tooltip");
    assert_eq!(ui.tree.state_attr(tip, "data-instant"), None);

    leave(&mut ui, MOUSE_A);
    assert_eq!(opening(&ui), None);
    frames.present(&mut ui, WARM_GRACE - ONE_MS, "tooltip still warm");
    hover(&mut ui, MOUSE_A, anchor);
    frames.present(&mut ui, Duration::ZERO, "tooltip warm reopen without dwell");
    let warm = opening(&ui).expect("warm tooltip reopens without advancing time");
    assert_ne!(warm, cold);
    assert_eq!(ui.tree.state_attr(tip, "data-instant"), Some("group"));

    leave(&mut ui, MOUSE_A);
    assert_eq!(opening(&ui), None);
    frames.present(&mut ui, WARM_GRACE + ONE_MS, "tooltip grace elapsed");
    hover(&mut ui, MOUSE_A, anchor);
    frames.present(&mut ui, STORM_STEP, "tooltip needs dwell again");
    assert_eq!(opening(&ui), None);
    leave(&mut ui, MOUSE_A);

    tab(&mut ui, false);
    frames.present(&mut ui, Duration::ZERO, "keyboard focus opens tooltip");
    assert_eq!(ui.tree.focused(), Some(anchor));
    assert!(ui.tree.focus_visible());
    assert!(opening(&ui).is_some());
    ui.dispatch(InputEvent::WindowFocus(false));
    frames.present(&mut ui, STORM_STEP, "window blur closes tooltip");
    assert_eq!(opening(&ui), None);
    ui.dispatch(InputEvent::WindowFocus(true));
    frames.present(
        &mut ui,
        WARM_GRACE + DWELL,
        "window refocus suppresses tooltip",
    );
    assert_eq!(ui.tree.focused(), Some(anchor));
    assert!(ui.tree.focus_visible());
    assert_eq!(opening(&ui), None);

    tab(&mut ui, false);
    assert_eq!(ui.tree.focused(), Some(next));
    tab(&mut ui, true);
    frames.present(
        &mut ui,
        Duration::ZERO,
        "fresh keyboard focus opens tooltip",
    );
    assert_eq!(ui.tree.focused(), Some(anchor));
    assert!(opening(&ui).is_some());
    assert_eq!(ui.tree.state_attr(tip, "data-instant"), None);
    tab(&mut ui, false);
    frames.present(
        &mut ui,
        WARM_GRACE + ONE_MS,
        "tooltip after keyboard focus leaves",
    );
    assert_eq!(ui.tree.focused(), Some(next));
    assert_eq!(opening(&ui), None);
    finish_actor(&mut ui, frames);
    observed.hover_warm_reopens += 1;
}

fn toast_timer(frames: &mut FrameAudit<'_>, observed: &mut Observations) {
    frames.at("toast timer fixture");
    let mut ui = mount_actor(TOASTS, VIEWPORT, DataStore::new());
    frames.present(&mut ui, Duration::ZERO, "toast timer initial frame");
    let deck = ui.base.control(node(&ui, "deck")).unwrap();
    let wrapper = node(&ui, "wrapper");
    let body = node(&ui, "body-a");
    let timeout = Duration::from_millis(128);
    let remaining = timeout - STEP;
    let id = ui
        .base
        .push_toast(&mut ui.tree, deck, Toast::new("Timed", Some(timeout)))
        .unwrap();
    let timer = |ui: &FretTester| {
        let entry = ui
            .base
            .toast_presentations(deck)
            .next()
            .expect("timed toast still queued");
        assert_eq!(entry.id, id);
        entry.timer
    };

    frames.present(&mut ui, STEP, "toast countdown running");
    assert_eq!(timer(&ui), ToastTimer::Running(remaining));
    let last_hit = point(&ui, body);
    hover(&mut ui, MOUSE_A, body);
    frames.present(
        &mut ui,
        timeout,
        "toast stays paused past its original deadline",
    );
    assert_eq!(timer(&ui), ToastTimer::Paused(remaining));
    assert_no_timers(&ui);

    ui.tree
        .node_mut(wrapper)
        .unwrap()
        .edit_style(|style| style.display = Display::None)
        .unwrap();
    frames.present(
        &mut ui,
        STORM_STEP,
        "hidden ancestor suspends the paused toast",
    );
    assert_eq!(timer(&ui), ToastTimer::Suspended(remaining));
    assert!(
        !ui.tree
            .can_interact_in(ui.root(), body, Interaction::Pointer)
    );
    assert_ne!(ui.tree.hit_test(ui.root(), last_hit), Some(body));
    leave(&mut ui, MOUSE_A);
    frames.present(
        &mut ui,
        timeout,
        "hidden toast stays suspended after pointer leave",
    );
    assert_eq!(timer(&ui), ToastTimer::Suspended(remaining));
    assert_no_timers(&ui);

    ui.tree
        .node_mut(wrapper)
        .unwrap()
        .edit_style(|style| style.display = Display::Flex)
        .unwrap();
    frames.present(
        &mut ui,
        Duration::ZERO,
        "restored ancestor resumes the toast countdown",
    );
    assert_eq!(timer(&ui), ToastTimer::Running(remaining));
    assert_eq!(ui.tree.hit_test(ui.root(), point(&ui, body)), Some(body));
    frames.present(
        &mut ui,
        remaining - ONE_MS,
        "toast just before the resumed deadline",
    );
    assert_eq!(timer(&ui), ToastTimer::Running(ONE_MS));
    frames.present(&mut ui, ONE_MS, "toast expires at the resumed deadline");
    assert!(ui.base.toast_presentations(deck).next().is_none());
    finish_actor(&mut ui, frames);
    observed.toast_timer_resumes += 1;
}

fn toast_swipe(frames: &mut FrameAudit<'_>, observed: &mut Observations) {
    frames.at("toast swipe fixture");
    let mut ui = mount_actor(TOASTS, VIEWPORT, DataStore::new());
    let deck = ui.base.control(node(&ui, "deck")).unwrap();
    let [first, second, queued] = ["First", "Second", "Queued"].map(|message| {
        ui.base
            .push_toast(&mut ui.tree, deck, Toast::new(message, None))
            .unwrap()
    });
    assert!(
        ui.base
            .push_toast(&mut ui.tree, deck, Toast::new("Overflow", None))
            .is_none()
    );
    frames.present(&mut ui, STEP, "full toast queue with one unassigned entry");
    let slot_a = node(&ui, "slot-a");
    let slot_b = node(&ui, "slot-b");
    let dismiss_a = node(&ui, "dismiss-a");
    let dismiss_b = node(&ui, "dismiss-b");
    let slots = |ui: &FretTester| {
        ui.base
            .toast_presentations(deck)
            .map(|entry| (entry.id, entry.node))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        slots(&ui),
        [
            (first, Some(slot_a)),
            (second, Some(slot_b)),
            (queued, None)
        ]
    );
    let outgoing = ui.tree.occupant_id(slot_a).unwrap();
    let steady = ui.tree.occupant_id(slot_b).unwrap();
    let stale_dismiss = ui.tree.semantics_id(dismiss_a);

    let pointer = PointerId::Touch(1);
    let press = PointerPhase::Down(PointerButton::Primary);
    let release = PointerPhase::Up(PointerButton::Primary);
    let body = node(&ui, "body-a");
    let start = point(&ui, body);
    let end = [start[0] + 72.0, start[1]];
    assert_eq!(ui.dispatch(press.at(pointer, start)).target, Some(body));
    assert!(
        ui.dispatch(PointerPhase::Move([72.0, 0.0]).at(pointer, end))
            .consumed
    );
    frames.present(
        &mut ui,
        STORM_STEP,
        "toast swipe owns capture and projects offset",
    );
    assert_eq!(
        ui.tree
            .pointer_capture(pointer)
            .map(|capture| capture.target),
        Some(slot_a)
    );
    assert_eq!(ui.tree.state_attr(slot_a, "data-swipe-offset"), Some("72"));
    assert!(ui.dispatch(release.at(pointer, end)).consumed);
    frames.present(
        &mut ui,
        STORM_STEP,
        "toast swipe dismisses and reuses its slot",
    );
    assert_no_captures(&ui);
    assert_eq!(slots(&ui), [(second, Some(slot_b)), (queued, Some(slot_a))]);
    assert!(!outgoing.is_live_in(&ui.tree));
    assert!(steady.is_live_in(&ui.tree));
    assert_eq!(ui.tree.node_for_semantics_id(stale_dismiss), None);
    assert_eq!(ui.tree.state_attr(slot_a, "data-swipe-offset"), None);

    let root = ui.root();
    let before = node(&ui, "before");
    let after = node(&ui, "after");
    assert!(ui.tree.set_focus_in(root, before));
    for (backwards, targets) in [
        (false, [dismiss_b, dismiss_a, after]),
        (true, [dismiss_a, dismiss_b, before]),
    ] {
        for target in targets {
            tab(&mut ui, backwards);
            frames.present(&mut ui, STORM_STEP, "tab follows the toast queue order");
            assert_eq!(ui.tree.focused(), Some(target));
        }
    }
    ui.dispatch(release.at(pointer, start));
    frames.present(
        &mut ui,
        STORM_STEP,
        "stale release over the reused toast slot",
    );
    assert_eq!(slots(&ui), [(second, Some(slot_b)), (queued, Some(slot_a))]);
    assert_eq!(ui.tree.focused(), Some(before));
    finish_actor(&mut ui, frames);
    observed.toast_swipe_dismissals += 1;
    observed.toast_slot_reuses += 1;
}

#[track_caller]
fn hover(ui: &mut FretTester, device: InputDeviceId, target: NodeId) {
    let position = point(ui, target);
    let id = PointerId::Mouse;
    let previous = ui
        .tree
        .pointer_position_in_for_device(ui.root(), device, id)
        .unwrap_or(position);
    let delta = [position[0] - previous[0], position[1] - previous[1]];
    let response = dispatch_device(ui, device, PointerPhase::Move(delta).at(id, position));
    assert_eq!(response.target, Some(target));
    assert_eq!(response.seat, ui.tree.pointer_device_seat(device));
    assert!(ui.tree.pointer_hovers_for_device(device, id, target));
}

fn leave(ui: &mut FretTester, device: InputDeviceId) {
    dispatch_device(
        ui,
        device,
        InputEvent::PointerLeave {
            id: PointerId::Mouse,
        },
    );
}

#[track_caller]
fn tab(ui: &mut FretTester, backwards: bool) {
    let stroke = KeyStroke::logical(
        KeyCode::Tab,
        Modifiers {
            shift: backwards,
            ..Default::default()
        },
    );
    assert!(
        ui.dispatch(InputEvent::KeyDown {
            stroke: stroke.clone(),
            repeat: false
        })
        .consumed
    );
    ui.dispatch(InputEvent::KeyUp { stroke });
}
