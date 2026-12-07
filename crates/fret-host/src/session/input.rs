use std::collections::HashMap;
use std::iter::successors;
use std::time::{Duration, Instant};

use fret_core::input::{
    InputDeviceId, PhysicalSequenceId, PointerPhase as Mouse, PointerSequenceKey, ScrollPhase,
    ScrollSample, ScrollSessionState, ScrollSourceId,
};
use fret_core::layout::LayoutPass;
use fret_core::{
    ClipboardIntent, CursorIcon, InputEvent, InputOrigin, InputResponse, InputSample, Modifiers,
    PointerButton, PointerId,
};
use fret_data::frame::SurfaceFrameInput;
use winit::dpi::PhysicalPosition;
use winit::event::{DeviceId, ElementState, Ime, MouseButton, Touch, TouchPhase, WindowEvent};
use winit::keyboard::{Key, NamedKey};
use winit::window::CursorIcon as WinitCursor;

#[cfg(test)]
use super::SurfaceCoordinates;
use super::{HostApp, HostError, HostedSurface};
use crate::{HostWindowId, SurfaceId, accessors};

accessors! {
    pub(super) fn cursor_icon(icon: CursorIcon) -> Option<WinitCursor> = Some(match icon {
        CursorIcon::None => return None,
        CursorIcon::Default => WinitCursor::Default, CursorIcon::Pointer => WinitCursor::Pointer,
        CursorIcon::Text => WinitCursor::Text, CursorIcon::Crosshair => WinitCursor::Crosshair,
        CursorIcon::Grab => WinitCursor::Grab, CursorIcon::Grabbing => WinitCursor::Grabbing,
        CursorIcon::EwResize => WinitCursor::EwResize, CursorIcon::NsResize => WinitCursor::NsResize,
        CursorIcon::NeswResize => WinitCursor::NeswResize, CursorIcon::NwseResize => WinitCursor::NwseResize,
        CursorIcon::ColResize => WinitCursor::ColResize, CursorIcon::RowResize => WinitCursor::RowResize,
        CursorIcon::Move => WinitCursor::Move, CursorIcon::NotAllowed => WinitCursor::NotAllowed,
        CursorIcon::Wait => WinitCursor::Wait, CursorIcon::Progress => WinitCursor::Progress,
        CursorIcon::Help => WinitCursor::Help, CursorIcon::Copy => WinitCursor::Copy,
        CursorIcon::ZoomIn => WinitCursor::ZoomIn, CursorIcon::ZoomOut => WinitCursor::ZoomOut,
        CursorIcon::Cell => WinitCursor::Cell, CursorIcon::Alias => WinitCursor::Alias,
        CursorIcon::NoDrop => WinitCursor::NoDrop, CursorIcon::ContextMenu => WinitCursor::ContextMenu,
        CursorIcon::AllScroll => WinitCursor::AllScroll,
        CursorIcon::NwResize => WinitCursor::NwResize, CursorIcon::NeResize => WinitCursor::NeResize,
        CursorIcon::SwResize => WinitCursor::SwResize, CursorIcon::SeResize => WinitCursor::SeResize,
        CursorIcon::NResize => WinitCursor::NResize, CursorIcon::SResize => WinitCursor::SResize,
        CursorIcon::EResize => WinitCursor::EResize, CursorIcon::WResize => WinitCursor::WResize,
    });
    pub(super) fn mouse_button(button: MouseButton, state: ElementState) -> Mouse = {
        let button = match button {
            MouseButton::Left => PointerButton::Primary, MouseButton::Right => PointerButton::Secondary,
            MouseButton::Middle => PointerButton::Middle, MouseButton::Back => PointerButton::Other(4),
            MouseButton::Forward => PointerButton::Other(5), MouseButton::Other(key) => PointerButton::Other(key),
        };
        if state == ElementState::Pressed { Mouse::Down(button) } else { Mouse::Up(button) }
    };
    pub(super) fn ime_input(ime: Ime) -> Option<InputEvent> = Some(match ime {
        Ime::Preedit(text, range) => {
            let units = |byte| text.get(..byte).map(|text| text.encode_utf16().count());
            let selection_utf16 = range.and_then(|(a, b)| Some(fret_core::Utf16Range::new(units(a)?, units(b)?)));
            InputEvent::ImePreedit { text: text.into(), selection_utf16 }
        }
        Ime::Commit(text) => InputEvent::TextCommit(text.into()),
        Ime::Enabled | Ime::Disabled => return None,
    });
}

pub(super) fn native_ime_consumes_terminating_key(os: &str, change: &Ime) -> bool {
    os == "macos" && matches!(change, Ime::Commit(_) | Ime::Disabled)
}

pub(super) fn native_ime_process_key(key: &Key) -> bool {
    matches!(key, Key::Named(NamedKey::Process))
}

pub(super) const MOMENTUM_HANDOFF_WINDOW: Duration = Duration::from_millis(120);

pub(super) type PhysicalPress = PointerSequenceKey;

#[derive(Debug, Clone, Copy)]
pub(super) struct NativePress {
    pub(super) id: PhysicalPress,
    pub(super) window: HostWindowId,
    pub(super) position: Option<PhysicalPosition<f64>>,
}

#[derive(Default)]
pub(in crate::session) struct NativeInput {
    devices: HashMap<DeviceId, InputDeviceId>,
    presses: HashMap<(InputDeviceId, PointerId, PointerButton), NativePress>,
    cursors: HashMap<(HostWindowId, InputDeviceId), NativeCursor>,
    cursor_windows: HashMap<InputDeviceId, HostWindowId>,
    last_cursor: Option<(HostWindowId, InputDeviceId)>,
    releases: Vec<NativePress>,
    serial: u64,
    epoch: Option<Instant>,
}

#[derive(Clone, Copy, Default)]
pub(super) struct NativeCursor {
    pub(super) position: Option<PhysicalPosition<f64>>,
    pub(super) outside: bool,
}

impl NativeInput {
    pub(super) fn device(&mut self, device: DeviceId) -> InputDeviceId {
        let index = self.devices.len() as u64 + 1;
        *self.devices.entry(device).or_insert(InputDeviceId(index))
    }

    pub(super) fn sequence(&mut self) -> PhysicalSequenceId {
        self.serial += 1;
        PhysicalSequenceId(self.serial)
    }

    pub(super) fn time_ns(&mut self, now: Instant) -> u64 {
        let epoch = *self.epoch.get_or_insert(now);
        u64::try_from(now.saturating_duration_since(epoch).as_nanos()).unwrap_or(u64::MAX)
    }

    pub(super) fn instant_at(&self, time_ns: u64) -> Option<Instant> {
        self.epoch?.checked_add(Duration::from_nanos(time_ns))
    }

    pub(super) fn begin_press(
        &mut self,
        device: InputDeviceId,
        pointer: PointerId,
        button: PointerButton,
        window: HostWindowId,
    ) -> NativePress {
        let id = PhysicalPress {
            device,
            pointer,
            button,
            sequence: self.sequence(),
        };
        let cursor = self.cursor(window, device);
        let press = NativePress {
            id,
            window,
            position: cursor.position.filter(|_| !cursor.outside),
        };
        self.presses.insert((device, pointer, button), press);
        press
    }

    pub(super) fn primary_press(&self, device: InputDeviceId) -> Option<NativePress> {
        self.press(device, PointerId::Mouse, PointerButton::Primary)
    }

    pub(super) fn press(
        &self,
        device: InputDeviceId,
        pointer: PointerId,
        button: PointerButton,
    ) -> Option<NativePress> {
        self.presses.get(&(device, pointer, button)).copied()
    }

    pub(super) fn end_press(
        &mut self,
        device: InputDeviceId,
        pointer: PointerId,
        button: PointerButton,
    ) -> Option<NativePress> {
        self.presses.remove(&(device, pointer, button))
    }

    pub(super) fn note_primary_release(&mut self, device: InputDeviceId) {
        if let Some(press) = self.primary_press(device)
            && !self.releases.iter().any(|pending| pending.id == press.id)
        {
            self.releases.push(press);
        }
    }

