//! Native event translation, input dispatch, and interaction-side redraw requests.

use std::{collections::HashMap, time::Instant};

use dockspace::geometry::LogicalPoint;
use dockspace::host::{LogicalPointerEvent, PointerClearance};
use dockspace::model::ItemId;
use dockspace::runtime::pointer::{
    HostPointerEvent, PointerButton as DockButton, PointerCancelReason, PointerDeviceKind,
    PointerEventMetadata, ScrollCancelReason, ScrollDelta, ScrollDeviceId, ScrollEvent,
    ScrollModifiers, ScrollMomentum, ScrollPhase as DockScrollPhase, ScrollSequenceId,
};
use fret_core::input::{PointerPhase as Mouse, ScrollPhase};
use fret_core::text::TextLayoutCache;
use fret_core::{
    CursorIcon, InputEvent, InputOrigin, InputResponse, InputSample, Modifiers, PointerButton,
    PointerId, UiTree,
};
use fret_dockspace::{PaneCapture, PointerRoute, pane_hit, raises_contained, route_pointer};
use winit::dpi::PhysicalPosition;
use winit::event::{
    DeviceEvent, DeviceId, ElementState, Modifiers as NativeModifiers, MouseScrollDelta,
    TouchPhase, WindowEvent,
};
use winit::event_loop::{ActiveEventLoop, DeviceEvents};
#[cfg(target_os = "linux")]
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::window::WindowId;

use super::super::docking::DOCK_SURFACE;
use super::super::input::{
    cancel_intercepted_key_chord, mouse_button, native_ime_consumes_terminating_key,
    native_ime_process_key, surface_input_after_intercept, surface_input_with_origin,
};
use super::super::key::input_modifiers;
use super::super::window::{PointerCaptureFallback, live_window};
use super::super::{HostApp, HostEnvironment, HostError, HostedSurface, LockOwner, NativeKey};
use super::drag::{ActiveDrag, Drag, MOUSE_CANCEL};
use super::{Driver, drain_actions};
#[cfg(test)]
use crate::session::SurfaceCoordinates;
use crate::{HostWindowId, SurfaceId};

fn modal_cleanup(event: &mut InputEvent) -> bool {
    match event {
        InputEvent::WindowFocus(_)
        | InputEvent::PointerCancel { .. }
        | InputEvent::PointerLeave { .. }
        | InputEvent::ExternalFileLeave => true,
        InputEvent::ImePreedit { text, .. } if text.is_empty() => true,
        InputEvent::TrackpadScroll { phase, delta, .. }
            if matches!(phase, ScrollPhase::Ended | ScrollPhase::Cancelled) =>
        {
            *phase = ScrollPhase::Cancelled;
            *delta = [0.0; 2];
            true
        }
        InputEvent::Pinch { phase, delta, .. }
            if matches!(phase, ScrollPhase::Ended | ScrollPhase::Cancelled) =>
        {
            *phase = ScrollPhase::Cancelled;
            *delta = 0.0;
            true
        }
        InputEvent::Rotate { phase, delta, .. }
            if matches!(phase, ScrollPhase::Ended | ScrollPhase::Cancelled) =>
        {
            *phase = ScrollPhase::Cancelled;
            *delta = 0.0;
            true
        }
        _ => false,
    }
}

fn modal_window_cleanup(event: &mut WindowEvent) -> bool {
    match event {
        WindowEvent::Touch(touch)
            if matches!(touch.phase, TouchPhase::Ended | TouchPhase::Cancelled) =>
        {
            // Native touch routing only cancels contacts that this window is tracking.
            touch.phase = TouchPhase::Cancelled;
        }
        WindowEvent::MouseWheel {
            delta: MouseScrollDelta::PixelDelta(delta),
            phase,
            ..
        } if matches!(phase, TouchPhase::Ended | TouchPhase::Cancelled) => {
            *phase = TouchPhase::Cancelled;
            *delta = PhysicalPosition::new(0.0, 0.0);
        }
        WindowEvent::PinchGesture { phase, delta, .. }
            if matches!(phase, TouchPhase::Ended | TouchPhase::Cancelled) =>
        {
            *phase = TouchPhase::Cancelled;
            *delta = 0.0;
        }
        WindowEvent::RotationGesture { phase, delta, .. }
            if matches!(phase, TouchPhase::Ended | TouchPhase::Cancelled) =>
        {
            *phase = TouchPhase::Cancelled;
            *delta = 0.0;
        }
        _ => return false,
    }
    true
}

#[test]
fn blocked_native_popup_touch_end_cancels_its_original_capture() {
    use super::ModalInputLock;
    use crate::session::input::TouchPositions;
    use fret_core::{ActionId, NodeKind, NodeStyle};
    use fret_render::Rect;
    use winit::event::Touch;

    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.node_mut(root)
        .unwrap()
        .set_bounds(Rect::new(0.0, 0.0, 80.0, 40.0))
        .unwrap();
    tree.set_click_action(root, Some(ActionId(1)));
    let mut popup = HostedSurface::new(tree, Default::default(), Default::default(), root);
    let mut touches = TouchPositions::default();
    let mapping = SurfaceCoordinates::new([80, 40], 1.0, 1.0).mapping();
    let location = PhysicalPosition::new(20.0, 10.0);
    let contact = |id, phase| Touch {
        id,
        phase,
        location,
        device_id: DeviceId::dummy(),
        force: None,
    };
    let id = 7;
    let pointer = PointerId::Touch(id);
    let start = touches
        .route(mapping, contact(id, TouchPhase::Started))
        .unwrap();
    surface_input_with_origin(&mut popup, &start, InputOrigin::Real, |_| None);
    assert_eq!(popup.active_touches, [pointer]);
    assert_eq!(popup.tree.pointer_capture(pointer).unwrap().target, root);
    assert!(popup.tree.window_has_focus(root));

    let primary = HostWindowId::PRIMARY;
    let popup_window = HostWindowId(2);
    let lock = ModalInputLock {
        window: primary,
        pane: Some(SurfaceId(3)),
    };
    assert!(lock.blocks_window(popup_window, |window| {
        (window == popup_window).then_some((primary, SurfaceId::ROOT))
    }));
    for phase in [TouchPhase::Started, TouchPhase::Moved] {
        assert!(!modal_window_cleanup(&mut WindowEvent::Touch(contact(
            id, phase
        ))));
    }
    let mut end = WindowEvent::Touch(contact(id, TouchPhase::Ended));
    assert!(
        modal_window_cleanup(&mut end),
        "blocked touch end must reach native touch routing"
    );
    let WindowEvent::Touch(end) = end else {
        unreachable!()
    };
    let mut event = touches.route(mapping, end).unwrap();
    assert!(matches!(event, InputEvent::PointerCancel { id } if id == pointer));
    assert!(modal_cleanup(&mut event));
    surface_input_with_origin(&mut popup, &event, InputOrigin::Real, |_| None);
    assert!(popup.active_touches.is_empty());
    assert!(popup.tree.pointer_capture(pointer).is_none());
    assert!(popup.tree.pending_actions().is_empty());
    assert!(popup.tree.window_has_focus(root));
    assert!(
        touches
            .route(mapping, contact(id, TouchPhase::Moved))
            .is_none()
    );
    assert!(
        touches
            .route(mapping, contact(id + 1, TouchPhase::Cancelled))
            .is_none()
    );
}

#[test]
fn a_blocked_trackpad_end_cleans_up_without_applying_its_final_delta() {
    let mut end = Mouse::TrackpadScroll([0.0, 3.0], Modifiers::default(), ScrollPhase::Ended)
        .at(PointerId::Mouse, [12.0, 20.0]);
    assert!(modal_cleanup(&mut end));
    assert!(matches!(
        end,
        InputEvent::TrackpadScroll {
            delta: [0.0, 0.0],
            phase: ScrollPhase::Cancelled,
            ..
        }
    ));

    let mut update = Mouse::TrackpadScroll([0.0, 3.0], Modifiers::default(), ScrollPhase::Moved)
        .at(PointerId::Mouse, [12.0, 20.0]);
    assert!(!modal_cleanup(&mut update));
    assert!(modal_cleanup(&mut InputEvent::PointerCancel {
        id: PointerId::Touch(7)
    }));
}

const PRIMARY_DEVICE_BUTTON: u32 = if cfg!(target_os = "linux") { 1 } else { 0 };

#[derive(Clone, Copy)]
enum ScrollReceiver {
    Pane(PaneCapture),
    Dock,
    Blocked,
}

#[derive(Default)]
pub(in crate::session) struct DockScroll {
    devices: HashMap<DeviceId, ScrollDeviceId>,
    sequences: HashMap<ScrollDeviceId, (ScrollSequenceId, ScrollReceiver)>,
    next_sequence: u64,
}

impl DockScroll {
    fn ended_surface(
        &self,
        device: DeviceId,
        hovered: Option<SurfaceId>,
        surface: impl Fn(ItemId) -> SurfaceId,
    ) -> Option<SurfaceId> {
        match self
            .devices
            .get(&device)
            .and_then(|device| self.sequences.get(device))
        {
            Some((_, ScrollReceiver::Pane(capture))) => Some(surface(capture.placement.item)),
            Some((_, ScrollReceiver::Dock | ScrollReceiver::Blocked)) => None,
            None => hovered,
        }
    }

