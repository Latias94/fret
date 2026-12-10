//! Native event translation, input dispatch, and interaction-side redraw requests.

use std::{collections::HashMap, time::Instant};

use dockspace::{DesktopDragInput, DragModifiers, ItemId, LogicalPoint};
use fret_core::input::{
    InputDeviceId, PointerPhase as Mouse, ScrollPhase, ScrollSample, ScrollSessionState,
    ScrollSourceId,
};
#[cfg(test)]
use fret_core::text::TextLayoutCache;
use fret_core::{
    CursorIcon, FrameStage, InputEvent, InputOrigin, InputResponse, InputSample, Modifiers,
    PointerButton, PointerId, UiTree,
};
use fret_dockspace::{DockInputOutcome, PaneCapture, PointerClearance, PointerRoute, SurfaceHit};
use winit::dpi::PhysicalPosition;
use winit::event::{
    DeviceEvent, DeviceId, ElementState, Ime, Modifiers as NativeModifiers, MouseScrollDelta,
    ScrollSource, TouchPhase, WindowEvent,
};
use winit::event_loop::{ActiveEventLoop, DeviceEvents};
use winit::window::WindowId;

use super::super::docking::{DOCK_SURFACE, DockContact, dock_metrics};
use super::super::input::{
    MOMENTUM_HANDOFF_WINDOW, NativeScroll, PhysicalPress, ScrollMotion,
    cancel_intercepted_key_chord, dispatch_surface_input, intercept_skips_input,
    native_ime_consumes_terminating_key, native_ime_process_key, prepare_native_input,
};
use super::super::key::input_modifiers;
use super::super::window::{
    ContactPhase, ImeSessionStamp, MouseSample, PlatformPointer, PlatformWindowSeam,
    PointerCaptureFallback, TouchSample, live_window, platform_device,
};
use super::super::{HostApp, HostEnvironment, HostError, HostedSurface, LockOwner, NativeKey};
use super::drag::MOUSE_CANCEL;
use super::{Driver, drain_actions};
use crate::driver_core::MouseMotion;
#[cfg(test)]
use crate::driver_core::MouseMotionBatch;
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

fn modal_touch_cleanup(touch: &mut TouchSample) -> bool {
    if matches!(touch.phase, ContactPhase::Ended | ContactPhase::Cancelled) {
        touch.phase = ContactPhase::Cancelled;
        true
    } else {
        false
    }
}