    pub(super) fn take_releases(&mut self) -> Vec<NativePress> {
        std::mem::take(&mut self.releases)
    }

    /// A native window release or a subsequent press can supersede a raw release.
    pub(super) fn reconcile_release(&mut self, released: NativePress) -> Option<NativePress> {
        let press = released.id;
        let key = (press.device, press.pointer, press.button);
        if self.presses.get(&key)?.id != press {
            return None;
        }
        self.presses.remove(&key)
    }

    pub(super) fn forget_window(&mut self, window: HostWindowId) {
        self.presses.retain(|_, press| press.window != window);
        self.releases.retain(|press| press.window != window);
        self.cursors.retain(|&(id, _), _| id != window);
        self.cursor_windows.retain(|_, id| *id != window);
        if self.last_cursor.is_some_and(|(id, _)| id == window) {
            self.last_cursor = None;
        }
    }

    pub(super) fn forget_uncaptured_presses(
        &mut self,
        window: HostWindowId,
        retained: impl Fn(PhysicalPress) -> bool,
    ) {
        self.presses
            .retain(|_, press| press.window != window || retained(press.id));
    }

    pub(super) fn cursor(&self, window: HostWindowId, device: InputDeviceId) -> NativeCursor {
        self.cursors
            .get(&(window, device))
            .copied()
            .unwrap_or_default()
    }

    pub(super) fn cursor_mut(
        &mut self,
        window: HostWindowId,
        device: InputDeviceId,
    ) -> &mut NativeCursor {
        self.cursors.entry((window, device)).or_default()
    }

    pub(super) fn note_cursor(&mut self, window: HostWindowId, device: InputDeviceId) {
        self.cursor_windows.insert(device, window);
        self.last_cursor = Some((window, device));
    }

    pub(super) fn has_cursor_from(&self, window: HostWindowId, device: InputDeviceId) -> bool {
        self.last_cursor == Some((window, device))
    }

    pub(super) fn cursor_window(&self, device: InputDeviceId) -> Option<HostWindowId> {
        self.cursor_windows.get(&device).copied()
    }
}

