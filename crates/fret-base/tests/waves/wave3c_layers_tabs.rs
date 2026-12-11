use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use fret_base::{
    BaseRuntime, ControlEvent, ControlId, ControlInput, DismissAttempt, EditKey, FrameClockSample,
    Toast, ToastTimer, UiSurfaceRuntime, WakeDemand, WakeReason, WriteOutcome, WriteRejection,
    WriterAuthority,
};
use fret_core::{
    ChangeReason, ChangeSource, DirtyFlags, EditMode, EditPhase, FrameDiagnosticRecord,
    FrameDiagnosticSink, FrameStage, InputEvent, KeyCode, KeyStroke, NavDirection, NodeId,
    NodeKind, NodeStyle, PhysicalSequenceId, PointerButton, PointerId, PseudoState, ScrollPhase,
    ScrollSample, ScrollSourceId, SeatId, Transform2d, TreeId, UiAction, UiTree,
    behaviors::{Animation, AnimationIterations, KeyframeTrack, MotionProperty},
    input::PointerPhase,
    layout::{Direction, Display, LayoutPass, ViewportMetrics},
    observe::{CoreFrameStats, InvalidationCause, UiObserver},
    paint::PaintCache,
    text::TextLayoutCache,
};
use fret_data::{
    DataStore, UiValue,
    frame::{SurfaceFrame, SurfaceFrameInput, SurfaceFrameResult},
    parse_blueprint,
    patch::MountedBlueprint,
};
use fret_render::{Affine2d, Color, DrawCmd, DrawList, Rect};

struct Scene {
    tree: UiTree,
    store: DataStore,
    base: BaseRuntime,
    mount: MountedBlueprint,
}

impl Scene {
    fn new(source: &str) -> Self {
        Self::new_in_direction(source, Direction::Ltr)
    }

    fn new_in_direction(source: &str, direction: Direction) -> Self {
        let mut tree = UiTree::new();
        tree.set_root_language(direction, None);
        let mut store = DataStore::new();
        for extern_path in ["shown", "expanded"] {
            store.path(extern_path);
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
        };
        scene.layout();
        scene
    }

    fn root(&self) -> NodeId {
        self.mount.root()
    }

    fn node(&self, key: &str) -> NodeId {
        self.tree.find_by_key(self.root(), key).unwrap()
    }

    fn control(&self, key: &str) -> ControlId {
        self.base.control(self.node(key)).unwrap()
    }

    fn value(&self, control: ControlId) -> &UiValue {
        self.base
            .state(control)
            .unwrap()
            .controlled_value()
            .accepted
    }

    fn layout(&mut self) {
        let pass = || LayoutPass::new(ViewportMetrics::new([480.0, 360.0]));
        self.tree.layout(pass());
        self.base.sync_layout(&mut self.tree);
        self.tree.layout(pass());
    }

    fn flush(&mut self) {
        self.base
            .flush(&mut self.tree, &mut self.store, &mut self.mount)
            .unwrap();
    }

    fn external(&mut self, path: &str, value: bool) {
        let path = self.store.find_path(path).unwrap();
        assert!(self.store.set(path, UiValue::Bool(value)));
        self.flush();
        self.layout();
    }

    fn point(&self, key: &str) -> [f32; 2] {
        crate::common::center(&self.tree, self.node(key))
    }

