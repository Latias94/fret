use std::time::Duration;

use fret_base::{EditKey, WriteOutcome};
use fret_core::{
    InputDeviceId, InputEvent, InputResponse, KeyCode, KeyStroke, NodeId, PointerButton, PointerId,
    SeatId, UiAction, WakeDemand,
    behaviors::{PlacementSide, PlacementTarget},
    input::{PointerPhase, SafeCorridor},
};
use fret_data::{DataStore, UiValue, parse_blueprint};

use super::{
    FretTester, Observations,
    fixture::{
        assert_no_captures, assert_no_timers, dispatch_device, finish_actor, mount_actor, point,
    },
    key, node,
    runner::{FrameAudit, STEP, STORM_STEP},
};

const VIEWPORT: (f32, f32) = (640.0, 400.0);
const MOUSE: InputDeviceId = InputDeviceId(41);
const PEER: InputDeviceId = InputDeviceId(42);
const SECONDARY: SeatId = SeatId(2);
const POINTER: PointerId = PointerId::Mouse;
const SUBMENU_DWELL: Duration = Duration::from_millis(160);

const MENU_BAR: &str = r#"@fret(1)
template Scene {
    col { width: 640px; height: 400px
        menu_bar { height: 32px
            menu @part(entry) {
                box @part(trigger) { key: "first-trigger"; width: 80px; height: 32px }
                box @part(content) { key: "first-panel"; width: 160px; height: 60px
                    box @part(item) { key: "first-item"; width: 100px; height: 30px }
                }
            }
            menu @part(entry) {
                box @part(trigger) { key: "second-trigger"; width: 80px; height: 32px }
                box @part(content) { key: "second-panel"; width: 100px; height: 60px
                    box @part(item) { key: "second-item"; width: 100px; height: 30px }
                }
            }
        }
    }
}
"#;

const NESTED: &str = r#"@fret(1)
template Scene {
    col { width: 640px; height: 400px; padding-left: 180px
        menu { key: "root-menu"
            box @part(trigger) { key: "opener"; width: 120px; height: 30px }
            col @part(content) { key: "main-panel"; width: 120px; height: 110px
                menu @part(entry) {
                    box @part(trigger) { key: "invoker"; width: 120px; height: 60px }
                    box @part(content) { key: "submenu"; width: 100px; height: 45px
                        box @part(item) { key: "leaf"; width: 100px; height: 45px }
                    }
                }
                box @part(item) { key: "sibling"; width: 120px; height: 32px }
            }
        }
    }
}
"#;

const CONTEXT: &str = r#"@fret(1)
extern a_open: Bool
action request_a(Bool)
template Scene {
    col { width: 640px; height: 400px; gap: 60px
        context_menu { key: "a"; open: a_open; on open_change(open) => emit request_a(open)
            box @part(trigger) { key: "zone-a"; width: 260px; height: 40px }
            col @part(content) { key: "panel-a"; width: 90px; height: 40px
                box @part(item) { key: "item-a"; width: 90px; height: 40px }
            }
        }
        context_menu {
            box @part(trigger) { key: "zone-b"; width: 240px; height: 40px }
            col @part(content) { key: "panel-b"; width: 90px; height: 40px
                box @part(item) { width: 90px; height: 40px }
            }
        }
    }
}
"#;

pub(super) fn replay(mode: u8, frames: &mut FrameAudit<'_>, observed: &mut Observations) {
    frames.at("menu fixture");
    let mode = mode % 4;
    let mut store = DataStore::new();
    let source = match mode {
        0 => MENU_BAR,
        2 => {
            let open = store.path("a_open");
            assert!(store.set(open, false.into()));
            CONTEXT
        }
        _ => NESTED,
    };
    let mut ui = mount_actor(source, VIEWPORT, store);
    ui.tree.set_pointer_device_seat(PEER, SECONDARY);
    frames.present(&mut ui, STORM_STEP, "closed menu fixture");
    assert!(ui.tree.surface_layers(ui.root()).next().is_none());

    let observation = match mode {
        0 => {
            menu_bar(&mut ui, frames);
            &mut observed.menu_hover_switches
        }
        1 => {
            submenu_corridor(&mut ui, frames);
            &mut observed.menu_corridor_wheels
        }
        2 => {
            context_continuation(&mut ui, frames);
            &mut observed.menu_context_reopens
        }
        _ => {
            reload(&mut ui, frames);
            &mut observed.menu_reloads
        }
    };
    assert!(ui.tree.surface_layers(ui.root()).next().is_none());
    finish_actor(&mut ui, frames);
    *observation += 1;
}