#[cfg(test)]
#[test]
fn native_cursor_mapping_covers_directional_and_feedback_icons() {
    assert_eq!(cursor_icon(CursorIcon::None), None);
    macro_rules! check {
        ($($variant:ident),+ $(,)?) => {
            $(assert_eq!(cursor_icon(CursorIcon::$variant), Some(WinitCursor::$variant));)+
        };
    }
    check!(
        Default,
        Pointer,
        Text,
        Crosshair,
        Grab,
        Grabbing,
        EwResize,
        NsResize,
        NeswResize,
        NwseResize,
        ColResize,
        RowResize,
        Move,
        NotAllowed,
        Wait,
        Progress,
        Help,
        Copy,
        ZoomIn,
        ZoomOut,
        Cell,
        Alias,
        NoDrop,
        ContextMenu,
        AllScroll,
        NwResize,
        NeResize,
        SwResize,
        SeResize,
        NResize,
        SResize,
        EResize,
        WResize
    );
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct WheelDirection {
    axis: usize,
    positive: bool,
}

impl WheelDirection {
    fn from_delta(delta: [f32; 2]) -> Option<Self> {
        let delta = delta.map(|step| if step.is_finite() { step } else { 0.0 });
        let axis = usize::from(delta[1].abs() > delta[0].abs());
        (delta[axis] != 0.0).then_some(Self {
            axis,
            positive: delta[axis] > 0.0,
        })
    }
}

#[derive(Debug, Clone, Copy)]
struct EndedWheel {
    at: Instant,
    point: [f32; 2],
    direction: WheelDirection,
    surface: Option<crate::SurfaceId>,
}

impl EndedWheel {
    fn near(self, point: [f32; 2]) -> bool {
        let [dx, dy] = [point[0] - self.point[0], point[1] - self.point[1]];
        dx * dx + dy * dy <= 4.0
    }
}

#[derive(Debug, Default, Clone, Copy)]
enum TrackpadState {
    #[default]
    Idle,
    Fingers(Option<WheelDirection>),
    Ended(EndedWheel),
    AwaitingDirection(EndedWheel),
    Momentum,
    RetiredTail(Instant),
    Restart,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct TrackpadOutcome {
    pub(super) phase: ScrollPhase,
    pub(super) swallow: bool,
}

#[derive(Debug, Default)]
pub(super) struct TrackpadHandoff {
    streams: HashMap<(InputDeviceId, PointerId), TrackpadStream>,
}

#[derive(Debug, Default)]
pub(super) struct TrackpadStream {
    state: TrackpadState,
    sequence: Option<PhysicalSequenceId>,
    interrupted: bool,
    cursor_displaced: bool,
    pane_handoff_target: Option<crate::SurfaceId>,
}

impl TrackpadHandoff {
    pub(super) fn retire(&mut self, now: Instant) -> Vec<ScrollSourceId> {
        let mut retired = Vec::new();
        self.streams.retain(|&(device, pointer), stream| {
            let Some(sequence) = stream.sequence else {
                return false;
            };
            if !matches!(stream.state, TrackpadState::RetiredTail(_)) {
                stream.retire(now);
                retired.push(ScrollSourceId {
                    device,
                    pointer,
                    sequence,
                });
            }
            true
        });
        retired
    }

    pub(super) fn retire_source(&mut self, source: ScrollSourceId, now: Instant) {
        if let Some(stream) = self.streams.get_mut(&(source.device, source.pointer))
            && stream.sequence == Some(source.sequence)
        {
            stream.retire(now);
        }
    }

    pub(super) fn block_sample(
        &mut self,
        input: &mut NativeInput,
        key: (InputDeviceId, PointerId),
        phase: TouchPhase,
        now: Instant,
    ) {
        if matches!(phase, TouchPhase::Ended | TouchPhase::Cancelled) {
            self.streams.remove(&key);
            return;
        }
        let stream = self.streams.entry(key).or_default();
        if phase == TouchPhase::Started || stream.sequence.is_none() {
            stream.sequence = Some(input.sequence());
        }
        stream.state = TrackpadState::RetiredTail(now);
    }

    pub(super) fn interrupt(&mut self) {
        for stream in self.streams.values_mut() {
            stream.interrupt();
        }
    }

    pub(super) fn interrupt_device(&mut self, device: InputDeviceId) {
        if let Some(stream) = self.streams.get_mut(&(device, PointerId::Mouse)) {
            stream.interrupt();
        }
    }

    pub(super) fn source(
        &self,
        (device, pointer): (InputDeviceId, PointerId),
    ) -> Option<ScrollSourceId> {
        let sequence = self.streams.get(&(device, pointer))?.sequence?;
        Some(ScrollSourceId {
            device,
            pointer,
            sequence,
        })
    }

    pub(super) fn cursor_moved(
        &mut self,
        device: InputDeviceId,
        position: PhysicalPosition<f64>,
        mapping: fret_render::SurfaceMapping,
    ) {
        if let Some(stream) = self.streams.get_mut(&(device, PointerId::Mouse)) {
            stream.cursor_moved(position, mapping);
        }
    }

    pub(super) fn pane_switched(&mut self, previous: SurfaceId, target: SurfaceId) {
        for stream in self.streams.values_mut() {
            stream.pane_switched(previous, target);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn sample(
        &mut self,
        input: &mut NativeInput,
        (device, pointer): (InputDeviceId, PointerId),
        phase: Mouse,
        point: [f32; 2],
        surface: Option<SurfaceId>,
        now: Instant,
        infer_momentum: bool,
        retired_overlay: impl Fn(Option<SurfaceId>) -> bool,
    ) -> Option<NativeScroll> {
        let key = (device, pointer);
        let (sequence, phase, delta, modifiers, state) = match phase {
            Mouse::Wheel(delta, modifiers) => {
                (input.sequence(), ScrollPhase::Moved, delta, modifiers, None)
            }
            Mouse::TrackpadScroll(delta, modifiers, phase) => {
                let stream = self.streams.entry(key).or_default();
                let phase = if infer_momentum
                    || matches!(stream.state, TrackpadState::RetiredTail(_))
                {
                    let outcome = stream.phase(phase, delta, point, surface, now, retired_overlay);
                    if outcome.swallow {
                        if stream.sequence.is_none() {
                            self.streams.remove(&key);
                        }
                        return None;
                    }
                    outcome.phase
                } else {
                    phase
                };
                let sequence = match (phase, stream.sequence) {
                    (ScrollPhase::Started, _) | (ScrollPhase::Moved, None) => input.sequence(),
                    (_, Some(sequence)) => sequence,
                    _ => return None,
                };
                let phase = if phase == ScrollPhase::Moved && stream.sequence.is_none() {
                    ScrollPhase::Started
                } else {
                    phase
                };
                let state = match stream.state {
                    TrackpadState::Ended(_) | TrackpadState::AwaitingDirection(_) => {
                        ScrollSessionState::AwaitMomentum
                    }
                    TrackpadState::Momentum => ScrollSessionState::NativeMomentum,
                    _ => ScrollSessionState::Direct,
                };
                if matches!(phase, ScrollPhase::Started | ScrollPhase::Moved)
                    || state == ScrollSessionState::AwaitMomentum
                {
                    stream.sequence = Some(sequence);
                } else {
                    self.streams.remove(&key);
                }
                (sequence, phase, delta, modifiers, Some(state))
            }
            _ => return None,
        };
        Some(NativeScroll {
            sample: ScrollSample {
                source: ScrollSourceId {
                    device,
                    pointer,
                    sequence,
                },
                phase,
                delta,
                point,
                time_ns: input.time_ns(now),
            },
            modifiers,
            state,
        })
    }
}

#[derive(Clone, Copy)]
pub(super) struct NativeScroll {
    pub(super) sample: ScrollSample,
    pub(super) modifiers: Modifiers,
    /// `None` denotes a discrete wheel tick.
    pub(super) state: Option<ScrollSessionState>,
}

impl NativeScroll {
    pub(super) fn cancel(source: ScrollSourceId, time_ns: u64) -> Self {
        Self {
            sample: ScrollSample {
                source,
                phase: ScrollPhase::Cancelled,
                delta: [0.0; 2],
                point: [f32::NAN; 2],
                time_ns,
            },
            modifiers: Modifiers::default(),
            state: Some(ScrollSessionState::Direct),
        }
    }

    pub(super) fn event(self) -> InputEvent {
        let ScrollSample {
            source,
            phase,
            delta,
            point,
            ..
        } = self.sample;
        match self.state {
            None => Mouse::Wheel(delta, self.modifiers),
            Some(_) => Mouse::TrackpadScroll(delta, self.modifiers, phase),
        }
        .at(source.pointer, point)
    }

    pub(super) fn routed(mut self, event: &InputEvent) -> Self {
        match *event {
            InputEvent::Wheel { point, delta, .. } => {
                self.sample.point = point;
                self.sample.delta = delta;
            }
            InputEvent::TrackpadScroll {
                point,
                delta,
                phase,
                ..
            } => {
                self.sample.point = point;
                self.sample.delta = delta;
                self.sample.phase = phase;
            }
            _ => {}
        }
        self
    }
}

impl TrackpadStream {
    fn retire(&mut self, now: Instant) {
        if !matches!(self.state, TrackpadState::RetiredTail(_)) {
            self.state = TrackpadState::RetiredTail(now);
        }
    }

    #[cfg(test)]
    pub(super) fn reset(&mut self) {
        self.state = match self.state {
            TrackpadState::Ended(_)
            | TrackpadState::AwaitingDirection(_)
            | TrackpadState::Restart => TrackpadState::Restart,
            _ => TrackpadState::Idle,
        };
        self.interrupted = false;
        self.cursor_displaced = false;
        self.pane_handoff_target = None;
    }

    pub(super) fn interrupt(&mut self) {
        // A click or key can retire the scroller between fingers and momentum.
        // At the next wheel sample, only a retired owner can carry this handoff.
        self.interrupted = true;
    }

    pub(super) fn cursor_moved(
        &mut self,
        position: PhysicalPosition<f64>,
        mapping: fret_render::SurfaceMapping,
    ) {
        if let TrackpadState::Ended(ended) | TrackpadState::AwaitingDirection(ended) = self.state
            && !ended.near(mapping.logical_point([position.x as f32, position.y as f32]))
        {
            self.cursor_displaced = true;
        }
    }

    pub(super) fn pane_switched(&mut self, previous: crate::SurfaceId, target: crate::SurfaceId) {
        if let TrackpadState::Ended(ended) | TrackpadState::AwaitingDirection(ended) = self.state
            && ended.surface == Some(previous)
        {
            self.pane_handoff_target = Some(target);
        }
    }

    fn begin_fingers(&mut self, direction: Option<WheelDirection>) -> TrackpadOutcome {
        self.state = TrackpadState::Fingers(direction);
        self.interrupted = false;
        self.cursor_displaced = false;
        self.pane_handoff_target = None;
        TrackpadOutcome {
            phase: ScrollPhase::Started,
            swallow: false,
        }
    }

    pub(super) fn phase(
        &mut self,
        phase: ScrollPhase,
        delta: [f32; 2],
        point: [f32; 2],
        surface: Option<crate::SurfaceId>,
        now: Instant,
        retired_overlay: impl Fn(Option<crate::SurfaceId>) -> bool,
    ) -> TrackpadOutcome {
        use TrackpadState::*;
        let direction = WheelDirection::from_delta(delta);
        match (phase, self.state) {
            (ScrollPhase::Moved, RetiredTail(last)) => {
                if now.saturating_duration_since(last) >= MOMENTUM_HANDOFF_WINDOW {
                    return self.begin_fingers(direction);
                }
                self.state = RetiredTail(now);
                TrackpadOutcome {
                    phase,
                    swallow: true,
                }
            }
            (ScrollPhase::Ended | ScrollPhase::Cancelled, RetiredTail(_)) => {
                self.state = Restart;
                self.sequence = None;
                self.interrupted = false;
                TrackpadOutcome {
                    phase,
                    swallow: true,
                }
            }
            (
                ScrollPhase::Started | ScrollPhase::Moved,
                Ended(ended) | AwaitingDirection(ended),
            ) if now.saturating_duration_since(ended.at) < MOMENTUM_HANDOFF_WINDOW
                && direction.is_none_or(|direction| direction == ended.direction) =>
            {
                let retired_owner = ended.surface.or(surface);
                let retired = retired_overlay(retired_owner);
                let cross_surface = retired && ended.surface.is_some() && ended.surface != surface;
                let switched_pane = cross_surface
                    && self.pane_handoff_target.is_some()
                    && self.pane_handoff_target == surface;
                if !(switched_pane || !self.cursor_displaced && ended.near(point))
                    || self.interrupted && !retired
                {
                    return self.begin_fingers(direction);
                }
                self.state = if direction.is_none() {
                    AwaitingDirection(ended)
                } else if cross_surface {
                    RetiredTail(now)
                } else {
                    Momentum
                };
                TrackpadOutcome {
                    phase: ScrollPhase::Moved,
                    swallow: cross_surface,
                }
            }
            (ScrollPhase::Started, _)
            | (ScrollPhase::Moved, Ended(_) | AwaitingDirection(_) | Restart) => {
                self.begin_fingers(direction)
            }
            (ScrollPhase::Moved, Idle | Fingers(_)) => {
                if direction.is_some() {
                    self.state = Fingers(direction);
                }
                TrackpadOutcome {
                    phase,
                    swallow: false,
                }
            }
            (ScrollPhase::Moved, Momentum) => TrackpadOutcome {
                phase,
                swallow: false,
            },
            (ScrollPhase::Ended, Fingers(last)) => {
                self.cursor_displaced = false;
                self.pane_handoff_target = None;
                self.state = direction.or(last).map_or(Restart, |direction| {
                    Ended(EndedWheel {
                        at: now,
                        point,
                        direction,
                        surface,
                    })
                });
                TrackpadOutcome {
                    phase,
                    swallow: false,
                }
            }
            (ScrollPhase::Ended, _) => {
                self.state = Restart;
                self.interrupted = false;
                TrackpadOutcome {
                    phase,
                    swallow: false,
                }
            }
            (ScrollPhase::Cancelled, _) => {
                self.state = Idle;
                self.interrupted = false;
                TrackpadOutcome {
                    phase,
                    swallow: false,
                }
            }
        }
    }
}

#[cfg(any(target_os = "windows", test))]
#[derive(Debug, Clone, Copy)]
pub(super) struct WheelOverlay {
    pub(super) surface: crate::SurfaceId,
    pub(super) root: fret_core::NodeId,
    pub(super) opening: u64,
}

#[cfg(any(target_os = "windows", test))]
#[derive(Debug, Default)]
pub(super) struct FractionalWheelTail(HashMap<DeviceId, (EndedWheel, WheelOverlay)>);

#[cfg(any(target_os = "windows", test))]
impl FractionalWheelTail {
    pub(super) fn clear(&mut self, device: DeviceId) {
        self.0.remove(&device);
    }

    pub(super) fn swallow(
        &mut self,
        device: DeviceId,
        delta: [f32; 2],
        point: [f32; 2],
        now: Instant,
        overlay_live: impl FnOnce(WheelOverlay) -> bool,
    ) -> bool {
        let compatible = self.0.get(&device).is_some_and(|(last, _)| {
            now.saturating_duration_since(last.at) < MOMENTUM_HANDOFF_WINDOW
                && last.near(point)
                && WheelDirection::from_delta(delta) == Some(last.direction)
        });
        if !compatible {
            self.clear(device);
        }
        self.0
            .get(&device)
            .is_some_and(|&(_, overlay)| !overlay_live(overlay))
    }

    pub(super) fn record(
        &mut self,
        device: DeviceId,
        delta: [f32; 2],
        point: [f32; 2],
        now: Instant,
        overlay: Option<WheelOverlay>,
    ) {
        if let Some((overlay, direction)) = overlay.zip(WheelDirection::from_delta(delta)) {
            self.0.insert(
                device,
                (
                    EndedWheel {
                        at: now,
                        point,
                        direction,
                        surface: Some(overlay.surface),
                    },
                    overlay,
                ),
            );
        } else {
            self.clear(device);
        }
    }
}

#[test]
fn fractional_wheel_tail_is_stationary_directional_and_bounded() {
    let mut tail = FractionalWheelTail::default();
    let current = Instant::now();
    let device = DeviceId::dummy();
    let overlay = WheelOverlay {
        surface: crate::SurfaceId::ROOT,
        root: fret_core::NodeId::default(),
        opening: 7,
    };
    let delta = [0.0, 2.5];
    let point = [12.0, 24.0];
    tail.record(device, delta, point, current, Some(overlay));
    assert!(!tail.swallow(device, delta, point, current, |owner| {
        assert_eq!(
            (owner.surface, owner.root, owner.opening),
            (overlay.surface, overlay.root, overlay.opening)
        );
        true
    }));
    assert!(tail.swallow(
        device,
        delta,
        [13.0, 24.0],
        current + Duration::from_millis(119),
        |_| false
    ));
    assert!(!tail.swallow(
        device,
        delta,
        point,
        current + Duration::from_millis(120),
        |_| false
    ));
    tail.record(device, delta, point, current, Some(overlay));
    assert!(!tail.swallow(device, [0.0, -2.5], point, current, |_| false));
    tail.record(device, delta, point, current, Some(overlay));
    assert!(!tail.swallow(device, delta, [15.0, 24.0], current, |_| false));
}

#[derive(Debug, Default)]
pub(super) struct TouchPositions {
    positions: HashMap<(InputDeviceId, u64), NativeTouch>,
    mouse_echo: HashMap<DeviceId, TouchMouseEcho>,
}

#[derive(Debug, Clone, Copy)]
struct NativeTouch {
    press: PhysicalPress,
    position: PhysicalPosition<f64>,
}

#[derive(Debug, Default)]
struct TouchMouseEcho {
    contact: Option<TouchContact>,
    promoted_touch: Option<u64>,
    observed_cursor: Option<(DeviceId, PhysicalPosition<f64>)>,
    primary: Option<(DeviceId, InputOrigin)>,
}

#[derive(Debug, Clone, Copy)]
struct TouchContact {
    id: u64,
    device: DeviceId,
    position: PhysicalPosition<f64>,
    at: Instant,
}

impl TouchMouseEcho {
    fn observed_position(&self, device_id: DeviceId) -> Option<PhysicalPosition<f64>> {
        self.observed_cursor
            .filter(|(device, _)| *device == device_id)
            .map(|(_, position)| position)
    }

    fn note_touch(&mut self, touch: Touch, now: Instant) {
        if touch.phase == TouchPhase::Started && self.promoted_touch == Some(touch.id) {
            self.promoted_touch = None;
        }
        if self.promoted_touch == Some(touch.id) {
            return;
        }
        if touch.phase == TouchPhase::Cancelled {
            self.contact.take_if(|contact| contact.id == touch.id);
        } else {
            self.contact = Some(TouchContact {
                id: touch.id,
                device: touch.device_id,
                position: touch.location,
                at: now,
            });
        }
    }

    fn origin(
        &mut self,
        event: &WindowEvent,
        cursor: Option<PhysicalPosition<f64>>,
        now: Instant,
    ) -> InputOrigin {
        let matching_contact = |device, point: Option<PhysicalPosition<f64>>| {
            self.contact.filter(|contact| {
                contact.device == device
                    && now.saturating_duration_since(contact.at) <= Duration::from_millis(80)
                    && point.is_some_and(|point| {
                        (point.x - contact.position.x).abs() <= 2.0
                            && (point.y - contact.position.y).abs() <= 2.0
                    })
            })
        };
        match *event {
            WindowEvent::CursorMoved {
                device_id,
                position,
            } => {
                self.observed_cursor = Some((device_id, position));
                if matching_contact(device_id, Some(position)).is_some()
                    || self.primary == Some((device_id, InputOrigin::TouchEmulated))
                {
                    return InputOrigin::TouchEmulated;
                }
            }
            WindowEvent::MouseInput {
                device_id,
                button: MouseButton::Left,
                state: ElementState::Pressed,
            } => {
                let point = self.observed_position(device_id).or(cursor);
                let contact = matching_contact(device_id, point);
                let origin = if let Some(contact) = contact {
                    self.promoted_touch = Some(contact.id);
                    InputOrigin::TouchEmulated
                } else {
                    InputOrigin::Real
                };
                self.contact = None;
                self.primary = Some((device_id, origin));
                return origin;
            }
            WindowEvent::MouseInput {
                device_id,
                button: MouseButton::Left,
                state: ElementState::Released,
            } => {
                let origin = match self.primary.take_if(|(device, _)| *device == device_id) {
                    Some((_, origin)) => origin,
                    None => {
                        let point = self.observed_position(device_id).or(cursor);
                        if let Some(contact) = matching_contact(device_id, point) {
                            self.promoted_touch = Some(contact.id);
                            InputOrigin::TouchEmulated
                        } else {
                            InputOrigin::Real
                        }
                    }
                };
                if origin == InputOrigin::TouchEmulated {
                    self.contact = None;
                }
                return origin;
            }
            WindowEvent::CursorLeft { device_id } => {
                self.observed_cursor
                    .take_if(|(device, _)| *device == device_id);
                if self.primary == Some((device_id, InputOrigin::TouchEmulated)) {
                    return InputOrigin::TouchEmulated;
                }
            }
            _ => {}
        }
        InputOrigin::Real
    }
}

#[cfg(test)]
#[test]
fn touch_mouse_echo_cannot_start_or_end_a_host_mouse_press() {
    let at = Instant::now();
    let device_id = DeviceId::dummy();
    let touch = PhysicalPosition::new(30.0, 50.0);
    let real = PhysicalPosition::new(10.0, 10.0);
    let mut echo = TouchMouseEcho::default();
    let contact = |id, phase| Touch {
        device_id,
        id,
        phase,
        location: touch,
        force: None,
    };
    echo.note_touch(contact(1, TouchPhase::Started), at);
    let button = |state| WindowEvent::MouseInput {
        device_id,
        state,
        button: MouseButton::Left,
    };
    let movement = |position| WindowEvent::CursorMoved {
        device_id,
        position,
    };
    let down = button(ElementState::Pressed);
    let up = button(ElementState::Released);

    let origin = echo.origin(&movement(touch), Some(real), at);
    assert_eq!(origin, InputOrigin::TouchEmulated);
    let origin = echo.origin(&down, Some(real), at);
    assert_eq!(origin, InputOrigin::TouchEmulated);
    let later = at + Duration::from_secs(1);
    let origin = echo.origin(&movement(touch), Some(real), later);
    assert_eq!(origin, InputOrigin::TouchEmulated);
    let origin = echo.origin(&up, Some(real), later);
    assert_eq!(origin, InputOrigin::TouchEmulated);

    echo.note_touch(contact(1, TouchPhase::Ended), later);
    assert_eq!(echo.origin(&down, Some(real), later), InputOrigin::Real);
    assert_eq!(echo.observed_position(device_id), Some(touch));
    echo.note_touch(contact(2, TouchPhase::Started), later);
    assert_eq!(echo.origin(&up, Some(touch), later), InputOrigin::Real);

    let origin = echo.origin(&movement(real), Some(touch), later);
    assert_eq!(origin, InputOrigin::Real);
    assert_eq!(echo.origin(&down, Some(real), later), InputOrigin::Real);
    assert_eq!(echo.origin(&up, Some(real), later), InputOrigin::Real);
}

impl TouchPositions {
    pub(super) fn observed_mouse_position(
        &self,
        device_id: DeviceId,
    ) -> Option<PhysicalPosition<f64>> {
        self.mouse_echo
            .get(&device_id)?
            .observed_position(device_id)
    }

    pub(super) fn native_mouse_origin(
        &mut self,
        event: &WindowEvent,
        cursor: Option<PhysicalPosition<f64>>,
    ) -> InputOrigin {
        if cfg!(target_os = "windows")
            && let WindowEvent::CursorMoved { device_id, .. }
            | WindowEvent::CursorLeft { device_id }
            | WindowEvent::MouseInput { device_id, .. } = *event
        {
            return self.mouse_echo.entry(device_id).or_default().origin(
                event,
                cursor,
                Instant::now(),
            );
        }
        InputOrigin::Real
    }

    pub(super) fn route(
        &mut self,
        input: &mut NativeInput,
        device: InputDeviceId,
        mapping: fret_render::SurfaceMapping,
        touch: Touch,
        now: Instant,
    ) -> Option<(InputEvent, PhysicalPress)> {
        let key = (device, touch.id);
        let point = mapping.logical_point([touch.location.x as f32, touch.location.y as f32]);
        let button = PointerButton::Primary;
        let (event, press) = match touch.phase {
            TouchPhase::Started => {
                let std::collections::hash_map::Entry::Vacant(contact) = self.positions.entry(key)
                else {
                    return None;
                };
                let sequence = input.sequence();
                let pointer = PointerId::Touch(sequence.0);
                let press = PhysicalPress {
                    device,
                    pointer,
                    button,
                    sequence,
                };
                contact.insert(NativeTouch {
                    press,
                    position: touch.location,
                });
                (Mouse::Down(button).at(pointer, point), press)
            }
            TouchPhase::Moved => {
                let contact = self.positions.get_mut(&key)?;
                let previous = contact.position;
                let delta = [touch.location.x - previous.x, touch.location.y - previous.y]
                    .map(|delta| (delta / f64::from(mapping.scale())) as f32);
                contact.position = touch.location;
                (
                    Mouse::Move(delta).at(contact.press.pointer, point),
                    contact.press,
                )
            }
            TouchPhase::Ended | TouchPhase::Cancelled => {
                let press = self.positions.remove(&key)?.press;
                let event = if touch.phase == TouchPhase::Ended {
                    Mouse::Up(button).at(press.pointer, point)
                } else {
                    InputEvent::PointerCancel { id: press.pointer }
                };
                (event, press)
            }
        };
        if cfg!(target_os = "windows") {
            self.mouse_echo
                .entry(touch.device_id)
                .or_default()
                .note_touch(touch, now);
        }
        Some((event, press))
    }

    pub(super) fn clear(&mut self) {
        self.positions.clear();
        self.mouse_echo.clear();
    }

    pub(super) fn forget(&mut self, pointer: PointerId) {
        if matches!(pointer, PointerId::Touch(_)) {
            self.positions
                .retain(|_, contact| contact.press.pointer != pointer);
        }
    }
}

impl HostedSurface {
    pub(super) fn apply_primary_paste(&mut self, editor: fret_core::NodeId, text: &str) {
        if let Some(revision) = self
            .tree
            .text_edit(editor)
            .map(|edit| edit.content_revision())
            && self.tree.paste_primary_selection(self.root, editor, text)
        {
            self.notify_text_change(editor, Some(revision), fret_core::ChangeSource::Mouse);
        }
    }

    /// Flushes mounts and updates hit-test geometry for input that uses the current layout.
    pub fn prepare_input_layout(
        &mut self,
        surface: SurfaceId,
        event: &InputEvent,
        input: SurfaceFrameInput,
        text: &mut fret_core::text::TextLayoutCache,
        app: &mut impl HostApp,
    ) -> Result<(), HostError> {
        use InputEvent::*;
        if matches!(
            event,
            PointerDown { .. }
                | PointerUp { .. }
                | PointerMove { .. }
                | Wheel { .. }
                | ExternalFileHover { .. }
                | ExternalFileDrop { .. }
                | KeyDown { .. }
                | ImePreedit { .. }
                | TextCommit(_)
                | Navigate { .. }
        ) || matches!(event, TrackpadScroll {
                phase: ScrollPhase::Started | ScrollPhase::Moved | ScrollPhase::Ended,
                delta, ..
            } if *delta != [0.0; 2])
        {
            self.flush_mounts_with_app(surface, text, app)?;
            let focused_editor = self
                .tree
                .focused()
                .is_some_and(|id| self.tree.text_edit(id).is_some());
            if focused_editor || self.input_layout_pending(input, text) {
                self.solve_layout_with_app(surface, input, text, app);
            }
            self.sync_scrolled_tree_views();
            self.controls.sync_layout(&mut self.tree);
            if self.input_layout_pending(input, text) {
                self.solve_layout_with_app(surface, input, text, app);
            }
            self.tree.reconcile_active_pointer_hover();
        }
        Ok(())
    }

    fn sync_scrolled_tree_views(&mut self) {
        // Scroll invalidates the viewport's hit geometry without requiring a layout pass.
        let mut controls: Vec<_> = self
            .tree
            .dirty_nodes()
            .iter()
            .copied()
            .filter(|&node| self.tree.scroll_axes(node)[1])
            .filter_map(|viewport| {
                successors(Some(viewport), |&node| self.tree.parent(node))
                    .filter_map(|node| self.controls.control(node))
                    .find(|&control| self.controls.tree_view(control).is_some())
            })
            .collect();
        controls.sort_unstable();
        controls.dedup();
        for control in controls {
            let _ = self
                .controls
                .refresh_tree_view(&mut self.tree, &mut self.store, control);
        }
    }

    pub(super) fn input_layout_pending(
        &self,
        input: SurfaceFrameInput,
        text: &mut fret_core::text::TextLayoutCache,
    ) -> bool {
        let mut pass = LayoutPass::new(input.viewport)
            .for_surface(input.render_surface())
            .for_root(self.root, input.root_sizing)
            .with_text(text, input.scale_factor());
        if let Some(mapping) = input.mapping() {
            pass = pass.with_mapping(mapping);
        }
        self.tree.needs_layout(&pass)
    }
}

#[cfg(test)]
pub(super) fn surface_input(
    ui: &mut HostedSurface,
    event: &InputEvent,
    clipboard: impl FnOnce(Option<&str>) -> Option<String>,
) -> InputResponse {
    surface_input_with_origin(ui, event, InputOrigin::Real, clipboard)
}

#[cfg(test)]
pub(super) fn surface_input_with_origin(
    ui: &mut HostedSurface,
    event: &InputEvent,
    origin: InputOrigin,
    clipboard: impl FnOnce(Option<&str>) -> Option<String>,
) -> InputResponse {
    dispatch_surface_input(ui, event, origin, None, (None, None), clipboard)
}

pub(super) fn dispatch_surface_input(
    ui: &mut HostedSurface,
    event: &InputEvent,
    origin: InputOrigin,
    scroll: Option<NativeScroll>,
    pointer: (Option<InputDeviceId>, Option<PhysicalPress>),
    clipboard: impl FnOnce(Option<&str>) -> Option<String>,
) -> InputResponse {
    ui.sample_control_clock(Instant::now());
    match (*event).clone() {
        InputEvent::PointerDown {
            id: id @ PointerId::Touch(_),
            ..
        } if origin == InputOrigin::Real && !ui.active_touches.contains(&id) => {
            ui.active_touches.push(id)
        }
        InputEvent::PointerUp {
            id: id @ PointerId::Touch(_),
            ..
        }
        | InputEvent::PointerCancel {
            id: id @ PointerId::Touch(_),
        } => {
            ui.active_touches.retain(|&touch| touch != id);
        }
        InputEvent::WindowFocus(false) => ui.active_touches.clear(),
        _ => {}
    }
    let before = ui.controls.capture_input_for_device(
        &ui.tree,
        event,
        origin,
        pointer.0.unwrap_or_default(),
    );
    let mut response = if let Some(scroll) = scroll {
        let mut handled = false;
        let handle = |tree: &mut fret_core::UiTree, event: &InputEvent| {
            if origin == InputOrigin::TouchEmulated {
                return None;
            }
            let response = ui.controls.pre_dispatch(
                tree,
                &mut ui.store,
                ui.root,
                event,
                Default::default(),
                before,
            );
            handled = response.is_some();
            response
        };
        let response = if scroll.state.is_some() {
            ui.tree.dispatch_scroll_sample_with(
                ui.root,
                scroll.sample,
                scroll.modifiers,
                Default::default(),
                handle,
            )
        } else {
            ui.tree.dispatch_discrete_scroll_with(
                ui.root,
                scroll.sample,
                scroll.modifiers,
                Default::default(),
                handle,
            )
        };
        if handled {
            return response;
        }
        response
    } else {
        if origin != InputOrigin::TouchEmulated
            && let Some(response) = ui.controls.pre_dispatch(
                &mut ui.tree,
                &mut ui.store,
                ui.root,
                event,
                Default::default(),
                before,
            )
        {
            return response;
        }
        ui.controls.dispatch_core_input_for_pointer(
            &mut ui.tree,
            &ui.store,
            ui.root,
            event.clone().with_origin(origin),
            Default::default(),
            pointer,
        )
    };
    if let Some(request) = response.clipboard.take() {
        match request.intent() {
            ClipboardIntent::Paste => {
                if let Some(text) = clipboard(None) {
                    let _ = ui.tree.apply_clipboard_paste(request, &text);
                }
            }
            intent => {
                if ui
                    .tree
                    .clipboard_text(request)
                    .is_some_and(|text| clipboard(Some(text)).is_some())
                    && intent == ClipboardIntent::Cut
                {
                    let _ = ui.tree.confirm_clipboard_cut(request);
                }
            }
        }
    }
    ui.controls.route_host_input(
        &mut ui.tree,
        &mut ui.store,
        ui.root,
        event,
        before,
        &mut response,
    );
    response
}

pub(super) fn intercept_skips_input(
    ui: &mut HostedSurface,
    event: &InputEvent,
    intercepted: bool,
) -> bool {
    if intercepted
        && !matches!(
            event,
            InputEvent::WindowFocus(_)
                | InputEvent::PointerCancel { .. }
                | InputEvent::TrackpadScroll {
                    phase: ScrollPhase::Cancelled,
                    ..
                }
        )
    {
        if let InputEvent::KeyUp { stroke } = event {
            ui.controls
                .cancel_intercepted_key_release(&mut ui.tree, ui.root, stroke);
        }
        return true;
    }
    false
}

pub(super) fn prepare_native_input<A: HostApp>(
    ui: &mut HostedSurface,
    (surface, input): (SurfaceId, Option<SurfaceFrameInput>),
    sample: &InputSample,
    text: &mut fret_core::text::TextLayoutCache,
    app: &mut A,
    mut validate: impl FnMut(&mut HostedSurface) -> bool,
    intercept: impl FnOnce(&mut A, &mut HostedSurface) -> bool,
) -> Result<Option<bool>, HostError> {
    if let Some(input) = input {
        ui.prepare_input_layout(surface, &sample.event, input, text, app)?;
    }
    if !validate(ui) {
        return Ok(None);
    }
    if sample.origin == InputOrigin::TouchEmulated || ui.tree.ime_owns_input(ui.root, &sample.event)
    {
        return Ok(Some(false));
    }
    let intercepted = intercept(app, ui);
    Ok(validate(ui).then_some(intercepted))
}

#[cfg(test)]
pub(super) fn surface_input_after_intercept(
    ui: &mut HostedSurface,
    event: &InputEvent,
    origin: InputOrigin,
    intercepted: bool,
    clipboard: impl FnOnce(Option<&str>) -> Option<String>,
) -> Option<InputResponse> {
    if intercept_skips_input(ui, event, intercepted) {
        return None;
    }
    let mut response = surface_input_with_origin(ui, event, origin, clipboard);
    response.consumed |= intercepted;
    Some(response)
}

pub(super) fn cancel_intercepted_key_chord(ui: &mut HostedSurface, event: &InputEvent) {
    let cancels = match event {
        InputEvent::KeyDown { stroke, .. } => !stroke.key.is_modifier(),
        InputEvent::ImePreedit { text, .. } => !text.is_empty(),
        InputEvent::TextCommit(_) => true,
        _ => false,
    };
    if cancels {
        ui.tree.cancel_key_chord(ui.root);
    }
}

#[cfg(test)]
use super::NativeKey;

#[cfg(test)]
#[test]
fn input_layout_tracks_pending_geometry_independent_of_paint_invalidation() {
    use fret_base::UiSurfaceRuntime;
    use fret_core::layout::Length;
    use fret_core::{DirtyFlags, NodeKind, NodeStyle, UiTree};

    #[derive(Default)]
    struct App {
        flushes: usize,
    }
    impl HostApp for App {
        fn flush_surface_mounts(
            &mut self,
            _: SurfaceId,
            runtime: &mut UiSurfaceRuntime<'_>,
        ) -> Result<(), fret_data::BlueprintError> {
            self.flushes += 1;
            runtime.flush(std::iter::empty())
        }
    }

    let mut app = App::default();
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Vw(100.0);
        }),
    );
    let child = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Px(24.0);
            style.height = Length::Px(24.0);
        }),
    );
    tree.append_child(root, child).unwrap();
    let mut ui = HostedSurface::new(tree, Default::default(), Default::default(), root);
    let mut text = fret_core::text::TextLayoutCache::new();
    let movement = Mouse::Move([1.0, 0.0]).at(PointerId::Mouse, [10.0, 10.0]);
    let frame = |coordinates: SurfaceCoordinates| {
        super::frame_input(root, coordinates.surface(), 0.0).with_mapping(coordinates.mapping())
    };
    let normal = frame(SurfaceCoordinates::new([320, 180], 1.0, 1.0));

    assert!(ui.input_layout_pending(normal, &mut text));
    ui.prepare_input_layout(SurfaceId::ROOT, &movement, normal, &mut text, &mut app)
        .unwrap();
    assert_eq!(ui.tree.bounds(root).unwrap().width, 320.0);
    assert_eq!(ui.tree.bounds(child).unwrap().width, 24.0);
    assert!(!ui.input_layout_pending(normal, &mut text));

    ui.tree.mark_dirty(child, DirtyFlags::PAINT);
    assert!(!ui.input_layout_pending(normal, &mut text));
    ui.prepare_input_layout(SurfaceId::ROOT, &movement, normal, &mut text, &mut app)
        .unwrap();
    assert_eq!(app.flushes, 2);

    ui.tree
        .node_mut(child)
        .unwrap()
        .edit_style(|style| style.width = Length::Px(48.0))
        .unwrap();
    ui.tree.clear_dirty();
    assert!(ui.input_layout_pending(normal, &mut text));
    ui.prepare_input_layout(SurfaceId::ROOT, &movement, normal, &mut text, &mut app)
        .unwrap();
    assert_eq!(ui.tree.bounds(child).unwrap().width, 48.0);
    assert!(!ui.input_layout_pending(normal, &mut text));

    let resized = frame(SurfaceCoordinates::new([400, 180], 1.0, 1.0));
    assert!(ui.input_layout_pending(resized, &mut text));
    ui.prepare_input_layout(SurfaceId::ROOT, &movement, resized, &mut text, &mut app)
        .unwrap();
    assert_eq!(ui.tree.bounds(root).unwrap().width, 400.0);

    let retina = frame(SurfaceCoordinates::new([800, 360], 2.0, 1.0));
    assert_eq!(retina.viewport, resized.viewport);
    assert!(ui.input_layout_pending(retina, &mut text));
    ui.prepare_input_layout(SurfaceId::ROOT, &movement, retina, &mut text, &mut app)
        .unwrap();
    assert_eq!(ui.tree.surface_mapping(root), retina.mapping());
    assert!(!ui.input_layout_pending(retina, &mut text));
}

