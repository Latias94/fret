#![forbid(unsafe_code)]

use std::time::Duration;

use fret_base::{CONTROL_TAGS, Toast, ToastTimer};
use fret_core::{
    InputDeviceId, InputEvent, InputResponse, KeyCode, KeyStroke, NavDirection, NodeId,
    PointerButton, PointerId, SeatId, WakeDemand,
    behaviors::{PlacementSide, PlacementTarget},
    input::PointerPhase,
    layout::ViewportMetrics,
};
use fret_data::{DataStore, i18n::document_direction, parse_blueprint};
use fret_test::FretTester;

const MOUSE: PointerId = PointerId::Mouse;
const TOUCH: PointerId = PointerId::Touch(1);
const ONE_MS: Duration = Duration::from_millis(1);
const FRAME: Duration = Duration::from_millis(16);

const TOAST_FIXTURE: &str = r#"@fret(1)
template Scene {
    col { width: 480px; height: 320px; padding-left: 80px; padding-top: 32px
        toast_viewport { key: "deck"; width: 140px; default-expanded: true
            queue-capacity: 1; visible-count: 1; flex-direction: "column"
            row @part(item) { key: "slot"; width: 140px; height: 40px
                box { key: "body"; width: 100px; height: 40px }
                button @part(toast-dismiss) { key: "dismiss"; width: 40px; height: 40px }
            }
        }
    }
}
"#;

const MENU_FIXTURE: &str = r#"@fret(1)
extern rtl: Bool
template Scene {
    col { width: 100vw; height: 100vh; direction: "ltr"; padding-top: 40px
        padding-left: max(0, $(env.vw) - 420)
        col { width: 120px
            menu { key: "root-menu"
                box @part(trigger) { key: "opener"; width: 120px; height: 30px }
                col @part(content) { key: "main-panel"; width: 120px; height: 110px
                    menu @part(entry) {
                        box @part(trigger) { key: "invoker"; width: 120px; height: 60px
                            direction: rtl ? "rtl" : "ltr"
                        }
                        box @part(content) { key: "submenu"; width: 100px; height: 45px
                            box @part(item) { key: "leaf"; width: 100px; height: 45px }
                        }
                    }
                    box @part(item) { key: "sibling"; width: 120px; height: 32px }
                }
            }
        }
    }
}
"#;

const CONTEXT_MENU_FIXTURE: &str = r#"@fret(1)
template Scene {
    col { width: 100%; height: 100%; padding: 32px
        context_menu {
            box @part(trigger) { key: "zone"; width: 220px; height: 48px }
            col @part(content) { key: "panel"; width: 100px; height: 40px
                box @part(item) { key: "item"; width: 100px; height: 40px }
            }
        }
    }
}
"#;

fn mount(source: &str, size: (f32, f32), store: DataStore) -> FretTester {
    let mut ui = FretTester::mount_with_store(
        parse_blueprint(source).expect("test fixture parses"),
        "Scene",
        size,
        CONTROL_TAGS,
        store,
    )
    .expect("test fixture mounts");
    ui.pump(Duration::ZERO).expect("initial frame");
    ui
}

fn node(ui: &FretTester, key: &str) -> NodeId {
    ui.tree.find_by_key(ui.root(), key).expect(key)
}

fn center(ui: &FretTester, node: NodeId) -> [f32; 2] {
    let bounds = ui.tree.visual_bounds(node).expect("laid-out test node");
    [
        bounds.x + bounds.width / 2.0,
        bounds.y + bounds.height / 2.0,
    ]
}

fn move_mouse(ui: &mut FretTester, point: [f32; 2]) -> InputResponse {
    let previous = ui
        .tree
        .pointer_position_in_for_device(ui.root(), InputDeviceId::DEFAULT, MOUSE)
        .unwrap_or(point);
    let delta = [point[0] - previous[0], point[1] - previous[1]];
    ui.dispatch(PointerPhase::Move(delta).at(MOUSE, point))
}

