//! Native event translation, input dispatch, and interaction-side redraw requests.

use std::time::Instant;

use fret_core::input::{DragKindId, PointerPhase as Mouse, ScrollPhase};
use fret_core::text::TextLayoutCache;
use fret_core::{
    InputEvent, InputOrigin, InputResponse, InputSample, Modifiers, PointerButton, PointerId,
    UiTree,
};
use winit::dpi::PhysicalPosition;
use winit::event::{
    DeviceEvent, ElementState, Ime, Modifiers as NativeModifiers, MouseScrollDelta, TouchPhase,
    WindowEvent,
};
use winit::event_loop::{ActiveEventLoop, DeviceEvents};
#[cfg(target_os = "linux")]
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::window::WindowId;

use super::super::input::{
    cancel_intercepted_key_chord, mouse_button, native_ime_consumes_terminating_key,
    surface_input_with_origin,
};
use super::super::key::input_modifiers;
use super::super::window::live_window;
use super::super::{HostApp, HostEnvironment, HostError, HostedSurface, LockOwner, NativeKey};
use super::drag::{ActiveDrag, Drag, MOUSE_CANCEL};
use super::{Driver, drain_actions};
use crate::dock::{HostWindowId, SurfaceId};
use crate::session::SurfaceCoordinates;

const PRIMARY_DEVICE_BUTTON: u32 = if cfg!(target_os = "linux") { 1 } else { 0 };

#[derive(Debug)]
struct MouseMotion {
    window: HostWindowId,
    owner: LockOwner,
    delta: [f64; 2],
}

#[derive(Debug, Default)]
pub(in crate::session) struct MouseMotionBatch(Option<MouseMotion>);

impl MouseMotionBatch {
    fn targets_another_window(&self, window: HostWindowId) -> bool {
        self.0
            .as_ref()
            .is_some_and(|motion| motion.window != window)
    }

    fn precedes_window_event(&self, window: HostWindowId, event: &WindowEvent) -> bool {
        self.targets_another_window(window) || !matches!(event, WindowEvent::CursorMoved { .. })
    }

    fn cursor_retracts(
        &self,
        press: Option<PhysicalPosition<f64>>,
        cursor: Option<PhysicalPosition<f64>>,
        next: PhysicalPosition<f64>,
    ) -> bool {
        self.0
            .as_ref()
            .is_some_and(|motion| motion.owner == LockOwner::None)
            && press.zip(cursor).is_some_and(|(press, cursor)| {
                let distance = |point: PhysicalPosition<f64>| {
                    (point.x - press.x).powi(2) + (point.y - press.y).powi(2)
                };
                distance(next) < distance(cursor)
            })
    }

    fn cursor_moved(
        &mut self,
        window: HostWindowId,
        owner: LockOwner,
        cursor: &mut Option<PhysicalPosition<f64>>,
        position: PhysicalPosition<f64>,
    ) {
        let prior = cursor.replace(position).unwrap_or(position);
        if owner == LockOwner::None {
            self.push(window, owner, [position.x - prior.x, position.y - prior.y]);
        }
    }

    fn push(&mut self, window: HostWindowId, owner: LockOwner, delta: [f64; 2]) {
        let motion = self.0.get_or_insert(MouseMotion {
            window,
            owner,
            delta: [0.0; 2],
        });
        debug_assert_eq!((motion.window, motion.owner), (window, owner));
        for (total, step) in motion.delta.iter_mut().zip(delta) {
            *total += step;
        }
    }

    fn take(&mut self) -> Option<MouseMotion> {
        self.0.take()
    }
}

fn wheel_phase(
    delta: MouseScrollDelta,
    phase: TouchPhase,
    coordinates: SurfaceCoordinates,
    modifiers: Modifiers,
) -> Mouse {
    match delta {
        MouseScrollDelta::LineDelta(x, y) => Mouse::Wheel([-x * 24.0, -y * 24.0], modifiers),
        MouseScrollDelta::PixelDelta(pos) => {
            let delta = coordinates.logical_delta([-pos.x, -pos.y]);
            let phase = match phase {
                TouchPhase::Started => ScrollPhase::Started,
                TouchPhase::Moved => ScrollPhase::Moved,
                TouchPhase::Ended => ScrollPhase::Ended,
                TouchPhase::Cancelled => ScrollPhase::Cancelled,
            };
            Mouse::TrackpadScroll(delta, modifiers, phase)
        }
    }
}

#[cfg(test)]
#[test]
fn precise_wheel_preserves_native_phases_and_logical_distance() {
    let coordinates = SurfaceCoordinates::new([800, 400], 2.0, 1.25);
    for (native, logical) in [
        (TouchPhase::Started, ScrollPhase::Started),
        (TouchPhase::Moved, ScrollPhase::Moved),
        (TouchPhase::Ended, ScrollPhase::Ended),
        (TouchPhase::Cancelled, ScrollPhase::Cancelled),
    ] {
        let delta = MouseScrollDelta::PixelDelta(winit::dpi::PhysicalPosition::new(10.0, -5.0));
        assert!(matches!(
            wheel_phase(delta, native, coordinates, Modifiers::default()),
            Mouse::TrackpadScroll([-4.0, 2.0], _, phase) if phase == logical
        ));
    }
    assert!(matches!(
        wheel_phase(
            MouseScrollDelta::LineDelta(0.0, 1.0),
            TouchPhase::Moved,
            coordinates,
            Modifiers::default()
        ),
        Mouse::Wheel([0.0, -24.0], _)
    ));
}

