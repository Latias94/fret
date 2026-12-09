//! Behavioral conformance for the shipped HUD touch and local-modal recipes.

use std::time::Duration;

use fret_base::CONTROL_TAGS;
use fret_core::{
    ActiveInputDevice, GestureAdmissionError, GestureCollector, GestureId, InputDeviceId,
    InputEvent, InputResponse, NavDirection, NodeId, OwnerStamp, PointerButton, PointerId,
    PseudoState, SeatId, UiAction,
    behaviors::Interaction,
    input::{PointerDispatchOptions, PointerPhase},
    layout::ViewportMetrics,
};
use fret_data::{
    DataStore, SurfaceEnvironment,
    asset::{
        AssetBytes, AssetUri, CompositeAssetProvider, LoadOutcome, MemoryAssetProvider,
        load_blueprint,
    },
    patch::{EnvironmentScope, MountOptions},
};
use fret_game::touch::VirtualStick;
use fret_test::{FretTester, assert_retained_topology};
use fret_tooling::oracle::{
    ModalExitProbe, OracleVerdict, inspect_overlay_tail_reachability, inspect_stale_modal_backdrop,
};
use fret_ui_assets::BuiltinAssetProvider;

const SIZE: (f32, f32) = (640.0, 320.0);
const P1: SeatId = SeatId::PRIMARY;
const P2: SeatId = SeatId(2);
const TOUCHSCREEN: InputDeviceId = InputDeviceId(17);
const STICK: PointerId = PointerId::Touch(1);
const FIRST_BUTTON_TOUCH: PointerId = PointerId::Touch(2);
const SECOND_BUTTON_TOUCH: PointerId = PointerId::Touch(3);
const DOWN: PointerPhase = PointerPhase::Down(PointerButton::Primary);
const UP: PointerPhase = PointerPhase::Up(PointerButton::Primary);

fn mount(source: &'static str, store: DataStore, options: MountOptions) -> FretTester {
    let uri = AssetUri::new("scene.fret").unwrap();
    let mut main = MemoryAssetProvider::default();
    main.insert(uri.as_str(), AssetBytes::Static(source.as_bytes()))
        .unwrap();
    let mut assets = CompositeAssetProvider::new(main, BuiltinAssetProvider::new()).unwrap();
    let LoadOutcome::Ready(blueprint) = load_blueprint(&mut assets, &uri).unwrap() else {
        panic!("HUD fixture assets are available");
    };
    let mut ui =
        FretTester::mount_with_options(blueprint, "Scene", SIZE, CONTROL_TAGS, store, options)
            .unwrap();
    present(&mut ui);
    ui
}

fn present(ui: &mut FretTester) {
    ui.pump(Duration::from_millis(16)).unwrap();
}

fn node(ui: &FretTester, key: &str) -> NodeId {
    ui.tree.find_by_key(ui.root(), key).expect(key)
}

fn point(ui: &FretTester, node: NodeId) -> [f32; 2] {
    let bounds = ui.tree.visual_bounds(node).unwrap();
    [
        bounds.x + bounds.width * 0.5,
        bounds.y + bounds.height * 0.5,
    ]
}

fn touch<'a>(
    ui: &mut FretTester,
    event: InputEvent,
    collect: Option<&'a mut fret_core::input::GestureCollection<'a>>,
) -> InputResponse {
    let root = ui.root();
    let snapshot =
        ui.base
            .capture_input_for_device(&ui.tree, &event, Default::default(), TOUCHSCREEN);
    let mut response = ui.tree.dispatch_with_pointer_options(
        root,
        event.clone(),
        Default::default(),
        PointerDispatchOptions {
            device: Some(TOUCHSCREEN),
            collect_gestures: collect,
        },
    );
    ui.base.route_input(
        &mut ui.tree,
        &mut ui.store,
        root,
        &event,
        snapshot,
        &mut response,
    );
    response
}

