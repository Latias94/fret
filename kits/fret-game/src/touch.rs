//! Floating touch controls driven by the host's gesture arena.

use fret_core::{
    ArenaCandidateId, CandidateState, GestureAdmissionError, GestureCollector, GestureDelivery,
    GestureEvent, GestureId, GestureRegistration, GestureSpec, OwnerStamp, PointerId,
    SequencePhase, TreeId,
};
use fret_render::Rect;

use crate::{unit, valid_rect};

/// A press-centered movement stick with a sprint latch for the lifetime of the gesture.
#[derive(Debug)]
pub struct VirtualStick {
    drag: RadialDrag,
    candidate: Option<(TreeId, GestureId, ArenaCandidateId)>,
    sprint_threshold: f32,
    movement: [f32; 2],
    sprinting: bool,
}

impl VirtualStick {
    /// Radius is in logical pixels. The deadzone is a fraction of the radius in `[0, 1)`.
    /// The sprint threshold is a remapped magnitude in `(0, 1]`.
    pub fn new(radius: f32, deadzone: f32, sprint_threshold: f32) -> Option<Self> {
        if !(sprint_threshold > 0.0 && sprint_threshold <= 1.0) {
            return None;
        }
        Some(Self {
            drag: RadialDrag::new(radius, deadzone)?,
            candidate: None,
            sprint_threshold,
            movement: [0.0; 2],
            sprinting: false,
        })
    }

    pub fn active_pointer(&self) -> Option<PointerId> {
        self.drag.active_pointer()
    }

    /// The deadzone maps to zero and the stick's outer radius maps to unit length.
    pub fn movement(&self) -> [f32; 2] {
        self.movement
    }

    pub fn sprinting(&self) -> bool {
        self.sprinting
    }

    /// Registers the stick's immediate drag while a press is collecting candidates.
    /// A busy stick leaves the new sequence available to other controls and taps.
    pub fn register_candidate(
        &mut self,
        press: &mut GestureCollector<'_>,
        owner: OwnerStamp,
        depth: usize,
    ) -> Result<ArenaCandidateId, GestureAdmissionError> {
        let tree = press.tree();
        let arena = tree.gesture_arena();
        if self.drag.capture.is_some()
            || self
                .candidate
                .is_some_and(|(owner_tree, gesture, candidate)| {
                    owner_tree != tree.id()
                        || arena.sequence(gesture).is_some_and(|sequence| {
                            !matches!(
                                sequence.phase,
                                SequencePhase::Ended | SequencePhase::Cancelled
                            ) && matches!(
                                arena.candidate_state(gesture, candidate),
                                Some(CandidateState::Pending | CandidateState::Claimed)
                            )
                        })
                })
        {
            return Err(GestureAdmissionError::Unavailable);
        }
        let tree_id = tree.id();
        let candidate = press.register(GestureRegistration {
            owner,
            spec: GestureSpec::FreeDrag { slop: 0.0 },
            depth,
            immediate: true,
            strict_tap: false,
        })?;
        self.candidate = Some((tree_id, press.gesture(), candidate));
        Ok(candidate)
    }

    /// Delivers an event routed to this control's arena candidate. Pair it with the
    /// sequence's pointer and the current position in the owner's logical coordinates.
    /// Returns whether the event updated or ended this stick's gesture.
    pub fn handle_gesture(
        &mut self,
        pointer: PointerId,
        event: GestureEvent,
        position: [f32; 2],
    ) -> bool {
        if let Some((_, gesture, candidate)) = self.candidate {
            if (gesture, candidate) != (event.gesture, event.candidate) {
                return false;
            }
            if matches!(
                event.delivery,
                GestureDelivery::End | GestureDelivery::Cancel
            ) {
                self.candidate = None;
            }
        }
        match self.drag.route(pointer, event, position) {
            Some(RadialDelivery::Sample(sample)) => {
                self.movement = sample.vector;
                self.sprinting |= sample.magnitude >= self.sprint_threshold;
            }
            Some(RadialDelivery::End(_) | RadialDelivery::Cancel) => self.reset(),
            None => return false,
        }
        true
    }

    /// Clears the specified pointer's current capture during host teardown.
    pub fn cancel(&mut self, pointer: PointerId) -> bool {
        if !self.drag.cancel(pointer) {
            return false;
        }
        self.candidate = None;
        self.reset();
        true
    }