#[cfg(test)]
#[test]
fn momentum_handoff_keeps_the_inner_scroll_lock_only_while_stationary_and_recent() {
    use std::time::Duration;

    use fret_core::layout::{LayoutPass, Length, Overflow, ViewportMetrics};
    use fret_core::{NodeKind, NodeStyle};

    use super::super::input::TrackpadHandoff;

    let mut tree = UiTree::new();
    let box_style = |width, height| {
        NodeStyle::default().with(|style| {
            style.width = Length::Px(width);
            style.height = Length::Px(height);
            style.flex_shrink = 0.0;
        })
    };
    let scroller =
        |width, height| box_style(width, height).with(|style| style.overflow_y = Overflow::Scroll);
    let root = tree.spawn(NodeKind::Box, scroller(120.0, 100.0));
    let content = tree
        .spawn_child(root, NodeKind::Box, box_style(120.0, 200.0))
        .unwrap();
    let inner = tree
        .spawn_child(content, NodeKind::Box, scroller(90.0, 60.0))
        .unwrap();
    tree.spawn_child(inner, NodeKind::Box, box_style(90.0, 90.0))
        .unwrap();
    tree.set_reduced_motion(true);
    tree.layout(LayoutPass::new(ViewportMetrics::new([120.0, 100.0])));

    let coordinates = SurfaceCoordinates::new([120, 100], 1.0, 1.0);
    let start = Instant::now();
    let point = [20.0, 20.0];
    for (position, gap, reset, expected_outer) in [
        (point, 4, false, 0.0),
        ([100.0, 20.0], 4, false, 17.0),
        (point, 200, false, 17.0),
        (point, 4, true, 17.0),
    ] {
        let _ = tree.set_scroll_offset(root, [0.0; 2]);
        let _ = tree.set_scroll_offset(inner, [0.0; 2]);
        let mut handoff = TrackpadHandoff::default();
        let mut send = |handoff: &mut TrackpadHandoff, phase, delta, point, millis| {
            let phase = handoff.phase(
                phase,
                [0.0, delta],
                point,
                start + Duration::from_millis(millis),
            );
            tree.dispatch(
                root,
                Mouse::TrackpadScroll([0.0, delta], Modifiers::default(), phase)
                    .at(PointerId::Mouse, point),
                Default::default(),
            )
        };
        send(&mut handoff, ScrollPhase::Started, 5.0, point, 0);
        send(&mut handoff, ScrollPhase::Moved, 25.0, point, 5);
        send(&mut handoff, ScrollPhase::Ended, 0.0, point, 10);
        if reset {
            handoff.cursor_moved(PhysicalPosition::new(25.0, 20.0), coordinates);
            handoff.cursor_moved(PhysicalPosition::new(20.0, 20.0), coordinates);
        }
        send(&mut handoff, ScrollPhase::Started, 0.0, position, 10 + gap);
        send(&mut handoff, ScrollPhase::Moved, 17.0, position, 11 + gap);
        send(&mut handoff, ScrollPhase::Ended, 0.0, position, 12 + gap);
        assert_eq!(tree.scroll_offset(inner), [0.0, 30.0]);
        assert_eq!(tree.scroll_offset(root), [0.0, expected_outer]);
    }
}

#[cfg(test)]
#[test]
fn zero_delta_momentum_start_waits_for_direction_and_respects_input_reset() {
    use super::super::input::TrackpadHandoff;

    let now = Instant::now();
    let point = [20.0, 20.0];
    for (next, reset, expected) in [
        ([0.0, 8.0], false, ScrollPhase::Moved),
        ([0.0, -8.0], false, ScrollPhase::Started),
        ([8.0, 0.0], false, ScrollPhase::Started),
        ([0.0, 8.0], true, ScrollPhase::Started),
    ] {
        let mut handoff = TrackpadHandoff::default();
        handoff.phase(ScrollPhase::Started, [0.0, 6.0], point, now);
        handoff.phase(ScrollPhase::Ended, [0.0; 2], point, now);
        let start = handoff.phase(ScrollPhase::Started, [0.0; 2], point, now);
        assert_eq!(start, ScrollPhase::Moved);
        if reset {
            handoff.reset();
        }
        assert_eq!(
            handoff.phase(ScrollPhase::Moved, next, point, now),
            expected
        );
    }
}

fn locked_motion(
    owner: LockOwner,
    cursor: Option<PhysicalPosition<f64>>,
    coordinates: SurfaceCoordinates,
    delta: [f64; 2],
) -> Option<InputEvent> {
    (owner != LockOwner::None).then(|| {
        let point = cursor.map_or_else(
            || {
                let [width, height] = coordinates.mapping().logical_size();
                [width * 0.5, height * 0.5]
            },
            |cursor| coordinates.logical([cursor.x, cursor.y]),
        );
        #[cfg(target_os = "macos")]
        let delta = delta.map(|points| points * coordinates.dpi());
        Mouse::Move(coordinates.logical_delta(delta)).at(PointerId::Mouse, point)
    })
}

fn touchpad_gesture(event: &WindowEvent) -> Option<Mouse> {
    let phase = |phase| match phase {
        TouchPhase::Started => ScrollPhase::Started,
        TouchPhase::Moved => ScrollPhase::Moved,
        TouchPhase::Ended => ScrollPhase::Ended,
        TouchPhase::Cancelled => ScrollPhase::Cancelled,
    };
    Some(match *event {
        WindowEvent::PinchGesture {
            delta,
            phase: state,
            ..
        } => Mouse::Pinch(if delta.is_finite() { delta } else { 0.0 }, phase(state)),
        WindowEvent::RotationGesture {
            delta,
            phase: state,
            ..
        } => Mouse::Rotate(if delta.is_finite() { delta } else { 0.0 }, phase(state)),
        WindowEvent::DoubleTapGesture { .. } => Mouse::DoubleTap,
        _ => return None,
    })
}

#[cfg(test)]
#[test]
fn touchpad_translation_preserves_phase_delta_and_distinct_taps() {
    let device_id = winit::event::DeviceId::dummy();
    let pointer = PointerId::Mouse;
    let position = [25.0, 90.0];
    for (phase, expected) in [
        (TouchPhase::Started, ScrollPhase::Started),
        (TouchPhase::Moved, ScrollPhase::Moved),
        (TouchPhase::Ended, ScrollPhase::Ended),
        (TouchPhase::Cancelled, ScrollPhase::Cancelled),
    ] {
        let pinch = WindowEvent::PinchGesture {
            device_id,
            delta: 0.25,
            phase,
        };
        assert_eq!(
            touchpad_gesture(&pinch).unwrap().at(pointer, position),
            InputEvent::Pinch {
                pointer,
                position,
                delta: 0.25,
                phase: expected
            }
        );
        let rotation = WindowEvent::RotationGesture {
            device_id,
            delta: -20.0,
            phase,
        };
        assert_eq!(
            touchpad_gesture(&rotation).unwrap().at(pointer, position),
            InputEvent::Rotate {
                pointer,
                position,
                delta: -20.0,
                phase: expected
            }
        );
    }
    let double = WindowEvent::DoubleTapGesture { device_id };
    assert_eq!(
        touchpad_gesture(&double).unwrap().at(pointer, position),
        InputEvent::DoubleTap { pointer, position }
    );
}

fn mouse_lock_hides_cursor(tree: &UiTree) -> bool {
    // An application can request a native lock directly from `HostApp::on_actions`.
    tree.pointer_capture(PointerId::Mouse)
        .is_none_or(|capture| !capture.pointer_lock)
        || tree.pointer_lock_hides_cursor(PointerId::Mouse)
}

