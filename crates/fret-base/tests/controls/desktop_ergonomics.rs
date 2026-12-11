use crate::fixture::find_by_key;

use std::time::Duration;

use fret_base::{BaseRuntime, ControlId, Toast, ToastId, ToastTimer, UiSurfaceRuntime, WakeDemand};
use fret_core::{
    InputDeviceId, InputEvent, InputResponse, InputRoutePolicy, InputRoutingVerdict, KeyCode,
    KeyStroke, NodeId, PointerButton, PointerId, PseudoState, UiAction, UiTree,
    input::PointerPhase,
    layout::{LayoutPass, ViewportMetrics},
    semantics::{SemanticsActions, SemanticsFlags, SemanticsRole},
    text::TextLayoutCache,
};
use fret_data::{
    DataStore, UiValue,
    frame::{SurfaceFrame, SurfaceFrameInput, SurfaceFrameResult},
    patch::MountedBlueprint,
};
use fret_render::Rect;

struct Scene {
    base: BaseRuntime,
    tree: UiTree,
    store: DataStore,
    mount: MountedBlueprint,
    text: TextLayoutCache,
}

impl Scene {
    fn new(source: &str, values: &[(&str, UiValue)]) -> Self {
        let mut scene = Self::mount(source, values);
        scene.layout();
        scene
    }

    fn mount(source: &str, values: &[(&str, UiValue)]) -> Self {
        let mut store = DataStore::new();
        for (path, value) in values {
            let path = store.path(path);
            assert!(store.set(path, value.clone()));
        }
        let (base, tree, store, mount) = crate::common::mount(source, "Main", store);
        let mut text = TextLayoutCache::new();
        text.register_font_bytes(ttf_noto_sans::REGULAR);
        Self {
            base,
            tree,
            store,
            mount,
            text,
        }
    }

    fn root(&self) -> NodeId {
        self.mount.root()
    }

    fn node(&self, key: &str) -> NodeId {
        find_by_key(&self.tree, &self.store, &self.mount, self.root(), key).unwrap()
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
        self.layout_at([480.0, 320.0]);
    }

    fn layout_at(&mut self, size: [f32; 2]) {
        for _ in 0..2 {
            self.tree
                .layout(LayoutPass::new(ViewportMetrics::new(size)).with_text(&mut self.text, 1.0));
            self.base
                .sync_layout_with_text(&mut self.tree, &mut self.text);
        }
    }

    fn frame(&mut self, millis: u64) -> SurfaceFrameResult {
        let input = SurfaceFrameInput::new(
            self.root(),
            ViewportMetrics::new([480.0, 320.0]),
            1.0,
            Duration::from_millis(millis).as_secs_f32(),
        );
        UiSurfaceRuntime::new(
            SurfaceFrame {
                tree: &mut self.tree,
                store: &mut self.store,
                text: &mut self.text,
                paint_cache: &mut Default::default(),
                draw_list: &mut Default::default(),
            },
            &mut self.base,
        )
        .step(input, [&mut self.mount])
        .unwrap()
    }

    fn set(&mut self, path: &str, value: UiValue) {
        let path = self.store.path(path);
        assert!(self.store.set(path, value));
        self.base
            .flush(&mut self.tree, &mut self.store, &mut self.mount)
            .unwrap();
        self.layout();
    }

    fn input(&mut self, event: InputEvent) -> InputResponse {
        let root = self.root();
        self.base.dispatch(
            &mut self.tree,
            &mut self.store,
            root,
            event,
            Default::default(),
        )
    }

    fn pointer(&mut self, phase: PointerPhase, point: [f32; 2]) -> InputResponse {
        self.input(phase.at(PointerId::Mouse, point))
    }

    fn hover(&mut self, point: [f32; 2]) -> InputResponse {
        self.pointer(PointerPhase::Move([0.0, 0.0]), point)
    }

    fn click(&mut self, point: [f32; 2]) -> bool {
        self.pointer(PointerPhase::Down(PointerButton::Primary), point);
        self.pointer(PointerPhase::Up(PointerButton::Primary), point)
            .consumed
    }