fn start_stick(
    ui: &mut FretTester,
    stick: &mut VirtualStick,
    owner: OwnerStamp,
    at: [f32; 2],
) -> GestureId {
    let mut admitted = None;
    let mut collect = |press: &mut GestureCollector<'_>| {
        assert_eq!(press.target(), owner.node);
        stick.register_candidate(press, owner, 1).unwrap();
        admitted = Some(press.gesture());
    };
    assert_eq!(
        touch(ui, DOWN.at(STICK, at), Some(&mut collect)).target,
        Some(owner.node)
    );
    let gesture = admitted.expect("stick candidate collected");
    let begin = ui
        .tree
        .gesture_arena()
        .last_sample(gesture)
        .expect("stick won immediately");
    assert!(stick.handle_gesture(STICK, begin, at));
    gesture
}

fn publish_stick(ui: &mut FretTester, stick: &VirtualStick) {
    let x = ui.store.path("stick_x");
    let y = ui.store.path("stick_y");
    let sprinting = ui.store.path("sprinting");
    let [dx, dy] = stick.movement();
    let _ = ui.store.set(x, f64::from(dx).into());
    let _ = ui.store.set(y, f64::from(dy).into());
    let _ = ui.store.set(sprinting, stick.sprinting().into());
    present(ui);
}

#[test]
fn touch_controls_preserve_stick_ownership_and_release_button_once() {
    let mut store = DataStore::new();
    for (name, value) in [
        ("stick_x", 0.0.into()),
        ("stick_y", 0.0.into()),
        ("sprinting", false.into()),
    ] {
        let path = store.path(name);
        assert!(store.set(path, value));
    }
    let mut ui = mount(
        r#"@fret(1)
import { TouchControls } from "@fret-ui/hud/touch_controls.fret"
extern stick_x: Number
extern stick_y: Number
extern sprinting: Bool
action activate(RowKey)
template Scene {
    TouchControls(stick_x: stick_x, stick_y: stick_y, sprinting: sprinting,
        actions: [{ id: "jump", label: "Jump" }]) {
        on activate(id) => emit activate(id)
    }
}
"#,
        store,
        MountOptions::default(),
    );
    ui.tree.set_pointer_device_seat(TOUCHSCREEN, P2);
    let stick_node = node(&ui, "hud-touch-stick");
    let trigger = ui
        .base
        .state(ui.base.control(node(&ui, "jump")).unwrap())
        .unwrap()
        .part(fret_base::PartId("trigger"))
        .unwrap();
    let thumb = ui.tree.children(stick_node)[0];
    let start = point(&ui, stick_node);
    let jump = point(&ui, trigger);
    let neutral = point(&ui, thumb);
    let owner = OwnerStamp {
        node: stick_node,
        occupant: ui.tree.occupant_epoch(stick_node).unwrap(),
        registration_gen: 0,
    };
    let mut stick = VirtualStick::new(52.0, 0.1, 0.8).unwrap();
    let gesture = start_stick(&mut ui, &mut stick, owner, start);

    let mut compete = |press: &mut GestureCollector<'_>| {
        assert_eq!(press.target(), stick_node);
        assert!(matches!(
            stick.register_candidate(press, owner, 1),
            Err(GestureAdmissionError::Unavailable)
        ));
    };
    touch(
        &mut ui,
        DOWN.at(FIRST_BUTTON_TOUCH, start),
        Some(&mut compete),
    );
    touch(
        &mut ui,
        InputEvent::PointerCancel {
            id: FIRST_BUTTON_TOUCH,
        },
        None,
    );
    assert_eq!(stick.active_pointer(), Some(STICK));

    let right = [start[0] + 60.0, start[1]];
    touch(
        &mut ui,
        PointerPhase::Move([60.0, 0.0]).at(STICK, right),
        None,
    );
    let update = ui.tree.gesture_arena().last_sample(gesture).unwrap();
    assert!(stick.handle_gesture(STICK, update, right));
    assert_eq!(stick.movement(), [1.0, 0.0]);
    assert!(stick.sprinting());
    publish_stick(&mut ui, &stick);
    assert!(point(&ui, thumb)[0] > neutral[0] + 16.0);

    touch(&mut ui, DOWN.at(SECOND_BUTTON_TOUCH, jump), None);
    assert!(
        ui.take_output().actions.is_empty(),
        "touch-down must not activate the button"
    );
    touch(&mut ui, UP.at(SECOND_BUTTON_TOUCH, jump), None);
    let actions = ui.take_output().actions;
    assert!(
        matches!(actions.as_slice(), [UiAction::Trigger { action, seat, payload: Some(value), .. }]
        if *seat == P2 && value.as_str() == Some("jump") && ui.store.action_interner().resolve(*action) == Some("activate")),
        "{actions:?}"
    );
    assert_eq!(stick.active_pointer(), Some(STICK));
    assert!(!ui.tree.pseudo_state(trigger).contains(PseudoState::ACTIVE));

    touch(&mut ui, InputEvent::PointerCancel { id: STICK }, None);
    assert!(
        ui.tree
            .gesture_arena()
            .sequence(gesture)
            .is_some_and(|seq| seq.phase == fret_core::SequencePhase::Cancelled)
    );
    assert!(
        ui.tree
            .pointer_capture_for_device(TOUCHSCREEN, STICK)
            .is_none()
    );
    assert!(stick.cancel(STICK));
    publish_stick(&mut ui, &stick);
    assert_eq!(stick.movement(), [0.0; 2]);
    assert!(!stick.sprinting());
    assert_eq!(point(&ui, thumb), neutral);

    assert_ne!(start_stick(&mut ui, &mut stick, owner, start), gesture);
    touch(&mut ui, DOWN.at(SECOND_BUTTON_TOUCH, jump), None);
    let stamp = ui.tree.seat_stamp(P2);
    // A disconnect cancels the contacts owned by the retiring physical device.
    for id in [STICK, SECOND_BUTTON_TOUCH] {
        touch(&mut ui, InputEvent::PointerCancel { id }, None);
        assert!(
            ui.tree
                .pointer_capture_for_device(TOUCHSCREEN, id)
                .is_none()
        );
    }
    assert!(stick.cancel(STICK));
    ui.tree.retire_input_seat(P2);
    assert!(!ui.tree.is_seat_stamp_live(stamp));
    assert_eq!(ui.tree.focused_for_seat(P2), None);
    ui.tree.set_pointer_device_seat(TOUCHSCREEN, P2);
    touch(&mut ui, UP.at(SECOND_BUTTON_TOUCH, jump), None);
    publish_stick(&mut ui, &stick);
    assert!(
        ui.take_output().actions.is_empty(),
        "retired touch must not activate on release"
    );
    assert_eq!(point(&ui, thumb), neutral);
    assert_retained_topology(&ui.tree);
}