fn settle_input_lock(
    app: &mut impl HostApp,
    surface: SurfaceId,
    ui: &mut HostedSurface,
    revision: u64,
    response: &mut InputResponse,
    text: &mut TextLayoutCache,
    apply: impl FnOnce(bool, bool) -> bool,
) -> (Result<(), HostError>, bool) {
    let flushed = if ui.store.value_revision() != revision {
        ui.flush_mounts_with_app(surface, text, app)
    } else {
        Ok(())
    };
    response.pointer_lock = ui
        .tree
        .take_pointer_lock_request()
        .or(response.pointer_lock);
    let applied = response
        .pointer_lock
        .is_none_or(|lock| apply(lock, mouse_lock_hides_cursor(&ui.tree)));
    (flushed, applied)
}

#[cfg(test)]
#[test]
fn host_veto_leaves_modal_open_and_acceptance_settles_its_base_port() {
    use crate::session::ClipboardService;
    use fret_core::layout::{LayoutPass, ViewportMetrics};
    use fret_core::{KeyCode, KeyStroke, UiValue, behaviors::DismissAttempt};

    struct App {
        accept: bool,
        checked: usize,
    }
    impl HostApp for App {
        fn accept_dismiss_attempt(
            &mut self,
            _: SurfaceId,
            ui: &HostedSurface,
            attempt: DismissAttempt,
        ) -> bool {
            self.checked += 1;
            assert_eq!(ui.tree.layer_surface(attempt.root), Some(ui.root));
            assert_eq!(ui.tree.focused(), ui.tree.find_by_key(ui.root, "editor"));
            assert!(ui.tree.is_text_editing(ui.tree.focused().unwrap()));
            self.accept
        }
    }

    let mut tree = UiTree::new();
    let mut store = fret_data::DataStore::new();
    let mut controls = fret_base::BaseRuntime::default();
    let mount = controls
        .mount(
            &mut tree,
            &mut store,
            fret_data::parse_blueprint(
                r#"
            state shown #true
            template Main {
                dialog id=dialog bind:open="{shown}" {
                    button "Open" id=trigger part=trigger;
                    box id=panel part=content width=180 height=100 {
                        text_input id=editor width=120 height=30 autofocus=#true;
                    }
                }
            }
        "#,
            )
            .unwrap(),
            "Main",
            Default::default(),
        )
        .unwrap();
    let root = mount.root();
    let [dialog, panel, editor] =
        ["dialog", "panel", "editor"].map(|key| tree.find_by_key(root, key).unwrap());
    let control = controls.control(dialog).unwrap();
    let path = store
        .find_path(&mount.namespace().qualify("shown"))
        .unwrap();
    let mut ui = HostedSurface::new(tree, store, controls, root);
    let mut text = TextLayoutCache::new();
    ui.tree
        .layout(LayoutPass::new(ViewportMetrics::new([320.0, 240.0])).with_text(&mut text, 1.0));
    assert!(ui.tree.set_focus_in(root, editor));
    let stroke = KeyStroke::logical(KeyCode::Escape, Default::default());
    let escape = InputEvent::KeyDown {
        stroke: stroke.clone(),
        repeat: false,
    };
    let mut app = App {
        accept: false,
        checked: 0,
    };
    for accept in [false, true] {
        app.accept = accept;
        let mut response = super::super::input::surface_input(&mut ui, &escape, |_| None);
        assert!(response.consumed);
        assert_eq!(ui.tree.layer_surface(panel), Some(root));
        drain_actions(
            &mut app,
            &mut ClipboardService::default(),
            (HostWindowId::PRIMARY, SurfaceId::ROOT),
            &mut ui,
            Some(&escape),
            &mut response,
            &mut text,
        );
        assert_eq!(ui.store.get(path), Some(&UiValue::Bool(!accept)));
        assert_eq!(
            ui.controls.state(control).unwrap().accepted_value(),
            &UiValue::Bool(!accept)
        );
        assert_eq!(ui.tree.layer_surface(panel), (!accept).then_some(root));
        assert_eq!(ui.tree.is_text_editing(editor), !accept);
        super::super::input::surface_input(
            &mut ui,
            &InputEvent::KeyUp {
                stroke: stroke.clone(),
            },
            |_| None,
        );
    }
    assert_eq!(app.checked, 2);
}

#[cfg(test)]
#[test]
fn app_requested_mouse_lock_hides_cursor_without_a_locking_capture() {
    use crate::dock::SurfaceId;
    use crate::session::{ClipboardService, HostCommand, HostedSurface};
    use fret_core::input::{PointerCapture, PointerLockCursor};
    use fret_core::{NodeKind, PointerButton};

    struct App;
    impl HostApp for App {
        fn on_actions(
            &mut self,
            _: SurfaceId,
            _: &mut HostedSurface,
            _: Option<&InputEvent>,
            response: &mut InputResponse,
            _: &mut ClipboardService,
            _: &mut TextLayoutCache,
        ) -> Vec<HostCommand> {
            response.pointer_lock = Some(true);
            Vec::new()
        }
    }

    for (capture_locks, hide_cursor) in [(None, true), (Some(false), true), (Some(true), false)] {
        let mut tree = UiTree::new();
        let root = tree.spawn(NodeKind::Box, Default::default());
        if let Some(pointer_lock) = capture_locks {
            assert!(tree.capture_controller_edit_pointer_with_cursor(
                PointerCapture {
                    id: PointerId::Mouse,
                    button: PointerButton::Primary,
                    target: root,
                    pointer_lock,
                    cancel_on_escape: true,
                },
                PointerLockCursor::Visible,
            ));
        }
        let mut ui = HostedSurface::new(tree, Default::default(), Default::default(), root);
        let mut response = InputResponse::default();
        drain_actions(
            &mut App,
            &mut ClipboardService::default(),
            (HostWindowId::PRIMARY, SurfaceId::ROOT),
            &mut ui,
            None,
            &mut response,
            &mut TextLayoutCache::new(),
        );
        assert_eq!(response.pointer_lock, Some(true));
        assert_eq!(mouse_lock_hides_cursor(&ui.tree), hide_cursor);
    }
}