fn timer_wake(ui: &FretTester) -> WakeDemand {
    ui.base
        .surface_timer_wake_demand(&ui.tree, ui.root(), ui.tree.frame_monotonic_ns())
        .demand
}

#[test]
fn toast_timer_resumes_only_after_hover_focus_and_window_pause_causes_clear() {
    let mut ui = mount(TOAST_FIXTURE, (480.0, 320.0), DataStore::new());
    let deck = ui.base.control(node(&ui, "deck")).expect("toast viewport");
    let timeout = Duration::from_millis(240);
    let spent = Duration::from_millis(40);
    let remaining = timeout - spent;
    let toast = ui
        .base
        .push_toast(&mut ui.tree, deck, Toast::new("Timed", Some(timeout)))
        .expect("toast is admitted");
    let timer = |ui: &FretTester| {
        let presentation = ui
            .base
            .toast_presentations(deck)
            .next()
            .expect("toast remains present");
        assert_eq!(presentation.id, toast);
        presentation.timer
    };

    ui.pump(Duration::ZERO).expect("toast presentation frame");
    assert_eq!(timer(&ui), ToastTimer::Running(timeout));
    ui.pump(spent).expect("toast clock sample");
    assert_eq!(timer(&ui), ToastTimer::Running(remaining));

    let body = node(&ui, "body");
    let dismiss = node(&ui, "dismiss");
    let body_point = center(&ui, body);
    assert_eq!(move_mouse(&mut ui, body_point).target, Some(body));
    ui.pump(timeout).expect("hover alone pauses the countdown");
    assert_eq!(timer(&ui), ToastTimer::Paused(remaining));
    assert_eq!(timer_wake(&ui), WakeDemand::Parked);

    assert!(ui.tree.set_focus_in(ui.root(), dismiss));
    ui.pump(Duration::ZERO)
        .expect("hover and focus pause frame");
    assert_eq!(ui.tree.focused(), Some(dismiss));
    assert!(ui.tree.pointer_hovers(MOUSE, body));
    assert_eq!(timer(&ui), ToastTimer::Paused(remaining));

    ui.dispatch(InputEvent::WindowFocus(false));
    ui.pump(timeout).expect("blurred window pause frame");
    assert!(!ui.tree.window_has_focus(ui.root()));
    // Window blur retires pointer hover while retaining the focused toast control.
    assert!(!ui.tree.pointer_hovers(MOUSE, body));
    assert_eq!(ui.tree.focused(), Some(dismiss));
    assert_eq!(timer(&ui), ToastTimer::Suspended(remaining));
    assert_eq!(timer_wake(&ui), WakeDemand::Parked);

    ui.dispatch(InputEvent::WindowFocus(true));
    ui.pump(timeout)
        .expect("focus holds through window refocus");
    assert!(ui.tree.window_has_focus(ui.root()));
    assert_eq!(ui.tree.focused(), Some(dismiss));
    assert_eq!(timer(&ui), ToastTimer::Paused(remaining));
    assert_eq!(timer_wake(&ui), WakeDemand::Parked);

    ui.tree.clear_focus_for_seat(SeatId::PRIMARY);
    ui.pump(Duration::ZERO).expect("final focus pause clears");
    assert_eq!(timer(&ui), ToastTimer::Running(remaining));
    ui.pump(remaining - ONE_MS)
        .expect("resumed countdown before deadline");
    assert_eq!(timer(&ui), ToastTimer::Running(ONE_MS));
    ui.pump(ONE_MS).expect("resumed countdown deadline");
    assert!(ui.base.toast_presentations(deck).next().is_none());
}