fn menu_bar(ui: &mut FretTester, frames: &mut FrameAudit<'_>) {
    let first = node(ui, "first-trigger");
    let second = node(ui, "second-trigger");
    let panels = [node(ui, "first-panel"), node(ui, "second-panel")];
    let first_point = point(ui, first);
    click(ui, MOUSE, PointerButton::Primary, first_point);
    frames.present(ui, STORM_STEP, "menu bar first dropdown");
    let initial @ [Some(_), None] = openings(ui, panels) else {
        panic!("the first menu bar trigger did not open its dropdown");
    };
    assert_eq!(ui.tree.focused(), Some(node(ui, "first-item")));

    let sibling = ui.tree.visual_bounds(second).unwrap();
    let from = [sibling.x - 8.0, sibling.y + sibling.height - 9.0];
    let rest = [sibling.x + 2.0, sibling.y + sibling.height - 1.0];
    motion(ui, MOUSE, from, [0.0; 2]);
    motion(ui, MOUSE, rest, [rest[0] - from[0], rest[1] - from[1]]);
    frames.present(ui, STORM_STEP, "menu bar corridor over sibling trigger");
    assert_eq!(
        ui.tree.pointer_hit_in_for_device(ui.root(), MOUSE, POINTER),
        Some(first)
    );
    assert_eq!(openings(ui, panels), initial);

    frames.present(ui, Duration::from_millis(400), "menu bar corridor deadline");
    assert_ne!(
        ui.tree.pointer_hit_in_for_device(ui.root(), MOUSE, POINTER),
        Some(first)
    );
    frames.present(ui, Duration::ZERO, "menu bar settled sibling hover");
    assert!(matches!(openings(ui, panels), [None, Some(_)]));
    assert_eq!(ui.tree.focused(), Some(node(ui, "second-item")));

    escape(ui);
    frames.present(ui, STEP, "menu bar Escape");
    assert_eq!(openings(ui, panels), [None; 2]);
    assert_eq!(ui.tree.focused(), Some(second));
}