#[cfg(test)]
#[test]
fn disabling_a_scrubber_during_the_action_flush_unlocks_in_the_same_input() {
    use fret_base::CONTROL_TAGS;
    use fret_core::layout::{LayoutPass, ViewportMetrics};
    use fret_core::{PathId, UiValue};
    use fret_data::patch::{MountOptions, MountedBlueprint};
    use fret_data::{DataStore, parse_blueprint};
    use winit::window::CursorGrabMode;

    use super::super::window::apply_cursor_lock;
    use crate::session::{ClipboardService, HostCommand};

    struct DisableOnAction {
        disabled: PathId,
        mount: MountedBlueprint,
    }

    impl HostApp for DisableOnAction {
        fn frame_mounts(&mut self, _: SurfaceId) -> impl Iterator<Item = &mut MountedBlueprint> {
            std::iter::once(&mut self.mount)
        }

        fn on_actions(
            &mut self,
            _: SurfaceId,
            ui: &mut HostedSurface,
            _: Option<&InputEvent>,
            _: &mut InputResponse,
            _: &mut ClipboardService,
            _: &mut TextLayoutCache,
        ) -> Vec<HostCommand> {
            assert!(ui.store.set(self.disabled, UiValue::Bool(true)));
            Vec::new()
        }
    }

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let disabled = store.path("disabled");
    assert!(store.set(disabled, UiValue::Bool(false)));
    let amount = store.path("amount");
    assert!(store.set(amount, UiValue::from(20.0)));
    let mount = parse_blueprint(
        r#"
        template Scrubber {
            box width=120 height=32 {
                drag_number bind:value="{amount}" min=0 max=100 width=120 height=32 \
                    disabled="{disabled}" hide-scrub-cursor=#true {
                    box part=handle width=60 height=32
                    text_input part=input width=60 height=32
                }
            }
        }
        "#,
    )
    .unwrap()
    .compile(CONTROL_TAGS)
    .unwrap()
    .mount(
        &mut tree,
        &mut store,
        "Scrubber",
        MountOptions {
            track_changes: true,
            ..Default::default()
        },
    )
    .unwrap();
    let root = mount.root();
    let mut ui = HostedSurface::new(tree, store, Default::default(), root);
    ui.controls
        .attach(&mut ui.tree, &mut ui.store, &mount)
        .unwrap();
    let mut app = DisableOnAction { disabled, mount };
    let mut text = TextLayoutCache::new();
    ui.flush_mounts_with_app(SurfaceId::ROOT, &mut text, &mut app)
        .unwrap();
    ui.tree
        .layout(LayoutPass::new(ViewportMetrics::new([120.0, 32.0])));
    let _ = ui.controls.dispatch(
        &mut ui.tree,
        &mut ui.store,
        root,
        Mouse::Down(PointerButton::Primary).at(PointerId::Mouse, [10.0, 10.0]),
        Default::default(),
    );
    let mut response = ui.controls.dispatch(
        &mut ui.tree,
        &mut ui.store,
        root,
        Mouse::Move([8.0, 0.0]).at(PointerId::Mouse, [18.0, 10.0]),
        Default::default(),
    );
    assert_eq!(response.pointer_lock, Some(true));
    assert!(ui.tree.pointer_lock_hides_cursor(PointerId::Mouse));
    let revision = ui.store.value_revision();
    drain_actions(
        &mut app,
        &mut ClipboardService::default(),
        (HostWindowId::PRIMARY, SurfaceId::ROOT),
        &mut ui,
        None,
        &mut response,
        &mut text,
    );
    let mut lock_owner = LockOwner::FretWidget;
    let mut visible = false;
    let (flushed, applied) = settle_input_lock(
        &mut app,
        SurfaceId::ROOT,
        &mut ui,
        revision,
        &mut response,
        &mut text,
        |lock, hide_cursor| {
            assert!(!lock);
            apply_cursor_lock(
                &mut lock_owner,
                LockOwner::None,
                hide_cursor,
                |mode| mode == CursorGrabMode::None,
                |show| visible = show,
            )
        },
    );
    flushed.unwrap();
    assert!(applied && visible);
    assert_eq!(lock_owner, LockOwner::None);
    assert_eq!(response.pointer_lock, Some(false));
    assert!(ui.tree.pointer_capture(PointerId::Mouse).is_none());
    assert_eq!(ui.tree.take_pointer_lock_request(), None);
}

#[cfg(test)]
#[test]
fn locked_motion_without_a_native_cursor_still_delivers_fps_delta() {
    let coordinates = SurfaceCoordinates::new([800, 400], 2.0, 1.25);
    assert!(locked_motion(LockOwner::None, None, coordinates, [10.0, -5.0]).is_none());
    let expected = if cfg!(target_os = "macos") {
        [8.0, -4.0]
    } else {
        [4.0, -2.0]
    };
    assert!(matches!(
        locked_motion(LockOwner::EngineFpsLook, None, coordinates, [10.0, -5.0]),
        Some(InputEvent::PointerMove {
            id: PointerId::Mouse,
            point: [160.0, 80.0],
            delta,
        }) if delta == expected
    ));
}

#[cfg(test)]
#[test]
fn locked_relative_motion_matches_absolute_motion_under_reference_scaling() {
    use fret_core::{UiScalePolicy, UiScaleSnap};

    let coordinates = SurfaceCoordinates::new([800, 400], 2.0, 1.5).with_policy(
        UiScalePolicy::MatchReference {
            reference: [200.0, 100.0],
            match_height: 0.0,
        },
        UiScaleSnap::Continuous,
    );
    assert_eq!(coordinates.scale(), 6.0);
    let physical = [24.0, -12.0];
    let native = if cfg!(target_os = "macos") {
        physical.map(|pixels| pixels / coordinates.dpi())
    } else {
        physical
    };
    assert_eq!(coordinates.logical_delta(physical), [4.0, -2.0]);
    assert!(matches!(
        locked_motion(LockOwner::FretWidget, None, coordinates, native),
        Some(InputEvent::PointerMove {
            delta: [4.0, -2.0],
            ..
        })
    ));
}

#[cfg(test)]
#[test]
fn cursor_burst_coalesces_into_one_move_before_window_barriers() {
    use winit::event::DeviceId;

    let id = HostWindowId::PRIMARY;
    let other = HostWindowId(2);
    let mut batch = MouseMotionBatch::default();
    let mut cursor = Some(PhysicalPosition::new(5.0, 40.0));
    let device_id = DeviceId::dummy();
    for index in 1..=10 {
        let step = f64::from(index);
        let position = PhysicalPosition::new(5.0 + 2.0 * step, 40.0 - step);
        let event = WindowEvent::CursorMoved {
            device_id,
            position,
        };
        assert!(!batch.precedes_window_event(id, &event));
        batch.cursor_moved(id, LockOwner::None, &mut cursor, position);
        assert!(batch.precedes_window_event(other, &event));
    }
    for event in [
        WindowEvent::RedrawRequested,
        WindowEvent::Focused(false),
        WindowEvent::CursorLeft { device_id },
    ] {
        assert!(batch.precedes_window_event(id, &event));
    }
    let motion = batch.take().unwrap();
    assert_eq!(motion.window, id);
    assert_eq!(motion.owner, LockOwner::None);
    assert_eq!(motion.delta, [20.0, -10.0]);
    assert_eq!(cursor, Some(PhysicalPosition::new(25.0, 30.0)));
    assert!(batch.take().is_none());
}

