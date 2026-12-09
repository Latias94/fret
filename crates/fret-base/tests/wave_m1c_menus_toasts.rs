use std::time::Duration;

use fret_base::{
    BaseRuntime, ControlEvent, ControlId, ControlInput, EditKey, Toast, ToastTimer, WriteOutcome,
};
use fret_core::{
    ActiveInputDevice, ChangeSource, DispatchOptions, InputEvent, InputResponse, InputRoutePolicy,
    KeyCode, KeyStroke, Modifiers, NodeId, PointerButton, PointerId, PseudoState, SeatId, UiAction,
    UiTree, UiValue, WakeDemand,
    behaviors::PlacementTarget,
    input::{GamepadAxis, InputDeviceId, PointerLockCursor},
    layout::{LayoutPass, ViewportMetrics},
};
use fret_data::{DataStore, parse_blueprint, patch::MountedBlueprint};

struct Scene {
    base: BaseRuntime,
    tree: UiTree,
    store: DataStore,
    mount: MountedBlueprint,
}

impl Scene {
    fn new(source: &str, values: &[(&str, UiValue)]) -> Self {
        let mut base = BaseRuntime::default();
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        for (name, value) in values {
            let path = store.path(name);
            assert!(store.set(path, value.clone()));
        }
        let mount = base
            .mount(
                &mut tree,
                &mut store,
                parse_blueprint(source).unwrap(),
                "Main",
                Default::default(),
            )
            .unwrap();
        let mut scene = Self {
            base,
            tree,
            store,
            mount,
        };
        scene.layout();
        scene
    }

    fn root(&self) -> NodeId {
        self.mount.root()
    }

    fn node(&self, key: &str) -> NodeId {
        self.mount
            .live_nodes()
            .find(|&node| self.tree.key(node) == Some(key))
            .unwrap_or_else(|| panic!("missing node {key}"))
    }

    fn control(&self, key: &str) -> ControlId {
        self.base.control(self.node(key)).unwrap()
    }

    fn value(&self, key: &str) -> &UiValue {
        self.base.state(self.control(key)).unwrap().accepted_value()
    }

    fn layout(&mut self) {
        self.tree
            .layout(LayoutPass::new(ViewportMetrics::new([480.0, 320.0])));
        self.base.sync_layout(&mut self.tree);
    }

    fn advance(&mut self, ms: u64) {
        let elapsed = Duration::from_millis(ms);
        let _ = self.tree.tick_animations(elapsed.as_secs_f32());
        let frame = self.base.frame_counter() + 1;
        self.base
            .advance(&mut self.tree, &mut self.store, frame, elapsed);
        self.layout();
    }

    fn send(&mut self, event: InputEvent) -> InputResponse {
        let root = self.root();
        self.base.dispatch(
            &mut self.tree,
            &mut self.store,
            root,
            event,
            DispatchOptions::default(),
        )
    }

    fn send_pointer(&mut self, device: InputDeviceId, event: InputEvent) {
        let root = self.root();
        self.base.dispatch_for_pointer(
            &mut self.tree,
            &mut self.store,
            root,
            event,
            DispatchOptions::default(),
            (Some(device), None),
        );
    }

    fn activate(&mut self, key: &str) -> EditKey {
        let target = self.node(key);
        let root = self.root();
        self.base
            .handle(
                &mut self.tree,
                &mut self.store,
                root,
                ControlInput {
                    target,
                    seat: SeatId::PRIMARY,
                    source: ChangeSource::Keyboard,
                    event: ControlEvent::Activate,
                },
            )
            .unwrap()
    }

    fn center(&self, key: &str) -> [f32; 2] {
        let bounds = self.tree.visual_bounds(self.node(key)).unwrap();
        [
            bounds.x + bounds.width / 2.0,
            bounds.y + bounds.height / 2.0,
        ]
    }

    fn hover(&mut self, key: &str) {
        self.send(mouse_move(self.center(key)));
    }

