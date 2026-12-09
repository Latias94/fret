use std::time::Duration;

use fret_base::{BaseRuntime, UiSurfaceRuntime, WriteOutcome};
use fret_core::{
    FrameClockSample, GamepadAxis, GamepadRepeatSettings, InputEvent, InputResponse, KeyCode,
    KeyStroke, NavDirection, NodeId, PointerButton, PointerId, SeatId, UiTree, input::PointerPhase,
    layout::ViewportMetrics, paint::PaintCache, text::TextLayoutCache,
};
use fret_data::{
    DataStore, UiValue,
    frame::{SurfaceFrame, SurfaceFrameInput},
    parse_blueprint,
    patch::MountedBlueprint,
};
use fret_render::DrawList;

struct Scene {
    tree: UiTree,
    store: DataStore,
    base: BaseRuntime,
    mount: MountedBlueprint,
    text: TextLayoutCache,
    paint_cache: PaintCache,
    draw_list: DrawList,
}

impl Scene {
    fn new(source: &str) -> Self {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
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
            text: TextLayoutCache::new(),
            paint_cache: PaintCache::default(),
            draw_list: DrawList::new(),
        };
        scene.step(0.0, None);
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

    fn value(&self, key: &str) -> &UiValue {
        let id = self.base.control(self.node(key)).unwrap();
        self.base.state(id).unwrap().accepted_value()
    }

    fn set(&mut self, path: &str, value: bool) {
        let path = self.store.path(path);
        assert!(self.store.set(path, UiValue::Bool(value)));
    }

    fn flush(&mut self) {
        self.base
            .flush(&mut self.tree, &mut self.store, &mut self.mount)
            .unwrap();
    }

    fn step(&mut self, dt: f32, clock: Option<FrameClockSample>) {
        let mut input =
            SurfaceFrameInput::new(self.root(), ViewportMetrics::new([480.0, 360.0]), 1.0, dt);
        if let Some(clock) = clock {
            input = input.with_clock(clock);
        }
        UiSurfaceRuntime::new(
            SurfaceFrame {
                tree: &mut self.tree,
                store: &mut self.store,
                text: &mut self.text,
                paint_cache: &mut self.paint_cache,
                draw_list: &mut self.draw_list,
            },
            &mut self.base,
        )
        .step(input, [&mut self.mount])
        .unwrap();
    }

    fn focus(&mut self, key: &str) {
        let (root, target) = (self.root(), self.node(key));
        assert!(self.tree.set_focus_in(root, target));
    }

    fn dispatch(&mut self, event: InputEvent) -> InputResponse {
        let root = self.root();
        self.base.dispatch(
            &mut self.tree,
            &mut self.store,
            root,
            event,
            Default::default(),
        )
    }

    fn key(&mut self, key: KeyCode) {
        let stroke = KeyStroke::logical(key, Default::default());
        assert!(
            self.dispatch(InputEvent::KeyDown {
                stroke: stroke.clone(),
                repeat: false
            })
            .consumed
        );
        self.dispatch(InputEvent::KeyUp { stroke });
    }

    fn click(&mut self, key: &str) {
        let rect = self.tree.visual_bounds(self.node(key)).unwrap();
        let point = [rect.x + rect.width / 2.0, rect.y + rect.height / 2.0];
        for phase in [
            PointerPhase::Down(PointerButton::Primary),
            PointerPhase::Up(PointerButton::Primary),
        ] {
            self.dispatch(phase.at(PointerId::Mouse, point));
        }
    }
}

#[test]
fn projected_toggle_is_a_spatial_navigation_and_recovery_candidate() {
    let mut scene = Scene::new(
        r#"
        @fret(1)
        template Main {
            row {
                button { key: "start"; width: 40px; height: 32px }
                toggle {
                    box @part(trigger) { key: "toggle-trigger"; width: 40px; height: 32px }
                }
            }
        }
    "#,
    );
    let trigger = scene.node("toggle-trigger");
    scene.focus("start");
    scene.key(KeyCode::Arrow(NavDirection::Right));
    assert_eq!(scene.tree.focused(), Some(trigger));

    scene.focus("start");
    let start = scene.node("start");
    scene.tree.set_control_hidden(start, true);
    assert_eq!(scene.tree.focused(), Some(trigger));
}

#[test]
fn popover_click_through_closes_and_activates_the_external_checkbox_once() {
    let mut scene = Scene::new(
        r#"
        @fret(1)
        template Main {
            row { gap: 180px
                popover { key: "popover"; default-open: true
                    box @part(trigger) { width: 80px; height: 32px }
                    box @part(content) { key: "panel"; width: 96px; height: 64px }
                }
                checkbox { key: "checkbox"; default-value: false
                    box @part(trigger) { key: "check"; width: 80px; height: 32px }
                }
            }
        }
    "#,
    );
    let panel = scene.node("panel");
    let checkbox = scene.base.control(scene.node("checkbox")).unwrap();
    let previous = scene.base.state(checkbox).unwrap().revision();
    assert!(scene.tree.layer_open_generation(panel).is_some());
    assert_eq!(scene.value("checkbox"), &UiValue::Bool(false));
    scene.click("check");
    assert!(scene.tree.layer_open_generation(panel).is_none());
    assert_eq!(scene.value("checkbox"), &UiValue::Bool(true));
    assert_eq!(scene.base.state(checkbox).unwrap().revision(), previous + 1);
}