#[cfg(test)]
#[test]
fn pressed_cursor_reversal_flushes_the_excursion_before_it_can_be_coalesced_away() {
    let id = HostWindowId::PRIMARY;
    let press = Some(PhysicalPosition::new(5.0, 40.0));
    let mut cursor = press;
    let mut batch = MouseMotionBatch::default();
    let peak = PhysicalPosition::new(11.0, 40.0);
    let returned = PhysicalPosition::new(7.0, 40.0);
    batch.cursor_moved(id, LockOwner::None, &mut cursor, peak);
    assert!(!batch.cursor_retracts(None, cursor, returned));
    assert!(batch.cursor_retracts(press, cursor, returned));
    assert_eq!(batch.take().unwrap().delta, [6.0, 0.0]);
    assert_eq!(cursor, Some(peak));
    batch.cursor_moved(id, LockOwner::None, &mut cursor, returned);
    assert_eq!(batch.take().unwrap().delta, [-4.0, 0.0]);
}

#[cfg(test)]
#[test]
fn locked_relative_burst_coalesces_without_counting_absolute_cursor_events() {
    let id = HostWindowId::PRIMARY;
    let mut batch = MouseMotionBatch::default();
    let mut cursor = None;
    let owner = LockOwner::FretWidget;
    for index in 1..=10 {
        let step = f64::from(index);
        batch.push(id, owner, [1.25, -2.5]);
        batch.cursor_moved(
            id,
            owner,
            &mut cursor,
            PhysicalPosition::new(25.0 * step, 12.5 * step),
        );
    }
    let motion = batch.take().unwrap();
    assert_eq!(motion.delta, [12.5, -25.0]);
    let expected = if cfg!(target_os = "macos") {
        [10.0, -20.0]
    } else {
        [5.0, -10.0]
    };
    let coordinates = SurfaceCoordinates::new([800, 400], 2.0, 1.25);
    assert!(matches!(
        locked_motion(motion.owner, cursor, coordinates, motion.delta),
        Some(InputEvent::PointerMove {
            id: PointerId::Mouse,
            point: [100.0, 50.0],
            delta,
        }) if delta == expected
    ));
    assert!(batch.take().is_none());
}

pub(super) fn redraw_after_input(tree: &UiTree, changed: bool) -> bool {
    changed
        || tree.has_dirty_visuals()
        || tree.has_active_animations()
        || tree.has_anim_frame_request()
}

impl<A: HostApp> Driver<A> {
    pub(super) fn flush_mouse_motion(&mut self, event_loop: &ActiveEventLoop) {
        let Some(MouseMotion {
            window: id,
            owner,
            delta,
        }) = self.session.mouse_motion.take()
        else {
            return;
        };
        let Some(window) = live_window(&mut self.session.windows, id) else {
            return;
        };
        if window.lock != owner {
            return;
        }
        if owner == LockOwner::None {
            let delta = window.coordinates.logical_delta(delta);
            self.mouse(event_loop, id, Mouse::Move(delta));
        } else if let Some(movement) =
            locked_motion(owner, window.cursor, window.coordinates, delta)
        {
            if owner == LockOwner::FretWidget {
                self.dispatch(event_loop, id, movement);
            } else {
                self.actions(event_loop, id, Some(&movement), InputResponse::default());
            }
        }
    }

    fn locked_window(&self) -> Option<(HostWindowId, LockOwner)> {
        self.session.windows.iter().find_map(|(&id, window)| {
            (!window.retiring && window.lock != LockOwner::None).then_some((id, window.lock))
        })
    }

    pub(super) fn advance_window_shortcut_clock(
        &mut self,
        event_loop: &ActiveEventLoop,
        id: HostWindowId,
        now: Instant,
    ) {
        if self
            .session
            .active_mut(id)
            .is_some_and(|(_, _, ui, _)| ui.advance_shortcut_clock(now))
        {
            self.actions(event_loop, id, None, InputResponse::default());
        }
    }

    pub(super) fn actions(
        &mut self,
        event_loop: &ActiveEventLoop,
        id: HostWindowId,
        event: Option<&InputEvent>,
        mut response: InputResponse,
    ) -> InputResponse {
        let host = &mut self.session;
        let Some(window) = live_window(&mut host.windows, id) else {
            return InputResponse::default();
        };
        if matches!(
            event,
            Some(InputEvent::PointerCancel {
                id: PointerId::Mouse
            })
        ) {
            window.trackpad.reset();
            window.mouse_press = None;
        }
        let Some((surface, ui)) = window.active_surface(&mut host.surfaces) else {
            return InputResponse::default();
        };
        let revision = ui.store.value_revision();
        let mut commands = drain_actions(
            &mut self.app,
            &mut host.clipboard,
            (id, surface),
            ui,
            event,
            &mut response,
            &mut host.text,
        );
        let (flushed, applied) = settle_input_lock(
            &mut self.app,
            surface,
            ui,
            revision,
            &mut response,
            &mut host.text,
            |lock, hide_cursor| window.pointer_lock(lock, hide_cursor),
        );
        if let Err(error) = flushed {
            self.app.on_error(id, &error.to_string());
        }
        if !applied {
            window.trackpad.reset();
            window.mouse_press = None;
            let revision = ui.store.value_revision();
            response = ui.controls.dispatch(
                &mut ui.tree,
                &mut ui.store,
                ui.root,
                MOUSE_CANCEL.with_origin(InputOrigin::Programmatic),
                Default::default(),
            );
            commands.extend(drain_actions(
                &mut self.app,
                &mut host.clipboard,
                (id, surface),
                ui,
                Some(&MOUSE_CANCEL),
                &mut response,
                &mut host.text,
            ));
            let (flushed, _) = settle_input_lock(
                &mut self.app,
                surface,
                ui,
                revision,
                &mut response,
                &mut host.text,
                |lock, _| lock || window.pointer_lock(false, true),
            );
            if let Err(error) = flushed {
                self.app.on_error(id, &error.to_string());
            }
        }
        let cursor_changed = window.set_ui_cursor(ui.cursor_with_app(surface, &self.app));
        if redraw_after_input(&ui.tree, cursor_changed) {
            window.window.request_redraw();
        }
        response.accepts_text &= response.target == ui.tree.focused();
        self.commands(event_loop, commands);
        response
    }

