#![forbid(unsafe_code)]

use std::time::Duration;

use fret_base::{BaseRuntime, ControlId, EditKey, TreeRow, TreeViewSkin, WriteOutcome};
use fret_core::{
    FrameClockSample, InputDeviceId, InputEvent, InputResponse, KeyCode, KeyStroke, NavDirection,
    NodeId, PointerButton, PointerId, SeatId, UiTree,
    input::PointerPhase,
    layout::{LayoutPass, ViewportMetrics},
};
use fret_data::{DataStore, UiValue, parse_blueprint, patch::MountedBlueprint};

const PRIMARY_MOUSE: InputDeviceId = InputDeviceId(41);
const SECONDARY_MOUSE: InputDeviceId = InputDeviceId(42);
const SECONDARY: SeatId = SeatId(2);
const NS_PER_MS: u64 = 1_000_000;

const HOVER_CARD: &str = r#"@fret(1)
template Main {
    col { width: 480px; height: 360px; padding-left: 80px; padding-top: 60px
        hover_card { delay-ms: 25; placement-gap: 40
            box @part(trigger) { key: "trigger"; width: 100px; height: 30px }
            box @part(content) { key: "panel"; width: 120px; height: 70px }
        }
    }
}"#;

struct Scene {
    tree: UiTree,
    store: DataStore,
    base: BaseRuntime,
    mount: MountedBlueprint,
}

impl Scene {
    fn new(source: &str, initial: &[(&str, UiValue)]) -> Self {
        let mut store = DataStore::new();
        for (path, value) in initial {
            let path = store.path(path);
            assert!(store.set(path, value.clone()));
        }
        let mut tree = UiTree::new();
        let mut base = BaseRuntime::default();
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
            tree,
            store,
            base,
            mount,
        };
        scene.layout();
        scene
    }

    fn node(&self, key: &str) -> NodeId {
        self.tree.find_by_key(self.mount.root(), key).unwrap()
    }

    fn control(&self, key: &str) -> ControlId {
        self.base.control(self.node(key)).unwrap()
    }

    fn point(&self, key: &str) -> [f32; 2] {
        let rect = self.tree.visual_bounds(self.node(key)).unwrap();
        [rect.x + rect.width * 0.5, rect.y + rect.height * 0.5]
    }

    fn layout(&mut self) {
        let pass = || LayoutPass::new(ViewportMetrics::new([480.0, 360.0]));
        self.tree.layout(pass());
        self.base.sync_layout(&mut self.tree);
        self.tree.layout(pass());
    }

    fn dispatch(&mut self, device: InputDeviceId, event: InputEvent) -> InputResponse {
        self.base.dispatch_for_pointer(
            &mut self.tree,
            &mut self.store,
            self.mount.root(),
            event,
            Default::default(),
            (Some(device), None),
        )
    }

    fn motion(&mut self, device: InputDeviceId, point: [f32; 2]) {
        self.dispatch(
            device,
            PointerPhase::Move([0.0; 2]).at(PointerId::Mouse, point),
        );
    }

    fn arrow(&mut self, direction: NavDirection) -> bool {
        let stroke = KeyStroke::logical(KeyCode::Arrow(direction), Default::default());
        let response = self.dispatch(
            InputDeviceId::DEFAULT,
            InputEvent::KeyDown {
                stroke: stroke.clone(),
                repeat: false,
            },
        );
        self.dispatch(InputDeviceId::DEFAULT, InputEvent::KeyUp { stroke });
        response.consumed
    }

    fn focus(&mut self, key: &str) {
        let node = self.node(key);
        assert!(
            self.tree
                .set_focus_for_seat(self.mount.root(), SeatId::PRIMARY, node)
        );
    }

    fn advance(&mut self, millis: u64) {
        self.base.advance(
            &mut self.tree,
            &mut self.store,
            self.base.frame_counter() + 1,
            Duration::from_millis(millis),
        );
        self.layout();
    }

    fn clock(&mut self, ns: u64) {
        self.base.advance_with_timer_clock(
            &mut self.tree,
            &mut self.store,
            FrameClockSample {
                monotonic_ns: ns,
                frame_epoch: self.base.frame_counter() + 1,
                dt_seconds: 0.0,
            },
        );
        self.layout();
    }

    fn opening(&self) -> Option<u64> {
        self.tree.layer_open_generation(self.node("panel"))
    }

    fn acknowledge_close(&mut self, key: EditKey) -> bool {
        self.base.acknowledge_write(
            &mut self.tree,
            &mut self.store,
            key,
            WriteOutcome::Accepted {
                canonical: UiValue::Bool(false),
                revision: 10,
            },
        )
    }

    fn hover_bridge(&self) -> [f32; 2] {
        let trigger = self.tree.visual_bounds(self.node("trigger")).unwrap();
        let panel = self.tree.visual_bounds(self.node("panel")).unwrap();
        [
            trigger.x + trigger.width * 0.5,
            (trigger.y + trigger.height + panel.y) * 0.5,
        ]
    }

    fn deadline(&self, now: u64) -> Option<u64> {
        self.base
            .surface_timer_wake_demand(&self.tree, self.mount.root(), now)
            .demand
            .deadline_ns()
    }
}