#[test]
fn modal_backdrop_dismissal_blocks_background_checkbox_activation() {
    let mut scene = Scene::new(
        r#"
        @fret(1)
        template Main {
            col {
                checkbox { key: "checkbox"; default-value: false
                    box @part(trigger) { key: "check"; width: 80px; height: 32px }
                }
                dialog { default-open: true; dismiss-on-backdrop: true
                    box @part(content) { key: "panel"; width: 96px; height: 64px }
                }
            }
        }
    "#,
    );
    let panel = scene.node("panel");
    assert!(scene.tree.layer_open_generation(panel).is_some());
    scene.click("check");
    assert!(scene.tree.layer_open_generation(panel).is_none());
    assert_eq!(scene.value("checkbox"), &UiValue::Bool(false));
}

#[test]
fn late_popover_close_receipt_preserves_a_new_child_dialog() {
    let mut scene = Scene::new(
        r#"
        @fret(1)
        extern parent_open: Bool = "parent_open"
        extern child_open: Bool = "child_open"
        action request_close(Bool) = "request_close"
        template Main {
            box {
                popover {
                    key: "parent"; open: parent_open
                    on open_change(open) => emit request_close(open)
                    button @part(trigger) { key: "anchor"; width: 80px; height: 32px }
                    col @part(content) { key: "parent-panel"; width: 180px; height: 100px
                        dialog {
                            open <=> child_open
                            button @part(trigger) { width: 96px; height: 32px }
                            box @part(content) { key: "child-panel"; width: 125px; height: 72px
                                button @part(close) { key: "close"; width: 60px; height: 30px }
                            }
                        }
                    }
                }
            }
        }
    "#,
    );
    scene.set("parent_open", true);
    scene.set("child_open", false);
    scene.step(0.0, None);
    let parent = scene.node("parent-panel");
    let child = scene.node("child-panel");
    let parent_opening = scene.tree.layer_open_generation(parent).unwrap();
    scene.focus("anchor");
    scene.key(KeyCode::Escape);
    let receipt = scene
        .store
        .publish_frame(&mut scene.tree, [])
        .unwrap()
        .into_actions()
        .find_map(|action| scene.base.edit_key_for_action(&action))
        .expect("Escape must request a controlled close");
    assert_eq!(
        scene.tree.layer_open_generation(parent),
        Some(parent_opening)
    );

    scene.set("child_open", true);
    scene.step(0.0, None);
    let child_opening = scene.tree.layer_open_generation(child).unwrap();
    assert!(
        scene
            .tree
            .layers()
            .paint_order()
            .any(|layer| layer.root == child && layer.parent_layer == Some(parent))
    );
    let focus = scene.tree.focused();
    let settled = scene.base.acknowledge_write(
        &mut scene.tree,
        &mut scene.store,
        receipt,
        WriteOutcome::Accepted {
            canonical: UiValue::Bool(false),
            revision: 100,
        },
    );
    assert_eq!(scene.tree.layer_open_generation(child), Some(child_opening));
    assert_eq!(
        scene.tree.layer_open_generation(parent),
        Some(parent_opening)
    );
    assert_eq!(scene.tree.focused(), focus);
    assert_eq!(scene.value("parent"), &UiValue::Bool(true));
    assert!(!settled, "opening the child must cancel the pending edit");

    scene.set("parent_open", false);
    scene.flush();
    assert!(scene.tree.layer_open_generation(parent).is_none());
    assert!(scene.tree.layer_open_generation(child).is_none());
}

#[test]
fn read_only_dialog_releases_focus_when_its_close_wrapper_becomes_unavailable() {
    for prop in [
        r#"display: blocked ? "none" : "flex""#,
        "aria-hidden: blocked",
        "disabled: blocked",
    ] {
        let mut scene = Scene::new(&format!(
            r#"
            @fret(1)
            extern shown: Bool = "shown"
            extern blocked: Bool = "blocked"
            action close() = "close"
            template Main {{
                col {{
                    button {{ key: "background"; width: 80px; height: 32px }}
                    dialog {{
                        key: "dialog"; open: shown
                        dismiss-on-escape: false; dismiss-on-backdrop: false
                        box @part(content) {{ key: "panel"; width: 200px; height: 100px
                            box {{ {prop}
                                button @part(authored-close) {{
                                    key: "close"; width: 60px; height: 30px
                                    on click => emit close()
                                }}
                            }}
                        }}
                    }}
                }}
            }}
        "#
        ));
        let panel = scene.node("panel");
        scene.focus("background");
        scene.set("blocked", false);
        scene.set("shown", true);
        scene.flush();
        assert!(scene.tree.layer_open_generation(panel).is_some(), "{prop}");
        scene.focus("close");

        scene.set("blocked", true);
        scene.flush();
        assert!(scene.tree.layer_open_generation(panel).is_none(), "{prop}");
        assert_eq!(
            scene.tree.focused(),
            Some(scene.node("background")),
            "{prop}"
        );
        assert_eq!(scene.value("dialog"), &UiValue::Bool(true));

        scene.set("blocked", false);
        scene.flush();
        assert!(scene.tree.layer_open_generation(panel).is_some(), "{prop}");
    }
}