    fn sample(
        &mut self,
        device: Option<DeviceId>,
        phase: Mouse,
    ) -> Option<(ScrollEvent, Option<ScrollReceiver>)> {
        let (delta, modifiers, phase) = match phase {
            Mouse::Wheel(delta, modifiers) => (delta, modifiers, None),
            Mouse::TrackpadScroll(delta, modifiers, phase) => (delta, modifiers, Some(phase)),
            _ => return None,
        };
        let next_device = self.devices.len() as u64 + 1;
        let device = device.map_or(ScrollDeviceId::new(0), |device| {
            *self
                .devices
                .entry(device)
                .or_insert(ScrollDeviceId::new(next_device))
        });
        let modifiers = ScrollModifiers::new(
            modifiers.shift,
            modifiers.ctrl,
            modifiers.alt,
            modifiers.meta,
        );
        let [x, y] = delta.map(f64::from);
        let delta = ScrollDelta::LogicalPoints { x, y };
        let active = self.sequences.get(&device).copied();
        let (sample, receiver) = match (phase, active) {
            (None, _) => (DockScrollPhase::Discrete { delta }, None),
            (Some(ScrollPhase::Started), _) | (Some(ScrollPhase::Moved), None) => {
                self.next_sequence += 1;
                (
                    DockScrollPhase::Begin {
                        sequence: ScrollSequenceId::new(self.next_sequence),
                        delta: Some(delta),
                    },
                    None,
                )
            }
            (Some(ScrollPhase::Moved), Some((sequence, receiver))) => {
                (DockScrollPhase::Update { sequence, delta }, Some(receiver))
            }
            (Some(ScrollPhase::Ended), Some((sequence, receiver))) => {
                self.sequences.remove(&device);
                (
                    DockScrollPhase::End {
                        sequence,
                        delta: Some(delta),
                    },
                    Some(receiver),
                )
            }
            (Some(ScrollPhase::Cancelled), Some((sequence, receiver))) => {
                self.sequences.remove(&device);
                (
                    DockScrollPhase::Cancel {
                        sequence,
                        reason: ScrollCancelReason::PlatformCancelled,
                    },
                    Some(receiver),
                )
            }
            _ => return None,
        };
        Some((
            ScrollEvent::new(device, sample, ScrollMomentum::Unknown, modifiers),
            receiver,
        ))
    }
}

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
    mapping: fret_render::SurfaceMapping,
    modifiers: Modifiers,
) -> Mouse {
    match delta {
        MouseScrollDelta::LineDelta(x, y) => Mouse::Wheel([-x * 24.0, -y * 24.0], modifiers),
        MouseScrollDelta::PixelDelta(pos) => {
            let delta = [-pos.x, -pos.y].map(|delta| (delta / f64::from(mapping.scale())) as f32);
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
            wheel_phase(delta, native, coordinates.mapping(), Modifiers::default()),
            Mouse::TrackpadScroll([-4.0, 2.0], _, phase) if phase == logical
        ));
    }
    assert!(matches!(
        wheel_phase(
            MouseScrollDelta::LineDelta(0.0, 1.0),
            TouchPhase::Moved,
            coordinates.mapping(),
            Modifiers::default()
        ),
        Mouse::Wheel([0.0, -24.0], _)
    ));
}

#[cfg(test)]
#[test]
fn momentum_handoff_keeps_the_gesture_and_chains_at_the_inner_boundary() {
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
    let device = DeviceId::dummy();
    let point = [20.0, 20.0];
    for (position, gap, reset, expected_phase) in [
        (point, 4, false, ScrollPhase::Moved),
        ([100.0, 20.0], 4, false, ScrollPhase::Started),
        (point, 200, false, ScrollPhase::Started),
        (point, 4, true, ScrollPhase::Started),
    ] {
        let _ = tree.set_scroll_offset(root, [0.0; 2]);
        let _ = tree.set_scroll_offset(inner, [0.0; 2]);
        let mut handoff = TrackpadHandoff::default();
        let mut send = |handoff: &mut TrackpadHandoff, phase, delta, point, millis| {
            let phase = handoff
                .phase(
                    device,
                    phase,
                    [0.0, delta],
                    point,
                    None,
                    start + Duration::from_millis(millis),
                    |_| false,
                )
                .phase;
            let _ = tree.dispatch(
                root,
                Mouse::TrackpadScroll([0.0, delta], Modifiers::default(), phase)
                    .at(PointerId::Mouse, point),
                Default::default(),
            );
            phase
        };
        send(&mut handoff, ScrollPhase::Started, 5.0, point, 0);
        send(&mut handoff, ScrollPhase::Moved, 25.0, point, 5);
        send(&mut handoff, ScrollPhase::Ended, 0.0, point, 10);
        if reset {
            handoff.cursor_moved(PhysicalPosition::new(25.0, 20.0), coordinates.mapping());
            handoff.cursor_moved(PhysicalPosition::new(20.0, 20.0), coordinates.mapping());
        }
        assert_eq!(
            send(&mut handoff, ScrollPhase::Started, 0.0, position, 10 + gap),
            expected_phase
        );
        send(&mut handoff, ScrollPhase::Moved, 17.0, position, 11 + gap);
        send(&mut handoff, ScrollPhase::Ended, 0.0, position, 12 + gap);
        assert_eq!(tree.scroll_offset(inner), [0.0, 30.0]);
        assert_eq!(tree.scroll_offset(root), [0.0, 17.0]);
    }
}

#[cfg(test)]
#[test]
fn zero_delta_momentum_start_waits_for_direction_and_respects_input_reset() {
    use super::super::input::TrackpadHandoff;

    let now = Instant::now();
    let device = DeviceId::dummy();
    let point = [20.0, 20.0];
    for (next, reset, interrupted, expected) in [
        ([0.0, 8.0], false, false, ScrollPhase::Moved),
        ([0.0, -8.0], false, false, ScrollPhase::Started),
        ([8.0, 0.0], false, false, ScrollPhase::Started),
        ([0.0, 8.0], true, false, ScrollPhase::Started),
        ([0.0, 8.0], false, true, ScrollPhase::Started),
    ] {
        let mut handoff = TrackpadHandoff::default();
        handoff.phase(
            device,
            ScrollPhase::Started,
            [0.0, 6.0],
            point,
            None,
            now,
            |_| false,
        );
        handoff.phase(
            device,
            ScrollPhase::Ended,
            [0.0; 2],
            point,
            None,
            now,
            |_| false,
        );
        let start = handoff
            .phase(
                device,
                ScrollPhase::Started,
                [0.0; 2],
                point,
                None,
                now,
                |_| false,
            )
            .phase;
        assert_eq!(start, ScrollPhase::Moved);
        if reset {
            handoff.reset();
        }
        if interrupted {
            handoff.interrupt();
        }
        assert_eq!(
            handoff
                .phase(device, ScrollPhase::Moved, next, point, None, now, |_| {
                    false
                })
                .phase,
            expected
        );
    }
}