fn submenu_corridor(ui: &mut FretTester, frames: &mut FrameAudit<'_>) {
    let panels = [node(ui, "main-panel"), node(ui, "submenu")];
    let [parent, submenu] = panels;
    let invoker = node(ui, "invoker");
    let leaf = node(ui, "leaf");
    let sibling = node(ui, "sibling");
    let initial = dwell_submenu(ui, frames, panels, invoker);
    frames.present(ui, SUBMENU_DWELL - STORM_STEP, "submenu opens on dwell");
    let open @ [_, Some(_)] = openings(ui, panels) else {
        panic!("dwell did not open the submenu");
    };
    assert_eq!(open[0], initial[0]);
    assert_eq!(ui.tree.focused(), Some(leaf));

    let surface = ui.root();
    let mut layer = ui
        .tree
        .surface_layers(surface)
        .find(|layer| layer.root == submenu)
        .unwrap();
    assert_eq!(layer.parent_layer, Some(parent));
    // Exercise wheel dismissal over an empty gap between the anchor and popup.
    layer.placement.as_mut().unwrap().gap = 72.0;
    layer.dismiss_on_wheel = true;
    assert!(ui.tree.update_open_layer(surface, layer).unwrap());
    frames.present(ui, STORM_STEP, "submenu corridor layout");
    assert_eq!(openings(ui, panels), open);

    let trigger = ui.tree.visual_bounds(invoker).unwrap();
    let popup = ui.tree.visual_bounds(submenu).unwrap();
    let side = ui.tree.layer_placement(submenu).unwrap().side;
    assert_eq!(side, PlacementSide::Right);
    let edge = trigger.x + trigger.width;
    let from = [edge - 1.0, trigger.y + trigger.height - 4.0];
    let gap = [edge + (popup.x - edge) * 0.25, trigger.y + 5.0];
    assert!(SafeCorridor::rect_poly_contains(trigger, popup, side, gap));
    assert!(!SafeCorridor::new(from).advance(popup, Some(side), from, gap));
    assert_eq!(ui.tree.hit_test(surface, gap), None);
    motion(ui, MOUSE, from, [0.0; 2]);
    let aimed = motion(ui, MOUSE, gap, [gap[0] - from[0], gap[1] - from[1]]);
    assert_eq!(aimed.target, Some(invoker));
    frames.present(ui, STORM_STEP, "submenu corridor over the gap");
    assert_eq!(openings(ui, panels), open);
    assert!(
        ui.tree
            .surface_layers(surface)
            .any(|layer| layer.root == submenu && layer.dismiss_on_wheel)
    );

    let wheel = dispatch_device(
        ui,
        MOUSE,
        InputEvent::Wheel {
            id: POINTER,
            point: gap,
            delta: [0.0, 26.0],
            modifiers: Default::default(),
        },
    );
    assert!(wheel.consumed);
    assert_eq!(wheel.target, None);
    frames.present(ui, STORM_STEP, "wheel in the submenu corridor");
    assert_eq!(openings(ui, panels), open);
    assert!(ui.tree.pointer_hovers_for_device(MOUSE, POINTER, invoker));

    let leaf_point = point(ui, leaf);
    assert_eq!(motion(ui, MOUSE, leaf_point, [0.0; 2]).target, Some(leaf));
    frames.present(ui, STORM_STEP, "pointer enters submenu");
    assert_eq!(openings(ui, panels), open);
    let sibling_point = point(ui, sibling);
    let peer = motion(ui, PEER, sibling_point, [0.0; 2]);
    assert_eq!((peer.seat, peer.target), (SECONDARY, Some(sibling)));
    frames.present(ui, SUBMENU_DWELL, "secondary seat hovers sibling");
    assert_eq!(openings(ui, panels), open);
    assert_eq!(ui.tree.focused(), Some(leaf));
    assert!(ui.tree.pointer_hovers_for_device(MOUSE, POINTER, leaf));
    assert!(ui.tree.pointer_hovers_for_device(PEER, POINTER, sibling));

    assert_eq!(
        motion(ui, MOUSE, sibling_point, [0.0; 2]).target,
        Some(sibling)
    );
    frames.present(ui, STORM_STEP, "owning pointer hovers sibling");
    assert_eq!(openings(ui, panels), open);
    frames.present(
        ui,
        SUBMENU_DWELL - STORM_STEP,
        "sibling hover closes submenu",
    );
    assert_eq!(openings(ui, panels), initial);

    escape(ui);
    frames.present(ui, STEP, "remaining parent menu Escape");
    assert_eq!(openings(ui, panels), [None; 2]);
}