#[test]
fn submenu_corridor_survives_live_rtl_change_and_placement_flip() {
    let mut store = DataStore::new();
    let rtl = store.path("rtl");
    assert!(store.set(rtl, false.into()));
    let mut ui = mount(MENU_FIXTURE, (640.0, 400.0), store);
    let opener = node(&ui, "opener");
    let parent = node(&ui, "main-panel");
    let invoker = node(&ui, "invoker");
    let submenu = node(&ui, "submenu");
    let leaf = node(&ui, "leaf");
    let surface = ui.root();
    let opener_point = center(&ui, opener);
    assert_eq!(move_mouse(&mut ui, opener_point).target, Some(opener));
    let press = ui.dispatch(PointerPhase::Down(PointerButton::Primary).at(MOUSE, opener_point));
    assert_eq!(press.target, Some(opener), "{press:?}");
    ui.dispatch(PointerPhase::Up(PointerButton::Primary).at(MOUSE, opener_point));
    ui.pump(FRAME).expect("parent menu frame");
    let parent_opening = ui
        .tree
        .layer_open_generation(parent)
        .expect("parent opened");
    assert_eq!(ui.tree.focused(), Some(invoker));

    // Keyboard owns the open presentation while pointer corridors are rebuilt.
    let stroke = KeyStroke::logical(KeyCode::Arrow(NavDirection::Right), Default::default());
    ui.dispatch(InputEvent::KeyDown {
        stroke: stroke.clone(),
        repeat: false,
    });
    ui.dispatch(InputEvent::KeyUp { stroke });
    ui.pump(FRAME).expect("submenu keyboard frame");
    let opening = ui
        .tree
        .layer_open_generation(submenu)
        .expect("submenu opened from LTR forward arrow");
    assert_eq!(ui.tree.focused(), Some(leaf));
    let mut layer = ui
        .tree
        .surface_layers(surface)
        .find(|layer| layer.root == submenu)
        .expect("submenu layer");
    assert_eq!(layer.parent_layer, Some(parent));
    // A visible gap makes the routed hover dependent on the safe corridor.
    layer.placement.as_mut().expect("submenu rule").gap = 64.0;
    assert!(ui.tree.update_open_layer(surface, layer).unwrap());
    ui.pump(Duration::ZERO).expect("submenu gap layout");
    let ltr_gap = aim_through_gap(&mut ui, invoker, submenu, PlacementSide::Right);

    ui.store
        .set_system_locale(Some("ar"), document_direction(Some("ar")));
    assert!(ui.store.set(rtl, true.into()));
    ui.pump(Duration::ZERO).expect("mid-session RTL frame");
    ui.pump(Duration::ZERO).expect("RTL placement frame");
    assert!(ui.tree.root_direction().is_rtl());
    assert_eq!(ui.tree.layer_open_generation(submenu), Some(opening));
    assert_ne!(move_mouse(&mut ui, ltr_gap).target, Some(invoker));
    aim_through_gap(&mut ui, invoker, submenu, PlacementSide::Left);

    // The narrower viewport exhausts space on the RTL preferred side.
    ui.set_viewport(ViewportMetrics::new([500.0, 400.0]));
    ui.pump(Duration::ZERO).expect("flipped placement frame");
    assert!(ui.tree.root_direction().is_rtl());
    let preferred = ui
        .tree
        .surface_layers(surface)
        .find(|layer| layer.root == submenu)
        .and_then(|layer| layer.placement)
        .expect("submenu placement rule");
    assert_eq!(preferred.side, PlacementSide::Left);
    aim_through_gap(&mut ui, invoker, submenu, PlacementSide::Right);

    let leaf_point = center(&ui, leaf);
    assert_eq!(move_mouse(&mut ui, leaf_point).target, Some(leaf));
    assert_eq!(ui.tree.layer_open_generation(parent), Some(parent_opening));
    assert_eq!(ui.tree.layer_open_generation(submenu), Some(opening));
    assert_eq!(ui.tree.focused(), Some(leaf));
}

