use std::time::Duration;

use fret_base::{BaseRuntime, EditKey, FrameClockSample, Toast, ToastId, ToastTimer, WriteOutcome};
use fret_core::{
    InputEvent, InputResponse, KeyCode, KeyStroke, Modifiers, NodeId, PointerButton, PointerId,
    PseudoState, SeatId, UiAction, UiTree, WakeDemand,
    behaviors::{FocusScope, Interaction, PlacementSide, PlacementTarget},
    input::{InputDeviceId, NavDirection, PointerCapture, PointerLockCursor, SafeCorridor},
    layout::{Display, LayoutDirection, LayoutPass, ViewportMetrics},
    semantics::SemanticsFlags,
};
use fret_data::{DataStore, UiValue, parse_blueprint, patch::MountedBlueprint};
use fret_render::Rect;

const MOUSE_A: InputDeviceId = InputDeviceId(41);
const MOUSE_B: InputDeviceId = InputDeviceId(42);
const SECONDARY: SeatId = SeatId(2);

struct Scene {
    base: BaseRuntime,
    tree: UiTree,
    store: DataStore,
    mount: MountedBlueprint,
}

impl Scene {
    fn new(source: &str, values: &[(&str, UiValue)]) -> Self {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let mut base = BaseRuntime::default();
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
        self.tree
            .find_by_key(self.root(), key)
            .unwrap_or_else(|| panic!("missing node {key}"))
    }

    fn bounds(&self, key: &str) -> Rect {
        self.tree.visual_bounds(self.node(key)).unwrap()
    }

    fn point(&self, key: &str) -> [f32; 2] {
        let bounds = self.bounds(key);
        [
            bounds.x + bounds.width / 2.0,
            bounds.y + bounds.height / 2.0,
        ]
    }

    fn layout(&mut self) {
        let pass = || LayoutPass::new(ViewportMetrics::new([640.0, 400.0]));
        self.tree.layout(pass());
        self.base.sync_layout(&mut self.tree);
        self.tree.layout(pass());
    }

    fn set(&mut self, name: &str, value: impl Into<UiValue>) {
        let path = self.store.path(name);
        assert!(self.store.set(path, value.into()));
        self.base
            .flush(&mut self.tree, &mut self.store, &mut self.mount)
            .unwrap();
        self.layout();
    }

    fn send(&mut self, device: InputDeviceId, event: InputEvent) -> InputResponse {
        let root = self.root();
        self.base.dispatch_for_pointer(
            &mut self.tree,
            &mut self.store,
            root,
            event,
            Default::default(),
            (Some(device), None),
        )
    }

    fn motion(&mut self, device: InputDeviceId, id: PointerId, point: [f32; 2]) -> InputResponse {
        self.send(
            device,
            InputEvent::PointerMove {
                id,
                point,
                delta: [0.0; 2],
            },
        )
    }

    fn click(&mut self, device: InputDeviceId, button: PointerButton, point: [f32; 2]) {
        self.send(
            device,
            InputEvent::PointerDown {
                id: PointerId::Mouse,
                point,
                button,
            },
        );
        self.send(
            device,
            InputEvent::PointerUp {
                id: PointerId::Mouse,
                point,
                button,
            },
        );
        self.layout();
    }

    fn key(&mut self, key: KeyCode, shift: bool) {
        let stroke = KeyStroke::logical(
            key,
            Modifiers {
                shift,
                ..Default::default()
            },
        );
        let root = self.root();
        for event in [
            InputEvent::KeyDown {
                stroke: stroke.clone(),
                repeat: false,
            },
            InputEvent::KeyUp { stroke },
        ] {
            self.base.dispatch(
                &mut self.tree,
                &mut self.store,
                root,
                event,
                Default::default(),
            );
        }
    }

    fn advance(&mut self, millis: u64) {
        let elapsed = Duration::from_millis(millis);
        let _ = self.tree.tick_animations(elapsed.as_secs_f32());
        let frame = self.base.frame_counter() + 1;
        self.base
            .advance(&mut self.tree, &mut self.store, frame, elapsed);
        self.layout();
    }

    fn sample(&mut self, millis: u64) {
        self.base.sample_timer_time(&self.tree, millis * 1_000_000);
    }