#[test]
fn blocked_native_popup_touch_end_cancels_its_original_capture() {
    use super::ModalInputLock;
    use crate::session::input::TouchPositions;
    use fret_core::{ActionId, NodeKind, NodeStyle};
    use fret_render::Rect;

    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.node_mut(root)
        .unwrap()
        .set_bounds(Rect::new(0.0, 0.0, 80.0, 40.0))
        .unwrap();
    tree.set_click_action(root, Some(ActionId(1)));
    let mut popup = HostedSurface::new(tree, Default::default(), Default::default(), root);
    let mut touches = TouchPositions::default();
    let mut native = super::super::input::NativeInput::default();
    let device = native.device(None);
    let now = Instant::now();
    let mapping = SurfaceCoordinates::new([80, 40], 1.0, 1.0).mapping();
    let location = PhysicalPosition::new(20.0, 10.0);
    let contact = |id, phase| TouchSample {
        id,
        phase,
        location,
        device_id: None,
    };
    let id = 7;
    let (start, press) = touches
        .route(
            &mut native,
            device,
            mapping,
            contact(id, ContactPhase::Started),
            now,
        )
        .unwrap();
    let pointer = press.pointer;
    let stamp = InputStamp::Pointer(device, Some(press));
    dispatch_stamped_input(&mut popup, &start, InputOrigin::Real, stamp, |_| None);
    assert_eq!(popup.active_touches, [pointer]);
    assert_eq!(
        popup
            .tree
            .pointer_capture_for_device(device, pointer)
            .unwrap()
            .target,
        root,
    );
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
    for phase in [ContactPhase::Started, ContactPhase::Moved] {
        assert!(!modal_touch_cleanup(&mut contact(id, phase)));
    }
    let mut end = contact(id, ContactPhase::Ended);
    assert!(modal_touch_cleanup(&mut end));
    let (mut event, ended_press) = touches
        .route(&mut native, device, mapping, end, now)
        .unwrap();
    assert_eq!(ended_press, press);
    assert!(matches!(event, InputEvent::PointerCancel { id } if id == pointer));
    assert!(stamp.modal_cleanup(&mut event));
    dispatch_stamped_input(&mut popup, &event, InputOrigin::Real, stamp, |_| None);
    assert!(popup.active_touches.is_empty());
    assert!(
        popup
            .tree
            .pointer_capture_for_device(device, pointer)
            .is_none()
    );
    assert!(popup.tree.pending_actions().is_empty());
    assert!(popup.tree.window_has_focus(root));
    assert!(
        touches
            .route(
                &mut native,
                device,
                mapping,
                contact(id, ContactPhase::Moved),
                now
            )
            .is_none()
    );
    assert!(
        touches
            .route(
                &mut native,
                device,
                mapping,
                contact(id + 1, ContactPhase::Cancelled),
                now
            )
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
const RAW_RELEASE_RECONCILE_GRACE: std::time::Duration = std::time::Duration::from_millis(16);

#[derive(Debug, Clone, Copy)]
pub(super) struct PendingRawRelease {
    pub(super) press: super::super::input::NativePress,
    pub(super) observed_at: Instant,
    pub(super) deferred_after_redraw: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RawReleaseWait {
    None,
    Poll,
    Until(Instant),
}

impl RawReleaseWait {
    fn combine(self, other: Self) -> Self {
        match (self, other) {
            (Self::Poll, _) | (_, Self::Poll) => Self::Poll,
            (Self::Until(a), Self::Until(b)) => Self::Until(a.min(b)),
            (Self::Until(t), Self::None) | (Self::None, Self::Until(t)) => Self::Until(t),
            (Self::None, Self::None) => Self::None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RawReleaseDecision {
    ReconcileNow,
    Defer(RawReleaseWait),
}

fn decide_raw_release(
    entry: &mut PendingRawRelease,
    now: Instant,
    interrupted_by_redraw: bool,
    window_can_deliver_release: bool,
) -> RawReleaseDecision {
    if !window_can_deliver_release {
        return RawReleaseDecision::ReconcileNow;
    }
    if interrupted_by_redraw && !entry.deferred_after_redraw {
        entry.deferred_after_redraw = true;
        return RawReleaseDecision::Defer(RawReleaseWait::Poll);
    }
    match entry.observed_at.checked_add(RAW_RELEASE_RECONCILE_GRACE) {
        Some(deadline) if now < deadline => {
            RawReleaseDecision::Defer(RawReleaseWait::Until(deadline))
        }
        _ => RawReleaseDecision::ReconcileNow,
    }
}

#[cfg(test)]
#[test]
fn raw_release_reconciliation_waits_for_queue_drain_and_bounds_lost_releases() {
    let observed = Instant::now();
    let press = super::super::input::NativePress {
        id: PhysicalPress {
            device: InputDeviceId::DEFAULT,
            pointer: PointerId::Mouse,
            button: PointerButton::Primary,
            sequence: fret_core::input::PhysicalSequenceId(1),
        },
        window: HostWindowId::PRIMARY,
        position: None,
    };

    // 1. Out-of-window / unfocused / blocked releases reconcile immediately (0ms).
    let mut outside = PendingRawRelease {
        press,
        observed_at: observed,
        deferred_after_redraw: false,
    };
    assert_eq!(
        decide_raw_release(&mut outside, observed, true, false),
        RawReleaseDecision::ReconcileNow
    );

    // 2. RedrawRequested interrupting PeekMessageW requests exactly one Poll drain pass.
    let mut entry = PendingRawRelease {
        press,
        observed_at: observed,
        deferred_after_redraw: false,
    };
    assert_eq!(
        decide_raw_release(&mut entry, observed, true, true),
        RawReleaseDecision::Defer(RawReleaseWait::Poll)
    );
    assert!(entry.deferred_after_redraw);

    // 3. A second consecutive redraw-interrupted turn does not busy-spin Poll; it sleeps until grace deadline.
    let deadline = observed + RAW_RELEASE_RECONCILE_GRACE;
    assert_eq!(
        decide_raw_release(
            &mut entry,
            observed + std::time::Duration::from_millis(1),
            true,
            true
        ),
        RawReleaseDecision::Defer(RawReleaseWait::Until(deadline))
    );

    // 4. An uninterrupted empty queue still grants the bounded cross-stream grace window.
    assert_eq!(
        decide_raw_release(
            &mut entry,
            observed + std::time::Duration::from_millis(8),
            false,
            true
        ),
        RawReleaseDecision::Defer(RawReleaseWait::Until(deadline))
    );

    // 5. Once the bounded grace window elapses without WindowEvent::PointerButton, reconcile cleanly.
    assert_eq!(
        decide_raw_release(&mut entry, deadline, false, true),
        RawReleaseDecision::ReconcileNow
    );
}

#[derive(Clone, Copy)]
enum ScrollReceiver {
    Pane(PaneCapture),
    Dock,
    Blocked,
}

#[derive(Clone, Copy)]
struct DockScrollStream {
    source: ScrollSourceId,
    receiver: ScrollReceiver,
    await_until_ns: Option<u64>,
}

type ScrollKey = (InputDeviceId, PointerId);

#[derive(Default)]
pub(in crate::session) struct DockScroll {
    sequences: HashMap<ScrollKey, DockScrollStream>,
}

impl DockScroll {
    fn retire(&mut self, mut matches: impl FnMut(ScrollReceiver) -> bool) -> Vec<DockScrollStream> {
        let mut retired = Vec::new();
        for stream in self.sequences.values_mut() {
            if !matches!(stream.receiver, ScrollReceiver::Blocked) && matches(stream.receiver) {
                retired.push(*stream);
                stream.receiver = ScrollReceiver::Blocked;
            }
        }
        retired
    }

    fn ended_surface(
        &self,
        key: ScrollKey,
        hovered: Option<SurfaceId>,
        surface: impl Fn(ItemId) -> SurfaceId,
    ) -> Option<SurfaceId> {
        match self.sequences.get(&key).map(|stream| stream.receiver) {
            Some(ScrollReceiver::Pane(capture)) => Some(surface(capture.placement.item)),
            Some(ScrollReceiver::Dock | ScrollReceiver::Blocked) => None,
            None => hovered,
        }
    }

    fn sample(&self, scroll: NativeScroll) -> Option<Option<ScrollReceiver>> {
        let ScrollSample { source, phase, .. } = scroll.sample;
        let active = self
            .sequences
            .get(&(source.device, source.pointer))
            .filter(|stream| stream.source == source);
        let receiver = active.map(|stream| stream.receiver);
        match (scroll.state, phase, receiver) {
            (None, _, _) => Some(None),
            (_, ScrollPhase::Started, _) | (_, ScrollPhase::Moved, None) => Some(None),
            (_, ScrollPhase::Moved | ScrollPhase::Ended | ScrollPhase::Cancelled, Some(_)) => {
                Some(receiver)
            }
            _ => None,
        }
    }

    fn remember(&mut self, scroll: NativeScroll, receiver: ScrollReceiver) {
        let Some(state) = scroll.state else {
            return;
        };
        let ScrollSample {
            source,
            phase,
            time_ns,
            ..
        } = scroll.sample;
        let key = (source.device, source.pointer);
        let awaiting = matches!(phase, ScrollPhase::Ended | ScrollPhase::Moved)
            && state == ScrollSessionState::AwaitMomentum;
        if awaiting || matches!(phase, ScrollPhase::Started | ScrollPhase::Moved) {
            let await_until_ns = awaiting.then(|| {
                self.sequences
                    .get(&key)
                    .filter(|stream| stream.source == source)
                    .and_then(|stream| stream.await_until_ns)
                    .unwrap_or_else(|| {
                        time_ns.saturating_add(MOMENTUM_HANDOFF_WINDOW.as_nanos() as u64)
                    })
            });
            self.sequences.insert(
                key,
                DockScrollStream {
                    source,
                    receiver,
                    await_until_ns,
                },
            );
        } else if self
            .sequences
            .get(&key)
            .is_some_and(|stream| stream.source == source)
        {
            self.sequences.remove(&key);
        }
    }

    pub(super) fn deadline_ns(&self) -> Option<u64> {
        self.sequences
            .values()
            .filter_map(|stream| stream.await_until_ns)
            .min()
    }
}

#[cfg(test)]
mod scroll_source_tests {
    use super::super::super::input::{NativeInput, TrackpadHandoff};
    use super::*;
    use std::time::Duration;

    #[test]
    fn discrete_wheel_on_another_device_preserves_momentum_and_retired_tail() {
        let a = (InputDeviceId(1), PointerId::Mouse);
        let b = (InputDeviceId(2), PointerId::Mouse);
        let now = Instant::now();
        let point = [12.0, 20.0];
        let mut native = NativeInput::default();
        let mut trackpad = TrackpadHandoff::default();
        let mut dock = DockScroll::default();
        let time = |ms| now + Duration::from_millis(ms);
        let track = |phase| Mouse::TrackpadScroll([0.0, 4.0], Modifiers::default(), phase);
        let wheel = Mouse::Wheel([0.0, 24.0], Modifiers::default());
        let sample = |trackpad: &mut TrackpadHandoff, native: &mut NativeInput, key, phase, ms| {
            trackpad.sample(
                native,
                key,
                phase,
                point,
                Some(SurfaceId::ROOT),
                time(ms),
                ScrollMotion::InferMomentum,
                |_| false,
            )
        };

        let start = sample(
            &mut trackpad,
            &mut native,
            a,
            track(ScrollPhase::Started),
            0,
        )
        .unwrap();
        let source = start.sample.source;
        assert_eq!((source.device, source.pointer), a);
        assert_eq!(start.sample.point, point);
        assert_eq!(start.sample.time_ns, 0);
        dock.remember(start, ScrollReceiver::Dock);
        let end = sample(&mut trackpad, &mut native, a, track(ScrollPhase::Ended), 10).unwrap();
        assert_eq!(end.sample.source, source);
        assert_eq!(end.state, Some(ScrollSessionState::AwaitMomentum));
        dock.remember(end, ScrollReceiver::Dock);

        let tick = sample(&mut trackpad, &mut native, b, wheel, 11).unwrap();
        assert_eq!((tick.sample.source.device, tick.sample.source.pointer), b);
        assert!(tick.sample.source.sequence.0 > source.sequence.0);
        assert_eq!(tick.sample.time_ns, 11_000_000);
        let receiver = dock.sample(tick).unwrap();
        assert!(receiver.is_none());
        dock.remember(tick, ScrollReceiver::Dock);

        let momentum =
            sample(&mut trackpad, &mut native, a, track(ScrollPhase::Moved), 12).unwrap();
        assert_eq!(momentum.state, Some(ScrollSessionState::NativeMomentum));
        assert_eq!(momentum.sample.source, source);
        assert!(matches!(
            dock.sample(momentum),
            Some(Some(ScrollReceiver::Dock))
        ));
        dock.remember(momentum, ScrollReceiver::Dock);

        let retired = dock.retire(|_| true);
        assert_eq!(retired.len(), 1);
        assert_eq!(retired[0].source, source);
        trackpad.retire_source(source, time(13));
        let tick = sample(&mut trackpad, &mut native, b, wheel, 14).unwrap();
        dock.remember(tick, ScrollReceiver::Dock);
        assert!(sample(&mut trackpad, &mut native, a, track(ScrollPhase::Moved), 15).is_none());
        assert!(matches!(
            dock.sample(momentum),
            Some(Some(ScrollReceiver::Blocked))
        ));

        let other_start = sample(
            &mut trackpad,
            &mut native,
            b,
            track(ScrollPhase::Started),
            16,
        )
        .unwrap();
        dock.remember(other_start, ScrollReceiver::Dock);
        assert!(sample(&mut trackpad, &mut native, a, track(ScrollPhase::Moved), 17).is_none());
        let restart = sample(
            &mut trackpad,
            &mut native,
            a,
            track(ScrollPhase::Started),
            18,
        )
        .unwrap();
        assert_eq!(restart.sample.phase, ScrollPhase::Started);
        assert!(restart.sample.source.sequence.0 > other_start.sample.source.sequence.0);
        dock.remember(restart, ScrollReceiver::Dock);

        // A deferred retirement for A's old sequence cannot block its replacement.
        trackpad.retire_source(source, time(19));
        for (key, started) in [(a, restart), (b, other_start)] {
            let moved = sample(
                &mut trackpad,
                &mut native,
                key,
                track(ScrollPhase::Moved),
                20,
            )
            .unwrap();
            assert_eq!(moved.sample.source, started.sample.source);
            assert!(matches!(
                dock.sample(moved),
                Some(Some(ScrollReceiver::Dock))
            ));
        }
    }
}

#[derive(Clone, Copy, Default)]
pub(super) enum InputStamp {
    #[default]
    Unstamped,
    Pointer(InputDeviceId, Option<PhysicalPress>),
    Transfer(PhysicalPress),
    Scroll(NativeScroll),
    Ime(ImeSessionStamp),
}

impl InputStamp {
    fn for_press(press: Option<PhysicalPress>) -> Self {
        press.map_or(Self::Unstamped, |press| {
            Self::Pointer(press.device, Some(press))
        })
    }

    fn press(self) -> Option<PhysicalPress> {
        match self {
            Self::Pointer(_, press) => press,
            Self::Transfer(press) => Some(press),
            _ => None,
        }
    }

    fn device(self) -> Option<InputDeviceId> {
        match self {
            Self::Pointer(device, _) => Some(device),
            Self::Transfer(press) => Some(press.device),
            Self::Scroll(scroll) => Some(scroll.sample.source.device),
            _ => None,
        }
    }

    fn scroll(self, event: &InputEvent) -> Option<NativeScroll> {
        match self {
            Self::Scroll(scroll) => Some(scroll.routed(event)),
            _ => None,
        }
    }

    fn cancel_release(self, event: &mut InputEvent) -> bool {
        if let InputEvent::PointerUp { id, button, .. } = *event
            && self.press().is_some_and(|press| {
                press.pointer == id && press.button == button && Some(press.device) == self.device()
            })
        {
            *event = InputEvent::PointerCancel { id };
            true
        } else {
            false
        }
    }

    fn modal_cleanup(self, event: &mut InputEvent) -> bool {
        self.cancel_release(event) || modal_cleanup(event)
    }
}

pub(super) fn dispatch_stamped_input(
    ui: &mut HostedSurface,
    event: &InputEvent,
    origin: InputOrigin,
    stamp: InputStamp,
    clipboard: impl FnOnce(Option<&str>) -> Option<String>,
) -> InputResponse {
    match stamp {
        InputStamp::Transfer(press) => super::drag::dispatch_transfer(ui, press, event),
        _ => dispatch_surface_input(
            ui,
            event,
            origin,
            stamp.scroll(event),
            (stamp.device(), stamp.press()),
            clipboard,
        ),
    }
}

fn scroll_phase(phase: TouchPhase) -> ScrollPhase {
    match phase {
        TouchPhase::Started => ScrollPhase::Started,
        TouchPhase::Moved => ScrollPhase::Moved,
        TouchPhase::Ended => ScrollPhase::Ended,
        TouchPhase::Cancelled => ScrollPhase::Cancelled,
    }
}

pub(super) fn wheel_phase(
    delta: MouseScrollDelta,
    phase: TouchPhase,
    source: ScrollSource,
    mapping: fret_render::SurfaceMapping,
    modifiers: Modifiers,
) -> Option<Mouse> {
    let phased = matches!(source, ScrollSource::Finger | ScrollSource::Momentum)
        || source != ScrollSource::Wheel && matches!(delta, MouseScrollDelta::PixelDelta(_));
    let delta = match delta {
        MouseScrollDelta::LineDelta(x, y) => [-x * 24.0, -y * 24.0],
        MouseScrollDelta::PixelDelta(pos) => {
            [-pos.x, -pos.y].map(|delta| (delta / f64::from(mapping.scale())) as f32)
        }
        _ => return None,
    };
    if !phased {
        return Some(Mouse::Wheel(delta, modifiers));
    }
    let phase = scroll_phase(phase);
    Some(Mouse::TrackpadScroll(delta, modifiers, phase))
}

pub(super) fn native_touch_input(
    touches: &mut super::super::input::TouchPositions,
    native: &mut super::super::input::NativeInput,
    device: InputDeviceId,
    mapping: fret_render::SurfaceMapping,
    touch: TouchSample,
    now: Instant,
) -> Option<(InputEvent, PhysicalPress)> {
    touches.route(native, device, mapping, touch, now)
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
            wheel_phase(delta, native, ScrollSource::Unknown, coordinates.mapping(), Modifiers::default()),
            Some(Mouse::TrackpadScroll([-4.0, 2.0], _, phase)) if phase == logical
        ));
    }
    assert!(matches!(
        wheel_phase(
            MouseScrollDelta::LineDelta(0.0, 1.0),
            TouchPhase::Moved,
            ScrollSource::Unknown,
            coordinates.mapping(),
            Modifiers::default()
        ),
        Some(Mouse::Wheel([0.0, -24.0], _))
    ));
}

#[cfg(test)]
#[test]
fn momentum_handoff_keeps_the_gesture_and_chains_at_the_inner_boundary() {
    use std::time::Duration;

    use fret_core::layout::{LayoutPass, Length, Overflow, ViewportMetrics};
    use fret_core::{NodeKind, NodeStyle};

    use crate::driver_core::TrackpadStream;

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
    for (position, gap, reset, expected_phase) in [
        (point, 4, false, ScrollPhase::Moved),
        ([100.0, 20.0], 4, false, ScrollPhase::Started),
        (point, 200, false, ScrollPhase::Started),
        (point, 4, true, ScrollPhase::Started),
    ] {
        let _ = tree.set_scroll_offset(root, [0.0; 2]);
        let _ = tree.set_scroll_offset(inner, [0.0; 2]);
        let mut handoff = TrackpadStream::default();
        let mut send = |handoff: &mut TrackpadStream, phase, delta, point, millis| {
            let phase = handoff
                .phase(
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
    use crate::driver_core::TrackpadStream;

    let now = Instant::now();
    let point = [20.0, 20.0];
    for (next, reset, interrupted, expected) in [
        ([0.0, 8.0], false, false, ScrollPhase::Moved),
        ([0.0, -8.0], false, false, ScrollPhase::Started),
        ([8.0, 0.0], false, false, ScrollPhase::Started),
        ([0.0, 8.0], true, false, ScrollPhase::Started),
        ([0.0, 8.0], false, true, ScrollPhase::Started),
    ] {
        let mut handoff = TrackpadStream::default();
        handoff.phase(ScrollPhase::Started, [0.0, 6.0], point, None, now, |_| {
            false
        });
        handoff.phase(ScrollPhase::Ended, [0.0; 2], point, None, now, |_| false);
        let start = handoff
            .phase(ScrollPhase::Started, [0.0; 2], point, None, now, |_| false)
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
                .phase(ScrollPhase::Moved, next, point, None, now, |_| { false })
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

    use crate::driver_core::TrackpadStream;

    let now = Instant::now();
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
                let mut handoff = TrackpadStream::default();
                let send =
                    |tree: &mut UiTree, handoff: &mut TrackpadStream, phase, delta, millis| {
                        let delta = [0.0, delta];
                        let phase = handoff
                            .phase(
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

    let mut handoff = TrackpadStream::default();
    let pane_a = Some(SurfaceId::ROOT);
    let pane_b = Some(SurfaceId(2));
    let mut dock = DockScroll::default();
    let key = (InputDeviceId(1), PointerId::Mouse);
    let pane_a_item = ItemId::new(7);
    dock.sequences.insert(
        key,
        DockScrollStream {
            source: ScrollSourceId {
                device: key.0,
                pointer: key.1,
                sequence: fret_core::PhysicalSequenceId(1),
            },
            await_until_ns: None,
            receiver: ScrollReceiver::Pane(PaneCapture {
                placement: fret_dockspace::PanePlacement {
                    surface: DOCK_SURFACE,
                    item: pane_a_item,
                    layout_bounds: Default::default(),
                    clip: Default::default(),
                },
                local: origin,
            }),
        },
    );
    assert_eq!(
        handoff
            .phase(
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
    let end_owner = dock.ended_surface(key, pane_b, |item| {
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
    handoff.phase(ScrollPhase::Ended, [0.0; 2], origin, end_owner, now, |_| {
        false
    });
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

fn resolve_raw_mouse_device<P: Copy + Default>(
    native: &crate::driver_core::PointerSequences<P>,
    dock_presses: Option<&std::collections::HashSet<(InputDeviceId, PointerId)>>,
    device: InputDeviceId,
) -> InputDeviceId {
    if device == InputDeviceId::DEFAULT
        || native.primary_press(device).is_some()
        || dock_presses.is_some_and(|presses| presses.contains(&(device, PointerId::Mouse)))
    {
        return device;
    }
    let has_default_press = native.primary_press(InputDeviceId::DEFAULT).is_some()
        || dock_presses
            .is_some_and(|presses| presses.contains(&(InputDeviceId::DEFAULT, PointerId::Mouse)));
    if has_default_press {
        InputDeviceId::DEFAULT
    } else {
        device
    }
}

fn locked_motion(
    owner: LockOwner,
    cursor: Option<PhysicalPosition<f64>>,
    mapping: fret_render::SurfaceMapping,
    scrub_mapping: Option<fret_render::SurfaceMapping>,
    delta: [f64; 2],
) -> Option<InputEvent> {
    #[cfg(target_os = "macos")]
    let delta = delta.map(|points| points * f64::from(scrub_mapping.unwrap_or(mapping).dpi()));
    locked_physical_motion(owner, cursor, mapping, scrub_mapping, delta)
}

fn locked_physical_motion(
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
        let scale = f64::from(scrub_mapping.unwrap_or(mapping).scale());
        let delta = delta.map(|delta| (delta / scale) as f32);
        Mouse::Move(delta).at(PointerId::Mouse, point)
    })
}

#[cfg(any(target_os = "windows", test))]
fn fractional_wheel_overlay(
    surface: SurfaceId,
    ui: &HostedSurface,
    point: [f32; 2],
) -> Option<crate::driver_core::WheelOverlay> {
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
    Some(crate::driver_core::WheelOverlay {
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
    let device_id = None;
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

pub(super) fn apply_input_lock(
    tree: &UiTree,
    request: Option<bool>,
    press: Option<PhysicalPress>,
    apply: impl FnOnce(bool, bool, PointerCaptureFallback) -> bool,
) -> bool {
    request.is_none_or(|lock| {
        let (device, pointer) = press.map_or((InputDeviceId::DEFAULT, PointerId::Mouse), |press| {
            (press.device, press.pointer)
        });
        let captured = tree
            .pointer_capture_for_device(device, pointer)
            .is_some_and(|capture| capture.pointer_lock);
        let fallback = if captured {
            PointerCaptureFallback::Retain
        } else {
            PointerCaptureFallback::Cancel
        };
        let hide_cursor = !captured || tree.pointer_lock_hides_cursor_for_device(device, pointer);
        apply(lock, hide_cursor, fallback)
    })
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
        mount: fret_data::patch::MountedBlueprint,
    }
    impl HostApp for App {
        fn frame_mounts(
            &mut self,
            _: SurfaceId,
        ) -> impl Iterator<Item = &mut fret_data::patch::MountedBlueprint> {
            std::iter::once(&mut self.mount)
        }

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
        mount,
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
        assert_eq!(ui.store.get(path), Some(&UiValue::Bool(true)));
        if accept {
            drain_actions(
                &mut app,
                &mut ClipboardService::default(),
                (HostWindowId::PRIMARY, SurfaceId::ROOT),
                &mut ui,
                None,
                &mut InputResponse::default(),
                &mut text,
            );
        }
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
        let applied = apply_input_lock(
            &ui.tree,
            response.pointer_lock,
            None,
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
        assert_eq!(applied, capture_locks == Some(true));
    }
}

#[cfg(test)]
#[test]
fn disabling_a_scrubber_in_the_admitted_batch_releases_its_native_lock() {
    use fret_base::CONTROL_TAGS;
    use fret_core::UiValue;
    use fret_core::layout::{LayoutPass, ViewportMetrics};
    use fret_data::patch::{MountOptions, MountedBlueprint};
    use fret_data::{DataStore, parse_blueprint};

    use super::super::window::{CursorGrab, apply_cursor_lock};
    use crate::session::ClipboardService;

    struct App(MountedBlueprint);

    impl HostApp for App {
        fn frame_mounts(&mut self, _: SurfaceId) -> impl Iterator<Item = &mut MountedBlueprint> {
            std::iter::once(&mut self.0)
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
                    hide-scrub-cursor: false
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
    let mut app = App(mount);
    let mut text = TextLayoutCache::new();
    ui.flush_mounts_with_app(SurfaceId::ROOT, &mut text, &mut app)
        .unwrap();
    ui.tree
        .layout(LayoutPass::new(ViewportMetrics::new([120.0, 32.0])));
    let device = InputDeviceId(3);
    let press = PhysicalPress {
        device,
        pointer: PointerId::Mouse,
        button: PointerButton::Primary,
        sequence: fret_core::PhysicalSequenceId(1),
    };
    let stamp = InputStamp::for_press(Some(press));
    let _ = dispatch_stamped_input(
        &mut ui,
        &Mouse::Down(press.button).at(press.pointer, [10.0, 10.0]),
        InputOrigin::Real,
        stamp,
        |_| None,
    );
    let mut response = dispatch_stamped_input(
        &mut ui,
        &Mouse::Move([8.0, 0.0]).at(press.pointer, [18.0, 10.0]),
        InputOrigin::Real,
        stamp,
        |_| None,
    );
    assert_eq!(response.pointer_lock, Some(true));
    assert!(apply_input_lock(
        &ui.tree,
        response.pointer_lock,
        Some(press),
        |lock, hide, fallback| lock && !hide && fallback == PointerCaptureFallback::Retain,
    ));
    assert!(ui.store.set(disabled, UiValue::Bool(true)));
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
    let applied = apply_input_lock(
        &ui.tree,
        response.pointer_lock,
        Some(press),
        |lock, hide_cursor, _| {
            assert!(!lock);
            apply_cursor_lock(
                &mut lock_owner,
                LockOwner::None,
                hide_cursor,
                |mode| mode == CursorGrab::Release,
                |show| visible = show,
            )
        },
    );
    assert!(applied && visible);
    assert_eq!(lock_owner, LockOwner::None);
    assert_eq!(response.pointer_lock, Some(false));
    assert!(
        ui.tree
            .pointer_capture_for_device(device, press.pointer)
            .is_none()
    );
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
fn raw_device_motion_maps_to_anonymous_window_press_without_breaking_multidevice() {
    use std::collections::HashSet;

    let mut native = crate::driver_core::PointerSequences::<[f64; 2]>::default();
    let hw_a = native.device(Some(101));
    let hw_b = native.device(Some(202));

    // Without any active press, raw hardware device IDs remain distinct.
    assert_eq!(resolve_raw_mouse_device(&native, None, hw_a), hw_a);

    // Win32 sends WindowEvent::PointerButton with device_id: None (DEFAULT) while raw
    // DeviceEvent::PointerMotion carries the physical mouse handle. Resolve to DEFAULT so
    // locked scrubs and raw releases match the active press.
    native.begin_press(
        InputDeviceId::DEFAULT,
        PointerId::Mouse,
        PointerButton::Primary,
        HostWindowId::PRIMARY,
    );
    assert_eq!(
        resolve_raw_mouse_device(&native, None, hw_a),
        InputDeviceId::DEFAULT
    );
    native.end_press(
        InputDeviceId::DEFAULT,
        PointerId::Mouse,
        PointerButton::Primary,
    );

    // Same for dock chrome presses recorded under DEFAULT on Win32.
    let dock_presses = HashSet::from([(InputDeviceId::DEFAULT, PointerId::Mouse)]);
    assert_eq!(
        resolve_raw_mouse_device(&native, Some(&dock_presses), hw_a),
        InputDeviceId::DEFAULT
    );

    // When WindowEvent reports a concrete hardware device ID, another mouse must NOT alias it.
    native.begin_press(
        hw_a,
        PointerId::Mouse,
        PointerButton::Primary,
        HostWindowId::PRIMARY,
    );
    assert_eq!(resolve_raw_mouse_device(&native, None, hw_a), hw_a);
    assert_eq!(resolve_raw_mouse_device(&native, None, hw_b), hw_b);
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
    let id = HostWindowId::PRIMARY;
    let other = HostWindowId(2);
    let mut batch = MouseMotionBatch::default();
    let mut cursor = Some(PhysicalPosition::new(5.0, 40.0));
    let device = InputDeviceId(1);
    for index in 1..=10 {
        let step = f64::from(index);
        let position = PhysicalPosition::new(5.0 + 2.0 * step, 40.0 - step);
        assert!(!batch.precedes_window_event(id, Some(device)));
        batch.cursor_moved(id, device, LockOwner::None, &mut cursor, position);
        assert!(batch.precedes_window_event(other, Some(device)));
        assert!(batch.precedes_window_event(id, Some(InputDeviceId(2))));
    }
    assert!(batch.precedes_window_event(id, None));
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
    batch.cursor_moved(id, InputDeviceId(1), LockOwner::None, &mut cursor, peak);
    assert!(!batch.cursor_retracts(None, cursor, returned));
    assert!(batch.cursor_retracts(press, cursor, returned));
    assert_eq!(batch.take().unwrap().delta, [6.0, 0.0]);
    assert_eq!(cursor, Some(peak));
    batch.cursor_moved(id, InputDeviceId(1), LockOwner::None, &mut cursor, returned);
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
        batch.push(id, InputDeviceId(1), owner, [1.25, -2.5]);
        batch.cursor_moved(
            id,
            InputDeviceId(1),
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

pub(super) use crate::driver_core::redraw_after_input;

fn dock_pointer_position(
    phase: Mouse,
    point: [f32; 2],
    desktop: Option<&DesktopDragInput>,
    mapping: fret_render::SurfaceMapping,
) -> Option<LogicalPoint> {
    // Raw dock events carry their position through the desktop observation.
    let local = LogicalPoint::new(f64::from(point[0]), f64::from(point[1])).ok();
    let from_desktop = || {
        let desktop = desktop?;
        let viewport = desktop.viewport(DOCK_SURFACE)?;
        let scale = if cfg!(target_os = "macos") {
            viewport.scale_factor.get()
        } else {
            1.0
        };
        let [x, y] = mapping.logical_point([
            ((desktop.cursor.x() - viewport.client_bounds.x()) * scale) as f32,
            ((desktop.cursor.y() - viewport.client_bounds.y()) * scale) as f32,
        ]);
        LogicalPoint::new(x.into(), y.into()).ok()
    };
    match phase {
        Mouse::Up(PointerButton::Primary) => from_desktop().or(local),
        Mouse::Move(_) => local.or_else(from_desktop),
        _ => local,
    }
}

#[cfg(test)]
#[test]
fn dock_release_prefers_the_desktop_sample_even_outside_the_client() {
    use dockspace::{LogicalRect, PhysicalPoint, PhysicalRect, ScaleFactor, ViewportSnapshot};

    let desktop = DesktopDragInput {
        cursor: PhysicalPoint::new(-220.0, 150.0).unwrap(),
        hovered_surface: None,
        hovered_local_pos: None,
        over_foreign_window: false,
        over_own_chrome: false,
        monitors: Vec::new(),
        viewports: vec![ViewportSnapshot {
            surface: DOCK_SURFACE,
            outer_bounds: PhysicalRect::new(-208.0, 60.0, 416.0, 248.0).unwrap(),
            client_bounds: PhysicalRect::new(-200.0, 100.0, 400.0, 200.0).unwrap(),
            logical_bounds: LogicalRect::new(0.0, 0.0, 200.0, 100.0).unwrap(),
            scale_factor: ScaleFactor::new(1.0).unwrap(),
            is_focused: true,
        }],
    };
    let mapping = SurfaceCoordinates::new([400, 200], 1.0, 2.0).mapping();
    let up = Mouse::Up(PointerButton::Primary);
    let release = LogicalPoint::new(-10.0, 25.0).unwrap();
    assert_eq!(
        dock_pointer_position(up, [5.0, 5.0], Some(&desktop), mapping),
        Some(release)
    );
    assert_eq!(
        dock_pointer_position(up, [f32::NAN; 2], Some(&desktop), mapping),
        Some(release)
    );
    assert_eq!(
        dock_pointer_position(up, [-10.0, 25.0], None, mapping),
        Some(release)
    );
    assert_eq!(
        dock_pointer_position(up, [f32::NAN; 2], None, mapping),
        None
    );
}

fn retire_window_presses(
    window: HostWindowId,
    native: &mut super::super::input::NativeInput,
    touches: &mut super::super::input::TouchPositions,
) -> Vec<PhysicalPress> {
    let cancelled = std::cell::RefCell::new(Vec::new());
    native.forget_uncaptured_presses(window, |press| {
        cancelled.borrow_mut().push(press);
        false
    });
    let mut cancelled = cancelled.into_inner();
    cancelled.extend(touches.drain_presses());
    cancelled
}

#[test]
fn changing_dpi_retires_mouse_and_touch_captures_before_the_scaled_tail() {
    use super::super::input::{NativeInput, TouchPositions};
    use fret_core::{ActionId, NodeKind, NodeStyle};
    use winit::dpi::PhysicalSize;

    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.node_mut(root)
        .unwrap()
        .set_bounds(fret_render::Rect::new(0.0, 0.0, 80.0, 40.0))
        .unwrap();
    tree.set_click_action(root, Some(ActionId(1)));
    let mut ui = HostedSurface::new(tree, Default::default(), Default::default(), root);
    let id = HostWindowId::PRIMARY;
    let other = HostWindowId(2);
    let mut native = NativeInput::default();
    let mut touches = TouchPositions::default();
    let mouse = native.device(None);
    let finger = native.device(Some(1));
    let other_mouse = native.device(Some(2));
    let button = PointerButton::Primary;
    let pointer = PointerId::Mouse;
    let mouse_press = native.begin_press(mouse, pointer, button, id);
    let other_press = native.begin_press(other_mouse, pointer, button, other);
    native.note_primary_release(mouse);

    let mut coordinates = SurfaceCoordinates::new([80, 40], 1.0, 1.0);
    let now = Instant::now();
    let touch = |phase| TouchSample {
        id: 7,
        phase,
        location: PhysicalPosition::new(44.0, 24.0),
        device_id: None,
    };
    let (touch_down, touch_press) = touches
        .route(
            &mut native,
            finger,
            coordinates.mapping(),
            touch(ContactPhase::Started),
            now,
        )
        .unwrap();
    let mouse_down = Mouse::Down(button).at(pointer, [20.0, 10.0]);
    for (event, press) in [(mouse_down, mouse_press.id), (touch_down, touch_press)] {
        dispatch_stamped_input(
            &mut ui,
            &event,
            InputOrigin::Real,
            InputStamp::for_press(Some(press)),
            |_| None,
        );
        assert_eq!(
            ui.tree
                .pointer_capture_for_device(press.device, press.pointer)
                .unwrap()
                .target,
            root
        );
    }

    let _ = coordinates.change_dpi(2.0, PhysicalSize::new(80, 40), None);
    assert_eq!(coordinates.logical([44.0, 24.0]), [22.0, 12.0]);
    let retired = retire_window_presses(id, &mut native, &mut touches);
    assert_eq!(retired, [mouse_press.id, touch_press]);
    for press in retired {
        dispatch_stamped_input(
            &mut ui,
            &InputEvent::PointerCancel { id: press.pointer },
            InputOrigin::Real,
            InputStamp::for_press(Some(press)),
            |_| None,
        );
        assert!(
            ui.tree
                .pointer_capture_for_device(press.device, press.pointer)
                .is_none()
        );
    }
    assert!(ui.active_touches.is_empty());
    assert!(ui.tree.pending_actions().is_empty());
    assert!(native.end_press(mouse, pointer, button).is_none());
    assert_eq!(
        native.primary_press(other_mouse).unwrap().id,
        other_press.id
    );
    let release = native.take_releases().pop().unwrap();
    assert!(native.reconcile_release(release).is_none());
    for phase in [ContactPhase::Moved, ContactPhase::Ended] {
        assert!(
            touches
                .route(
                    &mut native,
                    finger,
                    coordinates.mapping(),
                    touch(phase),
                    now
                )
                .is_none()
        );
    }
    let (down, next) = touches
        .route(
            &mut native,
            finger,
            coordinates.mapping(),
            touch(ContactPhase::Started),
            now,
        )
        .unwrap();
    assert_ne!(next, touch_press);
    assert!(matches!(
        down,
        InputEvent::PointerDown {
            point: [22.0, 12.0],
            ..
        }
    ));
}

impl<A: HostApp> Driver<A> {
    pub(super) fn cancel_dock_pointer(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        id: HostWindowId,
    ) -> bool {
        self.cancel_dock_pointers(event_loop, id, None)
    }

    fn cancel_dock_mouse(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        id: HostWindowId,
        device: InputDeviceId,
    ) -> bool {
        self.cancel_dock_pointers(event_loop, id, Some((device, PointerId::Mouse)))
    }

    fn cancel_dock_pointers(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        id: HostWindowId,
        only: Option<DockContact>,
    ) -> bool {
        let Some(dock) = self
            .session
            .dock
            .as_mut()
            .filter(|_| id == HostWindowId::PRIMARY)
        else {
            return false;
        };
        let matching_presses: Vec<_> = dock
            .dock_presses
            .iter()
            .copied()
            .filter(|&source| only.is_none_or(|only| only == source))
            .collect();
        let matching_middle: Vec<_> = dock
            .middle_presses
            .iter()
            .copied()
            .filter(|&source| only.is_none_or(|only| only == source))
            .collect();
        let has_gesture = dock.has_active_manipulation();
        let has_popup = only.is_none() && dock.chrome.has_open_popup();
        let has_middle = !matching_middle.is_empty();
        if !has_gesture && !has_popup && !has_middle {
            return false;
        }
        if only.is_some() && matching_presses.is_empty() && matching_middle.is_empty() {
            return false;
        }
        for &source in &matching_middle {
            dock.middle_presses.remove(&source);
        }
        if has_middle {
            dock.input.pointer_leave(DOCK_SURFACE);
        }
        let cancelled = dock.input.cancel(&mut dock.dock, &mut dock.chrome) || has_middle;
        if !dock.chrome.has_open_popup() {
            dock.popup_highlight = None;
        }
        for &source in &matching_presses {
            dock.swallowed_release.insert(source);
            dock.dock_presses.remove(&source);
        }
        if cancelled {
            if let Some(window) = self.session.windows.get_mut(&id)
                && (only.is_none()
                    || matching_presses
                        .iter()
                        .any(|&(_, pointer)| pointer == PointerId::Mouse))
                && !dock.has_active_manipulation()
            {
                window.set_dock_cursor(None);
            }
            if self.session.drag.is_empty() && !dock.has_active_manipulation() {
                event_loop.listen_device_events(DeviceEvents::WhenFocused);
            }
            self.request_dock_redraw();
        }
        cancelled
    }

    fn apply_dock_outcome(&mut self, event_loop: &dyn ActiveEventLoop, outcome: DockInputOutcome) {
        let has_pending_closes = {
            let dock = self.session.dock.as_mut().expect("docked window");
            if let Some(focus) = outcome.focus_item {
                dock.pending_focus = Some(focus);
            }
            if let Some(close) = outcome.close_outcome {
                dock.record_close_outcome(close);
            }
            if dock.has_active_manipulation() {
                event_loop.listen_device_events(DeviceEvents::Always);
            } else if self.session.drag.is_empty() {
                event_loop.listen_device_events(DeviceEvents::WhenFocused);
            }
            !dock.pending_closes.is_empty()
        };
        if outcome.repaint {
            self.request_dock_redraw();
        }
        self.run_dock_effects(event_loop, outcome.window_effects);
        if has_pending_closes && let Err(error) = self.approve_dock_closes(event_loop) {
            self.app.on_error(HostWindowId::PRIMARY, &error.to_string());
        }
    }

    fn retire_dock_pointer(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        contact: DockContact,
        press: Option<PhysicalPress>,
    ) -> Option<SurfaceId> {
        let id = HostWindowId::PRIMARY;
        let dock = self.session.dock.as_mut()?;
        let button = press.map(|press| press.button);
        if let Some(button) = button
            && button != PointerButton::Primary
        {
            if button == PointerButton::Middle && dock.middle_presses.remove(&contact) {
                dock.input.pointer_leave(DOCK_SURFACE);
                return None;
            }
            return dock
                .release_pane_capture(contact, Some(button))
                .map(|capture| capture.placement.item)
                .or_else(|| dock.hovered.get(&contact).copied())
                .map(|item| dock.surface(item));
        }
        if press.is_some_and(|press| dock.physical_presses.get(&contact) != Some(&press)) {
            return None;
        }
        let source = contact.1;
        if let Some(window) = self.session.windows.get_mut(&id) {
            window.touches.forget(source);
            if source == PointerId::Mouse {
                window.set_dock_cursor(None);
            }
        }
        dock.physical_presses.remove(&contact);
        dock.swallowed_release.remove(&contact);
        let capture = dock.release_pane_capture(contact, button);
        let hovered = if dock.captures.contains_key(&contact) {
            dock.hovered.get(&contact).copied()
        } else {
            dock.hovered.remove(&contact)
        };
        let target = capture
            .map(|capture| capture.placement.item)
            .or(hovered)
            .map(|item| dock.surface(item));
        let dock_press = dock.dock_presses.remove(&contact);
        if button.is_none() && dock.middle_presses.remove(&contact) {
            dock.input.pointer_leave(DOCK_SURFACE);
        }
        if dock_press && dock.has_active_manipulation() {
            dock.input.cancel(&mut dock.dock, &mut dock.chrome);
            if self.session.drag.is_empty() && !dock.has_active_manipulation() {
                event_loop.listen_device_events(DeviceEvents::WhenFocused);
            }
            self.request_dock_redraw();
        }
        target
    }

    fn dock_pointer(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        event: &InputEvent,
        stamp: InputStamp,
    ) -> Option<(SurfaceId, InputEvent)> {
        let id = HostWindowId::PRIMARY;
        let source = event.pointer_id()?;
        let contact = (stamp.device().unwrap_or_default(), source);
        let press = stamp.press();
        let scroll_sample = stamp.scroll(event);
        let pane_lock = self
            .session
            .modal_input_lock()
            .filter(|lock| lock.window == id)
            .and_then(|lock| lock.pane);
        let dock = self.session.dock.as_mut()?;
        if let Some(press) = press.filter(|press| press.button == PointerButton::Primary) {
            if matches!(event, InputEvent::PointerDown { .. }) {
                dock.physical_presses.insert(contact, press);
            } else if dock.physical_presses.get(&contact) != Some(&press) {
                return None;
            }
        }
        if let InputEvent::PointerUp { button, .. } = *event
            && let Some(modal_pane) = pane_lock
            && let Some(capture) = dock.captures.get(&contact)
            && capture.owns(button)
        {
            let surface = dock.surface(capture.pane.placement.item);
            if surface != modal_pane {
                self.dispatch_to(
                    event_loop,
                    id,
                    Some(surface),
                    InputEvent::PointerCancel { id: source }.into(),
                    stamp,
                );
                self.retire_dock_pointer(event_loop, contact, press);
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
                    .retire_dock_pointer(event_loop, contact, press)
                    .map(|surface| (surface, event.clone()));
            }
            InputEvent::PointerLeave { .. } => {
                if dock.middle_presses.remove(&contact) || source == PointerId::Mouse {
                    dock.input.pointer_leave(DOCK_SURFACE);
                }
                if source == PointerId::Mouse
                    && !dock.has_active_manipulation()
                    && let Some(window) = self.session.windows.get_mut(&id)
                {
                    window.set_dock_cursor(None);
                }
                return dock
                    .hovered
                    .remove(&contact)
                    .map(|item| (dock.surface(item), event.clone()));
            }
            _ => return None,
        };
        let desktop = (source == PointerId::Mouse
            && matches!(phase, Mouse::Move(_) | Mouse::Up(PointerButton::Primary))
            && dock.dock_presses.contains(&contact)
            && dock.has_active_manipulation())
        .then(|| self.session.dock_desktop_drag())
        .flatten();
        let dock = self.session.dock.as_mut()?;
        if matches!(phase, Mouse::Down(PointerButton::Primary)) {
            dock.swallowed_release.remove(&contact);
        }
        if source == PointerId::Mouse && matches!(phase, Mouse::Up(PointerButton::Primary)) {
            let outside = stamp.device().map_or_else(
                || {
                    self.session
                        .windows
                        .get(&id)
                        .is_some_and(|window| window.cursor_outside)
                },
                |device| self.session.drag.native.cursor(id, device).outside,
            );
            if outside
                && desktop.is_none()
                && dock.dock_presses.contains(&contact)
                && dock.has_active_manipulation()
            {
                self.retire_dock_pointer(event_loop, contact, press);
                return None;
            }
        }
        if matches!(phase, Mouse::Up(PointerButton::Primary))
            && dock.swallowed_release.remove(&contact)
        {
            dock.physical_presses.remove(&contact);
            return None;
        }
        let window = self.session.windows.get_mut(&id)?;
        let position =
            dock_pointer_position(phase, point, desktop.as_ref(), window.input_mapping());
        let clearance = {
            let frame = dock.presented.as_ref()?;
            let in_bounds = !window.occluded && frame.mapping.contains_logical_point(point);
            if !in_bounds {
                PointerClearance::Blocked
            } else {
                position
                    .and_then(|pos| frame.surface.pane_hit(pos))
                    .map(|(pane, local)| {
                        if !dock.is_primary_item(pane.item) {
                            return PointerClearance::Blocked;
                        }
                        let surface = dock.surface(pane.item);
                        self.session
                            .surfaces
                            .get(&surface)
                            .map_or(PointerClearance::Blocked, |(ui, _)| {
                                self.app.pointer_clearance(surface, ui, local)
                            })
                    })
                    .unwrap_or(PointerClearance::Unobstructed)
            }
        };

        let scroll_delta = match phase {
            Mouse::Wheel(delta, _) | Mouse::TrackpadScroll(delta, ..) => Some(delta),
            _ => None,
        };
        if let Some(delta) = scroll_delta {
            let existing_receiver = scroll_sample.and_then(|s| dock.scroll.sample(s))?;
            let frame = dock.presented.as_ref()?;
            let mut repaint = false;
            let mut route = match existing_receiver {
                Some(ScrollReceiver::Dock) => {
                    if pane_lock.is_none()
                        && let Some(pos) = position
                        && !matches!(
                            phase,
                            Mouse::TrackpadScroll(.., ScrollPhase::Ended | ScrollPhase::Cancelled)
                        )
                    {
                        let (_, r) = dock.input.pointer_scroll(
                            &mut dock.chrome,
                            &frame.surface,
                            pos,
                            delta,
                            clearance,
                        );
                        repaint = r;
                    }
                    PointerRoute::Dock
                }
                Some(ScrollReceiver::Pane(capture)) => {
                    let item = capture.placement.item;
                    let placement = frame.surface.placement(item).unwrap_or(capture.placement);
                    let local = position.map_or(capture.local, |_| placement.captured_point(point));
                    PointerRoute::Pane {
                        item,
                        local,
                        raise_floating: None,
                    }
                }
                Some(ScrollReceiver::Blocked) => PointerRoute::Blocked,
                None => {
                    if let Some(pos) = position {
                        if pane_lock.is_some() {
                            match frame.surface.pane_hit(pos) {
                                Some((placement, local))
                                    if clearance == PointerClearance::Unobstructed =>
                                {
                                    PointerRoute::Pane {
                                        item: placement.item,
                                        local,
                                        raise_floating: None,
                                    }
                                }
                                _ => PointerRoute::Blocked,
                            }
                        } else {
                            let (r, rp) = dock.input.pointer_scroll(
                                &mut dock.chrome,
                                &frame.surface,
                                pos,
                                delta,
                                clearance,
                            );
                            repaint = rp;
                            r
                        }
                    } else {
                        PointerRoute::Blocked
                    }
                }
            };
            if matches!(route, PointerRoute::Pane { item, .. } if !dock.is_primary_item(item)) {
                route = PointerRoute::Blocked;
            }
            if let Some(modal_pane) = pane_lock {
                route = match route {
                    PointerRoute::Pane { item, .. }
                        if dock.surface(item) == modal_pane
                            || matches!(
                                phase,
                                Mouse::TrackpadScroll(
                                    ..,
                                    ScrollPhase::Ended | ScrollPhase::Cancelled
                                )
                            ) =>
                    {
                        route
                    }
                    _ => PointerRoute::Blocked,
                };
            }
            if let Some(scroll_sample) = scroll_sample {
                let frame = dock.presented.as_ref()?;
                let receiver = match route {
                    PointerRoute::Dock => ScrollReceiver::Dock,
                    PointerRoute::Pane { item, local, .. } => {
                        frame.surface.placement(item).map_or_else(
                            || existing_receiver.unwrap_or(ScrollReceiver::Blocked),
                            |placement| ScrollReceiver::Pane(PaneCapture { placement, local }),
                        )
                    }
                    PointerRoute::Blocked => ScrollReceiver::Blocked,
                };
                dock.scroll.remember(scroll_sample, receiver);
                if matches!(receiver, ScrollReceiver::Blocked)
                    && let Some(now) = self
                        .session
                        .drag
                        .native
                        .instant_at(scroll_sample.sample.time_ns)
                {
                    window
                        .trackpad
                        .retire_source(scroll_sample.sample.source, now);
                }
            }
            if repaint {
                self.request_dock_redraw();
            }
            return match route {
                PointerRoute::Pane { item, local, .. } => {
                    let surface = self.session.dock.as_ref()?.surface(item);
                    Some((surface, phase.at(source, local)))
                }
                PointerRoute::Dock | PointerRoute::Blocked => None,
            };
        }

        let dock_press = dock.dock_presses.contains(&contact);
        let middle_release = matches!(phase, Mouse::Up(PointerButton::Middle))
            && dock.middle_presses.remove(&contact);
        let ending = matches!(phase, Mouse::Up(PointerButton::Primary));
        if dock_press && (pane_lock.is_some() || ending && position.is_none()) {
            if ending {
                self.retire_dock_pointer(event_loop, contact, press);
            } else {
                let _ = self.cancel_dock_pointer(event_loop, id);
            }
            return None;
        }
        if middle_release {
            let Some(point) = position.filter(|_| pane_lock.is_none()) else {
                dock.input.pointer_leave(DOCK_SURFACE);
                return None;
            };
            let frame = dock.presented.as_ref()?;
            let metrics = dock_metrics();
            match dock.input.pointer_up(
                &mut dock.dock,
                &mut dock.chrome,
                &frame.surface,
                point,
                PointerButton::Middle,
                &metrics,
            ) {
                Ok(out) => self.apply_dock_outcome(event_loop, out),
                Err(error) => self.app.on_error(id, &error.to_string()),
            }
            return None;
        }
        if ending {
            dock.dock_presses.remove(&contact);
        }
        let capture = dock.captures.get(&contact).map(|capture| capture.pane);
        let metrics = dock_metrics();
        let modifiers = DragModifiers {
            suppress_docking: window.modifiers.state().alt_key(),
            preserve_group_as_layout_tab: false,
        };

        let now = dock.input_clock.elapsed();
        let mut outcome = DockInputOutcome::default();
        let mut route = if dock_press {
            if pane_lock.is_some() {
                PointerRoute::Blocked
            } else {
                let frame = dock.presented.as_ref()?;
                let result = match phase {
                    Mouse::Move(_) => position
                        .map(|pos| {
                            dock.input.pointer_move_on_desktop(
                                &mut dock.dock,
                                &frame.surface,
                                pos,
                                modifiers,
                                now,
                                &metrics,
                                desktop,
                            )
                        })
                        .transpose(),
                    Mouse::Up(button) => position
                        .map(|point| {
                            if dock.dock.is_dragging()
                                && let Some(desktop) = desktop
                            {
                                let _ = dock.input.pointer_move_on_desktop(
                                    &mut dock.dock,
                                    &frame.surface,
                                    point,
                                    modifiers,
                                    now,
                                    &metrics,
                                    Some(desktop),
                                );
                            }
                            dock.input.pointer_up(
                                &mut dock.dock,
                                &mut dock.chrome,
                                &frame.surface,
                                point,
                                button,
                                &metrics,
                            )
                        })
                        .transpose(),
                    _ => Ok(None),
                };
                match result {
                    Ok(Some(out)) => outcome = out,
                    Ok(None) => {}
                    Err(error) => self.app.on_error(id, &error.to_string()),
                }
                PointerRoute::Dock
            }
        } else if let Some(cap) = capture {
            let frame = dock.presented.as_ref()?;
            let item = cap.placement.item;
            let placement = frame.surface.placement(item).unwrap_or(cap.placement);
            let local = position.map_or(cap.local, |_| placement.captured_point(point));
            PointerRoute::Pane {
                item,
                local,
                raise_floating: None,
            }
        } else if matches!(source, PointerId::Touch(_))
            && !matches!(phase, Mouse::Down(_))
            && !dock.has_active_manipulation()
        {
            PointerRoute::Blocked
        } else if let Mouse::Down(button) = phase {
            let pos = position?;
            let modal_blocks_down = if let Some(modal_pane) = pane_lock {
                let frame = dock.presented.as_ref()?;
                !matches!(
                    frame.surface.hit_test(pos),
                    Some(SurfaceHit::Pane { placement, .. })
                        if clearance == PointerClearance::Unobstructed
                            && dock.surface(placement.item) == modal_pane
                )
            } else {
                false
            };
            if modal_blocks_down {
                PointerRoute::Blocked
            } else {
                let frame = dock.presented.as_ref()?;
                match dock.input.pointer_down(
                    &mut dock.dock,
                    &mut dock.chrome,
                    &frame.surface,
                    pos,
                    button,
                    clearance,
                    &metrics,
                ) {
                    Ok((route, out)) => {
                        outcome = out;
                        if route == PointerRoute::Dock {
                            if button == PointerButton::Primary {
                                dock.dock_presses.insert(contact);
                            } else if button == PointerButton::Middle {
                                dock.middle_presses.insert(contact);
                            }
                        }
                        route
                    }
                    Err(error) => {
                        self.app.on_error(id, &error.to_string());
                        PointerRoute::Blocked
                    }
                }
            }
        } else if clearance != PointerClearance::Unobstructed {
            PointerRoute::Blocked
        } else {
            let frame = dock.presented.as_ref()?;
            match position.and_then(|pos| frame.surface.hit_test(pos)) {
                Some(SurfaceHit::Pane {
                    placement,
                    local,
                    background_floating,
                }) => PointerRoute::Pane {
                    item: placement.item,
                    local,
                    raise_floating: background_floating,
                },
                Some(SurfaceHit::PopupBackdrop) | None => PointerRoute::Blocked,
                Some(_) => PointerRoute::Dock,
            }
        };

        if matches!(route, PointerRoute::Pane { item, .. } if !dock.is_primary_item(item)) {
            route = PointerRoute::Blocked;
        }
        if let Some(modal_pane) = pane_lock {
            route = match route {
                PointerRoute::Pane { item, .. }
                    if dock.surface(item) == modal_pane
                        || matches!(
                            phase,
                            Mouse::Pinch(.., ScrollPhase::Ended | ScrollPhase::Cancelled)
                                | Mouse::Rotate(.., ScrollPhase::Ended | ScrollPhase::Cancelled)
                        ) =>
                {
                    route
                }
                _ => PointerRoute::Blocked,
            };
        }

        if source == PointerId::Mouse
            && matches!(phase, Mouse::Move(_) | Mouse::Down(_) | Mouse::Up(_))
        {
            let frame = dock.presented.as_ref()?;
            let cursor = match route {
                PointerRoute::Dock if dock_press && !ending => window.dock_cursor,
                PointerRoute::Dock
                    if clearance == PointerClearance::Unobstructed
                        && frame.surface.matches(&dock.dock) =>
                {
                    Some(
                        position
                            .and_then(|pos| frame.surface.cursor_at(pos))
                            .unwrap_or(CursorIcon::Default),
                    )
                }
                _ => None,
            };
            window.set_dock_cursor(cursor);
        }

        if let Mouse::Up(button) = phase {
            dock.release_pane_capture(contact, Some(button));
        }
        if ending {
            dock.physical_presses.remove(&contact);
            if source != PointerId::Mouse {
                dock.hovered.remove(&contact);
            }
        }
        let target = match route {
            PointerRoute::Pane { item, .. } => Some(item),
            _ => None,
        };
        if source == PointerId::Mouse
            && let Some(previous) = dock
                .hovered
                .remove(&contact)
                .filter(|&previous| Some(previous) != target && dock.is_primary_item(previous))
            && let Some((ui, _)) = self.session.surfaces.get_mut(&dock.surface(previous))
        {
            dispatch_stamped_input(
                ui,
                &InputEvent::PointerLeave { id: source },
                InputOrigin::Real,
                InputStamp::Pointer(contact.0, None),
                |_| None,
            );
            window.request_redraw();
        }
        match route {
            PointerRoute::Pane { item, local, .. } => {
                let surface = dock.surface(item);
                let outside_release = source == PointerId::Mouse
                    && matches!(phase, Mouse::Up(_))
                    && position.is_none();
                if !outside_release
                    && (source == PointerId::Mouse || !matches!(phase, Mouse::Up(_)))
                {
                    dock.hovered.insert(contact, item);
                }
                if !outside_release {
                    let pressed = match phase {
                        Mouse::Down(button) => Some(button),
                        _ => None,
                    };
                    dock.update_pane_capture(contact, item, local, pressed);
                }
                self.apply_dock_outcome(event_loop, outcome);
                if matches!(phase, Mouse::Down(_)) {
                    let previous = self.session.active_document_context();
                    self.change_dock_focus(event_loop, Some(surface));
                    self.publish_document_change(previous);
                }
                Some((
                    surface,
                    phase.at(source, if outside_release { point } else { local }),
                ))
            }
            PointerRoute::Dock => {
                self.apply_dock_outcome(event_loop, outcome);
                None
            }
            PointerRoute::Blocked => {
                if outcome.repaint {
                    self.request_dock_redraw();
                }
                None
            }
        }
    }

    pub(super) fn flush_mouse_motion(&mut self, event_loop: &dyn ActiveEventLoop) {
        let Some(MouseMotion {
            window: id,
            device,
            owner,
            delta,
            samples,
        }) = self.session.driver.mouse_motion.take()
        else {
            return;
        };
        self.session.driver.note_pointer_samples(samples);
        if self.session.modal_blocks_window(id) {
            return;
        }
        let Some(window) = live_window(&mut self.session.windows, id) else {
            return;
        };
        if window.lock != owner {
            return;
        }
        let press = self
            .session
            .drag
            .native
            .primary_press(device)
            .filter(|press| press.window == id)
            .map(|press| press.id);
        if owner == LockOwner::FretWidget
            && window.scrub_press.is_some_and(|held| Some(held) != press)
        {
            return;
        }
        let scrub_mapping = window
            .scrub_mapping
            .filter(|_| window.scrub_press.is_none_or(|held| Some(held) == press));
        if owner == LockOwner::None {
            let scale = scrub_mapping
                .unwrap_or_else(|| window.input_mapping())
                .scale();
            let delta = delta.map(|delta| (delta / f64::from(scale)) as f32);
            self.mouse(event_loop, id, device, Mouse::Move(delta));
        } else if let Some(movement) = locked_motion(
            owner,
            self.session
                .drag
                .native
                .cursor(id, device)
                .position
                .or_else(|| {
                    self.session
                        .drag
                        .native
                        .cursor(id, InputDeviceId::DEFAULT)
                        .position
                }),
            window.input_mapping(),
            scrub_mapping,
            delta,
        ) {
            if owner == LockOwner::FretWidget {
                self.dispatch_native_pointer(event_loop, id, movement, device, press);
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
        event_loop: &dyn ActiveEventLoop,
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
        event_loop: &dyn ActiveEventLoop,
        id: HostWindowId,
        event: Option<&InputEvent>,
        response: InputResponse,
    ) -> InputResponse {
        self.actions_with_press(event_loop, id, event, response, None)
    }

    fn actions_with_press(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        id: HostWindowId,
        event: Option<&InputEvent>,
        mut response: InputResponse,
        press: Option<PhysicalPress>,
    ) -> InputResponse {
        let host = &mut self.session;
        let Some(window) = live_window(&mut host.windows, id) else {
            return InputResponse::default();
        };
        let Some((surface, ui)) = window.active_surface(&mut host.surfaces) else {
            return InputResponse::default();
        };
        let mut commands = drain_actions(
            &mut self.app,
            (
                &mut host.clipboard,
                &mut host.on_action,
                &mut host.rendering.uploads,
            ),
            (id, surface),
            ui,
            event,
            &mut response,
            &mut host.text,
        );
        let press = press.filter(|press| press.pointer == PointerId::Mouse);
        let owns_lock = press
            .zip(window.scrub_press)
            .is_none_or(|(input, held)| input == held);
        let lock = response
            .pointer_lock
            .filter(|&lock| owns_lock && (!lock || !response.suppressed));
        let lock_press = press.or(window.scrub_press);
        let applied =
            apply_input_lock(&ui.tree, lock, lock_press, |lock, hide_cursor, fallback| {
                window.pointer_lock(lock, hide_cursor, fallback)
            });
        if applied && lock == Some(true) {
            window.scrub_press = lock_press;
        }
        if !applied && !response.suppressed {
            let stamp = InputStamp::for_press(lock_press);
            response =
                dispatch_stamped_input(ui, &MOUSE_CANCEL, InputOrigin::Programmatic, stamp, |_| {
                    None
                });
            commands.extend(drain_actions(
                &mut self.app,
                (
                    &mut host.clipboard,
                    &mut host.on_action,
                    &mut host.rendering.uploads,
                ),
                (id, surface),
                ui,
                Some(&MOUSE_CANCEL),
                &mut response,
                &mut host.text,
            ));
            apply_input_lock(
                &ui.tree,
                response.pointer_lock.filter(|&lock| !lock),
                lock_press,
                |lock, hide, fallback| window.pointer_lock(lock, hide, fallback),
            );
        }
        window.validate_ime_session(Some(ui));
        window.apply_input_effects(&ui.tree, ui.cursor_with_app(surface, &self.app), false);
        response.accepts_text &= response.target == ui.tree.focused();
        self.commands(event_loop, commands);
        response
    }

    pub(super) fn dispatch(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        id: HostWindowId,
        event: impl Into<InputSample>,
    ) -> InputResponse {
        let sample = event.into();
        let press = match sample.event {
            InputEvent::PointerCancel {
                id: PointerId::Mouse,
            } if sample.origin == InputOrigin::Programmatic => self
                .session
                .windows
                .get(&id)
                .and_then(|window| window.scrub_press),
            _ => None,
        };
        self.dispatch_native_sample(event_loop, id, sample, InputStamp::for_press(press))
    }

    pub(super) fn dispatch_native_pointer(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        id: HostWindowId,
        event: InputEvent,
        device: InputDeviceId,
        press: Option<PhysicalPress>,
    ) -> InputResponse {
        self.dispatch_native_sample(
            event_loop,
            id,
            event.into(),
            InputStamp::Pointer(device, press),
        )
    }

    fn dispatch_native_sample(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        id: HostWindowId,
        mut sample: InputSample,
        stamp: InputStamp,
    ) -> InputResponse {
        self.session.driver.note_input();
        if self.session.modal_blocks_window(id) && !stamp.modal_cleanup(&mut sample.event) {
            return InputResponse {
                consumed: true,
                ..Default::default()
            };
        }
        if id == HostWindowId::PRIMARY
            && self.session.dock.is_some()
            && sample.event.pointer_id().is_some()
        {
            let scroll = stamp.scroll(&sample.event);
            if let Some(scroll) = scroll.filter(|scroll| {
                scroll.state.is_some() && scroll.sample.phase == ScrollPhase::Started
            }) {
                let source = scroll.sample.source;
                let old = self.session.dock.as_mut().and_then(|dock| {
                    dock.scroll
                        .sequences
                        .remove(&(source.device, source.pointer))
                });
                if let Some(old) = old {
                    self.end_dock_scroll_stream(event_loop, old, scroll.sample.time_ns, false);
                }
            }
            let Some((surface, event)) = self.dock_pointer(event_loop, &sample.event, stamp) else {
                return InputResponse::default();
            };
            let stamp = scroll.map_or(stamp, |scroll| InputStamp::Scroll(scroll.routed(&event)));
            self.dispatch_surface_with_stamp(
                event_loop,
                id,
                surface,
                InputSample {
                    event,
                    origin: sample.origin,
                },
                stamp,
            )
        } else {
            self.dispatch_to(event_loop, id, None, sample, stamp)
        }
    }

    pub(super) fn dispatch_surface(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        id: HostWindowId,
        surface: SurfaceId,
        sample: InputSample,
    ) -> InputResponse {
        self.dispatch_surface_with_stamp(event_loop, id, surface, sample, InputStamp::Unstamped)
    }

    pub(super) fn dispatch_transferred_pointer(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        id: HostWindowId,
        surface: SurfaceId,
        event: InputEvent,
        press: PhysicalPress,
    ) -> InputResponse {
        self.dispatch_surface_with_stamp(
            event_loop,
            id,
            surface,
            event.into(),
            InputStamp::Transfer(press),
        )
    }

    fn dispatch_surface_with_stamp(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        id: HostWindowId,
        surface: SurfaceId,
        sample: InputSample,
        stamp: InputStamp,
    ) -> InputResponse {
        let ended = match sample.event {
            InputEvent::PointerUp { id, .. } | InputEvent::PointerCancel { id } => Some(id),
            _ => None,
        };
        let response = self.dispatch_to(event_loop, id, Some(surface), sample, stamp);
        if let Some(pointer) = ended {
            self.finish_dock_touch(event_loop, id, surface, pointer);
        }
        response
    }

    fn finish_dock_touch(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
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
                InputStamp::Unstamped,
            );
        }
    }

    fn preempt_live_edits(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        id: HostWindowId,
        surface: SurfaceId,
    ) -> InputResponse {
        let mut response = InputResponse::default();
        let host = &mut self.session;
        let Some((ui, _)) = host.surfaces.get_mut(&surface) else {
            return response;
        };
        let commands = super::preempt_edit_leases(
            &mut self.app,
            (
                &mut host.clipboard,
                &mut host.on_action,
                &mut host.rendering.uploads,
            )
                .into(),
            (id, surface),
            ui,
            &mut response,
            &mut host.text,
        );
        if let Some(window) = live_window(&mut host.windows, id) {
            if response.pointer_lock == Some(false) {
                window.pointer_lock(false, true, PointerCaptureFallback::Cancel);
            }
            window.validate_ime_session(Some(ui));
            window.request_redraw();
        }
        self.commands(event_loop, commands);
        response
    }

    fn dispatch_to(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        id: HostWindowId,
        target: Option<SurfaceId>,
        InputSample { mut event, origin }: InputSample,
        stamp: InputStamp,
    ) -> InputResponse {
        if self.session.modal_blocks_target(id, target) && !stamp.modal_cleanup(&mut event) {
            return InputResponse {
                consumed: true,
                ..Default::default()
            };
        }
        let now = Instant::now();
        self.advance_window_shortcut_clock(event_loop, id, now);
        let Some(surface) = self
            .session
            .windows
            .get(&id)
            .and_then(|window| target.or(window.active))
        else {
            return InputResponse::default();
        };
        if self
            .session
            .surfaces
            .get(&surface)
            .is_some_and(|(ui, _)| ui.store.has_pending_publication(&ui.tree))
        {
            let prior =
                self.actions_for_surface(event_loop, id, surface, None, InputResponse::default());
            if prior.suppressed {
                return prior;
            }
        }
        if self.session.modal_blocks_target(id, Some(surface)) && !stamp.modal_cleanup(&mut event) {
            return InputResponse {
                consumed: true,
                ..Default::default()
            };
        }
        if let Some(interrupt) = crate::driver_core::EditInterrupt::from_event(&event)
            && self.session.surfaces.get(&surface).is_some_and(|(ui, _)| {
                !ui.delivered_edits.is_empty() && !ui.tree.ime_owns_input(ui.root, &event)
            })
        {
            let response = self.preempt_live_edits(event_loop, id, surface);
            if interrupt == crate::driver_core::EditInterrupt::Escape || response.suppressed {
                return InputResponse {
                    consumed: true,
                    ..response
                };
            }
        }
        let host = &mut self.session;
        let Some(window) = live_window(&mut host.windows, id) else {
            return InputResponse::default();
        };
        if target.or(window.active) != Some(surface) {
            return InputResponse::default();
        }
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
        let sample = InputSample { event, origin };
        let device = stamp.device().unwrap_or_default();
        #[cfg(feature = "devtools")]
        let visual_inspector = window.options.visual_inspector;
        let intercepted = prepare_native_input(
            ui,
            (surface, input),
            &sample,
            &mut host.text,
            &mut self.app,
            |ui| {
                if window.active == Some(surface) {
                    window.validate_ime_session(Some(ui));
                }
                !matches!(stamp, InputStamp::Ime(ime) if !window.matches_ime_session(ime, ui))
            },
            |app, ui| {
                let intercepted =
                    app.intercept_input_for_device(surface, ui, device, &sample.event);
                #[cfg(feature = "devtools")]
                let intercepted = intercepted
                    || ui
                        .inspector_input(surface, app, visual_inspector, device, &sample.event)
                        .unwrap_or_else(|error| {
                            app.on_error(id, &error.to_string());
                            true
                        });
                intercepted
            },
        );
        let intercepted = match intercepted {
            Ok(Some(intercepted)) => intercepted,
            failed => {
                if let Err(error) = failed {
                    self.app.on_error(id, &error.to_string());
                    if ui.tree.take_pointer_lock_request() == Some(false) {
                        window.pointer_lock(false, true, PointerCaptureFallback::Cancel);
                    }
                    if window.active == Some(surface) {
                        window.validate_ime_session(Some(ui));
                    }
                }
                window.request_redraw();
                ui.tree
                    .flush_diagnostics(ui.next_native_frame_epoch(), FrameStage::InputArbitration);
                return InputResponse {
                    suppressed: true,
                    ..Default::default()
                };
            }
        };
        let InputSample { mut event, origin } = sample;
        if intercepted
            && !stamp.cancel_release(&mut event)
            && let Some(scroll) = stamp.scroll(&event)
            && scroll.state.is_some()
            && scroll.sample.phase == ScrollPhase::Ended
        {
            event = NativeScroll::cancel(scroll.sample.source, scroll.sample.time_ns).event();
        }
        if intercept_skips_input(ui, &event, intercepted) {
            cancel_intercepted_key_chord(ui, &event);
            if let Some(lock) = ui.tree.take_pointer_lock_request() {
                return self.actions_for_surface(
                    event_loop,
                    id,
                    surface,
                    None,
                    InputResponse {
                        consumed: true,
                        pointer_lock: Some(lock),
                        ..Default::default()
                    },
                );
            }
            window.apply_input_effects(
                &ui.tree,
                ui.cursor_with_app(surface, &self.app),
                caret_changed,
            );
            ui.tree
                .flush_diagnostics(ui.next_native_frame_epoch(), FrameStage::InputArbitration);
            return InputResponse {
                consumed: true,
                ..Default::default()
            };
        }
        let mut response = dispatch_stamped_input(ui, &event, origin, stamp, |write| match write {
            Some(text) => host.clipboard.set_text(text).ok().map(|()| String::new()),
            None => host
                .clipboard
                .get_text_limited(super::super::clipboard::TEXT_INPUT_LIMIT)
                .ok(),
        });
        if response.suppressed {
            response.consumed |= intercepted;
            ui.tree
                .flush_diagnostics(ui.next_native_frame_epoch(), FrameStage::InputArbitration);
            return response;
        }
        if window.a11y.is_active()
            || id == HostWindowId::PRIMARY
                && host.dock.as_ref().is_some_and(|dock| dock.a11y.active)
        {
            if let Some(mut scroll) = stamp.scroll(&event) {
                if matches!(
                    ui.tree.scroll_session_state(ui.root, scroll.sample.source),
                    Some(ScrollSessionState::RetiredTail)
                ) && !matches!(scroll.sample.phase, ScrollPhase::Ended)
                {
                    scroll.state = Some(ScrollSessionState::RetiredTail);
                }
                if response.consumed
                    || matches!(
                        scroll.sample.phase,
                        ScrollPhase::Ended | ScrollPhase::Cancelled
                    )
                {
                    ui.accessibility_scroll.observe(scroll, now);
                }
            } else if origin == InputOrigin::Real
                && let InputEvent::PointerDown { id: pointer, .. }
                | InputEvent::PointerMove { id: pointer, .. } = event
            {
                ui.observe_accessibility_pointer(stamp.device().unwrap_or_default(), pointer);
            }
        }
        response.consumed |= intercepted;
        if let Some(editor) = response.primary_paste
            && let Ok(text) = host
                .clipboard
                .get_primary_text_limited(super::super::clipboard::TEXT_INPUT_LIMIT)
        {
            ui.apply_primary_paste(editor, &text);
        }
        if let Some(press) = stamp.press()
            && press.pointer == PointerId::Mouse
            && let Some(active) = host.drag.track_transfer(id, surface, press, ui)
        {
            let transferable = active.is_transferable();
            event_loop.listen_device_events(DeviceEvents::Always);
            if transferable && id == HostWindowId::PRIMARY && host.dock.is_some() {
                self.retire_dock_pointer(event_loop, (press.device, press.pointer), Some(press));
            }
        }
        self.actions_for_surface_with_press(
            event_loop,
            id,
            surface,
            Some(&event),
            response,
            stamp.press(),
        )
    }

    pub(super) fn actions_for_surface(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        id: HostWindowId,
        surface: SurfaceId,
        event: Option<&InputEvent>,
        response: InputResponse,
    ) -> InputResponse {
        self.actions_for_surface_with_press(event_loop, id, surface, event, response, None)
    }

    fn actions_for_surface_with_press(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        id: HostWindowId,
        surface: SurfaceId,
        event: Option<&InputEvent>,
        mut response: InputResponse,
        press: Option<PhysicalPress>,
    ) -> InputResponse {
        let host = &mut self.session;
        let Some(window) = live_window(&mut host.windows, id) else {
            return InputResponse::default();
        };
        if window.active == Some(surface) {
            return self.actions_with_press(event_loop, id, event, response, press);
        }
        let Some((ui, _)) = host.surfaces.get_mut(&surface) else {
            return InputResponse::default();
        };
        let commands = drain_actions(
            &mut self.app,
            (
                &mut host.clipboard,
                &mut host.on_action,
                &mut host.rendering.uploads,
            ),
            (id, surface),
            ui,
            event,
            &mut response,
            &mut host.text,
        );
        // Revalidate the window's native target after callbacks, even when a
        // non-focused pane produced the edit.
        let active_ui = window
            .active
            .and_then(|surface| host.surfaces.get_mut(&surface).map(|(ui, _)| ui.as_mut()));
        window.validate_ime_session(active_ui);
        let (ui, _) = host.surfaces.get(&surface).expect("input surface retained");
        window.apply_input_effects(&ui.tree, ui.cursor_with_app(surface, &self.app), false);
        self.commands(event_loop, commands);
        response
    }

    pub(super) fn sync_window_input(&mut self, event_loop: &dyn ActiveEventLoop, id: HostWindowId) {
        let dragging = self.session.drag.attached_to(id);
        let Some((window, _, ui, _)) = self.session.active_mut(id) else {
            return;
        };
        let focused = window.has_focus();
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

    pub(super) fn blur_dock_pane(&mut self, event_loop: &dyn ActiveEventLoop, surface: SurfaceId) {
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
        event_loop: &dyn ActiveEventLoop,
        surface: SurfaceId,
    ) {
        self.cancel_dock_scroll(event_loop, Some(surface));
        let id = HostWindowId::PRIMARY;
        let dock = self.session.dock.as_mut().expect("docked window");
        let item = dock.item(surface);
        let captures: Vec<_> = dock
            .captures
            .iter()
            .filter(|(_, capture)| capture.pane.placement.item == item)
            .map(|(&contact, capture)| {
                let press = if capture.owns(PointerButton::Middle) {
                    None
                } else {
                    dock.physical_presses.get(&contact).copied()
                };
                (contact, press)
            })
            .collect();
        let file_leave = dock
            .file_target
            .is_some_and(|(target, _)| target == surface);
        if file_leave {
            dock.file_target = None;
        }
        dock.hovered.retain(|_, hovered| *hovered != item);
        for ((device, pointer), press) in captures {
            self.dispatch_native_sample(
                event_loop,
                id,
                InputEvent::PointerCancel { id: pointer }.into(),
                InputStamp::Pointer(device, press),
            );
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

    pub(super) fn cancel_dock_scroll(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        surface: Option<SurfaceId>,
    ) {
        let dock = self.session.dock.as_mut().expect("docked window");
        let cancelled: Vec<_> = if let Some(item) = surface.map(|surface| dock.item(surface)) {
            dock.scroll.retire(|receiver| {
                matches!(receiver, ScrollReceiver::Pane(capture) if capture.placement.item == item)
            })
        } else {
            dock.scroll
                .sequences
                .drain()
                .map(|(_, stream)| stream)
                .collect()
        };
        self.retire_dock_scroll_streams(event_loop, cancelled, Instant::now());
    }

    fn retire_dock_scroll_streams(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        streams: Vec<DockScrollStream>,
        now: Instant,
    ) {
        let time_ns = self.session.drag.native.time_ns(now);
        if let Some(window) = self.session.windows.get_mut(&HostWindowId::PRIMARY) {
            for stream in &streams {
                window.trackpad.retire_source(stream.source, now);
            }
        }
        for stream in streams {
            self.end_dock_scroll_stream(event_loop, stream, time_ns, false);
        }
    }

    pub(super) fn retire_blocked_scrolls(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        now: Instant,
    ) {
        let host = &mut self.session;
        let modal = host.modal_input_lock();
        let blocked: Vec<_> = host
            .windows
            .keys()
            .copied()
            .filter(|&id| {
                !host.popup_route_is_live(id)
                    || modal.is_some_and(|lock| {
                        lock.blocks_window(id, |id| host.authorized_popup_owner(id))
                    })
            })
            .collect();
        let block_all = blocked.contains(&HostWindowId::PRIMARY);
        let retired = host.dock.as_mut().map_or_else(Vec::new, |dock| {
            let modal_item = modal.and_then(|lock| lock.pane).map(|surface| dock.item(surface));
            dock.scroll.retire(|receiver| {
                block_all || modal_item.is_some_and(|modal| {
                    !matches!(receiver, ScrollReceiver::Pane(capture) if capture.placement.item == modal)
                })
            })
        });
        let time_ns = host.drag.native.time_ns(now);
        for id in blocked {
            let docked = id == HostWindowId::PRIMARY && self.session.dock.is_some();
            let Some(window) = live_window(&mut self.session.windows, id) else {
                continue;
            };
            let sources = window.trackpad.retire(now);
            if !docked && let Some(surface) = window.active {
                for source in sources {
                    let cancel = NativeScroll::cancel(source, time_ns);
                    self.dispatch_surface_with_stamp(
                        event_loop,
                        id,
                        surface,
                        cancel.event().into(),
                        InputStamp::Scroll(cancel),
                    );
                }
            }
        }
        self.retire_dock_scroll_streams(event_loop, retired, now);
    }

    pub(super) fn expire_dock_scroll(&mut self, event_loop: &dyn ActiveEventLoop, now: Instant) {
        let Some(dock) = &mut self.session.dock else {
            return;
        };
        let time_ns = self.session.drag.native.time_ns(now);
        let expired: Vec<_> = dock
            .scroll
            .sequences
            .extract_if(|_, stream| {
                stream
                    .await_until_ns
                    .is_some_and(|deadline| time_ns >= deadline)
            })
            .map(|(_, stream)| stream)
            .collect();
        for stream in expired {
            self.end_dock_scroll_stream(event_loop, stream, time_ns, true);
        }
    }

    fn end_dock_scroll_stream(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        stream: DockScrollStream,
        time_ns: u64,
        finished: bool,
    ) {
        let id = HostWindowId::PRIMARY;
        let source = stream.source;
        if let ScrollReceiver::Pane(capture) = stream.receiver
            && !finished
        {
            let surface = self
                .session
                .dock
                .as_ref()
                .expect("docked window")
                .surface(capture.placement.item);
            let scroll = NativeScroll {
                sample: ScrollSample {
                    source,
                    phase: ScrollPhase::Cancelled,
                    delta: [0.0; 2],
                    point: capture.local,
                    time_ns,
                },
                modifiers: Modifiers::default(),
                state: Some(ScrollSessionState::Direct),
            };
            self.dispatch_surface_with_stamp(
                event_loop,
                id,
                surface,
                scroll.event().into(),
                InputStamp::Scroll(scroll),
            );
        }
    }

    pub(super) fn focus_changed(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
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
                let pressed: Vec<_> = dock
                    .dock_presses
                    .iter()
                    .map(|&contact| (contact, dock.physical_presses.get(&contact).copied()))
                    .collect();
                for ((device, pointer), press) in pressed {
                    self.dispatch_native_pointer(
                        event_loop,
                        id,
                        InputEvent::PointerCancel { id: pointer },
                        device,
                        press,
                    );
                }
                self.cancel_dock_scroll(event_loop, None);
                for surface in surfaces {
                    self.cancel_pane_captures(event_loop, surface);
                }
            }
            self.session.drag.forget_uncaptured_presses(id);
        }
        let dragging = self.session.drag.attached_to(id);
        let Some(window) = live_window(&mut self.session.windows, id) else {
            return;
        };
        window.request_redraw();
        if !focused {
            window.dock_escape = false;
            window.set_dock_cursor(None);
            window.set_modifiers(NativeModifiers::default(), &mut self.session.surfaces);
            window.release_on_blur(Instant::now());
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
    }

    fn modifiers_changed(&mut self, id: HostWindowId, modifiers: NativeModifiers) {
        let host = &mut self.session;
        let Some(window) = live_window(&mut host.windows, id) else {
            return;
        };
        let focused = window.has_focus();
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
            window.request_redraw();
        }
    }

    pub(super) fn dispatch_file_batch(&mut self, event_loop: &dyn ActiveEventLoop) -> bool {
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
                .cursor()
                .and_then(|cursor| window.point(cursor));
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
        event_loop: &dyn ActiveEventLoop,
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
        device: super::super::window::PlatformDevice,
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
                let (pane, local) = frame.surface.pane_hit(position)?;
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
        event_loop: &dyn ActiveEventLoop,
        native: WindowId,
        mut event: WindowEvent,
    ) {
        if matches!(event, WindowEvent::Destroyed) {
            self.dock_window_destroyed(event_loop, native);
            return;
        }
        let Some(&id) = self.session.native.get(&native) else {
            return;
        };
        let now = Instant::now();
        let Some(window) = self
            .session
            .windows
            .get(&id)
            .filter(|window| !window.retiring)
        else {
            return;
        };
        if let Some(pointer) = window.window.pointer_event(&event) {
            self.route_pointer(event_loop, id, pointer, now);
            return;
        }
        if matches!(
            event,
            WindowEvent::KeyboardInput { .. }
                | WindowEvent::Ime(_)
                | WindowEvent::MouseWheel { .. }
                | WindowEvent::PinchGesture { .. }
                | WindowEvent::RotationGesture { .. }
                | WindowEvent::DoubleTapGesture { .. }
                | WindowEvent::PanGesture { .. }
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
                if matches!(event, WindowEvent::Ime(_)) {
                    let host = &mut self.session;
                    if let Some(window) = live_window(&mut host.windows, id) {
                        let ui = window.active.and_then(|surface| {
                            host.surfaces.get_mut(&surface).map(|(ui, _)| ui.as_mut())
                        });
                        window.retire_ime_session(ui);
                    }
                }
                if let WindowEvent::MouseWheel {
                    device_id,
                    delta: MouseScrollDelta::PixelDelta(_),
                    phase,
                    source,
                } = &event
                    && *source != ScrollSource::Wheel
                {
                    self.retire_blocked_scrolls(event_loop, now);
                    let host = &mut self.session;
                    let device = host.drag.native.device(platform_device(*device_id));
                    if let Some(window) = live_window(&mut host.windows, id) {
                        window.trackpad.block_sample(
                            &mut host.drag.native,
                            (device, PointerId::Mouse),
                            scroll_phase(*phase),
                            now,
                        );
                    }
                }
                return;
            }
        }
        self.flush_mouse_motion(event_loop);
        let modal_blocked = self.session.modal_blocks_window(id);
        if matches!(event, WindowEvent::CloseRequested)
            && modal_blocked
            && self.session.window_input_is_live(id)
        {
            return;
        }
        let Some(window) = live_window(&mut self.session.windows, id) else {
            return;
        };
        window.sync_accessibility_geometry(&event);
        if matches!(
            &event,
            WindowEvent::SurfaceResized(_) | WindowEvent::Occluded(_)
        ) {
            self.check_popup_lifetimes = true;
        }
        match event {
            event @ (WindowEvent::DragEntered { .. }
            | WindowEvent::DragPosition { .. }
            | WindowEvent::DragDropped { .. }
            | WindowEvent::DragLeft { .. }
            | WindowEvent::DataTransferReceived { .. }) => {
                if modal_blocked {
                    window.files.leave();
                }
                window
                    .window
                    .file_drag_event(event_loop, &mut window.files, event, !modal_blocked);
            }
            WindowEvent::RedrawRequested => {
                self.dispatch_interrupted_by_redraw = true;
                if let Err(error) = self.redraw(event_loop, id)
                    && !self.session.gpu_is_lost()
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
            WindowEvent::Moved(_) => {
                self.session.record_dock_window_placement(id);
                self.sync_popups(event_loop, id);
            }
            WindowEvent::SurfaceResized(size) => {
                let limit = self.session.max_surface_extent();
                if let Some(window) = live_window(&mut self.session.windows, id) {
                    window.resize(size, limit);
                }
                if size.width != 0 && size.height != 0 {
                    self.session.record_dock_window_placement(id);
                    self.sync_environment(id, None, false);
                }
            }
            WindowEvent::ScaleFactorChanged {
                scale_factor,
                surface_size_writer,
            } => {
                let limit = self.session.max_surface_extent();
                if let Some(window) = live_window(&mut self.session.windows, id) {
                    let previous_dpi = window.coordinates.dpi();
                    window.scale_factor_changed(scale_factor, surface_size_writer, limit);
                    if window.coordinates.dpi() != previous_dpi {
                        self.cancel_scaled_pointer_sequences(event_loop, id);
                    }
                }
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
                    window.request_redraw();
                }
            }
            WindowEvent::CloseRequested if window.popup.is_some() => {
                self.close_popup_at(event_loop, id);
            }
            WindowEvent::CloseRequested => self.request_close(event_loop, id),
            WindowEvent::Focused(focused) => {
                window.set_focused(focused);
                if focused {
                    self.sync_environment(id, None, true);
                }
                self.focus_changed(event_loop, id, focused);
            }
            WindowEvent::MouseWheel {
                device_id,
                delta,
                phase,
                source,
            } => {
                let device_id = platform_device(device_id);
                let device = self.session.drag.native.device(device_id);
                let cursor = self.session.drag.native.cursor(id, device).position;
                let modifiers = input_modifiers(window.modifiers);
                let mapping = window.input_mapping();
                #[cfg(target_os = "windows")]
                let fractional = matches!(delta, MouseScrollDelta::LineDelta(x, y)
                    if (x.fract() != 0.0 || y.fract() != 0.0) && !modifiers.ctrl);
                #[cfg(target_os = "windows")]
                if !fractional {
                    window.fractional_wheel.clear(device_id);
                }
                let Some(phase) = wheel_phase(delta, phase, source, mapping, modifiers) else {
                    return;
                };
                let point = match cursor {
                    Some(cursor) if id == HostWindowId::PRIMARY && self.session.dock.is_some() => {
                        Some(mapping.logical_point([cursor.x as f32, cursor.y as f32]))
                    }
                    Some(cursor) => window.point(cursor),
                    None => {
                        let [width, height] = mapping.logical_size();
                        Some([width * 0.5, height * 0.5])
                    }
                };
                #[cfg(target_os = "windows")]
                if fractional
                    && let Some(point) = point
                    && let Mouse::Wheel(delta, _) = phase
                    && self.swallow_fractional_wheel(id, device_id, delta, point)
                {
                    return;
                }
                let (phase, point) = match (point, phase) {
                    (Some(point), phase) => (phase, point),
                    (
                        None,
                        Mouse::TrackpadScroll(
                            _,
                            modifiers,
                            phase @ (ScrollPhase::Ended | ScrollPhase::Cancelled),
                        ),
                    ) => (
                        Mouse::TrackpadScroll([0.0; 2], modifiers, phase),
                        [f32::NAN; 2],
                    ),
                    _ => return,
                };
                let motion = match source {
                    ScrollSource::Momentum => ScrollMotion::Momentum,
                    ScrollSource::Finger if cfg!(target_os = "macos") => {
                        ScrollMotion::FingerWithMomentum
                    }
                    ScrollSource::Unknown if cfg!(target_os = "macos") => {
                        ScrollMotion::InferMomentum
                    }
                    _ => ScrollMotion::Direct,
                };
                self.route_scroll(event_loop, id, device, (phase, motion), point, now);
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
            WindowEvent::Ime(Ime::DeleteSurrounding {
                before_bytes,
                after_bytes,
            }) => {
                if let Some(surface) = window.active
                    && let Some((ui, _)) = self.session.surfaces.get_mut(&surface)
                {
                    match ui.flush_mounts_with_app(surface, &mut self.session.text, &mut self.app) {
                        Ok(())
                            if window.delete_ime_surrounding(
                                surface,
                                ui,
                                before_bytes,
                                after_bytes,
                            ) =>
                        {
                            self.actions_for_surface(
                                event_loop,
                                id,
                                surface,
                                None,
                                InputResponse::default(),
                            );
                        }
                        Ok(()) => {}
                        Err(error) => self.app.on_error(id, &error.to_string()),
                    }
                }
            }
            WindowEvent::Ime(ime) => {
                let consumes_key = native_ime_consumes_terminating_key(std::env::consts::OS, &ime);
                if let Some(surface) = window.active
                    && let Some((ui, _)) = self.session.surfaces.get_mut(&surface)
                    && let Some((event, stamp)) = window.ime_event(surface, ui, ime)
                {
                    let response = self.dispatch_to(
                        event_loop,
                        id,
                        None,
                        event.into(),
                        InputStamp::Ime(stamp),
                    );
                    if consumes_key
                        && !response.suppressed
                        && let Some((window, active, ui, _)) = self.session.active_mut(id)
                        && active == surface
                        && window.matches_ime_owner(stamp, ui)
                    {
                        ui.tree.finish_ime_key_sequence(ui.root);
                    }
                }
            }
            _ => {}
        }
    }

    fn route_pointer(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        id: HostWindowId,
        pointer: PlatformPointer,
        now: Instant,
    ) {
        let (raw_device, sample) = match pointer {
            PlatformPointer::Mouse(device, sample) => (device, sample),
            PlatformPointer::Touch(mut touch) => {
                self.flush_mouse_motion(event_loop);
                if self.session.modal_blocks_window(id) && !modal_touch_cleanup(&mut touch) {
                    return;
                }
                let Some(window) = live_window(&mut self.session.windows, id) else {
                    return;
                };
                let native = &mut self.session.drag.native;
                let device = native.device(touch.device_id);
                let mapping = window.input_mapping();
                if let Some((event, press)) =
                    native_touch_input(&mut window.touches, native, device, mapping, touch, now)
                {
                    self.dispatch_native_pointer(event_loop, id, event, device, Some(press));
                }
                return;
            }
        };
        let native = &mut self.session.drag.native;
        let device = native.device(raw_device);
        let Some(window) = live_window(&mut self.session.windows, id) else {
            return;
        };
        if window.touches.native_mouse_origin(raw_device, sample, now) == InputOrigin::TouchEmulated
        {
            return;
        }
        let movement = match sample {
            MouseSample::Moved { position, .. } => Some(position),
            _ => None,
        };
        let retracts = movement.is_some_and(|position| {
            self.session.driver.mouse_motion.cursor_retracts(
                native
                    .primary_press(device)
                    .filter(|press| press.window == id)
                    .and_then(|press| press.position),
                native.cursor(id, device).position,
                position,
            )
        });
        if self
            .session
            .driver
            .mouse_motion
            .precedes_window_event(id, movement.map(|_| device))
            || retracts
        {
            self.flush_mouse_motion(event_loop);
        }
        if let MouseSample::Button {
            button, pressed, ..
        } = sample
            && self.session.modal_blocks_window(id)
        {
            if !pressed
                && let Some(press) =
                    self.session
                        .drag
                        .native
                        .end_press(device, PointerId::Mouse, button)
                && !self.finish_native_dock_release(event_loop, press)
            {
                self.cancel_native_press(event_loop, press);
            }
            return;
        }
        let Some(window) = live_window(&mut self.session.windows, id) else {
            return;
        };
        match sample {
            MouseSample::Moved { position } => {
                if window.lock == LockOwner::FretWidget
                    && window.continuous_grab.uses_cursor_motion()
                {
                    let press = self
                        .session
                        .drag
                        .native
                        .primary_press(device)
                        .filter(|press| press.window == id)
                        .map(|press| press.id);
                    if window.scrub_press.is_some_and(|held| Some(held) != press) {
                        return;
                    }
                    let bounds = window.coordinates.pixels.map(f64::from);
                    window.continuous_grab.update_bounds(bounds);
                    let delta = window
                        .continuous_grab
                        .on_cursor_moved(position.into(), |point| {
                            window.window.warp_cursor(PhysicalPosition::from(point))
                        });
                    let origin = window
                        .continuous_grab
                        .origin()
                        .map(|p| PhysicalPosition::new(p[0], p[1]))
                        .or(self.session.drag.native.cursor(id, device).position);
                    if let Some(delta) = delta
                        && let Some(movement) = locked_physical_motion(
                            LockOwner::FretWidget,
                            origin,
                            window.input_mapping(),
                            window.scrub_mapping,
                            delta,
                        )
                    {
                        self.dispatch_native_pointer(event_loop, id, movement, device, press);
                    }
                    return;
                }
                window.cursor_outside = false;
                let mapping = window.input_mapping();
                window.trackpad.cursor_moved(device, position, mapping);
                self.session.drag.native.note_cursor(id, device);
                let cursor = self.session.drag.native.cursor_mut(id, device);
                cursor.outside = false;
                self.session.driver.mouse_motion.cursor_moved(
                    id,
                    device,
                    window.lock,
                    &mut cursor.position,
                    position,
                );
                window.cursor = Some(position);
            }
            MouseSample::Left => {
                self.session.drag.native.cursor_mut(id, device).outside = true;
                if window.lock != LockOwner::None {
                    return;
                }
                window.cursor_outside = true;
                let dragging = self.session.drag.attached_to(id);
                let contact = (device, PointerId::Mouse);
                let dock_drag = id == HostWindowId::PRIMARY
                    && self.session.dock.as_ref().is_some_and(|dock| {
                        dock.dock_presses.contains(&contact) && dock.has_active_manipulation()
                    });
                let cancel_dock = dock_drag
                    && !super::super::window::supports_desktop_hit(window.window.as_ref());
                let preserve_cursor = dock_drag && !cancel_dock;
                if !preserve_cursor
                    && (dragging
                        || window
                            .active
                            .and_then(|surface| self.session.surfaces.get(&surface))
                            .is_none_or(|(ui, _)| {
                                ui.tree
                                    .pointer_capture_for_device(device, PointerId::Mouse)
                                    .is_none()
                            }))
                    && !self.session.dock.as_ref().is_some_and(|dock| {
                        id == HostWindowId::PRIMARY && dock.captures.contains_key(&contact)
                    })
                {
                    window.cursor = None;
                }
                // A continuing native tail must retain its device's sequence.
                // Cursor leave by itself does not mean that another device scrolled.
                if cancel_dock {
                    self.cancel_dock_mouse(event_loop, id, device);
                }
                self.dispatch_native_pointer(
                    event_loop,
                    id,
                    InputEvent::PointerLeave {
                        id: PointerId::Mouse,
                    },
                    device,
                    self.session
                        .drag
                        .native
                        .primary_press(device)
                        .map(|press| press.id),
                );
                self.leave_drag_device(event_loop, id, device);
            }
            MouseSample::Button {
                position,
                button,
                pressed,
            } => {
                if !pressed
                    && button == PointerButton::Primary
                    && self.session.drag.native.primary_press(device).is_none()
                {
                    return;
                }
                if window.lock == LockOwner::None {
                    window.cursor = Some(position);
                    self.session.drag.native.note_cursor(id, device);
                    let cursor = self.session.drag.native.cursor_mut(id, device);
                    cursor.position = Some(position);
                    cursor.outside = window.point(position).is_none();
                }
                if pressed {
                    window.trackpad.interrupt_device(device);
                }
                let input = if pressed {
                    Mouse::Down(button)
                } else {
                    Mouse::Up(button)
                };
                self.mouse(event_loop, id, device, input);
            }
        }
    }

    pub(super) fn route_key(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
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
                self.cancel_window_drags(event_loop, id);
            }
            if id == HostWindowId::PRIMARY
                && self.session.dock_modal_pane().is_none()
                && self.handle_dock_popup_key(event_loop, &event)
            {
                return consumed;
            }
            let response = self.dispatch(event_loop, id, event.clone());
            if !response.consumed
                && id == HostWindowId::PRIMARY
                && self.session.dock_modal_pane().is_none()
                && self.handle_dock_tab_cycle_key(event_loop, &event)
            {
                return consumed;
            }
            response
        });
    }

    fn handle_dock_popup_key(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        event: &InputEvent,
    ) -> bool {
        let InputEvent::KeyDown { stroke, .. } = event else {
            return false;
        };
        let Some(dock) = self.session.dock.as_mut() else {
            return false;
        };
        if !dock.chrome.has_open_popup() {
            return false;
        }
        let Some((tabs_node, members)) = dock
            .presented
            .as_ref()
            .and_then(|frame| frame.surface.popup())
            .map(|popup| (popup.tabs_node, popup.members.clone()))
        else {
            return false;
        };
        if members.is_empty() {
            return false;
        }
        let current_idx = dock
            .popup_highlight
            .and_then(|key| members.iter().position(|member| member.key == key))
            .or_else(|| members.iter().position(|member| member.selected))
            .unwrap_or(0);
        match stroke.key {
            fret_core::KeyCode::Arrow(fret_core::NavDirection::Down) => {
                let next = (current_idx + 1) % members.len();
                dock.popup_highlight = Some(members[next].key);
                let _ = dock.dock.select_tab(tabs_node, members[next].key);
                if let Some(strip) = dock
                    .presented
                    .as_ref()
                    .and_then(|frame| frame.surface.strip(tabs_node))
                {
                    dock.chrome
                        .ensure_tab_visible(tabs_node, members[next].key, strip);
                }
                self.request_dock_redraw();
                true
            }
            fret_core::KeyCode::Arrow(fret_core::NavDirection::Up) => {
                let prev = (current_idx + members.len() - 1) % members.len();
                dock.popup_highlight = Some(members[prev].key);
                let _ = dock.dock.select_tab(tabs_node, members[prev].key);
                if let Some(strip) = dock
                    .presented
                    .as_ref()
                    .and_then(|frame| frame.surface.strip(tabs_node))
                {
                    dock.chrome
                        .ensure_tab_visible(tabs_node, members[prev].key, strip);
                }
                self.request_dock_redraw();
                true
            }
            fret_core::KeyCode::Home => {
                let key = members[0].key;
                dock.popup_highlight = Some(key);
                let _ = dock.dock.select_tab(tabs_node, key);
                if let Some(strip) = dock
                    .presented
                    .as_ref()
                    .and_then(|frame| frame.surface.strip(tabs_node))
                {
                    dock.chrome.ensure_tab_visible(tabs_node, key, strip);
                }
                self.request_dock_redraw();
                true
            }
            fret_core::KeyCode::End => {
                let key = members[members.len() - 1].key;
                dock.popup_highlight = Some(key);
                let _ = dock.dock.select_tab(tabs_node, key);
                if let Some(strip) = dock
                    .presented
                    .as_ref()
                    .and_then(|frame| frame.surface.strip(tabs_node))
                {
                    dock.chrome.ensure_tab_visible(tabs_node, key, strip);
                }
                self.request_dock_redraw();
                true
            }
            fret_core::KeyCode::Enter
            | fret_core::KeyCode::NumpadEnter
            | fret_core::KeyCode::Space => {
                let key = members[current_idx].key;
                let _ = dock.dock.select_tab(tabs_node, key);
                if let Some(strip) = dock
                    .presented
                    .as_ref()
                    .and_then(|frame| frame.surface.strip(tabs_node))
                {
                    dock.chrome.ensure_tab_visible(tabs_node, key, strip);
                }
                dock.chrome.close_popup();
                dock.popup_highlight = None;
                self.finish_dock_tab_activation(event_loop, key);
                true
            }
            fret_core::KeyCode::Escape => {
                dock.chrome.close_popup();
                dock.popup_highlight = None;
                self.request_dock_redraw();
                true
            }
            _ => false,
        }
    }

    fn handle_dock_tab_cycle_key(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        event: &InputEvent,
    ) -> bool {
        let InputEvent::KeyDown { stroke, .. } = event else {
            return false;
        };
        let mods = stroke.modifiers;
        if !mods.ctrl || mods.alt || mods.meta {
            return false;
        }
        let step: isize = match stroke.key {
            fret_core::KeyCode::Tab => {
                if mods.shift {
                    -1
                } else {
                    1
                }
            }
            fret_core::KeyCode::PageDown if !mods.shift => 1,
            fret_core::KeyCode::PageUp if !mods.shift => -1,
            _ => return false,
        };
        let active_surface = self
            .session
            .windows
            .get(&HostWindowId::PRIMARY)
            .and_then(|window| window.active);
        let Some(dock) = self.session.dock.as_mut() else {
            return false;
        };
        let Some(frame) = dock.presented.as_ref() else {
            return false;
        };
        let active_item = active_surface.and_then(|surface| dock.bound_item(surface));
        let tabs = active_item
            .and_then(|item| {
                let target_key = dockspace::TabKey::Item(item);
                frame
                    .surface
                    .layout()
                    .all_tabs()
                    .find(|group| group.members.iter().any(|member| member.key == target_key))
            })
            .or_else(|| frame.surface.layout().all_tabs().next());
        let Some(group) = tabs else {
            return false;
        };
        if group.members.len() < 2 {
            return false;
        }
        let tabs_node = group.node;
        let current = group
            .members
            .iter()
            .position(|member| member.selected)
            .unwrap_or(0);
        let len = group.members.len() as isize;
        let next = (current as isize + step).rem_euclid(len) as usize;
        let next_key = group.members[next].key;
        if dock.dock.select_tab(tabs_node, next_key).is_err() {
            return false;
        }
        if let Some(strip) = frame.surface.strip(tabs_node) {
            dock.chrome.ensure_tab_visible(tabs_node, next_key, strip);
        }
        self.finish_dock_tab_activation(event_loop, next_key);
        true
    }

    pub(super) fn finish_dock_tab_activation(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        key: dockspace::TabKey,
    ) {
        let dock = self.session.dock.as_mut().expect("docked window");
        dock.pending_focus = key.item();
        dock.pending_reveal = key.item();
        let effects = dock.dock.drain_effects();
        self.run_dock_effects(event_loop, effects);
        if let Some(surface) = self
            .session
            .dock
            .as_ref()
            .and_then(|dock| dock.presented_focus_request())
        {
            let previous = self.session.active_document_context();
            self.change_dock_focus(event_loop, Some(surface));
            self.publish_document_change(previous);
        }
        self.request_dock_redraw();
    }

    pub(super) fn route_device_event(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        device_id: Option<DeviceId>,
        event: DeviceEvent,
    ) {
        let raw_device = self.session.drag.native.device(platform_device(device_id));
        let device = resolve_raw_mouse_device(
            &self.session.drag.native,
            self.session.dock.as_ref().map(|dock| &dock.dock_presses),
            raw_device,
        );
        if let DeviceEvent::Button { button, state } = event {
            self.flush_mouse_motion(event_loop);
            // A native window can receive the same release later in this event batch.
            if button == PRIMARY_DEVICE_BUTTON && state == ElementState::Released {
                self.session.drag.native.note_primary_release(device);
            }
            return;
        }
        let DeviceEvent::PointerMotion { delta: (x, y) } = event else {
            return;
        };
        let Some((mut id, mut owner)) = self.locked_window() else {
            if let Some(dock) = &mut self.session.dock
                && dock.dock_presses.contains(&(device, PointerId::Mouse))
                && self
                    .session
                    .drag
                    .native
                    .cursor(HostWindowId::PRIMARY, device)
                    .outside
            {
                dock.native.moved_device = Some(device);
            }
            return;
        };
        if self
            .session
            .driver
            .mouse_motion
            .precedes_window_event(id, Some(device))
        {
            self.flush_mouse_motion(event_loop);
            let Some(target) = self.locked_window() else {
                return;
            };
            (id, owner) = target;
        }
        let delta = if owner == LockOwner::FretWidget {
            let Some(delta) = self.session.windows[&id]
                .continuous_grab
                .on_device_motion([x, y])
            else {
                return;
            };
            delta
        } else {
            [x, y]
        };
        self.session
            .driver
            .mouse_motion
            .push(id, device, owner, delta);
    }

    fn route_scroll(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        id: HostWindowId,
        device: InputDeviceId,
        (phase, motion): (Mouse, ScrollMotion),
        point: [f32; 2],
        now: Instant,
    ) {
        self.retire_blocked_scrolls(event_loop, now);
        let host = &mut self.session;
        let native = &mut host.drag.native;
        let key = (device, PointerId::Mouse);
        let Some(window) = live_window(&mut host.windows, id) else {
            return;
        };
        let dock = host.dock.as_ref().filter(|_| id == HostWindowId::PRIMARY);
        let previous_source = window.trackpad.source(key);
        let current_surface = if let Some(dock) = dock {
            dock.mouse_pane_hit(point).map(|(surface, _)| surface)
        } else {
            window.active
        };
        let owner_surface = if matches!(phase, Mouse::TrackpadScroll(.., ScrollPhase::Ended))
            && let Some(dock) = dock
        {
            dock.scroll
                .ended_surface(key, current_surface, |item| dock.surface(item))
        } else {
            current_surface
        };
        let surfaces = &host.surfaces;
        let scroll = window.trackpad.sample(
            native,
            key,
            phase,
            point,
            owner_surface,
            now,
            motion,
            |surface| {
                surface
                    .and_then(|surface| surfaces.get(&surface))
                    .is_some_and(|(ui, _)| {
                        previous_source.is_some_and(|source| {
                            ui.tree.scroll_session_state(ui.root, source)
                                == Some(ScrollSessionState::RetiredTail)
                        })
                    })
            },
        );
        let non_dock = dock.is_none();
        if let Some(scroll) = scroll {
            if non_dock
                && scroll.sample.phase == ScrollPhase::Started
                && let Some(source) = previous_source
                && let Some(surface) = owner_surface
            {
                let cancel = NativeScroll::cancel(source, scroll.sample.time_ns);
                self.dispatch_surface_with_stamp(
                    event_loop,
                    id,
                    surface,
                    cancel.event().into(),
                    InputStamp::Scroll(cancel),
                );
            }
            self.dispatch_native_sample(
                event_loop,
                id,
                scroll.event().into(),
                InputStamp::Scroll(scroll),
            );
        }
    }

    pub(super) fn flush_native_releases(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        now: Instant,
    ) -> RawReleaseWait {
        for press in self.session.drag.native.take_releases() {
            if !self
                .pending_raw_releases
                .iter()
                .any(|entry| entry.press.id == press.id)
            {
                self.pending_raw_releases.push(PendingRawRelease {
                    press,
                    observed_at: now,
                    deferred_after_redraw: false,
                });
            }
        }
        let interrupted_by_redraw = std::mem::take(&mut self.dispatch_interrupted_by_redraw);
        if self.pending_raw_releases.is_empty() {
            return RawReleaseWait::None;
        }
        let pending = std::mem::take(&mut self.pending_raw_releases);
        let mut ready = Vec::new();
        let mut retained = Vec::new();
        let mut wait = RawReleaseWait::None;
        for mut entry in pending {
            let still_active = self
                .session
                .drag
                .native
                .primary_press(entry.press.id.device)
                .is_some_and(|active| active.id == entry.press.id);
            if !still_active {
                continue;
            }
            let window_can_deliver_release = !self.session.modal_blocks_window(entry.press.window)
                && self
                    .session
                    .windows
                    .get(&entry.press.window)
                    .is_some_and(|window| {
                        !window.retiring
                            && window.has_focus()
                            && !window.cursor_outside
                            && !self
                                .session
                                .drag
                                .native
                                .cursor(entry.press.window, entry.press.id.device)
                                .outside
                    });
            match decide_raw_release(
                &mut entry,
                now,
                interrupted_by_redraw,
                window_can_deliver_release,
            ) {
                RawReleaseDecision::ReconcileNow => ready.push(entry.press),
                RawReleaseDecision::Defer(next_wait) => {
                    retained.push(entry);
                    wait = wait.combine(next_wait);
                }
            }
        }
        self.pending_raw_releases = retained;
        for released in ready {
            let Some(released) = self.session.drag.native.reconcile_release(released) else {
                continue;
            };
            if self.finish_native_dock_release(event_loop, released) {
                continue;
            }
            let hit = self
                .session
                .drag
                .for_press(released.id)
                .and_then(|drag| self.session.transfer_hit(drag.window, released.id.device));
            if !self.release_drag(event_loop, released.id, released.window, hit) {
                self.cancel_native_press(event_loop, released);
            }
        }
        wait
    }

    pub(super) fn flush_dock_desktop_motion(&mut self, event_loop: &dyn ActiveEventLoop) {
        let Some(device) = self
            .session
            .dock
            .as_mut()
            .and_then(|dock| dock.native.moved_device.take())
        else {
            return;
        };
        let id = HostWindowId::PRIMARY;
        let Some(press) = self
            .session
            .drag
            .native
            .primary_press(device)
            .filter(|press| press.window == id)
        else {
            return;
        };
        self.dispatch_native_pointer(
            event_loop,
            id,
            Mouse::Move([0.0, 0.0]).at(PointerId::Mouse, [f32::NAN; 2]),
            device,
            Some(press.id),
        );
    }

    pub(super) fn finish_native_dock_release(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        press: super::super::input::NativePress,
    ) -> bool {
        let id = HostWindowId::PRIMARY;
        let contact = (press.id.device, press.id.pointer);
        if press.window != id
            || !self.session.dock.as_ref().is_some_and(|dock| {
                dock.dock_presses.contains(&contact)
                    && dock.physical_presses.get(&contact) == Some(&press.id)
                    && dock.dock.is_dragging()
            })
            || self.session.modal_blocks_window(id)
        {
            return false;
        }
        self.dispatch_native_pointer(
            event_loop,
            id,
            Mouse::Up(press.id.button).at(press.id.pointer, [f32::NAN; 2]),
            press.id.device,
            Some(press.id),
        );
        true
    }

    pub(super) fn cancel_native_press(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        press: super::super::input::NativePress,
    ) {
        if self.session.drag.for_press(press.id).is_some() {
            self.cancel_drag_press(event_loop, press.id);
        } else {
            self.dispatch_native_pointer(
                event_loop,
                press.window,
                InputEvent::PointerCancel {
                    id: press.id.pointer,
                },
                press.id.device,
                Some(press.id),
            );
        }
    }

    fn cancel_scaled_pointer_sequences(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        id: HostWindowId,
    ) {
        self.cancel_window_drags(event_loop, id);
        if id == HostWindowId::PRIMARY
            && self
                .session
                .dock
                .as_ref()
                .is_some_and(|dock| dock.has_active_manipulation())
        {
            self.cancel_dock_pointer(event_loop, id);
        }
        let Some(window) = live_window(&mut self.session.windows, id) else {
            return;
        };
        let presses = retire_window_presses(id, &mut self.session.drag.native, &mut window.touches);
        for press in presses {
            self.dispatch_native_pointer(
                event_loop,
                id,
                InputEvent::PointerCancel { id: press.pointer },
                press.device,
                Some(press),
            );
        }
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
        let environment = HostEnvironment::native(window.window.as_ref(), theme, cached);
        if window
            .environment
            .refresh(environment, window.options.theme)
        {
            window.extracted = None;
            window.request_redraw();
        }
        if let Some((surface, ui)) = window.active_surface(&mut self.session.surfaces) {
            let mut input = window.frame_input(ui, 0.0);
            window.sync_surface_environment(surface, ui, &mut self.app, &mut input);
        }
    }
}