#[cfg(test)]
#[test]
fn retired_overlay_keeps_native_momentum_off_the_page_after_escape_or_click() {
    use std::time::Duration;

    use fret_core::behaviors::{Layer, LayerKind};
    use fret_core::layout::{LayoutPass, Length, Overflow, ViewportMetrics};
    use fret_core::{ActionId, KeyCode, KeyStroke, NodeKind, NodeStyle, UiAction};

    use super::super::input::TrackpadHandoff;

    let now = Instant::now();
    let device = DeviceId::dummy();
    let box_style = |width, height| {
        NodeStyle::default().with(|style| {
            style.width = Length::Px(width);
            style.height = Length::Px(height);
            style.flex_shrink = 0.0;
        })
    };
    let scroller =
        |width, height| box_style(width, height).with(|style| style.overflow_y = Overflow::Scroll);
    for overflow in [false, true] {
        for escape in [false, true] {
            for gap in [119, 120] {
                let mut tree = UiTree::new();
                tree.set_reduced_motion(true);
                let root = tree.spawn(NodeKind::Box, scroller(120.0, 100.0));
                tree.spawn_child(root, NodeKind::Box, box_style(120.0, 240.0))
                    .unwrap();
                let popup = tree.spawn(NodeKind::Box, scroller(90.0, 60.0));
                if overflow {
                    tree.spawn_child(popup, NodeKind::Box, box_style(90.0, 180.0))
                        .unwrap();
                }
                tree.set_click_action(popup, Some(ActionId(1)));
                tree.open_layer(
                    root,
                    Layer::new(popup, LayerKind::Popover)
                        .with(|layer| layer.dismiss_on_escape = true),
                )
                .unwrap();
                tree.layout(LayoutPass::new(ViewportMetrics::new([120.0, 100.0])));
                let rect = tree.visual_bounds(popup).unwrap();
                let point = [rect.x + rect.width / 2.0, rect.y + rect.height / 2.0];
                let mut handoff = TrackpadHandoff::default();
                let send =
                    |tree: &mut UiTree, handoff: &mut TrackpadHandoff, phase, delta, millis| {
                        let delta = [0.0, delta];
                        let phase = handoff
                            .phase(
                                device,
                                phase,
                                delta,
                                point,
                                Some(SurfaceId::ROOT),
                                now + Duration::from_millis(millis),
                                |_| tree.has_retired_wheel_gesture(root, PointerId::Mouse),
                            )
                            .phase;
                        tree.dispatch(
                            root,
                            Mouse::TrackpadScroll(delta, Modifiers::default(), phase)
                                .at(PointerId::Mouse, point),
                            Default::default(),
                        )
                    };
                assert!(send(&mut tree, &mut handoff, ScrollPhase::Started, 7.0, 0).consumed);
                assert_eq!(
                    tree.scroll_offset(popup)[1],
                    if overflow { 7.0 } else { 0.0 }
                );
                send(&mut tree, &mut handoff, ScrollPhase::Ended, 0.0, 1);
                handoff.interrupt();
                if escape {
                    let response = tree.dispatch(
                        root,
                        InputEvent::KeyDown {
                            stroke: KeyStroke::logical(KeyCode::Escape, Modifiers::default()),
                            repeat: false,
                        },
                        Default::default(),
                    );
                    assert!(response.consumed);
                } else {
                    for phase in [
                        Mouse::Down(PointerButton::Primary),
                        Mouse::Up(PointerButton::Primary),
                    ] {
                        let _ = tree.dispatch(
                            root,
                            phase.at(PointerId::Mouse, point),
                            Default::default(),
                        );
                    }
                    assert!(matches!(
                        tree.drain_actions().next(),
                        Some(UiAction::Trigger {
                            action: ActionId(1),
                            ..
                        })
                    ));
                    assert!(tree.retire_layer(popup));
                }
                assert!(tree.has_retired_wheel_gesture(root, PointerId::Mouse));
                let _ = tree.tick_caret(gap as f32 / 1000.0);
                send(&mut tree, &mut handoff, ScrollPhase::Started, 0.0, 1 + gap);
                assert!(send(&mut tree, &mut handoff, ScrollPhase::Moved, 9.0, 1 + gap).consumed);
                assert_eq!(
                    tree.scroll_offset(root)[1],
                    if gap == 119 { 0.0 } else { 9.0 }
                );
                send(&mut tree, &mut handoff, ScrollPhase::Ended, 0.0, 2 + gap);
                let _ = tree.tick_caret(0.121);
                assert!(
                    send(
                        &mut tree,
                        &mut handoff,
                        ScrollPhase::Started,
                        11.0,
                        123 + gap
                    )
                    .consumed
                );
                assert_eq!(
                    tree.scroll_offset(root)[1],
                    if gap == 119 { 11.0 } else { 20.0 }
                );
            }
        }
    }

    let mut tree = UiTree::new();
    tree.set_reduced_motion(true);
    let root = tree.spawn(NodeKind::Box, box_style(120.0, 100.0));
    let popup = tree.spawn(NodeKind::Box, scroller(90.0, 60.0));
    tree.spawn_child(popup, NodeKind::Box, box_style(90.0, 180.0))
        .unwrap();
    tree.open_layer(
        root,
        Layer::new(popup, LayerKind::Popover).with(|layer| layer.dismiss_on_blur = true),
    )
    .unwrap();
    tree.layout(LayoutPass::new(ViewportMetrics::new([120.0, 100.0])));
    let rect = tree.visual_bounds(popup).unwrap();
    let origin = [rect.x + rect.width / 2.0, rect.y + rect.height / 2.0];
    let moved = [origin[0] + 30.0, origin[1]];

    let mut handoff = TrackpadHandoff::default();
    let pane_a = Some(SurfaceId::ROOT);
    let pane_b = Some(SurfaceId(2));
    let mut dock = DockScroll::default();
    let device_key = ScrollDeviceId::new(1);
    let pane_a_item = ItemId::new(7);
    dock.devices.insert(device, device_key);
    dock.sequences.insert(
        device_key,
        (
            ScrollSequenceId::new(1),
            ScrollReceiver::Pane(PaneCapture {
                placement: fret_dockspace::PanePlacement {
                    surface: DOCK_SURFACE,
                    item: pane_a_item,
                    layout_bounds: Default::default(),
                    clip: Default::default(),
                },
                local: origin,
            }),
        ),
    );
    assert_eq!(
        handoff
            .phase(
                device,
                ScrollPhase::Started,
                [0.0, 6.0],
                origin,
                pane_a,
                now,
                |_| false
            )
            .phase,
        ScrollPhase::Started
    );
    let end_owner = dock.ended_surface(device, pane_b, |item| {
        assert_eq!(item, pane_a_item);
        SurfaceId::ROOT
    });
    assert_eq!(end_owner, pane_a);
    for (phase, delta) in [
        (ScrollPhase::Started, [0.0, 6.0]),
        (ScrollPhase::Ended, [0.0; 2]),
    ] {
        let _ = tree.dispatch(
            root,
            Mouse::TrackpadScroll(delta, Modifiers::default(), phase).at(PointerId::Mouse, origin),
            Default::default(),
        );
    }
    handoff.phase(
        device,
        ScrollPhase::Ended,
        [0.0; 2],
        origin,
        end_owner,
        now,
        |_| false,
    );
    handoff.cursor_moved(
        PhysicalPosition::new(f64::from(moved[0]), f64::from(moved[1])),
        SurfaceCoordinates::new([120, 100], 1.0, 1.0).mapping(),
    );
    handoff.interrupt();
    handoff.pane_switched(SurfaceId::ROOT, SurfaceId(2));
    let _ = tree.dispatch(root, InputEvent::WindowFocus(false), Default::default());
    assert!(!tree.surface_layers(root).any(|layer| layer.root == popup));
    assert!(tree.has_retired_wheel_gesture(root, PointerId::Mouse));
    let outcome = handoff.phase(
        device,
        ScrollPhase::Started,
        [0.0, 8.0],
        moved,
        pane_b,
        now + Duration::from_millis(20),
        |surface| surface == pane_a && tree.has_retired_wheel_gesture(root, PointerId::Mouse),
    );
    assert!(outcome.swallow);
    assert!(
        handoff
            .phase(
                device,
                ScrollPhase::Moved,
                [0.0, 5.0],
                moved,
                pane_b,
                now + Duration::from_millis(30),
                |_| false
            )
            .swallow
    );
    assert!(
        handoff
            .phase(
                device,
                ScrollPhase::Ended,
                [0.0; 2],
                moved,
                pane_b,
                now + Duration::from_millis(40),
                |_| false
            )
            .swallow
    );
    let fresh = handoff.phase(
        device,
        ScrollPhase::Started,
        [0.0, 7.0],
        moved,
        pane_b,
        now + Duration::from_millis(60),
        |_| false,
    );
    assert!(!fresh.swallow);
    assert_eq!(fresh.phase, ScrollPhase::Started);
}

fn locked_motion(
    owner: LockOwner,
    cursor: Option<PhysicalPosition<f64>>,
    mapping: fret_render::SurfaceMapping,
    scrub_mapping: Option<fret_render::SurfaceMapping>,
    delta: [f64; 2],
) -> Option<InputEvent> {
    (owner != LockOwner::None).then(|| {
        let point = cursor.map_or_else(
            || {
                let [width, height] = mapping.logical_size();
                [width * 0.5, height * 0.5]
            },
            |cursor| mapping.logical_point([cursor.x as f32, cursor.y as f32]),
        );
        let scale = scrub_mapping.unwrap_or(mapping);
        #[cfg(target_os = "macos")]
        let delta = delta.map(|points| points * f64::from(scale.dpi()));
        let delta = delta.map(|delta| (delta / f64::from(scale.scale())) as f32);
        Mouse::Move(delta).at(PointerId::Mouse, point)
    })
}

#[cfg(any(target_os = "windows", test))]
fn fractional_wheel_overlay(
    surface: SurfaceId,
    ui: &HostedSurface,
    point: [f32; 2],
) -> Option<super::super::input::WheelOverlay> {
    use fret_core::behaviors::LayerKind;

    let hit = ui.tree.hit_test(ui.root, point);
    let shield = hit
        .is_none()
        .then(|| ui.tree.pointer_modal_shield_at(ui.root, point))
        .flatten();
    let root = shield
        .or_else(|| {
            ui.tree.surface_layers(ui.root).rfind(|layer| {
                !ui.tree
                    .pseudo_state(layer.root)
                    .contains(fret_core::PseudoState::EXITING)
                    && (hit.is_some_and(|hit| {
                        ui.tree.interaction_root(hit) == ui.root
                            && std::iter::successors(Some(hit), |&node| ui.tree.parent(node))
                                .any(|node| node == layer.root)
                    }) || hit.is_none() && layer.kind == LayerKind::Menu && layer.occlude)
            })
        })
        .or_else(|| ui.tree.active_modal_for(ui.root, hit.unwrap_or(ui.root)))?
        .root;
    Some(super::super::input::WheelOverlay {
        surface,
        root,
        opening: ui.tree.layer_open_generation(root)?,
    })
}

