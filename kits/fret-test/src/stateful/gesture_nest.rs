use fret_base::ControlState;
use fret_core::{
    ChangeReason, GestureId, InputDeviceId, InputEvent, KeyCode, NodeId, PointerButton, PointerId,
    SeatId, SequencePhase,
    input::{CandidateState, DragAxis, GestureSpec, PointerPhase},
    layout::Direction,
};
use fret_data::{DataStore, parse_blueprint};

use super::{
    FretTester, Observations,
    fixture::{assert_no_captures, dispatch_device, finish_actor, mount_actor, point},
    key, node,
    runner::{FrameAudit, STEP, STORM_STEP},
};

const SOURCE: &str = r#"@fret(1)
extern drawer_side: String
template Scene {
    col {
        key: "surface"; width: 480px; height: 360px
        drawer {
            key: "drawer"; default-open: true; side: drawer_side; swipe: true
            dismiss-on-backdrop: false; dismiss-on-escape: false
            col @part(content) {
                key: "panel"; width: 240px; height: 200px
                scroll_area {
                    key: "scroll-area"; width: 200px; height: 120px; flex-shrink: 0
                    scroll_view @part(viewport) {
                        key: "scroll"; width: 200px; height: 120px
                        flex-shrink: 0; scroll-axis: "vertical"; flex-direction: "column"
                        carousel {
                            key: "carousel"; default-page: 1; width: 200px; height: 264px
                            flex-shrink: 0; flex-direction: "column"
                            box @part(slide) {
                                key: "first"; width: 200px; height: 264px; flex-shrink: 0
                            }
                            box @part(slide) {
                                key: "last"; width: 200px; height: 264px; flex-shrink: 0
                            }
                        }
                    }
                }
            }
        }
    }
}
"#;

const VIEWPORT: (f32, f32) = (480.0, 360.0);
const POINTER: PointerId = PointerId::Touch(1);
const BUTTON: PointerButton = PointerButton::Primary;
const OWNER: InputDeviceId = InputDeviceId(41);
const PEER: InputDeviceId = InputDeviceId(42);
const PEER_SEAT: SeatId = SeatId(2);
const SCROLL_START: f32 = 96.0;

#[derive(Clone, Copy)]
struct State {
    page: i64,
    scroll: f32,
    opening: Option<u64>,
}

struct Scene {
    ui: FretTester,
    carousel: &'static str,
}

impl Scene {
    fn mount(page: i64, side: &str) -> Self {
        let mut store = DataStore::new();
        let path = store.path("drawer_side");
        assert!(store.set(path, side.into()));
        let source = SOURCE.replace("default-page: 1", &format!("default-page: {page}"));
        let mut ui = mount_actor(&source, VIEWPORT, store);
        // Make the offset after cancellation and release independent of recovery and inertia.
        ui.tree.set_reduced_motion(true);
        ui.tree.set_pointer_device_seat(PEER, PEER_SEAT);
        Self {
            ui,
            carousel: "carousel",
        }
    }

    fn control(&self, key: &str) -> &ControlState {
        let id = self.ui.base.control(node(&self.ui, key)).unwrap();
        self.ui.base.state(id).unwrap()
    }

    fn assert_state(&self, expected: State) {
        let ui = &self.ui;
        let carousel = self.control(self.carousel);
        assert_eq!(carousel.accepted_value().as_i64(), Some(expected.page));
        assert!(carousel.edit_key().is_none());
        for (page, slide) in [(1, "first"), (2, "last")] {
            assert_eq!(
                ui.tree.state_attr(node(ui, slide), "data-active"),
                (expected.page == page).then_some("true"),
                "active slide {slide}"
            );
        }
        assert_eq!(
            ui.tree.scroll_offset(node(ui, "scroll")),
            [0.0, expected.scroll]
        );
        let drawer = ui.base.control(node(ui, "drawer")).unwrap();
        let overlay = ui.base.overlay_state(&ui.tree, drawer).unwrap();
        assert_eq!(overlay.requested_open, expected.opening.is_some());
        assert_eq!(overlay.presented, expected.opening.is_some());
        assert_eq!(
            ui.tree.layer_open_generation(node(ui, "panel")),
            expected.opening
        );
        assert!(ui.base.state(drawer).unwrap().edit_key().is_none());
    }

    fn assert_swipe(&self, offset: Option<f32>) {
        let tree = &self.ui.tree;
        let panel = node(&self.ui, "panel");
        assert_eq!(
            tree.state_attr(panel, "data-swiping"),
            offset.map(|_| "true")
        );
        assert_eq!(
            tree.state_attr(panel, "data-swipe-offset")
                .map(|value| value.parse::<f32>().expect("numeric drawer offset")),
            offset
        );
        assert_eq!(tree.state_attr(panel, "data-swipe-recovering"), None);
    }