#[test]
fn hover_card_corridor_survives_the_clock_switch_and_secondary_seat_retirement() {
    let mut scene = Scene::new(HOVER_CARD, &[]);
    scene
        .tree
        .set_pointer_device_seat(SECONDARY_MOUSE, SECONDARY);
    let trigger = scene.point("trigger");
    scene.motion(PRIMARY_MOUSE, trigger);
    scene.advance(24);
    assert_eq!(scene.opening(), None);
    scene.advance(1);
    let opening = scene.opening().unwrap();
    let panel = scene.node("panel");
    scene.motion(SECONDARY_MOUSE, scene.point("panel"));
    assert!(
        scene
            .tree
            .pointer_hovers_for_device(SECONDARY_MOUSE, PointerId::Mouse, panel)
    );
    assert!(scene.tree.pointer_hovers_for_device(
        PRIMARY_MOUSE,
        PointerId::Mouse,
        scene.node("trigger")
    ));

    scene.motion(PRIMARY_MOUSE, scene.hover_bridge());
    assert_eq!(scene.opening(), Some(opening));
    scene.advance(100);

    let switch = 10_000 * NS_PER_MS;
    scene.base.sample_timer_time(&scene.tree, switch);
    let deadline = scene.deadline(switch).unwrap();
    assert!(deadline.abs_diff(switch + 200 * NS_PER_MS) < 1_000);
    scene.tree.retire_input_seat(SECONDARY);
    scene.clock(deadline - NS_PER_MS);
    assert_eq!(scene.opening(), Some(opening));
    scene.clock(deadline + NS_PER_MS);
    assert_eq!(scene.opening(), None);
}

#[test]
fn retiring_the_secondary_seat_immediately_clears_its_corridor_only() {
    let mut scene = Scene::new(HOVER_CARD, &[]);
    scene
        .tree
        .set_pointer_device_seat(SECONDARY_MOUSE, SECONDARY);
    scene.clock(0);
    scene.motion(PRIMARY_MOUSE, scene.point("trigger"));
    let opened_at = 25 * NS_PER_MS;
    scene.clock(opened_at);
    let opening = scene.opening().unwrap();
    scene.motion(PRIMARY_MOUSE, scene.point("panel"));
    scene.motion(SECONDARY_MOUSE, scene.point("trigger"));
    scene.motion(SECONDARY_MOUSE, scene.hover_bridge());
    assert!(scene.deadline(opened_at).is_some());

    scene.tree.retire_input_seat(SECONDARY);
    let now = opened_at + NS_PER_MS;
    scene.clock(now);
    assert_eq!(scene.deadline(now), None);
    assert_eq!(scene.opening(), Some(opening));
    scene.dispatch(
        PRIMARY_MOUSE,
        InputEvent::PointerLeave {
            id: PointerId::Mouse,
        },
    );
    assert_eq!(scene.opening(), None);
}

