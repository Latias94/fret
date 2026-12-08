use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

use fret_core::input::{
    InputDeviceId, PhysicalSequenceId, PointerPhase as Mouse, ScrollPhase, ScrollSample,
    ScrollSessionState, ScrollSourceId,
};
use fret_core::{InputEvent, Modifiers, PointerId};

#[cfg(any(target_os = "windows", test))]
use super::pointer::PlatformDevice;
use super::pointer::PointerSequences;
use crate::SurfaceId;

pub(crate) const MOMENTUM_HANDOFF_WINDOW: Duration = Duration::from_millis(120);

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
    FingerEnded(Instant),
    AwaitingDirection(EndedWheel),
    Momentum,
    RetiredTail(Instant),
    Restart,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ScrollMotion {
    Direct,
    InferMomentum,
    FingerWithMomentum,
    Momentum,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TrackpadOutcome {
    pub(crate) phase: ScrollPhase,
    pub(crate) swallow: bool,
}

#[derive(Debug, Default)]
pub(crate) struct TrackpadHandoff {
    streams: HashMap<(InputDeviceId, PointerId), TrackpadStream>,
}

#[derive(Debug, Default)]
pub(crate) struct TrackpadStream {
    state: TrackpadState,
    sequence: Option<PhysicalSequenceId>,
    interrupted: bool,
    cursor_displaced: bool,
    pane_handoff_target: Option<crate::SurfaceId>,
}

impl TrackpadHandoff {
    pub(crate) fn retire(&mut self, now: Instant) -> Vec<ScrollSourceId> {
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

    pub(crate) fn retire_source(&mut self, source: ScrollSourceId, now: Instant) {
        if let Some(stream) = self.streams.get_mut(&(source.device, source.pointer))
            && stream.sequence == Some(source.sequence)
        {
            stream.retire(now);
        }
    }

    pub(crate) fn block_sample(
        &mut self,
        input: &mut PointerSequences<impl Copy + Default>,
        key: (InputDeviceId, PointerId),
        phase: ScrollPhase,
        now: Instant,
    ) {
        if matches!(phase, ScrollPhase::Ended | ScrollPhase::Cancelled) {
            self.streams.remove(&key);
            return;
        }
        let stream = self.streams.entry(key).or_default();
        if phase == ScrollPhase::Started || stream.sequence.is_none() {
            stream.sequence = Some(input.sequence());
        }
        stream.state = TrackpadState::RetiredTail(now);
    }

    pub(crate) fn interrupt(&mut self) {
        for stream in self.streams.values_mut() {
            stream.interrupt();
        }
    }

    pub(crate) fn interrupt_device(&mut self, device: InputDeviceId) {
        if let Some(stream) = self.streams.get_mut(&(device, PointerId::Mouse)) {
            stream.interrupt();
        }
    }

    pub(crate) fn source(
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

    pub(crate) fn cursor_moved(
        &mut self,
        device: InputDeviceId,
        position: impl Into<[f64; 2]>,
        mapping: fret_render::SurfaceMapping,
    ) {
        if let Some(stream) = self.streams.get_mut(&(device, PointerId::Mouse)) {
            stream.cursor_moved(position, mapping);
        }
    }

    pub(crate) fn pane_switched(&mut self, previous: SurfaceId, target: SurfaceId) {
        for stream in self.streams.values_mut() {
            stream.pane_switched(previous, target);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn sample(
        &mut self,
        input: &mut PointerSequences<impl Copy + Default>,
        (device, pointer): (InputDeviceId, PointerId),
        phase: Mouse,
        point: [f32; 2],
        surface: Option<SurfaceId>,
        now: Instant,
        motion: ScrollMotion,
        retired_overlay: impl Fn(Option<SurfaceId>) -> bool,
    ) -> Option<NativeScroll> {
        let key = (device, pointer);
        let (sequence, phase, delta, modifiers, state) = match phase {
            Mouse::Wheel(delta, modifiers) => {
                (input.sequence(), ScrollPhase::Moved, delta, modifiers, None)
            }
            Mouse::TrackpadScroll(delta, modifiers, phase) => {
                let stream = self.streams.entry(key).or_default();
                let phase = if motion == ScrollMotion::Momentum {
                    stream.momentum_phase(phase, now)?
                } else if motion == ScrollMotion::FingerWithMomentum
                    && !matches!(stream.state, TrackpadState::RetiredTail(_))
                {
                    stream.state = if phase == ScrollPhase::Ended && stream.sequence.is_some() {
                        TrackpadState::FingerEnded(now)
                    } else {
                        TrackpadState::Idle
                    };
                    phase
                } else if motion == ScrollMotion::InferMomentum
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
                    TrackpadState::Ended(_)
                    | TrackpadState::AwaitingDirection(_)
                    | TrackpadState::FingerEnded(_) => ScrollSessionState::AwaitMomentum,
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
pub(crate) struct NativeScroll {
    pub(crate) sample: ScrollSample,
    pub(crate) modifiers: Modifiers,
    /// `None` denotes a discrete wheel tick.
    pub(crate) state: Option<ScrollSessionState>,
}

impl NativeScroll {
    pub(crate) fn cancel(source: ScrollSourceId, time_ns: u64) -> Self {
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

    pub(crate) fn event(self) -> InputEvent {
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

    pub(crate) fn routed(mut self, event: &InputEvent) -> Self {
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
    fn momentum_phase(&mut self, phase: ScrollPhase, now: Instant) -> Option<ScrollPhase> {
        let ongoing = match self.state {
            TrackpadState::FingerEnded(at) => {
                now.saturating_duration_since(at) < MOMENTUM_HANDOFF_WINDOW
            }
            TrackpadState::Momentum => true,
            _ => false,
        };
        if !ongoing || self.sequence.is_none() {
            return None;
        }
        self.state = TrackpadState::Momentum;
        // The OS starts a second phase cycle for momentum on the original Fret sequence.
        Some(if phase == ScrollPhase::Started {
            ScrollPhase::Moved
        } else {
            phase
        })
    }

    fn retire(&mut self, now: Instant) {
        if !matches!(self.state, TrackpadState::RetiredTail(_)) {
            self.state = TrackpadState::RetiredTail(now);
        }
    }

    #[cfg(test)]
    pub(crate) fn reset(&mut self) {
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

    pub(crate) fn interrupt(&mut self) {
        // A click or key can retire the scroller between fingers and momentum.
        // At the next wheel sample, only a retired owner can carry this handoff.
        self.interrupted = true;
    }

    pub(crate) fn cursor_moved(
        &mut self,
        position: impl Into<[f64; 2]>,
        mapping: fret_render::SurfaceMapping,
    ) {
        if let TrackpadState::Ended(ended) | TrackpadState::AwaitingDirection(ended) = self.state
            && !ended.near(mapping.logical_point(position.into().map(|axis| axis as f32)))
        {
            self.cursor_displaced = true;
        }
    }

    pub(crate) fn pane_switched(&mut self, previous: crate::SurfaceId, target: crate::SurfaceId) {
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

    pub(crate) fn phase(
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
            | (ScrollPhase::Moved, Ended(_) | FingerEnded(_) | AwaitingDirection(_) | Restart) => {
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
pub(crate) struct WheelOverlay {
    pub(crate) surface: crate::SurfaceId,
    pub(crate) root: fret_core::NodeId,
    pub(crate) opening: u64,
}

#[cfg(any(target_os = "windows", test))]
#[derive(Debug, Default)]
pub(crate) struct FractionalWheelTail(HashMap<PlatformDevice, (EndedWheel, WheelOverlay)>);

#[cfg(any(target_os = "windows", test))]
impl FractionalWheelTail {
    pub(crate) fn clear(&mut self, device: PlatformDevice) {
        self.0.remove(&device);
    }

    pub(crate) fn swallow(
        &mut self,
        device: PlatformDevice,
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

    pub(crate) fn record(
        &mut self,
        device: PlatformDevice,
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
    let device = None;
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