    fn key(&mut self, key: KeyCode) {
        let stroke = KeyStroke::logical(key, Default::default());
        self.input(InputEvent::KeyDown {
            stroke: stroke.clone(),
            repeat: false,
        });
        self.input(InputEvent::KeyUp { stroke });
    }

    fn leave(&mut self) {
        self.input(InputEvent::PointerLeave {
            id: PointerId::Mouse,
        });
        self.layout();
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
}

const TABS: &str = r#"
@fret(1)
extern first: Bool = "first"
extern second: Bool = "second"
extern wider: Bool = "wider"
action close(String) = "close"
component ClosableTabs() wraps headless::Tabs {
    event close(key: String)
    tabs(key: "tabs", default_value: "one", lock_close_width: true) {
        row(key: "strip", w: 310px, h: 30px) as export part strip {
            if first {
                row(key: "one", item_key: "one", align_x: .end, w: 1fr) as export part tab {
                    row(key: "close-one", w: 22px, h: 30px, a11y_label: "Close one") as export part close
                }
            }
            if second {
                row(key: "two", item_key: "two", align_x: .end, w: 1fr) as export part tab {
                    row(key: "close-two", w: 22px, h: 30px, a11y_label: "Close two") as export part close
                }
            }
            row(
                key: "three",
                item_key: "three",
                align_x: .end,
                w: clamp(wider ? 45px : 25px, 1fr, .unbounded),
            ) as export part tab {
                row(key: "close-three", w: 22px, h: 30px, a11y_label: "Close three") as export part close
            }
        }
        row(key: "panel", item_key: "three", h: 20px) as export part panel
    }
}
export component Main() {
    col {
        ClosableTabs {
            on close(key: closed) => emit close(closed)
        }
        button(key: "outside", w: 100px, h: 30px)
    }
}
"#;

fn tabs() -> Scene {
    Scene::new(
        TABS,
        &[
            ("first", true.into()),
            ("second", true.into()),
            ("wider", false.into()),
        ],
    )
}

fn assert_tab_closed(scene: &mut Scene, tab: &str) {
    let actions = scene
        .store
        .publish_frame(&mut scene.tree, [])
        .unwrap()
        .into_actions()
        .collect::<Vec<_>>();
    assert!(
        matches!(actions.as_slice(), [UiAction::Trigger { payload: Some(key), .. }]
        if key.as_str() == Some(tab))
    );
}

#[test]
fn tab_close_button_locks_remaining_geometry_until_pointer_leave() {
    let mut scene = tabs();
    let one_width = scene.bounds("one").width;
    let three_width = scene.bounds("three").width;
    let three = scene.node("three");
    let hit = scene.point("close-one");
    assert!(scene.click(hit));
    assert_tab_closed(&mut scene, "one");
    scene.set("first", false.into());
    assert_eq!(scene.bounds("two").width, one_width);
    assert_eq!(scene.bounds("three").width, three_width);
    assert_eq!(scene.tree.focused(), Some(scene.node("two")));
    assert_eq!(scene.point("close-two"), hit);

    assert!(scene.click(hit));
    assert_tab_closed(&mut scene, "two");
    scene.set("second", false.into());
    assert_eq!(scene.tree.focused(), Some(three));
    scene.set("wider", true.into());
    assert_eq!(scene.bounds("three").width, three_width);
    let semantic = scene.tree.semantic_node(three).unwrap();
    assert_eq!(semantic.role, SemanticsRole::Tab);
    assert!(semantic.flags.contains(SemanticsFlags::SELECTED));

    scene.leave();
    assert_eq!(scene.bounds("three").width, 310.0);
    let style = scene.tree.style(three).unwrap();
    assert_eq!(
        style.w,
        Some(fret_core::layout::AxisSizing::ClampFr {
            min: fret_core::layout::Length::Px(45.0),
            fr: 1.0,
            max: None,
        })
    );
    assert_eq!(scene.tree.focused(), Some(three));
}

#[test]
fn tab_close_width_lock_waits_for_the_mouse_that_closed_the_tab() {
    let mut scene = tabs();
    let width = scene.bounds("three").width;
    let point = scene.point("close-one");
    let pointer = PointerId::Mouse;
    let device = InputDeviceId(17);
    let surface = scene.root();
    let input = |scene: &mut Scene, event| {
        scene.base.dispatch_for_pointer(
            &mut scene.tree,
            &mut scene.store,
            surface,
            event,
            Default::default(),
            (Some(device), None),
        )
    };
    input(
        &mut scene,
        PointerPhase::Down(PointerButton::Primary).at(pointer, point),
    );
    assert!(
        input(
            &mut scene,
            PointerPhase::Up(PointerButton::Primary).at(pointer, point),
        )
        .consumed
    );
    assert_tab_closed(&mut scene, "one");
    scene.set("first", false.into());
    assert_eq!(scene.bounds("three").width, width);

    scene.leave();
    assert_eq!(scene.bounds("three").width, width);

    input(&mut scene, InputEvent::PointerLeave { id: pointer });
    scene.layout();
    assert!(scene.bounds("three").width > width);
}

#[test]
fn keyboard_tab_close_reflows_with_the_pointer_still_in_the_strip() {
    let mut scene = tabs();
    let previous = scene.bounds("three").width;
    scene.hover(scene.point("close-one"));
    assert!(scene.tree.set_focus_in(scene.root(), scene.node("one")));
    scene.key(KeyCode::Delete);
    assert_tab_closed(&mut scene, "one");
    scene.set("first", false.into());
    assert!(scene.bounds("three").width > previous);
}

#[test]
fn tab_close_lock_releases_on_engine_only_move_window_blur_and_viewport_resize() {
    for release in ["move", "blur", "resize"] {
        let mut scene = tabs();
        let width = scene.bounds("three").width;
        assert!(scene.click(scene.point("close-one")));
        assert_tab_closed(&mut scene, "one");
        scene.set("first", false.into());
        assert_eq!(scene.bounds("three").width, width);

        if release == "resize" {
            scene.layout_at([500.0, 320.0]);
        } else {
            if release == "move" {
                let outside = scene.node("outside");
                scene
                    .tree
                    .set_active_stack_scope(outside, Some(InputRoutePolicy::EngineOnly))
                    .unwrap();
                let response = scene.hover(scene.point("outside"));
                assert_eq!(response.verdict, InputRoutingVerdict::PassToEngine);
            } else {
                scene.input(InputEvent::WindowFocus(false));
            }
            scene.layout();
        }
        assert!(scene.bounds("three").width > width, "{release}");
    }
}

#[test]
fn tab_close_lock_releases_when_the_mount_is_cancelled_or_reset() {
    use fret_core::layout::{AxisSizing, Length};

    for hard_reset in [false, true] {
        let mut scene = tabs();
        let three = scene.node("three");
        let width = scene.bounds("three").width;
        assert!(scene.click(scene.point("close-one")));
        assert_tab_closed(&mut scene, "one");
        scene.set("first", false.into());
        scene.set("wider", true.into());
        assert_eq!(
            scene.tree.style(three).unwrap().w,
            Some(AxisSizing::Fixed(Length::Px(width)))
        );

        if hard_reset {
            scene
                .base
                .hard_reset_mount_state(&mut scene.tree, &mut scene.store, &mut scene.mount)
                .unwrap();
        } else {
            scene.base.cancel_mount_edits(&mut scene.tree, &scene.mount);
        }

        assert_eq!(
            scene.tree.style(three).unwrap().w,
            Some(AxisSizing::ClampFr {
                min: Length::Px(45.0),
                fr: 1.0,
                max: None,
            })
        );
        scene.layout();
        assert!(scene.bounds("three").width > width);
    }
}

const TOASTS: &str = r#"
@fret(1)
export component Main() {
    col {
        toast_viewport(key: "deck", default_expanded: true, w: 140px, hit: .passthrough) {
            col(w: 140px, gap: 16px, hit: .passthrough) {
                row(key: "a", h: 30px) as export part item {
                    row(key: "dismiss-a", w: 32px, h: 30px, a11y_label: "Dismiss") as export part toast_dismiss
                    text("") as export part message
                }
                row(key: "b", h: 40px) as export part item {
                    row(key: "dismiss-b", w: 32px, h: 40px, a11y_label: "Dismiss") as export part toast_dismiss
                    text("") as export part message
                }
                row(key: "c", h: 30px) as export part item {
                    row(key: "dismiss-c", w: 32px, h: 30px, a11y_label: "Dismiss") as export part toast_dismiss
                    text("") as export part message
                }
            }
        }
        button(key: "outside", w: 100px, h: 30px)
    }
}
"#;

fn toasts(scene: &mut Scene, timeout: Option<Duration>) -> (ControlId, [ToastId; 4]) {
    let deck = scene.base.control(scene.node("deck")).unwrap();
    let ids = ["First", "Second", "Third", "Queued"].map(|message| {
        scene
            .base
            .push_toast(&mut scene.tree, deck, Toast::new(message, timeout))
            .unwrap()
    });
    scene.layout();
    (deck, ids)
}

#[test]
fn expanded_toast_pause_bridges_a_non_hittable_gap() {
    let mut scene = Scene::new(TOASTS, &[]);
    let timeout = Duration::from_millis(400);
    let (deck, _) = toasts(&mut scene, Some(timeout));
    let card = scene.bounds("a");
    let gap = [
        card.x + 10.0,
        (card.y + card.height + scene.bounds("b").y) / 2.0,
    ];
    scene.hover(scene.point("a"));
    assert_eq!(
        scene.base.toast_presentations(deck).next().unwrap().timer,
        ToastTimer::Paused(timeout)
    );
    assert_ne!(scene.hover(gap).target, Some(scene.node("deck")));
    scene.advance(600);
    assert_eq!(
        scene.base.toast_presentations(deck).next().unwrap().timer,
        ToastTimer::Paused(timeout)
    );
    scene.hover(scene.point("outside"));
    assert_eq!(
        scene.base.toast_presentations(deck).next().unwrap().timer,
        ToastTimer::Running(timeout)
    );
    scene.advance(400);
    assert_eq!(scene.base.toast_presentations(deck).count(), 1);
}

#[test]
fn engine_only_toast_pointer_movement_clears_the_bridge_and_releases_deferred_slots() {
    let mut scene = Scene::new(TOASTS, &[]);
    let timeout = Duration::from_millis(400);
    let (deck, [first, second, _, queued]) = toasts(&mut scene, Some(timeout));
    let a = scene.node("a");
    let b = scene.node("b");
    let outside = scene.node("outside");
    scene
        .tree
        .set_active_stack_scope(outside, Some(InputRoutePolicy::EngineOnly))
        .unwrap();
    let old_b = scene.bounds("b");
    assert!(scene.click(scene.point("dismiss-a")));
    scene.layout();
    assert_eq!(scene.bounds("b"), old_b);
    assert_eq!(scene.tree.state_attr(b, "data-stack-depth"), Some("1"));
    let held: Vec<_> = scene
        .base
        .toast_presentations(deck)
        .map(|toast| (toast.id, toast.node))
        .collect();
    assert!(!held.iter().any(|&(id, _)| id == first));
    assert!(held.contains(&(queued, None)));

    let response = scene.hover(scene.point("outside"));
    assert_eq!(response.verdict, InputRoutingVerdict::PassToEngine);
    assert!(!response.consumed);
    scene.layout();
    assert_eq!(scene.tree.state_attr(b, "data-stack-depth"), Some("0"));
    assert!(
        scene
            .base
            .toast_presentations(deck)
            .any(|toast| toast.id == queued && toast.node == Some(a))
    );
    assert_eq!(
        scene.base.toast_presentations(deck).next().unwrap().id,
        second
    );
    assert!(scene.tree.set_focus_in(scene.root(), outside));
    scene.layout();
    assert_eq!(
        scene.base.toast_presentations(deck).next().unwrap().timer,
        ToastTimer::Running(timeout)
    );
}

#[test]
fn pointer_dismissal_keeps_toast_positions_and_retires_interaction_before_reflow() {
    let mut scene = Scene::new(TOASTS, &[]);
    let (deck, [a, b, c, queued]) = toasts(&mut scene, None);
    let old_b = scene.bounds("b");
    let old_c = scene.bounds("c");
    let close_b = scene.point("dismiss-b");
    let dismiss_a = scene.node("dismiss-a");
    let old_semantics = scene.tree.semantics_id(dismiss_a);
    assert!(scene.click(scene.point("dismiss-a")));
    scene.layout();
    assert_eq!(scene.bounds("b"), old_b);
    assert_eq!(scene.bounds("c"), old_c);
    assert_eq!(scene.tree.focused(), Some(scene.node("dismiss-b")));
    assert!(
        scene
            .tree
            .semantic_flags(dismiss_a)
            .contains(SemanticsFlags::HIDDEN)
    );
    assert!(!scene.tree.semantic_action_allowed(
        scene.root(),
        dismiss_a,
        SemanticsActions::ACTIVATE
    ));
    assert!(
        scene
            .base
            .toast_presentations(deck)
            .all(|toast| toast.id != a)
    );
    assert!(
        scene
            .base
            .toast_presentations(deck)
            .any(|toast| toast.id == queued && toast.node.is_none())
    );

    assert!(scene.click(close_b));
    scene.layout();
    assert_eq!(scene.bounds("c"), old_c);
    assert!(
        scene
            .base
            .toast_presentations(deck)
            .all(|toast| toast.id != b)
    );
    assert_eq!(scene.tree.focused(), Some(scene.node("dismiss-c")));

    scene.leave();
    assert!(scene.bounds("c").y < old_c.y);
    assert_eq!(scene.tree.focused(), Some(scene.node("dismiss-c")));
    assert_eq!(scene.tree.node_for_semantics_id(old_semantics), None);
    let assignments: Vec<_> = scene
        .base
        .toast_presentations(deck)
        .map(|toast| (toast.id, toast.node))
        .collect();
    assert_eq!(
        assignments,
        [(c, Some(scene.node("c"))), (queued, Some(scene.node("a")))]
    );
}

#[test]
fn toast_grid_retains_its_row_after_exit_motion_parks() {
    let source = TOASTS
        .replace(
            "export component Main() {",
            r#"
extern readonly first_card_depth: Int
extern readonly second_card_depth: Int
extern readonly third_card_depth: Int
fn grid_row_for_depth(depth: Int) -> Int = match depth { 0 => 3, 1 => 2, _ => 1 }
keyframes dismiss_card {
    from { opacity: 0.8 }
    to { opacity: 0 }
}
skin DismissCard {
    @animation(frames: dismiss_card, track: "dismiss", duration: 100ms, curve: .linear, phase: .exit)
}
export component Main() {"#,
        )
        .replace(
            "col(w: 140px, gap: 16px, hit: .passthrough)",
            "grid(w: 140px, cols: [1fr], gap_y: 16px, hit: .passthrough)",
        )
        .replace(r#"key: "a", h: 30px"#, r#"key: "a", skin: DismissCard, w: 100%, h: 30px, opacity: 0.8, grid_row: grid_row_for_depth(first_card_depth)"#)
        .replace(r#"key: "b", h: 40px"#, r#"key: "b", skin: DismissCard, w: 100%, h: 40px, opacity: 0.8, grid_row: grid_row_for_depth(second_card_depth)"#)
        .replace(r#"key: "c", h: 30px"#, r#"key: "c", skin: DismissCard, w: 100%, h: 30px, opacity: 0.8, grid_row: grid_row_for_depth(third_card_depth)"#);
    let depths = ["first_card_depth", "second_card_depth", "third_card_depth"];
    let values = std::array::from_fn::<_, 3, _>(|index| (depths[index], (index as i64).into()));
    let mut scene = Scene::new(&source, &values);
    let (deck, [_, _, _, queued]) = toasts(&mut scene, None);
    let slots = ["a", "b", "c"].map(|key| scene.node(key));
    let depth_paths = depths.map(|name| scene.store.path(name));
    let frame = |scene: &mut Scene, millis| {
        for (slot, depth_path) in slots.into_iter().zip(depth_paths) {
            let depth = scene
                .tree
                .state_attr(slot, "data-stack-depth")
                .unwrap()
                .parse::<i64>()
                .unwrap();
            let depth = UiValue::from(depth);
            if scene.store.get(depth_path) != Some(&depth) {
                assert!(scene.store.set(depth_path, depth));
            }
        }
        scene.frame(millis)
    };
    frame(&mut scene, 0);
    let b = scene.node("b");
    let old_b = scene.bounds("b");
    let old_a = scene.bounds("a");
    let a = scene.node("a");
    assert!(scene.click(scene.point("dismiss-a")));
    assert!(scene.tree.pseudo_state(a).contains(PseudoState::EXITING));
    frame(&mut scene, 50);
    assert_eq!(scene.bounds("b"), old_b);
    frame(&mut scene, 60);
    frame(&mut scene, 1);
    assert!(!scene.tree.pseudo_state(a).contains(PseudoState::EXITING));
    let parked = frame(&mut scene, 50);
    assert!(!parked.motion_busy);
    assert_eq!(scene.bounds("a"), old_a);
    assert_eq!(scene.bounds("b"), old_b);
    assert_eq!(scene.tree.style(a).unwrap().opacity, 0.0);
    assert_eq!(scene.tree.state_attr(b, "data-stack-depth"), Some("1"));
    assert_eq!(
        scene
            .base
            .surface_timer_wake_demand(&scene.tree, scene.root(), 161_000_000)
            .demand,
        WakeDemand::Parked
    );
    assert!(
        scene
            .base
            .toast_presentations(deck)
            .any(|toast| toast.id == queued && toast.node.is_none())
    );

    scene.leave();
    frame(&mut scene, 0);
    assert_eq!(scene.tree.state_attr(b, "data-stack-depth"), Some("0"));
    assert!(scene.bounds("b").y > old_b.y);
    assert_eq!(scene.tree.style(a).unwrap().opacity, 0.8);
    assert!(
        scene
            .base
            .toast_presentations(deck)
            .any(|toast| toast.id == queued && toast.node == Some(a))
    );
}

const TOOLTIP: &str = r#"
@fret(1)
extern wide: Bool = "wide"
export component Main() {
    col {
        tooltip(key: "tip", only_when_truncated: true, delay: 30ms) {
            row(key: "trigger", w: wide ? 360px : 66px, h: 36px, a11y_label: "Title") as export part trigger {
                text("A long, overflowing name", key: "label", truncate: true)
            }
            text("Full document name", key: "help") as export part content
        }
    }
}
"#;

#[test]
fn tooltip_checks_current_text_geometry_before_hover_presentation() {
    let mut scene = Scene::new(TOOLTIP, &[("wide", true.into())]);
    let trigger = scene.node("trigger");
    let help = scene.node("help");
    scene.hover(scene.point("trigger"));
    scene.advance(30);
    assert!(!scene.tree.layers().contains(help));
    assert_eq!(
        scene.tree.semantic_node(trigger).unwrap().described_by,
        None
    );
    scene.leave();

    scene.set("wide", false.into());
    scene.hover(scene.point("trigger"));
    scene.advance(30);
    assert!(scene.tree.layers().contains(help));
    assert_eq!(
        scene.tree.semantic_node(help).unwrap().role,
        SemanticsRole::Tooltip
    );
    assert_eq!(
        scene.tree.semantic_node(trigger).unwrap().described_by,
        Some(help)
    );
}

#[test]
fn tooltip_elision_gates_zero_delay_hover_on_the_standard_surface_frame() {
    let source = TOOLTIP.replace("delay: 30ms", "delay: 0ms");
    let mut scene = Scene::mount(&source, &[("wide", true.into())]);
    let tip = scene.base.control(scene.node("tip")).unwrap();
    let trigger = scene.node("trigger");
    let help = scene.node("help");
    assert!(!scene.frame(0).motion_busy);
    let bounds = scene.bounds("trigger");
    let point = [bounds.x + 10.0, bounds.y + bounds.height / 2.0];
    scene.hover(point);
    assert!(
        !scene
            .base
            .overlay_state(&scene.tree, tip)
            .unwrap()
            .requested_open
    );

    let wide = scene.store.path("wide");
    assert!(scene.store.set(wide, false.into()));
    scene.frame(0);
    scene.frame(0);
    assert!(scene.tree.layers().contains(help));
    assert_eq!(
        scene.tree.semantic_node(trigger).unwrap().described_by,
        Some(help)
    );

    assert!(scene.store.set(wide, true.into()));
    scene.frame(0);
    assert!(!scene.tree.layers().contains(help));
    assert_eq!(
        scene.tree.semantic_node(trigger).unwrap().described_by,
        None
    );
    scene.frame(500);
    scene.leave();
    scene.frame(0);
    assert!(
        !scene
            .base
            .overlay_state(&scene.tree, tip)
            .unwrap()
            .requested_open
    );

    assert!(scene.store.set(wide, false.into()));
    scene.frame(0);
    scene.hover(scene.point("trigger"));
    scene.frame(0);
    assert!(scene.tree.layers().contains(help));
}

#[test]
fn tooltip_detects_nowrap_clip_on_a_fixed_size_text_leaf() {
    for alignment in ["start", "end"] {
        let source = TOOLTIP.replace("delay: 30ms", "delay: 0ms").replace(
            "truncate: true",
            &format!("text_align: .{alignment}, w: 100%, h: 30px, overflow: .clip"),
        );
        let mut scene = Scene::mount(&source, &[("wide", false.into())]);
        let label = scene.node("label");
        assert!(
            scene
                .tree
                .node_mut(label)
                .unwrap()
                .apply_property("white-space", &"nowrap".into())
        );
        // Supply box geometry separately so the controller must measure the text.
        scene
            .tree
            .layout(LayoutPass::new(ViewportMetrics::new([480.0, 320.0])));
        let bounds = scene.tree.content_bounds(label).unwrap();
        assert_eq!(bounds.width, 66.0);
        assert_eq!(scene.tree.layout_metrics(label)[2], bounds.width);
        scene
            .base
            .sync_layout_with_text(&mut scene.tree, &mut scene.text);
        scene.hover(scene.point("trigger"));
        assert!(
            scene.tree.layers().contains(scene.node("help")),
            "{alignment}"
        );

        scene.leave();
        scene.set("wide", true.into());
        scene.hover(scene.point("trigger"));
        assert!(
            !scene.tree.layers().contains(scene.node("help")),
            "{alignment}"
        );
    }
}

#[test]
fn tooltip_ignores_overflow_sample_from_an_earlier_layout() {
    let source = TOOLTIP.replace("delay: 30ms", "delay: 0ms");
    let mut scene = Scene::new(&source, &[("wide", false.into())]);
    let tip = scene.base.control(scene.node("tip")).unwrap();
    let previous = scene.tree.settled_layout_revision();
    let wide = scene.store.path("wide");
    assert!(scene.store.set(wide, true.into()));
    scene
        .base
        .flush(&mut scene.tree, &mut scene.store, &mut scene.mount)
        .unwrap();
    scene.tree.layout(
        LayoutPass::new(ViewportMetrics::new([480.0, 320.0])).with_text(&mut scene.text, 1.0),
    );
    assert_ne!(scene.tree.settled_layout_revision(), previous);

    let bounds = scene.bounds("trigger");
    scene.hover([bounds.x + 10.0, bounds.y + bounds.height / 2.0]);
    let state = scene.base.overlay_state(&scene.tree, tip).unwrap();
    assert!(!state.requested_open);
    assert!(!state.presented);

    scene.set("wide", false.into());
    scene.advance(0);
    assert!(
        scene
            .base
            .overlay_state(&scene.tree, tip)
            .unwrap()
            .presented
    );
}

#[test]
fn tooltip_keeps_its_opening_across_geometry_only_placement_sync() {
    let mut scene = Scene::new(TOOLTIP, &[("wide", false.into())]);
    let help = scene.node("help");
    let trigger = scene.node("trigger");
    scene.hover(scene.point("trigger"));
    scene.advance(30);
    let opening = scene.tree.layer_open_generation(help).unwrap();
    let previous = scene.tree.settled_layout_revision();
    let mut layer = scene
        .tree
        .layers()
        .paint_order()
        .find(|layer| layer.root == help)
        .unwrap();
    layer.placement.as_mut().unwrap().gap += 2.0;
    let root = scene.root();
    assert!(scene.tree.update_open_layer(root, layer).unwrap());
    assert_ne!(scene.tree.settled_layout_revision(), previous);

    scene.base.sync_layout(&mut scene.tree);
    assert_eq!(scene.tree.layer_open_generation(help), Some(opening));
    assert_eq!(
        scene.tree.semantic_node(trigger).unwrap().described_by,
        Some(help)
    );
    scene.frame(0);
    assert_eq!(scene.tree.layer_open_generation(help), Some(opening));

    scene.set("wide", true.into());
    assert!(!scene.tree.layers().contains(help));
    assert_eq!(
        scene.tree.semantic_node(trigger).unwrap().described_by,
        None
    );
}

#[test]
fn tooltip_truncation_gates_keyboard_focus_and_pending_open_intent() {
    let mut scene = Scene::new(TOOLTIP, &[("wide", true.into())]);
    let trigger = scene.node("trigger");
    let help = scene.node("help");
    scene.key(KeyCode::Tab);
    assert_eq!(scene.tree.focused(), Some(trigger));
    assert!(!scene.tree.layers().contains(help));
    scene.set("wide", false.into());
    scene.advance(0);
    assert!(scene.tree.layers().contains(help));
    assert_eq!(scene.tree.focused(), Some(trigger));
    scene.key(KeyCode::Escape);
    assert!(!scene.tree.layers().contains(help));
    assert_eq!(scene.tree.focused(), Some(trigger));

    let source = TOOLTIP.replace(
        "only_when_truncated: true",
        "only_when_truncated: true, default_open: true",
    );
    let mut preset = Scene::new(&source, &[("wide", true.into())]);
    let id = preset.base.control(preset.node("tip")).unwrap();
    assert!(
        preset
            .base
            .overlay_state(&preset.tree, id)
            .unwrap()
            .requested_open
    );
    assert!(
        !preset
            .base
            .overlay_state(&preset.tree, id)
            .unwrap()
            .presented
    );
    preset.set("wide", false.into());
    assert!(
        preset
            .base
            .overlay_state(&preset.tree, id)
            .unwrap()
            .presented
    );
}

#[test]
fn tooltip_truncation_detects_line_limits_and_default_closed_tooltips_skip_probing() {
    let source = TOOLTIP.replace("truncate: true", "max_lines: 1");
    let mut wrapped = Scene::new(&source, &[("wide", false.into())]);
    wrapped.hover(wrapped.point("trigger"));
    wrapped.advance(30);
    assert!(wrapped.tree.layers().contains(wrapped.node("help")));

    let source = TOOLTIP.replace("only_when_truncated: true, ", "");
    let mut scene = Scene::new(&source, &[("wide", true.into())]);
    let mut cold = TextLayoutCache::new();
    cold.register_font_bytes(ttf_noto_sans::REGULAR);
    cold.track_reshapes(8);
    scene.tree.clear_dirty();
    scene.base.sync_layout_with_text(&mut scene.tree, &mut cold);
    assert_eq!(cold.drain_reshapes().0.count(), 0);
    assert!(scene.tree.dirty_nodes().is_empty());
    scene.hover(scene.point("trigger"));
    scene.advance(30);
    assert!(scene.tree.layers().contains(scene.node("help")));
}