#[cfg(test)]
#[test]
fn wheel_input_synchronizes_virtual_rows_before_the_next_hit_test() {
    use fret_base::{BaseRuntime, TreeRow, TreeViewSkin};
    use fret_core::{NodeKind, NodeStyle, UiTree};
    use fret_data::{DataStore, parse_blueprint, patch::MountedBlueprint};

    struct App(MountedBlueprint);
    impl HostApp for App {
        fn frame_mounts(&mut self, _: SurfaceId) -> impl Iterator<Item = &mut MountedBlueprint> {
            std::iter::once(&mut self.0)
        }
    }

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut controls = BaseRuntime::default();
    let mount = controls
        .mount(
            &mut tree,
            &mut store,
            parse_blueprint(
                r#"
        @fret(1)

        template Outline {
            tree_view &outline {
                key: "outline"
                row-height: 20
                width: 120px
                height: 100px
                scroll_view &viewport {
                    key: "viewport"
                    scroll-axis: "vertical"
                    width: 120px
                    height: 100px
                    flex-direction: "column"
                    host_slot &rows @part(content) {
                        key: "rows"
                        width: 120px
                        flex-shrink: 0
                    }
                }
            }
        }
    "#,
            )
            .unwrap(),
            "Outline",
            Default::default(),
        )
        .unwrap();
    let row_skin = parse_blueprint(
        r#"
        @fret(1)

        template Row {
            state row_key: String = ""
            state label: String = ""
            box @part(item) {
                width: 120px
                height: 20px
                text {
                    value: label
                }
            }
        }
    "#,
    )
    .unwrap()
    .compile(&[])
    .unwrap();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let outline = tree.find_by_key(mount.root(), "outline").unwrap();
    tree.append_child(root, mount.root()).unwrap();
    let id = controls.control(outline).unwrap();
    controls
        .set_tree_view_skin(
            &mut tree,
            &mut store,
            &mount,
            id,
            TreeViewSkin::new(row_skin, "Row", 16),
        )
        .unwrap();
    controls
        .set_tree_view_rows(
            &mut tree,
            &mut store,
            id,
            (0..100).map(|index| {
                let key = format!("row-{index}");
                TreeRow::new(key.as_str(), key.as_str())
            }),
        )
        .unwrap();
    let mut ui = HostedSurface::new(tree, store, controls, root);
    let mut app = App(mount);
    let mut text = fret_core::text::TextLayoutCache::new();
    let input = super::frame_input(
        root,
        SurfaceCoordinates::new([320, 180], 1.0, 1.0).surface(),
        0.0,
    );
    for _ in 0..2 {
        ui.step_with_app(SurfaceId::ROOT, input, &mut text, &mut app)
            .unwrap();
    }
    assert!(
        ui.controls
            .tree_view(id)
            .unwrap()
            .row_node("row-0")
            .is_some()
    );
    assert_eq!(ui.controls.tree_view(id).unwrap().row_node("row-99"), None);

    let wheel = InputEvent::Wheel {
        id: PointerId::Mouse,
        point: [10.0, 10.0],
        delta: [0.0, 2500.0],
        modifiers: Default::default(),
    };
    let viewport = ui.tree.find_by_key(outline, "viewport").unwrap();
    let response = surface_input(&mut ui, &wheel, |_| None);
    assert!(
        response.consumed,
        "{response:?}, viewport {:?}, limit {:?}",
        ui.tree.bounds(viewport),
        ui.tree.scroll_limit(viewport)
    );
    assert_eq!(
        ui.tree.scroll_offset(viewport),
        ui.tree.scroll_limit(viewport)
    );
    let motion = Mouse::Move([0.0, 1.0]).at(PointerId::Mouse, [10.0, 10.0]);
    let frame = ui.controls.frame_counter();
    ui.prepare_input_layout(SurfaceId::ROOT, &motion, input, &mut text, &mut app)
        .unwrap();
    assert_eq!(ui.controls.frame_counter(), frame);
    let view = ui.controls.tree_view(id).unwrap();
    assert_eq!(view.row_node("row-0"), None);
    let last = view.row_node("row-99").unwrap();
    assert!(ui.tree.bounds(last).unwrap().height > 0.0);
}