    fn reset(&mut self) {
        self.movement = [0.0; 2];
        self.sprinting = false;
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AimOutcome {
    Confirmed([f32; 2]),
    Cancelled,
}

/// A press-centered aim vector and a host-positioned release-to-cancel zone.
#[derive(Debug)]
pub struct AbilityAimPad {
    drag: RadialDrag,
    cancel_zone: Option<Rect>,
    aim: [f32; 2],
    in_cancel_zone: bool,
}

impl AbilityAimPad {
    /// The cancel zone, if supplied, is in the same coordinates as the routed positions.
    pub fn new(radius: f32, deadzone: f32, cancel_zone: Option<Rect>) -> Option<Self> {
        if cancel_zone
            .is_some_and(|zone| !valid_rect(zone) || zone.width <= 0.0 || zone.height <= 0.0)
        {
            return None;
        }
        Some(Self {
            drag: RadialDrag::new(radius, deadzone)?,
            cancel_zone,
            aim: [0.0; 2],
            in_cancel_zone: false,
        })
    }

    pub fn active_pointer(&self) -> Option<PointerId> {
        self.drag.active_pointer()
    }

    pub fn aim(&self) -> [f32; 2] {
        self.aim
    }

    pub fn in_cancel_zone(&self) -> bool {
        self.in_cancel_zone
    }

    /// Delivers an arena event as for [`VirtualStick::handle_gesture`]. An owned release
    /// samples its final position. Moving out of the cancel zone re-arms confirmation.
    pub fn handle_gesture(
        &mut self,
        pointer: PointerId,
        event: GestureEvent,
        position: [f32; 2],
    ) -> Option<AimOutcome> {
        let outcome = match self.drag.route(pointer, event, position)? {
            RadialDelivery::Sample(sample) => {
                self.aim = sample.vector;
                self.in_cancel_zone = self.contains_cancel_point(position);
                return None;
            }
            RadialDelivery::End(Some(sample)) if !self.contains_cancel_point(position) => {
                AimOutcome::Confirmed(sample.vector)
            }
            RadialDelivery::End(_) | RadialDelivery::Cancel => AimOutcome::Cancelled,
        };
        self.reset();
        Some(outcome)
    }

    /// Cancels the specified pointer's current capture during host teardown.
    pub fn cancel(&mut self, pointer: PointerId) -> Option<AimOutcome> {
        if !self.drag.cancel(pointer) {
            return None;
        }
        self.reset();
        Some(AimOutcome::Cancelled)
    }

    fn contains_cancel_point(&self, [x, y]: [f32; 2]) -> bool {
        self.cancel_zone.is_some_and(|zone| zone.contains(x, y))
    }

    fn reset(&mut self) {
        self.aim = [0.0; 2];
        self.in_cancel_zone = false;
    }
}

#[derive(Debug, Clone, Copy)]
struct Capture {
    pointer: PointerId,
    gesture: GestureId,
    candidate: ArenaCandidateId,
    owner: OwnerStamp,
    origin: [f64; 2],
}

impl Capture {
    fn matches(&self, pointer: PointerId, event: GestureEvent) -> bool {
        self.pointer == pointer
            && self.gesture == event.gesture
            && self.candidate == event.candidate
            && self.owner == event.owner
    }
}

#[derive(Debug)]
struct RadialSample {
    vector: [f32; 2],
    magnitude: f32,
}

#[derive(Debug)]
enum RadialDelivery {
    Sample(RadialSample),
    End(Option<RadialSample>),
    Cancel,
}

#[derive(Debug)]
struct RadialDrag {
    radius: f64,
    deadzone: f64,
    capture: Option<Capture>,
}

impl RadialDrag {
    fn new(radius: f32, deadzone: f32) -> Option<Self> {
        if !radius.is_finite() || radius <= 0.0 || !(0.0..1.0).contains(&deadzone) {
            return None;
        }
        let radius = f64::from(radius);
        Some(Self {
            radius,
            deadzone: f64::from(deadzone) * radius,
            capture: None,
        })
    }

    fn active_pointer(&self) -> Option<PointerId> {
        self.capture.map(|capture| capture.pointer)
    }

    fn cancel(&mut self, pointer: PointerId) -> bool {
        if self.active_pointer() != Some(pointer) {
            return false;
        }
        self.capture = None;
        true
    }

    fn route(
        &mut self,
        pointer: PointerId,
        event: GestureEvent,
        position: [f32; 2],
    ) -> Option<RadialDelivery> {
        if let GestureDelivery::Begin { delta } = event.delivery {
            if self.capture.is_some() || !position.into_iter().chain(delta).all(f32::is_finite) {
                return None;
            }
            self.capture = Some(Capture {
                pointer,
                gesture: event.gesture,
                candidate: event.candidate,
                owner: event.owner,
                origin: std::array::from_fn(|axis| {
                    f64::from(position[axis]) - f64::from(delta[axis])
                }),
            });
        }
        let capture = self
            .capture
            .filter(|capture| capture.matches(pointer, event))?;
        match event.delivery {
            GestureDelivery::Begin { .. } | GestureDelivery::Update { .. } => {
                self.sample(capture, position).map(RadialDelivery::Sample)
            }
            GestureDelivery::End => {
                self.capture = None;
                Some(RadialDelivery::End(self.sample(capture, position)))
            }
            GestureDelivery::Cancel => {
                self.capture = None;
                Some(RadialDelivery::Cancel)
            }
            GestureDelivery::SuppressClick => None,
        }
    }

    fn sample(&self, capture: Capture, position: [f32; 2]) -> Option<RadialSample> {
        if !position.into_iter().all(f32::is_finite) {
            return None;
        }
        let x = f64::from(position[0]) - capture.origin[0];
        let y = f64::from(position[1]) - capture.origin[1];
        let distance = x.hypot(y);
        let travel = distance.min(self.radius) - self.deadzone;
        let magnitude = unit((travel / (self.radius - self.deadzone)) as f32);
        let vector = if magnitude > 0.0 {
            let scale = f64::from(magnitude) / distance;
            [(x * scale) as f32, (y * scale) as f32]
        } else {
            [0.0; 2]
        };
        Some(RadialSample { vector, magnitude })
    }
}