#[test]
fn retired_dialog_close_receipts_do_not_settle_the_current_opening() {
    let mut scene = Scene::new(
        r#"@fret(1)
        extern opened: Bool
        action request_open(Bool) = "request_open"
        template Main {
            box { width: 480px; height: 360px
                dialog { key: "dialog"; open: opened
                    on open_change(open) => emit request_open(open)
                    box @part(content) { key: "panel"; width: 180px; height: 120px
                        box @part(close) { key: "close"; width: 100px; height: 30px }
                    }
                }
            }
        }"#,
        &[("opened", UiValue::Bool(true))],
    );
    let dialog = scene.control("dialog");
    let opening = scene.opening().unwrap();
    let close = |scene: &mut Scene| {
        scene
            .tree
            .set_pointer_device_seat(SECONDARY_MOUSE, SECONDARY);
        let point = scene.point("close");
        for phase in [
            PointerPhase::Down(PointerButton::Primary),
            PointerPhase::Up(PointerButton::Primary),
        ] {
            scene.dispatch(SECONDARY_MOUSE, phase.at(PointerId::Mouse, point));
        }
        scene.base.state(dialog).unwrap().edit_key().unwrap()
    };

    let retired = close(&mut scene);
    assert_eq!(retired.seat, SECONDARY);
    scene.tree.retire_input_seat(SECONDARY);
    assert!(!scene.acknowledge_close(retired));
    scene
        .base
        .sync_overlay_layout(&mut scene.tree, scene.mount.root());
    assert_eq!(scene.base.state(dialog).unwrap().edit_key(), None);
    assert_eq!(scene.opening(), Some(opening));

    let current = close(&mut scene);
    assert_eq!(current.seat, SECONDARY);
    assert_ne!(current, retired);
    assert!(!scene.acknowledge_close(retired));
    assert_eq!(scene.base.state(dialog).unwrap().edit_key(), Some(current));
    assert_eq!(scene.opening(), Some(opening));
    assert!(scene.acknowledge_close(current));
    assert_eq!(scene.base.state(dialog).unwrap().edit_key(), None);
    assert_eq!(scene.opening(), None);
    assert!(!scene.acknowledge_close(current));
}

#[test]
fn rtl_carousel_arrows_and_swipes_move_one_logical_page() {
    let mut scene = Scene::new(
        r#"@fret(1)
        template Main {
            col { width: 480px; height: 360px; direction: "rtl"
                carousel { key: "carousel"; width: 180px; flex-direction: "column"
                    box @part(slide) { key: "first"; width: 180px; height: 100px }
                    box @part(slide) { key: "second"; width: 180px; height: 100px }
                    box @part(dot) { key: "dot"; width: 18px; height: 18px }
                }
            }
        }"#,
        &[],
    );
    let carousel = scene.control("carousel");
    let page = |scene: &Scene| {
        scene
            .base
            .state(carousel)
            .unwrap()
            .accepted_value()
            .as_i64()
            .unwrap()
    };
    scene.focus("dot");
    assert_eq!(page(&scene), 1);
    assert!(scene.arrow(NavDirection::Left));
    assert_eq!(page(&scene), 2);
    assert!(scene.arrow(NavDirection::Right));
    assert_eq!(page(&scene), 1);

    for (slide, dx, expected) in [("first", 60.0, 2), ("second", -60.0, 1)] {
        scene.layout();
        let start = scene.point(slide);
        let end = [start[0] + dx, start[1]];
        let pointer = PointerId::Touch(1);
        for (phase, position) in [
            (PointerPhase::Down(PointerButton::Primary), start),
            (PointerPhase::Move([dx, 0.0]), end),
            (PointerPhase::Up(PointerButton::Primary), end),
        ] {
            scene.dispatch(InputDeviceId::DEFAULT, phase.at(pointer, position));
        }
        assert_eq!(page(&scene), expected);
    }
}

#[test]
fn rtl_tree_view_expands_left_and_collapses_right() {
    let mut scene = Scene::new(
        r#"@fret(1)
        template Main {
            tree_view { key: "tree"; direction: "rtl"; width: 180px; height: 80px; row-height: 20
                scroll_view { width: 180px; height: 80px; scroll-axis: "vertical"
                    host_slot @part(content) { key: "rows" }
                }
            }
        }"#,
        &[],
    );
    let id = scene.control("tree");
    let module = parse_blueprint(
        r#"@fret(1)
        template Row {
            state row_key: String = ""
            state label: String = ""
            box @part(item) { width: 180px; height: 20px }
        }"#,
    )
    .unwrap()
    .compile(&[])
    .unwrap();
    let mut child = TreeRow::new("child", "Child");
    child.parent = Some("branch".into());
    scene
        .base
        .set_tree_view_rows(
            &mut scene.tree,
            &mut scene.store,
            id,
            [TreeRow::new("branch", "Branch"), child],
        )
        .unwrap();
    scene
        .base
        .set_tree_view_skin(
            &mut scene.tree,
            &mut scene.store,
            &scene.mount,
            id,
            TreeViewSkin::new(module, "Row", 4),
        )
        .unwrap();
    scene.layout();
    scene.focus("tree");
    let visible = |scene: &Scene| scene.base.tree_view(id).unwrap().visible_keys().len();
    assert_eq!(visible(&scene), 1);
    assert!(scene.arrow(NavDirection::Left));
    assert_eq!(visible(&scene), 2);
    assert!(scene.arrow(NavDirection::Right));
    assert_eq!(visible(&scene), 1);
}