fn context_continuation(ui: &mut FretTester, frames: &mut FrameAudit<'_>) {
    let panels = [node(ui, "panel-a"), node(ui, "panel-b")];
    let [a, _] = panels;
    let first = point(ui, node(ui, "zone-a"));
    let zone_b = node(ui, "zone-b");
    let b = point(ui, zone_b);
    let latest = [first[0] - 80.0, first[1]];

    click(ui, MOUSE, PointerButton::Secondary, first);
    frames.present(ui, STORM_STEP, "context A open requested");
    assert_eq!(openings(ui, panels), [None; 2]);
    let open = context_request(ui, true, SeatId::PRIMARY);
    accept(ui, open, true, 1);
    frames.present(ui, STORM_STEP, "context A open accepted");
    let initial @ [Some(generation), None] = openings(ui, panels) else {
        panic!("accepting the request did not open context A");
    };
    assert_context_point(ui, a, first);
    assert_eq!(ui.tree.focused(), Some(node(ui, "item-a")));

    assert_eq!(
        ui.tree
            .menu_bar_hit_test_for_device(ui.root(), a, (MOUSE, POINTER), b, None),
        Some(zone_b)
    );
    click(ui, MOUSE, PointerButton::Secondary, b);
    frames.present(ui, STORM_STEP, "context B waits for A close receipt");
    assert_eq!(openings(ui, panels), initial);
    let close = context_request(ui, false, SeatId::PRIMARY);

    click(ui, PEER, PointerButton::Secondary, latest);
    frames.present(ui, STORM_STEP, "latest context A retargets the close");
    assert_eq!(openings(ui, panels), initial);
    assert_context_point(ui, a, first);
    assert_eq!(
        ui.base.state(close.control).unwrap().edit_key(),
        Some(close)
    );
    assert!(
        ui.take_output()
            .actions
            .iter()
            .all(|action| !matches!(action, UiAction::Trigger { .. }))
    );

    accept(ui, close, false, 2);
    frames.present(ui, STORM_STEP, "context close receipt requests latest A");
    assert_eq!(openings(ui, panels), [None; 2]);
    let reopen = context_request(ui, true, SECONDARY);
    accept(ui, reopen, true, 3);
    frames.present(
        ui,
        STORM_STEP,
        "context A reopens for the latest seat and point",
    );
    let reopened @ [Some(next), None] = openings(ui, panels) else {
        panic!("the close receipt continued with the wrong context menu");
    };
    assert_ne!(next, generation);
    assert_context_point(ui, a, latest);
    assert_eq!(
        ui.tree.focused_for_seat(SECONDARY),
        Some(node(ui, "item-a"))
    );

    escape(ui);
    frames.present(ui, STORM_STEP, "context Escape waits for close receipt");
    assert_eq!(openings(ui, panels), reopened);
    let close = context_request(ui, false, SeatId::PRIMARY);
    accept(ui, close, false, 4);
    frames.present(ui, STEP, "context Escape close accepted");
    assert_eq!(openings(ui, panels), [None; 2]);
    assert_eq!(ui.base.state(close.control).unwrap().edit_key(), None);
}