    fn clock(&mut self, millis: u64) {
        let clock = FrameClockSample {
            monotonic_ns: millis * 1_000_000,
            frame_epoch: self.base.frame_counter() + 1,
            dt_seconds: 0.0,
        };
        self.base
            .advance_with_timer_clock(&mut self.tree, &mut self.store, clock);
        self.layout();
    }

    fn opening(&self, key: &str) -> Option<u64> {
        self.tree.layer_open_generation(self.node(key))
    }

    #[track_caller]
    fn request(&mut self, key: &str, value: bool) -> EditKey {
        let node = self.node(key);
        let actions: Vec<_> = self
            .store
            .publish_frame(&mut self.tree, [])
            .unwrap()
            .into_actions()
            .collect();
        let matching: Vec<_> = actions
            .iter()
            .filter_map(|action| match action {
                UiAction::Trigger {
                    source,
                    payload: Some(UiValue::Bool(value)),
                    ..
                } if *source == node => {
                    Some((*value, self.base.edit_key_for_action(action).unwrap()))
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            matching.len(),
            1,
            "request for {key} = {value}: {actions:?}"
        );
        assert_eq!(matching[0].0, value);
        matching[0].1
    }

    fn accept(&mut self, key: EditKey, value: bool, revision: u64) {
        assert!(self.base.acknowledge_write(
            &mut self.tree,
            &mut self.store,
            key,
            WriteOutcome::Accepted {
                canonical: value.into(),
                revision,
            }
        ));
        self.layout();
    }

    fn push(&mut self, message: &str, millis: Option<u64>) -> ToastId {
        let deck = self.base.control(self.node("deck")).unwrap();
        self.base
            .push_toast(
                &mut self.tree,
                deck,
                Toast::new(message, millis.map(Duration::from_millis)),
            )
            .unwrap()
    }

    fn toasts(&self) -> impl Iterator<Item = fret_base::ToastPresentation<'_>> + '_ {
        self.base
            .toast_presentations(self.base.control(self.node("deck")).unwrap())
    }

    fn dismiss(&mut self, toast: ToastId) -> bool {
        let deck = self.base.control(self.node("deck")).unwrap();
        self.base.dismiss_toast(&mut self.tree, deck, toast)
    }
}

const MENUS: &str = r#"@fret(1)
template Main {
    col { width: 640px; height: 400px; padding-left: 180px
        menu {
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

fn open_submenu(scene: &mut Scene, from_hover: bool) {
    scene.click(MOUSE_A, PointerButton::Primary, scene.point("opener"));
    assert!(scene.opening("main-panel").is_some());
    if from_hover {
        let hit = scene.motion(MOUSE_A, PointerId::Mouse, scene.point("invoker"));
        assert_eq!(hit.target, Some(scene.node("invoker")));
        scene.advance(160);
    } else {
        scene.key(KeyCode::Arrow(NavDirection::Right), false);
        scene.layout();
    }
    assert!(scene.opening("submenu").is_some());
}

#[test]
fn a_second_mouse_cannot_close_the_hovered_submenu() {
    let mut scene = Scene::new(MENUS, &[]);
    open_submenu(&mut scene, true);
    scene.motion(MOUSE_A, PointerId::Mouse, scene.point("leaf"));
    let opening = scene.opening("submenu");
    for point in [[550.0, 320.0], scene.point("sibling")] {
        scene.motion(MOUSE_B, PointerId::Mouse, point);
        scene.advance(160);
        assert_eq!(scene.opening("submenu"), opening);
        assert!(scene.tree.pointer_hovers_for_device(
            MOUSE_A,
            PointerId::Mouse,
            scene.node("leaf")
        ));
    }
    scene.motion(MOUSE_A, PointerId::Mouse, [550.0, 320.0]);
    scene.advance(160);
    assert!(scene.opening("submenu").is_none());
    assert!(scene.opening("main-panel").is_some());
}

#[test]
fn pointer_cancel_closes_only_a_hover_opened_submenu() {
    for from_hover in [true, false] {
        let mut scene = Scene::new(MENUS, &[]);
        open_submenu(&mut scene, from_hover);
        scene.motion(MOUSE_A, PointerId::Mouse, scene.point("leaf"));
        scene.send(
            MOUSE_A,
            InputEvent::PointerCancel {
                id: PointerId::Mouse,
            },
        );
        scene.advance(159);
        assert!(scene.opening("submenu").is_some());
        scene.advance(1);
        assert_eq!(scene.opening("submenu").is_some(), !from_hover);
        assert!(scene.opening("main-panel").is_some());
    }
}

fn set_submenu_gap(scene: &mut Scene) {
    let surface = scene.root();
    let submenu = scene.node("submenu");
    let mut layer = scene
        .tree
        .surface_layers(surface)
        .find(|layer| layer.root == submenu)
        .unwrap();
    layer.placement.as_mut().unwrap().gap = 72.0;
    layer.dismiss_on_wheel = true;
    assert!(scene.tree.update_open_layer(surface, layer).unwrap());
    scene.layout();
}

fn aim_through_trapezoid(scene: &mut Scene, side: PlacementSide) -> [f32; 2] {
    let trigger = scene.bounds("invoker");
    let popup = scene.bounds("submenu");
    let (edge, near_popup, step) = if side == PlacementSide::Left {
        (trigger.x, popup.x + popup.width, 1.0)
    } else {
        (trigger.x + trigger.width, popup.x, -1.0)
    };
    let apex = [edge + step, trigger.y + trigger.height - 4.0];
    let gap = [edge + (near_popup - edge) * 0.25, trigger.y + 5.0];
    assert!(SafeCorridor::rect_poly_contains(trigger, popup, side, gap));
    assert!(!SafeCorridor::new(apex).advance(popup, Some(side), apex, gap));
    assert!(scene.tree.hit_test(scene.root(), gap).is_none());
    scene.motion(MOUSE_A, PointerId::Mouse, apex);
    let response = scene.send(
        MOUSE_A,
        InputEvent::PointerMove {
            id: PointerId::Mouse,
            point: gap,
            delta: [gap[0] - apex[0], gap[1] - apex[1]],
        },
    );
    assert_eq!(response.target, Some(scene.node("invoker")));
    assert!(
        scene
            .tree
            .pointer_hover_eligible_for_device(MOUSE_A, PointerId::Mouse)
    );
    gap
}

#[test]
fn wheel_preserves_the_anchor_trapezoid_outside_the_aim_triangle() {
    let mut scene = Scene::new(MENUS, &[]);
    open_submenu(&mut scene, false);
    set_submenu_gap(&mut scene);
    let gap = aim_through_trapezoid(&mut scene, PlacementSide::Right);
    let opening = scene.opening("submenu");
    scene.tree.enable_routing_trace(true);
    let wheel = scene.send(
        MOUSE_A,
        InputEvent::Wheel {
            id: PointerId::Mouse,
            point: gap,
            delta: [0.0, 26.0],
            modifiers: Modifiers::default(),
        },
    );
    assert!(wheel.consumed);
    assert_eq!(wheel.target, None);
    assert_eq!(
        scene.opening("submenu"),
        opening,
        "{:?}",
        scene.tree.routing_trace()
    );
    assert!(
        scene
            .tree
            .pointer_hovers_for_device(MOUSE_A, PointerId::Mouse, scene.node("invoker"))
    );
}

#[test]
fn live_invoker_direction_flips_the_same_submenu_and_corridor() {
    let mut scene = Scene::new(MENUS, &[]);
    open_submenu(&mut scene, false);
    set_submenu_gap(&mut scene);
    let submenu = scene.node("submenu");
    let invoker = scene.node("invoker");
    let opening = scene.opening("submenu");
    let mut old_gap = aim_through_trapezoid(&mut scene, PlacementSide::Right);
    for (direction, side) in [
        (LayoutDirection::Rtl, PlacementSide::Left),
        (LayoutDirection::Ltr, PlacementSide::Right),
    ] {
        scene
            .tree
            .node_mut(invoker)
            .unwrap()
            .edit_style(|style| style.direction = direction)
            .unwrap();
        scene.layout();
        assert_eq!(scene.opening("submenu"), opening);
        assert_eq!(scene.tree.layer_placement(submenu).unwrap().side, side);
        assert_eq!(scene.tree.style(submenu).unwrap().direction, direction);
        assert_ne!(
            scene.motion(MOUSE_A, PointerId::Mouse, old_gap).target,
            Some(invoker)
        );
        old_gap = aim_through_trapezoid(&mut scene, side);
    }
}

const CONTEXTS: &str = r#"@fret(1)
extern a_open: Bool
action request_a(Bool)
template Main {
    col { width: 640px; height: 400px; gap: 60px
        context_menu { key: "a"; open: a_open; on open_change(open) => emit request_a(open)
            box @part(trigger) { key: "zone-a"; width: 260px; height: 40px }
            col @part(content) { key: "panel-a"; width: 90px; height: 40px
                box @part(item) { width: 90px; height: 40px }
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

#[test]
fn context_close_receipt_replays_the_latest_invocation_of_the_same_menu() {
    let mut scene = Scene::new(CONTEXTS, &[("a_open", false.into())]);
    let [x, y] = scene.point("zone-a");
    scene.click(MOUSE_A, PointerButton::Secondary, [x, y]);
    let open = scene.request("a", true);
    scene.accept(open, true, 1);
    assert!(scene.opening("panel-a").is_some());
    scene.click(MOUSE_A, PointerButton::Secondary, scene.point("zone-b"));
    let close = scene.request("a", false);
    assert!(scene.opening("panel-a").is_some());
    let latest = [x - 80.0, y];
    scene.tree.set_pointer_device_seat(MOUSE_B, SECONDARY);
    scene.click(MOUSE_B, PointerButton::Secondary, latest);
    scene.accept(close, false, 2);
    let reopen = scene.request("a", true);
    assert_eq!(reopen.seat, SECONDARY);
    scene.accept(reopen, true, 3);
    assert!(scene.opening("panel-b").is_none());
    let panel = scene.node("panel-a");
    let layer = scene
        .tree
        .surface_layers(scene.root())
        .find(|layer| layer.root == panel)
        .unwrap();
    assert_eq!(layer.placement_target, Some(PlacementTarget::Point(latest)));
}

const SEATS: &str = r#"@fret(1)
template Main {
    col { width: 640px; height: 400px; gap: 12px
        col { key: "focus-trap"
            button { key: "primary-focus"; width: 100px; height: 30px }
        }
        menu_bar {
            menu @part(entry) {
                box @part(trigger) { key: "bar-trigger"; width: 100px; height: 30px }
                box @part(content) { key: "bar-panel"; width: 100px; height: 30px
                    box @part(item) { key: "bar-item"; width: 100px; height: 30px }
                }
            }
        }
        box { height: 60px }
        context_menu {
            box @part(trigger) { key: "zone"; width: 120px; height: 40px }
            box @part(content) { key: "context-panel"; width: 100px; height: 30px
                box @part(item) { key: "context-item"; width: 100px; height: 30px }
            }
        }
    }
}
"#;

#[test]
fn a_primary_only_focus_trap_allows_secondary_seat_menu_input() {
    for (trigger, panel, item, button) in [
        (
            "bar-trigger",
            "bar-panel",
            "bar-item",
            PointerButton::Primary,
        ),
        (
            "zone",
            "context-panel",
            "context-item",
            PointerButton::Secondary,
        ),
    ] {
        let mut scene = Scene::new(SEATS, &[]);
        let trap = scene.node("focus-trap");
        let primary = scene.node("primary-focus");
        let surface = scene.root();
        scene.tree.set_focus_scope(
            trap,
            Some(FocusScope {
                trap: true,
                trap_pointer: false,
                ..Default::default()
            }),
        );
        assert!(
            scene
                .tree
                .set_focus_for_seat(surface, SeatId::PRIMARY, primary)
        );
        scene.tree.set_pointer_device_seat(MOUSE_B, SECONDARY);
        assert!(!scene.tree.can_interact_for_seat(
            surface,
            SeatId::PRIMARY,
            scene.node(trigger),
            Interaction::Activate
        ));
        assert!(scene.tree.can_interact_for_seat(
            surface,
            SECONDARY,
            scene.node(trigger),
            Interaction::Activate
        ));
        let response = scene.send(
            MOUSE_B,
            InputEvent::PointerDown {
                id: PointerId::Mouse,
                point: scene.point(trigger),
                button,
            },
        );
        assert_eq!(response.seat, SECONDARY);
        assert!(scene.opening(panel).is_some());
        assert_eq!(
            scene.tree.focused_for_seat(SECONDARY),
            Some(scene.node(item))
        );
    }
}

#[test]
fn a_context_hold_cannot_release_same_target_replacement_capture() {
    let mut scene = Scene::new(SEATS, &[]);
    let device = MOUSE_B;
    let id = PointerId::Touch(1);
    let target = scene.node("zone");
    let point = scene.point("zone");
    let button = PointerButton::Primary;
    scene.send(device, InputEvent::PointerDown { id, point, button });
    let spec = scene.tree.pointer_capture_for_device(device, id).unwrap();
    assert_eq!(spec.target, target);
    scene.advance(250);
    assert!(scene.tree.capture_controller_edit_pointer_for_device(
        device,
        spec,
        PointerLockCursor::Visible
    ));
    let replacement = scene
        .tree
        .controller_capture_token_for_device(device, id)
        .unwrap();
    scene.advance(250);
    assert!(scene.opening("context-panel").is_none());
    assert_eq!(
        scene.tree.pointer_capture_for_device(device, id),
        Some(spec)
    );
    assert_eq!(
        scene.tree.controller_capture_token_for_device(device, id),
        Some(replacement)
    );

    scene.send(device, InputEvent::PointerCancel { id });
    scene.send(device, InputEvent::PointerDown { id, point, button });
    scene.advance(500);
    assert!(scene.opening("context-panel").is_some());
    assert!(scene.tree.pointer_capture_for_device(device, id).is_none());
}

const TOASTS: &str = r#"@fret(1)
extern retain_slot: Bool
extern motion: Bool
extern swipe_side: String
keyframes fade {
    from { opacity: 1 }
    to { opacity: 0 }
}
style (.exiting) {
    @animation(track: "fade", frames: fade, duration: 180.0ms, curve: "linear", phase: "exit")
}
template Main {
    col { width: 640px; height: 400px
        button { key: "before"; width: 110px; height: 30px }
        col { key: "wrapper"
            toast_viewport { key: "deck"; width: 140px; default-expanded: true; visible-count: 3
                flex-direction: "column"; gap: 16px; pointer-filter: "ignore-self"
                swipe-direction: swipe_side; swipe-motion: motion
                row @part(item) { key: "slot-a"; class: "exiting"; width: 140px; height: 40px
                    box { key: "body-a"; width: 100px; height: 40px }
                    button @part(toast-dismiss) { key: "dismiss-a"; width: 40px; height: 40px }
                }
                if (retain_slot) {
                    row @part(item) { key: "slot-b"; width: 140px; height: 40px
                        button @part(toast-dismiss) { key: "dismiss-b"; width: 40px; height: 40px }
                    }
                }
                row @part(item) { key: "slot-c"; width: 140px; height: 40px
                    button @part(toast-dismiss) { key: "dismiss-c"; width: 40px; height: 40px }
                }
            }
        }
        button { key: "after"; width: 110px; height: 30px }
    }
}
"#;

fn toast_scene() -> Scene {
    Scene::new(
        TOASTS,
        &[
            ("retain_slot", true.into()),
            ("motion", true.into()),
            ("swipe_side", "right".into()),
        ],
    )
}

#[test]
fn hidden_or_disabled_ancestor_preserves_and_resumes_the_toast_deadline() {
    for hidden in [true, false] {
        let mut scene = toast_scene();
        scene.sample(1000);
        let toast = scene.push("Timed", Some(1000));
        let wrapper = scene.node("wrapper");
        scene.sample(1250);
        let mut node = scene.tree.node_mut(wrapper).unwrap();
        if hidden {
            node.edit_style(|style| style.display = Display::None)
                .unwrap();
        } else {
            assert!(node.apply_property("disabled", &UiValue::Bool(true)));
        }
        scene.layout();
        let remaining = Duration::from_millis(750);
        assert_eq!(
            scene.toasts().next().unwrap().timer,
            ToastTimer::Suspended(remaining)
        );
        scene.clock(3000);
        assert_eq!(
            scene.toasts().next().unwrap().timer,
            ToastTimer::Suspended(remaining)
        );
        assert_eq!(
            scene
                .base
                .surface_timer_wake_demand(&scene.tree, scene.root(), 3_000_000_000)
                .demand,
            WakeDemand::Parked
        );

        scene.sample(4000);
        let mut node = scene.tree.node_mut(wrapper).unwrap();
        if hidden {
            node.edit_style(|style| style.display = Display::Flex)
                .unwrap();
        } else {
            assert!(node.apply_property("disabled", &UiValue::Bool(false)));
        }
        scene.layout();
        assert_eq!(
            scene.toasts().next().unwrap().timer,
            ToastTimer::Running(remaining)
        );
        scene.clock(4749);
        assert_eq!(
            scene.toasts().next().unwrap().timer,
            ToastTimer::Running(Duration::from_millis(1))
        );
        scene.clock(4750);
        assert!(scene.toasts().next().is_none());
        assert!(!scene.dismiss(toast));
    }
}

#[test]
fn accessibility_focus_pauses_at_its_clock_sample_and_resumes_on_blur() {
    let mut scene = toast_scene();
    let (surface, target, outside) = (scene.root(), scene.node("dismiss-a"), scene.node("before"));
    scene.sample(1000);
    let toast = scene.push("Timed", Some(1000));
    scene.layout();

    scene.sample(1250);
    assert!(scene.tree.set_accessibility_focus(surface, target));
    scene.clock(3000);
    assert_eq!(scene.tree.focused(), Some(target));
    assert_eq!(
        scene.toasts().next().unwrap().timer,
        ToastTimer::Paused(Duration::from_millis(750))
    );

    scene.sample(3600);
    assert!(scene.tree.set_accessibility_focus(surface, outside));
    scene.clock(4000);
    assert_eq!(
        scene.toasts().next().unwrap().timer,
        ToastTimer::Running(Duration::from_millis(350))
    );
    scene.clock(4350);
    assert!(!scene.dismiss(toast));
    assert!(scene.toasts().next().is_none());
}

#[test]
fn a_retained_exit_and_removed_slot_keep_the_logical_queue_index() {
    let mut scene = toast_scene();
    scene.sample(1000);
    let first = scene.push("A", None);
    let second = scene.push("B", Some(500));
    let third = scene.push("C", Some(500));
    let slot_a = scene.node("slot-a");
    let slot_c = scene.node("slot-c");
    scene.layout();
    assert!(scene.dismiss(first));
    assert!(
        scene
            .tree
            .pseudo_state(slot_a)
            .contains(PseudoState::EXITING)
    );
    scene.set("retain_slot", false);
    let entries: Vec<_> = scene
        .toasts()
        .map(|item| (item.id, item.node, item.depth, item.timer))
        .collect();
    let remaining = Duration::from_millis(500);
    assert_eq!(
        entries,
        [
            (second, None, None, ToastTimer::Suspended(remaining)),
            (third, Some(slot_c), Some(1), ToastTimer::Running(remaining)),
        ]
    );
    assert!(
        !scene
            .tree
            .semantic_flags(slot_c)
            .contains(SemanticsFlags::HIDDEN)
    );
    assert_eq!(scene.tree.state_attr(slot_c, "data-depth"), Some("1"));
    assert_eq!(scene.tree.state_attr(slot_c, "data-timer"), Some("running"));

    let _ = scene.tree.tick_animations(0.2);
    scene.clock(1200);
    assert_eq!(scene.toasts().next().unwrap().node, Some(slot_a));
    scene.clock(1500);
    assert_eq!(
        scene
            .toasts()
            .map(|item| (item.id, item.timer))
            .collect::<Vec<_>>(),
        [(second, ToastTimer::Running(Duration::from_millis(200))),]
    );
}

#[test]
fn two_mice_in_the_toast_gap_pause_until_the_last_contact_leaves() {
    let mut scene = toast_scene();
    scene.push("A", Some(300));
    scene.push("B", None);
    scene.layout();
    let first = scene.bounds("slot-a");
    let gap = [
        first.x + 30.0,
        (first.y + first.height).midpoint(scene.bounds("slot-b").y),
    ];
    for device in [MOUSE_A, MOUSE_B] {
        scene.motion(device, PointerId::Mouse, scene.point("slot-a"));
        let response = scene.motion(device, PointerId::Mouse, gap);
        assert_ne!(response.target, Some(scene.node("deck")));
    }
    scene.send(
        MOUSE_B,
        InputEvent::PointerLeave {
            id: PointerId::Mouse,
        },
    );
    scene.advance(450);
    let remaining = Duration::from_millis(300);
    assert_eq!(
        scene.toasts().next().unwrap().timer,
        ToastTimer::Paused(remaining)
    );
    scene.send(
        MOUSE_A,
        InputEvent::PointerLeave {
            id: PointerId::Mouse,
        },
    );
    assert_eq!(
        scene.toasts().next().unwrap().timer,
        ToastTimer::Running(remaining)
    );
    scene.advance(300);
    assert_eq!(scene.toasts().count(), 1);
    assert_eq!(scene.toasts().next().unwrap().toast.message, "B");
}

#[test]
fn a_reused_toast_slot_follows_the_queue_in_both_tab_directions() {
    let mut scene = toast_scene();
    let ids = ["A", "B", "C", "D"].map(|message| scene.push(message, None));
    assert!(scene.dismiss(ids[0]));
    scene.advance(200);
    let expected = ["slot-b", "slot-c", "slot-a"].map(|key| Some(scene.node(key)));
    assert_eq!(
        scene.toasts().map(|item| item.node).collect::<Vec<_>>(),
        expected
    );
    let surface = scene.root();
    assert!(scene.tree.set_focus_in(surface, scene.node("before")));
    for (backwards, targets) in [
        (false, ["dismiss-b", "dismiss-c", "dismiss-a", "after"]),
        (true, ["dismiss-a", "dismiss-c", "dismiss-b", "before"]),
    ] {
        for target in targets {
            scene.key(KeyCode::Tab, backwards);
            assert_eq!(scene.tree.focused(), Some(scene.node(target)));
        }
    }
}

#[test]
fn changing_swipe_direction_or_motion_retires_the_swipe_and_its_offset() {
    for (prop, value, replace_capture) in [
        ("swipe_side", UiValue::from("up"), false),
        ("motion", false.into(), false),
        ("motion", false.into(), true),
    ] {
        let mut scene = toast_scene();
        let toast = scene.push("A", None);
        scene.layout();
        let slot = scene.node("slot-a");
        let id = PointerId::Touch(1);
        let point = scene.point("body-a");
        let resting = scene.bounds("slot-a");
        let button = PointerButton::Primary;
        scene.send(MOUSE_A, InputEvent::PointerDown { id, point, button });
        scene.motion(MOUSE_A, id, [point[0] + 24.0, point[1]]);
        scene.layout();
        let capture = scene.tree.pointer_capture_for_device(MOUSE_A, id).unwrap();
        assert_eq!(capture.target, slot);
        assert_eq!(scene.tree.state_attr(slot, "data-swipe-offset"), Some("24"));
        assert_eq!(scene.bounds("slot-a").x, resting.x + 24.0);
        let other = PointerId::Touch(2);
        let replacement = PointerCapture {
            id: if replace_capture { id } else { other },
            ..capture
        };
        let replacement_device = if replace_capture { MOUSE_A } else { MOUSE_B };
        assert!(scene.tree.capture_controller_edit_pointer_for_device(
            replacement_device,
            replacement,
            PointerLockCursor::Visible
        ));
        let token = scene
            .tree
            .controller_capture_token_for_device(replacement_device, replacement.id)
            .unwrap();

        scene.set(prop, value);
        assert_eq!(scene.tree.state_attr(slot, "data-swipe-offset"), None);
        assert_eq!(scene.bounds("slot-a"), resting);
        assert_eq!(
            scene.tree.pointer_capture_for_device(MOUSE_A, id),
            replace_capture.then_some(replacement)
        );
        assert_eq!(
            scene
                .tree
                .controller_capture_token_for_device(replacement_device, replacement.id),
            Some(token)
        );
        scene.send(
            MOUSE_A,
            InputEvent::PointerUp {
                id,
                point: [point[0] + 100.0, point[1] - 100.0],
                button,
            },
        );
        assert_eq!(scene.toasts().next().unwrap().id, toast);
    }
}

#[test]
fn outside_click_closing_submenu_chain_emits_one_root_dismiss() {
    let source = MENUS
        .replace("template Main", "action dismissed()\ntemplate Main")
        .replace(
            "key: \"main-panel\";",
            "key: \"main-panel\"; on dismiss => emit dismissed();",
        );
    let mut scene = Scene::new(&source, &[]);
    open_submenu(&mut scene, false);
    scene.click(MOUSE_A, PointerButton::Primary, [18.0, 200.0]);
    assert!(scene.opening("main-panel").is_none());
    assert!(scene.opening("submenu").is_none());
    let actions = scene
        .store
        .publish_frame(&mut scene.tree, [])
        .unwrap()
        .into_actions()
        .collect::<Vec<_>>();
    assert_eq!(actions.iter().filter(|action| matches!(action, UiAction::Trigger { action, .. } if scene.store.action_interner().resolve(*action) == Some("dismissed"))).count(), 1);
}