    pub(super) fn dispatch(
        &mut self,
        event_loop: &ActiveEventLoop,
        id: HostWindowId,
        event: impl Into<InputSample>,
    ) -> InputResponse {
        let InputSample { event, origin } = event.into();
        let now = Instant::now();
        self.advance_window_shortcut_clock(event_loop, id, now);
        let host = &mut self.session;
        let Some(window) = live_window(&mut host.windows, id) else {
            return InputResponse::default();
        };
        if origin != InputOrigin::TouchEmulated
            && matches!(
                event,
                InputEvent::PointerCancel {
                    id: PointerId::Mouse
                }
            )
        {
            window.trackpad.reset();
            window.mouse_press = None;
        }
        let Some((surface, ui)) = window.active_surface(&mut host.surfaces) else {
            return InputResponse::default();
        };
        let caret_changed = !window.occluded
            && window.window.is_minimized() != Some(true)
            && window.caret_clock.tick(ui, now);
        let input = window.frame_input(ui, 0.0);
        if let Err(error) =
            ui.prepare_input_layout(surface, &event, input, &mut host.text, &mut self.app)
        {
            if caret_changed {
                window.window.request_redraw();
            }
            self.app.on_error(id, &error.to_string());
            if let Some(lock) = ui.tree.take_pointer_lock_request() {
                self.actions(
                    event_loop,
                    id,
                    None,
                    InputResponse {
                        pointer_lock: Some(lock),
                        ..Default::default()
                    },
                );
            }
            return InputResponse::default();
        }
        let application_input =
            origin != InputOrigin::TouchEmulated && !ui.tree.ime_owns_input(ui.root, &event);
        let intercepted = application_input && self.app.intercept_input(surface, ui, &event);
        #[cfg(feature = "devtools")]
        let intercepted = intercepted
            || application_input
                && ui
                    .inspector_input(
                        surface,
                        &mut self.app,
                        window.options.visual_inspector,
                        &event,
                    )
                    .unwrap_or_else(|error| {
                        self.app.on_error(id, &error.to_string());
                        true
                    });
        if intercepted {
            cancel_intercepted_key_chord(ui, &event);
            if let Some(lock) = ui.tree.take_pointer_lock_request() {
                return self.actions(
                    event_loop,
                    id,
                    None,
                    InputResponse {
                        consumed: true,
                        pointer_lock: Some(lock),
                        ..Default::default()
                    },
                );
            }
            let cursor_changed = window.set_ui_cursor(ui.cursor_with_app(surface, &self.app));
            if redraw_after_input(&ui.tree, caret_changed || cursor_changed) {
                window.window.request_redraw();
            }
            return InputResponse {
                consumed: true,
                ..Default::default()
            };
        }
        let response = surface_input_with_origin(ui, &event, origin, |write| match write {
            Some(text) => host.clipboard.set_text(text).ok().map(|()| String::new()),
            None => host.clipboard.get_text().ok(),
        });
        if response.suppressed {
            return response;
        }
        if let Some(editor) = response.primary_paste
            && let Ok(text) = host.clipboard.get_primary_text()
        {
            let _ = ui.tree.paste_primary_selection(ui.root, editor, &text);
        }
        if let Some(drag) = ui
            .tree
            .drag_session()
            .filter(|drag| drag.pointer() == PointerId::Mouse)
        {
            let transferable = drag.payload().kind != DragKindId::DOCK;
            let floating = !transferable
                && id != HostWindowId::PRIMARY
                && drag.payload().handles.as_slice() == [surface.0];
            if self
                .session
                .drag
                .active
                .replace(ActiveDrag {
                    window: id,
                    surface,
                    state: Drag::Attached { transferable },
                })
                .is_none()
            {
                event_loop.listen_device_events(DeviceEvents::Always);
            }
            if floating {
                self.detach_drag(event_loop, id);
            }
        } else if self.session.drag.attached_to(id) {
            self.session.clear_drag(event_loop, Some(id));
        }
        self.actions(event_loop, id, Some(&event), response)
    }

    pub(super) fn sync_window_input(&mut self, event_loop: &ActiveEventLoop, id: HostWindowId) {
        let dragging = self.session.drag.attached_to(id);
        let Some((window, _, ui, text)) = self.session.active_mut(id) else {
            return;
        };
        let focused = window.window.has_focus();
        let modifiers = if focused {
            input_modifiers(window.modifiers)
        } else {
            Default::default()
        };
        if !dragging {
            ui.tree.set_input_modifiers(modifiers);
        }
        if focused != ui.tree.window_has_focus(ui.root) {
            self.focus_changed(event_loop, id, focused);
        } else {
            window.update_ime(ui, text);
        }
    }

    pub(super) fn focus_changed(
        &mut self,
        event_loop: &ActiveEventLoop,
        id: HostWindowId,
        focused: bool,
    ) {
        self.check_popup_lifetimes = true;
        if !focused {
            self.leave_drag_window(event_loop, id);
        }
        let dragging = self.session.drag.attached_to(id);
        let Some(window) = live_window(&mut self.session.windows, id) else {
            return;
        };
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        if focused {
            window.focused_at = Some(Instant::now());
        }
        if !focused {
            window.set_modifiers(NativeModifiers::default(), &mut self.session.surfaces);
            window.touches.clear();
            window.mouse_press = None;
            window.trackpad.reset();
            window.files.leave();
            window.set_lock(LockOwner::None);
            if window
                .active
                .is_some_and(|surface| self.session.dock.transferring_from(id, surface))
            {
                // Showing a staged destination can take focus away before its frame is accepted.
                window.transfer_blur = true;
                self.actions(event_loop, id, None, InputResponse::default());
                return;
            }
            window.disable_ime();
        } else {
            window.transfer_blur = false;
            let previous = self.session.dock.active_document_context();
            if let Some(surface) = window.active {
                self.session.dock.activate(id, surface);
            }
            if !dragging && let Some((_, ui)) = window.active_surface(&mut self.session.surfaces) {
                ui.tree
                    .set_input_modifiers(input_modifiers(window.modifiers));
            }
            if self.session.dock.active_document_context() != previous {
                self.publish_document_context();
            }
        }
        self.dispatch(event_loop, id, InputEvent::WindowFocus(focused));
        if focused && let Some((window, _, ui, text)) = self.session.active_mut(id) {
            window.update_ime(ui, text);
        }
    }

    fn modifiers_changed(&mut self, id: HostWindowId, modifiers: NativeModifiers) {
        let host = &mut self.session;
        let Some(window) = live_window(&mut host.windows, id) else {
            return;
        };
        let focused = window.window.has_focus();
        if host.drag.attached_to(id) {
            window.modifiers = modifiers;
        } else {
            window.set_modifiers(modifiers, &mut host.surfaces);
        }
        if let Some(owner) = host
            .drag
            .set_modifiers(&mut host.surfaces, modifiers, focused)
            && let Some(window) = live_window(&mut host.windows, owner)
        {
            window.window.request_redraw();
        }
    }