#[test]
fn fractional_wheel_tail_records_a_panel_modal_with_no_backdrop_hit_node() {
    use fret_core::behaviors::{Layer, LayerKind, PortalClip, PortalModal};
    use fret_core::layout::{LayoutPass, Length, RootSizing, ViewportMetrics};
    use fret_core::{NodeKind, NodeStyle, SeatId};

    let mut tree = UiTree::new();
    tree.set_reduced_motion(true);
    let mut sized_box = |width, height| {
        tree.spawn(
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.width = Length::Px(width);
                style.height = Length::Px(height);
            }),
        )
    };
    let root = sized_box(240.0, 200.0);
    let panel = sized_box(84.0, 70.0);
    let modal = sized_box(20.0, 10.0);
    tree.append_child(root, panel).unwrap();
    tree.append_child(root, modal).unwrap();
    let layout =
        LayoutPass::new(ViewportMetrics::new([240.0, 200.0])).for_root(root, RootSizing::Surface);
    tree.layout(layout);
    let host = tree
        .capture_portal_host(root, panel, PortalClip::Surface, PortalModal::Local)
        .unwrap();
    tree.open_portal(
        host,
        Layer::new(modal, LayerKind::Modal),
        None,
        None,
        SeatId::PRIMARY,
    )
    .unwrap();
    tree.layout(
        LayoutPass::new(ViewportMetrics::new([240.0, 200.0])).for_root(root, RootSizing::Surface),
    );
    let backdrop = [45.0, 32.0];
    assert_eq!(tree.hit_test(root, backdrop), None);
    assert!(tree.active_modal_for(root, root).is_none());
    let ui = HostedSurface::new(tree, Default::default(), Default::default(), root);
    let overlay = fractional_wheel_overlay(SurfaceId::ROOT, &ui, backdrop).unwrap();
    assert_eq!(overlay.root, modal);
    assert!(fractional_wheel_overlay(SurfaceId::ROOT, &ui, [180.0, 160.0]).is_none());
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
    apply: impl FnOnce(bool, bool, PointerCaptureFallback) -> bool,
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
    let applied = response.pointer_lock.is_none_or(|lock| {
        let fallback = if ui
            .tree
            .pointer_capture(PointerId::Mouse)
            .is_some_and(|capture| capture.pointer_lock)
        {
            PointerCaptureFallback::Retain
        } else {
            PointerCaptureFallback::Cancel
        };
        apply(lock, mouse_lock_hides_cursor(&ui.tree), fallback)
    });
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
            @fret(1)

            state shown: Bool = true
            template Main {
                dialog &dialog {
                    key: "dialog"
                    open <=> shown
                    button &trigger @part(trigger) {
                        value: "Open"
                    }
                    box &panel @part(content) {
                        key: "panel"
                        width: 180px
                        height: 100px
                        text_input &editor {
                            key: "editor"
                            width: 120px
                            height: 30px
                            autofocus: true
                        }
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
    use crate::SurfaceId;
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
        let revision = ui.store.value_revision();
        let (flushed, applied) = settle_input_lock(
            &mut App,
            SurfaceId::ROOT,
            &mut ui,
            revision,
            &mut response,
            &mut TextLayoutCache::new(),
            |lock, hide, fallback| {
                assert!(lock);
                assert_eq!(hide, hide_cursor);
                assert_eq!(
                    fallback == PointerCaptureFallback::Retain,
                    capture_locks == Some(true)
                );
                fallback == PointerCaptureFallback::Retain
            },
        );
        flushed.unwrap();
        assert_eq!(applied, capture_locks == Some(true));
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
        @fret(1)

        template Scrubber {
            box {
                width: 120px
                height: 32px
                drag_number {
                    value <=> amount
                    min: 0
                    max: 100
                    width: 120px
                    height: 32px
                    disabled: disabled
                    hide-scrub-cursor: true
                    box @part(handle) {
                        width: 60px
                        height: 32px
                    }
                    text_input @part(input) {
                        width: 60px
                        height: 32px
                    }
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
        |lock, hide_cursor, _| {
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
    assert!(
        locked_motion(
            LockOwner::None,
            None,
            coordinates.mapping(),
            None,
            [10.0, -5.0]
        )
        .is_none()
    );
    let expected = if cfg!(target_os = "macos") {
        [8.0, -4.0]
    } else {
        [4.0, -2.0]
    };
    assert!(matches!(
        locked_motion(LockOwner::EngineFpsLook, None, coordinates.mapping(), None, [10.0, -5.0]),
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
    let resized = SurfaceCoordinates::new([800, 400], 1.0, 1.0);
    assert!(matches!(
        locked_motion(
            LockOwner::FretWidget,
            None,
            resized.mapping(),
            Some(coordinates.mapping()),
            native
        ),
        Some(InputEvent::PointerMove {
            point: [400.0, 200.0],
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
        locked_motion(motion.owner, cursor, coordinates.mapping(), None, motion.delta),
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
    pub(super) fn cancel_dock_pointer(
        &mut self,
        event_loop: &ActiveEventLoop,
        id: HostWindowId,
    ) -> bool {
        self.cancel_dock_pointers(event_loop, id, None)
    }

    pub(super) fn cancel_dock_mouse(
        &mut self,
        event_loop: &ActiveEventLoop,
        id: HostWindowId,
    ) -> bool {
        self.cancel_dock_pointers(event_loop, id, Some(PointerId::Mouse))
    }

    fn cancel_dock_pointers(
        &mut self,
        event_loop: &ActiveEventLoop,
        id: HostWindowId,
        only: Option<PointerId>,
    ) -> bool {
        let Some(dock) = self
            .session
            .dock
            .as_mut()
            .filter(|_| id == HostWindowId::PRIMARY)
        else {
            return false;
        };
        let mouse = dockspace::host::DEFAULT_MOUSE_POINTER;
        let active: Vec<_> = std::iter::once((PointerId::Mouse, mouse))
            .chain(dock.pointers.iter().map(|(&id, &pointer)| (id, pointer)))
            .filter(|&(source, pointer)| {
                only.is_none_or(|only| only == source) && dock.host.has_active_manipulation(pointer)
            })
            .collect();
        for &(source, pointer) in &active {
            match dock.host.cancel_pointer(
                pointer,
                DOCK_SURFACE,
                PointerCancelReason::ExplicitCancellation,
            ) {
                Ok(_) => {
                    dock.swallowed_release.insert(source);
                    dock.dock_presses.remove(&source);
                    dock.raised_presses.remove(&source);
                }
                Err(error) => self.app.on_error(id, &error.to_string()),
            }
        }
        if !active.is_empty() {
            dock.device_release = false;
            if let Some(window) = self.session.windows.get_mut(&id) {
                window.mouse_press = None;
                if active.iter().any(|&(source, _)| source == PointerId::Mouse) {
                    window.set_dock_cursor(None);
                }
            }
            if self.session.drag.active.is_none() {
                event_loop.listen_device_events(DeviceEvents::WhenFocused);
            }
            self.request_dock_redraw();
        }
        !active.is_empty()
    }

    fn submit_dock_pointer(&mut self, event_loop: &ActiveEventLoop, logical: LogicalPointerEvent) {
        let dock = self.session.dock.as_mut().expect("docked window");
        match dock.host.submit_pointer(logical) {
            Ok(report) => {
                if dock.host.has_active_manipulation(logical.pointer) {
                    event_loop.listen_device_events(DeviceEvents::Always);
                } else if self.session.drag.active.is_none() {
                    event_loop.listen_device_events(DeviceEvents::WhenFocused);
                }
                if report.repaint_surfaces().contains(&DOCK_SURFACE) {
                    self.request_dock_redraw();
                }
                if let Err(error) = self.approve_dock_closes(event_loop) {
                    self.app.on_error(HostWindowId::PRIMARY, &error.to_string());
                }
            }
            Err(error) => self.app.on_error(HostWindowId::PRIMARY, &error.to_string()),
        }
    }

    fn retire_dock_pointer(
        &mut self,
        event_loop: &ActiveEventLoop,
        source: PointerId,
    ) -> Option<SurfaceId> {
        let id = HostWindowId::PRIMARY;
        let dock = self.session.dock.as_mut()?;
        if let Some(window) = self.session.windows.get_mut(&id) {
            window.touches.forget(source);
            if source == PointerId::Mouse {
                window.set_dock_cursor(None);
            }
        }
        if source == PointerId::Mouse {
            dock.device_release = false;
        }
        let pointer = dock.pointer(source);
        dock.pointers.remove(&source);
        dock.swallowed_release.remove(&source);
        let hovered = dock.hovered.remove(&source);
        let target = dock
            .captures
            .remove(&source)
            .map(|capture| capture.placement.item)
            .or(hovered)
            .map(|item| dock.surface(item));
        let dock_press = dock.dock_presses.remove(&source) | dock.raised_presses.remove(&source);
        if dock_press || dock.host.has_active_manipulation(pointer) {
            if let Err(error) = dock.host.cancel_pointer(
                pointer,
                DOCK_SURFACE,
                PointerCancelReason::ExplicitPlatformCancellation,
            ) {
                self.app.on_error(id, &error.to_string());
            }
            if self.session.drag.active.is_none() {
                event_loop.listen_device_events(DeviceEvents::WhenFocused);
            }
            self.request_dock_redraw();
        }
        target
    }

    fn dock_pointer(
        &mut self,
        event_loop: &ActiveEventLoop,
        event: &InputEvent,
        scroll_device: Option<DeviceId>,
    ) -> Option<(SurfaceId, InputEvent)> {
        let id = HostWindowId::PRIMARY;
        let source = event.pointer_id()?;
        let pane_lock = self
            .session
            .modal_input_lock()
            .filter(|lock| lock.window == id)
            .and_then(|lock| lock.pane);
        let dock = self.session.dock.as_mut()?;
        if matches!(
            event,
            InputEvent::PointerUp {
                button: PointerButton::Primary,
                ..
            }
        ) && let Some(modal_pane) = pane_lock
            && let Some(capture) = dock.captures.get(&source)
        {
            let surface = dock.surface(capture.placement.item);
            if surface != modal_pane {
                self.dispatch_to(
                    event_loop,
                    id,
                    Some(surface),
                    InputEvent::PointerCancel { id: source }.into(),
                    false,
                );
                self.retire_dock_pointer(event_loop, source);
                self.finish_dock_touch(event_loop, id, surface, source);
                return None;
            }
        }
        let (phase, point) = match *event {
            InputEvent::PointerMove { point, delta, .. } => (Mouse::Move(delta), point),
            InputEvent::PointerDown { point, button, .. } => (Mouse::Down(button), point),
            InputEvent::PointerUp { point, button, .. } => (Mouse::Up(button), point),
            InputEvent::Wheel {
                point,
                delta,
                modifiers,
                ..
            } => (Mouse::Wheel(delta, modifiers), point),
            InputEvent::TrackpadScroll {
                point,
                delta,
                modifiers,
                phase,
                ..
            } => (Mouse::TrackpadScroll(delta, modifiers, phase), point),
            InputEvent::Pinch {
                position,
                delta,
                phase,
                ..
            } => (Mouse::Pinch(delta, phase), position),
            InputEvent::Rotate {
                position,
                delta,
                phase,
                ..
            } => (Mouse::Rotate(delta, phase), position),
            InputEvent::DoubleTap { position, .. } => (Mouse::DoubleTap, position),
            InputEvent::PointerCancel { .. } => {
                return self
                    .retire_dock_pointer(event_loop, source)
                    .map(|surface| (surface, event.clone()));
            }
            InputEvent::PointerLeave { .. } => {
                if source == PointerId::Mouse
                    && !dock
                        .host
                        .has_active_manipulation(dockspace::host::DEFAULT_MOUSE_POINTER)
                    && let Some(window) = self.session.windows.get_mut(&id)
                {
                    window.set_dock_cursor(None);
                }
                return dock
                    .hovered
                    .remove(&source)
                    .map(|item| (dock.surface(item), event.clone()));
            }
            _ => return None,
        };
        if matches!(phase, Mouse::Down(PointerButton::Primary)) {
            dock.swallowed_release.remove(&source);
        }
        if source == PointerId::Mouse && matches!(phase, Mouse::Up(PointerButton::Primary)) {
            dock.device_release = false;
            if dock.mouse_outside && self.cancel_dock_mouse(event_loop, id) {
                return None;
            }
        }
        let dock = self.session.dock.as_mut()?;
        if matches!(phase, Mouse::Up(PointerButton::Primary))
            && dock.swallowed_release.remove(&source)
        {
            dock.pointers.remove(&source);
            return None;
        }
        let pointer = dock.pointer(source);
        let device = match source {
            PointerId::Mouse => PointerDeviceKind::Mouse,
            PointerId::Touch(_) => PointerDeviceKind::Touch,
            PointerId::Pen(_) => PointerDeviceKind::Pen,
            PointerId::Ray(_) => PointerDeviceKind::Unknown,
        };
        let window = self.session.windows.get_mut(&id)?;
        let frame = dock.presented.as_ref()?;
        let map = &frame.panes;
        let capture = dock.captures.get(&source).copied();
        let position = LogicalPoint::new(f64::from(point[0]), f64::from(point[1])).ok();
        let clearance = if window.occluded || !frame.mapping.contains_logical_point(point) {
            PointerClearance::Blocked
        } else {
            position
                .and_then(|position| pane_hit(dock.host.session(), map, position, device))
                .and_then(|(pane, local)| {
                    let surface = dock.surface(pane.item);
                    let (ui, _) = self.session.surfaces.get(&surface)?;
                    Some(self.app.pointer_clearance(surface, ui, local))
                })
                .unwrap_or(PointerClearance::Unobstructed)
        };
        let button_to_dock = |button| match button {
            PointerButton::Primary => DockButton::Primary,
            PointerButton::Secondary => DockButton::Secondary,
            PointerButton::Middle => DockButton::Middle,
            PointerButton::Other(other) => DockButton::Other(other),
        };
        let sample = match phase {
            Mouse::Down(button) => HostPointerEvent::ButtonPressed(button_to_dock(button)),
            Mouse::Up(button) if source != PointerId::Mouse => {
                HostPointerEvent::ContactEnded(button_to_dock(button))
            }
            Mouse::Up(button) => HostPointerEvent::ButtonReleased(button_to_dock(button)),
            _ => HostPointerEvent::Moved,
        };
        let scrolling = matches!(phase, Mouse::Wheel(..) | Mouse::TrackpadScroll(..));
        let scroll = dock.scroll.sample(scroll_device, phase);
        if scrolling && scroll.is_none() {
            return None;
        }
        let logical = scroll
            .map_or_else(
                || LogicalPointerEvent::mouse(DOCK_SURFACE, position, sample, clearance),
                |(scroll, _)| {
                    LogicalPointerEvent::scroll(DOCK_SURFACE, position, scroll, clearance)
                },
            )
            .with_pointer(pointer)
            .with_metadata(PointerEventMetadata::new(
                device,
                dock.input_clock.elapsed(),
            ))
            .with_docking_enabled(!window.modifiers.state().alt_key());
        let dock_press = dock.dock_presses.contains(&source);
        let ending = matches!(phase, Mouse::Up(PointerButton::Primary));
        let end_raise = ending && dock.raised_presses.remove(&source);
        if ending {
            dock.dock_presses.remove(&source);
        }
        let mut route = match scroll.and_then(|(_, receiver)| receiver) {
            Some(ScrollReceiver::Dock) => PointerRoute::Dock(logical),
            Some(ScrollReceiver::Pane(capture)) => {
                let item = capture.placement.item;
                let placement = map.placement(item).unwrap_or(capture.placement);
                let local = position.map_or(capture.local, |_| placement.captured_point(point));
                PointerRoute::Pane { item, local }
            }
            Some(ScrollReceiver::Blocked) => PointerRoute::Blocked,
            None if !scrolling && dock_press => PointerRoute::Dock(logical),
            None if matches!(source, PointerId::Touch(_))
                && capture.is_none()
                && !matches!(phase, Mouse::Down(_))
                && !dock.host.has_active_manipulation(pointer) =>
            {
                PointerRoute::Blocked
            }
            None => route_pointer(
                dock.host.session(),
                map,
                logical,
                capture.filter(|_| !scrolling),
            ),
        };
        if let Some(modal_pane) = pane_lock {
            route = match route {
                PointerRoute::Pane { item, .. }
                    if dock.surface(item) == modal_pane
                        || matches!(
                            phase,
                            Mouse::TrackpadScroll(.., ScrollPhase::Ended | ScrollPhase::Cancelled)
                                | Mouse::Pinch(.., ScrollPhase::Ended | ScrollPhase::Cancelled)
                                | Mouse::Rotate(.., ScrollPhase::Ended | ScrollPhase::Cancelled)
                        ) =>
                {
                    route
                }
                PointerRoute::Dock(_) if end_raise || ending && dock_press => {
                    self.cancel_dock_pointers(event_loop, id, Some(source));
                    return None;
                }
                PointerRoute::Dock(mut logical) => {
                    if let Some((scroll, _)) = scroll
                        && let DockScrollPhase::End { sequence, .. } = scroll.phase()
                    {
                        logical.event = HostPointerEvent::Scrolled(ScrollEvent::new(
                            scroll.device(),
                            DockScrollPhase::Cancel {
                                sequence,
                                reason: ScrollCancelReason::PlatformCancelled,
                            },
                            ScrollMomentum::Unknown,
                            ScrollModifiers::Unknown,
                        ));
                        PointerRoute::Dock(logical)
                    } else if matches!(
                        scroll.map(|(scroll, _)| scroll.phase()),
                        Some(DockScrollPhase::Cancel { .. })
                    ) {
                        route
                    } else {
                        PointerRoute::Blocked
                    }
                }
                _ => PointerRoute::Blocked,
            };
        }
        if source == PointerId::Mouse
            && matches!(phase, Mouse::Move(_) | Mouse::Down(_) | Mouse::Up(_))
        {
            let cursor = match route {
                PointerRoute::Dock(_) if dock_press && !ending => window.dock_cursor,
                PointerRoute::Dock(_)
                    if clearance == PointerClearance::Unobstructed
                        && map.matches(dock.host.session()) =>
                {
                    let resize = position
                        .and_then(|position| {
                            dock.host.session().host_pointer_hit_for_device(
                                DOCK_SURFACE,
                                position,
                                device,
                            )
                        })
                        .and_then(|hit| hit.drag_delivery())
                        .and_then(|receiver| {
                            frame.resize_cursor(receiver.descriptor().role(), receiver.bounds())
                        });
                    Some(resize.unwrap_or(CursorIcon::Default))
                }
                _ => None,
            };
            window.set_dock_cursor(cursor);
        }
        if let Some((scroll, _)) = scroll {
            let sequence = match scroll.phase() {
                DockScrollPhase::Begin { sequence, .. }
                | DockScrollPhase::Update { sequence, .. } => Some(sequence),
                _ => None,
            };
            if let Some(sequence) = sequence {
                let receiver = match route {
                    PointerRoute::Dock(_) => ScrollReceiver::Dock,
                    PointerRoute::Pane { item, local } => map.placement(item).map_or_else(
                        || dock.scroll.sequences[&scroll.device()].1,
                        |placement| ScrollReceiver::Pane(PaneCapture { placement, local }),
                    ),
                    PointerRoute::Blocked => dock
                        .scroll
                        .sequences
                        .get(&scroll.device())
                        .filter(|_| pane_lock.is_some())
                        .map_or(ScrollReceiver::Blocked, |(_, receiver)| *receiver),
                };
                dock.scroll
                    .sequences
                    .insert(scroll.device(), (sequence, receiver));
            }
        }
        if ending {
            dock.captures.remove(&source);
            if source != PointerId::Mouse {
                dock.pointers.remove(&source);
                dock.hovered.remove(&source);
            }
        }
        let target = match route {
            PointerRoute::Pane { item, .. } => Some(item),
            _ => None,
        };
        if source == PointerId::Mouse
            && !scrolling
            && let Some(previous) = dock
                .hovered
                .remove(&source)
                .filter(|previous| Some(*previous) != target)
            && let Some((ui, _)) = self.session.surfaces.get_mut(&dock.surface(previous))
        {
            surface_input_with_origin(
                ui,
                &InputEvent::PointerLeave { id: source },
                InputOrigin::Real,
                |_| None,
            );
            window.window.request_redraw();
        }
        match route {
            PointerRoute::Pane { item, local } => {
                let surface = dock.surface(item);
                let outside_release = source == PointerId::Mouse
                    && matches!(phase, Mouse::Up(_))
                    && position.is_none();
                if !scrolling
                    && !outside_release
                    && (source == PointerId::Mouse || !matches!(phase, Mouse::Up(_)))
                {
                    dock.hovered.insert(source, item);
                }
                if !scrolling
                    && !outside_release
                    && (matches!(phase, Mouse::Down(PointerButton::Primary))
                        || capture.is_some() && !ending)
                    && let Some(placement) = map
                        .placement(item)
                        .or(capture.map(|capture| capture.placement))
                {
                    dock.captures
                        .insert(source, PaneCapture { placement, local });
                }
                if matches!(phase, Mouse::Down(_)) {
                    let raise = matches!(phase, Mouse::Down(PointerButton::Primary))
                        && raises_contained(dock.host.session(), map, logical);
                    if raise {
                        dock.raised_presses.insert(source);
                    }
                    let previous = self.session.active_document_context();
                    if raise {
                        self.submit_dock_pointer(event_loop, logical);
                        self.request_dock_redraw();
                    }
                    self.change_dock_focus(event_loop, Some(surface));
                    self.publish_document_change(previous);
                    self.report_dock_focus();
                }
                if end_raise {
                    self.submit_dock_pointer(event_loop, logical);
                }
                Some((
                    surface,
                    phase.at(source, if outside_release { point } else { local }),
                ))
            }
            PointerRoute::Dock(logical) => {
                if matches!(phase, Mouse::Down(PointerButton::Primary)) {
                    dock.dock_presses.insert(source);
                }
                if !matches!(
                    phase,
                    Mouse::Pinch(..) | Mouse::Rotate(..) | Mouse::DoubleTap
                ) {
                    self.submit_dock_pointer(event_loop, logical);
                }
                None
            }
            PointerRoute::Blocked => None,
        }
    }

    pub(super) fn flush_mouse_motion(&mut self, event_loop: &ActiveEventLoop) {
        let Some(MouseMotion {
            window: id,
            owner,
            delta,
        }) = self.session.mouse_motion.take()
        else {
            return;
        };
        if self.session.modal_blocks_window(id) {
            return;
        }
        let Some(window) = live_window(&mut self.session.windows, id) else {
            return;
        };
        if window.lock != owner {
            return;
        }
        if owner == LockOwner::None {
            let scale = window
                .scrub_mapping
                .unwrap_or_else(|| window.input_mapping())
                .scale();
            let delta = delta.map(|delta| (delta / f64::from(scale)) as f32);
            self.mouse(event_loop, id, Mouse::Move(delta));
        } else if let Some(movement) = locked_motion(
            owner,
            window.cursor,
            window.input_mapping(),
            window.scrub_mapping,
            delta,
        ) {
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
        if self.session.modal_blocks_target(id, None) {
            return;
        }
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
            |lock, hide_cursor, fallback| window.pointer_lock(lock, hide_cursor, fallback),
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
                |lock, _, fallback| lock || window.pointer_lock(false, true, fallback),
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
        self.dispatch_native_sample(event_loop, id, event.into(), None)
    }

    fn dispatch_native_sample(
        &mut self,
        event_loop: &ActiveEventLoop,
        id: HostWindowId,
        mut sample: InputSample,
        scroll_device: Option<DeviceId>,
    ) -> InputResponse {
        if self.session.modal_blocks_window(id) && !modal_cleanup(&mut sample.event) {
            return InputResponse {
                consumed: true,
                ..Default::default()
            };
        }
        if id == HostWindowId::PRIMARY
            && self.session.dock.is_some()
            && sample.event.pointer_id().is_some()
        {
            let Some((surface, event)) =
                self.dock_pointer(event_loop, &sample.event, scroll_device)
            else {
                return InputResponse::default();
            };
            self.dispatch_surface(
                event_loop,
                id,
                surface,
                InputSample {
                    event,
                    origin: sample.origin,
                },
            )
        } else {
            self.dispatch_to(event_loop, id, None, sample, false)
        }
    }

    pub(super) fn dispatch_surface(
        &mut self,
        event_loop: &ActiveEventLoop,
        id: HostWindowId,
        surface: SurfaceId,
        sample: InputSample,
    ) -> InputResponse {
        let ended = match sample.event {
            InputEvent::PointerUp { id, .. } | InputEvent::PointerCancel { id } => Some(id),
            _ => None,
        };
        let response = self.dispatch_to(event_loop, id, Some(surface), sample, false);
        if let Some(pointer) = ended {
            self.finish_dock_touch(event_loop, id, surface, pointer);
        }
        response
    }

    fn finish_dock_touch(
        &mut self,
        event_loop: &ActiveEventLoop,
        id: HostWindowId,
        surface: SurfaceId,
        pointer: PointerId,
    ) {
        if matches!(pointer, PointerId::Touch(_))
            && id == HostWindowId::PRIMARY
            && self.session.dock.is_some()
            && self
                .session
                .windows
                .get(&id)
                .is_some_and(|window| window.active != Some(surface))
            && self.session.surfaces.get(&surface).is_some_and(|(ui, _)| {
                ui.active_touches.is_empty() && ui.tree.window_has_focus(ui.root)
            })
        {
            self.dispatch_to(
                event_loop,
                id,
                Some(surface),
                InputEvent::WindowFocus(false).into(),
                false,
            );
        }
    }

    fn dispatch_to(
        &mut self,
        event_loop: &ActiveEventLoop,
        id: HostWindowId,
        target: Option<SurfaceId>,
        InputSample { mut event, origin }: InputSample,
        native_ime: bool,
    ) -> InputResponse {
        if self.session.modal_blocks_target(id, target) && !modal_cleanup(&mut event) {
            return InputResponse {
                consumed: true,
                ..Default::default()
            };
        }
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
        let Some(surface) = target.or(window.active) else {
            return InputResponse::default();
        };
        let Some((ui, _)) = host.surfaces.get_mut(&surface) else {
            return InputResponse::default();
        };
        if matches!(event, InputEvent::PointerDown { .. }) {
            window.clear_ime_escape_handoff();
        }
        let caret_changed = !window.occluded
            && window.window.is_minimized() != Some(true)
            && window.caret_clock.tick(ui, now);
        let input = if id == HostWindowId::PRIMARY
            && let Some(dock) = &host.dock
        {
            dock.placement(surface)
                .or(window
                    .pane_placement
                    .filter(|_| window.active == Some(surface)))
                .map(|pane| window.pane_input(pane, ui, 0.0, 0, window.input_mapping()))
        } else {
            Some(window.frame_input(ui, 0.0))
        };
        if let Some(input) = input
            && let Err(error) =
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
        if native_ime && !window.matches_ime_target(surface, ui) {
            window.window.request_redraw();
            return InputResponse {
                suppressed: true,
                ..Default::default()
            };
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
        if native_ime && application_input && !window.matches_ime_target(surface, ui) {
            window.window.request_redraw();
            return InputResponse {
                suppressed: true,
                ..Default::default()
            };
        }
        let Some(response) =
            surface_input_after_intercept(ui, &event, origin, intercepted, |write| match write {
                Some(text) => host.clipboard.set_text(text).ok().map(|()| String::new()),
                None => host.clipboard.get_text().ok(),
            })
        else {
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
        };
        if response.suppressed {
            return response;
        }
        if let Some(editor) = response.primary_paste
            && let Ok(text) = host.clipboard.get_primary_text()
        {
            ui.apply_primary_paste(editor, &text);
        }
        let drag = ui
            .tree
            .drag_session()
            .filter(|drag| drag.pointer() == PointerId::Mouse);
        if let Some(drag) = drag
            && window.active == Some(surface)
        {
            let transferable = drag.payload().kind != fret_core::input::DragKindId::DOCK;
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
                if transferable && id == HostWindowId::PRIMARY && self.session.dock.is_some() {
                    // The drag owns the press and follows fresh hits across panes.
                    self.retire_dock_pointer(event_loop, PointerId::Mouse);
                }
            }
        } else if drag.is_none() && self.session.drag.attached_at(id, surface) {
            self.session.clear_drag(event_loop, Some(id));
        }
        self.actions_for_surface(event_loop, id, surface, Some(&event), response)
    }

    pub(super) fn actions_for_surface(
        &mut self,
        event_loop: &ActiveEventLoop,
        id: HostWindowId,
        surface: SurfaceId,
        event: Option<&InputEvent>,
        mut response: InputResponse,
    ) -> InputResponse {
        let host = &mut self.session;
        let Some(window) = live_window(&mut host.windows, id) else {
            return InputResponse::default();
        };
        if window.active == Some(surface) {
            return self.actions(event_loop, id, event, response);
        }
        let Some((ui, _)) = host.surfaces.get_mut(&surface) else {
            return InputResponse::default();
        };
        let commands = drain_actions(
            &mut self.app,
            &mut host.clipboard,
            (id, surface),
            ui,
            event,
            &mut response,
            &mut host.text,
        );
        let cursor_changed = window.set_ui_cursor(ui.cursor_with_app(surface, &self.app));
        if redraw_after_input(&ui.tree, cursor_changed) {
            window.window.request_redraw();
        }
        self.commands(event_loop, commands);
        response
    }

    pub(super) fn sync_window_input(&mut self, event_loop: &ActiveEventLoop, id: HostWindowId) {
        let dragging = self.session.drag.attached_to(id);
        let Some((window, _, ui, _)) = self.session.active_mut(id) else {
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
        }
    }

    pub(super) fn blur_dock_pane(&mut self, event_loop: &ActiveEventLoop, surface: SurfaceId) {
        let Some((ui, _)) = self.session.surfaces.get(&surface) else {
            return;
        };
        let event = if ui.active_touches.is_empty() {
            InputEvent::WindowFocus(false)
        } else {
            // Fret's window blur retires pointer capture. Defer it until the pane's
            // contacts finish, while ending its native composition immediately.
            InputEvent::ImePreedit {
                text: String::new().into(),
                selection_utf16: None,
            }
        };
        self.dispatch_surface(event_loop, HostWindowId::PRIMARY, surface, event.into());
    }

    pub(super) fn cancel_pane_captures(
        &mut self,
        event_loop: &ActiveEventLoop,
        surface: SurfaceId,
    ) {
        self.cancel_dock_scroll(event_loop, Some(surface));
        let id = HostWindowId::PRIMARY;
        let dock = self.session.dock.as_mut().expect("docked window");
        let item = dock.item(surface);
        let pointers: Vec<_> = dock
            .captures
            .iter()
            .filter_map(|(&pointer, capture)| (capture.placement.item == item).then_some(pointer))
            .collect();
        let file_leave = dock
            .file_target
            .is_some_and(|(target, _)| target == surface);
        if file_leave {
            dock.file_target = None;
        }
        for pointer in pointers {
            self.dispatch(event_loop, id, InputEvent::PointerCancel { id: pointer });
        }
        if file_leave {
            self.dispatch_surface(
                event_loop,
                id,
                surface,
                InputEvent::ExternalFileLeave.into(),
            );
        }
    }

    fn cancel_dock_scroll(&mut self, event_loop: &ActiveEventLoop, surface: Option<SurfaceId>) {
        let id = HostWindowId::PRIMARY;
        let dock = self.session.dock.as_mut().expect("docked window");
        let item = surface.map(|surface| dock.item(surface));
        let mut cancelled = Vec::new();
        if let Some(item) = item {
            for (&device, (sequence, receiver)) in &mut dock.scroll.sequences {
                if matches!(receiver, ScrollReceiver::Pane(capture) if capture.placement.item == item)
                {
                    cancelled.push((device, *sequence, *receiver));
                    *receiver = ScrollReceiver::Blocked;
                }
            }
        } else {
            cancelled.extend(
                dock.scroll
                    .sequences
                    .drain()
                    .map(|(device, (sequence, receiver))| (device, sequence, receiver)),
            );
        }
        for (device, sequence, receiver) in cancelled {
            match receiver {
                ScrollReceiver::Pane(capture) => {
                    let surface = self
                        .session
                        .dock
                        .as_ref()
                        .expect("docked window")
                        .surface(capture.placement.item);
                    self.dispatch_surface(
                        event_loop,
                        id,
                        surface,
                        Mouse::TrackpadScroll(
                            [0.0; 2],
                            Modifiers::default(),
                            ScrollPhase::Cancelled,
                        )
                        .at(PointerId::Mouse, capture.local)
                        .into(),
                    );
                }
                ScrollReceiver::Dock => {
                    let scroll = ScrollEvent::new(
                        device,
                        DockScrollPhase::Cancel {
                            sequence,
                            reason: ScrollCancelReason::PlatformCancelled,
                        },
                        ScrollMomentum::Unknown,
                        ScrollModifiers::Unknown,
                    );
                    let event = LogicalPointerEvent::scroll(
                        DOCK_SURFACE,
                        None,
                        scroll,
                        PointerClearance::Unobstructed,
                    );
                    self.submit_dock_pointer(event_loop, event);
                }
                ScrollReceiver::Blocked => {}
            }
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
            self.cancel_dock_pointer(event_loop, id);
            self.leave_drag_window(event_loop, id);
            if let Some(dock) = self
                .session
                .dock
                .as_ref()
                .filter(|_| id == HostWindowId::PRIMARY)
            {
                let surfaces: Vec<_> = dock.open_surfaces();
                let pressed: Vec<_> = dock.dock_presses.iter().copied().collect();
                for pointer in pressed {
                    self.dispatch(event_loop, id, InputEvent::PointerCancel { id: pointer });
                }
                self.cancel_dock_scroll(event_loop, None);
                for surface in surfaces {
                    self.cancel_pane_captures(event_loop, surface);
                }
            }
        }
        let dragging = self.session.drag.attached_to(id);
        let Some(window) = live_window(&mut self.session.windows, id) else {
            return;
        };
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        if focused {
            window.focused_at = Some(Instant::now());
        }
        window.window.request_redraw();
        if !focused {
            window.dock_escape = false;
            window.set_dock_cursor(None);
            window.set_modifiers(NativeModifiers::default(), &mut self.session.surfaces);
            window.touches.clear();
            window.mouse_press = None;
            window.trackpad.reset();
            window.files.leave();
            window.set_lock(LockOwner::None);
            window.invalidate_ime_session();
        } else {
            let surface = window.active;
            if !dragging && let Some((_, ui)) = window.active_surface(&mut self.session.surfaces) {
                ui.tree
                    .set_input_modifiers(input_modifiers(window.modifiers));
            }
            if let Some(surface) = surface {
                self.remember_document(id, surface);
            }
        }
        self.dispatch(event_loop, id, InputEvent::WindowFocus(focused));
        if id == HostWindowId::PRIMARY {
            self.report_dock_focus();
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
            .filter(|(id, window)| {
                !window.retiring
                    && window.files.pending()
                    && (window.active.is_some()
                        || **id == HostWindowId::PRIMARY && self.session.dock.is_some())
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
            let docked = id == HostWindowId::PRIMARY && self.session.dock.is_some();
            let hit = docked
                .then(|| point.and_then(|point| self.dock_file_hit(point)))
                .flatten();
            if let Some(window) = live_window(&mut self.session.windows, id) {
                if docked
                    && self
                        .session
                        .dock
                        .as_ref()
                        .is_some_and(|dock| dock.file_target != hit)
                {
                    window.files.invalidate_hover();
                }
                if let Some(event) = window.files.drain(point) {
                    if docked {
                        self.dispatch_dock_files(event_loop, event, hit);
                    } else {
                        self.dispatch(event_loop, id, event);
                    }
                }
            }
        }
        self.session.windows.iter().any(|(id, window)| {
            !window.retiring
                && window.files.is_hovering()
                && (window.active.is_some()
                    || *id == HostWindowId::PRIMARY && self.session.dock.is_some())
        })
    }

    fn dock_file_hit(&mut self, point: [f32; 2]) -> Option<(SurfaceId, [f32; 2])> {
        let id = HostWindowId::PRIMARY;
        if self.session.windows.get(&id)?.occluded {
            return None;
        }
        let (surface, local) = self.session.dock.as_ref()?.mouse_pane_hit(point)?;
        if self.session.modal_blocks_target(id, Some(surface)) {
            return None;
        }
        let (ui, _) = self.session.surfaces.get(&surface)?;
        (self.app.pointer_clearance(surface, ui, local) == PointerClearance::Unobstructed)
            .then_some((surface, local))
    }

    fn dispatch_dock_files(
        &mut self,
        event_loop: &ActiveEventLoop,
        mut event: InputEvent,
        hit: Option<(SurfaceId, [f32; 2])>,
    ) {
        let id = HostWindowId::PRIMARY;
        let target = match &mut event {
            InputEvent::ExternalFileHover { .. } => hit,
            InputEvent::ExternalFileDrop { point, .. } => self.dock_file_hit(*point),
            _ => None,
        };
        let dock = self.session.dock.as_mut().expect("docked window");
        let previous = dock.file_target.take();
        if matches!(event, InputEvent::ExternalFileHover { .. }) {
            dock.file_target = target;
        }
        if let Some((previous, _)) =
            previous.filter(|(surface, _)| Some(*surface) != target.map(|(surface, _)| surface))
        {
            self.dispatch_surface(
                event_loop,
                id,
                previous,
                InputEvent::ExternalFileLeave.into(),
            );
        }
        if let Some((target, local)) = target {
            match &mut event {
                InputEvent::ExternalFileHover { point, .. }
                | InputEvent::ExternalFileDrop { point, .. } => *point = local,
                _ => unreachable!("only file hover and drop have a target"),
            }
            self.dispatch_surface(event_loop, id, target, event.into());
        }
    }

    #[cfg(target_os = "windows")]
    fn swallow_fractional_wheel(
        &mut self,
        id: HostWindowId,
        device: DeviceId,
        delta: [f32; 2],
        point: [f32; 2],
    ) -> bool {
        let Some(window) = live_window(&mut self.session.windows, id) else {
            return false;
        };
        let surfaces = &self.session.surfaces;
        let now = Instant::now();
        if window
            .fractional_wheel
            .swallow(device, delta, point, now, |overlay| {
                surfaces.get(&overlay.surface).is_some_and(|(ui, _)| {
                    ui.tree.layer_open_generation(overlay.root) == Some(overlay.opening)
                        && !ui
                            .tree
                            .pseudo_state(overlay.root)
                            .contains(fret_core::PseudoState::EXITING)
                })
            })
        {
            return true;
        }
        let pane = if let Some(dock) = self
            .session
            .dock
            .as_ref()
            .filter(|_| id == HostWindowId::PRIMARY)
        {
            dock.presented.as_ref().and_then(|frame| {
                let position = LogicalPoint::new(f64::from(point[0]), f64::from(point[1])).ok()?;
                let (pane, local) = pane_hit(
                    dock.host.session(),
                    &frame.panes,
                    position,
                    PointerDeviceKind::Mouse,
                )?;
                Some((dock.surface(pane.item), local))
            })
        } else {
            window.active.map(|surface| (surface, point))
        };
        let overlay = pane.and_then(|(surface, local)| {
            let (ui, _) = surfaces.get(&surface)?;
            fractional_wheel_overlay(surface, ui, local)
        });
        window
            .fractional_wheel
            .record(device, delta, point, now, overlay);
        false
    }

    pub(super) fn route_window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        native: WindowId,
        mut event: WindowEvent,
    ) {
        let Some(&id) = self.session.native.get(&native) else {
            return;
        };
        if matches!(
            event,
            WindowEvent::KeyboardInput { .. }
                | WindowEvent::Ime(_)
                | WindowEvent::MouseInput { .. }
                | WindowEvent::MouseWheel { .. }
                | WindowEvent::Touch(_)
                | WindowEvent::PinchGesture { .. }
                | WindowEvent::RotationGesture { .. }
                | WindowEvent::DoubleTapGesture { .. }
                | WindowEvent::PanGesture { .. }
                | WindowEvent::DroppedFile(_)
                | WindowEvent::HoveredFile(_)
        ) {
            let blocked = if matches!(
                event,
                WindowEvent::KeyboardInput { .. } | WindowEvent::Ime(_)
            ) {
                self.session.modal_blocks_target(id, None)
            } else {
                self.session.modal_blocks_window(id)
            };
            if blocked && !modal_window_cleanup(&mut event) {
                return;
            }
        }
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
        if matches!(event, WindowEvent::CloseRequested) && self.session.modal_blocks_window(id) {
            return;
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
                if size.width != 0 && size.height != 0 {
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
                    self.cancel_dock_pointer(event_loop, id);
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
                window.cursor_outside = false;
                if id == HostWindowId::PRIMARY
                    && let Some(dock) = &mut self.session.dock
                {
                    dock.mouse_outside = false;
                }
                #[cfg(not(any(target_os = "macos", target_os = "windows")))]
                {
                    self.session.cursor_window = Some(id);
                }
                let mapping = window.input_mapping();
                window.trackpad.cursor_moved(position, mapping);
                self.session.mouse_motion.cursor_moved(
                    id,
                    window.lock,
                    &mut window.cursor,
                    position,
                );
            }
            WindowEvent::CursorLeft { .. } => {
                if id == HostWindowId::PRIMARY
                    && let Some(dock) = &mut self.session.dock
                {
                    dock.mouse_outside = true;
                }
                window.trackpad.reset();
                if window.lock != LockOwner::None {
                    return;
                }
                window.cursor_outside = true;
                let dragging = self.session.drag.attached_to(id);
                let dock_drag = id == HostWindowId::PRIMARY
                    && self.session.dock.as_ref().is_some_and(|dock| {
                        dock.host
                            .has_active_manipulation(dockspace::host::DEFAULT_MOUSE_POINTER)
                    });
                #[cfg(target_os = "linux")]
                let wayland = matches!(
                    window.window.window_handle().map(|handle| handle.as_raw()),
                    Ok(RawWindowHandle::Wayland(_))
                );
                #[cfg(not(target_os = "linux"))]
                let wayland = false;
                let cancel_dock = dock_drag
                    && (wayland || !cfg!(any(target_os = "linux", target_os = "windows")));
                let preserve_cursor = dock_drag && !cancel_dock;
                #[cfg(target_os = "linux")]
                if wayland {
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
                    && !self.session.dock.as_ref().is_some_and(|dock| {
                        id == HostWindowId::PRIMARY && dock.captures.contains_key(&PointerId::Mouse)
                    })
                {
                    window.cursor = None;
                }
                if cancel_dock {
                    self.cancel_dock_mouse(event_loop, id);
                }
                self.dispatch(
                    event_loop,
                    id,
                    InputEvent::PointerLeave {
                        id: PointerId::Mouse,
                    },
                );
                self.leave_drag_window(event_loop, id);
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
                    window.trackpad.interrupt();
                }
                match input {
                    Mouse::Down(PointerButton::Primary) => window.mouse_press = window.cursor,
                    Mouse::Up(PointerButton::Primary) => window.mouse_press = None,
                    _ => {}
                }
                self.mouse(event_loop, id, input);
            }
            WindowEvent::MouseWheel {
                device_id,
                delta,
                phase,
            } => {
                let cursor = window.cursor;
                let modifiers = input_modifiers(window.modifiers);
                let mapping = window.input_mapping();
                #[cfg(target_os = "windows")]
                let fractional = matches!(delta, MouseScrollDelta::LineDelta(x, y)
                    if (x.fract() != 0.0 || y.fract() != 0.0) && !modifiers.ctrl);
                #[cfg(target_os = "windows")]
                if !fractional {
                    window.fractional_wheel.clear();
                }
                let phase = wheel_phase(delta, phase, mapping, modifiers);
                if matches!(phase, Mouse::Wheel(..)) {
                    window.trackpad.reset();
                }
                let point = match cursor {
                    Some(cursor) if id == HostWindowId::PRIMARY && self.session.dock.is_some() => {
                        Some(mapping.logical_point([cursor.x as f32, cursor.y as f32]))
                    }
                    Some(cursor) => window.point(cursor),
                    None => self.session.file_pointer(id).or_else(|| {
                        let [width, height] = mapping.logical_size();
                        Some([width * 0.5, height * 0.5])
                    }),
                };
                if let Some(point) = point {
                    #[cfg(target_os = "windows")]
                    if fractional
                        && let Mouse::Wheel(delta, _) = phase
                        && self.swallow_fractional_wheel(id, device_id, delta, point)
                    {
                        return;
                    }
                    let mut swallow = false;
                    let phase = match phase {
                        Mouse::TrackpadScroll(delta, modifiers, phase)
                            if cfg!(target_os = "macos") =>
                        {
                            let Some(window) = live_window(&mut self.session.windows, id) else {
                                return;
                            };
                            let active = window.active;
                            let dock = self
                                .session
                                .dock
                                .as_ref()
                                .filter(|_| id == HostWindowId::PRIMARY);
                            let current_surface = if let Some(dock) = dock {
                                dock.presented.as_ref().and_then(|frame| {
                                    LogicalPoint::new(f64::from(point[0]), f64::from(point[1]))
                                        .ok()
                                        .and_then(|position| {
                                            pane_hit(
                                                dock.host.session(),
                                                &frame.panes,
                                                position,
                                                PointerDeviceKind::Mouse,
                                            )
                                        })
                                        .map(|(pane, _)| dock.surface(pane.item))
                                })
                            } else {
                                active
                            };
                            let owner_surface = if phase == ScrollPhase::Ended
                                && let Some(dock) = dock
                            {
                                dock.scroll
                                    .ended_surface(device_id, current_surface, |item| {
                                        dock.surface(item)
                                    })
                            } else {
                                current_surface
                            };
                            let surfaces = &self.session.surfaces;
                            let outcome = window.trackpad.phase(
                                device_id,
                                phase,
                                delta,
                                point,
                                owner_surface,
                                Instant::now(),
                                |target_surface| {
                                    target_surface
                                        .and_then(|surface| surfaces.get(&surface))
                                        .is_some_and(|(ui, _)| {
                                            ui.tree.has_retired_wheel_gesture(
                                                ui.root,
                                                PointerId::Mouse,
                                            )
                                        })
                                },
                            );
                            swallow = outcome.swallow;
                            Mouse::TrackpadScroll(delta, modifiers, outcome.phase)
                        }
                        phase => phase,
                    };
                    if !swallow {
                        self.dispatch_native_sample(
                            event_loop,
                            id,
                            phase.at(PointerId::Mouse, point).into(),
                            Some(device_id),
                        );
                    }
                } else if let Mouse::TrackpadScroll(
                    _,
                    modifiers,
                    phase @ (ScrollPhase::Ended | ScrollPhase::Cancelled),
                ) = phase
                {
                    if let Some(window) = live_window(&mut self.session.windows, id) {
                        window.trackpad.reset();
                    }
                    self.dispatch_native_sample(
                        event_loop,
                        id,
                        Mouse::TrackpadScroll([0.0; 2], modifiers, phase)
                            .at(PointerId::Mouse, [f32::NAN; 2])
                            .into(),
                        Some(device_id),
                    );
                }
            }
            event @ (WindowEvent::PinchGesture { .. }
            | WindowEvent::RotationGesture { .. }
            | WindowEvent::DoubleTapGesture { .. }) => {
                let point = match window.cursor {
                    Some(cursor) => window.point(cursor),
                    None => Some(window.input_mapping().logical_size().map(|axis| axis * 0.5)),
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
                let mapping = window.input_mapping();
                if let Some(event) = window.touches.route(mapping, touch) {
                    self.dispatch(event_loop, id, event);
                }
            }
            WindowEvent::ModifiersChanged(modifiers) => {
                if window.modifiers != modifiers {
                    window.trackpad.interrupt();
                }
                self.modifiers_changed(id, modifiers);
            }
            WindowEvent::KeyboardInput {
                event,
                is_synthetic,
                ..
            } => {
                window.trackpad.interrupt();
                let key = NativeKey::from_winit(&event, window.modifiers, is_synthetic);
                self.route_key(event_loop, id, key);
            }
            WindowEvent::Ime(ime) => {
                let consumes_key = native_ime_consumes_terminating_key(std::env::consts::OS, &ime);
                if let Some(surface) = window.active
                    && let Some((ui, _)) = self.session.surfaces.get_mut(&surface)
                    && let Some(event) = window.ime_event(surface, ui, ime)
                {
                    let response = self.dispatch_to(event_loop, id, None, event.into(), true);
                    if consumes_key
                        && !response.suppressed
                        && let Some((window, active, ui, _)) = self.session.active_mut(id)
                        && active == surface
                        && window.matches_ime_target(surface, ui)
                    {
                        ui.tree.finish_ime_key_sequence(ui.root);
                    }
                }
            }
            _ => {}
        }
    }

    pub(super) fn route_key(
        &mut self,
        event_loop: &ActiveEventLoop,
        id: HostWindowId,
        key: NativeKey<'_>,
    ) {
        if native_ime_process_key(key.key) || self.session.modal_blocks_target(id, None) {
            return;
        }
        let cancels_drag = key.cancels_drag();
        key.dispatch(|event| {
            let consumed = InputResponse {
                consumed: true,
                ..Default::default()
            };
            if let Some(window) = self.session.windows.get_mut(&id)
                && window.dock_escape
            {
                match &event {
                    InputEvent::KeyDown {
                        stroke,
                        repeat: true,
                    } if stroke.key == fret_core::KeyCode::Escape => return consumed,
                    InputEvent::KeyUp { stroke } if stroke.key == fret_core::KeyCode::Escape => {
                        window.dock_escape = false;
                        return consumed;
                    }
                    _ => {}
                }
            }
            let escape_pressed = cancels_drag && matches!(event, InputEvent::KeyDown { .. });
            if escape_pressed && self.cancel_dock_pointer(event_loop, id) {
                if let Some(window) = self.session.windows.get_mut(&id) {
                    window.dock_escape = true;
                }
                return consumed;
            }
            if self
                .session
                .active_mut(id)
                .is_some_and(|(window, surface, ui, _)| window.ime_owns_key(surface, ui, &event))
            {
                return InputResponse {
                    ime_owned: true,
                    ..consumed
                };
            }
            if escape_pressed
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

    pub(super) fn route_device_event(&mut self, event_loop: &ActiveEventLoop, event: DeviceEvent) {
        if let DeviceEvent::Button { button, state } = event {
            self.flush_mouse_motion(event_loop);
            // A native window can receive the same release later in this event batch.
            if button == PRIMARY_DEVICE_BUTTON && state == ElementState::Released {
                self.session.drag.note_release();
                if let Some(dock) = &mut self.session.dock {
                    dock.device_release = dock
                        .host
                        .has_active_manipulation(dockspace::host::DEFAULT_MOUSE_POINTER);
                }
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