const CAROUSEL: &str = r#"
    @fret(1)
    template Main {
        carousel { key: "carousel"
            box @part(slide) { height: 100px
                toggle { box @part(trigger) { key: "first"; width: 40px; height: 32px } }
            }
            box @part(slide) { height: 100px
                toggle { box @part(trigger) { key: "second"; width: 40px; height: 32px } }
            }
            box @part(slide) { height: 100px }
            button @part(dot) { key: "first-dot"; width: 24px; height: 24px }
            button @part(dot) { width: 24px; height: 24px }
            button @part(dot) { width: 24px; height: 24px }
        }
    }
"#;

#[test]
fn carousel_handles_direction_keys_claimed_above_a_focused_toggle() {
    let mut scene = Scene::new(CAROUSEL);
    assert_eq!(scene.value("carousel"), &UiValue::I64(1));
    scene.focus("first");
    scene.key(KeyCode::Arrow(NavDirection::Right));
    assert_eq!(scene.value("carousel"), &UiValue::I64(2));
    scene.focus("second");
    scene.key(KeyCode::Arrow(NavDirection::Left));
    assert_eq!(scene.value("carousel"), &UiValue::I64(1));
}

#[test]
fn frame_ticked_gamepad_stick_routes_initial_and_repeated_navigation_to_base() {
    for clocked in [false, true] {
        let mut scene = Scene::new(CAROUSEL);
        let clock = |epoch, millis: u64, dt| {
            clocked.then(|| FrameClockSample {
                frame_epoch: epoch,
                monotonic_ns: millis * 1_000_000,
                dt_seconds: dt,
            })
        };
        let seat = SeatId(1);
        assert!(scene.tree.set_gamepad_repeat_settings(
            seat,
            GamepadRepeatSettings {
                initial_delay: Duration::from_millis(100),
                ..Default::default()
            }
        ));
        let (root, dot) = (scene.root(), scene.node("first-dot"));
        assert!(scene.tree.set_focus_for_seat(root, seat, dot));
        let stick = |value| InputEvent::GamepadAxis {
            seat,
            axis: GamepadAxis::LeftStickX,
            value,
        };
        scene.dispatch(stick(1.0));
        assert_eq!(scene.value("carousel"), &UiValue::I64(1));
        scene.step(0.0, clock(1, 0, 0.0));
        assert_eq!(scene.value("carousel"), &UiValue::I64(2));
        scene.step(0.05, clock(2, 50, 0.05));
        assert_eq!(scene.value("carousel"), &UiValue::I64(2));
        scene.step(0.051, clock(3, 101, 0.051));
        assert_eq!(scene.value("carousel"), &UiValue::I64(3));
        scene.dispatch(stick(0.0));
        scene.step(0.5, clock(4, 601, 0.5));
        assert_eq!(scene.value("carousel"), &UiValue::I64(3));
    }
}

#[test]
fn zero_delay_stick_navigation_advances_once_per_shared_frame() {
    let mut scene = Scene::new(
        r#"
        @fret(1)
        template Main {
            row {
                toggle { box @part(trigger) { key: "first"; width: 40px; height: 32px } }
                button { key: "second"; width: 40px; height: 32px }
                button { key: "third"; width: 40px; height: 32px }
            }
        }
    "#,
    );
    let seat = SeatId::PRIMARY;
    assert!(scene.tree.set_gamepad_repeat_settings(
        seat,
        GamepadRepeatSettings {
            initial_delay: Duration::ZERO,
            ..Default::default()
        }
    ));
    scene.focus("first");
    scene.dispatch(InputEvent::GamepadAxis {
        seat,
        axis: GamepadAxis::LeftStickX,
        value: 1.0,
    });
    let clock = FrameClockSample {
        frame_epoch: 1,
        monotonic_ns: 0,
        dt_seconds: 0.0,
    };
    scene.step(0.0, Some(clock));
    assert_eq!(scene.tree.focused(), Some(scene.node("second")));
    scene.step(0.0, Some(clock));
    assert_eq!(scene.tree.focused(), Some(scene.node("second")));
    scene.step(
        0.0,
        Some(FrameClockSample {
            frame_epoch: 2,
            ..clock
        }),
    );
    assert_eq!(scene.tree.focused(), Some(scene.node("third")));
}