#[cfg(test)]
#[test]
fn clipboard_uses_the_surface_primary_modifier_for_read_only_text() {
    use fret_core::{
        FocusMode, KeyCode, KeyStroke, NodeKind, NodeStyle, PseudoState, ShortcutPlatform, UiTree,
    };

    struct App;
    impl HostApp for App {}

    for platform in [ShortcutPlatform::MacOs, ShortcutPlatform::Control] {
        let mut tree = UiTree::new();
        tree.set_shortcut_platform(platform);
        let root = tree.spawn(
            NodeKind::Text("copy me".into()),
            NodeStyle::default().with(|style| style.focus_mode = FocusMode::All),
        );
        tree.set_text_input(root, Some(Default::default()));
        tree.set_pseudo_state(root, PseudoState::READ_ONLY, true);
        assert!(tree.set_focus_in(root, root));
        assert!(tree.set_text_selection_utf16(root, [0, 4]));
        let mut ui = HostedSurface::new(tree, Default::default(), Default::default(), root);
        let key = |letter: &str, platform: ShortcutPlatform, repeat| InputEvent::KeyDown {
            stroke: KeyStroke::logical(
                KeyCode::Character(letter.into()),
                platform.primary_modifiers(),
            ),
            repeat,
        };
        let other = match platform {
            ShortcutPlatform::MacOs => ShortcutPlatform::Control,
            ShortcutPlatform::Control => ShortcutPlatform::MacOs,
        };
        let input = SurfaceFrameInput::new(
            root,
            fret_core::layout::ViewportMetrics::new([100.0, 30.0]),
            1.0,
            0.0,
        );
        ui.prepare_input_layout(
            SurfaceId::ROOT,
            &key("c", platform, false),
            input,
            &mut fret_core::text::TextLayoutCache::new(),
            &mut App,
        )
        .unwrap();
        assert_eq!(ui.tree.shortcut_platform(), platform);
        let reject = |_: Option<&str>| panic!("unexpected clipboard access");
        assert!(!surface_input(&mut ui, &key("c", other, false), reject).consumed);
        assert!(
            surface_input(&mut ui, &key("c", platform, false), |write| {
                assert_eq!(write, Some("copy"));
                Some(String::new())
            })
            .consumed
        );
        assert!(surface_input(&mut ui, &key("c", platform, true), reject).consumed);
        for letter in ["x", "v"] {
            assert!(!surface_input(&mut ui, &key(letter, platform, false), reject).consumed);
        }
        assert_eq!(ui.tree.text_edit(root).unwrap().draft(), "copy me");
        assert!(ui.tree.pending_actions().is_empty());
    }
}