#[track_caller]
fn aim_through_gap(
    ui: &mut FretTester,
    invoker: NodeId,
    submenu: NodeId,
    expected_side: PlacementSide,
) -> [f32; 2] {
    let placement = ui.tree.layer_placement(submenu).expect("submenu placed");
    assert_eq!(placement.side, expected_side);
    let anchor = ui.tree.visual_bounds(invoker).expect("submenu anchor");
    let popup = ui.tree.visual_bounds(submenu).expect("submenu bounds");
    let (edge, popup_edge, direction) = if expected_side == PlacementSide::Left {
        (anchor.x, popup.x + popup.width, -1.0)
    } else {
        (anchor.x + anchor.width, popup.x, 1.0)
    };
    assert!((popup_edge - edge) * direction > 0.0);
    let from = [edge - direction, anchor.y + anchor.height - 4.0];
    let gap = [edge.midpoint(popup_edge), anchor.y + 8.0];
    let surface = ui.root();
    assert_eq!(ui.tree.hit_test(surface, gap), None);
    assert_eq!(move_mouse(ui, from).target, Some(invoker));
    assert_eq!(move_mouse(ui, gap).target, Some(invoker));
    ui.pump(ONE_MS).expect("settled corridor hover frame");
    assert_eq!(ui.tree.pointer_hit_in(surface, MOUSE), Some(invoker));
    gap
}

#[test]
fn context_long_press_cancel_releases_capture_before_pointer_id_reuse() {
    let mut ui = mount(CONTEXT_MENU_FIXTURE, (480.0, 240.0), DataStore::new());
    let trigger = node(&ui, "zone");
    let panel = node(&ui, "panel");
    let item = node(&ui, "item");
    let [x, y] = center(&ui, trigger);
    let press = PointerPhase::Down(PointerButton::Primary);
    let hold = Duration::from_millis(500);
    let cancel_after = Duration::from_millis(200);
    let capture = |ui: &FretTester| ui.tree.pointer_capture(TOUCH).map(|capture| capture.target);

    assert_eq!(ui.dispatch(press.at(TOUCH, [x, y])).target, Some(trigger));
    assert_eq!(capture(&ui), Some(trigger));
    ui.pump(cancel_after)
        .expect("cancelled hold before deadline");
    assert!(ui.tree.layer_open_generation(panel).is_none());
    ui.dispatch(InputEvent::PointerCancel { id: TOUCH });
    assert_eq!(capture(&ui), None);
    ui.pump(Duration::ZERO).expect("cancel settlement frame");
    assert_eq!(timer_wake(&ui), WakeDemand::Parked);

    let fresh_point = [x + 32.0, y];
    assert_eq!(
        ui.dispatch(press.at(TOUCH, fresh_point)).target,
        Some(trigger)
    );
    assert_eq!(capture(&ui), Some(trigger));
    ui.pump(hold - cancel_after)
        .expect("reused pointer crosses the cancelled deadline");
    assert!(ui.tree.layer_open_generation(panel).is_none());
    assert_eq!(capture(&ui), Some(trigger));

    ui.pump(cancel_after - ONE_MS)
        .expect("reused pointer before deadline");
    assert!(ui.tree.layer_open_generation(panel).is_none());
    ui.pump(ONE_MS).expect("reused pointer long-press deadline");
    let opening = ui
        .tree
        .layer_open_generation(panel)
        .expect("fresh hold opened");
    assert_eq!(capture(&ui), None);
    assert_eq!(timer_wake(&ui), WakeDemand::Parked);
    assert_eq!(ui.tree.focused(), Some(item));
    assert_eq!(
        ui.tree
            .layer_placement(panel)
            .expect("context menu placed")
            .target,
        PlacementTarget::Point(fresh_point)
    );

    let item_point = center(&ui, item);
    assert_eq!(ui.tree.hit_test(ui.root(), item_point), Some(item));
    ui.dispatch(PointerPhase::Up(PointerButton::Primary).at(TOUCH, item_point));
    ui.pump(Duration::ZERO).expect("context menu release frame");
    assert_eq!(ui.tree.layer_open_generation(panel), Some(opening));
}
