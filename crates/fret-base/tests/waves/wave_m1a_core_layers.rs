use std::time::Duration;

use fret_base::{BaseRuntime, UiSurfaceRuntime, WriteOutcome};
use fret_core::{
    FrameClockSample, GamepadAxis, GamepadRepeatSettings, InputEvent, InputResponse, KeyCode,
    KeyStroke, NavDirection, NodeId, SeatId, UiTree, layout::ViewportMetrics, paint::PaintCache,
    text::TextLayoutCache,
};
use fret_data::{
    DataStore, UiValue,
    frame::{SurfaceFrame, SurfaceFrameInput},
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
        Self::with_externs(source, &[])
    }

    fn with_externs(source: &str, extern_paths: &[&str]) -> Self {
        let mut store = DataStore::new();
        for path in extern_paths {
            store.path(path);
        }
        let (base, tree, store, mount) = crate::common::mount(source, "Main", store);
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
        let path = self.store.find_path(path).unwrap();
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
        let point = crate::common::center(&self.tree, self.node(key));
        for event in crate::common::click_events(point) {
            self.dispatch(event);
        }
    }
}

#[test]
fn projected_toggle_is_a_spatial_navigation_and_recovery_candidate() {
    let mut scene = Scene::new(
        r#"
    @fret(1)
    export component Main() {
        row {
            button(key: "start", w: 40px, h: 32px)
            toggle {
                row(key: "toggle-trigger", w: 40px, h: 32px) as export part trigger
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
    export component Main() {
        row(gap: 180px) {
            popover(key: "popover", default_open: true) {
                row(w: 80px, h: 32px) as export part trigger
                row(key: "panel", w: 96px, h: 64px) as export part content
            }
            checkbox(key: "checkbox", default_value: false) {
                row(key: "check", w: 80px, h: 32px) as export part trigger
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
    export component Main() {
        col {
            checkbox(key: "checkbox", default_value: false) {
                row(key: "check", w: 80px, h: 32px) as export part trigger
            }
            dialog(default_open: true, dismiss_on_backdrop: true) {
                row(key: "panel", w: 96px, h: 64px) as export part content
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
    let mut scene = Scene::with_externs(
        r#"
    @fret(1)
    extern parent_open: Bool = "parent_open"
    extern child_open: Bool = "child_open"
    action request_close(Bool) = "request_close"
    export component Main() {
        row {
            popover(key: "parent", open: parent_open) {
                on open_change(open) => emit request_close(open)
                button(key: "anchor", w: 80px, h: 32px) as export part trigger
                col(key: "parent-panel", w: 180px, h: 100px) as export part content {
                    dialog(open <=> child_open) {
                        button(w: 96px, h: 32px) as export part trigger
                        row(key: "child-panel", w: 125px, h: 72px) as export part content {
                            button(key: "close", w: 60px, h: 30px) as export part close
                        }
                    }
                }
            }
        }
    }
    "#,
        &["parent_open", "child_open"],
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
        "display: blocked ? .none : .auto",
        "a11y: blocked ? .decorative : .auto",
        "disabled: blocked",
    ] {
        let mut scene = Scene::with_externs(
            &format!(
                r#"
        @fret(1)
        extern shown: Bool = "shown"
        extern blocked: Bool = "blocked"
        action close() = "close"
        export component Main() {{
            col {{
                button(key: "background", w: 80px, h: 32px)
                dialog(key: "dialog", open: shown, dismiss_on_escape: false, dismiss_on_backdrop: false) {{
                    row(key: "panel", w: 200px, h: 100px) as export part content {{
                        row({prop}) {{
                            button(key: "close", w: 60px, h: 30px) as export part authored_close {{
                                on click => emit close()
                            }}
                        }}
                    }}
                }}
            }}
        }}
        "#
            ),
            &["shown", "blocked"],
        );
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
export component Main() {
    carousel(key: "carousel") {
        row(h: 100px) as export part slide {
            toggle {
                row(key: "first", w: 40px, h: 32px) as export part trigger
            }
        }
        row(h: 100px) as export part slide {
            toggle {
                row(key: "second", w: 40px, h: 32px) as export part trigger
            }
        }
        row(h: 100px) as export part slide
        button(key: "first-dot", w: 24px, h: 24px) as export part dot
        button(w: 24px, h: 24px) as export part dot
        button(w: 24px, h: 24px) as export part dot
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
    export component Main() {
        row {
            toggle {
                row(key: "first", w: 40px, h: 32px) as export part trigger
            }
            button(key: "second", w: 40px, h: 32px)
            button(key: "third", w: 40px, h: 32px)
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