#[cfg(test)]
#[test]
fn native_ime_commit_uses_the_platform_confirm_forwarding_policy_across_redraw() {
    use fret_core::{FocusMode, NodeKind, NodeStyle, UiTree};
    use winit::keyboard::{Key, NamedKey};

    for named in [NamedKey::Enter, NamedKey::Escape] {
        for (os, forwards_confirm) in [("macos", false), ("windows", true)] {
            let mut tree = UiTree::new();
            let root = tree.spawn(
                NodeKind::Text("".into()),
                NodeStyle::default().with(|style| style.focus_mode = FocusMode::All),
            );
            tree.set_text_input(root, Some(Default::default()));
            assert!(tree.set_focus_in(root, root));
            let mut ui = HostedSurface::new(tree, Default::default(), Default::default(), root);
            for ime in [
                Ime::Preedit("に".into(), Some((3, 3))),
                Ime::Preedit(String::new(), None),
                Ime::Commit("日本".into()),
            ] {
                let consumes_key = native_ime_consumes_terminating_key(os, &ime);
                assert!(surface_input(&mut ui, &ime_input(ime).unwrap(), |_| None).consumed);
                if consumes_key {
                    ui.tree.finish_ime_key_sequence(root);
                }
            }
            assert_eq!(ui.tree.text_edit(root).unwrap().draft(), "日本");
            if named == NamedKey::Enter {
                let _ = ui.tree.tick_animations(0.016);
            }
            let dispatch_key = |ui: &mut HostedSurface, state| {
                let mut owned = None;
                super::NativeKey {
                    key: &Key::Named(named),
                    key_without_modifiers: None,
                    physical_key: None,
                    state,
                    repeat: false,
                    text: None,
                    modifiers: Default::default(),
                    right_alt: false,
                    is_synthetic: false,
                }
                .dispatch(|event| {
                    let response = surface_input(ui, &event, |_| None);
                    owned = Some(response.ime_owned);
                    response
                });
                owned.unwrap()
            };
            let pressed_owned = dispatch_key(&mut ui, ElementState::Pressed);
            let released_owned = dispatch_key(&mut ui, ElementState::Released);
            assert_eq!(pressed_owned, forwards_confirm);
            assert_eq!(released_owned, forwards_confirm);
            assert!(!dispatch_key(&mut ui, ElementState::Pressed));
        }
    }
}