fn reload(ui: &mut FretTester, frames: &mut FrameAudit<'_>) {
    let surface = ui.root();
    let menu = node(ui, "root-menu");
    let invoker = node(ui, "invoker");
    let occupant = ui.tree.occupant_id(invoker).unwrap();
    let panels = [node(ui, "main-panel"), node(ui, "submenu")];
    dwell_submenu(ui, frames, panels, invoker);
    let now = ui.tree.frame_monotonic_ns();
    let wake = ui.base.surface_timer_wake_demand(&ui.tree, surface, now);
    assert!(
        matches!(wake.demand, WakeDemand::OneShotDeadline { deadline_ns } if deadline_ns > now)
    );

    frames.at("reload a menu with pending submenu hover");
    let source = NESTED.replace(r#"key: "root-menu""#, r#"key: "replacement-menu""#);
    ui.reload(parse_blueprint(&source).unwrap()).unwrap();
    frames.present(ui, STORM_STEP, "reload retires the previous menu");
    assert_eq!(ui.root(), surface);
    assert_eq!(ui.base.control(menu), None);
    assert!(!occupant.is_live_in(&ui.tree));
    assert_eq!(openings(ui, panels), [None; 2]);
    assert_no_timers(ui);

    let replacement = [node(ui, "main-panel"), node(ui, "submenu")];
    frames.present(ui, SUBMENU_DWELL, "past the retired submenu hover deadline");
    assert_eq!(openings(ui, replacement), [None; 2]);
    let opener = point(ui, node(ui, "opener"));
    click(ui, MOUSE, PointerButton::Primary, opener);
    frames.present(ui, STORM_STEP, "fresh input opens the reloaded menu");
    assert!(matches!(openings(ui, replacement), [Some(_), None]));

    escape(ui);
    frames.present(ui, STEP, "reloaded menu Escape");
    assert_eq!(openings(ui, replacement), [None; 2]);
}

fn dwell_submenu(
    ui: &mut FretTester,
    frames: &mut FrameAudit<'_>,
    panels: [NodeId; 2],
    invoker: NodeId,
) -> [Option<u64>; 2] {
    let opener = point(ui, node(ui, "opener"));
    click(ui, MOUSE, PointerButton::Primary, opener);
    frames.present(ui, STORM_STEP, "parent menu opens");
    let initial @ [Some(_), None] = openings(ui, panels) else {
        panic!("the parent menu did not open on its own");
    };
    let target = point(ui, invoker);
    assert_eq!(motion(ui, MOUSE, target, [0.0; 2]).target, Some(invoker));
    frames.present(ui, STORM_STEP, "submenu hover dwell begins");
    assert_eq!(openings(ui, panels), initial);
    assert_eq!(ui.tree.focused(), Some(invoker));
    initial
}

fn openings(ui: &FretTester, panels: [NodeId; 2]) -> [Option<u64>; 2] {
    panels.map(|panel| ui.tree.layer_open_generation(panel))
}

#[track_caller]
fn click(ui: &mut FretTester, device: InputDeviceId, button: PointerButton, point: [f32; 2]) {
    assert!(dispatch_device(ui, device, PointerPhase::Down(button).at(POINTER, point)).consumed);
    dispatch_device(ui, device, PointerPhase::Up(button).at(POINTER, point));
    assert_no_captures(ui);
}

fn motion(
    ui: &mut FretTester,
    device: InputDeviceId,
    point: [f32; 2],
    delta: [f32; 2],
) -> InputResponse {
    dispatch_device(ui, device, PointerPhase::Move(delta).at(POINTER, point))
}

#[track_caller]
fn escape(ui: &mut FretTester) {
    assert!(ui.dispatch(key(KeyCode::Escape)).consumed);
    ui.dispatch(InputEvent::KeyUp {
        stroke: KeyStroke::logical(KeyCode::Escape, Default::default()),
    });
}

#[track_caller]
fn context_request(ui: &mut FretTester, open: bool, expected_seat: SeatId) -> EditKey {
    let actions = ui.take_output().actions;
    let mut triggers = actions
        .iter()
        .filter(|action| matches!(action, UiAction::Trigger { .. }));
    let request = triggers.next().expect("context open-change request");
    let UiAction::Trigger {
        action,
        source,
        seat,
        payload,
        ..
    } = request
    else {
        unreachable!();
    };
    assert_eq!(
        ui.store.action_interner().resolve(*action),
        Some("request_a")
    );
    assert_eq!((*source, *seat), (node(ui, "a"), expected_seat));
    assert_eq!(payload.as_ref(), Some(&UiValue::Bool(open)));
    assert!(
        triggers.next().is_none(),
        "expected one context request, got {actions:?}"
    );
    ui.base
        .edit_key_for_action(request)
        .expect("context edit receipt key")
}

#[track_caller]
fn accept(ui: &mut FretTester, edit: EditKey, open: bool, revision: u64) {
    assert!(ui.base.acknowledge_write(
        &mut ui.tree,
        &mut ui.store,
        edit,
        WriteOutcome::Accepted {
            canonical: open.into(),
            revision
        },
    ));
}

#[track_caller]
fn assert_context_point(ui: &FretTester, panel: NodeId, point: [f32; 2]) {
    let layer = ui
        .tree
        .surface_layers(ui.root())
        .find(|layer| layer.root == panel)
        .unwrap();
    assert_eq!(layer.placement_target, Some(PlacementTarget::Point(point)));
}
