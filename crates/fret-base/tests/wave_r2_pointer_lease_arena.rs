use std::time::Duration;

use fret_base::{BaseRuntime, ControlId, DraftPhase, EditKey, PortDelta, WakeDemand, WriteOutcome};
use fret_core::{
    ActiveInputDevice, FocusOnPointer, FrameClockSample, GestureId, InputDeviceId, InputEvent,
    InputResponse, NodeId, PointerButton, PointerId, PseudoState, SeatId, SequencePhase, UiTree,
    behaviors::{Layer, LayerKind, Placement, PlacementSide, PlacementTarget, ScopeKind},
    input::{DragAxis, GestureSpec, PointerCapture, PointerLockCursor, PointerPhase},
    layout::{LayoutPass, ViewportMetrics},
    semantics::{LiveAnnouncement, LiveRegion, SemanticsRole},
};
use fret_data::{DataStore, UiValue, parse_blueprint, patch::MountedBlueprint};

const PRIMARY: PointerButton = PointerButton::Primary;
const DEFAULT: InputDeviceId = InputDeviceId::DEFAULT;
const MOUSE: PointerId = PointerId::Mouse;
const TOUCH: PointerId = PointerId::Touch(1);
const VIEWPORT: [f32; 2] = [480.0, 360.0];
const OTHER_DEVICE: InputDeviceId = InputDeviceId(41);
const OTHER_SEAT: SeatId = SeatId(2);

struct Scene {
    tree: UiTree,
    store: DataStore,
    base: BaseRuntime,
    mount: MountedBlueprint,
    frame: u64,
}

impl Scene {
    fn new(source: &str, initial: &[(&str, UiValue)]) -> Self {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        for (path, value) in initial {
            let path = store.path(path);
            assert!(store.set(path, value.clone()));
        }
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
            frame: 0,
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
            .unwrap_or_else(|| panic!("missing {key}"))
    }

    fn control(&self, key: &str) -> ControlId {
        self.base.control(self.node(key)).unwrap()
    }

    fn page(&self) -> i64 {
        self.base
            .state(self.control("carousel"))
            .unwrap()
            .accepted_value()
            .as_i64()
            .unwrap()
    }

    fn pending(&self, key: &str) -> EditKey {
        let control = self.base.state(self.control(key)).unwrap();
        assert!(matches!(
            control.draft_phase(),
            Some(DraftPhase::Settling | DraftPhase::AwaitingReceipt)
        ));
        control.edit_key().unwrap()
    }

    fn point(&self, key: &str) -> [f32; 2] {
        let bounds = self.tree.visual_bounds(self.node(key)).unwrap();
        [
            bounds.x + bounds.width * 0.5,
            bounds.y + bounds.height * 0.5,
        ]
    }

    fn opening(&self, key: &str) -> Option<u64> {
        self.tree.layer_open_generation(self.node(key))
    }

    fn layout(&mut self) {
        let root = self.root();
        let pass = || LayoutPass::new(ViewportMetrics::new(VIEWPORT));
        self.tree.layout(pass());
        self.base.sync_overlay_layout(&mut self.tree, root);
        self.tree.layout(pass());
    }

    fn set(&mut self, path: &str, value: impl Into<UiValue>) {
        let path = self.store.path(path);
        assert!(self.store.set(path, value.into()));
        self.base
            .flush(&mut self.tree, &mut self.store, &mut self.mount)
            .unwrap();
        self.layout();
    }

    fn accept_open(&mut self, key: EditKey, open: bool, revision: u64) {
        assert!(self.base.acknowledge_write(
            &mut self.tree,
            &mut self.store,
            key,
            WriteOutcome::Accepted {
                canonical: UiValue::Bool(open),
                revision,
            }
        ));
        self.layout();
    }