    fn open(&self, key: &str) -> bool {
        self.tree.layer_surface(self.node(key)) == Some(self.root())
            && !self
                .tree
                .pseudo_state(self.node(key))
                .contains(PseudoState::EXITING)
    }

    fn focus(&mut self, key: &str, seat: SeatId) {
        let (root, target) = (self.root(), self.node(key));
        assert!(self.tree.set_focus_for_seat(root, seat, target));
    }

    fn actions(&mut self) -> Vec<UiAction> {
        self.store
            .publish_frame(&mut self.tree, [])
            .unwrap()
            .into_actions()
            .collect()
    }

    fn request(&mut self, control: &str, proposed: UiValue) -> EditKey {
        let source_node = self.node(control);
        let actions = self.actions();
        actions
            .iter()
            .find_map(|action| match action {
                UiAction::Trigger {
                    source,
                    payload: Some(value),
                    ..
                } if *source == source_node && *value == proposed => {
                    self.base.edit_key_for_action(action)
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("missing request for {control} = {proposed:?}: {actions:?}"))
    }

    fn acknowledge(&mut self, key: EditKey, canonical: impl Into<UiValue>, revision: u64) -> bool {
        self.base.acknowledge_write(
            &mut self.tree,
            &mut self.store,
            key,
            WriteOutcome::Accepted {
                canonical: canonical.into(),
                revision,
            },
        )
    }
}

fn mouse_move(point: [f32; 2]) -> InputEvent {
    InputEvent::PointerMove {
        id: PointerId::Mouse,
        point,
        delta: [0.0; 2],
    }
}

fn primary_down(id: PointerId, point: [f32; 2]) -> InputEvent {
    InputEvent::PointerDown {
        id,
        point,
        button: PointerButton::Primary,
    }
}

fn primary_up(id: PointerId, point: [f32; 2]) -> InputEvent {
    InputEvent::PointerUp {
        id,
        point,
        button: PointerButton::Primary,
    }
}

fn axis(seat: SeatId, axis: GamepadAxis, value: f32) -> InputEvent {
    InputEvent::GamepadAxis { seat, axis, value }
}

fn cancel(seat: SeatId) -> InputEvent {
    InputEvent::Cancel {
        seat,
        device: ActiveInputDevice::Gamepad,
    }
}

const RADIAL: &str = r#"@fret(1)
template Main {
    box { width: 480px; height: 320px
        radial_menu { key: "wheel"; width: 200px; height: 160px
            box @part(item) { key: "east"; item-key: "east"; width: 30px; height: 20px }
            box @part(item) { key: "west"; item-key: "west"; width: 30px; height: 20px }
        }
    }
}
"#;

#[test]
fn radial_trigger_requires_a_press_for_the_same_axis_and_seat() {
    let mut ui = Scene::new(RADIAL, &[]);
    let seat = SeatId::PRIMARY;
    let other = SeatId(7);
    ui.focus("wheel", seat);
    ui.focus("wheel", other);
    ui.send(axis(seat, GamepadAxis::RightStickX, 1.0));
    ui.send(axis(other, GamepadAxis::RightStickX, 1.0));
    for (sample_seat, trigger, value) in [
        (seat, GamepadAxis::L2, 0.0),
        (seat, GamepadAxis::L2, 0.0),
        (seat, GamepadAxis::L2, 1.0),
        (seat, GamepadAxis::R2, 0.0),
        (other, GamepadAxis::L2, 0.0),
    ] {
        ui.send(axis(sample_seat, trigger, value));
        assert_eq!(
            ui.value("wheel"),
            &UiValue::Null,
            "{sample_seat:?} {trigger:?} {value}"
        );
    }
    ui.send(axis(seat, GamepadAxis::L2, 0.0));
    assert_eq!(ui.value("wheel").as_str(), Some("east"));
    ui.send(axis(seat, GamepadAxis::R2, 1.0));
    ui.send(axis(seat, GamepadAxis::RightStickX, -1.0));
    ui.send(axis(seat, GamepadAxis::L2, 0.0));
    assert_eq!(ui.value("wheel").as_str(), Some("east"));
    ui.send(axis(seat, GamepadAxis::R2, 0.0));
    assert_eq!(ui.value("wheel").as_str(), Some("west"));
}

#[test]
fn radial_drag_cancel_releases_the_secondary_seats_capture() {
    let mut ui = Scene::new(RADIAL, &[]);
    let seat = SeatId(7);
    let device = InputDeviceId(71);
    let pointer = PointerId::Mouse;
    let [x, y] = ui.center("wheel");
    let point = [x + 50.0, y];
    ui.tree.set_pointer_device_seat(device, seat);
    ui.send_pointer(device, primary_down(pointer, point));
    assert_eq!(
        ui.tree
            .pointer_capture_for_device(device, pointer)
            .unwrap()
            .target,
        ui.node("wheel")
    );
    assert!(
        ui.tree
            .pseudo_state(ui.node("east"))
            .contains(PseudoState::SELECTED)
    );

    ui.send(cancel(seat));
    assert!(
        ui.tree
            .pointer_capture_for_device(device, pointer)
            .is_none()
    );
    assert!(
        !ui.tree
            .pseudo_state(ui.node("east"))
            .contains(PseudoState::SELECTED)
    );
    ui.send_pointer(device, primary_up(pointer, point));
    assert_eq!(ui.value("wheel"), &UiValue::Null);
}

#[test]
fn radial_pointer_up_cannot_use_a_replacement_capture_token() {
    let mut ui = Scene::new(RADIAL, &[]);
    let pointer = PointerId::Mouse;
    let [x, y] = ui.center("wheel");
    let point = [x + 50.0, y];
    ui.send(primary_down(pointer, point));
    let capture = ui.tree.pointer_capture(pointer).unwrap();
    let token = ui
        .tree
        .controller_capture_token_for_device(InputDeviceId::DEFAULT, pointer)
        .unwrap();
    assert!(
        ui.tree
            .capture_controller_edit_pointer_with_cursor(capture, PointerLockCursor::Visible)
    );
    assert_ne!(
        ui.tree
            .controller_capture_token_for_device(InputDeviceId::DEFAULT, pointer),
        Some(token)
    );

    ui.send(primary_up(pointer, point));
    assert_eq!(ui.value("wheel"), &UiValue::Null);
    assert!(
        !ui.tree
            .pseudo_state(ui.node("east"))
            .contains(PseudoState::SELECTED)
    );
}

#[test]
fn radial_aim_and_trigger_press_do_not_survive_seat_reuse() {
    let mut ui = Scene::new(RADIAL, &[]);
    let seat = SeatId(7);
    ui.focus("wheel", seat);
    let root = ui.root();
    let wheel = ui.control("wheel");
    let east = ui.node("east");
    assert_eq!(
        ui.base
            .aim_radial_stick(&mut ui.tree, root, seat, wheel, [1.0, 0.0]),
        Some(east)
    );
    ui.send(axis(seat, GamepadAxis::L2, 1.0));
    ui.tree.retire_input_seat(seat);
    ui.focus("wheel", seat);
    assert_eq!(
        ui.base
            .aim_radial_stick(&mut ui.tree, root, seat, wheel, [0.0, 0.0]),
        None
    );
    ui.send(InputEvent::Confirm {
        seat,
        device: ActiveInputDevice::Gamepad,
    });
    assert_eq!(ui.value("wheel"), &UiValue::Null);
    assert_eq!(
        ui.base
            .aim_radial_stick(&mut ui.tree, root, seat, wheel, [1.0, 0.0]),
        Some(east)
    );
    ui.send(axis(seat, GamepadAxis::L2, 0.0));
    assert_eq!(ui.value("wheel"), &UiValue::Null);
}

#[test]
fn latest_submenu_dwell_replaces_the_pending_close_continuation() {
    let mut ui = Scene::new(
        r#"@fret(1)
extern a_open: Bool
action a_request(Bool)
template Main {
    box { width: 480px; height: 320px
        menu {
            box @part(trigger) { key: "root-trigger"; width: 100px; height: 30px }
            col @part(content) { key: "root-panel"; width: 120px; height: 120px
                menu @part(entry) { key: "a"; open: a_open
                    on open_change(open) => emit a_request(open)
                    box @part(trigger) { key: "a-trigger"; width: 120px; height: 30px }
                    box @part(content) { key: "a-panel"; width: 100px; height: 30px
                        box @part(item) { key: "a-item"; width: 100px; height: 30px }
                    }
                }
                menu @part(entry) {
                    box @part(trigger) { key: "b-trigger"; width: 120px; height: 30px }
                    box @part(content) { key: "b-panel"; width: 100px; height: 30px }
                }
                menu @part(entry) {
                    box @part(trigger) { key: "c-trigger"; width: 120px; height: 30px }
                    box @part(content) { key: "c-panel"; width: 100px; height: 30px
                        box @part(item) { key: "c-item"; width: 100px; height: 30px }
                    }
                }
            }
        }
    }
}
"#,
        &[("a_open", UiValue::Bool(false))],
    );
    ui.activate("root-trigger");
    ui.layout();
    ui.activate("a-trigger");
    let open = ui.request("a", true.into());
    assert!(ui.acknowledge(open, true, 1));
    ui.layout();
    assert!(ui.open("a-panel"));

    ui.hover("b-trigger");
    ui.advance(200);
    let close = ui.request("a", false.into());
    ui.hover("c-trigger");
    ui.advance(200);
    assert!(ui.open("a-panel"));
    assert!(!ui.open("b-panel") && !ui.open("c-panel"));
    assert!(ui.actions().is_empty());

    assert!(ui.acknowledge(close, false, 2));
    assert!(!ui.open("a-panel") && !ui.open("b-panel"));
    assert!(ui.open("c-panel"));
    assert_eq!(ui.tree.focused(), Some(ui.node("c-item")));
}

const MENU_BAR: &str = r#"@fret(1)
extern b_open: Bool
action b_request(Bool)
template Main {
    col { width: 480px; height: 320px
        menu_bar { height: 32px
            menu @part(entry) {
                box @part(trigger) { key: "a-trigger"; width: 80px; height: 32px }
                box @part(content) { key: "a-panel"; width: 160px; height: 60px
                    box @part(item) { width: 100px; height: 30px }
                }
            }
            menu @part(entry) { key: "b"
                box @part(trigger) { key: "b-trigger"; width: 80px; height: 32px }
                box @part(content) { key: "b-panel"; width: 100px; height: 60px
                    box @part(item) { key: "b-item"; width: 100px; height: 30px }
                }
            }
        }
    }
}
"#;

#[test]
fn menubar_hover_open_receipt_is_stale_after_pointer_leave() {
    let source = MENU_BAR.replace(
        "key: \"b\"",
        "key: \"b\"; open: b_open; on open_change(open) => emit b_request(open)",
    );
    let mut ui = Scene::new(&source, &[("b_open", false.into())]);
    ui.activate("a-trigger");
    ui.layout();
    ui.hover("b-trigger");
    let open = ui.request("b", true.into());
    assert!(!ui.open("b-panel"));

    ui.send(InputEvent::PointerLeave {
        id: PointerId::Mouse,
    });
    let focus = ui.tree.focused();
    assert!(!ui.acknowledge(open, true, 1));
    assert!(!ui.open("b-panel"));
    assert_eq!(ui.tree.focused(), focus);
}

#[test]
fn settled_menubar_corridor_switches_using_the_original_hit_filter() {
    for reject_sibling in [false, true] {
        let mut ui = Scene::new(MENU_BAR, &[]);
        ui.activate("a-trigger");
        ui.layout();
        let sibling = ui.node("b-trigger");
        let bounds = ui.tree.visual_bounds(sibling).unwrap();
        let from = [bounds.x - 8.0, bounds.y + bounds.height - 9.0];
        let rest = [bounds.x + 2.0, bounds.y + bounds.height - 1.0];
        let filter = |node, _| !reject_sibling || node != sibling;
        let root = ui.root();
        for point in [from, rest] {
            ui.base.dispatch(
                &mut ui.tree,
                &mut ui.store,
                root,
                mouse_move(point),
                DispatchOptions {
                    hit_filter: Some(&filter),
                    ..Default::default()
                },
            );
        }
        assert_eq!(
            ui.tree.pointer_hit_in(root, PointerId::Mouse),
            Some(ui.node("a-trigger")),
            "pointer should be in the corridor"
        );
        assert!(ui.open("a-panel") && !ui.open("b-panel"));
        ui.advance(400);
        assert_eq!(ui.open("a-panel"), reject_sibling);
        assert_eq!(ui.open("b-panel"), !reject_sibling);
    }
}

const CONTEXT: &str = r#"@fret(1)
action chosen()
template Main {
    col { width: 480px; height: 320px
        text &alpha_caption { key: "alpha-caption"; value: "Alpha" }
        text &beta_caption { key: "beta-caption"; value: "Beta" }
        context_menu {
            box @part(trigger) { key: "target"; width: 180px; height: 32px }
            col @part(content) { key: "panel"; width: 100px; height: 60px
                menu_item @part(entry) { key: "alpha"; aria-label: "Alpha"; height: 30px
                    on select => emit chosen()
                }
                menu_item @part(entry) { key: "beta"; aria-label: "Beta"; height: 30px }
            }
        }
    }
}
"#;

fn right_click(ui: &mut Scene, point: [f32; 2]) {
    let id = PointerId::Mouse;
    let button = PointerButton::Secondary;
    ui.send(InputEvent::PointerDown { id, button, point });
    ui.send(InputEvent::PointerUp { id, button, point });
    ui.layout();
}

#[test]
fn context_menu_reposition_starts_a_fresh_typeahead_session() {
    let mut ui = Scene::new(CONTEXT, &[]);
    let [x, y] = ui.center("target");
    right_click(&mut ui, [x + 65.0, y]);
    ui.send(InputEvent::TextCommit("b".into()));
    assert_eq!(ui.tree.focused(), Some(ui.node("beta")));

    let point = [x - 65.0, y];
    right_click(&mut ui, point);
    assert_eq!(
        ui.tree
            .surface_layers(ui.root())
            .next()
            .unwrap()
            .placement_target,
        Some(PlacementTarget::Point(point))
    );
    assert_eq!(ui.tree.focused(), Some(ui.node("alpha")));
    let stroke = KeyStroke::logical(KeyCode::Space, Modifiers::default());
    ui.send(InputEvent::KeyDown {
        stroke: stroke.clone(),
        repeat: false,
    });
    ui.send(InputEvent::KeyUp { stroke });
    assert!(ui.actions().iter().any(
        |action| matches!(action, UiAction::Trigger { source, .. } if *source == ui.node("alpha"))
    ));
    assert!(!ui.open("panel"));
}

#[test]
fn menu_typeahead_matches_labelled_by_caption_text() {
    let source = CONTEXT
        .replace("aria-label: \"Alpha\"", "labelled-by: \"#alpha_caption\"")
        .replace(
            "aria-label: \"Beta\"",
            "aria-label: \"Fallback\"; labelled-by: \"#beta_caption\"",
        );
    let mut ui = Scene::new(&source, &[]);
    let point = ui.center("target");
    right_click(&mut ui, point);
    assert_eq!(ui.tree.focused(), Some(ui.node("alpha")));
    assert_eq!(
        ui.tree.semantic_node(ui.node("beta")).unwrap().labelled_by,
        Some(ui.node("beta-caption"))
    );
    ui.send(InputEvent::TextCommit("b".into()));
    assert_eq!(ui.tree.focused(), Some(ui.node("beta")));
}

const TOASTS: &str = r#"@fret(1)
template Main {
    col { width: 480px; height: 320px
        toast_viewport { key: "deck"; width: 140px; visible-count: 1; swipe-motion: true
            row @part(item) { key: "slot"; width: 140px; height: 40px
                box { key: "body"; width: 100px; height: 40px }
                box @part(toast-dismiss) { key: "close"; width: 40px; height: 40px }
            }
        }
    }
}
"#;

#[test]
fn toast_expiring_during_pointer_up_does_not_dismiss_the_recycled_slot() {
    let mut ui = Scene::new(TOASTS, &[]);
    let deck = ui.control("deck");
    let first = ui
        .base
        .push_toast(
            &mut ui.tree,
            deck,
            Toast::new("A", Some(Duration::from_millis(100))),
        )
        .unwrap();
    let next = ui
        .base
        .push_toast(&mut ui.tree, deck, Toast::new("B", None))
        .unwrap();
    ui.layout();
    ui.base.sample_timer_time(&ui.tree, 0);
    let slot = ui.node("slot");
    let close = ui.node("close");
    let point = ui.center("close");
    let touch = PointerId::Touch(1);
    ui.send(primary_down(touch, point));
    assert_eq!(ui.tree.pointer_capture(touch).unwrap().target, close);
    ui.tree.clear_focus_for_seat(SeatId::PRIMARY);
    ui.layout();
    assert_eq!(
        ui.base.toast_presentations(deck).next().unwrap().timer,
        ToastTimer::Running(Duration::from_millis(100))
    );
    ui.base.sample_timer_time(&ui.tree, 100_000_000);
    assert_eq!(ui.base.toast_presentations(deck).next().unwrap().id, first);

    ui.send(primary_up(touch, point));
    assert_eq!(
        ui.base
            .toast_presentations(deck)
            .map(|entry| (entry.id, entry.node))
            .collect::<Vec<_>>(),
        [(next, Some(slot))]
    );
    assert!(ui.actions().is_empty());
    ui.layout();
    ui.send(primary_down(touch, point));
    ui.send(primary_up(touch, point));
    assert_eq!(ui.base.toast_presentations(deck).count(), 0);
}

#[test]
fn toast_capture_revocation_clears_swipe_projection_and_resumes_timer() {
    let mut ui = Scene::new(TOASTS, &[]);
    let deck = ui.control("deck");
    ui.base
        .push_toast(
            &mut ui.tree,
            deck,
            Toast::new("A", Some(Duration::from_millis(100))),
        )
        .unwrap();
    ui.layout();
    let slot = ui.node("slot");
    let touch = PointerId::Touch(1);
    let [x, y] = ui.center("body");
    ui.send(primary_down(touch, [x, y]));
    ui.send(InputEvent::PointerMove {
        id: touch,
        point: [x + 26.0, y],
        delta: [26.0, 0.0],
    });
    assert_eq!(ui.tree.pointer_capture(touch).unwrap().target, slot);
    assert_eq!(ui.tree.state_attr(slot, "data-swipe-offset"), Some("26"));
    assert_eq!(
        ui.base.toast_presentations(deck).next().unwrap().timer,
        ToastTimer::Paused(Duration::from_millis(100))
    );

    assert!(
        ui.tree
            .set_active_stack_scope(ui.node("deck"), Some(InputRoutePolicy::EngineOnly))
            .is_some()
    );
    assert!(ui.tree.pointer_capture(touch).is_none());
    ui.layout();
    assert_eq!(ui.tree.state_attr(slot, "data-swipe-offset"), None);
    assert_eq!(
        ui.base.toast_presentations(deck).next().unwrap().timer,
        ToastTimer::Running(Duration::from_millis(100))
    );
    ui.advance(100);
    assert_eq!(ui.base.toast_presentations(deck).count(), 0);
}

const CAROUSEL: &str = r#"@fret(1)
extern page_number: Int
action requested(Value?)
action cancelled()
template Main {
    col { width: 480px; height: 320px
        carousel { key: "carousel"; width: 180px; wrap: true; autoplay: 100
            box @part(slide) { key: "first"; width: 180px; height: 60px }
            box @part(slide) { width: 180px; height: 60px }
            box @part(slide) { width: 180px; height: 60px }
            box @part(next) { key: "next"; width: 40px; height: 20px
                on cancel => emit cancelled()
            }
        }
    }
}
"#;

fn start_carousel_swipe(ui: &mut Scene, pointer: PointerId) -> [f32; 2] {
    let [x, y] = ui.center("first");
    let end = [x - 45.0, y];
    ui.send(primary_down(pointer, [x, y]));
    ui.send(InputEvent::PointerMove {
        id: pointer,
        point: end,
        delta: [-45.0, 0.0],
    });
    assert_eq!(
        ui.tree.pointer_capture(pointer).unwrap().target,
        ui.node("carousel")
    );
    end
}

#[test]
fn carousel_window_blur_retires_a_swipe_and_autoplay_resumes() {
    let mut ui = Scene::new(CAROUSEL, &[]);
    let touch = PointerId::Touch(1);
    start_carousel_swipe(&mut ui, touch);
    assert_eq!(
        ui.tree.state_attr(ui.node("carousel"), "data-autoplay"),
        Some("paused")
    );
    ui.send(InputEvent::WindowFocus(false));
    assert!(ui.tree.pointer_capture(touch).is_none());
    ui.send(InputEvent::WindowFocus(true));
    assert_eq!(
        ui.tree.state_attr(ui.node("carousel"), "data-autoplay"),
        Some("running")
    );
    ui.advance(100);
    assert_eq!(ui.value("carousel").as_i64(), Some(2));
}

#[test]
fn carousel_cancel_from_another_seat_leaves_the_swipe_owned() {
    let mut ui = Scene::new(CAROUSEL, &[]);
    let touch = PointerId::Touch(1);
    let end = start_carousel_swipe(&mut ui, touch);
    let other = SeatId(7);
    ui.focus("next", other);
    assert!(ui.send(cancel(other)).consumed);
    assert_eq!(
        ui.tree.pointer_capture(touch).unwrap().target,
        ui.node("carousel")
    );
    ui.send(primary_up(touch, end));
    assert_eq!(ui.value("carousel").as_i64(), Some(2));
}

#[test]
fn controlled_carousel_autoplay_gives_the_accepted_page_a_full_interval() {
    let source = CAROUSEL.replace(
        "autoplay: 100",
        "autoplay: 100; page: page_number; on change(value) => emit requested(value)",
    );
    let mut ui = Scene::new(&source, &[("page_number", 1_i64.into())]);
    ui.base.sample_timer_time(&ui.tree, 0);
    ui.base.sample_timer_time(&ui.tree, 100_000_000);
    ui.advance(100);
    let next = ui.request("carousel", 2_i64.into());
    assert_eq!(ui.value("carousel").as_i64(), Some(1));
    assert_eq!(
        ui.base
            .surface_timer_wake_demand(&ui.tree, ui.root(), 100_000_000)
            .demand,
        WakeDemand::Parked
    );

    ui.base.sample_timer_time(&ui.tree, 185_000_000);
    assert!(ui.acknowledge(next, 2_i64, 1));
    assert_eq!(ui.value("carousel").as_i64(), Some(2));
    assert_eq!(
        ui.base
            .surface_timer_wake_demand(&ui.tree, ui.root(), 185_000_000)
            .demand,
        WakeDemand::OneShotDeadline {
            deadline_ns: 285_000_000
        }
    );
    ui.base.sample_timer_time(&ui.tree, 284_000_000);
    ui.advance(99);
    assert!(ui.actions().is_empty());
    ui.base.sample_timer_time(&ui.tree, 285_000_000);
    ui.advance(1);
    ui.request("carousel", 3_i64.into());
}