    fn input(&mut self, event: InputEvent) -> bool {
        let root = self.root();
        self.base
            .dispatch(
                &mut self.tree,
                &mut self.store,
                root,
                event,
                Default::default(),
            )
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

    fn activate(&mut self, key: &str) -> EditKey {
        let root = self.root();
        let target = self.node(key);
        self.base
            .handle(
                &mut self.tree,
                &mut self.store,
                root,
                ControlInput {
                    target,
                    source: ChangeSource::Programmatic,
                    seat: SeatId::PRIMARY,
                    event: ControlEvent::Activate,
                },
            )
            .unwrap()
    }

    fn actions(&mut self) -> Vec<UiAction> {
        self.store
            .publish_frame(&mut self.tree, [])
            .unwrap()
            .into_actions()
            .collect::<Vec<_>>()
    }

    fn acknowledge(&mut self, key: EditKey, outcome: WriteOutcome) -> bool {
        self.base
            .acknowledge_write(&mut self.tree, &mut self.store, key, outcome)
    }

    fn clock(&mut self, epoch: u64, now: u64) {
        self.base.advance_with_timer_clock(
            &mut self.tree,
            &mut self.store,
            FrameClockSample {
                frame_epoch: epoch,
                dt_seconds: 0.001,
                monotonic_ns: now,
            },
        );
    }

    fn wake(&self, now: u64) -> WakeDemand {
        let controls = self
            .base
            .surface_timer_wake_demand(&self.tree, self.root(), now)
            .demand;
        assert_eq!(
            self.tree.surface_wake_demand(self.root(), now).demand,
            controls
        );
        controls
    }

    fn present(&mut self, root: NodeId, clock: FrameClockSample) -> (SurfaceFrameResult, DrawList) {
        let mut draw = DrawList::default();
        let input = SurfaceFrameInput::new(root, ViewportMetrics::new([480.0, 360.0]), 1.0, 0.0);
        let mount = (root == self.mount.root()).then_some(&mut self.mount);
        let result = UiSurfaceRuntime::new(
            SurfaceFrame {
                tree: &mut self.tree,
                store: &mut self.store,
                text: &mut TextLayoutCache::new(),
                paint_cache: &mut PaintCache::default(),
                draw_list: &mut draw,
            },
            &mut self.base,
        )
        .with_clock(clock)
        .step(input, mount)
        .unwrap();
        (result, draw)
    }
}

const DIALOG: &str = r#"
@fret(1)
extern shown: Bool = "shown"
state checked: Bool = false
action dismiss() = "dismiss"
action request(Bool) = "request"
action background() = "background"
export component Main() {
    row(w: 480px, h: 360px) {
        button(key: "background", w: 80px, h: 24px) {
            on click => emit background()
        }
        dialog(key: "dialog", open: shown, dismiss_on_backdrop: true) {
            row(key: "panel", w: 160px, h: 100px) as export part content {
                on dismiss => emit dismiss()
                toggle(key: "option", value <=> checked) {
                    row(key: "inside", w: 40px, h: 24px) as export part trigger
                }
            }
        }
    }
}
"#;

fn escape_attempt(scene: &mut Scene) -> DismissAttempt {
    let stroke = KeyStroke::logical(KeyCode::Escape, Default::default());
    let root = scene.root();
    assert!(
        scene
            .tree
            .dispatch(
                root,
                InputEvent::KeyDown {
                    stroke: stroke.clone(),
                    repeat: false
                },
                Default::default()
            )
            .consumed
    );
    let _ = scene
        .tree
        .dispatch(root, InputEvent::KeyUp { stroke }, Default::default());
    let mut attempts = scene.tree.drain_dismiss_attempts();
    let attempt = attempts.next().unwrap();
    assert!(attempts.next().is_none());
    attempt
}

#[test]
fn delegated_dismiss_consumes_only_the_current_opening_and_blocks_the_backdrop_click() {
    let mut scene = Scene::new(DIALOG);
    scene.external("shown", true);
    let dialog = scene.control("dialog");
    let panel = scene.node("panel");
    let inside = scene.node("inside");
    let root = scene.root();
    let opening = scene.tree.layer_open_generation(panel).unwrap();
    assert!(scene.tree.set_focus_in(root, inside));
    let backdrop = scene.point("background");
    assert!(scene.input(PointerPhase::Down(PointerButton::Primary).at(PointerId::Mouse, backdrop)));
    assert!(scene.actions().is_empty());
    assert!(scene.tree.has_pending_outside_press(panel));
    assert!(scene.input(PointerPhase::Up(PointerButton::Primary).at(PointerId::Mouse, backdrop)));
    assert!(
        matches!(scene.actions().as_slice(), [UiAction::Trigger { source, .. }] if *source == panel)
    );
    assert_eq!(scene.value(dialog), &UiValue::Bool(true));
    assert_eq!(scene.tree.layer_open_generation(panel), Some(opening));
    assert_eq!(scene.tree.focused(), Some(inside));
    scene.activate("inside");
    scene.flush();
    assert_eq!(scene.value(scene.control("option")), &UiValue::Bool(true));

    let stale = escape_attempt(&mut scene);
    scene.external("shown", false);
    assert_eq!(scene.tree.layer_open_generation(panel), None);
    scene.external("shown", true);
    assert_ne!(scene.tree.layer_open_generation(panel), Some(opening));
    let current = escape_attempt(&mut scene);
    scene
        .base
        .dismiss_attempt(&mut scene.tree, &mut scene.store, stale);
    assert!(scene.actions().is_empty());
    assert!(scene.tree.is_current_dismiss_attempt(current));
    assert!(
        scene
            .base
            .dismiss_attempt(&mut scene.tree, &mut scene.store, current)
    );
    assert!(
        matches!(scene.actions().as_slice(), [UiAction::Trigger { source, .. }] if *source == panel)
    );
    scene
        .base
        .dismiss_attempt(&mut scene.tree, &mut scene.store, current);
    assert!(scene.actions().is_empty());
    assert!(
        scene
            .base
            .overlay_state(&scene.tree, dialog)
            .unwrap()
            .presented
    );
}

#[test]
fn rejected_bool_port_close_leaves_the_focus_and_opening_intact() {
    let source = DIALOG.replace(
        "dismiss_on_backdrop: true) {",
        "dismiss_on_backdrop: true) {\n            on open_change(value) => emit request(value)",
    );
    let mut scene = Scene::new(&source);
    scene.external("shown", true);
    let dialog = scene.control("dialog");
    let panel = scene.node("panel");
    let inside = scene.node("inside");
    let root = scene.root();
    assert!(scene.tree.set_focus_in(root, inside));
    let generation = scene.tree.layer_open_generation(panel).unwrap();
    scene.key(KeyCode::Escape);
    let actions = scene.actions();
    assert!(matches!(
        actions.as_slice(),
        [UiAction::Trigger {
            payload: Some(UiValue::Bool(false)),
            ..
        }]
    ));
    let edit = scene.base.edit_key_for_action(&actions[0]).unwrap();
    assert!(scene.acknowledge(
        edit,
        WriteOutcome::Rejected(WriteRejection {
            code: "busy".into(),
            message: "Save in progress".into(),
        })
    ));
    assert_eq!(scene.value(dialog), &UiValue::Bool(true));
    assert_eq!(scene.tree.layer_open_generation(panel), Some(generation));
    assert_eq!(scene.tree.focused(), Some(inside));
    assert!(scene.actions().is_empty());
    let late_acceptance = WriteOutcome::Accepted {
        canonical: UiValue::Bool(false),
        revision: u64::MAX,
    };
    assert!(!scene.acknowledge(edit, late_acceptance));
}

const TOAST: &str = r#"
@fret(1)
export component Main() {
    row(w: 480px, h: 360px) {
        toast_viewport(key: "deck", w: 150px, h: 40px) {
            row(key: "card", w: 150px, h: 40px) as export part item {
                row(key: "grab", w: 40px, h: 40px)
            }
        }
    }
}
"#;

const SECOND: u64 = 1_000_000_000;

#[test]
fn toast_expires_once_at_the_injected_deadline() {
    let mut scene = Scene::new(TOAST);
    let deck = scene.control("deck");
    let card = scene.node("card");
    let toast = scene
        .base
        .push_toast(
            &mut scene.tree,
            deck,
            Toast::new("Ready", Some(Duration::from_secs(1))),
        )
        .unwrap();
    let occupant = scene.tree.occupant_id(card).unwrap();
    scene.clock(1, 8 * SECOND);
    let deadline = 9 * SECOND;
    assert_eq!(
        scene.wake(8 * SECOND),
        WakeDemand::OneShotDeadline {
            deadline_ns: deadline
        }
    );
    scene.clock(2, deadline - 1);
    scene.clock(2, deadline);
    assert_eq!(
        scene.base.toast_presentations(deck).next().unwrap().timer,
        ToastTimer::Running(Duration::from_nanos(1))
    );
    assert_eq!(
        scene.wake(deadline - 1),
        WakeDemand::OneShotDeadline {
            deadline_ns: deadline
        }
    );
    scene.clock(3, deadline);
    assert!(scene.base.toast_presentations(deck).next().is_none());
    assert!(!occupant.is_live_in(&scene.tree));
    let replacement_epoch = scene.tree.occupant_epoch(card).unwrap();
    scene.clock(4, 12 * SECOND);
    assert_eq!(scene.tree.occupant_epoch(card), Some(replacement_epoch));
    assert!(!scene.base.dismiss_toast(&mut scene.tree, deck, toast));
    assert_eq!(scene.wake(12 * SECOND), WakeDemand::Parked);
}

#[derive(Default)]
struct WakeLog(Mutex<Vec<(u64, NodeId, WakeDemand)>>);

impl FrameDiagnosticSink for WakeLog {
    fn on_stage_boundary(
        &self,
        _: TreeId,
        epoch: u64,
        stage: FrameStage,
        records: &[FrameDiagnosticRecord],
    ) {
        for &record in records {
            if let FrameDiagnosticRecord::WakeDecision {
                surface_root,
                demand,
            } = record
            {
                assert_eq!(stage, FrameStage::LayoutAndMotion);
                self.0.lock().unwrap().push((epoch, surface_root, demand));
            }
        }
    }
}

#[test]
fn both_root_orders_share_one_clock_and_each_surface_publishes_its_own_wake() {
    for reversed in [false, true] {
        let mut scene = Scene::new(TOAST);
        let a = scene.root();
        let b = scene.tree.spawn(NodeKind::Box, NodeStyle::default());
        let hidden = scene
            .tree
            .spawn_child(
                a,
                NodeKind::Box,
                NodeStyle::default().with(|style| {
                    style.display = Display::None;
                }),
            )
            .unwrap();
        for node in [b, hidden] {
            scene.tree.set_animation(
                node,
                Some(Animation {
                    iterations: AnimationIterations::Infinite,
                    tracks: vec![
                        KeyframeTrack::new(
                            MotionProperty::Opacity,
                            vec![(0.0, 0.0.into()), (1.0, 1.0.into())],
                        )
                        .unwrap(),
                    ],
                    ..Default::default()
                }),
            );
        }
        let deck = scene.control("deck");
        let log = Arc::new(WakeLog::default());
        scene.tree.set_diagnostic_sink(Some(log.clone()));
        let start = 8 * SECOND;
        let deadline = start + SECOND;
        scene.base.sample_timer_time(&scene.tree, start);
        let toast = scene
            .base
            .push_toast(
                &mut scene.tree,
                deck,
                Toast::new("Ready", Some(Duration::from_secs(1))),
            )
            .unwrap();
        let order = if reversed { [b, a] } else { [a, b] };
        let ticks = scene.tree.animation_tick_count();
        let base_frame = scene.base.frame_counter();
        let mut decisions = Vec::new();
        for (epoch, now) in [
            (1, start),
            (2, deadline - 1),
            (3, deadline),
            (4, deadline + SECOND),
        ] {
            let clock = FrameClockSample {
                frame_epoch: epoch,
                dt_seconds: 0.125,
                monotonic_ns: now,
            };
            for root in order {
                let (frame, _) = scene.present(root, clock);
                let expected = if root == b {
                    WakeDemand::ContinuousFrame
                } else if now < deadline {
                    WakeDemand::OneShotDeadline {
                        deadline_ns: deadline,
                    }
                } else {
                    WakeDemand::Parked
                };
                assert_eq!(frame.motion_busy, root == b);
                assert_eq!(scene.tree.surface_wake_demand(root, now).demand, expected);
                decisions.push((epoch, root, expected));
                assert_eq!(scene.tree.animation_tick_count(), ticks + epoch);
                assert_eq!(scene.base.frame_counter(), base_frame + epoch);
                assert_eq!(scene.tree.style(b).unwrap().opacity, epoch as f32 * 0.125);
            }
            assert_eq!(
                scene.base.toast_presentations(deck).count(),
                usize::from(now < deadline)
            );
            if now < deadline {
                assert_eq!(
                    scene.tree.wake_leases(a).next().unwrap().lease.reason,
                    WakeReason::Toast
                );
            } else {
                assert!(scene.tree.wake_leases(a).next().is_none());
            }
        }
        assert!(!scene.base.dismiss_toast(&mut scene.tree, deck, toast));
        assert_eq!(*log.0.lock().unwrap(), decisions);
    }
}

#[test]
fn persistent_suspended_and_hover_paused_toasts_park_their_deadlines() {
    let mut scene = Scene::new(TOAST);
    let deck = scene.control("deck");
    scene.clock(1, 0);
    let persistent = scene
        .base
        .push_toast(&mut scene.tree, deck, Toast::new("Persistent", None))
        .unwrap();
    assert_eq!(scene.wake(0), WakeDemand::Parked);
    assert!(scene.base.dismiss_toast(&mut scene.tree, deck, persistent));
    scene
        .base
        .push_toast(
            &mut scene.tree,
            deck,
            Toast::new("Timed", Some(Duration::from_secs(1))),
        )
        .unwrap();
    scene.layout();
    scene.clock(2, SECOND / 4);
    let point = scene.point("card");
    scene.input(InputEvent::PointerMove {
        id: PointerId::Mouse,
        point,
        delta: [0.0; 2],
    });
    assert_eq!(scene.wake(SECOND / 4), WakeDemand::Parked);
    scene.clock(3, 5 * SECOND);
    assert_eq!(
        scene.base.toast_presentations(deck).next().unwrap().timer,
        ToastTimer::Paused(Duration::from_millis(750))
    );
    scene.input(InputEvent::PointerLeave {
        id: PointerId::Mouse,
    });
    assert!(scene.base.set_toast_suspended(&mut scene.tree, deck, true));
    assert_eq!(scene.wake(5 * SECOND), WakeDemand::Parked);
    scene.clock(4, 6 * SECOND);
    assert!(scene.base.set_toast_suspended(&mut scene.tree, deck, false));
    let deadline = 6 * SECOND + 750_000_000;
    assert_eq!(
        scene.wake(6 * SECOND),
        WakeDemand::OneShotDeadline {
            deadline_ns: deadline
        }
    );
    scene.clock(5, deadline);
    assert!(scene.base.toast_presentations(deck).next().is_none());
}

#[test]
fn tooltip_wakes_at_its_absolute_dwell_and_warm_deadlines() {
    let mut scene = Scene::new(
        r#"
        @fret(1)
        export component Main() {
            row(w: 480px, h: 360px) {
                tooltip(key: "tip", delay: 500ms) {
                    row(key: "trigger", w: 100px, h: 30px) as export part trigger
                    row(key: "content", w: 60px, h: 24px) as export part content
                }
            }
        }
        "#,
    );
    let trigger = scene.point("trigger");
    let content = scene.node("content");
    let root = scene.root();
    let now = 8 * SECOND;
    scene.base.sample_timer_time(&scene.tree, now);
    scene.input(PointerPhase::Move([0.0; 2]).at(PointerId::Mouse, trigger));
    let dwell = now + 500_000_000;
    assert_eq!(
        scene.wake(now),
        WakeDemand::OneShotDeadline { deadline_ns: dwell }
    );
    assert!(scene.tree.layer_open_generation(content).is_none());

    let (frame, _) = scene.present(
        root,
        FrameClockSample {
            frame_epoch: 1,
            dt_seconds: 0.001,
            monotonic_ns: dwell,
        },
    );
    assert!(!frame.motion_busy);
    assert!(scene.tree.layer_open_generation(content).is_some());
    assert_eq!(scene.wake(dwell), WakeDemand::Parked);

    scene.input(PointerPhase::Move([0.0; 2]).at(PointerId::Mouse, [400.0, 300.0]));
    assert!(scene.tree.layer_open_generation(content).is_none());
    let warm = dwell + 400_000_000;
    assert_eq!(
        scene.wake(dwell),
        WakeDemand::OneShotDeadline { deadline_ns: warm }
    );
    scene.clock(2, warm);
    assert_eq!(scene.wake(warm), WakeDemand::Parked);
}

const INDICATOR: &str = r#"
@fret(1)
export component Main() {
    tabs(
        key: "tabs",
        orientation: "horizontal",
        indicator_space: "transformed",
        indicator_duration: 160,
        default_value: "a",
    ) {
        row(key: "strip", w: 260px, h: 210px, pad: 4px, border: 2px) as export part strip {
            row(key: "c", item_key: "c", w: 54px, h: 30px) as export part tab
            row(key: "a", item_key: "a", w: 66px, h: 42px) as export part tab
            row(key: "b", item_key: "b", w: 82px, h: 52px) as export part tab
            row(key: "marker", w: 3px, h: 3px, bg: #ffffff) as export part indicator
        }
    }
}
"#;

struct IndicatorProbe {
    node: NodeId,
    layout_passes: AtomicUsize,
    dirty_flags: AtomicUsize,
}

impl UiObserver for IndicatorProbe {
    fn on_frame(&self, stats: CoreFrameStats) {
        self.layout_passes
            .store(stats.layout_passes, Ordering::Relaxed);
    }

    fn on_invalidation(&self, node: NodeId, flags: DirtyFlags, _: InvalidationCause) {
        if node == self.node {
            self.dirty_flags
                .fetch_or(flags.bits() as usize, Ordering::Relaxed);
        }
    }
}

fn marker_draw_bounds(draw: &DrawList) -> Rect {
    let mut transforms = vec![Affine2d::IDENTITY];
    for command in draw.commands() {
        match command {
            DrawCmd::PushTransform(id) => {
                let [x, y, _, offset] = *draw.transform(*id).unwrap();
                transforms.push(transforms.last().unwrap().compose(Affine2d::from_cols(
                    [x[0], x[1]],
                    [y[0], y[1]],
                    [offset[0], offset[1]],
                )));
            }
            DrawCmd::PopTransform => {
                transforms.pop();
            }
            DrawCmd::SdfQuad { bounds, fill, .. } if *fill == Color::WHITE => {
                return transforms.last().unwrap().bounds(*bounds);
            }
            _ => {}
        }
    }
    panic!("missing indicator draw command");
}

#[test]
fn transformed_tab_indicator_tracks_an_animated_header_without_layout() {
    let mut scene = Scene::new(INDICATOR);
    let root = scene.root();
    let marker = scene.node("marker");
    let header = scene.node("a");
    let _ = scene.present(
        root,
        FrameClockSample {
            frame_epoch: 1,
            dt_seconds: 0.0,
            monotonic_ns: 0,
        },
    );
    let anchor = scene.tree.bounds(marker);
    let probe = Arc::new(IndicatorProbe {
        node: marker,
        layout_passes: AtomicUsize::new(0),
        dirty_flags: AtomicUsize::new(0),
    });
    scene.tree.set_observer(Some(probe.clone()));
    scene.tree.set_animation(
        header,
        Some(Animation {
            duration: 1.0,
            tracks: vec![
                KeyframeTrack::new(
                    MotionProperty::TranslateX,
                    vec![(0.0, 0.0.into()), (1.0, 80.0.into())],
                )
                .unwrap(),
                KeyframeTrack::new(
                    MotionProperty::ScaleX,
                    vec![(0.0, 1.0.into()), (1.0, 1.5.into())],
                )
                .unwrap(),
            ],
            ..Default::default()
        }),
    );
    for epoch in 2..=5 {
        probe.dirty_flags.store(0, Ordering::Relaxed);
        let (_, draw) = scene.present(
            root,
            FrameClockSample {
                frame_epoch: epoch,
                dt_seconds: 0.1,
                monotonic_ns: epoch * 100_000_000,
            },
        );
        let painted = marker_draw_bounds(&draw);
        let target = scene.tree.visual_bounds(header).unwrap();
        assert_eq!(scene.tree.bounds(marker), anchor);
        assert_eq!(probe.layout_passes.load(Ordering::Relaxed), 0);
        assert_eq!(
            probe.dirty_flags.load(Ordering::Relaxed),
            DirtyFlags::PAINT.bits() as usize
        );
        assert!(
            (painted.x - target.x).abs() < 1.0,
            "{painted:?} vs {target:?}"
        );
        assert!(
            (painted.width - target.width).abs() < 1.0,
            "{painted:?} vs {target:?}"
        );
    }
}

#[test]
fn transformed_tab_indicator_shares_the_headers_scroll_overshoot() {
    let source = INDICATOR.replace(
        r#"row(key: "strip", w: 260px, h: 210px, pad: 4px, border: 2px) as export part strip {"#,
        r#"scroll_view(key: "strip", w: 155px, h: 210px, axis: .x) as export part strip {
            row(w: 260px, h: 210px, pad: 4px, border: 2px) {"#,
    ).replace(
        "as export part indicator\n        }",
        "as export part indicator\n            }\n        }",
    );
    let mut scene = Scene::new(&source);
    let root = scene.root();
    let strip = scene.node("strip");
    let header = scene.node("a");
    let marker = scene.node("marker");
    scene.layout();
    assert!(scene.tree.scroll_limit(strip)[0] > 0.0);
    let anchor = scene.tree.bounds(marker);
    let before = scene.tree.visual_bounds(header).unwrap().x;
    let point = scene.point("a");
    let _ = scene.tree.dispatch_scroll_sample(
        root,
        ScrollSample {
            source: ScrollSourceId {
                device: Default::default(),
                pointer: PointerId::Mouse,
                sequence: PhysicalSequenceId(1),
            },
            phase: ScrollPhase::Started,
            delta: [-24.0, 0.0],
            point,
            time_ns: SECOND,
        },
    );
    assert_eq!(scene.tree.scroll_offset(strip)[0], 0.0);
    assert!((scene.tree.visual_bounds(header).unwrap().x - before).abs() > 2.0);
    let (_, draw) = scene.present(
        root,
        FrameClockSample {
            frame_epoch: 1,
            dt_seconds: 0.0,
            monotonic_ns: SECOND,
        },
    );
    let painted = marker_draw_bounds(&draw);
    let target = scene.tree.visual_bounds(header).unwrap();
    assert_eq!(scene.tree.bounds(marker), anchor);
    assert!(
        (painted.x - target.x).abs() < 1.0,
        "{painted:?} vs {target:?}"
    );
    assert!(
        (painted.width - target.width).abs() < 1.0,
        "{painted:?} vs {target:?}"
    );
}

#[test]
fn tab_indicator_keeps_both_edge_velocities_and_animates_without_layout() {
    for (vertical, direction) in [
        (false, Direction::Ltr),
        (false, Direction::Rtl),
        (true, Direction::Rtl),
    ] {
        let source = if vertical {
            INDICATOR
                .replace("\"horizontal\"", "\"vertical\"")
                .replace("row(key: \"strip\"", "col(key: \"strip\"")
        } else {
            INDICATOR.to_owned()
        };
        let mut scene = Scene::new_in_direction(&source, direction);
        for (key, scale, translate) in [
            ("strip", [1.25, 1.5], [12.0, 16.0]),
            ("b", [1.125, 1.125], [4.0, 5.0]),
            ("c", [0.875, 0.875], [3.0, -2.0]),
        ] {
            let node = scene.node(key);
            scene
                .tree
                .node_mut(node)
                .unwrap()
                .set_transform(Transform2d {
                    scale,
                    translate,
                    ..Default::default()
                })
                .unwrap();
        }
        let root = scene.root();
        let marker = scene.node("marker");
        let probe = Arc::new(IndicatorProbe {
            node: marker,
            layout_passes: AtomicUsize::new(0),
            dirty_flags: AtomicUsize::new(0),
        });
        scene.tree.set_observer(Some(probe.clone()));
        let edges = |r: Rect| {
            if vertical {
                [r.y, r.y + r.height]
            } else {
                [r.x, r.x + r.width]
            }
        };
        let actual = |scene: &Scene| edges(scene.tree.paint_bounds(marker).unwrap());

        let mut epoch = 0;
        let mut now = 0;
        let mut sample = |scene: &mut Scene, dt: f32, animation_tick: bool| {
            epoch += 1;
            now += (f64::from(dt) * 1e9).round() as u64;
            probe.dirty_flags.store(0, Ordering::Relaxed);
            let (frame, draw) = scene.present(
                root,
                FrameClockSample {
                    frame_epoch: epoch,
                    dt_seconds: dt,
                    monotonic_ns: now,
                },
            );
            if animation_tick {
                assert_eq!(probe.layout_passes.load(Ordering::Relaxed), 0);
                assert_eq!(
                    probe.dirty_flags.load(Ordering::Relaxed),
                    DirtyFlags::PAINT.bits() as usize
                );
            }
            for (drawn, expected) in edges(marker_draw_bounds(&draw))
                .into_iter()
                .zip(actual(scene))
            {
                assert!(
                    (drawn - expected).abs() < 1.0,
                    "indicator draw bounds {drawn} vs {expected}"
                );
            }
            assert_eq!(
                frame.motion_busy,
                scene.wake(now) == WakeDemand::ContinuousFrame
            );
            frame.motion_busy
        };
        assert!(!sample(&mut scene, 0.0, false), "{vertical}, {direction:?}");
        let a = actual(&scene);
        scene.activate("b");
        assert!(sample(&mut scene, 0.0, false));
        let b_layout = scene.tree.bounds(marker).unwrap();
        assert!(sample(&mut scene, 0.035, true));
        let before = actual(&scene);
        assert_eq!(scene.tree.bounds(marker), Some(b_layout));
        assert!(((before[0] - a[0]) - (before[1] - a[1])).abs() > 1.0);
        let dt = 0.00005;
        assert!(sample(&mut scene, dt, true));
        let interruption = actual(&scene);
        scene.activate("c");
        assert!(sample(&mut scene, 0.0, false));
        let rebased = actual(&scene);
        let c_layout = scene.tree.bounds(marker).unwrap();
        assert!(sample(&mut scene, dt, true));
        let after = actual(&scene);
        for i in 0..2 {
            assert!((interruption[i] - rebased[i]).abs() < 0.0001);
            let incoming = (interruption[i] - before[i]) / dt;
            let outgoing = (after[i] - rebased[i]) / dt;
            assert!(incoming.abs() > 50.0);
            assert!(
                (incoming - outgoing).abs() < incoming.abs() * 0.035 + 5.0,
                "{vertical}, {direction:?}, edge {i}: {incoming} -> {outgoing}"
            );
        }
        for step in 1..=8 {
            assert_eq!(sample(&mut scene, 0.020, true), step != 8);
            assert_eq!(scene.tree.bounds(marker), Some(c_layout));
        }
        assert_eq!(
            scene.tree.paint_bounds(marker),
            scene.tree.visual_bounds(marker)
        );
        let selected = scene.tree.visual_bounds(scene.node("c")).unwrap();
        for (indicator, tab) in actual(&scene).into_iter().zip(edges(selected)) {
            assert!(
                (indicator - tab).abs() < 0.0001,
                "{vertical}, {direction:?}: {indicator} vs {tab}"
            );
        }

        scene.activate("a");
        assert!(sample(&mut scene, 0.0, false));
        scene.tree.set_reduced_motion(true);
        assert!(!sample(&mut scene, 0.0, false));
        assert_eq!(
            scene.tree.paint_bounds(marker),
            scene.tree.visual_bounds(marker)
        );

        scene.tree.set_reduced_motion(false);
        scene.activate("b");
        assert!(sample(&mut scene, 0.0, false));
        assert_ne!(
            scene.tree.paint_bounds(marker),
            scene.tree.visual_bounds(marker)
        );
        scene.tree.retire_occupant(marker).unwrap();
        assert_eq!(
            scene.tree.paint_bounds(marker),
            scene.tree.visual_bounds(marker)
        );
        assert_eq!(scene.wake(now), WakeDemand::Parked);
    }
}

#[test]
fn toast_swipe_cannot_dismiss_after_the_pressed_occupant_retires() {
    let mut scene = Scene::new(TOAST);
    let deck = scene.control("deck");
    scene
        .base
        .push_toast(&mut scene.tree, deck, Toast::new("Keep", None))
        .unwrap();
    scene.layout();
    let pointer = PointerId::Mouse;
    let start = scene.point("grab");
    let end = [start[0] + 60.0, start[1]];
    scene.input(PointerPhase::Down(PointerButton::Primary).at(pointer, start));
    scene.input(InputEvent::PointerMove {
        id: pointer,
        point: end,
        delta: [60.0, 0.0],
    });
    assert_eq!(
        scene.tree.pointer_capture(pointer).unwrap().target,
        scene.node("card")
    );
    scene.tree.retire_occupant(scene.node("grab")).unwrap();
    scene.input(InputEvent::PointerMove {
        id: pointer,
        point: end,
        delta: [0.0; 2],
    });
    assert!(scene.tree.pointer_capture(pointer).is_none());
    scene.input(PointerPhase::Up(PointerButton::Primary).at(pointer, end));
    assert_eq!(scene.base.toast_presentations(deck).count(), 1);
}

const TABS: &str = r#"
@fret(1)
state selected: String = "a"
action select(String) = "select"
action close(String) = "close"
export component Main() {
    tabs(key: "tabs", value: selected) {
        on change(value) => emit select(value)
        on close(key) => emit close(key)
        row as export part strip {
            row(key: "a", w: 48px, h: 24px) as export part tab
            row(key: "b", w: 48px, h: 24px) as export part tab
            row(key: "c", w: 48px, h: 24px) as export part tab
        }
    }
}
"#;

#[test]
fn queued_automatic_tab_activation_retires_with_its_header() {
    let mut scene = Scene::new(TABS);
    let root = scene.root();
    let tabs = scene.control("tabs");
    let a = scene.node("a");
    let c = scene.node("c");
    assert!(scene.tree.set_focus_in(root, a));
    scene.key(KeyCode::Arrow(NavDirection::Right));
    let actions = scene.actions();
    assert!(
        matches!(actions.as_slice(), [UiAction::Trigger { payload: Some(value), .. }] if value.as_str() == Some("b"))
    );
    let first = scene.base.edit_key_for_action(&actions[0]).unwrap();
    scene.key(KeyCode::Arrow(NavDirection::Right));
    assert_eq!(scene.tree.focused(), Some(c));
    assert!(scene.actions().is_empty());
    assert_eq!(scene.value(tabs).as_str(), Some("a"));
    scene.tree.retire_occupant(c).unwrap();
    assert!(scene.acknowledge(
        first,
        WriteOutcome::Accepted {
            canonical: "b".into(),
            revision: 10
        }
    ));
    assert_eq!(scene.value(tabs).as_str(), Some("b"));
    assert!(scene.actions().is_empty());
}

#[test]
fn two_way_tabs_commit_selection_and_drop_a_retired_middle_press() {
    let mut scene = Scene::new(&TABS.replace("value: selected", "value <=> selected"));
    let tabs = scene.control("tabs");
    scene.activate("b");
    scene.flush();
    assert_eq!(scene.value(tabs).as_str(), Some("b"));
    let path = scene.mount.state_path(None, "selected").unwrap();
    assert_eq!(scene.store.get(path).and_then(UiValue::as_str), Some("b"));
    scene.layout();
    let point = scene.point("b");
    assert_eq!(
        scene.tree.hit_test(scene.root(), point),
        Some(scene.node("b"))
    );
    let pointer = PointerId::Mouse;
    let down = PointerPhase::Down(PointerButton::Middle).at(pointer, point);
    let up = PointerPhase::Up(PointerButton::Middle).at(pointer, point);
    scene.input(down.clone());
    scene.tree.retire_occupant(scene.node("b")).unwrap();
    scene.input(up.clone());
    let actions = scene.actions();
    assert!(actions.is_empty(), "retired middle press: {actions:?}");
    scene.input(down);
    scene.input(up);
    assert!(
        matches!(scene.actions().as_slice(), [UiAction::Trigger { payload: Some(key), .. }] if key.as_str() == Some("b"))
    );
}

const DISCLOSURE: &str = r#"
@fret(1)
extern expanded: Bool = "expanded"
action request(Bool) = "request"
export component Main() {
    collapsible(key: "fold", open: expanded, reveal_duration: 0) {
        on open_change(value) => emit request(value)
        row(key: "trigger") as export part trigger
        row(key: "content") as export part content
    }
}
"#;

#[test]
fn disclosure_requests_open_and_atomic_two_way_writes_validate_the_trigger_occupant() {
    let mut controlled = Scene::new(DISCLOSURE);
    controlled.external("expanded", false);
    let fold = controlled.control("fold");
    let edit = controlled.activate("trigger");
    assert_eq!(controlled.value(fold), &UiValue::Bool(false));
    assert!(matches!(
        controlled.actions().as_slice(),
        [UiAction::Trigger {
            payload: Some(UiValue::Bool(true)),
            ..
        }]
    ));
    let opened = || WriteOutcome::Accepted {
        canonical: UiValue::Bool(true),
        revision: 10,
    };
    assert!(controlled.acknowledge(edit, opened()));
    assert!(
        controlled
            .tree
            .pseudo_state(controlled.node("content"))
            .contains(PseudoState::OPEN)
    );

    let mut two_way =
        Scene::new(&DISCLOSURE.replace("open: expanded", "open <=> expanded, atomic_change: true"));
    two_way.external("expanded", false);
    let fold = two_way.control("fold");
    let trigger = two_way.node("trigger");
    let root = two_way.tree.occupant_id(two_way.node("fold")).unwrap();
    assert!(matches!(
        two_way
            .base
            .resolve_writer_authority(&two_way.tree, &two_way.store, root),
        WriterAuthority::HostPath(_)
    ));
    let retired = two_way.activate("trigger");
    assert!(matches!(
        two_way.tree.pending_actions(),
        [UiAction::SetPath {
            phase: EditPhase::Commit,
            mode: EditMode::Absolute(UiValue::Bool(true)),
            reason: ChangeReason::TriggerToggle,
            ..
        }]
    ));
    two_way.tree.retire_occupant(trigger).unwrap();
    assert!(two_way.actions().is_empty());
    assert!(!two_way.acknowledge(retired, opened()));
    assert_eq!(two_way.value(fold), &UiValue::Bool(false));
    let current = two_way.activate("trigger");
    assert_ne!(retired, current);
    assert_eq!(two_way.actions().len(), 1);
    assert!(two_way.acknowledge(current, opened()));
    assert_eq!(two_way.value(fold), &UiValue::Bool(true));
}