#[cfg(test)]
#[test]
fn native_clipboard_and_ime_commit_cancel_the_shortcut_prefix() {
    use std::time::Duration;

    use fret_core::{
        ActionId, FocusMode, KeyBinding, KeyChord, KeyCode, KeyStroke, NodeKind, NodeStyle, UiTree,
    };

    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Text("copy me".into()),
        NodeStyle::default().with(|style| style.focus_mode = FocusMode::All),
    );
    tree.set_text_input(root, Some(Default::default()));
    assert!(tree.set_focus_in(root, root));
    assert!(tree.set_text_selection_utf16(root, [0, 4]));
    let mut ui = HostedSurface::new(tree, Default::default(), Default::default(), root);
    let primary = ui.tree.shortcut_platform().primary_modifiers();
    let letter = |letter: &str| KeyStroke::logical(KeyCode::Character(letter.into()), primary);
    let prefix = letter("k");
    for mut binding in [
        KeyBinding::new(KeyChord::single(prefix.clone()), ActionId(1)),
        KeyBinding::new(
            KeyChord::new([prefix.clone().into(), letter("r").into()]).unwrap(),
            ActionId(2),
        ),
    ] {
        binding.allow_in_text_input = true;
        ui.tree.keymap_mut().bind(binding);
    }
    let key = |stroke| InputEvent::KeyDown {
        stroke,
        repeat: false,
    };
    let reject = |_: Option<&str>| panic!("unexpected clipboard access");
    let start = ui.shortcut_epoch + Duration::from_secs(5);
    assert!(!ui.advance_shortcut_clock(start));
    assert!(surface_input(&mut ui, &key(prefix.clone()), reject).consumed);
    assert!(ui.shortcut_deadline().is_some());
    assert!(
        surface_input(&mut ui, &key(letter("c")), |write| {
            assert_eq!(write, Some("copy"));
            Some(String::new())
        })
        .consumed
    );
    assert!(ui.shortcut_deadline().is_none());
    assert!(!ui.advance_shortcut_clock(start + Duration::from_secs(2)));
    assert!(ui.tree.pending_actions().is_empty());

    assert!(surface_input(&mut ui, &key(prefix), reject).consumed);
    assert!(ui.shortcut_deadline().is_some());
    assert!(ui.tree.marked_range_utf16(root).is_none());
    let commit = ime_input(Ime::Commit("あ".into())).unwrap();
    assert!(surface_input(&mut ui, &commit, reject).consumed);
    assert!(ui.shortcut_deadline().is_none());
    assert!(!ui.advance_shortcut_clock(start + Duration::from_secs(4)));
    assert_eq!(ui.tree.text_edit(root).unwrap().draft(), "あ me");
    assert!(ui.tree.pending_actions().is_empty());
}