    pub(super) fn dispatch_file_batch(&mut self, event_loop: &ActiveEventLoop) -> bool {
        let windows: Vec<_> = self
            .session
            .windows
            .iter()
            .filter(|(_, window)| {
                !window.retiring && window.active.is_some() && window.files.pending()
            })
            .map(|(&id, _)| id)
            .collect();
        for id in windows {
            let Some(window) = live_window(&mut self.session.windows, id) else {
                continue;
            };
            let point = window
                .files
                .is_hovering()
                .then(|| self.session.file_pointer(id))
                .flatten();
            if let Some(window) = live_window(&mut self.session.windows, id)
                && let Some(event) = window.files.drain(point)
            {
                self.dispatch(event_loop, id, event);
            }
        }
        self.session
            .windows
            .values()
            .any(|window| !window.retiring && window.active.is_some() && window.files.is_hovering())
    }

    pub(super) fn route_window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        native: WindowId,
        event: WindowEvent,
    ) {
        let Some(&id) = self.session.native.get(&native) else {
            return;
        };
        if live_window(&mut self.session.windows, id).is_some_and(|window| {
            window.touches.native_mouse_origin(&event, window.cursor) == InputOrigin::TouchEmulated
        }) {
            return;
        }
        let retracts = matches!(&event, WindowEvent::CursorMoved { position, .. }
        if self.session.windows.get(&id).is_some_and(|window|
            self.session.mouse_motion.cursor_retracts(window.mouse_press, window.cursor, *position)
        ));
        if self.session.mouse_motion.precedes_window_event(id, &event) || retracts {
            self.flush_mouse_motion(event_loop);
        }
        let Some(window) = live_window(&mut self.session.windows, id) else {
            return;
        };
        window.accesskit.process_event(&window.window, &event);
        if matches!(&event, WindowEvent::Resized(_) | WindowEvent::Occluded(_)) {
            self.check_popup_lifetimes = true;
        }
        match event {
            WindowEvent::RedrawRequested => {
                if let Err(error) = self.redraw(event_loop, id)
                    && self.session.lost_gpu().is_none()
                {
                    let popup_flush_failed = matches!(&error, HostError::Blueprint(_))
                        && self
                            .session
                            .windows
                            .get(&id)
                            .is_some_and(|window| window.popup.is_some());
                    if !popup_flush_failed && !self.close_popup_at(event_loop, id) {
                        self.drop_frame(event_loop, id);
                    }
                    self.app.on_error(id, &error.to_string());
                }
            }
            WindowEvent::Moved(_) => self.sync_popups(event_loop, id),
            WindowEvent::Resized(size) => {
                window.resize(self.session.gpu.as_ref(), size);
                if size.width == 0 || size.height == 0 {
                    self.cancel_presentation(event_loop, id);
                } else {
                    self.sync_dock_container(id);
                    self.sync_environment(id, None, false);
                }
            }
            WindowEvent::ScaleFactorChanged {
                scale_factor,
                inner_size_writer,
            } => {
                let limit = self
                    .session
                    .gpu
                    .as_ref()
                    .filter(|gpu| !gpu.errors.is_lost())
                    .map(|gpu| gpu.device.limits().max_texture_dimension_2d);
                window.scale_factor_changed(scale_factor, inner_size_writer, limit);
                self.sync_dock_container(id);
                self.sync_environment(id, None, false);
                self.sync_popups(event_loop, id);
            }
            WindowEvent::ThemeChanged(theme) => self.sync_environment(id, Some(theme), true),
            WindowEvent::Occluded(occluded) => {
                window.occluded = occluded && window.revealed;
                if window.occluded {
                    #[cfg(feature = "backend-cpu")]
                    if let Some(cpu) = &mut window.cpu {
                        cpu.invalidate();
                    }
                    self.cancel_presentation(event_loop, id);
                } else if !occluded {
                    window.window.request_redraw();
                }
            }
            WindowEvent::CloseRequested if window.popup.is_some() => {
                self.close_popup_at(event_loop, id);
            }
            WindowEvent::CloseRequested => self.request_close(event_loop, id),
            WindowEvent::Focused(focused) => {
                if focused {
                    self.sync_environment(id, None, true);
                }
                self.focus_changed(event_loop, id, focused);
            }
            #[cfg(not(any(target_os = "macos", target_os = "windows")))]
            WindowEvent::CursorEntered { .. } => {
                window.cursor_entered = true;
                #[cfg(target_os = "linux")]
                window.files.cursor_entered();
                self.session.cursor_window = Some(id);
            }
            WindowEvent::CursorMoved { position, .. } => {
                #[cfg(not(any(target_os = "macos", target_os = "windows")))]
                {
                    self.session.cursor_window = Some(id);
                }
                window.trackpad.cursor_moved(position, window.coordinates);
                self.session.mouse_motion.cursor_moved(
                    id,
                    window.lock,
                    &mut window.cursor,
                    position,
                );
            }
            WindowEvent::CursorLeft { .. } => {
                window.trackpad.reset();
                if window.lock != LockOwner::None {
                    return;
                }
                let dragging = self.session.drag.attached_to(id);
                #[cfg(not(any(target_os = "macos", target_os = "windows")))]
                let preserve_cursor = matches!(self.session.drag.active, Some(ActiveDrag { window: owner, state: Drag::Floating(_), .. }) if owner == id);
                #[cfg(any(target_os = "macos", target_os = "windows"))]
                let preserve_cursor = false;
                #[cfg(target_os = "linux")]
                if matches!(
                    window.window.window_handle().map(|handle| handle.as_raw()),
                    Ok(RawWindowHandle::Wayland(_))
                ) {
                    let point = window.cursor.and_then(|cursor| window.point(cursor));
                    window.files.cursor_left(point);
                }
                #[cfg(not(any(target_os = "macos", target_os = "windows")))]
                {
                    window.cursor_entered = false;
                    if !preserve_cursor && self.session.cursor_window == Some(id) {
                        self.session.cursor_window = None;
                    }
                }
                if !preserve_cursor
                    && (dragging
                        || window
                            .active
                            .and_then(|surface| self.session.surfaces.get(&surface))
                            .is_none_or(|(ui, _)| {
                                ui.tree.pointer_capture(PointerId::Mouse).is_none()
                            }))
                {
                    window.cursor = None;
                }
                self.dispatch(
                    event_loop,
                    id,
                    InputEvent::PointerLeave {
                        id: PointerId::Mouse,
                    },
                );
                self.leave_drag_window(event_loop, id);
                self.refresh_floating_hover();
            }
            WindowEvent::MouseInput {
                device_id,
                state,
                button,
            } => {
                let input = mouse_button(button, state);
                if matches!(input, Mouse::Down(_)) {
                    if window.lock == LockOwner::None
                        && let Some(position) = window.touches.observed_mouse_position(device_id)
                    {
                        window.cursor = Some(position);
                    }
                    window.trackpad.reset();
                }
                match input {
                    Mouse::Down(PointerButton::Primary) => window.mouse_press = window.cursor,
                    Mouse::Up(PointerButton::Primary) => window.mouse_press = None,
                    _ => {}
                }
                self.mouse(event_loop, id, input);
            }
            WindowEvent::MouseWheel { delta, phase, .. } => {
                let cursor = window.cursor;
                let modifiers = input_modifiers(window.modifiers);
                let coordinates = window.coordinates;
                let phase = wheel_phase(delta, phase, coordinates, modifiers);
                if matches!(phase, Mouse::Wheel(..)) {
                    window.trackpad.reset();
                }
                let point = match cursor {
                    Some(cursor) => window.point(cursor),
                    None => self.session.file_pointer(id).or_else(|| {
                        let [width, height] = coordinates.mapping().logical_size();
                        Some([width * 0.5, height * 0.5])
                    }),
                };
                if let Some(point) = point {
                    let phase = match phase {
                        Mouse::TrackpadScroll(delta, modifiers, phase)
                            if cfg!(target_os = "macos") =>
                        {
                            let Some(window) = live_window(&mut self.session.windows, id) else {
                                return;
                            };
                            let phase = window.trackpad.phase(phase, delta, point, Instant::now());
                            Mouse::TrackpadScroll(delta, modifiers, phase)
                        }
                        phase => phase,
                    };
                    self.dispatch(event_loop, id, phase.at(PointerId::Mouse, point));
                } else if let Mouse::TrackpadScroll(
                    _,
                    modifiers,
                    phase @ (ScrollPhase::Ended | ScrollPhase::Cancelled),
                ) = phase
                {
                    if let Some(window) = live_window(&mut self.session.windows, id) {
                        window.trackpad.reset();
                    }
                    self.dispatch(
                        event_loop,
                        id,
                        Mouse::TrackpadScroll([0.0; 2], modifiers, phase)
                            .at(PointerId::Mouse, [-1.0; 2]),
                    );
                }
            }
            event @ (WindowEvent::PinchGesture { .. }
            | WindowEvent::RotationGesture { .. }
            | WindowEvent::DoubleTapGesture { .. }) => {
                let point = match window.cursor {
                    Some(cursor) => window.point(cursor),
                    None => Some(
                        window
                            .coordinates
                            .mapping()
                            .logical_size()
                            .map(|axis| axis * 0.5),
                    ),
                };
                if let Some((point, gesture)) = point.zip(touchpad_gesture(&event)) {
                    self.dispatch(event_loop, id, gesture.at(PointerId::Mouse, point));
                }
            }
            WindowEvent::HoveredFile(path) => window.files.hover(path),
            WindowEvent::HoveredFileCancelled => window.files.leave(),
            WindowEvent::DroppedFile(path) => {
                let point = window
                    .files
                    .needs_drop_point()
                    .then(|| self.session.file_pointer(id))
                    .flatten();
                if let Some(window) = live_window(&mut self.session.windows, id) {
                    window.files.drop_file(path, point);
                }
            }
            WindowEvent::Touch(touch) => {
                if matches!(touch.phase, TouchPhase::Started | TouchPhase::Cancelled) {
                    window.trackpad.reset();
                }
                if let Some(event) = window.touches.route(window.coordinates, touch) {
                    self.dispatch(event_loop, id, event);
                }
            }
            WindowEvent::ModifiersChanged(modifiers) => {
                if window.modifiers != modifiers {
                    window.trackpad.reset();
                }
                self.modifiers_changed(id, modifiers);
            }
            WindowEvent::KeyboardInput {
                event,
                is_synthetic,
                ..
            } => {
                window.trackpad.reset();
                let key = NativeKey::from_winit(&event, window.modifiers, is_synthetic);
                let cancels_drag = key.cancels_drag();
                key.dispatch(|event| {
                    if cancels_drag
                        && matches!(event, InputEvent::KeyDown { .. })
                        && self
                            .session
                            .active_mut(id)
                            .is_none_or(|(_, _, ui, _)| !ui.tree.ime_owns_input(ui.root, &event))
                    {
                        self.cancel_drag(event_loop);
                    }
                    self.dispatch(event_loop, id, event)
                });
            }
            WindowEvent::Ime(ime) => {
                let active = window.active;
                let transferring =
                    active.is_some_and(|surface| self.session.dock.transferring_from(id, surface));
                let consumes_key = native_ime_consumes_terminating_key(std::env::consts::OS, &ime);
                let enabled = matches!(ime, Ime::Enabled);
                if let Some(event) = window.ime_event(ime, transferring) {
                    self.dispatch(event_loop, id, event);
                    if consumes_key
                        && let Some((ui, _)) =
                            active.and_then(|surface| self.session.surfaces.get_mut(&surface))
                    {
                        ui.tree.finish_ime_key_sequence(ui.root);
                    }
                } else if enabled {
                    // Wayland can activate text input after the first cursor area was sent.
                    if let Some((_, ui)) = window.active_surface(&mut self.session.surfaces) {
                        window.update_ime(ui, &mut self.session.text);
                    }
                }
            }
            _ => {}
        }
    }

    pub(super) fn route_device_event(&mut self, event_loop: &ActiveEventLoop, event: DeviceEvent) {
        if let DeviceEvent::Button { button, state } = event {
            self.flush_mouse_motion(event_loop);
            // A native window can receive the same release later in this event batch.
            if button == PRIMARY_DEVICE_BUTTON && state == ElementState::Released {
                self.session.drag.note_release();
            }
            return;
        }
        let DeviceEvent::MouseMotion { delta: (x, y) } = event else {
            return;
        };
        let Some((mut id, mut owner)) = self.locked_window() else {
            return;
        };
        if self.session.mouse_motion.targets_another_window(id) {
            self.flush_mouse_motion(event_loop);
            let Some(target) = self.locked_window() else {
                return;
            };
            (id, owner) = target;
        }
        self.session.mouse_motion.push(id, owner, [x, y]);
    }

    pub(super) fn sync_environment(
        &mut self,
        id: HostWindowId,
        theme: Option<winit::window::Theme>,
        refresh_portal: bool,
    ) {
        let Some(window) = live_window(&mut self.session.windows, id) else {
            return;
        };
        let cached = (!refresh_portal).then_some(&window.environment);
        let environment = HostEnvironment::native(&window.window, theme, cached);
        if window
            .environment
            .refresh(environment, window.options.theme)
        {
            window.extracted = None;
            window.window.request_redraw();
        }
        if let Some((surface, ui)) = window.active_surface(&mut self.session.surfaces) {
            let mut input = window.frame_input(ui, 0.0);
            window.sync_surface_environment(surface, ui, &mut self.app, &mut input);
        }
    }
}