    fn reload_carousel(&mut self) {
        let tree = &self.ui.tree;
        let old = tree.occupant_id(node(&self.ui, self.carousel)).unwrap();
        let viewport = tree.occupant_id(node(&self.ui, "scroll")).unwrap();
        let source = SOURCE.replace(r#"key: "carousel""#, r#"key: "reloaded-carousel""#);
        self.ui.reload(parse_blueprint(&source).unwrap()).unwrap();
        self.carousel = "reloaded-carousel";
        assert!(!old.is_live_in(&self.ui.tree));
        assert!(viewport.is_live_in(&self.ui.tree));
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Winner {
    Carousel,
    Drawer,
    Scroll,
}

impl Winner {
    fn record(self, observed: &mut Observations) {
        match self {
            Self::Carousel => observed.gesture_nest_carousel_wins += 1,
            Self::Drawer => observed.gesture_nest_drawer_wins += 1,
            Self::Scroll => observed.gesture_nest_scroll_wins += 1,
        }
    }
}

struct Drag {
    gesture: GestureId,
    end: [f32; 2],
    delta: [f32; 2],
    winner: Winner,
}

impl Drag {
    fn claim(
        scene: &mut Scene,
        frames: &mut FrameAudit<'_>,
        winner: Winner,
        delta: [f32; 2],
        expected: State,
    ) -> Self {
        let ui = &mut scene.ui;
        let slide = node(ui, if expected.page == 1 { "first" } else { "last" });
        let start = point(ui, node(ui, "scroll"));
        assert_eq!(ui.tree.hit_test(ui.root(), start), Some(slide));
        let press = dispatch_device(ui, OWNER, PointerPhase::Down(BUTTON).at(POINTER, start));
        assert_eq!((press.target, press.seat), (Some(slide), SeatId::PRIMARY));
        let gesture = ui
            .tree
            .pointer_gesture_for_device(ui.root(), OWNER, POINTER, BUTTON)
            .expect("nested gesture press");
        frames.present(ui, STORM_STEP, "nested gesture press");
        let arena = ui.tree.gesture_arena();
        assert_eq!(
            arena.sequence(gesture).unwrap().phase,
            SequencePhase::Pending
        );
        assert!(arena.winner_registration(gesture).is_none());
        assert_capture(ui, OWNER, slide);

        let end = [start[0] + delta[0], start[1] + delta[1]];
        dispatch_device(ui, OWNER, PointerPhase::Move(delta).at(POINTER, end));
        frames.present(ui, STORM_STEP, "nested gesture claim");
        let drag = Self {
            gesture,
            end,
            delta,
            winner,
        };
        drag.assert_winner(scene);
        scene.assert_state(expected);
        drag
    }

    fn assert_winner(&self, scene: &Scene) {
        let ui = &scene.ui;
        let arena = ui.tree.gesture_arena();
        let sequence = arena.sequence(self.gesture).expect("live nested gesture");
        assert_eq!(sequence.phase, SequencePhase::Won);
        assert_eq!(
            (
                sequence.key.device,
                sequence.key.pointer,
                sequence.key.button
            ),
            (OWNER, POINTER, BUTTON)
        );
        assert_eq!(
            (sequence.surface, sequence.seat),
            (ui.root(), SeatId::PRIMARY)
        );
        assert_eq!(
            arena.candidate_state(self.gesture, sequence.winner.unwrap()),
            Some(CandidateState::Claimed)
        );
        let horizontal = GestureSpec::AxisDrag {
            axis: DragAxis::Horizontal,
            slop: ui.tree.gesture_slop(POINTER),
        };
        let (key, spec) = match self.winner {
            Winner::Carousel => (scene.carousel, horizontal),
            Winner::Drawer => ("panel", horizontal),
            Winner::Scroll => (
                "scroll",
                GestureSpec::ScrollPan {
                    horizontal: false,
                    vertical: true,
                },
            ),
        };
        let target = node(ui, key);
        let registration = arena.winner_registration(self.gesture).unwrap();
        assert_eq!(registration.owner.node, target);
        assert_eq!(
            ui.tree.occupant_epoch(target),
            Some(registration.owner.occupant)
        );
        assert_eq!(registration.spec, spec);
        assert_capture(ui, OWNER, target);
        assert_eq!(
            ui.tree
                .controller_capture_token_for_device(OWNER, POINTER)
                .is_some(),
            self.winner != Winner::Scroll
        );
        scene.assert_swipe((self.winner == Winner::Drawer).then_some(self.delta[0]));
    }

    fn interfere(&self, scene: &mut Scene, frames: &mut FrameAudit<'_>) {
        // The peer presses the same slide with the same contact ID on a different device.
        let ui = &mut scene.ui;
        let slide = node(ui, "first");
        let start = point(ui, node(ui, "scroll"));
        let owner_token = ui.tree.controller_capture_token_for_device(OWNER, POINTER);
        let press = dispatch_device(ui, PEER, PointerPhase::Down(BUTTON).at(POINTER, start));
        assert_eq!((press.target, press.seat), (Some(slide), PEER_SEAT));
        let peer = ui
            .tree
            .pointer_gesture_for_device(ui.root(), PEER, POINTER, BUTTON)
            .unwrap();
        assert_ne!(peer, self.gesture);
        frames.present(ui, STORM_STEP, "peer gesture press");
        assert_capture(ui, PEER, slide);
        self.assert_winner(scene);

        let ui = &mut scene.ui;
        dispatch_device(ui, PEER, InputEvent::PointerCancel { id: POINTER });
        frames.present(ui, STORM_STEP, "peer gesture cancel");
        assert_eq!(
            ui.tree.gesture_arena().sequence(peer).unwrap().phase,
            SequencePhase::Cancelled
        );
        assert!(ui.tree.pointer_capture_for_device(PEER, POINTER).is_none());
        self.assert_winner(scene);

        let ui = &mut scene.ui;
        dispatch_device(ui, PEER, PointerPhase::Up(BUTTON).at(POINTER, self.end));
        frames.present(ui, STORM_STEP, "stale peer gesture release");
        assert!(ui.tree.pointer_capture_for_device(PEER, POINTER).is_none());
        assert_eq!(
            ui.tree.controller_capture_token_for_device(OWNER, POINTER),
            owner_token
        );
        self.assert_winner(scene);
    }

    fn assert_terminal(&self, scene: &Scene, phase: SequencePhase, expected: State) {
        let ui = &scene.ui;
        assert_eq!(
            ui.tree
                .gesture_arena()
                .sequence(self.gesture)
                .unwrap()
                .phase,
            phase
        );
        assert_eq!(
            ui.tree
                .pointer_gesture_for_device(ui.root(), OWNER, POINTER, BUTTON),
            None
        );
        assert_no_captures(ui);
        scene.assert_state(expected);
        scene.assert_swipe(None);
    }

    fn release(
        self,
        scene: &mut Scene,
        frames: &mut FrameAudit<'_>,
        expected: State,
        observed: &mut Observations,
    ) {
        let up = PointerPhase::Up(BUTTON).at(POINTER, self.end);
        assert!(dispatch_device(&mut scene.ui, OWNER, up).consumed);
        frames.present(&mut scene.ui, STORM_STEP, "nested gesture release");
        self.assert_terminal(scene, SequencePhase::Ended, expected);
        let control = match self.winner {
            Winner::Carousel => Some(scene.carousel),
            Winner::Drawer => Some("drawer"),
            Winner::Scroll => None,
        };
        if let Some(control) = control {
            assert_eq!(scene.control(control).reason(), ChangeReason::Drag);
        }
        self.winner.record(observed);
    }

    fn reject_stale(
        self,
        scene: &mut Scene,
        frames: &mut FrameAudit<'_>,
        expected: State,
        mode: u8,
        observed: &mut Observations,
    ) {
        self.assert_terminal(scene, SequencePhase::Cancelled, expected);
        let [dx, dy] = self.delta.map(|delta| delta / 4.0);
        let mut stale = [
            PointerPhase::Move([dx, dy]).at(POINTER, [self.end[0] + dx, self.end[1] + dy]),
            PointerPhase::Up(BUTTON).at(POINTER, self.end),
            InputEvent::PointerCancel { id: POINTER },
        ];
        stale.rotate_left(usize::from((mode / 8) % 3));
        for event in stale {
            dispatch_device(&mut scene.ui, OWNER, event);
            frames.present(&mut scene.ui, STORM_STEP, "stale nested gesture sample");
            self.assert_terminal(scene, SequencePhase::Cancelled, expected);
        }
        self.winner.record(observed);
        observed.gesture_nest_cancels += 1;
    }
}

fn assert_capture(ui: &FretTester, device: InputDeviceId, target: NodeId) {
    let capture = ui
        .tree
        .pointer_capture_for_device(device, POINTER)
        .expect("physical pointer capture");
    assert_eq!(
        (capture.target, capture.id, capture.button),
        (target, POINTER, BUTTON)
    );
    assert!(!capture.pointer_lock);
}

pub(super) fn replay(mode: u8, frames: &mut FrameAudit<'_>, observed: &mut Observations) {
    frames.at("nested gesture fixture");
    let scenario = mode % 8;
    let page = if matches!(scenario, 1 | 4 | 5) { 2 } else { 1 };
    let side = if scenario == 6 { "bottom" } else { "left" };
    let mut scene = Scene::mount(page, side);
    frames.present(&mut scene.ui, STEP, "nested drawer opened");
    assert_eq!(scene.ui.tree.root_direction(), Direction::Ltr);
    let scroller = node(&scene.ui, "scroll");
    assert!(scene.ui.tree.scroll_limit(scroller)[1] > SCROLL_START);
    let scroll = if scenario == 6 {
        assert!(
            scene
                .ui
                .tree
                .set_scroll_offset(scroller, [0.0, SCROLL_START])
        );
        frames.present(&mut scene.ui, STORM_STEP, "nested scroll away from edge");
        SCROLL_START
    } else {
        0.0
    };
    let panel = node(&scene.ui, "panel");
    let opening = scene
        .ui
        .tree
        .layer_open_generation(panel)
        .expect("open drawer");
    let initial = State {
        page,
        scroll,
        opening: Some(opening),
    };
    scene.assert_state(initial);
    scene.assert_swipe(None);

    let travel = 64.0 + f32::from(mode >> 5) * 4.0;
    let left = [-travel, -1.0];
    let right = [travel, -1.0];
    let (winner, delta) = match scenario {
        1 | 4 | 5 => (Winner::Drawer, left),
        2 => (Winner::Scroll, [1.0, -travel]),
        6 => (Winner::Scroll, [1.0, travel]),
        _ => (Winner::Carousel, left),
    };
    let during = State {
        scroll: if winner == Winner::Scroll {
            initial.scroll - delta[1]
        } else {
            initial.scroll
        },
        ..initial
    };
    let drag = Drag::claim(&mut scene, frames, winner, delta, during);
    let first = State { page: 1, ..initial };
    let last = State { page: 2, ..initial };
    match scenario {
        0 => {
            drag.interfere(&mut scene, frames);
            scene.assert_state(initial);
            drag.release(&mut scene, frames, last, observed);
        }
        1 => drag.release(
            &mut scene,
            frames,
            State {
                opening: None,
                ..initial
            },
            observed,
        ),
        2 => drag.release(&mut scene, frames, during, observed),
        3 => {
            drag.release(&mut scene, frames, last, observed);
            scene.ui.store.set_system_locale(Some("ar"), Direction::Rtl);
            frames.present(&mut scene.ui, STORM_STEP, "nested gesture switched to RTL");
            assert_eq!(scene.ui.tree.root_direction(), Direction::Rtl);
            scene.assert_state(last);
            Drag::claim(&mut scene, frames, Winner::Carousel, left, last)
                .release(&mut scene, frames, first, observed);
        }
        4 => {
            let path = scene.ui.store.path("drawer_side");
            assert!(scene.ui.store.set(path, "right".into()));
            frames.present(&mut scene.ui, STORM_STEP, "drawer swipe direction changed");
            assert_eq!(scene.ui.tree.state_attr(panel, "data-edge"), Some("right"));
            drag.reject_stale(&mut scene, frames, initial, mode, observed);
            Drag::claim(&mut scene, frames, Winner::Carousel, right, last)
                .release(&mut scene, frames, first, observed);
            Drag::claim(&mut scene, frames, Winner::Drawer, right, first).release(
                &mut scene,
                frames,
                State {
                    opening: None,
                    ..first
                },
                observed,
            );
        }
        5 => {
            scene.ui.dispatch(key(KeyCode::Escape));
            frames.present(&mut scene.ui, STORM_STEP, "nested gesture Escape");
            drag.reject_stale(&mut scene, frames, initial, mode, observed);
        }
        6 => {
            dispatch_device(
                &mut scene.ui,
                OWNER,
                InputEvent::PointerCancel { id: POINTER },
            );
            frames.present(&mut scene.ui, STORM_STEP, "nested scroll cancel");
            drag.reject_stale(&mut scene, frames, during, mode, observed);
        }
        7 => {
            frames.at("reload captured carousel");
            scene.reload_carousel();
            frames.present(&mut scene.ui, STORM_STEP, "nested carousel reloaded");
            drag.reject_stale(&mut scene, frames, initial, mode, observed);
            Drag::claim(&mut scene, frames, Winner::Carousel, left, first)
                .release(&mut scene, frames, last, observed);
        }
        _ => unreachable!("mode reduced to eight nested gesture scenarios"),
    }
    frames.at("nested gesture quiescence");
    finish_actor(&mut scene.ui, frames);
}