#[cfg(test)]
#[test]
fn shortcut_timeout_uses_monotonic_clock_without_animation_frames() {
    use std::time::Duration;

    use fret_core::{
        ActionId, KeyBinding, KeyChord, KeyCode, KeyStroke, NodeKind, NodeStyle, UiAction, UiTree,
    };

    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    let stroke = |key| KeyStroke::logical(KeyCode::Function(key), Default::default());
    let prefix = stroke(2);
    let mut binding = KeyBinding::new(KeyChord::single(prefix.clone()), ActionId(1));
    binding.args = Some("short".into());
    tree.keymap_mut().bind(binding);
    tree.keymap_mut().bind(KeyBinding::new(
        KeyChord::new([prefix.clone().into(), stroke(3).into()]).unwrap(),
        ActionId(2),
    ));
    let mut ui = HostedSurface::new(tree, Default::default(), Default::default(), root);
    let start = ui.shortcut_epoch + Duration::from_secs(10);
    assert!(!ui.advance_shortcut_clock(start));
    assert!(
        surface_input(
            &mut ui,
            &InputEvent::KeyDown {
                stroke: prefix,
                repeat: false
            },
            |_| None
        )
        .consumed
    );
    let deadline = start + Duration::from_secs(1);
    assert_eq!(ui.shortcut_deadline(), Some(deadline));
    assert!(!ui.tree.tick_animations(5.0));
    assert!(ui.tree.pending_actions().is_empty());
    assert!(!ui.advance_shortcut_clock(deadline - Duration::from_millis(1)));
    assert!(!ui.advance_shortcut_clock(start));
    assert_eq!(
        ui.tree.pending_key_chord().unwrap().remaining_seconds,
        0.001
    );
    assert!(ui.advance_shortcut_clock(deadline + Duration::from_secs(2)));
    assert!(ui.shortcut_deadline().is_none());
    assert!(matches!(ui.tree.pending_actions(), [UiAction::Trigger {
        action: ActionId(1), payload: Some(payload), ..
    }] if payload.as_str() == Some("short")));
}

#[cfg(test)]
#[path = "../../tests/support/native_clipboard.rs"]
mod native_clipboard;

#[cfg(test)]
#[path = "../../tests/support/native_pointer.rs"]
mod native_pointer;
