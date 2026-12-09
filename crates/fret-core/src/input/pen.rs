use std::sync::Arc;

use super::{InputEvent, PointerButton, PointerId, PointerPhase};
use crate::SurfaceMapping;

pub(super) const PEN_TAP_SLOP: f32 = 4.0;

/// Device-reported stylus dynamics. Unsupported analog channels can be omitted.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct PenDynamics {
    /// Normalized contact pressure in `0..=1`.
    pub pressure: Option<f32>,
    /// Tilt from upright along the surface X axis, in degrees.
    pub tilt_x: Option<f32>,
    /// Tilt from upright along the surface Y axis, in degrees.
    pub tilt_y: Option<f32>,
    /// Barrel rotation in degrees in `0..360`.
    pub twist: Option<f32>,
    /// The active tip is the eraser.
    pub eraser: bool,
}

/// Timestamped position and analog channels from one stylus sample.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PenSample {
    /// Position in surface-local logical pixels.
    pub point: [f32; 2],
    /// Caller-supplied monotonic stroke timestamp in nanoseconds.
    pub time_ns: u64,
    /// Analog channels supplied with this sample.
    pub dynamics: PenDynamics,
}

/// Phase of a stylus event delivered to the pointer router.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PenPhase {
    /// Starts a tip or button press.
    Down(PointerButton),
    /// Delta in surface-local logical pixels since the last dispatched event.
    Move([f32; 2]),
    /// Ends the matching tip or button press.
    Up(PointerButton),
}

impl From<PenPhase> for PointerPhase {
    fn from(phase: PenPhase) -> Self {
        match phase {
            PenPhase::Down(button) => Self::Down(button),
            PenPhase::Move(delta) => Self::Move(delta),
            PenPhase::Up(button) => Self::Up(button),
        }
    }
}

/// One routed stylus event with its latest sample and optional stroke history.
#[derive(Debug, Clone, PartialEq)]
pub struct PenInput {
    /// The contact identity used by [`PointerId::Pen`].
    pub id: u64,
    /// Pointer phase for the current sample.
    pub phase: PenPhase,
    /// Latest position, timestamp, and dynamics in the packet.
    pub sample: PenSample,
    /// Samples since the previous dispatch in chronological order, excluding `sample`.
    /// They travel with the routed event and count toward tap excursion.
    pub coalesced: Arc<[PenSample]>,
}

impl PenInput {
    /// Stable pointer identity for this stylus contact, including OS cancellation.
    pub fn pointer_id(&self) -> PointerId {
        PointerId::Pen(self.id)
    }

    /// Projects this packet onto the ordinary pointer event shape for modality-neutral clients.
    pub fn pointer_event(&self) -> InputEvent {
        PointerPhase::from(self.phase).at(self.pointer_id(), self.sample.point)
    }

    pub(super) fn map_surface(&mut self, mapping: SurfaceMapping, point: [f32; 2]) {
        self.sample.point = point;
        if !self.coalesced.is_empty() {
            for sample in Arc::make_mut(&mut self.coalesced) {
                sample.point = mapping.logical_point(sample.point);
            }
        }
        if let PenPhase::Move(delta) = &mut self.phase {
            *delta = delta.map(|step| step / mapping.scale());
        }
    }
}