#[test]
fn seat_modal_host_traps_only_its_pane_and_exposes_the_tail_at_double_text_size() {
    let mut store = DataStore::new();
    let open = store.path("shown");
    assert!(store.set(open, false.into()));
    let viewport = ViewportMetrics::new(SIZE.into());
    let scaled = SurfaceEnvironment::new(viewport, 1.0, 1.0).with_font_scale(2.0);
    let mut ui = mount(
        r#"@fret(1)
import { SeatModalHost } from "@fret-ui/hud/seat_modal_host.fret"
extern shown: Bool
state choices: List<String> = ["Audio", "Video", "Controls", "Network", "Accessibility", "Privacy", "Language", "Resume"]
action peer_pressed()
template Scene {
    row { width: 100%; height: 100%
        SeatModalHost(open: shown, title: "Player one paused") @input-seat(player_one) {
            root { width: 50% }
            slot content {
                button { key: "opener"; value: "Pause"; height: 40px; width: 100px }
            }
            slot modal {
                for choice in (choices) key (choice) {
                    button { key: choice; value: choice; font-size: 1rem; min-height: 2rem; flex-shrink: 0 }
                }
            }
        }
        col @input-seat(player_two) { width: 50%
            button { key: "peer_a"; value: "Move"; height: 40px }
            base_button {
                on press => emit peer_pressed()
                button @part(trigger) { key: "peer_b"; value: "Jump"; height: 40px }
            }
        }
    }
}
"#,
        store,
        MountOptions {
            environment: EnvironmentScope::Initial(scaled),
            input_roles: vec![("player_one".into(), P1), ("player_two".into(), P2)],
            ..Default::default()
        },
    );
    ui.set_viewport(scaled.viewport);
    present(&mut ui);
    let root = ui.root();
    let opener = node(&ui, "opener");
    let first = node(&ui, "peer_a");
    let peer = node(&ui, "peer_b");
    assert!(ui.tree.set_focus_for_seat(root, P1, opener));
    assert!(ui.tree.set_focus_for_seat(root, P2, first));
    assert!(ui.store.set(open, true.into()));
    present(&mut ui);
    let modal = node(&ui, "hud-seat-modal");
    let scroller = ui.tree.parent(node(&ui, "Resume")).unwrap();
    let last = node(&ui, "Resume");
    let generation = ui
        .tree
        .layer_open_generation(modal)
        .expect("local modal open");
    assert!(
        !ui.tree
            .can_interact_for_seat(root, P1, opener, Interaction::Focus)
    );
    assert_eq!(ui.tree.focused_for_seat(P2), Some(first));
    assert!(
        ui.tree
            .pointer_modal_shield_at(root, point(&ui, peer))
            .is_none()
    );
    ui.dispatch(InputEvent::Navigate {
        direction: NavDirection::Down,
        device: ActiveInputDevice::Gamepad,
        seat: P2,
    });
    assert_eq!(ui.tree.focused_for_seat(P2), Some(peer));
    ui.dispatch(InputEvent::Confirm {
        device: ActiveInputDevice::Gamepad,
        seat: P2,
    });
    assert!(
        matches!(ui.take_output().actions.as_slice(), [UiAction::Trigger { action, seat, .. }]
        if *seat == P2 && ui.store.action_interner().resolve(*action) == Some("peer_pressed"))
    );
    ui.dispatch(InputEvent::Cancel {
        device: ActiveInputDevice::Gamepad,
        seat: P2,
    });
    assert_eq!(ui.tree.layer_open_generation(modal), Some(generation));
    assert_eq!(ui.tree.focused_for_seat(P2), Some(peer));

    let viewport = fret_render::Rect::new(0.0, 0.0, SIZE.0, SIZE.1);
    assert!(
        ui.tree.scroll_limit(scroller)[1] > 1.0,
        "2× text must exercise scrolling"
    );
    assert_eq!(
        inspect_overlay_tail_reachability(&ui.tree, viewport, scroller, last).verdict,
        OracleVerdict::Fail
    );
    let center = point(&ui, scroller);
    ui.dispatch(InputEvent::Wheel {
        id: PointerId::Mouse,
        point: center,
        delta: [0.0, 1000.0],
        modifiers: Default::default(),
    });
    ui.pump_until_settled().unwrap();
    let reachability = inspect_overlay_tail_reachability(&ui.tree, viewport, scroller, last);
    assert_eq!(
        reachability.verdict,
        OracleVerdict::Pass,
        "{reachability:?}"
    );
    assert!(ui.tree.set_focus_for_seat(root, P1, last));
    assert_eq!(ui.tree.focused_for_seat(P2), Some(peer));

    assert!(ui.store.set(open, false.into()));
    present(&mut ui);
    assert_eq!(ui.tree.layer_open_generation(modal), None);
    assert_eq!(ui.tree.focused_for_seat(P1), Some(opener));
    assert_eq!(ui.tree.focused_for_seat(P2), Some(peer));
    let verdict = inspect_stale_modal_backdrop(
        &ui.tree,
        root,
        modal,
        ModalExitProbe {
            seat: P1,
            target: opener,
            point: point(&ui, opener),
        },
    );
    assert_eq!(verdict.verdict, OracleVerdict::Pass, "{verdict:?}");
    assert_retained_topology(&ui.tree);
}