    fn dispatch(&mut self, device: InputDeviceId, event: InputEvent) -> InputResponse {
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

    fn click(&mut self, device: InputDeviceId, key: &str) {
        let point = self.point(key);
        self.dispatch(device, PointerPhase::Down(PRIMARY).at(MOUSE, point));
        self.dispatch(device, PointerPhase::Up(PRIMARY).at(MOUSE, point));
    }

    fn hover(&mut self, device: InputDeviceId, key: &str) {
        let point = self.point(key);
        self.dispatch(device, PointerPhase::Move([0.0; 2]).at(MOUSE, point));
    }

    fn drag(
        &mut self,
        device: InputDeviceId,
        pointer: PointerId,
        key: &str,
        delta: [f32; 2],
    ) -> (GestureId, [f32; 2]) {
        let start = self.point(key);
        let end = [start[0] + delta[0], start[1] + delta[1]];
        assert_eq!(
            self.dispatch(device, PointerPhase::Down(PRIMARY).at(pointer, start))
                .target,
            Some(self.node(key))
        );
        let gesture = self
            .tree
            .pointer_gesture_for_device(self.root(), device, pointer, PRIMARY)
            .unwrap();
        self.dispatch(device, PointerPhase::Move(delta).at(pointer, end));
        (gesture, end)
    }

    fn assert_winner(&self, gesture: GestureId, key: &str, phase: SequencePhase, axis: DragAxis) {
        let arena = self.tree.gesture_arena();
        assert_eq!(arena.sequence(gesture).unwrap().phase, phase);
        let winner = arena.winner_registration(gesture).unwrap();
        assert_eq!(winner.owner.node, self.node(key));
        assert!(
            matches!(winner.spec, GestureSpec::AxisDrag { axis: actual, .. } if actual == axis)
        );
    }

    fn capture(&self, device: InputDeviceId, pointer: PointerId) -> Option<NodeId> {
        self.tree
            .pointer_capture_for_device(device, pointer)
            .map(|capture| capture.target)
    }

    fn changes(&mut self) -> Vec<ControlId> {
        self.base
            .take_delta()
            .ports
            .into_iter()
            .filter_map(|change| match change {
                PortDelta::ValueChanged { control, .. } => Some(control),
                _ => None,
            })
            .collect()
    }

    fn at(&mut self, millis: u64) {
        self.frame += 1;
        self.base.advance_with_timer_clock(
            &mut self.tree,
            &mut self.store,
            FrameClockSample {
                frame_epoch: self.frame,
                dt_seconds: 0.0,
                monotonic_ns: millis * 1_000_000,
            },
        );
        self.layout();
    }

    fn wake(&self, millis: u64) -> WakeDemand {
        self.base
            .surface_timer_wake_demand(&self.tree, self.root(), millis * 1_000_000)
            .demand
    }
}

fn carousel(properties: &str, first_slide: &str) -> String {
    format!(
        r#"
        carousel {{
            key: "carousel"; width: 180px; flex-shrink: 0; flex-direction: "column"
            {properties}
            box @part(slide) {{ key: "first"; width: 180px; height: 100px; {first_slide} }}
            box @part(slide) {{ key: "second"; width: 180px; height: 100px }}
            box @part(slide) {{ key: "third"; width: 180px; height: 100px }}
            row {{
                box @part(previous) {{ key: "previous"; width: 35px; height: 28px }}
                box @part(status) {{ key: "status"; width: 35px; height: 28px }}
                box @part(next) {{ key: "next"; width: 35px; height: 28px }}
            }}
        }}
    "#
    )
}

fn drawer(properties: &str, content: &str) -> String {
    format!(
        r#"
        drawer {{
            key: "drawer"; default-open: true; {properties}
            box @part(content) {{ key: "panel"; width: 240px; height: 200px; {content} }}
        }}
    "#
    )
}

fn scene_source(externs: &str, body: &str) -> String {
    format!(
        "@fret(1)\n{externs}\ntemplate Main {{ col {{ width: 480px; height: 360px; {body} }} }}"
    )
}

#[test]
fn nested_carousel_wins_over_drawer_and_yields_at_its_boundary() {
    for (page, owner, committed) in [(1, "carousel", "carousel"), (3, "panel", "drawer")] {
        let carousel = carousel(&format!("default-page: {page}"), "");
        let source = scene_source("", &drawer("side: \"left\"", &carousel));
        let mut scene = Scene::new(&source, &[]);
        let opening = scene.opening("panel").unwrap();
        let slide = if page == 1 { "first" } else { "third" };
        scene.changes();
        let (gesture, end) = scene.drag(DEFAULT, TOUCH, slide, [-60.0, 0.0]);
        scene.assert_winner(gesture, owner, SequencePhase::Won, DragAxis::Horizontal);
        assert_eq!(scene.capture(DEFAULT, TOUCH), Some(scene.node(owner)));
        assert_eq!(
            scene.tree.state_attr(scene.node("panel"), "data-swiping"),
            (page == 3).then_some("true")
        );
        scene.dispatch(DEFAULT, PointerPhase::Up(PRIMARY).at(TOUCH, end));
        scene.assert_winner(gesture, owner, SequencePhase::Ended, DragAxis::Horizontal);
        assert_eq!(scene.changes(), [scene.control(committed)]);
        assert_eq!(scene.page(), if page == 1 { 2 } else { 3 });
        assert_eq!(scene.opening("panel"), (page == 1).then_some(opening));
        assert_eq!(scene.capture(DEFAULT, TOUCH), None);
    }
}

#[test]
fn carousel_release_uses_the_direction_registered_with_the_gesture() {
    use fret_core::layout::LayoutDirection;

    for (initial, updated, dx) in [
        (LayoutDirection::Ltr, LayoutDirection::Rtl, -60.0),
        (LayoutDirection::Rtl, LayoutDirection::Ltr, 60.0),
    ] {
        let mut scene = Scene::new(&scene_source("", &carousel("", "")), &[]);
        let carousel = scene.node("carousel");
        let set_direction = |scene: &mut Scene, direction| {
            let _ = scene
                .tree
                .node_mut(carousel)
                .unwrap()
                .edit_style(|style| style.direction = direction);
            scene.layout();
        };
        set_direction(&mut scene, initial);
        let (gesture, end) = scene.drag(DEFAULT, TOUCH, "first", [dx, 0.0]);
        scene.assert_winner(
            gesture,
            "carousel",
            SequencePhase::Won,
            DragAxis::Horizontal,
        );
        set_direction(&mut scene, updated);
        scene.dispatch(DEFAULT, PointerPhase::Up(PRIMARY).at(TOUCH, end));
        assert_eq!(scene.page(), 2);
        assert_eq!(scene.capture(DEFAULT, TOUCH), None);
    }
}

#[test]
fn drawer_press_parks_until_input_and_only_recovery_demands_continuous_frames() {
    let source = scene_source("", &drawer("side: \"left\"", ""));
    let mut scene = Scene::new(&source, &[]);
    let panel = scene.node("panel");
    let opening = scene.opening("panel").unwrap();
    let point = scene.point("panel");
    scene.at(0);
    assert_eq!(
        scene
            .dispatch(DEFAULT, PointerPhase::Down(PRIMARY).at(MOUSE, point))
            .target,
        Some(panel)
    );
    assert_eq!(scene.wake(0), WakeDemand::Parked);
    scene.at(500);
    let end = [point[0] - 20.0, point[1]];
    scene.dispatch(DEFAULT, PointerPhase::Move([-20.0, 0.0]).at(MOUSE, end));
    assert_eq!(scene.tree.state_attr(panel, "data-swiping"), Some("true"));
    assert_eq!(scene.wake(500), WakeDemand::Parked);
    scene.dispatch(DEFAULT, PointerPhase::Up(PRIMARY).at(MOUSE, end));
    assert_eq!(scene.opening("panel"), Some(opening));
    assert_eq!(scene.capture(DEFAULT, MOUSE), None);
    assert_eq!(
        scene.tree.state_attr(panel, "data-swipe-recovering"),
        Some("true")
    );
    assert_eq!(scene.wake(500), WakeDemand::ContinuousFrame);
}

#[test]
fn drawer_fling_keeps_its_sample_age_across_the_first_monotonic_sample() {
    let source = scene_source("", &drawer("side: \"left\"", ""));
    for (sample_age, epoch, dismisses) in [(0, 10_000, true), (101, 0, false)] {
        let mut scene = Scene::new(&source, &[]);
        let opening = scene.opening("panel").unwrap();
        let point = scene.point("panel");
        scene.dispatch(DEFAULT, PointerPhase::Down(PRIMARY).at(MOUSE, point));
        scene.base.advance(
            &mut scene.tree,
            &mut scene.store,
            1,
            Duration::from_millis(20),
        );
        let end = [point[0] - 20.0, point[1]];
        scene.dispatch(DEFAULT, PointerPhase::Move([-20.0, 0.0]).at(MOUSE, end));
        assert_eq!(
            scene.tree.state_attr(scene.node("panel"), "data-swiping"),
            Some("true")
        );
        scene.base.advance(
            &mut scene.tree,
            &mut scene.store,
            2,
            Duration::from_millis(sample_age),
        );
        scene.base.sample_timer_time(&scene.tree, epoch * 1_000_000);
        scene.dispatch(DEFAULT, PointerPhase::Up(PRIMARY).at(MOUSE, end));
        assert_eq!(scene.opening("panel"), (!dismisses).then_some(opening));
    }
}

#[test]
fn horizontal_carousel_defeats_vertical_scroll_pan_at_either_depth() {
    let scroller = |content: &str| {
        format!(
            r#"
        scroll_view {{ key: "scroll"; scroll-axis: "vertical"; width: 180px; height: 80px
            {content}
            box {{ height: 240px; width: 180px; flex-shrink: 0 }}
        }}
    "#
        )
    };
    let child = r#"box { key: "hit"; width: 180px; height: 70px; flex-shrink: 0 }"#;
    for layout in [
        scroller(&carousel("", child)),
        carousel("", &scroller(child)),
    ] {
        let mut scene = Scene::new(&scene_source("", &layout), &[]);
        let scroll = scene.node("scroll");
        assert!(scene.tree.scroll_limit(scroll)[1] > 100.0);
        assert_eq!(scene.tree.scroll_offset(scroll), [0.0; 2]);
        let (gesture, end) = scene.drag(DEFAULT, TOUCH, "hit", [-60.0, -1.0]);
        scene.assert_winner(
            gesture,
            "carousel",
            SequencePhase::Won,
            DragAxis::Horizontal,
        );
        assert_eq!(scene.capture(DEFAULT, TOUCH), Some(scene.node("carousel")));
        assert_eq!(scene.tree.scroll_offset(scroll), [0.0; 2]);
        scene.dispatch(DEFAULT, PointerPhase::Up(PRIMARY).at(TOUCH, end));
        assert_eq!(scene.page(), 2);
        assert_eq!(scene.tree.scroll_offset(scroll), [0.0; 2]);
    }
}

const DRAWER_INPUTS: &str = r#"
extern swipe_enabled: Bool
extern vertical: Bool
extern shown: Bool
"#;
const DRAWER_ORIGIN: &str = r#"box { key: "origin"; width: 100px; height: 70px }"#;

fn dynamic_drawer() -> Scene {
    let body = drawer(
        r#"open <=> shown; swipe: swipe_enabled; side: vertical ? "bottom" : "right""#,
        DRAWER_ORIGIN,
    );
    Scene::new(
        &scene_source(DRAWER_INPUTS, &body),
        &[
            ("swipe_enabled", true.into()),
            ("vertical", false.into()),
            ("shown", true.into()),
        ],
    )
}

fn assert_no_drawer_offset(scene: &Scene) {
    let panel = scene.node("panel");
    for attr in ["data-swiping", "data-swipe-offset", "data-swipe-recovering"] {
        assert_eq!(scene.tree.state_attr(panel, attr), None, "{attr}");
    }
}

#[test]
fn drawer_config_changes_discard_offset_and_release_only_the_owned_capture() {
    for (property, value, replaced) in [
        ("swipe_enabled", false, false),
        ("vertical", true, false),
        ("vertical", true, true),
    ] {
        let mut scene = dynamic_drawer();
        let panel = scene.node("panel");
        let opening = scene.opening("panel").unwrap();
        let (gesture, end) = scene.drag(DEFAULT, MOUSE, "origin", [60.0, 0.0]);
        scene.assert_winner(gesture, "panel", SequencePhase::Won, DragAxis::Horizontal);
        assert_eq!(
            scene.tree.state_attr(panel, "data-swipe-offset"),
            Some("60")
        );
        let owned = scene
            .tree
            .controller_capture_token_for_device(DEFAULT, MOUSE)
            .unwrap();
        let spec = PointerCapture {
            id: MOUSE,
            target: panel,
            button: PRIMARY,
            pointer_lock: false,
            cancel_on_escape: true,
        };
        assert!(scene.tree.capture_controller_edit_pointer_for_device(
            OTHER_DEVICE,
            spec,
            PointerLockCursor::Visible
        ));
        let other = scene
            .tree
            .controller_capture_token_for_device(OTHER_DEVICE, MOUSE)
            .unwrap();
        let replacement = replaced.then(|| {
            assert!(scene.tree.capture_controller_edit_pointer_for_device(
                DEFAULT,
                spec,
                PointerLockCursor::Visible
            ));
            let replacement = scene
                .tree
                .controller_capture_token_for_device(DEFAULT, MOUSE)
                .unwrap();
            assert_ne!(owned, replacement);
            replacement
        });
        scene.set(property, value);
        assert_no_drawer_offset(&scene);
        let layer = scene
            .tree
            .surface_layers(scene.root())
            .find(|layer| layer.root == panel)
            .unwrap();
        let [width, height] = VIEWPORT;
        let rested = if property == "vertical" {
            [width * 0.5, height]
        } else {
            [width, height * 0.5]
        };
        assert_eq!(layer.placement_target, Some(PlacementTarget::Point(rested)));
        assert_eq!(
            scene
                .tree
                .controller_capture_token_for_device(DEFAULT, MOUSE),
            replacement
        );
        assert_eq!(
            scene
                .tree
                .controller_capture_token_for_device(OTHER_DEVICE, MOUSE),
            Some(other)
        );
        scene.dispatch(DEFAULT, PointerPhase::Up(PRIMARY).at(MOUSE, end));
        assert_eq!(scene.opening("panel"), Some(opening));
        assert!(
            scene
                .base
                .state(scene.control("drawer"))
                .unwrap()
                .edit_key()
                .is_none()
        );
    }
}

fn dynamic_carousel() -> Scene {
    let body = carousel(
        r#"page <=> current; swipe: swipe_enabled; orientation: vertical ? "vertical" : "horizontal""#,
        DRAWER_ORIGIN,
    );
    Scene::new(
        &scene_source(
            "extern current: Int\nextern swipe_enabled: Bool\nextern vertical: Bool",
            &body,
        ),
        &[
            ("current", 1.into()),
            ("swipe_enabled", true.into()),
            ("vertical", false.into()),
        ],
    )
}

#[test]
fn carousel_config_changes_retire_the_claim_before_release() {
    for (property, value) in [("vertical", true), ("swipe_enabled", false)] {
        let mut scene = dynamic_carousel();
        let (gesture, end) = scene.drag(DEFAULT, MOUSE, "origin", [-60.0, 0.0]);
        assert_eq!(scene.capture(DEFAULT, MOUSE), Some(scene.node("carousel")));
        scene.set(property, value);
        assert_eq!(scene.capture(DEFAULT, MOUSE), None);
        assert_eq!(
            scene.tree.gesture_arena().sequence(gesture).unwrap().phase,
            SequencePhase::Cancelled
        );
        scene.dispatch(DEFAULT, PointerPhase::Up(PRIMARY).at(MOUSE, end));
        assert_eq!(scene.page(), 1);
        assert!(
            scene
                .base
                .state(scene.control("carousel"))
                .unwrap()
                .edit_key()
                .is_none()
        );
    }
}

#[test]
fn hidden_disabled_and_recycled_origins_cannot_finish_either_swipe() {
    for (load, delta, owner) in [
        (dynamic_drawer as fn() -> Scene, [60.0, 0.0], "drawer"),
        (dynamic_carousel as fn() -> Scene, [-60.0, 0.0], "carousel"),
    ] {
        for invalidate in ["hide", "disable", "recycle"] {
            let mut scene = load();
            let origin = scene.node("origin");
            let (_, end) = scene.drag(DEFAULT, MOUSE, "origin", delta);
            assert!(
                scene
                    .tree
                    .controller_capture_token_for_device(DEFAULT, MOUSE)
                    .is_some()
            );
            match invalidate {
                "hide" => assert!(scene.tree.set_aria_hidden(origin, true)),
                "disable" => scene
                    .tree
                    .set_pseudo_state(origin, PseudoState::DISABLED, true),
                _ => {
                    scene.tree.retire_occupant(origin).unwrap();
                }
            }
            scene.dispatch(DEFAULT, PointerPhase::Up(PRIMARY).at(MOUSE, end));
            assert_eq!(scene.capture(DEFAULT, MOUSE), None, "{owner} {invalidate}");
            assert!(
                scene
                    .base
                    .state(scene.control(owner))
                    .unwrap()
                    .edit_key()
                    .is_none(),
                "{owner} {invalidate}"
            );
            if owner == "drawer" {
                assert!(scene.opening("panel").is_some());
                assert_no_drawer_offset(&scene);
            } else {
                assert_eq!(scene.page(), 1);
            }
        }
    }
}

#[test]
fn page_switch_and_drawer_reopening_retire_previous_press() {
    let mut scene = dynamic_carousel();
    let (_, end) = scene.drag(DEFAULT, MOUSE, "origin", [-60.0, 0.0]);
    scene.set("current", 2);
    assert_eq!(scene.capture(DEFAULT, MOUSE), None);
    scene.dispatch(DEFAULT, PointerPhase::Up(PRIMARY).at(MOUSE, end));
    assert_eq!(scene.page(), 2);
    assert!(
        scene
            .base
            .state(scene.control("carousel"))
            .unwrap()
            .edit_key()
            .is_none()
    );

    let mut scene = dynamic_drawer();
    let old_opening = scene.opening("panel").unwrap();
    let (_, end) = scene.drag(DEFAULT, MOUSE, "origin", [60.0, 0.0]);
    scene.set("shown", false);
    assert_eq!(scene.opening("panel"), None);
    scene.set("shown", true);
    let new_opening = scene.opening("panel").unwrap();
    assert_ne!(old_opening, new_opening);
    assert_eq!(scene.capture(DEFAULT, MOUSE), None);
    assert_no_drawer_offset(&scene);
    scene.dispatch(DEFAULT, PointerPhase::Up(PRIMARY).at(MOUSE, end));
    assert_eq!(scene.opening("panel"), Some(new_opening));
    assert!(
        scene
            .base
            .state(scene.control("drawer"))
            .unwrap()
            .edit_key()
            .is_none()
    );
}

#[test]
fn another_seat_and_same_pointer_id_do_not_cancel_the_owners_swipe() {
    let mut scene = Scene::new(&scene_source("", &carousel("", "")), &[]);
    scene.tree.set_pointer_device_seat(OTHER_DEVICE, OTHER_SEAT);
    let (_, end) = scene.drag(OTHER_DEVICE, MOUSE, "first", [-60.0, 0.0]);
    let target = scene.node("carousel");
    assert_eq!(scene.capture(OTHER_DEVICE, MOUSE), Some(target));
    scene.dispatch(
        DEFAULT,
        InputEvent::Cancel {
            seat: SeatId::PRIMARY,
            device: ActiveInputDevice::Gamepad,
        },
    );
    scene.dispatch(DEFAULT, InputEvent::PointerLeave { id: MOUSE });
    assert_eq!(scene.capture(OTHER_DEVICE, MOUSE), Some(target));
    scene.dispatch(OTHER_DEVICE, PointerPhase::Up(PRIMARY).at(MOUSE, end));
    assert_eq!(scene.page(), 2);
    scene.layout();
    let (_, end) = scene.drag(OTHER_DEVICE, MOUSE, "second", [-60.0, 0.0]);
    scene.tree.retire_input_seat(OTHER_SEAT);
    scene.tree.set_pointer_device_seat(OTHER_DEVICE, OTHER_SEAT);
    scene.dispatch(OTHER_DEVICE, PointerPhase::Up(PRIMARY).at(MOUSE, end));
    assert_eq!(scene.page(), 2);
    assert_eq!(scene.capture(OTHER_DEVICE, MOUSE), None);
}

#[test]
fn keep_prior_trigger_opens_for_the_secondary_pointer_seat() {
    for tag in ["dialog", "popover"] {
        let source = scene_source(
            "",
            &format!(
                r#"
            {tag} {{
                key: "overlay"
                box @part(trigger) {{ key: "trigger"; width: 90px; height: 40px }}
                box @part(content) {{ key: "panel"; width: 120px; height: 80px }}
            }}
        "#
            ),
        );
        let mut scene = Scene::new(&source, &[]);
        let trigger = scene.node("trigger");
        scene
            .tree
            .set_focus_on_pointer(trigger, FocusOnPointer::KeepPrior);
        scene.tree.set_pointer_device_seat(OTHER_DEVICE, OTHER_SEAT);
        let point = scene.point("trigger");
        assert_eq!(
            scene
                .dispatch(OTHER_DEVICE, PointerPhase::Down(PRIMARY).at(MOUSE, point))
                .target,
            Some(trigger)
        );
        assert_eq!(scene.tree.focused_for_seat(OTHER_SEAT), None);
        scene.dispatch(OTHER_DEVICE, PointerPhase::Up(PRIMARY).at(MOUSE, point));
        let scope = scene
            .tree
            .scope_tree()
            .scope_for(scene.node("panel"), ScopeKind::Overlay)
            .unwrap();
        let scope = scene.tree.scope_record(scope).unwrap();
        assert!(scope.active);
        assert_eq!(scope.opening_seat, Some(OTHER_SEAT), "{tag}");
    }
}

fn hover_card(controls: &str, content: &str) -> String {
    format!(
        r#"
        hover_card {{
            key: "card"; side: "right"; {controls}
            box @part(trigger) {{ key: "anchor"; width: 100px; height: 50px }}
            box @part(content) {{ key: "card-panel"; width: 120px; height: 70px; {content} }}
        }}
    "#
    )
}

#[test]
fn hover_close_waiting_for_a_receipt_does_not_schedule_an_immediate_wake() {
    let source = scene_source(
        r#"extern shown: Bool
        action request(Bool) = "request""#,
        &hover_card(
            "open: shown; on open_change(open) => emit request(open); delay-ms: 0",
            "",
        ),
    );
    let mut scene = Scene::new(&source, &[("shown", false.into())]);
    scene.at(0);
    scene.hover(DEFAULT, "anchor");
    let open = scene.pending("card");
    scene.accept_open(open, true, 100);
    let opening = scene.opening("card-panel").unwrap();
    scene.at(600);
    scene
        .tree
        .set_focus_on_pointer(scene.node("anchor"), FocusOnPointer::KeepPrior);
    scene.click(DEFAULT, "anchor");
    let close = scene.pending("card");
    assert_ne!(open, close);
    scene.dispatch(DEFAULT, InputEvent::PointerLeave { id: MOUSE });
    for now in [600, 601, 700] {
        scene.at(now);
        assert_eq!(scene.wake(now), WakeDemand::Parked);
        assert_eq!(scene.pending("card"), close);
        assert_eq!(scene.opening("card-panel"), Some(opening));
    }
    scene.accept_open(close, false, 101);
    assert_eq!(scene.opening("card-panel"), None);
}

#[test]
fn descendant_hover_lock_parks_the_parent_until_the_lock_clears() {
    let mut body = hover_card(
        "delay-ms: 0",
        r#"box { key: "child-anchor"; width: 40px; height: 30px }"#,
    );
    body.push_str(r#"box { key: "child-panel"; width: 80px; height: 60px }"#);
    let mut scene = Scene::new(&scene_source("", &body), &[]);
    scene.hover(DEFAULT, "anchor");
    scene.layout();
    let panel = scene.node("card-panel");
    let child = scene.node("child-panel");
    let anchor = scene.node("child-anchor");
    let root = scene.root();
    scene
        .tree
        .open_layer(
            root,
            Layer::new(child, LayerKind::Popover).with(|layer| {
                layer.anchor = Some(anchor);
                layer.placement_target = Some(PlacementTarget::Point([300.0, 136.0]));
                layer.placement = Some(Placement {
                    side: PlacementSide::Right,
                    ..Default::default()
                });
            }),
        )
        .unwrap();
    scene.layout();
    scene.hover(DEFAULT, "child-panel");
    assert!(scene.tree.layers().active_descendant_lock(panel));
    let opening = scene.opening("card-panel").unwrap();
    for now in [600, 610, 650] {
        scene.at(now);
        assert_eq!(scene.wake(now), WakeDemand::Parked);
        assert_eq!(scene.opening("card-panel"), Some(opening));
    }
    assert!(scene.tree.close_layer(child));
    assert!(!scene.tree.layers().active_descendant_lock(panel));
    scene.layout();
    scene.at(700);
    assert_eq!(scene.opening("card-panel"), None);
}

#[test]
fn hover_card_keeps_interests_and_dwell_per_physical_contact() {
    let mut scene = Scene::new(&scene_source("", &hover_card("delay-ms: 25", "")), &[]);
    scene.tree.set_pointer_device_seat(OTHER_DEVICE, OTHER_SEAT);
    scene.at(0);
    scene.hover(OTHER_DEVICE, "anchor");
    scene.at(10);
    scene.hover(DEFAULT, "anchor");
    scene.dispatch(DEFAULT, InputEvent::PointerLeave { id: MOUSE });
    assert_eq!(scene.opening("card-panel"), None);
    scene.at(25);
    let opening = scene.opening("card-panel").unwrap();
    scene.hover(DEFAULT, "anchor");
    scene.dispatch(DEFAULT, InputEvent::PointerLeave { id: MOUSE });
    scene.at(100);
    assert_eq!(scene.opening("card-panel"), Some(opening));
    scene.dispatch(OTHER_DEVICE, InputEvent::PointerLeave { id: MOUSE });
    scene.at(101);
    assert_eq!(scene.opening("card-panel"), None);
}

#[test]
fn final_non_looping_autoplay_page_is_silent_and_manual_navigation_announces_once() {
    let source = scene_source("", &carousel("autoplay: 100", ""));
    let mut scene = Scene::new(&source, &[]);
    let status = scene.node("status");
    let mut announcements = scene.tree.subscribe_a11y_announcements(scene.root());
    scene.at(0);
    for (now, page) in [(100, 2), (200, 3), (300, 3)] {
        scene.at(now);
        assert_eq!(scene.page(), page);
        assert!(announcements.pull(&scene.tree).is_empty());
        let status = scene.tree.semantic_node(status).unwrap();
        assert_eq!(status.role, SemanticsRole::Text);
        assert_eq!(status.live, None);
    }
    assert_eq!(scene.wake(300), WakeDemand::Parked);
    scene.click(DEFAULT, "previous");
    assert_eq!(scene.page(), 2);
    assert_eq!(
        announcements.pull(&scene.tree),
        [LiveAnnouncement {
            text: "Page 2 of 3".into(),
            priority: LiveRegion::Polite,
        }]
    );
    scene.at(301);
    assert!(announcements.pull(&scene.tree).is_empty());
}

#[test]
fn drawer_accepts_fresh_stationary_release_and_displacement_only_release() {
    for moved in [false, true] {
        let mut scene = Scene::new(
            &scene_source("", &drawer("side: \"left\"; swipe-threshold: 45", "")),
            &[],
        );
        let start = scene.point("panel");
        let distance = if moved { 20.0 } else { 60.0 };
        let end = [start[0] - distance, start[1]];
        scene.at(0);
        scene.dispatch(DEFAULT, PointerPhase::Down(PRIMARY).at(MOUSE, start));
        if moved {
            scene.at(20);
            scene.dispatch(DEFAULT, PointerPhase::Move([-distance, 0.0]).at(MOUSE, end));
        }
        scene.at(21);
        scene.dispatch(DEFAULT, PointerPhase::Up(PRIMARY).at(MOUSE, end));
        assert!(scene.opening("panel").is_none(), "moved = {moved}");
    }
}
